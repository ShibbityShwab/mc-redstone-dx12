# NRC path-trace bridge tuning (F-013-A, 2026-12-20)

Status: **code-diagnosed and source-contract tested; not runtime-verified** (this change was made
without launching, deploying to, or GPU-testing the live client). The bridge stays **opt-in**
behind `DX12_NRC_PATH_BRIDGE=1`; default-off must be decided from an in-world A/B, not from this
document.

## Symptom

With `DX12_NRC_PATH_BRIDGE=1`, max quality, `rt_nrc=1`: severe smearing and ghost-like block
artifacts on geometry. Worst at `nrc_res_div=1`, `gain=100`; still visible at `res_div=2`,
`gain=25`. `rt_nrc=0` is clean, and hybrid (non-path) NRC is unaffected. Wave 1 therefore
defaulted the bridge OFF.

## Root-cause hypothesis (from code reading)

The bridge's *units* are consistent enough — the path tracer's `OutIndirectDiffuse` is
throughput-weighted outgoing radiance `albedo_P * L(P1)`, the same quantity the hybrid target
`TraceTargetRadiance` produces, and `NRC_PATH_ADD_PS` adds it in linear light after
`pow(display, gamma)`. The defects are statistical and geometrical:

1. **Deterministic regression on a single stochastic sample.** The old target was
   `PathIndirect.Load(px, py)` — one path-traced sample (cosine-sampled continuation, first-bounce
   lobe classification, firefly clamp 64) — at the cell-centre pixel. The network can only learn
   the conditional mean over recent frames, so `(prediction - sample)` is dominated by the
   negative of the per-pixel Monte-Carlo noise. Stage D2 added exactly that difference back into
   the image, i.e. re-injected noise with the sign flipped and at grid resolution.
2. **Unmasked / mislabelled training samples.** `SampleFromGrid` reconstructs the surface from
   the raster depth buffer, while the target came from the path tracer's primary ray. On
   silhouettes, block creases and sky boundaries the two can disagree, and the centre pixel can
   be sky while the cell is surface (or the target can be the neighbouring face). Those records
   train the cache on wrong labels; the blocky quantization makes the error visible as blocks.
3. **No outlier control.** Per-tap clamp was `max_radiance = 10` against a path-tracer firefly
   clamp of 64; a single hot tap (low-probability sky/sun path) dominated the label.
4. **Unbounded amplification.** `delta = (pred - path) * gain * mask * ramp`, with user `gain`
   used as-is (25..100 in the failing runs) and a bound of `path * 0.75 + 0.02` *per frame*. A
   prediction error was multiplied 25–100× and then added to the preview. `gain` is an artistic
   knob for the hybrid in-place GI term, not a confidence multiplier for an error correction.
5. **Ramp opened far too early.** 16 training frames (~0.27 s at 60 fps) brought the correction
   to 1.0. After the mode-change reset, that is well before the network has settled on the new
   path-traced target distribution. There was no measured-confidence gate.
6. **One-sided composite.** `NRC_PATH_ADD_PS` computes
   `outLin = baseLin + max(gi.rgb, 0.0) * saturate(gi.a)`, so the negative half of the intended
   signed correction is discarded: an unbiased error becomes pure brightening. This file is
   owned by another agent; see "Required follow-up" below.

## Fixes in this change

### `renderer/crates/shaders/hlsl/nrc_gi.hlsl`

* New per-cell target buffer `GridTarget : register(u16)` — `rgb` = filtered path signal,
  `w` = validity. Filled once per cell by `NrcEmitGrid` through `PathBridgeCellTarget`.
* Target is the mean of `PathIndirect` over a small window centred on the cell centre
  (`3x3` at `res_div <= 2`, `5x5` above), not one pixel. This matches the network input's
  per-cell footprint and cuts label variance.
* Cell rejection: any window tap that is sky, leaves the cell-centre surface plane (one-sided
  plane-distance test with `gi_mask_depth`) or is non-finite drops the cell for training,
  hold-out *and* the correction. Each tap is clamped to `min(max_radiance, 8.0)`; a single tap
  brighter than `4x` the mean of the others `+ 1.0` (luma) drops the cell as a firefly.
* `NrcTraceSamples` reads `GridTarget[g]` instead of loading `PathIndirect` at the centre pixel;
  an invalid cell is dropped before the training/hold-out atomic (no hole, no mislabel).
* `NrcGiModulate` bridge branch (`Misc5.w > 0.5`, debug view 0):
  * target is the bilaterally weighted mean of `GridTarget` over the same 4 cells as `predM`
    (invalid cells drop out of both), so the correction is `predM - tgtM` between like quantities
    and carries no per-pixel MC noise;
  * agreement gate `agree = saturate(1 - |pred - tgt| / (tgt + 0.05))^2`: an untrained or
    diverging cache (`pred` far from `tgt`) contributes ~0; the gate alone bounds the relative
    correction to ~15%;
  * bridge gain is capped at `clamp(gain, 0, 1)`, so `gain=25/100` can no longer amplify it;
  * ramp is `saturate(Misc5.z)` (host gate, see below);
  * hard bound `min(tgt * 0.08 + 0.002, 0.05)` linear radiance, independent of gain; NaN/Inf
    guard; writes `GiTex = float4(delta, 1.0)`;
  * `delta` is **signed**. The shader does not clamp it to positive.

### `renderer/crates/ffx/src/radiance_cache.rs`

* `NRC_UAV_COUNT` 16 → 17 (`u16` = `GridTarget`; descriptor table 21 slots), new
  `grid_target` working buffer (`grid_count * 16` B) included in creation, state,
  `working_resources` (now 10) and the descriptor write (heap slot 20).
* `PATH_BRIDGE_WARMUP_TRAIN` 16 → 240 (~4 s at 60 fps, assumes `train_every=1`); ramp is a
  smoothstep rather than linear.
* `path_bridge_confidence(diag)`: from the last completed readback,
  `(rel_drift_heldout / rel_l1_heldout)^2` clamped to 0..1 — the fraction of hold-out error
  that is explained by the target's own frame-to-frame Monte-Carlo noise. It is 0 without a
  valid readback / hold-out / drift pairs or on non-finite values. Passed to the shader as
  `Misc5.z = path_bridge_ramp(train_steps) * confidence`.
  Hybrid NRC never reads these fields.
* Tests: ramp shape/monotonicity and that 16 frames no longer opens the correction;
  confidence maths (noise floor, 2x/10x error, degenerate inputs); a source contract pinning
  every shader mechanism above and the absence of the old centre-pixel target /
  `pathId * 0.75` bound / positive pre-clamp; descriptor layout count.

### `renderer/crates/shaders/tests/catalog.rs` (NRC pin only)

* `SOURCE_SHA` → `8ce9e7ef0ffbb2d28235b4fb973cb73622429ac81a640d4ef1372e1b4348d35e`
  (was `9999385f…`); pinned line count 1351 → 1494; stale-header delta pin 70 → 213 (the
  oracle branch only runs with a frozen tag checkout, which is absent here).
* Artifact-size guard: `NrcEmitGrid` baseline 9852 → 12116 B and `NrcGiModulate`
  13212 → 15672 B (measured with the current DXC), because the authored kernels now exceed the
  frozen oracle's ±10 % band. The ±10 % guard stays active for all seven entries; the other
  five are unchanged.

### `renderer/crates/native/src/state.rs`

No change. The wave-1 hand-off is taken by the next `dx12NrcFrame` and cleared by any new
path-trace dispatch. A hybrid NRC frame immediately after a path frame (no intervening path
dispatch) could in principle consume the previous path source for one frame, but that frame is
also a bridge-mode change, which forces a cache reset and `train_steps = 0` → the host gate
`Misc5.z` is 0, so the correction is off while the cache is reset. Not a source of the smearing.

## Required follow-up outside this write scope

`Dx12RtShadowDriver.NRC_PATH_ADD_PS` currently does
`outLin = baseLin + max(gi.rgb, 0.0) * saturate(gi.a)`. It must add the **signed** correction
(`outLin = baseLin + gi.rgb * saturate(gi.a)`) for the bridge to remove an over-prediction as
well as add an under-prediction. Until that lands, only the positive half shows: no darkening
is possible, and a residual one-sided lift of at most the 8 % / 0.05 linear bound remains.

## Recommendation (superseded by the clean second A/B below)

**Initially kept the bridge env opt-in** (`DX12_NRC_PATH_BRIDGE=1`). The fix was conservative by
construction (target filtering, label rejection, agreement gate, gain cap, long warmup,
measured confidence, hard bound, signed correction), but none of the visual claims above have
been measured in-world. Default-on needs an A/B at max quality (res_div 1 and 2, gain 1 / 25 /
100) showing: no blocks/ghosting, no brightness lift with NRC on vs off, and the logged
`rel_l1_heldout` approaching the `rel_drift_heldout` noise floor.

## What would settle it

1. Rebuild + deploy with `DX12_NRC_PATH_BRIDGE=1`; compare `rt_nrc=1` vs `rt_nrc=0` preview at
   `nrc_res_div=1,2`, `gain=1,25,100` in the max-quality profile.
2. Read `[dx12-nrc-gi]` diagnostics: `rel_l1_heldout` vs `rel_drift_heldout` (confidence) and
   `mean_target_heldout` (target magnitude) after 240+ training frames; verify the correction
   only becomes non-zero after warmup and when error ≈ noise floor.
3. Confirm the signed-add driver fix landed; if not, expect a small positive-only lift.

## Residual risk

* Target filtering assumes the window is a single planar surface; cells near any edge are
  dropped, so training/hold-out cover interior surfaces only. That is intended but means the
  confidence statistic is measured on the easiest cells.
* Averaging taps shrinks the target toward the local mean; the network learns that blurred
  target, which is exactly what the correction compares against, so the correction is
  low-frequency by construction and cannot restore per-pixel detail — it is an error correction,
  not a denoiser.
* Predicted radiance is in linear path units while the composite decodes a tone-mapped preview
  with `pow(display, gamma)`; to the extent the preview is tone-mapped, the correction is
  approximate. The hard bound limits the exposure.
* Confidence is zero for one frame at each hold-out epoch boundary (`n_drift == 0` on the first
  frame of a new epoch), so the gate flickers to zero briefly every `holdout_epoch` frames.
* No runtime evidence yet — all tests are CPU/source contracts; HLSL compilation is covered by
  `cargo test -p redstone-shaders --offline` on this machine.

## First in-world A/B (2026-12-20, after this tuning)

Lead ran `DX12_NRC_PATH_BRIDGE=1` on the max-quality build with a **420-frame warmup** scenario
(`bench/scenarios/max-quality-nrc-bridge-420.json`, tag `fleet-nrc-bridge-420`), DLL `5d5426…`,
`nrc_res_div=1, nrc_gain=100`, signed-add driver fix in place. The bridge ran every frame
(`pathTrace=909/913, nrcPath=909/909`, 42.5 rendered fps) and the 420-frame warmup allowed the
240-training-frame ramp/confidence gate to open. **The capture still shows blocky ghost/smear
patches on the stone wall** (`bench/matrix-fleet-nrc-bridge-420-path-trace-nrc-bridge-420.png`)
compared with the clean `rt_nrc=0` control. The conservative bound reduced the brightness lift
but did not eliminate structured prediction error on this scene.

Conclusion: the bridge stays **off by default** (`DX12_NRC_PATH_BRIDGE=1` opt-in only); the default
path trace logs `rt_nrc effective=off on path-traced frames: experimental NRC bridge disabled by
default`. Next investigation should focus on path-space normalization of the training target and
prediction / blending in the path preview's display-referred composite (rather than tightening
bounds further, which only hides the contribution). Hybrid NRC remains active and unchanged.

## Second investigation and clean A/B — bridge now default ON

`nrc-normalize` found two concrete defects behind that smear:

1. **Training schedule never covered the grid.** `NrcTraceSamples` selected cells with
   `((frame*T)+k*stride) % total`, `stride=total/T`. At 2560×1440, T=2048, total=3,686,400,
   stride=1800 → every reachable index was divisible by 8; **7 of every 8 columns were never
   trained**. At `res_div=2` only even indices were reachable. The network extrapolated over
   periodic untrained sets, producing fixed blocky prediction patterns that no warm-up could fix.
   Fix (bridge mode only; hybrid keeps the frozen schedule): choose an odd stride coprime to both
   `total` and `T`, making `(frame*T+k*s) mod total` a bijection over `[0,total/T)×[0,T)`.
   At 2560×1440 res_div=1: s=1801, full coverage every 1800 frames; res_div=2: s=451, 450 frames;
   res_div=4: contiguous blocks, 113 frames.
2. **Radiance-units correction added to tonemapped display-linear colour.** After R-002 the preview
   does not add indirect radiance directly to display linear; `NRC_PATH_ADD_PS` was adding a
   radiance-unit delta to `pow(preview, gamma)`, so the old 0.05 "bound" was not a visible bound.
   Fix: dimensionless relative error `relErr=(pred−tgt)/(tgt+0.05)`, agreement `(1−|relErr|)²`,
   signed correction `displayLin · clamp(0.5·relErr, ±0.04) · agree · gain · mask · ramp`
   (at most 4% of local display-linear value, zero on black/untrained/divergent cells). Ramp now
   follows actual training coverage (`train_steps*T/grid_count`, 240-frame floor), not wall-clock
   warm-up. `Misc5.z` carries ramp×confidence; `GridTarget` filtering/validity retained.

Lead ran the clean A/Bs in-world on DLL `bbfafd7f0c89f2b5` (also containing P-020d cutout/atlas):

| Run | Grid | Warmup | Ramp at capture | Result |
|---|---|---|---|---|
| `fleet-nrc-normalized` (`max-quality-nrc-bridge-420`, env opt-in) | res_div=1 | 420 frames | 0.138 | `nrcPath` all frames, capture clean, mean 0.3668 |
| `fleet-nrc-div2` (`max-quality-nrc-bridge-div2`, env opt-in) | res_div=2 | 420 frames | ~0.987 (near full) | `nrcPath` all frames, **capture clean at near-full ramp**, 39.3 fps, mean 0.3666 vs cutout baseline 0.3669 |
| `fleet-nrc-div1-full2` (`max-quality-nrc-bridge-div1-full`, env opt-in) | res_div=1 | 1900 frames | 1.0 (full 1800-frame coverage) | `nrcPath` all frames, **capture clean at full ramp**, 34.9 fps, mean 0.3665 |
| `fleet-nrc-default-on` (no env, **bridge default**) | res_div=1 | 120 frames | 0.03 early ramp | `NRC path-trace bridge active`, `nrcPath=646/646`, 36.3 fps, clean capture mean 0.3673, masks raw .9570/resolved .9490 |

The normalized bridge is therefore **default ON** as of this revision: `NRC_PATH_BRIDGE` in
`Dx12RtShadowDriver` is true unless `DX12_NRC_PATH_BRIDGE=0/false/off/no` is set. Tooltips in
English and Chinese now describe active NRC in both hybrid and path-traced modes and the opt-out.
Hybrid NRC is unchanged. Residual limits: NRC input features still use raster depth-derived
normals/constant albedo & roughness, not path-primary attributes; `displayLin` uses the raster
scene copy as scale proxy; cost on max-quality res_div1 is roughly 42.4 → 36.3 rendered fps in
single runs (~14%, run-to-run noise included); a longer motion/visual session is still useful.

## Second investigation (2026-12-20, later): why the error stayed structured

Status: **code-diagnosed, source-contract tested; still not runtime-verified** (no client launch,
deploy or GPU test was performed for this change). The bridge remains **opt-in** behind
`DX12_NRC_PATH_BRIDGE=1`; default path trace and hybrid NRC are unchanged.

Two independent defects explain why the 420-frame A/B at `nrc_res_div=1, gain=100` still showed
blocky ghost/smear patches on the stone wall even after the target filter, agreement gate and hard
bound. Both are properties of the bridge code, not of the network or the provider.

### Defect 1 — the training-sample spatial mapping never supervised most cells

`NrcTraceSamples` fills the training batch of `T = train_samples` cells per training frame as

```
train_base = (frame * T) % total            (host, radiance_cache.rs)
g          = (train_base + k * step) % total,  k = 0..T-1, step = max(total / T, 1)
```

At 2560x1440, `res_div=1`: `total = 3,686,400`, `T = 2048`, `step = 1800`,
`train_base = 2048*frame mod 3,686,400`. Every term of `g = train_base + 1800*k` is divisible by 8
(`2048`, `1800` and `total` all are), so **every cell ever trained satisfies `g % 8 == 0`** — the
grid is 2560 columns wide and divisible by 8, so that is *every eighth column*. In a 420-frame run
only `420 * 2048 = 860,160` training draws happened and the reachable set is bounded by
`225 residue classes x 2048 cells = 460,800 cells` = **12.5 % of the grid**; the other 7 of 8
columns were never supervised in any frame. At `res_div=2` (`total = 921,600`, `step = 450`) only
the even-indexed cells are reachable — 50 % of the grid. At `res_div=4` (`step = 112`) every
reachable index is divisible by 16 — at most 6.25 %.

The network therefore extrapolated over whole periodic sets of cells; its prediction error was a
fixed spatial pattern at grid-cell scale, which is exactly what a bilaterally upsampled,
full-resolution correction turns into blocky/smear patches. A longer warm-up could never fix
this — the missing cells are unreachable forever.

**Fix (in `nrc_gi.hlsl`, bridge mode only):** `NrcTrainingStride(total, T)`.

* If `T` divides `total` (the normal case: `T=2048` is a power of two and `res_div` 1/2 grids have
  at least `2^11` cells): pick an odd stride `s >= total/T` that is coprime to **both** `total`
  and `T`. Then `(f, k) -> (f*T + k*s) mod total` is a bijection on
  `[0, total/T) x [0, T)` (reduce mod `T` to get `k = k'`; then `(f-f')*T = 0 mod total` gives
  `f = f'`), so the first `total/T` training frames train **every cell exactly once**, while the
  large odd stride keeps each frame's samples spread over the whole image.
  At 2560x1440: `res_div=1` uses `s=1801` and tiles the grid in 1800 frames; `res_div=2` uses
  `s=451` and tiles it in 450 frames.
* If `T` does not divide `total`: stride 1. Frame `f` then trains the contiguous block
  `[f*T, (f+1)*T) mod total`; consecutive frames are adjacent, so `ceil(total/T)` frames cover
  the whole grid (2560x1440 `res_div=4`: 113 frames).
* Hybrid NRC keeps the frozen `total/T` stride (the new stride is selected only when `Misc5.w > 0.5`),
  so its learned function is not perturbed by this bridge work.

**Ramp now follows coverage, not wall-clock frames.** `path_bridge_ramp(train_steps, grid_count,
train_samples)` is `smoothstep(saturate(train_steps * train_samples / grid_count))` with a
240-training-frame floor (`PATH_BRIDGE_WARMUP_TRAIN`). At 2560x1440, `res_div=1`, `T=2048` the ramp
is fully open only after 1800 training frames (~43 s at 42 fps). The failing A/B stopped at 420
frames: coverage was 23.3 %, so the ramp is 0.138 — even at full confidence the correction is a
fraction of its 4 % bound. `res_div=2` reaches full coverage at 450 frames (420 frames = 0.987).
Together with the stride fix, coverage at 420 frames is *uniform* (no column pattern), not 12.5 %
in fixed columns.

### Defect 2 — the correction added path-radiance units to a tonemapped display value

The path indirect signal (and therefore `pred` and `tgt`) lives in **albedo-free indirect
radiance** units — the R-002 contract removed the first-bounce albedo from `OutIndirectDiffuse`, and
NRC's `TraceTargetRadiance` is the same cosine-weighted albedo-free incoming radiance. So `pred`
and `tgt` are like quantities and `pred - tgt` is a valid radiance residual. The error was one
layer later:

* The path preview (`Dx12PathTracePass.COMPOSITE_PS`) never adds indirect radiance to the image.
  It computes `diffuse = (dd + id) * diffuseAlbedo`, drives
  `diffuseGain = clamp(0.66 + 0.95 * diffuseLum, 0.78, 1.55)` and a 30 % colour tint on the raster
  carrier, then an ACES fit and an sRGB encode.
* `NRC_PATH_ADD_PS` decodes that **already tonemapped display value** with
  `pow(scene, gamma)` and adds `gi.rgb` to it.
* The old bridge wrote `(pred - tgt) * agree * gain * mask * ramp` unchanged into `gi.rgb`. A
  0.05 radiance residual added to a 0.3 display-linear value is a ~17 % display change, with no
  relation to how much indirect light the preview actually shows; a 0.3 residual can double it.
  The bound `min(tgt*0.08 + 0.002, 0.05)` therefore did not bound the visible effect at all.

This also explains why tightening bounds only hid the contribution: any structured error left in
`pred - tgt` was multiplied by a display gain of order 10–30x relative to the path preview's
actual indirect response.

**Fix (in `NrcGiModulate`'s bridge branch): normalise to a relative, display-linear correction.**

```
relErr     = (pred - tgt) / (tgt + 0.05)             dimensionless residual
agree      = saturate(1 - |relErr|)^2                -> 0 for an untrained/divergent cell
displayLin = pow(SceneColor, gamma)                  decoded raster scene = local display scale
delta      = displayLin * clamp(0.5 * relErr, -0.04, +0.04) * agree * clamp(gain,0,1) * mask * ramp
```

`SceneColor` in NRC is the raster (pre-path-trace) scene copy, which is display-encoded RGBA8; its
decode is the only per-pixel linear-light scale available to this shader and is the same unit the
driver adds to (`baseLin = pow(preview, gamma)`). `delta` is therefore a **relative modulation of
the pixel's own display-linear luminance**: zero on black, colour-proportional, at most 4 % of
the local value (<= 0.04 absolute because the decode is <= 1). `relErr * agree^2` peaks at
`|relErr| = 1/3`; an untrained cell with `pred ~ 0` has `|relErr| ~ 1` and contributes ~0, a
diverging cell contributes 0. The existing per-cell target filtering, bilateral mask, gain cap,
coverage x confidence ramp and signed add (Java `baseLin + gi.rgb * saturate(gi.a)`) are kept.

`PATH_BRIDGE_REL_EPS = 0.05`, `PATH_BRIDGE_RESPONSE = 0.5`, `PATH_BRIDGE_MAX_REL = 0.04` are
named constants next to `PATH_BRIDGE_TAP_CLAMP`.

### What was not changed (and why)

* `renderer/crates/native/src/state.rs`: no change. The hand-off (path indirect texture resolved
  after RR writeback, consumed once by the next `dx12NrcFrame`) was correct.
* Target units: the path signal is albedo-free since R-002 and NRC's prediction is albedo-free
  reflected radiance, so no `1/albedo` rescale is appropriate; multiplying by the constant
  `Misc0.y` would reintroduce the material mismatch. The first note's remark that the target is
  "throughput-weighted outgoing radiance `albedo_P * L(P1)`" is stale after R-002.
* NRC input features (`SampleFromGrid` uses the raster depth-derived normal and the constant
  `Misc0.y` albedo / `Misc0.x` roughness, not the path primary's typed-hit attributes). This is
  still a feature mismatch on materials/silhouettes and a residual risk, but it does not explain
  the column-periodic error (defect 1) and is not something a correction normalisation can fix;
  it needs a separate feature hand-off.
* Hybrid NRC route (targets, stride, Stage-D2 in-place blend) is untouched.

### Pins updated

`renderer/crates/shaders/tests/catalog.rs` (NRC pin only):

* `SOURCE_SHA` = `f4279a255ee26253bba0b5f2e91166bfb54c819985ef5e681e58c011b7899595`
  (was `8ce9e7ef…`); pinned line count 1494 -> 1588; stale-header delta 213 -> 307.
* Artifact sizes measured with the current DXC: `NrcEmitGrid` 12116 B (unchanged),
  `NrcTraceSamples` 13356 -> 14460 B, `NrcGiModulate` 15672 -> 15668 B; the other four unchanged.
  The ±10 % guard stays active for all seven entries.

### Unit tests added (`redstone-ffx`, radiance_cache::tests)

* `the_old_path_bridge_training_stride_left_most_cells_untrained`: reproduces the old schedule
  exactly — 460,800 / 3,686,400 cells at `res_div=1` and 460,800 / 921,600 at `res_div=2`,
  `gcd(1800, 2048) = 8`.
* `path_bridge_training_schedule_covers_every_cell`: pure-Rust mirror of `NrcTrainingStride`
  simulates `g = (frame*T + k*stride) % total` for 2560x1440 (res_div 1/2/4), 1920x1080,
  1280x720 (T=512) and 3840x2160 (T=4096); asserts an odd, coprime stride and **100 % coverage**
  within `ceil(total/T)` frames.
* `the_path_bridge_ramp_holds_until_full_training_coverage_then_saturates`: coverage ramp values
  (1800-frame and 450-frame coverage points; 420 frames -> 0.138 at res_div=1, 0.987 at
  res_div=2; monotone; zero at 0; never above 1; tiny-grid floor; zero-sample safety).
* `path_bridge_shader_is_cell_filtered_gated_and_bounded`: source contract now pins
  `NrcGcd`/`NrcTrainingStride`, the bridge-only stride selection, `relErr`, `displayLin`, the
  relative clamp constants, and asserts the old radiance-domain delta, the old `tgt*0.08` bound
  and the old `total/T` bridge stride are gone.

### Expected in-world A/B behaviour

* At `res_div=1, gain=100`, 420 frames: correction is <= 0.138 x 0.04 = 0.55 % relative even with
  perfect confidence, and agreement scales it down further -> the bridge capture should be
  visually indistinguishable from the `rt_nrc=0` control. If the path preview has any residual
  structured error it is not coming from the correction at this ramp.
* `res_div=2, gain=100`: ramp is ~0.99 at 420 frames (93 % of cells covered) but the agreement
  gate + 4 % relative bound still cap the change; expect at most a subtle softening of indirect
  contrast on cells where the cache agrees with the target, not a brightness lift.
* To see the correction meaningfully, run `res_div=2` for >= 450 training frames and read
  `[dx12-nrc-gi]` diagnostics: `rel_l1_heldout` should fall toward `rel_drift_heldout` as coverage
  completes. Default and `rt_nrc=0` path traces are byte-for-byte the same route as before.

### Residual risk

* Still no in-world evidence. The sampling proof is exact arithmetic; the visual safety of the
  relative correction at full ramp is argued from its 4 % bound and the agreement gate, not
  measured.
* `displayLin` uses the raster scene copy as the display-linear scale, not the actual
  ACES-tonemapped preview pixel; in shadows (where indirect dominates) the raster scene is darker
  than the path preview, so the relative correction is conservative there, and in highlights the
  decoded display is compressed by ACES, so a 4 % display-linear delta is a larger percentage of
  the pre-tonemap scene. The hard 4 % cap is on the display-linear value, which is the quantity
  the driver actually edits.
* The confidence gate still uses a global hold-out statistic, so a well-generalising cache cannot
  rescue a cell whose features (raster-derived normal/albedo) disagree with the path primary; the
  agreement gate is the only per-cell protection. That mismatch needs path hit attributes in the
  NRC input to fix properly (follow-up).
* Training-frame count assumes `train_every=1` (the default); with a larger `train_every` the
  host still advances `train_base` every NRC frame, so the coprime-stride tiling proof only
  applies at `train_every=1`. A UI/exposed `train_every > 1` would need `train_base` to advance
  per training frame instead.

## GPU-cost pass for the bridge (2026-12-20, round-6 timing follow-up)

Status: **source-contract tested and DXC-compiled; not runtime-measured** (no client launch,
deploy or GPU test was part of this pass). The only input were the round-6 timings: at
2560x1440 max quality, `res_div=1`, default-on bridge, `nrc_update` (`record_frame`) cost
**8.824 ms mean / 11.483 p95 / 13.287 max**, 32.2 % of the captured frame mean (27.44 ms).
The bridge corrections, their units, the agreement gate, the stride proof and the training
coverage ramp are **unchanged**; this pass only removes work whose result nothing consumes.

### What was removed and why it is safe

1. **Warp-aggregated inference-slot allocation in `NrcEmitGrid` (steady state, every mode).**
   The old code did `InterlockedAdd(Counters[0], 1u, slot)` once per grid cell — at
   `res_div=1` that is 3,686,400 threads incrementing the *same* address, serialising on one
   cache line and scattering the 44-byte `PredIn[slot]` writes over the whole buffer. Now one
   `InterlockedAdd(Counters[0], waveCount, waveBase)` per wave reserves a contiguous run;
   each emitting lane takes `waveBase + WavePrefixCountBits(emits)`, read from the leader with
   `WaveReadLaneAt`. The counter contract is unchanged: `Counters[0]` is the number of valid
   records and they occupy `[0, Counters[0])`; only the (already non-deterministic) order of
   slots between waves differs, and `GridSlot[g]` records every lane's slot. The same run
   makes the `PredIn` writes contiguous. Out-of-range tail lanes still reach the wave
   intrinsics (early returns happen afterwards), so the counts stay in range.
   All lanes of the dispatch are active until the wave operations finish, so
   `WaveActiveSum`/`WavePrefixCountBits` see the full wave.
2. **No shadow ray per grid cell in bridge view.** `GridVis` (one TLAS `SunVisibility` ray per
   cell, 3.69M at `res_div=1`) is read only by `NrcGiCalib`, debug view 7 and the hybrid
   in-place blend (`albedo = colour / (kAmb + kSun*NdotL*vis)`). The bridge correction is a
   geometry-masked, display-relative residual and reads none of them. `NrcEmitGrid` now
   writes `GridVis[g] = 0` when `Misc5.w > 0.5 && debug_view == 0`; hybrid NRC and every debug
   view keep tracing.
3. **`NrcGiCalib` is not dispatched in bridge view.** The calibration sums produce
   `cal_k_amb`, `cal_k_sun` and the energy `cal_ratio` for the hybrid in-place composite.
   `NrcGiModulate`'s bridge branch never reads them. `record_frame` skips the full-grid
   `NrcGiCalib` dispatch when `bridge && debug_view == 0`. Consequence to know: while the
   bridge runs, the `gi ratio/kAmb/kSun/term/scene` fields of the diagnostic line are stale
   (not wrong for any output); the first hybrid frame after a bridge period runs calibration
   again, and the cache is reset by the mode change anyway. Debug views keep calibration.
4. **`NrcCopyPredictions` is not dispatched in bridge view.** The reduced-res prediction
   texture feeds the hybrid composite only; the path-trace composite (`NRC_PATH_ADD_PS`) reads
   `GiTex` alone. `record_frame` skips the full-grid copy when `bridge && debug_view == 0`;
   the first non-bridge frame copies again before its composite. The counter/metric readback
   uses `PredOut`/slots directly and is unaffected. Debug views keep the copy.
5. **Closed-gate frames filter only the sampled cells (`NrcBridgeDeferredTargets`).** The
   correction gate is `Misc5.z = coverage ramp * measured confidence`. When it is zero, Stage
   D2 writes an exact zero and reads no `GridTarget`; the only target consumers are this
   frame's `H + T` hold-out/training samples. In that state `NrcEmitGrid` now skips
   `PathBridgeCellTarget` for the whole grid, `NrcGiModulate` writes `float4(0,0,0,1)` and
   returns before surface reconstruction, and `NrcTraceSamples` calls the identical
   `PathBridgeCellTarget(g, P, N, ...)` itself for its `<= H + T` cells. Targets, acceptance
   rules, `HeldPrev`/drift values and the training schedule are therefore bit-identical to
   the old path; only the ~3.7M unused cell filters disappear. The gate is open whenever
   ramp and confidence are both positive (including the full-ramp A/Bs), and then the full
   grid is filtered in `NrcEmitGrid` exactly as before. The condition is replicated on the
   host as `bridge_stage_plan(...).emit_full_grid_targets` and pinned by a unit test.
6. **One `SceneColor` load / gamma decode in the bridge composite.** `NrcGiModulate` used to
   compute the hybrid `albedo` (loading and decoding `SceneColor`) and `gi` before the bridge
   branch, then load and decode `SceneColor` a second time for `displayLin`. The bridge
   branch is now evaluated before the hybrid albedo/ratio term, so the bridge path does the
   load and `pow` once and skips the unused hybrid arithmetic. The emitted `delta` formula
   and every constant are unchanged.

### What was deliberately not changed

* **Inference and training are still dispatched every frame**, including while the correction
  gate is closed. The gate is a *correction* gate; training targets, hold-out error and the
  drift probe are what make confidence and coverage grow. Skipping inference/training when
  `Misc5.z == 0` would deadlock the correction at zero forever (confidence stays 0 without
  hold-out predictions) and would break the full-coverage schedule proof. This is the main
  cost that remains: provider inference over the full grid and training over `T=2048`.
* **Bridge targets are still a 3x3 window at `res_div <= 2` (5x5 above) with the plane/sky
  rejection and firefly clamp.** A 4-tap or separable filter would change the target
  distribution (more Monte-Carlo variance and a different rejection footprint), which is a
  visual-correctness change the clean A/Bs would have to re-qualify; not worth it for a
  speculative few tenths of a ms.
* **The training sample count, `train_every`, stride rule and coverage ramp are unchanged.**
  Lowering `T` or cadence changes what the network learns and the frames-to-full-ramp; the
  coprime-stride proof and the 1800/450-frame coverage landmarks stay exact.
* **No new shader entry / dispatch / buffer / descriptor was added**, and `state.rs` needs no
  change: the bridge hand-off (`path_trace_indirect.take()` once per `dx12NrcFrame`) and the
  `Misc5.w/z` gate are already correct.

### Expected effect (not measured — must be confirmed with the round-6 GPU capture)

Steady state at `res_div=1, 2560x1440`, full ramp, bridge default-on:

* warp-aggregated slots: replaces ~3.69M same-address atomics with ~57k (64-lane) or ~115k
  (32-lane) atomics and coalesces `PredIn` writes — expected the largest single saving, on
  the order of **1–3 ms** if the atomic train was the bottleneck, less if RDNA already
  aggregated it in hardware;
* skipped `SunVisibility` rays (3.69M/frame) — plausibly **0.5–2 ms**;
* skipped `NrcGiCalib` + `NrcCopyPredictions` full-grid passes — plausibly **0.2–0.8 ms**
  together;
* single `SceneColor` decode in modulate — tens of microseconds.

Honest range: **roughly 1.5–5 ms of the 8.8 ms `nrc_update`** (maybe 15–50 %), but none of
that is measured here and the lower end is plausible if atomics and shadow rays were already
cheap on this GPU. In warm-up / low-confidence frames (gate closed) the deferred-target path
additionally removes the 9-tap-per-cell path filter for ~99.9 % of cells, which is the
largest relative win exactly where the old bridge spent most of its target work. If the
measured saving is near zero, the dominant 8.8 ms is the provider's inference/training pass
itself and the next step must be a provider-side sample-count/grid study, not more host-side
trimming.

### Visual-correctness risk

* Formula, units, agreement gate, gain cap, ramp/confidence gate, stride schedule and target
  rejection are unchanged. At full ramp the only numerical-order change is the slot order
  inside `PredIn` (provider inference is per-record independent) and the removed
  calibration/visibility/prediction-copy work (none of which the bridge branch reads).
* Closed-gate frames now write `GiTex = (0,0,0,1)` directly. That is exactly what the bridge
  formula produced there (`ramp = 0`), including alpha 1; the composite multiplies the
  correction by `saturate(gi.a)`.
* `GridTarget` is left invalid for non-sampled cells on closed-gate frames. No consumer
  reads it then (modulate early-outs, calibration is skipped, trace filters its own cells);
  on the first open-gate or debug frame the full grid is written again before use.
* Residual risk: the warp-intrinsic path has only been DXC-compiled and source-tested, not
  GPU-run. It keeps `Counters[0]` exact by construction (one atomic adds the wave count;
  each emitting lane has a unique prefix in `[0, waveCount)`), but the round-6 client A/B
  should check `counters == grid + hold-out + training` (canary / `nrcPath` all frames) as
  the first gate. Debug views (`nrc_debug_view != 0`) deliberately keep the old full path.

### Pins updated

`renderer/crates/shaders/tests/catalog.rs` (NRC pins only): `SOURCE_SHA` =
`c9cfa45d5aca3dae9de50b790842c8c9bcf236530a1123dce1aff67378928523`, line count
1588 -> 1669, stale-header delta 307 -> 388. DXC artifact sizes measured on this machine:
`NrcEmitGrid` 12116 -> 12752 B, `NrcTraceSamples` 14460 -> 16572 B, `NrcGiModulate`
15668 -> 15836 B; `NrcClearCounters` 4396, `NrcMetric` 7828, `NrcCopyPredictions` 4932,
`NrcGiCalib` 9292 unchanged. The ±10 % guard stays active for all seven entries.

### Unit tests added (`redstone-ffx`, `radiance_cache::tests`)

* `path_bridge_shader_is_cell_filtered_gated_and_bounded` gained source pins for the
  warp-aggregated allocation, the `bridgeView` visibility skip, the deferred-target helper
  and sampled-cell fallback, and the closed-gate `NrcGiModulate` early-out.
* `bridge_stage_plan_skips_only_hybrid_work_in_live_bridge_mode` covers: hybrid keeps all
  stages and the full target grid; bridge at debug view 0 with gate 0 / NaN skips
  calibration, prediction copy and the full-grid target filter; an open gate restores the
  full-grid target filter (still no calibration/copy); every debug view keeps all stages.

The frame evidence line now appends, in bridge mode only,
`bridgeGate=<ramp*confidence> targets=<full-grid|sampled-only> calib=<0|1> predCopy=<0|1>`
so the client log shows which plan ran (e.g. warm-up frames report `sampled-only`,
full-ramp frames `full-grid` with `calib=0 predCopy=0`).

## Confidence audit after the optimized-shader full-coverage run (2026-12-20, round 8)

Lead ran the full-coverage scenario (`max-quality-nrc-bridge-div1-full`, 1900-frame warmup,
`-GpuTiming`, DLL `9dad4fb4c08ceceb`, default bridge on, res_div=1, gain=100). The capture was
visually clean and pass costs improved (`nrc_update` 7.382 ms mean, p95 7.453; path_trace 10.626;
frame mean 26.247 ms; 37.1 fps; zero drops/anomalies). **However the new `bridgeGate` evidence
field (Misc5.z = coverage ramp × confidence) stayed tiny: max 0.0079 at frame 1740 and
0.0000–0.0004 around frames 2280–2460** (several NRC resets occurred as the scene settled).
Held-out relative error was ~0.25–0.69 while held-out drift noise was ~0.26–0.33, so
`confidence = (noise/error)^2` is ≈0.008 or lower, not 1. With the 4% relative bound the actual
display correction is therefore at most ~0.03% — visually invisible. `nrcPath` all frames proves
the bridge trains/infers/composites mechanically, but the clean picture is explained by the
confidence gate suppressing the correction, not by a strong validated GI correction.

Consequences: keep the bridge default-on (safe, trains every frame), but treat prior "full-ramp
clean" claims as ramp-only: the correction was effectively near zero at those gates too. Raising
confidence or relaxing the gate is NOT the next step on its own — held-out error genuinely exceeds
drift noise, so meaningful correction needs better NRC input/target agreement (path-primary
normals/hit guides, albedo-free target alignment, spatial target filtering) before the gate can
open. This long run also showed row `maskRaw=0.0000 / maskResolved absent` while the captured PNG
was visually clean; mask telemetry on long FG/timing runs is suspect and should not be the sole
quality gate there.

## Path-primary guide inputs for the bridge (2026-12-21, round 9 / F-013-A)

Status: **source-contract tested and DXC-compiled; not runtime-verified** (no client launch,
deploy or GPU test was part of this pass). The bridge remains default-on; the *change* is that
bridge-mode NRC inputs now use the path tracer's own primary-hit attributes instead of raster
depth-derived normals plus the constant `Misc0.y`/`Misc0.x` material. Hybrid NRC is
bit-for-bit on the old input path.

### What was added

* **`rt_path_trace.hlsl` — two new full-resolution guide outputs per path-trace dispatch:**
  * `u4 OutGuideNormal` (RGBA16F): `rgb` = path-primary shading normal (unit, facing the camera
    ray, after the LabPBR `_n` perturbation, for proxies the flat face normal), `a` = 1 for a
    covered primary hit, 0 for primary sky.
  * `u5 OutGuideAlbedo` (RGBA16F): `rgb` = primary linear diffuse albedo (for a water/glass/ice
    entry the diffuse-side `1-F` interface reflectance), `a` = primary roughness (resolved
    LabPBR/atlas material for opaque/proxy hits, the optical-class roughness for a dielectric
    entry).
  * The primary values are captured **before** the continuation loop can overwrite
    `N`/`albedo`/`roughness`; every exit (sky, water/glass/ice, opaque/proxy) writes both
    guides. The four RR signal outputs and the packed first-bounce alpha guide are unchanged
    (the guide pair is a separate output, never read by RR); the RR albedo-free contract is
    untouched.
* **`rtpso.rs` / `path_trace.rs` — persistent guide textures owned by `PathTracePipeline`:**
  * Two `RGBA16F` textures with `TEXTURE_BINDING | UAV`, allocated lazily by
    `ensure_path_guides(device, width, height)` on the first dispatch of a size and recreated
    only when the render size changes (`PathGuideTextureAction::{Reuse,Create}` is a pure,
    unit-tested decision). Both new textures are created before either old one is replaced, so
    a failed creation keeps the previous pair. No device wait is added: the three descriptor
    ring sets each re-bind the current pair (`u4`/`u5`) on their next dispatch, and an
    in-flight command list holds its own resource reference to the texture it was recorded
    with.
  * Path-trace descriptor layout: 14 SRVs (`t0..t13`) + 6 UAVs (`u0..u3` signals, `u4`/`u5`
    guides) = **20 descriptors per set**, `PATH_TRACE_UAV_COUNT = 6`. The guide UAVs are
    transitioned UAV before `DispatchRays` and back to `SHADER_RESOURCE` after it, like the
    four signals.
* **`radiance_cache.rs` — bridge bindings and validation:**
  * `NRC_SRV_COUNT` 4 → **6** (`t4 PathGuideNormal`, `t5 PathGuideAlbedo`), `NRC_UAV_COUNT`
    stays 17, descriptor count **23**; all UAV heap-slot writes moved from 4..20 to 6..22 and
    the UAV table now starts at `NRC_SRV_COUNT = 6`. Guide SRVs are written as RGBA16F for a
    bridge frame and as dummy scene-colour SRVs on hybrid frames (never read then).
  * New `NrcFrameInputs::path_guides: Option<NrcPathGuides>`; a bridge frame
    (`path_indirect = Some`) without a matching pair is rejected with a typed error, so path
    targets can never train against raster-only inputs. Guide format/size are validated like
    `path_indirect`.
  * The bridge evidence line now appends `guides=path-primary` (hybrid keeps no bridge note).
* **`state.rs` — hand-off without a new JNI export:** the path-trace pipeline is already in the
  same `Session`; when the `path_trace_indirect` hand-off is present, `nrc_frame` takes the
  pipeline's guide pair, checks it matches the current `width x height`, and passes
  `NrcPathGuides { normal, albedo }` with `path_indirect`. If the pair is missing or the wrong
  size, the frame logs `path-trace bridge skipped: path-primary guide textures unavailable`
  and falls back to the unchanged hybrid NRC route (no path target is passed).
* **`nrc_gi.hlsl` — input selection:**
  * `GridCellPixel(g, maxRenderPx)` factors out the cell-centre pixel shared by
    `SampleFromGrid` and the new `LoadPathGuide`.
  * `LoadPathGuide` loads `PathGuideNormal`/`PathGuideAlbedo` at that pixel and is **NaN-safe**:
    it accepts only `alpha >= 0.5`, a non-degenerate normal (`len2 > 1e-8`) and
    non-negative finite albedo/alpha; otherwise it returns false.
  * `MakeRecord(g, P, N, V)` starts from the frozen hybrid inputs (raster-derived normal,
    constant `Misc0.y` albedo / `Misc0.x` roughness). **Only when `Misc5.w > 0.5`** (bridge) and
    the guide is valid does it replace `N`, `albedo` and `roughness` with the path-primary
    values. Hybrid frames (`Misc5.w <= 0.5`) never read `t4`/`t5` and take exactly the old
    code path. Both producers — `NrcEmitGrid` inference records and `NrcTraceSamples`
    training/hold-out records — call `MakeRecord(g, P, N, V)`, so inputs and targets now refer
    to the same primary hit.

### Expected confidence effect (not yet measured)

The correction gate is `Misc5.z = coverage ramp × (rel_drift_heldout / rel_l1_heldout)^2`. The
round-8 run measured held-out relative error 0.25–0.69 against a drift noise floor of
0.26–0.33, i.e. confidence ≈ 0.008. The input/target mismatch fixed here — raster depth
normals + constant grey albedo/roughness as the network input versus path-primary shading
normals + sampled LabPBR/atlas albedo/roughness as the target — is a plausible large share of
that error on normal-mapped blocks, textured faces, coloured materials and silhouettes. If
held-out error falls toward the drift floor the squared ratio rises toward 1 and the existing
4 % relative bound becomes reachable; if error stays well above the drift floor the gate
still suppresses the correction (the change is safe either way). **No confidence number is
predicted or claimed** — this must be read from `[dx12-nrc-gi]` diagnostics
(`rel_l1_heldout`, `rel_drift_heldout`, `bridgeGate`, and the new `guides=path-primary`
field) after a full-coverage warm-up at `res_div=1`.

Expected diagnostics after rebuild/deploy: one
`[rt-path-trace] NRC path-primary guide textures ready: WxH RGBA16F ...` line on the first
dispatch, `[dx12-nrc-gi] live pipeline ready: rootSig=CBV(b0)/SRV(t0..t5)/UAV(u0..u16)
slots=23`, and per-frame bridge lines ending `guides=path-primary`. A hybrid frame has no
bridge fields at all.

### Pins, tests and what was run (CPU only)

* `renderer/crates/shaders/tests/catalog.rs` (NRC pins only): `SOURCE_SHA` =
  `87f9ec0cc0fbbefd83df8583dea158352d7de630b352e30c1c8c5acc42fa8988`, pinned line count
  1669 → 1726, stale-header delta 388 → 445. DXC artifact sizes re-measured on this DXC:
  `NrcEmitGrid` 12752 → 13500 B, `NrcTraceSamples` 16572 → 17368 B (both now load the guides
  and pass the cell index); `NrcGiModulate` stays 15836 B, the other four are unchanged. The
  ±10 % guard stays active for all seven entries.
* `redstone-ffx` (`radiance_cache::tests`): descriptor-count pin updated to 6 SRVs / 17 UAVs /
  23 slots and guide slots 4/5; new `path_bridge_inputs_use_path_primary_guides_with_raster_fallback`
  pins the guide declarations, NaN-safe validity test, `MakeRecord` bridge guard + constant
  hybrid defaults, both call sites, the absence of the old 3-argument call, the host guide
  SRV writes and the missing-guide rejection; new
  `native_handoff_pairs_path_guides_with_the_path_indirect_signal` pins the `state.rs`
  hand-off pairing and size check.
* `redstone-rt` (`rtpso::tests`, `path_trace::tests`): `PATH_TRACE_UAV_COUNT = 6`,
  `PATH_TRACE_DESCRIPTORS = 20`, guide UAV registers 4/5 and root-table count updated;
  `path_guide_textures_are_reused_only_at_the_same_render_size` covers reuse and resize
  recreation; `path_primary_guide_outputs_are_pinned` pins every shader guide write (sky zero,
  opaque capture-before-continuation, dielectric branch, end-of-raygen write), the unchanged
  four RR output writes, and the dispatch's ensure/descriptor/transition tokens.
* `redstone-rt` GPU probe `path_trace_gpu.rs`: compile-checked (`--no-run`) and updated to
  pass `&mut pipeline`; the main probe now reads the two guide textures back and asserts
  covered pixels have guide alpha ≥ 0.5 with a unit finite normal and in-range albedo /
  roughness, sky pixels are the exact zero sentinel, and guide-covered/sky counts equal the
  signal-covered/sky counts. Not executed here (GPU lease required; the live client was not
  touched).
* Commands run (from `renderer/`, `TEMP/TMP = target/tmp-test`): `cargo fmt --all`;
  `cargo test -p redstone-rt --lib --offline`; `cargo test -p redstone-ffx --lib --offline`;
  `cargo test -p redstone-shaders --offline`; `cargo test -p redstone-rt --test
  path_trace_gpu --no-run --offline`; `cargo check -p redstone-native --offline`. All exit 0.

### Residual risk

* No runtime evidence yet. In particular the guide's normal/albedo/roughness feed a network
  trained in AMD's normalization; a distribution shift can as easily raise held-out error as
  lower it for the first frames. The gate is confidence-driven, so the visible risk is bounded
  to the existing 4 % relative cap; actual confidence must be read in-world.
* Position and view direction in the NRC record are still the raster depth/camera values; only
  normal, albedo and roughness come from the path primary. A path-primary hit and the raster
  depth surface can still disagree at cutout/silhouette pixels (the per-cell `GridTarget`
  window plane/sky rejection is unchanged). Storing path position too would need more guide
  channels.
* Dielectric (water/glass/ice) primaries use the interface normal and
  `(1-F)`/optical-roughness as a diffuse-input analogue, while their indirect signal is zero
  in this slice; that is a documented stand-in, not a material match. A cell whose guide
  marks primary sky keeps the raster-derived fallback inputs if depth says surface (the
  target's own rejection rules still apply).
* The guide textures are rewritten every path-trace dispatch and are not temporally filtered;
  any instability is the single-frame hit attributes. They are shared by the three path-trace
  descriptor ring sets and re-bound per dispatch; a resize relies on command-list resource
  retention and never waits for the device. The GPU probe must be run under the lease with
  `DX12_DEBUG_LAYER=1` to confirm no validation complaints about the resize path.
* Cost: two RGBA16F writes per path-trace pixel plus two loads per emitted/traced NRC cell
  (negligible against the existing path trace and inference/training), and no new pass or
  dispatch. Descriptor tables gained 2 SRVs (NRC) and 2 UAVs (path trace); heap sizes and
  root signatures were updated in the same change.

## Deterministic fixed-gate control for frame-matched attribution (F-013-A, 2026-12-21, round 10)

### Why

The production bridge gate is `Misc5.z = coverage ramp * measured confidence`
(`bridge_gate_value` with no control set). The ramp is driven by `train_steps`, which every
cache reset restarts at zero, and confidence comes from the previous frame's hold-out readback
(zero without data). On a short or fluctuating capture the gate can therefore still be
climbing — or can be reset to zero by an init/config/camera-jump/scene-box/sun-jump/teleport
reset — while a paired run lands on a different gate. A paired on/off image difference then
mixes the NRC correction with the gate's own variance and is not attributable to NRC.

### Environment control

`DX12_NRC_FIXED_GATE=<0..1>` (read once per process by the Rust ffx layer; no JNI/Java
plumbing, no ABI change, no shader change):

| Value | Behaviour |
|---|---|
| unset or empty | Production `ramp * confidence` gate and the frozen reset logic, **bit-for-bit unchanged**. This is the default. |
| finite number in `[0,1]` (whitespace tolerated: `0`, `0.25`, `1`, `0.5`) | On every **path-trace bridge** frame, `Misc5.z` is set to the fixed value; the coverage ramp and the confidence readback are bypassed. It applies from the first bridge frame (warm-up included), not only after the ramp would have opened. |
| anything else (`-0.1`, `1.5`, `nan`, `inf`, text) | Ignored with one `[dx12-nrc-gi] ignoring DX12_NRC_FIXED_GATE ...` log line; the default gate path is used. Values are never clamped into use. |

Reset lock semantics while the control is active **and** the route is the path-trace bridge:

* The bridge-entry frame still performs its normal one init reset (`reset_next = true` set by
  the route transition; `RESET #1 ... reason=init` on a fresh path-trace run). That gives the
  NRC cache a clean start.
* After that frame the lock is armed. Every later reset decision in the same bridge session —
  explicit `init`, a learning-rate config change, `camera-jump`, `scene-box`, `sun-jump`,
  `teleport(motion)`, and cooldown suppressions — is dropped before it reaches the provider:
  no `FFX_RADIANCE_CACHE_RESET`, `train_steps` is not restarted, `resets` does not increment,
  and `reset_next` is cleared. Counted in `reset_suppressed`; the first and every 60th such
  event logs `reset suppressed by fixed-gate lock ...`.
* When a frame is not on the bridge route (hybrid NRC, or a path-trace fail-open frame), the
  control does nothing and the lock clears. The next bridge entry gets its init reset and
  re-arms. Hybrid NRC is completely unaffected.
* Consequence: a camera teleport or config change inside a locked capture does **not** reset
  the cache. Use one scenario row per launch and keep the NRC config stable within a paired
  run; restart the process (or leave the bridge route) to re-arm.

The host stage plan is derived from the same forced value exactly as for a natural gate:
`gate > 0` uses the full-grid target filter and skips calibration/prediction copy; `gate == 0`
uses the deferred sampled-only plan and the shader's early-out writes an exact zero
correction. Thus `DX12_NRC_FIXED_GATE=1` is the NRC-on arm and `DX12_NRC_FIXED_GATE=0` is the
NRC-off arm with every other engine input and frame history identical (NRC still trains in
both arms; only the correction gate differs). `DX12_NRC_PATH_BRIDGE=0` (Java) still turns the
whole bridge off and makes this control moot.

### Code path

All of the control lives in `renderer/crates/ffx/src/radiance_cache.rs`:

* `NRC_FIXED_GATE_ENV` / `parse_fixed_gate` / `fixed_gate_override` — one-shot env parse and
  the once-only invalid-value log (`OnceLock`).
* `bridge_gate_value` — returns the fixed value when the control is set, otherwise the
  unchanged `path_bridge_ramp(...) * bridge_confidence`. Called in `NrcRuntime::record_frame`
  to fill `params.misc5[2]` (`Misc5.z`); `params.misc5[3]` remains the bridge flag.
* `fixed_gate_lock_outcome` / `fixed_gate_lock_active` / `fixed_gate_should_arm` — the reset
  lock. `record_frame` feeds `decide_reset`'s outcome through them, clears `reset_next` and
  logs when the lock suppresses, and arms the lock after the bridge-entry reset.
* `NrcFrameState::fixed_gate_locked` — per-runtime session flag (cleared by bridge exit,
  `shutdown`, and frame-state reset).
* Periodic bridge evidence line gains `gateLock=fixed` only when the control is active;
  `bridgeGate={:.4}` then shows the pinned value.

No change to `renderer/crates/native/src/state.rs`, `renderer/crates/rt/src/path_trace.rs`,
`nrc_gi.hlsl`, `Dx12Native.java` or `Dx12RtShadowDriver.java` was needed. The shader already
consumes `Misc5.z`; the default integration is untouched.

### Expected log evidence

On a fixed-gate bridge run, `dll-diag.log` (the Rust evidence sink) should contain:

```
[dx12-nrc-gi] path-trace bridge ON: ... forcing cache reset
[dx12-nrc-gi] RESET #1 at frame <n>: reason=init ...
[dx12-nrc-gi] fixed-gate control ARMED (DX12_NRC_FIXED_GATE=1.0000): bridgeGate is pinned for this bridge session; coverage ramp/confidence bypassed; cache resets suppressed after the bridge-entry reset (#1 at frame <n>)
[dx12-nrc-gi] frame 60: ... bridgeGate=1.0000 targets=full-grid calib=0 predCopy=0 guides=path-primary gateLock=fixed
```

(For the `0` arm the same lines show `=0.0000` and `targets=sampled-only`.) After the entry
reset there must be **no further `RESET #` lines**; if a reset condition occurs it appears as
`reset suppressed by fixed-gate lock ...` instead. `NrcCache:` status/`bridgeGate` counters
and the Java `latest.log` `NRC path-trace bridge active` line are unchanged.

### Scenario and paired invocation

`bench/scenarios/nrc-fixed-gate.json` is the matching max-quality path-trace scenario: pose
`[20.17, 68.62, -381.82, 45, 0]`, time 9000, `render_scale=100`, `nrc_res_div=1`,
`rt_path_trace=1`, `rt_nrc=1`, warmup 3600, capture on. It differs from
`max-quality-nrc-gate1.json` only in `amd_fg: 0` (so the presented swapchain capture is a
rendered frame rather than an interpolated FG frame) and its id/comment. Run the two arms in
two launches with the same scenario and different tags (the tag is part of the capture
filename):

```powershell
# Arm 1: gate pinned open (NRC correction on)
$env:DX12_NRC_FIXED_GATE = '1'
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\nrc-fixed-gate.json -Tag nrc-fixed-gate1 -NoBuild

# Arm 0: gate pinned closed (correction exactly zero, NRC still training)
$env:DX12_NRC_FIXED_GATE = '0'
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\nrc-fixed-gate.json -Tag nrc-fixed-gate0 -NoBuild

Remove-Item Env:DX12_NRC_FIXED_GATE
```

The captured PNGs are `bench/matrix-<tag>-path-trace-nrc-fixed-gate.png` (the present-buffer
dump plus its `.present.ppm` source); the rows are `bench/matrix-<tag>.jsonl`; the mechanism
logs are in the workspace `dll-diag.log` (`DX12_WORKSPACE` is set to the repo root by the
bench). `scripts/bench-image-stats.py` or any pixel diff can then compare the two PNGs.
This control only removes the NRC-side gate/reset variance; it does not freeze vanilla
clouds/water or any other wall-clock-driven animation, so a residual whole-image difference
can still come from those — take the frame-matched diff as the attribution evidence and the
pre-existing paired baseline as the noise reference.

### Tests and what was run (CPU only, no client/GPU touched)

Four unit tests added to `redstone-ffx` (`radiance_cache::tests`):

* `fixed_gate_env_accepts_only_finite_values_in_the_unit_interval` — unset/empty, endpoints,
  fractional values, `-0.0` canonicalisation, and rejection of out-of-range/non-finite/text.
* `fixed_gate_overrides_the_coverage_ramp_and_confidence_terms` — production `None` path still
  equals `ramp(step) * confidence` (closed at step 0/no data, `ramp(1)` at one step, 1.0 at
  full coverage with full confidence); forced 1 wins with zero training/no diagnostics;
  forced 0 wins with complete training/full confidence; fractional and defensive
  clamp/NaN handling; stage-plan bits follow the forced gate.
* `fixed_gate_lock_suppresses_every_reset_class_after_the_bridge_entry_reset` — both a
  would-be `Reset` and a would-be cooldown `Suppressed` become effective `None` while locked;
  passthrough when unlocked; the arm/active state machine across bridge entry, held bridge
  frames, hybrid frames and control-off.
* `fixed_gate_control_is_wired_into_record_frame_with_default_fallback` — source pin (markers
  assembled at run time so the test's own text cannot satisfy them) that `record_frame` reads
  the env once, routes `Misc5.z` through `bridge_gate_value`, calls the reset-lock helpers,
  logs `gateLock=fixed`, and that the old inline ramp call site is gone while the `None` branch
  keeps the original `ramp * confidence` expression.

Commands (from `renderer/`, `TEMP/TMP = target/tmp-test`, all exit 0):

```
cargo fmt --all
cargo test -p redstone-ffx --lib --offline        # 151 passed, 0 failed
cargo test -p redstone-rt --lib --offline         # 220 passed, 0 failed, 1 ignored
cargo test -p redstone-shaders --offline          # all passed
cargo test -p redstone-native --lib --offline     # 88 passed, 0 failed, 22 ignored
```

No shader source changed, so the `shaders/tests/catalog.rs` NRC SOURCE_SHA/byte pins are
unchanged; DXC compile was not required. No Java changed, so Gradle was not run.

### Residual risk

* No runtime capture has been taken with this control yet. The lead's paired run must confirm
  one `RESET #1 reason=init` per launch, stable `bridgeGate=1.0000`/`gateLock=fixed` lines,
  zero further resets, and the gate-0 capture matching the path preview.
* A bridge<->hybrid route change (a path-trace dispatch failure falls back to hybrid for a
  frame) still clears and re-arms the lock by design, so the re-entry does its one init reset.
  For a clean paired capture the diag log must show a single `path-trace bridge ON` /
  `RESET #1` / `ARMED` triple per launch and no repeat.
* `DX12_NRC_FIXED_GATE=1` vs `0` are the frame-matched arms: both run the Java
  `NRC_PATH_ADD_PS` additive pass over the same path preview, and only `GiTex.rgb` (the NRC
  correction) differs. If the off arm is instead `DX12_NRC_PATH_BRIDGE=0`, that arm skips the
  additive pass altogether; the on arm's gamma decode/re-encode can then differ by up to one
  8-bit LSB even at gate 0. Treat a ≤1/255 component delta as compositor round-trip noise, or
  use gate 1 vs gate 0 for pure attribution.
* `gate=1` from the very first bridge frame applies NRC while the cache is still untrained.
  The shader's agreement term (`agree^2`, zero for an untrained prediction) and the hard 4 %
  relative bound still cap that early correction, and the 3600-frame warmup is only about
  prediction quality now, not about opening the gate. For attribution runs this is intended;
  for judging shipped visuals keep using the default gate.
* The gate-0 arm still runs NRC inference and training (with the sampled-only target plan);
  it is a frame-matched image-attribution arm, **not** a performance A/B for NRC cost.
* The lock deliberately overrides the frozen scene-change reset contract while active (a
  camera jump or config change will not reset the cache). This is test-only, opt-in, and the
  default path (env unset) is unchanged; do not leave the variable set for visual-quality
  runs or live play.
* The control is read once per process and applies to every bridge session in that process;
  per-row env changes inside one launch are not supported.
