# NRC 0.9.0 in-engine convergence run — 2026-12-09

Build: native `dx12_mc.dll` 01:46 (reset policy + LR schedule + per-frame metric sink),
Java `DirectXmod-1.6.jar` 01:43 (the file is now `redstonerender-<version>.jar`). Session diag-log offset 3,464,662 (`dll-diag.log`).
Scene: survival world, camera fixed at (38.1, 71.6, -58.7) for the whole run; sun rising
(sunY -0.41 -> +0.47) => the target function is *moving* the entire time.

## What was measured

Per-frame `heldout relL1` (the same metric as before), plus two new host-side numbers:
`drift` = mean |target_t - target_{t-1}| / |target_t| over the held-out samples
(the target's own frame-to-frame movement for identical inputs: a direct
non-stationarity meter), and `resets` (cache resets with reasons).

## Result: it converges, and it stays converged

| NRC frames | 301 | 601 | 901 | 1201 | 1501 | 1801 |
|---|---|---|---|---|---|---|
| heldout relL1 (before) | 0.606 | 0.575 | 0.620 | 0.677 | 0.731 | 0.580 |
| **heldout relL1 (now)** | **0.2006** | **0.2030** | **0.2306** | **0.2220** | **0.2354** | **0.2149** |
| meanTarget (now) | 1.138 | 1.324 | 1.220 | 1.290 | 1.307 | 1.287 |

300-frame block means over the whole run (held / meanTarget / drift / learning rate):

| frames | held | meanTarget | drift | lr |
|---|---|---|---|---|
| 1–300 | 0.4714 | 1.268 | 0.028 | 0.00174 |
| 301–600 | 0.2404 | 1.253 | 0.048 | 0.00123 |
| 601–900 | 0.2105 | 1.276 | 0.045 | 0.00087 |
| 901–1200 | 0.2245 | 1.255 | 0.034 | 0.00062 |
| 1201–1500 | 0.2199 | 1.259 | 0.040 | 0.00044 |
| 1501–1800 | 0.2232 | 1.246 | 0.046 | 0.00031 |
| 1801–2100 | 0.2073 | 1.248 | 0.044 | 0.00022 |
| 2101–2400 | 0.2124 | 1.261 | 0.047 | 0.00015 |
| 2401–2700 | 0.2217 | 1.226 | 0.046 | 0.00011 |
| 2701–3000 | 0.2088 | 1.254 | 0.038 | 0.00010 (floor) |
| 3001–4200 | 0.214–0.233 | 1.22–1.26 | 0.037–0.045 | 0.00010 |
| 4201–6000 | 0.208–0.223 | 1.24–1.28 | 0.033–0.058 | 0.00010 |

Frames-to-convergence: ~300–350 (the 192-frame rolling mean first drops below 0.25 at
frame **349**; the best epoch mean is 0.193 at frames 1248–1343). No upward trend after that:
the plateau mean over frames 300–6000 is **0.216**, sd ≈ 0.012, min 0.171, max 0.249.

## Learning-rate schedule

Phase A (frames 1–6200): `nrc_learning_rate=0.002`, `nrc_lr_halflife=600`,
`nrc_lr_floor=5%` => the rate halves every 600 training frames and floors at 1.0e-4
(reached at ~frame 2700).
Phase B (frames 6211–7619, explicit reset at the change): `halflife=0` => constant 0.002.
It re-converged from 0.85 to **0.185–0.20 in ~500 frames**, i.e. slightly *better* and
faster than the decayed-to-floor phase. => shipped default is now `nrc_lr_halflife=0`
(constant 0.002); the schedule remains available as a knob.

Phase C (frames 7689–9279): training frozen (`nrc_train_every=1000000`). relL1 stayed at
0.208 (first half 0.2119 -> second half 0.2043, -3.6%), so the converged error is not
drift-dominated.

## Resets: 3 in 9,279 frames

| # | frame | reason | detail |
|---|---|---|---|
| 1 | 1 | init | first frame |
| 2 | 32 | scene-box | box shift 0.119 (> 0.05 threshold) as the world's chunks first streamed in |
| 3 | 6211 | init | learning-rate change (explicit phase boundary) |

Zero resets during 6,200 frames of stationary play. 99.8% of samples had `dcam=0` and
`shift=0`. The box stayed at `[-256,-64,-128]..[320,128,256]` (snapped to 64 blocks) for
the entire run — before this change it re-normalised on every chunk edge, which is the
non-stationarity that the old oscillation table was measuring.

## A/B: blocked by a found bug (fixed, not yet verified in-engine)

`nrc-ab-gain0.png` vs `nrc-ab-gain200.png`: mean |dRGB| = 4.2/765, luma +0.7% — visually
indistinguishable. Reason (measured, not guessed): the NRC composite **pipeline creation
failed on every NRC frame** — `composite pipeline creation failed (#1)` at the first NRC
frame and `(#9000)` later, `composites` counter stuck at 1 while NRC ran. The NRC composite
shader samples `NrcPred` at `t2`, but the pipeline was created with only two texture
entries (`new int[]{3,3}`), so the PSO never matched its root signature and every frame
fell back to plain rendering. That is why `rt_nrc=1` never changed the image in any
previous session, including the one recorded in STATUS-26.3.

Fix applied: `new int[]{3, 3, 3}` in `nrcCompositePipeline` (Dx12RtShadowDriver.java),
jar rebuilt 02:02. Pending: one more launch to confirm the composite renders and to pick a
sane `nrc_gain` (adding the prediction at gain=100 would add ~0.6 x 1.2 radiance to every
lit surface, so a much smaller default is likely needed).

## No regressions (same session)

```
rt-shadow ok #9000: 1286x723 shader=authored spp=2 sunAngle=1.50deg
rt-hand  ok #9000: in=1286x723 out=1286x723 fmt=R16_FLOAT ...
rt-denoise ok #9000: in=1286x723 out=1286x723 fmt=R16_FLOAT ...
rendered=150 presented=300 in 5.0s (30.0/s vs 59.9/s, uplift=2.00x) hudRoute=callback
```
`DEVICE_HUNG` / `DEVICE_REMOVED` / `0x887A0005` / `0x887A0006`: **0 occurrences**.
No NRC dispatch failure, no NRC latch-off.

## Verdict

The cache converges in-engine (0.85 -> ~0.20 in ~350 frames) and holds a flat plateau for
6,000+ frames while the sun rises (target drift 4.4%/frame). The previous "oscillation"
was not a property of the cache: it was the moving bbox re-encoding every input, plus a
coarse 300-frame sampling of an epoch-varying hold-out set. The fix is the quantised
bounding box (stationary input space) + conservative resets; the learning-rate schedule
was not the lever (constant 0.002 is as good or better).

`rt_nrc` stays **0** until the composite bug fix is verified and a sane gain is chosen.

---

# Composite-fix verification run — 2026-12-09 02:02-02:09 (single launch)

Jar deployed: `new int[]{3,3}` -> `{3,3,3}` (the PSO root signature now covers `t2`).

## The composite runs

- `composite pipeline creation failed`: **0 occurrences** in the whole session (was
  `#1`, `#600`, ... `#9000` before).
- `[rt-shadow] ok ... composites=5772`, `composites=5922`, ... — the counter advances
  every frame (it was stuck at 1 while NRC ran).
- Debug view now shows the prediction **alone on black**: sky stays black, clouds are
  predicted as bright slabs (the depth buffer contains the cloud geometry), and the
  surface prediction has real structure — brighter over open water/horizon, darker under
  the tree canopy, noisy at leaf silhouettes.

Second in-engine convergence with the fixed build: `f=10119 held=0.2032 roll=0.1990`
(2 resets in 10,119 frames: init + one world-load scene-box), camera fixed, sun high.

## Gain sweep (same pose, cache converged; each push verified in latest.log)

| nrc_gain % | mean abs dRGB (/765) | mean luma | clipped >=250 | pixels changed >3 |
|---|---|---|---|---|
| 0 (baseline) | — | 177.5 | 48.96 % | — |
| 5  | 9.04  | 180.2 | 50.26 % | 51.5 % |
| 10 | 17.03 | 182.7 | 52.70 % | 52.3 % |
| 15 | 25.36 | 185.4 | 55.99 % | 52.8 % |
| 20 | 32.99 | 188.0 | 58.24 % | 53.2 % |
| 30 | 47.98 | 193.1 | 59.20 % | 53.7 % |

Chosen: **5 %** — the highest value that keeps the increase in clipped pixels under
+1 pp (at 10 % it is already +3.7 pp, at 15 % +7.0 pp: visible highlight washing).
Shipped default changed from 100 to 5.

## A/B at the chosen gain (verified push times, world area only)

`nrc-ab-gain0-final.png` vs `nrc-ab-gain5-final.png`:

- mean |dRGB| = **8.92 / 765 (1.17 %)**, 50.6 % of pixels changed by >3
- mean luma 177.85 -> 180.43 (**+2.57**)
- shadow pixels (baseline luma < 60): **+2.51** — i.e. the lift is the same in the
  deepest shadows as in the frame as a whole
- clipped pixels 48.62 % -> 49.58 % (+0.96 pp)

An amplified difference image (`\.tmp\nrc-sweep\diff15.png`) shows why: the added radiance
is almost uniform over every surface (bluish across grass/dirt/leaves/water), the sky
itself stays black, and the only structure is **red streaks along cloud and horizon
silhouettes** — bilinear bleed of the quarter-res prediction into the sky.

## Verdict

**`rt_nrc` stays 0.** The cache now provably converges in-engine and its output reaches
the screen, but the contribution is a near-uniform additive lift (+2.6/255 everywhere,
including +2.5 in the darkest pixels) with quarter-res silhouette bleed; at 5 % it is
subtle and harmless, at 10 %+ it visibly washes highlights. It brightens the image, it
does not improve it — and adding an albedo-free radiance term on top of a tonemapped
colour cannot be physically right. A future attempt would need (a) a prediction applied
*in place of* the direct term with the real material albedo, (b) silhouette-aware masking,
and (c) a proper tonemap of the debug view. `nrc_gain` defaults to the measured-sane 5.

No regressions in this session: `rt-shadow ok #10200: 1286x723 ... shader=authored spp=2
sunAngle=1.50deg`, `rt-hand ok` / `rt-denoise ok` at 1286x723, `rendered=150 presented=300
in 5.0s (30.0/s vs 59.9/s, uplift=2.00x) hudRoute=callback`.
`DEVICE_HUNG` / `DEVICE_REMOVED` / `0x887A0005` / `0x887A0006`: **0**.
