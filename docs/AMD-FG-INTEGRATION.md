# AMD FSR Frame Generation 4.0.2 — integration report (Minecraft 26.3 / D3D12)

Status: **working and enabled** (`amd_fg=1` in `config/redstonerender.properties`), verified on
RX 9070 XT + Adrenalin 26.11.2 + `amd_fidelityfx_framegeneration_dx12.dll` 4.0.2.4555.

## What was built

```
native/src/amd_fg.h / amd_fg.cpp      FG context, FI swapchain, prepare dispatch,
                                      callbacks, HUD composition paths, standalone probe
native/src/jni_bridge_amd_fg.cpp      dx12SetAmdFgConfig / dx12AmdFgIsActive /
                                      dx12AmdFgReset / dx12GetAmdFgStatus
native/src/dx12_surface.cpp           swapchain takeover at configure time, per-frame
                                      amdFgPrepare() in blitSurfaceReal, FG stats in
                                      presentSurfaceInternal, amdFgShutdown in destroySurface
native/src/dx12_device.h              Dx12Surface::fgWrapped
native/src/ngx_dlss_render.{h,cpp}    NgxDlssCapturedInputs gains camera pos/up/right/forward,
                                      near/far/fov (needed by PrepareV2)
native/third_party/fsr4/framegeneration/…   vendored ffx_framegeneration.h,
                                      ffx_framegeneration_api_types.h,
                                      dx12/ffx_api_framegeneration_dx12.h
native/tools/fg_probe_host/main.cpp   standalone probe host (no JVM)
Java: Dx12Config (key `amd_fg`, default 0), Dx12Native (4 native methods),
      Dx12Backend.pushAmdFgConfig() (pushed before any surface is created)
deploy-dx12.ps1                       copies amd_fidelityfx_framegeneration_dx12.dll to dx12mod/
build-fg-probe.ps1                    builds DLL + probe host and runs the probe
```

## Runtime flow (flag = 1)

1. `Dx12Backend.createDevice` → `dx12SetAmdFgConfig(true)` (before surfaces exist).
2. `configureSurface` → `amdFgCreateSwapchainForHwnd`: FFX creates the
   `FrameInterpolationSwapchain` (1920x1080, 4 buffers, FLIP_DISCARD) and the surface
   adopts it (`s->swapChain`, `s->fgWrapped = true`).
3. Same call site → `amdFgEnsureContextForSurface`: FG context created (pre-warmed, off
   the first rendered frame).
4. Per frame in `blitSurfaceReal`: FSR 4 upscale → HUD composite (native 1:1, premult
   alpha) → `amdFgPrepare`:
   * `frameID += 1` (strictly),
   * `ffxConfigureDescFrameGeneration` (swapchain, callbacks, full-frame
     `generationRect`, frameID),
   * `ffxDispatchDescFrameGenerationPrepareV2` with the captured R32_FLOAT depth,
     R16G16_FLOAT camera MVs, jitter, camera and frame time.
5. `Present` on the FI swapchain → FFX calls `frameGenCallback` once per rendered frame,
   which queries the interpolation texture and issues
   `ffxDispatch(FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION)`; the FI swapchain then
   presents rendered + generated frames with its own pacing.

## Motion vectors

Render-resolution (1286x723 / 1715x964) **pixel-space, current→previous, jitter-free**
(ngx_dlss_render.cpp unprojects with the jittered inverse VP and reprojects with the
unjittered VP). Therefore:
* `FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION` **off** (would subtract
  jitter twice),
* `FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS` **off** (MV texture is
  render resolution),
* `renderSize` = render resolution, `motionVectorScale = (1,1)`; FFX performs the
  render→presentation conversion internally (documented for pixel-space MVs).
  `DX12_FG_MV_SCALE` overrides it for A/B.

## Swapchain wrap — precise failure (task item 1)

`ffxCreateContextDescFrameGenerationSwapChainWrapDX12` is implemented and gated behind
`DX12_FG_TRY_WRAP=1`; by default it is **not** attempted because on this stack it fails
and takes the process down:

```
[dx12-fg] versions[framegen-swapchain-wrap]: 2 provider(s): 4.0.0[id=0xf65cdd1201000000], 3.1.7[…]
[dx12-fg] wrap FAILED (versionDesc=1): CreateSwapChainWrap -> runtime error (56.4 ms)
[dx12-fg] provider warn: An instance of ffxCreateContextDescFrameGenerationSwapChainVersionDX12
          must be attached to ffxCreateContextDescFrameGenerationSwapChain* …   (retry without version)
[dx12-fg] wrap FAILED (versionDesc=0): CreateSwapChainWrap -> runtime error (38.9 ms)
```
Also reproduced with: FG context created first, backend desc chained, 3 buffers,
ALLOW_TEARING, FRAME_LATENCY_WAITABLE_OBJECT, FLIP_SEQUENTIAL, composition swapchain.
The standalone probe shows the failure is followed by `0xC0000005` at teardown
(`hs_err_*.log`: `Problematic frame: C [dx12_mc.dll+…]` in the same path). The working
alternative is the same provider's `ForHwnd` creation variant, which the probe exercised
for 180 frames and the game runs continuously.

## Evidence

Feature on (`amd_fg=1`), final build:

```
[dx12-fg] config: amd_fg=1 (env=0)
[dx12-fg] dll loaded: …\dx12mod\amd_fidelityfx_framegeneration_dx12.dll version=4.0.2.4555
[dx12-fg] creating FrameInterpolationSwapchain via ForHwnd: hwnd=0x… 1920x1080 bufferCount=4 …
[dx12-fg] FI swapchain created in 106.2 ms: … bbCount=4 fmt=28 effect=4
[dx12-fg] context create begin: display=1920x1080 maxRender=1920x1080 fmt=10 flags=0x8 version=0x01000002
[dx12-fg] context created in 177.7 ms: …
[dx12-fg] provider version: 4.0.2 (id=0x1000002)
[dx12-fg] configure #1 frameID=1 interp=0 … / #2 frameID=2 interp=1 / #3 frameID=3 …
[dx12-fg] prepare #1 frameID=2 render=1286x723 … inputs=captured depth(R32_FLOAT) + camera MV(R16G16_FLOAT) render-res pixel-space -> OK
[dx12-fg] interpolation dispatch #5400 frameID=5381 reset=0 -> OK
[dx12-fg] stats: rendered=598 presented=1196 in 5.0s (119.5/s rendered vs 239.1/s presented, uplift=2.00x) frameID=4614 prepareFail=0
```

Feature off (`amd_fg=0`), final build: **0** `[dx12-fg]` lines, FSR 4 + HUD + RT shadows
unchanged, 117.6 rendered fps (identical to the pre-integration baseline).

First-ever `CreateContext` on this machine took 4.65 s (driver shader compile) and is
always issued during surface configuration, never inside a rendered frame.

## HUD composition after frame generation (fixed)

The HUD is now composited **after** interpolation, in the frame-generation present
callback, and that is the default (`DX12_FG_HUD` unset ⇒ `callback`).

Two defects were found and fixed:

1. **The callback never copied the frame.** `ffxCallbackDescFrameGenerationPresent`
   hands the app `currentBackBuffer` (this frame's image) and
   `outputSwapChainBuffer` (the buffer that will be presented). The FI swapchain does
   *not* copy between them — AMD's own sample says it explicitly: *"Use pDxCmdList to
   copy pBbResource and render UI into the outputSwapChainBuffer."* The old code drew
   the HUD and nothing else, so the presented buffer contained only HUD over
   uninitialised memory: the world disappeared. Fixed: the callback transitions both
   resources from the states declared in the descriptor, `CopyResource`s the frame,
   draws the premultiplied HUD (`ONE`/`INV_SRC_ALPHA`, matching the GUI target's
   premultiplied contents), and restores the declared states.
2. **The HUD target cannot be sampled directly by the callback.** The callback runs on
   FFX's present queue while Java rewrites the HUD target during the next frame's GUI
   pass; sampling it there races, and it would also flip a game-queue resource's D3D12
   state across queues. Fixed: `amdFgHudShadowCopy()` copies the HUD into a 4-slot
   private shadow ring on the game queue every rendered frame, and the callback samples
   that ring.

The `uiResource` route was also fixed: `ffxConfigureDescFrameGenerationSwapChain…`
descriptors belong to the **framegeneration-swapchain** effect and must be configured
on the swapchain context. The previous code chained it into
`ffxConfigureDescFrameGeneration` (FG context), where it is silently ignored — that is
why the HUD never appeared on that route.

Safety: the callback route arms only after its first successful compose (frame copy +
HUD draw); until then the blit still draws the HUD. Any failure (missing resources,
format/size mismatch, unavailable blit pipeline) is logged **once** and permanently
falls back to the pre-interpolation blit composite and unregisters the callback. A
presented frame can therefore never be left without a HUD or without the world.

Evidence, final build, 5-minute in-world run (`dll-diag.log`):

```
[dx12-fg] HUD shadow ring ready: 1920x1080 fmt=28 slots=4 (present-callback source)
[dx12-fg] FG configure: hudRoute=callback presentCallback=on hudTex=1 interp=0 display=1920x1080
[dx12-fg] HUD present-callback route ARMED at call #1 (frameID=1 gen=0, copied=1 drew=1)
[dx12-fg] presentCallback stats: calls=300 rendered=158 generated=142 copies=300 hudDraws=300 sameBuffer=0 fails=0 armed=1 shadowCopies=127
[dx12-fg] stats: rendered=598 presented=1196 in 5.0s (119.6/s rendered vs 239.2/s presented, uplift=2.00x) frameID=8469 prepareFail=0 hudRoute=callback hudCbPresents=16984 hudCbCopies=16984 hudCbHudDraws=16984 hudUi=0
[dx12-fg] shutdown: rendered=27817 generated=27834 frameID=27817 hud=callback cbCalls=55684 cbCopies=55684 cbHudDraws=55684
```

`hudCbPresents == hudCbCopies == hudCbHudDraws == presented` at every 5 s sample (and
`rendered`+`generated` = `cbCalls` at shutdown, 27817+27834 = 55651): every presented
frame — real and interpolated — was composed in the callback. `fails=0`.

Screenshots (`fgfinal-still-*.png` vs `fgfinal-motion-*.png`, same spot, PrintWindow of
the DX12 swapchain): hearts/XP/hotbar/crosshair are pixel-identical between a still
frame and frames captured while the player walks and the view rotates, while the world
behind them changes (frame-to-frame world difference 30–65 %). Crops:
`fg-final-hud-still-vs-motion.png`, `fg-final-crosshair-still-vs-motion.png`,
`fg-final-still-vs-motion-full.png`.

## Known limitations (honest list)

1. **Visible HUD smear is scene-dependent and was not reproducible on demand.** The
   pre-interpolation default (`DX12_FG_HUD=off`) was kept as the A/B control: in this
   scene, at this rotation speed, FSR 4.0.2's interpolation reproduced the static overlay
   faithfully in every captured frame, so the "before" captures show a stable HUD too.
   The defect is structural (the HUD is part of the interpolated image, and thin/
   semi-transparent HUD pixels take the world's motion in generated frames); it is now
   eliminated by construction rather than by tuning. Treat the old mode as "may smear on
   generated frames", not "always smears".
2. **Shadow shimmer under motion.** RT shadows are 1 spp + temporal denoise; when the
   capture falls back to the depth-only path (synthesised zero MVs) FG interpolation has
   no camera motion to work with and shadows visibly wobble. With the real camera-MV
   capture the artefact is much smaller but not zero.
3. **Latency.** FG adds one presented frame of latency (classic 2x FG trade-off); we do
   not integrate Anti-Lag/Reflex-style pacing.
4. **Resolution.** Verified at 1920x1080 and 1286x723 render; the earlier 2561x1440
   window size was not re-tested after the final swapchain takeover changes.
5. **VSync pacing.** With FIFO the uplift saturates at the refresh rate (60→120 or
   119→239 presented); unlocked rendering shows the same 2.00x ratio.
6. **Wrap variant unusable** (see above) — the task's preferred API path cannot be used
   with this DLL/driver combination.
7. **UI frame rate.** In the callback route the HUD is drawn once per rendered frame
   (from the shadow ring), so UI animation runs at render rate, not at presentation rate.
   That is the documented trade-off of mirroring the game's GUI target instead of
   re-rendering the UI inside the callback; a static HUD (hotbar, crosshair, hearts) is
   pixel-exact on every generated frame.
8. The Chinese comments in `amd_fg.cpp` were corrupted by a PowerShell encoding
   round-trip during iteration; the file now carries an English design header. Code and
   behaviour are unaffected.

## Interactive-stability guard (2026-12-21, Rust renderer)

The old C++-era `fg_interp_gate_px` mitigation only stops generation above a configurable
pixel-displacement threshold and defaults to off in code. The Rust renderer now also has a
default-on **interactive-stability guard** in `FramegenRuntime::prepare`: it compares the camera
basis/position of consecutive rendered frames and sets `frameGenerationEnabled=false` whenever
the camera rotates by more than 0.05 degrees/frame or translates by more than 0.01 blocks/frame.
After motion stops, interpolation resumes only after two consecutive still frames so both
endpoints of the next interpolated pair are stationary. A reset frame goes through FFX's own
reset path; a missing/degenerate pose fails closed.

`DX12_FG_INTERACTIVE_GUARD=0` (also `false`/`no`/`off`) opts out and restores the previous
policy. Thresholds can be changed with `DX12_FG_INTERACTIVE_GUARD_ANGLE_DEG`,
`DX12_FG_INTERACTIVE_GUARD_TRANSLATE_BLOCKS` and `DX12_FG_INTERACTIVE_GUARD_SETTLE_FRAMES`.
The guard is complementary to `fg_interp_gate_px`; both must allow a frame for generation.
Status/stats lines carry `guard=on|off|engaged|released` plus the last rotation/translation.

This is a mitigation for the owner-reported motion-only white/cloudy overlay, not a proven
root-cause fix; the audit, exact logs, CPU tests and the still-required live A/B are in
[FG-INTERACTIVE-GUARD.md](FG-INTERACTIVE-GUARD.md). Still frames keep the full 2x uplift;
moving/turning frames intentionally present rendered frames only (about 1.0x).
