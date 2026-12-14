# Parity A/A reproducibility gate

Status: tooling implemented 2026-12-14; the `dynamic-masked` gate was added the
same day and is CPU-calibrated on the six committed stable-settle captures
(section 5). A **registration precondition** (section 4.1) now phase-correlates
every same-side and cross-side pair before any metric can be attributed to a
renderer; a misregistered pair makes the verdict `inconclusive`. **No fresh
in-world A/A run has happened from this worktree** (no client/GPU/lease). The
CPU paths and thresholds are tested; the capture commands are ready to run and
are documented below exactly.

Companion docs: [PARITY.md](PARITY.md) (the gate procedure and published
evidence), [PARITY-BENCH-ANALYSIS-2026-12-14.md](../../docs/PARITY-BENCH-ANALYSIS-2026-12-14.md)
(the audit that showed why a single capture is not a gate),
[GATE-REGISTRATION-2026-12-14.md](../../docs/GATE-REGISTRATION-2026-12-14.md)
(the registration-precondition change and its measured evidence).

---

## 1. Why three captures

The 2026-12-14 audit recomputed the same-renderer repeatability on the committed
A/A pairs:

| repeat (same pose, config, binary) | whole-frame PSNR |
|---|---|
| C++ vs C++ (`cpp-nort` vs `cpp-nofsr`) | **47.56 dB** |
| Rust vs Rust (`rust-nort` vs `rust-nofsr`) | **30.88 dB** |
| Rust vs Rust (wall pose, HDR+FG) | **57.45 dB** |

The published dynamic cross-vendor pairs are 26.6 dB and 37.0–37.5 dB. Those
numbers are the same size as Rust's own run-to-run noise, so a single pair cannot
tell a renderer difference from a re-run. A gate also cannot flap on the A/A
floor, and it must be reported next to that floor.

This tool therefore requires **three captures per DLL/side** and reports:

* pairwise PSNR/MAE within each side (the three A/A pairs) with median and range;
* pairwise PSNR/MAE for every content-valid C++ × Rust pair, with median and range;
* the conservative A/A floor per ROI (minimum PSNR and maximum MAE over both
  sides' pairs);
* a verdict (`pass` / `fail` / `inconclusive`) that is explicit about whether
  the measurement can resolve a difference at all.

A third derivation it enforces: **never compare the last JSON sample** for
radiance or mask. A row's `radiance` string is the last of its five in-process
samples, and `maskRaw/maskHand/maskResolved` are series. The report takes a
**3-sample mean across the three captures** for radiance and averages **every
sample of every capture** for masks; each row's last value is kept in the JSON
(`last_values`) only to prove it was not used.

---

## 2. Files

| File | Role |
|---|---|
| `renderer/tools/parity_repro.py` | `capture` (run one side, write a manifest) and `report` (JSON + Markdown + verdict), including the `dynamic-masked` gate and the registration precondition |
| `renderer/tools/parity_compare.py` | the metric code (`metrics`, ROIs) and the dynamic-pose region partition (`classify_regions`, cloud+4px halo / foliage / HUD exclusion, per-region + masked SSE/PSNR); `--regions` prints the same table ad hoc |
| `renderer/tools/test_parity_repro.py` | CPU-only tests; no Minecraft, no GPU, no lease. One corpus test is skipped unless `PARITY_CAPTURE_CORPUS` points at the machine-local 2026-12-14 captures |
| `bench/scenarios/parity-aa-static.json` | quick in-session A/A: wall pose × 3 scenarios in one launch |
| `bench/scenarios/parity-aa-dynamic.json` | quick in-session A/A: dynamic pose × 3 scenarios in one launch |

The existing one-scenario files (`parity-static.json`, `parity-dynamic.json`,
`parity-dynamic-frozen.json`, `parity-dynamic-long.json`) are used unchanged
with `--launches 3`. That is the **strict** A/A mode (three launches), which is
the method the corpus floors were measured with. The `parity-aa-*` files are a
cheaper in-session variant (three rows in one launch); they measure NRC/RR
history drift across scenarios but not launch-to-launch variance. Prefer
`--launches 3` for a gate decision.

---

## 3. Exact commands

Run from the repository root. `$py` is any Python with numpy + Pillow (the
bundled DSH runtime works). The capture command wraps `scripts/bench.ps1`; it
passes `-NoBuild` unless `--build` is given, so the DLL you name is the DLL
measured. With `--launches 3` the runs are tagged `<tag>-r1`, `<tag>-r2`,
`<tag>-r3`, so the harness artifacts are `bench\matrix-<tag>-rN.jsonl` and the
per-run captures are `bench\matrix-<tag>-rN-<scenario>.png`.

```powershell
$py = "<python with numpy+Pillow>"

# --- C++ oracle, strict across-launch A/A: three launches, one capture each ---
& $py renderer\tools\parity_repro.py capture --side cpp `
  --tag cpp-aa-static --launches 3 `
  --scenario bench\scenarios\parity-static.json `
  --dll native\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0" `
  --pid-scoped --instance-id DX12-26.4-factory

# --- Rust side: identical scenario, overrides and instance; different DLL ---
& $py renderer\tools\parity_repro.py capture --side rust `
  --tag rust-aa-static --launches 3 `
  --scenario bench\scenarios\parity-static.json `
  --dll renderer\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0" `
  --pid-scoped --instance-id DX12-26.4-factory

# --- report: JSON + Markdown under bench\ ---
& $py renderer\tools\parity_repro.py report `
  --cpp bench\parity-cpp-aa-static.manifest.json `
  --rust bench\parity-rust-aa-static.manifest.json `
  --gate static --out-dir bench
```

Outputs: `bench\parity-repro-report.json` and `bench\parity-repro-report.md`
(override with `--json-out` / `--md-out`). Exit code is the verdict:
`0` pass, `1` fail, `3` inconclusive, `4` unusable input.

`report` also checks registration on every pair. If a pair's median tile shift
exceeds **1.0 px** the verdict is `inconclusive` (never pass/fail) and the JSON
`registration` block records all nine tile shifts. The only override is an
explicit, reason-bearing flag:

```powershell
--allow-registration-shift "known camera defect in the 2026-12-14 attr-nrc capture"
```

The reason is required (empty/whitespace exits `4`), is recorded in the JSON,
the Markdown and the precondition detail, and does not hide the shifted pairs.
It also does not bypass any other precondition: a misregistered capture can
still collapse the A/A floor, in which case the verdict stays `inconclusive`
for that reason. Section 4.1 has the method and calibration.

For a quick in-session A/A (one launch, three scenarios) swap the scenario and
launches:

```powershell
--scenario bench\scenarios\parity-aa-static.json --launches 1
```

The same pair of commands with `parity-aa-dynamic.json` / `parity-dynamic.json`
and `--gate dynamic` measures the dynamic A/A floor. Dry-run the capture path
without launching by pointing `--no-launch` at artifacts that already exist:

```powershell
& $py renderer\tools\parity_repro.py capture --side cpp --tag cpp-aa-static `
  --launches 3 --scenario bench\scenarios\parity-static.json --no-launch `
  --bench-dir bench
```

### Masked dynamic regression gate (the dynamic pose that is actually gated)

`parity-dynamic.json` with the all-on profile is the capture the
`docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md` attribution is based on. The
`dynamic-masked` gate measures the cloud+4 px halo / foliage / HUD-excluded
region and keeps the whole frame and every excluded class informational. It is
a regression gate for the rest of the frame, not a parity certification (see
section 5).

```powershell
$overrides = "amd_fg=0;hdr=0;render_scale=100;hud_native=0;" +
             "rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1"

& $py renderer\tools\parity_repro.py capture --side cpp --tag cpp-aa-dynamic `
  --launches 3 --scenario bench\scenarios\parity-dynamic.json `
  --dll native\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides $overrides --pid-scoped --instance-id DX12-26.4-factory

& $py renderer\tools\parity_repro.py capture --side rust --tag rust-aa-dynamic `
  --launches 3 --scenario bench\scenarios\parity-dynamic.json `
  --dll renderer\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides $overrides --pid-scoped --instance-id DX12-26.4-factory

& $py renderer\tools\parity_repro.py report `
  --cpp bench\parity-cpp-aa-dynamic.manifest.json `
  --rust bench\parity-rust-aa-dynamic.manifest.json `
  --gate dynamic-masked --out-dir bench
```

Exit code: `0` pass, `1` fail, `3` inconclusive, `4` unusable input. The
three-launch mode is the strict A/A method (three separate client launches).

Ad-hoc region view of one pair (no manifests, no gate verdict):

```powershell
& $py renderer\tools\parity_compare.py `
  --cpp bench\matrix-aa-cpp-1-parity-view-09000.png `
  --rust bench\matrix-aa-rust-1-parity-view-09000.png `
  --mode dynamic --regions `
  --template bench\matrix-aa-cpp-2-parity-view-09000.png `
  --template bench\matrix-aa-cpp-3-parity-view-09000.png `
  --template bench\matrix-aa-rust-2-parity-view-09000.png `
  --template bench\matrix-aa-rust-3-parity-view-09000.png `
  --mask-out bench\dynamic-gate-keep.png
```

### Gate variants

The scenario and overrides select what is measured; the gate selects the
thresholds. Both sides must use the *same* scenario hash and overrides — the
report refuses otherwise.

| measured | scenario | `--overrides` | `--gate` |
|---|---|---|---|
| core static (wall, effects off) | `parity-static.json` | all-off string above | `static` |
| core frozen (material) | `parity-dynamic-frozen.json` | all-off string above | `core-frozen` |
| full stack SDR (wall) | `parity-static.json` | `amd_fg=0;hdr=0;render_scale=100;hud_native=0` | `full-sdr` |
| full stack HDR+FG (wall) | `parity-static.json` | `amd_fg=1;hdr=2;render_scale=100;hud_native=1` | `full-hdr` |
| dynamic (informational) | `parity-dynamic.json` | config of the number being interpreted | `dynamic` |
| **dynamic masked** (cloud+halo/foliage/HUD excluded) | `parity-dynamic.json` | all-on string above | `dynamic-masked` |

`tick freeze` also freezes NRC/RR history; frozen all-on captures are not a
steady-state signal (PARITY.md). Use `core-frozen` only for the effects-off
material gate.

---

## 4. Thresholds

Every number below comes from
[PARITY-BENCH-ANALYSIS-2026-12-14.md](../../docs/PARITY-BENCH-ANALYSIS-2026-12-14.md)
§8. `--margin-db` defaults to **3.0** and `--max-tris-delta` to **0.02**.

| gate | checks (median of the content-valid cross-vendor pairs) | required per-side A/A floor |
|---|---|---|
| `static` | wall PSNR ≥ 50.0 dB; wall MAE ≤ 0.0020 | wall PSNR ≥ **55.0 dB** |
| `core-frozen` | whole PSNR ≥ 47.0; wall PSNR ≥ 55.0; whole >0.05 ≤ 0.5% | whole and wall PSNR ≥ **55.0 dB** |
| `full-sdr` | whole PSNR ≥ 49.5; wall PSNR ≥ 49.0; wall MAE ≤ 0.0020; wall >0.05 ≤ 0.05% | whole and wall PSNR ≥ **50.0 dB** |
| `full-hdr` | whole PSNR ≥ 49.0; wall PSNR ≥ 48.5; wall MAE ≤ 0.0019 | whole and wall PSNR ≥ **50.0 dB** |
| `dynamic` | no parity threshold (informational) | whole PSNR ≥ **45.0 dB** |
| `dynamic-masked` | masked PSNR ≥ **41.5 dB**; masked MAE ≤ **0.0028**; masked >0.05 ≤ **0.8%** (whole frame and every region are informational) | masked PSNR ≥ **47.0 dB** |

The 3 dB margin also puts an implicit floor under each PSNR threshold: a
threshold T can only be certified when the A/A floor is at least T + 3 dB. In
practice that is the stricter of this and the table:

| gate | threshold | implicit A/A floor |
|---|---|---|
| `static` | wall 50.0 | wall ≥ 53.0 (table requires 55.0) |
| `core-frozen` | wall 55.0 | wall ≥ 58.0 (table only requires 55.0) |
| `full-sdr` | wall 49.0 | wall ≥ 52.0 (table requires 50.0) |
| `full-hdr` | wall 48.5 | wall ≥ 51.5 (table requires 50.0) |
| `dynamic-masked` | masked 41.5 | masked ≥ 44.5 (table requires 47.0) |

Noise rules, enforced in addition to the table:

* Every gated PSNR threshold must be at least `--margin-db` **below** the
  corresponding A/A floor. If not, the session cannot certify the gate and the
  verdict is `inconclusive` (the gate would sit inside the noise: the current
  all-on wall gate passes by 0.30 dB while the A/A wobble is ±1.5 dB).
* Every MAE threshold must be at least the A/A MAE floor, and every `>0.05%`
  threshold at least the A/A outlier floor.
* `--min-aa-psnr` is not separately configurable on the CLI in v1; the
  per-gate value in the table is the requirement. The report prints the floor
  next to every gated number.

### 4.1 Registration precondition (every gate)

`camPose`/`yaw`/`pitch` in the harness JSONL are the **requested** pose, not
proof that two captures show the same camera. On 2026-12-14 the committed C++
`matrix-attr-nrc-cpp` capture reported the canonical pose while its image was
displaced by 7.62 px, which made the RR-on cross numbers that used it camera
measurements rather than renderer measurements
(`docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md`). The A/A pipeline therefore
refuses to attribute a metric to a renderer until the pair is registered.

**Method.** Every same-side and cross-side pair is phase-correlated on a 3×3
tile grid: per-tile luma, tile-mean removed, Hann window, whitened cross-power,
parabolic sub-pixel peak (`phase-correlation-median-tile/1`). This is the
estimator of `tools/foliage_water_probe.py` and `tools/rr_cloud_probe.py`,
ported into `parity_repro.py`; the probe files are unchanged. The **median** of
the nine tile displacements is gated; the worst tile is recorded but not gated
because a textureless sky/cloud tile can produce an aliased false peak.

**Threshold.** A pair is **misregistered** when its median tile displacement
exceeds **1.0 px**. Calibration:

| set | median tile | worst tile |
|---|---:|---:|
| committed 3+3 A/A family (15 pairs) | ≤ 0.06 px | ≤ 0.26 px |
| fresh 2026-12-14 masked 3+3 (15 pairs, replay) | ≤ 0.030 px | ≤ 1.41 px (one cloud tile) |
| `matrix-attr-nrc-cpp` vs the same pose | 7.62 px (published); 7.78–7.95 px vs the fresh masked captures | 13.34 px |

1.0 px is >16× the A/A median, >3× the A/A worst tile and 7.6× below the
observed defect, so it flags a camera difference without flagging capture
noise. Do not raise it without a fresh A/A corpus and a docs update; a
threshold above the defect would let a camera difference through as data.

**Behaviour.** The check runs for **every gate** (`static`, `core-frozen`,
`full-sdr`, `full-hdr`, `dynamic`, `dynamic-masked`) before the metric
preconditions. A misregistered pair makes the verdict `inconclusive`, never
`pass`/`fail`. Nothing is resampled: the images are refused, not corrected. The
report JSON's `registration` block records `method`, `threshold_px`,
`tile_grid`, and per pair `median_shift_px`, `max_shift_px`, `max_tile`, the nine
tile `{row, col, dx, dy, magnitude}` entries and `registered`; the Markdown adds
a pair table plus the full tile shifts for every misregistered pair.

**Waiver.** `--allow-registration-shift "<reason>"` is the only override. The
reason must be non-empty (otherwise exit `4`; ≤500 characters) and is recorded
in `registration.waiver.reason`, the precondition detail and the Markdown. The
shifted pairs stay listed as waived, and every other precondition still applies.
For example, waiving the known-bad `matrix-attr-nrc-cpp` pair only clears the
registration check; the masked A/A floor collapses to 24.10 dB and the verdict
stays `inconclusive`. That is deliberate: the waiver accepts the measurement
problem explicitly, it does not make the run certifiable.

### Verdict rules

1. **Preconditions must hold** (captures, registration, scene content,
   state/config, scenario, PNG hashes, mask presence, launch constancy).
   Otherwise `inconclusive`.
2. The A/A floor for every PSNR-gated ROI must meet the gate's minimum.
   Otherwise `inconclusive` — a noisy session fails loudly instead of passing
   quietly.
3. Every threshold must be outside the noise (rules above). Otherwise
   `inconclusive`.
4. If every check passes → **pass**; if a check misses → **fail** (the threshold
   is already at least 3 dB outside the floor, so the miss is attributable).
5. `dynamic` has no threshold: **pass** means the cross-vendor PSNR is at least
   3 dB worse than the A/A floor, i.e. the difference is attributable to the
   renderers; **inconclusive** means it is indistinguishable from same-renderer
   noise. The report says which in the "Why" list.
6. `dynamic-masked` additionally requires the mask content/agreement
   preconditions in section 5. A mask that cannot prove it was built on the
   calibrated scene makes the verdict `inconclusive`, never `pass`.

A pass can still be *noise-dominated* when the cross-vendor value is better than
the A/A floor; the report notes that the value is a similarity bound, not an
attributable per-renderer delta. That is the honest reading of the wall pose,
where Rust repeats at 57.45 dB.

---

## 5. The masked dynamic gate (`dynamic-masked`)

`docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md` showed that the dynamic-pose gap is a
deterministic non-opaque-material difference concentrated in clouds (56.7% of
the squared error) and leaf-canopy lighting (21.5%), while the opaque near-field
path is already at 1.5x of its own A/A floor. Gating the whole dynamic frame
therefore asks the gate to certify a known, separately tracked material delta;
the recommendation was to gate the **cloud/foliage/HUD-excluded subset** and keep
the excluded classes as tracked information. `dynamic-masked` implements that.

### 5.1 Mask construction

`parity_compare.classify_regions` (`dynamic-regions/1`) builds a per-pixel
**median template from every capture on both sides** (3+3 = 6 images in the
three-launch mode) and partitions it. The rules are colour/position rules on the
template, never on a diff, so the mask cannot be selected from the error it is
about to measure:

| class | rule (on the per-pixel median template) | measured area (2026-12-14 corpus) |
|---|---|---:|
| `sky` | `B-R > 0.17`, `Y > 0.45`, upper 55% | 13.44% |
| `cloud` | `Y > 0.55`, `B-R <= 0.17`, chroma < 0.13, upper 42% | 4.56% |
| `water` | lower 45%, left 48%, `B-R > 0.05` | 9.91% |
| `foliage` | `G > R+0.02`, outside sky/cloud/water | 9.80% |
| `wall` | `x > 0.44w`, `y < 0.86h`, minus the classes above / hand / HUD | 45.15% |
| `hand` | bottom-right, warm bright (`R > 0.35`, `R > B+0.06`) | 3.29% |
| `hud` | hotbar `x in [0.275, 0.725]w, y >= 0.885h` + centre crosshair ±1.2% | 5.17% |
| `other` | unclassified (dark silhouette, trunks, distant props) | 8.69% |

Priority is `cloud > sky > water > foliage > hud > hand > wall > other`; every
pixel gets exactly one class, so the region statistics partition the SSE.

The gate excludes:

* **cloud + a 4 px halo** (disk dilation). The halo matters: excluding cloud
  pixels alone leaves the boundary error, and the analysis showed the MSE ratio
  stops improving past 4 px (6.1x at <4 px, 5.9x at <64 px while dropping another
  17% of the frame). A 4 px halo removes 6.4% of the frame in the corpus.
* **the whole foliage class** (the canopy plus its cutout silhouette, which is
  where the cutout-leaf lighting delta lives; 22.1% of the cross SSE).
* **the HUD** (vanilla hotbar and crosshair; a separate composite path).

On the 2026-12-14 corpus the exclusion is **20.77%** of the frame and the kept
mask is **79.23%**. `keep = ~(cloud_halo | foliage | hud)`; the per-side keep
masks agree with the shared mask at IoU 0.995 (C++) / 0.993 (Rust), and the two
renderers' own cloud/foliage/water class masks agree at IoU 0.936 / 0.918 / 0.998
(cloud area ratio 0.946, foliage 1.015). The masks' SHA-256 is recorded in the
report (`mask.shared.keep_sha256`) so a published number can be tied to the
partition that produced it. The HUD rule is calibrated for the 1280x720
`hud_native=0` capture; a different window or HUD mode needs its own calibration.

### 5.2 Preconditions (a mask cannot certify an uncalibrated scene)

In addition to the existing preconditions (3+ captures per side, identical
scenario/pose/time/sun, triangle count within 2%, TLAS and mask readback when
RT is requested, config/state identity, PNG hashes), `dynamic-masked` requires:

| check | requirement | corpus value |
|---|---:|---:|
| kept fraction | 65% .. 95% | 79.23% |
| shared area, sky | ≥ 5% | 13.44% |
| shared area, cloud | ≥ 2% | 4.56% |
| shared area, water | ≥ 3% | 9.91% |
| shared area, foliage | ≥ 4% | 9.80% |
| shared area, wall | ≥ 25% | 45.15% |
| cross-side cloud IoU | ≥ 0.85 | 0.936 |
| cross-side foliage IoU | ≥ 0.85 | 0.918 |
| cross-side water IoU | ≥ 0.90 | 0.998 |
| cross-side keep IoU | ≥ 0.95 | 0.989 |
| cloud cpp/rust area ratio | 0.80 .. 1.25 | 0.946 |
| foliage cpp/rust area ratio | 0.80 .. 1.25 | 1.015 |
| per-side keep vs shared keep IoU | ≥ 0.97 | 0.995 / 0.993 |

These are a **content fingerprint** of the calibrated pose, not thresholds to
tune. A black/failed scene has no classes and fails the area minima; a different
world or an upside-down frame fails the area minima and the IoU checks; a
renderer that draws a different structure gets a different partition. In every
such case the verdict is `inconclusive` — the gate never passes on content it
cannot prove it is measuring. The scene-content (triangles) and scenario-hash
checks still run unchanged.

### 5.3 Thresholds and the evidence behind them

The gate is calibrated on the six committed stable-settle captures
(`matrix-aa-cpp-{1,2,3}` / `matrix-aa-rust-{1,2,3}`, all-on profile,
`parity-view-09000`, 1280x720), the same images as the region analysis:

| quantity | value |
|---|---:|
| masked A/A pairs (3 C++ + 3 Rust) | **50.15 .. 51.94 dB** (floor **50.15**) |
| masked cross-vendor pairs (9) | **42.60 dB** median, 42.38 .. 42.89, sd 0.18 |
| masked A/A MAE / >0.05% floor | 0.00129 / 0.080% |
| masked cross MAE | 0.00238 median, 0.00251 max |
| masked cross >0.05% | 0.600% median, 0.635% max |
| whole frame (informational) | 36.44 dB median |
| cloud region (informational) | 25.51 dB, 57.1% of the frame SSE |
| foliage region (informational) | 32.85 dB, 22.1% |
| water region (informational) | 38.89 dB, 5.7% |
| wall region (informational) | 53.25 dB, 0.9% |

The gate checks are:

* masked PSNR **≥ 41.5 dB** — 1.10 dB below the measured median and **8.65 dB
  below the masked A/A floor**, so a >1.1 dB regression in the kept region fails
  while the same-renderer spread (sd 0.18 dB) cannot flap it;
* masked MAE **≤ 0.0028** — the measured max 0.00251 plus 11.6%;
* masked `>0.05%` **≤ 0.8%** — the measured max 0.635% plus 26%;
* per-side masked A/A floor **≥ 47.0 dB** — 3.15 dB below the measured floor;
  with the 3 dB margin rule the PSNR threshold can only be certified when the
  floor is at least 44.5 dB, and 47.0 is the stricter requirement.

**This is a new gate, not a lowered threshold.** No existing gate threshold
moved. The masked threshold is a regression bound, not a parity claim: the kept
region is still 7.55 dB below its own A/A floor because the residual is
concentrated in cloud spill into `sky` (52.7% of the kept SSE) and `water` (29.4%)
— both reported in the same run. If the kept region ever reaches its A/A floor,
the report says so ("within the margin" note) and the threshold remains a
similarity bound. Changing 41.5/0.0028/0.8/47.0 requires a fresh 3+3 A/A corpus
and a docs update; do not tune them against a single pair.

### 5.4 What is gated, what is informational

Only the masked ROI is gated. Every run reports, and never gates:

* the whole frame (36.44 dB in the corpus);
* each region's PSNR/MAE/outlier rate, area and share of the frame SSE, with
  the MSE ratio to that region's own A/A floor;
* the masked A/A floor and the whole-frame A/A floor.

That is deliberate. A mask that hid the excluded material deltas would be a
weaker gate than no mask. The `informational` block in the JSON and the
"Informational (not gated)" table in the Markdown are the reason a pass cannot
be misread as "the dynamic pose is at parity".

### 5.5 Replaying the 2026-12-14 corpus

```powershell
$env:PARITY_CAPTURE_CORPUS = "<repo>\bench"
& $py renderer\tools\test_parity_repro.py CorpusEvidenceTests -v
```

This test is skipped unless the environment variable is set (bench artifacts are
machine-local). It re-derives the partition and the numbers above from the six
PNGs and asserts them. It does **not** replay the corpus through
`capture --no-launch`: those six launches recorded different
`build.jarSha256` content ids (C++ `6b57…`, `25ab…`, `52f2…`; Rust `90a0…`,
`61bb…`, `98bc…`) even though the jar name and DLL are the same, so the capture
path refuses them as "different builds" within a side and the report's
`mod_jar` check would compare different jars across sides. The analysis
document's statement that only `dllSha256` differs is not accurate for the jar
block. A fresh 3+3 run from one deploy has one jar on both sides and is not
affected; until that run exists, the masked gate has no in-world verdict, only
the CPU calibration above. The run also inherits the existing
`cpp_mask_present` / `rust_mask_present` precondition: the 2026-12-14 Rust rows
carry no mask readback (`no mask texture available for sampling (rt_shadows
off?)`, the analysis document's E6 diagnostic gap), so the first fresh run must
include the Rust mask/visibility handle or the report is `inconclusive` even
when the masked image numbers pass. The gate does not waive that precondition.

---

## 6. What each manifest records

`capture` writes one manifest per side (`bench\parity-<side>-<tag>.manifest.json`):

| block | contents |
|---|---|
| `scenario` | path, SHA-256, scenario ids |
| `overrides` | the raw `bench.ps1 -Overrides` string |
| `build` | DLL SHA-256, jar name + content id, adapter, Java version |
| `config` | the **full** `effectiveConfig` read back from the properties file after the setters ran (no whitelist) |
| `state` | maxFps cap, vsync, HDR requested (`hdr=`), HDR10 output active parsed from `[dx12-hdr] surface created` in `dll-diag.log`, surface format, window, guiScale, inactivity limit |
| `launches` | per launch: tag, bench command, done marker, options.txt snapshot (full key/value map + SHA-256) |
| `captures` | per capture: PNG path + SHA-256 + size, scene `sections/built/tris/tlas`, camPose, worldTime, sunDeg, mask series (all values + mean + last), parsed radiance line (all fields + last sample) |
| `repo` | git commit/branch/dirty flag |
| `warnings` | missing options/diag log, row warnings (e.g. unsafe player) |

`report` re-hashes every PNG; a capture that changed after the manifest was
written fails a precondition and the verdict is `inconclusive`. The Markdown
report prints the two manifest hashes, the per-capture PNG hashes, the full
effective config for both sides, and the scene/state tables.

### Scene-content precondition

* 3+ captures per side, equal count, same scenario ids, same capture dimensions.
* Same `poseRequested`/`camPose` (0.01), `worldTime`, `sunDeg` (0.15°).
* If `rt_shadows=1`: every capture must have a built TLAS (`tlas=yes`, `tris>0`)
  and a non-empty mask series. The audit found nine rows that claimed RT with
  `sections=0 built=0 tris=0 tlas=no`; those now fail the precondition.
* Every C++ × Rust pair used for an image number must have
  `|tris_cpp / tris_rust − 1| ≤ 0.02`. At least 3 valid pairs are required. The
  report lists all nine pairs with their ratio; invalid pairs are excluded.
* `sections` is recorded and shown but is **not** gated: the same C++ binary at
  the same pose produced 845–978 sections (+15.7%) across runs, so a section
  count cannot be a precondition without failing valid content.

### State/config precondition

Reported as individual checks: `max_fps`, `vsync`, `hdr_requested`,
`hdr_output_active`, `window`, `gui_scale`, `effectiveConfig` (full key-by-key),
`mod_jar`, `adapter`, `overrides`, and per-side launch constancy. Any mismatch
names the axis and makes the verdict `inconclusive`: the pair is a config
experiment, not parity. HDR/state values that were not recorded are a failure by
default; `--allow-unknown-state` downgrades that to a pass-with-warning for
post-hoc analysis.

---

## 7. 3-sample radiance/mask semantics

* **Radiance.** Each row's `radiance` string is the last of its five in-process
  samples. The report uses the **mean of the three captures' `meanRaw`** (and
  mean `coverage`/`ratio(means)`), reports the capture-to-capture range, and
  keeps each row's last value in `last_values`. When RT denoise is off the field
  is empty and the section says so instead of inventing a zero.
* **Mask.** `maskRaw`/`maskHand`/`maskResolved` are `frame=value` series (three
  samples in the committed parity scenarios). The report averages **every sample
  of every capture** (3 captures × 3 samples = 9 values per side), reports each
  capture's mean and range, and keeps the last values only as proof they were
  not used. The cross-vendor delta is compared with the A/A capture range.
* **Images.** All three within-side pairs and all nine cross-vendor pairs are
  computed with `renderer/tools/parity_compare.py`'s metric functions and ROIs
  (whole, wall `x∈[0.47,1] × y∈[0,0.70]`, sky/water `x∈[0,0.47] × y∈[0,0.70]`),
  so the numbers are directly comparable to every published gate value.

---

## 8. Tests (no client)

```powershell
& $py renderer\tools\test_parity_repro.py -v
```

30 CPU-only tests build synthetic rows + PNGs + options.txt + a `dll-diag.log`
and cover: pass, one-launch/three-scenario mode, scene-content mismatch, state
mismatch, noisy A/A floor, a real regression, unknown HDR state (strict and
`--allow-unknown-state`), fewer-than-three captures, a missing PNG, the dynamic
informational gate both ways, and `--help`. They also assert that the radiance
statistic is the 3-sample mean (0.11) and not the last sample (0.12), and that
the mask mean is over all samples (0.3667) and not the last (0.1).

The synthetic captures now carry a shared deterministic luminance texture
(identical in every frame, added before the per-capture noise). A flat colour
ramp has no registration signal, so without it the new precondition would
report a false displacement on a test artifact that no real capture resembles;
the texture is the shared-scene / independent-noise split of a real A/A pair
and is added equally to all three channels, so no classifier colour rule
changes.

The registration additions cover:

* the estimator on a known **sub-pixel** Fourier shift (3.0, −2.0 px) plus an
  identical pair; the nine tile records, median/worst, and the fail-closed
  too-small-frame case;
* a report with all 15 pairs (3 + 3 same-side, 9 cross-side) recorded and
  registered, and the Markdown registration section;
* a shifted Rust side under `--gate dynamic-masked` that is `inconclusive`
  (exit 3), with the same-side Rust pairs still registered and every cross pair
  over the threshold, and the full tile shifts printed;
* the waiver: empty/whitespace `--allow-registration-shift` exits 4, a real
  reason turns the registration check into `WAIVED` with the reason recorded in
  JSON and Markdown, and the verdict is no longer blocked by registration;
* the pinned thresholds: `REGISTRATION_MAX_MEDIAN_TILE_PX == 1.0`,
  `REGISTRATION_TILE_GRID == 3`, and every gate threshold unchanged.

The masked-gate additions cover:

* the classifier contract (areas, four-pixel cloud halo, cloud/foliage/HUD
  excluded, wall/hand kept, the partition is not symmetric under a flip);
* a pass whose only deltas are cloud + foliage + HUD (whole-frame collapses to
  ~28 dB, the masked gate still passes, the excluded regions stay in the
  informational block);
* a kept-region regression that fails;
* scene-content (triangle) mismatch, a flipped/different composition and a
  black scene that are all `inconclusive` via the content fingerprint;
* a noisy A/A floor and a two-capture manifest that the report refuses;
* `parity_compare.py --regions` (JSON + `--mask-out`), and the legacy path when
  `--regions` is absent.

Two tests (`CorpusEvidenceTests`) are skipped unless `PARITY_CAPTURE_CORPUS`
points at the machine-local 2026-12-14 captures: one re-derives the published
masked numbers from the six real PNGs (section 5.5), the other asserts that all
15 pairs of those PNGs are registered (worst median 0.046 px) and that the
`matrix-attr-nrc-cpp` capture in the same directory is detected as
misregistered (>3 px). Run them with:

```powershell
$env:PARITY_CAPTURE_CORPUS = "<repo>\bench"
& $py renderer\tools\test_parity_repro.py CorpusEvidenceTests -v
```

---

## 9. What this does not settle

* No in-world A/A run has happened from this worktree. The thresholds in §4 are
  the W6 proposals, not re-derived from a fresh three-capture session. The
  `dynamic-masked` thresholds are calibrated on the six stable-settle captures
  of 2026-12-14, but no fresh 3+3 session has re-measured them.
* The registration precondition is exercised on CPU only in this worktree. A
  replay of the 2026-12-14 fresh masked 3+3 (captured before the precondition
  existed) through the new report measures **registration PASS** (0/15 pairs
  over the threshold, worst median **0.0299 px**) and keeps the published
  **masked FAIL** at **35.53 dB**, so that corpus is not a camera artifact. A
  constructed manifest that uses the real `matrix-attr-nrc-cpp` capture is
  refused: **5/15 pairs**, **7.78–7.95 px** median, verdict `inconclusive`
  (exit 3). A post-change in-world capture is still required for provenance.
* The masked gate exists because the cloud/foliage deltas are real and open.
  Its pass is a regression bound on the kept region, not a parity certification.
  Closing the masked gap needs the cloud coverage-fidelity and cutout-leaf
  lighting work (analysis §8 causes 1–2), not a threshold change.
* The six 2026-12-14 launches cannot be replayed through
  `capture --no-launch` (different jar content ids per launch; section 5.5), so
  the in-world verdict must come from a fresh one-deploy session.
* The capture command wraps `bench.ps1`; it does not change the harness. Every
  row's `radiance` is still the last in-process sample — the three-capture mean
  is the workaround until the harness records per-sample radiance (M6).
* The HDR10 output state comes from the renderer's own `[dx12-hdr] surface
  created` diag line. If a future build stops emitting it, the state check will
  go `inconclusive` (or `--allow-unknown-state` is required); that is deliberate.
