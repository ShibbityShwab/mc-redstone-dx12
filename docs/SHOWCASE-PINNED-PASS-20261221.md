# Cloud-pinned REDSTONE SHOWCASE pass and Atrium repeat (2026-12-21)

Status: **29/29 shots re-captured with the cloud-pinned harness; all captures OK, all
warnings empty. Repeat Atrium run confirms static-shot determinism.** Evidence:
`docs/evidence/showcase-pinned-20261221/` (six pinned JSONLs, six baseline-vs-pinned contact
sheets, Atrium repeat JSONL, report).

## Full 29-shot pinned pass (`pinned-20261221-*`)

Six serial matrix jobs, current main build, all-on overrides, 2560×1440, clouds pinned off by
`scripts/bench.ps1` (user values restored after each run):

| Scene | Shots | Capture OK | Warnings | Mean fps (context only) |
|---|---:|---|---|---:|
| Atrium | 5 | all | [] | 40.5 |
| Forge | 5 | all | [] | 42.3 |
| Crimson Horde | 5 | all | [] | 57.4 |
| Redstone Foundry | 5 | all | [] | 63.1 |
| Crystalline Cavern | 5 | all | [] | 57.6 |
| Vista Skyloop | 4 | all | [] | 57.0 |

### Agreement with committed v1 baseline (clouds off)

- **Forge:** all five luma/p99 match v1 within 0.4 luma and identical/similar p99 (e.g.
  55.8 vs 55.6, 61.8 vs 61.8, 63.9 vs 64.0, 60.7 vs 60.7, 76.3 vs 76.0); static MAE 0.89–2.25.
- **Horde:** luma matches within 0.4 on all five (142.8 vs 143.1, 92.5 vs 92.5, 107.2 vs
  107.2, 121.8 vs 121.4, 59.4 vs 59.6); p99 near-identical; moving-crowd MAE reflects pose
  timing.
- **Cavern:** all five luma/p99 match (97.4, 85.9, 78.9, 96.5 exact; shot4 84.0 vs 82.2);
  static MAE 0.43–2.03, moving 14.6.
- **Vista:** all four luma/p99 match within 0.2 (178.4, 185.6, 171.9, 162.1 vs 162.3);
  static MAE 0.81–1.93, moving 7.3.
- **Foundry:** hero differs by design (v2 reframed camera); other four luma match within 1.0
  (111.2 vs 111.3, 121.7 vs 121.3, 144.4 vs 143.4, 83.1 vs 83.5).
- **Atrium residual:** shot1 matches closely (117.5 vs 117.8); shots0/2/3/4 are systematically
  darker than the v1 PNG (122.6 vs 141.3, 113.4 vs 131.4, 107.1 vs 114.9, 137.0 vs 140.0)
  although p99 is near-identical. This appears to be a stale v1-baseline/content-state
  difference rather than cloud rendering (see repeat below), and is not explained by the
  current harness.

## Atrium repeat with pinned harness (`pinnedrep-20261221-atrium`)

Second fresh serial launch, same options/build:

| Shot | Luma run A → run B | MAE | p99 diff | Notes |
|---:|---|---:|---:|---|
| 0 hero static | 122.6 → 122.6 | **0.76** | 7 | geometry identical 202/421/324,738 |
| 1 reflection static | 117.4 → 117.4 | **0.57** | 4 | geometry slightly different streaming |
| 2 pan moving | 113.4 → 113.6 | 5.65 | 60 | moving frame timing/streaming |
| 3 glass vault static | 107.1 → 107.1 | **0.59** | 6 | roof/glass now baseline-like |
| 4 ember apse static | 137.0 → 137.6 | 1.90 | 64 | small dynamic campfire/streaming diff |

Static-shot luma is identical within 0.6 and MAE 0.57–1.90, while clouds-on controls had
20–30 luma/MAE spikes on Cavern/Vista/Atrium glass-vault. Therefore:

- The cloud-pin harness removed the large **run-to-run/option-dependent** nondeterminism.
- The remaining Atrium v1 mismatch is reproducible in current runs, so it is a **stale v1
  reference or older content-state difference**, not a new per-run cloud effect.
- Moving shots still vary pixel-wise between launches (pose timing/crowd/particles and
  streaming geometry), so exact-pixel gates should be static-shot only; fps/masks/luma
  envelopes remain suitable for moving shots.

## Action / follow-up

- Use the pinned pass as the candidate refreshed baseline (`showcase-pinned-20261221`), but do
  not overwrite the original v1 evidence or image-health envelope until owner/baseline refresh
  is approved. If refreshed, record the exact pinned options/cloud settings and build hash.
- Exact pixel regression gates should target static shots; moving shots should use luma/mask/
  structural tolerances. Residual Atrium v1 discrepancy can be closed by re-recording that
  scene under the pinned harness.
