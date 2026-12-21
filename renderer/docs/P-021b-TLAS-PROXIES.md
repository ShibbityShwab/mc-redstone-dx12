# P-021b — Dynamic entity/particle AABB proxies as real TLAS cube instances

> **P-021c follow-up:** capacity is now 64 (was 32), the capture also covers block entities
> (kind 3) and first-person held items (kind 4), and the proxy list is selected nearest-first
> with entity/block-entity/held-item budgets. See `P-021c-BLOCK-ENTITY-HELD-ITEM-PROXIES.md`.
> The 32-box statements below describe the P-021b slice as originally implemented.

Status: implemented in the Rust/HLSL/Java working tree on branch `redstone-render` (not yet run
live; `rt_path_trace=1` remains opt-in and default-off). This document records the mechanism, the
data layouts, the tests that pin them, and exactly what the proxy slice still does not do.

## What changed

Before this slice the opt-in path tracer (`rt_path_trace=1`) consumed up to 32 captured
entity/particle AABBs with an analytic slab test inside `rt_path_trace.hlsl`
(`IntersectEntityBoxes`) for the **primary ray only**. Those boxes were in no BLAS/TLAS, so they
cast no shadows and did not appear in GI, water reflection or transmission rays.

Now every valid captured box is a real instance of one shared **unit-cube BLAS** in the **main
TLAS** that the path tracer already traces (`Scene`, `t0`):

```
Java PathTraceEntityCapture (16 floats/box, max 32)
        │  dx12RtPathTraceSetEntityBoxes
        ▼
native Session.path_trace_entity_boxes + path_trace_entity_revision     (sanitized, unchanged ABI)
        │  rt_path_trace_set_entity_boxes → AccelScene::set_entity_proxies
        ▼
AccelScene.entities: Vec<EntityProxy>  (parsed, validated, deduped against retained set)
        │  arms existing tlas_dirty only on a real proxy-set change; every call is a keep-alive
        ▼
next dx12RtBuildScene → AccelScene::build → rebuild_tlas
   • lazily builds the shared cube BLAS once (24 verts, 36 indices, 12 triangles, OPAQUE)
   • terrain instances (sorted RtKey, identity+translation) then one proxy instance per box
     (InstanceID = terrain_count + i, InstanceContributionToHitGroupIndex = HIT_GROUP_OPAQUE,
      InstanceMask 0xFF, cull-disable, scale+translate transform mapping [0,1]³ → AABB)
   • same TLAS slot's hit-attribute snapshot gets one proxy instance-table entry + six 112 B
     proxy face records per box
        ▼
dx12RtDispatchPathTrace → path_trace::dispatch (unchanged bindings; t0 main TLAS)
        ▼
rt_path_trace.hlsl: Scene now contains the proxy cubes, so primary, NEE shadow, GI continuation,
water reflection and transmission rays all hit them. No analytic proxy pass remains.
```

### Cube BLAS (one per `AccelScene`, built lazily, reused)

* `accel::CUBE_VERTICES`: 24 positions in `[0,1]^3`, four corners per face, face order
  `-X, +X, -Y, +Y, -Z, +Z`.
* `accel::CUBE_INDICES`: six quads expanded with the terrain convention (`[0,1,2]`, `[2,3,0]`),
  36 indices → 12 triangles. `PrimitiveIndex() >> 1` is the cube face 0..5, the same mapping the
  terrain hit attributes use.
* Built with `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` and
  `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE`. Because the geometry
  is opaque, proxy instances never reach the `CutoutAnyHit` shader; they select SBT contribution
  `HIT_GROUP_OPAQUE = 0` (ClosestHit only). The path-trace SBT layout (2 hit-group records:
  opaque at 0, cutout at 1) is unchanged.
* Built only when a non-empty proxy set actually causes a main-TLAS rebuild; the vertex/index
  upload buffers and the BLAS are kept for the lifetime of the `AccelScene` (reset keeps them).
* A cube BLAS build failure is reported as a TLAS failure: the previous slot stays active, the
  scene stays dirty, and the build retries next frame.

### Instance transform and IDs

`TlasInstanceDesc` (row-major 3×4 affine):

* terrain: `identity_instance_transform(origin)` — identity rotation + section-origin translation,
  `InstanceID` = sorted terrain index;
* proxy: `cube_instance_transform(min, max)` —
  `sx,0,0,min.x / 0,sy,0,min.y / 0,0,sz,min.z` with `s = max - min`. No rotation, so the cube's
  face normals stay the world-axis normals in `HIT_ATTRIBUTE_PROXY_FACE_NORMALS`.
  `InstanceID` = `terrain_instance_count + proxy_index`, contribution 0 (opaque), mask 0xFF,
  `TRIANGLE_CULL_DISABLE`.

The descriptor writer is `write_instance_descs_transformed`; the old translation-only
`write_instance_descs` is now a wrapper over it so existing tests keep their exact data.

### Hit-attribute side channel (no new descriptor, no root-constant change)

The main TLAS slot already owns a per-generation hit-attribute snapshot (`t7` records, `t8`
instance table). Proxies reuse it, rewritten in the same slot rotation as the instance buffer and
TLAS, so the payload a hit reads is always from the same TLAS generation:

* `HitAttributeInstance::proxy(first_face, box_index)`: `first_face = terrain_faces + index*6`,
  `face_count = 6`, `reserved[0] = HIT_ATTRIBUTE_PROXY_INSTANCE_TAG = 0x59585250` (bytes `PRXY`,
  mirrored as `RT_PATH_PROXY_INSTANCE_TAG`), `reserved[1] = box_index`. Terrain entries keep
  zero reserved words.
* Six `ProxyFaceRecord`s per box are appended after the terrain record stream. Each is still
  112 B and uses the terrain record layout's reserved/unused slots:

| Bytes | Row | Proxy meaning |
|---|---|---|
| 0..4 | `uv01.x` | `thickness` = smallest AABB extent (world units) |
| 4..32 | `uv01.yzw`, `uv23` | zero |
| 32..64 | `lightmap01`, `lightmap23` | `1.0` (generic attenuation stays 1.0) |
| 64..80 | `brightness` | `1.0` |
| 80..92 | `rgb.xyz` | flat linear tint colour (capture rgb clamped to [0,1]) |
| 92..96 | `rgb.w` | emission (capture emission clamped to [0,64]) |
| 96..108 | `normal.xyz` | world-axis cube face normal |
| 108..112 | `normal.w` | kind (`0` entity, `1` item, `2` particle) |

The shader's `SampleHitAttributes` reads `inst.reserved0` and sets `result.proxy`, `kind`,
`color`, `emission`, `thickness` when it matches the tag. The root-constant main instance count
comes from the same table (`hit_attributes.main.instance_count()`), so it automatically includes
the proxy instances; water entries always have `reserved0 = 0`.

### Shader shading

* `ResolveHitSurface(P, instancePlusOne, attributes, footprint, inout N, out albedo, roughness,
  f0, emission)` is now the single material resolver for the primary opaque/proxy hit, the
  water-reflection hit, the water-transmission hit and every GI bounce vertex.
* If `attributes.proxy`: `ResolveProxySurface` → `albedo = saturate(color)`,
  `roughness = 0.62` (particles `0.80`; smallest extent `< 0.25` → `0.90`),
  `f0 = 0.04`, `emission = albedo * emission * 4.0` (same ×4 scale as the LabPBR emissive
  decode). No `LookupLabPbrAlbedo`, no `ResolveAtlasAlbedo`, no `ApplyLabPbrTextures`.
* Otherwise the exact existing terrain chain runs: `LoadMaterial` → `ResolveAtlasAlbedo` →
  `ApplyLabPbrTextures` (including the LabPBR normal perturbation).
* Emission: exactly like terrain emission, proxy emission enters only continuation vertices
  (`bounceEmission` in the indirect signals). Primary emission remains outside the four RR
  signals, so the RR 1.2.1 albedo-free guide contract is unchanged. Primary proxy hits still
  report their flat colour through the first-bounce diffuse guide.
* The analytic `IntersectEntityBoxes` function and the `useEntity`/`entityT` primary branch are
  removed. `EntityBoxes` (`t6`) is still declared/bound and uploaded as the diagnostic mirror of
  the capture, but the shader does not read it. There are no double hits or self-occlusion: the
  proxy exists once, as TLAS geometry.

### Rebuild / dirty / revision / expiry semantics (`AccelScene`)

* `set_entity_proxies(boxes, revision)`:
  * resets the keep-alive age on **every** call (changed or not);
  * returns immediately when the revision equals the last applied revision;
  * parses at most 32 records, dropping non-finite/inverted/zero-extent boxes (`EntityProxy::from_record`);
  * compares the parsed `Vec<EntityProxy>` (bounds, kind, colour, emission) with the retained set.
    A word-3-only update (previous AABB centre) yields an equal set → **no rebuild**;
  * on a real change replaces the set, bumps `entity_proxy_generation`, sets `tlas_dirty`.
* `build()` ages the retained proxies when they are non-empty. After
  `ENTITY_PROXY_STALE_BUILDS = 90` build calls without any `dx12RtPathTraceSetEntityBoxes` call
  (Java calls it every second rendered frame while the path trace is on), the boxes expire and
  one rebuild removes their instances. This is the safety net for turning `rt_path_trace` off at
  runtime, since the opt-in uploader stops calling without an explicit clear.
* `reset()` clears the boxes (keeps the reusable cube BLAS) and forces the next upload to be
  re-applied, arming a rebuild through the existing dirty flag.
* A main TLAS with proxies but no terrain sections is valid (early-return now requires both
  terrain and proxies to be empty).

### Frame ordering (important)

Java's frame is `dx12RtBuildScene` → … → `tryPathTrace` → `PathTraceEntityCapture.update` →
`dx12RtDispatchPathTrace`. The box upload therefore happens **after** that frame's TLAS build:
new/moved boxes take effect in the TLAS on the **next** frame's `dx12RtBuildScene`, i.e. the path
trace sees proxy geometry one frame behind the capture. TLAS builds cannot be recorded inside the
open render pass/dispatch, so this is inherent to the existing frame order. Since the capture
itself refreshes every second rendered frame, that is a bounded lag, not a growing backlog.
Because the t6 buffer is no longer read by the shader, there is no geometry/payload mismatch
between `t6` and the TLAS: the proxy colour/kind/emission live in the same TLAS slot's hit
attribute snapshot as the instance.

## Evidence / logs

Rust (file sink, `dll-diag.log`):

* `[rt-path-trace] entity proxy cube BLAS built: faces=6 tris=12 verts=24 blasBytes=… (shared by every proxy instance)`
  — once per `AccelScene` when the first non-empty proxy set is rebuilt into the TLAS.
* `[rt-path-trace] TLAS entity proxy instances: proxies=N terrainInstances=T totalInstances=T+N tlasSlot=S proxyTris=12N hitGroup=opaque (shared 12-tri unit-cube BLAS, per-AABB scale+translate transforms; traced by primary/shadow/GI/reflection rays; flat tinted proxy payload in hit attributes t7/t8)`
  — on first appearance, on every switch between zero and non-zero proxy instances, and every
  600 builds while proxies are present.
* `[rt-path-trace] entity proxy boxes expired: dropped=N after 90 build calls without a dx12RtPathTraceSetEntityBoxes upload (path trace inactive; main TLAS rebuild armed)`
  — when the keep-alive window elapses.

Counters: `rt.entity_proxies.applied`, `rt.entity_proxies.count_changed`,
`rt.scene.tlas.built` (as before), plus the existing `rt.entity_boxes.*` upload counters for the
diagnostic `t6` mirror.

Java (`latest.log`, `System.err`, every 300 ticks while the path trace is on):

```
[rt-path-trace] entity proxies: entities=E particles=P boxes=N (TLAS proxy cubes: each box is one instance of a shared 6-face/12-triangle unit-cube BLAS in the main path-trace TLAS with a scale+translate AABB transform and flat proxy hit attributes; traced for primary/shadow/GI/reflection/transmission rays, not analytic-primary-only; still AABB proxy cubes only: no skinned entity/player models, no block-entity/item/held-item meshes, no textured quads or UV/atlas sampling; particle/kind emission is indirect-bounce only; word3=previous AABB centre+valid flag, currently unread by the shader; particleEnumeration=ok|disabled)
```

The Java `entities/particles/boxes` counts are unchanged (same capture); only the claims in the
line were corrected.

## CPU tests added / updated (no GPU needed)

`renderer/crates/rt/src/accel.rs`:

* `entity_proxy_records_parse_only_valid_boxes_and_clamp_the_payload` — 16-float record parse,
  rejection of short/non-finite/inverted/zero-extent boxes, kind/colour/emission sanitization,
  32-box cap/order.
* `cube_instance_transform_maps_the_unit_cube_onto_the_proxy_aabb` — exact 3×4 row-major
  transform, all eight cube corners → AABB corners, extents, no-rotation check,
  `identity_instance_transform`.
* `cube_mesh_is_twelve_unit_triangles_with_six_quad_faces` — 24 verts / 36 indices / 12 tris,
  face planes/normals, quad expansion `[0,1,2]`/`[2,3,0]`.
* `tlased_proxy_instances_follow_terrain_with_the_solid_hit_group_and_contiguous_ids` — 64 B
  instance descriptor bytes for terrain (identity + origin, per-key hit group) and proxies
  (scale+translate, shared BLAS address, `HIT_GROUP_OPAQUE`, contiguous InstanceIDs, mask 0xFF,
  cull-disable); SBT has 2 hit-group records with opaque at 0 and cutout at 1.
* `proxy_hit_attribute_payload_maps_each_instance_to_six_tagged_face_records` — proxy instance
  table entries (first_face, face_count 6, tag, box index), six face records per box in cube-face
  order, exact encoded 112 B field offsets, empty-set behaviour.
* `entity_proxy_revision_rebuild_dirty_and_expiry_are_change_driven` — empty→empty no-op, first
  upload arms dirty, same revision skips, word-3-only update with a new revision does not rebuild,
  bounds/colour changes rebuild, empty upload clears + arms once, repeat skips, keep-alive resets
  age, expiry after 90 builds drops the boxes and arms the removing rebuild.

`renderer/crates/rt/src/hit_attributes.rs`:

* `proxy_face_record_encodes_the_flat_payload_in_the_112_byte_layout`
* `proxy_instance_entries_carry_the_tag_face_count_and_box_index` (including tag bytes `PRXY`)

`renderer/crates/rt/src/path_trace.rs`:

* `tlas_proxy_cube_shader_tokens_pin_hit_attributes_and_flat_shading` — shader tag equals the CPU
  tag, proxy payload extraction fields, `ResolveProxySurface`/`ResolveHitSurface` use at all four
  hit families, primary selection without analytic entity hits, `TraceRay(Scene, …)` for
  shadow/continuation/reflection/transmission, terrain chain still inside `ResolveHitSurface`,
  no primary emission in RR signals.
* Updated `constants_field_names_match_the_hlsl_contract` and
  `hit_attribute_srv_and_shading_contract_is_pinned` to the new tokens and to assert the analytic
  `IntersectEntityBoxes`/`useEntity`/`entityHit` tokens are gone.

`renderer/crates/rt/tests/path_trace_gpu.rs` (compiled by the required `--no-run` command; the
test itself is `#[ignore]`, GPU lease required, **not run in this slice**):

* `path_trace_signals_cover_the_synthetic_scene` now builds a second synthetic `AccelScene` with
  `set_entity_proxies(boxes, 1)`, rebuilds the main TLAS, asserts
  `stats().entity_proxy_instances == 1` and `active_tlas().instance_count() == terrain + 1`,
  dispatches, and still expects the proxy to own exactly the 370 nearest pixels (blue-dominant
  first-bounce diffuse guide). The `t6` diagnostic upload is still exercised.
* `analytic_cpu_model_pins_entity_proxy_hits` (pure CPU, runs in normal test runs) still uses
  `path_trace::ray_aabb_intersect` as the analytic visibility reference for those 370 pixels.

Not run here (explicitly forbidden without a GPU lease): the `#[ignore]` GPU probes in
`path_trace_gpu.rs`. `cargo test -p redstone-rt --test path_trace_gpu --no-run --offline` only
compiles them.

## Remaining limitations (stated truthfully in the Java log and here)

* Proxies are **AABB proxy cubes** (12 triangles) — still not skinned entity/player models, not
  block-entity/held-item/dropped-item item meshes, not textured particle quads. No model capture,
  no UVs, no atlas/LabPBR texture sampling on proxies. The hybrid carrier still supplies the real
  raster entity/particle appearance.
* Flat proxy shading only: one flat tint, neutral dielectric f0 0.04, kind/thickness-based
  roughness heuristic; no per-face texture, normal map, metalness or skinning.
* Proxy emission contributes only at continuation (GI) vertices (albedo-free RR contract); it is
  not an additive primary emitter.
* One shared cube BLAS is one identity scale/translate per instance; no rotation is supported or
  needed for AABBs.
* Dynamic box changes reach the TLAS on the next frame's `dx12RtBuildScene` (one-frame lag, see
  Frame ordering). Any proxy geometry/colour change rebuilds the full main TLAS; there is no
  dedicated dynamic TLAS/instance refit. This is the existing dirty/rebuild machinery.
* Main-TLAS rebuilds now happen whenever the captured proxy set changes (moving entities /
  particles). Whether the per-rebuild cost is acceptable in a live session is **not measured**
  here; a separate dynamic proxy TLAS would be the follow-up if it shows up in frame time.
* The main TLAS is shared: when the path tracer is turned off, the keep-alive expiry removes the
  proxy instances after at most 90 builds; until then other main-TLAS consumers (if enabled) can
  still see the last proxy set.
* `renderer/docs/ABI.md`, `renderer/tools/abi/abi_manifest.json` and
  `renderer/tools/abi/data/java-signatures.txt` still describe `dx12RtPathTraceSetEntityBoxes`
  as "analytic primary-ray ... not TLAS meshes". Those files were outside this slice's write
  scope and need a follow-up text update; the ABI signature itself is unchanged.
* `docs/STATUS.md`, `docs/FLEET-WAVE-2026-12-20.md`, the showroom scenario descriptions and the
  audit notes still describe the pre-P-021b analytic behaviour; also outside this write scope.
