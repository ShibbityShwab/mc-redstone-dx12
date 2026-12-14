# Dynamic-pose C++/Rust gap: region attribution — 2026-12-14

**Question.** The dynamic parity pose (`parity-view-09000`) reproduces at only **36.47 dB**
whole-frame C++×Rust, while the same-renderer A/A floors are 46.7–48.5 dB. This document
attributes that 11 dB gap to scene regions, separates animated content from renderer
behaviour, and specifies the minimal experiments that would prove or break the attribution.

**Answer in one line.** The gap is a **deterministic renderer difference concentrated in the
non-opaque materials** — vanilla clouds alone carry **56.7 %** of the whole-frame squared error
(72.9 % including a 4 px neighbourhood) — and the opaque near-field path (45 % of the frame,
the stone/dirt wall) is already **within 1.5× of the A/A floor**. Cloud animation phase is
*not* the cause: cloud geometry agrees across renderers to ≤0.3 px and IoU 0.93.

Scope: read-only analysis of the 6 existing captures. **No client, GPU, shader or code change;
the only file written is this document.**

---

## 1. Inputs and provenance

| side | run tag | capture | JSONL |
|---|---|---|---|
| C++ | `aa-cpp-1/2/3` | `bench/matrix-aa-cpp-{1,2,3}-parity-view-09000.png` | `bench/matrix-aa-cpp-{1,2,3}.jsonl` |
| Rust | `aa-rust-1/2/3` | `bench/matrix-aa-rust-{1,2,3}-parity-view-09000.png` | `bench/matrix-aa-rust-{1,2,3}.jsonl` |

All six are 1280×720 RGB PNGs taken at the same pose (`camPose 20.17,70.24,-381.82`,
yaw 45°, pitch 0°, `worldTime 9000`, `sunDeg 34.598562`), same config, same warmup
(600 frames, 3 samples, stride 14), all `settled=true`. The captures are the ones the
`AA-REPRO-2026-12-14` numbers were computed from; the legacy pair reproduced here **exactly**
(`C1-R1` = 36.47 whole / 47.15 wall / 32.09 sky), so this analysis is directly comparable to it.

Run state, extracted from the captured rows:

| tag | frame | FSR4 jitter | radiance meanRaw | radiance coverage | sections | tris | mask readback |
|---|---:|---|---:|---:|---:|---:|---|
| C1 | 742 | (−0.10, −0.02) | 0.3660 | 24.5 % | 863 | 1,507,984 | yes |
| C2 | 740 | (−0.35, +0.20) | 0.3718 | 24.7 % | 865 | 1,508,848 | yes |
| C3 | 743 | (+0.40, +0.32) | 0.3451 | 22.2 % | 860 | 1,502,420 | yes |
| R1 | – | – | 0.3434 | 22.0 % | 864 | 1,508,272 | **no** |
| R2 | – | – | 0.3434 | 22.0 % | 861 | 1,504,108 | **no** |
| R3 | – | – | 0.3429 | 22.0 % | 855 | 1,481,634 | **no** |

Effective config is identical in all six rows, including `rt_shadows=1`, `rt_denoise=1`,
`rt_hand_denoise=1`, `rt_nrc=1`, `rt_mask_arm=0`, `nrc_gain=25`, `nrc_res_div=2`,
`render_scale=100`, `upscale_mode=0`, `hud_native=0`, `amd_fg=0`, `hdr=0`.
Only `build.dllSha256` differs (C++ `8036c52a…`, Rust `96c21e30…`).

Two provenance notes, stated so nobody over-reads a number:

* The Rust rows carry **no `rt-probe desc` line at all** (no `frame=`, no `jitter=`) and **no
  mask readback**. Every "phase" statement below is therefore derived from the images, never
  from the Rust diagnostics.
* `rt-probe-{signal,output,lindepth,rawd}.pgm` exist at the repo root but were written at
  13:15:17, ~14 min after these captures, by a different run. They are **not** used here.

---

## 2. Method

1. **Frame alignment.** Phase correlation (Hann-windowed, whitened cross-power) gives an
   integer shift of **(0, 0)** for all 15 pairs, and the legacy three-ROI numbers reproduce to
   0.01 dB. The six frames are pixel-aligned; no registration is needed before differencing.
   Sub-pixel registration is deliberately *not* claimed from these frames — the sub-pixel
   refinement is not trustworthy at this noise level; the meaningful sub-pixel statement in
   this document is the cloud-mask displacement of §7.1 (≤0.35 px cross).
2. **Region masks from image evidence.** A per-pixel partition is derived from the 6-frame
   *median* image (which removes cloud animation) plus geometry boxes, then applied as a
   fixed footprint to every pair:

   | class | rule (on the median frame) | area |
   |---|---|---:|
   | `sky` | `B−R > 0.17`, `Y > 0.45`, upper 55 % | 13.44 % |
   | `cloud` | `Y > 0.55`, `B−R ≤ 0.17`, chroma < 0.13, upper 42 % | 4.56 % |
   | `water` | `y > 0.55 h`, `x < 0.48 w`, `B−R > 0.05` (ice + open water) | 9.91 % |
   | `foliage` | `G > R+0.02`, outside wall/water/sky | 9.71 % |
   | `wall` | `x > 0.44 w`, `y < 0.86 h`, minus sky/cloud/HUD | 45.22 % |
   | `hand` | first-person arm, bottom-right, warm bright | 3.23 % |
   | `hud_hotbar`/`hud_crosshair` | vanilla HUD (`hud_native=0`) | 1.30 % |
   | `other` | unclassified (dark silhouette, trunks, distant props) | 12.63 % |

   Because the `sky` box overlaps moving cloud edges, a stricter **`clear_sky`** mask
   (pixels that are *not* cloud-like in **any** of the six frames) is used wherever the sky
   shader itself is in question. This distinction turns out to matter (§5).
3. **Metrics.** PSNR/MAE over the masked pixels of `[0,1]`-normalised RGB, plus the **error
   energy share**: `ΣSSE_region / ΣSSE_frame`. The share, not dB, is what decides "which
   region dominates".
4. **Discriminators** used to separate content from renderer:
   * within-renderer A/A (3 C++ pairs, 3 Rust pairs) vs the 9 cross pairs;
   * **MSE ratio** `cross / A/A` per region — phase-invariant, brightness-fair;
   * **flat vs edge split** inside each region (gradient quartiles of the median frame);
   * **proximity field**: distance to the nearest cloud pixel, which separates "region
     content" from "cloud spill";
   * per-renderer **high-frequency energy** and **frame-to-frame coherence** of that energy;
   * **signed, low-pass (16 px) difference field**, to separate a smooth shading bias from
     high-frequency noise.

---

## 3. Result 1 — the gap is a deterministic offset, not run-to-run noise

| set | n | whole-frame PSNR |
|---|---:|---|
| C++ A/A | 3 | 48.20 … 48.46 (mean 48.35) |
| Rust A/A | 3 | 46.67 … 47.16 (mean 46.84) |
| **all A/A** | 6 | **46.67 … 48.46, sd 0.77** |
| **all cross** | 9 | **36.26 … 36.66, sd 0.13** |

The nine cross pairs span **0.40 dB (sd 0.13)**; the six A/A pairs span **1.79 dB (sd 0.77)**.
The cross-renderer result is **six times tighter than the within-renderer floor**. Whatever
separates C++ from Rust is *more stable than the renderer's own repeatability* — so it is a
fixed per-renderer behaviour, not a coin flip, and every cross pair tells the same story.
The legacy ROIs behave the same way (wall 46.61–47.15, sky 31.89–32.31, both sd 0.13).

Per-pair error magnitude (cross): MAE 0.00418, p95 0.0200, p99 0.0967, **1.933 % of pixels
differ by >0.05**, 4.755 % by >0.02. A/A reference: MAE 0.00142, 0.163 % >0.05. So the gap is
a ~12× increase in visibly-different pixels, not a global exposure shift.

---

## 4. Result 2 — clouds dominate the gap; the wall does not matter

`AA` floor / cross PSNR / MSE ratio / share of whole-frame SSE, averaged over the relevant
pairs:

| region | area | C++ A/A | Rust A/A | cross | ratio | **share of gap** | share range (9 pairs) |
|---|---:|---:|---:|---:|---:|---:|---|
| **cloud** | 4.56 % | 45.26 | 37.82 | **25.49** | **29.0** | **56.75 %** | 54.8 – 58.3 |
| **foliage** | 9.71 % | 44.21 | 42.41 | 33.00 | 10.5 | **21.45 %** | 20.8 – 22.1 |
| `sky` (box) | 13.44 % | 44.27 | 45.71 | 37.04 | 6.2 | 11.71 % | 10.6 – 12.6 |
| `water` | 9.91 % | 51.70 | 51.53 | 38.88 | 18.8 | 5.66 % | 5.4 – 5.9 |
| `other` | 12.63 % | 49.35 | 50.52 | 42.97 | 4.9 | 2.81 % | 2.6 – 3.2 |
| **wall** | **45.22 %** | 54.04 | 53.78 | 52.12 | **1.5** | **1.23 %** | 1.1 – 1.5 |
| `hand` | 3.23 % | 48.33 | 53.03 | 49.52 | 1.1 | 0.16 % | 0.1 – 0.2 |
| `hud_hotbar` | 1.28 % | 49.29 | 51.36 | 43.83 | 4.3 | 0.23 % | 0.2 – 0.3 |

Counterfactual whole-frame PSNR if a single region matched exactly: cloud → **40.08 dB**,
foliage → 37.49, sky → 36.98, water → 36.69, wall → **36.49** (i.e. +0.00).

The share ordering is **identical in all nine cross pairs** (cloud first, foliage second,
sky third, water fourth, wall last) and the per-pair shares vary by ≤3.5 points. This is the
"consistent across all 9 valid C++×Rust pairs" answer: **yes, to within ±1.8 points on the
dominant region.**

A 4 px neighbourhood of the cloud footprint is enough to explain most of the frame:

| excluded | frame kept | A/A | cross | ratio |
|---|---:|---:|---:|---:|
| nothing | 100.0 % | 47.53 | 36.44 | 12.8 |
| < 2 px of cloud | 95.2 % | 49.00 | 40.80 | 6.6 |
| < 4 px of cloud | 94.0 % | 49.72 | 41.84 | 6.1 |
| < 16 px of cloud | 88.4 % | 50.26 | 42.62 | 5.8 |
| < 64 px of cloud | 77.3 % | 52.55 | 44.81 | 5.9 |

**6.0 % of the pixels carry 72.9 % of the squared error.** Past 4 px the ratio stops improving
(6.1 → 5.9 as another 17 % of the frame is dropped), so what remains beyond the cloud
neighbourhood is *not* more cloud spill — it is a second, broad component (§6).

Row profile of the cross error confirms the spatial concentration: rows 0–40 % of the frame
carry **79.0 %** of the SSE; rows 50–100 % (water, wall, hand, HUD) carry 10.3 %.

---

## 5. Result 3 — both legacy ROIs overstate the gap (contamination, not materials)

This section matters because the previous reports judged parity from the two legacy
rectangles (`wall` = `x>0.47, y<0.70`; `sky` = `x<0.47, y<0.70`) and concluded "a cross-renderer
difference on the wall ROI". The rectangles are not the materials they are named after.

### 5.1 The `wall` ROI is 2.1 % cloud/sky/foliage silhouette — and that is the whole "wall gap"

Composition of the legacy wall ROI (37.06 % of the frame), measured with the masks of §2:

| class inside the ROI | share of ROI |
|---|---:|
| wall (stone/dirt/cobble) | **97.88 %** |
| foliage | 1.27 % |
| cloud | 0.42 % |
| sky | 0.39 % |
| HUD crosshair | 0.04 % |

| footprint | A/A | cross | MSE ratio | cross MAE |
|---|---:|---:|---:|---:|
| legacy `wall` ROI as written | 53.78 | **46.84** | **4.95** | 0.00107 |
| legacy ROI with sky+cloud removed | 54.50 | 52.70 | **1.51** | — |
| pure wall region (disjoint partition) | 53.91 | **52.12** | **1.51** | 0.00098 |

**The 6.9 dB "wall gap" that the previous reports recorded is an artifact of 2.1 % of
silhouette pixels** (cloud at 25.5 dB and foliage at 33.0 dB) sitting inside a rectangle that
is otherwise 98 % wall. Delete those pixels and the same pose reads **52.7 dB — 1.51× its own
A/A floor — on the wall.** There is no wall/material difference to chase.

### 5.2 The `sky` ROI is cloud spill, not a sky shader difference

This is the trap the legacy `sky` ROI falls into. Split by distance from the nearest cloud
pixel (`clear_sky` only; `cross` is the mean of all 9 pairs, `n` is the ring's pixel count):

| distance from cloud | n | cross | C++ A/A | Rust A/A |
|---|---:|---:|---:|---:|
| 4–8 px | 14,048 | 35.90 | 42.82 | 42.85 |
| 8–12 px | 16,610 | 41.29 | 49.28 | 48.41 |
| 12–16 px | 12,622 | 41.07 | 49.28 | 48.95 |
| 16–20 px | 10,314 | 42.47 | 49.59 | 49.59 |
| 24–28 px | 7,874 | 41.39 | 48.67 | 49.15 |
| 32–36 px | 7,056 | 37.25 | 46.68 | 47.11 |
| 36–40 px | 6,694 | 38.81 | 46.36 | 46.04 |
| 44–48 px | 4,884 | 45.44 | 51.23 | 49.19 |
| **48–52 px** | 4,257 | **54.22** | 53.93 | 54.93 |
| **52–56 px** | 3,823 | **54.64** | 54.17 | 55.24 |
| **56–60 px** | 3,026 | **54.67** | 54.15 | 55.26 |

Where no cloud is nearby, the two renderers agree at **54.6 dB** — *at or above the C++
A/A floor of 54.2 dB*. In the flat/edge split the `sky` region behaves the same way:
**flat sky ratio 1.3** (i.e. indistinguishable), **edge ratio 6.3** (cloud boundaries leaking
in). A direct column-strip comparison of the gradient in cloud-free rows matches to
0.001–0.004 in the blue channel (0.1–0.4 %), well inside A/A noise, while the same strip at
cloud rows differs by up to 0.065.

**Conclusion: the sky gradient/atmosphere function is in family between the two renderers.**
The `sky` ROI's 11.7 % share is the cloud population whose edges sit inside that box; it must
not be counted as a separate sky-shader defect. (`clear_sky` raised the sky metric from
37.04 dB to **40.03 dB**; the residual is still cloud-adjacent, as the table shows.)

**Both legacy ROIs therefore need to be re-read:** the dynamic pose's real defect is in the
cloud and leaf-canopy regions, and the two rectangles that were used as the gate's evidence
each accidentally contain a slice of it while being dominated by a material that is already
at the floor.

---

## 6. Result 4 — flat interiors, not edges: the difference is in the materials

Within-region flat (bottom 75 % of local gradient) vs edge (top 10 %) MSE, cross / A/A.
A ratio ≈1 means "cross is no worse than repeat noise"; a large ratio means a genuine
renderer difference that survives animation.

| region | flat A/A | flat cross | **flat ratio** | edge A/A | edge cross | **edge ratio** |
|---|---:|---:|---:|---:|---:|---:|
| cloud | 45.39 | 30.59 | **30.2** | 34.12 | 22.50 | 14.5 |
| water | 53.98 | 39.28 | **29.5** | 44.04 | 36.51 | 5.7 |
| foliage | 46.35 | 34.26 | **16.2** | 36.74 | 30.24 | 4.5 |
| sky | 53.90 | 52.67 | **1.3** | 36.31 | 28.33 | 6.3 |
| hand | 53.90 | 53.63 | **1.1** | 38.09 | 37.37 | 1.2 |
| wall | 55.80 | 54.74 | **1.3** | 44.50 | 41.96 | 1.8 |

Read this carefully, because it kills two attractive hypotheses at once:

* **Not an anti-aliasing / jitter / edge-coverage problem.** The wall is the highest-frequency
  content in the frame (45 % of pixels, blocky cobble/dirt with hard texel edges) and its
  *edges* are only 1.8× the floor while its flat interiors are 1.3×. A jitter-phase or AA
  mismatch would hit edges everywhere, hardest where edge density is highest — the opposite
  ordering is measured.
* **Not a shading/exposure problem.** The wall and the first-person hand (the two opaque,
  near-field, non-animated subjects) are within 1.1–1.3× of the floor in flat pixels, and
  their signed bias is +0.0001 (wall) and +0.0008 (hand) — i.e. zero to two 8-bit codes.
  Whatever differs does not touch the general lighting model, the tonemap, or the opaque
  material path. (The wall is also the darkest large surface in the frame, so it cannot be
  waved away as "too dark to show a relative difference": its flat-pixel ratio is 1.3× and its
  edge ratio 1.8×, against 16–30× for the three materials that do differ.)

What *is* different is exactly the three **non-opaque** materials: cloud (blend), water/ice
(translucent), leaf canopy (alpha cutout / cutout-mipped). Two competing common factors are
excluded by the same table: it is **not distance** (water is far but so is the far sky, which
matches; the hand is near and matches, the wall is near and matches, so distance alone predicts
nothing) and **not scene luminance** (the hand at Y 0.78 matches at 1.1×, the wall at Y 0.12
matches at 1.3×, while water at Y 0.33 and cloud at Y 0.73 both fail). The observable that
separates the two groups is **opacity**.

**Signed bias by material** (C++ − Rust over the fixed footprint, mean of 9 pairs;
low-pass 16 px value in brackets):

| material | absolute | relative to local mean | low-frequency fraction |
|---|---:|---:|---:|
| cloud | **+0.02446** | **+3.35 %** | 75 % |
| foliage | +0.00321 | +1.45 % | 54 % |
| sky (box) | +0.00251 | +0.31 % | – |
| hand | +0.00076 | +0.10 % | 103 % |
| wall | +0.00012 | +0.10 % | 111 % |
| water | **−0.00362** | **−1.11 %** | 96 % |

Note the polarity: C++ clouds and foliage are **brighter**, Rust water/ice is **brighter**.
There is no single global gain that explains all three, so this is per-material, and the
water/foliage biases are overwhelmingly low-frequency (96 % / 54 %) — smooth shading fields,
not speckle.

---

## 7. Result 5 — separating animation from renderer difference

### 7.1 Cloud motion is not the cause

| measure | C++ A/A | Rust A/A | cross |
|---|---:|---:|---:|
| cloud-mask IoU | 0.970 | 0.976 | **0.929** |
| mask-centroid displacement | ≤0.10 px | ≤0.03 px | **0.14 – 0.35 px** |
| cloud area (same detector) | 4.45–4.50 % | 4.70–4.72 % | +5.4 % (Rust larger, systematic) |

The cloud *geometry* is essentially identical across renderers (IoU 0.93 against 0.97 within a
renderer, displacement a fraction of one pixel). The six captures span ≈2.8 minutes of wall
clock, so this is a real measurement, not an assumption: **at this pose the cloud layer does not
drift measurably between runs.** A phase explanation would require the clouds to move — they did
not. This also retires the standing caveat that "cloud animation makes the dynamic pose
informational": cloud *animation* is not a confound here; cloud *rendering* is. And the **area
difference is in the opposite direction to the brightness difference** (Rust covers 5 % more
cloud pixels but is 3.4 % dimmer), which no
translation can produce.

### 7.2 The cloud difference is a coverage-fidelity difference with a temporal component

| signature | C++ | Rust | ratio |
|---|---:|---:|---:|
| high-frequency (Laplacian²) energy in cloud pixels | 1.215e-3 | 3.459e-3 | **2.85×** |
| 3×3 local residual, cloud union | 0.00348 | 0.00737 | **2.12×** |
| … near cloud band (y<0.14 h) | 0.00221 | 0.00447 | 2.02× |
| … far cloud band (0.16–0.42 h) | 0.00577 | 0.01278 | 2.22× |
| residual sd on cloud union | 0.0092–0.0101 | 0.0156–0.0174 | 1.7× |
| A/A residual correlation (frame-to-frame coherence) | **0.925** | **0.693** | — |

Splitting a residual field into a fixed pattern plus independent per-frame noise,
`corr = var(F)/var(F+N)`, gives **per-frame random cloud noise sd ≈ 0.0026 (C++) vs 0.0091
(Rust) — 3.5× more on the Rust side**, on top of a larger deterministic pattern
(0.0091 vs 0.0137). This is also why the *Rust* cloud A/A floor (37.8 dB) is 7.4 dB worse than
the *C++* one (45.3 dB) while both cloud IoUs are ~0.97: Rust's clouds are in the right place
but are re-randomised every frame.

A further fingerprint, cloud area as a function of a brightness threshold (opacity proxy):

| threshold | C++ area | Rust area | Rust/C++ |
|---|---:|---:|---:|
| Y > 0.55 | 4.469 % | 4.710 % | 1.054 |
| Y > 0.65 | 4.451 % | 4.414 % | 0.992 |
| Y > 0.70 | 4.441 % | 3.857 % | 0.868 |
| **Y > 0.75** | **1.319 %** | **0.391 %** | **0.297** |
| Y > 0.80 | 0.151 % | 0.098 % | 0.647 |

C++ clouds have a large, bright, solid interior (3.4× more pixels above Y 0.75) with clean
edges; Rust clouds have a dimmer interior and a ragged, stochastic 1–2 px edge — visually
confirmed by cropping the far cloud layer at 2× nearest-neighbour: the same slabs, C++ filled
and crisp, Rust stippled and eroded. A horizontal cut through one cloud boundary reads
`… 0.833 0.833 0.835 0.839 0.810 0.797 0.817 …` (C++) against
`… 0.833 0.833 0.825 0.804 0.778 0.693 0.776 …` (Rust): the same edge, a deeper and noisier
Rust transition. That is the signature of **coverage being realised per-pixel (stochastic /
alpha-to-coverage-like) instead of as a smooth blended alpha**, not of a moved cloud.

Note that the cloud error also survives in the **interior** (eroded 4 px: A/A 42.93 → cross
28.30, ratio **29.1**, signed +0.0139), so this is not only an edge treatment.

### 7.3 Foliage: a lighting difference, not a coverage difference

* Background showing through the canopy: **0.1354 (C++) vs 0.1349 (Rust)** — identical, so the
  leaf cutout / hole pattern is *not* what differs.
* The signed difference separates by canopy luminance: dark half **+0.0007**, bright half
  **+0.0057** (corr of the difference with reference luminance +0.43). The **sky-lit leaf
  faces** differ; the shadowed leaf interiors do not.
* Flat ratio 16.2 (MSE 46.35 → 34.26 dB) with 54 % of the bias in the low-pass field.

Foliage is static geometry, so its 43.2 dB A/A floor is variance the two renderers *share*
whatever produces it (jitter on thin leaf edges, RR/denoiser history, or cloud spill into the
region) — and a **16.2× ratio on flat interiors** (10.5× overall) sits well outside that shared
floor. That is a real difference in how the canopy is shaded, most plausibly on the sun-lit side.

### 7.4 Water/ice: static, bright-side bias, no proximity dependence

* A/A floor 51.7 dB (C++) and 51.5 dB (Rust) — the **most reproducible region in the frame**,
  so nothing here is animation.
* Both sub-materials differ: open water ratio **16.2** (Rust +0.0025 brighter), ice ratio
  **20.2** (Rust +0.0054 brighter). Flat ratio 29.5.
* The difference does **not** decay with distance from clouds, and the water plane is >94 px
  from the nearest cloud row — so this is independent of §4's halo.

### 7.5 What did *not* correlate

| candidate | evidence | verdict |
|---|---|---|
| FSR4 jitter / frame phase | The three C++ rows already disagree with each other: frame 742 jitter (−0.10,−0.02), 740 (−0.35,+0.20), 743 (+0.40,+0.32). | Jitter phase **does** set the 47.5 dB A/A ceiling, but it cannot explain a *systematic* 11 dB offset that is tighter than its own spread. Rust emits no `desc` line, so cross-renderer phase is not measurable — see E6. |
| Scene streaming / section count | tris: C++ 1,502,420–1,508,848; Rust 1,481,634–1,508,272. R3 has the fewest (−1.8 %) yet its pairs (36.53 / 36.61 / 36.66) sit mid-family; C3 (fewest C++ sections) is the *best* C++ partner. | Not a driver. Must still be pinned before the residual is trusted (§9 E5). |
| Radiance means | C++ `meanRaw` 0.3451 / 0.3660 / 0.3718 (7.7 % spread), coverage 22.2 / 24.5 / 24.7 %; Rust `meanRaw` 0.3429 / 0.3434 / 0.3434, coverage **22.0 % on all three**. | Rust's statistic is pinned to 3 significant digits on three different scene states — it looks quantised/cached, so it cannot be used as a cross-renderer radiance comparison. |
| RT-shadow / NRC state | Identical in all six rows (`rt_shadows=1`, `rt_denoise=1`, `rt_hand_denoise=1`, `rt_nrc=1`, `nrc_gain=25`, `nrc_res_div=2`, `rt_mask_arm=0`). | Not a config difference; RT cannot be excluded as a *mechanism* from these six rows alone (§9 E4). |
| Mask availability | C++ 3/3 mask readbacks; Rust **0/3**, three `no mask texture available for sampling (rt_shadows off?)` warnings per run *with* `rt_shadows=1`. | A real diagnostic/porting gap. It does not change the image, but it blocks any mask-based attribution on the Rust side. |
| Global exposure / tonemap | wall +0.0001, hand +0.0008, sky (cloud-free) +0.002, water −0.0036, cloud +0.0245. | No single gain fits; polarities disagree. Rejected. |

---

## 8. Ranked causes

| # | cause | evidence | share of gap | confidence |
|---|---|---|---:|---|
| **1** | **Vanilla cloud layer drawn through the backend's translucent/cutout path** (coverage realised per-pixel instead of blended; dimmer, noisier interior; 2–3× the high-frequency energy; 3.5× the per-frame random noise) | 29.0× A/A floor; 56.7 % of SSE (72.9 % with a 4 px halo); identical in 9/9 pairs; geometry unchanged (IoU 0.93, ≤0.35 px); area-vs-threshold fingerprint diverges 3.4× at Y>0.75; interior ratio 29.1 | **56.7 %** | **High** |
| **2** | **Leaf canopy (cutout/alpha-tested) lighting** — sun-lit leaf faces render ~1.4 % brighter in C++, no coverage/hole difference | flat ratio 16.2; bright-half +0.0057 vs dark-half +0.0007; bright-fraction identical (0.1354/0.1349); 9/9 pairs 20.8–22.1 % | **21.5 %** | High that it is real; **medium** on mechanism (sky-lit vs RT-shadowed leaf path) |
| **3** | **Water/ice translucent surface** — Rust ~1.1 % brighter, both sub-materials, static | flat ratio 29.5; A/A floor 51.6 dB (no animation to blame); open water 16.2×, ice 20.2×; far from clouds | **5.7 %** | High (real) / **medium** (mechanism) |
| 4 | Residue in `other` (12.6 % of frame: dark silhouette, trunks, distant props) | ratio 4.9, share 2.8 % | 2.8 % | Medium — a mixed bucket; not worth chasing before 1–3 |
| 5 | Cloud spill into the legacy `sky` ROI, and cloud/foliage silhouette inside the legacy `wall` ROI | flat sky ratio 1.3; cloud-free & ≥52 px sky = 54.6 dB vs 54.2 dB A/A; wall ROI 46.84 dB → 52.70 dB once sky+cloud removed, and same ratio (1.51) as the pure wall region | 11.7 % (attributed to #1) and 6.9 dB of the reported wall gap | **High** — a *negative* result that removes both the sky shader and the wall from suspicion |
| 6 | Opaque near-field materials (stone/dirt wall, hand), tonemap, AA/jitter, fog, exposure | wall flat 1.3× / edge 1.8× / bias +0.0001; hand 1.1×; flat-vs-edge ordering rules out AA | 1.2 % | **High** (negative) |
| 7 | Content/animation phase | cloud IoU 0.93 and area mismatch in the wrong direction; streaming not correlated; A/A spread (0.77 dB) ≫ cross spread (0.13 dB) | 0 % of the *offset* (sets the 47.5 dB A/A ceiling) | **High** (negative) |
| 8 | Rust diagnostic gap: no mask readback, no `rt-probe desc` line, pinned radiance stat | 0/3 masks, 0/3 desc lines, coverage read as exactly 22.0 % on three different scene states (sections 864 / 861 / 855) | 0 % of image gap | **Certain** (blocks attribution, not parity) |

**Bottom line.** The 36.47 dB is not a general renderer regression and not an animation
artifact. It is **one ~57 % cause (clouds) plus an ~21 % cause (leaf lighting)** living in the
non-opaque material path, with the entire opaque near-field path — 45 % of the pixels — already
at 1.3× of the A/A floor. The three materials that differ are exactly the three whose vanilla
draw is non-opaque (translucent water, `cutout_mipped` leaves) or is not a terrain batch at all
(the clouds, drawn by `net.minecraft.client.renderer.CloudRenderer`). The only mod-side cloud
hook is `CloudRendererShaderPackMixin`, which merely *suppresses* vanilla clouds when a shader
pack replaces the sky; neither `native/` nor `renderer/` implements a cloud pass, so in these
captures the clouds are vanilla geometry going through the backend's generic `RenderPass` path.
That is consistent with a blend/alpha/resolve difference in that generic path, but these six
frames cannot distinguish blend state from alpha test from resolve — hence E7.

---

## 9. Minimal discriminating experiments (ranked, all read-only)

Each is one capture series (~35 s per row, 3+3 rows for a distribution). Predictions are
derived from the tables above, so each experiment is falsifiable.

**E1 — vanilla clouds OFF, same pose (highest value, cheapest).**
Set the client's cloud option to off (world options / `bench` options file) and re-run the
6-capture matrix unchanged. *Prediction:* whole-frame **42.1 ± 1 dB** (cloud SSE 56.7 % plus
its halo removed; the halo pixels become clear sky, which measures 54.6 dB). If the result is
≳42 dB, cause #1 is confirmed and closed; if it stays near 37 dB, the cloud attribution is
wrong and the error is hiding elsewhere. This single experiment splits the gap into
"cloud" and "everything else" with no shader work.

**E2 — sky-only pose (the cloud pass in isolation).**
New scenario, pitch ≈ +55°, so the frame is >95 % sky+cloud and contains no terrain, water or
foliage; 3+3 captures at the same `worldTime`. *Prediction:* ≈25–26 dB if the cloud pass is
genuinely non-equivalent (it is 25.49 dB today on a 4.6 % footprint), versus ≳45 dB if the
cloud difference only manifests at silhouette/coverage edges seen against terrain. Also gives a
cloud-only A/A floor, which today can only be inferred from a 4.6 % footprint.

**E3 — water-only pose.**
Pitch ≈ −50° over the river, no sky, no clouds, no canopy. *Prediction:* ≈39 dB (matching the
measured water region) if result #3 is a genuine material difference; ≈51 dB (the water A/A
floor) if the water delta was an artifact of my median-derived mask or of edge coupling.
30 minutes of work, and it is the only region whose 29.5× flat ratio is currently unexplained
by anything other than "translucent".

**E4 — NRC/RR ablation at the same pose** (`rt_nrc=0`, then `rt_denoise=0`).
The RT/NRC state is identical in all six rows, so these captures cannot say whether the
water/foliage shading deltas are RT-side (radiance/denoiser composite) or raster-side.
*Prediction:* clouds unchanged (vanilla cloud quads are not RT-lit here); water and foliage
ratios collapse toward ~1 if the cause is in the radiance/denoise composite, and stay 10–30×
if it is in the base material pass. This is the cheapest way to keep NRC out of the ranked
list (or promote it).

**E5 — matched section set (needed only before trusting the residual).**
Capture only after both sides report an identical `sections`/`tris` (today: 855–865 and
1.481–1.509 M, a 1.8 % spread). The present data shows no correlation with tris, but the
residual 42 dB *cloud-free* number is one streaming artefact away from being trustworthy.

**E6 — Rust diagnostic parity (not an image test; a prerequisite).**
Make the Rust side emit (a) the `rt-probe … desc frame=/jitter=` line, (b) the mask readbacks
(`maskRaw`/`maskHand`/`maskResolved`), and (c) a radiance statistic that is not pinned to
0.3429/0.3434/22.0 %. Without (a) no cross-renderer jitter-phase claim can ever be made;
without (b) any mask-based attribution is C++-only; without (c) the radiance column is
unusable. This is a diagnostics-only change — no rendering behaviour.

**E7 (optional) — cloud render-type probe.** If the project wants the mechanism rather than the
attribution: draw the vanilla cloud quads into a debug target with the same blend state on both
backends and diff. The area-vs-threshold fingerprint (§7.2) and the 2× high-frequency energy
are already strong enough to point at coverage realisation, but only a state diff proves it.

### Gate implication for W6/W7

Do **not** gate the dynamic pose with clouds in frame: a cloud-free dynamic A/A floor is
49.7 dB and the current cross is 41.8 dB, so the pose cannot pass any threshold derived from
its own A/A distribution. Two options, both evidence-backed:

1. gate on the **cloud-excluded subset** (`<4 px` halo removed, 94 % of the frame) with a
   floor of its own from repeated captures, and treat clouds as a separately tracked item; or
2. run the dynamic gate on a **cloud-free pose** (E1/E2) and keep `parity-view-09000` as an
   informational capture that records the cloud and leaf-lighting deltas.

The **wall material** is the one component of this pose that already behaves like a gate should
(1.51× its own A/A floor on 45 % of the frame, cross MAE 0.00098 against an A/A MAE of 0.00077).
The legacy `wall` *rectangle* does not: it reads 46.84 dB (4.95×) only because 2.1 % of its
pixels are cloud/foliage silhouette. If the wall gate is kept, tighten the ROI to exclude the
silhouette (`x > 0.47 w, y < 0.70 h` **minus** the sky/cloud/foliage classes), or the gate will
keep failing on a pixel population it was never meant to test.

---

## 10. What this analysis does not settle

* **Mechanism inside the cloud path.** "Coverage realised per-pixel instead of blended" is
  inferred from the stipple/erosion, the 3.4× area deficit at Y>0.75, and 2–3× the
  high-frequency energy. It is consistent with an alpha-to-coverage-like resolve, a
  cutout-style threshold on a soft-alpha texture, or a dithered-transparency fallback — these
  are not distinguishable from final frames. E7 or a state diff settles it.
* **Why water is 1.1 % brighter and foliage 1.4 % dimmer in opposite directions.** Both are
  low-frequency, so they are smooth shading fields, not noise; whether they share a root cause
  with the cloud delta (translucent path) or are two separate small issues is open. E3 + E4
  decide.
* **Cross-renderer jitter phase.** Unmeasurable today: Rust emits no `desc` line and no mask.
  E6 is a prerequisite for any claim here. Note it is *also* unnecessary to explain the gap —
  the gap is tighter than the A/A spread jitter produces.
* **Absolute visual ranking.** PSNR weights bright pixels; the cloud region is bright
  (mean 0.73) and large-ish (4.6 %). The 1.93 % of pixels differing by >0.05 is the honest
  "how much of the frame visibly moves" number, and it is dominated by cloud edges and leaf
  highlights. Whether that is *acceptable* is a product call, not a measurement.
* `rt-probe` PGMs and the `wall`/`static` poses were not re-measured here; the wall ROI number
  quoted throughout is the dynamic-pose `x>0.47, y<0.70` rectangle, i.e. the same ROI the gate
  uses.

---

## 11. Reproduce

```powershell
# the original captures, reproduced by the harness (unchanged inputs)
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json `
  -Tag aa-<side>-<n> -PidScoped -InstanceId DX12-26.4-factory -NoBuild `
  -DllPath <dll> `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1" `
  -StableSettle
```

The measurement itself is small enough to state exactly. Masks come from the 6-frame median
(so cloud animation cannot bias the footprint). The snippet below is the core of it — the four
masks that carry 96 % of the error energy (the full §2 partition additionally resolves
hand/HUD/foliage/`other` by priority order, which only re-shuffles the 3 % tail):

```python
from PIL import Image
import numpy as np, itertools
B = r"...\mc-redstone-dx12\bench"
TAGS = [("C1","cpp-1"),("C2","cpp-2"),("C3","cpp-3"),
        ("R1","rust-1"),("R2","rust-2"),("R3","rust-3")]
img = {t: np.asarray(Image.open(f"{B}/matrix-aa-{f}-parity-view-09000.png")
                     .convert("RGB"), np.float32)/255.0 for t, f in TAGS}
med = np.median(np.stack([img[t] for t, _ in TAGS]), 0)     # animation-free template
Y  = med.mean(2)
BR = med[...,2] - med[...,0]
CH = med.max(2) - med.min(2)
yy = np.arange(720)[:,None]*np.ones((1,1280)); xx = np.ones((720,1))*np.arange(1280)[None,:]
sky   = (BR > 0.17) & (Y > 0.45) & (yy < 0.55*720)
cloud = (Y > 0.55) & (BR <= 0.17) & (CH < 0.13) & (yy < 0.42*720)
water = (yy > 0.55*720) & (xx < 0.48*1280) & (BR > 0.05)
wall  = np.zeros((720,1280), bool); wall[:int(.86*720), int(.44*1280):] = True
wall &= ~sky & ~cloud
def psnr(a, b, m):
    d = (img[a]-img[b])[m]; return 10*np.log10(1/max((d*d).mean(), 1e-14))
def share(a, b, m):
    t = ((img[a]-img[b])**2).mean(); return 100*((img[a]-img[b])[m]**2).sum()/(t*720*1280*3)
X = list(itertools.product(("C1","C2","C3"), ("R1","R2","R3")))
AA = [("C1","C2"),("C1","C3"),("C2","C3"),("R1","R2"),("R1","R3"),("R2","R3")]
```

---

## Appendix A — measured tables

### A.1 All 15 pairs, legacy ROIs (reproduces `AA-REPRO-2026-12-14`)

| pair | kind | whole | wall (x>0.47,y<0.70) | sky (x<0.47,y<0.70) |
|---|---|---:|---:|---:|
| C1-C2 | A/A | 48.46 | 55.00 | 45.12 |
| C1-C3 | A/A | 48.38 | 53.88 | 44.75 |
| C2-C3 | A/A | 48.20 | 54.56 | 44.67 |
| R1-R2 | A/A | 46.71 | 52.53 | 42.73 |
| R1-R3 | A/A | 46.67 | 52.69 | 42.69 |
| R2-R3 | A/A | 47.16 | 54.72 | 42.95 |
| C1-R1 | cross | **36.47** | 47.15 | 32.09 |
| C1-R2 | cross | 36.34 | 46.83 | 31.96 |
| C1-R3 | cross | 36.26 | 46.61 | 31.89 |
| C2-R1 | cross | 36.44 | 46.87 | 32.09 |
| C2-R2 | cross | 36.36 | 46.85 | 32.00 |
| C2-R3 | cross | 36.32 | 46.68 | 31.95 |
| C3-R1 | cross | 36.66 | 46.83 | 32.31 |
| C3-R2 | cross | 36.61 | 47.02 | 32.23 |
| C3-R3 | cross | 36.53 | 46.74 | 32.16 |

### A.2 Per-pair region share of the squared error (%) — all 9 cross pairs

| pair | sky | **cloud** | water | foliage | wall | other | whole dB |
|---|---:|---:|---:|---:|---:|---:|---:|
| C1-R1 | 12.1 | 56.6 | 5.5 | 21.3 | 1.2 | 2.9 | 36.47 |
| C1-R2 | 12.2 | 57.1 | 5.4 | 21.1 | 1.1 | 2.7 | 36.34 |
| C1-R3 | 11.5 | 57.2 | 5.4 | 21.7 | 1.2 | 2.7 | 36.26 |
| C2-R1 | 12.6 | 54.8 | 5.7 | 21.7 | 1.4 | 3.2 | 36.44 |
| C2-R2 | 12.3 | 55.4 | 5.7 | 22.0 | 1.2 | 2.9 | 36.36 |
| C2-R3 | 11.7 | 56.2 | 5.6 | 22.1 | 1.2 | 2.7 | 36.32 |
| C3-R1 | 11.3 | 57.1 | 5.9 | 20.8 | 1.5 | 3.0 | 36.66 |
| C3-R2 | 11.2 | 58.0 | 5.9 | 21.0 | 1.1 | 2.7 | 36.61 |
| C3-R3 | 10.6 | 58.3 | 5.8 | 21.3 | 1.1 | 2.6 | 36.53 |

### A.3 Cloud-agreement and noise fingerprint

| measure | C++ | Rust |
|---|---:|---:|
| cloud-mask area (6-frame mean) | 4.47 % | 4.71 % |
| A/A cloud-mask IoU | 0.970 | 0.976 |
| cloud A/A PSNR | 45.26 dB | 37.82 dB |
| Laplacian² energy, cloud pixels | 1.215e-3 | 3.459e-3 |
| 3×3 residual, cloud union | 0.00348 | 0.00737 |
| A/A residual correlation | 0.925 | 0.693 |
| implied per-frame random sd | 0.0026 | 0.0091 |

### A.4 Diagnostics present per side

| signal | C++ | Rust |
|---|---|---|
| `maskRaw` / `maskHand` / `maskResolved` | 3/3 present | **0/3** (`no mask texture available for sampling (rt_shadows off?)`) |
| `rt-probe … desc frame=/jitter=` | 3/3 | **0/3** |
| `meanRaw` spread over 3 runs | 0.3451–0.3718 (7.7 %) | 0.3429–0.3434 (0.1 %) |
| radiance coverage | 22.2 / 24.5 / 24.7 % | 22.0 / 22.0 / 22.0 % |
| warmup "scene changed" warnings | 2/3 | 3/3 (+ 1 sample-series + 1 capture warning) |

---

## Report block (AGENTS.md §9)

```
Files changed: docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md   (this document only)
Mechanism:     n/a - read-only analysis; no executable path was changed.
Effect:        Region attribution of the dynamic-pose C++/Rust gap.
               whole-frame A/A 47.53 dB (C++ 48.35 / Rust 46.84) vs cross 36.44 dB (9 pairs,
               sd 0.13).  Error-energy share: cloud 56.75% (4.56% of pixels, 25.49 dB cross
               vs 40.11 dB A/A, ratio 29.0x), foliage 21.45% (10.5x), sky 11.71% (6.2x,
               entirely cloud spill - flat sky ratio 1.3x, >=52 px from cloud 54.6 dB vs
               54.2 dB A/A), water 5.66% (18.8x), wall 1.23% (45.2% of pixels, 1.5x),
               hand 0.16% (1.1x).  Cloud+4 px halo = 6.0% of pixels carrying 72.9% of the SSE.
               Legacy wall ROI gap corrected: 46.84 dB (4.95x floor) -> 52.70 dB (1.51x) once
               the 2.1% cloud/foliage silhouette inside the rectangle is removed; the wall
               material itself is at the floor.  Clear-sky >=52 px from any cloud = 54.6 dB
               vs a 54.2 dB C++ A/A floor.
               Content excluded: cloud geometry agrees (IoU 0.93 cross vs 0.97 A/A,
               displacement <=0.35 px, area +5.4% in the opposite direction to the 3.4%
               brightness deficit); clouds do not drift measurably between runs; streaming not
               correlated; jitter phase differs even within the three C++ captures.
Regression:    none - no code, client, shader or GPU state was touched; captures used as found.
               Legacy anchor reproduced exactly (C1-R1 = 36.47 / 47.15 / 32.09), so the new
               numbers are comparable with AA-REPRO-2026-12-14.
Default:       n/a (analysis). Recommended gate change: do not gate the dynamic pose with
               clouds in frame; gate the cloud-excluded subset (94% of frame, 41.8 dB today)
               or a cloud-free pose, keep parity-view-09000 informational, and tighten the
               legacy wall rectangle to exclude the sky/cloud/foliage silhouette.
Open:          (1) mechanism inside the cloud path (alpha-to-coverage-like resolve vs cutout
               threshold vs dithered transparency) - needs E7 or a blend-state diff;
               (2) whether water (+1.1% Rust brighter) and foliage (-1.4% Rust dimmer) share a
               root cause - needs E3/E4; (3) cross-renderer jitter phase - needs Rust
               diagnostic parity (E6); (4) the residual 42 dB cloud-free number is one
               matched-section-set run (E5) away from being trustworthy.
```
