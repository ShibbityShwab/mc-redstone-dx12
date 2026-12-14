# C++/Rust bench regression & parity analysis (2026-12-14)

Scope: read-only audit of the benchmark artifacts already on disk. **No client was launched, no GPU
probe ran, no code was changed.** Everything below is recomputed from `bench/*.jsonl` and the capture
PNGs, using the gate's own metric code (`renderer/tools/parity_compare.py`) so the numbers are
directly comparable to the published ones.

Companion documents: [PARITY.md](../renderer/docs/PARITY.md) (procedure + published evidence),
[STATUS.md](STATUS.md) §2 (the claims audited here).

---

## 0. Verdicts

1. **Every published pixel number reproduces exactly.** I re-ran the gate on the committed captures:
   static wall 53.45 / wall 58.75; all-on wall 51.01 / 50.30; all-on HDR+FG 50.64 / 49.82 (and
   50.15 / 49.59 on the repeat); frozen core 25.61 → **49.12** after the mip fix; frozen all-on 37.06;
   frozen NRC-off 15.58; warm dynamic 26.60; warm all-on 37.50; long-warm 37.02; NRC-off 22.37. The
   pixel side of the report is trustworthy.
2. **No `fps` number in the corpus currently measures throughput.** 42/77 rows sit at the harness's own
   120 fps cap; six rows with an identical recorded config and identical DLL disagree by 3× (39.24 vs
   119.62 fps; 35.55 vs 119.24 fps); the same binary reads 84.22 and 119.5 in different tags. The one
   defensible below-cap comparison is the LOD band (C++ 91.1 vs Rust 61.8–66.1) — and even that has a
   single C++ sample.
3. **The dynamic-pose parity numbers are below the run-to-run noise floor.** Measured A/A
   repeatability on the same pose, same config, same binary: **C++ 47.56 dB, Rust 30.88 dB**. The
   published dynamic pairs are 26.6 dB and 37.0–37.5 dB. A 26.6 dB cross-vendor result is *worse than
   Rust is against itself*; it cannot be attributed to the renderer.
4. **One STATUS inference is backwards**: "NRC-off warm drops to 22.37 dB, so the remaining dynamic
   delta is in NRC/composite state" — removing NRC makes agreement *worse* (37.50 → 22.37 dB), so NRC
   is not the cause of the residual; it is a common additive term that *masks* it.
5. **The largest measured renderer delta is real but small and closed**: the core frozen capture went
   from 25.61 to 49.12 dB (mip-viewport). What remains on the full stack is 0.1% MAE on the wall pose
   and a ~0.4% global image-mean offset on the dynamic pose, while the RT radiance statistic differs
   ~5.9%. Those two statements are in tension and the tension is the most interesting open item.
6. **The shipped-profile throughput — the only number the owner actually plays — has no Rust
   measurement.** The corpus has the C++ oracle for it (~79 fps, two independent runs) and nothing
   equivalent for Rust.

---

## 1. What is in the corpus

| Item | Count | Notes |
|---|---|---|
| `bench/matrix-*.jsonl` | 68 files / **77 rows** | every C++/Rust pair, plus single-vendor perf runs |
| `bench/baseline-matrix.jsonl` | 1 file / **9 rows** | committed baseline, tag `hdr-default` |
| parity capture PNGs | 41 | `matrix-<tag>-<id>.png`, all 1280x720 except one 857x482 and one broken |
| C++ oracle DLL shas | **1** (`8036c52a…`) | every `cpp-*` row — the frozen oracle is genuinely pinned |
| Rust DLL shas | **23** | the Rust "side" is 23 different binaries |
| `effectiveConfig` keys | 23 always + `upscale_mode` on 51/77 + `lod_enabled` on 9/77 | the row's config record is a whitelist, not the config |

Rows carry: `fps`, `fpsValid`, `frames`, `seconds`, `wallSec`, `warmupFrames`, `sampleCount`,
`radiance` (the RT radiance stat string), `rt` (`sections/built/tris/tlas`), `effectiveConfig`,
`build.dllSha256`, `capture.png`, `warnings[]`.

`fps` is `measured_frames / seconds` over a **75-frame** window (`bench_frames=75`,
`Dx12BenchEntrypoint.tickFps`), i.e. 0.63 s at 120 fps and 2.1 s at 36 fps. It is a short spike
window, not a sustained average.

---

## 2. Published numbers, recomputed

`R` = reproduces exactly on the committed captures. `C` = contradicts the artifact.

| # | Published (STATUS / PARITY) | Recomputed | |
|---|---|---|---|
| 1 | static wall PSNR 53.45, wall 58.75, sky 50.23, 0.08% >0.05 | 53.45 / 58.75 / 50.23 / 0.08% | R |
| 2 | all-on wall 51.01, wall 50.30, sky 50.82 | 51.01 / 50.30 / 50.82 | R |
| 3 | HDR+FG 50.64/50.15 whole, 49.82/49.59 wall, 0.00% >0.05 | 50.64/50.15, 49.82/49.59, 0.02% | R (except the 0.00%, see note) |
| 4 | frozen core 25.61 whole, 50.17 wall, 24.14 sky | 25.61 / 50.17 / 24.14 | R |
| 5 | mip fix 49.12 whole, 62.48 wall, 53.10 sky, 0.19% >0.05 | 49.12 / 62.48 / 53.10 / 0.19% | R |
| 6 | frozen all-on 37.06; frozen NRC-off 15.58 | 37.06 / 15.58 | R |
| 7 | warm dynamic 26.60 whole, 46.46 wall, 24.77 sky | 26.60 / 46.46 / 24.77 | R |
| 8 | warm all-on 37.50 / 46.87 / 33.27; radiance 0.3455 vs 0.3474, cov 22.3/23.1% | identical | R |
| 9 | long-warm 37.02 / 47.68 / 32.72; radiance 0.3654 vs 0.3439, cov 24.6/23.4%; counts 855/844, 1,481,478 vs 1,487,448 | identical | R |
| 10 | NRC-off warm 22.37 | 22.37 | R |
| 11 | NRC reset port "warm PSNR unchanged (37.46 dB)" | 37.46 | R |
| 12 | LOD image means C++ 0.3654 vs Rust 0.3560 | 0.3654 / 0.3560 | R |
| 13 | "Rust RGB mean 2.5% darker (0.286 vs 0.298)" | 0.2857 vs 0.2971 = **−3.8%** | C (arithmetic) |
| 14 | "C++↔C++ 49.8 dB, Rust↔Rust 33.6 dB, C++↔Rust 26.2 dB" | committed A/A: **47.56 / 30.88**; cross 26.25–26.60 | C (no artifact for 49.8/33.6) |
| 15 | "C++ 119.5 fps / 1,487,638 tris vs Rust 119.9 fps / 1,507,206 tris" | tris match `cpp-parity2`/`rust-parity3`; both fps are at the 120 cap | C (see §4.5) |
| 16 | "LOD: 62.6 fps async vs 66.1 sync, C++ 91.1" | async 62.56 (`rust-lod-async`), sync **61.80** (`rust-lod-sync`); the 66.1 is `rust-lod`, a *different DLL* (`c839e61a`) | C (wrong row) |
| 17 | "LOD profile: C++ frame 13.39 ms, Rust 14.99 ms" | 13.39 → 74.7 fps and 14.99 → 66.7 fps, i.e. **−11%**, while the fps oracle says −27%. The `*-prof` rows show the profiler cost C++ 11.4% (91.06→80.65) but Rust 1.4% (66.09→65.18) | C (asymmetric instrumentation) |
| 18 | "RT-off and FSR4-off runs still show a 24–25 dB whole-frame delta" | RT-off 25.46, FSR4-off 24.36 | R |

Note on #3: `pct_gt_005` is 0.02%, not 0.00%. Trivial, but the HDR/FG gate is the one with the
thinnest margin, so its reported numbers should be exact.

---

## 3. The pair inventory, with a validity verdict for each

Config columns are `render_scale / hud_native / rt_shadows / rt_denoise / rt_nrc / amd_fg / hdr`
verbatim from the row's `effectiveConfig`.

| pair | cfg | warm | C++ fps | Rust fps | C++ sect / tris | Rust sect / tris | C++ rad | Rust rad | whole | wall | sky |
|---|---|---|---|---|---|---|---|---|---|---|---|
| core frozen, pre-fix | 100/0/0/0/0/0/0 | 600 | 119.40 | 118.99 | – | – | – | – | 25.61 | 50.17 | 24.14 |
| core frozen, post-fix | 100/0/0/0/0/0/0 | 600 | 119.40 | 119.32 | – | – | – | – | 49.12 | 62.48 | 53.10 |
| static wall, all off | 100/0/0/0/0/0/0 | 600 | 119.56 | 119.51 | – | – | – | – | 53.45 | 58.75 | 50.23 |
| dynamic, RT off | 100/0/0/0/0/0/0 | 600 | 119.82 | 119.52 | – | – | – | – | 25.46 | 48.24 | 23.98 |
| dynamic, FSR4 off | 100/0/0/0/0/0/0 | 600 | 119.45 | 119.49 | – | – | – | – | 24.36 | 36.80 | 22.27 |
| all-on wall | 100/0/1/1/1/0/0 | 600 | 119.37 | 117.12 | 911 / 1,642,734 | 887 / 1,600,454 | 0.0040 | 0.0042 | 51.01 | 50.30 | 50.82 |
| all-on wall HDR+FG | 100/1/1/1/1/1/2 | 600 | 116.80 | 111.97 | 1122 / 2,175,608 | 910 / 1,639,386 | 0.0040 | 0.0040 | 50.64 | 49.82 | 50.53 |
| all-on wall HDR+FG (Rust rerun) | 100/1/1/1/1/1/2 | 600 | 116.80 | 114.65 | 1122 / 2,175,608 | 916 / 1,652,618 | 0.0040 | 0.0040 | 50.15 | 49.59 | 49.77 |
| frozen all-on | 100/0/1/1/1/0/0 | 600 | 119.66 | 119.42 | **1517** / **2,813,018** | 861 / 1,503,436 | 0.3479 | 0.3478 | 37.06 | 45.47 | 32.75 |
| frozen NRC off | 100/0/1/1/0/0/0 | 600 | 119.12 | 119.44 | 848 / 1,475,348 | 957 / 1,667,268 | 0.3591 | 0.3504 | 15.58 | 23.09 | 11.61 |
| warm dynamic (published pair) | 100/0/1/1/1/0/0 | 600 | 119.52 | 119.87 | 845 / 1,487,638 | 864 / 1,507,206 | 0.3691 | 0.3352 | 26.60 | 46.46 | 24.77 |
| warm dynamic (Rust rerun) | 100/0/1/1/1/0/0 | 600 | 118.54 | 84.22 | 863 / 1,506,012 | 823 / 1,416,746 | 0.3474 | 0.3336 | 26.25 | 45.05 | 24.75 |
| warm all-on 600 | 100/0/1/1/1/0/0 | 600 | 119.29 | 119.54 | **978** / **1,876,398** | 859 / 1,501,046 | 0.3455 | 0.3474 | 37.50 | 46.87 | 33.27 |
| warm all-on 600 (nrcreset) | 100/0/1/1/1/0/0 | 600 | 119.29 | 119.63 | 978 / 1,876,398 | 861 / 1,503,538 | 0.3455 | 0.3491 | 37.46 | 46.98 | 33.22 |
| warm NRC off 600 | 100/0/1/1/0/0/0 | 600 | 119.35 | 119.41 | 857 / 1,497,722 | 911 / 1,638,558 | 0.3686 | 0.3481 | 22.37 | 26.61 | 18.74 |
| NRC diagnostic pair | 100/0/1/1/1/0/0 | 600 | 119.74 | 119.80 | 930 / 1,740,948 | 862 / 1,503,606 | 0.3455 | 0.3480 | 37.45 | 47.27 | 33.28 |
| long-warm all-on 2400 | 100/0/1/1/1/0/0 | 2400 | 119.47 | 119.72 | 855 / 1,481,478 | 844 / 1,487,448 | 0.3654 | 0.3439 | 37.02 | 47.68 | 32.72 |
| LOD 91 vs 66 | 100/0/0/0/0/0/0 | 600 | 91.06 | 66.09 | – | – | – | – | 25.35 | 48.01 | 23.76 |
| **A/A C++** (RT off, 2 runs) | 100/0/0/0/0/0/0 | 600 | 119.82 | 119.45 | – | – | – | – | **47.56** | 51.35 | 45.89 |
| **A/A Rust** (RT off, 2 runs) | 100/0/0/0/0/0/0 | 600 | 119.52 | 119.49 | – | – | – | – | **30.88** | 36.97 | 27.36 |
| **A/A Rust** (HDR+FG wall, 2 runs) | 100/1/1/1/1/1/2 | 600 | 111.97 | 114.65 | 910 / 1,639,386 | 916 / 1,652,618 | – | – | **57.45** | 57.80 | 57.97 |

`whole/wall/sky` are dB, recomputed today from the PNGs. The three `A/A` rows are the same renderer
measured twice, so their dB value **is the noise floor** that any cross-vendor number must beat.

---

## 4. Which comparisons are invalid, and why

### 4.1 Streaming (the "978 vs 861" class)

Section and triangle counts for the **same pose, same config, same DLL** (`parity-view-09000`;
`render_scale=100`, `rt_shadows/rt_denoise/rt_nrc=1`, `amd_fg=0`, `hdr=0`; 600-frame warmup):

| side | n | sections | spread | triangles | spread |
|---|---|---|---|---|---|
| C++ (all `8036c52a`) | 4 | 845 – 978 | **+15.7%** | 1,487,638 – 1,876,398 | **+26.1%** |
| Rust (5 binaries) | 6 | 823 – 864 | +5.0% | 1,416,746 – 1,507,206 | +6.4% |

The four C++ runs at 02:09, 03:04, 04:54 and 04:57 produced 845, 863, 978 and 930 sections. The oracle
does not build the same RT scene twice at a fixed pose, to within ~16% of sections and ~26% of
triangles. Therefore:

* the published **"warm all-on: C++ 978 / 1,876,398 vs Rust 859 / 1,500,246"** pair compares C++'s
  observed *maximum* against a Rust value in the middle of its band. Any image delta measured across
  that pair contains a content difference of up to a quarter of the scene, so its 37.50 dB cannot be
  assigned to shading.
* the HDR+FG pair has the same problem (C++ 1122 / 2,175,608 vs Rust 910 / 1,639,386 on the wall pose),
  and the NRC-off pair differs in the other direction (C++ 857 / 1,497,722 vs Rust 911 / 1,638,558 —
  Rust has *more* sections **and** 9% more triangles, i.e. different content rather than fewer chunks).
* **Only the 2400-frame pair is content-matched**: 855 vs 844 sections, 1,481,478 vs 1,487,448 triangles
  (+0.4%). It is also the only C++ run whose triangle count lands in Rust's band. That is the one
  defensible dynamic comparison in the corpus.
* Even that one is weaker than it reads: C++'s 2400-frame value (855 sections) lies **inside** its own
  600-frame band (845–978), so "counts converge at 2400" is one sample landing low, not evidence of
  convergence. One repeat of `cpp-long-allon` settles it (M6).
* The all-on **wall** pair has exactly one run per side (911 vs 887, −2.6%), so the wall gate has no
  variance estimate of its own at all.

### 4.2 Tick-freeze NRC (the "37.06 / 15.58 dB" class)

`tick freeze` freezes the game tick, which also freezes NRC/RR history. Consequences visible in the
rows themselves:

* `cpp-frozen-allon` reached **1517 sections / 2,813,018 tris** against `rust-frozen-allon`
  **861 / 1,503,436** — +76% sections, +87% tris under the *same* nominal config, because a frozen
  C++ tick keeps the TLAS growing while Rust's does not.
* `rust-frozen-nonrc` (957 sections, *more* than C++'s 848) scores **worse** (15.58 dB) than the
  all-on frozen pair (37.06 dB). A shading regression cannot improve by enabling NRC; this is history
  state, not shading.

⇒ **Frozen all-on captures are invalid as a parity signal** (this is what PARITY.md already says).
Frozen captures *are* valid for the RT-off core, because neither side has NRC/RR history to freeze —
which is exactly why the mip-fix result (49.12 dB) is credible.

### 4.3 Different configs

* **The unrecorded axes.** `nofsr` and `nort` rows both record `upscale_mode=0` and an otherwise
  identical config, yet their wall ROI differs by 11 dB (48.24 vs 36.80). So an FSR4-off override was
  applied but is *not visible* in `effectiveConfig`. `lod_enabled` exists on only 9/77 rows. `DX12_PROF`
  is an environment variable and appears nowhere.
* **HDR changes the comparison target, not just the cost.** C++ all-on (SDR) vs C++ all-on HDR+FG is
  25.96 dB — the config axis alone is 25 dB. Therefore 51.01 dB (SDR gate) and 50.64 dB (HDR gate) are
  not on the same scale, and the 49 dB HDR/FG threshold is not "0.9 dB looser", it is a different
  measurement.
* **The shipped profile vs the parity profile.** The parity rows force `amd_fg=0;hdr=0;hud_native=0`.
  The baseline is `hud_native=1, amd_fg=1, hdr=1` and scores 75.2–85.5 fps. `cpp-allonfg` reaches 116.8
  at `rs=100, hdr=2, fg=1`, while the baseline reaches ~79 at `rs=67, hdr=1, fg=1`. Same DLL, same FG
  flag, opposite ordering on cost. **No row records maxFps, vsync, HDR10-active, focus, swapchain
  tier or present rate, so the FG/HDR throughput rows cannot be ordered.**
* **Cross-scenario smoke rows.** `lod-fix` / `lod-compute` (id `smoke`, 120 warmup, `rs=67`, RT on) at
  64.2 fps are compared in STATUS against "~119.5 with LOD/RT only off" — a different scenario, warmup,
  pose and render scale. Invalid on four axes.

### 4.4 First-pair capture defects

* `cpp-parity` vs `rust-parity`: 1280x720 vs **857x482**. `parity_compare.py` exits on size mismatch.
  There is no valid metric for that pair; it is the pre-present fallback capture.
* `rust-parity2`'s PNG is broken: C++ vs `rust-parity2` = **7.68 dB** (MAE 0.291) at identical config,
  and the tree contains a companion `matrix-rust-parity2-flipped.png`. The published pair correctly
  uses `parity3` instead — but nothing in STATUS says `parity2` is a rejected capture, so a reader
  re-running the doc's first pair gets 7.68 dB and no explanation.

### 4.5 fps at the cap

`scripts/bench.ps1` writes `maxFps = -MaxFps` (default **120**) into `options.txt` for every run
(`bench.ps1:39`, `:246`), and **no row in 77 exceeds 119.97 fps** (42/77 are ≥118). So any pair where
both sides read ~119 is measuring the cap, not the renderer. This covers the headline
"119.5 vs 119.9" comparison and every "all-off" pair.

### 4.6 The 3× same-config spread

Identical recorded config and identical DLL, opposite throughput:

| tag | cfg | DLL | fps |
|---|---|---|---|
| `hdr-final` | 67/1/0/0/0/0/2 | 8036c52a | **39.24** |
| `hdr-gate2` | 67/1/0/0/0/0/2 | eafb089a | 119.62 |
| `hdr-isolated2` | 67/1/0/0/0/0/2 | 6acb7e00 | 119.75 |
| `sdr-final` | 67/1/1/1/1/0/0 | 41950051 | **35.55** |
| `sdr-gate` | 67/1/1/1/1/0/0 | 39262723 | 119.24 |

The 6 slow rows (35.6–39.2 fps) also produce markedly smaller capture dumps (236–295 KB vs 425 KB), so
the presented content differed too. Nothing in the row explains it. Until a row records the display
and present state, **below-cap fps cannot be ranked against anything either.**

### 4.7 Radiance statistics on the wall pose

The all-on wall pair records **coverage 0.2%** — 0.2% of pixels carry RT radiance. Its radiance column
(0.0040 vs 0.0042) is therefore noise. "RT/FSR4/RR/NRC on: 51.01 dB" is a statement about the *raster*
image; the RT terms influence 0.2% of it. The gate does not exercise RTGI on that pose.

### 4.8 Rows that claim RT but built no TLAS

9 rows have `rt_shadows=1` with `sections=0 built=0 tris=0 tlas=no` (`hdr-live`, `hdr-live2`,
`nrc-accept`, `nrc-live2`, `rust-rr-live`, `rust-rt2/3/4`, `sdr-gate`). They are pre-W4.10 captures;
any RT claim that cites them is void. The `settle timeout (TLAS never stopped growing)` warning fires
on **19/19** RT-off rows too, i.e. it is a harness artefact when RT is disabled, not a streaming signal
— yet it is the only steady-state gate the harness has.

---

## 5. Noise floors (the measurement that makes or breaks everything else)

| repeat | pair | whole | wall | sky |
|---|---|---|---|---|
| C++ vs C++ (RT off, same pose/config/binary) | `cpp-nort` vs `cpp-nofsr` | **47.56** | 51.35 | 45.89 |
| Rust vs Rust (RT off, same pose/config/binary) | `rust-nort` vs `rust-nofsr` | **30.88** | 36.97 | 27.36 |
| Rust vs Rust (wall pose, HDR+FG, same binary) | `rust-allonfg` vs `rust-allonfg2` | **57.45** | 57.80 | 57.97 |
| C++ vs C++ (config axis: SDR vs HDR) | `cpp-allon` vs `cpp-allonfg` | 25.96 | 34.71 | 40.60 |

Readings:

* **On the wall pose Rust is stable** (57.45 whole / 57.80 wall, MAE 0.00036). The all-on wall pair is
  51.01 dB whole but **50.30 dB wall**, and the gate thresholds on the wall ROI. Current wall MAE is
  0.00143 against a 0.002 limit (1.4× of room), while the PSNR limit leaves only **0.30 dB ≈ 3.5% in
  RMSE**. The measured A/A wobble on that pose is 0.00041 MAE ≈ ±1.5 dB *on a single pair's value*, so
  the 0.30 dB margin is set **inside the noise**: the all-on gate can flap on a repeat, and it cannot
  tell a 20% regression from a re-run. The HDR/FG gate is the same shape (49.82 wall vs a 49.0 floor,
  0.82 dB; MAE 0.00158 vs 0.002).
  The static core gate is the healthy one: 58.75 dB against a 50.0 floor, MAE 0.00031 against 0.0020
  (8.75 dB / 6.5× of headroom over an A/A floor of 57.45).
* **On the dynamic pose Rust is not stable** (30.88 dB). The published dynamic pairs (26.6, 37.0,
  37.5) are at or barely above that floor. The `26.60 dB` headline is *below* it.
  Rust's own run-to-run reproducibility (MAE 0.0096) is the single largest error term in every
  dynamic claim in the project, larger than any cross-vendor difference measured so far.
* A stable renderer should repeat at >45 dB on a fixed pose. Rust does on the wall pose, not on the
  dynamic one — so the instability is in the animated-content path (clouds/water/foliage + NRC/RR
  history), not in the capture.

---

## 6. Remaining deltas, ranked by confidence × impact

| # | Delta | Size | Confidence | Impact | Why |
|---|---|---|---|---|---|
| D1 | **Rust dynamic-pose reproducibility** | A/A 30.9 dB vs C++ 47.6 dB | **High** (measured today on committed A/A pairs) | **High** — invalidates every dynamic parity claim and blocks W6 sign-off | same binary, same config, fixed pose |
| D2 | **RT radiance statistic** (long-warm, content-matched) | meanRaw 0.3654 vs 0.3439 = **−5.9%**; coverage 24.6 vs 23.4% | **Medium-high** — content matched (+0.4% tris), but n=1 pair and the stat is a single sample of a full-screen mean | **Medium** — the only quantified renderer-mechanism delta left | yet the *image* means agree to −0.41%, so the stat does not translate into a global gain error |
| D3 | **Dynamic image parity, full stack** | whole 37.0–37.5 dB, wall 46.9–47.7, sky 32.7–33.3 | **Low** — indistinguishable from D1's floor | **High if real** (1.5–1.7% >0.05 pixels) | needs a temporally aligned method (§7 M1/M2) |
| D4 | **LOD throughput** | C++ 91.1 vs Rust 61.8–66.1 = **−27% to −32%** | **Medium** — consistent across 4 Rust binaries; C++ has n=1 and the profiler decomposition says −11% | **High** — the only sub-cap perf gap with a mechanism | `lod_enabled=1`, RT/FG/HDR off, `rs=100` |
| D5 | **All-on wall image parity** | 51.01 dB whole / 50.30 wall / wall MAE 0.00143 / 0.00% >0.05 | **High** (the delta is 6 dB above the 57.8 dB A/A floor) | **Low** (0.14% wall MAE; below visual threshold) | no action needed beyond fixing the gate margin (§8) |
| D6 | **Core material parity** | 49.12 dB frozen / 62.48 wall / +0.08% mean | **High** (deterministic, fix pinned by a GPU A/B test) | **Closed** | was 25.61 dB |
| D7 | **NRC reset cadence** | resets 4 vs 2, drift 0.0704 vs 0.1377, heldout relL1 0.8157 vs 0.7857, counters 187,788 vs 187,738 | **Medium** (single diagnostic pair) | **Low** for image parity — porting the pulse did not move 37.46 dB | the NRC *contract* matches to 0.03% in counters |
| D8 | **fps, all-on / pairs** | 119.37 vs 117.12 (+4.1% HDR/FG pair: 116.80 vs 111.97/114.65) | **None** — at cap; Rust's own A/A spread is 2.4% | — | must not be reported as a delta |
| D9 | **Shipped-profile (rs=67, all-on, FG+HDR) throughput** | C++ ~79 fps (baseline 79.1, matrix ~78) | **Unknown for Rust** — no Rust row exists | **High for W7** | the number the owner plays |

Notes on D2 vs D3, because they are the crux:

* `radiance` is a **full-screen mean of the radiance buffer** (one line, one sample), while the image
  mean is the composited frame. A −5.9% radiance mean with a **−0.41%** image mean and a **1.5%**
  >0.05-pixel rate says the residual is *spatial redistribution*, not a global gain. "RTGI radiance is
  ~6% low" is a correct statement about the buffer statistic and an unsupported explanation of the
  image delta.
* The two means are not over the same population: coverage 24.6% vs 23.4% means Rust's mean excludes
  1.2 pp more (bright) pixels. `meanRaw × coverage` = 0.0899 vs 0.0805 (−10.5%) — a *larger* difference
  than the raw means, which makes the "6%" understate the buffer difference and overstate its
  relevance to the image. Either way it cannot be read as a gain error.

---

## 7. Minimal next measurements

Ordered by information per client-minute. M0 costs nothing and should land before any of them.

**M0 — record what was measured (harness, ~30 lines).** Add to each row: `maxFps`, `enableVsync`,
`hdr10_output_active`, window focus, `DX12_PROF`, swapchain tier, present rate, the git commit, the
scenario file path+SHA, the raw `-Overrides` string, and the **full** effective config (no whitelist;
`upscale_mode`/`lod_enabled` must be unconditional). Without this, no row in the corpus can be
re-ordered by state.
*Acceptance*: two runs of the same tag produce rows whose config blocks are identical except for the
intentionally varied key.

**M1 — a temporally aligned dynamic capture (W6 blocker).** Do not compare frames while clouds are at
different phases. Two options, cheapest first:
* M1a (no harness change): **3 A/A captures per side** on `parity-dynamic`. 6 runs, ~1 min. This
  converts D3 from "one pair" to "signal vs spread" and immediately tells us whether 37.5 dB is real.
* M1b (small harness change): `tick freeze` **after** the 2400-frame warmup instead of at scenario
  start (`commands` are issued before warm-up today). That keeps NRC/RR history warm *and* aligns the
  animation phase. That single run is the missing all-on dynamic method.
*Acceptance*: a per-side A/A floor reported next to every cross-vendor number; a cross-vendor gate can
be set only if it exceeds that floor by ≥3 dB.

**M2 — kill the Rust dynamic instability (D1).** 3 captures of `rust-parity-dynamic` in one process
(the harness already supports a repeat via `-Samples`) and compare them. If the frames differ, NRC/RR
history is the suspect; if they don't, the 30.88 dB came from *between* launches and the harness is
sampling a different state. Either answer is decisive and costs one run.
*Acceptance*: Rust A/A ≥ 45 dB on the dynamic pose, or a documented reason why online training makes
that impossible (in which case the dynamic gate must move to a deterministic path).

**M3 — pin the LOD oracle (D4).** 3× C++ `cpp-lod` (91.06 is a single sample) and 3× Rust `rust-lod`
on the *same* binary, RT/FG/HDR off, `lod_enabled=1`, `rs=100`, 600 warmup. Also one C++ and one Rust
run at `lod_enabled=0` to measure the LOD cost inside each renderer rather than inferring it from a
capped run. Cost: 8 runs ≈ 3 min.
*Acceptance*: median and spread for both sides; then the delta is either "−27% ± 3%" or retracted.

**M4 — one real throughput measurement.** `-MaxFps` set to a value nothing reaches (verify what
"uncapped" is in 26.4 and record it), vsync off, RT/FG/HDR off, `rs=100`, 3 repeats per side.
This is the only configuration in the corpus where the cap is not binding on both sides.
*Acceptance*: an A/A spread is reported before any cross-vendor delta is quoted.

**M5 — the shipped profile on Rust (W7 gate input, D9).** `rs=67, hud_native=1, rt_*=1, amd_fg=1,
hdr=1`, 120-frame warmup, `t-09000`, 3 repeats, against the C++ oracle's committed baseline (79.1 mean,
75.2–85.5). This is the only number the owner experiences and it has no Rust measurement at all.
*Acceptance*: a Rust mean with a spread, and a same-profile A/A for both sides.

**M6 — intra-run section variance (optional, cheap).** One 2400-warmup run per side with 5 samples and
the `rt` line recorded per sample; today only the last sample's count survives, which is why C++'s
845–978 spread looks like noise rather than a trend.

---

## 8. Proposed thresholds for W6 / W7

Gates must be expressible in what the harness can measure, and every one of them needs an A/A partner.

**W6 (parity), per-side 3 repeats, median reported:**

| gate | config | threshold | current | headroom |
|---|---|---|---|---|
| Core static (renderer) | wall pose, all effects off | wall PSNR ≥ 50.0 dB, wall MAE ≤ 0.0020, A/A ≥ 55 dB | **58.75 / 0.00031 / 57.45** | 8.75 dB, 6.5× |
| Core frozen (material) | dynamic pose, `tick freeze`, all off | whole ≥ 47.0 dB, wall ≥ 55 dB, >0.05 ≤ 0.5% | **49.12 / 62.48 / 0.19%** | 2.1 dB, 7.5 dB |
| Full stack, SDR | wall pose, FSR4+RR+NRC+RT | whole ≥ 49.5 dB, wall ≥ 49.0 dB, wall MAE ≤ 0.0020, >0.05 ≤ 0.05% | **51.01 / 50.30 / 0.00143 / 0.00%** | 1.5 dB, 1.3 dB |
| Full stack, HDR+FG | same, `hdr=2`, `amd_fg=1` | whole ≥ 49.0 dB, wall ≥ 48.5 dB, wall MAE ≤ 0.0019 | **50.64 / 49.82 / 0.00158** | 1.6 dB, 1.3 dB |
| Dynamic full stack | animated | **no gate until M1/M2 land**; report the cross-vendor number *next to* both A/A floors | C++ 47.56 / Rust 30.88 | — |
| Scene content | `parity-dynamic-long` | `|tris_C/tris_R − 1| ≤ 0.02` before any image number from that pair is quoted | +0.40% | 1.6 pp |
| A/B validity | every pair | if the two rows' `effectiveConfig` differ, the pair is a config experiment, not parity — name the axis | — | — |

The four PSNR floors above are **below** the current values on purpose: the existing 50.0/49.0 floors
sit 0.3–0.8 dB under the measurement, inside the ±1.5 dB the A/A pairs imply, so they can false-fail
and they cannot detect a small regression either. Every floor should eventually be set from
`median − 3σ` of **three repeats of the pair**, not from one number; until that data exists, treat any
move under 1.5 dB as inconclusive.

Two changes to the existing gate code worth making: (1) `--min-wall-psnr` should be at least
`max(50, A/A_floor − 3)` so a session with a poor A/A floor fails loudly instead of passing quietly;
(2) print the two input file hashes so a re-run can prove it compared the captures the doc quotes.

**W7 (cutover), on top of the above:**

| gate | threshold |
|---|---|
| ABI | 199/199 exports, 197/197 natives (already true) |
| Static + full-stack parity | W6 table, from a clean checkout |
| 10-minute soak | 0 device removal, 0 validation errors, `hudCb*` exact, `prepareFail=0` |
| Shipped-profile throughput | Rust within **5%** of the C++ oracle (79.1 fps) on 3 repeats — the 5% is provisional until M4 supplies the A/A spread |
| LOD | within **10%** of the oracle after M3, or an explicit owner acceptance of the residual |
| fps reporting | no fps number without its `maxFps`/vsync state and an A/A partner |

---

## 9. Contradictions with STATUS, with evidence

| # | STATUS says | Artifact says |
|---|---|---|
| C1 | "NRC-off warm drops to 22.37 dB, so the remaining dynamic delta is in NRC/composite state, not the core material or RR path" (L278-281) | Turning NRC **off** makes agreement *worse* (37.50 → 22.37 dB). A defect does not vanish when its supposed cause is disabled. NRC is a common additive term that masks the residual, not the residual. The long-warm entry (L293-297) later replaces the mechanism with RTGI, but C1 is still in §2 as a conclusion. |
| C2 | "RT radiance raw means 0.3654 vs 0.3439 (Rust ~6% lower) … the remaining delta is RTGI/shadow intensity" (L293-297) | Same pair: image means 0.3017 vs 0.3004 (**−0.41%**), wall 47.68 dB, >0.05 = 1.58%. A 5.9% radiance *statistic* difference cannot be the driver of a pixel delta whose global mean matches to 0.4%. The residual is spatial, and the radiance means are over different coverages (24.6 vs 23.4%). |
| C3 | "C++ 119.5 fps / 1,487,638 tris vs Rust 119.9 fps / 1,507,206 tris" presented as a W6 parity result (L237-243) | Both fps are at the harness's `maxFps=120` (`bench.ps1:39,246`); max in corpus 119.97 over 77 rows. The row's `seconds` is 0.65 s for 78 frames. Reads as a throughput comparison; measures the cap. |
| C4 | "LOD oracle … 62.6 fps async vs 66.1 sync, C++ 91.1" (L298-305, L321-324) | `rust-lod-async` = 62.56 (DLL `ef082944`), `rust-lod-sync` = **61.80** (`9bb25bf6`); the 66.1 is `rust-lod` (`c839e61a`). Async and sync were measured on different binaries, and the quoted sync value is from a third. |
| C5 | "LOD profile decomposition: C++ frame 13.39 ms, Rust 14.99 ms" (L325-328) | Those frame times imply −11%, not −27%. The `*-prof` rows show the profiler cost C++ 11.4% and Rust 1.4%, so the two frame times are not measured under equal instrumentation. |
| C6 | "C++↔C++ 49.8 dB, Rust↔Rust 33.6 dB, C++↔Rust 26.2 dB" (L244-248) | No artifact reproduces 49.8/33.6. The committed A/A pairs give 47.56 / 30.88; 26.25 matches `cpp-parity3`/`rust-parity4`. Direction is right, numbers are unreproducible. |
| C7 | "Rust RGB mean 2.5% darker (0.286 vs 0.298)" (L240-241) | 0.2857 vs 0.2971 = −3.8%. |
| C8 | "W6 all-on Redstone parity … whole 51.01 dB, wall 50.30 … pass" (L258-260) | Reproduces, but the same rows record RT radiance coverage **0.2%** on that pose, so the gate never exercises RTGI/reflections. The label "all-on" over-describes what is being measured. |
| C9 | Baseline "fps mean 79.1, range 75.2–85.5" (L28-37) as steady state | `baseline-matrix.jsonl` rows: `warmupFrames=120`, 5 samples, fps window ≈1.0 s. That is ~1.5 s after world entry, inside NRC/RR warm-up — the same document says NRC's prewarm exceeds 2,400 frames (L206-214). AGENTS §2 rule 7 ("measure at steady state") is violated by the canonical baseline itself. |
| C10 | PARITY.md §Run: "Both scenarios run with the Redstone effects off" + the quoted repro commands (`matrix-cpp-parity-static-parity-wall-09000.png`) | No such file/tag exists. The committed static pair is `matrix-{cpp,rust}-wall-parity-wall-09000.png` (tags `cpp-wall`/`rust-wall`, and those rows *are* all-off). The very first pair (`cpp-parity`/`rust-parity`) ran with the *shipped* config and mismatched capture sizes. The doc's procedure does not reproduce the doc's filenames. |

Not contradictions, but worth recording: `rust-parity2`'s capture is broken (7.68 dB, flipped companion
file) and no doc mentions it; and 9 rows claim RT with no TLAS.

---

## 10. What this analysis does not settle

* **Whether the dynamic image gap is a renderer defect.** It is currently smaller than Rust's own
  run-to-run variation. M1/M2 decide it.
* **Why the shipped profile is ~79 fps while `amd_fg=1, hdr=2, rs=100` reads 112–117.** Needs M0 + M4;
  the rows lack the state that would explain it.
* **Whether the C++ 845–978 section spread is streaming, chunk-cache retention or a metric that counts
  cached slots.** Needs M6 plus a look at `dx12RtStats()` semantics; it is not decidable from JSONL.
* **The absolute LOD cost in each renderer.** Needs M3; the current −27% is one C++ sample against four
  Rust binaries spanning 61.8–66.1 fps.

---

## Appendix A — reproduce

Every pixel number in this document:

```powershell
$py = python   # any python with numpy+Pillow
& $py .\renderer\tools\parity_compare.py --mode static `
  --cpp bench\matrix-cpp-wall-parity-wall-09000.png `
  --rust bench\matrix-rust-wall-parity-wall-09000.png
# all-on wall:        cpp-allon   / rust-allon
# all-on HDR+FG:      cpp-allonfg / rust-allonfg (+ rust-allonfg2 for the A/A)
# frozen core:        cpp-frozen  / rust-frozen-fix
# frozen all-on:      cpp-frozen-allon / rust-frozen-allon
# warm dynamic:       cpp-parity2 / rust-parity3   (26.60 dB)
# warm all-on:        cpp-warm-allon / rust-warm-allon
# long-warm:          cpp-long-allon / rust-long-allon
# A/A C++:            cpp-nort / cpp-nofsr          (47.56 dB)
# A/A Rust:           rust-nort / rust-nofsr        (30.88 dB)
```

The JSONL census behind §1, §4.1, §4.5 and §4.8 (config keys, fps bands, section/triangle spread,
warning census) is this read — no other tooling is involved:

```python
import glob, json, re
rows = [json.loads(l) for f in glob.glob("bench/matrix-*.jsonl")
        for l in open(f, encoding="utf-8-sig") if l.strip()]
rows += [json.loads(l) for l in open("bench/baseline-matrix.jsonl", encoding="utf-8-sig") if l.strip()]

print(len(rows), "rows")                                        # 86
print({r["build"]["dllSha256"][:8] for r in rows if r["runTag"].startswith("cpp-")})   # one oracle
print(sum(r["fps"] >= 118 for r in rows), max(r["fps"] for r in rows))                 # 42, 119.97
print(sorted({k for r in rows for k in r["effectiveConfig"]}))  # the config whitelist

def stat(r, key):                                               # "sections=855 built=… tris=…"
    m = re.search(key + r"=(\d+)", r.get("rt") or "")
    return int(m.group(1)) if m else None

band = [r for r in rows if r["runTag"].startswith(("cpp-", "rust-"))
        and r["id"] == "parity-view-09000" and r["warmupFrames"] == 600
        and r["effectiveConfig"]["render_scale"] == "100"
        and r["effectiveConfig"]["rt_shadows"] == "1"
        and r["effectiveConfig"]["rt_nrc"] == "1"
        and r["effectiveConfig"]["amd_fg"] == "0"]
for side in ("cpp", "rust"):
    s = [stat(r, "sections") for r in band if r["runTag"].startswith(side) and stat(r, "sections")]
    t = [stat(r, "tris") for r in band if r["runTag"].startswith(side) and stat(r, "tris")]
    print(side, len(s), min(s), max(s), min(t), max(t))         # cpp 4 845 978 / rust 6 823 864
```

## Appendix B — capture inventory used here

`bench/matrix-{cpp,rust}-{wall,allon,allonfg,allonfg2,frozen,frozen-fix,frozen-allon,frozen-nonrc,parity2,parity3,parity4,warm-allon,warm-nrcreset,warm-nonrc,nrcdiag,long-allon,lod,nort,nofsr}-<id>.png`.
All 1280x720 except `matrix-rust-parity-parity-view-09000.png` (857x482, excluded) and
`matrix-rust-parity2-parity-view-09000.png` (broken, excluded).
