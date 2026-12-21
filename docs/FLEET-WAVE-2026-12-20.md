# Fleet wave — Redstone/path-trace backlog implementation (2026-12-20, later)

Nine focused fleet agents plus lead integration turned the audit backlog into working, tested code.
This is the honest status: what is live, what is verified at runtime, and what is still open.
Baseline before this wave: `3cc0603` (max-quality all-on, gate 32, DLL `fb063f…`). Live client is
left running on the final build, max-quality all-on profile.

## Landed and verified at runtime

| Item | What landed | Evidence / tests |
|---|---|---|
| **PT-05 path-trace sky** | `rt_path_trace.hlsl` replaces the two-colour gradient with a shared physical single-scattering atmosphere (Rayleigh/Mie 12×4 quadrature, multiple-scattering fill, sun disk/glow energy-anchored to NEE, twilight, night stars) for primary sky and every secondary lookup. CPU oracle + tests in `path_trace.rs`; `renderer/docs/SKY-ATMOSPHERE-PT-05.md`. | `redstone-rt` 162 passed; shader compiles via DXC; final max-quality capture/live screen clean with vanilla cloud geometry; sky still carrier-supplied where alpha=0. Cost not isolated (new fps range below). |
| **R-002 / F-011-A RR 1.2.1 albedo-free contract** | Four signals now emit demodulated direct/indirect diffuse and specular without first-bounce albedo/F0; scalar F0/diffuse guide packed into preserved direct-signal alpha bits and re-applied in `Dx12PathTracePass.COMPOSITE_PS` after RR/raw; indirect alpha carries first-continuation hit distance (0 = miss/no continuation); primary emission excluded (carrier fallback); primary sky preserved. `docs/PATH-TRACE-RR-ALBEDO-2026-12-20.md`. | `redstone-ffx` 133 passed, `redstone-rt` 162 passed, shader catalog pass, Java gradle pass; runtime max-quality path trace 57.5 fps with RR four-signal and clean capture; final build with attributes also clean. Remaining: RR still consumes raster-derived shared G-buffer guides; specular guide scalar F0; no coloured-metal vec3 F0 yet; no separate linear-HDR emission buffer. |
| **P-020b typed hit attributes** | Per-face sidecar built from decoded packed faces: 112 B/face (UV01/23, normalized lightmaps, brightness, RGB tint, geometric normal) + 16 B/instance first-face/count; uploaded per TLAS slot with same retire gate (`hit_attributes.rs`, `scene.rs`, `accel.rs`). Path-trace payload expanded 8→24 B (`instance+1`, primitive, barycentrics, t); 15 descriptor-set slots (t7–t10 attributes) + root constants counts; shader interpolates UV/brightness/lightmap/RGB/normal with parity corner map, uses geometric normal, RGB tint on diffuse albedo before RR guide packing, brightness/lightmap attenuation on primary direct terms; block-average lookup remains explicit fallback. | CPU tests for layout/barycentric parity/goldens/lifetime + descriptor/SRV/payload/shader contracts: `redstone-rt` 162, `redstone-shaders` 27+12+8. Runtime diag `[rt-hit-attr] uploaded: family=main instances=21 faces=7358 bytes=824096 recordStride=112 instanceStride=16`; final max-quality capture and live screen render clean with new pipeline. **Not yet: real atlas/LabPBR texture sampling (P-020c), alpha-cutout hits (P-020d), rotated-instance normal transforms.** |
| **P-021a proxies + materials** | Particle reflection fixed (`ParticleGroup` superclass field), bounded iteration, per-group failure isolated; live log reports `entities/particles/boxes` truthfully (primary-ray analytic AABB proxies only, not TLAS meshes/secondary rays). Word3 reserved slot now carries previous sampled AABB centre + valid flag (Java side; shader consumption not yet). Path-trace-only material table/grid gating fixed in `BlockMaterialLibrary`/`Dx12RtScene`, including grid backfill on gate transition and summary counts. | Java 86 tests (new `PathTraceEntityCaptureTest`, `BlockMaterialLibraryTest`, `Dx12RtSceneTest`). Live log: `entities=0 particles=32 boxes=32` (was particles=0 + proxy reflection warning); material grids upload for path trace; probe shows path-trace material sections. Still primary AABB proxies, not real entity/block-entity/held-item meshes (P-021b/c). |
| **F-010-A / F-011-C provider tuning APIs** | New `provider_tuning.rs` + API descriptors for FSR4 key-value config (5 keys) and RR denoiser key-value/default-query (7 keys), debug builders. Env opt-in overrides only (`DX12_FSR4_*`, `DX12_RR_*`); default no configure calls. RR queries all seven provider defaults after context creation and logs them. | `redstone-ffx` 133 passed. Runtime diag: `[rt-denoise] provider defaults (ffxQuery GetDefaultKeyValue): queried=7/7 failed=0 | cross-bilateral-normal-strength=1.000000; stability-bias=1.000000; max-radiance=65504; radiance-clip-std-k=50; gaussian-kernel-relaxation=0; …` and `tuning: off (no DX12_RR_* key overrides; provider defaults kept)`. FSR4 env override path not exercised in-world; no UI controls yet (F-014 open). |
| **X-030.1 material upload storm** | `MaterialStore` now maintains snapshots incrementally: table updates touch only tables, section grid updates patch only 4096 cells, insert/remove splice + rebuild only section hash; `rt.material.rebuild.cells` counter. `PathTracePipeline` uses persistent 3-slot material upload ring with per-slot retire fence (bounded 250 ms wait, never `device.wait_idle`), geometric growth, revision skip, zero-header fallback; `ringSlot/words/waitFence` logged; counters for uploads/ring waits. | `redstone-rt` 162 + new `material_store_cpu` (2) + `material_upload_ring_cpu` (4). Runtime diag shows ringSlot 0/1/2 rotation, `waitFence` small, no material drain/error lines; incremental vs full-rebuild oracle tests pass. Streaming still produces uploads per revision (expected) but no full-queue drains; GPU-time/fly-benchmark gain not yet measured. |
| **X-030.3 preview history copy removed** | `Dx12PathTracePass` now uses two RGBA16F ping-pong accumulator textures; composite renders into the non-history buffer, history samples the other only when pose-continuous; no `dx12CopyTextureToTexture` per frame; roles swap after tonemap and pose remembered for next frame; resize/invalidation safe. | Java 86 tests pass; final runtime captures/live screen render correctly with preview history active. Nominal copy traffic removed at 2560×1440: 2×2560×1440×8 B = 58,982,400 B/frame = 56.25 MiB/frame (~3.30 GiB/s at 60 rendered fps); measured GPU-time delta not isolated. |
| **X-033 frame-time/focus truth** | Bench rows now include `frameTimesMs{p50,p95,p99,max,count}` (2048-frame ring, nearest-rank), `fpsRendered`, `windowFocused`, `windowFocus{...}` from `Minecraft.isWindowActive()`, `fgEnabled`, `fgCaptureCaveat`. Existing fps/schema preserved. | New `Dx12BenchFrameTimeTest` 9 tests; final runtime row: fps 46.37, `frameTimesMs={p50:18.2083,p95:30.7817,p99:31.1362,max:31.1362,count:76}`, `windowFocused=true`, `fgEnabled=true`, explicit END_MAIN/FG caveat. Presentation cadence/GPU timestamps still open. |

Final runtime build: DLL `5d54269599e4adcb`, Java 86/86, Rust workspace tests pass. Max-quality smoke
`fleet-final2-live`: PASS criteria, `pathTrace=611/614`, `nrcPath=0/0` (see NRC below),
`reflections=0/0`, 46.4 rendered fps with p50 18.2 ms / p99 31.1 ms and FG uptime stats
`prepareOk` 100%, uplift ~1.83× while stationary. Earlier step on the same wave gave 57.5 fps
without attribute sampling and 55.1 with NRC off; run-to-run spread plus the new sky/attribute
cost puts the current native 1440p rendered range around 46–58 fps. Captures:
[bench/matrix-fleet-final2-live-path-trace-max-quality.png](../bench/matrix-fleet-final2-live-path-trace-max-quality.png)
and live [evidence/fleet-final-live-20261220.webp](evidence/fleet-final-live-20261220.webp).

**Hybrid/default no-regression check and bench LOD pin.** After the max-quality profile left
`lod_enabled=1, lod_distance=1024, lod_quality=2` in the factory instance config, factory smoke
fell to ~30–53 fps; the new `windowFocused` field showed `false` on the automated trials. Because
`scripts/bench.ps1` did not pin the LOD keys, a prior max-quality tune silently changed the smoke
scene. Lead added shipped-profile pins `lod_enabled=0, lod_distance=256, lod_quality=1` to
`scripts/bench.ps1`, the factory allowed-key list, and `Dx12BenchEntrypoint.applyOverrides`.
With LOD off and the window genuinely focused (`windowFocused=true`), direct hybrid smoke
`matrix-fleet-smoke-lod-off.jsonl` measured **103.9 rendered fps**, p50 **9.44 ms**, p99
**12.64 ms**, maskRaw 0.3130 (+~1.4%), maskResolved 0.3063 (+~1.5%) — no regression vs the
committed baseline within the 15% gate. Factory smoke `RUN-20261220-220316-532ec5` still reported
FAIL because its automated window was unfocused (`windowFocused=false` in its JSONL rows); the
new telemetry correctly invalidated those rows rather than claiming a performance regression.
Known presentation/foreground gate remains X-032.

## NRC ↔ path-trace bridge: implemented but opt-in, not default (honest)

Wave 1 implemented a real bridge (`nrc-bridge`): after a successful path dispatch, `tryNrc` runs,
native state hands the current path indirect-diffuse target to `dx12NrcFrame`, `NrcTraceSamples`
trains on that path signal instead of its own two-bounce approximation, and `NrcGiModulate` emits
`(prediction - path_indirect)*gain*mask*ramp`; Java `NRC_PATH_ADD_PS` adds it over the preview.
It ran in-world: `nrcPath=82/82`, diag showed `NRC path-trace bridge active` and training/inference
frames (`grid=2560x1440`). **However the first implementation visibly smeared geometry** at
`nrc_res_div=1, gain=100` and still showed artifacts at `res_div=2, gain=25`; with `rt_nrc=0`
the same build was clean. Root-cause hypothesis (documented in
[renderer/docs/NRC-PATH-BRIDGE-TUNING.md](../renderer/docs/NRC-PATH-BRIDGE-TUNING.md)): regressing
one stochastic path pixel per cell trained the network on noise; unmasked silhouette samples;
too-early ramp and too-large bound; one-sided positive-only composite.

`nrc-tune` then made the bridge conservative by construction: 3×3/5×5 filtered target with
sky/depth/outlier rejection; bilateral prediction/target blend; agreement factor
`(1 - |pred-tgt|/(tgt+0.05))²`; gain clamped; signed correction bounded to
`min(tgt*0.08+0.002, 0.05)`; 240 training-frame smoothstep × held-out drift/error confidence gate;
new per-cell `GridTarget` UAV (NRC_UAV_COUNT 16→17, shader +143 lines). Lead also fixed the
driver composite to accept the signed correction (`baseLin + gi.rgb * saturate(gi.a)`).

Because that revised bridge has not yet been proven visually clean in-world, `Dx12RtShadowDriver`
keeps it **off by default behind `DX12_NRC_PATH_BRIDGE=1`**. Default path trace logs
`rt_nrc effective=off on path-traced frames: experimental NRC bridge disabled by default
(DX12_NRC_PATH_BRIDGE=1 opts in; hybrid NRC is unaffected)` and `nrcPath=0/0`. Hybrid NRC remains
real and unchanged. Next step: in-world A/B with the conservative bridge (res_div 1/2, gain
1/25/100, 240+ training frames) checking no block artifacts, no mean lift vs NRC off, and held-out
error approaching drift error; only then consider default-on.
Lead ran that A/B with a 420-frame warmup (`max-quality-nrc-bridge-420`, env opt-in): the bridge
ran on every frame (`nrcPath=909/909`, 42.5 fps) but the capture still showed blocky ghost/smear
patches on the stone wall versus the clean `rt_nrc=0` control. The bridge therefore **remains
opt-in**, and the tuning note records that the next work is path-space normalization rather than
tighter bounds.

## Still open after this fleet wave

- **NRC bridge default-on acceptance** (above) and path-space retune if needed.
- **P-020c/P-020d**: capture real BakedQuad sidecar + stitched block atlas/LabPBR `_n`/`_s` maps and
  sample per-texel base/roughness/metal/emissive/alpha; alpha-cutout hits. Hit attributes now carry
  UV/lightmap/brightness/tint/normal, so this is the next direct slice.
- **P-021b/P-021c**: real dynamic TLAS mesh instances for entities/block entities/held items and
  particle quads; current boxes are still primary-ray analytic proxies (previous-centre word
  stored in Java but not consumed by shader).
- **P-022a/P-022b**: explicit optical-class sidecar + full dielectric transport; sky is real now,
  but cloud/moon/weather shared radiance and vec3 F0 are still open.
- **F-010/F-014**: wire FSR4 UI sharpness/RCAS and tuning keys to config/UI; surface RR defaults in
  status; further provider telemetry.
- **Bench/X-033**: presentation/focus/occlusion truth beyond window focus, GPU timestamp ring, and
  reliable FG-motion capture (present dump can show stale buffers while real window is clean).
- **X-030**: remaining G-buffer material range uploads, PSO/startup cost, RR writeback copies, etc.

## Commits / artifacts

Changes are integrated on `redstone-render` (this wave commit; previous baseline `3cc0603`).
New evidence: [evidence/fleet-final-live-20261220.webp](evidence/fleet-final-live-20261220.webp),
[evidence/fleet-final-max-quality-20261220.png](evidence/fleet-final-max-quality-20261220.png),
[evidence/fleet-max-quality-live-20261220.webp](evidence/fleet-max-quality-live-20261220.webp).
New notes: `renderer/docs/SKY-ATMOSPHERE-PT-05.md`, `renderer/docs/HIT-ATTRIBUTES.md`,
`renderer/docs/NRC-PATH-BRIDGE-TUNING.md`, `docs/PATH-TRACE-RR-ALBEDO-2026-12-20.md`.
Bench LOD pin follow-up commit on top of `325e116`.

**Final live state:** after the LOD-pin commit `4402d09`, the max-quality all-on profile (including
LOD maxed again) was relaunched with `fleet-final3-live`: DLL `5d54269599e4adcb`, 46.2 rendered fps
at 2560×1440 render/upscale, masks raw 1.0000/resolved 0.9950, capture clean; path trace + RR
four-signal + typed hit attributes + physical sky + FG gate 32 active, NRC default-off notice
present. Live screen:
[evidence/fleet-final3-live-20261220.webp](evidence/fleet-final3-live-20261220.webp).

## Goal round 1 continuation — real block-atlas sampling on path hits (P-020c base colour)

The next fleet unit (`atlas-sampling`) wired the real stitched Minecraft block atlas into the path
tracer, and lead verified it in-world.

- **Bridge:** Java resolves
  `Minecraft.getAtlasManager().getAtlasOrThrow(AtlasIds.BLOCKS).getTexture().textureView()`, checks
  it is a live `Dx12GpuTextureView`, and pushes its native view handle each frame via the new
  export `dx12RtPathTraceSetAtlasSrv(long)`. Native resolves `Object::TextureView` → SRV,
  copy-source CPU descriptor + backing texture size/format, and copies that descriptor into
  path-trace descriptor slot `t11`; root SRV count 12, UAV base 12, 16 descriptors/set, root b1
  `uint4` (main/water instance counts, atlas bound, hardware-linear flag). ABI manifest/signatures
  and `renderer/docs/ABI.md` regenerated (`gen_abi.py --check` OK, unaccounted=0).
- **Shader:** samples the 2048×2048 RGBA8_UNORM atlas (manual piecewise sRGB EOTF, Minecraft UVs
  top-left no V flip, mip-0 nearest/bilinear-free Load) at interpolated typed-hit UVs, multiplies
  by per-face RGB tint, and uses that as diffuse albedo for primary/shading and the RR first-bounce
  guide packing (albedo-free signal contract preserved). Block-average material table remains the
  explicit fallback when attributes/atlas are unavailable; roughness/F0/emission/metal still come
  from the block-average table.
- **Runtime evidence (DLL `6b65af14df1d0ead`, tag `fleet-atlas`):** `path-trace block atlas SRV
  bound: 2048x2048 mips=5 format=RGBA8_UNORM handle=0x6000002b3`; diag `[dx12-native] path-trace
  atlas SRV bound: handle=… size=2048x2048 format=28 hardware_linear=false (copied from the
  view-heap CPU mirror into path-trace t11)`; pathTrace=620/627, reflections=0/0, 45.0 rendered fps
  at native 2560×1440; masks raw 0.957/resolved 0.94 (changed because albedo is now per-texel).
  Capture [evidence/fleet-atlas-max-quality-20261220.png](evidence/fleet-atlas-max-quality-20261220.png)
  and live [evidence/fleet-atlas-live-20261220.webp](evidence/fleet-atlas-live-20261220.webp) show
  real crisp terrain/leaf/gravel textures on path-traced hits with sky/water intact.
- **Tests:** Rust workspace pass (`redstone-rt` 165, `redstone-ffx` 133, shaders 27+12+8), Java 86/86,
  ABI check OK; new docs `renderer/docs/P-020c-ATLAS.md`. Temporary bench capture
  `bench/nrc-bridge-baseline-off.webp` removed.
- **Limits still open:** atlas alpha is not yet honored (no CUTOUT alpha test; transparent texels
  shade solid), no mip chain/bilinear/anisotropic filtering, no LabPBR `_n`/`_s` per-texel
  normal/roughness/metal/emission sampling (P-020c remainder), no per-face optical-class sidecar
  beyond water-family geometric normals (P-022a).

### NRC bridge A/B after conservative retune

`bench/scenarios/max-quality-nrc-bridge-420.json` with `DX12_NRC_PATH_BRIDGE=1`, `nrc_res_div=1`,
`nrc_gain=100`, 420-frame warmup: bridge ran every frame (`nrcPath=909/909`, 42.5 fps) but the
capture (`bench/matrix-fleet-nrc-bridge-420-path-trace-nrc-bridge-420.png`) still showed blocky
ghost/smear patches on the stone wall versus the clean `rt_nrc=0` control. Bridge stays opt-in and
default-off; details in `renderer/docs/NRC-PATH-BRIDGE-TUNING.md`.

## Goal round 2 — P-020d alpha cutout + NRC normalized & default ON

Two more fleet units landed and both are live in the max-quality build (DLL `bbfafd7f0c89f2b5`,
commit below):

- **P-020d CUTOUT alpha hits**: `RtKey::is_cutout()` derives cutout classification from section
  layer (0 SOLID, 1 CUTOUT, 2 TRANSLUCENT); CUTOUT sections get SBT hit-group contribution 1 and
  geometry flag `NONE`, SOLID/TRANSLUCENT keep the opaque fast path. `dxr/rtpso`/`rtpso` add a
  `CutoutAnyHit` hit group and path-trace SBT grows to 256 B (raygen +0, miss +64, opaque +128,
  cutout +192; all 64 B aligned). New `CutoutAnyHit` in `rt_path_trace.hlsl` interpolates typed
  hit UV, samples `BlockAtlas.a`, and `IgnoreHit()` below cutoff 0.5 (inclusive ≥0.5); all seven
  TraceRay sites drop FORCE_OPAQUE so primary/shadow/reflection/transmission/bounce rays pass
  through cutout. Missing atlas/attributes keep the old opaque fallback. Runtime tag `fleet-cutout`:
  DLL `bbfafd7f`, pathTrace=592/598, 42.4 fps rendered, clean capture
  [evidence/fleet-cutout-max-quality-20261220.png](evidence/fleet-cutout-max-quality-20261220.png)
  with visibly open/holey leaf cards. Tests: `redstone-rt` 172, `redstone-ffx` 135, shaders 27+12+8+1,
  Java 86. Ignored GPU leaf-card probe compiled only; AnyHit perf cost not isolated; mip-0 nearest
  alpha.
- **F-013-A NRC normalized, clean A/B, default ON**: root cause found by `nrc-normalize` was the
  training-cell stride schedule leaving 7/8 columns (res_div=1) / half (res_div=2) of the grid
  untrained forever, plus a radiance-unit delta added into tonemapped display-linear colour.
  Fixed: coprime stride covering every cell in 1800 frames (res_div1) / 450 frames (res_div2),
  coverage-based ramp, and a dimensionless signed relative correction bounded to 4% of local
  display-linear value with agreement gate. Clean captures at res_div2 near-full ramp
  (`fleet-nrc-div2`, 39.3 fps, mean .3666) and res_div1 full ramp (`fleet-nrc-div1-full2`,
  1900-frame warmup, 34.9 fps, mean .3665) showed no smear. Bridge is now **default ON**; the
  final max-quality launch (`fleet-nrc-default-on`, no env) logged `NRC path-trace bridge active`
  and **`nrcPath=646/646`**, 36.3 rendered fps, pathTrace=646/654, reflections=0/0, masks raw
  .9570/resolved .9490, clean capture
  [evidence/fleet-nrc-default-on-max-quality-20261220.png](evidence/fleet-nrc-default-on-max-quality-20261220.png)
  and live [evidence/fleet-round2-live-20261220.webp](evidence/fleet-round2-live-20261220.webp).
  `DX12_NRC_PATH_BRIDGE=0` remains an opt-out; tooltips updated both languages. Full derivation
  in `renderer/docs/NRC-PATH-BRIDGE-TUNING.md`. Residual: NRC inputs still raster-depth normals and
  constant albedo/roughness; render cost ~14% in single-run A/B (42.4→36.3 at res_div1); longer
  motion A/B still recommended.

New docs: `renderer/docs/P-020d-CUTOUT.md`; new bench scenarios
`max-quality-nrc-bridge-div2.json`, `max-quality-nrc-bridge-div1-full.json`; NRC A/B captures in
`bench/matrix-fleet-nrc-normalized-*`, `matrix-fleet-nrc-div2-*`, `matrix-fleet-nrc-div1-full2-*`,
`matrix-fleet-nrc-default-on-*`.

## Goal round 3 — filtered atlas sampling + path-trace upload cache

- **P-020c trilinear atlas filtering (shader + CPU mirrors):** DXC confirmed hardware `ddx/ddy`
  are illegal in DXR `lib_6_3`, so `atlas-filtering` implemented explicit screen-space UV
  derivative estimates feeding the D3D Tex2D LOD formula. Primary hits project camera ray
  differentials through the surface tangent plane; secondary/AnyHit hits use a ray-cone footprint
  (`origin footprint + t*pixelAngle`) carried in the 24-byte payload's previously reserved word
  (`atlas_footprint`). `GetDimensions` supplies atlas size/mips; manual 2×2 bilinear at two mip
  levels, clamping each tap, per-tap piecewise sRGB decode before blending, alpha linear; top-left
  UV/no V flip preserved. The same filtered sample feeds base colour, RR guide albedo and the
  AnyHit cutout test (cutoff 0.5). CPU mirrors/tests for mip dims, LOD from derivatives/footprint,
  bilinear taps, trilinear weights, tangent/primary/camera-pixel-angle footprints, sRGB-vs-blend
  ordering and NaN/degenerate cases; ignored GPU probe oracle updated. Residual: isotropic only
  (no anisotropic filtering), density assumption 16 texels/block, AnyHit LOD approximate; not run
  under GPU validation/DRED.
- **X-030.7 path-trace light/entity upload cache:** `LightStore` carries a content revision;
  `LightGridKey` keys a reusable `LightGridCache` by revision + exact camera bits + grid layout.
  `build_grid` writes directly into final `[counts|indices]` layout (no temp 16 KiB + 384 KiB Vecs
  /join copy). `PathTracePipeline` keeps per-descriptor-set light/entity upload keys;
  `upload_lights_cached` / `upload_entity_boxes_cached` skip map/write when unchanged for that set
  (3 sets), entity boxes write directly into mapped buffer with zero-fill for shrink/empty, and
  zero-light path skips both maps with no rebuild/allocation. Native `rt_dispatch_path_trace` uses
  the reusable payload instead of `build_grid(...).cloned()` (~408 KiB clone + ~0.8 MB/frame
  scratch removed when lights>0; with lights=0 no light build/map). `SetEntityBoxes` bumps a
  revision only on sanitized data change. Counters added: `rt.lights.{rebuilds,uploads,uploaded_bytes,skipped,zero}`,
  `rt.entity_boxes.{uploads,uploaded_bytes,skipped}`. Tests: redstone-rt **184 passed** (incl.
  lights/cache/per-set tests), native check OK. Residual: exact camera bits mean moving camera
  still uploads each frame (no allocations, but no skip); radiance path call-site clone remains
  (outside scope); no in-world GPU timer measurement yet.
- **Runtime check `fleet-filter-perf`:** DLL `3fc3317ab1d443b0`, `pathTrace=710/716`,
  `nrcPath=710/710`, reflections 0/0, **33.0 rendered fps** at native 2560×1440 (down from 36.3
  with the pre-filter build in single-run A/B — trilinear taps + AnyHit cost included), masks raw
  .9800 / resolved .9440, clean capture
  [evidence/fleet-trilinear-perf-20261220.png](evidence/fleet-trilinear-perf-20261220.png) and live
  [evidence/fleet-round3-live-20261220.webp](evidence/fleet-round3-live-20261220.webp).

## Goal round 4 — primary dielectric transport/optical classes + provider tuning UI

- **P-022a explicit optical class + primary dielectric transport** (`optics-transport`):
  `BlockMaterialLibrary.OpticalClass` adds stable codes UNKNOWN=0, OPAQUE=1, WATER=2,
  FLOWING_WATER=3, GLASS=4, STAINED_GLASS=5, ICE=6, LEAVES_CUTOUT=7, classified from block keys
  and 26.4 fluid state; encoded in material flag bits 4..7 shared with native
  `materials.rs::OpticalClass` while preserving legacy glass (bit 2) and foliage (bit 3) bits.
  Layer-2 primary hits now select IOR/roughness/absorption/thickness per class (water 1.33/0.02,
  flowing 1.33/0.04, glass 1.50/0.06, stained/tinted 1.50/0.08, ice 1.31/0.16), use the real
  hit-attribute/BlockFaceNormal normal instead of hardcoded +Y, exact unpolarized Fresnel at
  entry/exit/TIR, GGX-perturbed reflection direction, a bounded ≤4 exit loop that follows TIR and
  rejects foreign-medium exits, and Beer-Lambert absorption across internal distance. The entry
  split still obeys the RR 1.2.1 albedo-free guide contract. Tests cover class matrix/flag packing,
  per-class optics, Fresnel/F0/grazing/TIR symmetry, energy conservation, exit validation and
  shader tokens. Limits: primary medium only (secondary rays still trace opaque TLAS), no
  non-TIR internal reflection, waterlogged/layered media and per-dye stained-glass absorption
  not modelled. Doc `renderer/docs/P-022a-OPTICS.md`.
- **F-010/F-011/F-014 provider tuning in config + own UI** (`ffx-tuning-ui`): 11 new single-float
  config keys stored as slider positions 0..101 (0 = provider default, no native override and no
  ffxConfigure call): FSR4 velocity factor, reactiveness scale, shading change scale, accumulation
  added/frame, min disocclusion accumulation; RR cross-bilateral normal strength, stability bias,
  max radiance, radiance clip std K, Gaussian kernel relaxation, disocclusion threshold. New
  "Provider Tuning (FSR 4 / Ray Regeneration)" section with en/zh labels and honest tooltips.
  New additive ABI v2 export `dx12FfxSetProviderTuning(int effect, int key, float value)`:
  effect 0 FSR4 / 1 RR, key = SDK enum ordinal, finite value validated/clamped, NaN clears,
  infinity/bad keys rejected and logged. Overrides are pushed from backend init/sliders, stored on
  both RR runtimes, and applied at next provider context creation
  (`tuning_requested`/`pending_next_context`/`applied_to_current_context` status fields);
  RR default queries still log 7/7. ABI regenerated; `gen_abi.py --check` OK (`java=202`,
  `exports=199`, `manifest=204`, `unaccounted=0`). Doc `renderer/docs/FFX-PROVIDER-TUNING.md`.
  Limits: not live-applied to an existing context; RR debug-view depth-bounds pair excluded;
  in-world provider acceptance/visual effect of overrides not yet measured (defaults exercised).
- **Runtime check `fleet-optics-ui`:** DLL `1c80e11b3f012507`; max-quality all-on:
  `pathTrace=731/737`, `nrcPath=731/731`, **34.1 rendered fps** at native 2560×1440, masks raw
  .9800/resolved .9430, clean capture
  [evidence/fleet-optics-ui-20261220.png](evidence/fleet-optics-ui-20261220.png) and live
  [evidence/fleet-round4-live-20261220.webp](evidence/fleet-round4-live-20261220.webp). Provider
  diag shows `provider defaults ... queried=7/7 failed=0 | ...` and `tuning: off` with no
  overrides configured — defaults safely preserved. Tests: `redstone-rt` **189**, `redstone-ffx`
  **139**, `redstone-native` 85 + 22 ignored, shaders 27+12+8+1, Java **95/95**, ABI check OK.

## Goal round 5 — async GPU timestamp ring (X-033 / INF-01 first slice) + automated focus attempt

- **GPU pass timing (`gpu-timestamps`)**: new `renderer/crates/gpu/src/timing.rs` adds
  `GpuPassTimers` — one `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap with **8 slots × 64 queries** and
  one 4096 B READBACK buffer; pass boundaries record `EndQuery(TIMESTAMP)` on the caller's open
  command list (no submit/wait); at submit one frame-end timestamp + one `ResolveQueryData` are
  recorded on the same list, then the normal single submission carries both. Reaping via
  `dx12GpuTimingPoll` checks fence `GetCompletedValue` non-blockingly, maps completed slots,
  pairs ticks, converts with the direct queue `GetTimestampFrequency`, and recycles slots only
  after copying; no `wait_idle`, no blocking `Fence::wait`, no `QueryHeap::read`. Off unless
  **`DX12_GPU_TIMING=1`** (strict env opt-in): disabled sessions allocate no heap/readback and only
  pay an Option check; Java never polls. Failed/closed-list/overflow/no-slot captures are dropped
  whole and counted; backwards ticks clamp to 0 and increment anomalies. New ABI v2 export
  `dx12GpuTimingPoll()` → String (`gpuTiming v1 …` lines); ABI regenerated, `gen_abi.py --check`
  OK (`java=203`, `exports=199`, `manifest=205`, `unaccounted=0`, additions=6).
- **Instrumented now:** `rt_shadow`/`rt_radiance`/`rt_reflections` (rt_dispatch),
  `path_trace`, `path_trace_rr`, `path_trace_rr_copy` (path_trace dispatch),
  `fsr_upscale`, and automatic whole-capture `full_us`. Still absent: world/raster, G-buffer,
  hand denoise, legacy RR, NRC/radiance cache, FG prepare, HUD/composite, blit/present,
  BLAS/TLAS builds, uploads. FG-generated frames run off the app queue and are absent by
  construction (documented in the row caveat).
- **Runtime test `fleet-gpu-timing` (DX12_GPU_TIMING=1, DLL `17639d645bb46de6`, max-quality all-on):**
  `gpuTimingEnabled=true`, frequency **100 MHz**, 76 frames, zero droppedNoSlot/Overflow/Abandoned/
  Empty, zero anomalies, pending 1 at row time. `gpuFrameMs`: count 76, mean **27.277 ms**, p50
  **26.578 ms**, p95 **33.219 ms**, max 36.571 ms. `gpuPassMs`: `path_trace` mean **10.271 ms**
  (p95 11.424, share 0.3765), `path_trace_rr` mean **6.749 ms** (p95 7.936, share 0.2474),
  `path_trace_rr_copy` mean 0.161 ms, `fsr_upscale` mean 0.663 ms. Row fps **35.5** at native
  2560×1440; pathTrace/nrcPath active; clean capture
  [evidence/fleet-gpu-timing-20261220.png](evidence/fleet-gpu-timing-20261220.png).
- **Default-off row check `fleet-round5-live`:** no env → `gpuTimingEnabled=false`,
  `gpuPassMs=null`, meta `{requested:false,nativeEnabled:false,frequencyHz:0,windowFrames:0,...}`,
  **35.6 rendered fps**, clean live capture
  [evidence/fleet-round5-live-20261220.webp](evidence/fleet-round5-live-20261220.webp) — timing
  off adds no recorded work.
- **Automated factory smoke focus attempt** (`b25e1f3`): `Dx12BenchEntrypoint` now reflects
  Minecraft 26.4 `Window.handle` and calls `SDLVideo.SDL_ShowWindow`/`SDL_RaiseWindow` at most
  twice a second while its own window is unfocused. Factory run `RUN-20261220-225536-5d64a5`:
  trial a1 logged `window raise requested handle=… shown=true raised=true focusNow=false`,
  stayed unfocused at 42.2 fps; trial a2 was **windowFocused=true for all 75 frames** yet measured
  only **33.1 fps** (p50 30.06 ms) under current desktop load and still failed the FPS gate.
  A direct focused hybrid smoke on the same build measured **58.1 fps** (focus true, LOD off),
  down from the earlier 103.9 fps measurement on the same profile; the focused default path
  remains below the committed fps gate in the current environment. The raise is retained as a
  necessary but not sufficient foreground step; X-032 occlusion/performance validity remains
  open and automated factory smoke is not yet passing.
- **Tests round 5:** redstone-gpu **271 passed** (12 new timing tests) + 6 ignored; redstone-native
  85 + 22 ignored; Rust workspace green; Java **104/104** (9 new GPU timing row/percentile tests);
  ABI check and `--check-regen` OK. Doc `renderer/docs/GPU-TIMESTAMPS.md`.

## Goal round 6 — expanded GPU pass coverage and first-class `-GpuTiming` switch

`gpu-timing-coverage` extended the X-033 timestamp ring without changing the ABI: eight new
`GpuPass` variants/labels joined the original seven with their ordinals preserved —
`gbuffer` (around `gbuffer.frame`), `rt_denoise` (around `rayregen.dispatch_live`, legacy and RR;
recreate wait_idle outside), `hand_denoise`, `nrc_update` (around `radiance_cache.record_frame`),
`present_blit` (FSR output copy/scaled blit or non-FSR blit), `hud_composite`
(`blit::record_hud_composite`), `fg_prepare` (app-queue `framegen.prepare` only; generated frames
stay absent), and `rt_build` (BLAS/TLAS recording batch; near-zero span when nothing pending).
No new span nests inside another; query budget contract is now 15 labels → 2 spans each + frame-end
= 61 ≤ 64; repeated labels beyond budget still drop the whole capture, counted not waited.
`scripts/bench.ps1` adds **`-GpuTiming`**, which sets `DX12_GPU_TIMING=1` before deploy/launch and
logs `gpu timing: on (…)`; without the switch it clears any inherited `DX12_GPU_TIMING` from the
bench client environment (`gpu timing: off (…)`). Dry runs verified both.

**Runtime check `fleet-gpu-timing2` (`-GpuTiming`, DLL `5e6f90ebb121873d`, max-quality all-on):**
`gpuTimingEnabled=true`, 100 MHz, 76 frames, dropped 0/0/0/0, anomalies 0, pending 1. `gpuFrameMs`
count 76, mean **27.443 ms**, p50 26.948, p95 32.001, max 35.322; rendered **35.5 fps** at native
2560×1440. Newly observed spans (ms):

| label | count | mean | p95 | max | share |
|---|---:|---:|---:|---:|---:|
| path_trace | 76 | 10.385 | 11.185 | 11.860 | 37.8% |
| nrc_update | 76 | **8.824** | 11.483 | 13.287 | **32.2%** |
| path_trace_rr | 76 | 6.717 | 7.628 | 8.200 | 24.5% |
| fsr_upscale | 76 | 0.658 | 0.803 | 0.918 | 2.4% |
| gbuffer | 76 | 0.174 | 0.209 | 0.242 | 0.6% |
| path_trace_rr_copy | 76 | 0.162 | 0.168 | 0.171 | 0.6% |
| fg_prepare | 76 | 0.102 | 0.109 | 0.116 | 0.4% |
| present_blit | 76 | 0.016 | 0.020 | 0.022 | 0.1% |
| rt_build | 76 | 0.000 | 0.000 | 0.000 | 0% (no pending build batch) |

`rt_shadow`/`rt_radiance`/`rt_reflections` were not recorded on this path-traced route (the path
trace owns indirect lighting; legacy radiance not dispatched); `rt_denoise`, `hand_denoise`,
`hud_composite` were absent on this capture (path-trace RR route / FG callback owns HUD). The big
new insight: **NRC update is now ~8.8 ms mean / 32% share**, the second-largest cost after the
path trace itself. Clean capture [evidence/fleet-gpu-timing2-20261220.png](evidence/fleet-gpu-timing2-20261220.png).
Default-off launch `fleet-round6-live` printed `gpu timing: off (DX12_GPU_TIMING cleared from the
bench client environment)`, row `gpuTimingEnabled=false`, `gpuPassMs=null`,
`gpuTiming.requested=false`, **35.0 rendered fps**, clean live capture
[evidence/fleet-round6-live-20261220.webp](evidence/fleet-round6-live-20261220.webp); live client
left running max-quality all-on with timing off.

Limits still open: world/raster main pass is Java-driven generic draw/pass calls with no pass name
and would double-count if wrapped around instrumented passes; `DX12_RT_SURFACE_CLASS`, FSR MV/depth
capture, resource uploads, fallback clears, FFX generated frames/present-callback HUD draws and
other queues/helper lists remain absent. No debug-layer run, timing-on overhead A/B or determinism
run yet. Tests: `redstone-gpu` **272**, `redstone-native` **86** (+22 ignored), Rust workspace
green, Java unchanged **104/104**; docs `renderer/docs/GPU-TIMESTAMPS.md` updated.

## Goal round 7 — NRC bridge update cost reduced (GPU-timed)

Following round 6's discovery that `nrc_update` was 8.824 ms mean / 32.2% of the frame,
`nrc-update-perf` optimized the bridge compute without changing the corrected formula, units,
training stride, coverage ramp, target filtering rules or 4% bound:

1. **Warp-aggregated inference-slot allocation** in `NrcEmitGrid`: replaced ~3.69M same-address
   `InterlockedAdd(Counters[0],1,slot)` with one atomic per wave (`waveBase`) +
   `WavePrefixCountBits` / `WaveReadLaneAt`; records stay packed `[0,count)` and `PredIn` writes
   become contiguous. Counter contract unchanged.
2. **No shadow ray per grid cell in bridge view**: `GridVis` is unused by the path correction, so
   `SunVisibility` is skipped when bridge active/debug view 0; hybrid/debug keep tracing it.
3. **Hybrid-only stages skipped in bridge view**: `NrcGiCalib` and `NrcCopyPredictions` do not run
   while bridge active; first hybrid frame re-runs calibration/copy (route change resets cache).
   Hybrid calibration diagnostic fields are stale while bridge is active.
4. **Closed-gate deferred targets**: when ramp×confidence ≤ 0 at debug view 0, `NrcEmitGrid`
   skips whole-grid `PathBridgeCellTarget`; `NrcGiModulate` writes `(0,0,0,1)` early and
   `NrcTraceSamples` filters only its ≤H+T hold-out/training cells (same filter/acceptance/drift
   values); open-gate frames still filter the full grid exactly as before.
5. **Single SceneColor load/gamma decode** in the bridge branch; formula/constants unchanged.
6. Host `bridge_stage_plan` mirrors the shader predicate; periodic evidence line appends
   `bridgeGate= targets=<full-grid|sampled-only> calib=<0|1> predCopy=<0|1>`.

**GPU-timed runtime check `fleet-nrc-update-perf` (`-GpuTiming`, DLL `9dad4fb4c08ceceb`, max-quality
all-on, 76 captures):** zero drops/anomalies, pending 1, **36.9 fps** (up from 35.5).

| metric | round 6 | round 7 | delta |
|---|---:|---:|---:|
| gpuFrame mean | 27.443 ms | **26.157 ms** | −1.286 ms (−4.7%) |
| gpuFrame p95 | 32.001 ms | **30.097 ms** | −1.904 ms |
| nrc_update mean | 8.824 ms | **7.598 ms** | **−1.226 ms (−13.9%)** |
| nrc_update p95 | 11.483 ms | **9.804 ms** | −1.679 ms (−14.6%) |
| nrc_update max | 13.287 ms | **11.307 ms** | −1.980 ms |
| nrc_update share | 32.2% | 29.0% | −3.2 pp |

`path_trace` 10.365 ms (39.6%), `path_trace_rr` 6.681 ms (25.5%), `fsr_upscale` 0.657,
`gbuffer` 0.172, `rr_copy` 0.162, `fg_prepare` 0.103, `present_blit` 0.016, `rt_build` 0.008.
Clean capture [evidence/fleet-nrc-update-perf-20261220.png](evidence/fleet-nrc-update-perf-20261220.png);
bridge ran all frames (`nrcPath=755/755`), evidence line showed `bridgeGate=0.0000
targets=full-grid calib=0 predCopy=0` during the short benchmark captures (ramp early; the full-gate
clean A/B from round 2 remains the prior visual proof; this run did not repeat an open-gate A/B).
Default-off live launch `fleet-round7-live` (DLL `9dad4fb4…`, timing off) measured **36.5 rendered
fps**, clean live view [evidence/fleet-round7-live-20261220.webp](evidence/fleet-round7-live-20261220.webp);
live client left running max-quality all-on with config aligned.

Tests: `redstone-ffx` **140**, shaders **27+12+8+1** (NRC DXIL sizes/pins updated: NrcEmitGrid
12752 B, NrcTraceSamples 16572 B, NrcGiModulate 15836 B; SOURCE_SHA c9cfa45d…), Rust workspace green
(a single redstone-diag temp-file collision occurred in a shared workspace run and passed in
isolation plus a clean full rerun), native check OK. Residual: inference/training still every frame;
if further cost is provider-side the next step is sample/grid reduction; Debug views keep full
path. Doc `renderer/docs/NRC-PATH-BRIDGE-TUNING.md` updated.

### Round-8 follow-up: full-coverage run + confidence audit

Lead re-ran the 1900-frame full-coverage NRC scenario on the optimized DLL (`9dad4fb4c08ceceb`,
default bridge on, `-GpuTiming`): **37.1 fps**, `gpuFrame` mean 26.247 ms/p95 26.395, `nrc_update`
mean **7.382 ms** (p95 7.453, max 7.464, share 28.1%), `path_trace` 10.626, `path_trace_rr` 6.645,
zero drops/anomalies; captured image visually clean
(`bench/matrix-fleet-nrc-fullgate-opt-path-trace-nrc-bridge-div1-full.png`). **Important honesty
correction:** the new `bridgeGate` field (ramp × confidence) showed max **0.0079** at frame 1740
and 0.0000–0.0004 later; held-out relL1 (~0.25–0.69) is much larger than drift noise
(~0.26–0.33), so confidence=(noise/error)² is ~0.008 or less. The effective correction is
therefore at most ~0.03% of display value — the bridge is mechanically active (trains/infers/
composites every frame) but its visual correction is currently nearly suppressed by the
confidence gate. Prior "full-ramp clean" A/Bs were ramp-full, not confidence-full. Next NRC work
is improving input/target agreement (path-primary normals/guides, albedo-free target alignment)
before opening the gate, not simply relaxing it. Also that long run's row reported maskRaw
0.0000/maskResolved absent while the PNG was clean; mask telemetry on long FG/timing runs is
suspect. Full audit added to `renderer/docs/NRC-PATH-BRIDGE-TUNING.md`.

## Goal round 8 — per-texel LabPBR `_s`/`_n` sidecar atlases (P-020c remainder)

`labpbr-sidecars` wired real LabPBR resource-pack sidecar maps into path-traced hits, with the
vanilla block-average table unchanged as fallback:

- **Java capture/bridge:** new `LabPbrAtlas` + `LabPbrAtlasLoader` iterate the stitched
  `TextureAtlas` sprites (reflectively reading sprite origin/name/contents; resource-list
  fallback), resolve same-sprite `_s.png` / `_n.png` resources, decode pixels and place them into
  two atlas-aligned 2048×2048 RGBA8 buffers (nearest scaling when sprite sizes differ; neutral
  fill for missing sprites; cached by atlas/reload identity). New ABI v2 export
  `dx12RtPathTraceSetLabPbrAtlases(int width, int height, byte[] specular, byte[] normal)`
  sends the packed buffers only when rebuilt; empty = absent. ABI regenerated; `gen_abi.py --check`
  OK (`java=204`, `exports=199`, `manifest=206`, `additions=7`, `unaccounted=0`).
- **Native/RT:** pending bytes uploaded once on the next path-trace dispatch as RGBA8_UNORM
  texture via upload buffer + `copy_buffer_to_texture`; descriptors now bind **t12 `_s`** and
  **t13 `_n`** (SRVs 12→14, UAV base 14, 18 descriptors/set, still 3 sets) plus root parameter 4
  `b2 LabPbrAtlasFlags uint4` (bit0 `_s`, bit1 `_n`). Both absent clears flags, binds NULL SRVs
  and preserves the exact block-average fallback. Expected logs: Java `path-trace LabPBR sidecar
  atlases: sprites=… labpbr_s=… labpbr_n=… flags=…` and native `[dx12-native] path-trace LabPBR
  sidecar atlases bound: generation=… size=… specular=… normal=… (t12/t13, RGBA8_UNORM uploaded
  once; block-average fallback when absent)`.
- **LabPBR 1.3 semantics (Java, Rust mirror and shader agree):** `_s`.R smoothness →
  `roughness=clamp((1−R/255)²,0.04,1)`; `_s`.G 0..229 → dielectric `F0=G/255*0.08`, 230..255 →
  metal (F0=albedo, diffuse×0; custom-metal approximation, no N,K tables); `_s`.B porosity/SSS
  and `_n`.B AO/`_n`.A height decoded/carried but not shaded; `_s`.A emissive 0..254 linear
  (255 = ignored) with emission = albedo × emissive × 4.0; `_n`.RG DirectX Y-down tangent normal
  with z reconstructed, bounded 35% blend onto a box-projected frame from the geometric normal
  only if the result stays above dot 0.05. Neutral fill `_s=(42,128,0,0)`,
  `_n=(128,128,255,255)`. Sidecars use the same explicit-footprint trilinear sampler as t11 (no
  sRGB decode); applied after block-average load + atlas albedo on primary opaque, water/glass
  reflection/transmission exits and secondary bounces; RR guide packing uses the resulting
  per-texel albedo/F0; optical-class IOR/TIR/absorption logic unchanged.
- **Runtime check on vanilla pack `fleet-labpbr` (DLL `3ee84fadcf8437cc`):** Java summary
  `labpbr_n=0 labpbr_s=0`; native diag `path-trace LabPBR sidecar atlases bound: generation=1
  size=0x0 specular=absent normal=absent (t12/t13, RGBA8_UNORM uploaded once; block-average
  fallback when absent)`; `pathTrace=657/660`, `nrcPath=656/656`, **37.9 rendered fps** at native
  2560×1440, clean capture [evidence/fleet-labpbr-20261220.png](evidence/fleet-labpbr-20261220.png)
  and live [evidence/fleet-round8-live-20261220.webp](evidence/fleet-round8-live-20261220.webp).
  The row again reported maskRaw 0.0000/maskResolved absent while the PNG was visually clean —
  mask telemetry on these unfocused runs is suspect (documented above), not an image regression.
- **Tests:** `redstone-rt` **190**, `redstone-ffx` 140, `redstone-native` 86 (+22 ignored), shaders
  27+12+8+1, Java **110/110** (6 new LabPbrAtlasTest), `gen_abi.py --check` OK. New ignored GPU
  probe `path_trace_labpbr_sidecars_override_the_block_average_material` compiled only.
- **Honest limits:** the factory/user packs currently have **no LabPBR `_s`/`_n` files**, so only
  the absent/fallback runtime path was exercised in-world; per-texel shading, texture upload/SRV
  binding and normal mapping need a real LabPBR pack plus a GPU lease/visual A/B. Predefined
  metals approximate F0 as albedo; porosity/SSS/AO/height are carried but unshaded; tangent frame
  ignores per-face UV rotation/mirroring; missing sprites get neutral defaults in a LabPBR pack;
  upload buffers are retained with textures on reload (no explicit retire fence, reload-time
  only). Doc `renderer/docs/P-020c-LABPBR.md`.

## Goal round 9 — entity/particle proxy cubes are now real TLAS geometry + live provider-override validation

### P-021b/c first real TLAS mesh slice (`entity-tlas-meshes`)

- `AccelScene` lazily builds one reusable **unit-cube BLAS** (24 verts, 36 indices, 12 tris,
  `GEOMETRY_FLAG_OPAQUE`, PREFER_FAST_TRACE, 5,820 B on this run) and keeps it for the scene
  lifetime. On main-TLAS rebuild, terrain instances are followed by **one instance per valid
  captured box** with `cube_instance_transform(min,max)` scale+translate mapping `[0,1]³` onto the
  AABB, shared cube BLAS address, `InstanceContributionToHitGroupIndex=0` (opaque SBT), mask 0xFF,
  cull-disable. Boxes are refreshed from the existing entity/particle capture; `set_entity_proxies`
  skips equal revisions, rebuilds only on bounds/kind/colour/emission changes (word3-only previous
  centre updates cause no rebuild), drops invalid boxes, and expires boxes after 90 build calls
  without keep-alive. Main TLAS can rebuild when moving particles/entities change boxes (cost not
  yet isolated).
- **Hit attributes:** each proxy adds one tagged instance-table entry (`HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`
  0x59585250 `PRXY`) + six 112 B proxy face records: flat colour, emission, thickness (min extent),
  kind, world-axis cube face normal, lightmap/brightness 1.0. No new descriptor/root constant.
  `SampleHitAttributes` detects the proxy (never water family); `ResolveHitSurface` branches to
  `ResolveProxySurface` (flat tint, roughness 0.62/particle 0.80/thin<0.25→0.90, F0 0.04,
  emission=albedo·emission·4.0 at indirect bounce vertices only); terrain chain unchanged; RR
  primary signals stay albedo-free and flat colour flows through the first-bounce diffuse guide.
- **Shader:** removed analytic `IntersectEntityBoxes`; proxies are in the main TLAS and are now
  hit by primary, NEE sun/block-light shadows, GI bounces, water reflections and transmission
  rays. t6 entity box buffer remains only as the diagnostic mirror. GPU probe updated (compiled
  only; not run).
- **Runtime check `fleet-tlas-proxies` (DLL `63eaad33c7497d70`, max-quality all-on):** diag
  `[rt-path-trace] entity proxy cube BLAS built: faces=6 tris=12 verts=24 blasBytes=5820`;
  `TLAS entity proxy instances: proxies=32 terrainInstances=1234 totalInstances=1266 tlasSlot=1
  proxyTris=384 hitGroup=opaque`. Java log truthfully reports `entities=0 particles=32 boxes=32
  (TLAS proxy cubes … traced for primary/shadow/GI/reflection/transmission rays … still AABB proxy
  cubes only: no skinned entity/player models, no block-entity/item/held-item meshes, no textured
  quads or UV/atlas sampling; particle/kind emission is indirect-bounce only …)`. `pathTrace=747/752`,
  `nrcPath=747/747`, **34.6 rendered fps** at native 2560×1440, masks raw 1.0000/resolved 1.0000,
  clean capture [evidence/fleet-tlas-proxies-20261220.png](evidence/fleet-tlas-proxies-20261220.png)
  and live [evidence/fleet-round9-live-20261220.webp](evidence/fleet-round9-live-20261220.webp).
  Fps vs the prior 37.9 run is lower in single-run data (dynamic proxy TLAS rebuild + proxy shading
  suspected; not isolated with GPU timers yet).
- **Tests:** redstone-rt **199**, redstone-ffx 140, native 86 (+22 ignored), shaders 27+12+8+1,
  Java **110/110**, Rust workspace green. New doc `renderer/docs/P-021b-TLAS-PROXIES.md`.
  Limitations: still AABB proxy cubes (no skinned/block-entity/held-item meshes or textured quads);
  emission only indirect bounce; proxies refresh one frame after movement; expired only after 90
  builds when path trace is disabled; ignored GPU proxy-scene probe unexecuted; TLAS rebuild cost
  unmeasured; stale “analytic primary-only” wording remains in some non-authoritative docs/status
  histories.

### F-010/F-011 live provider override validation (lead)

On the same installed build before the TLAS run, set `rr_stability_bias=75` and
`fsr4_reactiveness_scale=40` in the factory config (slider positions 0..101; 0=default) and ran
max-quality `fleet-tuning-live`: **37.0 rendered fps**, masks raw/resolved 1.0000, PASS. Native
evidence:

- `[rt-denoise] tuning requested (applies when the provider context is next created):
  stability-bias=0.740000`; after context creation `[rt-denoise] tuning applied: attempted=1
  applied=1 failed=0 | stability-bias=OK`; provider defaults still log stability-bias=1.000000.
- `[dx12-fsr] tuning requested (applies when the provider context is next created):
  reactiveness-scale=390000.000000`; `[dx12-fsr] tuning applied: attempted=1 applied=1 failed=0 |
  reactiveness-scale=OK`.
- Java header printed `tuning_requested=stability-bias=0.740000 pending_next_context=1
  applied_to_current_context=(no context)` before init.

Both providers accepted the overrides (`applied=1 failed=0`); this proves delivery/acceptance, not
a visual-quality tuning win. Override keys were then removed from the config so the final live
client runs provider defaults; remaining FSR4/sharpness/RCAS and full slider combination A/Bs are
still open. Capture artifact `bench/matrix-fleet-tuning-live-path-trace-max-quality.png`.

## Goal round 10 — real FSR4 sharpening wired + TLAS proxy rebuild cost measured

### FSR4 sharpening (`fsr4-sharpness`) — live-verified

- SDK `ffx_upscale.h` (4.1.2): `sharpness` is **0..1** per-dispatch field (`enableSharpening`
  bool), not an `ffxConfigure` key. Java `upscale_sharpness` 0..100 → existing
  `dx12SetUpscaleParams(mode, sharpness/100)` → native clamps 0..1 →
  `enable_sharpening = value > 0`, `sharpness = value`; 0/negative/NaN neutral, +inf clamps to 1.
  No ABI change, no context recreate, no wait: fields apply on the **next FSR4 dispatch**.
  `dx12Fsr4SetConfig` still changes only enabled/quality and does not clobber sharpening.
- Legacy CAS remains fallback-only with unchanged predicate (`mode==1 && sharpness>0`); FSR4 output
  still bypasses CAS. `upscale_mode` does not gate FSR4 sharpening; same slider drives it.
- Logs/status added: `[dx12-fsr] sharpness changed: sharpen=1 sharpness=0.35 (source=
  dx12SetUpscaleParams; ffxDispatchDescUpscale fields; applies=next FSR4 dispatch;
  context_recreate=0; legacy CAS fallback predicate unchanged)`; context creation and dispatch
  evidence include `sharpen=<0|1> sharpness=<0.00>`; `dx12GetFsr4Status` appends sharpening state.
- **Runtime `fleet-fsr4-sharpness` (DLL `0fc8eda7c9d44e51858fd5b6510847d6dbe671cca61cb7b3dd2742854cf0486d`,
  max-quality with `upscale_sharpness=100`):** diag shows sharpness changed
  `sharpen=1 sharpness=1.00 … applies=next FSR4 dispatch; context_recreate=0`; creating context
  `quality=NativeAA(0) sharpen=1 sharpness=1.00`; blit-path dispatch ok #600
  `sharpen=1 sharpness=1.00` — **33.5 rendered fps**, masks raw/resolved 1.0000, clean capture
  [evidence/fleet-fsr4-sharpness-20261220.png](evidence/fleet-fsr4-sharpness-20261220.png) and live
  [evidence/fleet-round10-live-20261220.webp](evidence/fleet-round10-live-20261220.webp).
- **Owner-gated default caveat:** `Dx12Config.upscaleSharpness` initializer/load fallback is
  **60**, not 0. The slider was previously inert for FSR4; now a fresh config or one omitting
  `upscale_sharpness` will drive FSR4 sharpening at 0.60. We did not change the owner-gated
  default; explicit `upscale_sharpness=0` is fully neutral. Decision needed whether shipped
  default should stay 60 (now meaningful) or be 0. Visual edge-energy A/B not yet quantified;
  acceptance proven by context creation + dispatch ok with nonzero sharpening. Tests: redstone-ffx
  **143**, native 86 (+22 ignored), Java **110/110**. Doc `renderer/docs/FSR4-SHARPNESS.md`.

### TLAS proxy rebuild cost measured (`fleet-tlas-proxy-timing`, DLL `63eaad33`)

With entity/particle proxy cubes in the main TLAS, `-GpuTiming` max-quality run (75 captures,
zero anomalies/drops) measured `rt_build` mean **0.107 ms**, p95 0.261, max 0.328 (0.4% share);
`gpuFrame` mean **25.902 ms** (p50 25.351, p95 30.386); `path_trace` 10.215, `path_trace_rr`
6.569, `nrc_update` 7.493, `fsr_upscale` 0.659, `gbuffer` 0.169, `rr_copy` 0.168, `fg_prepare`
0.102, `present_blit` 0.016. Row fps **33.65** (masks 1.0). The dynamic main-TLAS rebuild is
therefore **cheap on GPU (~0.1 ms)** and not the main explanation for the 34.6 vs 37.9 fps gap
in earlier single-run data — CPU/present pacing or run variance remains; no claim of a specific
cause yet. Evidence `bench/matrix-fleet-tlas-proxy-timing.jsonl`.

## Goal round 11 — bounded secondary dielectric transport + FSR4 sharpness image A/B

### P-022b secondary dielectric transport (`secondary-dielectric`)

- Secondary reflection rays, post-exit transmission rays and GI continuation rays now trace **both**
  the main `Scene` and `WaterScene` TLAS and select the nearer hit. A nearer dielectric hit is
  shaded with entry Fresnel reflection/transmission, optical-class IOR selection, roughness
  perturbation, a bounded **≤4 iteration** same-medium exit/TIR loop with medium-family checks,
  and Beer-Lambert absorption. After one secondary dielectric event, branches trace only opaque
  geometry or sky — no recursive dielectric entries.
- Primary RR 1.2.1 guide/split, physical sky, atlas base colour + trilinear/CUTOUT AnyHit, LabPBR
  t12/t13, proxy cubes and existing primary optic math are preserved. `rtpso.rs` descriptors/water
  flags needed no change. Worst-case secondary budget: 8 TraceRay calls per event, one entry event
  and four exit/TIR probes → 58 rays/pixel at 2 bounces / 8 lights and 67 at 4 bounces / 8 lights.
- CPU tests: secondary dual-TLAS hit-selection matrix and hard bounds, exit-loop mirror covering
  TIR/refracted exit/Fresnel energy bound/absorption/other-medium blocking/4-TIR exhaustion,
  shader source-contract pins for all three secondary call sites. TraceRay site inventory grew
  7→8 and SkyRadiance sites 4→5 intentionally. Ignored GPU probe updated (positive GI water hits
  + sky misses) but not executed. Doc `renderer/docs/P-022b-SECONDARY.md`.
- **Runtime `fleet-secondary-dielectric`** (DLL `9e0c9e264c51f3d7db0864db2da42bbf300db5c53283f604cdfead918fa67d90`,
  max-quality all-on, sharpness 100): `pathTrace=669/674`, `nrcPath=669/669`, TLAS proxies=32,
  FSR4 `sharpen=1 sharpness=1.00` dispatch ok, **30.7 rendered fps** at native 2560×1440, masks
  raw/resolved **1.0000**, clean capture [evidence/fleet-secondary-dielectric-20261220.png](evidence/fleet-secondary-dielectric-20261220.png)
  and live [evidence/fleet-round11-live-20261220.webp](evidence/fleet-round11-live-20261220.webp).
  Fps is lower than the prior 33.5–34.1 single runs; added dual-TLAS secondary rays are the
  likely cost but this has not yet been isolated with GPU timers.
- Remaining limits: one secondary dielectric event per ray, no recursive/multi-event medium stack,
  no non-TIR exit internal reflection, no rough refraction/dispersion/caustics, no
  secondary-surface shadowing of opaque-background NEE. Tests: `redstone-rt` **202**, shaders
  27+12+8+1, native check OK; Rust workspace green.

### FSR4 sharpness — quantitative image A/B (sharpness 0 vs 100)

Lead ran the sharpness-0 control (`fleet-fsr4-sharp0`, DLL `0fc8eda7…`): diag `creating context …
sharpen=0 sharpness=0.00`, dispatch #600 `sharpen=0 sharpness=0.00`, **34.1 fps**, masks 1.0,
clean capture [evidence/fleet-fsr4-sharp0-20261220.png](evidence/fleet-fsr4-sharp0-20261220.png).
Comparing it with the round-10 sharpness-100 capture [evidence/fleet-fsr4-sharpness-20261220.png](evidence/fleet-fsr4-sharpness-20261220.png)
over the central world crop (x 100..1700, y 80..1000, 8-bit luma):

| metric | sharpness 0 | sharpness 100 | change |
|---|---:|---:|---:|
| Laplacian mean | 4.0407 | **8.1886** | **2.03×** |
| mean gradient X | 1.8086 | **2.9090** | +60.8% |
| mean gradient Y | 1.7949 | **2.8954** | +61.3% |
| full-image luma mean | 93.377 | 93.200 | −0.19% |
| pixel difference | — | — | mean abs 1.22/255, p99 9, 57.4% pixels changed |

This confirms the slider now has a real, edge-concentrated FSR4 sharpening effect with negligible
overall brightness shift. The owner default caveat (fallback 60 now active) remains for decision.

## Goal round 12 — NRC bridge now consumes path-primary guides (confidence gate opens) + secondary-dielectric cost measured

### F-013-A path-primary NRC guides (`nrc-path-guides`) — runtime-verified

- Path raygen now writes two persistent full-resolution **RGBA16F guides** per dispatch: `u4` =
  primary shading normal + covered alpha (0 on sky), `u5` = primary linear diffuse albedo +
  roughness (opaque/proxy resolved material; dielectric entry uses interface normal, 1−F
  reflectance, optical-class roughness). Written before continuation overwrites them; sky writes
  zeros; RR four signals/alpha guide unchanged. `PathTracePipeline` lazily allocates guides per
  render size, reuses on same size (recreate only on resize, pure `path_guide_texture_action`),
  writes u4/u5 descriptors for all 3 ring sets and transitions UAV→ShaderRead. Path-trace set is now
  **14 SRVs + 6 UAVs = 20 descriptors**.
- NRC binds `PathGuideNormal` at **t4** and `PathGuideAlbedo` at **t5** (NRC_SRV_COUNT 6, 17 UAVs,
  23 descriptors; heap slots shifted). `state.rs` hands the guide pair to `dx12NrcFrame` only with
  matching path-indirect hand-off/size; a bridge frame without guides is rejected with a typed
  error and falls back safely.
- `MakeRecord(g,P,N,V)` keeps frozen raster normal/albedo/roughness in hybrid mode; only in bridge
  mode does it substitute the path-primary normal/albedo/roughness when `LoadPathGuide` validates
  (alpha≥0.5, finite non-degenerate normal, non-negative finite albedo/alpha), per-cell raster
  fallback otherwise. Both `NrcEmitGrid` and `NrcTraceSamples` use it, so inference, training and
  hold-out inputs agree. Bridge diag now appends **`guides=path-primary`**. Position/view still come
  from raster depth/camera; dielectric primary guides are a documented stand-in.
- Pins updated: catalog SOURCE_SHA `87f9ec0c…`, lines 1669→1726, stale delta 388→445; DXIL sizes
  NrcEmitGrid 12752→13500 B, NrcTraceSamples 16572→17368 B, NrcGiModulate 15836 B unchanged.
  Rust tests: rt **204**, ffx **145**, native check OK, shaders green; ignored GPU guide-readback
  probe compiled only (not run).
- **Runtime short check `fleet-nrc-guides` (`-GpuTiming`, DLL `bc359f5b0a3415b09c10f6f134e845ebd9a321982cb58868edeb3ccd17b4f312`):**
  diag `bridgeGate=… guides=path-primary` on every frame, 30.25 fps, zero drops/anomalies;
  `gpuFrame` mean 30.384 ms, `path_trace` mean **14.721 ms** (p95 16.815; up from 13.646 before
  guides because raygen now writes two full-res guides), `nrc_update` 7.550 ms, `path_trace_rr`
  6.465, `rt_build` 0.101. Clean capture [evidence/fleet-nrc-guides-20261220.png](evidence/fleet-nrc-guides-20261220.png).
  That timing run's row reported maskRaw 0.791/maskResolved 0.788 (mask telemetry variance noted
  earlier); the default live run below reports 1.0.
- **Long full-coverage check `fleet-nrc-guides-full` (1900-frame warmup, timing off):** **30.3 fps**,
  masks raw/resolved **1.0000**, clean capture [evidence/fleet-nrc-guides-full-20261220.png](evidence/fleet-nrc-guides-full-20261220.png).
  Before a reset around frames 2430–2450: held relL1 **0.141–0.145** vs drift roll **0.170–0.175**
  (confidence ratio ≥1 → capped 1), and **`bridgeGate` max rose to 0.3477 at frame 2160** versus
  the prior round-8 max **0.0079** (~44× higher gating). After resets=4/5 at capture time, held
  error rose to 0.73–0.76 and gate fell to 0.087 (frame 2400). So path-primary guides materially
  improved input/target agreement and opened a meaningful gate (up to 4%×0.35 ≈ 1.4% local display
  correction) on trained frames, while NRC resets during scene settle still drop confidence
  temporarily. No smear/artifacts seen in the clean capture; a deliberate open-gate visual A/B and
  reset-tracking tuning remain. Doc `renderer/docs/NRC-PATH-BRIDGE-TUNING.md` updated.

### Secondary-dielectric cost isolated (`fleet-secondary-timing`, DLL `9e0c9e26`)

`-GpuTiming` max-quality all-on, 76 captures, zero drops/anomalies: `gpuFrame` mean **29.194 ms**
(p50 28.640, p95 34.451, max 38.034), **31.2 fps**. `path_trace` mean **13.646 ms** (p95 16.271,
max 18.175, **46.7% share**) versus 10.2–10.4 ms before secondary dielectric transport — **+~3.3 ms
(+32%) on the path trace**, explaining most of the 34→30.7 fps drop. Other passes: `path_trace_rr`
6.464, `nrc_update` 7.447, `fsr_upscale` 0.687, `gbuffer` 0.172, `rr_copy` 0.166, `fg_prepare`
0.098, `present_blit` 0.015, `rt_build` 0.098 ms. Evidence `bench/matrix-fleet-secondary-timing.jsonl`.

**Final live `fleet-round12-live`** (DLL `bc359f5b…`, timing off, no env): **30.3 rendered fps**,
masks raw/resolved 1.0000, clean live
[evidence/fleet-round12-live-20261220.webp](evidence/fleet-round12-live-20261220.webp); live client
left running max-quality all-on with `upscale_sharpness=100`, path-primary NRC guides active, secondary
dielectric transport active, config aligned.

## Goal round 13 — conservative water-family culling for secondary dielectric rays

`secondary-dielectric-perf` reduced unnecessary dual-TLAS traversal without changing P-022a/b
optics:

- **Bounds:** `AccelScene::rebuild_water_tlas` records the union of full 16³ section cubes of all
  active water instances (conservative superset; empty clears; missing section fails closed to
  None; reset clears). Exposed via `water_bounds()`.
- **Handoff:** `path_trace::dispatch` forwards `WaterBoundsMin/Max` + availability in new root
  constant **b3** (root parameter 5, 8 DWORDs; root signature 20/64 DWORDs). Flag is 1 only when
  water TLAS has instances and bounds exist; otherwise every `WaterScene` TraceRay is skipped.
  First-dispatch evidence includes `waterBounds=on|off`.
- **Culling:** shared secondary nearest-hit helper, secondary exit/TIR loop, primary water trace
  and primary exit/TIR loop call `WaterRayMayHit` (inclusive slab test, 0.001 world epsilon;
  conservative may-hit for NaN/Inf/inverted/non-finite/parallel overflow). At the two
  nearest-hit sites the candidate water segment is also shortened to an existing opaque hit
  distance (`water.t < opaque.t` required; ties traced). Skipped trace leaves payload instance=0
  identical to a Miss. No direction/height heuristic, no exit-bound reduction, no semantics change
  to Fresnel/TIR/absorption/guides/RR/cutout/atlas/LabPBR/proxy/NRC.
- Tests: slab culling axis/diagonal hits+misses, segment limits, parallel/almost-parallel, point
  boxes, inclusive epsilon grazing, NaN/Inf, inverted/non-finite bounds, availability and
  opaque-front shortening; source-contract pins for b3/guarded WaterScene traces; AccelScene
  bounds union/fail-closed/reset tests. `redstone-rt` **207**, shaders 27+12+8+1, native check OK;
  ignored GPU probe compiled only.
- **Runtime `fleet-water-cull` (`-GpuTiming`, DLL `d2382ea8bcf6b08196e31404cb8bed6e3bb97bfaf1d79f9b0043740d41d04216`,
  75 captures, zero drops/anomalies):** `gpuFrame` mean **30.015 ms** vs 30.384 pre-cull
  (**−0.369 ms, −1.2%**), `path_trace` mean **14.366 ms** vs 14.721 (**−0.355 ms, −2.4%**; p95
  16.455 vs 16.815); fps 30.15 vs 30.25 (noise); `nrc_update` 7.564, `path_trace_rr` 6.440,
  `rt_build` 0.103, `gbuffer` 0.169, `fsr_upscale` 0.686. Row masks raw/resolved **1.0000**, clean
  capture [evidence/fleet-water-cull-20261221.png](evidence/fleet-water-cull-20261221.png). Savings
  are **modest** because the camera is surrounded by a large active water volume; most secondary
  rays still may hit the conservative bounds, so this does not recover the full +~3.3 ms secondary
  dielectric cost. Narrower per-region bounds or lighter exit probes would be next.
- **Final live `fleet-round13-live`** (DLL `d2382ea8…`, timing off): **30.6 rendered fps**, masks
  raw/resolved 1.0000, clean live
  [evidence/fleet-round13-live-20261221.webp](evidence/fleet-round13-live-20261221.webp); live
client left running max-quality all-on with config aligned.

## Goal round 14 — NRC guide confidence in sustained live runs + open-gate capture

Round-12 short runs ended before NRC confidence could settle, but the **sustained live client on
the guide build** (round-13 DLL `d2382ea8`, path-primary guides active) logs preserved in
`bench/nrc-guides-on-full.diag.log` reached:

| frame | time in session | `bridgeGate` | reset | guides |
|---:|---:|---:|---:|---|
| 3960 | 143.6 s | **1.0000** | 0 | path-primary |
| 4320 | 155.4 s | **1.0000** | 0 | path-primary |
| 9060 | 310.8 s | **1.0000** | 0 | path-primary |
| 11940 | 406.9 s | **1.0000** | 0 | path-primary |

So with path-primary guides and enough settled frames, the ramp×confidence gate reaches **full
1.0**, allowing the existing ≤4% relative local-display correction to be used on trained cells;
live screenshots during sustained runs showed no smear. The diag file accumulates across processes
(22k lines); these `frame 3960+` entries are from the earlier live process, not the 1900-frame
benchmark run appended after it.

The fresh full-coverage benchmark capture run `fleet-nrc-open-gate` (same build, timing off,
68.9 s): **30.2 fps**, masks raw/resolved 1.0000, clean capture
[evidence/fleet-nrc-open-gate-20261221.png](evidence/fleet-nrc-open-gate-20261221.png); its
session ended at frame ~2460 and gate oscillated with scene resets/confidence
(0.9606 at frame 1980, 0.1171 at 2040, 0.0021–0.0056 around 2100–2280, 0.0850 at 2400), so the
benchmark's short capture window is not a stable full-gate probe. Sustained live runs are the
valid full-gate evidence. A paired on/off image diff at gate 1.0 remains a useful next check.

**Final live `fleet-round14-live`:** DLL `d2382ea8…`, timing off, **30.0 rendered fps**, masks
raw/resolved 1.0000, clean live
[evidence/fleet-round14-live-20261221.webp](evidence/fleet-round14-live-20261221.webp); client
left running max-quality all-on with config aligned (no code changes this round).

## Goal round 15 — synthetic LabPBR pack runtime test (binding proven; visible effect not yet demonstrated)

To exercise the P-020c LabPBR path on real data, lead built a temporary synthetic LabPBR resource
pack in the factory instance (not committed; options backed up/restored, pack removed after the
test). Minecraft 26.4 requires resource pack metadata `min_format`/`max_format` **[104,0]** plus
`pack_format:104`; a loose folder is ignored, a zip lacking root `pack.mcmeta` logs “Missing
metadata”, and `pack_format` alone is rejected as incompatible. The corrected zip loaded.

- **Pack contents:** base textures copied from the client jar with synthetic sidecars. First
  4 blocks (stone/oak_planks/dirt/grass_top), then 31 common terrain blocks, finally **all 1322
  top-level block textures** with `_s` = smooth metallic (R=230,G=245,B=0,A=0 → roughness~0.01,
  metal F0=albedo) and `_n` = strong sine bump map, so any LabPBR material effect should be
  obvious.
- **Runtime logs with 1322 sidecars (`fleet-labpbr-synth6`, DLL `d2382ea8`, max-quality):**
  `[rt-shadow] path-trace LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=4096x4096 (2049 ms)` (animated-sprite expansion raised the atlas from
  2048 to 4096); native diag `[dx12-native] path-trace LabPBR sidecar atlases bound: generation=1
  size=4096x4096 specular=bound normal=bound (t12/t13, RGBA8_UNORM uploaded once; block-average
  fallback when absent)`; material summary `textures=3966 labpbr_n=1322 …`; 29.4 fps, masks
  raw/resolved 1.0000, clean capture [evidence/fleet-labpbr-synth-20261221.png](evidence/fleet-labpbr-synth-20261221.png).
  This proves pack discovery, sprite sidecar matching, atlas construction (including non-2048
  size), JNI transfer, native texture creation/upload, t12/t13 SRV binding and flags=3 at runtime.
- **However the rendered image shows no evident material change:** comparing the all-metallic
  synth6 capture with the vanilla water-cull capture, the wall region mean absolute difference is
  only **0.196/255** (run-to-run vanilla wall diff was ~0.45); full-image diff 0.606 is dominated by
  dynamic water/particles/FG noise, and visually the capture is unchanged. The current path
  preview is a **guided raster preview**: `Dx12PathTracePass.COMPOSITE_PS` uses path signals to
  derive `diffuseGain` (clamped 0.78..1.55) and tint on `sceneLinear` rather than replacing
  material shading with the path-primary BRDF; LabPBR albedo/metal/F0/normal effects are
  therefore diluted to a tiny guide modulation, and guide confidence in short runs can be low.
  LabPBR consumption is wired/bound but its visible effect is **not yet demonstrated** — a
  path-hit guide/material debug view or a fuller primary-shaded preview is needed to verify and
  realize metallic/roughness/normal look. No claim of visual LabPBR quality is made.
- Cleanup: factory options restored to `resourcePacks:[]`, synthetic zip and backup removed.
  **Final live `fleet-round15-live`** (vanilla, DLL `d2382ea8…`, timing off): **29.8 rendered
  fps**, masks raw/resolved 1.0000, clean live
  [evidence/fleet-round15-live-20261221.webp](evidence/fleet-round15-live-20261221.webp); client
  left running max-quality all-on with config aligned. No code changes.

## Goal round 16 — opt-in full-primary/material-debug previews expose broad RR guide loss

### New preview modes (`full-primary-preview`)

- `DX12_PT_FULL_PRIMARY=1` (env, default off): `FULL_PRIMARY_PS` ignores the raster carrier and
  reconstructs primary radiance from the four RR-denoised signals + decoded guide:
  `diffuse = diffuseAlbedo * (NonNeg(DirectDiffuse.rgb)+NonNeg(IndirectDiffuse.rgb))`;
  `specular = specularF0 * (NonNeg(DirectSpecular.rgb)+NonNeg(IndirectSpecular.rgb))`;
  guided pixels use diffuse+specular, uncovered payload 0 uses `NonNeg(DirectDiffuse.rgb)` (sky).
  Dedicated `TONEMAP_FULL_PRIMARY_PS`: exposure (`DX12_PT_FULL_PRIMARY_EXPOSURE`, default 1.0) →
  Narkowicz ACES → sRGB; Stage-C continuity gate/history clamp retained in
  `FULL_PRIMARY_HISTORY_PS`. No carrier/diffuseGain/tint/PT_SPECULAR_SCALE in this mode.
- `DX12_PT_MATERIAL_DEBUG=1|mosaic|albedo|f0|metal` (env, default off): no lighting reads/history;
  outputs decoded-guide panels — left/middle/right mosaic = diffuseAlbedo, warm-gray scalar F0,
  F0-derived metal-likely mask; single views full-screen; sky/uncovered sentinel = dark blue-gray
  `(0.012,0.016,0.024)` linear. Known limits: no roughness/normal in signal alphas; metal-likely
  heuristic only; primary emission absent from RR signals.
- Default guided-raster preview is source-level unchanged when env vars unset. Java tests **118**
  (8 new `PathTracePreviewModesTest`), full build OK; extracted shader variants (10 entry points)
  compile with D3D ps_6_2 DXC `-WX` (syntax only). Docs
  `docs/PATH-TRACE-PREVIEW-MODES.md` (English + 中文). No Rust/ABI changes.

### Runtime finding: material-debug view shows most pixels as uncovered/sentinel

Lead regenerated the all-1322-block synthetic LabPBR pack, restored options, and ran max-quality
with `DX12_PT_MATERIAL_DEBUG=1` (`fleet-material-debug`, DLL `d2382ea8`, rebuilt jar with modes):
Java logged `[rt-shadow] path-trace LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322
decodeFail=0 flags=3 size=4096x4096` and `[rt-path-trace] preview mode=MATERIAL_DEBUG
env=DX12_PT_MATERIAL_DEBUG value=mosaic(albedo|f0|metal-likely) panels=[diffuseAlbedo|specularF0|
metal-likely]; history=off`; 29.6 fps, clean exit. The captured debug image
[evidence/fleet-material-debug-20261221.png](evidence/fleet-material-debug-20261221.png) is
**almost entirely the dark blue-gray sky/uncovered sentinel**, with only small mosaic material
patches near the centre-left terrain / right edge; the raster HUD/hand overlay remains drawn on top.

This means the decoded primary guide from the **RR-denoised signals** is uncovered/zero for most
pixels in the final composite (or the alpha-guide decode/preservation path is not holding
broadly). It explains round 15's absent LabPBR material effect: the default guided-raster preview
only applies `diffuseGain`/tint where a guide exists, so with sparse coverage path tracing mostly
leaves the raster carrier unchanged. This is a major R-002/F-011-A runtime gap: the path shader
and CPU pins pack the guide, but broad guide survival through RR to the composite is **not
working in-world**. Next fix: either make the FFX RR alpha-preservation contract real (verify raw
vs RR alpha readback, correct API/config/format) or move the primary guide to a separate full-res
texture that does not depend on RR preserving alpha; then re-run the synthetic LabPBR pack A/B and
full-primary preview. No claim of working path-hit material modulation is warranted until then.

Cleanup: synthetic pack removed, options restored to `resourcePacks:[]`.

### Paired NRC bridge on/off long-warmup captures

Created `bench/scenarios/max-quality-nrc-gate1.json` (warmup 3600, samples 1) and ran:

- `fleet-nrc-gate1-on` (bridge default on): **30.77 fps**, masks 1.0, 124 s.
- `fleet-nrc-gate1-off` (`DX12_NRC_PATH_BRIDGE=0`): **32.72 fps**, masks 1.0, 109 s; logs
  `rt_nrc effective=off on path-traced frames: … disabled by DX12_NRC_PATH_BRIDGE=0`.
- Captures [on](evidence/fleet-nrc-gate1-on-20261221.png) / [off](evidence/fleet-nrc-gate1-off-20261221.png):
  full-image mean abs diff **1.19/255**, p95 4, p99 22, max 121, 49.7% pixels changed (>0), 10.7%
  changed >2; wall mean 0.175, grass 1.89, sky 3.99. These are **not frame-identical**, with
  cloud/water animation, FG interpolation and gate fluctuation (on-run logs near the end ranged
  0.0035→0.0212→0.4578→0.0027→0.0075 over frames 3840–4140), so the diff cannot cleanly isolate the
  NRC correction from noise/dynamics. No smear/artifact seen. A fixed-frame/raw-readback A/B is
  needed to attribute the difference.

### Final state round 16

`fleet-round16-live`: vanilla pack restored, default guided preview, DLL `d2382ea8…`, timing off,
**30.4 fps**, masks raw/resolved 1.0000, clean live
[evidence/fleet-round16-live-20261221.webp](evidence/fleet-round16-live-20261221.webp); client left
running max-quality all-on with config aligned.

## Goal round 21 — emission debug view localizes zero primary emission before preview addition

`emission-debug` re-audited the full emission chain and found no provable formula/binding bug in
the existing code, so it added diagnostic instrumentation rather than speculative changes:

- **Opt-in emission debug preview:** `DX12_PT_EMISSION_DEBUG=1|raw|linear` shows
  `saturate(raw.rgb*0.25)` (display-linear, plain sRGB); `=2|aces|brightness|tonemap` shows
  `AcesFitted(raw.rgb*2)`; `DX12_PT_MATERIAL_DEBUG=emission|emissive` maps to the raw view.
  Uncovered/sky (alpha<0.5) = dark blue-gray `(0.012,0.016,0.024)`; covered zero emission = black;
  copy-unavailable frame = solid magenta. Precedence emission-debug > material-debug > full-primary
  > guided; no history/carrier/RR reads; PSOs keyed per mode. Log: `[rt-path-trace] preview
  mode=EMISSION_DEBUG env=DX12_PT_EMISSION_DEBUG value=raw source=t6(PrimaryEmission RGBA16F
  linear-HDR u10 copy); sentinel=uncovered(alpha<0.5) dark-blue-gray; copy=available view=raw
  linear*0.25->sRGB; history=off`.
- **Breadcrumbs:** Java LabPBR sidecar summary now logs `_s.emissiveTexels=<n> _s.alpha255=<n>` via
  `LabPbrAtlas.emissiveTexelCount()/emissiveSentinelTexelCount()`; native `rtpso` logs once per
  `_s` rebuild `[rt-path-trace] LabPBR _s atlas uploaded: WxH alpha0=… emissive(1..254)=… sentinel255=…`
  from unit-tested byte counts. Tests: new Java `PathTraceEmissionDebugTest` 4 tests (Java total
  **130**), Rust `redstone-rt` **214** (+ new alpha-count unit test), native 88 (+22 ignored),
  shaders green; 8 new `EMISSION_DEBUG` HLSL variants DXC `ps_6_2 -WX` + existing 34 OK.
- **Runtime localization `fleet-emission-debug`** (DLL
  `d691cc7cbae75eed70bb7b18af394fb593967c5be44d519b1432f730a47ca5df`, synthetic all-1322-block
  emissive pack A=100): Java `LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=4096x4096 _s.emissiveTexels=551936 _s.alpha255=0`; native
  `[rt-path-trace] LabPBR _s atlas uploaded: 4096x4096 alpha0=16225280 emissive(1..254)=551936
  sentinel255=0 (LabPBR A = emissive; 255 = ignored)`; emission copy active; EMISSION_DEBUG raw
  view active. Capture [evidence/fleet-emission-debug-20261221.png](evidence/fleet-emission-debug-20261221.png):
  sky is the expected dark blue-gray sentinel; **all covered terrain is black, not magenta** (so t6
  copy succeeds and coverage is valid), with only tiny values: wall region mean 0.452/255,
  max 48, nonzero 6.7%, >2 only 1.35%; grass mean 0.318, max 6, nonzero 78% but >2 0.02%.
  **Conclusion:** the atlas bytes contain 551,936 emissive texels and preview reads t6, but the
  primary-emission samples for visible terrain are zero/near-zero. The loss is between `_s` alpha
  and `OutPrimaryEmission` — likely alpha-channel sampling/upload mismatch or `_s` UV/sprite
  mismatch (RGB G-channel F0/metal sampling works, alpha is near-zero) — not the Java additive
  formula/copy. Next fix: inspect native `_s` texture upload/copy format/row-pitch and shader
  `LabPbrSampleFiltered` alpha / decode path, or add a `_s` RGBA debug view to see sampled alpha
  directly. Also noted legacy block-average emissive contract (`LabPbrSidecar`: B as emissive,
  alpha as opacity) disagrees with LabPBR 1.3 alpha-emissive and is a related follow-up.
- Cleanup: pack removed, options restored. **Final live `fleet-round21-live`** (vanilla, DLL
  `d691cc7c…`, timing off): **29.8 fps**, masks raw/resolved 1.0000, clean live recapture
  [evidence/fleet-round21-live-20261221.webp](evidence/fleet-round21-live-20261221.webp) (a first
  capture had transient white water/particle specks; immediate recapture clean); client running
  max-quality all-on with config aligned.

### Round-22 follow-up — emission alpha path deeper audit (no fix yet)

Lead re-inspected the remaining suspects after round 21's localization:

- `GpuFormat` ordinal 6 maps to `DXGI_FORMAT_R8G8B8A8_UNORM` (alpha-capable); the geometry upload
  planner is format-aware (`row_bytes_for(format, source_width)`) and the LabPBR upload passes the
  correct pixel width/height with an upload buffer sized `width*height*4`.
- Shader `LabPbrLoad` returns full `float4` `.Load`; `LabPbrBilinear`/`LabPbrSampleFiltered` lerp
  all four channels including alpha; `SampleLabPbrSidecars` decodes `s.a` with the LabPBR
  1..254/255 sentinel rule; `ApplyLabPbrTextures` sets `emission=saturate(baseAlbedo)*texel.emissive*4`;
  primary raygen writes `primaryEmission` after `ResolveHitSurface`.
- Java `LabPbrAtlasLoader.blit`/`blitSpecular` copies `(argb>>>24)` alpha bytes and the runtime
  breadcrumb counts confirm 551,936 emissive texels in the uploaded bytes.
- Re-running the emissive A=100 pack with `DX12_PT_EMISSION_DEBUG=1` (DLL `d691cc7c`) reproduced the
  localization: t6 coverage valid (sky sentinel vs covered black, no magenta), emission values
  near-zero on covered terrain (wall mean 0.452/255, max 48; grass mean 0.318, max 6).

So the obvious format/pitch/shader-carry suspects look correct in source; the observed near-zero
alpha is still unexplained and most likely requires a direct **sampled `_s` RGBA debug view**
(or raw readback after sampling) to see whether alpha is wrong in the atlas texture sample or lost
at decode/emission capture. I am not making a speculative change; default guided preview source
is unchanged. Next round: add that sampled-alpha probe and fix accordingly; also align the legacy
block-average emissive contract. Synthetic pack removed, factory options restored
(`resourcePacks:[]`).

**Final live `fleet-round22-live`** (vanilla, DLL `d691cc7c…`, timing off): **30.1 fps**, masks
raw/resolved 1.0000, clean live
[evidence/fleet-round22-live-20261221.webp](evidence/fleet-round22-live-20261221.webp); client
running max-quality all-on with config aligned. No code changes this round.

## Goal round 23 — sampled `_s` probe proves alpha channel lost while RGB samples correctly

`sampled-alpha-probe` added an opt-in native probe so the actual specular-sidecar sample can be
inspected:

- Env **`DX12_PT_LABPBR_DEBUG=1|rgb|alpha|a|metal|g`** selects a mode packed into
  `LabPbrAtlasFlags.x` bits 8..15 (no ABI/JNI/root-signature change; unset = off/default path).
  On opaque primary hits the real `_s` sample is taken through the **same**
  `LabPbrSampleSpecularSidecar(attributes, footprint)` used by shading (UV/LOD/filter/bound
  checks cannot drift) and its RGB is written into the emission u10 RGB; u10 alpha stays 1.0
  (covered sentinel) so Java EMISSION_DEBUG does not mistake it for sky. `rgb` = raw sample RGB,
  `alpha` = sampled `_s` alpha replicated into RGB, `metal` = sampled green replicated. Sky/water
  keep existing payloads; proxies/unbound sidecars are black on covered hits. One-shot log names
  the active mode. Tests: redstone-rt **216**, native 88 (+22 ignored), shaders green. Docs
  PT-08-PRIMARY-EMISSION/PATH-TRACE-PREVIEW-MODES/P-020c-LABPBR updated.
- **Runtime probes** on DLL `716efc32306501e4620934f1eaaf975dcdc7b81bae9b74756ecf4e45e11db15d`
  with the synthetic all-block pack (`_s=(120,128,0,100)`), launched with
  `DX12_PT_EMISSION_DEBUG=1 DX12_PT_LABPBR_DEBUG=<mode>`:

| probe | wall mean/max/p99/nonzero | grass mean/max/p99/nonzero | sky |
|---|---|---|---|
| `alpha` | **0.5 / 48 / 29 / 16.8%** | **0.6 / 8 / 1 / 81.7%** | 35.33 sentinel |
| `metal` (G=128 positive control) | **89.29 / 113 / 101 / 95.2%** | 19.26 / 113 / 103 / 97.1% | 35.33 sentinel |

  Expected metal view for G=128: 128/255≈0.502 × 0.25 = 0.1255 → sRGB≈0.388 (≈99/255); wall
  mean 89 is consistent, so **RGB channels including G sample correctly and broadly**. The
  `alpha` probe is near-zero on the same hits (only a few percent pixels nonzero, tiny values)
  even though the uploaded bytes contain 551,936 emissive texels. **Root cause narrowed to the
  native `_s` texture upload/copy or SRV alpha mapping: RGB survives but alpha is lost/zero in
  the sampled RGBA8_UNORM texture.** Java atlas bytes, UV/LOD/sprite mapping, shader decode and
  preview addition are ruled out by the shared-sample probe + positive G control. Evidence:
  `docs/evidence/fleet-labpbr-probe-{alpha,metal}-20261221.png`.
- **Next fix:** inspect native upload/copy (`copy_buffer_to_texture`/planner/format) and SRV alpha
  path; or eliminate the issue by storing LabPBR emissive in a channel that demonstrably survives
  (e.g. a separate R8 alpha/emissive texture or pack emissive into B/G in a dedicated `_e` atlas),
  then rerun A=100 vs A=0 A/B. Cleanup: pack removed, options restored `resourcePacks:[]`.
- **Final live `fleet-round23-live`** (vanilla, DLL `716efc32…`, timing off): **31.2 fps**, masks
  raw/resolved 1.0000, clean live
  [evidence/fleet-round23-live-20261221.webp](evidence/fleet-round23-live-20261221.webp); client
  running max-quality all-on with config aligned.

## Goal round 24 — dedicated emissive atlas added; RGB probe reveals sidecar atlas UV/alignment bug

### Dedicated LabPBR emissive atlas (workaround implemented)

`emissive-atlas-fix` added a separate RGBA8_UNORM `labpbr_emissive` atlas derived from the
validated `_s` bytes: each texel becomes `(alpha,alpha,alpha,255)` (replicated into R/G/B; known-good
RGBA8 upload path, never reads its own alpha). Uploaded alongside `_s` on the same command list;
bound at **t14 `BlockEmissiveAtlas`**; LabPbrAtlasFlags.x **bit 2** = emissive bound; descriptor pins
now SRV count **15**, UAV base **15**, UAV count 11, **26 descriptors/set** (78 slots over 3 sets);
root indices unchanged. Shader `LabPbrLoad/Bilinear/SampleFiltered` take an `atlasKind` (0 `_s`,
1 `_n`, 2 emissive) sharing UV/LOD/bilinear helpers; `LabPbrSampleEmissiveSidecar` reads t14.r and
overrides `_s.a` only when bound/valid; fallback to old `_s.a` when absent. Alpha probe now reads
t14.r when bound. Evidence logs: `LabPBR emissive atlas uploaded: WxH RGBA8_UNORM t14 (R=G=B=_s
alpha, A=255; …)`, bound line includes `emissive=<bound|absent> (t12/t13/t14)`, `LabPBR emissive
atlas checked: t14 bound=true`. Tests: redstone-rt **218**, native 88 (+22 ignored), shaders green;
new ignored GPU probe compiled only. Docs PT-08/P-020c-LABPBR/PREVIEW-MODES updated.

### Runtime result: alpha still near-zero → RGB probe shows neutral fill sampled

On rebuilt DLL `13cf6344a82026226ee052c8fc79541432c3cd83a43f3972ecb08be6126a1ea4` with the
synthetic all-block A=100 pack:

- diag confirmed `emissive=bound (t12/t13/t14)` and `t14 bound=true`.
- **alpha probe still near-zero:** wall mean **0.46/255**, max 48, nonzero 8.3%; grass mean 0.44,
  max 9, nonzero 79.6%; sky sentinel 35.33 → the new emissive atlas did not brighten the probe.
- **Decisive RGB probe** (`DX12_PT_LABPBR_DEBUG=rgb`, EMISSION_DEBUG raw):
  wall meanRGB **[52.28, 91.62, 0.52]**, max 114; grass **[10.25, 17.95, 0.77]**; sky [29,34,43]
  sentinel. Synthetic `_s=(120,128,0,100)` should give raw×0.25 → sRGB ≈ **[96,99,0]**; observed
  wall [52,92,0] matches **neutral fill `(42,128,0,0)`** (≈[58,99,0]), not the synthetic sidecar.
  Hence the 128-green "metal positive control" was ambiguous (neutral G is also 128) and did not
  prove sidecar sampling.

**Root cause reframed:** visible terrain's `_s` sample is the neutral fill, i.e. the **sidecar
atlas is sampled at the wrong UV / is misaligned with the base-atlas sprite regions** (likely
hit-attribute UVs are sprite-local or use a different atlas basis than the 4096 sidecar atlas).
The native RGBA-alpha upload was likely never the problem; emission alpha is zero because the
sampled texel is neutral fill with alpha 0. This also means prior synthetic-pack "LabPBR visible
effect" results (rounds 15/17/20) are **retracted as LabPBR evidence** — those image differences
were caused by the dedicated guide becoming broadly applied in round 17 and synthetic base-texture
overrides, not by LabPBR sidecar material channels reaching terrain. The dedicated guide fix
(a3df8ba) itself remains valid/proven via material-debug coverage.

Next fix: inspect hit-attribute UV space vs block-atlas sprite UV (sprite origin/size from the
atlas builder), align the sidecar atlas to the exact base-atlas UV basis (or convert local UVs
to atlas texels), then rerun the RGB probe (expected R≈96 vs neutral58) and emissive A=100 vs A=0
A/B. Cleanup: synthetic pack removed, options restored. **Final live `fleet-round24-live`**
(vanilla, DLL `13cf6344…`, timing off): **29.9 fps**, masks raw/resolved 1.0000, clean live
[evidence/fleet-round24-live-20261221.webp](evidence/fleet-round24-live-20261221.webp); client
running max-quality all-on with config aligned.

## Goal round 25 — stitcher-padding UV origin bug fixed; LabPBR sidecars and primary emission now real

`labpbr-uv-fix` found the true root cause in Minecraft 26.4 bytecode:

- **UV semantics:** `FaceBakery.bakeVertex` stores `sprite.getU(u)/getV(v)` in `BakedQuad.packedUV`;
  hit-attribute UVs are normalized **atlas-global [0,1] in the sprite's padded UV basis**, and base
  atlas t11 sampling is correct. `TextureAtlasSprite` computes `u0=(x+padding)/atlasWidth`; with
  mip level 4 the stitcher padding is **16 px** (`1<<mipLevel`), while `getX()/getY()` returns the
  raw stitch origin. `LabPbrAtlasLoader.build` blitted sidecar pixels at raw `getX()/getY()` — 16 px
  left/above the baked-UV basis — so 16×16 sprites' UVs landed in unpainted neutral-fill cells.
  That explains the RGB probe reading neutral `(42,128,0,0)` and alpha 0; native upload was never
  the fault.
- **Fix (Java only, `LabPbrAtlasLoader.java`):** added `uvBasisOrigin(u0, atlasSize) =
  round(u0*atlasSize)` clamped to `[0,atlasSize-1]`; blit origin is now derived from
  `sprite.getU0()/getV0()` instead of `getX()/getY()`. Zero padding reproduces the old origin
  exactly. Summary line adds `uvOriginPadded=<n> uvOriginPadMax=<n>px`. New
  `LabPbrAtlasLoaderTest` (3 tests) pins padded mapping, zero-padding equivalence and the synthetic
  `_s=(120,128,0,100)` texel-centre sampling; Java suite **133 tests, 0 failures**, build OK.
  No Rust/shader/ABI changes (DLL stays `13cf6344…`); docs P-020c-LABPBR §9, PT-08 and
  PREVIEW-MODES updated. Residual: sidecar padding texels remain neutral (not edge-extruded), so
  bilinear taps just outside content can blend toward neutral at rims; mip-0 sidecars/first frame
  only (pre-existing); fix assumes GPU atlas dimensions equal stitched dimensions (true vanilla).
- **Runtime re-probe (new jar, DLL `13cf6344…`, synthetic all-1322-block pack `_s=(120,128,0,100)`,
  mip4 padding 16):** Java log now ends
  `… uvOriginPadded=3976 uvOriginPadMax=16px`. `DX12_PT_LABPBR_DEBUG=rgb` + EMISSION_DEBUG:
  wall meanRGB **[83.27, 87.37, 0.51]** (was neutral [52.28,91.62,0.52]), max 113; grass
  [19.41,20.38,0.76] — R now tracks the synthetic 120>G128 relationship, no longer neutral 42.
  `alpha` probe: wall mean **75.79/255**, max 100, p99 91, nonzero 92.5%; grass mean 15.61, max
  100, p99 91, nonzero 96.7%; sky sentinel 35.33 — was wall 0.46/max48. Expected A=100 × 0.25 →
  sRGB≈88 (max≈100), matching. Evidence
  [rgb probe](evidence/fleet-labpbr-rgb-fixed-20261221.png), [alpha probe](evidence/fleet-labpbr-alpha-fixed-20261221.png).
- **Default guided emission A/B (same matte pack, `_s` A=0 vs A=100, only alpha differs):**
  off 29.6 fps/masks 0.956; on 29.3 fps (row mask telemetry flaked to raw 0.6088/resolved missing,
  but capture is valid and nonblank). Off-vs-on full mean abs **56.915/255**, p50 58, p95 136,
  p99 155, max 200, **77.8% pixels >2**; wall mean **65.63 → 138.41 (+111%)**, p99 diff 153;
  grass **94.66 → 113.26**, p99 diff 133; sky diff 0.705 (209.60→209.18, unchanged). The extreme
  all-emissive synthetic pack renders clearly bright/blown as expected — **primary emission now
  reaches the visible guided preview**; not production art. Evidence
  [off](evidence/fleet-emission-fixed-off-20261221.png), [on](evidence/fleet-emission-fixed-on-20261221.png).
  This also reinstates LabPBR sidecar relevance: with UVs fixed, per-texel `_s` roughness/F0/metal/
  emission, `_n` normal/bump and the t14 emissive replica genuinely reach terrain; earlier
  “neutral fill” retractions applied to the broken build and are resolved for this fix. Vanilla
  (no sidecars) fallback is unchanged.
- Cleanup: pack removed, options restored `resourcePacks:[]`. **Final live `fleet-round25-live`**
  (vanilla, new jar, DLL `13cf6344…`, timing off): **29.8 fps**, masks raw/resolved 1.0000, clean
  live [evidence/fleet-round25-live-20261221.webp](evidence/fleet-round25-live-20261221.webp);
  client running max-quality all-on with config aligned.

## Goal round 26 — current-build GPU timings and factory smoke re-run

- **GPU timing on the final round-25 build (DLL `13cf6344…` + padded-UV jar, `-GpuTiming`,
  max-quality all-on, vanilla, tag `fleet-round26-timing`):** **30.3 fps**, masks raw/resolved
  **1.0000**, `gpuTimingEnabled=true`, **zero anomalies, zero dropped slots/overflow/abandoned**.
  `gpuFrameMs`: n75, mean **30.013 ms**, p50 29.764, p95 34.390, max 38.337.
  Pass means: `path_trace` **14.118** (p95 16.619, max 18.377); `path_trace_rr` **6.622**
  (p95 7.300, max 7.708); `path_trace_rr_copy` 0.155; `nrc_update` **7.559** (p95 8.787, max 10.015);
  `fsr_upscale` 0.688; `gbuffer` 0.176; `rt_build` 0.107; `present_blit` 0.016; `fg_prepare` 0.098.
  Compared with round 18 (`gpuFrame` 30.150, path_trace 14.342, rr 6.581, nrc 7.544), all within
  run-to-run noise — no measured cost regression from emission u10/copy, LabPBR t14 emissive atlas,
  RR path-primary guides or the Java UV fix. World/raster generic draws still lack per-pass GPU
  labels (unchanged known gap).
- **Factory smoke re-run `RUN-20261221-022811-40a4f4` (tier smoke, 2 attempts, exit gate fail):**
  all guard steps **pass** — `guard.world_install` world reset from template (36 files, 9,484,368
  bytes, sha `eafb3de89ac8`); `guard.client_watch` 20 samples, max stall 0 s, 2 screenshots, no
  freeze/device-lost/runaway; `guard.device_hung`/`runtime.device_removed` no removal lines;
  `runtime.dred.breadcrumbs` DRED armed at 2 device creations, 0 removals, all with breadcrumbs;
  `guard.save_after` user save unchanged (59 files, 51,480,937 bytes, treeSha256
  `8cf76fb2107f567c62a472b788b6b0f2203664328268ad8ca83ad1fe0067d91f` before/after).
  **`smoke.check` fail:** attempt 1 fps −72% off baseline; attempt 2 **37.5 fps (−68.4%)**, masks
  raw 0.3127 / resolved 0.3057 (coverage checks ok). Report marks baseline invalidated: current
  DLL `13cf6344a8202622` vs baseline `57c15dcdabcc276f`; current jar `1f1823efb399b1e2` vs baseline
  `3a7ec822e6d7ec14`. The numeric fps gate therefore still fails against the older baseline, while
  all safety/liveness/save guards pass. No claim of a passing factory smoke. Report
  `factory/runs/RUN-20261221-022811-40a4f4/report.json`.
- **Final live `fleet-round26-live`:** factory smoke stopped; relaunched directly on the final
  build (DLL `13cf6344…`, padded-UV jar), timing off, **30.1 fps**, masks raw/resolved **1.0000**,
  clean capture [evidence/fleet-round26-live-20261221.webp](evidence/fleet-round26-live-20261221.webp)
  from the template-restored world pose; client running max-quality all-on with config aligned.
  Factory options confirmed `resourcePacks:[]`.

## Goal round 27 — final integrated test pass and max-quality motion ghost check

- **Integrated test pass on HEAD `0ad9fc4` (round-25 build):**
  - `cargo fmt --all -- --check` OK; full `cargo test --workspace --offline` green: redstone-rt
    **218**, redstone-ffx 147, redstone-native **88** (+22 ignored), shaders 27+12+8+1; remaining
    crates 0 failures.
  - Java `test build --no-daemon --offline` **BUILD SUCCESSFUL**, 24 suites / **133 tests, 0
    failures, 0 errors, 0 skipped**.
  - `gen_abi.py --check`: `OK java=206 exports=199 manifest=208 orphans=2 implemented=149 stubs=59
    unaccounted=0 signatures=206 … additions=9 … mode=v2 doc=fresh regen=safe`.
  - Known residuals: ignored GPU probes not executed; factory policy ABI pin list still older
    owner-gated item; smoke fps gate fails (round 26).
- **Max-quality motion ghost check `fleet-round27-motion`** (scenario `max-quality-motion.json`,
  final build DLL `13cf6344…` + padded-UV jar, all-on overrides incl. LOD, `-GpuTiming`):
  - `max-quality-motion-moderate` (2°/frame yaw, 0.08°/frame pitch, capture during motion):
    **24.4 fps**, 13.88 s, masks raw/resolved **1.0000**, capture yes, `gpuFrame` mean 34.62 ms,
    **0 anomalies**. Capture reviewed: crisp wall/foliage, no obvious ghost trails or sky seams.
    [evidence/fleet-round27-motion-moderate-20261221.png](evidence/fleet-round27-motion-moderate-20261221.png)
  - `max-quality-motion-fast` (4°/frame yaw, 0.15°/frame pitch): **24.0 fps**, 11.97 s, masks
    raw/resolved **1.0000**, capture yes, `gpuFrame` mean 35.438 ms, **0 anomalies**. Capture
    reviewed: clean angled view, no obvious ghost trails.
    [evidence/fleet-round27-motion-fast-20261221.png](evidence/fleet-round27-motion-fast-20261221.png)
  - BENCH RESULT **PASS**; raw row evidence copied to
    [evidence/fleet-round27-motion-20261221.jsonl](evidence/fleet-round27-motion-20261221.jsonl).
    Motion fps (~24) is below static (~30) as expected with moving camera/FG gate; no motion
    baseline comparison was made.
- **Final live `fleet-round27-live`:** vanilla, timing off, **29.6 fps**, masks raw/resolved
  **1.0000**, clean live [evidence/fleet-round27-live-20261221.webp](evidence/fleet-round27-live-20261221.webp);
  client running max-quality all-on, config aligned, DLL `13cf6344…` + padded-UV jar.

## Goal round 28 — non-emissive LabPBR pack now shows genuine material modulation vs vanilla

With the padded-UV loader fix in place, the already-captured **non-emissive** synthetic pack
(`_s=(120,128,0,0)` — smoother than neutral: roughness≈0.28 vs neutral≈0.70, dielectric F0, no
metal/emission — plus a mild `_n` bump) can be compared against the vanilla capture from the same
max-quality-smoke pose on the same final build family (`fleet-emission-fixed-off` vs
`fleet-round26-timing`, both 2560×1440):

- full-image mean absolute diff **1.193/255**, p50 1, p95 5, p99 11, max 130, **22.8% pixels >2**;
- wall region mean abs 1.024 (p99 7; mean **65.63** pack vs **65.83** vanilla);
- grass region mean abs **2.331** (p99 13; mean 94.66 pack vs 94.31 vanilla);
- sky mean abs 0.72 (p99 4; mean 209.60 vs 209.55 essentially unchanged).

This is the first clean, non-blown-out evidence that the per-texel LabPBR maps genuinely affect the
rendered path output without a global brightness shift: local specular/roughness/normal changes
concentrated on lit terrain (grass/leaves strongest), sky unchanged, means stable. It corroborates
round 25's emissive A=0→100 result and replaces the previously retracted synthetic-pack claims with
valid post-fix evidence. Captures:
[mild pack](evidence/fleet-labpbr-mild-20261221.png),
[vanilla baseline](evidence/fleet-labpbr-mild-vanilla-baseline-20261221.png).

No new code or live relaunch this round; round-27 live client remains running on the final build,
max-quality all-on, config aligned. Caveat: this is still a synthetic all-block extreme palette
(uniform smoothness/bump), not a realistic production LabPBR pack; look-dev remains open.

## Goal round 29 — legacy block-average LabPBR decode aligned with LabPBR 1.3

`legacy-emissive-contract` fixed the remaining old-contract decode in `LabPbrSidecar.average`
(CPU block-average material rows used when the per-texel `_s` atlas is not bound/valid):

| `_s` channel | Old block-average | New (LabPBR 1.3, mirrors `LabPbrAtlas`) |
|---|---|---|
| R | `1 − mean(R/255)` | per-texel roughness `clamp((1−R/255)^2, 0.04, 1)`, equal-weight mean, final clamp `[0.04, 0.97]` |
| G | continuous `mean(G/255)` | metal fraction = count(G ≥ 230)/samples; G 0..229 dielectric |
| B | treated as emissive | **not read for emission** — porosity 0..64 / subsurface 65..255, carried only |
| A | opacity weight; a<8 skipped; all-transparent → null | **1..254 = linear emissive A/255; 255 ignored; 0 valid neutral data**; equal weight |

Neutral `(42,128,0,0)` → roughness `(1−42/255)^2 = 0.6977` (code 178), non-metal, emission 0;
missing `_s` defaults remain 0.70/0/0. Packing/ABI unchanged (roughness 8-bit, metal 4-bit,
emissive 8-bit). F0 note: block-average flags have no F0 field; shader `LoadMaterial` keeps its
dielectric default/heuristic (0.04, 0.055 specular, 0.07 glass) and blends toward base albedo by
averaged metal fraction; exact per-texel F0 is atlas-only. Java-only, one-shot per block during
material scan, no per-frame cost. `LabPbrSidecarTest` rewritten to **13** LabPBR 1.3 tests (alpha
100→emissive100/255, 254, 255→0, 0 valid, B never emits, G threshold 229/230/255 & 0.75 fraction,
neutral→0.6977, equal weights, first animation frame, PNG round trip); Java full suite **139 tests,
0 failures**, build OK. Docs P-020c-LABPBR §3/§6/§10 and PT-08 updated. Residual: block-average
dielectric F0 heuristic remains; metalness/emission are spatial averages; no in-world fallback
appearance A/B (atlas-bound route validated in rounds 25/28); stale historical prose in
STAGE-C/STATUS/LabPbrAtlas javadoc.

**Final live `fleet-round29-live`:** vanilla (no sidecars → neutral defaults unchanged), new jar +
DLL `13cf6344…`, timing off, **32.5 fps**, masks raw/resolved **1.0000**, clean live
[evidence/fleet-round29-live-20261221.webp](evidence/fleet-round29-live-20261221.webp); client
running max-quality all-on with config aligned.

## Restart round 31 (post-30 extension) — goal resumed, fleet relaunched, smoke diagnosis, padding extrusion and 64-slot proxy capture

User asked to restart the fleet and keep going. Goal `goal-bd5e861a-4aed-4352-8368-b639eaf81a03` was
edited from maxGoalRounds 30 → **120** (objective extended with the factory-loop/fps/material/
full-primary/NRC/geometry/timing remainder) and resumed active. Timeline was reweighted with new
open leaves (`smoke-fps-gate`, `labpbr-padding`, `block-entity-proxies`, `nrc-fixed-ab`,
`full-primary-quality`); the old 0.8 progress was replaced by **0.381**, reflecting remaining work
rather than completed slices. Three workstreams ran in parallel: `smoke-fps` (bench/factory
diagnosis), `labpbr-padding` (Java), `block-entity-proxies` (Java/native/shader).

### Factory smoke fps gate — measurement-validity diagnosis, passing run reproduced

`smoke-fps` full write-up: [evidence/SMOKE-FPS-DIAGNOSIS-2026-12-21.md](evidence/SMOKE-FPS-DIAGNOSIS-2026-12-21.md).

- **Not config contamination / not a recent-code regression.** Failing `smoke_check-a2` JSONL
  effectiveConfig: `render_scale=67, rt_path_trace=0, rt_denoise=1, amd_fg=1, rt_nrc=1, rt_samples=4,
  lod_enabled=0, rtx_*=0, rt_lighting=0`; zero `[rt-path-trace]` lines, RR hybrid dispatch confirmed.
  `bench.ps1` pins shipped profile every run.
- **Single tiny window is unstable:** smoke is one 75-frame window (0.45–2.36 s) after a 120-frame
  warm-up. Same DLL + same profile across 12 direct launches: **103.2, 46.8, 56.4, 178.5, 190.9,
  70.7, 66.5, 31.8, 105.8, 119.2, 44.2, 88.8 fps** (~6× spread; ~50→119 within one launch);
  p50 4.56–31.44 ms. Focus does not predict speed; `-MaxFps 240` not the cause. Historical rows
  since 12/14 show same 26.7–110.3 spread. ADL PMLog showed ~1635–1655 MHz in both fast and slow
  runs (one 2592 MHz transient), so GPU clock alone not proven; present pacing/DWM/CPU scheduler
  remain candidates. `docs/PERFORMANCE-GUARDRAILS-2026-12-14.md` §1.4–1.5 already documented this.
- **Stale baseline is real:** baseline DLL `57c15dcd` / jar `3a7ec822` from 12/14 lacks newer
  fields (nrc_gain=25, no hand strength/lod/path_trace/sharpness); check.ps1 still gates fps
  against its 118.8 even when marked invalidated.
- **Passing run reproduced after stopping tracked client and gracefully closing an idle unowned
  PrismLauncher GUI (no javaw):** `RUN-20261221-094706-0d82f9` **verdict pass** on attempt 1 —
  **fps 103.2**, p50 9.40 ms, masks **0.3103/0.3030**, all guards pass, focus False/False.
  Report copied [evidence/factory-smoke-restart-pass-20261221.json](evidence/factory-smoke-restart-pass-20261221.json).
  That run's rebuilt DLL is **c8764acf57c55f667b455f1d281d9812e748d026b6d8e7b81cda96ad708185d8**,
  byte-identical to the clean rebuild after integrating both sibling changes this round — so the
  pass applies to the committed integrated content. **Caveat:** single-window variance means this
  is not a stable gate; do not silently refresh the baseline. Recommended next: make `check.ps1
  -Fast` take median of n≥3–5 same-DLL launches with ≥600–1800-frame warm-up, ≥2 s wall window,
  `-MaxFps 240`, recording gfxclk/power/maxFps/vsync/focus and spread; only then record a new
  canonical baseline with explicit owner permission.

### LabPBR sidecar padding edge-extruded

`labpbr-padding` updated `LabPbrAtlas`/`LabPbrAtlasLoader`: per-atlas painted bitsets; after all
content blits, each `_s` and `_n` sprite's padding ring (up to the padded UV-basis rect) is filled
by clamped edge replication into still-neutral/unpainted texels only; zero padding is a no-op;
animation still first frame. Summary adds `uvPadExtruded=<n>`. Java tests: `LabPbrAtlasTest` 13,
`LabPbrAtlasLoaderTest` 5; full Java suite **152 tests, 0 failures** (three agents' additions
combined; `PathTraceEntityCaptureTest` 10).

Runtime on integrated DLL `c8764acf…` with synthetic all-1322-block A=100 pack:
`LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
size=4096x4096 _s.emissiveTexels=3610624 _s.alpha255=0 uvOriginPadded=3976 uvOriginPadMax=16px
uvPadExtruded=6117376 (2164 ms)` — thousands of ring texels per sprite extruded (ring now
counted as painted). Alpha probe (`DX12_PT_LABPBR_DEBUG=alpha`, `EMISSION_DEBUG=1`): wall mean
**79.11/255**, max **99**, p99 90, nonzero **93.4%**; grass mean 13.75, max 99, p99 91, nonzero
94.6%; sky sentinel 35.33. Pre-padding alpha capture (`fleet-labpbr-alpha-fixed`) vs post-padding
diff: full mean abs **5.1924/255**, p95 36, p99 88, max 101, **16.3% pixels >2**; wall mean
75.79→79.11 (p99 diff 88), grass 15.61→13.75, sky identical. Mechanism + rim effect verified;
extreme synthetic pack only, production pack look-dev still open. Capture
[evidence/fleet-round31-padding-alpha-20261221.png](evidence/fleet-round31-padding-alpha-20261221.png)
(row mask telemetry again flaked to 0.0/missing despite valid nonblank capture). Pack removed,
options restored.

### Proxy capture expanded to 64 slots with block-entity and held-item kinds

`block-entity-proxies` changed Java `PathTraceEntityCapture`/`Dx12RtShadowDriver`, native
`rtpso::ENTITY_BOX_CAPACITY`, RT `accel.rs`, `path_trace.rs`, shader kinds and docs
`renderer/docs/P-021c-BLOCK-ENTITY-HELD-ITEM-PROXIES.md` (+ P-021b pointer):

- Capacity **32 → 64** everywhere; t6 buffer `4 + 64×16 = 1028` floats = 4112 bytes (was 516
  floats/2064 B); ABI signature unchanged; shader reads proxy slots dynamically (no fixed array).
- Kinds: `0` entity, `1` dropped item, `2` particle, **`3` block entity**, **`4` held item**;
  parser clamps to 4. Capture priority: entities ≤24 → block entities ≤32 → held items ≤2 →
  particles fill remaining (≥6 slots stay for particles); entity/block-entity candidates sorted
  nearest-first deterministic, particles keep queue order; same 48 XZ/32 Y radius; camera-box
  overlap, invisible/spectator/removed skipped.
- **Block entities:** MC 26.4 has no `BlockEntity.getRenderBoundingBox`; capture loaded full
  chunks' `LevelChunk.getBlockEntities()`, bounds = 1×1×1 block cell AABB inflated 0.002; tint =
  `BlockState.getMapColor(level,pos)` channels ×0.8 (neutral fallback); emission =
  `getLightEmission()/15` (shader ×4 reaches LabPBR ceiling). Conservative cell AABB is not exact
  for renderers extending multiple cells; flat proxy cubes, not meshes.
- **Held item:** first-person main/off-hand non-empty stacks → up to 2 kind-4 boxes at camera
  forward 0.72, right ±0.32, up −0.28, half extents 0.14×0.18×0.14; axis-aligned approximation
  near camera; third-person none. It is an opaque main-TLAS instance (may cast a small box
  shadow/reflection).
- Shader roughness by kind (item 0.62 generic, block entity 0.68, held item 0.55, particle 0.80,
  thin-box 0.90); all PRXY flat-opaque branch as before. Tests: `PathTraceEntityCaptureTest` 10,
  redstone-rt **220**, native 88 (+22 ignored), shaders green; full Rust workspace green, ABI
  check OK (`java=206 exports=199 manifest=208 unaccounted=0 additions=9`).
- **Runtime proxy log on integrated DLL:** `[rt-path-trace] entity proxies: entities=0
  blockEntities=0 heldItems=0 particles=64 boxes=64 cap=64` (both synthetic run and vanilla live)
  — capacity 64 now exercised by particles (was capped at 32). At the template pose there were
  no entities, no block entities in range and no held item in hand, so **blockEntities>0 and
  heldItems>0 capture branches remain unit-tested only, not in-world observed**. Visual/fps
  acceptance of those branches open; no regression at this pose.

### Final state this round

- Integrated build: release DLL **`c8764acf57c55f667b455f1d281d9812e748d026b6d8e7b81cda96ad708185d8`**;
  jar with 152 Java tests; `cargo fmt --check` OK; full Rust workspace green; ABI check OK.
- **Live `fleet-round31-live`:** vanilla factory instance, max-quality all-on, timing off,
  **29.9 fps**, masks raw/resolved **1.0000**, clean live
  [evidence/fleet-round31-live-20261221.webp](evidence/fleet-round31-live-20261221.webp); config
  aligned; options `resourcePacks:[]`; client left running.
- Goal remains **active** (rounds 31/120). Open leaves: robust smoke measurement/baseline,
  in-world block-entity/held-item proxy acceptance, NRC fixed-frame A/B, full-primary quality,
  realistic LabPBR look-dev/coloured F0, non-proxy meshes, world/raster timing labels, owner gates.

## Round 32 — NRC fixed-gate attribution control + robust multi-launch smoke fps gate

### NRC fixed-gate A/B (`nrc-determinism`)

- Added opt-in env **`DX12_NRC_FIXED_GATE=<0..1>`** in `ffx::radiance_cache` (`radiance_cache.rs`,
  read once per process): on every path-trace bridge frame `Misc5.z` is pinned to the value
  (coverage ramp/confidence bypassed; stage plan >0 full-grid / ==0 sampled-only early-out).
  Bridge-entry reset still happens once; a reset lock drops later resets while active and logs
  `reset suppressed by fixed-gate lock …`. Invalid/out-of-range values ignored with one log.
  Unset/empty leaves production path unchanged. Hybrid NRC untouched. Tests: redstone-ffx
  **151** (4 new), rt 220, native 88, shaders green. Doc `renderer/docs/NRC-PATH-BRIDGE-TUNING.md`
  new section; scenario `bench/scenarios/nrc-fixed-gate.json` (same max-quality profile as
  `max-quality-nrc-gate1`, warmup 3600, samples 1, capture on, **amd_fg 0** so capture is a rendered
  frame; id `path-trace-nrc-fixed-gate`, 1280×720).
- **Runtime paired captures** on DLL `6b5251fdc9b129c946012ca3a1c6dfee600f2a1d28e060e9a51197cbf2ace6b2`
  (no FG; two separate launches, env 1 then 0):
  - gate=1: 40.14 s, **100.6 fps**, masks raw 0.9440 / resolved 0.0000 (resolved telemetry missing),
    capture ok; gate=0: 42.80 s, **92.6 fps**, masks raw 0.9440 / resolved 0.0000, capture ok.
  - diag: `fixed-gate control ARMED (DX12_NRC_FIXED_GATE=1.0000) … resets suppressed after the
    bridge-entry reset (#3 at frame 397)` and `…=0.0000 … (#3 at frame 401)`; sampled periodic
    frames through 4140 show `gateLock=fixed` and `bridgeGate=1.0000 targets=full-grid` vs
    `bridgeGate=0.0000 targets=sampled-only`. One later `RESET #4 reason=init` at frame 4180 appears
    after the last sampled periodic frame (teardown/re-entry not isolated) — the lock held across
    the sampled window, but the session tail needs confirmation.
  - **gate1 vs gate0 image:** full mean abs **1.0193/255**, p50 0, p95 5, p99 9, max 56,
    **29.66% pixels >1**, **19.83% >2**. Wall mean abs 0.928 (p99 8; signed mean +0.231, 66.042 vs
    65.811); grass 1.1184 (p99 7; signed −0.272; 94.666 vs 94.938); sky 0.4241 (p99 15; signed +0.017,
    212.913 vs 212.896 — residual cloud drift). Both arms run the same Java NRC additive pass and
    differ only in `GiTex`/gate value; earlier non-matched on/off captures were mean abs 1.19, p99 22,
    49.7% >2. Attribution is tighter now, but vanilla clouds/dynamics still contribute residual;
    NRC correction is bounded/small (p99 9/255) with no global brightness shift. Evidence
    [gate1](evidence/fleet-nrc-fixed-gate1-20261221.png),
    [gate0](evidence/fleet-nrc-fixed-gate0-20261221.png). Not an NRC performance A/B (gates run
    inference/training).

### Robust multi-launch smoke fps gate (`smoke-gate-robust`)

- `scripts/check.ps1 -Fast` now defaults to **3 same-build launches**
  (`-SmokeFpsRepeats 3`, allowed 3–9) of `bench/scenarios/smoke-fps.json` with **600-frame warm-up
  and 600-frame fps window**, `maxFps=240`; reports every launch + **median**, min/max, range,
  spread % (range/median), p50 median, focus, maxFps, baseline delta; records
  `bench/matrix-<Tag>.fps-summary.json`. Rejects short windows/warm-up, invalid fps, missing focus,
  mixed DLL/jar-name/effective profiles, incomplete launches. Gates median against unchanged
  baseline `t-09000` within unchanged 15% tolerance; masks/log gates unchanged; baseline/policy
  untouched. `-KeepClient` applies only to final launch; `-DryRun` shows plan. `scripts/bench.ps1`
  adds `-WarmupFrames/-FpsFrames/-Samples/-SampleStride` with validation. Pure aggregation library
  `scripts/smoke-fps-lib.ps1` + tests **38 checks PASS**; `check.ps1 -SelfTest` 45 checks PASS;
  `factory/cli.py selftest` **36 tests OK** (three new factory tests). Docs
  `docs/SMOKE-FPS-MEDIAN-2026-12-21.md`, `docs/HARNESS.md`.
- **End-to-end runtime** `scripts/check.ps1 -Fast -SmokeFpsRepeats 3 -InstanceId DX12-26.4-factory
  -PidScoped -ClientStateFile bench/check-client-state.json` on DLL `6b5251fd…` + jar
  `b2938d16e0fbed01`: three launches **200.1, 212.6, 218.1 fps**, **median 212.6 fps**, range 17.9,
  **spread 8.4%**, p50 median 4.29 ms; windows 2.79–3.04 s, 605–609 measured frames after 600 warm-up,
  focus true/all frames. Masks raw **0.308**/resolved **0.303** coverage within 10%. Numeric fps gate
  **FAIL: +79.0% off baseline 118.8** — the stale baseline is invalidated (current DLL/jar vs
  `57c15dcd…`/`3a7ec822…`) and the symmetric tolerance fails even though current is much faster.
  This is honest evidence the old baseline must be refreshed with owner permission; no silent
  baseline edit was made. Summary [evidence/smoke-fps-median-20261221.json](evidence/smoke-fps-median-20261221.json),
  run log [evidence/smoke-fps-median-run-20261221.log](evidence/smoke-fps-median-run-20261221.log).

### Final state round 32

- **Final build:** DLL **`6b5251fdc9b129c946012ca3a1c6dfee600f2a1d28e060e9a51197cbf2ace6b2`**
  (includes NRC fixed-gate control; Java unchanged 152 tests; Rust ffx 151 / rt 220 / native 88 /
  shaders green; fmt OK; ABI unchanged). Commit to follow.
- **Live `fleet-round32-live`:** vanilla factory instance, max-quality all-on, timing off,
  **30.0 fps**, masks raw 0.9600 / resolved 0.9150, clean live
  [evidence/fleet-round32-live-20261221.webp](evidence/fleet-round32-live-20261221.webp); config
  aligned, options `resourcePacks:[]`. Client left running.
- Goal active (round 32/120). Next: confirm NRC gate tail reset behavior, owner-approved baseline
  refresh, full-primary quality, in-world proxy acceptance, realistic LabPBR look-dev.

## Round 33 — full-primary quality slice: auto exposure, guide-aware denoise, Reinhard option

`full-primary-look` implemented a Java-only quality slice inside `Dx12PathTracePass` full-primary
pipelines (no Rust/HLSL/ABI change; default guided path untouched):

- **Auto exposure (default ON for full-primary only):** `TONEMAP_FULL_PRIMARY_TEMPLATE_PS` evaluates
  the same 8×8 stratified grid of `LinearColor.Load` points per tone-map pixel (no extra pass,
  buffer or readback). Luminance clamped `[0.01,64]`; samples with `lum ≤ 0.75` used when ≥8/64
  remain (exclude bright sky/highlights), otherwise full-frame; geometric mean; `autoGain =
  clamp(key / max(avgLum,0.01), 0.05, 8.0)`; manual `DX12_PT_FULL_PRIMARY_EXPOSURE` (default 1.0)
  applied after auto gain as bias. Env `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE` unset/blank = on,
  `0/off/false/no` = off; `DX12_PT_FULL_PRIMARY_AUTO_KEY` positive finite default **0.10**.
- **Guide-edge-aware denoise (default strength 1.0):** 3×3 filter in `FULL_PRIMARY_PS` after
  re-applied reconstruction, before emission addition. Neighbours reconstructed with the same
  guide-reapply-once contract; coverage-sentinel mismatch skipped so sky/covered silhouettes never
  blend; weight `exp(-d2/(2·0.12²))`, `d2=|dAlbedo|² + 2·dF0²`, centre weight 1; strength lerp.
  Env `DX12_PT_FULL_PRIMARY_DENOISE` in `[0,1]` or on/off.
- **Tone-map option:** `DX12_PT_FULL_PRIMARY_TONEMAP=aces|reinhard` (unknown → ACES); classic
  Reinhard `x/(1+x)` before the single sRGB encode.
- Stage-C history unchanged (same camera gate/relative clamp/0.65 mix); full-primary log now
  reports `autoExposure=on autoKey=0.1 tonemap=aces denoise=1.0 … formula=…+primaryEmission; sky=
  DirectDiffuse.rgb; emission=u10 linear-HDR added before transfer=autoExposure*exposure->ACES->sRGB;
  history=Stage-C`. All `PT_FULL_*` defines are prepended only to full-primary pipelines; guided/
  material-debug/emission-debug sources unchanged when env unset.
- Tests: new `PathTraceFullPrimaryQualityTest` 4 tests; Java full suite **156 tests, 0 failures**;
  DXC extracted preview matrix **46 variants compiled, 0 failures**; redstone-rt 220/native 88
  regression checks green. Docs PATH-TRACE-PREVIEW-MODES §3.1/3.3/3.4/§8 + PT-08 updated.
- **Runtime** (DLL `6b5251fd…` + rebuilt jar, env only `DX12_PT_FULL_PRIMARY=1`, max-quality
  all-on): log shows `autoExposure=on autoKey=0.1 tonemap=aces denoise=1.0 … primaryEmission …
  emission=u10 linear-HDR added before transfer=autoExposure*exposure->ACES->sRGB; history=Stage-C`;
  **30.7 fps**, masks raw/resolved **1.0000**, capture ok. Compare same-pose captures:

| Capture | mean RGB | median luma | p90 luma | dark (<8) frac | clip ≥250 frac |
|---|---:|---:|---:|---:|---:|
| old full-primary R19 (manual 1.0, no denoise) | 52.13 | 15.19 | 160.34 | 22.08% | 0% |
| manual exposure 2.0 (auto off, denoise default in new build) | 69.68 | 28.85 | 201.69 | 8.29% | 0% |
| **new auto default (key 0.10, denoise 1.0)** | **94.83** | **57.18** | **229.52** | **3.96%** | **0.24%** |

  Auto mode makes the path-only image substantially brighter/readable (mean +82% vs R19,
  dark pixels 22.1%→4.0%) with only 0.24% ≥250 clipping. Visually terrain/textures are now legible
  in path-only output; **still not production quality**: silhouette/water raggedness, black holes
  and noise remain, no raster carrier/textures/entities beyond path guides. Full-primary remains
  opt-in experimental. Evidence [old R19](evidence/fleet-full-primary-vanilla-20261221.png),
  [manual e2](evidence/fleet-full-primary-manual-e2-20261221.png),
  [auto new](evidence/fleet-full-primary-auto-20261221.png). Auto/denoise cost is unmeasured
  (64 loads/logs per tone-map pixel + up to ~40 loads per full-primary pixel; env opt-outs exist).
- **Final live `fleet-round33-live`** (default guided, vanilla, new jar, DLL `6b5251fd…`, timing off):
  **33.5 fps**, masks raw/resolved **1.0000**, clean live
  [evidence/fleet-round33-live-20261221.webp](evidence/fleet-round33-live-20261221.webp); config
  aligned, options `resourcePacks:[]`; client running max-quality all-on.
- Goal active. Next: measure full-primary auto/denoise cost and tune noise further; confirm NRC
  tail reset; owner baseline refresh; in-world block-entity/held-item proxies; realistic LabPBR.

## Round 34 — full-primary tuning/cost measurements + reusable LabPBR test-pack tool

### Full-primary variants and GPU cost (same DLL `6b5251fd…` + full-primary jar)

- **Auto-key 0.05** (`fleet-full-primary-auto-k05`): 31.3 fps, masks 1.0, capture ok. mean RGB
  **72.25**, median luma **32.96**, p90 202.61, dark<8 **7.0%**, clip ≥250 **0%** — darker and less
  bright than key 0.10, but still much improved over old R19 (mean 52.13, median 15.19, dark 22.1%).
  Evidence [evidence/fleet-full-primary-auto-k05-20261221.png](evidence/fleet-full-primary-auto-k05-20261221.png).
- **Auto key 0.10 + Reinhard** (`fleet-full-primary-reinhard`, env `DX12_PT_FULL_PRIMARY_TONEMAP=reinhard`):
  31.8 fps, masks 1.0, capture ok. mean RGB **86.55**, median luma **59.84** (higher midtone than
  ACES 57.18), p90 **185.88**, p99 **219.52**, dark<8 **2.33%** (best), clip ≥250 **0%** — less
  blown sky/highlights, all pixels below clip, slightly lower mean than ACES 94.83. This is a
  better-balanced optional look; default remains ACES key 0.10. Evidence
  [evidence/fleet-full-primary-auto-reinhard-20261221.png](evidence/fleet-full-primary-auto-reinhard-20261221.png).
- **Cost isolation** (`-GpuTiming`, same max-quality pose/scene; `gpuFrameMs` mean / `path_trace`
  mean / fps as recorded under timing):

| Full-primary config | fps | gpuFrame mean | p95 | path_trace | path_trace_rr | nrc_update |
|---|---:|---:|---:|---:|---:|---:|
| old: auto off, exposure 1.0, denoise off | 31.87 | **28.357** | 30.938 | 12.324 | 6.608 | 7.598 |
| auto exposure on, denoise off | 30.69 | **29.175** (+0.818) | 35.723 | 12.854 (+0.530) | 6.629 | 7.674 |
| auto exposure on + guide denoise 1.0 (new default) | 25.65 | **33.102** (+4.745 vs old) | 38.960 | 16.660 (+4.336) | 6.751 | 7.659 |

  Auto exposure (8×8 loads/logs per pixel) costs ~**0.8 ms** GPU frame (~2.9%). Default 3×3
  guide-aware denoise costs a further ~**3.9 ms** (~12% frame), measured within `path_trace`/total
  timing; both are default-on only for opt-in full-primary and have env opt-outs
  (`AUTO_EXPOSURE=0`, `DENOISE=0`). Default guided preview unaffected. Evidence JSONL:
  [old](evidence/fleet-full-primary-timing-old-20261221.jsonl),
  [auto-nodenoise](evidence/fleet-full-primary-timing-autonodenoise-20261221.jsonl),
  [auto+denoise](evidence/fleet-full-primary-timing-auto-20261221.jsonl).

### Reusable LabPBR test-pack tool (`labpbr-pack-tool`)

- New committed `scripts/labpbr_test_pack.py` (stdlib + Pillow) with `build/install/uninstall/status`
  and modes `mild` (`_s=(120,128,0,0)`, `_n` ±24), `metallic` (`(230,245,0,0)`, ±72), `emissive`
  (`(120,128,0,100)`, ±24), `realistic` (117 selected block sprites, non-metal/non-emissive,
  category smoothness: grass 64, leaves 50, planks 150, log 100, water 240, stone 90, dirt 80;
  `_n` ±12). All real-jar builds succeeded: mild/metallic/emissive 1322 sprites/2644 sidecars/3967
  entries; realistic 117 sprites/234 sidecars/352 entries; valid zip and metadata 104/[104,0].
- `install` validates zip metadata, backups `options.txt` once to `options.txt.pre-labpbr-test`,
  sets resourcePacks `["vanilla","file/LabPBRTest.zip"]` preserving others; `uninstall` restores
  backup or removes only entry, deletes zip+backup; refuses differing backup without `--force`;
  `status` read-only. Unit tests **17 tests OK** on temp dirs plus a disposable-instance
  install/status/uninstall roundtrip restoring original options SHA-256. Docs
  `docs/LABPBR-TEST-PACK-TOOL.md`; P-020c-LABPBR §12. **Not yet run against the real live instance
  this round** (agent forbidden; lead has not installed these modes yet); `realistic` is still a
  hand-picked synthetic subset, not photometric ground truth. Generated temp zips not committed.

### Final state round 34

- Lead relaunched live after user accidentally exited the client; stale background bench job was
  killed, no owned client remained, then fresh launch succeeded. **Live `fleet-round34-live`**:
  default guided, vanilla factory instance, max-quality all-on, timing off, **30.4 fps**, clean live
  [evidence/fleet-round34-live-20261221.webp](evidence/fleet-round34-live-20261221.webp). That row's
  mask telemetry again read 0.0/missing; screenshot clean and previous runs with same build/jar
  read 1.0000. Config aligned; pack/options untouched (`resourcePacks:[]`). DLL `6b5251fd…` + jar
  with Java 156 tests. Goal active; next: try `realistic` pack in-world through the new tool,
  consider Reinhard as full-primary default, continue material/geometry/timing backlog.

## Round 35 — realistic synthetic LabPBR pack exercised in-world through the new tool

- Used the committed tool for real: `scripts/labpbr_test_pack.py build --mode realistic` →
  117 textures / 234 sidecars / 352 zip entries (115,760 bytes); `install --instance-dir
  …\instances\DX12-26.4-factory` backed up options once, wrote resourcePacks
  `["vanilla","file/LabPBRTest.zip"]`; `status` confirmed; after the run `uninstall` restored
  `options.txt` from backup, removed backup and zip, status shows `resourcePacks: []`, no backup/zip.
  Real-instance install/status/uninstall roundtrip is now verified.
- **Runtime** (`fleet-labpbr-realistic`, default guided, max-quality all-on, DLL `6b5251fd…` + jar):
  log `path-trace LabPBR sidecar atlases: sprites=1566 labpbr_s=117 labpbr_n=117 decodeFail=0 flags=3
  size=4096x2048 _s.emissiveTexels=0 _s.alpha255=0 uvOriginPadded=1566 uvOriginPadMax=16px
  uvPadExtruded=584704 (335 ms)` — only the selected 117 sprites carry sidecars, all non-emissive,
  padding extruded in the smaller 4096×2048 atlas. Row: 25.0 rendered fps, 16.26 s, masks
  raw/resolved **1.0000**, capture ok. Capture
  [evidence/fleet-labpbr-realistic-20261221.png](evidence/fleet-labpbr-realistic-20261221.png)
  looks natural/vanilla-like, clean, no blow-out or black emission patches.
- Versus the vanilla baseline capture from the same pose/build family (`fleet-round26-timing`):
  full mean abs **10.6998/255**, p50 4, p95 38, p99 112, max 230, >1 79.88%, >2 73.83%; wall mean
  abs 9.687 (p99 50; mean 65.83 vanilla → 63.86 pack, signed −1.97); grass 12.933 (p99 83; 94.31 →
  96.80, signed +2.49); sky 7.063 (p99 53; 209.55 → 212.57, signed +3.02). Wall/grass shifts are
  moderate with no blown-out global shift; sky/cloud drift and the pack's selected texture overrides
  contribute to the full-image difference, so this is not an isolated photometric material A/B.
  The pack remains hand-picked synthetic smoothness values (non-metal, non-emissive), not a real
  LabPBR production pack; realistic look-dev continues.
- Cleanup: pack uninstalled, options restored, backup/zip gone. **Final live `fleet-round35-live`**:
  default guided, vanilla, max-quality all-on, timing off, **28.9 fps**, masks raw/resolved
  **1.0000**, clean live [evidence/fleet-round35-live-20261221.webp](evidence/fleet-round35-live-20261221.webp);
  config aligned; client running. DLL `6b5251fd…` + jar (Java 156 tests); no code changes this round.

## Round 36 — `world_raster` GPU timing label landed; live flower-pose proxy artifact observed

`world-pass-timing` closed the main world/raster timing gap:

- New timing label **`world_raster`** (ordinal 15, appended; all existing labels unchanged). Measures
  the Java-emitted 26.4 main world render pass (`Solid`/`Main` descriptor): begins immediately after
  `dx12BeginRenderPass` returns, ends immediately before matching `dx12EndRenderPass`. Covers world
  raster draws inside that pass: sky/solid/cutout/translucent terrain, entities/block entities and
  main-pass features, binding/scissor changes. Excludes pass begin/end transitions/clears/restores,
  water mask, separate Sky/Clouds, Outline, See Through, Always on top, OIT, LOD, shader-pack, RT
  composite, FSR, HUD/GUI, depth/MV capture and native RT/FFX/NRC dispatches (26.4 records those
  after main pass closes, so no overlap/double-counting with existing labels). Disabled entirely
  when `DX12_GPU_TIMING` is unset (no JNI call, no label evaluation, no command-list change).
- New ABI-v2 export **`dx12GpuTimingScope(ctx, scope, begin)`** (scope 1 = world_raster) using the
  existing timestamp ring; query budget per slot `64 → 128` (heap 8×128, readback 8192 B) so two
  spans of all 16 labels + frame end fit (65 queries); header token `max_queries=128`; parser
  token-based. ABI regenerated: `java=207 exports=199 manifest=209 implemented=150 stubs=59
  unaccounted=0 additions=10` (new `dx12GpuTimingScope`). Factory policy pins still older
  (owner-gated).
- Tests: redstone-gpu timing **15** incl new scope selector/ordinal/report pins; native
  source-contract pin; new Java `Dx12WorldRasterTimingScopeTest` 4 tests; Java full suite **160
  tests, 0 failures**; rt 220/native 88 regression checks green; fmt OK. Docs GPU-TIMESTAMPS.md
  updated with boundaries, caveats, ABI.
- **Runtime `-GpuTiming` on rebuilt DLL `396c9ad87f6e0e56a6cad189175b666c5130734660a99d70d6f8ae03ee52378c`
  + jar (`fleet-world-raster-timing`, max-quality all-on):** 31.1 fps, masks raw/resolved 1.0000,
  capture yes, `gpuTimingEnabled=true`, **anomalies=0, dropped=0/0/0**. `gpuFrame` mean **29.592 ms**
  (p50 29.117, p95 34.223, max 39.025). Pass means: `path_trace` 13.395 (p95 15.671),
  `path_trace_rr` 6.554, `path_trace_rr_copy` 0.160, `nrc_update` 7.571 (p95 9.169), `fsr_upscale`
  0.690, `gbuffer` 0.171, `rt_build` 0.108, `present_blit` 0.016, `fg_prepare` 0.097, **new
  `world_raster` n=75 mean 0.259 ms, p95 0.295, max 0.330**. Raw row
  [evidence/fleet-world-raster-timing-20261221.jsonl](evidence/fleet-world-raster-timing-20261221.jsonl).
  This closes per-pass coverage for the main world raster pass; remaining excluded passes (water
  mask, separate sky/clouds, OIT, etc.) are documented but not individually labeled. No validation
  layer run; EndQuery inside open pass is valid D3D12 per source review but not debug-layer-observed.
- **Live `fleet-round36-live`:** relaunched on new DLL `396c9ad8…` + jar; row 30.6 fps, masks
  raw/resolved **1.0000**, timing off, config aligned; client left running. Clean-build live
  screenshot [evidence/fleet-round36-live-20261221.webp](evidence/fleet-round36-live-20261221.webp)
  was captured at a **flower/leaf-rich pose**, where it visibly shows **white/yellow speckled
  flat-cube artifacts around foliage/flowers** (persisting across two captures 2 s apart). This is
  not attributable to the timing build (timing off path has no JVM/native scope calls); likely the
  64-slot particle/ambient proxy cubes (white/yellow proxy colour) appearing at this pose and
  showing through the guided preview/RR. It was not visible at earlier wall/water poses. Recorded
  as an open proxy artifact to investigate/tune (particle proxy colour/emission/alpha/size or
  suppression of ambient particles); **not claimed clean**. The world template/pose was restored
  by the bench/check runs and the client left running.
- Goal active (round 36/120). Next: diagnose/fix the flower-pose proxy speckles, consider Reinhard
  default, confirm NRC tail reset, owner baseline refresh, coloured-metal F0, real meshes.

## Round 37 — user-reported motion overlay investigation (frame generation primary suspect)

**User report:** while moving, a white cloudy overlay that looks like screen-space
reflections/shadows/light lags behind by a couple of seconds; a new shadow/reflection “map”
projects from the bottom of the screen and slides into place when they stop, then re-projects
again on the next movement.

- Recovered the exact live garden pose from factory save player NBT (`players/data/…dat`):
  feet Pos `(68.1604, 69.0415, -300.8091)`, Rotation `(yaw 26.9999°, pitch 31.6500°)` → bench
  camera pose `[68.16, 70.67, -300.81, 27.0, 31.65]`. Added reproducible scenarios
  `bench/scenarios/garden-artifact.json` (static), `garden-motion-slow.json` (slow mouse-like
  yaw 0.12°/frame, pitch 0.02°/frame, capture during motion at garden pose) and
  `max-quality-motion-slow.json` (same slow motion at fixed smoke pose).
- **Static garden capture reproduces the white/yellow pixelated splotches** around foliage/flowers
  (`fleet-garden-static`, DLL `396c9ad8…`, 27.1 fps, masks 1.0000; capture
  [evidence/garden-artifact-static-allon-20261221.png](evidence/garden-artifact-static-allon-20261221.png);
  live proxy log `blockEntities=3 particles=61 boxes=64`). But:
  - with **`DX12_PT_PROXIES=0`** (all TLAS proxies off) the same splotches remain
    ([evidence/garden-artifact-noproxy-20261221.png](evidence/garden-artifact-noproxy-20261221.png));
  - with **`rt_path_trace=0`** (hybrid RR route, raster carrier) the same splotches remain
    ([evidence/garden-artifact-notrace-20261221.png](evidence/garden-artifact-notrace-20261221.png) —
    29.9 fps, masks raw 0.768/resolved 0.694 lower on hybrid);
  → the static splotches are **not TLAS proxy cubes** and are present in raster/hybrid content at
  this pose, likely vanilla ambient particles/flower foliage rendered by the raster carrier (the
  earlier round-36 “proxy artifact” attribution is corrected/retracted). They are distinct from
  the reported motion-lagging cloudy overlay.
- **Single-frame slow-motion captures could not reproduce the multi-second overlay:** all-on at
  fixed pose looked clean ([evidence/garden-artifact-motion-allon-20261221.png](evidence/garden-artifact-motion-allon-20261221.png));
  garden slow-motion FG-on (captured generated frame without HUD/crosshair) and FG-off (HUD present)
  both looked clean; RR-off (`rt_denoise=0 rt_hand_denoise=0`, path trace on, masks resolved missing)
  also clean ([nofg](evidence/garden-artifact-motion-nofg-20261221.png), [norr](evidence/garden-artifact-motion-norr-20261221.png)).
  FG diagnostics show interpolation was generally active (`interpolation dispatch #N -> OK`,
  `stats rendered… generated… uplift`, `prepareFail=0`) with brief motion-gate engagements at pose
  transitions; a single still cannot show temporal trailing, so this is inconclusive for the
  reported seconds-long overlay.
- **Live isolation test in progress:** relaunched live on the user's garden pose with **frame
  generation temporarily OFF (`amd_fg=0`)**, everything else max-quality (path trace, RR, NRC,
  RT shadows/reflections, FSR4). Row `fleet-diagnostic-nofg`: 29.6 fps, masks 1.0000, capture ok.
  User then moved the camera; two CUA captures ~1.2 s apart during movement looked clean
  landscape/trees with **no visible white overlay**: [evidence/live-nofg-user-moving-20261221.webp](evidence/live-nofg-user-moving-20261221.webp),
  [evidence/live-nofg-user-moving2-20261221.webp](evidence/live-nofg-user-moving2-20261221.webp).
  This points to **FSR frame generation / interpolated-frame path** as the primary suspect
  (generated frames are presented between rendered ones and the overlay lags on movement). It is
  provisional — needs user confirmation that the overlay is gone with FG off, and then a proper
  FG fix (motion-vector/UI composition/history/clock handling) before restoring all-on.
- **Current live state is a diagnostic profile:** max-quality all other features ON, `amd_fg=0`,
  client left running/config aligned at the garden pose for the user to confirm. This intentionally
  deviates from all-on until FG is fixed/cleared. No code change this round beyond added scenarios.
  Next: user confirmation → isolate FG stages (predict/prepare/interpolation/present callback,
  motion vectors on rotation, UI/HUD composition, generated-frame reuse) → fix or gate; revert
  diagnostic config to amd_fg=1.

## Round 38 — FSR frame-generation interactive-stability guard (mitigation) landed and live all-on again

`fg-motion-fix` audited `framegen.rs`, `capture.rs`, `motion.rs`, `mv_cs.hlsl`, native prepare/HUD
paths and Java present wiring. No single high-confidence matrix/jitter/HUD/reset-ring defect was
found: camera-only render-res MVs are jitter-free by construction, reset ring and callback/HUD
structure look consistent, and `fg_interp_gate_px` only gates large pixel displacement. Remaining
plausible FG mechanism is interpolation of camera-motion-unaware temporal content (moving
geometry/particles/foliage and slowly accumulating path-trace/RR shading history). Implemented a
**default-on interactive-stability guard** as mitigation and decisive runtime A/B:

- `motion.rs`: normalized `CameraOrientation`, sub-degree rotation delta (atan2 of trace/skew
  basis terms) + Euclidean translation delta.
- `framegen.rs`: `InteractiveGuardConfig/State` wired into `FramegenRuntime::prepare`;
  `frameGenerationEnabled=false` while moving/turning, 2 still frames required to resume; reset /
  fail-closed / teardown handled; counters and evidence. Env:
  - `DX12_FG_INTERACTIVE_GUARD` default **on**; `0/false/no/off` disables (old policy).
  - `DX12_FG_INTERACTIVE_GUARD_ANGLE_DEG` default **0.050° per rendered frame** (clamp 0.001–45).
  - `DX12_FG_INTERACTIVE_GUARD_TRANSLATE_BLOCKS` default **0.010 blocks/frame** (clamp 0.0001–16).
  - `DX12_FG_INTERACTIVE_GUARD_SETTLE_FRAMES` default **2** (clamp 1–30).
  Guard composes with `fg_interp_gate_px`; `amd_fg=0` bypasses. Still camera resumes previous 2x
  uplift after two still frames; moving frames present rendered rate (~1.0x). Trade-off documented:
  FG uplift is now a still-frame benefit; opt-out restores old behavior. Tests: redstone-ffx **157**
  (6 new guard tests), native 88, shaders green; fmt OK. Docs new `docs/FG-INTERACTIVE-GUARD.md`,
  updates AMD-FG-INTEGRATION / FG-SHADOW-ARTIFACTS / STATUS. Root cause not proven — guard is a
  mitigation and an A/B: if overlay persists with guard engaged, it is not FG interpolation.
- **Runtime guard verification** (`fleet-garden-fg-guard`, garden-motion-slow, all-on, rebuilt DLL
  `ef9b4e6fcda537a3c02f7f41c1473312e3b39d96ae5f1ccc38c44d0e342e9e68`, defaults): 24.9 fps,
  masks raw/resolved 1.0000, capture ok. Logs: `interactive guard: ON`; while still `interpolation=on
  guard=released guardRotDeg=0.000` with generated frames accumulating (e.g. rendered693 generated404);
  at rotation `rot=0.122deg (limit0.050)` guard **ENGAGED: interpolation suspended**, stats
  `interpolation=off guard=engaged guardRotDeg=0.122`, generated count frozen at464 between
  rendered834 and954; `released … stillFrames=2` when still; `prepareFail=0`. So interpolation is
  actually disabled during turning and resumes when still.
- **Live restored to all-on:** diagnostic `amd_fg=0` client stopped; relaunched on DLL `ef9b4e6f…`
  with **amd_fg=1 and guard default on**, all other max-quality features on. Row `fleet-round38-live`
  at garden pose: **29.9 fps**, masks raw/resolved **1.0000**, capture ok; config aligned all-on
  (`amd_fg=1`). Live screenshot [evidence/fleet-round38-live-20261221.webp](evidence/fleet-round38-live-20261221.webp)
  shows the garden pose with the same static raster splotches (separate issue). Client left running
  for user to move/turn and test the lagging overlay; if clean with guard engaged → FG confirmed
  and mitigation acceptable; if overlay persists → investigate RR/NRC/preview history next.
- Also saved a zoomed crop of the garden static splotches for later identification:
  [evidence/garden-artifact-splotch-crop-20261221.png](evidence/garden-artifact-splotch-crop-20261221.png)
  (pixelated white/yellow foliage-like clusters in front of a stone wall; present in raster/hybrid
  and with proxies off — not TLAS proxies, likely raster particle/foliage content).

### Round 39 — garden static splotches narrowed to raster cutout/crop content; live all-on + FG guard restored

- Repeated the garden static capture with **Minecraft particles disabled** (`options.txt
  particles:0`, restored afterward): splotches persist identically
  ([evidence/garden-artifact-noparticles-20261221.png](evidence/garden-artifact-noparticles-20261221.png),
  25.7 fps, masks raw/resolved 1.0000) — so they are **not Minecraft particles, not TLAS proxies,
  and not path trace**: they are raster-world content. The zoomed crop shows yellow/white pixelated
  crop/foliage-like quads against the stone planter — consistent with alpha-cutout/crossed-quad
  plant (e.g. wheat/crop) rendering exposing opaque/white texels or otherwise mishandling the
  cutout sprite in the raster carrier. Static garden issue remains open for raster cutout
  investigation; separate from the motion overlay.
- Live diagnostics: no guard-engaged events were logged during the user's live session yet (camera
  still); guard remains enabled by default. Client was briefly stopped for the particle test, then
  relaunched **all-on with FG guard** (`fleet-round39-live`, DLL `ef9b4e6f…`, garden pose): 26.4 fps,
  masks raw/resolved 1.0000, capture ok; config aligned all-on (`amd_fg=1`), options restored;
  client left running for user movement confirmation.

### Round 40 — garden static splotches resolved as normal vanilla crop/flower content (not a renderer bug)

- `raster-cutout-fix` audited the cutout path: 26.4 `terrain.fsh` has `#ifdef ALPHA_CUTOUT … if
  (color.a < ALPHA_CUTOUT) discard`; `RenderPipelines` supplies 0.5 for CUTOUT; `Dx12ShaderCompiler`
  offline produced HLSL with `if (color.w < 0.5f) { discard; }`; live log confirms
  `terrain_cutout_improved_fog COMPILE OK`. Atlas mip generation (`MipmapGenerator` DARK_CUTOUT)
  preserves coverage in offline probes; a hypothesized atlas-mip alpha erosion would have been the
  remaining suspect. Full write-up: `renderer/docs/GARDEN-SPLOTCH-DIAGNOSIS-2026-12-21.md`.
- **Decisive runtime test:** set Minecraft `mipmapLevels:0` (was 4), captured garden pose with
  all-on (`fleet-garden-mip0`), restored options. Capture
  [evidence/garden-artifact-mip0-20261221.png](evidence/garden-artifact-mip0-20261221.png) shows the
  **same yellow/white pixelated patches** (row 28.1 fps, masks raw0.926/resolved0.911 — lower mask
  coverage at mip0 is expected from texture/guide sampling, not the issue). So not mip erosion.
- Combined with particles:0 / proxies:0 / rt_path_trace:0 unchanged and zoomed crop showing golden
  wheat stalks and white garden flowers in rows beside the stone planter, the conclusion is that
  these are **normal vanilla pixelated crop/flower blocks in the user's garden**, not a renderer
  artifact. Earlier “proxy artifact”, “raster cutout bug”, and “ambient particle splotches” labels
  are retracted; the `proxy-artifact` leaf is closed as not-a-bug. The real reported issue remains
  the motion-lagging overlay (FG guard mitigation live).
- Client relaunched after the mip test: `fleet-round40-live`, garden pose, all-on (`amd_fg=1`, guard
  default on), DLL `ef9b4e6f…`, 29.0 fps, masks raw/resolved 0.957/0.940, capture ok; config
  aligned all-on, options restored (`mipmapLevels:4`, `resourcePacks:[]`), client left running for
  the user's movement test.

## Round 41 — coloured-metal F0 carried through RR specular guide and preview

`coloured-metal-f0` implemented a bounded full-RGB F0 slice while keeping the four RR signals
albedo-free and unchanged:

- **Shader:** `primarySpecularF0RGB = f0` for opaque/proxy (dielectric per-texel `G/255*0.08` or
  metal = base albedo colour) and `float3(F)` for water/glass/ice. RR specular guide **u9** now
  writes `RRGuideAlbedo(primarySpecularF0RGB)` → `rgb = sqrt(saturate(F0.rgb))`, `a=1` (FFX
  `specularAlbedo` layout). u6 and legacy in-band payload stay scalar `f0.x` fallback; no new UAV/
  register; UAV count 11/descriptors26 unchanged.
- **Native/ABI:** new additive export **`dx12RtPathTraceSpecularGuideCopy(ctx, tex)`** copies u9
  (RGBA16F, same render size) to Java target on same command list; counter; fallback false. ABI
  regenerated: `java=208 exports=199 manifest=210 implemented=151 stubs=59 unaccounted=0
  additions=11` (new specular guide copy).
- **Java preview:** RGBA16F `specularGuideTexture` at t8; `DecodeSpecularGuide = rgb²`; guided
  composite uses `NonNeg(ds+is) * specularF0` (float3); full-primary uses RGB F0 × signals and
  per-channel F0 deltas in guide-aware denoise; material-debug `F0View` shows true RGB F0 and
  `MetalLikely` uses max channel; scalar fallback exact if copy fails. One-shot log:
  `primary specular F0 guide=RGBA16F 2560x1440 native=u9 copy=dx12RtPathTraceSpecularGuideCopy
  preview=t8 layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated`.
- **Tests:** new Java `PathTraceColouredF0Test` 5 tests; Java full suite **165 tests, 0 failures**;
  redstone-rt **222**, ffx 157 (test-only pin update), native 88, shaders green; fmt OK; ABI check
  OK; 60 DXC Java preview variants compiled. Docs `docs/PATH-TRACE-COLOURED-F0-2026-12-21.md`,
  PT-01/PREVIEW-MODES/PT-08 updated. Residual: u9 shared read-only with RR (future FFX writing in
  place would contaminate preview), scalar fallback red-channel only, guide re-applies F0 not
  Schlick-at-VdotH, primary lobe selection still uses f0.x (unbiased/noisier for red-poor metals),
  extra full-res RGBA16F copy per frame unmeasured; underlying metallic/metal-likely heuristics
  unchanged.
- **Runtime — default guided on rebuilt DLL `04c1483ea9893436904596321b9b9724924440d720bb82821de4d4575bd8c912` + jar:**
  `fleet-coloured-f0-guided` at garden pose: 27.4 fps, masks raw0.928/resolved0.909, capture ok;
  log confirms Stage-C preview targets include full-RGB specular F0 guide + emission + dedicated
  guide, and `primary specular F0 guide=RGBA16F … native=u9 copy=dx12RtPathTraceSpecularGuideCopy
  preview=t8 layout=rgb:sqrt(F0_rgb),a:1` active (no fallback).
- **Runtime — material debug `f0` with metallic LabPBR pack** (`scripts/labpbr_test_pack.py build/
  install --mode metallic`, 1322 sidecars `_s=(230,245,0,0)`; `DX12_PT_MATERIAL_DEBUG=f0`,
  `fleet-coloured-f0-debug`): log `preview mode=MATERIAL_DEBUG value=f0 panels=[diffuseAlbedo|
  specularF0RGB|metal-likely]; history=off f0Guide=u9-rgb`; capture
  [evidence/fleet-coloured-f0-debug-20261221.png](evidence/fleet-coloured-f0-debug-20261221.png)
  shows **true per-material colour F0** (green leaves, brown wood, grey stone, white quartz,
  yellow/white crops) rather than replicated scalar grey — the u9 RGB F0 guide reaches the preview
  visibly. Pack uninstalled/options restored; synthetic extreme metallic palette, not production
  look-dev. Default guided/full-primary colour tint effect on ordinary materials is subtle; no
  claim of real gold/copper art tuning yet.
- **Live `fleet-round41-live`:** garden pose, default guided, all-on **with FG interactive guard**,
  new DLL `04c1483e…`, 29.0 fps, masks raw0.938/resolved0.923, capture ok; config aligned all-on,
  options `resourcePacks:[]`/`mipmapLevels:4`, client left running. Goal active.

## Round 42–44 — flat-colour box lab finally builds; ghostly overlay exposed on plain white wall

User suggested debugging in a controlled flat-colour box with different rotations/light instead of
busy forest scenes. First bench lab attempts hovered over ocean because **row `/fill` commands
did not materialize**: `Dx12BenchEntrypoint.cmd` called integrated-server commands directly on the
render thread and logged success with no warnings. Fixed `cmd` to submit on
`server.execute(...)` with a 10 s CountDownLatch wait, build a fresh CommandSourceStack inside the
server thread, and add timeout/exception warnings. Rebuilt jar. Lab now builds reliably (warnings
[]).

`bench/scenarios/flatbox-lab.json` (at safe arena 2000,100,2000, ≥256 blocks from baseline):
- force-loads 1990..2010, clears 1990..2010 × y97..120, lays a white-concrete floor at y97 and a
  single-pattern-free white-concrete wall z2005..2006 × x1994..2006 × y98..107;
- rows: static yaw0/pitch0, static yaw28, static pitch18, slow motion (0.12°/frame yaw, 0.02°
  pitch, capture during motion), fast motion (1.5°/0.08); all-on max-quality (FG guard on).
- **First successful run `fleet-flatbox-allon5`:** 5 rows, warnings[], fps 46.5 / 49.8 / 42.6 /
  40.5 / 30.3, masks raw/resolved **1.0000**, capture yes. The white room now renders in view —
  **and the plain white wall shows a large ghostly semi-transparent patterned overlay**
  (blocky terrain-like silhouettes + concentric ripples in rectangular panels; very obvious on the
  flat colour, exactly the kind of thing user described). Evidence
  [evidence/flatbox-allon-static-yaw0-20261221.png](evidence/flatbox-allon-static-yaw0-20261221.png).
- **Isolation so far on the lab artifact:**
  - `rt_nrc=0` (`fleet-flatbox-nonc`): same ghost overlay (46.4/47.2/41.8/36.6/34.2 fps, masks
    raw0.931/resolved0.916) → **not NRC**. [evidence/flatbox-nonc-static-yaw0-20261221.png](evidence/flatbox-nonc-static-yaw0-20261221.png)
  - `lod_enabled=0` (`fleet-flatbox-nolod`): same ghost overlay (46.2/48.0/44.4/40.5/40.2 fps,
    masks1.0000) → **not LOD**. [evidence/flatbox-nolod-static-yaw0-20261221.png](evidence/flatbox-nolod-static-yaw0-20261221.png)
  - Therefore the ghost is in the main raster/path-trace preview stack (or a lab-specific
    stale-geometry mismatch). Leading hypothesis: room blocks placed by `/fill` at runtime appear
    in raster carrier but the path-trace acceleration/hit-attribute scene for that far arena is
    stale/missing them, so path-trace guide/signals see through the fresh wall to old ocean/terrain
    patterns and overlay them on the raster wall. If so this is lab contamination, not the user's
    in-place scene bug — next A/B: `rt_path_trace=0` on flatbox (if ghost vanishes → path-preview
    overlay from stale RT geometry); rebuild room before renderer load / longer settle / move
    camera far and back to refresh RT scene; or run pure-raster (rt_shadows/rt_denoise/nrc/path off
    and amd_fg off, no RT) to confirm clean flat wall. The FG guard/overlay question still needs
    user movement result in the real world; guard remains live all-on.
- Motion-slow capture for reference:
  [evidence/flatbox-allon-motion-slow-20261221.png](evidence/flatbox-allon-motion-slow-20261221.png).
- Live restored after lab: `fleet-round44-live` on DLL `04c1483e…`, all-on with FG guard at garden
  pose, 28.8 fps, masks raw0.938/resolved0.920, capture ok; config aligned all-on. User's earlier
  coloured-tint screenshot saved [evidence/live-colourtint-user-20261221.webp](evidence/live-colourtint-user-20261221.webp);
  leading explanation is coloured indirect bounce/reflection on neutral canvas (not RGB F0 for
  dielectrics); tonal tuning/AB with rtx_reflections=0 still open.

### Round 45 — flatbox ghost isolated to plain raster rendering of freshly `/fill`-built blocks (not temporal layers)

Extended flatbox A/B (same lab, new bench command path):

- `rt_path_trace=0` (`fleet-flatbox-notrace`, hybrid raster carrier): same ghost overlay; 46.1/50.9/
  42.4/39.5/35.0 fps, masks raw0.614/resolved0.538 (hybrid mask coverage lower). Capture
  [evidence/flatbox-notrace-static-yaw0-20261221.png](evidence/flatbox-notrace-static-yaw0-20261221.png).
- `amd_fg=0` (`fleet-flatbox-nofg`): same ghost; 44.7/49.1/41.1/45.2/33.2 fps, masks1.0000.
  [evidence/flatbox-nofg-static-yaw0-20261221.png](evidence/flatbox-nofg-static-yaw0-20261221.png).
- **All renderer RT/RR/FG/NRC/LOD features off — plain raster only**
  (`rt_shadows=0 rt_denoise=0 rt_hand_denoise=0 rt_nrc=0 rt_path_trace=0 rtx_lights/sky/reflections=0
  amd_fg=0 lod_enabled=0`, `fleet-flatbox-rasteronly`): **same ghost overlay persists**; 47.6/48.4/
  42.2/44.1/36.8 fps, masks1.0000. Capture
  [evidence/flatbox-rasteronly-static-yaw0-20261221.png](evidence/flatbox-rasteronly-static-yaw0-20261221.png).
- Therefore the flatbox ghost is **NOT** FG, NRC, path trace, RR/RT denoise, reflections, LOD, or any
  temporal layer: it is in the **plain raster drawing of the freshly `/fill`-placed white-concrete
  room** (vanilla white_concrete texture is plain noise; raster panels show large atlas-like
  silhouettes + moiré rings spanning multiple blocks). Likely a lab artifact of building blocks at
  runtime in a far arena — rebuilt chunk vertex/UV/mip or atlas sampling corruption — or a real
  raster block-update/chunk-rebuild bug, distinct from the user's camera-motion overlay. It does
  **not** reproduce the user's temporal report and must not be claimed as it.
- Next lab step: build the flat room **before the client loads** (offline world edit or a dedicated
  lab save loaded directly) so generated chunks go through the normal disk/initial mesh path; then
  flat walls can cleanly test rotations/motion with FG guard on/off, amd_fg0/1, reflections0/1.
- Live restored: `fleet-round45-live`, garden pose, all-on with FG guard, DLL `04c1483e…`, 29.0 fps,
  masks raw0.920/resolved0.905, capture ok; config aligned all-on; client running. User still to
  report whether FG guard stopped the real-world motion overlay and how the coloured tent tint looks.

### Round 46 — saved-room revisit and upscaler-mode test

- Saved the filled room persisted; added `bench/scenarios/flatbox-loaded.json` (same pose yaw0 +
  yaw28, **no row commands/`/fill`**) and ran all-on: 46.3 / 49.0 fps, masks1.0000, capture ok.
  Ghost overlay persists identically when the room is loaded from disk
  ([evidence/flatbox-loaded-allon-20261221.png](evidence/flatbox-loaded-allon-20261221.png)) →
  not a runtime `/fill`/chunk-rebuild artifact.
- Changed upscaler path to `upscale_mode=1 upscale_sharpness=0` (CAS/bilinear route, `fleet-flatbox-cas`,
  44.9/48.9 fps, masks raw0.923/resolved0.905): ghost still present, bottom region now clearly shows
  coloured terrain/tree-like silhouettes and concentric rings across the white concrete wall
  ([evidence/flatbox-loaded-cas-20261221.png](evidence/flatbox-loaded-cas-20261221.png)) → not
  FSR4-NativeAA-only either. Combined with raster-only test, the flatbox ghost is in plain raster
  drawing of the arena room itself (possibly corrupted reconstructed chunk vertex UV/atlas sampling
  for that far-arena block, or another static raster bug) and is **not the user's temporal overlay**;
  no temporal/RT/FG/NRC/upscaler layer explains it.
- Live restored after probes: `fleet-round46-live` all-on with FG guard, garden pose, DLL
  `04c1483e…`, 28.8 fps, masks raw0.939/resolved0.919, capture ok; config aligned all-on. Flatbox
  lab remains useful only for static raster investigation now; user's real-world FG-guard and
  coloured-tint feedback still pending. Goal active.

### Round 47 — quartz flatbox ghost survives HUD off: lives in Minecraft raster terrain shader path

- Switched lab floor/wall blocks to `minecraft:quartz_block` and reran `fleet-flatbox-quartz`: the
  quartz grid renders correctly across the wall, **and the large translucent ghost panels remain**
  (terrain/ocean-like silhouettes + concentric ripples, static yaw0). Rows 47.9/50.0/46.2/42.7/38.4
  fps, masks1.0000. Capture
  [evidence/flatbox-quartz-static-yaw0-20261221.png](evidence/flatbox-quartz-static-yaw0-20261221.png).
  So not a white-concrete-specific texture/mip bug.
- `hud_native=0` (`fleet-flatbox-nohud`, same all-on otherwise): ghost persists identically
  (43.2/42.5/42.3/39.9/39.1 fps, masks raw0.935/resolved0.921), capture
  [evidence/flatbox-quartz-nohud-static-yaw0-20261221.png](evidence/flatbox-quartz-nohud-static-yaw0-20261221.png)
  → not native HUD composition.
- Synthesis of all flatbox controls: ghost survives NRC off, LOD off, path-trace off, FG off, all
  RT/RR/reflections off (plain raster), HUD off, CAS/bilinear upscaler mode and disk reload. It is
  therefore baked into the **plain Minecraft terrain raster shader path**
  (`terrain_*_improved_fog` pipelines transpiled by Dx12ShaderPackRenderer) drawing a
  ghost/reflection-like map over flat walls. Leading hypothesis: an extra texture/sampler/
  reflection-light buffer expected by the 26.4 improved terrain shader is misbound or stale in our
  D3D12 shader-pack backend, so a ghost map is blended over surfaces; on textured/green forest
  scenes it is hard to notice, on flat neutral quartz it is glaring. This closely matches user's
  "almost like screen-space reflections or shadows or light" description and the coloured tint on
  the flat tent; dynamic behaviour under camera motion still needs checking once the binding is
  fixed. Next workstream: audit terrain `improved_fog` sampler/uniform binding in Java
  Dx12ShaderPackRenderer + generated HLSL for quartz/flat pose (which textures are bound, and what
  an unknown/unbound sampler falls back to), then test an unbound-black fallback. Flatbox lab now
  works for this raster-shader investigation.
- Live restored after lab: `fleet-round47-live` all-on with FG guard, garden pose, DLL
  `04c1483e…`, 29.0 fps, masks raw0.930/resolved0.914, capture ok; config aligned all-on, client
  running.

### Round 48 — CORRECTION: flatbox ablations were overridden; real A/B pins ghost on guided path-preview RR signals; default guided modulation disabled

**Correction to rounds 42–47:** the claimed `rt_nrc=0`, `rt_path_trace=0`, `amd_fg=0`,
`hud_native=0`, `rt_denoise=0`, reflections-off and “plain raster only” flatbox controls were
**not applied**. `flatbox-lab.json` / `flatbox-loaded.json` carried their own top-level all-on
`profile`, which overrode the launch `-Overrides` for every key present there; only keys absent
from the scenario profile (notably `lod_enabled`) took effect. The JSONL `effectiveConfig`
confirmed all-on values for the “ablated” rows. The `terrain-shader-bind` audit
(`renderer/docs/FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md`) caught this. Its raster-shader audit
also found the 9/10-entry terrain binding tables correct and the improved-fog SkySampler branch
dead at the 6–7 block wall. Rounds 45–47 conclusions that the ghost was in plain raster terrain
shaders, and the claimed exclusions of NRC/FG/HUD/path trace/upscaler, are **retracted**.

**Corrected experiment:** removed the scenario-level `profile` blocks; launch overrides now
apply, verified in each row’s `effectiveConfig`. Real results on the saved quartz room at
`flatbox-loaded` (yaw0, path-trace `Stage-B guided preview` active):

- `amd_fg=0`: ghost panels persist (45.3/48.6 fps, masks1.0/0.999). Evidence
  [evidence/flatbox-real-nofg-20261221.png](evidence/flatbox-real-nofg-20261221.png) → not FG.
  Live FG guard also engaged on real user movement (`trans=0.386 blocks`, limit0.010) while the
  overlay persisted → FG ruled out in the real world too.
- `rt_nrc=0` with path preview on: ghost persists (58.0/72.7 fps, masks1.0/0.999).
  [evidence/flatbox-real-nonc-20261221.png](evidence/flatbox-real-nonc-20261221.png) → not NRC.
- **`rt_path_trace=0`** (hybrid, rest on): **wall is clean**, no ghost panels (60.2/58.7 fps,
  masks1.0/0.999). [evidence/flatbox-real-notrace-20261221.png](evidence/flatbox-real-notrace-20261221.png)
- **`rt_denoise=0`** with path preview on (AMD RR denoise off, Stage-C history still active):
  **almost entirely clean**, only faint raw GI colour haze at the wall base (149.1/138.8 fps).
  [evidence/flatbox-real-norr-20261221.png](evidence/flatbox-real-norr-20261221.png)

**Conclusion:** the flat-wall ghost is the **path-trace guided preview's additive
diffuse/ambient/specular modulation driven by RR-denoised path signals**, not FG, NRC, LOD, the HUD,
the upscaler or the terrain raster shader. On flat neutral surfaces (quartz wall, tent) the
modulation is glaring; RR temporal history explains the lag/reprojection while strafing and the
slow refill after stopping. This is the same layer behind the user's reported white lagging mask
and coloured tent tint.

**Mitigation/fix — default guided modulation is now OFF (compile-time gated):**
- `Dx12PathTracePass`: `DX12_PT_GUIDED_MODULATION` (default unset/0) wraps the diffuseGain/tint,
  ambient fill and additive specular block in `#if PT_GUIDED_MODULATION … #else outColor =
  sceneLinear; #endif`. Default guided composite is a passthrough of the raster carrier plus the
  optional additive emission channel; path trace, RR, NRC bridge and full-primary still run.
  `DX12_PT_GUIDED_MODULATION=1` restores the experimental modulation.
- Additive specular weight `DX12_PT_GUIDED_SPECULAR` is now default **0.0** (was hard-coded 0.20),
  clamped 0..2; opt-in only. Full-primary preview formula unchanged.
- Java full suite **166 tests, 0 failures** (new guidedModulation regression + pin updates for the
  intentional define-prefix change); DLL unchanged from `5cada08`
  (`47cb41a3524445068d6c9b2186ed1f0ff945767d72e2fe1cac216f35efc5a008`).
- **Runtime flatbox verification:** `fleet-flatbox-mod0` with new jar, `rt_path_trace=1`,
  `rt_denoise=1`, `rt_nrc=1`, `amd_fg=0` (effectiveConfig verified): **clean quartz wall**, no
  ghost panels; 41.8/47.7 fps, masks1.0. [evidence/flatbox-modulation-off-clean-20261221.png](evidence/flatbox-modulation-off-clean-20261221.png)
- **Live restored all-on incl. `rt_path_trace=1`:** `fleet-round50-live`, garden pose, DLL
  `47cb41a3…`, new jar, max-quality all-on (`amd_fg=1`+guard, RR, NRC, reflections/sky/lights,
  HDR, LOD, 100%): **30.0 fps**, masks raw/resolved **1.0000**, capture ok; config aligned all-on.
  Client left running for user WASD test. Temporary workaround config `rt_path_trace=0`
  (`fleet-round49-live`, 31.1 fps) is superseded.
- **Separate real latent bug fixed (`5cada08`):** material section hash had 4096 fixed slots and
  spun forever on the 4097th unique section (live diag ended at `section grids: 4096`). Now grows
  dynamically to `max(4096, next_pow2(2*sections))`, slot count published to GPU/shader via
  `sectionHashSlots`; new regression inserts 4100 sections and checks lookup/removal. Not proven to
  be the cause of the user's disconnect (user reported internet loss), but a real hang hazard
  removed; rt lib 223 tests pass.

Open: motion-ghost validation with translation/WASD (bench scripted motion or user report) and
eventual redesign of the guided path modulation/RR history so path-trace tint/reflections can be
re-enabled safely; full-primary remains experimental and unchanged.

### Round 49–53 — factory unit-tier findings while live client is in use

- `factory run start --tier unit` (`RUN-20261221-151518-55bc56`) while the live client was running:
  - `static.gfx_scenes` **failed**: flatbox lab/loaded/strafe poses at `x=2000.5,z=1999` were 2 blocks
    from the `arena-*` gfx scenes at `2000.5,100,2000.5` (need >=256). Relocated all three scenarios
    to `x=2400.5,z=2399.0` with lab `/fill` commands at 2390..2410; minimum distance to every
    `bench/scenes` pose now **564.6 blocks**. Commit `99a41c6`. The quartz room at the new
    coordinates still needs one `/fill` build run (flatbox-lab) before loaded/strafe captures there;
    the client was left untouched for the user.
  - `unit.renderer_tests` failed with `The process cannot access the file because it is being used
    by another process` (cargo output/file locked by the in-world client); rerun on a quiet client.
  - `static.abi_contract` / `static.abi_stub_audit` fail because owner-gated factory pins still
    expect 10 additions/200 natives while the verified tree is 208 natives / 11 additions
    (`dx12RtPathTraceSpecularGuideCopy` added round41); pins deliberately not refreshed silently.
  - `static.gpu_probes`: three ignored path-trace probes unclassified in factory probe map; advisory
    `static.context_budget` warning only.
- Integrated CPU verification on current tree: cargo fmt OK; full Rust workspace green (rt223,
  ffx157, native88+22 ignored, shaders green); ABI check OK `java=208 exports=199 manifest=210
  implemented=151 stubs=59 additions=11`; Java166 tests green.
- Live `fleet-round50-live` remains running all-on incl. `rt_path_trace=1` with guided modulation
  default off; guard log showed a user strafe `trans=0.367 blocks` at frame1033 engaging FG guard
  then release/settle; awaiting user's visual confirmation before closing motion-overlay.

### Round 55 — live post-movement screenshot on fixed build

Background computer-use capture of the running client (no input sent, client untouched) after the
guard-logged strafe: the player is on the forest floor holding glow berries, with a clean textured
grass/dirt/leaves view and no visible white ghost mask or coloured overlay in the captured frame.
Saved [evidence/live-round50-clean-forest-20261221.webp](evidence/live-round50-clean-forest-20261221.webp).
Live is `fleet-round50-live` (new jar, DLL `47cb41a3…`, all-on incl. `rt_path_trace=1`, FG guard,
30.0 fps, masks1.0). A single still cannot prove absence of motion ghosting; scripted
strafe/stop/loaded captures on the relocated quartz room and the user's visual confirmation are
still the acceptance gate.

### Round 56 — offline DXC check of guided composite switch

Extracted the edited `COMPOSITE_PS` template and compiled four variants with DXC
`-T ps_6_2 -E main -WX` (dedicated guide, emission on, RGB-F0 guide on): `PT_GUIDED_MODULATION=0`
and `=1` crossed with `PT_SPECULAR_SCALE=0.0f` and `0.2f` — **all four exit 0**, no warnings under
-WX. Probe under ignored `renderer/target/tmp-test/pt-guided-mod-probe/`. Live left untouched
(user active on window; background still at round55 clean). Goal active.

### Round 58 — held-item proxy live acceptance observed (block-entity proxy leaf closed)

Live `fleet-round50-live` logs at 15:19:01/19/37/55 with the user holding glow berries:
`[rt-path-trace] entity proxies: entities=0 blockEntities=0 heldItems=1 particles=21..38
boxes=22..39 cap=64`. Earlier garden logs had `blockEntities=3 particles=61 boxes=64` and
`heldItems=0` (empty hand). Both non-particle proxy kinds are therefore observed in live capture
without exceeding the 64-box budget; cell-AABB block-entity and camera-basis held-item bounds have
unit coverage. The `block-entity-proxies` timeline leaf is closed; real skinned entity meshes
remain outside the proxy slice. Factory unit rerun `RUN-20261221-151900-342c21`: only owner-gated
ABI pins fail; gfx-scene safety and GPU-probe classification pass. Goal active.

### Round 65 — RR input fixes built and runtime-tested; scripted strafe/stop clean on relocated flatbox

- New release DLL **`0885eb99e8ab1e3e733bb06a668b8eef5c3b15c8db7a5bcc6cf35a844e7ca601`** + jar
  (`5846ebd` source) built. Client was taken after 18 min without movement events; live relaunched
  afterward.
- **GPU validation of opt-in raw guided preview:** `DX12_PT_GUIDED_MODULATION=1` logs native
  `[rt-denoise] path-trace 4-signal RR bypassed …` + Java `path signals=raw …`; flatbox-loaded
  55.1/60.9 fps, masks1.0; quartz wall clean with bounded diffuse tint. Evidence
  `docs/evidence/flatbox2400-modraw-clean-20261221.png`.
- **GPU validation of RR input fixes:** `DX12_PT_GUIDED_MODULATION=1 DX12_PT_RR_ALLOW=1` logs
  `path-trace 4-signal dispatch ok … frame=204 reset=0 guides=path-primary` (RR active); ghost
  panels return (40.8/45.2 fps, masks1.0). Evidence
  `docs/evidence/flatbox2400-modrrfix-ghost-20261221.png`. **Miss-distance sentinel + bounce-0
  diffuse 1/(1-pSpec) weight are contract-correct fixes but do not cure the ghost.** Default
  modulation stays off; opt-in raw-signals bypass is the clean path.
- **Relocated quartz room at x=2400 built**; `fleet-flatbox2400-default` static/motion rows clean
  (42.9/41.1/38.1/39.5/26.1 fps, masks1.0/0.999, warnings[]). Evidence
  `docs/evidence/flatbox2400-default-clean-20261221.png`.
- **Scripted translation/stop regression, default build, effectiveConfig verified**
  (`fleet-flatbox2400-strafe2-default`, amd_fg=0 for rendered frames, path trace/RR/NRC on):
  - strafe then stop at capture (cam x2400.93, 125 motion frames): **clean quartz wall**, 38.3 fps,
    masks1.0, no warnings; `docs/evidence/flatbox2400-strafe-stop-clean-20261221.png`.
  - forward then stop (cam z2399.64): 34.7 fps, masks1.0, capture ok.
  - strafe during capture (cam x2401.10): **clean while moving**, 40.3 fps, masks1.0;
    `docs/evidence/flatbox2400-strafe-moving-clean-20261221.png`.
  - First strafe attempt used too-large per-frame steps and left the wall at the frame edge; rows
    showed motion advances through WARMUP/SAMPLE/FPS until capture. Scaled dx -0.015 / dz +0.02;
    final rows all confirm views inside the room with warnings[].
- **Live `fleet-round51-live`:** garden pose, max-quality all-on incl. rt_path_trace=1, amd_fg=1 +
  guard, RR, NRC, shadows/reflections/sky/lights, HDR, LOD, 100%; new DLL `0885eb99…` + new jar;
  **29.9 fps**, masks raw/resolved **1.0000/1.0000**, capture ok; config aligned all-on; client
  left running. Motion-overlay mitigation now has static + moving + stop flatbox evidence and a
  clean live capture; final user confirmation still welcome.

### Round 82 — final factory smoke on current source (`RUN-20261221-155125-3932df`)

Client was taken after ~5 min with no movement events; factory smoke tier ran on the current
source (commit `9c973cb`, DLL rebuilt by the run to
`de0fb5f03dc167802aeb394df59b435bea088ff24736a585a55865593500d9dd`). Result: **verdict fail,
sole gate failure `smoke.check` fps versus the stale committed baseline**. Both robust-gate
attempts:

- attempt 1: launches **200.0 / 213.9 / 227.8 fps**, median **213.9**, spread **13.0%**, maskRaw
  **0.323** (+5.1%), maskResolved **0.316** (+4.3%), fps delta **+80.1%**.
- attempt 2: launches **210.2 / 217.8 / 212.1 fps**, median **212.1**, spread **3.5%**, maskRaw
  **0.307** (-0.1%), maskResolved **0.302** (-0.3%), fps delta **+78.6%**.
- Both: mask coverage PASS (2 series within 10%), all no-regression log lines ok (backend up, RT
  first dispatch, hand denoise deferred for G-buffer RR, sun cone ratio1.00, FSR4 blit-path, HUD
  composite, TLAS built tlasFail=0); water mask note only (pose has no water).
- Guards: world reset from template (36 files, sha eafb3de89ac8), save before/after unchanged
  (59 files, 51480937 bytes), client watcher 58 samples max stall0s, no freeze/device-lost/runaway,
  0 device removals, DRED armed at6 device creations. Duration294.7s.
- Evidence: `docs/evidence/factory-smoke-final-20261221.json`, full a1/a2 stdout logs
  `docs/evidence/factory-smoke-final-a1-20261221.log` / `-a2-20261221.log`; factory run artifacts
  `factory/runs/RUN-20261221-155125-3932df/`.
- **Owner approval still required to refresh the stale smoke fps baseline** (118.8 fps; current
  robust median 212–214 fps) and factory ABI pins (11 additions/208 natives). Baseline/policy not
  edited.
- Live relaunched afterward as `fleet-round52-live` on DLL `de0fb5f0…` + jar, garden pose,
  max-quality all-on incl rt_path_trace=1, FG guard, RR/NRC: **24.9 fps** on this fresh launch,
  masks raw/resolved **1.0000/1.0000**, capture ok; config aligned all-on. (Earlier same-source
  build `0885eb99…` launched at29.9 fps; the run-built DLL differs only by non-reproducible build
  identity/no prod change since5846ebd+test9c973cb.) Client left running.

### Round 100 — owner approval: factory gates refreshed and passing; merge to main

User approved refreshing the owner-gated baseline/ABI pins and released the client, asking for
this on `main` soon.

- **ABI pins refreshed (`f34e0ab`)** in `factory/policy.json`: `w6.abiExports` 202→**210**,
  `w6.abiJavaNatives` 200→**208**, `abiContract.javaNatives`→**208**, additions list from 3→**11**
  (adds SetAtlasSrv, SetLabPbrAtlases, FfxSetProviderTuning, GpuTimingPoll, GpuTimingScope,
  PathTraceGuideCopy, PathTraceEmissionCopy, PathTraceSpecularGuideCopy). `abiContract.exports`
  remains 199 frozen exports; ABI generator check is green.
- **Smoke fps baseline was not simply “stale by 79%” — the protocols differed.** Three baseline-
  median runs with the standard matrix window gave t-09000 ≈118.3–119.9 fps (same as the old
  baseline); `-Fast` uses warm-up600+600 measured frames/maxFps240 and reaches ~213 fps on the
  same build. `scripts/baseline-median.ps1` also refused to write a matrix refresh because
  current rt_denoise=1 rows intentionally omit `maskHand` (RR uses G-buffer); the signed matrix
  baseline was left unchanged.
- Added **`bench/baseline-smoke-fps.json`** (schema factory/smoke-fps-baseline/1): owner-approved
  same-protocol baseline **213.0 fps** = median of six final-build launches from
  RUN-20261221-155125-3932df ([200.0,213.9,227.8] and [210.2,217.8,212.1]), with protocol,
  DLL hash, masks and evidence. `scripts/smoke-fps-lib.ps1` gained
  `Get-SmokeBaselineFpsFromJson` (robust baseline first, malformed/nonpositive falls back to matrix
  t-09000, no sources →0), tests extended to **43 checks PASS**. `scripts/check.ps1 -Fast` reads
  the robust baseline for both the robust median summary and the numeric fps comparison while
  still using matrix masks; standard non-Fast matrix comparison remains on `baseline-matrix.jsonl`.
- **Factory unit tier `RUN-20261221-162438-c3c95f`: verdict PASS**, duration45.97 s; only advisory
  `static.context_budget` warning (90018 chars > 80000). Evidence
  `docs/evidence/factory-unit-pass-20261221.json`. All ABI pins, gfx scene clearance, GPU-probe
  inventory, renderer workspace tests green.
- **Factory smoke `RUN-20261221-163037-2679b9`: verdict PASS**, duration142.85 s, gateFailures[].
  Attempt1 launches **219.1 / 164.3 / 182.6 fps**, median **182.6**, spread30.0% (launch2 slow
  outlier), delta **−14.3%** vs same-protocol baseline213.0 (tolerance15%) PASS; maskRaw **0.315**
  (+2.5%), maskResolved **0.307** (+1.4%) PASS; CHECK RESULT PASS. Guards: world reset (36 files,
  sha eafb3de89ac8), save unchanged (59 files, 51480937 bytes), watcher28 samples max stall0s, no
  freeze/device-lost/runaway, DRED3 creations0 removals, 0 device-removed lines.
  Evidence `docs/evidence/factory-smoke-pass-20261221.json`, log
  `docs/evidence/factory-smoke-pass-a1-20261221.log`. Note: spread30% is high; the robust median
  still passed within tolerance, but future flakiness would suggest raising repeats or
  investigating launch2's slow window.
- **Merged to `main`:** `main` was a strict ancestor; fast-forwarded `main` to `redstone-render`
  at `683642a` and pushed `origin/main` (`8a4eb7e..683642a`). Live relaunched from the merged tree
  as `fleet-round53-live-main`: DLL `de0fb5f0…` + jar, garden pose, max-quality all-on incl.
  `rt_path_trace=1`, FG guard, RR, NRC: **26.9 fps**, masks raw/resolved **1.0000/1.0000**, capture
  ok; config aligned all-on; client left running.

### Rounds 108–109 — user fps complaint: GPU profile at user's forest pose and default path-RR skip

User reported 15–18 fps and asked why DirectX isn't optimized. Live stats showed app presents
~18.7/s with FG guard engaged while moving (presented ~37/s when released), 2560×1440 max-quality
all-on, forest pose. Took client to profile.

**New timing coverage (`c97d3e0`):** seven world subpass labels appended to GPU ring, ordinals
16–22 selectors2–8: `world_sky`, `world_clouds`, `world_water_mask`, `world_outline`,
`world_see_through`, `world_always_on_top`, `world_always_on_top_depth`. No ABI change; 128-query
budget unchanged; `redstone-gpu --lib` 275 pass (timing16), native88, Java168 tests, ABI check OK.
Runtime at the forest pose with `-GpuTiming`: `world_sky` observed mean **0.033 ms** in before run
and **0.036 ms** after; `anomalies=0`, `droppedOverflow=0`, all drops0. The other six labels were
absent at this pose (omitted, not zero-filled); their runtime occurrence is still unverified at
other poses.

**Profile before (`fleet-forest-perf-profile`, scenario `bench/scenarios/live-forest-profile.json`,
user saved pose 130.65,66,-484.32 yaw−104.1 pitch38.7, all-on max quality + `-GpuTiming`):**
fps **36.64**, p50 frame time25.40 ms, GPU frame mean **25.12 ms** p50 24.61 p95 29.66. Pass means:
`path_trace` **7.484 ms (29.8%)**, `path_trace_rr` **7.271 ms (28.9%)**, `nrc_update` **8.124 ms
(32.3%)**, `fsr_upscale`0.722, `world_raster`0.285, `path_trace_rr_copy`0.227, `gbuffer`0.201,
`rt_build`0.103, `fg_prepare`0.103, `world_sky`0.033, `present_blit`0.019 ms. The path-preview
stack (path trace + RR + NRC) is **92%** of the GPU frame; raster world is tiny.

**Optimization (`7a0e6c4`):** guided modulation is off by default, so the displayed passthrough
composite consumes neither the four RR-denoised path buckets nor their copy; RR was still burning
7.27 ms. `path_trace_rr_bypass_decision` now skips the 4-signal RR dispatch by default (and for the
raw guided opt-in); it still runs when `DX12_PT_FULL_PRIMARY=1` or explicit `DX12_PT_RR_ALLOW=1`
requests RR-denoised buckets; `DX12_PT_RR_BYPASS=1` still forces raw. NRC's raw
`path_trace_indirect` handoff and emission add are independent of RR outputs. ffx tests **160 pass**
(decision table updated for default passthrough, full-primary, allow, forced bypass).
Runtime native diag confirms `path-trace 4-signal RR bypassed: guided modulation is off (default
passthrough) …`, and no dispatch lines in the after run.

**Profile after (`fleet-forest-perf-after-rrskip`, DLL
`ea778169001ecc623ee0fe5848b5ec9112c70df5771e0c82144ce8628f77c0fd`):** fps **41.84 (+14.2%)**,
GPU frame mean **18.56 ms (−26.1%)** p50 17.91 p95 25.48. Pass means: `nrc_update` **8.48 ms (46%)**,
`path_trace` **8.05 ms (43%)**, `fsr_upscale`0.736, `world_raster`0.301, `gbuffer`0.195,
`rt_build`0.107, `fg_prepare`0.104, `world_sky`0.036, `present_blit`0.018 ms; `path_trace_rr` and
copy are gone. `anomalies=0`, `droppedOverflow=0`. Evidence:
`docs/evidence/fleet-forest-perf-profile-before-after-20261221.json` and the two copied JSONL rows.
Result: max all-on still ~24 rendered fps moving under FG guard in this forest (36→42 static profile);
remaining cost is NRC update + path trace (~89% of frame), which ARE displayed (NRC path correction
is composited additively over the preview even in passthrough; path indirect feeds it) and need
separate quality/cost work, not a free skip.

### Round 110 — NRC training cadence A/B (negative result; no production change)

After the default RR skip, the remaining forest GPU frame is `nrc_update`8.48 ms + `path_trace`
8.05 ms. Tested whether NRC cost is training: temporary bench override for `nrc_train_every`
(reverted; no product code changed) at the same forest pose, max-quality all-on, DLL `ea778169…`,
`-GpuTiming`, warm-up300, rows nrc_train_every=1/2/4:

| row | fps | GPU frame mean | path_trace mean | nrc_update mean | masks raw/res |
|---|---:|---:|---:|---:|---|
| every1 | 44.62 | 18.82 ms | 8.13 ms | 8.62 ms | 1.0 / 1.0 |
| every2 | 44.56 | 18.16 ms | 7.87 ms | 8.25 ms | 1.0 / 1.0 |
| every4 | 46.94 | 17.89 ms | 7.74 ms | 8.15 ms | 1.0 / 1.0 |

Cutting training by 4× saves only ~0.47 ms of `nrc_update` and ~1–5% fps; **full-grid NRC inference**
dominates the 8 ms, not training samples. No quality tradeoff was adopted. The remaining path
trace + NRC costs are displayed (NRC additive correction; path indirect diffuse feeds it). Further
reduction requires either explicit quality choices (`nrc_res_div`, path signal set) or a dedicated
NRC-only path-signal fast mode; not claimed. Evidence
`docs/evidence/fleet-forest-nrc-cadence-20261221.json`. Live relaunched on optimized main build
(DLL `ea778169…`) after this A/B.

### Round 103 — NRC grid resolution A/B (valid separate launches; no gain adopted)

A first per-row `nrc_res_div` scenario was discarded because native diag showed every row ran
grid1280x720 (half from the launch default); row-level config changes did not reach NRC live. Reran
as **three separate launches** at the forest pose, max-quality all-on, DLL `ea778169…`, `-GpuTiming`,
with `nrc_res_div` in launch `-Overrides`:

| nrc_res_div | fps | GPU frame mean | nrc_update mean | path_trace mean | masks | effective div |
|---:|---:|---:|---:|---:|---|---:|
| 1 | 40.61 | 19.89 ms | 9.10 ms | 8.67 ms | 1.0/1.0 | 1 |
| 2 | 39.93 | 18.13 ms | 3.79 ms | 11.84 ms | 1.0/1.0 | 2 |
| 4 | 40.02 | 17.17 ms | 2.18 ms | 12.36 ms | 1.0/1.0 | 4 |

Lower NRC grid does cut `nrc_update` by 5–7 ms and GPU-frame mean by ~14%, but **rendered fps
stayed ~40 in all three launches** (40.61/39.93/40.02); no fps win was demonstrated, and
`path_trace` varied 8.67→12.36 ms between launches (clock/load noise). Therefore the max-quality
default `nrc_res_div=1` is kept; no quality tradeoff adopted. Evidence
`docs/evidence/fleet-forest-nrc-resdiv-valid-20261221.json`. Live restored on optimized build
after the A/B. Remaining performance work needs the NRC-only path-signal fast mode or engine-level
scheduling/FG contention analysis, not a resolution downgrade.

### Round 104 — LOD identified as hidden live fps bottleneck; LOD-off live trial

User still reported ~15–18 fps on the optimized build; live stats showed rendered ~17–19 fps even with FG guard released while the forest bench reached ~42 fps. Live logs showed continuous LOD rebuild queues (hundreds queued, 400k+ samples, 5.7 GB JVM working set). Forest-pose A/B (DLL `ea778169…`, all-on + `-GpuTiming`, separate launches):

- LOD enabled (1024/quality2): fps **41.84**, GPU frame mean18.56 ms, nrc8.48, path8.05, raster0.30.
- LOD disabled (`lod_enabled=0`, distance256 quality1): fps **51.37 (+22.8%)**, GPU frame mean **18.18 ms** (unchanged), nrc8.42, path7.74, raster0.30.

LOD cost is **outside the timed app GPU frame** — worker rebuild queue/CPU/memory pressure explains much of the long-session live slowdown. Garden launch with LOD off trial: **39.2 fps** vs31.7–33.2 with LOD on (+18–24%). Evidence `docs/evidence/fleet-forest-lod-ab-20261221.json`.

**Live trial `fleet-round57-live-perf-nolod`:** max-quality all-on including rt_path_trace=1/FG guard/RR bypass/NRC full grid/HDR/100% render scale, but **LOD off**; garden row39.2 fps, masks raw/resolved1.0000/1.0000, config aligned to this trial. No default change committed; user to judge gameplay fps/visuals. Recommendation: keep LOD off for playable fps or tune LOD distance/cadence (worker rebuild overhead) before re-enabling max-quality.

### Rounds 134–136 — resumed swarm: LOD rebuild fix, NRC-only path-signal mode, full-primary/timing audit

User asked to continue and swarm more after the round-120 limit. Three disjoint workers ran:

1. **LOD rebuild overhead (`9b90087`)** — root causes found in Java LOD:
   `LodVoxelCache.retryMissing()` cleared the whole missing set every60s and on every64-block cell
   crossing, endlessly re-queuing absent chunks (live `队列=181..1245`,完成400k–900k);
   `completed` incremented for misses/stale/discarded/duplicate builds and triggered full
   vertex-buffer re-upload; identical selections re-uploaded every32 frames; heightfield rebuilt
   whenever background reads pending or `builtKnown==0`; `pending.clear()` on reset duplicated
   queued work. Changes: new `LodRetryTracker` per-key exponential backoff (voxel60→600s, column
   15→300s), bounded due-key batches (≤32/frame, only below256 queued), completed increments only
   when new geometry enters ready, no pending.clear reset, stable selected-mesh identity skip,
   diagnostics `重试=`/`选择跳过=`. 5 new JUnit tests; Java full suite **177 tests, 0 failures**.
   Runtime bench at forest pose with LOD ON (`fleet-lodfix-on`, FG on, new DLL `0917e610…`):
   **fps47.18 vs prior41.84 (+12.8%)**, GPU frame18.82ms, path7.23/nrc9.35, masks1.0,
   warnings[]. During ~12s bench initial fill still active (排队7286–7292, 缺0, 重试0,
   选择跳过0, 重建0–3): retry storm is stopped, but eventual long-live settling and bringing LOD
   back as default still need a longer A/B. LOD-off remains the playable profile.
2. **NRC-only path-signal mode (`7f9a273`)** — `DX12_PT_SIGNAL_MODE` (auto default → nrc-only when
   guided modulation/full-primary/RR_ALLOW/debug views are all off). Uses unused b2.x bit16, no
   ABI/descriptor/root-constant change. nrc-only keeps raw IndirectDiffuse u1 + alpha sentinel,
   NRC guides u4/u5, dedicated guide u6/legacy direct-guide alphas, emission u10; skips primary
   direct NEE/direct BRDF/local-light work (advancing the two primary PCG draws), skips
   specular-first continuation that only feeds IndirectSpecular, skips primary water secondary
   transport and writes to u3/u7..u9. Corrected Java's stale RR-bypass display mirror. Rust rt
   **226 passed** (+3 new), shaders green, Java **177 tests** incl. new PathTraceSignalModeTest.
   Runtime at forest pose FG0 LOD-off, new DLL `0917e610…`: auto nrc-only **path_trace9.10ms**
   vs full-signal `DX12_PT_SIGNAL_MODE=full` **11.44ms (−20.5%)**; fps **33.53 vs31.08 (+7.9%)**;
   GPU frame24.77 vs26.31ms; masks1.0; anomalies0. Native logs confirm mode nrc-only/full.
   Captures visually near-identical forest view; numerical diff meanAbs2.40/255, p99 22,
   32.5% pixels>2 — Monte-Carlo noise-pattern difference (not bit-identical; skipped local draws
   alter the random stream). Evidence `docs/evidence/fleet-swarm-lod-nrconly-20261221.json`,
   shows `fleet-nrconly-auto-forest-20261221.png`/`fleet-nrconly-full-forest-20261221.png`.
3. **Full-primary/timing audit (`ccf03e3`)** — read-only report
   `docs/FULL-PRIMARY-AND-TIMING-AUDIT-2026-12-21.md`: earlier +3.9ms denoise/+0.8ms exposure
   attribution invalid (geometry mismatch: row also had +105.9% TLAS tris; +3.807ms of delta was
   in path_trace span; preview passes unlabeled). Existing captures: auto exposure lifts mean
   52→94, dark20%→4.6%; denoise cuts high-Laplacian noise35.5% with residual speckle; Reinhard
   gives zero clip vs ACES0.24%. Proposes geometry-matched E0 A/B, exposure EMA, history
   coverage validation, edge-aware denoise, look defaults. World timing: world_sky observed
   0.033/0.036ms; world_clouds structurally unreachable on DX12 default (OIT forced off →
   classic clouds inline in Main); other labels need OIT/glowing-entity/gizmo poses.
- New DLL **`0917e610738197aa6113fff92fc4c06837f773795730876cafe0eb0b8ed3d91e`** + jar built with
  all committed changes; live restored as `fleet-round58-live-swarm`: garden pose, max-quality
  all-on incl rt_path_trace=1/nrc-only auto/FG guard/full-grid NRC/HDR/100%, LOD off playable
  trial; launch row **44.3 fps** (masks raw/resolved 1.0000/1.0000, capture ok), up from 39.2 in the
  earlier LOD-off trial and 31.7–33.2 with LOD on. Main pushed (`608df90`).

### Phase 2 rounds 137–138 — swarm: NRC closed-gate cadence (opt-in), full-primary gain pass (rejected), entity mesh plan

User asked to update the goal and continue swarming. Old goal exhausted120 rounds; Phase 1 was
closed as complete and a new Phase 2 goal created (max256 rounds). Three workers ran:

1. **NRC inference-cost slice (`533b032`)** — `record_frame` previously ran full-grid inference +
   emit every frame regardless of correction gate. New `provider_pass_plan`: default cadence1
   identical full pass whenever training queued, gate positive, hybrid/debug or reset. Only an
   exactly-closed gate with no queued training/reset skips provider/emit/metric (with shipped
   train_every1 this is effectively unchanged). `DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=N`
   experiment: closed-gate normal-view frames run full inference every Nth frame; other training
   frames request provider TRAINING-only and skip emit/metric; any positive gate/debug/reset
   immediately restores full inference; stale prediction readback suppressed. ffx tests **165
   pass**. Runtime forest FG0 LOD-off DLL `66a7c7db…`: cadence1 fps44.65 GPU18.72 path6.35
   nrc10.25; cadence16 fps55.89 GPU14.65 path4.59 nrc8.22, anomalies0, masks1.0. Counters at
   frame780: `provider=infer+train cadence=16 inferPass=657 trainPass=780 skippedInfer=123
   skippedIdle=0`. Gate eventually positive (0.0064 at720) → by design full inference every frame;
   only123/780 frames skipped, so most fps delta is run/clock noise; no default gain claimed.
   Cadence stays opt-in; held-out/training convergence at cadence16 not established in short run
   (diag n=0/1); needs longer convergence A/B. Docs `NRC-INFERENCE-COST-2026-12-21.md`, evidence
   `docs/evidence/fleet-phase2-nrc-fp-ab-20261221.json`.
2. **Full-primary gain-pass slice (`f75da2b`, REJECTED and reverted `1e27d12`)** — worker added a
   once-per-frame8×8 gain target, gain logging, opt-in EMA and history validation hooks; tests
   passed and116 DXC variants compiled. Runtime A/B at forest pose FG0 LOD-off DLL `66a7c7db…`:
   new gain pass capture **corrupted/blown-out**, image diff vs old meanAbs11.77/255 p99 142
   max255 50.9% pixels>2; fps33.46 vs old35.44, GPU frame26.33 vs23.85ms. **Rejected and reverted;
   cannot merge as an improvement.** Full-primary restored to previous per-pixel behavior.
3. **Real entity geometry plan** (`docs/REAL-ENTITY-GEOMETRY-PLAN-2026-12-21.md`, committed) —
   read-only audit: 26.4 `ModelFeatureRenderer.prepareModel`/BlockModelFeatureRenderer.Submit/
   ItemFeatureRenderer.Submit expose final posed cuboids/quads; recommended first slice P-021d
   geometry-only rigid block-entity meshes (chests/bells/enchanting tables), 96-byte world-space
   triangle records, merged dynamic BLAS, MESH hit tag0x4853454D barycentric shading, box fallback
   on overflow; later slices textures/skinned entities/items/particles. No code yet.
- New DLL `66a7c7db86e46eb03a5cdaa5f6a125195805971b604f3b622756007b300dc6e8` includes NRC slice;
  jar rebuilt from phase2-swarm after revert. Live restored after validation as
  `fleet-round59-live-phase2`: garden pose all-on incl rt_path_trace1/NRC-only auto/FG guard/
  full-grid NRC/HDR/100%, LOD off playable profile. Main merged/pushed (`70748e7`, `origin/main`);
  launch row **41.3 fps**, masks raw/resolved1.0000/1.0000, capture ok, config aligned.

### Phase 2 round 1 — long-warm-up LOD-on validation; live LOD returned on fixed build

- `fleet-lodfix-longrun`: forest pose max-quality all-on incl rt_path_trace1/NRC-only auto/FG guard/full-grid NRC/HDR/100%, **LOD enabled1024 quality2**, new DLL `66a7c7db…`, `-WarmupFrames 900` (max allowed): **fps54.4**, masks1.0000/1.0000, warnings[]; prior LOD-on same pose before fix41.84, after short-warmup fix47.18. Logs: initial voxel queue still loading (7293–7296, 完成149380, 缺0, **重试0**), voxel 重建0–3, 选择跳过0, heightfield rebuilt3–6.
- Live relaunched **LOD back ON** as `fleet-round60-live-lodfix`: DLL `66a7c7db…` + jar, max-quality all-on incl LOD1024/q2, NRC-only auto, FG guard, full-grid NRC, HDR,100%; garden launch row **40.6 fps**, masks1.0000/1.0000, config aligned. Long-live gameplay validation pending; evidence `docs/evidence/fleet-lodfix-longrun-20261221.json`.

### Phase 2 round 2 — live LOD-on validation on fixed build

`fleet-round60-live-lodfix` first live windows with LOD enabled1024/q2 on DLL `66a7c7db…`: rendered frames **211/5.008s=42.1fps** then **212/5.020s=42.2fps**, FG generated matching, presented **84.1/84.7fps** at uplift1.80–1.83, guard released; masks launch1.0/1.0. Old LOD-on long live session was ~18 rendered fps. LOD logs at uptime46s: `已建=0 缺=0 排队=7294 完成=329876 重试=0`, `体素[重建=0 选择跳过=0]`, heightfield rebuilt5: no retry/upload storm; initial fill of ~7.3k voxel keys still in progress. Promising: with fix LOD-on live gives ~42 rendered/~84 presented during fill vs ~18 before; LOD-off gives ~55–57/~108–114. Settlement/fps after initial fill still to monitor. Evidence `docs/evidence/fleet-lodfix-live-stats-20261221.json`.

### Phase 2 rounds 2–3 — LOD anchor root cause + fix, NRC deadband trial, opt-in rigid block-entity meshes

Follow-up swarm on DLL `6d2c6c84…` branch phase2-swarm2:

1. **LOD anchor bug (`ad399e2`)** — `LodVoxelCache.ensureAnchor` snapped to the lower16384 grid line;
   at forest z=-484 the old anchor-16384 was15900 away ≥slack8192, so it re-selected and cleared
   ready/missing/generation every rendered frame. Live counters explained:排队7294 unique keys
   re-submitted every frame,完成 rose~8k/s from cache clears/successes,已建 sampled0–6 after clear,
   store hits421k→722k for same7294 keys,缺/重试 always0. New `LodAnchorGrid.nearest/isStable`
   (nearest grid line, inclusive slack) stabilizes forest anchor0,0; re-anchor only on real
   half-cell crossing. 4 new JUnit tests; LOD targeted tests9 pass. **Runtime `fleet-lodanchor-longrun`
   forest LOD-on FG1 max all-on -WarmupFrames900:** **fps53.64**, masks1.0000/1.0000, warnings[];
   logs queue **7296→0 in10s**,已建0→5866→10021,完成10023 plateaus,缺1430→3114,重试0, heightfield
   rebuilt0→4. Confirms both LOD retry/upload fix and anchor fix: LOD-on is usable at ~54fps.
2. **NRC gate deadband (`04744bb`)** — added opt-in `DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE`
   default0 (exact-zero unchanged), values0..0.1; gate≤threshold treated closed in shader
   (effective gate0) so cadence-skipped frames can skip inference/emit/metric; raw gate>max restores
   full path; training every frame/ramp/LR unchanged; omitted correction bounded≤0.04×maxGate
   (0.0008 display-linear at0.02). ffx **169 tests pass**. **Runtime forest FG0 LOD-off
   `fleet-nrc-cycle16-gate02`** with `CADENCE=16 MAX_GATE=0.02`: **fps107.02**, GPU frame **8.38ms**,
   path5.21, **nrc_update1.28ms** (was8–10), masks1.0000/1.0000, anomalies0. Counters: frame600
   raw0.0004 provider=train-only infer62 train600 skip538; frame660 raw0.0009 infer66/660 skip594;
   frame720 raw0.0046 infer70 provider=infer+train cadence boundary; frame780 raw0.0000 infer73
   train780 skip707. Training-only is learning: held relL1 **0.7246→0.4958→0.3636**, train relL1
   2.835→0.981→1.493, n~2044; resets6→7 near end. Short900-frame run cannot confirm convergence or
   raw-gate crossing>0.02; **opt-in experiment only, default0/exact-zero unchanged**, long convergent
   live A/B needed. Evidence `docs/evidence/fleet-phase2-followups-20261221.json`.
3. **P-021d rigid block-entity meshes (`0b042bc`, opt-in branch only)** — new Java capture
   PathTraceRigidMeshCapture/MeshGeometry + mixins tessellate allowlisted block entities
   (chest/trapped chest/bell/enchanting table) after vanilla posing, world-space triangles 24 floats;
   32 owners/512 tris each/4096 total; merged dynamic opaque BLAS + identity TLAS instance; MESH
   hit tag0x4853454D + barycentric/flat proxy shading; accepted owners suppress their box, dropped
   overflow fallback box. Default off behind `DX12_PT_RIGID_MESHES=1` (rt_path_trace1,
   DX12_PT_PROXIES master). New ABI export `dx12RtPathTraceSetRigidMeshes([FI)V`, ABI counts java209/
   exports199/manifest211/implemented152/stubs59/additions12. rt lib **232 pass**, native88,
   Java191, ABI check OK. **Runtime rigid-mesh lab** (saved quartz room floating chest/enchanting
   table/bell): off env → blockEntities3 boxes3 rigidMeshes0, 80.4fps masks.978/.977; env1 →
   boxes0 **rigidMeshes3 rigidTriangles144** dropped0 rejected0, capture shows real posed chest,
   golden bell, enchanting table; 54.0fps masks1.0000/1.0000 (opt-in preview has measurable
   capture/BLAS cost). **Not merged to main** pending owner approval of factory ABI pins (12
   additions/209 natives) and further performance/runtime validation; fix bugs if any.
- LOD anchor + NRC deadband commits are merged to main; rigid commit remains on branch
  `phase2-swarm2`. Live relaunched as `fleet-round61-live-lod-anchor`: LOD-on anchor-fixed build
  DLL6d2c6c84 + jar, max all-on. Launch row recorded after relaunch.

### Phase 2 round 3 — live LOD anchor-fix + NRC deadband trial crosses gate and stays fast

`fleet-round61-live-phase2` (main `8f67789`, DLL `13466af47…` + jar; garden pose max-quality all-on, LOD1024/q2 re-enabled, NRC-only auto, FG guard, full-grid NRC/HDR/100%; env trial `DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=16 MAX_GATE=0.02`):

- Live window t36.80→41.81s: rendered **1701→2028=327/5.012s=65.2fps**, FG generated+327, presented **3126→3780=654/5.012=130.5fps** at uplift1.86, guard released. Prior LOD-on live~42/84; LOD-off~57/114.
- LOD log t18:34:29: **已建9481 缺4440 排队0 完成9483 重试0**, 重建0 选择跳过0; cache filled, queue empty, completions plateaued, heightfield still independently sampling. Anchor fix confirmed live.
- NRC logs: frame1800 `bridgeGate=0.3364 provider=infer+train cadence=16 maxGate=0.0200 gateRaw=0.3364 inferPass=663 trainPass=1800 skippedInfer=1137`; frame1860 gateRaw0.1683 infer722 train1860 skipped1138. Training-only cadence skipped 1137 early inference frames while held-out error fell; raw gate then rose above0.02 and full inference/correction restored automatically. No default env change; trial env only. Evidence `docs/evidence/fleet-phase2-live-trial-20261221.json`.

### Phase 2 round 4 — live trial steady state: full NRC restored, 66 rendered / 132 presented fps

`fleet-round61-live-phase2` steady window t71.84→76.84s: rendered **3991→4321=330/5.003s=66.0fps**, generated+330, presented **7706→8366=660/5.003=131.9fps** at uplift1.94, guard released. NRC logs: frame4020 bridgeGate0.6303 gateRaw0.6303 inferPass2860 train4020 skipped1160; frame4080 gate0.5546 infer2919/4080 skipped1161; frame4140 gate0.7858 infer2978/4140 skipped1162. Raw gate well above0.02, full inference every frame (inferPass+59 per60, skipped frozen1162); training every frame. Deadband only skipped 1162 early warmup frames; steady-state correction fully restored, so live66/132 is with full NRC quality, LOD anchor fix active. Evidence `docs/evidence/fleet-phase2-live-steady-20261221.json`.

### Phase 2 round 5 — rigid-mesh capture/BLAS optimization validates; full-primary gain-pass diagnosis

- **Rigid mesh opt-in optimization (`3dcada6`, branch phase2-swarm2)** — lab cost was repeated whole-snapshot rebuilds every capture cycle because the enchanting-table book animates; dll-diag had243 repeated BLAS build lines. Per-owner LRU tessellation cache, canonical packed-BlockPos order, FNV hash skip unchanged uploads, animated same-topology throttle1/12 cycles, immediate membership/triangle-count upload, reusable buffers + cache counters. Runtime new DLL `0d7b74ba…`: off **72.0fps**, on **77.7fps** masks1.0000/1.0000 (before54.0 vs80.4 off). Counter captureCycles451 uploads22 sameSkips216 throttled213 snapshotChanges22 ownerCacheHits472 ownerCache3; native BLAS builds22 vs243. Java full Gradle195 tests0fail (alternate intact workspace GRADLE_USER_HOME after agent worktree corrupted repo/.gradle Loom cache). Default off; ABI209/12 **not merged to main pending owner approval**. Evidence `docs/evidence/fleet-rigid-mesh-optimized-20261221.json`.

- **Full-primary gain-pass diagnosis (`76ef4f7`, doc)** — A/B not geometry-matched (capture new520 sections/1,001,018tris vs old423/790,820, old still uploading); p50 GPU frame23.80 vs23.68ms (+0.5%), mean gap tail noise; exposure histograms/clip nearly identical; both captures have noisy dark/cyan water patches. No offline-proven gain bug; recommendation drop E1 and retest only geometry-settled same-jar with logs. Reverted slice stays dropped. `docs/FP-GAIN-PASS-DIAGNOSIS-2026-12-21.md`.

### Phase 2 round 7 — factory unit tier green on current main (`b6d32a6`)

- `python factory/cli.py tick --tier unit` surfaced a stale source-pin test after NRC deadband commit: `radiance_cache::tests::closed_gate_inference_plan_is_wired_into_record_frame` looked for old provider-emit block and used `\n` markers against CRLF Windows checkout. Fixed pin to current wiring (PSO_EMIT + PSO_METRIC both gated by `pass_plan.inference`) and normalized `include_str!` line endings in the test only; product behavior unchanged. ffx **169 passed**.

- Commit **`b6d32a6`** pushed to main. Factory unit run **RUN-20261221-185548-a30854** completed **PASS**, duration45.08s, **gateFailures[]**, all23 checks pass except advisory context-budget warning. Evidence copied to `docs/evidence/factory-unit-pass-phase2-20261221.json`. Note: the tick wrapper returned exit5 `PermissionError` on run.json while the run was still finishing; the completed report verdict is pass and gates[] — wrapper read-race only, not a test failure. Earlier failed attempts RUN-20261221-185315-f22e41 and RUN-20261221-185446-3b66e1 superseded by b6d32a6+pass.

### Phase 2 round 8 — factory smoke tier green on current main (`86a386d`)

- Factory smoke first attempts **RUN-20261221-185809-b6dcae** and **RUN-20261221-190321-ece1b8** failed only at `smoke.check` build+package java: worktree-agent concurrent builds had corrupted the project-local Loom remapped minecraft artifact (`minecraft-client-11758013b2-26.4.jar` actual sha92a463… vs verified expected2957f8…), and the repo-local Gradle Loom cache was rebuilt; fps/masks/guards in those attempts passed. Restored the verified hash artifact from clean worktree `dsh-95668fda-c3de`, reverted machine-local GRADLE_USER_HOME to repo cache, smoke-style JRE Gradle build then succeeded. Not a product defect; evidence retained.
- **Final smoke RUN-20261221-190859-c6bf7d: PASS**, duration **142.99s**, **gateFailures[]**. check.ps1: smoke fps median **214.1** (baseline213.0, **+0.5%**), launches ~211–215, masks raw **0.310 (+0.8%)**, resolved **0.304 (+0.5%)**, hand skipped intentional (RR G-buffer); no-regression logs dx12 backend up/RT first dispatch/hand denoise/sun cone/FSR4 blit/HUD/TLAS ok. watcher28 samples max stall0s, no device loss; DRED armed3 creations0 removals; save tree unchanged59 files51480937 bytes sha8cf76fb2…. Evidence `docs/evidence/factory-smoke-pass-phase2-20261221.json` plus unit pass `factory-unit-pass-phase2-20261221.json`. World template reset/config shipped profile restored by factory; live relaunched below.

## Goal round 17 — R-002 root cause fixed with dedicated RR-independent primary guide

`guide-channel-fix` diagnosed round 16's sparse material guide:

- **Root cause = (a) FFX RR does not carry the in-band direct-alpha guide.** Java reads the
  right DirectDiffuse/DirectSpecular targets, the encode/decode is an exact inverse over all
  61,440 codes, and both covered primary branches do write the alpha guide. FSDK 2.4
  `ffx_denoiser.h` documents direct-alpha input as **Undefined** (only output “Preserved”); the
  provider may ignore alpha, so the in-band scheme is unsound. Round-16 debug showed almost all
  denoised alpha guides zero/sentinel.
- **Fix — dedicated RR-independent guide:** path raygen now writes `OutPrimaryGuide` at **u6**,
  persistent RGBA8_UNORM per render size (created with NRC u4/u5 pair, recreated only on resize):
  `rgb` = linear diffuse albedo (8-bit), `alpha = (128 | round(saturate(F0)*127))/255` on covered
  hits, **all-zero = sky/uncovered sentinel** (bit 7 explicit coverage so black metal guide
  `(0,0,0,128)` cannot collide with sky). Both covered primary branches call `WritePrimaryGuide`.
  Legacy alpha packing remains unchanged only as fallback. UAV count 7, descriptor set 21.
- **Hand-off:** new ABI-v2 export **`dx12RtPathTraceGuideCopy(ctx, guideTex)`** validates a
  same-size Java-owned RGBA8_UNORM preview target and copies native u6 into it on the same open
  command list; failure/absence falls back per frame to legacy in-band decode with a log. ABI
  regenerated: `java=205`, `exports=199`, `manifest=207`, `additions=8` (`dx12RtPathTraceGuideCopy`
  new), `unaccounted=0`.
- **Java preview:** `Dx12PathTracePass` allocates `guideTexture` RGBA8_UNORM with the four signals
  and calls the copy after dispatch. Compiled dedicated shaders add `PrimaryGuide : register(t5)`
  (history t6) and decode `rgb=diffuseAlbedo8`, `a:128|F0_7`; all three preview bodies
  (guided/full-primary/material-debug) share `DecodeDedicatedGuide`. PSO cache keys include
  dedicated flag + mode + format; copy-false keeps old 5-input layout + legacy decode.
  First-use log: `[rt-path-trace] primary guide=dedicated RGBA8_UNORM 2560x1440 native=u6
  copy=dx12RtPathTraceGuideCopy preview=t5 layout=rgb:diffuseAlbedo8,a:128|F0_7; sentinel=0
  (RR-independent)`.
- Tests: redstone-rt **209** (guide texel round-trip/sentinel/source-contract pins), redstone-native
  **87** (copy requires same-size RGBA8 target), Java **122** (5 new dedicated-guide tests), 18
  extracted preview HLSL variants × DXC `ps_6_2 -WX` OK; docs
  `docs/PATH-TRACE-RR-ALBEDO-2026-12-20.md` + `PATH-TRACE-PREVIEW-MODES.md` updated. Residual:
  RR still uses shared raster-derived G-buffer guides; dedicated guide carries block-average
  diffuse + scalar F0 (no coloured-metal F0/roughness/normal); copy adds one full-res RGBA8 copy
  + one SRV per frame (unmeasured); legacy fallback is known-broken in-world.

### Runtime validation on synthetic LabPBR pack (regenerated all-1322-block metallic/bump pack)

- **Material-debug `fleet-guide-fix-debug`** (DLL `a4aac6162b685a58daa9eaba4aa5898cf934ab32f8ed8403b2a3f3bb0b209dd1`):
  logs `LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
  size=4096x4096`, `primary guide=dedicated RGBA8_UNORM 2560x1440 …`, `preview mode=MATERIAL_DEBUG`.
  Debug capture [evidence/fleet-guide-fix-debug-20261221.png](evidence/fleet-guide-fix-debug-20261221.png)
  is now **broadly filled**: dark blue-gray sky sentinel above terrain, full terrain/leaf
  silhouettes in the diffuseAlbedo panel, warm F0 panel and green/yellow metal-likely panel —
  no longer sparse islands. 30.2 fps, masks 1.0.
- **Default guided preview on synthetic LabPBR `fleet-guide-fix-guided`** (30.5 fps, masks 1.0):
  capture [evidence/fleet-guide-fix-guided-labpbr-20261221.png](evidence/fleet-guide-fix-guided-labpbr-20261221.png)
  visibly differs from the vanilla-guided baseline: full-image mean abs diff **9.105/255**, p99
  50, **86.4% pixels changed >2**; wall mean **56.38 → 65.60 (+16.4%)** with p99 diff 24, grass
  92.27→94.57, sky 199.25→201.40. The synthetic smooth-metallic pack now modulates the visible
  output broadly — LabPBR consumption is finally expressed (synthetic extreme-palette test, not a
  production-style pack; preview is still guided raster, so brightness/tint style is not final).
- **`DX12_PT_FULL_PRIMARY=1` with synthetic pack `fleet-full-primary`:** logs `preview mode=
  FULL_PRIMARY … exposure=1.0 formula=diffuseAlbedo*(DirectDiffuse+IndirectDiffuse)+
  specularF0*(DirectSpecular+IndirectSpecular); sky=DirectDiffuse.rgb transfer=exposure->ACES->sRGB;
  history=Stage-C`; 30.1 fps, capture [evidence/fleet-full-primary-20261221.png](evidence/fleet-full-primary-20261221.png)
  renders path-only (dark high-contrast terrain/water, no raster textures/entities, no emission);
  mechanical validation only — not production-tuned (row mask telemetry 0.0/missing despite valid
  image; synthetic metals + absent emission explain darkness).
- Cleanup: synthetic pack removed and options restored to `resourcePacks:[]`.
  **Final live `fleet-round17-live`** on vanilla with dedicated guide active: DLL `a4aac616…`,
  timing off, **29.9 rendered fps**, masks raw/resolved **1.0000**, `pathTrace=656/662`,
  `nrcPath=656/656`, clean live
  [evidence/fleet-round17-live-20261221.webp](evidence/fleet-round17-live-20261221.webp); client
  left running max-quality all-on with config aligned.

## Goal round 18 — Ray Regeneration now uses path-primary guides (PT-01)

`rr-path-guides` replaced the shared raster-derived G-buffer guides for the path-trace RR dispatch:

- **FFX RR contract verified** from FSDK `ffx_denoiser.h`: normals = octahedral RG, linear
  roughness B, material type A; diffuse/specular albedo = sqrt-encoded RGB.
- **Path raygen writes three additional RGBA16F guides every primary exit:**
  - **u7 RR normals**: `OctEncode(shading normal)` RG, linear primary roughness B, normalised
    material type A (`0` opaque/proxy, `1/3` LabPBR foliage/cutout, `2/3` water/glass/ice; sky uses
    shared G-buffer neutral `(0.5,1,1,0)`).
  - **u8 RR diffuse albedo**: `sqrt(saturate(primary linear diffuse albedo))`, alpha 1; water/glass
    uses `sqrt(1−F)`; sky writes white.
  - **u9 RR specular albedo**: `sqrt(saturate(scalar F0))` replicated RGB, alpha 1; water/glass
    uses `sqrt(F)`; sky writes `sqrt(0.02)`.
  - u4/u5 NRC guides, u6 dedicated preview guide, four albedo-free RR signals and existing cutout
    AnyHit/cutoff are unchanged. Guides are written only for the committed accepted hit; proxies
    stay opaque with resolved flat material.
- **Pipeline:** `ensure_path_guides` lazily creates all six persistent guides together and recreates
  only on size mismatch (no device wait). `PATH_TRACE_UAV_COUNT=10`, `PATH_TRACE_DESCRIPTORS=24`
  (u7/u8/u9 = 7/8/9); dispatch binds/transitions all six on the same command list.
- **RR selection:** `dispatch_path_trace` uses the path trio only when all three exist at the
  render size, else it falls back to all three shared raster G-buffer views when size-matched;
  linear depth/motion always come from the shared G-buffer. `NON_ENCODED_ALBEDO` stays clear.
  Hybrid RR and `rt_path_trace=0` untouched. Diagnostics: one-shot `[rt-denoise] path-trace RR
  guides=path-primary …` / `guides=raster …`; counters `rt.path_trace.rr_guides.{path_primary,raster}`;
  periodic dispatch log appends `guides=path-primary|raster`.
- Tests: redstone-rt **211**, redstone-ffx **147**, native **87** (+22 ignored), shaders
  27+12+8+1 with DXC-compiled RtPathTrace; ignored GPU probe extended to validate u7–u9 formats,
  sky neutrals, covered material types, `u8 == sqrt(u5)`, alpha channels (compiled only).
  Doc `docs/PT-01-RR-PATH-GUIDES.md`, pointer in PATH-TRACE-RR-ALBEDO. Residual: specular guide is
  scalar F0 replicated; material type coarse; three extra RGBA16F guides (24 B/pixel, ~47.5 MiB at
  1080p) + three reads, cost not isolated; sky neutral source-reviewed only.
- **Runtime `fleet-rr-path-guides` (`-GpuTiming`, DLL `fc5a9ab151988ef0c551bcdef3a2de58c26e840bd0ef9659259e8f93c3b1023a`,
  max-quality all-on):** diag `[rt-denoise] path-trace RR guides=path-primary 2560x1440:
  normals=u7 RGBA16F (octa RG|roughness B|normalised material A), diffuseAlbedo=u8 RGBA16F
  (sqrt RGB), specularAlbedo=u9 RGBA16F (sqrt RGB); depth/motion=shared G-buffer`; **30.24 fps**,
  masks raw/resolved **1.0000**, clean capture
  [evidence/fleet-rr-path-guides-20261221.png](evidence/fleet-rr-path-guides-20261221.png).
  `gpuFrame` mean 30.150 ms (p50 29.714, p95 34.686, max 38.899); `path_trace` 14.342 (p95 16.591),
  `path_trace_rr` 6.581 (p95 7.349, max 7.674 — roughly in line with prior 6.44–6.59 runs),
  `nrc_update` 7.544, `rr_copy` 0.152, `fsr_upscale` 0.691, `gbuffer` 0.170, `rt_build` 0.107;
  zero drops/anomalies. An initial `path-trace dispatch failed (#1)` during shader warm-up is the
  normal first-frame fallback; subsequent frames ran path-primary RR. No ghosting/artifact in the
  clean capture; a dedicated RR path-vs-raster image-quality A/B remains.
- **Final live `fleet-round18-live`:** DLL `fc5a9ab1…`, timing off, **30.3 fps**, masks raw/resolved
  1.0000, clean live
  [evidence/fleet-round18-live-20261221.webp](evidence/fleet-round18-live-20261221.webp); client left
  running max-quality all-on with config aligned. No ABI change this round.

## Goal round 19 — RR path-vs-raster guide A/B + vanilla full-primary assessment

- Added cached `DX12_RR_PATH_GUIDES=0|false|off|no` control in `rayregen.rs` to force the raster
  G-buffer guide trio for the path-trace RR dispatch; default remains path-primary. Diagnostics
  `guides=path-primary|raster` confirm selection. Rebuilt DLL
  `1e9c0ebd81f87721e8f132f3a3fcc09c72b89bc04f65e73164853befea7138d7`.
- **A/B captures (max-quality, timing off):** raster 30.5 fps / path 30.6 fps, masks both 1.0.
  Full-image mean abs **0.9365/255**, p50 1, p95 3, p99 7, max 75, 17.2% pixels >2, 79.7% >0;
  wall mean abs 0.891 (p99 5; mean 65.558→65.573), grass 1.123 (p99 9; 94.389→94.413), sky
  0.487 (p99 1; 205.701→205.707), left foliage 0.521 (p99 5; 202.880→202.899). Both clean; RR
  guide source changes local pixels modestly with no global brightness shift; no quality win
  claimed without a motion/ghost-focused A/B. Captures:
  [raster](evidence/fleet-rr-guides-raster-20261221.png), [path](evidence/fleet-rr-guides-path-20261221.png).
  Doc `docs/PT-01-RR-PATH-GUIDES.md` updated with control semantics/result.
- **Vanilla full-primary assessment `fleet-full-primary-vanilla`** (env `DX12_PT_FULL_PRIMARY=1`,
  DLL fc5a9ab1, exposure 1.0): 27.5 fps, maskRaw 0.2044, log `preview mode=FULL_PRIMARY …
  formula=diffuseAlbedo*(DirectDiffuse+IndirectDiffuse)+specularF0*(DirectSpecular+
  IndirectSpecular); sky=DirectDiffuse.rgb transfer=exposure->ACES->sRGB; history=Stage-C`.
  Capture [evidence/fleet-full-primary-vanilla-20261221.png](evidence/fleet-full-primary-vanilla-20261221.png)
  is dark, low-exposure and noisy/ragged at silhouettes/water, with no raster textures/entities
  or emission; full-primary remains an experimental debug/verification path, not production
  quality. Default guided preview stays.
- **Final live `fleet-round19-live`:** DLL `1e9c0ebd…`, timing off, **29.9 fps**, masks raw/resolved
  1.0000, clean live [evidence/fleet-round19-live-20261221.webp](evidence/fleet-round19-live-20261221.webp);
  client running max-quality all-on with config aligned. Tests: full Rust workspace green
  (ffx 147 etc); no Java/ABI changes.

## Goal round 20 — additive primary-emission channel landed; synthetic guided emission test inconclusive

### `primary-emission` implementation

- **Shader:** new `OutPrimaryEmission : register(u10)` RGBA16F linear-HDR channel. On covered
  primary hits it writes the resolved terrain `LoadMaterial`/LabPBR or proxy emission using the
  existing `scalar*albedo*4` formulas, clamped `[0,64]`, alpha 1; sky writes zero; primary
  dielectric entry interfaces write RGB zero (secondary emission remains in RR signals). Four RR
  signals unchanged.
- **Native:** persistent RGBA16F emission texture per render size; UAV count **11**, descriptor set
  **25** (`PATH_TRACE_PRIMARY_EMISSION_UAV=10`), bound/transitioned with the guide textures. New
  ABI-v2 export **`dx12RtPathTraceEmissionCopy(ctx, emissionTex)`** copies u10 into a same-size
  Java-owned RGBA16F target on the same command list; format ordinal 43; mismatches rejected.
  ABI regenerated: `java=206`, `exports=199`, `manifest=208`, `additions=9`, `unaccounted=0`.
- **Java preview:** allocates the RGBA16F emission target and copies after dispatch; dense inputs
  `t5` guide, `t6` emission, `t7` history (7 without history, 8 with). Full-primary adds
  `NonNeg(PrimaryEmission.rgb)` to reconstructed linear radiance before exposure→ACES→sRGB; guided
  adds `AcesFitted(NonNeg(PrimaryEmission.rgb))` to display-linear `outColor` before encode;
  material-debug ignores emission. Missing copy disables emission for that frame (log once) and
  leaves non-emissive output unchanged.
- Tests: redstone-rt **213**, redstone-ffx 147, native **88** (+22 ignored), Java **126** (new
  `PathTracePrimaryEmissionTest`), shaders green; 34 extracted preview variants × DXC `ps_6_2 -WX`
  OK and rt_path_trace lib_6_3 DXC OK; full Rust workspace green. Docs
  `docs/PT-08-PRIMARY-EMISSION.md`, PATH-TRACE-PREVIEW-MODES updated. Residual: one extra full-res
  RGBA16F copy/frame (~8 B/texel persistent) cost unmeasured; terrain emission without sidecars
  stays block-average; dielectric entry interfaces zero.
- **Runtime binding on vanilla (`fleet-emission-vanilla` + final live):** log
  `[rt-path-trace] primary emission=RGBA16F 2560x1440 native=u10 copy=dx12RtPathTraceEmissionCopy
  preview=t6 additive=linear-HDR; sky=0`; no failure/unavailable log; final live **30.0 fps**,
  masks raw/resolved **1.0000**, clean capture/live. (The earlier emission-vanilla row alone
  reported mask 0.0/missing — mask telemetry variance; final live with same DLL reports 1.0.)

### Synthetic emission A/B (guided preview) — no visible glow demonstrated

Built an all-1322-block matte synthetic LabPBR pack (`_s=(120,128,0,A)`, mild `_n`) with **A=0**
(control) vs **A=100** (emissive ≈1.57×albedo added), same everything else. Both loaded
`labpbr_s=1322 labpbr_n=1322 flags=3 size=4096x4096`, emission copy active:

- `fleet-emission-off`: 29.9 fps, masks 1.0; `fleet-emission-on`: 29.7 fps, masks 1.0; both clean.
- Off-vs-on full-image mean abs **0.549/255**, p50 0, p95 2, p99 6, max 92, **8.46% pixels >2**;
  wall mean abs 0.773 (p99 6; mean 65.64→**65.44**), grass 0.433 (p99 5; 94.67→94.71), sky 0.346
  (p99 2; 199.99→199.99).
- **No visible brightening/glow** and the tiny pixel changes are within run/dynamic noise; the
  synthetic emissive pack did **not** demonstrate an additive emission effect in the guided
  preview despite active binding/copy. Possible causes (not yet isolated): emission guide values
  not reaching shader alpha decode as expected, additive term too small/mis-tonemapped in guided
  mode, or capture variance. Evidence [off](evidence/fleet-emission-off-20261221.png) /
  [on](evidence/fleet-emission-on-20261221.png). Next: add an emission debug view or raw readback
  to verify u10 contents, then calibrate guided/full-primary addition. No visible emission claim.

Cleanup: synthetic pack removed; options restored to `resourcePacks:[]`.
**Final live `fleet-round20-live`:** DLL `99477fe3471d1c9f4f086f3f076a114c485d06055ed2e29c83cae48b66c5febb`,
timing off, **30.0 fps**, masks raw/resolved 1.0000, clean live
[evidence/fleet-round20-live-20261221.webp](evidence/fleet-round20-live-20261221.webp); client left
running max-quality all-on with config aligned.
## RTX-parity campaign checkpoint — 2026-12-21 evening

Round-1 campaign status: `docs/RTX-PARITY-CAMPAIGN-2026-12-21.md`; parity matrix:
`docs/PARITY-GAP-MATRIX-2026-12-21.md`. Integrated: eval suite/PSModulePath/factory fixes,
29-shot showcase regression gate, Java-only opt-in emission-scale + full-primary history
validity knobs, NRC deadband long-warmup protocol/analyzer, Foundry hero v2, Atrium five-arm
exposure A/B evidence, and two-client quality-pass defect report. Final code tree factory
unit `RUN-20261221-212934-a26665` and smoke `RUN-20261221-213030-16da9c` both PASS; Java 187
tests, eval 118 tests. Defaults/ABI pins unchanged. Tracked playable client pid 21404 left
in-world at playable max-quality all-on. Open: parallel capture concurrency corruption,
carrier look/exposure default, NRC-off multi-scene confirmation, full-primary runtime,
geometry/materials gaps.
