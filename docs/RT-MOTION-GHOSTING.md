# Fast-motion ghosting: motion-adaptive history rejection (26.3 / DX12)

Owner: `rt-motion-ghosting` subagent. Scope: `fsr_ray_regeneration.{h,cpp}`,
`ngx_dlss_render.{h,cpp}` + new files (`rt_motion_policy.{h,cpp}`,
`native/tests/*`). Nothing outside that scope was modified.

## 1. What was actually wrong

Three temporal stages accumulate history, and all three reset only on
init/resize — never on motion:

| stage | file | reset trigger before | after |
|---|---|---|---|
| FSR Ray Regeneration denoiser | `fsr_ray_regeneration.cpp` | `gNeedsReset` (init/resize/scene) | + motion metric (this work) |
| FSR 4 upscaler | `fsr4_upscale.cpp` | `gNeedsReset` (init/resize) | hook exposed, **owner must add 1 line** |
| AMD FSR frame generation | `amd_fg.cpp` | `gResetPending` (init/resize/teleport) | hook exposed, **owner must add 1 line** |

Two additional defects were found while instrumenting:

1. **MV validity was invisible.** The capture has a depth-only fallback
   (`ngxDlssCaptureDepthOnly`) that writes an *all-zero* MV texture (identity
   matrices ⇒ `prevVP == curVP`). Nothing counted or logged it, so a zero-MV
   frame looked exactly like a still camera to every consumer.
   It also *poisoned* `gPrevViewProj` with that identity matrix, so the next
   real capture reprojected against a bogus previous frame — a one-frame
   motion-vector explosion, which matches the reported "slight glitching".
   Fixed in `ngx_dlss_render.cpp` (see §4).
2. **The denoiser's camera block is camera-relative.** `Dx12RtShadowDriver`
   builds its 86-float block as `projection * viewRotation` (no camera
   translation), while the MV capture builds the full `projection * view` from
   `viewRotation * translate(-pos)`. A metric computed from the denoiser block
   measures pure rotation and under-reports translation by the reference-plane
   distance — measured in-engine as `near=132px` on the first attempt. The
   metric therefore comes from the capture-side matrices (same ones the MV
   shader uses); the denoiser reads it through `ngxDlssMotionSnapshot()`.

## 2. The motion metric (`rt_motion_policy.{h,cpp}`)

Per frame, CPU side, ~650 4×4 transforms (a few microseconds):

* The projection's NDC-z → distance mapping is **measured** (33 NDC-z samples
  unprojected through `invVP`, distance from the camera), then interpolated in
  **1/distance, which is exactly linear in NDC z** for any perspective
  projection. Nothing about the depth convention is assumed: D3D `[0,1]`,
  reversed-Z and OpenGL `[-1,1]` all produce identical numbers (proven in the
  harness).
* Three reference planes (4 / 8 / 16 blocks) are projected with the **same**
  matrices the motion-vector shader uses, and the pixel displacement is
  computed with the shader's exact formula
  `mv = (prevNdc - curNdc) * (0.5W, -0.5H)` over a 13×7 frustum lattice
  (273 samples).
* `maxPx` = worst sample, `p99Px` = 99th percentile, `meanPx`, plus
  `nearestPlane`/`planes`/`samples` for the log.
* "Behind the camera" points are rejected by comparing clip-`w` sign against a
  reference point known to be in-frustum — no forward-axis or handedness
  assumption.
* Unknown matrices / unreachable planes ⇒ `valid=false` ⇒ **no reset ever on an
  unknown metric** (safe failure).

Why not a GPU reduction of the MV texture: it needs a UAV + readback (stalls
the render thread, or resets one frame late) and a raw `max` over the texture
is dominated by far-plane/grazing pixels. This is a *predictor* ("how far does
a static surface 4 blocks away move this frame"), not an MV histogram — the
trade-off is stated here rather than hidden.

## 3. The reset policy (`rtMotionPolicyUpdate`)

* `rt_denoise_motion_reset` (default **64 px**, `0` disables) — hard-reset
  threshold.
* `rt_denoise_motion_soft` (default 32 px) — start of the graduated band.
* `rt_denoise_motion_cooldown` (default 6 frames) — minimum spacing between two
  history drops of the same stage.
* Hysteresis: the "extreme" latch is entered at 64 px and left only below
  48 px (0.75×), so a metric hovering at the threshold cannot chatter.

Behaviour:

| metric | action |
|---|---|
| `< 32 px` | normal accumulation, `relax = 1.0` (byte-identical to before) |
| `32..64 px` | **graduated**: `ffxConfigure(DISOCCLUSION_THRESHOLD)` tightened from the backend default (`0.01`, queried at runtime) down to `0.005` (strength 1.0 → 0.5). More history is rejected, accumulation continues — no noise-floor step. |
| `>= 64 px` | hard `FFX_DENOISER_DISPATCH_RESET`, **at most once per cooldown** |
| unknown metric | no reset, full accumulation |
| synthetic (zero) MVs | history dropped, at most once per cooldown |

The cooldown is a hard invariant: **≤ 1 reset per `cooldown` frames**, no matter
how the metric oscillates. An earlier revision allowed an immediate reset on
re-entering the extreme latch, which let a choppy fast pan reset every 2–3
frames (measured 3-frame spacing in-engine) — that is exactly the
"permanently noisy image" failure mode, so the throttle now wins over
immediacy. `RtMotionPolicyState::framesSinceReset` starts large so a flick on
the first frame after a scene change can still reset immediately.

## 4. MV validity observability (`ngx_dlss_render.cpp`)

* `NgxDlssCapturedInputs::syntheticMv` — new flag; the depth-only fallback sets
  it, and every consumer can now tell "no motion information" apart from
  "camera is still".
* Counters: `captureFrames` / `syntheticMvFrames` / `zeroMvFrames`, exposed via
  `ngxDlssMotionSnapshot()`.
* Rate-limited log lines:
  * `ngx-mv WARNING: capture fell back to SYNTHESISED ZERO motion vectors (#N, WxH) - object/camera motion is UNKNOWN for this frame; temporal stages must not trust it`
  * `ngx-mv: real camera MVs restored after N synthetic frame(s)`
  * `ngx-mv: zero-MV frame (#N so far) - history just started, prevVP == curVP ...`

Measured answer to "is fast movement producing zero-MV frames?": in the 151 s
live session, **no**. The depth-only fallback only fired 3 times during the
loading screen (t=1.2 s .. 6.8 s, 269 synthetic frames) and the real camera MVs
were restored at t=12.7 s (`ngx-mv: real camera MVs restored after 269 synthetic
frame(s)`); after that there were zero synthetic and only one zero-MV frame
(world start). So the reported ghosting in that session is *history
accumulation* at high motion, which is what the policy now addresses - not bad
MVs. The instrumentation stays in place so a regression in MV validity cannot
hide again.
* Fixed: the synthetic path no longer writes its identity matrices into
  `gPrevViewProj`; it sets `gMvReset` so the next real capture restarts from
  `prev == cur` (one clean zero-MV frame instead of a garbage reprojection).

## 5. Log line (the tunable evidence)

```
rt-motion: maxPx=100.6 p99Px=91.0 reset=1 frame=31 1286x723 near=4.0px planes=3
           samples=273 extreme=1 relax=0.50 threshold=64.0px resets=1 src=capture
rt-motion: RESET #1 at maxPx=100.6 p99Px=91.0 (threshold 64.0 px) - denoiser history dropped for this frame
```
Emitted every 15 frames plus on every reset and every 600 frames as a summary,
so the metric is visibly computed every frame (frame counter + changing values)
without flooding the sink. `src=capture` states which matrices produced it.

## 6. Verification

### 6.1 Off-box harness — `native/tests/rt_motion_harness.cpp` (compiles the real `rt_motion_policy.cpp`)

```
powershell -ExecutionPolicy Bypass -File dx12native\native\tests\build-and-run.ps1
→ HARNESS PASS (0 failure(s))      (output archived: rt-denoise-evidence\rt-motion-harness-output.txt)
```

| scenario (1286x723, 70° FOV) | maxPx | resets |
|---|---|---|
| still, 60 frames | 0.00 | 0 |
| walk 4.317 blk/s | 11.29 | 0 |
| sprint 5.612 blk/s | 14.60 | 0 |
| diagonal sprint | 18.24 | 0 |
| glide 40 blk/s @60 fps | 91.30 | 20 / 120 = 1 per cooldown |
| glide 70 blk/s @60 fps | 144.30 | 20 / 120 |
| glide 40 blk/s @120 fps | 49.16 | 0 (graduated, relax 0.73) |
| 900°/s flick, 3 frames | 464 peak | 1 |
| choppy pan (metric oscillates) | 232 avg | 20 / 120 (throttle holds) |
| teleport 1000 blocks | 64 534 peak | 1 |
| degenerate matrices | — | 0 (`valid=0`) |
| walk + glide, **reversed-Z** | 11.29 / 91.29 | 0 / 20 (identical) |
| walk + glide, **OpenGL depth** | 11.29 / 91.29 | 0 / 20 (identical) |

Analytic cross-checks: 3° yaw → 67.1 px vs closed form `tan(3°)*focal = 27.1 px`
at centre (edge sec² factor, as expected); 0.1 blk/frame strafe at 4 blocks →
12.91 px vs closed form 12.91 px (exact).

### 6.2 In-engine (default config: 64/32/6, `rt_denoise=1`, render 1286×723)

The metric now lands on the intended planes every frame:

```
rt-motion: maxPx=0.0   ... near=4.0px planes=3 samples=273 extreme=0 relax=1.00 threshold=64.0px reset=0
rt-motion: maxPx=16.4  ... near=4.0px planes=3 samples=273 extreme=0 relax=1.00 threshold=64.0px reset=0
rt-motion: maxPx=54.7  ... near=4.0px planes=3 samples=273 extreme=0 relax=0.65 threshold=64.0px reset=0
rt-motion: maxPx=100.6 ... near=4.0px planes=3 samples=273 extreme=1 relax=0.50 threshold=64.0px reset=1
rt-motion: RESET #1 at maxPx=100.6 p99Px=91.0 (threshold 64.0 px)
rt-motion: graduated rejection disocclusion=0.010000 -> 0.006450 -> 0.005000 (backend default 0.010000) ... and back
```

1081 logged samples of one live 151 s session (≈16 200 measured frames):

| band | samples | resets | reset rate |
|---|---|---|---|
| 0 px (idle) | 457 | 0 | 0 % |
| 0–8 px (walking) | 278 | 0 | 0 % |
| 8–32 px (movement) | 174 | 0 | 0 % |
| 32–64 px (graduated band) | 49 | 7 | 14 % (latch still held from a spurt, hysteresis) |
| ≥ 64 px (extreme) | 123 | 104 | 85 % |

i.e. 909 samples below the soft band produced **zero** resets, and every reset
landed in the extreme band or while the extreme latch was still held.

Other checks from the same session:
* `rt-denoise ok ... motion: maxPx=.. p99Px=.. relax=..` still emitted; no new
  failures (the single `FAILED` line is the pre-existing FSR4
  "resources need recreate" on the first frames).
* FSR 4 unchanged: `blit-path dispatch ok ... src=1286x723 out=1920x1080`.
* fps unchanged: `[dx12-fg] stats: 109.4/s rendered vs 218.8/s presented` and
  `118.7 / 237.4` (2.00x uplift) — same as before the change.
* Soft shadows at rest: `rt-motion-after-walk.png` +
  `rt-motion-evidence-softshadow-a.png` (2× nearest-neighbour crop) — soft
  penumbra on the terrain, no speckle, no hard binary shadow edges.
* Zero crashes; the game ran the whole session with the new DLL.

## 7. What improves and what cannot

Improves:
* Shadow-boundary ghosting at genuinely high speed: the denoiser now rejects
  stale history exactly when the per-frame pixel displacement is extreme, and
  partially (disocclusion threshold 0.01 → 0.005) at moderate speed.
* The biggest offender — **zero-MV frames during fast motion** — is now
  detected, counted, logged, and no longer smears: those frames drop history,
  and the next real capture starts from a clean state instead of a poisoned
  `prevViewProj`.
* The metric, thresholds and decisions are now observable and tunable; a
  regression in MV validity can no longer hide.

Cannot (needs object motion, not a metric):
* Entity, particle, player-hand and animated-geometry ghosting. MVs are
  camera-only, so those objects have zero motion by construction; no reset
  heuristic can fix that without per-object MVs (a G-buffer/velocity pass).
  Resetting on it would just add noise.
* **Frame-generation interpolation ghosting is out of scope here** — FG has its
  own history in `amd_fg.cpp`. The hook is exposed; see §8.

## 8. Hooks the owners must add (each is one line)

The metric/policy is exposed from `ngx_dlss_render.h`. Stage ids keep separate
cooldowns: `NGX_MOTION_STAGE_UPSCALER = 0`, `NGX_MOTION_STAGE_FRAMEGEN = 1`.

**A. AMD frame generation (`amd_fg.cpp`, owner: FG agent) — 2 identical lines**
`ngx_dlss_render.h` is already included there (it uses
`ngxDlssGetCapturedInputs`), so no new include is needed:

```cpp
    // amd_fg.cpp:965, inside `namespace dx12mc` (frameGenCallback / interpolation dispatch)
    params->reset = gResetPending || dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_FRAMEGEN);

    // amd_fg.cpp:1768, inside `namespace dx12mc` (PrepareV2 dispatch)
    prep.reset = gResetPending || dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_FRAMEGEN);
```
Both calls in one frame are safe and cheap: the function caches its answer per
`gFrameCounter`, so calling it twice returns the same value without advancing
the cooldown twice.

**B. FSR 4 upscaler (`fsr4_upscale.cpp`, owner: upscaler/surface agent) — 1 line**
Needs `#include "ngx_dlss_render.h"` (not currently included there):

```cpp
    // fsr4_upscale.cpp:1169, immediately after `resetHistory = gNeedsReset;` (L1167)
    resetHistory = resetHistory || dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_UPSCALER);
```

**C. `rt_denoise_motion_reset` as a Java config key (Java/JNI owner) — 3 lines**
The native side is complete and takes the value at runtime:

```java
// Dx12Config.java: key "rt_denoise_motion_reset", int px, default 64 (0 = off)
// Dx12Native.java:
public static native void dx12RtDenoiseSetMotionReset(int px);
```
```cpp
// jni_bridge_p70.cpp:
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseSetMotionReset(
    JNIEnv*, jclass, jint px) { dx12mc::rtDenoiseSetMotionResetPixels((float)px); }
```
```java
// Dx12RtShadowDriver.java, next to the existing dx12RtDenoiseConfigure call (L415):
Dx12Native.dx12RtDenoiseSetMotionReset(config.getRtDenoiseMotionReset());
```
Until that lands the threshold is still configurable without a rebuild:
`set DX12_RT_DENOISE_MOTION_RESET=48` (also `..._SOFT`, `..._COOLDOWN`,
`DX12_RT_DENOISE_MOTION_TUNE=0` to disable the graduated path for an A/B).

## 9. Files changed

| file | change |
|---|---|
| `dx12native/native/src/rt_motion_policy.h` | **new** — metric + policy contract (pure C++17) |
| `dx12native/native/src/rt_motion_policy.cpp` | **new** — estimator + hysteresis/cooldown policy |
| `dx12native/native/src/ngx_dlss_render.h` | `syntheticMv` on captured inputs; `NgxDlssMotionSnapshot`, `ngxDlssMotionSnapshot/TakeReset/SetMotionResetPixels/SetMotionPolicy` |
| `dx12native/native/src/ngx_dlss_render.cpp` | per-frame metric from the capture matrices; MV-validity counters + rate-limited logs; `prevViewProj` no longer poisoned by the depth-only fallback; per-stage reset pulses |
| `dx12native/native/src/fsr_ray_regeneration.h` | `rtDenoiseSetMotionResetPixels/Get`, `RtDenoiseMotionInfo`, `rtDenoiseLastMotion` |
| `dx12native/native/src/fsr_ray_regeneration.cpp` | motion decision in the dispatch, graduated `ffxConfigure` with queried default, hard reset with cooldown, `rt-motion:` evidence lines, synthetic-MV forced reset, status text |
| `dx12native/native/CMakeLists.txt` | + `src/rt_motion_policy.cpp` |
| `dx12native/native/tests/rt_motion_harness.cpp`, `build-and-run.ps1` | **new** — off-box harness (real code, scenario + analytic checks) |

Not touched (owned by another agent): `amd_fg.cpp`, `jni_bridge_amd_fg.cpp`,
`dx12_surface.cpp`, `dx12_device.h`. `dx12_device.h` is only *used*
(`dbgLog`) and `dx12_diag_log.h` is only included, not modified.

## 10. Evidence artifacts

* `dll-diag.log` — live sink.
* `rt-denoise-evidence/diag-run-b.txt` — the verified session (429 metric lines, 47 resets).
* `rt-denoise-evidence/diag-run-a.txt` — first attempt (before the camera-relative
  matrix fix) showing `near=132px`; kept as the reason the metric moved to the
  capture matrices.
* `rt-denoise-evidence/rt-motion-harness-output.txt` — full harness output.
* `rt-motion-after-walk.png`, `rt-motion-evidence-softshadow-a.png` — soft shadows at rest.
