# Terrain hit attributes (`redstone-rt::hit_attributes`) — P-020b native foundation

Status: native data/upload foundation implemented 2026-12-20 on branch `redstone-render`, base
`3cc0603`. The path-trace consumer landed in the same wave: `rtpso.rs`/`path_trace.rs` bind the
per-slot snapshots, the 24 B `PathPayload` and `rt_path_trace.hlsl` interpolate and apply the
attributes, and `state.rs` passes `AccelScene::hit_attribute_binding()` into the dispatch. See §8
for the landed contract and §5 for the original integration contract it implements. No Java,
instance config, client launch, or GPU run was changed in either step; the GPU probe is updated
code-only and remains `#[ignore]`d.

Code: `renderer/crates/rt/src/hit_attributes.rs` (new), `renderer/crates/rt/src/scene.rs`,
`renderer/crates/rt/src/accel.rs`, `renderer/crates/rt/src/lib.rs` (module declaration).
Input decode contract: `renderer/docs/VERTEX-DECODE.md`.

## 1. What is carried

Each decoded 26.4 packed terrain face contributes one 112 B record with:

* four atlas UVs from the face's baked-palette entry (`float2` × 4, verbatim — no flip, scale, or
  gamma);
* four per-corner brightness values (`byte / 255`);
* four per-corner light-map `(x, y)` pairs (`low byte / 255`, `high byte / 255`, matching
  `unpackUnorm(lightCoordUint).xy` in `terrain.vsh`);
* the per-face RGB tint (`byte / 255` × 3);
* the per-face geometric normal computed by `packed_vertex` (Newell in `f64`, normalized to `f32`);
* the deterministic face/triangle mapping from `PrimitiveIndex()` (below). No face or triangle
  index is duplicated in the record: `face = primitive >> 1`, `triangle = primitive & 1`.

The records are built once from `DecodedSection::{rgb, brightness, lightmap, uvs, normals}` by
`HitAttributeSet::from_decoded` when `RtScene::update_section` accepts a section. Nothing is
re-derived from block averages.

## 2. Record layout — 112 B, seven `float4` rows, little-endian

| Byte offset | Row | Fields |
|---|---|---|
| 0 | `uv01` | `u0, v0, u1, v1` |
| 16 | `uv23` | `u2, v2, u3, v3` |
| 32 | `lightmap01` | `x0, y0, x1, y1` (normalized) |
| 48 | `lightmap23` | `x2, y2, x3, y3` (normalized) |
| 64 | `brightness` | `b0, b1, b2, b3` (normalized) |
| 80 | `rgb` | `r, g, b, 0.0` |
| 96 | `normal` | `nx, ny, nz, 0.0` |

Constants: `HIT_ATTRIBUTE_RECORD_BYTES = 112`, `RECORD_UV01_OFFSET = 0`,
`RECORD_UV23_OFFSET = 16`, `RECORD_LIGHTMAP01_OFFSET = 32`, `RECORD_LIGHTMAP23_OFFSET = 48`,
`RECORD_BRIGHTNESS_OFFSET = 64`, `RECORD_RGB_OFFSET = 80`, `RECORD_NORMAL_OFFSET = 96`.
The two reserved fourth floats are written as `0.0`; decoders ignore them. There is no hidden
padding: seven `float4`s are exactly 112 B.

## 3. Primitive mapping and interpolation oracle

`packed_vertex::QUAD_INDICES = [0, 1, 2, 2, 3, 0]` expands face `f` into triangles
`(4f+0, 4f+1, 4f+2)` and `(4f+2, 4f+3, 4f+0)`. Each section BLAS is one triangle geometry built
from those indices, so for DXR `PrimitiveIndex()` = `p`:

```
face(p)             = p >> 1
triangle(p)         = p & 1             // 0 = even, 1 = odd
triangle_corners(p) = even ? [0, 1, 2] : [2, 3, 0]
```

DXR barycentrics are `(b1, b2)`; the weights of the three ordered corners are
`(1 - b1 - b2, b1, b2)`. UV, light-map, and brightness are interpolated by accumulating
`value[c0] * w0 + value[c1] * w1 + value[c2] * w2` in `f32`. RGB and the geometric normal are
per-face constants.

CPU API (and the exact shader arithmetic to mirror):

* `face_for_primitive(p)`, `triangle_in_face(p)`, `triangle_corners(p)`,
  `primitive_vertex_indices(p)`, `barycentric_weights([b1, b2])`;
* `HitAttributeSet::interpolate(p, [b1, b2]) -> Option<InterpolatedHit>` with `face`, `triangle`,
  `rgb`, `uv`, `lightmap`, `brightness`, `normal`;
* `primitive_vertex_indices(p)` equals `DecodedSection::indices[3p..3p+3]` for every decoded
  primitive.

The face normal is section-local but is a direction: current section instances are identity
rotation plus translation, so it is already world-space. A future rotated/non-uniform instance
must use the inverse-transpose. A degenerate/non-finite quad carries `[0, 0, 0]`; consumers must
treat that as "no usable geometric normal" and keep their explicit fallback.

## 4. Storage, upload, and lifetime

### CPU sidecars

* `RtScene::update_section` decodes the packed stream once and stores
  `RtSection::attributes: Option<Arc<HitAttributeSet>>` alongside the section.
* `RtSection::geometry` can be taken for a BLAS upload and restored after a failed build; the
  attribute `Arc` is **not** part of `CpuGeometry`, so take/restore never removes or re-decodes it.
* Replacing a section replaces its sidecar atomically with the new geometry. A rejected upload
  leaves the previous sidecar untouched. `remove_section(node)` and `reset()` drop the sidecars of
  the removed sections. A water (TRANSLUCENT) section gets its own sidecar from the faces-only
  stream spliced with the node's cached SOLID palette, exactly like its geometry.
* Queries: `RtScene::hit_attributes(key) -> Option<&HitAttributeSet>`,
  `RtScene::sections_with_hit_attributes()`, `RtScene::hit_attribute_faces()`,
  `AccelScene::hit_attributes(key)` (delegates to the scene).

### GPU upload — per-TLAS-slot snapshots, not per-BLAS buffers

`AccelScene::try_build_blas` keeps the section's `Arc<HitAttributeSet>` on `GpuSection` beside the
BLAS. The **GPU** form is uploaded in `AccelScene::rebuild_tlas` / `rebuild_water_tlas`, in the
same step as the instance descriptors and immediately before the TLAS build:

* entries are sorted by `RtKey`; instance descriptor `i` gets `InstanceID = i`;
* the section attribute sets are concatenated in that same order into the slot's
  `data` buffer (112 B per face, `data_bytes = faces * 112`);
* the slot's `instances` buffer gets one 16 B entry per instance in the same order:
  `{ first_face: u32, face_count: u32, reserved: [u32; 2] }`.

Why per-slot snapshots instead of one buffer per BLAS: the current RT target is `lib_6_3`.
A per-section buffer would force the shader to dereference a GPU virtual address or dynamically
index a descriptor heap, which requires shader model 6.6 (`ResourceDescriptorHeap`). A single
record buffer plus a small instance table per family is bindable today as two ordinary SRVs and
keeps the shader lookup to two integer operations. The trade-off is that a TLAS rebuild rewrites
the whole snapshot for that slot; chunk-load rebuilds are already O(instances), and the snapshot is
reused/grown per slot rather than allocated per rebuild.

Buffers are `UPLOAD` buffers (CPU-written, never transitioned). Storage lives in
`TlasSlot::hit_attributes` and is grown geometrically; a replaced (grown) buffer goes through the
same `PendingFree` retire gate as the TLAS/instance buffers. Every rewrite of the slot's TLAS also
rewrites the slot's attribute snapshot, so the snapshot has exactly the TLAS slot's lifetime and
the same 4-slot rotation protection: it is only overwritten when this slot is chosen for a newer
TLAS generation, never while that generation is the active one. A section removed/replaced in the
scene drops its CPU sidecar immediately, but the old GPU snapshot remains valid (and unchanged)
for any in-flight dispatch that still references the old TLAS slot; the next rebuild writes a new
snapshot into the next slot without the removed section. `reset()` clears both `tlas_active` and
`water_tlas_active` (the water family was previously left pointing at a stale slot), so the
binding accessor cannot expose a snapshot after reset.

Main (non-water) and water TLASes are independent families with independent `InstanceID` spaces
and independent snapshot buffers/tables.

### Binding accessor

```rust
let binding = accel_scene.hit_attribute_binding();
if let Some(main) = binding.main { /* Scene TLAS hits */ }
if let Some(water) = binding.water { /* WaterScene TLAS hits */ }
```

`HitAttributeBinding { main: Option<HitAttributeTableView>, water: Option<HitAttributeTableView> }`
and `HitAttributeTableView` expose:

| Method | Meaning |
|---|---|
| `data_buffer() -> &Buffer` | concatenated 112 B records; valid prefix `data_bytes()` |
| `instance_buffer() -> &Buffer` | 16 B `HitAttributeInstance` entries; valid prefix `instance_bytes()` |
| `instance_count()` | number of table entries, equal to the family's active instance count |
| `face_count()` | number of 112 B records in the valid data prefix |
| `data_bytes()` | `face_count * 112` |
| `instance_bytes()` | `instance_count * 16` |
| `DATA_STRIDE` / `INSTANCE_STRIDE` | `112` / `16` |

For descriptor views use structured-buffer SRVs: data stride 112, size `data_bytes()`; instance
table stride 16, size `instance_bytes()`. `HitAttributeTableView` does not hold any descriptor or
pipeline; it only exposes the live buffers owned by the active slot.

Diagnostics: `AccelStats::{hit_attribute_instances, hit_attribute_faces, hit_attribute_bytes}`
sum the active main+water snapshots. The first non-empty upload logs one evidence line:

```
[rt-hit-attr] uploaded: family=main instances=N faces=N bytes=N recordStride=112 instanceStride=16
```

The existing `rt-shadow BLAS/TLAS built: ...` line is unchanged.

## 5. Integration contract for the shader/path-trace owners (implemented in §8)

The steps below were the hand-off contract; §8 records how each landed.

1. **Expand `PathPayload`** (currently 8 B: `instance`, `t`) to carry the hit data, e.g. 24 B
   (`instance_plus_one`, `primitive_index`, `barycentrics.xy`, `t`) or a padded 32 B struct.
   `ClosestHit` must store `InstanceID() + 1`, `PrimitiveIndex()`, `attr.barycentrics` from the
   `BuiltInTriangleIntersectionAttributes` parameter, and `RayTCurrent()`. Update the payload-size
   `rtpso` constants/tests and the shader `PathPayload` in lockstep.
2. **Bind two more SRVs per family.** The path-trace pipeline currently has
   `PATH_TRACE_DESCRIPTORS = 11` (`t0..t6` plus `u0..u3`). Add, for example:
   * `StructuredBuffer<HitAttributeRecord> gHitAttributes` — main data buffer, stride 112, size
     `binding.main.data_bytes()`;
   * `StructuredBuffer<HitAttributeInstance> gHitAttributeInstances` — main instance table,
     stride 16, size `binding.main.instance_bytes()`;
   * matching water data/instance buffers (or one descriptor pair selected per `TraceRay` scene).
   Reserve the new descriptor slots/root parameters in the root signature and update
   `PATH_TRACE_DESCRIPTORS`, descriptor-set indexing, and the shader-catalog tests. Bind before
   `SetComputeRootDescriptorTable`/`DispatchRays`; the buffers are alive for the whole frame
   because `binding` borrows `&AccelScene` and the active slot is not overwritten until a newer
   TLAS generation is built (the existing 4-slot rule). The GPU test must hold that borrow across
   the dispatch or re-query it immediately before.
3. **Shader lookup** (per hit, using the table of the TLAS that was traced):
   ```
   HitAttributeInstance inst = gHitAttributeInstances[instance]; // InstanceID(), not +1
   uint face = primitive >> 1;
   if (face < inst.face_count) {
       HitAttributeRecord rec = gHitAttributes[inst.first_face + face];
       uint3 c = (primitive & 1) ? uint3(2, 3, 0) : uint3(0, 1, 2);
       float3 w = float3(1.0 - b.x - b.y, b.x, b.y);   // b = barycentrics (b1, b2)
       float2 uv = rec.uv[c.x] * w.x + rec.uv[c.y] * w.y + rec.uv[c.z] * w.z;
       // identical accumulation for lightmap (x, y) and brightness (scalar)
       // rgb and normal are per-face constants (rec.rgb / rec.normal)
   } else {
       // explicit attributes-absent fallback: keep the existing block-average material lookup
   }
   ```
   Mirror the 112 B record as seven `float4`s in HLSL: `uv01, uv23, lightmap01, lightmap23,
   brightness, rgb, normal`. Do not swap the barycentric order: DXR's first corner weight is
   `1 - b1 - b2`. The corner order above is the one pinned by `QUAD_INDICES` and the CPU oracle.
4. **Use the geometric normal** for surface shading where the current shader derives
   `BlockFaceNormal(P, D)` from the block grid (especially translucent faces and any non-axis
   geometry), with the `[0,0,0]` degenerate check and the current block-normal fallback. RGB here
   is the Minecraft tint, not the final material albedo: texture/tint/alpha/map sampling belongs
   to P-020c/P-020d.
5. **Keep the fallback explicit.** `binding.main == None`, `binding.water == None`,
   `face_count == 0`, or `face >= face_count` must keep the existing block-average lookup path
   (and ideally count it), never read out of bounds and never substitute a default attribute.
6. **GPU acceptance (not run here — live client PID 26724 was left untouched; no GPU lease).**
   Extend `renderer/crates/rt/tests/path_trace_gpu.rs` with a known quad/four-corner fixture that
   has distinct UVs/brightness/lightmap and a non-axis-aligned synthetic triangle; read back
   interpolated UV (≤ 1e-4), light-map/brightness, geometric normal, and primitive/instance IDs
   against the CPU oracle. Run on a leased GPU with validation/DRED, and check existing
   primary-count regressions.

## 6. Tests in this step (CPU only)

`cargo test --manifest-path renderer/Cargo.toml -p redstone-rt --lib --offline hit_attributes`
(7 tests, all passing):

| Test | Pins |
|---|---|
| `record_and_instance_layouts_are_pinned` | 112 B = 7 × 16, all row offsets, 16 B instance entry, `TRIANGLE_CORNERS`, two primitives per face |
| `fixture_face_zero_packs_four_corners_at_the_golden_offsets` | 29-face / 58-triangle 1696 B fixture: face 0 RGB `(0x77,0xab,0x2f)`, brightness `[0x33,0x66,0x66,0x33]`, lightmap `[0xe47c,0xec70,0xec60,0xe45c]`, UVs `(61/64,17/64) …`, normal `(0,-1,0)`; raw little-endian bytes at every offset; whole-stream round trip vs `DecodedSection`; face 1 normal `+Y`; short-record rejection |
| `even_and_odd_primitives_map_to_the_decoded_quad_indices` | every primitive of all 29 fixture faces maps `face=p>>1`, parity, `[0,1,2]`/`[2,3,0]`, equals `DecodedSection::indices[3p..3p+3]`, and matches `QUAD_INDICES`; past-the-end primitive rejected |
| `barycentric_interpolation_matches_the_decoded_fixture_for_both_triangles` | vertex bases for both triangles, even weights `(0.5,0.25,0.25)`, odd `(0.5,0.2,0.3)` for corners 2/3/0, RGB/normal constancy, different first corners for even vs odd at `(0,0)` |
| `record_encoding_round_trips_synthetic_values` | arbitrary values, reserved padding, 112 B slice boundary |
| `instance_table_entries_are_16_byte_little_endian` | `first_face`, `face_count`, reserved words, byte offsets, entry size |
| `attribute_lifetime_follows_scene_add_replace_remove_and_reset` | add, take/restore geometry, replace with different values, rejected replacement leaves sidecar intact, multi-layer/multi-node removal, reset; water layer uses the cached palette sidecar |

Additional accel tests (all passing, in `accel::tests`):
`hit_attribute_snapshot_views_are_absent_until_a_gpu_tlas_exists` (CPU accessor vs GPU view when no
TLAS exists, remove/reset),
`hit_attribute_table_offsets_follow_instance_order_and_mark_absent_sets` (first_face/face_count
ordering, absent set = count 0), and `reset_drops_both_tlas_families`.

Commands run:

```powershell
cd renderer
cargo fmt --all
cargo test --manifest-path Cargo.toml -p redstone-rt --lib --offline hit_attributes
cargo test --manifest-path Cargo.toml -p redstone-rt --lib --offline accel::tests
cargo test --manifest-path Cargo.toml -p redstone-rt --lib --offline scene::tests
```

The full `cargo test --manifest-path renderer/Cargo.toml -p redstone-rt --lib --offline` run at
this checkpoint passed: 156 passed, 0 failed, 1 ignored (the ignore is an existing GPU probe).
An earlier run in the same wave transiently failed
`path_trace::tests::sky_model_source_contract_is_shared_by_primary_and_every_secondary_lookup`
because another agent's concurrent `rt_path_trace.hlsl` edit was mid-save; that file is outside
this task's write scope and was not modified here, and the final run above is clean.

## 7. Deliberate omissions / residual risk

* No shader, pipeline/root-signature, SBT, or payload change was made; until §5 is done the
  snapshots are uploaded and accessible but not consumed. This is the only reason no visual or
  GPU-readback claim is made here.
* Per-slot snapshot upload copies every record on each TLAS rebuild. If profiling shows chunk-load
  cost, the next step is an append-only arena or dirty-range upload; the record/table layout and
  accessor can stay unchanged.
* The 112 B record uses normalized `f32` values (not packed bytes). That keeps the shader simple
  and exact against the decoder goldens; if memory/bandwidth becomes the limit, a packed 8/16-bit
  variant needs a new stride and matching shader decode test.
* The geometric normal is Newell over the quad corner order, not a Minecraft face-direction or
  normal-map field (neither exists in the 26.4 stream). Per-pixel normal maps are P-020c.

## 8. Path-trace integration (P-020b consumer, landed 2026-12-20)

Files changed for this step: `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`,
`renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/path_trace.rs`,
`renderer/crates/native/src/state.rs` (binding hand-off only), and
`renderer/crates/rt/tests/path_trace_gpu.rs`. No `accel.rs`, `scene.rs`, `hit_attributes.rs`,
Java, config, or other shader was changed.

### 8.1 `PathPayload` — 24 B, little-endian, inside DXR's 32 B limit

| Byte offset | HLSL field | Type | Meaning |
|---|---|---|---|
| 0 | `instance` | `uint` | `InstanceID() + 1`; `0` = no hit or unresolved shadow test |
| 4 | `primitive_index` | `uint` | `PrimitiveIndex()` in the hit instance's section BLAS |
| 8 | `barycentrics` | `float2` | DXR `BuiltInTriangleIntersectionAttributes.barycentrics` (`b1, b2`) |
| 16 | `t` | `float` | `RayTCurrent()` |
| 20 | `reserved` | `uint` | written `0`; pads to 24 B |

`ClosestHit` stores all five fields; `Miss` zeroes them with `t = 0`. Shadow rays start from
`MakePayload()` (`instance = 0`, `t = -1`) and skip the closest-hit shader, so an unblocked ray is
`t = 0` and an occluded ray stays `t = -1`. The HLSL field keeps the pre-existing `instance` name
(and therefore the `redstone-ffx` albedo-free contract token) while always carrying
`InstanceID() + 1`; the Rust mirror (`path_trace::PathPayloadLayout`) names the same slot
`instance_plus_one`. `PATH_TRACE_PAYLOAD_BYTES = 24`; `rtpso.rs` and `path_trace.rs` unit tests pin
the constant, the ≤32 B limit, the field offsets and the shader source tokens.

### 8.2 Pipeline descriptors and root signature

`PATH_TRACE_DESCRIPTORS = 15` = 11 SRVs + 4 UAVs per descriptor set. The descriptor slot in a set
equals the shader register:

| Slot | Shader register | Binding |
|---|---|---|
| 0 | `t0` | main TLAS (`Scene`) |
| 1 | `t1` | water TLAS (`WaterScene`) |
| 2 | `t2` | proxy materials |
| 3,4 | `t3,t4` | light data / light grid |
| 5 | `t5` | packed LabPBR material lookup |
| 6 | `t6` | dynamic entity/particle proxy boxes |
| 7 | `t7` | `StructuredBuffer<HitAttributeRecord> HitAttributes` — main snapshot, stride 112 B, valid size `main.data_bytes()` |
| 8 | `t8` | `StructuredBuffer<HitAttributeInstance> HitAttributeInstances` — main table, stride 16 B, size `main.instance_bytes()` |
| 9 | `t9` | `WaterHitAttributes` — water snapshot, stride 112 B |
| 10 | `t10` | `WaterHitAttributeInstances` — water table, stride 16 B |
| 11..14 | `u0..u3` | direct diffuse, indirect diffuse, direct specular, indirect specular |

Root parameter order: `0` = CBV `b0` (`PathTraceConstants`); `1` = SRV table `t0..t10`
(`PATH_TRACE_SRV_COUNT = 11`); `2` = UAV table `u0..u3`; `3` = 2 DWORD root constants `b1`
(`uint2 HitAttributeInstanceCounts`: `x` main instance count, `y` water instance count;
`PATH_TRACE_ROOT_ATTRIBUTE_COUNTS = 3`). `path_trace::dispatch` writes `t7..t10` as structured
buffer SRVs limited to each snapshot's valid prefix, writes `u0..u3` at descriptor slots
`PATH_TRACE_UAV_BASE (11)..14`, and sets `b1` with `SetComputeRoot32BitConstants` from the same
`HitAttributeBinding` that `rt_dispatch_path_trace` borrowed from `rt.hit_attribute_binding()`.

When a family is `None`, has `face_count == 0`, or has `instance_count == 0`, dispatch binds the
pipeline-owned zeroed 112 B record (`attribute_data_fallback`) and 16 B instance entry
(`attribute_instances_fallback`) and writes count `0`. The shader checks the count before any
instance-table read, so absent attributes never touch a table and explicitly keep the
block-average material lookup / `BlockFaceNormal` fallback. A present family with an instance
entry whose `face_count == 0`, or a primitive whose `face = primitive >> 1` is `>= face_count`,
also takes the fallback. Buffer lifetime is the existing 4-slot TLAS rotation: the views borrow
`&AccelScene` for the dispatch and the slot is not rewritten while it is the active generation.

### 8.3 Shader interpolation, shading effect and preserved contracts

`SampleHitAttributes(instancePlusOne, primitiveIndex, barycentrics, waterFamily)` requires
`1 <= instancePlusOne <= family instance count`, then reads
`HitAttributeInstances[instancePlusOne - 1]` and, when `face < instance.face_count`,
`HitAttributes[instance.first_face + face]`. Barycentric weights are
`(1 - b1 - b2, b1, b2)`; even primitives use corners `[0,1,2]` and odd primitives `[2,3,0]`, so
UV, light-map `(x, y)` and brightness accumulate exactly as the CPU oracle in §3. RGB and the
geometric normal are per-face constants.

Primary opaque shading now:

* resolves the hit normal from the geometric face normal when valid and non-degenerate, oriented
  against the incoming ray, otherwise falls back to `BlockFaceNormal(P, D)`;
* multiplies the block/proxy diffuse albedo by `saturate(rec.rgb)` before the first-bounce guide
  is packed, so the RR guide carries the tinted diffuse albedo and the four signals stay
  albedo-free;
* multiplies the primary direct diffuse and direct specular signals by
  `HitAttributeAttenuation = saturate(brightness) * saturate(max(lightmap.x, lightmap.y))`
  (`1.0` when attributes are absent), leaving indirect signals and sky untouched.

Water/glass primary replaces the hardcoded `+Y` (and the block-grid normal for glass) with the
water family's geometric face normal when valid; the reflection/transmission continuation hits
and later diffuse bounces use their own main-family attributes for the normal and RGB tint
(their block-average material lookup remains the fallback). The interpolated UV is carried in
`HitAttributesSample` for the future atlas sampler (P-020c); no texture is sampled in this step.

Preserved unchanged: the RR 1.2.1 albedo-free direct/indirect diffuse/specular math and the
in-band guide payload (`EncodePrimaryGuide`/`PrimaryGuidePayload`, `DirectDiffuse.a` low word,
`DirectSpecular.a` high word, `0` = sky/uncovered; indirect alphas = first-continuation hit
distance), `SkyRadiance()`/`SkyAtmosphere()` (physical sky on every miss), and the opt-in NRC
bridge (`rt_path_trace_path_indirect` / `NRC_PATH_BRIDGE` stays default off; no NRC shader
edited).

### 8.4 Tests and verification

Added CPU/contract tests (no GPU):

* `rtpso::tests::path_trace_hit_attribute_descriptors_and_root_constants_are_pinned` —
  descriptor/SRV/root-constant counts, strides and offsets.
* `path_trace::tests::path_payload_layout_is_24_bytes_within_dxr_limits` — Rust mirror size,
  alignment, byte offsets for every field, the 32 B DXR limit, and the HLSL struct/ClosestHit
  tokens.
* `path_trace::tests::hit_attribute_srv_and_shading_contract_is_pinned` — `t7..t10`/`b1`
  bindings, 112/16 B record/instance structs, parity interpolation, geometric-normal/attenuation
  helpers, primary tint/attenuation wiring, explicit fallback branches, state binding hand-off,
  and dispatch SRV/root-constant tokens.

Updated the existing shader contract tokens for the renamed payload fields (no assertion or test
removed). `path_trace_gpu.rs` now passes `scene.hit_attribute_binding()` to both dispatches and
writes valid light-map/brightness words plus distinct per-corner UVs into its synthetic palette;
it remains `#[ignore]` and has not been run on a GPU here.

Commands run at this checkpoint (all exit 0):

```powershell
cd renderer
cargo fmt --all
cargo test -p redstone-rt --lib --offline          # 162 passed, 0 failed, 1 ignored
cargo test -p redstone-ffx --lib --offline         # 133 passed, 0 failed
cargo test -p redstone-shaders --offline           # 8 library + 1 doctest passed
cargo check -p redstone-native --offline           # finished
```

### 8.5 Residual gaps

* No GPU/validation/DRED or image A/B run was done in this step; the live client and its config
  were not touched. The GPU probe's numeric primary coverage assertions were not re-measured;
  the synthetic attributes are white RGB, brightness/light-map `1.0`, so attenuation is `1.0` and
  the expected primary counts should be unchanged, but that remains to be confirmed under a
  leased GPU.
* UV is interpolated but not yet sampled (atlas/material maps are P-020c). Light-map uses a scalar
  `max(x, y)` factor rather than the Minecraft light-map texture; brightness attenuation is applied
  to primary direct terms only. Per-face RGB tints the diffuse albedo, not specular F0.
* The geometric normal is section-local; rotated/non-uniform instances would need the
  inverse-transpose. Degenerate normals fall back to `BlockFaceNormal`.
* `path_trace_gpu.rs` still does not read back a debug UV/normal/ID target; the audit's full
  known-quad readback fixture remains open GPU work.

### 8.6 P-020c update (block-atlas sampling, 2026-12-20)

The interpolated UV from §8.3 is now sampled from the real stitched `minecraft:blocks` atlas
through `Texture2D<float4> BlockAtlas : register(t11)`; see
[P-020c-ATLAS.md](P-020c-ATLAS.md) for the Java/JNI/native bridge, the added descriptor and
root-constant slots, the sRGB/UV conventions, and the residual alpha/mip limitations. The
statements above that "no texture is sampled" and that UV is only carried for a future
sampler describe the P-020b checkpoint and are superseded by that document. The block-average
material lookup remains the explicit fallback when attributes or the atlas are absent.

### 8.7 P-020d update (true CUTOUT alpha hits, 2026-12-20)

CUTOUT (layer 1) sections now use a second SBT hit group (`CutoutHitGroup` with the `CutoutAnyHit`
export + the shared `ClosestHit`) selected by `InstanceContributionToHitGroupIndex = 1`, and their
BLAS geometry drops `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`. SOLID (layer 0) and TRANSLUCENT
(layer 2) keep hit group 0 and opaque geometry. `CutoutAnyHit` interpolates the same per-face UV as
§3 from the hit-attribute sidecar and samples `BlockAtlas.a` at mip 0; alpha `>= 0.5` is accepted
and lower alpha calls `IgnoreHit()`, including for shadow and secondary rays (all `TraceRay` calls
lost `RAY_FLAG_FORCE_OPAQUE`). With no atlas/sidecar the pre-P-020d opaque fallback is kept. See
[P-020d-CUTOUT.md](P-020d-CUTOUT.md) for the instance flags, 256 B two-hit-group SBT layout,
cutoff mirror, tests, the ignored leaf-card GPU probe and residuals.
