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
