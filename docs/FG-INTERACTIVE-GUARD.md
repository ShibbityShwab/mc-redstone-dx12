# AMD FSR Frame Generation — interactive-stability guard (2026-12-21)

Status: **implemented as a bounded mitigation, CPU-tested, not GPU/live-verified in this task.**
No client launch, deploy, GPU probe, or instance-config edit was performed.

## 1. Reported bug and scope of this change

The user reported a white cloudy overlay (has the character of stale shadows, reflections or
lighting) that lags by seconds while moving/turning, appears reprojected from the bottom of the
screen, slides into place when the camera is still, and repeats on movement. With
`amd_fg=0` (Frame Generation off) two CUA captures taken while moving were clean; single-frame
slow-motion captures with FG on had also looked clean. FG is therefore a provisional primary
suspect, not a proven root cause.

This change is the **interactive-stability guard** for AMD Frame Generation: while the camera is
rotating or translating, generated frames are suspended and only rendered frames are presented.
A still camera keeps the normal interpolation path. It is a mitigation, not a claim that the
underlying temporal-history cause has been reproduced and eliminated.

## 2. Audit results (code-level)

The audit looked at the FG configuration/prepare path, the camera capture and MV compute, the
motion metric and policy, the native prepare/callback wiring, and the Java capture/present path.
No single high-confidence implementation bug was found that by itself explains a seconds-long
lag. The relevant facts are:

| Area | Finding |
|---|---|
| Prepare / Configure | `FramegenRuntime::prepare` increments `frameID` exactly once per rendered frame, writes the per-frame reset into an atomic ring keyed by `frameID`, configures the FI swapchain, and dispatches `PrepareV2` with the captured depth/MV, camera near/far/FOV, camera basis, jitter and frame time. |
| Generation predicate | Before this change generation was enabled for any real capture whose optional `fg_interp_gate_px` pixel-displacement gate was below threshold. With the default `fg_interp_gate_px=0` the gate is off, so small/medium camera motion still interpolated. The gate is also a displacement threshold rather than an explicit "is the camera being controlled right now" signal. |
| Motion vectors | `capture.rs` records a depth copy and render-resolution `R16G16_FLOAT` pixel-space MVs using the **unjittered** `curVP`/`prevVP` and the **jittered inverse VP**, so MVs are jitter-free and consistent with the create flags (`DEPTH_INVERTED`, no `MOTION_VECTORS_JITTER_CANCELLATION`, no `DISPLAY_RESOLUTION_MOTION_VECTORS`). They are camera-only by construction: moving entities, particles, foliage and rapidly changing shading (for example a path-trace preview or temporal denoiser/RR history) are not represented. |
| Reset | Java resets only on level/size change, teleports over 32 blocks in one frame, or a single-frame view jump of roughly 75 degrees. Normal walking/turning does not trigger a reset. Prepare and the callback share the reset ring; the only CPU-testable ordering contract (ring lookup/staleness) passes. Earlier GPU trace evidence in `FG-SHADOW-ARTIFACTS.md` found no reset desync. |
| HUD / colour path | With the default `DX12_FG_HUD=callback` route the blit skips the HUD (`compose_hud = present_callback.is_none()`), so the image FFX reads for interpolation is already world-only; the present callback copies the current buffer and draws the HUD afterwards from the 4-slot shadow ring. If the callback route is unavailable (for example `DX12_FG_HUD=off`), the HUD is composited before prepare and is part of the interpolated image; that is the documented legacy fallback, not the reported white-overlay mechanism and not changed here. `HUDLessColor` remains empty in both routes. |
| Path-trace / RR / NRC signals | Not modified by this change. FFX's FG context only receives the final colour, depth/MV, jitter, camera and frame time; it does not consume RR/NRC/path-trace guides directly. If the overlay is already present in rendered frames (for example an under-converged path-trace preview or RR history), suspending interpolation will not remove it. This is exactly why the guard is also a decisive diagnostic split. |

The direct cause of the user-visible overlay therefore remains **unconfirmed**. The guard removes
generated frames from every moving/turning frame, which is the regime in which the report occurs;
it cannot make an artifact that lives in rendered frames disappear.

## 3. What the guard does

The guard compares the camera basis and position of consecutive **rendered** frames inside
`FramegenRuntime::prepare`:

* rotation: `atan2(sin, cos)` from the trace and skew-symmetric part of the relative camera
  basis (`CameraOrientation::from_basis` → `rotation_delta_deg` in `motion.rs`). This measures
  yaw, pitch and roll without assuming a projection or axis convention and remains accurate for
  sub-degree per-frame rotation;
* translation: Euclidean distance between camera world positions in blocks;
* motion is declared when rotation **exceeds** 0.05 degrees/frame **or** translation exceeds
  0.01 blocks/frame (defaults);
* on motion the guard sets `frameGenerationEnabled=false` immediately and clears the settle
  counter;
* after motion stops, interpolation resumes only after **2 consecutive still frames** (the
  settle window). This keeps both endpoints of the next interpolated pair stationary: the first
  still frame's predecessor was still moving, so enabling generation there would interpolate
  across the motion boundary;
* a reset frame (`reset=true`, also the first frame of a context) is handed to FFX's own reset
  path and is not blocked by stale guard history; the settle window starts again on the next
  frame;
* a missing or degenerate camera basis **fails closed** (no interpolation) unless the guard is
  disabled. Synthetic depth-only captures were already rejected by `interpolation_allowed` and
  never feed the guard;
* `PrepareV2` still runs for every rendered frame, so the depth/MV/camera history stays current
  while generation is suspended; only the per-frame `Configure.frameGenerationEnabled` flag
  changes.

The guard is orthogonal to the existing `fg_interp_gate_px` pixel-displacement gate. Both must
allow a frame for interpolation to be enabled. `amd_fg=0` still bypasses all of this by not
attaching the FG swapchain.

## 4. Environment semantics

| Variable | Default | Meaning |
|---|---|---|
| `DX12_FG_INTERACTIVE_GUARD` | **on** | `0`, `false`, `no` or `off` disables the guard and restores the previous policy (interpolation governed only by capture validity and `fg_interp_gate_px`). Useful for an A/B diagnosis. |
| `DX12_FG_INTERACTIVE_GUARD_ANGLE_DEG` | `0.05` | Per-rendered-frame rotation threshold in degrees; valid range clamped to `0.001..45`. |
| `DX12_FG_INTERACTIVE_GUARD_TRANSLATE_BLOCKS` | `0.01` | Per-rendered-frame camera translation threshold in blocks; valid range clamped to `0.0001..16`. |
| `DX12_FG_INTERACTIVE_GUARD_SETTLE_FRAMES` | `2` | Consecutive still rendered frames required before interpolation resumes; clamped to `1..30`. |

The guard is **on by default** because leaving it off would not mitigate the reported bug. This
is an intentional, documented default behaviour change (not a silent one): movement/turning now
presents rendered frames only; still frames continue to interpolate. `DX12_FG_INTERACTIVE_GUARD=0`
restores the old behaviour. The config key `fg_interp_gate_px` and `DX12_FG_INTERP_GATE_PX` keep
their existing semantics and do not control this guard.

Evidence lines emitted at runtime:

```text
[dx12-fg] interactive guard: ON (rotation>0.050deg or translation>0.010 blocks suspends interpolation; settle=2 consecutive still frames; DX12_FG_INTERACTIVE_GUARD=0 opts out)
[dx12-fg] interactive guard ENGAGED: interpolation suspended — rot=1.234deg (limit 0.050) trans=0.000 blocks (limit 0.010) stillFrames=0 settle=2 frameID=123
[dx12-fg] interactive guard released — rot=0.000deg (limit 0.050) trans=0.000 blocks (limit 0.010) stillFrames=2 settle=2 frameID=126
```

`dx12GetAmdFgStatus` appends `guard=on|off|engaged|released` (after `interpolation=`); the periodic
stats line appends `guard=<state> guardRotDeg=<measured> guardTransBlocks=<measured>`.
Transition logging is rate-limited (first 20 transitions, then every 600th) to avoid log churn
when a player alternates motion and rest at high frame rate.

## 5. Expected runtime behaviour

* **Still camera:** after two consecutive still rendered frames, `frameGenerationEnabled=1` and
  the normal 2x FG uplift returns. Startup, reset and just-stopped motion incur at most two
  rendered frames without generated frames (roughly 8–33 ms at 60–120 rendered fps).
* **Moving / turning:** `frameGenerationEnabled=0` from the first moving frame onward, so
  presented rate equals rendered rate (about 1.0x uplift) for as long as the camera is moving.
* **Not changed:** MVs, jitter handling, `PrepareV2`, reset-ring semantics, HUD present callback,
  provider create flags, shaders, Java, native state wiring, and `fg_interp_gate_px`.

## 6. Verification performed

Commands (offline CPU lane; no GPU lease, no client, no deploy):

```powershell
cargo fmt --all -- --check
.\scripts\test-renderer.ps1 -Package redstone-ffx
.\scripts\test-renderer.ps1 -Package redstone-shaders
.\scripts\test-renderer.ps1 -Package redstone-native
```

Result: formatting and `git diff --check` clean; `redstone-ffx` **157 passed, 0 failed** (GPU
tests remain `#[ignore]`d); `redstone-shaders` 27+12+8+1 passed, exit 0; `redstone-native`
**88 passed, 0 failed, 22 ignored**, exit 0.

New CPU tests:

* `motion::tests::camera_rotation_math_recovers_yaw_pitch_and_roll_angles` — yaw 0/0.25/5/45/90/180°,
  scale normalization, 30° roll;
* `motion::tests::camera_orientation_rejects_degenerate_or_non_finite_axes`;
* `motion::tests::camera_translation_is_euclidean_blocks_and_rejects_non_finite_positions`;
* `framegen::tests::interactive_guard_defaults_on_with_env_opt_out_and_bounded_thresholds`;
* `framegen::tests::interactive_guard_suspends_interpolation_on_rotation_and_translation` —
  first frame, 2-frame settle, sub-threshold stillness, rotation, translation, reset restart;
* `framegen::tests::interactive_guard_fails_closed_on_missing_pose_and_honours_opt_out`.

Not run, and required before claiming the user's symptom is fixed: a live client run with the
default guard on while moving/turning, plus an A/B with `DX12_FG_INTERACTIVE_GUARD=0`. The
decisive observations are (a) whether the overlay disappears while moving with the guard
engaged, (b) whether it returns immediately when the guard is opted out, and (c) whether it also
persists with `amd_fg=0`. If (a) is negative, FG interpolation is not the cause and the
remaining suspect is rendered-frame temporal content (path-trace preview/RR/NRC history or
another renderer/compositor path).

## 7. Residual risk

* The guard intentionally eliminates generated frames during **all** camera motion, not only
  high angular velocity; the 2x uplift is now a still-frame-only benefit under the default.
  This is the main performance trade-off and the reason the opt-out is documented.
* Pure FOV changes without rotation/translation (for example the tail of sprint FOV easing after
  the camera stops) are not measured by this guard. The existing `fg_interp_gate_px` pixel-level
  motion metric covers projection-induced displacement when configured.
* Thresholds are frame-rate dependent angular/travel deltas. An idle camera that micro-jitters
  above 0.05°/frame or 0.01 blocks/frame would keep interpolation suspended; raise the threshold
  variables or opt out after confirming that still-frame FG is desired.
* The guard compares the camera basis supplied through `PrepareInputs` / the Java
  `DlssFrameCapture` path. A wrong-but-finite camera basis would defeat the measurement; the
  capture already rejects non-finite blocks and the guard fails closed on missing/degenerate ones.
* No runtime/GPU validation was allowed in this task, so the mitigation's effect on the actual
  user overlay is **not verified** here.
