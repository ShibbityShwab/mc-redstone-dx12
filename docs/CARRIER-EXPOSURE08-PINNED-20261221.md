# Carrier exposure 0.8 — cloud-pinned 29-shot paired showcase (2026-12-21)

Status: **clean, cloud-pinned all-scene owner-review evidence.** Supersedes the earlier
clouds-on paired review (`CARRIER-EXPOSURE08-SHOWCASE-20261221.md`) for visual acceptance.
Default remains **1.0**; this is an owner decision.

Evidence: `docs/evidence/carrier-exposure08-pinned-20261221/` — 24 JSONLs (12 control + 12
exposure rows), six paired contact sheets (pinned control left / exposure 0.8 right), and
`paired-report.json`. Code: default-off `DX12_PT_GUIDED_CARRIER_EXPOSURE` knob on main
(`91e7c74`, tests pass); harness cloud pin `f5f334b` / `bf2d0d3`.

## Setup

- **Control:** `pinned-20261221-*`, 29 shots, serial all-on matrix 2560×1440, current build,
  clouds pinned off by `scripts/bench.ps1`.
- **Exposure 0.8:** `pinned08-20261221-*`, same build/options/suite with environment
  `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8` only.
- Both arms: **29/29 captures OK, 29/29 `warnings=[]`** (no Horde control warnings this time).
- Separate fresh launches; geometry counts vary slightly from streaming in some scenes, so
  luma ratios remain the robust measure. Full per-shot JSON in evidence.

## Aggregate paired results (29 shots)

| Metric | Pinned control | Exposure 0.8 | Change |
|---|---:|---:|---:|
| Mean of shot luma means | 109.69 | 99.32 | **−9.45%**, lower in **29/29 shots** (ratios 0.888–0.933) |
| Mean fraction luma ≥220 | 2.627% | 0.774% | **−70.5%** |
| Mean fraction all channels ≥245 | 0.0111% | 0.0033% | **−70%** (worst shot 0.0662%) |
| Mean fraction dark <8 | 0.423% | 0.417% | unchanged; worst shot 1.848%; max increase 0.72 pp |
| Mean shot fps (one-pass, not a perf claim) | 52.85 | 50.92 | −3.6%, within run-to-run noise; knob is a shader multiply |

Per-scene mean luma (control → 0.8): Atrium 119.5→108.3, Forge 63.7→57.3, Horde 104.7→94.1,
Foundry 120.2→108.7, Cavern 88.5→80.6, Vista 174.5→158.7. Fraction luma≥220 fell on 19/29
shots and rose slightly on 9 low-key shots with tiny highlight area (e.g. Forge 0.45%→0.64%);
the aggregate and bright-interior/window/sky shots improve strongly. Mean dark<8 unchanged,
and no shot shows shadow crush; the largest dark increase is Forge pool closeup
0.394%→1.113% and 1.597%→1.740%, still <2%.

## Visual review (cloud-pinned sheets)

Reviewed paired sheets for all six scenes. Atrium: washed quartz/ceilings and bright panel
glare are tamed while glass rose window/vault colours and block textures remain distinct;
gold/quartz highlights no longer blow out. Cavern: blue ice/glass dome retains colour and
depth; white ice stays clean, shadows readable. Vista: pale quartz/ice avenue has richer
contrast and no longer has over-bright white sky/roof bands; cyan/teal structure remains.
Forge/Horde/Foundry follow the same consistent −9% to −10% exposure, with dark interiors still
readable (worst dark<8 1.85%). No HUD, geometry or cloud artifacts are attributable to the
knob (clouds are pinned off in both arms).

## Recommendation

- Keep default **1.0** until the owner approves a visual default change.
- **0.8 is the recommended candidate:** clean 29-shot paired evidence, consistent exposure
  reduction, ~70% reduction in both highlight-band and all-channel clipping pixels, shadows
  preserved, no visible artifacts.
- If approved, change only the default of `DX12_PT_GUIDED_CARRIER_EXPOSURE` (or config default)
  and rerun the pinned showcase + factory gates; no ABI change implied.
