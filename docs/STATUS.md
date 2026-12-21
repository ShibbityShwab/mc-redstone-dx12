# STATUS - Redstone Renderer

Canonical status for this repository. Dated reports under `docs/archive/` are historical; this file and
[PRODUCT.md](PRODUCT.md) are current, and it changes **no shipped default**.

Last verified: 2026-12-20 (Asia/Bangkok) on `redstone-render`. The earlier W7 candidate
`swarm/w7-final` (tree `9fa4e1f`) was never merged to main; the Rust-only cutover is now on this
branch. Detailed dated evidence below from 2026-12-14 is historical except where superseded by the
2026-12-20 section.

**2026-12-21 flatbox ghost — raster path audit (correction to Round 47, no product change):** the
committed flatbox evidence does **not** establish an "all RT off / plain raster" ghost. Every row of
`bench/matrix-fleet-flatbox-{rasteronly,notrace,nofg,nohud,nonc,quartz}.jsonl` records
`rt_shadows=1 rt_denoise=1 rt_path_trace=1 rt_nrc=1 rtx_lights=1 rtx_sky=1 rtx_reflections=1
amd_fg=1 hud_native=1`; only `nolod` actually applied an override (`lod_enabled=0`), so LOD is the
only excluded subsystem. The yaw0 captures of allon5/nolod/nonc/rasteronly/notrace/nofg differ by
only 1.5–4.9/255 mean RGB (run noise), and the HUD is still visible in the "nohud" capture. The
quartz-run log shows path trace + NRC path bridge + RR + 0.65 Stage-C history active during the
ghost. The `terrain_*_improved_fog` raster path itself is clean: an offline probe through the real
`Dx12ShaderCompiler`/rebind gives bindings `ChunkSection,Globals,Projection,TerrainUniform,Fog,
TerrainVertexBuffer(t5),Sampler2(t6),SkySampler(t7),Sampler0(t8)` with matching static samplers
`s6..s8`; Java's 9/10-entry tables, the native push order and the live log agree, with zero
unresolved/missing-sampler lines. The improved-fog `SkySampler.Load` branch cannot execute on the
6–7-block lab wall (`chunkVisibility` is exactly 1 inside 16 blocks and normal fog is 0).
Leading remaining suspect (outside this unit's write scope): the path-trace Stage-B guided preview's
additive specular bucket `outColor += clamp(specColor,0,2)*(specTone*PT_SPECULAR_SCALE)` (0.20) over
the raster carrier, and/or the NRC path-bridge correction, both live in the quartz log. A real A/B
with the RT stack verifiably off (`effectiveConfig` zeros + no active path/NRC lines) is required
before any fix. Full generated HLSL/binding table, evidence lines, experiments and residual risk:
[FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md](../renderer/docs/FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md).

**2026-12-21 FG interactive-stability guard (mitigation, not live-verified):** owner-reported
seconds-long white/cloudy overlay during camera movement/turning pointed provisionally at AMD
Frame Generation after clean `amd_fg=0` motion captures. The code audit found no single
high-confidence FG matrix/jitter/HUD/reset bug; the remaining plausible FG mechanism is
interpolation of camera-motion-unaware temporal content (camera-only MVs cannot describe moving
geometry or slow path-trace/RR shading history). Added a default-on guard in
`FramegenRuntime::prepare`: consecutive rendered-frame camera orientation/position deltas
(yaw+pitch+roll >0.05 deg/frame or translation >0.01 blocks/frame, with a 2-still-frame settle)
suspend generated frames while moving/turning and restore them when still. Opt out with
`DX12_FG_INTERACTIVE_GUARD=0`; thresholds/settle have `DX12_FG_INTERACTIVE_GUARD_*` overrides.
`fg_interp_gate_px`, MVs, jitter, reset ring, HUD callback, shaders, Java and native state were
not changed. CPU proof: `redstone-ffx` 157 passed, `redstone-shaders` and `redstone-native`
offline suites exit 0; no client/GPU run or instance-config edit was performed. Full audit,
evidence lines, runtime expectations and residual risk:
[FG-INTERACTIVE-GUARD.md](FG-INTERACTIVE-GUARD.md). Live A/B still required: if the overlay
persists while moving with the guard engaged (rendered frames only), it is not FG interpolation.

**2026-12-20 resume / RT performance pass:** at `redstone-render`, the opt-in `rt_path_trace=1`
route is now a path-trace-owned frame (no sun-cone mask dispatch, hand denoise, single-signal RR,
NRC, or hybrid composite when active; four-signal AMD RR from maskless capture-depth/motion/colour
guides; fail-open to hybrid). Sun NEE evaluates the sampled cone direction. The default hybrid
path defers the unused hand denoise when G-buffer RR consumes the raw mask and uses a sparse
miss-probe. Final smoke `RUN-20261220-194555-5f797e` passed at 107.3 fps; single-run 1440p
smoke rows are hybrid all-on 123.6 fps vs maskless path-trace all-on 125.5 fps (previous C11
courtyard reference 80.7 fps). `rt_path_trace` remains opt-in; the first-bounce RR albedo
contract (FSR RR 1.2.1 §5.1.1) and full-scene path-trace materials/geometry remain open.
Details, prior art, and caveats: [RT-RESUME-2026-12-20.md](RT-RESUME-2026-12-20.md),
[PRIOR-ART-GI-RT-2026-12-20.md](PRIOR-ART-GI-RT-2026-12-20.md).

**2026-12-20 owner-reported overlay + AMD Redstone/FSR audit swarm:** eight read-only audits are
under [docs/audits-2026-12-20](audits-2026-12-20/) and the prioritized new work list is
[WORK-BACKLOG-2026-12-20.md](WORK-BACKLOG-2026-12-20.md); P0 root-cause/evidence handoff is
[RT-P0-OVERLAY-FIX-2026-12-20.md](RT-P0-OVERLAY-FIX-2026-12-20.md). Commits `34abd89`/`0452ad7` fix the washed sky
(double tone-map of the already display-referred RGBA8 carrier), restores true previous-view depth
for path-trace G-buffers, generates path-trace rays from the raster jittered/bobbed inverse
view-projection (matching capture MVs and RR jitter), ports the missing RayRegen motion-reset
policy, resets/recreates path-trace RR on cuts/resizes, stops recurring reflection readback drains,
builds the camera block once per frame, and wires the previously no-op FG motion gate. Full
path-trace RR albedo contract, FSR4/RR provider tuning keys, real materials/UV/LabPBR, TLAS
entities, NRC-on-path-trace, and GPU pass timestamps remain open work items in the backlog.
Final integrated smoke `RUN-20261220-202240-30ef17` passed (retry 106.1 fps) and the final
path-trace build is left running in-world at 113.0 fps with clean sky/motion captures; the repo
defaults are unchanged.

**2026-12-20 owner settings-menu cleanup:** removed the copied RSO-style `Dx12VideoSettingsScreen`
and its three replacement/layout mixins; Vanilla Video Settings is shown untouched with one
`Redstone Renderer Settings...` button appended at the end. That button opens our own vanilla
`OptionsSubScreen` submenu now expanded to cover render/upscale, HDR, distant LOD, RT shadows, path
tracing/reflections, NRC and AMD FG/motion gate, with dead built-in FG controls no longer exposed.
Real-window evidence and details: [OWN-SETTINGS-MENU-2026-12-20.md](OWN-SETTINGS-MENU-2026-12-20.md).

**2026-12-20 owner max-quality all-on pass:** the factory instance is left running with
`render_scale=100` (native 2560×1440), `rt_samples=8`, full shadow/hand-denoise strength, full-res
NRC settings, high/unlimited distant LOD, HDR10 auto, RT shadows, RR, hand denoiser, AMD FG with
32 px motion gate (64 px at 1440p), path-traced lighting and block lights all enabled. Measured
54–68 rendered fps at native 1440p (FG ~1.7–1.9× presented when stationary). Fixed the all-on
defects: the hybrid-only `rtx_reflections` probe is explicitly gated off under path trace (was
rejected every frame); `rtx_sky` was tested wired to the path-trace carrier but its heuristic cloud
matte caused upward-view sky seams, so it is now explicitly gated hybrid-only too; FG motion
ghosting was fixed with gate 32 and a per-frame RayRegen history reset (`cooldown_frames=1`) —
real-window snapshots during scripted moderate/fast motion are clean. NRC is still not bridged
into path trace and logs/tooltips `rt_nrc effective=off on path-traced frames`. Benchmark
present-dump PNGs during active FG motion can contain stale/generated swapchain buffers; use
real-window captures. Full details and caveats:
[MAX-QUALITY-ALL-ON-2026-12-20.md](MAX-QUALITY-ALL-ON-2026-12-20.md).

**2026-12-20 fleet wave (later):** nine focused implementation agents landed path-trace physical
sky (PT-05), the RR 1.2.1 albedo-free four-signal contract with post-RR reapply (R-002/F-011-A),
typed terrain hit attributes carried through a 24-byte payload/11 SRVs and used for shading
(P-020b), fixed particle-proxy capture (`particles=32`, P-021a), FSR4/RR provider tuning APIs with
7/7 RR defaults queried (F-010-A/F-011-C), incremental material-store + persistent upload ring
without full-queue drains (X-030.1), ping-pong preview history removing a 56.25 MiB/frame copy
(X-030.3), and frame-time percentiles/focus/FG capture truth in bench rows (X-033). The
path-trace→NRC bridge is mechanically working (`nrcPath` frames, training on path indirect) but
its first output smeared geometry; a conservative retune is implemented but remains opt-in
(`DX12_NRC_PATH_BRIDGE=1`, default off) pending a clean in-world A/B. Final live build DLL
`5d5426…` passes Rust/Java (86 tests) and max-quality smoke at 46–58 rendered fps with p50/p99
frame times; full details, evidence and remaining P-020c/d, P-021b/c, P-022, F-014, X-030/033
items: [FLEET-WAVE-2026-12-20.md](FLEET-WAVE-2026-12-20.md).
**Goal round 1:** real stitched Minecraft block-atlas sampling is live on path-traced hits — new
`dx12RtPathTraceSetAtlasSrv` bridge, t11 atlas SRV, manual sRGB decode, per-texel UV × tint into
albedo and RR guide; runtime log `2048x2048 mips=5 format=RGBA8_UNORM`, 45.0 rendered fps at
2560×1440, clean live capture [fleet-atlas-live-20261220.webp](evidence/fleet-atlas-live-20261220.webp)
and build `6b65af14df1d0ead`; tests green (Rust workspace, Java 86, ABI OK). NRC bridge A/B with
420-frame warmup still showed smear patches, remains opt-in; alpha cutout, atlas filtering and
per-texel LabPBR `_n`/`_s` remain open.
**Goal round 2:** P-020d CUTOUT alpha hits are live (CUTOUT sections use a second AnyHit hit group
with 256 B SBT and atlas-alpha cutoff 0.5; leaves are visibly open); NRC path bridge normalized
(coprime training stride covers every grid cell, coverage ramp, dimensionless ≤4%-of-display signed
correction) passes clean A/B at res_div2 near-full ramp and res_div1 full 1800-frame ramp and is
now **default ON** (`fleet-nrc-default-on`, `nrcPath=646/646`, 36.3 fps, clean capture; opt-out
`DX12_NRC_PATH_BRIDGE=0`). Final DLL `bbfafd7f0c89f2b5`, live client running max-quality all-on.
Details: [FLEET-WAVE-2026-12-20.md](FLEET-WAVE-2026-12-20.md) and
[renderer/docs/NRC-PATH-BRIDGE-TUNING.md](../renderer/docs/NRC-PATH-BRIDGE-TUNING.md).
**Goal round 3:** atlas sampling upgraded to explicit-derivative trilinear filtering (camera
ray-differential + ray-cone footprint, per-tap sRGB decode; `ddx/ddy` confirmed illegal in DXR
lib_6_3) and path-trace light/entity uploads cached per descriptor set with direct grid layout (no
408 KiB payload clone, zero-light fast path). Final DLL `3fc3317ab1d443b0`, live max-quality run
33.0 rendered fps, `pathTrace=710/716`, `nrcPath=710/710`, clean capture
[fleet-round3-live-20261220.webp](evidence/fleet-round3-live-20261220.webp); Rust workspace and
Java green (redstone-rt 184). Remaining: LabPBR `_n`/`_s` per-texel maps, real TLAS entity/particle
geometry, full dielectric/optical transport, F-014 UI, GPU timestamps.
**Goal round 4:** P-022a explicit optical classes (UNKNOWN/OPAQUE/WATER/FLOWING_WATER/GLASS/
STAINED_GLASS/ICE/LEAVES_CUTOUT in material flags bits 4..7) and primary dielectric transport
(real face normal, exact Fresnel/TIR, IOR/absorption per class, GGX reflection, ≤4 exit loop with
medium-family validation, Beer-Lambert) landed; F-010/F-011/F-014 provider tuning now has 11
config keys + own UI sliders + `dx12FfxSetProviderTuning` JNI applied at next provider context
(0 = provider default, no call). Final DLL `1c80e11b3f012507`, max-quality live `pathTrace=731/737`,
`nrcPath=731/731`, 34.1 fps, clean capture/evidence, Rust 189/ffx 139/Java 95/ABI OK; live client
running. Next: LabPBR per-texel maps, real TLAS entity/particle geometry, secondary dielectric
media, GPU timestamps/presentation truth.
**Goal round 5:** X-033 async GPU timestamp ring landed and runtime-verified — opt-in
`DX12_GPU_TIMING=1`, new `dx12GpuTimingPoll()` ABI, JSONL `gpuTimingEnabled`/`gpuPassMs`/
`gpuFrameMs`/`gpuTiming`, 8×64 query ring with non-blocking reaping; measured at 2560×1440 max
quality: frame mean 27.28 ms / p95 33.22 ms, path_trace 10.27 ms (37.7% share), path_trace_rr
6.75 ms (24.7%), rr_copy 0.161 ms, fsr_upscale 0.663 ms, zero drops/anomalies. Default-off rows
carry `gpuTimingEnabled=false`/`gpuPassMs=null`. Bench also attempts SDL raise of its own window
(`b25e1f3`); factory smoke `RUN-20261220-225536` got focus=true on a2 but fps 33.1 still failed
the FPS gate; direct focused hybrid 58.1 fps today vs 103.9 earlier — automated smoke/presentation
truth still open. Final DLL `17639d645bb46de6`, live client running max-quality all-on (timing off),
Rust workspace/Java 104/ABI green. Remaining: other GPU passes, LabPBR maps, real TLAS entities,
secondary media, factory smoke.
**Goal round 6:** GPU timing coverage expanded (15 labels; +gbuffer, rt_denoise, hand_denoise,
nrc_update, present_blit, hud_composite, fg_prepare, rt_build) and `scripts/bench.ps1 -GpuTiming`
wired (clears inherited env when absent). Runtime `fleet-gpu-timing2` on DLL `5e6f90ebb121873d`,
max-quality all-on: 35.5 fps, frame mean 27.443 ms/p95 32.001, path_trace 10.385 ms (37.8%),
**nrc_update 8.824 ms (32.2%, new hotspot)**, path_trace_rr 6.717 ms (24.5%), fsr .658, gbuffer
.174, rr_copy .162, fg_prepare .102, present_blit .016, rt_build ~0; zero drops/anomalies. Default
off launch `fleet-round6-live`: 35.0 fps, `gpuTimingEnabled=false`, `gpuPassMs=null`, live client
running max-quality all-on timing off. World/raster pass, validation, overhead A/B still open.
Rust workspace green (gpu 272/native 86), Java 104.
**Goal round 7:** NRC bridge update optimized (warp-aggregated slot atomics, no per-cell shadow
ray in bridge view, skip hybrid calib/pred-copy, deferred targets at closed gate, single SceneColor
decode). GPU-timed `fleet-nrc-update-perf` on DLL `9dad4fb4c08ceceb`: nrc_update **8.824 → 7.598 ms
mean (−13.9%), p95 11.483 → 9.804**, 32.2% → 29.0% share; gpuFrame mean 27.443 → 26.157 ms,
35.5 → 36.9 fps; zero drops/anomalies; clean capture; default-off live 36.5 fps, client running
max-quality all-on. Formula/stride/targets unchanged; short run printed early-gate `bridgeGate=0`
full-grid/calib0/predCopy0. Tests ffx 140/shaders green/Rust workspace green, Java 104. Remaining:
further NRC provider cost, LabPBR maps, real TLAS geometry, world pass timing, factory smoke.
**Round 8 audit:** 1900-frame full-coverage optimized run: 37.1 fps, nrc_update 7.382 ms mean
(28.1% share), clean image; BUT `bridgeGate` max 0.0079 (typically 0.0000–0.0004) because held-out
error far exceeds drift noise → confidence ~0.008; effective NRC correction ≤~0.03% display. Bridge
trains/infers/composites but visual correction is nearly suppressed; prior full-ramp clean runs
were not confidence-full. Long-run mask telemetry showed 0.0000/missing while image clean. Next:
path-primary NRC guides/target agreement before opening gate; LabPBR sidecars in progress.
**Goal round 8 (implementation):** per-texel LabPBR `_s`/`_n` sidecar atlases landed — Java builds
atlas-aligned 2048² RGBA8 maps from stitched sprites (new `dx12RtPathTraceSetLabPbrAtlases` ABI,
t12/t13, b2 flags), shader applies roughness/F0/metal/emission/normal only when bound with exact
block-average fallback. Vanilla runtime `fleet-labpbr` (DLL `3ee84fadcf8437cc`): 37.9 fps,
pathTrace=657/660, nrcPath=656/656, logs labpbr_s=0/n=0 + native generation=1 size=0x0 absent/absent,
clean capture/live; no real LabPBR pack exists locally so per-texel shading is CPU/source-tested
only (ignored GPU probe compiled). Tests rt190/ffx140/native86/Java110, ABI 204/199/206 OK. Live
client running max-quality all-on, config aligned. Next: real LabPBR pack A/B, real TLAS entity
geometry, NRC guide agreement, factory smoke.
**Goal round 9:** entity/particle proxies upgraded from analytic primary AABBs to real main-TLAS
instances of a shared 12-tri unit-cube BLAS (5,820 B) with scale+translate AABB transforms, tagged
proxy hit attributes (colour/emission/thickness/kind) and flat `ResolveProxySurface` shading;
traced by primary/shadow/GI/reflection/transmission rays. Runtime `fleet-tlas-proxies` (DLL
`63eaad33c7497d70`): proxies=32, terrainInstances=1234, totalInstances=1266, proxyTris=384,
pathTrace=747/752, nrcPath=747/747, 34.6 fps, masks 1.0, clean capture/live; still AABB proxy cubes
(no skinned/block-entity/item meshes or textured quads), rebuild cost unmeasured. Also live-validated
provider overrides: RR stability-bias=0.74 applied 1/1 OK and FSR4 reactiveness-scale=390000 applied
1/1 OK (`fleet-tuning-live`, 37.0 fps); overrides removed for default live. Tests redstone-rt 199,
Java 110, Rust workspace green. Live max-quality client running defaults, config aligned.
**Goal round 10:** FSR4 sharpening wired: `upscale_sharpness` 0..100 → per-dispatch
`enableSharpening`/`sharpness` 0..1 applied on next FSR4 dispatch (no recreate/ABI); runtime
`fleet-fsr4-sharpness` (DLL `0fc8eda7c9d44e51858fd5b6510847d6dbe671cca61cb7b3dd2742854cf0486d`,
max sharpness 100) logs sharpen=1 sharpness=1.00 at context+dispatch, 33.5 fps, masks 1.0, clean
capture/live. Owner caveat: Dx12Config fallback sharpness=60 now drives FSR4 if key absent; not
changed. Also measured TLAS proxy rebuild GPU cost: `rt_build` mean 0.107 ms / 0.4% share (frame
mean 25.902 ms, 33.65 fps, 75 captures, zero drops) — not the bottleneck. Tests ffx 143/native 86/
Java 110, Rust workspace green. Live client running max-quality all-on with sharpness 100, config
aligned. Remaining: real skinned/block-entity meshes, NRC confidence, LabPBR pack A/B, secondary
media, factory smoke.
**Goal round 11:** P-022b bounded secondary dielectric transport landed (secondary reflection/
post-exit transmission/GI rays trace Scene + WaterScene, nearer dielectric hit shaded Fresnel/IOR/
TIR/Beer-Lambert, ≤4 exits, one secondary dielectric event per ray). Runtime
`fleet-secondary-dielectric` DLL `9e0c9e264c51f3d7db0864db2da42bbf300db5c53283f604cdfead918fa67d90`:
pathTrace=669/674, nrcPath=669/669, proxies=32, sharpness1.0, 30.7 fps, masks 1.0, clean capture/live
(fps down from 33.5–34.1 single runs; dual-TLAS cost not yet GPU-timed). FSR4 sharpness 0 vs 100
image A/B: Laplacian mean 4.04→8.19 (2.03×), gradients +61%, luma mean −0.19%, 57% pixels changed;
sharp0 control logs sharpen=0/sharpness=0.00, 34.1 fps. Tests rt202/ffx143/native86/Java110, Rust
workspace green. Live max-quality client running sharpness100 config aligned. Next: secondary
media recursion/rough refraction, NRC guides, real meshes, LabPBR pack, factory smoke.
**Goal round 12:** NRC bridge path-primary guides live — path raygen writes RGBA16F normal+coverage
(u4) and linear albedo+roughness (u5); NRC binds t4/t5, bridge MakeRecord uses validated path
guides (hybrid unchanged), diag `guides=path-primary`; full-coverage `fleet-nrc-guides-full`
(DLL `bc359f5b0a3415b09c10f6f134e845ebd9a321982cb58868edeb3ccd17b4f312`): held relL1 0.141–0.145
vs roll 0.170–0.175, bridgeGate max **0.3477** (prior 0.0079, ~44×), resets still drop gate to
0.087 at capture; 30.3 fps, masks1.0, clean capture. Short `-GpuTiming`: frame mean 30.384ms,
path_trace 14.721ms (+1.08 from guide writes), nrc_update7.55. Secondary dielectric timing
`fleet-secondary-timing`: path_trace 13.646ms vs 10.2–10.4 before (+~3.3ms/+32%), frame mean
29.194ms, 31.2fps. Final live running DLL bc359f5b timing off 30.3fps, config aligned. Tests rt204/
ffx145/native86/Java110, Rust workspace green.
**Goal round 13:** water-family culling for secondary dielectric rays landed: AccelScene water
bounds (union of active 16³ section cubes, fail-closed), new b3 root constants, WaterRayMayHit slab
test at all four WaterScene trace sites + opaque-front shortening. Runtime `fleet-water-cull`
(`-GpuTiming`, DLL `d2382ea8bcf6b08196e31404cb8bed6e3bb97bfaf1d79f9b0043740d41d04216`): path_trace
14.366ms vs 14.721 (−2.4%), gpuFrame 30.015 vs 30.384ms (−1.2%), 30.15 fps, zero drops/anomalies,
masks 1.0, clean capture. Modest savings because water bounds cover most rays around camera; not
full recovery of secondary cost. Final live `fleet-round13-live` timing off 30.6fps masks1.0.
Tests rt207/shaders/native check green, Java110 unchanged. Live client running max-quality all-on
config aligned.
**Goal round 14 (verification):** sustained live run on guide build reaches NRC `bridgeGate=1.0000`
at frames 3960/4320/9060/11940 (143–407 s, reset=0, guides=path-primary) — full confidence gate
opens with enough settled frames; live screenshots clean. Fresh full-coverage benchmark
`fleet-nrc-open-gate` (DLL `d2382ea8`, 30.2 fps, masks1.0) ended at frame~2460 with oscillating
gate (0.96→0.117→0.002–0.006→0.085) due to resets, so short capture is not a stable full-gate
probe. Final live `fleet-round14-live` timing off 30.0 fps masks1.0. No code changes; next: paired
on/off image diff at gate 1.0 and remaining mesh/LabPBR/factory items.
**Goal round 15 (LabPBR runtime test):** temporary synthetic LabPBR pack (all 1322 block textures:
smooth metallic `_s`, strong bump `_n`) loaded on DLL d2382ea8: Java log sprites=3976 labpbr_s=1322
labpbr_n=1322 decodeFail=0 flags=3 size=4096x4096; native t12/t13 specular=bound normal=bound;
29.4 fps, masks1.0, clean capture. Pack discovery/atlas build/upload/SRV binding proven. BUT image
visibly unchanged: wall mean abs diff 0.196/255 (noise); path preview is guided raster preview
(COMPOSITE_PS modulates raster sceneLinear gain/tint) so LabPBR material shading is not visibly
expressed. LabPBR visible effect remains undemonstrated; needs guide/material debug view or fuller
primary-shaded preview. Pack/options cleaned up; final live fleet-round15-live vanilla 29.8 fps
masks1.0, clean; config aligned. No code changes.
**Goal round 16:** opt-in `DX12_PT_FULL_PRIMARY=1` radiance reconstruction + `DX12_PT_MATERIAL_DEBUG`
mosaic/albedo/f0/metal views landed (default preview source-unchanged; Java 118 tests, 10 HLSL
variants DXC syntax-checked). Runtime material-debug with all-block synthetic LabPBR pack shows
world almost entirely sky/uncovered sentinel (dark blue-gray) with only small material patches →
the decoded guide from RR-denoised signals is uncovered/zero for most pixels. This major R-002
finding explains absent LabPBR effect: path guide survival through RR to composite is not working
broadly; fix alpha-preservation or move guide to separate texture, then re-test. Paired NRC on/off
long-warmup captures differ (mean abs 1.19/255, p99 22, 49.7% pixels) but not frame-identical;
gate fluctuated 0.0035–0.4578; attribution incomplete. Pack/options cleaned; final live
fleet-round16-live default preview 30.4 fps masks1.0 clean DLL d2382ea8 config aligned.
**Goal round 17 — R-002 guide fix landed & runtime-proven:** root cause was FFX RR not carrying
in-band direct-alpha guide (SDK marks direct-alpha input Undefined). Added dedicated RR-independent
RGBA8_UNORM primary guide u6 (rgb diffuseAlbedo8, a=128|F0_7 coverage, zero=sky), copied via new
`dx12RtPathTraceGuideCopy(ctx, target)` ABI into Java preview t5 with legacy fallback. ABI java=205
exports=199 manifest=207 additions=8. Synthetic LabPBR pack material-debug now broadly filled;
default guided preview differs strongly (full diff mean9.1/255, 86.4% pixels>2, wall +16.4%) and
LabPBR effect is visibly expressed. Full-primary mode ran mechanically (dark path-only image;
not production-tuned). Tests rt209/native87/Java122, 18 HLSL DXC variants OK. Final live
`fleet-round17-live` DLL `a4aac6162b685a58daa9eaba4aa5898cf934ab32f8ed8403b2a3f3bb0b209dd1`, vanilla,
29.9 fps, masks1.0, pathTrace656/662, nrcPath656/656, clean; config aligned. Pack/options cleaned.
**Goal round 18 — PT-01 landed:** Ray Regeneration on path-trace frames now consumes path-primary
RGBA16F guides u7 (octa normal|roughness B|material type A), u8 sqrt diffuse albedo, u9 sqrt
scalar F0, with raster G-buffer fallback only if any path guide missing/stale; depth/motion still
shared G-buffer; hybrid unchanged. UAV count10/descriptors24. Runtime `fleet-rr-path-guides`
(-GpuTiming, DLL fc5a9ab151988ef0c551bcdef3a2de58c26e840bd0ef9659259e8f93c3b1023a): diag
`path-trace RR guides=path-primary`, 30.24 fps, masks1.0, clean capture; gpuFrame mean30.150ms,
path_trace14.342, path_trace_rr6.581, nrc_update7.544, zero drops/anomalies. Tests rt211/ffx147/
native87/shaders green. Final live fleet-round18-live timing off 30.3fps masks1.0 clean; config
aligned. Next: RR path-vs-raster image A/B, coloured F0 richer guides, NRC fixed-frame A/B,
real meshes, world pass timing, factory smoke.
**Goal round 19:** RR path-vs-raster guide A/B control `DX12_RR_PATH_GUIDES=0` added (DLL
`1e9c0ebd81f87721e8f132f3a3fcc09c72b89bc04f65e73164853befea7138d7`). Raster 30.5fps vs path
30.6fps, masks1.0; captures differ modestly (mean abs0.9365/255, p99 7, 17.2% pixels>2) with no
brightness shift (wall means 65.558→65.573); clean; motion-quality win not yet quantified.
Vanilla full-primary preview assessed: 27.5fps, dark/noisy/ragged path-only image, no
textures/entities/emission → remains experimental debug path, default guided preview stays.
Final live fleet-round19-live 29.9fps masks1.0 clean, config aligned, full Rust workspace green.
**Goal round 20:** additive primary-emission channel landed — path u10 RGBA16F (terrain/LabPBR/proxy
emission, clamp 64, sky/entry zero), UAV count11/descriptors25, new ABI `dx12RtPathTraceEmissionCopy`
(java206/exports199/manifest208/additions9), Java preview t6: full-primary adds before ACES, guided
adds AcesFitted(emission) to display-linear outColor; debug ignores. Runtime binding log active on
vanilla; final live `fleet-round20-live` DLL `99477fe3471d1c9f4f086f3f076a114c485d06055ed2e29c83cae48b66c5febb`
30.0fps masks1.0 clean. Synthetic all-block A=0 vs A=100 _s pack: diff mean0.549/255,p99 6,8.46%>2;
wall mean 65.64→65.44 → **no visible glow demonstrated**; needs emission debug/raw readback and
calibration. Tests rt213/ffx147/native88/Java126, DXC 34 variants, Rust workspace green. Pack/options
cleaned; config aligned.
**Goal round 21:** emission debug tooling added (`DX12_PT_EMISSION_DEBUG=1 raw / 2 aces`,
MATERIAL_DEBUG=emission; sentinel dark blue-gray, covered-zero black, copy-failure magenta), Java
`_s.emissiveTexels` + native `_s atlas uploaded alpha0/emissive/sentinel` breadcrumbs. Runtime
`fleet-emission-debug` on emissive A=100 synthetic pack (DLL d691cc7c): Java emissiveTexels=551936,
native alpha0=16225280 emissive=551936, copy active; debug capture covered terrain black (copy
valid), wall mean0.452/max48, grass mean0.318/max6 → primary emission zero/near-zero before preview
addition. Likely alpha sampling/upload/UV mismatch or decode; needs `_s` RGBA debug/alpha inspection.
Legacy block-average emissive contract also mismatched. Tests rt214/native88/Java130, DXC variants.
Pack/options cleaned; final live fleet-round21-live 29.8fps masks1.0 clean recapture, config aligned.
**Goal round 22:** deeper emission-alpha audit ruled out obvious format/pitch/shader-carry bugs
(ordinal6=RGBA8_UNORM; planner format-aware; full float4 bilinear/alpha; Java blit alpha). Runtime
emission debug with A=100 synthetic pack reproduced covered-black/near-zero values. Unexplained;
needs sampled `_s` RGBA debug view/raw readback to localize alpha sample vs decode. No speculative
code change. Synthetic pack removed/options restored. Final live `fleet-round22-live` vanilla DLL
`d691cc7cbae75eed70bb7b18af394fb593967c5be44d519b1432f730a47ca5df` 30.1fps masks1.0 clean, config
aligned.
**Goal round 23 — sampled `_s` alpha probe:** `DX12_PT_LABPBR_DEBUG=1|rgb|alpha|metal` (bits 8..15
of LabPbrAtlasFlags.x, no ABI) writes the exact shading-sidecar sample to emission RGB for
EMISSION_DEBUG. Runtime on A=100 synthetic pack (DLL
`716efc32306501e4620934f1eaaf975dcdc7b81bae9b74756ecf4e45e11db15d`): `alpha` probe wall mean
0.5/max48/nonzero16.8%, grass mean0.6/max8/nonzero81.7%; `metal` positive control wall mean89.29/
p99 101/nonzero95.2%, grass19.26/97.1% (expected ≈99 for G=128) → RGB/G sample correctly but
alpha is near-zero in sampled texture despite 551,936 emissive bytes. Root cause narrowed to native
`_s` upload/copy or SRV alpha mapping; Java bytes/UV/decode/preview ruled out. Next: fix upload/alpha
mapping or move emissive to separate surviving R8 atlas/channel. Tests rt216/native88/shaders green.
Pack/options cleaned; final live `fleet-round23-live` vanilla DLL 716efc32 31.2fps masks1.0 clean,
config aligned.
**Goal round 24:** dedicated LabPBR emissive atlas t14 added (RGBA8 R=G=B=_s alpha, flag bit2,
SRV15/UAVbase15/26 descriptors; fallback `_s.a`; alpha probe reads t14.r). Runtime DLL
`13cf6344a82026226ee052c8fc79541432c3cd83a43f3972ecb08be6126a1ea4`: t14 bound=true but alpha probe
still near-zero (wall mean0.46/max48); decisive RGB probe wall meanRGB[52.28,91.62,0.52] vs
synthetic sidecar expected[96,99,0] and neutral fill[58,99,0] → sampled `_s` is neutral fill.
Root cause reframed: sidecar atlas sampled at wrong UV/misaligned with base atlas sprite regions
(hit-attr UV likely sprite-local/different basis); native alpha upload probably innocent. Prior
synthetic-pack LabPBR visible-effect claims retracted; dedicated-guide coverage fix remains valid.
Next: align sidecar atlas/UV basis then rerun RGB probe + A=100 vs 0. Tests rt218/native88/shaders
green. Pack/options cleaned; final live fleet-round24-live vanilla DLL13cf6344 29.9fps masks1.0
clean, config aligned.
**Goal round 25 — stitcher-padding UV origin fixed (Java LabPbrAtlasLoader, DLL unchanged 13cf6344):**
hit UVs are atlas-global in padded sprite basis; loader blitted sidecars at raw getX/getY 16px off
(mip4 padding). Now origin=uvBasisOrigin(sprite.getU0()/V0(), atlasSize); summary
`uvOriginPadded=3976 uvOriginPadMax=16px`. Java 133 tests green. Runtime on synthetic A=100 pack:
RGB probe wall [83.27,87.37,0.51] (was neutral[52.28,91.62], expected synthetic R>G now); alpha
probe wall mean75.79/max100/p99 91/nonzero92.5%, grass15.61/max100/p9991, sky sentinel35.33 (was
0.46/max48). Default guided A=0 vs A=100: full mean abs56.915/255,p99 155,max200,77.8% pixels>2;
wall mean65.63→138.41 (+111%), grass94.66→113.26, sky unchanged → primary emission visible, sidecar
LabPBR now genuinely sampled. Extreme emissive pack bright/blown by design, not production art.
Pack/options cleaned; final live fleet-round25-live vanilla new jar DLL13cf6344 29.8fps masks1.0
clean, config aligned.
**Goal round 26 — final-build timing + factory smoke:** `fleet-round26-timing` (-GpuTiming, DLL
13cf6344 + padded-UV jar, max-quality all-on): 30.3fps masks1.0, zero anomalies/drops; gpuFrame mean
30.013ms (p50 29.764,p95 34.390,max38.337); path_trace14.118(p95 16.619); path_trace_rr6.622;
rr_copy0.155; nrc_update7.559(p95 8.787); fsr0.688; gbuffer0.176; rt_build0.107; present0.016;
fg_prepare0.098 → within noise of round18, no measured regression. Factory smoke
RUN-20261221-022811-40a4f4: all guards pass (world reset, watcher max stall0, no device loss, DRED
2 creations/0 removals, user save unchanged59 files sha8cf76f…), smoke.check FAIL fps37.5 (−68.4%
vs old baseline; baseline invalidated hashes current DLL13cf6344/jar1f1823ef vs baseline
57c15dcd/3a7ec822); masks raw0.3127/resolved0.3057 coverage ok. No smoke pass claimed. Final live
fleet-round26-live vanilla template-world pose 30.1fps masks1.0 clean, config aligned.
**Goal round 27 — final integrated pass + motion check:** fmt OK; full Rust workspace green
(rt218/ffx147/native88+22 ignored/shaders 27+12+8+1); Java 133 tests build OK; ABI check
java206/exports199/manifest208/unaccounted0/additions9. `fleet-round27-motion` (-GpuTiming, final
DLL13cf6344 + padded jar): moderate 24.4fps/masks1.0/gpuFrame34.62ms/0 anomalies/13.88s; fast
24.0fps/masks1.0/gpuFrame35.438ms/0 anomalies/11.97s; both captures during motion, reviewed clean
no obvious ghost trails; BENCH PASS. Final live fleet-round27-live vanilla 29.6fps masks1.0 clean,
config aligned. Goal still active: smoke fps gate failing, realistic LabPBR look-dev, NRC A/B,
real skinned meshes and world-pass timing remain open.
**Goal round 28 — valid non-emissive LabPBR material evidence:** after the padded-UV fix,
`fleet-emission-fixed-off` (mild synthetic pack `_s=(120,128,0,0)` + `_n` bump, non-emissive) vs
vanilla `fleet-round26-timing` same pose/build family: full mean abs1.193/255,p50 1,p95 5,p99 11,
max130,22.8% pixels>2; wall mean abs1.024 (p99 7; means65.63 vs65.83); grass2.331 (p99 13; means
94.66 vs94.31); sky0.72 (means209.60 vs209.55). Local roughness/normal modulation genuine, no
brightness shift; synthetic all-block palette only, realistic look-dev open. No code/relaunch this
round; round27 live client remains running final build, max-quality all-on, config aligned.
**Goal round 29 — legacy block-average LabPBR decode aligned (Java LabPbrSidecar):** R→per-texel
roughness mean, G→metal fraction count(G≥230), B no longer emissive (porosity/SSS carried), A
1..254→linear emissive, 255 ignored, 0 valid; neutral→roughness0.6977/code178/nonmetal/emissive0;
no F0 field in block-average (shader heuristic stays, atlas exact F0). Java-only, no ABI/Rust.
LabPbrSidecarTest rewritten to13 LabPBR1.3 tests; Java full **139 tests 0 failures**, build OK.
Docs P-020c-LABPBR/PT-08 updated. No in-world block-average fallback A/B. Final live
fleet-round29-live vanilla new jar DLL13cf6344 32.5fps masks1.0 clean, config aligned.
**Round 30 / final snapshot:** the 30-round goal run ends at code HEAD `3010e51`, DLL
`13cf6344a82026226ee052c8fc79541432c3cd83a43f3972ecb08be6126a1ea4`, live `fleet-round29-live`
32.5 fps masks1.0 vanilla max-quality all-on, config aligned. Consolidated verified results,
timing/motion/smoke evidence and the open items that keep the goal active are in
[FINAL-SNAPSHOT-2026-12-21.md](FINAL-SNAPSHOT-2026-12-21.md). The goal is **not** marked complete:
factory smoke fps gate, realistic LabPBR look-dev/coloured F0, full-primary production quality,
NRC fixed-frame A/B, wider secondary media, real skinned/block-entity/held-item particle meshes,
world-pass timing and owner gates remain open.
**Restart round 31 (goal extended to 120 rounds, active):** fleet relaunched with three workstreams.
(1) `smoke-fps` diagnosis in `docs/evidence/SMOKE-FPS-DIAGNOSIS-2026-12-21.md`: smoke fps failure is
measurement-validity (single 75-frame window after 120 warm-up; same DLL/profile swings 31.8–190.9
fps across launches, ~50–119 within one launch; clocks similar fast/slow; not config leak/recent
regression; old baseline lacks new fields). After closing idle unowned PrismLauncher GUI, factory
smoke `RUN-20261221-094706-0d82f9` **passed attempt 1: 103.2 fps, p50 9.40ms, masks 0.3103/0.3030,
all guards pass** on DLL `c8764acf…` = clean integrated rebuild hash. Fragile single-window gate;
recommend median of ≥3–5 runs/longer warm-up; baseline refresh owner-gated. (2) LabPBR sidecar
padding edge-extrusion landed: runtime `uvPadExtruded=6117376`; alpha probe wall mean
79.11/max99/p99 90/nonzero93.4%; pre/post diff mean abs5.1924/255,p99 88,16.3% pixels>2, sky
identical. (3) Proxy capacity 32→64 with kinds 3 block-entity/4 held-item, nearest-first budgets
(entities≤24, blockEntities≤32, heldItems≤2, particles rest); runtime particles=64 boxes=64
cap=64 (blockEntities/heldItems 0 at template pose → unit-tested only, not in-world observed).
Tests: Java **152**, redstone-rt **220**, native 88 (+22 ignored), shaders green, full workspace
green, ABI OK. Build DLL `c8764acf57c55f667b455f1d281d9812e748d026b6d8e7b81cda96ad708185d8`;
live `fleet-round31-live` 29.9 fps masks1.0 clean, config aligned; goal active 31/120.
**Round 32 — NRC fixed-gate control + robust smoke median gate:** `DX12_NRC_FIXED_GATE=0..1`
(radiance_cache.rs) pins bridgeGate and locks resets after entry; tests ffx151. Scenario
`nrc-fixed-gate.json` (FG off, warmup3600, 1280×720). Runtime DLL
`6b5251fdc9b129c946012ca3a1c6dfee600f2a1d28e060e9a51197cbf2ace6b2`: gate1 100.6fps / gate0 92.6fps;
ARMED lines for1.0000/#3 frame397 and0.0000/#3 frame401; periodic frames show gateLock=fixed,
bridgeGate=1.0000/0.0000 through frame4140 (one later RESET#4 init frame4180 in tail, needs
confirmation). gate1-vs-gate0 full mean abs1.0193/255,p95 5,p99 9,max56,>1 29.66%,>2 19.83%; wall
abs0.928 signed+0.231; grass1.118 signed-0.272; sky0.424 p9915 (cloud drift). Same compositor, only
gate differs; tighter than earlier non-matched1.19/p9922/49.7%>2; residual dynamics. Smoke gate:
`check.ps1 -Fast` now 3 same-build launches, 600 warmup+600 fps frames, maxFps240, median/spread
reported; lib tests38, selftest36 pass. E2E `check.ps1 -Fast -SmokeFpsRepeats3`: launches
200.1/212.6/218.1, median212.6fps, spread8.4%, masks0.308/0.303 pass; fps numeric gate FAIL +79%
vs stale baseline118.8 (invalidated), baseline/policy untouched. Evidence
docs/evidence/smoke-fps-median-20261221.json + run log. Live fleet-round32-live DLL6b5251fd
30.0fps masks raw0.9600/resolved0.9150 clean, config aligned; goal active 32/120.
**Round 33 — full-primary quality slice (Java-only, default guided untouched):** auto exposure
default ON for full-primary only (env AUTO_EXPOSURE, AUTO_KEY0.10, EXPOSURE bias; 8×8 stratified
highlight-robust geometric mean, gain clamp0.05–8), guide-edge-aware 3×3 denoise default1.0
(`DX12_PT_FULL_PRIMARY_DENOISE`), Reinhard tonemap option; Stage-C history unchanged. Java **156
tests 0 fail**, DXC46 variants OK; rt220/native88 green. Runtime DLL6b5251fd + new jar, env only
DX12_PT_FULL_PRIMARY=1: log autoExposure=on autoKey0.1 tonemap=aces denoise=1.0; 30.7fps masks1.0
capture ok. Auto vs old R19: mean52.13→94.83, median luma15.19→57.18, p90 160.3→229.5, dark<8
22.08%→3.96%, clip≥250 only0.24%; manual e2 mean69.68/median28.85/dark8.29%. Brighter/readable
path-only but still noisy/ragged/no raster carrier → experimental opt-in, cost unmeasured. Final
live fleet-round33-live default guided 33.5fps masks1.0 clean, config aligned, DLL6b5251fd; goal
active. Next: full-primary cost/noise, NRC tail reset, owner baseline refresh, in-world proxies.
**Round 34 — full-primary tuning/cost + LabPBR pack tool:** key0.05 auto: mean72.25, median32.96,
p90202.61, dark<8 7.0%, clip0; key0.10 Reinhard: mean86.55, median59.84, p90185.88, p99219.52,
dark2.33%, clip0% vs ACES mean94.83/median57.18/dark3.96%/clip0.24% → Reinhard balanced optional,
default stays ACES0.10. -GpuTiming same build: old manual gpuFrame28.357ms/path_trace12.324ms/fps
31.87; auto exp+denoise0 29.175(+0.818)/12.854/fps30.69; auto+denoise1.0 33.102(+4.745)/
16.660(+4.336)/fps25.65 → auto ~0.8ms, denoise ~3.9ms (~12% frame), both opt-out env, full-primary
only. New scripts/labpbr_test_pack.py (mild/metallic/emissive/realistic; build/install/uninstall/
status; 17 unit tests OK, real-jar builds valid, temp-instance roundtrip OK), docs
LABPBR-TEST-PACK-TOOL.md + P-020c §12; not yet installed on live instance. User accidently exited
client; stale bench job killed, live relaunched fleet-round34-live default guided 30.4fps
mask telemetry0/missing but clean screenshot, config aligned, DLL6b5251fd+jar156 tests; goal active.
**Round 35 — realistic synthetic LabPBR pack via new tool:** built/installed `realistic` mode
(117 textures,234 sidecars,115760B) on factory instance, status OK; runtime `fleet-labpbr-realistic`
on DLL6b5251fd: sprites=1566 labpbr_s=117 labpbr_n=117 decodeFail=0 flags=3 size=4096x2048
_s.emissiveTexels=0 _s.alpha255=0 uvOriginPadded=1566 uvOriginPadMax=16px uvPadExtruded=584704;
25.0fps masks1.0 capture; clean natural vanilla-like image no blow-out. vs vanilla baseline mean
abs10.6998/255,p50 4,p95 38,p99 112,max230,>2 73.83%; wall abs9.687 means65.83→63.86 signed-1.97;
grass abs12.933 means94.31→96.80 signed+2.49; sky7.063 means209.55→212.57 signed+3.02 (cloud
drift/pack texture overrides, not isolated photometric A/B). Uninstall real-instance verified:
options restored from backup, backup+zip removed, resourcePacks[]. Final live fleet-round35-live
vanilla default guided 28.9fps masks1.0 clean, config aligned, DLL6b5251fd+jar156 tests; no code
changes this round; goal active.
**Round 36 — world_raster GPU timing label:** new label ordinal15 appended (existing unchanged),
measures Java 26.4 main world render pass Solid/Main from after BeginRenderPass to before matching
EndRenderPass; excludes water mask/separate sky-clouds/OIT/LOD/HUD/GUI/RT/FFX/NRC. New ABI
`dx12GpuTimingScope(ctx,scope,begin)` scope1; query budget128/slot; ABI java207/exports199/manifest209/
implemented150/additions10. Java160 tests, gpu timing15, native pin, rt220 green; fmt OK.
Runtime fleet-world-raster-timing DLL `396c9ad87f6e0e56a6cad189175b666c5130734660a99d70d6f8ae03ee52378c`
+jar -GpuTiming: 31.1fps masks1.0, anomalies0 drops0; gpuFrame mean29.592 p5029.117 p9534.223 max39.025;
path_trace13.395 p9515.671, rr6.554, rr_copy.160, nrc7.571, fsr.690, gbuffer.171, rt_build.108,
present.016, fg_prepare.097, **world_raster mean0.259ms p95.295 max.330 n75**. Final live
fleet-round36-live 30.6fps masks1.0 timing off config aligned on new DLL; screenshot at flower/leaf
pose shows persistent white/yellow speckled proxy-cube artifacts around foliage/flowers across two
captures → open proxy artifact (likely particle/ambient proxy cubes), not claimed clean; not caused
by timing (off path no calls). Next: investigate/fix proxy speckles. Goal active.
**Round 37 — user-reported motion overlay (white cloudy overlay lagging seconds):** recovered
garden pose from player NBT (camera[68.16,70.67,-300.81,27.0,31.65]); added garden-artifact,
garden-motion-slow, max-quality-motion-slow scenarios. Static garden splotches reproduce but
persist with DX12_PT_PROXIES=0 AND rt_path_trace=0/hybrid → not TLAS proxies (retract proxy
attribution); likely raster ambient particle/flower content, distinct from motion overlay.
Single-frame slow-motion captures all-on/nofg/norr looked clean (inconclusive). Live isolation:
relaunched max-quality diagnostic with **amd_fg=0**, row fleet-diagnostic-nofg 29.6fps masks1.0;
user moved, two CUA captures ~1.2s apart clean landscape no white overlay → **FSR frame generation
primary suspect**, provisional pending user confirmation. Live left running diagnostic amd_fg=0
(not all-on) at garden pose, config aligned. Next: confirm, isolate/fix FG (motion vectors/UI/
generated frame), restore amd_fg=1. Goal active.
**Round 38 — FG interactive-stability guard mitigation (DLL ef9b4e6f):** default-on guard in
ffx framegen/motion: rotation delta >0.050deg/frame or translation >0.010 blocks/frame suspends
interpolation; resumes after 2 still frames. Env DX12_FG_INTERACTIVE_GUARD (default on; 0 disables),
_ANGLE_DEG, _TRANSLATE_BLOCKS, _SETTLE_FRAMES. ffx157 tests (6 new), native88, shaders green, fmt OK.
Runtime fleet-garden-fg-guard all-on garden-motion-slow: 24.9fps masks1.0 capture; logs guard ON,
still interpolation=on guard=released with generated accumulating; rotation 0.122deg →
interpolation=off guard=engaged, generated frozen464 across rendered834→954; released stillFrames2;
prepareFail0. Root cause unproven; mitigation + A/B. Live restored all-on amd_fg=1 guard on at garden
pose fleet-round38-live DLLef9b4e6f 29.9fps masks1.0 capture; config aligned all-on. Static splotches
unchanged (separate raster content). User to test movement. Goal active.
**Round 39 — garden splotch identification:** repeated static capture with Minecraft particles
disabled (options particles:0, restored): splotches persist identically; with proxies off and path
trace off also present → not particles/proxies/path trace; narrowed to raster-world cutout/
crossed-quad crop/foliage content (yellow/white pixelated quads at the planter) — raster cutout
bug to investigate. Live diagnostic noFG had no user guard-engaged events yet; client relaunched
all-on with FG guard fleet-round39-live DLLef9b4e6f garden pose 26.4fps masks1.0 capture; config
aligned all-on, options restored; awaiting user movement confirmation. Goal active.
**Round 40 — garden static splotches are normal crops/flowers, not a bug:** raster-cutout audit
(renderer/docs/GARDEN-SPLOTCH-DIAGNOSIS-2026-12-21.md): terrain.fsh ALPHA_CUTOUT discard survives
translation offline; terrain_cutout pipeline compiled; mip probes preserve coverage. Runtime
mipmapLevels:0 (was4) garden capture fleet-garden-mip0 shows same yellow/white patches (28.1fps,
masks0.926/0.911) → not mip erosion/cutout bug. Combined with particles:0/proxies:0/path-off
unchanged + zoom showing wheat stalks and white flowers in rows → normal vanilla garden content.
Retract proxy/cutout/particle-artifact labels; proxy-artifact leaf closed not-a-bug. Client
relaunched all-on FG guard fleet-round40-live garden pose DLLef9b4e6f 29.0fps masks0.957/0.940
capture, config aligned all-on, options restored mipmapLevels4/resourcePacks[]. Real issue remains
motion overlay; guard mitigation awaiting user movement test. Goal active.
**Round 41 — coloured-metal F0 guide slice landed:** RR u9 now writes sqrt(F0.rgb) (RGB F0 from
LabPBR dielectric/metal base colour; four albedo-free signals unchanged); new ABI export
dx12RtPathTraceSpecularGuideCopy copies u9 to Java t8; preview decodes rgb² and uses float3 F0 in
guided/full-primary/denoise/material-debug; scalar u6 fallback retained. ABI java208/exports199/
manifest210/implemented151/additions11. Java165 tests (PathTraceColouredF0Test5), rt222, ffx157,
native88, shaders green, fmt/ABI OK, 60 DXC variants. Runtime DLL
`04c1483ea9893436904596321b9b9724924440d720bb82821de4d4575bd8c912`: guided garden log F0 guide
RGBA16F nativeu9 copy previewt8 active, 27.4fps masks.928/.909; material-debug f0 with metallic
LabPBR pack logs f0Guide=u9-rgb and shows true per-material colour F0 (green/brown/grey/white)
 vs scalar grey; pack uninstalled/options restored. Live fleet-round41-live garden all-on with FG
guard new DLL 29.0fps masks.938/.923 capture, config aligned all-on, options resourcePacks[]/mip4.
Goal active.
**Round 42–44 — flat-colour box lab built; ghost overlay exposed:** fixed Dx12BenchEntrypoint.cmd
to execute server commands on integrated-server thread with latch/timeouts (direct render-thread
calls reported success but /fill never materialized). flatbox-lab.json now builds white concrete
floor/wall at safe arena2000,100,2000; fleet-flatbox-allon5 rows46.5/49.8/42.6/40.5/30.3fps
masks1.0 warnings[]; plain white wall shows large ghostly semi-transparent patterned overlay
(terrain-like silhouettes/concentric ripples) static yaw0. rt_nrc=0 same ghost (fleet-flatbox-nonc
46.4..34.2fps masks.931/.916); lod_enabled=0 same ghost (fleet-flatbox-nolod 46.2..40.2fps masks1.0)
→ not NRC/LOD. Leading hypothesis: runtime /fill blocks in raster but path-trace acceleration/
hit-attribute scene stale/missing them → path signals see through wall to old ocean/terrain;
lab contamination possibly distinct from user's in-place overlay. Next: flatbox rt_path_trace=0,
longer settle/RT refresh, pure-raster; user still to confirm FG guard in real world. Live restored
all-on FG guard fleet-round44-live DLL04c1483e 28.8fps masks.938/.920 capture, config aligned all-on.
Coloured tent tint likely indirect bounce/reflection (dielectric F0 scalar); tuning/A-B open.
Goal active.
**Round 45 — flatbox ghost is plain raster/lab artifact, not temporal:** rt_path_trace=0 same ghost
(fleet-flatbox-notrace 46.1/50.9/42.4/39.5/35.0fps masks.614/.538); amd_fg=0 same ghost
(fleet-flatbox-nofg 44.7/49.1/41.1/45.2/33.2fps masks1.0); ALL RT/RR/FG/NRC/LOD/reflections off
plain raster (fleet-flatbox-rasteronly 47.6/48.4/42.2/44.1/36.8fps masks1.0) → same large atlas-like
overlay on freshly /fill-placed white concrete. Not FG/NRC/path/RR/LOD/temporal; artifact in plain
raster rendering of runtime-built blocks at far arena (rebuilt chunk UV/atlas/mip or block-update
bug), distinct from user's camera-motion overlay. Next: pre-built lab world loaded from disk.
Live restored all-on FG guard fleet-round45-live DLL04c1483e garden 29.0fps masks.920/.905 capture,
config aligned all-on. Awaiting user guard/tint feedback. Goal active.
**Round 46 — flatbox ghost baseline:** flatbox-loaded.json (no commands) loaded saved room from
disk, all-on 46.3/49.0fps masks1.0 → same ghost overlay → not runtime rebuild. upscale_mode1
sharpness0 CAS/bilinear route fleet-flatbox-cas 44.9/48.9fps masks.923/.905 → same ghost, terrain/
tree-like patterns and concentric rings across white wall → not FSR4 NativeAA only. With earlier
raster-only/rt-off/FG-off results, ghost is a static plain-raster bug in drawing the arena room
(likely corrupted chunk vertex UV/atlas sampling), not the user's temporal overlay. Live restored
all-on FG guard fleet-round46-live garden DLL04c1483e 28.8fps masks.939/.919 capture, config aligned;
awaiting user guard/tint feedback. Goal active.
**Round 47 — flatbox quartz + HUD-off:** quartz_block wall/floor renders grid correctly but same
ghost panels persist (fleet-flatbox-quartz 47.9/50.0/46.2/42.7/38.4fps masks1.0); hud_native=0
ghost persists identically (fleet-flatbox-nohud 43.2/42.5/42.3/39.9/39.1fps masks.935/.921).
With prior NRC/LOD/path/FG/RT-all-off/raster-only/CAS/disk-load exclusions, ghost is baked into
plain Minecraft terrain raster improved_fog shader path: likely extra sampler/uniform/reflection-
light buffer misbound/stale in Dx12ShaderPackRenderer, overlaying ghost map on flat walls;
matches user's SSR/shadow/light look and tent colour tint. Next: audit terrain improved_fog
sampler/uniform bindings and generated HLSL in flatbox. Live restored fleet-round47-live all-on
FG guard garden DLL04c1483e 29.0fps masks.930/.914 capture, config aligned all-on. Goal active.
**Round 48 — CORRECTION + real fix:** prior flatbox ablation flags were overridden by scenario
profile (only lod_enabled applied); retract rounds45-47 raster/NRC/FG/HUD/path exclusions. Real
verified effectiveConfig A/B: amd_fg=0 ghost persists (not FG; guard also engaged trans=.386 blocks
during user movement), rt_nrc=0 ghost persists (not NRC), rt_path_trace=0 clean quartz wall,
rt_denoise=0 (RR off, path on) almost clean. Ghost = path guided preview additive diffuse/ambient/
specular modulation of RR-denoised signals, also lagging/reprojection under movement and coloured
tent tint. Fix: DX12_PT_GUIDED_MODULATION default off (passthrough carrier + emission; full-primary
unchanged); DX12_PT_GUIDED_SPECULAR default 0.0 opt-in. Java166 tests pass. Runtime fleet-flatbox-mod0
rt_path_trace1 rt_denoise1 rt_nrc1 clean wall 41.8/47.7fps masks1.0. Live fleet-round50-live all-on
incl rt_path_trace1 new jar DLL47cb41a3 garden 30.0fps masks raw/resolved1.0/1.0 capture, config
aligned all-on, client running. Separate latent hang fixed 5cada08 material section hash grows
dynamically (4100-section regression; rt223); user's stop was internet loss. Goal active.
**Round 65 — RR contract fixes built; scripted motion regression clean:** release DLL
`0885eb99e8ab1e3e733bb06a668b8eef5c3b15c8db7a5bcc6cf35a844e7ca601` + jar includes miss-distance
65504 sentinel, bounce-0 diffuse 1/(1-pSpec), raw-guided opt-in bypass (5846ebd). Relocated quartz
room at x2400 built; fleet-flatbox2400-default clean 42.9/41.1/38.1/39.5/26.1fps masks1.0/0.999.
Opt-in raw modulation clean 55.1/60.9fps masks1.0 with native bypass diag; opt-in + RR allow logs
4-signal dispatch ok and ghost returns 40.8/45.2fps → shader input fixes not ghost cure, default
off/raw bypass retained. Translation regression fleet-flatbox2400-strafe2-default effectiveConfig
amd_fg0 rt_path_trace1 rt_denoise1 rt_nrc1: strafe-stop clean wall 38.3fps masks1.0 cam x2400.93;
forward-stop 34.7fps masks1.0; strafe-moving clean 40.3fps masks1.0 cam x2401.10; warnings[].
Live restored fleet-round51-live new DLL+jar garden all-on incl rt_path_trace1 amd_fg1+guard RR NRC
29.9fps masks raw/resolved1.0/1.0 capture, config aligned; client running. Goal active.
**Round 82 — final factory smoke run:** RUN-20261221-155125-3932df on current source, DLL rebuilt
to de0fb5f03dc167802aeb394df59b435bea088ff24736a585a55865593500d9dd. Verdict fail, sole gate
smoke fps vs stale118.8 baseline. Attempt1 launches200.0/213.9/227.8 median213.9 spread13.0%,
masks raw.323/res.316 PASS, +80.1%; attempt2 210.2/217.8/212.1 median212.1 spread3.5%, masks
.307/.302 PASS, +78.6%. No-regression log checks pass; guards pass world reset36 files sha
eafb3de89ac8, save unchanged59 files, watcher58 samples max stall0s no freeze/device-loss/runaway,
DRED armed6 device creations0 removals; duration294.7s. Evidence docs/evidence/
factory-smoke-final-20261221.json and a1/a2 logs. Baseline/ABI pins still owner-gated not edited.
Live relaunched fleet-round52-live DLLde0fb5f0 + jar garden all-on incl rt_path_trace1 FG guard
RR/NRC 24.9fps masks raw/resolved1.0/1.0 capture ok, config aligned; client running. Goal active.
**Round 100 — owner-approved factory refresh PASSES:** policy pins updated to 210 total
exports/208 Java natives, 11 additions (f34e0ab). Added bench/baseline-smoke-fps.json robust
same-protocol baseline213.0fps (median six final-build launches) and Get-SmokeBaselineFpsFromJson;
smoke lib tests43 checks PASS. Factory unit RUN-20261221-162438-c3c95f PASS 45.97s (only context
budget warning). Factory smoke RUN-20261221-163037-2679b9 PASS 142.85s: launches219.1/164.3/182.6
median182.6 spread30.0% delta−14.3% vs213 within15% PASS; masks raw.315 +2.5%/resolved.307 +1.4%
PASS; guards world reset36 files/save unchanged59 files/watcher28 stall0s/DRED3 creations0
removals/0 device removed. Evidence docs/evidence/factory-smoke-pass-20261221.json + a1 log,
factory-unit-pass-20261221.json. Signed matrix baseline left untouched (different protocol and
maskHand intentionally skipped for RR). Main merge follows; live restored from main.
**Rounds 108–109 — fps optimization after user complaint:** new world subpass timing c97d3e0
(world_sky observed0.033/0.036ms anomalies0 dropped0; other six labels absent at forest pose).
User forest profile all-on2560x1440 before DLLf979: fps36.64 GPUframe25.12ms = path_trace7.484
(29.8%) + path_trace_rr7.271 (28.9%) + nrc_update8.124 (32.3%) + fsr.722 + raster.285 + minor.
Skip unused default path RR (7a0e6c4; still runs full-primary/RR_ALLOW; NRC raw handoff independent):
after DLL ea778169 fps41.84 (+14.2%) GPUframe18.56ms (−26.1%) = nrc8.48 (46%) + path_trace8.05
(43%) + fsr.736 + raster.301 etc; anomalies0 drops0. Evidence
docs/evidence/fleet-forest-perf-profile-before-after-20261221.json. ffx160/gpu275/native88/Java168
pass. Remaining NRC+path trace displayed → needs separate cost/quality slice. Branch timing-subpasses
merged to main/pushed; live relaunched optimized build.
Default-hybrid no-regression: after pinning LOD off in the bench shipped-profile, a focused
direct smoke measured 103.9 fps (p50 9.44 ms, p99 12.64 ms, windowFocused=true, masks within ~1.5%).
Automated factory smoke rows were marked `windowFocused=false` by the new telemetry and were
therefore invalid, not a code regression (X-032 foreground gate).

## 1. Current truth

| Item | Value | Evidence |
|---|---|---|
| Branch / head | `redstone-render` @ `b6f00dc` (main); W7 candidate `swarm/w7-final` @ `9fa4e1f` + records commit | `git log` |
| Frozen C++ oracle | tag `cpp-reference-2026-12-13` = `8e07de9`, the HDR-default commit | `git rev-parse` |
| Oracle role | tag-only: `native/` is deleted on the W7 merge candidate; `java-mod/` is reference for the adapter. No new C++ features | [PORTING-MANIFEST](../renderer/docs/PORTING-MANIFEST.md) |
| W7 cutover | **prepared, not merged**: final refreshed candidate on `swarm/w7-final` (2026-12-14) merges current main `b6f00dc` into the cutover, deletes `native/` and makes build/deploy Rust-only; build/tests/ABI/static/factory/packaging re-run, no client/GPU evidence | [W7-FINAL-CANDIDATE](W7-FINAL-CANDIDATE-2026-12-14.md) |
| Shipped profile | all AMD Redstone features on + HDR10 auto (below) | [AGENTS.md](../AGENTS.md) §4 |
| Last verified baseline | 9/9 rows, run tag `hdr-default`, 2026-12-13T04:44Z | [baseline-matrix.jsonl](../bench/baseline-matrix.jsonl) |
| Shipped-preset decision | all-on is the 2026-12-14 owner decision (D2/D3/D7) and is implemented in `Dx12Config.java`; the PRODUCT §4.2 artifact waiver is still unwritten | [OWNER-DECISIONS.md](OWNER-DECISIONS.md), [W7-ACCEPTANCE-PACKET](W7-ACCEPTANCE-PACKET-2026-12-14.md) |

**Shipped defaults** (owner decisions 2026-12-09 all-on, 2026-12-13 HDR10 auto; do not change without the
owner):

```
render_scale=67  hud_native=1  rt_shadows=1  rt_samples=4  rt_sun_angle=0.267
rt_denoise=1     rt_hand_denoise=1  amd_fg=1  rt_nrc=1  dx12_bench=0
hdr=1            hdr_paper_white_nits=203        # auto: HDR10 when Windows HDR is on, SDR otherwise
```

**Last verified baseline** (measured 2026-12-13, factory world seed 20261213, RX 9070 XT, 1280x720, HDR10 active):

| Metric | Value |
|---|---|
| rows / captures | 9/9 rows, 9 PNGs, health 10 and alive |
| fps | **mean 79.1**, range 75.2-85.5 |
| shadow masks | raw 0.35-1.00, resolved 0.35-0.98 |
| build | DLL `8036c52a...`, jar `6ee413c2...`, Java 25.0.5.1 |
| profile | all-on, `hdr=1`, render_scale 67 (effective config recorded in every row) |
| method | per-row median of 3 core matrices, re-recorded for HDR ([BENCHMARK-WORLD-2026-12-13.md](BENCHMARK-WORLD-2026-12-13.md)) |

Measured vs quoted: **79.1 fps mean is measured** (file above; each row carries one harness scene-setup
warning, `player unsafe` with health 10 and alive, and no row failed). **~74.3 all-on / ~119.5 all-off are
quoted** from the 2026-12-09 series
([ALL-REDSTONE-ON-2026-12-09.md](ALL-REDSTONE-ON-2026-12-09.md) §3): different world, pre-HDR,
pre-async-FG, measured at the 120 fps cap. The HDR report quotes 78.2 (70.9-85.1) for a same-build run;
the committed file is authoritative ([HDR10-2026-12-13.md](HDR10-2026-12-13.md) §10).

**Shipped-preset history (kept, not re-litigated).** AGENTS §4 ships all-on. The 2026-12-10 owner A/B
chose a playable clean profile: `render_scale=100`, `amd_fg=1`, `rt_denoise=0`, `rt_nrc=0`, because NRC
showed a translucent camera-parallaxed veil/glare and RR showed pop-in
([ARTIFACTS-2026-12-10.md](archive/ARTIFACTS-2026-12-10.md)). CASE-0002 (NRC veil) and CASE-0004 (RR+FG
cost) were later factory-accepted with measured evidence, and the owner then decided all-on for v1
(D2/D3/D7, 2026-12-14); that decision supersedes the earlier "open conflict". What remains is the written
PRODUCT §4.2 artifact waiver, not the preset choice. The benchmark baseline is all-on; the clean profile
is a user-facing configuration, not a baseline.

## 2. Rust rewrite progress

| Wave | Status | Scope |
|---|---|---|
| W0 | complete | C++ freeze, ABI v1 stubs (199 exports), porting manifest, hazard contracts, packed-vertex decode |
| W1 | complete | pure leaves: diagnostics sink, shader catalog, footprint math, contract types |
| W2 | complete | device, resources, swapchain, command/pipeline core; GPU probes + command smoke validation-clean |
| W3 / W4 / W5 | W4 in-game RT / W5 presentation | RT/FSR4/FG+HUD/RR and HDR10 FG live; NRC A–D live; **validation errors 0** (527/538/654), only 820 perf warnings; NRC tuning/parity next |
| W6 / W7 | W6 parity in progress; W7 final merge candidate | integration/parity/fix; cutover and C++ deletion on `swarm/w7-final` |

- **W7 shader blocker — code closed, execution open (2026-12-14).** The factory `shader`
  tier is no longer CPU-only in code: `factory/gpu-probes.json` classifies all 51 Rust
  `#[ignore]` probes (7 documented non-GPU exclusions) and `scripts/gpu-probes.ps1` runs
  them one cargo-test process at a time under the GPU lease, with per-probe validation and
  DRED evidence. `shader` runs the 20-probe subset; the `gpu` tier runs all 51. This was
  CPU-verified only (build, `--list` 51/51, classifier unit tests, 19/19 static); no GPU
  probe or client ran. See [GPU-SENSOR-2026-12-14.md](GPU-SENSOR-2026-12-14.md).
- **W7 final candidate refreshed onto main `b6f00dc` (2026-12-14).** `swarm/w7-final` merges
  current main (43 commits since `e25f2bf`) into the Rust-only cutover: ABI v2
  (`dx12DrawIndexedBatch`, 200 effective exports / 198 Java / 141 implemented / 59 intentional
  stubs), the opt-in PSO cache, the P33 bundle deletion, the 26.4 subpass/surface fixes, the FFX
  loader/FG quiesce, the RT surface-class/previous-depth opt-ins (default off), F1/F2
  renderer-owned shaders/licence and F7 DXC hardening. **8** conflicts resolved; build
  **3,051,520 B** sha `8fbce7b7…`; `cargo test --workspace` **650 passed / 0 failed / 61
  ignored**; ABI `--check` 198 Java / 199 frozen exports + 1 v2 addition / 200 manifest, 141
  implemented / 59 stubs, 0 unaccounted; `--verify-dll` **200/200**; factory static **19 checks
  fail=0** (1 pre-existing context warn), 31 unit tests OK, unit run `RUN-20261214-171509-7fb96c`
  verdict **pass** (22 checks); packaging `-NoLaunch` staged/committed/verified **11 files**
  (jar 2,562,570 B sha `7dc49f9a…`). No client or GPU run. Remaining blockers:
  [W7-FINAL-CANDIDATE](W7-FINAL-CANDIDATE-2026-12-14.md) §6.
- **W7 cutover merged (2026-12-14, `142b1a7`).** `native/` is absent and tracked `native/*` is
  **0**; the C++ oracle is available only at tag `cpp-reference-2026-12-13` (pre-merge safety tag
  `pre-w7-cutover-2026-12-14`). The public identity is **Redstone Renderer** (`509a88f`), retaining
  the `redstonerender` id/package. ABI check is `cpp_sigs=0` with **200 effective exports / 198 Java
  / 141 implemented / 59 stubs**; `verify-dll` 200/200. Full `cargo test --workspace` and Java build
  pass. 1440p all-on measured **118.49 fps** at 2560×1440 (`configureSurface` log), above the owner's
  ≥60 fps gate. GPU tier `RUN-20261214-172208-7a11c4` passes **51/51**. Owner accepted the documented
  dynamic cloud/foliage residual and private unsigned AMD-DLL distribution; technical residuals remain
  in `docs/W7-FINAL-CANDIDATE-2026-12-14.md` §6.
- **Post-cutover residual wave (2026-12-14).**
  - **G8 fixed:** `dx12RtMaskStats`/`rt_band_stats` no longer reject readback while a deferred async
    encoder is flagged open; the median 3-run canonical Rust baseline (9 rows, `t-*`) now carries
    non-empty `maskRaw/maskHand/maskResolved` on every RT row (commit `dd51458`).
  - **Smoke PASS:** `RUN-20261214-175953-014298` passes 10/10 steps after the mask readback, FG-callback
    HUD evidence acceptance, and canonical baseline fixes.
  - **Showroom hybrid mechanically COMPLETE:** `bench/showroom/runs/showroom-1440p-hybrid2/report.md`
    (27 rows, 5 launches at 2560×1440; all-on ~107–116 fps; 0 mechanical gaps; awaiting owner visual
    review). The ultimate path-traced suite is intentionally UNAVAILABLE until `rt_path_trace` is
    wired through config/native/renderer.
  - **Path-trace prototype:** `rt_path_trace.hlsl` + `PathTracePipeline` + analytic CPU model; GPU probe
    passes exact counts (hits=2324/sky=1772/directDiffuse=48), zero validation messages, DXIL
    20096 B. It is offscreen-only; `rt_path_trace=1` is reserved, not a working client key.
  - **DX12 Ultimate:** host exposes enhanced barriers, work graphs 1.0 and ExecuteIndirect 1.1 on the
    inbox runtime. Opt-in Agility via Independent Devices is wired (`DX12_AGILITY_SDK=1`); 1.615.1,
    1.619.6 and 1.621.0 device probes pass without Developer Mode. Agility 1.621.0 reports **SM 6.9**,
    DXR 1.1 (not 1.2), and a full Minecraft client smoke completed with
    `runtime=agility(621)` and `sm=6.9` (`bench/matrix-agility621.jsonl`). Default remains OS runtime.
  - **RT-composite opt-in:** `DX12_RT_COMPOSITE=1` (default off) re-applied; default-off parity gate
    remains the pass/fail gate, opt-in judged by same-build A/B. **RT-depth** remains opt-in off; the
    class-on paired-C++ outlier was re-analysed (class-on Rust vs default-off Rust = 55.94 dB) but a
    clean paired gate is still required.
  - **Trust:** a loader-lock-safe pure-file pin was attempted (`95bb3b9`), but `DX12_FFX_TRUST=enforce`
    still hung the client before first trust evidence; reverted from main, branch kept frozen.
  - **Path-trace Stage-A/B (2026-12-14, `2aee476`/`4a56c00`):** `rt_path_trace=1` now dispatches the
    DXR path tracer in Minecraft (201 effective ABI exports: 142 implemented / 59 stubs) with four
    RGBA16F signals and a hybrid-guided preview. Stage-B at 2560×1440: stage-on **105.7 fps**, luma
    **0.540** vs hybrid pt-off 0.489, textures/glowstone/water visible; Stage-A's near-black
    silhouette failure is fixed. **Still Stage-A/B partial:** signals are not yet consumed through
    AMD RR, no per-hit LabPBR materials, no entities/particles in TLAS, no water transmission or
    temporal accumulation. Full ultimate showroom remains pending Stage-C.
  - **Stage-C materials slice (2026-12-14, `eb941ae`):** path-trace primary+secondary hits now use
    per-hit block albedo from the LabPBR material table (table uploaded `entries=738`), with neutral
    proxy fallback. In-client stage capture: stage-on **104.7 fps**, luma 0.540 vs hybrid pt-off
    0.486, material/GPU probe clean, contact sheet bright. Still **incomplete Stage-C**: RR does not yet
    consume the four new signals, roughness/normal/emissive are not per-hit, entities are not in the
    TLAS, water is a Fresnel/diffuse carrier, and there is no temporal accumulation for the new signals.
  - **Stage-C history slice (2026-12-14, `5cbb3aa`):** display-space preview history (camera-continuous,
    ±0.06 clamp, 0.65 history mix) is active in-client at 1715×964; no copy failure or validation
    errors; stage-on 102.39 fps, on-b 104.99 fps. It is not linear-HDR signal accumulation and does
    not replace AMD RR; four-signal RR consumption remains the top Stage-C item.
  - **Stage-C four-signal AMD RR verified in-client (2026-12-14, `835e5a5`):** dedicated RR 1.2.1
    context dispatches direct/indirect diffuse + direct/indirect specular together; native writes
    denoised RGBA16F signals back to the preview targets. Diag: `[rt-denoise] path-trace 4-signal
    dispatch ok ... in/out=RGBA16F`, 0.06–0.12 ms per dispatch, dispatches incrementing. Stage-on
    **95.18 fps**, on-b 102.46, luma .529 vs hybrid pt-off .491; no validation errors, bright contact.
    Still Stage-C partial: block-average albedo only, no per-hit normal/roughness/emissive, entities
    outside TLAS, no water/glass transport, display-space history only, full 27-row run pending.
  - **Stage-C4 material flags (2026-12-14, `52e590d`):** LabPBR sidecar presence bits now drive bounded
    roughness/F0 stratification (specular roughness≤0.38/F0≥0.055; glass ≤0.14/F0≥0.07). In-client:
    `path-trace lookup uploaded rows=738 flagRows=738 glassRows=35`; four-signal RR still dispatches;
    stage-on 92.71 fps, on-b 87.79; no validation errors. **Not real per-hit texture maps** — albedo
    remains block-average, normals are not perturbed, no metal/emissive values exist yet.
  - **Stage-C5 per-block PBR values (2026-12-14, `09eb03c`):** Java decodes the first frame of LabPBR
    `_s` sidecars (R smoothness→roughness, G metalness, B emissive) and packs averages into the existing
    material flags. In-client log: `table: java=738 native=738 pbrSmooth=738 pbrMetal=0 pbrEmissive=0 |
    textures=1322 labpbr_n=0 labpbr_s=0 decoded_fail=0`. **Caveat:** the installed pack/world has no
    `_s` sidecars, so the metal/emissive path did not materially execute and no visual change is
    expected; it still needs a deterministic sidecar fixture. Stage-on 90.36 fps/on-b 90.57, luma .530
    vs pt-off .486, RR/history active. Still no per-pixel/UV maps, normal perturbation, entities in TLAS,
    water transport or linear-HDR accumulation.
  - **LabPBR `_s` fixture (2026-12-14, `0efae07`):** the decode/pack logic is extracted into
    `LabPbrSidecar` and covered by 7 JUnit tests with a known 2×2 PNG fixture (R=204 → roughness 0.20,
    G=255/255/255/0 → metalness 0.75, B=128 → emissive 0.50196), plus bounds/NaN/alpha/strip/default
    tests. Main-tree strict offline Gradle build and fixture tests pass. **Still no sidecar data in the
    installed showroom pack** (`labpbr_s=0`), so this proves the contract only, not a visual PBR change.
  - **Stage-C6 primary water/glass transport (2026-12-14, `933d4b0`):** primary translucent hits now
    trace a dielectric reflection plus Snell-refracted ray with bounded Beer–Lambert absorption
    (water IOR 1.33/glass 1.50); stage glass shows visible refraction patterns. In-client stage-on
    63.37 fps (A/A on-b 89.22), luma .542 vs pt-off .488; RR/history active. GPU probe updated for
    translucent coverage: hits=2324, opaqueDiffuse=48, translucent=1824, specular=1660, indirect=82,
    validation clean; DXIL 36952 B. **Partial:** single primary interface only, no exit interface,
    caustics or secondary translucent hits; not yet full transport.
  - **Stage-C7 exit-interface transport (2026-12-14, `378b849`):** two-interface slab path with
    refracted exit and bounded single-bounce TIR fallback; GPU probe clean (DXIL 37728 B, hits 2324,
    opaqueDiffuse 48, translucent 1824). First client run missed the 60 fps gate (stage-on 58.06,
    on-b 92.98, pt-off 55.49); same-build retry passed with stage-on **86.28 fps**, on-b 87.57,
    pt-off 116.38 and mechanical COMPLETE. Glass exit-refraction patterns are visible; still no
    caustics/multi-bounce inside transport. Record: `bench/showroom/runs/ultimate-stage-c7-exit-retry/`.
  - **Stage-C8 two-bounce TIR — REVERTED / blocked (2026-12-14, `28d7e5c` reverted by `fc85b45`):**
    The slice built and its offscreen GPU probe passed (DXIL 37888 B), but the client capture lost the
    device before any path-trace RTPSO/dispatch line: `hr=0x887A0005`,
    `GetDeviceRemovedReason=0x887A0006`, `dred-pagefault=0x274C40000`, freed upload/default buffers
    and an FSR AsyncCompute cmdlist at `ops=282 done=0`. Rebuilding the reverted C7 tree reproduced
    device loss at 13.7s (`dred-pagefault=0x276481000`, freed `dx12-buf#1044` default 176268 B), again
    before path-trace dispatch. Thus C8 is not proven to be the cause and stays out of main; new
    client captures are blocked pending hybrid/FSR-async root-cause. Last clean C7 retry evidence
    (86.28/87.57 fps) remains valid for that earlier build/run, not for this later state.
  - **Hybrid smoke numeric regression (2026-12-14, `RUN-20261214-191642-6b8f86`):** smoke `check`
    fails only on fps: smoke **97.7 fps, −17.8%** vs the 118.8 baseline; mask series match within
    10%, HUD/FSR/RT/TLAS mechanism lines pass, no device loss in this run. Baseline is hash-invalidated
    by the newer build (`c21f423e…`), so the run is a numeric slowdown only; may be thermal/clock
    state after sustained runs. Do not re-baseline until capture stability is restored.
  - **Device-loss fix verified (2026-12-14, `6bc6954`):** `AccelScene::flush_retire` had accepted
    `completed == latest_fence - 1`; mask-stats readbacks interleave their own submissions/fences, so
    this could retire BLAS/TLAS buffers while the next frame's NRC DISPATCH was still in flight (DRED
    page faults into freed `usage=0x800` AS buffers). The gate now requires the latest handed-out
    fence; encoder retire queue is flushed after submit. Post-fix client evidence: hybrid allon
    courtyard **108.1/108.72 fps**, mechanical COMPLETE, no device loss; ultimate stage (C7 transport)
    **87.5/86.94 fps**, four-signal RR dispatch active, mechanical COMPLETE; smoke
    `RUN-20261214-193744-9771e5` **PASS 10/10**. The fence mechanism is strongly supported, though
    not proven by a last-use trace; C8 two-bounce TIR remains reverted/unverified.
  - **Path-trace RR-output lifetime fix (2026-12-14, `624b82e`):** on an RR-output size change the
    four replacement RGBA16F textures are created first, then `device.wait_idle` runs before old
    outputs are dropped; creation/wait failure keeps old outputs and falls back to raw signals.
    Unit test `path_trace_rr_outputs_reuse_only_on_a_matching_size` passes (1/1); native build and
    deploy pass. Same-class retire audit recorded in `docs/DEVLOSS-HYBRID-2026-12-14.md`; residual
    non-UAF upload/heap races (G-buffer material upload, NRC single descriptor heap) are noted as
    untested hazards, not fixed here.
  - **Stage-C9 entity/particle proxies (2026-12-14, `2b77c4d`):** opt-in Java capture uploads up to 32
    analytic AABB proxies (24 nearby entities incl. dropped items + particles) via
    `dx12RtPathTraceSetEntityBoxes`; shader intersects primary rays only (t6 binding, 11 descriptors).
    ABI v2 check passes: **200 Java natives / 199 exports / 143 implemented / 59 stubs / 0
    unaccounted** (manifest 202). GPU probe clean DXIL 39584 B; client stage-on 87.44 fps/on-b 89.28,
    mechanical COMPLETE, RR active. **Stage logged `entities=0 particles=0 boxes=0` throughout**, so
    the proxy path is not visually exercised there. Proxies are not TLAS meshes, primary-only, no
    held items; true TLAS entities, linear-HDR accumulation/NRC/tone-map and full matrix remain open.
  - **Stage-C9 proxy test (2026-12-14, `902ac2e`):** deterministic offscreen test uploads one emission
    box through `upload_entity_boxes` and pins **370** primary proxy pixels against the CPU AABB
    model. Main GPU probe passes: `entityProxyPixels=370 (expected 370)`, baseline hits=2324 /
    opaqueDD=48 / translucent=1824 unchanged, validation clean, DRED no fault; CPU test 2 passed/1
    ignored. Showroom stage still has zero live entities, so visual alignment remains unverified.
  - **Stage-C10 linear-light guided composite / ACES-fit (2026-12-14, `a2f0ba4`):** hybrid carrier
    sRGB-decoded to linear, diffuse/GI/ambient/specular modulation in linear light, single exposure
    (0.65), Narkowicz ACES fit then exact sRGB encode; JUnit tone-map tests pass. In-client stage-on
    **86.91 fps**, on-b 86.75, luma **0.524** vs hybrid **0.488**, RR/history active, embedded HLSL
    compiled, mechanical COMPLETE. **Partial:** this is not linear-HDR per-signal temporal
    accumulation; history remains post-tonemap display-space; no NRC retraining, no populated-entity
    visual capture, full 27-row capture in progress.
  - **Full C10 ultimate capture (2026-12-14, `ultimate-full-c10`):** all 4 launches (allon, fg-off,
    hdr-off, all-off) exited 0; **27 rows, mechanical COMPLETE, 0 gaps**; all-on median **85.59 fps
    ≥60 MET**; required `path_trace` and `path_trace_rr` diag observed; 2560×1440, HDR10 surface,
    C10 build `e33c04e`. Verdict **awaiting_user_review**, not Remix parity; populated entities and
    NRC retraining remain outside this capture. Artifact:
    `bench/showroom/runs/ultimate-full-c10/report.md` and `contact.png`.
  - **Stage-C11 linear-HDR preview history (2026-12-14, `d44c9ce`):** two-pass RGBA16F linear target →
    camera-continuous relative-clamp history → separate ACES/sRGB tone-map pass. In-client:
    `Stage-C linear-HDR preview history active: 1715x964`, RR four-signal active, no pipeline/copy/
    shader errors; stage-on **90.71 fps**, on-b 86.38, luma **0.518** vs hybrid .488, mechanical
    COMPLETE. **Partial:** accumulates the post-RR guided composite, not four separately reprojected
    linear-HDR signal buffers; carrier remains 8-bit sRGB decoded to linear; no NRC retraining.
  - **C11 history contract tests (2026-12-14, `20145f8`):** Java `accumulateHistoryLinear` mirrors the
    relative HDR clamp/mix formula; `PathTraceToneMapTest` now has 4 deterministic tests (local and
    main-tree Gradle pass). Test-only slice: no new renderer behavior; NRC retraining and separate
    four-signal HDR histories remain open.
  - **Full C11 ultimate capture (2026-12-14, `ultimate-full-c11`):** all 4 launches exited 0;
    **27 rows, mechanical COMPLETE, 0 gaps**; all-on median **87.60 fps ≥60 MET**; required path-trace
    and four-signal RR diag observed; 2560×1440 with HDR10 rows; maturity
    `stage-c11-linear-hdr-history-tested`, commit `a6521af`. Verdict **awaiting_user_review**; not
    Remix parity. Artifact: `bench/showroom/runs/ultimate-full-c11/report.md` and `contact.png`.
  - **NRC / per-signal HDR readiness trace (2026-12-14, `4827d14`, docs only):** NRC currently trains on
    its own emitted grid samples through the fixed FFX `NrcFrameInputs`/`NrcBuffers` contract; path
    indirect is not an NRC training target and NRC prediction is not consumed by the path pass.
    Wiring it requires provider sample-emission bridge + frame ordering/fences + validation, not done.
    Four RR outputs are already the denoised per-signal temporally filtered results; C11 accumulates
    the post-RR guided composite, not four separate histories. Populated entity visual pose still
    missing; offscreen proxy test passes (370 pixels). No functional NRC/HDR change in this commit.
  - **Stage-C8 two-bounce TIR revalidated (2026-12-14, `ba2ecc6`):** after the fence fix, two-bounce
    internal TIR is back on main and captured cleanly. GPU probe: DXIL 39752 B, hits=2324, opaqueDD=48,
    translucent=1824, entityProxyPixels=370, validation clean. Client stage-on **85.81 fps**, on-b
    87.18, RR four-signal active, mechanical COMPLETE, no device loss. Earlier revert is superseded;
    still single-primary transport with bounded two-bounce TIR, no caustics.
  - **Populated `stage-props` pose (2026-12-14, `940eada`):** separate opt-in manifest adds two armor
    stands, dropped diamond/gold ingots and particle commands. All-on-only capture census:
    **entities=4–8 particles=0 boxes=4–8**; particle enumeration unavailable on 26.4
    (`NoSuchFieldException: particles`). Proxy-on luma .5063 vs proxy-off .5094; same-run A/A MAE
    .0054–.0068 vs proxy-on/proxy-off .0121 (8.2% pixels >0.05 vs 1.8–2.8% A/A). Control with
    `DX12_PT_PROXIES=0` logs disabled and stage-on **86.8 / 83.2 fps**. Full stage-props manifest ran
    4 launches/9 rows, mechanical COMPLETE. Proxies are primary AABB only, not TLAS; particles and
    first-person held items remain uncovered. Artifact:
    `bench/showroom/runs/showroom-1440p-stage-props/contact-stage-props.png`.
  - **Owner-review brief (2026-12-14):** `docs/SHOWROOM-OWNER-REVIEW-2026-12-14.md` consolidates the
    reviewable evidence (C11 27-row, hybrid fallback, stage-props), what is actually running, what is
    not, and the honest RTX Remix comparison ceiling. No superiority claim; owner visual review and
    priority decisions remain pending.
  - **Agility unlock proven in-client:** `DX12_AGILITY_SDK=1` with 1.621.0 produced
    `runtime=agility(621)`, `sm=6.9`, `dxr=1.1`, `workGraphs=1.0`, `enhancedBarriers=yes(runtime)`,
    and a completed Minecraft benchmark (`bench/matrix-agility621.jsonl`). 1.619.6/1.621.0 probes
    pass; DXR remains tier 1.1, not 1.2.
  - **Release:** F3/F4/F5/F6 gates added (no RustSec scan; manual/CI plan), rollback kit archived
    outside git, offline install QA **78/78**, release-dist **18 files / 17 sums** with pinned AMD
    signer validation, clean-checkout CPU verification passed; these remain private-build evidence,
    not a public signed release.
- **Post-cutover factory smoke triage (2026-12-14).** The first post-W7 factory smoke
  (`RUN-20261214-172537-4c4b37`, git `bdf53d7`) failed on three independent items.
  (1) **G8 mask readbacks were empty** because `dx12RtMaskStats` (and `rt_band_stats`) rejected
  any readback while a bridge encoder was flagged open; the P61 deferred async submit leaves
  it flagged open on the client tick. The rejection was removed (the readback owns its
  allocator/list and fence wait; the oracle readbacks regardless) — see
  `renderer/docs/JNI-BRIDGE.md` row 41 and the extended GPU probes.
  (2) The **`dll-diag: HUD composite` gate** only matched the blit-route line; the shipped
  all-on profile uses the FG present callback (run evidence: 9 × `hudRoute=callback …
  hudCbDraws=1990 … hudFailures=0`, arm self-test mismatch 0.00%), so `check.ps1` now also
  accepts that callback success evidence.
  (3) **`bench/baseline-matrix.jsonl` at `bdf53d7` was recorded from `sun-sweep.json`**
  (10 rows `sun-*`), not the canonical `sun-times.json` baseline whose `t-09000` row
  `check.ps1 -Fast` compares `smoke` with, and it contains no mask series;
  `baseline-median.ps1` now refuses mask-less baselines. Build, 650 Rust tests, fmt, clippy
  and `check.ps1 -SelfTest` (44 checks) pass CPU-only; **the Rust baseline recording and a
  fresh smoke/client run remain for the client lane**. Details:
  [FACTORY-SMOKE-G8-2026-12-14.md](FACTORY-SMOKE-G8-2026-12-14.md).
- **Release residuals reduced (2026-12-14, `swarm/res-release` @ `9576cda`).** F4 applied
  (`MIT OR Apache-2.0`, pin/bundle/`NOTICE`; Unicode-3.0 + Unlicense texts present); F3 added
  `renderer/deny.toml` + offline `static.release_hygiene` gate (**no RustSec scan ran**); F5 added
  `java-mod/gradle/verification-metadata.xml` (195 components; strict offline build passes after one
  online bootstrap); F6 added a release-time pinned-signer Authenticode gate (5/5 pass). Rollback kit
  archived outside git under `release-artifacts/rollback-kit/cpp-reference-2026-12-13/` (C++ DLL,
  jars, 25 oracle PNGs + JSONL, C++ baseline JSONL, source tar; C++ PDB and 9 old baseline PNGs
  unavailable). Offline install QA **78/78 pass**, release dist **18 files / 17 sums / 102,993,546 B**
  pass, clean checkout at `9576cda` passes build/tests/unit/static/ABI/notices/Gradle. Owner/legal,
  code signing, real cargo-deny+RustSec scan or waiver, PDB/rollback runtime swap and in-client QA
  remain open; evidence and caveats in [RELEASE-RESIDUALS-2026-12-14.md](RELEASE-RESIDUALS-2026-12-14.md).
- **Previous refresh (history, superseded).** `swarm/w7-refresh` merged `d6bc3f6` and then
  `e25f2bf` (`cf1c0e7`): the RR-cloud fix, the 51-probe GPU tier, the transactional install +
  install QA, the FFX SEH waiver and the owner packet; CPU evidence was build 3,134,464 B,
  617 tests, ABI 197/199 (199/199 DLL), 19 static checks, unit run `RUN-20261214-144914-ae54f8`.

Rewrite commits: `308c632` licence/provenance/NOTICE/metadata; `9d35d1c` one canonical bench + dated
reports archived + docs aligned; `1a470f8` W0 ABI v1 stubs, porting manifests, hazard contracts, 26.4
packed-vertex decode; `c703c89` W1 diagnostics sink, shader catalog, footprint math; `6dfb9c4` Java
AMD-only settings surface; `6a182ad` jar notices; `dc2c242` AGENTS context diet; `2187817` canonical
STATUS; `5d63c25` W2 device; `d6b774d` Redstone Renderer rebrand; `4819bf4` W2 resources; `3c3ca8d` W2
swapchain/surface; `7064dfa` internal identity rename; `c30d9bf` W2 command/pipeline; `47a3b93` W3 JNI
device/resource bridge; `93f34df` W3 command bridge; `59b6644` W3 surface bridge; `a52e930` W3 graphics
pipeline; `df8de65` W3 render pass/draw; `4bcbf3f` rasterizer cull fix; `16993b2` query pool;
`be2f64a` first Rust-rendered frame; `8707d67` fullscreen scaled blit; `8d4f983` HUD overlay composite;
`536035a` bench `-DllPath` + first Rust baseline; `446d990` W4 real DXR smoke; `bfa80c2` W4 RT scene/accel
+ W2 AS support + mask probe; `fbe7afe` shader catalog + authored sun mask + 512-byte uniforms;
`c071858` radiance + reflection RTPSOs; `972fcfc` glass + G-buffer/denoise contracts; `b4caf1d` G-buffer
+ hand-denoiser dispatch; `050830c` LabPBR/glass/lights; `216c035` RGBA16F ordinal fix + in-game RT
evidence; `a976917` FidelityFX loader + FSR4 context/synthetic dispatch; `88d87e8` SEH shim build fix;
`8100132` frame capture + FSR4 blit/present handoff; `8e409c3` capture across closed/rotated lists;
`d047de2` real in-world MVs; `5bb1867` Frame Generation provider/FI swapchain/context; `d56eb18` live
FI swapchain adoption + per-frame PrepareV2; `eef21e5` present-callback HUD after interpolation.
`95ebf7d` RR provider/context + NRC source resync; `30da47a` NRC context/stride/inference.

Evidence (Minecraft launches are noted explicitly; GPU probes ran under a factory lease, otherwise CPU suites):

- ABI: **198 Java natives / 200 effective `Java_*` exports** (199 frozen + the v2
  `dx12DrawIndexedBatch`), 2 orphan exports, **141 implemented / 59 intentional stubs / 0
  unaccounted**; the Rust DLL matches **200/200** (`missing=0 extra=0 additions=1`); the descriptor
  chain is 198/198 from the Java snapshot and the frozen export snapshot; the C++/Java descriptor
  comparison is skipped on this tree (`cpp_sigs=0`) and restores from a tag checkout;
  `gen_abi.py --check` is the gate ([ABI.md](../renderer/docs/ABI.md)).
- GPU: leased probe on the RX 9070 XT created the device at **FL 12_2 / DXR 1.1 / mesh 1 / VRS 2 /
  sampler feedback 1.0**; the resource probe passed with **0 validation errors/warnings**, and the
  swapchain probe passed `ResizeBuffers ok (retry=0)` with a clean validation session. Two real W2 bugs
  were caught and fixed: stale back-buffer COM refs blocking resize, and a no-op idle drain releasing a
  resource while Present was in flight (validation ERROR 921).
- Command smoke (leased): 2 lists / 2 submits / 8 barriers / 3 copies / 1 optimized clear, readback
  `uploaded=0x7F cleared=0x00`, fence waited; **validation clean (0 error / 0 warning)**. It caught and
  fixed the WARNING 820 clear-hint mismatch.
- JNI bridge (leased, temp JVM): `dx12CreateDevice` on the RX 9070 XT, caps/timestamp, a real
  texture/buffer/sampler/view with generation-checked handles, map write/read and destroy; **21/21 checks,
  0 failures**, export diff still 199/199.
- First in-client Rust load (2026-12-13, factory instance, client lease): `latest.log` shows the Rust DLL
  loaded, device probe + `Command layer self-test OK`, and the game surface configured/acquired/blitted/
  presented frames (`640x480`, flip-discard+tearing, validation layer on). GUI pipelines still fail
  non-fatally because the pipeline/draw exports are stubs; no rendered Rust frame yet.
- First Rust-rendered frame (2026-12-13, factory client, client lease): after the negative-fence-timeout
  fix the client rendered continuously for **70 s / 3,820 queue submissions**, with pipeline/draw/
  `pushDescriptors` evidence at 1280x720 and a same-size blit+present; no crash. Screenshot:
  [first-rust-frame-2026-12-13.png](evidence/first-rust-frame-2026-12-13.png). This is the title-screen
  world panorama; GUI/HUD placement and the upscaler are not yet parity.
- W3 present/HUD parity (2026-12-13, factory client at the shipped `render_scale=67`): the world is
  rendered at **857x482**, bilinearly scaled to **1280x720**, and the native HUD overlay is composited with
  premultiplied alpha in the same submit. The in-world run lasted **>3 minutes** with the hotbar, crosshair
  and player hand visible, no crash. Screenshot:
  [first-rust-frame-scale67-2026-12-13.png](evidence/first-rust-frame-scale67-2026-12-13.png). Present-path
  harnesses: **83/83 blit** and **139/139 HUD** in SDR and HDR10, validation clean; FSR/CAS/HDR transfer and
  RT/FFX are still W5.
- First Rust benchmark (2026-12-13, factory lane, PID-scoped, shipped `render_scale=67`): one
  `gfx-single-view` row at the fixed pose rendered **863 frames in 7.51 s = 116.9 fps** on the RX 9070 XT,
  DLL sha `82018972…`, capture `857x482`. RT masks are empty and TLAS never settled because W4 is not
  wired, so this is a **present-path baseline only**, not comparable to the C++ all-on baseline.
  Evidence: [rust-baseline-view-09000-2026-12-13.png](evidence/rust-baseline-view-09000-2026-12-13.png).
- W4 DXR smoke (2026-12-13, leased RX 9070 XT, debug layer + DRED): real one-quad **BLAS/TLAS**, minimal
  **RTPSO**, 64-byte-start SBT and 64x64 `DispatchRays` returned **hit=2048 / miss=2048 / untraced=0**,
  with a readback classification and a queue-fence wait; DXC 1.9 (Windows Kits) and the workspace
  `DX12_DXC_DIR` override both compiled (`dxil=5452/5456 B`), **validation 0/0**, DRED breadcrumbs 0.
  `dx12RunDxrSmokeTest` is no longer a stub. Scene upload/RTPSO variants/mask/denoise are W4.1-W4.8.
- W4.1 real scene (2026-12-13, leased GPU): `dx12RtUpdateSection`/`Clear`/`BuildScene` decode a synthetic
  packed 26.4 section into **BLAS/TLAS** (`sections=1 built=1 tris=2 tlas=yes`; multi-section
  `sections=31 built=32` over the 24/frame cap), rotate 4 TLAS slots, keep water in a separate TLAS, and
  dispatch the mask probe over the built TLAS: **lit=2048 / shadowed=2048 / unexpected=0**, validation
  clean, DRED clean. The W2 AS-state resource/SRV/tracker gaps are closed. Authored mask/radiance still
  need the shader catalog and 336-byte uniform contract.
- W4.2/W4.3 authored mask (2026-12-13, leased GPU): build-time DXC artifact catalog (`lib_6_3`, define-set
  keys, source SHA-256) plus the shared 512-byte `FrameUniforms` (336-byte mask prefix, every Java offset)
  and the real 4-parameter root signature. Authored sun-cone dispatch on a synthetic six-face TLAS:
  **mean=0.920, 7.9% shadowed, 92.0% lit, penumbra 0.1%/5.0% (hard/wide), missProbe=100%**, validation
  0/0, DRED clean; RTPSO recompiles on spp/angle changes and retires the old state object.
- W4.4/W4.5 radiance + reflections (2026-12-13, leased GPU): 5-parameter radiance root signature with
  `RT_LIGHT_MAX=8`/`RT_SKY_DEPTH_EPS=3e-4` and the 6-parameter reflection signature; synthetic water TLAS.
  Radiance **max luma 1.011 / 8.1% shadowed / reference ≥ radiance per pixel**, reflections **60% coverage,
  scene-colour hue present**, no-water TLAS rejection; validation/DRED clean. Light tables are zeroed until
  W4.10; glass/G-buffer/denoise remain.
- W4.6 glass (2026-12-13): world-space glass triangle set + the oracle CPU coverage raster (no depth test,
  union counted once, `-1` bad input) and `dx12RtGlassMask`; 5 CPU tests. The in-game set stays empty until
  the material-grid classifier lands (W4.10). W4.7/W4.8 HLSL artifacts (G-buffer, spatial/temporal hand
  denoise), named-slot contracts and compute plumbing are committed; **no GPU dispatch evidence yet**.
- W4.7/W4.8 G-buffer + hand denoise (2026-12-13, leased GPU): 3-slot guide rings with 10 named SRVs/6 UAVs;
  **linearDepth exactly 0 on all 512 sky texels (12.5%)**, normals face the sun 85.9%, albedo band 0.341,
  motion present; hand denoise **penumbra std 0.202 -> 0.079 (2.6x)** with shadow/lit 0/1 and a bit-exact
  reset. Validation/DRED clean. The later W4.10 pass makes the LabPBR slots real; motion stays
  camera-derived because ABI v1 has no MV handle.
- W4.10 + in-game RT (2026-12-13, factory client with the Rust DLL at `render_scale=67`): real LabPBR
  table/grids, 8 glass triangles, 4-light grid; `rt-shadow BLAS/TLAS built sections=775 built=1386
  tris=1482806 tlas=yes`, **2,954 mask dispatches and 2,954 hand-denoise passes** over ~40 s, image mean
  **0.3509 -> 0.2800**. Screenshot:
  [in-game-rt-shadows-2026-12-13.png](evidence/in-game-rt-shadows-2026-12-13.png). This also caught a real
  format bug: the mask target is Java `RGBA16_FLOAT` ordinal **43**, not 42; the fix plus a pinning test is
  committed. The bench's mask columns stay empty because `dx12ReadbackTexturePixels` is still a stub.
- W5 FSR4 provider (2026-12-13, leased RX 9070 XT): data-driven loader for all five signed AMD DLLs with
  the oracle search order and an MSVC SEH dispatch shim; provider versions **4.1.2 / 3.1.6 / 2.3.4**
  reported, context created (`maxRender=1920x1080`, flags 0x128, 76 ms), and a real synthetic
  **857x482 -> 1280x720** dispatch returned the exact input colour on a 100% coverage readback, validation
  0/0 and no device removal. `dx12Fsr4IsAvailable/IsActive/GetFsr4Status/SetConfig/SetUpscaleParams` are
  wired; `dx12Fsr4Present` still returns false pending frame capture/output-ring integration, so the
  in-game present path remains bilinear.
- W5 FSR4 in-game (2026-12-13, factory client with the repackaged jar): the blit path dispatched FSR4 for
  **3,000 frames** (`[dx12-fsr] blit-path dispatch ok #3000`, 0.08 ms) and the HUD composited with
  `world=fsr4`; Java reported `present-path skipped (blit-path FSR already dispatched)` at every sample, so
  there is no double upscale. Screenshot:
  [in-game-fsr4-2026-12-13.png](evidence/in-game-fsr4-2026-12-13.png). The title-screen sample reported
  `mv=SYNTHETIC` (no world camera); the in-world W5.2 run below fixes that with real MVs.
- W5.2 real MVs (2026-12-13, factory bench in `FrozenAB2`, Rust DLL `379b9dd5…`): the capture path handled
  a closed/rotated list and stored by frame id:
  **`[dx12-capture] first frame ok: depth=REAL mv=REAL`**, followed by
  **`[dx12-fsr] blit-path dispatch ok #3000: inputs=depth=REAL mv=REAL slot=2 capture_slot=2 reset=0`**.
  One `rt-view-09000` row: **118.7 fps**, image mean 0.2779, 24.9 s wall; mask columns still empty because
  the texture-readback export is a stub. Evidence:
  [in-game-fsr4-world-2026-12-13.png](evidence/in-game-fsr4-world-2026-12-13.png).
- W5 Frame Generation provider (2026-12-13, leased RX 9070 XT): **FG 4.0.2** and FG-swapchain 4.0.0
  loaded; a real **ForHwnd FI swapchain** (4 buffers, FLIP_DISCARD) and context were created in a hidden
  window (cold 4.63 s), and **8× PrepareV2** ran with real depth/MV (`prepareOk=8 prepareFail=0`,
  rendered=8/presented=8/generated=0, interpolation off) with validation 0/0 and no device removal. Config
  and status JNI are wired; live surface adoption/acquire/present and the HUD callback remain.
- W5 live FG (2026-12-13, factory client, `amd_fg=1`): the surface released its own swapchain, created the
  **ForHwnd FI swapchain** (85 ms) and context (565 ms), adopted it (`tier=AMD-FG-EXTERNAL`), and ran
  **6,000 `prepare` + 6,000 `interpolation dispatch`** calls over 105 s with real depth/MV and no crash.
  Screenshot: [in-game-fg-2026-12-13.png](evidence/in-game-fg-2026-12-13.png). The present callback/HUD
  is still unregistered, so HUD frames are currently interpolated (visible pixelation/ghosting); the
  140 s/uplift gate and HUD shadow-ring draw are the next step.
- W5 FG HUD + 140 s soak (2026-12-13, factory client, SDR gate): the present callback armed after a
  16x16 compose self-test and ran the shadow-ring HUD after interpolation. Steady state:
  **rendered=10,060, generated=10,060, presented=20,120, appPresents=10,060, uplift=2.00x,
  prepareOk=10,060/prepareFail=0**, `hudRoute=callback`, **hudCbPresents=20,118, hudCbCopies=20,118,
  hudCbDraws=20,118, hudShadowCopies=10,060, hudFailures=0, hudMismatch=0.00%, hudArmed=1**; no device
  removal/TDR and the process was alive at 140 s. The screenshot attempt captured an unrelated stale
  `redstone_native` probe crash dialog, so it is not committed; the stats line is the evidence.
- W5 RR (2026-12-13, leased GPU): denoiser provider **1.2.1** context created in 37 ms; synthetic
  dominant-light-visibility prepare/dispatch read back exposed **1.0000** and occluded **0.0000**,
  230,400 pixels, `nonFinite=0`, validation errors 0, device removed 0. JNI Configure/Status/SmokeTest are
  honest; live prepare/resolve CS and the G-buffer guides are the next step.
- W5 NRC (2026-12-13, leased GPU): radiance-cache provider **0.9.0**, context cold-create **17.96 s**
  (warm 67 ms), capacity 146,304/2,048, and the 44/12/4 stride contract proven (provider wrote
  **49,152/49,152** words, guard dirty=0, nonFinite=0, deterministic across two dispatches, validation
  clean). NRC stages A–D, caller-owned prediction/GI textures and the TLAS/depth accessors remain.
- W5 NRC stages A–D (2026-12-13): seven per-entry `cs_6_5` artifacts (sizes 4,408/9,976/13,488/7,836/
  4,944/9,348/13,620 B), the full clear→emit→trace→inference→barrier→copy→metric/composite path, and
  `dx12NrcFrame/Diag/IndirectGain` wired. Offscreen probe: counters 16,704/2,048, canary intact,
  prediction mean 0.27637, composite mean 0.18441, nonFinite=0, validation 0/0. In-world (`rt_nrc=1`,
  scale 100) the live path reached **metric f=4139**, training steps 60, epoch 43, resets 9, with no device
  loss; the 4,800-frame bench warmup timed out before sampling, and the 2,400-frame rerun sampled before
  NRC's prewarm. The NRC acceptance row is therefore **not cleanly measured** yet.
- W5 NRC live sampling (2026-12-13, keep-client, `rt_nrc=1`, render_scale=100): after prewarm the path
  reached **frame 18,200**, `counters=194,535/1,696`, canary `0x00C0FFEE`, `grid=230,400`,
  `held relL1=0.69–0.74`, `gi ratio=0.058–0.060`, with `term/scene` bands present and no device loss.
  This is real live NRC, but the held-out error is high and the bench still lacks a clean convergence row;
  NRC tuning remains. CAS/HDR10 PQ is next.
- W5 HDR10 PQ/CAS offscreen (2026-12-13, leased GPU): six present variants, oracle HLSL PQ bodies, `b0`/`b1`
  CBVs, direct SRV ring; PQ codes for SDR 0/.25/.5/.75/1 = `[0,0.303,0.428,0.513,0.581]` at 203 nits,
  FSR4 output PQ within one code, HUD PQ composite within 0.0005, CAS edge energy **1.713× SDR / 1.833×
  HDR**, validation 0/0 offscreen. `dx12SetHdrConfig`/`GetHdrStatus` wired; CAS present path implemented.
  **In-game forced HDR (`hdr=2`) is NOT accepted**: isolated validation shows ERROR 527 state transitions,
  ERROR 654 CPU-only descriptor copies (1M+ counts) and WARNING 820 clear mismatches, even though the HDR
  swapchain and `pq=1` HUD composite work. The shipped `hdr=1` auto/SDR path is unaffected.
- W5 transition/validation gate (2026-12-13, DX12, debug layer): tracker-based capture/blit transitions
  (`385a93d`), RR radiance readback restored to `COMMON` (`8ca6602`), and the device-wide fence counter
  (`f09021b`) make the gates valid: **SDR and forced-HDR both have 527=0, 538=0**, the Java
  `Command layer self-test OK` line appears, the backend is DX12, and forced HDR reports `pq=1`. The 654
  descriptor-copy and 820 clear-value advisories remain documented W2 debt (not HDR-transition errors).
- W2 654 cleared (2026-12-14): `CbvSrvUavHeap` now owns the CPU-readable mirror and `TextureView`
  hands out a typed `CpuReadableDescriptor`; `push_descriptors` can no longer copy from a
  shader-visible heap. A valid DX12 SDR run reports **527=0, 538=0, 654=0, errors=0**; the only
  remaining class was **820 clear-value WARNINGs** (3,678 total, perf-only; fixed below).
- W2 820 cleared (2026-12-14, `8006681`): unpaired clears now use a legal one-shot D3D12 render pass;
  offscreen WARP proof is warning-free and byte-correct. A fresh debug-layer factory session after the
  fix contains **0 `id=820` entries**; the earlier 51-warning session was pre-fix. A full 9-row
  validation matrix has not been rerun, but the world-pass warning class is gone.
- W5 HDR10 Frame Generation live (2026-12-13, forced `hdr=2`, `amd_fg=1`, 140 s+ in-world):
  `[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 (colourSpace=12)`; `LIVE FG surface attached:
  1280x720 fmt=24 buffers=4`; PQ HUD callback armed at `mismatch=0.00%`. Steady state:
  **rendered=7,717, generated=7,717, presented=15,434, uplift=2.00x, prepareFail=0**,
  `hudCbPresents/Copies/Draws=15,432`, `hudFailures=0`, `hudMismatch=0.00%`; 527/538 remained **0**.
  The 654/820 W2 debt is unchanged and is the next validation cleanup.
- W6 parity (2026-12-14, same pose/time, `amd_fg=0`/`hdr=0`, `render_scale=100`, `hud_native=0`, both
  captures via the top-down present dump after `85526c9`): C++ **119.5 fps / 1,487,638 tris** vs Rust
  **119.9 fps / 1,507,206 tris**. Pixel metrics: **MAE 0.0153, PSNR 26.6 dB**, 11.1% of pixels >0.05,
  Rust RGB mean 2.5% darker (0.286 vs 0.298). The diff is concentrated in the sky/water/tree lower-left
  region; the sunlit wall matches almost exactly. RT radiance raw mean 0.369 vs 0.335, both ratio ~0.95.
  The earlier 857x482/flipped capture was the pre-present fallback, now fixed; this is the first valid
  visual parity measurement and a real remaining gap, not a capture artifact.
- W6 parity variance (2026-12-14, repeated same-pose captures): C++↔C++ PSNR **49.8 dB** (MAE 0.00110),
  Rust↔Rust **33.6 dB** (MAE 0.00565), C++↔Rust **26.2 dB** (MAE 0.01660). By region: wall MAE
  0.00061 / 0.00207 / 0.00221; sky-water MAE 0.00189 / 0.00792 / **0.02428**. Wall parity is close, but
  the sky/water gap is real and Rust is 3–5× less temporally stable there. This points at NRC/FSR4
  temporal accumulation rather than geometry or capture.
- W6 static parity (2026-12-14, wall-facing pose, RT/RR/NRC off): **PSNR 53.45 dB, MAE 0.00044, only
  0.08% of pixels >0.05**, RGB means 0.2950/0.2949 — effectively exact. Turning RT off and FSR4 off did
  not close the whole-scene sky/water delta (24–25 dB), so the 26 dB number is dominated by **animated
  clouds/water timing**, not shading, FSR4 or NRC. Static renderer parity is effectively achieved; the
  remaining parity work is a temporal-aware method, not a rendering bug.
- W6 parity gate (2026-12-14): `renderer/tools/parity_compare.py` + `bench/scenarios/parity-{static,dynamic}.json`
  now formalize the gate. Static wall: PSNR **53.45 dB** / wall ROI **58.75 dB**, `pass=true`
  (min 50 dB, max MAE 0.002). Dynamic: PSNR 26.60 dB / sky-water 24.77 dB, **informational** because
  clouds/water are animated. Procedure: `renderer/docs/PARITY.md`.
- W6 all-on Redstone parity (2026-12-14, wall pose, FSR4/RR/NRC/RT on): whole **51.01 dB**, wall
  **50.30 dB**, sky 50.82 dB, 0.00% pixels >0.05, **pass** at the 50 dB gate. Evidence:
  [parity-allon-2026-12-14.png](evidence/parity-allon-2026-12-14.png).
- W6 HDR10+FG all-on parity (2026-12-14, `hdr=2`/`amd_fg=1`, same pose): whole **50.64/50.15 dB**, wall
  **49.82/49.59 dB**, MAE 0.0016/0.0017, **0.00%** pixels >0.05. The HDR/FG path uses an explicit
  49 dB wall threshold (PQ/FG frame selection adds a small delta), **pass**. Evidence:
  [parity-allon-hdrfg-2026-12-14.png](evidence/parity-allon-hdrfg-2026-12-14.png).
- W6 integrated parity gate (2026-12-14, after JNI/NRC/820/Java-cleanup): `core-static` wall **59.52 dB**
  / MAE 0.000137 and `allon-static` wall **50.53 dB** / MAE 0.001368, both **PASS** with stable settle
  and clean capture deltas. Evidence:
  `factory/evidence/parity/parity-20261214-130715-6535/`.
- After the RDNA4 gate rebuild, a repeat `allon-static` run gave wall **50.80 dB** / MAE 0.001272,
  **PASS** (`factory/evidence/parity/parity-20261214-131446-28f6/`). The preceding 49.98 dB had a moved
  C++ capture; it is within A/A wobble, not a renderer regression.
- Factory instance consistency (2026-12-14): current Rust DLL `35e83ca3…` matches `renderer/out`;
  the factory was repackaged with that DLL and AMD notices. The base jar still embeds a stale
  `f6c1b51e…` DLL and is deliberately not shippable; use `-ourDLL.jar`/release dist.
- W6 frozen dynamic isolation (2026-12-14, `tick freeze`, RT/FSR4 off): wall **50.17 dB** but whole
  **25.61 dB**, sky/water ROI **24.14 dB**. Visual inspection: nearby opaque wall matches; distant
  cutout foliage and water are **darker in Rust**. The gap is a vanilla cutout/translucent material path,
  not clouds/water animation. Next target: pipeline/blend/fog/lightmap state for
  `terrain_cutout_improved_fog` and `terrain_translucent_improved_fog`.
- W6 mip-viewport fix (2026-12-14): root cause was the **pass viewport using base texture dimensions**,
  not the attached mip. Atlas mips were rendered into the top-left fraction only, corrupting every distant
  cutout/translucent surface. `AttachmentSize::for_mip_level` + pass recorder now size by mip; a GPU A/B
  (C++ 16/32 filled columns, Rust pre-fix 32/32, fixed 16/32) pins it. In-client frozen capture:
  whole **25.61 → 49.12 dB**, wall **62.48 dB**, sky/water **53.10 dB**, 0.19% >0.05. Core material
  parity is fixed. All-on frozen captures remain unstable (37.06 dB; NRC-off 15.58) because
  `tick freeze` prevents NRC/RR history from reaching steady state — the static all-on wall gate is still
  the authoritative full-stack result.
- W6 warm dynamic all-on (2026-12-14, no freeze): whole **37.50 dB**, wall **46.87 dB**, sky 33.27 dB.
  RR radiance matches closely: raw means **0.3455 vs 0.3474**, ratio 0.959 vs 0.963, coverage 22.3 vs
  23.1%. NRC-off warm drops to 22.37 dB, so the remaining dynamic delta is in NRC/composite state, not the
  core material or RR path. NRC dynamic parity is the next targeted item.
- NRC diagnostic A/B (2026-12-14, same warm scene): counters 187,788 vs 187,738, canary matching; heldout
  relL1 0.8157 vs 0.7857, train 0.7323 vs 0.7540, **resets 4 vs 2**, drift 0.0704 vs 0.1377; GI ratio
  0.0824 vs 0.0851; term/scene flat 0.164/0.057 vs 0.158/0.062, sh 0.208/0.038 vs 0.192/0.038, side
  0.227/0.049 vs 0.211/0.049. The remaining difference is NRC reset cadence (shared motion pulse was
  deferred in the port), not the provider/contract.
- NRC motion reset port (2026-12-14): `ffx/src/motion.rs` ports the shared pulse/metric, capture owns it,
  NRC takes the reset input, and reset-decision CPU tests pass. On the static parity pose the camera never
  teleports, so resets stay 2 and warm PSNR is unchanged (37.46 dB). **Stronger finding:** the same warm
  pair has C++ **978 sections / 1,876,398 tris** vs Rust **861 / 1,503,538** with RT on. RT-off frozen core
  parity is 49.12 dB, so the all-on dynamic delta is dominated by **different RT-scene content/streaming**,
  not NRC. RT-scene section parity is the next target.
- W6 long-warm settle (2026-12-14, 2,400 warmup): section counts converge — C++ **855/844 sections,
  1,481,478 vs 1,487,448 tris** — but all-on dynamic parity remains **37.02 dB** (wall 47.68, sky 32.72).
  RT radiance raw means are **0.3654 vs 0.3439** (Rust ~6% lower; coverage 24.6 vs 23.4). Frozen all-on
  counts (1517 vs 861) are not a steady-state signal. The remaining delta is RTGI/shadow intensity, not
  missing chunks, NRC reset, or the material mip fix.
- Bench artifact audit (2026-12-14, `docs/PARITY-BENCH-ANALYSIS-2026-12-14.md`): every published pixel
  number reproduces exactly, but the supporting metrics are weaker than reported. Measured A/A floors:
  C++ **47.56 dB**, Rust **30.88 dB** on the dynamic pose (Rust wall 57.45 dB). RT scene content varies
  run-to-run (C++ 845–978 sections, +26% tris; Rust 823–864), so the 978-vs-859 pair compares C++'s max
  to a Rust mid-band. All 42/77 fps rows are at the 120 cap; the 79.1 baseline used a 120-frame warmup
  inside NRC/RR warmup. The all-on wall gate passes by only **0.30 dB** against ±1.5 dB A/A wobble.
  **Dynamic full-stack parity is not a valid gate until reproducibility is measured; RTGI tuning paused.**
- RT G-buffer guide fix (2026-12-14, `e9e9cd6`): the Rust guide mixed camera-relative and world space
  (face test and LabPBR lookup). Oracle-conformant fix validated offscreen: old shader only 3.003%
  normals faced the sun at a far camera vs 85.522% fixed; material lookup 0.5210 → 0.6910 (100% covered);
  validation/DRED clean. In-game long-warm single sample: whole **35.73 dB**, wall 47.79, sky 31.31,
  radiance raw 0.3376/coverage 22.0 — **not a parity claim**, confounded by unresolved A/A and the
  single-sample dither; do not tune against it.
- Stable-settle A/A remeasure (2026-12-14, six captures, `docs/AA-REPRO-2026-12-14.md`): C++ whole
  **48.20–48.46 dB** / wall 53.88–55.00; Rust whole **46.67–47.16 dB** / wall 52.53–54.72; cross-renderer
  whole **36.47 dB**, wall 47.15. Scene content was matched (855–865 sections, 1.48–1.51M tris; stable
  settle, zero windowDelta). The dynamic cross-renderer gap is real but below the A/A floor; the old
  corpus figures (C++47.56/Rust30.88) used fixed warmups and are superseded.
- Dynamic gap decomposition (2026-12-14, `docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md`): region share of
  squared error is **clouds 56.7%**, foliage 21.5%, sky 11.7%, water/ice 5.7%, **wall 1.2%**. Pure wall
  regions match at 52.70 dB (1.5× A/A); cloud/water/foliage flat interiors are 16–30× the A/A ratio and
  the Rust cloud layer has 2.85× the Laplacian² energy with 3.5× per-frame noise. The gap is the
  non-opaque material pass, not wall/sky/AA; gate the cloud-excluded subset, not this pose.
- Cloud RT attribution (2026-12-14, NRC/RR ablations): NRC off + denoise on cloud **19.79 dB**;
  NRC off + denoise off cloud **41.42 dB**. The cloud noise is introduced by the **RR denoiser**, not
  NRC and not the cloud PSO (which is oracle-identical).
- RR cloud fix (2026-12-14, `e3456ab`): clouds are no-surface guides under the shared
  `SkyDepth::FAR_EPSILON=3e-4` rule, with real FSR4 jitter and the capture MV/Z guide. In-client:
  Rust RR-off vs RR-on cloud **25.46 → 45.83 dB**; cross C++×Rust all-on cloud **25.5 → 40.87 dB**
  (whole 34.4). The C++ reference retains the old `1e-6` guide; this is not a cross-build parity
  claim, and its old "self-inconsistent on clouds (19.87 dB)" figure is **void** — it was computed
  against a capture that is 7.6 px off this pose (see the next item).
- Foliage/water attribution (2026-12-14, `docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md`): with the
  **RR composite off** the two renderers already agree on the cloud-free canopy **38.6 dB**, water
  **38.4 dB** (A/A floors 45.8/51.6) and the wall **51.6 dB**; the whole foliage/wall/sky loss appears
  only with RR on. Water is **unchanged by the RT chain (38.36 → 38.02 → 38.89 dB** across
  base/rr/all-on), so it is a forward-pass difference, not guide/reflection/denoise; it is per-texel
  (gradient corr +0.357), unshifted, distance-independent, Rust +0.0012 brighter on ice and open
  water. NRC is bit-symmetric between the builds (wall 0.0206/0.0206). The residual is the RR
  composite's per-frame field (Rust self-modulation 0.0430 on the canopy vs the C++ chain's 0.0199,
  with opposite bias sign). **Evidence defect corrected:** `matrix-attr-nrc-cpp` is displaced 7.62 px
  median tile, so every RR-on cross number that used it is void; `tools/rr_cloud_probe.py` now prints
  E4-B `VOID` and exits 2, and `tools/foliage_water_probe.py` (+5 tests) refuses misregistered pairs.
- Dynamic masked gate (2026-12-14, `dynamic-masked`; `renderer/tools/parity_compare.py` +
  `parity_repro.py`): the recommended gate is implemented. The mask is rebuilt per report from the
  per-pixel median of all captures (3+3), excludes **cloud + 4 px halo, foliage and HUD** (kept
  **79.23%**), and uses only content/position rules, never the diff. On the six stable-settle captures:
  masked A/A floor **50.15 dB**, masked cross-vendor **42.60 dB** (42.38–42.89, 9 pairs, sd 0.18), masked
  MAE 0.00238, >0.05 0.600%. Gate: masked PSNR **≥41.5 dB** / MAE **≤0.0028** / >0.05 **≤0.8%**, required
  masked floor **≥47.0 dB**; the whole frame (36.44 dB) and every region stay informational, and a
  black/different/mismatched scene is `inconclusive` via the mask content/agreement preconditions.
  **This is a regression bound, not parity**: the kept region is still 7.55 dB below its A/A floor.
  **Provenance finding:** the six 2026-12-14 launches record different `build.jarSha256` content ids
  (C++ `6b57…`/`25ab…`/`52f2…`, Rust `90a0…`/`61bb…`/`98bc…`), so that corpus cannot be replayed through
  `capture --no-launch` or certified by the report's `mod_jar` check; a fresh one-deploy 3+3 run is the
  remaining in-world step. Docs/tests: `renderer/docs/PARITY-REPRO.md` §5, 24 CPU tests (one corpus test
  skipped unless `PARITY_CAPTURE_CORPUS` is set).
- Fresh masked-dynamic attempt (2026-12-14, 3+3 after RR cloud fix): **FAIL**, kept-region
  **35.53 dB** vs the 41.5 dB bound, MAE 0.00288 vs 0.0028, only **5/9** content-valid pairs; Rust
  mask readback is absent. The report is not accepted as a parity verdict. The independent foliage
  probe found a **registration defect**: the C++ `attr-nrc` capture is shifted **7.62 px** vs the other
  captures, so the old C++×Rust E4-B/E4-C numbers are void. A registration precondition is required
  before the masked gate is meaningful.
- RDNA4/product audit (2026-12-14, `docs/RDNA4-AUDIT-2026-12-14.md`): the tree is **AMD-targeted but not
  AMD-enforcing**. Rust only warns on non-AMD adapters; the default deploy can still package the frozen
  C++ DLL with NGX/XeSS; there is no runtime FFX DLL trust/version pin; fallback degrades instead of
  refusing. `swarm-rdna-gate` and `swarm-ffx-trust` are implementing the product gates.
- Prior-art audit (2026-12-14, `docs/PRIOR-ART-2026-12-14.md` + `PRIOR-ART-MINECRAFT`): only four things
  are true drop-in reuse (AMD signed FFX DLLs/headers, `windows`/`jni` crates, Mojang RenderPearl API);
  the rest is adapt/reference/bespoke. **Illusion/DXRMC** is the closest public D3D12 Minecraft
  renderer. 26.4 already exposes `isDXGI`/`dxgiSurface`, `RenderPassLayout` subpasses/OIT, and both
  `multiDrawIndexed` forms — our adapter misreads/stubs all three. `swarm-mc-subpass`, `mc-mdi`,
  `mc-surface`, and `prior-illusion` are implementing/auditing them.
- D3D12 prior-art audit (2026-12-14, `docs/PRIOR-ART-D3D12-2026-12-14.md`): identity PSO cache is
  already strong but has no disk persistence; resources are committed-only; the P33 bundle executor
  starts 8 workers + 512 pairs with no Java call sites; the descriptor mirror writes every entry twice.
  `swarm-pso-cache`, `d3d12-caps`, and `bundle-cleanup` are implementing the low-risk parts. Agility
  version selection is host-gated by `javaw.exe`, so preview/RDNA4-only features stay out.
- Opt-in PSO disk cache integrated (2026-12-14, `03b8b19`): `DX12_PSO_CACHE=1` (default off)
  opens a versioned `ID3D12PipelineLibrary` keyed by the existing `PipelineKey`, with LUID/driver/
  runtime/SM/compiler/renderer header invalidation, atomic writes and in-memory fallback. 251 GPU and
  83 native lib tests pass; the GPU probe passes: open 56.6 ms, reopen 2.84 ms, first PSO 38.7 ms,
  second 0.15 ms, reopen hits=2/misses=0/stores=0.
- 26.4 native indexed batch integrated (2026-12-14, `b0475cc`): `dx12DrawIndexedBatch` is the first
  additive ABI-v2 export (198 Java natives / 200 DLL exports; 141 implemented / 59 stubs). Java queues
  the interleaved terrain triples, native emits one `DrawIndexedInstanced` per record with its own
  root CBV, and a v1 C++ DLL keeps the serial fallback. Java suite passes; `draw_indexed_batch_gpu`
  passes (two per-draw CBVs rendered red/green in one batch, 64×8). Terrain 1,188-draw measurement in
  client is still pending.
- MDI client A/B (2026-12-14): batch-on/off static **54.15 dB / 0.000523 MAE / 0.014% changed**,
  **119.86 vs 119.29 fps**. Dynamic pose: **~1,100 draws/frame, ~380 draws/flush, 3 flushes/frame,
  native 0.20 ms, fallbacks 0**, warm 119.68 vs 119.52 fps (one cold 116.39 run excluded). No missing
  chunks; the 1.28% dynamic pixel difference is animated sky/water. The batch is enabled by default;
  ABI v2 is in use and the v1 C++ DLL still falls back to serial.
- 26.4 DXGI surface fix integrated (2026-12-14, `7493e04`): `preferDXGI` is separate from vsync,
  `isDXGI()` reports the actual surface, present modes are `{IMMEDIATE,MAILBOX,FIFO}` tear-aware, and
  `FIFO_RELAXED` is never selectable. Java 30 tests/build pass; Rust 237/85 lib tests pass; 36/36
  bytecode checks. No client run yet.
- D3D12 capability gate integrated (2026-12-14, `46ebbd4`): one `[dx12-caps]` line probes shader
  model, shader cache, OPTIONS12, wave lanes, UMA and LUID; refuses only FL12_1/DXR1.0/SM6.5, with
  `DX12_ALLOW_UNSUPPORTED_ADAPTER=1` as the parity/offscreen escape. Live host values still need one
  GPU probe.
- FFX prior-art audit (2026-12-14, `docs/PRIOR-ART-FFX-2026-12-14.md`): AMD's samples use an explicit
  path + `LOAD_LIBRARY_SEARCH_*`, not runtime signature checks; they quiesce FG callbacks before
  destroying contexts, and create NRC contexts synchronously. `swarm-ffx-loader` and `fg-quiesce` are
  implementing the loader/lifecycle fixes. Runtime trust enforcement stays frozen: every revision still
  hangs Rust startup, and the audit's recommendation to merge `dfaf8d6` is not accepted until a stack
  dump explains it.
- FFX loader hardening integrated (2026-12-14, `0beba75`): `LoadLibraryExW` with DLL-dir/System32
  dependency search, per-load `GetModuleFileNameW` identity check, no System32/CWD/PATH fallback and
  no `DX12_ALLOW_SYSTEM_FFX`; upscale context now uses the SEH guard. 103 FFX tests pass; client smoke
  still pending. `dxcompiler.dll` in `rt/src/dxr/dxc.rs` still uses a bare load (F7 remainder).
- Frame Generation quiesce integrated (2026-12-14, `c69fff4`): callbacks are cleared first, then
  `WaitForPresents`, destroy FG, destroy the proxy swapchain, release COM. The resize path uses the
  FG-only scope so it does not destroy the live proxy surface. 107 FFX tests pass; the client
  resize-after-present probe is pending. The `set_config_while_attached(false)` latch-only path is a
  separate open issue.
- RT/denoise prior-art audit (2026-12-14, `docs/PRIOR-ART-RT-2026-12-14.md`): the G-buffer `3e-4`
  no-surface rule is also a **166.7-block reversed-Z cutoff**, so direct shadows are removed for far
  surfaces; the C++ oracle uses `1e-6`. Fixes: surface-class mask + true view-Z, `Load` for 1:1
  composite inputs, unmodulated `DIRECT_DIFFUSE`, normalized material fractions. RT-depth is integrated
  **opt-in only** (`120689b`, both switches default off); the cloud self-parity result remains valid,
  but far-shadow correctness is not covered by it.

- RT-depth opt-in result (2026-12-14): default-off all-on static **PASS 50.38 dB / 0.001354**;
  `DX12_RT_SURFACE_CLASS=1` alone **FAIL 43.04 dB / 0.004360**. The class switch is therefore not
  enabled by default; the previous-depth switch is also off. The first feature commit was reverted
  from the shipped path, then re-integrated behind the opt-in gates. A clean client A/B is still
  required before either switch can ship on. Re-analysis of the saved class-only captures
  (`SURFACE-CLASS-2026-12-14.md` §0.4): the paired C++ reference is the outlier (class-on Rust vs
  default-off Rust 55.94 dB wall ROI / 0.000627 MAE; the paired C++ capture differs from the
  default-off C++ by a vertically striped 42.26 dB residual with |dx|/|dy| 4.48), so 43.04 dB is a
  confounded run, not evidence the class mask regresses. Both switches stay **default off**
  pending a clean run; thresholds unchanged.
- RT-composite (Load/`DIRECT_DIFFUSE`/material-id) is **re-applied opt-in, default off** on the
  current Rust-only tree (`swarm/res-rt-options`, over `a954704`) as **`DX12_RT_COMPOSITE=1`**;
  the earlier ungated branch `swarm/rt-composite` (1c86153) is not in main. Java composite Load +
  1:1 guard, LabPBR foliage flag bit 3, Rust G-buffer material id/3, and RR unmodulated
  DIRECT_DIFFUSE are all gated by the one variable; default-off keeps the shipped text/values.
  Shader/Java contract tests pass; **no client/GPU run and no visual claim yet** — the A/B recipe
  is in `docs/RT-COMPOSITE-2026-12-14.md` §6 (the old all-on gate was noisy with transient
  vertical capture artifacts on both C++ and Rust).
- NRC binary-analysis doc removed (2026-12-14): it was disassembly of the signed AMD radiance-cache
  DLL, against the AMD no-RE clause. Replaced by `docs/NRC-CONTRACT.md`, which cites the public SDK
  radiance-cache guide and MIT sample shader.
- Security/cutover audit (2026-12-14, `docs/SECURITY-AUDIT-2026-12-14.md`): **F1/F2 are fixed** on
  main `ce5a86b`. The three RT HLSL sources now live in `renderer/crates/shaders/hlsl/`; a build with
  `native/shaders/` temporarily renamed still succeeds. Deploy and install-QA read
  `renderer/LICENSES/AMD-FIDELITYFX-SDK.md`; a deploy installed the 65,770-byte licence from that path.
  The frozen `native/shaders/` copies remain as oracle provenance until the cutover. **F7 is also
  fixed** (`fd3d786`): `dxcompiler.dll` has no bare system-search step, every candidate is absolute,
  and the loaded module path is checked; the real ignored DXC probe found Windows Kits
  `dxcompiler.dll` 1.9 and compiled a DXIL container. F3-F6 release hardening and owner/legal/signing
  decisions remain.
- W7 final candidate ready (2026-12-14, `swarm/w7-final` @ `62b0ccd`, tree `9fa4e1f`): fast-forwards
  main `b6f00dc`; tracked `native/*` = 0; workspace **650 passed / 0 failed / 61 ignored**; ABI v2
  **200 exports / 141 implemented / 59 stubs / 0 unaccounted**; factory static + unit pass; packaging
  `-NoLaunch` pass; 11 files staged, 5/5 pinned AMD DLLs, licence in jar and `dx12mod/`. **Not merged.**
  Owner gates Q3/Q4/Q5, G5/G6/G8, legal/signing, baseline/rollback, and client/GPU evidence remain.
- FFX trust gate blocked (2026-12-14): both trust revisions hung the Rust client at startup (after
  `configureSurface`) while C++ passed. The offline single-pass version (`a8ae434`) and the hash-only
  version (`dfaf8d6`, no Authenticode/crypto) both still hung; `DX12_FFX_TRUST=off` always passed.
  Reverted again (`b3af841`); **branch frozen**. Next investigation needs a process stack dump at the
  hang, not another verification policy. Trust remains a release-QA check in the deploy script.
- Rust GPU tier (2026-12-14, `RUN-20261214-144219-2cea07`): **51/51 probes pass**, 0 skipped,
  validation errors/corruption 0, only documented warnings (`820`:28, `1008`:61), DRED armed 51/51.
  The earlier 27/51 triage fixed probe teardown, NRC buffer state, the 65-DWORD root-signature probe,
  and two RGBA16F ordinals.
- GPU tier after recovery (2026-12-14, `RUN-20261214-165032-0d3013`): **51/51 probes pass**, after
  documenting validation warning 971 as the PSO-library probe's expected load miss. MDI and PSO GPU
  probes pass; factory static/selftest pass.
- Install QA (2026-12-14, 78 checks): **78/78 pass**. Transactional deploy, file-named `mods/`
  refusal, locked-DLL rollback, payload-equivalence dist check, and location-first FFX loading
  (`DX12_ALLOW_SYSTEM_FFX=1` restores the old fallback) are all verified on scratch instances.
- C++ SEH shim (2026-12-14, committed `f9d56e3`): the 34-line `ffx_guard.cpp` stays as an owner
  waiver because Rust cannot catch SEH; CPU fault injection passes. Owner signature and the
  post-fault `ffxDestroyContext` path remain open.
  **F4** is resolved for the notice bundle: the Rust Cargo notices are generated into
  `renderer/THIRD-PARTY-NOTICES.md` and `NOTICE` section 6, and the `MIT OR Apache-2.0` workspace
  decision is recorded in `docs/LICENSING-2026-12-14.md` (the one-line `renderer/Cargo.toml` edit is
  pending).
- ABI stub audit (2026-12-14, `renderer/tools/abi/stub_audit.py`): **closed again — 199 exports,
  182 implemented, 17 intentional stubs, 0 unaccounted**. The 42 descriptor/bundle/executor/fence exports
  are now real native code: P33 init returns non-zero descriptor/pool, BUNDLE replay renders the expected
  512/512 pixels with clean validation/DRED, and all lifecycle tests pass.
  However, the 26.4 Java tree has **no LOD bundle consumer** (`drawMultipleIndexed` is a serial shim;
  the parallel path was moved out and only shader-pack code calls bundles). LOD therefore still records
  serially: **62.6 fps async vs 66.1 sync, C++ 91.1**. The remaining gap is native serial draw/submit
  throughput, not a missing bundle API. Async is not a win on this scene.
- ABI v1 contract automation (2026-12-14, `static.abi_contract` + `stub_audit.py`): the unit tier now
  re-runs the canonical `gen_abi.py --check` and pins **199 exports (197 Java + 2 orphans), 197 frozen
  C++ bridge descriptors, 1 reviewed exception, 0 unlisted/stale, descriptors 197/197,
  `additions=0 mode=v1`**, `doc=fresh regen=safe`. `stub_audit.py` derives its JNI prefixes from
  `abi_manifest.json` `declaration_classes` (plus `--class`/`--prefix`), and an export under no
  registered prefix now fails as `UNREGISTERED` instead of being invisible. The `additions` slot exists
  but is empty; an unsnapshotted addition still fails with `snapshot missing Java declaration`, and a
  second C++/Java exception remains an owner contract decision (now visible in `factory/policy.json`
  `abiContract`). No Java, Rust or native source changed.
- P33 bundle/executor deletion (2026-12-14, branch `swarm/bundle-cleanup`): the idle
  bundle/descriptor/fence/executor product path was removed. Java `Dx12AsyncContext` (the only
  caller of `dx12AsyncDescriptorCreate`/`dx12AsyncBundlePoolCreate`) is deleted, so `Dx12Device`
  no longer starts 8 worker threads or allocates 8x64 = 512 bundle allocator/list pairs at
  startup. The four `redstone-gpu` modules, their offscreen tests and `native/async_parallel.rs`
  are deleted; the 42 ABI exports remain as typed-failure stubs (`false`/`0`/`-1`). ABI stays
  **197 declarations / 199 exports / 2 orphans**; status is now **140 implemented / 59 intentional
  stubs / 0 unaccounted** (`gen_abi.py --check`, `--verify-dll` 199/199, `--verify-javap`
  197/197). The live async submit/present worker (`async_render.rs`, `dx12AsyncRender*`) is
  unchanged: retiring it still needs a same-DLL A/B. Evidence:
  [P33-BUNDLE-DELETE-2026-12-14.md](P33-BUNDLE-DELETE-2026-12-14.md).
- 26.4 subpass/OIT and RT composite integrated (2026-12-14): multi-subpass layouts are emulated
  end/begin with per-subpass attachments; `RenderPassLayouts.OIT` is explicitly refused (input
  attachments cannot be bound), so classic translucency is used instead of rendering OIT into
  subpass-0. Composite visibility/denoised/reflection inputs use exact-texel `Load`; DIRECT_DIFFUSE
  is albedo-free; material type is normalized. Java 35 tests pass; Rust shader/catalog/ffx tests pass.
  Multi-draw and the opt-in PSO cache are rebasing onto this tree.
- Combined smoke (2026-12-14, `RUN-20261214-152742-be37cd`): the client launched and stayed up, but
  `smoke.check` compared the Rust DLL against the old C++ `baseline-matrix.jsonl`: fps -59.5%, no
  Rust mask readback, missing HUD line. This is a baseline mismatch, not a startup crash; no Rust
  baseline has been certified yet.
- W2 adapter enumeration (2026-12-14): `dx12EnumerateAdapters` now returns the bound adapter JSON
  (`name/luid/vid/did/vram_gb`) instead of null; the settings parser has a real entry.
- W2 indirect draws (2026-12-14, leased GPU): command signatures (indexed stride 20, draw stride 16),
  tracked `INDIRECT_ARGUMENT` transitions, real `dx12DrawIndexedIndirect`/`dx12DrawIndirect`/
  `...Count` exports. GPU test rendered the expected 512 pixels for all three paths, typed false paths
  pass, validation 0/0. LOD still falls back to CPU until compute pipelines land.
- W2 compute pipelines (2026-12-14, GPU + client): runtime `D3DCompile cs_5_1` with the oracle's entry/profile,
  generation-checked pipeline registry, typed failure/fallback, tracked SRV/UAV dispatch. GPU test compiled a
  known CS, dispatched 4 groups into a UAV and read back `[00C0FFEE, 00C0FFEF, 00C0FFF0, 00C0FFF1]` with
  validation 0/0. In-client LOD: `createComputePipeline ok srv=2 uav=3 consts=12 dxbc=29092B` →
  `dispatchCompute ok groups=1x1x1` → `drawIndexedIndirect (first) count=1 recorded`.
- LOD null-sky fix (2026-12-14, client smoke with `lod_enabled=1`): `SkyRenderState.skyColor` can be null
  even when the state exists; both `writeUniforms` and `worldBrightness` now guard it. The smoke has **no**
  `packSkyColor`/`LOD failed` lines and the compute→indirect path executes. LOD-on costs performance
  (64.2 fps in the smoke vs ~119.5 with LOD/RT only off), so LOD scheduling is now a tuning item.
- LOD oracle comparison (2026-12-14, `lod_enabled=1`, RT/FG/HDR off, render_scale=100): C++ **91.1 fps**
  vs Rust **66.1 fps** (27% slower); C++ image mean 0.3654 vs Rust 0.3560. Rust `createComputePipeline
  srv=2/uav=3/consts=12` and `drawIndexedIndirect` execute, so this is LOD scheduling/dispatch cost, not a
  missing path. Profiling/optimization is the next LOD task.
- LOD profile decomposition (2026-12-14, `DX12_PROF=1`, same scene): C++ frame **13.39 ms**, drawIndexed
  **1.24 ms**, submit 0.02 ms; Rust frame **14.99 ms**, drawIndexed **2.53 ms**, submit 0.27 ms; both run
  **1188 draws/frame** with batch path 0. The gap is the native per-draw `pushDescriptors`/`drawIndexed`
  path, not async or bundles. Target: cut drawIndexed from 2.53 to ~1.3 ms.
- Multidraw candidate rejected (2026-12-14): setting `maxDrawIndirectDrawCount=65535` cut terrain
  `drawIndexedCalls/frame` from **1188 to 8**, recorded native indirect (`drawCount=280`) and raised the
  smoke to **100.1 fps** — but the capture shows a **missing terrain chunk** (26.3 chunk-loss signature).
  The speed number is invalid. Reverted in `3e46922`; evidence
  [multidraw-chunkloss-2026-12-14.png](evidence/multidraw-chunkloss-2026-12-14.png). Do not enable without a
  correctness fix; Java/JNI batching remains open.
- LOD Java batching prototype (2026-12-14, branch `swarm/lod-batch` @7392bfa): default-off deferred queue,
  10 equivalence tests, ABI v1 unchanged. 26.4 bytecode proves each terrain draw has a **distinct root
  CBV**, so a v1 replay removes **zero JNI calls** and is a net loss. A whole-batch ABI v2 entry has a
  measured 12–13% ceiling; not merged. Next: one `DX12_DRAW_BATCH=1` client diagnostic before authorizing v2.
- MDI/terrain indexed batch (2026-12-14, branch `swarm/mc-mdi`): first ABI v2 addition
  (`dx12DrawIndexedBatch`, probe token `abi=2`, 200 exports / 198 Java natives). The 26.4 interleaved
  `multiDrawIndexed` is now one native batch (packed/validated `firstIndex,indexCount,baseVertex`), and
  the 1188-draw terrain `DrawSeparate` stream queues its per-draw `ChunkSection` root CBV + arguments and
  replays them in one native call at flush. `maxDrawIndirectDrawCount` stays **0** (26.3 chunk-loss path
  still disabled); `multiDrawDirectSeparate` stays false. Java/ABI/Rust CPU tests + an ignored offscreen
  per-draw-CBV pixel test pass/compile; **no client or GPU run on this branch** — the client smoke and
  `P3 mdi` payload/attribution are open. Details: [MDI-BATCH-2026-12-14.md](MDI-BATCH-2026-12-14.md).
- Per-draw optimization (2026-12-14): cached push plans/SRV tables/cached heap handles cut the GPU-layer
  microbenchmark **374 → 127 ns/draw** (LOD shape) and **886 → 166–214 ns/draw** (terrain), validation clean.
  In-client, however, `drawIndexed` only moved **2.53 → 2.22 ms** vs C++ **1.24**, frame **16.2 vs 13.39 ms**,
  fps **61.8–62.9**. The remaining ~1 ms/frame is Java/JNI marshalling and Java-side per-draw bookkeeping,
  not native descriptor work. LOD performance target is **not met**; async/sync is within noise. This is a
  documented residual unless a Java-side batching/ABI change is authorized.
- W5 RR live offscreen (2026-12-13, leased GPU): the three `rr_*` shaders are byte-identical ports with
  DXIL artifacts; the synthetic prepare→denoiser→resolve chain gives raw 0.7665 → resolved 0.7645
  (**0.997**), sky=1.0, nonFinite=0, validation 0/0.
- W5 RR in-game (2026-12-13, factory bench, full Java rebuild, `rt_denoise=1`/`rt_nrc=0`/`amd_fg=0`):
  `[rt-denoise] dispatch ok: 857x482 route=direct-diffuse signal=RGBA16F(radiance)` for **3,000**
  dispatches; bench radiance **ratio(means)=0.945**, mean(den/raw)=0.917, coverage 23.8% at the sample
  (up to 59% over the run), **116.1 fps**, RT scene 1,545,242 triangles / 1,426 TLAS builds, no device
  loss. The earlier skip was a stale jar, not a native failure. Mask columns stay empty because the
  texture-readback export is still a stub.
- Contracts: six historical incidents encoded as types/tests - FFX stride vs `Height`, SBT 64-byte starts,
  reversed-Z sky 3e-4, descriptor range offsets, 64-DWORD root constants, viewport-vs-scissor
  ([CONTRACTS.md](../renderer/docs/CONTRACTS.md)).
- Tests: **650 passed / 0 failed / 61 ignored** across 39 targets (`cargo test --workspace`,
  2026-12-14); 52 Java tests across 8 suites in the packaging `gradlew build`; GPU probes remain
  `#[ignore]`d. `cargo fmt`/`clippy -D warnings` were not re-run for the W7 refresh.
- DIAG: append-only file sink, levels, counters, validation sink, device-lost/DRED line formats
  ([DIAG.md](../renderer/docs/DIAG.md)).
- FOOTPRINT: 74-format table and upload/readback plans; the C++ D32 mis-sizes are rejected
  ([FOOTPRINT.md](../renderer/docs/FOOTPRINT.md)).
- VERTEX-DECODE: 26.4 packed face decode pinned to a 1696-byte captured section (SHA-256 in the test);
  the old float3 interpretation is documented as the regression
  ([VERTEX-DECODE.md](../renderer/docs/VERTEX-DECODE.md)).
- SHADERS: catalog with hashes; the NRC header is stale by 311 lines (W5)
  ([SHADERS.md](../renderer/docs/SHADERS.md)).
- Release install path (2026-12-14, non-client lane): the three install-QA findings are fixed and
  `scripts/qa-install.ps1` passes **77/77 checks** (previous run: 62 checks, 3 production findings).
  Deploy creates/asserts `mods\`+`dx12mod\`, stages + hash-verifies the payload, then commits by
  rename with per-file backups, a journal and rollback (a locked destination now exits **1** and
  leaves the previous install byte-identical). The loader is location-first and the bare
  `System32`/`PATH` fallback is opt-in (`DX12_ALLOW_SYSTEM_FFX=1`). Evidence
  [INSTALL-FIX-2026-12-14.md](INSTALL-FIX-2026-12-14.md); in-client install QA remains a
  client-lane gate.

## 3. Known issues / open evidence

| Issue | Current state | Evidence |
|---|---|---|
| NRC composite veil/glare (CASE-0002) | factory-accepted 2026-12-13: sky delta 0.0, veil DC 0.00136, AC 0.00464, coverage 0.083%, p99 0.0161, all inside the research-backed bounds; owner visual sign-off still pending | CASE-0002, RUN-20261213-101558-3dc7af |
| RR pop-in (owner-observed) | still open; rotation/history candidates listed, no fix recorded in the case ledger; needs an owner re-test on the current build | [ARTIFACTS-2026-12-10.md](archive/ARTIFACTS-2026-12-10.md) |
| RR+FG pair cost (CASE-0004) | factory-accepted 2026-12-13 with FFX async workloads on by default (+16-48% FG-on/RR-on at 1080p, core+soak pass, kill switch `DX12_FG_ASYNC=0`); the 2026-12-09 ~31% figure is historical | [FG-ASYNC-2026-12-13.md](FG-ASYNC-2026-12-13.md) |
| Stale NRC header | `native/src/nrc_gi_hlsl.h` differs from the `.hlsl` by 311 lines (the header lacks the 2026-12-11 sanitise/clamp fix); W5 must regenerate it and port the source, not the header | [SHADERS.md](../renderer/docs/SHADERS.md) §7 |
| C++ D32 format sizes | `D32_FLOAT` sized 8 B and `D32_FLOAT_S8X24_UINT` 4 B in the oracle; Rust rejects both; nothing copies depth through that path today | [FOOTPRINT.md](../renderer/docs/FOOTPRINT.md) §7 |
| Rust visual parity incomplete | RT/FSR4/FG+HUD/RR/HDR live; validation errors 0; ABI 0 unaccounted; static/core gates pass; RR cloud guide fixed (cloud cross 25.5→40.87 dB); material passes match with RR off (canopy 38.6, water 38.4, wall 51.6 dB), the residual is the RR composite's per-frame field and water's forward-pass delta; RR-on cross numbers must pass the new registration guard; RDNA4 enforced; FFX trust frozen; W7 blockers; LOD residual | [FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md](FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md) |
| User-instance benchmark incident | an accidental 2026-12-13 bench ran the C++ path on `DX12-26.4` before a factory ID was passed; `New World/level.dat` SHA-256 stayed `A09C073C…`, user config restored, C++ reference DLL reinstalled; no user save change | this session |
| Scratch PGM cleanup | a 2026-12-13 cleanup glob removed ~160 gitignored `rt-shadow-mask-*.pgm` captures from earlier runs; not source or committed, and regenerable from the Rust path | this session |
| Java DLSS/XeSS surface | **closed 2026-12-14**: UI controls were removed earlier; the deprecated config fields/keys and the dead DLSS/XeSS capture paths are now gone, old keys are ignored and dropped on save (`CfgCompatTest` PASS); the ABI-frozen `dx12Dlss*`/NGX/XeSS native declarations remain by design | `Dx12Config.java`, `DlssFrameCapture.java`, `bench/cfgtest/CfgCompatTest.java` |
| Baseline determinism | same-session `t-09000` repeat delta raw 0.024 (HDR) / 0.033 (SDR) exceeds the harness 2e-3 gate; pre-existing, baseline recorded under the caveat | [HDR10-2026-12-13.md](HDR10-2026-12-13.md) §10 |
| W7 cutover candidate | **prepared, not merged**: `swarm/w7-final` tree `9fa4e1f` merges main `b6f00dc`; build/tests/ABI/static/factory/packaging green; no client/GPU evidence at this commit; owner/legal/signing/release items open | [W7-FINAL-CANDIDATE](W7-FINAL-CANDIDATE-2026-12-14.md) §6 |

## 4. Factory state

- Cases: **14 total = 13 done + 1 cancelled** (CASE-0008 DEVICE_HUNG was cancelled as a harness defect:
  the only reproduction was an unsafe scenario, and safe campaigns plus an unsafe retry were clean). No
  open/working/review cases; owner queue entries are done but owner-visible (CASE-0002, CASE-0004).
- Latest runs: unit `RUN-20261214-171509-7fb96c` on the W7 candidate **pass 22 checks** (21 pass,
  1 context-budget warn); previous unit `RUN-20261213-135500-50ebef` pass 15/15 on main. The last GPU
  tier is `RUN-20261214-165032-0d3013` **51/51 probes** on main (not at this candidate).
- Benchmark lane: one harness, `scripts/bench.ps1` (spec [HARNESS.md](HARNESS.md)); a fixed-seed factory
  world is installed from a hash-verified template before every client run and the user save is untouched;
  the committed baseline is the per-row median of three core matrices.
- Workspace: cleanup reported **11.72 GB -> 1.16 GB** at the 2026-12-13 consolidation (not committed as a
  report); measured now **1.47 GB** (0.46 `.gradle`, 0.57 `renderer/`), under PRODUCT's ~1.5 GB target.
- Owner gates unchanged: shipped defaults, visual quality, dependencies/SDKs, merge to `main`. Automation
  has not merged to `main`; the factory lane alone is ready for owner review
  ([PROMOTION-2026-12-13.md](PROMOTION-2026-12-13.md), [factory/STATUS.md](../factory/STATUS.md)).

## 5. Open owner decisions

| Decision | State / options | Impact |
|---|---|---|
| Final public name (D1/Q3) | **Redstone Renderer** (owner decision 2026-12-14); `redstonerender` id/package retained | public identity, not code |
| v1 scope / W7 gate basis (Q4) | owner selected **1440p, ≥60 fps all-on**; measured **118.49 fps at 2560×1440** all-on (2026-12-14) | cutover gate PASS |
| AMD DLL distribution (D8/Q2) | bundle the five signed FSR 2.4 DLLs with notices; owner accepted private unsigned distribution and waived separate legal review | legal + install friction |
| Dynamic all-on residual (Q5) | **accepted as documented residual** (owner 2026-12-14); clouds 56.7% / foliage 21.5% of squared error; masked gate FAIL is disclosed, not parity | known limitation |
| Code signing / legal | owner accepted private unsigned artifacts and bundled AMD DLLs (2026-12-14); no separate legal review | waived for private build |
| LOD (G5) / mask (G8) / Rust baseline | `lod_enabled=0` ships (62.9 vs C++ 91.1 fps); Rust mask columns are empty; Rust all-on 720p baseline committed at `bdf53d7` | post-v1 perf and remaining evidence |

## 6. Where to look next

- **W7 next**: accept or reject `swarm/w7-final` (tree `9fa4e1f`) on the evidence in
  [W7-FINAL-CANDIDATE](W7-FINAL-CANDIDATE-2026-12-14.md); then close the owner items in its §6
  (name/trigger, Q4, Q5, G5/G6/G8, SEH waiver, ABI-v2 ratification), the legal/signing items
  (AMD DLL confirmation, F3/F4/F6 reconciliation, code signing), and the release/evidence items
  (rollback kit, Rust baseline, release base, in-client install QA, release dist, client/GPU pass).
  The parity work — attribute the water forward-pass delta and the RR composite field with the E4/E5
  checks in `FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md` §7 (a registered C++ RR-on capture is the
  prerequisite), then run the masked dynamic gate on a fresh one-deploy 3+3 session — continues under
  W6 and is the prerequisite for Q5. Read
  [JNI-BRIDGE.md](../renderer/docs/JNI-BRIDGE.md),
  [PORTING-MANIFEST-support.md](../renderer/docs/PORTING-MANIFEST-support.md) §5-§6 and
  [COMMAND.md](../renderer/docs/COMMAND.md) with [DEVICE.md](../renderer/docs/DEVICE.md).
- **Then W6/W7** in wave order: integrate/parity/fix, then cutover and delete the C++ reference; each wave has a row in
  [PORTING-MANIFEST.md](../renderer/docs/PORTING-MANIFEST.md) and an acceptance test.
- **Gates, not adjectives**: unit tier is the inner loop (~10 s); GPU/client tiers are serialized through
  the factory lease; serious gates are a differential C++/Rust capture, the 10-minute soak and the ABI
  export diff. Product framing and the full plan: [PRODUCT.md](PRODUCT.md) §7, §9.

Evidence rule: measured numbers name their artifact; quoted numbers name the dated report. Do not edit
`java-mod/` or the tagged C++ tree without an explicit task.
