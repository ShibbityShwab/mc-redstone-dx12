# Guided carrier exposure A/B — look candidate and limits (2026-12-21)

Status: **default-off Java knob implemented + CPU-tested; paired runtime A/B executed on the
Atrium hero. Candidate mitigates the highlight-dominated washout; no default change.**

Code commit: `91e7c74` on main (cherry-picked from `swarm/carrier-look` `4c92a4e`). Mechanism
and env contract: `docs/CARRIER-LOOK-KNOB-2026-12-21.md`. Evidence:
`docs/evidence/carrier-exposure-ab-20261221/` (contact sheet and three PNG/JSONL pairs).

## Run setup

Three serial 2560×1440 factory matrix launches of the Atrium hero-only slice
(`.eval/scenarios/atrium-hero-qa.json`), same main jar (195 Java tests) and native DLL, same
all-on overrides as the baseline. Only `DX12_PT_GUIDED_CARRIER_EXPOSURE` differed: unset
(1.0), 0.8, 0.65. All three rows were geometry-matched: `203 sections / 422 built /
325,478 tris / tlas=yes`, `captureDelta` all zero, `warnings=[]`, capture ok, same camera.
GPU timing was clean.

Note: this batch's geometry (`203/422/325,478`) differs from the earlier Atrium A/B batch
(`202/421/321,732`) after the factory smoke/world reset; therefore only arms within this batch
are compared. Do not mix absolute luma between batches.

| Arm | fps | GPU frame mean ms | Mean RGB | Luma mean | p50 | p90 | p99 | Luma ≥200 | ≥220 | ≥235 | dark <8 |
|---|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Control 1.0 | 56.93 | 16.71 | 121.89, 126.96, 122.30 | 126.22 | 123.90 | 224.91 | 234.14 | 14.10% | 11.17% | 0.12% | 0.00% |
| Exposure 0.8 | 60.34 | 16.43 | 111.85, 115.54, 110.11 | 114.48 | 111.65 | 204.98 | 219.52 | 12.45% | **0.89%** | 0.02% | 0.01% |
| Exposure 0.65 | 58.39 | 16.31 | 101.20, 105.86, 101.76 | 104.36 | 100.93 | 188.70 | 220.52 | **2.14%** | 1.53% | 0.00% | 0.06% |

Mechanism log from the 0.65 arm (factory `latest.log`):

```text
[rt-path-trace] primary emission=RGBA16F 2560x1440 native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6 additive=linear-HDR; sky=0
[rt-path-trace] guided carrier exposure=0.65 env=DX12_PT_GUIDED_CARRIER_EXPOSURE (default 1.0; applied to sRGB-decoded raster carrier before guided modulation/emission; DX12_PT_PRIMARY_EMISSION_SCALE remains independent)
[rt-path-trace] path signal mode=nrc-only env=DX12_PT_SIGNAL_MODE request=auto (...)
```

## Reading

- The controller path works exactly as intended: at default 1.0 the generated shader source is
  byte-for-byte unchanged (tests), no new log is emitted; at non-default only the carrier decode
  statement gains the linear multiplier. Full-primary is unaffected.
- **0.8** removes almost all highlight-band overload relative to control: luma ≥220 falls from
  11.17% to **0.89%**, ≥200 from 14.10% to 12.45%, p90 falls 224.9→205.0, while dark <8 stays
  0.01% and mean luma drops only 9.3% (126.2→114.5). The 0.8 image keeps white/gold detail and
  looks less pastel without crushing shadows.
- **0.65** lowers overall luma by 17.3% and p90 to 188.7; luma ≥200 drops to 2.14% but dark
  <8 remains only 0.06%. It is a stronger, slightly darker look; 0.8 is the better first
  candidate for owner review on this pose.
- These are **global uniform-exposure** changes, not a full tone-mapping/material solution.
  They do not create path-traced primary radiance, do not fix missing shadows/reflections, and
  were not yet reviewed on the other five showcase scenes or at midnight/vanity poses.
- The independent emission term is deliberately not scaled; at lower carrier exposure it
  becomes relatively more prominent. This orthogonality was tested and documented, and a
  future look default would need emissive-scene review.

## Decision / next acceptance

- Default remains **unset / 1.0**; no shipped config, GUI, or default was changed.
- Owner decision needed before making 0.8 a default: review the contact sheet, then run the
  full six-scene showcase serial baseline with `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8` and
  compare all 29 shots, especially Forge/Foundry/Cavern night/emissive views, plus a real
  camera-motion clip to check the look stage does not introduce pops.
- Java build/test in main after cherry-pick: `BUILD SUCCESSFUL`, **32 suites / 195 tests, 0
  failures/errors/skipped** via isolated worker `carrier-look`.
