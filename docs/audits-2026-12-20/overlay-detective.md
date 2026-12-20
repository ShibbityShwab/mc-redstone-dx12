# Overlay detective — live path-trace ghosting and pale-sky audit

**Date:** 2026-12-20
**Audited commit:** `8c31d02`
**Scope:** read-only diagnosis of `rt_path_trace=1` on the Redstone Renderer (RX 9070 XT, Minecraft 26.4).
**Artifact:** `docs/evidence/overlay-ghosting-20261220.webp` (1680×965) and the related still
`docs/evidence/final-live-path-trace-20261220.webp`.

> Working-tree note: during this audit another worker added uncommitted changes to
> `renderer/crates/ffx/src/motion.rs` and `renderer/crates/native/src/state.rs` (a new
> `MotionStage::RayRegen` and `take_motion_reset` for RR). All line references below are for
> commit **8c31d02**, not that in-flight diff. I did not edit source, launch a client, take a
> lease, or touch the save. This report is the only file I wrote.

---

## 1. Summary

The screenshot contains **two independent defects** that should not be debugged as one:

1. **Pale/washed sky and washed shading are not Ray Regeneration ghosting.** They are the
   deterministic result of applying a second exposure + ACES + sRGB tone-map to a carrier that
   is already display-referred. The G-buffer carrier is `RGBA8_UNORM` sRGB output from the
   ordinary world pass. `TONEMAP_PS` decodes it, multiplies by 0.65, fits ACES and re-encodes
   it. Even zero-coverage sky pixels go through this.
   - Measured baseline sky: `[181, 209, 255]`.
   - Formula `LinearToSrgb(AcesFitted(SrgbToLinear([181,209,255]) * 0.65))`:
     `[176.9, 196.2, 217.4]`.
   - Artifact and still path-trace screenshot sky samples: `[177, 197, 217]` across large
     cloud-free regions.
   This is a measured match, not a hypothesis. The sky is untouched by RR (coverage is 0) and
   still turns pale. Terrain additionally receives diffuse gain (up to 1.55), tint, a constant
   linear ambient add and specular evidence **on top of an already-lit, already-tonemapped
   carrier** (`Dx12PathTracePass.java:96-125`).

2. **Directional ghost trails under camera motion are a native four-signal Ray Regeneration
   history/reprojection problem, dominated by broken guide inputs.** The most direct broken
   guide active in the artifact session is `motionVectors.z`: the default maskless G-buffer is
   feeding RR the legacy translation-column depth expression (`prev-depth=off`), which writes
   `prevDepth - curDepth` in mixed units/spaces. The artifact session's own guide readback
   reports `motion meanPx=0.00 maxPx=0.00 meanZ=-10.537` at a still pose. The path tracer also
   renders **unjittered and un-bobbed** primary rays while the raster depth, motion vectors,
   G-buffer guides and RR `jitterOffsets` come from the **jittered + view-bobbed** raster
   frame. Finally, the path-trace RR context has no history reset on `dx12DlssReset`, size
   changes below the context max, skipped frames, or motion-policy cuts (at commit 8c31d02).
   Those are exactly the inputs that decide whether history is reprojected, rejected, or
   dragged across the screen.

The Java preview history (`COMPOSITE_HISTORY_PS`, 0.65 history mix) is **not** a moving-trail
source: it is gated on exact camera position **and** exact camera basis equality
(`Dx12PathTracePass.java:298-312`) and is disabled whenever the camera moves. At a still pose it
hides single-frame RR noise; under motion it turns off and exposes the native RR/guide mismatch.

Three other suspects were checked and are **not** the cause of the signal path:

- Four-signal texture ordering/binding is consistent; there is no DD/ID/DS/IS swap (only a stale
  header comment).
- `NRC` and the hand denoiser do not run in a path-trace-owned frame (`Dx12RtShadowDriver.java:1047-1054`
  returns). A config value `rt_nrc=1` is stale work, not a contributor.
- `rr_gbuffer_prepare.hlsl` / `rr_gbuffer_resolve.hlsl` are only on the single-signal hybrid
  route; the four-signal path calls AMD RR directly with guides and signal textures, so the
  prepare/resolve albedo division is not in this artifact's call path.

A separate contract debt is still real and compounds the ghosting: the four path-trace signals
have **first-bounce diffuse albedo and specular F0 baked into them** instead of being
albedo-demodulated and re-applied after denoising (backlog R-002). Indirect alpha is hardcoded
to `1.0` for covered pixels instead of mean path hit distance. RR's edge-stopping/temporal
filter therefore operates on the wrong radiance distribution, and its G-buffer albedo/roughness
guides are raster-derived estimates from the vanilla-lit colour, not the path tracer's hit
materials. This is a correctness fix after the immediate history/guide defects.

---

## 2. Evidence base

### 2.1 Session actually captured the artifact

- Instance config at 19:51:18: `rt_path_trace=1`, `rt_denoise=1`, `rt_hand_denoise=1`, `rt_nrc=1`,
  `rt_shadows=1`, `rtx_lights=1`, `amd_fg=1`, `hdr=1`, `render_scale=67`.
- Artifact-session client log (`DX12-26.4-factory/.minecraft/logs/2026-12-20-7.log.gz`, 19:50:54–19:56:34):
  - `[rt-shadow] targets created 1715x964 colorFmt=RGBA8_UNORM ...`
  - `[rt-shadow] shared G-buffer enabled ... prev-depth=legacy(prevW+12)`
  - `[rt-shadow] first shared G-buffer frame ok: 1715x964 in=depth(REAL)+mv(REAL)+colour+no-mask(path-trace guides)`
  - `[rt-path-trace] Stage-B guided preview first dispatch ok: 1715x964 signals=4 lights=0 (four-signal path trace; denoised by native AMD RR when guides are ready)`
  - `[rt-path-trace] Stage-C linear-HDR preview history active: 1715x964 (camera-continuous, relative HDR clamp, 0.65 history mix)`
  - End-of-session status: `[rt-shadow] ok dispatches=3 composites=3 ... pathTrace=37153/37164`.
- Native diag `dll-diag.log` for the same session:
  - line 16898: `policy=[surface-class=off prev-depth=off rt-composite=off]`
  - line 16899: `[rt-path-trace] RTPSO ready ... (opt-in client path; rt_path_trace=1)`
  - line 17216: `[rt-denoise] path-trace 4-signal dispatch ok: 1715x964 signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular in/out=RGBA16F frame=0 reset=1 provider='FSR Ray Regeneration - 1.2.1' (0.99 ms, dispatches=1)`
  - repeated `... frame=N reset=0 ...` entries through `dispatches=37200` (e.g. lines 23764–23765).
  - periodic `gbuffer ok #22200: 1715x964 slot=2 depth=REAL motion=REAL water=absent class=OFF policy=[surface-class=off prev-depth=off]` (line 22562 in the artifact range).
  - line 17999 (artifact session, ~35 G-buffer frames after enable):
    `gbuffer guides slot=1 1715x964 frames=35 | albedo(INPUT) encMean=0.368 ... | linZ min=0.00 mean=11.10 max=154.05 sky=17.3% | motion meanPx=0.00 maxPx=0.00 meanZ=-10.537 | spec mean=0.158 | hit=0.0% | sun=( -0.000,1.000,-0.000) strength=0.85`
- There were **no** `[dx12-motion]` reset events in the artifact diagnostic line range (16800–23830),
  which is consistent with ordinary walking/panning below the hard-reset threshold. Do not
  expect the motion-reset patch alone to fix ordinary-motion trails.

### 2.2 Pixel measurement proving the sky tone-map defect

Sampled from the committed evidence images with Pillow:

| Image | Sample | RGB |
|---|---|---:|
| `docs/evidence/live-in-world-optimized-20261220.png` (hybrid baseline, clear sky) | (100,220), (150,180) | `[181, 209, 255]` |
| `docs/evidence/final-live-path-trace-20261220.webp` | (1500,250), (1600,300), (1550,460) | `[177, 197, 217]` |
| `docs/evidence/overlay-ghosting-20261220.webp` | (400,60), (1000,120), (1400,60), (1500,100) | `[177, 197, 217]` |

`Dx12PathTracePass.TONEMAP_PS` formula on `[181,209,255]`:

```
SrgbToLinear([181,209,255]) = [0.462, 0.639, 1.000]
* 0.65                      = [0.300, 0.415, 0.650]
AcesFitted                  = [0.464, 0.585, 0.696]
LinearToSrgb                = [176.9, 196.2, 217.4]
```

That is indistinguishable from the measured `[177,197,217]` after 8-bit quantisation/WebP. The
sky has `DirectDiffuse.a == 0` from the path shader on miss (`rt_path_trace.hlsl:603-610`), so
`coverage` is 0 and `COMPOSITE_PS` line 125 selects `sceneLinear` unchanged. Therefore the
entire sky colour change happens in `TONEMAP_PS`. This rules out RR as the sky-pale cause.

### 2.3 Files inspected

- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java` (HEAD)
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/DlssFrameCapture.java`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12ShaderPackRenderer.java`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceToneMap.java` + `PathTraceToneMapTest.java`
- `renderer/crates/native/src/state.rs` (HEAD)
- `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`
- `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl`
- `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl`, `rr_gbuffer_resolve.hlsl`
- `renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl`
- `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/path_trace.rs`
- `renderer/crates/ffx/src/rayregen.rs`, `capture.rs`, `motion.rs`, `api.rs`
- `docs/WORK-BACKLOG-2026-12-20.md`, `docs/RT-RESUME-2026-12-20.md`,
  `docs/PATH-TRACE-STAGE-C-2026-12-14.md`, `docs/PRIOR-ART-RT-2026-12-14.md`,
  `docs/RR-CLOUD-DENOISE-2026-12-14.md`, `renderer/docs/SURFACE-CLASS-2026-12-14.md`,
  `docs/RT-MOTION-GHOSTING.md`.

---

## 3. Findings (facts separated from hypotheses)

### F1 — [Measured] The artifact frame is the four-signal RR path-trace route; NRC, hand denoise and hybrid composite are not in it

`Dx12RtShadowDriver.execute` builds the shared G-buffer with `pathTraceOn=true`, then calls
`tryPathTrace` and returns immediately on success (`Dx12RtShadowDriver.java:1021-1054`). In that
branch `recordLegacySunMask` did not run and `tryGbuffer` received `visibilityHandle=0`
(`:1650-1653`). The log lines above prove the four-signal AMD RR dispatch ran thousands of
times with `provider='FSR Ray Regeneration - 1.2.1'`, `signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular`.

Consequences:
- `rt_nrc=1` in the config does not mean NRC ran in this image; it is skipped by the early
  return, as is `rt_hand_denoise=1` (deferred log). Do not blame NRC or hand denoise.
- Fail-open was not active after startup: 37,153 of 37,164 path-trace attempts succeeded; the
  11 failures are the documented start-up frames before TLAS/G-buffer were ready.

### F2 — [Measured + code] White/pale veil: double ACES/exposure tone-map of an already display-referred RGBA8 carrier

- `Dx12RtShadowDriver.ensureTargets` creates `colorCopy` in the current `color` format
  (`Dx12RtShadowDriver.java:2120-2140`); the artifact log says `colorFmt=RGBA8_UNORM`.
- The vanilla world colour in that target is already tone-mapped/sRGB-encoded. `colorCopy` is
  copied at `Dx12RtShadowDriver.java:971-973`, then sampled as `SceneColor` at
  `Dx12PathTracePass.java:36,74-76` and decoded with `SrgbToLinear`, then modulated and written
  to the RGBA16F linear target (`:122-125`).
- `TONEMAP_PS` (`Dx12PathTracePass.java:149-169`) applies `AcesFitted(c * 0.65)` and
  `LinearToSrgb` to **every** pixel of that target, including zero-coverage sky.
- Pixel math above proves this is the sky change: baseline sky `[181,209,255]` → predicted
  `[176.9,196.2,217.4]` → artifact `[177,197,217]`.
- Terrain is double-counted because `sceneLinear` already contains vanilla/albedo lighting and
  is multiplied by `diffuseGain` (`clamp(0.66 + 0.95*diffuseLum, 0.78, 1.55)`), `tint`
  (up to 1.55 per channel partially blended), a constant blue ambient add
  `(0.55,0.68,0.90)*(0.018 + 0.045*saturate(indirectLum))` and specular evidence up to 0.20
  (`Dx12PathTracePass.java:96-120`). Then ACES again compresses/desaturates highlights. This
  yields pale washed sky/highlights and low-contrast/haze-lifted or crushed shadows independent
  of RR.
- `hdr=1` did not make the render target FP16 in this run; the main target was RGBA8_UNORM.
  The internal `linearTarget` is only a private preview working texture, not a scene-linear
  HDR carrier.
- The existing Java helper tests (`PathTraceToneMapTest.java:9-70`) pin the transfer formula
  but never assert zero-coverage/carrier identity or that the input is genuinely HDR, so this
  passes tests.

### F3 — [Measured + code] `motionVectors.z` is invalid in the default path-trace guide set (most direct active RR contract break)

- `GuideDepthPolicy` defaults both switches off (`gbuffer.rs:140-185, 2450-2502`); the artifact
  logs show `prev-depth=off` / `prev-depth=legacy(prevW+12)`.
- `GbufferRuntime::frame` then calls `constants.set_prev_w_legacy(&camera.prev_view_proj)`
  (`gbuffer.rs:1742-1744`; setter at `:653-668`) and zero camera delta (`:1755-1757`).
- In the Java column-major layout `prev_view_proj[12..15]` is the **translation column**
  `(0,0,0.05,0)`, not the W row `(0,0,-1,0)`. The shader computes
  `prevRelative = P - Flags2.yzw` and `prevLinearDepth = dot(PrevW, float4(prevRelative,1))`
  (`rt_gbuffer.hlsl:360-383`). With the legacy column this gives `prevLinearDepth ≈ 0.05 * Pz`
  (negative) while `linearDepth = clip.w = +distance`, so `motionVectors.z = prev - cur` is
  `≈ -1.05 * distance` instead of the signed view-depth delta.
- Direct measurement in the artifact session: `gbuffer guides ... motion meanPx=0.00 maxPx=0.00
  meanZ=-10.537` (dll-diag.log:17999). At a real still camera the correct z delta is 0.
- `docs/SURFACE-CLASS-2026-12-14.md:50-63` already documents this legacy expression as
  `0.05*Pz - distance` and says FSR RR treats a large motionVectors.z as a disocclusion and
  rejects history (so with the legacy guide the still-camera RR is effectively spatial-only).
- RR receives these guides directly (`state.rs:3892-3918`; `rayregen.rs:1107-1128`), with
  `motion_vector_scale={1,1,1}` (`rayregen.rs:1246-1250`).
- **Why only under motion:** while the camera is still, the false depth delta prevents/normalizes
  RR history (or at least works against it), and Java's camera-exact history smooths the still
  image. Once the camera moves, Java history is off and RR must reproject history through a
  guide whose z channel is wrong; the provider's disocclusion/reprojection decisions no longer
  match the actual frame-to-frame depth. Wrong history weight/target then paints low-frequency
  lighting layers from previous frames along object edges. The presence of a bad z guide is
  certain; the exact provider-internal weight is inferred from its documented contract and the
  existing surface-class findings. It is the highest-value single guide fix to A/B.

### F4 — [Code fact; image impact hypothesis to verify] Path-trace rays are unjittered and un-bobbed while guides/capture/RR are jittered and bobbed

- Path-trace primary rays: `rt_path_trace.hlsl:563-567` builds `ndc` from pixel centres and
  `CameraForward/Right/Up/tanHalf` with no jitter term. `PathTraceConstants` has no jitter
  member (`rt_path_trace.hlsl:52-68`; `path_trace.rs:82-111`).
- Java fills `pf.right/up/forward/tanHalf` from `uniformCam*` (`Dx12RtShadowDriver.java:1558-1571`),
  which are written from `camera.viewRotationMatrix` and `minecraft.options.fov()` at
  `Dx12RtShadowDriver.java:2019-2083` — no FSR4 Halton jitter, no view-bob matrix, and no
  dynamic FOV modifier.
- The raster world/depth/MV capture uses `levelProjection(camera, renderState)` (includes
  bobView/bobHurt; `Dx12ShaderPackRenderer.java:1060-1117`) plus FSR4 jitter
  (`DlssFrameCapture.java:199-216`); `mv_cs.hlsl:28-48` reconstructs depth with
  `invVPJittered`, so the captured MV/depth guides are for the jittered/bobbed frame.
- The G-buffer gets the jittered captured depth/MV (`state.rs:4157-4177`; `rt_gbuffer.hlsl:156-165,267-270`),
  and RR's `jitterOffsets` are the capture's Halton pair (`state.rs:4157-4160`;
  `rayregen.rs:3145-3153`).
- Result: at a minimum, RR is told the frame was jittered by `(jx,jy)` while the four radiance
  signals were not rendered with that jitter. Under walking, view bob additionally offsets the
  path-traced lighting/visibility from the raster geometry. RR accumulates the unregistered
  lighting field through jittered history, creating edge/shadow doubling that persists and
  shifts with motion. This is a code-level contract mismatch; its exact contribution to the
  shown screenshot needs the A/B controls in §6. (Note the existing docs mark the capture
  jitter wiring for the *hybrid* RR route as correct; the omission here is that the path tracer
  ignores that jitter, not that the capture jitter value is wrong.)

### F5 — [Code fact] Missing path-trace RR history resets / continuity on discontinuities (real defect; not ordinary-walk trigger)

- `state.rs:3917` (HEAD) passes `reset: false` unconditionally to
  `PathTraceDenoiseInputs`.
- `RayRegenRuntime::dispatch_path_trace` (`rayregen.rs:1086-1320`) uses
  `let reset = inputs.reset || self.needs_reset;` (`:1174`) and increments `self.frame_index`
  only on successful dispatches (`:1174-1180`). Unlike the live single-signal dispatch
  (`:2959-2963`), it has no `last_live_size`/`last_live_route`/graph-change tracking. A resize
  to a size still covered by the old context, or a skipped dispatch (no active TLAS/water TLAS,
  failed guide check, path-trace fail-open frame), leaves old history with frame_index+1 and
  no `FFX_DENOISER_DISPATCH_RESET`.
- `Bridge::dlss_reset` (`state.rs:3242-3254`) resets `session.capture`, `self.fsr4`,
  `self.framegen`, and `self.rayregen`, but **not** `self.rayregen_path_trace`. Java calls
  `dx12DlssReset()` on teleport (>32 blocks), dimension switch, or >75° per-frame turn
  (`DlssFrameCapture.java:140-164`), so the path-trace RR context keeps history across those
  cuts while capture/MV history is reset.
- At HEAD the path-trace call did not consume `capture.take_motion_reset(MotionStage::RayRegen)`
  (only the hybrid call did; compare `state.rs:2304-2310` at HEAD vs the new uncommitted
  patch). Thus the motion-policy reset path never reached the path-trace RR context.
- The artifact session logs show `reset=1` only on the first dispatch and `reset=0` for every
  logged later dispatch; no `[dx12-motion]` reset occurred in that session. These reset holes
  therefore explain trails after fast pans/scene cuts/window resizes/toggling, and are mandatory
  hardening, but not the continuous ordinary-walk ghosting by themselves.

### F6 — [Code fact] G-buffer guide generation on path-trace frames is a raster estimate, not the path-tracer's material model

- Maskless path-trace frames call `tryGbuffer(..., pathTraceOwnsLighting=true)` → Java passes
  `visibilityHandle=0` (`Dx12RtShadowDriver.java:1650-1653`). Therefore the shader's
  `Flags.w == 0` path sets `visibility = 1.0` for every surface (`rt_gbuffer.hlsl:268`).
- With `rt-composite=off` (logged), diffuse albedo is estimated as
  `pow(rasterColour, 2.2) / (0.85 * saturate(N·S) + 0.30)` (`rt_gbuffer.hlsl:267-296`;
  `GbufferConfig.sun_strength = 0.85` in `gbuffer.rs:485-517`). The raster colour is
  vanilla-lit hybrid colour including vanilla shading, not path-trace radiance; where the
  LabPBR grid does not resolve a cell, RR's albedo guide disagrees with the albedo used by
  `rt_path_trace.hlsl::LoadMaterial`.
- Startup mismatch: the client log shows `first shared G-buffer frame ... labpbr=MISSING`
  at 19:51:07 and `[rt-path-trace] Stage-B ... first dispatch ok` at 19:51:08; the
  `[rt-materials] path-trace lookup uploaded rows=738` line appears later. Early RR frames
  use estimated albedo guides.
- `surface-class=off` means `rt_gbuffer.hlsl:156-179` marks every reversed-Z depth
  `<= 3e-4` (approximately beyond 166.7 blocks at near 0.05) as no-surface, writing
  `linearDepth=0`, neutral guides and zero motion. RR treats those far terrain pixels as
  passthrough, so they stay single-sample noisy and can look hazy/smeared through FSR4/FG.
- `normals` are derived from jittered raster depth with the unjittered `InvVP`/camera block
  (`rt_gbuffer.hlsl:124-131,199-265`), another subpixel guide/source mismatch under motion.
- These issues do not by themselves create large trails, but they weaken RR edge stopping and
  make guide/signal disagreement worse at moving silhouettes. R-002 is the larger related
  contract violation (F7).

### F7 — [Code fact, known backlog R-002] Four signals include first-bounce albedo/F0 and constant indirect alpha; composite never reapplies albedo

- Direct diffuse includes albedo: `dDiffuse += albedo * (1/π) * sunIrradiance * ndl`
  (`rt_path_trace.hlsl:541`, local lights `:549`, water `:752`).
- Direct specular includes F0/GGX weight (`:542-544`); indirect throughput includes
  `F*G*.../pSpec` and `albedo/(1-pSpec)` weights (`:823,830`), and output is
  throughput-weighted radiance (`:866-868`).
- Outputs for covered pixels always have `a=1.0` (`:755-758, 876-879`); indirect alpha is
  documented by `rayregen.rs:2327-2340` as meant to carry mean hit distance.
- `rayregen.rs` passes the four signals directly to AMD RR; `Dx12PathTracePass.COMPOSITE_PS`
  treats the denoised radiance as gain/tint/highlight evidence and never multiplies back
  first-bounce diffuse/specular albedo. AMD FSR RR 1.2.1 §5.1.1 / repo docs require
  albedo-free four signals plus separate albedo guides and re-apply after denoise. The
  current code makes RR's nonlinear spatial/temporal kernels filter an albedo-modulated field,
  which can tint/smear material edges when history mixes; it also means the composite's
  calibration constants were tuned on the wrong signal convention.
- `rr_gbuffer_prepare.hlsl:56-73` and `rr_gbuffer_resolve.hlsl:37-92` already show the
  albedo-free direct-diffuse model behind `DX12_RT_COMPOSITE=1`, but those passes are only
  used by the single-signal hybrid route, not by four-signal path trace.

### F8 — [Verified negative] Four-signal ordering and binding are consistent; only the header comment is stale

- Actual shader bindings: `OutDirectDiffuse=u0`, `OutIndirectDiffuse=u1`,
  `OutDirectSpecular=u2`, `OutIndirectSpecular=u3` (`rt_path_trace.hlsl:80-83`); writes at
  `:606-609`, `:755-758`, `:876-879` follow that order.
- Target allocation in `Dx12PathTracePass.java:246-256` names targets `[DD, ID, DS, IS]` and
  `run()` binds `targets[0..3]` as t1..t4 (`:535-538`); Java reads
  `dd=t1, id=t2, ds=t3, is=t4` (`:77-80`).
- State constructs RR's canonical role order from the named variables:
  `signals_in: [direct_diffuse, direct_specular, indirect_diffuse, indirect_specular]`
  (`state.rs:3902-3913`), which is `[t0,t2,t1,t3]`; `signals_out` is role order
  `[outputs[0..3]]`; writeback `raw_targets=[DD,DS,ID,IS]` = `[t0,t2,t1,t3]`
  (`state.rs:3932-3961`) correctly maps denoised output back to the Java target names.
- The block comment at `rt_path_trace.hlsl:14-16` lists u1/u2 in the opposite order from the
  actual bindings. Fix that comment only; do not "fix" a swap that isn't there.

### F9 — [Code fact] Java preview history is not the moving-trail source

`historyContinuous(Frame f)` (`Dx12PathTracePass.java:298-312`) requires `historyValid`,
matching width/height/format, `frameIndex == lastHistoryFrame + 1`, and **exact equality** of
camera position plus right/up/forward vectors and tanHalfX/Y. `run()` sets
`wantHistory=historyContinuous(f)` (`:500`) and selects `COMPOSITE_HISTORY_PS` only then.
Any camera translation or rotation makes this false. The history texture is still copied from
the current frame (unconditionally once valid, `:548-560`) and pose remembered (`:553`), so the
next still frame starts from the last valid frame; that does not create moving trails. Its
0.65 history mix with a relative ±25% HDR clamp (`:134-146`) can cause static-pose lag of
animated clouds/water/entities, and is a separate lower-priority issue, but it is inactive
under the reported motion condition. Existing `PathTraceToneMapTest` only tests the helper's
clamp formula, not motion behavior.

### F10 — [Confound to isolate] FSR4 and FG run after the path-trace composite and can extend/reproject its lighting smears

`amd_fg=1` and FSR4 Quality run in the artifact session (`[dx12-fsr] blit-path dispatch ok`,
`[dx12-fg] prepare ... -> OK`, `[dx12-fg] interpolation dispatch ... -> OK` in the tail log).
FSR4 temporal reprojection and FG interpolation operate on the final colour (which contains
the path-trace gain/tint modulation and all raster texture detail), so they can prolong
or warp the smears into repeated block-shaped edges. They are not the sky-pale cause (the sky
pixel match is the pre-FSR `TONEMAP_PS` formula) and hybrid with the same FSR4/FG is reported
clean, but a rendered-frame, FG-off control is needed before attributing any residual trails
after the RR guide fixes.

### F11 — [Minor code/doc facts] Other things checked

- `PathTraceEntityCapture.update` uploaded zero boxes in the artifact session
  (`entities=0 particles=0 boxes=0`; particle reflection fails on 26.4, logged once), so
  entity proxies are not the source. It skips every other frame (`PathTraceEntityCapture.java:62-66`),
  so moving entities would have 2-frame-stale proxies when present, but none were present here.
- `rt_path_trace.hlsl:751-752` water path uses `directDiffuse`/`directSpecular` for Fresnel
  reflection/refraction and writes indirect signals 0; alpha 1.0. This is approximation, not a
  trail source on the tree-heavy artifact pose.
- `PathTracePass` `COMPOSITE_PS` uses `coverage=saturate(dd.a)` (`:81`) **after** RR has
  overwritten the direct-diffuse signal. The direct signal alpha is a path-shader convention,
  not an AMD-guaranteed output channel; a separate coverage/valid-surface mask is safer.
- `Dx12RtShadowDriver.writeUniforms` computes tanHalfY from the raw FOV option
  (`:2033-2036`), not the render-state projection; this can disagree during sprint/FOV-effect
  or any dynamic FOV modifier. Part of the same registration issue as F4.

---

## 4. Root-cause ranking and why only under motion

| Rank | Mechanism | Confidence | Evidence | Motion-only reason |
|---|---|---|---|---|
| 1 | `motionVectors.z` garbage from legacy PrevW on path-trace frames | **High** (guide value measured; provider weight inferred) | guide readback `meanZ=-10.537` with `meanPx=0`; `gbuffer.rs:1742-1758`; `rt_gbuffer.hlsl:360-383` | Static: bogus depth rejects/normalizes history and Java history smooths. Moving: Java history off, RR history reprojection gets a false depth delta. |
| 2 | Path-trace rays unjittered/un-bobbed vs jittered guides/RR jitterOffsets | **Higher confidence on code mismatch; image magnitude hypothesis** | `rt_path_trace.hlsl:563-567`; `Dx12RtShadowDriver.java:1558-1571,2019-2083`; `DlssFrameCapture.java:199-216`; `state.rs:4157-4177`; `rayregen.rs:1245-1254` | At rest reprojection is identity; motion turns subpixel misregistration into history accumulation along edges. Walking bob adds larger mismatch than static. |
| 3 | Missing RR resets/continuity on cuts, resize, skipped frames, toggles | **High** (code certain; not ordinary-walk trigger) | `state.rs:3917`; `rayregen.rs:1174-1195,2959-2963`; `dlss_reset` `state.rs:3242-3254`; no reset log after first | Scene cut/teleport/resizes only; required hardening, cannot alone explain the continuous pan. |
| 4 | Raster-derived albedo guide / late material table / far depth sentinel / missing albedo demodulation (R-002) | **High** contract defect; medium for the specific screenshot | `rt_gbuffer.hlsl:156-179,267-296`; `rt_path_trace.hlsl:541,549,752,823-879`; `Dx12PathTracePass.java:86-120`; `state.rs:3902-3918` | Albedo-modulated noisy signals filtered across moving silhouettes; guide disagreement affects edge stopping whenever history accumulates. |
| 5 | FSR4/FG reprojection/interpolation of the path-trace colour | **Confound** | `[dx12-fsr] blit-path` / `[dx12-fg]` logs; FSR4/FG unchanged from clean hybrid | Could extend lighting smears once RR output is misregistered; isolate with `amd_fg=0` and rendered captures. |

**Ruled down for moving trails:** Java `COMPOSITE_HISTORY_PS` (camera-exact gate, off under
motion), signal-order swap, NRC, hand denoiser, `rr_gbuffer_prepare/resolve`, entity proxies
(zero in session).
**Ruled down for pale sky:** RR entirely — the exact sky RGB before/after matches the
preview's second ACES pass on an untouched sky pixel.

---

## 5. Minimal fix order

Do these in order; FIX-4 (tone-map) and FIX-2 (resets) can proceed in parallel because they
are small/independent.

### DIAG-0 — No-code scripted-pan isolation (P0, measure before tuning)

1. Same scripted moving pan, `rt_path_trace=1`:
   - arm A: `rt_denoise=1` (baseline RR);
   - arm B: `rt_denoise=0` (no maskless G-buffer/four-signal RR; raw path trace preview);
   - arm C: `rt_denoise=1`, environment `DX12_RT_PREV_DEPTH=1` (existing opt-in);
   - arm D: `rt_denoise=0`, `amd_fg=0`, capture rendered frames separately from presented.
2. Expected logs: arm C `gbuffer ... policy=[... prev-depth=on]` / readback
   `prev-depth=view-wrow`, static guide `meanZ≈0`. `DX12_RT_SURFACE_CLASS=1` is a further
   opt-in control (`class=REAL(primary-coverage)`) once guide-z is settled.
3. Acceptance: written 4-arm table on the same pose. If ghosting vanishes at `rt_denoise=0`,
   native RR is proven the ghost source; if it persists there, examine path-trace registration
   and FSR4/FG next. Do not tune gain/history constants before this.

### FIX-1 — Make true previous view depth the default for path-trace RR guides (P0)

- **Where:** `renderer/crates/rt/src/gbuffer.rs:140-185` (policy/defaults),
  `:658-668` (`set_prev_w_legacy`), `:1742-1758` (`frame` constants),
  `:553-667` (`set_matrices`/`set_prev_w_view_wrow`/`set_prev_camera_delta`),
  `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl:360-383` (already implements W-row +
  `PrevW·(P - Flags2.yzw)`), `renderer/crates/native/src/state.rs` G-buffer camera policy.
- **Change:** for path-trace-owned frames use the view-W-row path with previous camera
  position delta (`prev - cur`). The easiest no-code validation is
  `DX12_RT_PREV_DEPTH=1`; for the product fix, scope the policy change to path-trace frames
  (e.g. pass `pathTraceOwnsLighting`/toggle into the native G-buffer policy in `tryGbuffer`)
  so the hybrid oracle parity gate is not silently flipped. Keep the legacy path only behind
  the explicit compatibility flag.
- **Tests:** extend `gbuffer::tests::the_guide_depth_is_the_view_axis_distance` (:2345) /
  add a path-trace policy test asserting static camera `motion.z == 0` and a translated world
  point's previous depth uses the W row and `Flags2.yzw`; update
  `the_guide_depth_policy_is_opt_in_by_default` (:2450) only for the scoped path; keep
  `the_legacy_prev_w_contract_reduces_to_the_old_motion_z` (:2504) as legacy pin.
- **Acceptance:** client log `prev-depth=view-wrow`; static guide readback `meanZ≈0`;
  scripted pan ghost residual improves or disappears. 
- **Risk:** global default flip regressed the C++-oracle static wall parity gate
  (`renderer/docs/SURFACE-CLASS-2026-12-14.md`); scope to path trace and record A/B.

### FIX-2 — Close every path-trace RR reset hole (P0)

- **Where:** `renderer/crates/native/src/state.rs:3242-3254` (`dlss_reset`),
  `state.rs:3739-3992` (`rt_dispatch_path_trace`; HEAD `reset:false` at `:3917`),
  `renderer/crates/ffx/src/rayregen.rs:1086-1320` (`dispatch_path_trace`),
  `renderer/crates/ffx/src/motion.rs`, `renderer/crates/native/src/state.rs:4157-4177`.
- **Change:**
  1. In `dlss_reset` add `self.rayregen_path_trace.reset();` beside `self.rayregen.reset()`.
  2. In `rt_dispatch_path_trace` consume
     `capture.take_motion_reset(MotionStage::RayRegen)` and pass it as
     `PathTraceDenoiseInputs.reset` (the uncommitted worktree patch already wires this; keep
     it and its tests).
  3. Add continuity tracking to `dispatch_path_trace` analogous to `dispatch_live`
     (`last_live_size`, route/guide generation/frame gap; `rayregen.rs:2959-2963`), and
     force a reset + `frame_index=0` when size/route/gap changes even if the context still
     covers the new size. Track skipped dispatch/frame-id gaps so a fallback frame does not
     resume stale history with `frame_index+1`.
  4. Ensure stale `last_denoise_camera`/`last_denoise_jitter`/G-buffer guides are cleared or
     ignored when `rt_denoise` or the G-buffer stops running.
- **Tests:** unit test `dlss_reset` sets reset pending on both single-signal and path-trace
  runtime; simulated size change/skip/gap produces reset flag; normal walking keeps
  `reset=false` below the 64px motion band. Client log prints `reset=1` after teleport/resize/
  toggle.
- **Risk:** too-frequent resets increase noise; preserve the cooldown and do not expect this
  fix to eliminate ordinary-walk trails.

### FIX-3 — Register path-trace rays and RR jitter to the raster projection (P0)

- **Where:** `java-mod/.../Dx12PathTracePass.java` (`Frame`, `writeConstants`, `CONST_BYTES`),
  `java-mod/.../Dx12RtShadowDriver.java:1547-1571,2019-2083`,
  `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:52-68,556-568`,
  `renderer/crates/rt/src/path_trace.rs:76-111`,
  `java-mod/.../DlssFrameCapture.java:166-216`,
  `java-mod/.../Dx12ShaderPackRenderer.java:1060-1117`.
- **Change:**
  - Pass the frame's capture jitter (`jitterX/Y` from `DlssFrameCapture` / capture camera
    `last_denoise_jitter`) into `Dx12PathTracePass.Frame` and the `PathTraceConstants`
    buffer. Add one `float4 Jitter` (224→240 bytes; existing slot is 256 bytes and path trace
    uses a CBV, not the 64-DWORD root-constant budget). In ray generation offset:
    `ndc.x += 2.0*jitter.x/width; ndc.y -= 2.0*jitter.y/height` (same sign convention as
    `DlssFrameCapture.applyProjectionJitter` at lines 199-204).
  - Generate rays from the same unjittered `levelProjection` (including view bob) that the
    raster/capture uses, or derive the camera basis/FOV from that projection; alternatively,
    for a controlled A/B, set `bobView=false` / disable bob for the path-trace pass. Do not
    keep using raw `options.fov()` + raw camera orientation if walking.
  - If the product deliberately keeps path trace unjittered, then RR `jitterOffsets` and
    guide/MV jitter must also be zero/unjittered consistently; passing nonzero RR jitter
    with unjittered signals is never valid.
- **Tests:** `PathTraceConstants` source/round-trip test pins `Jitter` and NDC application;
  shader contract test asserts ray gen consumes it; moving-pose edge-alignment probe (path
  trace coverage edge vs raster depth edge) shows ~1px registration; A/B `bobView=false`
  removes residual edge doubling.
- **Risk:** jitter sign/double-application. Validate against `applyProjectionJitter` and
  capture `invVPJittered`; do not alter the FSR4 capture jitter itself.

### FIX-4 — Fix the white veil: remove the second tone-map and carrier double counting (P0, independent)

- **Where:** `java-mod/.../Dx12PathTracePass.java:96-125` (`COMPOSITE_PS`),
  `:149-169` (`TONEMAP_PS`), `PathTraceToneMap.java`, `PathTraceToneMapTest.java`.
- **Change (minimal):** Since `SceneColor` is already display-referred RGBA8, do not apply
  `AcesFitted(c * 0.65)` again. In `TONEMAP_PS` write `LinearToSrgb(c)` (or split: for
  coverage==0, emit the original `SceneColor` bit-exact; for covered pixels linearize the
  carrier, apply only bounded lighting modulation, encode back). Remove or drastically reduce
  the constant additive ambient/specular (`:109-120`) on the already-lit carrier until a
  real linear-HDR scene carrier exists. Longer-term proper fix: feed the preview a true
  linear-HDR carrier and apply exposure/ACES once before FSR4/FG/HDR10.
- **Tests:** add `PathTraceToneMapTest` zero-coverage/sky identity assertion and/or HLSL
  source contract test asserting no ACES on the display-referred carrier. Same-pose client:
  sky pixels equal `rt_path_trace=0` within ±1 LSB (currently `[181,209,255]`→`[177,197,217]`);
  shadow contrast no longer crushed and highlights not washed.
- **Risk:** changes calibrated preview look; retune gain/tint only after the transfer
  function is correct. This fix is proven independent of RR and should be landed even if the
  path-trace route stays opt-in.

### FIX-5 — R-002: four-signal albedo demodulation/re-apply + guide consistency (P1)

- **Where:** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:541,549,752,823-879`,
  `java-mod/.../Dx12PathTracePass.java:77-120`,
  `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl:156-179,267-296`,
  `renderer/crates/native/src/state.rs:3892-3918`,
  `renderer/crates/rt/src/path_trace.rs` CPU mirror/contract tests.
- **Change:**
  1. Remove first-bounce diffuse albedo from DD/ID and first-bounce specular F0/weight from
     DS/IS in the path tracer; store the four albedo-free radiance signals. Re-apply
     `diffuseAlbedo*sqrt` (guide squared) / `specularAlbedo*sqrt` once after RR in the
     composite; recalibrate gain/tint/specular constants against the new convention.
  2. Write true mean hit distance (or 0 on miss) into indirect signal alpha instead of
     constant 1.0 (`:876-879`), and pass a separate valid-surface/coverage mask rather than
     relying on `dd.a` after RR (`Dx12PathTracePass.java:81`).
  3. Make the path-trace G-buffer guides and path-trace hits share one material source:
     upload the material snapshot before the first G-buffer/RR frame (fix the `labpbr=MISSING`
     startup sequence); use the LabPBR lookup rather than `visibility=1` raster-colour
     estimation wherever possible; enable the classifier (or path-trace coverage mask) so far
     terrain is not collapsed to linearDepth=0; use normalized material IDs.
- **Tests:** shader-contract/CPU mirror test proving direct diffuse is independent of
  first-bounce albedo and composite re-applies exactly once; indirect alpha is hit distance;
  RR four-signal dispatch proof; fixed-pose energy/colour A/B; log `labpbr=REAL` before first
  RR dispatch; far-terrain guide no longer sky sentinel.
- **Risk:** large calibration change; do not ship without fixed-pose A/B and owner review.

### FIX-6 — Residual FSR4/FG check only after FIX-1..5 (P2)

If trails remain after native RR guides/signals are clean, A/B `amd_fg=0` and FSR4 modes on
rendered-frame captures. Do not weaken FSR4/FG history or disable them as a substitute for
fixing RR. No default change.

---

## 6. Quick wins (exact)

1. **Zero-code attribution:** same scripted pan with `rt_denoise=0` (raw path trace, no
   four-signal RR) and with `amd_fg=0`. If trails vanish at `rt_denoise=0`, native RR history
   is proven; if not, the remaining suspect is path-trace registration/FSR4/FG.
2. **Iso­late the z guide without a rebuild:** launch with environment
   `DX12_RT_PREV_DEPTH=1`; verify `gbuffer ... prev-depth=view-wrow` and guide readback
   `meanZ≈0` (currently `-10.537`). Then `DX12_RT_SURFACE_CLASS=1` as a second control.
3. **Land the tiny sky/tone-map fix:** `TONEMAP_PS` direct `LinearToSrgb(c)` (or sky bypass)
   removes the measured `[181,209,255]`→`[177,197,217]` shift; add pixel identity test first.
4. **Close reset holes:** add `self.rayregen_path_trace.reset()` to `dlss_reset`
   (`state.rs:3242-3254`) and keep the in-flight
   `capture.take_motion_reset(MotionStage::RayRegen)` wiring for path trace. Low risk,
   independently testable, does not replace FIX-1/FIX-3.
5. **Fix the stale shader header comment** (`rt_path_trace.hlsl:14-16`) only after functional
   work; do not chase a nonexistent signal-order bug.

---

## 7. Open / what would settle remaining uncertainty

- The exact FSR RR provider weighting of a garbage `motionVectors.z` is inferred from the
  documented contract and prior `SURFACE-CLASS` evidence; an in-client moving-pose capture
  with `DX12_RT_PREV_DEPTH=1` (arm C) settles how much of the ghosting is guide-z alone.
- The contribution of jitter/bob misregistration is a code-proven mismatch but the artifact
  session logs contain no moving-pose guide/MV readback; a `bobView=false` A/B and a path-
  trace-vs-depth edge alignment probe settle its image magnitude.
- Whether any residual is FSR4/FG requires rendered-frame (FG off) capture; not checked by
  this read-only audit.
- No source files were changed and no GPU/client runs were performed for this audit; all
  effect claims beyond the measured RGB math and logged readbacks are labeled hypotheses and
  must be confirmed by the lead's moving-pose A/B.
