# Two-client parallel capture fix — presented-frame settle window (2026-12-22)

Status: **fixed in bench entrypoint; focused Vista and full six-scene two-client quality pass
are valid.** The parallel quality lane is no longer blocked by blurred/icon/hotbar
corruption, though it remains a quality-only lane (no fps claims) with moving-shot timing
variation.

## Root cause

Serial matrix captures run the FPS phase before capture; parallel slots skipped it and
entered `P_CAPTURE` on the first frame after warm-up. That immediate present-dump sampled a
not-yet-settled presented swapchain (texture/atlas uploads, RR/FG history, concurrent GPU
presentation), yielding blurred stretched textures, tiny icon overlays, stale/solid-colour
hands and garbage-hotbar frames in one or both slots. The defect persisted with FG off and
with `hud_native=0`, and warnings stayed empty.

## Fix (`Dx12BenchEntrypoint`, bench-only Java)

- Parallel branch now sets `captureStartFrame = frames + PARALLEL_CAPTURE_SETTLE_FRAMES`
  (**45 frames**) instead of `-1`.
- `tickCapture` waits while `parallel && !captureStarted && frames < captureStartFrame`
  before starting capture, giving the presented swapchain/texture/RR/FG state the same kind
  of settle time serial captures implicitly get.
- New pure test `parallelCaptureWaitsForPresentedFrameSettleWindow`; Java build **BUILD
  SUCCESSFUL**, **198 tests**; final jar **3,033,425 B**, SHA-256 prefix
  **`586987907251f7bf`**. Serial matrix path unchanged. No native/ABI/default visual change.

## Verification

1. Focused two-client Vista, intermediate jar `7f1d80ba…`: 8 rows capture OK/warnings[];
   static rings MAE0.74, avenue5.04, wing1.67; moving pan191.3/189.7 MAE13.62 — both valid
   scene frames (slight pan timing difference), no blur/icon corruption.
2. **Full six-scene two-client quality suite** (`q-settle-20261223-*`): **58 rows
   (29×2), all captures OK, all warnings[]**. No blurred/icon/solid-hand corruption; worst
   pairs visually inspected (Foundry lamp-flyover, Cavern pan) both valid scene frames.
   Max slot luma gap6.24 (Atrium ember-apse133.63/127.39); mean slot MAE across shots low;
   static examples Forge hero1.25, Foundry hero1.79, Vista rings0.71/wing0.83, Cavern hero2.92.
   Moving-shot differences are pose/frame timing (Foundry flyover luma106.86/106.92 MAE25.12;
   Cavern pan77.09/77.76 MAE19.11; Vista pan190.67/189.23 MAE11.41), not corruption.
3. Focused Vista rerun with final jar `58698790…`: 8 rows capture OK/warnings[]; avenue
   178.0/178.2 MAE6.24, rings184.2/184.4 MAE0.99, moving pan190.0/190.6 MAE5.69, wing
   159.8/159.7 MAE1.06; both pan frames valid.

## Evidence

`docs/evidence/two-client-probe-20261222/`: `q-settle-<scene>-i{1,2}.jsonl` (12 files,
58 rows), representative clean PNGs (`q-settle-vista-i*`, `q-settle-foundry-...-lamp-flyover`,
`q-settle-cavern-...-pan`), `q-settle-stats.json`, updated summary.

## Limits

- Parallel lane remains quality-only (no fps/mask gates); moving shots still vary with
  pose/crowd timing and should be judged tolerance-only.
- 45-frame settle adds roughly half a second to one second per job; parallel suite remains
  slower than serial matrix for fps purposes and is intentionally not promoted for fps.
- Corruption was not reproduced after the delay in one full58-row pass + two focused Vista
  passes; maintain the diagnostic/quality-only gate, and re-check if capture path/present
  synchronization changes.
