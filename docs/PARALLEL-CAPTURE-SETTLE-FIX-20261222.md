# Two-client parallel capture fix — presented-frame settle window (2026-12-22)

Status: **blurred/icon/hotbar present-dump corruption fixed by the 45-frame settle; round37
found a second, independent issue (stale p2 slot copy causing wrong block palette). Bench
now rebuilds each slot copy fresh from the primary; a fresh full pass still had one
intermittent Vista wing palette divergence and one transient Horde settle warning.**
Parallel remains diagnostic/quality-only, not promoted as fully clean; see
`docs/TWO-CLIENT-PARALLEL-PROBE-20261222.md` and the round37 correction below.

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

## Round 37 correction — stale slot copy + residual palette divergence

Re-inspecting all slot images (not only moving outliers) showed round36's full pass still
contained **wrong block palettes in slot2** (Atrium purple/green ornaments instead of
teal/gold columns; Vista wing purple floor instead of cyan). This was valid-shaped frames
with wrong textures, not the earlier blurred/icon garbage. Root cause: an old existing
`DX12-26.4-factory-p2` instance copy carried stale instance-side visual state; bench only
refreshed mods/dll/save. A freshly created p2 rendered matching palettes.

`scripts/bench.ps1` `New-InstanceCopy` now closes the harness-owned p2 launcher wrapper,
removes the old slot directory (with retry), recreates it fresh from the primary, and
mirrors the FrozenAB2 save with robocopy excluding the per-process `session.lock`. Paths
remain the same generated slot; user save and primary instance are never modified.

- Focused Vista with rebuilt slot (`q-freshp2b`): 8 rows warnings[]; wing **160.4/160.4
  MAE0.86**, rings MAE0.77, avenue MAE5.30, moving pan MAE8.19.
- Full fresh-rebuild pass (`q-settle5`, final jar): 58/58 captures OK; **57/58 warnings
  empty** (one transient Horde i1 `crimson-lava-night` settle timeout). Mean slot MAE4.74;
  Atrium hero120.84/120.75 MAE0.97, Forge hero54.28/54.20 MAE0.84, Horde hero140.17/140.23
  MAE0.97, Foundry hero139.59/139.70 MAE0.84, Cavern hero95.97/95.82 MAE1.36, Vista rings
  184.37/184.71 MAE0.83. Most earlier wrong-palette Atrium frames are fixed by fresh slots.
- **Residual:** Vista wing in the full run still showed i2 purple palette (159.91 vs 136.30,
  MAE16.38), while focused fresh Vista runs matched (160.4/160.4). This is not blurred/icon
  present-dump corruption; likely animated/world-state timing in sequential full-suite runs,
  not fully isolated. Parallel lane remains diagnostic-only and is not claimed fully clean.

## Round 38 — sequence probe clean; wait for exiting slot javaw before rebuild

- `q-seq` fresh reset, final jar `58698790…`, fresh rebuilt slots, **Cavern then Vista**:
  both jobs passed warnings[]; Cavern hero95.8/95.9 MAE0.93, tunnel77.0/77.0 MAE1.18,
  pan76.8/76.9 MAE3.41; Vista avenue178.2/178.3 MAE3.12, rings184.3/184.4 MAE0.58, moving
  pan190.7/190.9 MAE8.64, **wing159.8/159.8 MAE0.86**. So the q-settle5 purple wing is
  intermittent, not deterministic from a preceding Cavern job.
- Hardened `New-InstanceCopy`: after closing the p2 launcher wrapper it now waits (up to
  8 s) for any previous slot `javaw` to exit before deleting/copying the slot directory,
  preventing half-updated save/texture state; force-stops only the exact harness-owned
  slot process if still alive at deadline. Syntax parsed. Parallel remains diagnostic-only
  until repeated clean full passes; serial matrix unaffected.
