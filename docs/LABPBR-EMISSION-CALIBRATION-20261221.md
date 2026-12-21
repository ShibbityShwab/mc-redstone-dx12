# LabPBR production pack — additive emission calibration sweep (2026-12-21)

Status: **emission over-drive quantified and calibrated workaround identified; pack not
promoted, defaults unchanged.** On the production RedstonePBR pack, the guided preview's
current additive emission scale (1.0) is ~32× too high for this pack's `_s.A` emitter data:
the clip band falls to the no-pack control level by global scale **0.03125 (1/32)**, and
fully clip-free at scale 0. A per-texel LabPBR emission calibration is the preferred
renderer-side fix; global scale is a temporary workaround because it also scales non-pack
emission.

Evidence: `docs/evidence/labpbr-emission-calibration-20261221/` (six JSONLs, five
representative PNGs, `summary.json`); earlier default/em0 evidence in
`docs/evidence/labpbr-production-pack-20261221/`.

## Setup

- Pack `RedstonePBR-1.0.0.zip` (8,165,166 B, SHA-256 `7d3f56e2…`) installed in factory
  instance `resourcepacks/`; `options.txt` `resourcePacks:["file/RedstonePBR-1.0.0.zip"]`.
- Same Atrium hero-colonnade QA scenario, all-on 2560×1440, cloud-pinned harness,
  `DX12_PT_PRIMARY_EMISSION_SCALE` env varied only per run. Pack removed and options
  restored `resourcePacks:[]` after the sweep.
- Every new arm: **capture OK, `warnings=[]`, geometry identical `202 sections / 421 built /
  324,738 tris`**; mechanism logs on each run confirmed pack consumption
  `sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=4096x4096` and
  `primary emission scale=<value> env=DX12_PT_PRIMARY_EMISSION_SCALE`.
- Prior default-1.0 reference row used a slightly different launch geometry
  (323,976 tris; listed separately, not used for pixel MAE).

## Sweep results

No-pack pinned control: luma 122.60, p99 234.14, luma≥220 11.95%, all≥245 **0.016%**
(vanilla quartz near-white), dark<8 0.046%.

| Pack emission scale | Luma mean | p99 | Luma≥220 | all channels≥245 | dark<8 | MAE vs no-pack control |
|---:|---:|---:|---:|---:|---:|---:|
| 1.0 (prior pack default ref.) | 130.40 | 254.00 | 14.23% | **1.343%** | 0.000% | (geometry differs) |
| 0.5 | 125.26 | 249.96 | 12.85% | 0.709% | 0.016% | 4.12 |
| 0.25 | 125.84 | 242.88 | 12.72% | 0.398% | 0.000% | 4.34 |
| 0.125 | 124.98 | 234.35 | 13.02% | 0.091% | 0.000% | 3.44 |
| 0.0625 | 123.95 | 234.28 | 11.58% | 0.0008% | 0.000% | 2.43 |
| **0.03125 (1/32)** | **122.82** | **234.14** | **11.97%** | **0.0001%** | 0.015% | 1.69 |
| **0.0 (disabled)** | **122.56** | **234.14** | 11.88% | **0.0%** | 0.000% | **1.12** |

GPU frame mean was 16.58–17.06 ms across all arms (noise; not a performance comparison).

## Visual findings

- Scale 0.5/0.25: pack normal maps/detail are clearly visible on columns/floor, but the
  chandelier and several pillar-base/floor regions remain blown out or streaked; p99 still
  243–250 and hundreds/thousands of fully saturated pixels remain.
- Scale 0.125: p99 reaches control level (234.35) but 0.091% all≥245 remains — faint bright
  streaks/bloom still visible around chandelier/pillar bases.
- Scale 0.0625: only 0.0008% all≥245, but residual pale smears near pillar bases and slight
  chandelier bloom are still visible; some residual emission is spatially broad.
- Scale **0.03125**: matches no-pack p99 234.14 and luma 122.82 vs control 122.60; visually
  clean like emission-off with only very subtle warm glow; only 0.0001% all≥245 and max float
  luma 250.75 vs control max 255. This is the best "retain a little glow" point.
- Scale **0.0**: zero fully saturated pixels, p99 234.14, luma 122.56; chandelier texture
  detail preserved and no emission smears. MAE vs no-pack control 1.12 (mostly packed
  normals/material response), versus 1.69 at 1/32 and 4.12 at 0.5.

## Conclusion / recommendation

- Confirmed cause of pack white clipping: additive primary emission from `_s.A` over the
  already-lit guided carrier. The pack's emitter values need roughly **32× attenuation**
  relative to the current additive path, not a small 10–30% nudge.
- **Temporary workaround:** with the production pack, run
  `DX12_PT_PRIMARY_EMISSION_SCALE=0.03125` for subtle glow, or `0` for the cleanest image.
  Both are opt-in env only; shipped default remains 1.0 and the pack remains unpromoted.
- **Preferred renderer fix (next slice):** calibrate per-texel LabPBR emission separately
  (inside the native path-trace emission calculation) so packed emitters can be attenuated
  without disabling vanilla additive emission. No ABI/default change was made here.
- Known pack gaps (missing emission on copper lanterns/amethyst/creaking hearts, custom UV
  rotation/mirrored models) remain open.
