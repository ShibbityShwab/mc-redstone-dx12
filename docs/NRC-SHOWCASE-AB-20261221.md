# NRC on/off showcase A/B — cost and image evidence (2026-12-21)

Status: **paired serial runtime A/B complete on all six showcase scenes; NRC-off is a large
measured GPU/fps win with no global exposure change. Defaults remain unchanged.**

Evidence: `docs/evidence/nrc-showcase-ab-20261221/` (all 12 JSONL files, aggregate report,
hero on/off contact sheet). Run: `python eval/evalctl.py run --suite .eval/nrc-cost-ab.json`,
12 serial matrix jobs, factory-owned instance, 2560×1440, all-on showcase overrides, same
main jar/DLL within the batch, `rt_nrc` switched only between 1 and 0. Order alternated by
scene (Atrium on→off, Forge off→on, Horde on→off, Foundry off→on, Cavern on→off, Vista
off→on). All 58 runs × rows: **capture.ok=true, warnings=[]**, geometry capture deltas mostly
zero with some streaming activity (recorded below).

## Aggregate results

| Scene | fps NRC on → off | fps Δ | GPU frame mean ms on → off | Δ ms | nrc_update mean ms | Luma mean on → off | Luma p99 on → off |
|---|---:|---:|---:|---:|---:|---:|---:|
| Atrium | 43.54 → 59.24 | **+36.1%** | 21.63 → 14.22 | −7.40 | 8.09 | 132.37 → 132.15 | 226.04 → 225.98 |
| Forge | 44.68 → 59.34 | **+32.8%** | 21.50 → 14.30 | −7.20 | 8.06 | 63.57 → 63.72 | 219.03 → 218.85 |
| Crimson Horde | 51.62 → 98.94 | **+91.7%** | 16.18 → 7.16 | −9.02 | 10.13 | 105.07 → 103.98 | 223.43 → 223.70 |
| Redstone Foundry | 58.42 → 105.11 | **+79.9%** | 15.08 → 7.81 | −7.28 | 8.97 | 120.20 → 120.48 | 220.26 → 220.27 |
| Crystalline Cavern | 55.75 → 87.03 | **+56.1%** | 16.45 → 8.89 | −7.56 | 8.53 | 101.81 → 101.38 | 218.23 → 218.64 |
| Vista Skyloop | 66.55 → 89.70 | **+34.8%** | 13.87 → 5.98 | −7.88 | 9.25 | 180.61 → 179.97 | 226.91 → 227.16 |
| **Mean** | **53.43 → 83.23** | **+55.8%** | **17.45 → 9.73** | **−7.72** | **8.84** | 131.9 → 131.4 | within 0.3 per scene |

GPU timing rows were clean (`anomalies=0`, drop counters zero in all captures). The GPU-frame
reduction matches the removed `nrc_update` pass mean/p50 on every scene (e.g. hero-scale
Atrium earlier matched-geometry A/B: 16.51→9.68 ms, 59.68→75.35 fps).

## Geometry / attribution caveats

- Atrium and Forge pairs were close to geometry-matched; all rows reported `tlas=yes`.
- Streaming/terrain counts differed between launches in several scenes (the world streams
  chunks differently under different frame rates): e.g. Vista hero on had
  `sections=160/built=257/tris=302,512` vs off `93/113/68,738`; Foundry hero differed by ~4%
  tris; Horde/Foundry/Cavern rows had nonzero captureDelta uploads. Therefore the **GPU pass
  delta** is the defensible NRC cost measurement; fps deltas are directionally strong but
  partly confounded by scene streaming. Do not treat the single-pass fps percentages as
  precise NRC-only speedups without a settled-geometry repeat.
- Static-shot pixel differences between paired launches ranged from MAE **0.70 to 9.33/255**
  (most ~0.7–4.6) with global luma/p99 within ~1 unit. Moving shots are not comparable
  pixel-wise because separate launches run different motion frame counts and crowd/animation
  phases (Atrium pan 270 vs NRC batch moving frames, Horde/Foundry moving crowds/pistons).
  Some static differences also include animated campfires/water/crowd frames and path noise.
- This test does **not** validate the long-warmup NRC deadband/training-only protocol or a
  default flip. It tests full NRC on vs off at the showcase baseline. It complements
  `docs/NRC-DEADBAND-AB-PROTOCOL-2026-12-21.md` and the earlier five-arm Atrium exposure A/B.

## Conclusion and recommended next step

NRC costs **8.1–10.1 ms** per frame across all six scenes and cuts rendered fps by 25–48%
relative to NRC-off in this batch (inverse: +33–92% when off), while global exposure/luma is
essentially unchanged on every scene. That makes NRC a prime candidate for a considered
default/cost policy change or closed-gate cadence **after**:

1. a settled-geometry, repeated/counterbalanced A/B (same section/tris, captureDelta zero) to
   remove streaming confounding and pin exact fps gains;
2. long-warmup convergence/flicker validation of the deadband/cadence path (if using cadence
   instead of plain off);
3. owner review of static-shot differences and emissive/night scenes at full resolution.

No default changed: `rt_nrc=1`, `nrc_res_div=1`, `nrc_train_every=1`, exact-zero deadband.
The NRC protocol/analyzer is integrated and ready for the long-warmup follow-up.
