# P-020d — true alpha-cutout hits for CUTOUT terrain in the opt-in path tracer

Scope: the opt-in `rt_path_trace=1` prototype only. No shipped default, Java code, config, ABI,
NRC, FFX or instance setting was changed. The change makes layer-1 (`ChunkSectionLayer.CUTOUT`)
terrain alpha-tested against the real Minecraft block atlas (`t11`, `RGBA8_UNORM`, mip 0,
interpolated hit UV) while leaving layer-0 SOLID geometry opaque and layer-2 TRANSLUCENT geometry on
its existing dielectric transport.

## 1. Classification and instance/BLAS keys

The section layer ordinal is the classifier (`renderer/crates/rt/src/scene.rs`):

* `LAYER_SOLID = 0` — opaque, never alpha-tested.
* `LAYER_CUTOUT = 1` — alpha-tested with cutoff 0.5 (Minecraft 26.4 CUTOUT variant).
* `LAYER_TRANSLUCENT = 2` — separate water TLAS / dielectric transport; not touched by this slice.

`RtKey::is_cutout()` is the single test; `is_solid()` and `is_water()` are the other two layer kinds.
Java already uploads `layer.ordinal()` in `dx12RtUpdateSection`, so no Java/capture/ABI change was
needed: one BLAS exists per `(node, layer)` and every face in a CUTOUT section is cutout.

The GPU build derives two per-instance values from that key in `renderer/crates/rt/src/accel.rs`:

| Key layer | `InstanceContributionToHitGroupIndex` | BLAS geometry flag |
|---|---|---|
| SOLID (0) | `HIT_GROUP_OPAQUE = 0` | `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` (unchanged) |
| CUTOUT (1) | `HIT_GROUP_CUTOUT = 1` | `D3D12_RAYTRACING_GEOMETRY_FLAG_NONE` (AnyHit allowed) |
| TRANSLUCENT (2) | `HIT_GROUP_OPAQUE = 0` | `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` (unchanged) |
| unknown | `HIT_GROUP_OPAQUE = 0` | `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` |

`write_instance_descs` now writes the hit-group contribution into bits 0..23 of the second
`D3D12_RAYTRACING_INSTANCE_DESC` bitfield word (`InstanceContributionToHitGroupIndex:24 | Flags:8`)
and keeps the cull-disable flag in bits 24..31. `InstanceID` is unchanged (sorted instance index),
so the hit-attribute instance table (`t8`/`t10`) and payload indexing stay identical. The main TLAS
keeps the cutout instances in the same sorted order; only their hit group and BLAS flag differ.

## 2. RTPSO and SBT expansion

`renderer/crates/rt/src/dxr/rtpso.rs`:

* `CUTOUT_ANY_HIT = "CutoutAnyHit"`, `CUTOUT_HIT_GROUP = "CutoutHitGroup"`.
* `PATH_TRACE_HIT_GROUP_RECORDS = 2`.
* `SbtPlan` now carries a `Vec<u8>` image and `build_hit_groups(base, identifiers)` accepts any
  number of hit-group records (`identifiers = [raygen, miss, hit_group_0, hit_group_1, ...]`). The
  legacy `build(base, [raygen, miss, hit])` still produces the 192 B / three-record image used by
  the smoke and the other RT pipelines. The W2 `ShaderTableLayout::pack` helper still aligns every
  table **start** to 64 B; each hit-group record is 64 B, so the path-trace image is 256 B with
  starts at `base + 0` (raygen), `base + 64` (miss), `base + 128` (hit group 0 = opaque),
  `base + 192` (hit group 1 = cutout).
* `renderer/crates/rt/src/dxr/gpu.rs` adds `create_state_object_with_cutout`: the DXIL library
  exports `CutoutAnyHit` in addition to `PathTraceRayGen`/`ClosestHit`/`Miss`; a second
  `D3D12_HIT_GROUP_DESC` `CutoutHitGroup` references `AnyHitShaderImport = CutoutAnyHit` and the
  same `ClosestHitShaderImport = ClosestHit`. The original `HitGroup` stays closest-hit-only. Both
  hit groups and the AnyHit export are associated with the same shader config (24 B payload, 8 B
  attributes), global root signature and pipeline config. `MAX_TRACE_RECURSION` is unchanged (1):
  all secondary/shadow rays are still cast from the ray-generation shader, never from a hit shader.
* `PathTracePipeline::create` calls `build_parts_with_hit_groups(..., true)` and builds the four
  identifiers with `GetShaderIdentifier`, then `SbtPlan::build_hit_groups`. Every other RT pipeline
  still calls `build_parts` with one hit group (unchanged SBT bytes/layout).
* `path_trace::dispatch` already dispatches `sbt.layout.hit_group()` with its full
  `SizeInBytes`/`StrideInBytes`; the table now has two records. The root descriptor layout, `t11`
  atlas SRV, `b1` root constants, payload and 16-descriptor sets are unchanged.

## 3. Shader alpha test

`renderer/crates/shaders/hlsl/rt_path_trace.hlsl`:

* `RT_PATH_CUTOUT_ALPHA_CUTOFF = 0.5`. `CutoutAlphaPasses(instancePlusOne, primitiveIndex,
  barycentrics)` samples the hit-attribute UV exactly like the base-colour path (same
  `SampleHitAttributes` interpolation, top-left-origin UV, `AtlasTexelCoord`, mip-0
  `BlockAtlas.Load`), reads `.a`, saturates it and returns `alpha >= 0.5` (cutoff inclusive).
* `[shader("anyhit")] CutoutAnyHit(...)` calls `IgnoreHit()` when the test fails. It never runs for
  SOLID or TRANSLUCENT instances because they select hit group 0, which has no AnyHit shader, and
  SOLID/TRANSLUCENT BLAS geometry keeps `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`.
* **No `RAY_FLAG_FORCE_OPAQUE` remains on any `TraceRay` call** (primary main/water, reflection,
  exit, transmission, diffuse/specular bounce, and the shadow ray). That flag skips AnyHit shaders,
  so it would silently disable cutout on secondary and shadow rays. Opaque SOLID geometry is still
  treated as opaque by its BLAS flag and hit group; the shadow ray still uses
  `RAY_FLAG_SKIP_CLOSEST_HIT_SHADER`, so an accepted cutout hit leaves `payload.t = -1` (occluded)
  while a rejected hit continues to Miss, which writes `t = 0` (visible).
* **Fallback:** if no atlas SRV is bound (`HitAttributeInstanceCounts.z == 0`), the atlas has zero
  dimensions, or the hit attributes are absent/invalid, `CutoutAlphaPasses` returns true and the
  cutout hit stays opaque — the exact pre-P-020d behavior. There is no alpha to test without the
  atlas/sidecar; this is an explicit fallback, not a bypass of the test when data is present.
* The atlas SRV's `.rgb` sampling, manual sRGB EOTF, per-face tint, brightness/light-map
  attenuation, physical sky, RR albedo-free guide payload and NRC opt-in path are untouched. The
  cutout hit that survives AnyHit is shaded by the same `ClosestHit` and atlas albedo code.

## 4. Tests added (CPU-only)

* `scene::tests::cutout_classification_comes_from_the_section_layer_only` — layer ordinals 0/1/2,
  SOLID/CUTOUT/TRANSLUCENT classification, unknown layer not silently cutout.
* `accel::tests::cutout_sections_select_the_cutout_hit_group_and_non_opaque_blas_geometry` —
  opaque/cutout/water hit-group mapping, geometry flag mapping, 24-bit contribution placed in the
  instance descriptor bitfield without disturbing cull-disable/InstanceID/address.
* `accel::tests::blas_geometry_is_opaque_only_for_non_cutout_sections` — the built geometry desc
  carries OPAQUE for SOLID and NONE for CUTOUT.
* `accel::tests::instance_descriptors_are_64_byte_translated_identity_transforms` — updated to carry
  both hit groups and assert the contribution words.
* `dxr::rtpso::tests::the_path_trace_sbt_has_opaque_and_cutout_hit_group_records` — 256 B image,
  raygen/miss/hit-group starts at 0/64/128, second hit record at +192, 64 B alignment and stride.
* `dxr::rtpso::tests::the_cutout_exports_are_named_for_the_path_trace_state_object`.
* `path_trace::tests::cutout_alpha_cutoff_is_half_with_an_inclusive_boundary` — CPU mirror of the
  cutoff: 0.5 passes, the next float below fails, RGBA8 127/255 fails and 128/255 passes.
* `path_trace::tests::cutout_hit_group_and_anyhit_alpha_contract_is_pinned` — shader source tokens
  for the cutoff, AnyHit entry point, alpha read, IgnoreHit/exports, all seven TraceRay calls
  without FORCE_OPAQUE, shadow ray on Scene, plus Rust pipeline/accel/DXR source tokens.

## 5. GPU probe and what was not run

`renderer/crates/rt/tests/path_trace_gpu.rs` compiles (`--no-run`, offline). A new ignored leaf-card
probe, `path_trace_cutout_card_alpha_is_sampled_by_the_anyhit_group`, adds one CUTOUT card in front
of the SOLID box with a 2x2 RGBA8 atlas (white RGB; alpha 127/128 in one row, 0/255 in the other;
green per-face tint). It dispatches the same camera against the baseline SOLID+water scene and the
cutout scene with the atlas bound through a CPU-readable texture SRV mirror, then asserts per pixel
that: Texels at alpha 0/127 pass through and the four signals decode to the same guide as the
baseline; texels at alpha 128/255 hit the card and carry the green guide albedo (the CPU oracle maps
each primary ray to the card's UV and atlas alpha, and the test asserts both accept and reject pixel
counts are non-zero and validation/DRED are clean). This exercises the cutout hit group, the 127/128
cutoff boundary and primary pass-through.

The GPU probes were **not executed** in this slice: no GPU lease/client/launch/deploy was touched,
per the task constraint. The original ignored probe still passes `None` as the atlas (block-average
fallback). The new probe does not assert a numeric sun/local-shadow counter; the source-contract
test pins that the shadow `TraceRay` lost `FORCE_OPAQUE` and still uses `SKIP_CLOSEST_HIT_SHADER`.
A measured cutout shadow counter/DRED run remains leased-GPU work; the CPU/SBT/contract tests above
are the evidence available here. The host-side shader catalog entry list (`PATH_TRACE_ENTRY.names`)
still says `PathTraceRayGen, ClosestHit, Miss`; the newly exported `CutoutAnyHit` is added through
`dxr::gpu::create_state_object_with_cutout` and is not reflected in that out-of-scope catalog table.

Residual risks:

* AnyHit adds traversal cost only on CUTOUT instances; SOLID keeps the opaque fast path. The exact
  RDNA4 cost is unmeasured.
* Mip 0 nearest sampling means distant cutout leaves alias; alpha mip-filtering/alpha-to-coverage is
  future work.
* The cutout test runs on every main-Scene ray (primary, shadow, reflection, transmission,
  bounce). If an atlas is bound but stale/zero-dimension, the fallback keeps cutout opaque.
* The cutout hit group relies on `InstanceContributionToHitGroupIndex` being `1`; if another
  pipeline reuses the path-trace SBT layout it must add the second hit record. `PathTracePipeline`
  is the only caller of `build_parts_with_hit_groups(..., true)`.
