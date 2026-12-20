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

## Recommendation

**Keep the bridge env opt-in** (`DX12_NRC_PATH_BRIDGE=1`). The fix is conservative by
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
