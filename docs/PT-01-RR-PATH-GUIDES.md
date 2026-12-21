# PT-01 / R-002 — path-primary Ray Regeneration guides

Date: 2026-12-21. Scope: opt-in `rt_path_trace=1` route only. No client launch, deploy, GPU test,
instance-config edit, Java handle change, or commit was made in this unit.

## Problem

The four-signal path-trace RR dispatch still handed FFX Ray Regeneration the shared raster
G-buffer views for normals/diffuse/specular albedo. Those views are derived from raster depth
and the rendered colour, so on the path-trace route they can disagree with the path primary
hit at silhouettes, cutout alpha edges, LabPBR normal/roughness changes, proxies and water.
The path raygen already wrote full-resolution primary guides at `u4`/`u5` (NRC bridge layout)
and `u6` (dedicated RGBA8 preview guide), but those layouts are not FFX's RR guide layouts.

## FFX RR guide contract verified from the SDK header

`native/third_party/fsr4/denoisers/include/ffx_denoiser.h` (FSDK 2.4) documents the resource
channels FFX reads:

| `FfxApiResource` | Required layout |
|---|---|
| `normals` | RG: octahedrally encoded normal in `[0,1]`; B: linear roughness; A: material type |
| `diffuseAlbedo` | RGB: diffuse albedo, `sqrt(Albedo)` software encoding by default |
| `specularAlbedo` | RGB: specular albedo, `sqrt(Albedo)` software encoding by default |
| `linearDepth` / `motionVectors` | Shared G-buffer views; the path raygen does not produce these |

`FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO` remains clear for the path-trace RR dispatch: both the
path-owned and shared-raster albedo guides are sqrt-encoded linear RGBA16F. The four RR signals
remain on AMD's albedo-free contract (see
[`PATH-TRACE-RR-ALBEDO-2026-12-20.md`](PATH-TRACE-RR-ALBEDO-2026-12-20.md)); nothing is folded
back into a signal or into `u6`.

## Implemented resources and formats

`rt_path_trace.hlsl` gains three RGBA16F UAVs alongside the existing outputs:

| UAV | Shader declaration | Layout written every raygen invocation |
|---|---|---|
| `u7` | `OutRRGuideNormal` | `RG` = `RRGuideOctEncode` of the resolved path-primary shading normal (unit, facing the camera ray); `B` = linear primary roughness; `A` = normalised material type |
| `u8` | `OutRRGuideDiffuse` | `RGB` = `sqrt(saturate(primary linear diffuse albedo))`; `A` = 1 |
| `u9` | `OutRRGuideSpecular` | `RGB` = `sqrt(saturate(primary specular F0.rgb))` **full RGB** (coloured LabPBR metal F0; water/glass/ice replicate the interface Fresnel F); `A` = 1. Same texture is the source of the optional preview copy `dx12RtPathTraceSpecularGuideCopy` |

The names use `RRGuide...` rather than sharing the NRC guide functions, so the existing
`u4` (`linear normal + covered alpha`), `u5` (`linear diffuse albedo + roughness`) and `u6`
(`RGBA8_UNORM diffuse albedo + covered/F0 byte`) layouts are unchanged. `u6` stays the only
guide the Java preview copies and re-applies; RR never reads `u4`, `u5` or `u6`.

`PathTracePipeline` in `renderer/crates/rt/src/rtpso.rs` now owns:

* `rr_guide_normal: Option<Texture>` (`u7`, RGBA16F),
* `rr_guide_diffuse: Option<Texture>` (`u8`, RGBA16F),
* `rr_guide_specular: Option<Texture>` (`u9`, RGBA16F),

created together with the existing three guides by `ensure_path_guides`. The six persistent
textures are created lazily on the first dispatch and recreated together only when one group is
missing or the render size changes. New textures are created before the old set is replaced;
no device wait is added. In-flight command lists keep their own resource references and every
descriptor ring set is rewritten for the current textures before its next dispatch.

Descriptor counts are pinned in `rtpso.rs` and the `redstone-rt` tests:

* `PATH_TRACE_SRV_COUNT = 14` (`t0..t13`, unchanged),
* `PATH_TRACE_RR_GUIDE_NORMAL_UAV = 7`, `..._DIFFUSE_UAV = 8`, `..._SPECULAR_UAV = 9`,
* `PATH_TRACE_UAV_COUNT = 10` (`u0..u9`),
* `PATH_TRACE_UAV_BASE = 14`, `PATH_TRACE_DESCRIPTORS = 24`.

`path_trace.rs` binds `u4..u9` in the same descriptor set, transitions all six guide textures
`UNORDERED_ACCESS -> SHADER_RESOURCE` on the same command list around the `DispatchRays`, and
leaves the four signal targets and their transitions unchanged. There is no new root constant,
root parameter, JNI export or ABI surface.

## Per-primary-hit guide semantics

* **Primary sky** (no opaque or water hit): `u7` is the shared G-buffer's neutral sky guide
  (`OctEncode((0,1,0)) = (0.5,1)`, roughness `1`, material type `0`), `u8 = (1,1,1,1)`, and
  `u9 = (sqrt(0.02), sqrt(0.02), sqrt(0.02), 1)`. `u4/u5/u6` still write the NRC zero sentinel.
  RR therefore sees the same neutral sky guide shape as the hybrid route; the albedo-free
  preview still treats primary sky by its direct alpha sentinel, not by `u8`.
* **Opaque terrain and dynamic proxy cubes**: `u7` uses the resolved primary normal after any
  LabPBR `_n` perturbation, the resolved linear roughness, and material type `0` for
  opaque/proxy terrain or `1/3` when the LabPBR material row carries the foliage/cutout flag
  (`FLAG_FOLIAGE`, the same bit the opt-in raster G-buffer uses). Proxies always stay type `0`.
  `u8` is `sqrt(primaryGuideAlbedo)` after metal removal; `u9` is `sqrt(f0.rgb)` full RGB
  (see the coloured-metal F0 note below; before that slice it was `sqrt(f0.x)` replicated).
* **Water, glass and ice primary hits**: `u7` uses the interface shading normal, the optical
  class's linear roughness, and material type `2/3`; `u8 = sqrt(1-F)` and `u9 = sqrt(F)` for the
  first-interface Fresnel split actually used by the primary transport (the same split as `u5`
  and `u6`).
* **Cutout alpha**: `CutoutAnyHit` and `CutoutAlphaPasses` are unchanged (cutoff 0.5, inclusive
  boundary, filtered atlas alpha). A rejected texel never commits a hit and the ray continues;
  an accepted texel commits the same hit attributes used by `ResolveHitSurface` and all three
  RR guide writes. Thus `u7..u9` describe exactly the hit whose direct/indirect signals were
  written, with the same foliage material type the accepted Atlas query implies.

The octa encoder is the same `SignNotZero`/`OctEncode` formula as `rt_gbuffer.hlsl`, so the
path guide and raster guide decode to the same normal in FFX. CPU mirrors in
`path_trace.rs` (`rr_guide_octa_encode`, `rr_guide_normal_texel`, `rr_guide_albedo`,
`rr_guide_sky_texels`, `RR_GUIDE_MATERIAL_*`, `RR_GUIDE_SKY_SPECULAR_F0`) pin the channel
mapping, sqrt transfer, material IDs and neutral sky values.

## Selection, fallback and command-list ordering

`Bridge::rt_dispatch_path_trace` in `renderer/crates/native/src/state.rs` runs the path raygen
first on the game's open command list, then immediately runs path-trace RR on that same list.

* The shared G-buffer guide slot is still required for `linearDepth` and `motionVectors` and
  remains the fallback for normals/diffuse/specular. The size filter now requires all five
  G-buffer guide textures to match `width x height` (previously only normals both axes and two
  widths were checked).
* After a successful path dispatch, the handoff asks `pipeline.path_rr_guides()` and passes a
  `PathPrimaryGuides` view into `PathTraceDenoiseInputs::path_guides` only when all three path
  guide textures exist at `width x height`.
* `redstone_ffx::rayregen::dispatch_path_trace` computes the common extent of the path trio and
  of the five shared G-buffer views and calls `choose_path_trace_guide_source`:
  1. path guides matching the render size -> `PathPrimary` for normals, diffuse and specular;
  2. otherwise raster guides matching the render size -> `RasterFallback` for all three;
  3. neither matching -> typed `FfxError::Argument` before any FFX call (the state path keeps the
     raw preview).
  Linear depth and motion always come from `inputs.guides` in both branches.
* No wait, copy or extra pass is introduced. Path guide textures are UAV-written, then
  ShaderRead-transitioned by the path dispatch before RR binds them. FFX keeps its own root
  signature/descriptor heap; `rebind_own_draw_state()` after the RR span and the writeback copies
  are untouched.
* If the path pipeline's guides are absent/not yet created or a resize has not yet been
  followed by a successful `ensure_path_guides`, `path_guides` is `None`/size-mismatched and the
  call binds the existing raster G-buffer views exactly as before. With `rt_path_trace=0` the
  native handoff is never entered and the hybrid RR route still uses its raster guides.

No Java file, `Dx12PathTracePass` preview path, `ffx/upscale/NRC` shader, LabPBR Java, bench or
script was changed. FSR4 upscaling, Frame Generation ordering and the dedicated preview guide
copy are untouched.

## Diagnostics

The path-trace RR dispatch records one-shot evidence when each source is first seen (bitmask
in `RayRegenRuntime`, so neither line repeats every frame):

```
[rt-denoise] path-trace RR guides=path-primary <w>x<h>: normals=u7 RGBA16F (octa RG|roughness B|normalised material A), diffuseAlbedo=u8 RGBA16F (sqrt RGB), specularAlbedo=u9 RGBA16F (sqrt RGB); depth/motion=shared G-buffer
[rt-denoise] path-trace RR guides=raster <w>x<h>: path-primary guides unavailable or size-mismatched; using shared G-buffer normals/diffuseAlbedo/specularAlbedo (depth/motion are always shared G-buffer)
```

Per-dispatch diagnostics counters are `rt.path_trace.rr_guides.path_primary` and
`rt.path_trace.rr_guides.raster`. The periodic
`[rt-denoise] path-trace 4-signal dispatch ok:` line now also includes `guides=path-primary` or
`guides=raster`. The existing `[rt-path-trace] path-primary guide textures ready:` line reports
the new RR trio creation as `new=true/false`.

## Tests and build evidence

* `renderer/crates/rt/src/path_trace.rs`:
  * `rr_primary_guide_channel_mapping_matches_the_ffx_layout` — octa normal round-trip against
    `gbuffer::octa_decode`, linear roughness B, material IDs `0/1/3/2/3`, sqrt albedo, clamped
    inputs, neutral sky texels and `sqrt(0.02)` specular.
  * `rr_path_primary_guides_are_pinned_across_shader_dispatch_native_and_ffx` — source-contract
    pins for `u7..u9` declarations, helper/encoder tokens, all three raygen exit branches
    (sky, water/glass, opaque/proxy end), unchanged four-signal writes, unchanged cutout
    AnyHit, descriptor constants, pipeline lifecycle/accessor, native handoff and FFX
    selection/evidence/counters.
  * existing descriptor pins in `hit_attribute_srv_and_shading_contract_is_pinned` extended to
    `PATH_TRACE_UAV_COUNT=10`, `PATH_TRACE_DESCRIPTORS=24` and RR registers `7/8/9`.
* `renderer/crates/rt/src/rtpso.rs`: descriptor-ring/root-table pins updated to 24 descriptors,
  10 UAVs and the three new register constants; guide reuse test remains the pure size rule.
* `renderer/crates/ffx/src/rayregen.rs`:
  * `path_trace_rr_guide_selection_prefers_path_primary_and_falls_back_to_raster` — pure
    selection/fallback rules for matching, missing and stale sizes, plus typed error when no
    guide set matches.
  * `path_trace_rr_guide_handoff_is_pinned_across_ffx_and_native` — pins the path override,
    shared depth/motion inputs, raster fallback, evidence strings, counters and no
    `NON_ENCODED_ALBEDO` in the dispatch body.
* `renderer/crates/rt/tests/path_trace_gpu.rs` (compile-checked, `#[ignore]` GPU probe, not run
  here): after the 64x64 path dispatch it reads back `path_rr_guides()`, checks RGBA16F and
  `width/height`, checks every covered pixel wrote the triad (`u7` ranges/material type, `u8`
  equals `sqrt(u5 rgb)` within half-float tolerance, `u9` ranges/alpha), and checks every sky
  pixel wrote the neutral G-buffer sky guide.
* Authoritative commands run (from `renderer/`, with `TEMP/TMP=renderer/target/tmp-test`):
  `cargo fmt --all`, `cargo test -p redstone-rt --lib --offline`,
  `cargo test -p redstone-ffx --lib --offline`, `cargo test -p redstone-shaders --offline`,
  `cargo test -p redstone-rt --test path_trace_gpu --no-run --offline`,
  `cargo check -p redstone-native --lib --offline`,
  `cargo test -p redstone-native --lib --offline`.

## Expected runtime effect (lead validation)

* With `rt_path_trace=1` and RR active, the native diagnostics should show
  `path-trace RR guides=path-primary` once shortly after the first successful path dispatch,
  and `rt.path_trace.rr_guides.path_primary` should track successful path RR frames.
* RR's normals/roughness/material and albedo guides should now align with path primary hits
  (LabPBR normal maps, block albedo/roughness, proxies and the dielectric interface) instead of
  the raster G-buffer's depth-derived/estimated guides. Expect fewer material/silhouette
  bleeding artifacts around path-resolved edges and water; the four-signal RGB values and the
  dedicated `u6` preview reapply are unchanged in contract.
* A raster line/counter is expected only before the path guide trio exists or if a guide-size
  mismatch forces fallback; with the normal same-list dispatch, the first successful path
  frame should already have the trio.

## Residual risk / not validated here

1. **No GPU or live-client run in this unit.** D3D12 root-table layout (`24` descriptors), the
   actual `u7..u9` UAV writes / FFX reads and the runtime image effect remain for the lead's GPU
   validation. The DXC build-time shader compile is covered by `redstone-shaders` build/tests, but
   no offscreen `DispatchRays` was executed.
2. **Coloured specular F0 — resolved for `u9` (2026-12-21).** The primary BRDF signals stay
   scalar-demodulated and albedo-free, but `u9` now carries the full resolved RGB F0
   `sqrt(saturate(f0.rgb))`, and the Java preview copies that same `u9` via
   `dx12RtPathTraceSpecularGuideCopy` to re-apply F0 per channel. The scalar `u6`/legacy F0 is
   the fallback. See [`PATH-TRACE-COLOURED-F0-2026-12-21.md`](PATH-TRACE-COLOURED-F0-2026-12-21.md).
   The Fresnel approximation itself is unchanged (no direction-dependent Schlick term).
3. **Material type is coarse.** Opaque/proxy = 0, LabPBR foliage/cutout flag = 1/3, translucent
   optical classes = 2/3. Proxy sub-kinds and LabPBR glass/ice are not separately represented,
   and non-foliage cutout geometry stays type 0.
4. **Sky uses neutral raster-style guides** to avoid FFX treating sky as an invalid surface.
   FFX's exact behaviour with these neutral guides on the path route is only source-reviewed
   here, not GPU-observed.
5. **Cost:** three extra full-resolution RGBA16F textures (24 B/pixel; ~21.1 MiB at 1280x720,
   ~47.5 MiB at 1920x1080) plus three extra UAV descriptors and three guide reads per RR
   dispatch; allocation happens only on first dispatch/resize. Cost versus the prior raster
   guide reads is unmeasured.
6. **Legacy in-band alpha fallback and preview** are untouched and keep their documented
   limitations; only the RR guide inputs and native handoff were changed.

## Runtime A/B control and result (2026-12-21, round 19)

`DX12_RR_PATH_GUIDES=0|false|off|no` forces the pre-PT-01 shared raster G-buffer guide trio for
the path-trace RR dispatch (depth/motion already shared); unset/any other value keeps the default
path-primary trio. The cached check is in `path_rr_guides_disabled()`; diagnostics show
`path-trace RR guides=path-primary` (default) vs `guides=raster` (forced control).

Lead ran both on DLL `1e9c0ebd81f87721e8f132f3a3fcc09c72b89bc04f65e73164853befea7138d7`
(max-quality all-on, timing off):

- raster control `fleet-rr-guides-raster`: 30.5 fps, masks 1.0; diag `guides=raster`.
- path guides `fleet-rr-guides-path`: 30.6 fps, masks 1.0; diag `guides=path-primary`.
- Captures differ modestly and without a brightness shift: full-image mean abs **0.9365/255**,
  p50 1, p95 3, p99 7, max 75, **17.2% pixels changed >2**, 79.7% >0. Wall mean abs 0.891
  (p99 5; luma mean 65.558 raster vs 65.573 path); grass 1.123 (p99 9; 94.389 vs 94.413); sky
  0.487 (p99 1; 205.701 vs 205.707); left foliage 0.521 (p99 5; 202.880 vs 202.899). Both
  captures look clean (no ghost/artifact); the difference is consistent with local denoise/
  guide changes rather than global exposure change. A perceptual quality win is not claimed —
  a motion/ghost-focused A/B would be needed to quantify the RR guide benefit. Evidence
  captures `docs/evidence/fleet-rr-guides-{raster,path}-20261221.png`.

## Coloured-metal F0 slice (2026-12-21)

`u9` now holds `rgb = sqrt(saturate(F0.rgb))` from the full `ResolveHitSurface` F0 instead of a
replicated scalar. LabPBR metal blocks build F0 from the block albedo (`LoadMaterial` /
`ApplyLabPbrTextures`), so gold/copper keep their tint in RR's `specularAlbedo` guide and in the
Java preview (which copies the same `u9` to `t8` via the additive export
`dx12RtPathTraceSpecularGuideCopy`). The four RR signals, `u6`, `u7`, `u8`, the descriptor counts
(`PATH_TRACE_UAV_COUNT=11`, `PATH_TRACE_DESCRIPTORS=26`, both unchanged since the emission slice)
and the RR albedo-free contract are unchanged. Exact
layout, ABI impact, tests and residual risk: `PATH-TRACE-COLOURED-F0-2026-12-21.md`. No GPU/live
validation was run in this slice.
