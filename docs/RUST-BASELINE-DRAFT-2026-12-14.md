# Rust shipped-profile baseline — draft, 2026-12-14

Source: `bench/matrix-rust-shipped-baseline.jsonl` (git-ignored local artifact).
One launch, all-on effective config (`render_scale=67`, `hud_native=1`, FSR4,
RR, NRC, FG, HDR auto), `-StableSettle`, `-MaxFps 240`, factory instance.

| scenario | fps |
|---|---:|
| t-02000 | 53.27 |
| t-04000 | 221.30 |
| t-06000 | 224.83 |
| t-09000 | 225.31 |
| t-09000 (repeat row) | 232.40 |
| t-12000 | 224.60 |
| t-15000 | 214.59 |
| denoise-on | 219.15 |
| t-09000-after-ab | 217.79 |

The night row is slower (more RT work); the daytime rows sit around 215–232.

## Why this is not the committed baseline

- It is **n=1**, not the ≥3 launches required by the performance guardrails.
- The historically committed C++ baseline is **79.1 fps mean** at a different
  operating point/warmup; these numbers are not comparable.
- `bench/baseline-matrix.jsonl` remains the C++ baseline until a Rust baseline
  is recorded at the same operating point, with A/A spread and cap/vsync/HDR
  metadata.
- Do not replace `baseline-matrix.jsonl` from this draft.
