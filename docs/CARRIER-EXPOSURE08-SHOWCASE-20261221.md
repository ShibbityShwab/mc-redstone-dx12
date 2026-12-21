# Carrier exposure 0.8 — full 29-shot paired showcase review (2026-12-21)

> **Superseded for visual acceptance by `CARRIER-EXPOSURE08-PINNED-20261221.md`**, which repeats
> the 29-shot paired control vs 0.8 comparison under the cloud-pinned harness (both arms
> `warnings=[]`). The cloud anomalies described below were later root-caused to vanilla clouds
> and fixed in `scripts/bench.ps1`; this historical clouds-on evidence is retained for the
> investigation trail.

Status: **owner-review evidence complete on the current build and factory world state.** A
default-off `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8` run was compared against a current-build
no-env control on all six showcase scenes / **29 shots**. Candidate consistently lowers
exposure/highlights without crushing shadows; default remains **1.0** pending owner approval.

Evidence: `docs/evidence/carrier-exposure08-showcase-20261221/` (12 JSONL files, six paired
contact sheets control-left / exposure-0.8-right, `paired-report.json`). Code already on main:
`91e7c74` (`DX12_PT_GUIDED_CARRIER_EXPOSURE`, default 1.0), hero A/B
`docs/CARRIER-EXPOSURE-AB-20261221.md`.

## Setup

- Pilot run: `carrier08-20261221-*`, 29 shots, env `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8`,
  all-on serial matrix at 2560×1440, `amd_fg=1`. All 29 captures OK, all `warnings=[]`.
- Paired current-build control: `carrier00-20261221-*`, same all-on settings without the env.
  All 29 captures OK; 3 Horde control rows reported `settle timeout (TLAS never stopped
  growing)`; exposure-0.8 run had no warnings. Fps is one-pass context only, not a benchmark.
- Geometry/world streaming counts varied slightly between separate launches (some scenes by
  a few sections/tris), so this is not a pixel-exact geometry-matched A/B; luma/exposure ratios
  are tightly consistent across all 29 shots. Control warnings/geometry are preserved in JSONL.
- An `amd_fg=0` full pass was also run as a probe. Content anomalies seen in some scenes
  persisted (so they are **not** FG ghosts), but FG-off exposed vanilla hotbar/crosshair in
  `hud_native` captures; those rows are not used for the look evidence.

## Aggregate paired results (29 shots)

| Metric | Current-build control | Exposure 0.8 | Change |
|---|---:|---:|---:|
| Mean of shot luma means | 114.79 | 104.26 | **−9.2%** (29/29 shots lower; ratios 0.893–0.921) |
| Mean fraction of pixels luma ≥220 | 3.92% | 1.15% | **−71%** |
| Mean fraction all channels ≥245 | 0.0254% | 0.0027% | **−89%** (max shot 0.0538%) |
| Mean fraction dark <8 | 0.325% | 0.327% | unchanged; max shot 1.918% both |
| Mean shot fps (not a perf claim) | 51.81 | 52.15 | no measurable exposure penalty |

Per-scene mean luma (control → 0.8): Atrium 132.2→120.0, Forge 63.6→57.7, Horde 104.4→95.1,
Foundry 120.3→109.1, Cavern 101.3→91.6, Vista 179.9→164.0. Fraction luma≥220 fell in 24/29
shots (rose slightly on five dark/low-key shots, mean still down from 3.92%→1.15%). Shadows
remain readable: worst dark<8 fraction is 1.92% on Forge pool closeup; no shot shows black
crush. The paired contact sheets show richer colour/saturation in Forge/Horde, restored
detail in gold/lava/chandeliers and Vista's over-bright white sky bands.

## Execution / reproducibility defect found in the full-showcase pass

Comparing the new runs with the committed v1 baseline revealed **scene-content differences
that are present in the current-build control too** and therefore are not caused by exposure:

- Atrium `atrium-glass-vault`: v1 baseline showed the blue stained-glass roof; current-build
  control and 0.8 both show a mostly white/grey ceiling in that pose (control luma 148.9,
  exposure 0.8 luma 135.1; historical baseline 114.9).
- Cavern hero/tunnel-exposure and Vista colossal-rings: current-build control and 0.8 both
  show large pale translucent ceiling/plane geometry that was absent/different in v1
  baseline (e.g. Cavern shot 0 control luma 121.1 → 0.8 110.0; v1 baseline 97.4).
- The differences persist with FG off and have `warnings=[]`; geometry counts can match
  closely (Cavern shot0 `21/47/45,726 tris` all three) yet the pictures differ.

This means the historical baseline is **not currently reproducible at the shot-content level**
for some scenes, independent of the exposure knob. Possible causes (not yet isolated): world
template / scene-build command timing or leftover block state, chunk streaming/lighting state,
or a renderer glass/cloud/terrain difference between baseline and current build. It is a
showcase evaluation blocker: a future regression gate must compare against a paired
same-build control or first fix scene-build determinism; absolute pixel/histogram comparisons
against the v1 PNGs are unsafe until then.

## Recommendation

- Keep `DX12_PT_GUIDED_CARRIER_EXPOSURE` default **1.0**; no shipped default changed.
- **0.8** is a viable owner-review candidate: consistent −9% luma, ~−71% highlight-band pixels,
  no crush, no visible HUD/geometry damage attributable to the knob, and no fps penalty.
- Before promoting 0.8, resolve the showcase scene-content reproducibility defect above so an
  all-scene acceptance baseline is trustworthy, then re-run the paired suite (ideally repeated
  and settled) with the same control/0.8 sweep.
