# AMD Redstone / FidelityFX SDK 2.4 feature audit — 2026-12-20

Read-only audit completed against repository root `mc-redstone-dx12`, HEAD
`8c31d025be67da8769006d5a7955a08e1f5c911b`, plus the uncommitted working-tree changes present at
audit time. No client was launched, no lease was acquired, no GPU tests were run, and no process was
killed by the auditor. During the audit another actor modified `renderer/crates/ffx/src/motion.rs`
and `renderer/crates/native/src/state.rs` in the shared worktree (added
`MotionStage::RayRegen` and passed the motion reset into both single-signal and four-signal RR).
The findings reflect that current working tree and identify where that patch only partially fixes a
gap.

Repository-reported measurements quoted below were not rerun by this audit.

## Summary

The four AMD Redstone features are the complete Redstone set in scope:

- FSR Upscaling **4.1.2**
- FSR Frame Generation **4.0.2**
- FSR Ray Regeneration **1.2.1**
- FSR Radiance Caching / NRC **0.9.0**

No fifth Redstone provider is integrated. The custom RT sun mask, hand denoiser, RTGI/radiance
pass, sky and water-reflection passes are not Redstone features. Legacy Hybrid Shadows is not part
of SDK 2.4 and is correctly not ported as one.

All four features have real FFX provider plumbing, but none is complete:

- **FSR4 is partial.** Core guarded context creation, dispatch, capture inputs, output ring,
  recreate/fallback and blit handoff are implemented. Tuning API, resource requirements, sharpness,
  HDR/PQ input flags, real frame delta, mip bias, optional reactive/transparency masks and
  validation are incomplete or absent.
- **Ray Regeneration is partial.** Both the single-signal hybrid route and the four-signal
  path-trace route dispatch through FSR RR 1.2.1. The single-signal route still sends
  first-bounce-albedo-modulated radiance by default, and the four-signal route both bakes
  first-bounce albedo into its signals and never re-applies albedo after denoising. The
  path-trace route also receives raster-derived guides rather than path-trace primary-hit guides.
  Provider key-value defaults/tuning, debug views and validation coverage are absent; the
  path-trace RR context has reset/recreate/lifetime gaps.
- **Frame Generation is largely implemented but not fully contract-complete.** ForHwnd FI
  swapchain, versioned contexts, Configure + PrepareV2, interpolation callback, present-callback
  HUD, self-tested shadow ring and quiesce teardown are live. The advertised `fg_interp_gate_px`
  motion gate is a no-op, synthetic captures still enable interpolation, HDR peak is a hard floor,
  tearing/presentation telemetry is incomplete, and several provider config/query features are
  unused.
- **NRC is live in the hybrid route but disconnected from the path-trace route.** It trains and
  composites its own grid/samples in hybrid, not the path tracer's indirect signal. When
  `rt_path_trace=1` succeeds, Java returns before NRC is called, so `rt_nrc=1` does no NRC
  work in the path-traced frame while settings/docs still imply it is on. The detached worker
  still has a shutdown leak and lacks global context serialization.

**Repository-reported evidence (not independently rerun):** the 2026-12-20 path-trace smoke passed
10/10 at 107.3 fps; single-run 1440p rows were hybrid all-on 123.6 fps vs maskless path-trace
all-on 125.5 fps; a four-signal RR dispatch was observed at 1.31 ms first and 0.07 ms steady; the
first-bounce RR albedo/guide issue remains open (`docs/STATUS.md:11-19`,
`docs/RT-RESUME-2026-12-20.md:94-106,141-145`). These prove wiring/throughput smoke, not visual
correctness.

## Findings

### F-001 — Scope and version truth

The Redstone family is exactly four features: FSR Upscaling 4.1.2, FSR Frame Generation 4.0.2,
FSR Ray Regeneration 1.2.1, and FSR Radiance Caching/NRC 0.9.0
(`docs/SHOWROOM-AMD-REDSTONE.md:114-119`; GPUOpen Redstone developer page). No fifth Redstone
provider exists in this repo. `renderer/crates/ffx/src/api.rs:74,383,677,756-758` matches the pinned
FidelityFX SDK v2.4 headers (`GPUOpen-LibrariesAndSDKs/FidelityFX-SDK@7539ae8b6568ad29ed78a753404351daf3b5cca7`);
`loader.rs:72-129` loads the loader plus four effect providers.

### F-002 — Exact provider-call inventory (static)

- **FSR4:** `ffxQuery(GetVersions)`, `ffxQuery(GetProviderVersion)`, `ffxCreateContext` (Upscale
  4.1.2 + backend), `ffxDispatch` (Upscale), `ffxDestroyContext`
  (`loader.rs:651-715`; `upscale.rs:535-623`). No `ffxConfigure`, no GPU-memory, resource-
  requirements or jitter queries.
- **Ray Regeneration:** global-debug `ffxConfigure`, `ffxQuery(GetVersions/GetProviderVersion)`,
  `ffxCreateContext` (Denoiser 1.2.1), `ffxDispatch` (common + one or four signal descriptors),
  `ffxDestroyContext` (`rayregen.rs:657-707,712-817,919-1018,1086-1271`).
- **Frame Generation:** `ffxQuery(GetVersions)` for both FrameGeneration and
  FrameGenerationSwapchain effects, provider query, ForHwnd swapchain create (4.0.0) + FG create
  (4.0.2), `ffxConfigure` each frame, `ffxDispatch(PrepareV2)` each frame, interpolation-texture
  `ffxQuery`, frame-generation callback dispatch, `ffxDispatch(WaitForPresents)` on teardown, and
  two destroys (`framegen.rs:1306-1501,1570-1750,1803-1946,2305-2345`).
- **Radiance Caching:** global-debug `ffxConfigure`, `GetVersions/GetProviderVersion`,
  `ffxCreateContext` 0.9.0, `ffxDispatch`, `ffxDestroyContext`
  (`radiance_cache.rs:789-823,952-1008,4195-4229`).

### F-003 — FSR4 implemented core

Real guarded context creation with version/backend chain, `ffxQuery` provider discovery, three-slot
output ring, capture depth + pixel-space motion vectors, device-idle-before-recreate, fail-soft
bilinear fallback, and blit/present handoff are implemented (`loader.rs:651-715`;
`upscale.rs:451-532`; `renderer/crates/native/src/state.rs:215-566`).

Default create flags are `AUTO_EXPOSURE|DEPTH_INVERTED|NON_LINEAR_COLORSPACE` for the RGBA8 world
target; floating point or an env override selects HDR (`upscale.rs:104-126`).
`Dx12Backend.pushFsr4Config` maps `render_scale` to quality ordinal 0..4 (`Dx12Backend.java:297-309`),
but `Fsr4Runtime::set_config` accepts only enabled+quality and logs quality as display-only
(`upscale.rs:325-346`); FSR selects its actual mode from explicit render/upscale sizes. The slider
range 50..100 makes NativeAA, Quality, Balanced and Performance reachable; UltraPerformance (3.0x)
is unreachable. Note the backlog shorthand “Balanced/50%” is inaccurate: SDK 2.4 defines Balanced
as 1.7x (~59% linear scale) and Performance as 2.0x (50%).

### F-004 — FSR4 tuning and input-contract gaps

- `Fsr4Config.enable_sharpening=false` and `sharpness=0.0` have no setter and are never changed by
  Java/native configuration (`upscale.rs:52-67,599-600`).
- The visible `upscale_mode`/`upscale_sharpness` controls feed `dx12SetUpscaleParams` CAS, which
  the FSR4 path explicitly bypasses (`Dx12VideoSettingsScreen.java:214-231`;
  `Dx12Backend.java:247-250`; native `state.rs:2844-2865`; FSR4 skip at `state.rs:480-483`). Thus
  the Sharpness control is not an FSR4 sharpness control.
- FSR4 4.1.2 adds five `FFX_API_CONFIGURE_UPSCALE_KEYVALUE` keys (velocity factor, reactiveness
  scale, shading-change scale, accumulation-per-frame, min-disocclusion accumulation) and query
  descriptors for resource requirements, jitter and GPU memory (SDK header
  `upscalers/include/ffx_upscale.h`). None are declared or called in `api.rs`.
- `frame_time_delta` is fixed at 16.667 ms (`upscale.rs:601-602`) even though the SDK says it is
  used by auto-exposure temporal weighting.
- `flags` at dispatch is always 0 (`upscale.rs:609`), so the optional sRGB/PQ non-linear dispatch
  flags are never sent.
- Exposure, reactive and transparency/composition resources are always null
  (`upscale.rs:575-577,613-615`). Reactive/transparency are optional for FSR4, but their absence
  should be quantified for alpha/particle ghosting rather than assumed irrelevant.
- No FSR4 mip bias is implemented anywhere; the SDK recommends
  `log2(render/display)-1` (Quality -1.58, Balanced -1.76, Performance -2.0).
- HDR on the surface is applied only in the post-FSR blit (`state.rs:433-518`); FSR4 operates on
  the RGBA8 SDR world target, and `choose_create_flags` decides HDR from format/env, not the actual
  surface (`upscale.rs:104-126`; `state.rs:330-336`). “HDR10 + FSR4” is not an HDR FSR4 input path.

### F-005 — FSR4 jitter and capture

Java uses a hand-rolled unbounded Halton(2,3) sequence in [-0.5,0.5] and resets history on
level/size change, >=32-block teleport, or >~75-degree turn
(`DlssFrameCapture.java:126-176,185-225`). It does not use
`ffxQueryDescUpscaleGetJitterPhaseCount/GetJitterOffset`, so quality-specific phase lengths
(18/23/32/72 per SDK docs) are not followed. Capture applies projection jitter; `fsr4_blit_path`
sends negative-signed jitter by default and pixel-space MV scale 1.0 (`upscale.rs:546-590`). When
only depth is available, native synthesizes zero MVs and passes `reset=true`
(`state.rs:263-336,401-402`); that is fail-soft but yields a temporal reset every such frame. No
measured evidence here proves the jitter sign/sequence is wrong; it is a validation gap, not a
confirmed artifact cause.

### F-006 — Ray Regeneration single-signal route: implemented but contract-violating default

Two live contracts exist:

1. Legacy dominant-light visibility: depth-derived normals, constant roughness 0.7, constant raw
   diffuse/specular albedo 0.25/0.04, penumbra dither.
2. Shared G-buffer `DIRECT_DIFFUSE` radiance route: a hand-written prepare/resolve pair around the
   provider.

Evidence: `rayregen.rs:104-116,211-224,3247-3425,3468-3655`.

The G-buffer route actually sends `albedo * N.L * visibility` radiance, then divides the denoised
signal back to visibility. By default that carries first-bounce albedo, contrary to AMD FSR RR
1.2.1 §5.1.1; only env `DX12_RT_COMPOSITE=1` selects the albedo-free model
(`rr_gbuffer_prepare.hlsl:56-73`; `rr_gbuffer_resolve.hlsl:37-79`). That env switch is not a
config/UI key.

G-buffer guides are raster-derived: depth-derived normals, fixed roughness 0.70 (water 0.05),
material alpha written as raw water id 2.0 unless the opt-in is set, specular albedo synthesized as
`0.04*(1-0.5*roughness)` (`rt_gbuffer.hlsl:267-280,378-381`). AMD supports material types 0..3 and
expects normalized materialType/3 (`denoising.md` §5.4); raw 2.0 is outside that convention. This
is a real contract mismatch, not merely approximation.

### F-007 — RR four-signal/path trace: P0 first-bounce albedo and reapply failure

A separate context is created with
`DIRECT_DIFFUSE|DIRECT_SPECULAR|INDIRECT_DIFFUSE|INDIRECT_SPECULAR`, and all four signal
descriptors are chained correctly; native writes denoised RGBA16F outputs back over the caller's
four targets (`rayregen.rs:1086-1320,2344-2347`; `state.rs:3742-3990`).

However the path tracer bakes first-bounce albedo into direct diffuse (`AddDirect`: `albedo * …`)
and includes albedo in the first continuation throughput (`rt_path_trace.hlsl:515-550,755-879`),
while the post-RR preview never re-applies albedo: it sums `dd+id` and `ds+is` and turns their
luminance into a gain/tint/highlight over the 8-bit raster carrier
(`Dx12PathTracePass.java:71-125`). That is the opposite of AMD §5.1.1 (signals albedo-free;
diffuse/specular albedo passed separately; multiply denoised output by decoded albedo afterward).

It also feeds raster guides to RR: normals/roughness/material/specular albedo describe the raster
surface, while the four signals come from path-traced hits/materials (`state.rs:3855-3924`;
`rt_gbuffer.hlsl:267-381`; `rt_path_trace.hlsl:214-273,774-779`). With `DX12_RT_COMPOSITE` off,
water's material value is 2.0 and only water/foliage are distinguished at all.

### F-008 — RR provider defaults, keys, debug view and validation are not used

`ConfigureDescDenoiserKeyValue` and `QueryDescDenoiserGetDefaultKeyValue` exist only as `repr(C)`
declarations/constants (`api.rs:633-651`); there are zero calls to either. None of the seven SDK 2.4
keys (cross-bilateral normal strength, stability bias, max radiance, radiance-clip std K, Gaussian
relaxation, disocclusion threshold, debug-view depth bounds) is queried or applied, and defaults
are not logged. The runtime hard-codes application inputs instead: angular radius 0.00465 rad,
penumbra 2.5 px, diffuse/specular albedo 0.25/0.04, linear depth bounds 0.05..2048, synthesis
roughness 0.7 (`rayregen.rs:104-116,211-224,919-1013`).

Only `DX12_RT_DENOISE_VALIDATE=1` adds provider debugging+validation create flags; there is no
debug-view dispatch, GPU-memory query, provider validation of guide formats beyond
depth-aspect/2D/known-format checks, or per-key config surface (`rayregen.rs:1397-1441`; `api.rs`
has only debug-view constants, no descriptor wrapper).

### F-009 — RR history/reset/lifetime gaps (including concurrent patch)

Before the concurrent patch, the shared motion policy had four stages and no RayRegen stage. The
current working tree adds `MotionStage::RayRegen` (`motion.rs:35-67`) and consumes it in both
single-signal and four-signal dispatch (`state.rs:2310,2421,3787,3924`).

Still broken for path-trace RR:

- `dlss_reset` resets capture, FSR4, FrameGen and `self.rayregen`, but never
  `self.rayregen_path_trace` (`state.rs:3242-3253`); there is no `rayregen_path_trace.reset()` or
  `.shutdown()` call anywhere.
- On a render-size increase, `dispatch_path_trace` returns `ContextRecreateRequired`
  (`rayregen.rs:1097`), but native only logs “RR skipped; raw preview kept” and never waits idle,
  shuts down or recreates (`state.rs:3926-3978`), so four-signal RR can be permanently disabled
  after a resolution change.
- On shrink or toggle-off/on, stale history is reused.
- The path-trace RR runtime bypasses `config.enabled` entirely and reports its default disabled
  config in status.

### F-010 — Frame Generation implemented core

The real provider path is live:

- ForHwnd FI swapchain (`framegen.rs:1306-1501`)
- versioned contexts (`framegen.rs:1570-1750`)
- per-frame Configure + PrepareV2 with real QPC frame delta clamped 0.5..250 ms, 1-unit frame IDs,
  reset ring (`framegen.rs:1759-1991`)
- interpolation callback (`framegen.rs:711-824`)
- present-callback HUD, 4-slot HUD shadow ring with self-test arm (`fg_hud.rs:1-25`;
  `state.rs:1748-1888`)
- documented quiesce order (`framegen.rs:2100-2345`)

The module header saying live HUD draw is not wired (`framegen.rs:29-31`) is stale; `fg_hud.rs`
and `state.rs:7582-7593` show it is live, with the `ui`-resource route explicitly falling back with
an honest log (`state.rs:1748-1762`). Present-callback HUD is skipped from the pre-interpolation
blit when armed, so HUD is not fed to interpolation; resource transitions and PQ/SDR variants exist.

### F-011 — Frame Generation motion gate is a no-op; telemetry/pacing gaps

- `interp_gate_px` is computed only by setter/getter and printed in `stats_line`;
  `prepare` never calls it (`framegen.rs:140-149,1209-1234,2090`; grep finds no other consumer).
- `enable_interpolation = have_capture && callbacks_ready` only (`framegen.rs:1803-1812`), and
  `has_capture` checks depth/MV/render size but not `synthetic_mv` (`framegen.rs:540-546`). A
  depth-only capture therefore has real texture handles, zero MVs, reset=true and still enables
  interpolation.
- The UI claims the gate stops generation immediately (`en_us.json:80-81`;
  `Dx12SettingsScreen.java:181-188`) — false.
- Pacing/presentation: `SwapChainRequest` defaults to BufferCount 4, Scaling STRETCH, Flags 0
  (`framegen.rs:325-357`); FFX's external swapchain is adopted with `allow_tearing=false`
  (`gpu/src/swapchain.rs:1067-1082`), and `FramegenSwapChain::present(sync_interval)` always sends
  flags 0 (`framegen.rs:462-467`), so no ALLOW_TEARING path exists.
- `presented` is only `rendered + callback dispatch successes`; `rendered` increments after
  Configure before Prepare success; `app_presents` increments after `surface.present` even for
  Skipped/Failed outcomes (`framegen.rs:1127-1137,1870-1882,1998-2001`; `state.rs:7405-7431`).
  It is not a verified scanout/PresentMon count.
- HDR uses a hard floor `max(paperWhite,1000)` nits instead of the detected panel peak
  (`state.rs:603-614`).
- No `ffxConfigure` key-value config (debug view/flow scale), GPU-memory query, distortion-field
  registration/linked descriptor, or global-debug callback for FG was found;
  `DX12_FG_DEBUG_FLAGS` env can set PrepareV2 debug flags only.

### F-012 — NRC is real in hybrid, disconnected in path trace

The five stride-contracted buffers, seven custom compute entries, provider inference, optional
training, reset/learning-rate override, readback diagnostics and hybrid composite are implemented
(`radiance_cache.rs:399-489,3949-4302`; `nrc_gi.hlsl:22-50`; Java
`Dx12RtShadowDriver.java:1122-1146`).

Training/LR: default training 2048 samples every frame plus 256 holdout, `res_div=2`, default
learning_rate 0.002. Because LR>0 the code always sets `OVERRIDE_LEARNING_RATE`
(`radiance_cache.rs:258-290,4096-4105,4204-4222`), so the provider's own default LR is never used.
The NRC network sees depth-derived normals, constant albedo 0.6 and roughness 0.9; its rays are its
own `NrcEmitGrid/NrcTraceSamples` path (2 diffuse bounces, sun/sky), not the path tracer's signals
(`nrc_gi.hlsl:484-717`; Java comments `Dx12RtShadowDriver.java:2293-2311`).

On a successful `rt_path_trace=1` frame, `execute` returns immediately after `tryPathTrace`
(`Dx12RtShadowDriver.java:1047-1053`), before `pollNrcLive/tryNrc` at `1117-1127`: NRC does zero
dispatch/training/consumption while `rt_nrc=1`, and docs/UI still imply all Redstone is on. There
is no bridge from path indirect diffuse into NRC targets or from NRC prediction into the path
pass; `docs/STATUS.md:260-266` confirms this is an explicit unimplemented bridge.

### F-013 — NRC worker lifecycle and concurrency residual

Context creation still runs on a detached `nrc-prewarm` worker (`radiance_cache.rs:825-886`).
`shutdown` joins/reaps only if the worker `is_finished()`; otherwise it drops the receiver and
explicitly lets the worker's completed context be discarded/leaked (`radiance_cache.rs:1213-1227`).
There is no process-wide create/destroy serialization across FSR4/FG/RR/NRC. This is prior-art
F5 still present. NRC config changes after initialization also do not auto-recreate the provider
context when capacities change; `nrc_ensure` returns false/logs `ContextRecreateRequired` and Java
latches `nrcFailed` (`state.rs:2507-2548`; `radiance_cache.rs:1032-1048`).

### F-014 — UI/config/status truth defects

- `Dx12Config` still exposes `upscale_mode`, `upscale_sharpness`, `frame_gen`, `frame_gen_strength`
  and Video Settings still shows them (`Dx12Config.java:173-184`;
  `Dx12VideoSettingsScreen.java:203-249`). Under shipped FSR4 they only affect/record the fallback
  CAS or a legacy no-GPU-effect path (`state.rs:2844-2865`; `framegen.rs:1236-1248`).
- `fg_interp_gate_px` UI says immediate but is a no-op.
- No GUI calls `dx12GetFsr4Status`, `dx12GetAmdFgStatus`, `dx12RtDenoiseStatus` or
  `dx12NrcStatus`; only backend wrappers/native logs exist (`Dx12Backend.java:280-289,391-397`;
  grep of `gui/` found none).
- No UI control exists for `rt_path_trace` (config/bench only), no FSR4 enable or
  sharpness/quality-mode control, and the RR penumbra toggle applies only to the legacy/
  single-signal path — `rayregen_path_trace` never calls `set_config`
  (`rayregen.rs:581-615`; native `state.rs:2182-2183`).
- Several documented NRC knobs (`nrc_train_samples`, holdout, albedo/roughness, LR half-life/
  floor, reset thresholds) are loaded from properties but absent from GUI; hidden `nrc_live` only
  polls a subset.
- `ProductSupportText.MOD_DESCRIPTION` unconditionally advertises all four Redstone features
  (`ProductSupportText.java:25-31`) without the path-trace NRC-off caveat.

### F-015 — Documentation drift

`docs/SHOWROOM-AMD-REDSTONE.md` contradicts itself:

- Lines 3-5 say no client/GPU run was made and lines 11-13 say the ultimate key is not
  wired/refused, while lines 414-445 say it is wired and runnable and lines 593-604 describe live
  four-signal consumption.
- Lines 149-152 still say “no four-signal AMD RR consumption”, directly contradicted by the code
  and lines 593-604.

`STATUS.md:11-19,141-146,260-266` is the more honest current state. `framegen.rs:29-31` still
claims the HUD callback is not wired, and `lib.rs:29-31` says motion policy feeds only Radiance
Caching; both stale.

### F-016 — Hypotheses versus measured facts

The static findings above are directly read from code. A credible hypothesis for the moving-camera
ghost trails is that four-signal RR is fed albedo-modulated, raster-guide-mismatched signals and
lacks provider tuning, compounded by FSR4's null reactive/transparency masks, custom jitter and
fixed frame time. However, `Dx12PathTracePass.historyContinuous` requires exact camera-position/
basis/tanHalf equality and resets the preview history on any camera change
(`Dx12PathTracePass.java:298-330,500-559`), so the path-preview history itself is not active during
a moving-camera pan. Isolate RR versus FSR4 with paired ablations before attributing the artifact.
No runtime experiment was permitted or run by this audit.

## Work items

### F-010-A — FSR4 4.1.2 real tuning API: key-value config, query defaults, sharpening/RCAS

- **Priority:** P1
- **Files:** `renderer/crates/ffx/src/api.rs`, `renderer/crates/ffx/src/upscale.rs`,
  `renderer/crates/ffx/src/loader.rs`, `renderer/crates/native/src/state.rs`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Backend.java`,
  `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12VideoSettingsScreen.java`
- **Change:** Declare/call `ffxConfigureDescUpscaleKeyValue` (desc type 0x010007) for the five SDK
  keys; query/log present resource requirements and GPU memory; expose a real FSR4 sharpness
  enable/value (keeping quality as an explicit size-derived label) and route the existing
  Sharpness control to FSR4 when active, not only fallback CAS. Remove or relabel CAS as
  fallback-only.
- **Acceptance:** Fake-loader unit test proves each non-default key calls ffxConfigure; GPU probe
  logs GetDefaultKey or Configure return OK; changing FSR4 sharpness 0→1 changes edge energy on a
  fixed capture with mechanism log and no provider validation errors; UI control persistence test.
- **Risk:** Provider may not support every key/driver; treat unsupported keys as explicit logged
  status, not silent success.

### F-010-B — FSR4 input contract: real frame time, HDR/PQ dispatch flags, mip bias, masks/jitter validation

- **Priority:** P1
- **Files:** `renderer/crates/ffx/src/upscale.rs`, `renderer/crates/ffx/src/capture.rs`,
  `renderer/crates/native/src/state.rs`, `java-mod/src/main/java/com/xgdt/dx12/dx12/DlssFrameCapture.java`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuSurface.java`
- **Change:** Carry measured `frame_time_delta` into `UpscaleInputs`; set dispatch sRGB/PQ
  non-linear flags from actual input, derive HIGH_DYNAMIC_RANGE from real surface/input not env
  alone; implement SDK-recommended mip bias `log2(render/display)-1`; query resource requirements
  and optionally supply exposure/reactive/transparency masks; add real jitter-phase/jitter-offset
  validation or use FFX queries; keep explicit reset policy for synthetic captures.
- **Acceptance:** Logs show dt tracks measured fps; resource-requirements query logged; HDR
  capture test sees PQ flag; fixed-pose/texture-detail and moving-alpha scenes show improvement
  vs A/A floor; 0 validation errors.
- **Risk:** Reactive/transparency passes add GPU cost and may change default look; owner-gate
  defaults.

### F-011-A — FSR RR 1.2.1 four-signal path-trace albedo contract and re-modulation

- **Priority:** P0
- **Files:** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`,
  `renderer/crates/ffx/src/rayregen.rs`, `renderer/crates/native/src/state.rs`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`
- **Change:** Emit first-bounce-albedo-free direct diffuse/specular and
  first-bounce-albedo-free indirect signals (subsequent bounce albedo retained); pass decoded
  diffuseAlbedo/specularAlbedo as guides; after denoising multiply outputs by the decoded albedo
  before combining. Do not use the preview's luminance-as-gain approximation as the final composite
  for RR outputs.
- **Acceptance:** CPU/HLSL fixture with constant albedo (e.g. 0.5) proves signal is half and
  post-multiply restores energy; four-signal dispatch log/reset proof; fixed-pose image A/B shows
  no double-count pale/saturation bias vs raw-signal reference; no validation errors.
- **Risk:** Splitting albedo through water/glass/emission changes energy calibration; needs
  reference/unit tests before tuning.

### F-011-B — Path-trace RR primary-hit guide set and normalized material IDs

- **Priority:** P0
- **Files:** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`,
  `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl`, `renderer/crates/rt/src/gbuffer.rs`,
  `renderer/crates/native/src/state.rs`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`
- **Change:** Either feed RR guides produced from the path tracer's primary hit (geometric/tangent
  normal, per-hit roughness, material type normalized 0..1, true specular albedo/BRDF estimate,
  motion/depth aligned to the same hit), or disable four-signal RR when those guides are
  unavailable. Normalize G-buffer material IDs regardless of `DX12_RT_COMPOSITE` and stop reusing
  raster guides for path-trace signals.
- **Acceptance:** Known-material fixture asserts octa-normal error, roughness and material type
  in [0,1] (water 2/3 etc.) at primary hits; path-trace RR dispatch still emits 4 signals; moving-
  camera A/B above A/A floor; image no ghosting.
- **Risk:** Requires true hit material/geometry work (P-020/P-021); interim honest disable may
  reduce quality but avoids false claim.

### F-011-C — Ray Regeneration provider defaults, key-value tuning and debug view

- **Priority:** P1
- **Files:** `renderer/crates/ffx/src/api.rs`, `renderer/crates/ffx/src/loader.rs`,
  `renderer/crates/ffx/src/rayregen.rs`, `renderer/crates/native/src/state.rs`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12SettingsScreen.java`
- **Change:** Add safe wrappers for `ffxConfigureDescDenoiserKeyValue` and
  `ffxQueryDescDenoiserGetDefaultKeyValue`; after context creation query/log all seven defaults;
  expose selected stability/clip/disocclusion/normal-strength/bounds overrides through config; add
  debug-view descriptor or explicitly document/expose validation-only mode.
- **Acceptance:** Fake-loader test observes seven default queries and configured calls; GPU log
  shows defaults for both 1- and 4-signal contexts; DX12_RT_DENOISE_VALIDATE=1 reports zero
  provider warnings; tuning A/B produces mechanism evidence.
- **Risk:** Defaults can vary by provider/driver; cache queried values rather than hard-coding
  observed numbers.

### F-011-D — Path-trace RR lifecycle: reset on cuts/toggles, recreate after resolution change, shutdown

- **Priority:** P1
- **Files:** `renderer/crates/native/src/state.rs`, `renderer/crates/ffx/src/rayregen.rs`,
  `renderer/crates/ffx/src/motion.rs`
- **Change:** Keep the concurrent `MotionStage::RayRegen` reset patch; additionally reset
  `rayregen_path_trace` in `dlss_reset` and on `rt_path_trace` off/on, tear it down with GPU idle
  when the render size exceeds its context or signal state changes, recreate/retry, and destroy it
  on session teardown. Make path-trace RR status/config explicit.
- **Acceptance:** Resize after prewarm logs old→new RR context and path-trace dispatch frame=0
  reset=1; toggle off/on resets; repeated grow/shrink never sticks on ContextRecreateRequired;
  zero validation errors; path trace disabled has no RR dispatch.
- **Risk:** wait_idle on resize can hitch; only wait at real context changes.

### F-012-A — Implement FG motion gate and disable interpolation on synthetic/unsafe captures

- **Priority:** P1
- **Files:** `renderer/crates/ffx/src/framegen.rs`, `renderer/crates/ffx/src/motion.rs`,
  `renderer/crates/native/src/state.rs`, `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12SettingsScreen.java`
- **Change:** Use per-frame camera displacement estimate to compare against `interp_gate_px`
  before enabling `frameGenerationEnabled` (with hysteresis/cooldown), consume a
  `MotionStage::FrameGen` reset on cuts, and require a real (non-synthetic) capture with non-zero
  render size. Either make the UI/config gate work or remove it.
- **Acceptance:** Unit/CPU tests prove threshold crossing disables generation and synthetic
  capture yields interpolating=false; in-world motion A/B logs gate state and generated-frame
  delta; no stale generated frames during resets.
- **Risk:** Threshold units/tuning could cause oscillation at boundary; hysteresis required.

### F-012-B — FG presentation/pacing telemetry and remaining provider features

- **Priority:** P2
- **Files:** `renderer/crates/ffx/src/api.rs`, `renderer/crates/ffx/src/framegen.rs`,
  `renderer/crates/native/src/state.rs`, `renderer/crates/native/src/fg_hud.rs`,
  `renderer/crates/gpu/src/surface.rs`, `renderer/crates/gpu/src/swapchain.rs`
- **Change:** Count rendered only after PrepareV2 succeeds and presented only from successful
  actual presents/DXGI/PresentMon where possible; query/report GPU memory and key-value debug
  settings; propagate global debug callback; use detected panel peak for HDR minMaxLuminance;
  decide tearing/immediate support explicitly (currently no ALLOW_TEARING); keep UIRegister route
  hidden or implement it; document distortion-field unsupported.
- **Acceptance:** PresentMon or DXGI frame stats reconcile with rendered/generated/presented
  counters across SDR/HDR, async on/off, skipped presents, resize; resize-after-3-presents
  validation 0 #921; HDR PQ callback test.
- **Risk:** Changing present flags affects pacing/tearing and owner-visible defaults;
  telemetry-only changes first.

### F-013-A — NRC: integrate with path-trace indirect signal or explicitly gate off/report it

- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`,
  `renderer/crates/ffx/src/radiance_cache.rs`, `renderer/crates/shaders/hlsl/nrc_gi.hlsl`,
  `renderer/crates/native/src/state.rs`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12SettingsScreen.java`
- **Change:** Immediate honest state: when `rt_path_trace=1` succeeds, report `rt_nrc=1` as
  effective-off and do not advertise NRC; disable/mark NRC controls accordingly. Longer term:
  bridge path-traced indirect samples into NRC inference/training buffers and consume predictions
  in the path composite, with frame ordering/fences and validation. Remove the old private-grid
  training path from the path-trace route.
- **Acceptance:** Path-trace launch diag states NRC effective=off and zero NRC dispatch while
  `rt_nrc=1` (or integration shows NRC training samples derived from path indirect signal with
  A/B gain); `rt_nrc` ablation changes nothing silently; status/UI match log.
- **Risk:** Full bridge is a significant renderer change; honest gating is low-risk and should
  land first.

### F-013-B — NRC context ownership, shutdown-reap and global context lock

- **Priority:** P1
- **Files:** `renderer/crates/ffx/src/radiance_cache.rs`, `renderer/crates/ffx/src/loader.rs`
- **Change:** Either create NRC synchronously during init/prewarm or retain/join the worker and
  destroy any late context on shutdown; add a process-wide serialization primitive for
  ffxCreateContext/ffxDestroyContext across effects; handle capacity-changing config changes by
  deliberate shutdown+recreate rather than latching failure.
- **Acceptance:** Stress test shutdown-before-create-finishes destroys the late context exactly
  once/no leak; concurrent context lifecycle under debug layer produces no races/hangs; resize/
  config change recovers.
- **Risk:** Synchronous create costs ~20 s startup; prewarm at device init avoids first-frame
  hitch.

### F-014-A — Redstone settings/UI/status truth pass

- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12SettingsScreen.java`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/Dx12VideoSettingsScreen.java`,
  `java-mod/src/main/java/com/xgdt/dx12/gui/ProductSupportText.java`,
  `java-mod/src/main/resources/assets/redstonerender/lang/en_us.json`,
  `java-mod/src/main/resources/assets/redstonerender/lang/zh_cn.json`,
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Backend.java`
- **Change:** Wire every visible FSR/RR/NRC/FG control to a real consumer, persist/read it, and
  show actual provider status; relabel/remove dead shipped-path CAS, legacy frame_gen and no-op
  motion gate; expose actual FSR4 quality/sharpness and opt-in path-trace state if owner approves;
  make NRC effective-off in path trace explicit; correct tooltips (RR applies to radiance/four-
  signal, not only visibility mask; penumbra only legacy/single-signal). Add status lines from
  native providers to GUI.
- **Acceptance:** UI/unit test asserts every control changes native state; grep/check has no
  advertised key without consumer; status reports ready/fallback/off for each provider in
  settings; user-facing strings and screenshots reviewed.
- **Risk:** Shipped defaults are owner-gated; do not change them silently.

### F-014-B — Documentation truth sync for Redstone feature status

- **Priority:** P2
- **Files:** `docs/SHOWROOM-AMD-REDSTONE.md`, `docs/STATUS.md`,
  `renderer/crates/ffx/src/framegen.rs`, `renderer/crates/ffx/src/lib.rs`,
  `renderer/crates/ffx/src/rayregen.rs`
- **Change:** Remove stale contradictions (no-run/not-wired vs runnable; no four-signal RR
  consumption vs implemented; HUD not wired vs live) and document per-mode effective status: NRC
  skipped in successful path trace, RR contract/guide gaps, FSR4 tuning gaps, FG gate/telemetry.
  Keep measured facts separated from hypotheses.
- **Acceptance:** Docs grep/manual review shows one current truth table matching code; stale
  strings absent; feature matrix lists implemented/partial/stub and acceptance evidence.
- **Risk:** Low technical risk; documentation must be owner-reviewed for shipped claims.

## Quick wins

- Remove or relabel the no-op `fg_interp_gate_px` UI/log claim until the motion gate is wired; also
  hide/relabel legacy `frame_gen`, `frame_gen_strength`, `upscale_mode`, and CAS Sharpness when
  FSR4 is active.
- Add `nrc effective=off:path-trace-owned` (and dim/disable NRC controls) when `rt_path_trace=1`
  succeeds so `rt_nrc=1` stops being a silent no-op in the path-traced frame.
- Pass the measured frame delta (capture/QPC) to FSR4 instead of 16.667 ms, and set the matching
  dispatch non-linear sRGB/PQ flag.
- Query and log the seven RR provider default keys once per context—even before exposing
  tuning—so hard-coded application choices are distinguishable from provider defaults.
- Fix the stale Frame Generation module doc and the contradictory SHOWROOM statements; add a
  single per-feature effective-status table to STATUS.
- Disable interpolation when `capture.synthetic_mv` is true (zero-MV capture); this is a small
  correctness gate before full motion gating.
- Add path-trace RR reset/shutdown on `dlss_reset` and on `rt_path_trace` toggle, and recreate on
  render-size growth; retain the concurrent `MotionStage::RayRegen` patch already present in the
  worktree.
- Normalize RR material IDs (no raw 2.0 water value) and gate four-signal RR off until the
  albedo-free signal/guide contract is implemented.
