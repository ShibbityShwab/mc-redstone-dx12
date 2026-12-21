# Full-primary runtime validation — relocated pack + history validity knob (2026-12-21)

Status: **history-validity runtime path exercised and confirmed to change output, but
full-primary remains far from acceptable even with the relocated calibrated pack.** Default
guided preview unchanged; full-primary stays env-gated opt-in and is not a candidate.

Evidence: `docs/evidence/full-primary-runtime-knobs-20261221/` (four JSONLs, two hero PNGs,
val0-vs-val1 contact sheet for all five Atrium shots, summary).

## Arms

All runs `DX12_PT_FULL_PRIMARY=1`, Atrium all-on cloud-pinned 2560×1440:

1. Hero QA `fp-r17-nopack` — no pack, defaults.
2. Hero QA `fp-r17-pack` — relocated calibrated RedstonePBR pack (`6cff2716…`), defaults.
3. Full Atrium `fpval-r17-0` — relocated pack, history validation unset.
4. Full Atrium `fpval-r17-1` — relocated pack, `DX12_PT_FULL_HISTORY_VALIDATE=1`.

Mechanism log: `preview mode=FULL_PRIMARY env=DX12_PT_FULL_PRIMARY=1 exposure=1.0
autoExposure=on autoKey=0.1 tonemap=aces denoise=1.0; Stage-C linear-HDR preview history
active: 2560x1440 (camera-continuous, relative HDR clamp, 0.65 history mix)`.
All arms: capture OK, `warnings=[]`; geometry identical `202 sections / 421 built /
325,756 tris`.

## Results

### Relocated pack vs no pack on full-primary hero

| Arm | Luma mean | p99 | all≥245 | dark<8 | fps (one-pass context) |
|---|---:|---:|---:|---:|---:|
| No pack full-primary | 73.3 | 253.2 | 4.51% | 33.69% | 38.4 |
| Relocated calibrated pack | 75.1 | 252.9 | 4.19% | 31.27% | 37.9 |
| Guided preview control (reference) | 122.6 | 234.1 | 0.02% | 0.05% | ~49 |

- Pack changes material response (`MAE 14.0/255`, p99 diff162) but does not fix full-primary.
- Both images are severely blocky/ragged with large black holes, harsh clipped windows and
  broken edges; visual review of both hero PNGs confirms neither is usable.

### Full Atrium history validity sweep (relocated pack)

| Shot | val0 luma / p99 / all≥245 / dark<8 | val1 luma / p99 / all≥245 / dark<8 | Guided control luma / p99 / dark<8 | val0-vs-val1 MAE / p99diff / >10% pixels |
|---:|---|---|---|---|
| 0 | 77.2 / 253.0 / 4.40% / 26.50% | 74.9 / 252.9 / 4.36% / 33.29% | 122.6 / 234.1 / 0.05% | 14.23 / 172 / 34.69% |
| 1 | 65.3 / 242.3 / 0.24% / 22.39% | 64.4 / 243.6 / 0.44% / 20.29% | 117.4 / 234.6 / 0.30% | 7.66 / 139 / 16.93% |
| 2 | 85.2 / 252.1 / 3.14% / 29.37% | 85.5 / 252.1 / 3.12% / 30.92% | 113.4 / 233.6 / 0.18% | 14.87 / 193 / 32.32% |
| 3 | 90.2 / 236.2 / 0.00% / 30.62% | 87.3 / 237.0 / 0.02% / 36.31% | 107.1 / 195.1 / 0.09% | 12.55 / 136 / 34.76% |
| 4 | 96.0 / 242.0 / 0.33% / 29.58% | 95.3 / 243.7 / 0.43% / 31.27% | 137.0 / 234.6 / 0.92% | 8.16 / 115 / 22.83% |

- Both arms 5/5 capture OK, warnings empty; fps val0 36.9/28.6/28.6/30.4/28.1 vs val1
  37.2/29.1/29.2/30.2/27.9 (no measurable speed change).
- **The validate knob is active at runtime:** every shot changes substantially
  (MAE7.66–14.87, p99 diff115–193), and the contact sheet shows visibly different speckle/
  hole patterns between val0 and val1.
- **But neither setting is acceptable:** val0 vs guided-control MAE60.7–69.1; dark<8 pixels
  are **20–36%** vs 0.05–0.92% guided; luma is ~40–50 lower; up to 4.4% of pixels are fully
  saturated; contact sheet shows blocky mosaics, giant black holes and blown windows in both
  columns. Validate1 is slightly darker / higher dark fraction in 3/5 shots and does not
  reduce clipping or repair coverage.

## Conclusion / next

- Keep default guided preview; full-primary remains opt-in only, not a visual/perf candidate.
- The runtime-validated history tag works, but the dominant defects are upstream: four-signal
  primary coverage/reconstruction holes and HDR exposure/clipping. Next work would need a
  reconstruction/coverage fix (or temporal accumulation of primary radiance) rather than
  further history-tag tuning.
- Clamp/weight/mismatch-weight combinations were not separately swept; only the validity flag
  was runtime-exercised here. Test pack removed, factory options restored `resourcePacks:[]`.
