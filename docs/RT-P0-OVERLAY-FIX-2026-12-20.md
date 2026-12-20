# P0 overlay/ghosting fix + AMD Redstone/FSR audit handoff (2026-12-20)

Backlog: [WORK-BACKLOG-2026-12-20.md](WORK-BACKLOG-2026-12-20.md). Full read-only audit reports:
[docs/audits-2026-12-20/](audits-2026-12-20/). Commits: `34abd89`, `0452ad7` (plus earlier
`3511fb0`, `ba829cd`, `107107c`, `8c31d02`).

## What the owner saw

While moving the path-traced live client, the screen showed large directional ghost trails over
trees/terrain, pale washed sky, and dark shadow-like smears. Evidence:
[overlay-ghosting-20261220.webp](evidence/overlay-ghosting-20261220.webp). The subsequent clean
in-world capture after the fixes is
[live-path-trace-fixed-20261220.webp](evidence/live-path-trace-fixed-20261220.webp).

## Root causes found by the swarm

1. **Double tone-map of a display-referred carrier** (proven arithmetically in
   `audits/overlay-detective.md`): the guided composite decodes the RGBA8 world target to linear and
   returns it, then `TONEMAP_PS` applied ACES×0.65 a second time. A lit sky pixel `[181,209,255]`
   mapped to `[177,197,217]`, matching the pale artifact and zero-coverage static sky. Fixed:
   `TONEMAP_PS` and `PathTraceToneMap.finish` now only sRGB-encode; test pins sky round-trip.
2. **Garbage `motionVectors.z`**: the path-trace-owned G-buffer used the legacy `prevW+12`
   translation-column shortcut. Guide readback showed `meanZ=-10.537` on a still pose with zero
   pixel motion. Fixed: maskless/path-trace G-buffer calls now always use true previous view depth
   (W row + previous−current camera delta). Evidence: `prev-depth=OPT-IN` in gbuffer log.
3. **Path-trace rays did not match the raster projection**: rays used an unjittered/unbobbed
   static-option-FOV basis, while guide MVs, capture depth and RR `jitterOffsets` came from the
   jittered, bobbed, dynamic-FOV frame. Fixed: `PathTraceConstants` grew to 18 float4 rows (288 B,
   512 B ring slot) with `CameraInvViewProj`; primary rays are reconstructed from the raster
   capture's jittered inverse view-projection. GPU-probe camera constants updated.
4. **Missing RR motion/cut/resize lifecycle**: Rust RR never reset on camera motion (the C++
   `rt_motion_policy.cpp` RR entry was never ported); `dlss_reset` did not reset the path-trace RR
   runtime; resize/route gaps were not tracked and a too-small provider context silently disabled
   path-trace RR forever. Fixed: new `MotionStage::RayRegen` with tighter 64/32 px band,
   path-trace RR reset on `dlss_reset`, last-size continuity reset, same-frame wait-idle + shutdown
   + recreate on resolution growth.
5. **FG `fg_interp_gate_px` was a stats-only no-op** and synthetic zero-MV captures still enabled
   interpolation. Fixed: `PrepareInputs` carries the shared motion estimate + synthetic flag;
   `interpolation_allowed()` blocks interpolation above the render-height-scaled gate and on
   synthetic/invalid captures. Unit tests cover thresholds/safety; bench scenario push was wired
   to the live native setter.

## Supporting fixes in the same pass

- `rt_path_trace=1` alone now starts material-table upload (previously only `rt_lighting`/`rtx_lights`).
- Reflection band-statistics readback is one-shot (was `device.wait_idle` every 120 frames with
  `rtx_reflections=1`).
- Camera block built once per rendered frame; the second build in hybrid previously advanced
  `prevViewProj` twice so legacy RR saw `prev==current`.
- Descriptor scratch arrays reused in `Dx12ShaderPackRenderer.pushDescriptors`; identical
  texture/uniform rebinding no longer dirties the pass backend; dirty is cleared only after a
  successful native push.
- `packed_vertex.rs`: typed per-corner atlas UV, RGB, brightness, lightmap, palette UVs and Newell
  face normals; padding-mutation invariance + golden tests (foundation for true textured path hits;
  not yet consumed by renderer/SRV).
- Scripted camera-motion benchmark hook (`motion` per scenario) + two scenarios; JSONL records
  frames applied and yaw/pitch start/end. Bench/factory whitelist exposes FG gate, FSR upscale
  mode/sharpness, NRC gain/res_div, hand strength.

## Evidence after fixes

- Live path-trace client: clean blue sky and no visible trails in frames inspected after stage-4
  motion resets (64 px threshold) fired repeatedly during owner testing.
- Final-build 1440p all-on path-trace smoke before motion gate: 125.2 fps, clean capture
  `bench/matrix-overlay-fix-check-path-trace-smoke.png`.
- Moderate scripted motion (0.8°/frame yaw, 0.15°/frame pitch, 1440p all-on, FG gate 48):
  **108.6 fps**, capture `bench/matrix-motion-fixed2-1440-path-trace-motion-smoke.png` clean,
  `motion.framesApplied=236`, `yawAppliedDeg=-171.2`, `pitchAppliedDeg=11.8`.
- Fast scripted motion (4°/frame yaw): **84.6 fps**, RR reset band crossed repeatedly; FG gate
  logged `[dx12-fg] motion gate ENGAGED: interpolation disabled — p99Px=120.9 gatePx=48.0
  (threshold 64.3 px at render height 964), synthetic=false` and released when motion stopped.
  Capture `bench/matrix-motion-fast2-1440-path-trace-motion-fast.png` clean.
- Final integrated build (`b3937fe686201a24`, after descriptor reuse, typed decode and motion
  harness): path-trace all-on 1440p smoke **113.0 fps** (`bench/matrix-final-swarm-live.jsonl`),
  live screen clean blue sky/no trails — [final-swarm-live-20261220.webp](evidence/final-swarm-live-20261220.webp).
  Final default-hybrid factory smoke `RUN-20261220-202240-30ef17` passed 10/10 on retry at
  **106.1 fps** (−10.7% vs committed baseline, within the 15% gate; masks raw +1.4%, resolved
  +1.0%, hand intentionally skipped). First attempt was 92.9 fps, again demonstrating the
  foreground/FIFO validity problem tracked as X-032.
- Rust workspace tests pass (redstone-rt lib 134 pass/1 ignored, ffx 115, shaders 27+12, native
  suite, etc.); Java JUnit 69/69 pass; check self-test 43/43 pass; final factory smoke passes.

## Not done — the real remaining backlog

The audits show the renderer is **not** yet a complete AMD Redstone/FSR implementation or a
full path tracer. Top open items (full list and acceptance in `WORK-BACKLOG-2026-12-20.md`):

1. **RR 1.2.1 albedo contract + path-hit guides** (F-011/P0): four signals still bake primary
   albedo/F0; guides are raster-derived; indirect alpha is constant; material IDs need normalizing.
   Correct demodulation/reapply and path-hit G-buffer guides before judging path-trace quality.
2. **Full path tracing** (P-020..P-024): consume packed UV/color/light attrs via parallel SRV +
   barycentrics; bind atlas/LabPBR base/normal/roughness/metal/emissive/alpha cutout; real entity/
   block-entity/particle/held-item TLAS geometry + motion; shared sky/atmosphere/clouds; optical
   water/glass transport; NEE/MIS correctness.
3. **FSR4 tuning/contract** (F-010): FSR4 sharpening is hardcoded off and UI sharpness goes only to
   fallback CAS; query/set provider key-value tuning defaults; real frame delta; HDR/PQ flags;
   exposure/reactive/transparency inputs; quality enum truth.
4. **RR provider tuning/validation** (F-011): seven key-value/default-query keys unused; debug view/
   validation not exposed; hard-coded constants; context/worker lifecycle cleanup.
5. **NRC** (F-013): path-trace branch skips NRC entirely while `rt_nrc=1`; NRC still trains its
   private emitted grid, not path-traced indirect; integrate prediction/training ordering or gate
   honestly and remove dead work.
6. **UI/config truth** (F-014): remove/relabel dead FG built-in interpolation controls, NRC claims,
   stale sharpness wording; ensure every visible control reaches native.
7. **D3D12 performance** (X-030/033): material snapshot/upload storm (15.95 B cell visits + 354
   full-queue waits in one audited session), 99 pipeline creations / 9.07 s startup, ~100.9 MiB/frame
   RR writeback copies, persistent upload staging, per-frame descriptors, async GPU timestamps and
   per-frame percentiles / foreground validity in benchmark rows.
8. **Validation and full matrix** (Q-040/041): validation-layer/DRED sweep of maskless path-trace
   route, full paired all-on/per-feature matrix, owner visual review. Shipped defaults remain
   owner-gated; repo default is still hybrid (`rt_path_trace=0`, `fg_interp_gate_px=0`).
