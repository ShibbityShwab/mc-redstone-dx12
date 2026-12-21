# Showcase scene-content reproducibility — cloud-layer root cause and bench pin (2026-12-21)

Status: **major root cause isolated and benchmark harness fixed; residual per-shot differences
remain smaller.** The pale overlays/roof washout seen in current-build controls on Atrium
glass-vault, Cavern and Vista were **vanilla cloud-layer rendering intersecting the sky-build
arenas**, not exposure, LabPBR, FG, or missing geometry.

## Symptoms

Current-build serial controls (`carrier00-*`, all-on, `warnings=[]`) differed from committed
v1 baseline content by huge brightness on sky-facing poses:

- Atrium shot 3 `atrium-glass-vault`: baseline luma mean 114.9, blue glass roof; control
  luma 148.9 with pale/white roof haze.
- Cavern hero/tunnel: baseline 97.4/96.5; control 121.1/119.6 with large pale ceiling slabs.
- Vista colossal-rings: baseline 185.6; control 208.0 with a huge pale translucent sheet.

The difference persisted with `amd_fg=0`, with geometry counts matching exactly (e.g. Cavern
shot0 `21 sections / 47 built / 45,726 tris`), and was independent of the carrier-exposure
knob. Factory options had `renderClouds:"true" cloudRange:128` after factory world/smoke
resets; the historical shipped options snapshot had `cloudRange:64`.

## Controlled option tests (factory instance, serial hero/scene controls)

| Option test | Atrium shot3 luma | Cavern shot0 / shot3 luma | Vista shots 0–3 luma |
|---|---:|---|---|
| v1 baseline | 114.9 | 97.4 / 96.5 | 178.4, 185.6, 171.9, 162.3 |
| Control `renderClouds:"true", cloudRange:128` | 148.9 | 121.1 / 119.6 | 178.4, 208.0, 172.2, 161.2 |
| `cloudRange:64` only | 148.7 | 120.8 / 119.5 | (not run — no effect on A/C) |
| `renderClouds:"fast", cloudRange:64` | 188.1 | (not run) | 179.3, 186.9, 175.3, 168.6 |
| **`renderClouds:"false"`** | **107.1** | **97.4 / 96.5** | **178.4, 185.5, 172.1, 162.2** |

- With clouds off, **Cavern luma/p99 and all four Vista shots match baseline within 0.1–0.2
  luma and identical p99**; the Atrium glass-vault crop restores the blue stained-glass roof
  and dark grid (baseline-like).
- `cloudRange` alone has no effect. Legacy `fast` clouds are brighter/worse on Atrium and do not
  match Vista p99.
- Residual: Atrium shots 0/2/4 still differ from v1 baseline in brightness (e.g. cloud-off
  [122.6,117.8,113.8,107.1,137.5] vs v1 [141.3,117.8,131.4,114.9,140.0]) despite shots 1/4
  nearly matching; likely lighting/world-state/history variance still to watch. Foundry v1
  hero is superseded by the reframed hero v2, so v1 Foundry pixels are not an acceptance target.

Likely explanation: 26.4's optional cloud layer intersects the y=180–215 showcase sky-build
arenas; whether clouds are on depends on the instance `options.txt`, which factory smoke/world
resets can change. The original v1 baseline was evidently recorded with clouds off (v1
Foundry hero's cloud-like shapes are believed superseded/not representative; the remaining
28 shots behave consistently with clouds off).

## Harness fix

`scripts/bench.ps1` `Set-Options` now saves the instance's `renderClouds`/`cloudRange` values
and pins **`renderClouds:"false"`, `cloudRange:64`** for every benchmark capture, restoring the
user's values at exit (same pattern as `inactivityFpsLimit`). This prevents environment/options
drift from changing showcase captures between runs.

Verification: `cloudpin-atrium` run (no manual options edit; original true/128 before/after)
produced luma `[122.5, 117.8, 113.6, 107.1, 136.3]`, matching the manual clouds-off run
`[122.6, 117.8, 113.8, 107.1, 137.5]`; after the run options were restored to
`renderClouds:"true", cloudRange:128`.

## Consequences

- Historical v1 PNG/histogram comparisons are safe only after pinning clouds off; paired
  same-build controls remain best practice.
- Foundry v2 / optional image-health envelope and future baselines should be re-recorded with
  the pinned harness before exact pixel gates are enabled.
- Open residual: Atrium shots 0/2/4 brightness variance and any other world-state-dependent
  capture differences need a repeated pinned baseline pass before marking showcase fully
  deterministic.
