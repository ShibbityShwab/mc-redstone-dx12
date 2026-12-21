# NRC inference cost, closed-gate cadence and effective-closed gate threshold (2026-12-21)

Status: **Phase 1 + Phase 2 implementation complete, CPU-tested; threshold runtime A/B still
pending**. The playable default keeps the frozen full-grid inference path and the original
exact-zero gate semantics. Two opt-in environment switches are available:

- `DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=N` — run full-grid inference only every `N` frames
  while the bridge correction gate is effectively closed;
- `DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE=T` — default `0` (exact zero only); with a tiny
  positive `T` in `0..=0.1`, a normal-view bridge gate `<= T` is treated as effectively closed
  and written to the shader as exact zero (the "deadband"), while any raw gate `> T` restores
  the full frozen path.

Both are default off. Phase 1's natural-gate forest test is reported below; the Phase 2
threshold A/B, provider training-only convergence and visual diff are not yet run.

Scope: `renderer/crates/ffx/src/radiance_cache.rs` and this note only. No native wiring, shader,
Java, config-UI, LOD, bench-script or `Cargo.lock` change was made. No commit.

## 1. What the ~8–10 ms `nrc_update` is

`NrcRuntime::record_frame` records the live stage inside the caller pass `GpuPass::NrcUpdate`
(`renderer/crates/native/src/state.rs`). Before Phase 1 the Stage C provider dispatch always set
`FFX_RADIANCE_CACHE_DISPATCH_INFERENCE`; training was only an extra flag on training frames:

```rust
let mut flags = FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
if do_train { flags |= FFX_RADIANCE_CACHE_DISPATCH_TRAINING; }
```

At the forest pose (`2560x1440`, `nrc_res_div=1`, `train_samples=2048`, `holdout_samples=256`)
`plan_grid` produces a `2560x1440 = 3,686,400`-cell grid. `NrcEmitGrid` runs one thread per grid
cell, writes a 44-byte `PredIn` record for every surface cell (`~162 MB/frame` at full coverage)
plus the per-cell working buffers, and increments `Counters[0]` to
`grid_count + holdout + train`. The provider's INFERENCE pass then evaluates `Counters[0]`
records: the 3.69 M-cell grid is the input batch. The hold-out and training records are only
`256 + 2048 = 2304` of those records (0.06 %).

The closed correction gate did not remove that work. The shader already skips dead
post-processing in bridge normal view: `NrcBridgeDeferredTargets` avoids full-grid target
filtering in `EmitGrid`, Stage D2 calibration and prediction-copy are skipped on the host
(`bridge_stage_plan`), and `NrcGiModulate` writes the closed-gate early-out
(`GiTex = (0,0,0,1)`) before reading any prediction. But `NrcEmitGrid` and the provider
INFERENCE dispatch still ran in front of that early-out whenever the raw gate was exactly zero,
and always when the gate was positive even by a tiny amount.

Measured evidence from `docs/FLEET-WAVE-2026-12-20.md` (forest pose, DLL `ea778169…`,
`-GpuTiming`, defaults otherwise):

| experiment | `nrc_update` mean | reading |
|---|---:|---|
| `nrc_train_every=1` | 8.62 ms | baseline |
| `nrc_train_every=2` | 8.25 ms | -0.37 ms |
| `nrc_train_every=4` | 8.15 ms | -0.47 ms total |
| `nrc_res_div=1` (3.69 M cells) | 9.10 ms | baseline grid |
| `nrc_res_div=2` (0.92 M cells) | 3.79 ms | -5.31 ms |
| `nrc_res_div=4` (0.23 M cells) | 2.18 ms | -6.92 ms |

Cutting training by 4x removes only ~0.47 ms, so TRAINING is a small part of the pass. Cutting
the inference grid by 4x / 16x shrinks `nrc_update` almost in proportion to grid sample count,
which identifies **full-grid inference (emit + provider forward pass) as the dominant cost**,
not training, the hold-out trace, metric or calibration. The 2560x1440 pass is GPU-bound; the
CPU-side `ffxDispatch` call returns after recording, so host wall time is not the 8–10 ms.

Stage-by-stage:

1. `NrcClearCounters` — one tiny group, keeps counters/metric canaries.
2. `NrcEmitGrid` — 3.69 M threads and ~162 MB of `PredIn` writes at full grid; only needed when
   something consumes full-grid inference records (provider inference, full-grid metric,
   full-grid target filtering). Its other outputs (`GridSlot`, `GridGeom`, `GridVis`,
   `GridTarget`) are not read by the shader on an exact-zero closed-gate normal-view frame once
   calibration, prediction copy, metric and target filtering are skipped.
3. `NrcTraceSamples` — 2304 hold-out/training records; writes its own `TrainIn`/`TrainTarget`
   and hold-out targets directly, independent of `EmitGrid`.
4. Provider `ffxDispatch` — INFERENCE over `Counters[0]` (full grid) plus TRAINING over the
   training records on training frames. This is the dominant GPU work.
5. `NrcMetric`, `NrcCopyPredictions`, `NrcCalib`, `NrcModulate` — copy and calibration are
   already skipped in bridge normal view; metric is one group over hold-out/train; modulate is
   the closed-gate early-out on a full-screen grid. The periodic readback copies are only a few
   hundred bytes.

### Phase 1 natural-gate runtime result (reported by the lead, not measured by this worker)

At the forest pose, default passthrough, `-GpuTiming`, same build:

| arm | fps | GPU frame mean | path_trace | nrc_update |
|---|---:|---:|---:|---:|
| cadence 1 (frozen) | 44.65 | 18.72 ms | 6.35 ms | 10.25 ms |
| cadence 16 | 55.89 | 14.65 ms | 4.59 ms | 8.22 ms |

Counters at frame 780: `inferPass=657 trainPass=780 skippedInfer=123 skippedIdle=0`. The raw
`bridgeGate` became positive during the run (`0.000 → 0.0014 → 0.0064` by frame 720), so under
exact-zero semantics only 123/780 = 16 % of frames were cadence-skipped. The 11 fps delta with
that small skip fraction and a changing `path_trace` is mostly noise/other work, not a claim
that cadence 16 alone caused it. Hold-out/training sample counts in that short run were `n=0/1`,
so training-only convergence remains unproven. Phase 2's gate threshold addresses the early
positive tiny gate so the interesting range can be tested with a longer warm-up.

## 2. Mechanism implemented

### Effective gate deadband (`effective_bridge_gate`)

`record_frame` first computes the frozen raw gate exactly as before: `bridge_gate_value` =
coverage ramp * measured confidence (or the `DX12_NRC_FIXED_GATE` test control), stored in
`params.misc5[2]`. It then applies:

```text
max_gate = env DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE, default 0.0, accepted 0.0..=0.1
effective_gate = 0.0   if bridge && debug_view == 0 && max_gate > 0
                         && raw_gate is finite && 0 < raw_gate <= max_gate
                 raw_gate otherwise
params.misc5[2] = effective_gate
```

The effective gate is what both `bridge_stage_plan` and `provider_pass_plan` see, and what the
shader reads as `Misc5.z`.

- **Default `max_gate = 0` is bit-for-bit unchanged**: no raw gate is clamped, exact-zero
  semantics remain, and hybrid/debug frames are never clamped even with a positive threshold.
- **Why a shader deadband rather than only a host cadence flag:** with a tiny positive gate the
  shader does *not* take its exact-zero early-out; it enters the bridge branch and reads
  `PredOut`, `GridSlot`, `GridGeom`, `GridVis` and `GridTarget`. If the cadence skipped provider
  inference and `NrcEmitGrid`/`NrcMetric` while leaving `Misc5.z > 0`, the composite would use a
  stale prediction and/or stale per-cell grid tables. Writing effective gate `0` on a deadband
  frame makes the shader take the provably zero-correction early-out, so skipping inference,
  emit and metric on that frame cannot feed stale data into the image.
- **Opt-in quality tradeoff:** for raw gates in `(0, max_gate]` the small correction is omitted
  and the frame renders the closed-gate zero correction instead. The shader bounds the omitted
  correction by `PATH_BRIDGE_MAX_REL = 0.04` times the gate, so at most `0.04 * max_gate` of the
  display-linear pixel value: `0.0008` (0.08 %) at `max_gate = 0.02`, and `0.004` (0.4 %) at
  the accepted maximum `0.1`. This is an explicitly opt-in experiment, not semantics-preserving;
  the default `0` never does it.
- **Above the threshold nothing changes:** any raw gate `> max_gate` survives as the effective
  gate, restores the full raw correction and forces full inference on every frame, whether or
  not the cadence is active.
- **Training and the ramp do not depend on the threshold or cadence:** `do_train`, `train_steps`,
  the learning-rate schedule and `NrcTraceSamples` are unchanged. Every training frame still
  passes `FFX_RADIANCE_CACHE_DISPATCH_TRAINING`; the ramp still reaches 1.0 after the same
  `path_bridge_full_coverage_train_steps` training frames. The provider's TRAINING pass consumes
  `TrainIn`/`TrainTarget`/`Counters[1]`, which `NrcTraceSamples` writes without needing
  `NrcEmitGrid` or `PredOut`.

### Pass plan (`provider_pass_plan`)

`closed_gate` means exactly the shader's effective-gate condition in normal bridge view:

```text
bridge && debug_view == 0 && !(effective_gate > 0.0)
```

| frame state (effective gate after deadband) | provider INFERENCE | provider TRAINING | provider dispatch | `NrcEmitGrid` | `NrcMetric` |
|---|---|---|---|---|---|
| hybrid, debug view, or effective gate > 0 | yes | `do_train` | yes | yes | yes |
| reset frame (any gate) | yes | `do_train` | yes | yes | yes |
| effective gate 0, default cadence, `do_train` | yes (frozen) | yes | yes | yes | yes |
| effective gate 0, default cadence, no train, no reset | no | no | **no** | no | no |
| effective gate 0, cadence `N`, `frame % N == 0` | yes | `do_train` | yes | yes | yes |
| effective gate 0, cadence `N`, other training frame | no | yes | yes (TRAINING only) | no | no |
| effective gate 0, cadence `N`, other non-training frame | no | no | **no** | no | no |

On a cadence inference frame inside the deadband, provider inference runs on the full grid and
`NrcEmitGrid` runs to fill `PredIn`, but the effective shader gate is zero, so `bridge_stage_plan`
skips the full-grid target filtering, calibration and prediction copy (`targets=sampled-only`).
`NrcMetric` still runs on the fresh predictions to refresh the hold-out error/confidence used by
the next gate computation. This is why a cadence frame can update confidence without displaying
a correction.

### Readback freshness and confidence guards

- A frame without inference leaves `PredOut` stale, so its metric must never feed
  `path_bridge_confidence`. `NrcLiveState::last_inference` records whether the previous frame
  ran inference; `readback_copy_due(previous_frame, read_pending, previous_inference)` submits a
  readback copy only for such a frame and only when no copy is already pending. A skipped frame
  therefore cannot open or close the gate with a stale prediction.
- `NrcTraceSamples` still runs every frame, so `HeldTarget`/`HeldPrev` measure frame-to-frame
  target drift without gaps. Cadence inference frames produce fresh metrics/confidences even
  when the effective gate is zero.
- The raw gate is recomputed every frame from `train_steps` and the latest confidence readback.
  If the ramp or a fresh confidence pushes the raw gate above `max_gate` on a non-cadence frame,
  that same frame gets `effective_gate = raw_gate > 0`, so full inference runs immediately and
  the correction is computed fresh. Confidence itself can only refresh on cadence inference
  frames, so a confidence-driven crossing can be delayed by up to roughly `N` frames (plus the
  usual readback lag); the ramp/training clock is unaffected.
- Reset frames are never cadenced or deadbanded: they run full inference.

### Default-on part (semantics-preserving)

With cadence unset/`1` and threshold unset/`0`, the only behavioural difference is on an
exact-zero gate bridge normal-view frame where **no training is queued and no reset is
requested**: provider dispatch, `NrcEmitGrid` and `NrcMetric` are skipped. Under the shipped
`train_every=1` every frame trains, so the default steady state records the identical dispatch
sequence as before; the skip only matters when training is disabled or `train_every > 1`.
Hybrid NRC, debug views, positive gates and reset frames are untouched. With `rt_nrc=1` and
default config the frozen full-grid path remains the default whenever training is queued or the
gate is positive.

## 3. Environment switches and counters

`DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=N`:

- unset, empty or `1`: default, no cadence;
- integer `2..=600`: while the effective gate is zero at normal bridge view, full inference runs
  only when `frame % N == 0`; other frames run training-only (or skip entirely when no training
  is queued);
- invalid (`0`, negative, non-integer, `>600`): logged once and treated as `1`.

`DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE=T`:

- unset, empty or `0` (also `-0.0` canonicalised to `0.0`): default, exact-zero semantics;
- finite value `0..=0.1`: normal-view bridge raw gates `0 < raw_gate <= T` are deadbanded to
  effective gate `0`; raw gates `> T` keep the raw gate and restore full inference/correction;
- invalid (`<0`, `>0.1`, NaN, infinity, non-numeric): logged once and treated as `0`.
- The threshold pairs with the cadence. With cadence `1`, training frames still keep the frozen
  full pass regardless of threshold; only a no-training idle frame inside the deadband skips the
  provider (with the shader correction clamped to zero).

Example experimental launch pair (same build, same pose):
`DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=16 DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE=0.02`.

At `2560x1440`, `res_div=1`, `train_samples=2048`, a clean warm-up is 1800 training frames
(`path_bridge_full_coverage_train_steps`). With cadence 16, full inference would run on 112 of
those 1800 frames and be skipped on 1688 (93.8 % fewer full-grid inference/emit frames), while
all 1800 training frames and the ramp to 1.0 are preserved. That count assumes exact-zero gate;
with `MAX_GATE=0.02`, any positive raw gate `<= 0.02` during that window remains cadence-skipped
instead of switching to every-frame inference. The unit test
`closed_gate_cadence_removes_inference_from_a_full_warmup_without_losing_training` pins the
exact-zero count, and `max_gate_threshold_keeps_training_every_frame_across_the_reported_gate_timeline`
pins the reported tiny gates.

Counters and log evidence:

- `NrcFrameStats::{provider_dispatched, inference_dispatched, training_dispatched}` and
  `NrcFrameStats::inference` report the grid records actually submitted (0 when skipped).
- `NrcUpdateCounters { frames, provider_dispatches, inference_passes, training_passes,
  inference_skipped_closed_gate, provider_skipped_idle }`, exposed by
  `NrcRuntime::update_counters()`; reset by `shutdown()` with the rest of the live state.
- When cadence > 1, `MAX_GATE > 0`, any closed-gate inference skip has occurred, or inference
  was skipped, the periodic bridge suffix gains `provider=`, `cadence=`, `maxGate=`, `gateRaw=`,
  `inferPass=`, `trainPass=`, `skippedInfer=`, `skippedIdle=`. `bridgeGate=` in the same line is
  the effective `Misc5.z`; `gateRaw=` is the pre-deadband ramp*confidence value. Example:

```text
bridgeGate=0.0000 targets=sampled-only calib=0 predCopy=0 guides=path-primary provider=train-only cadence=16 maxGate=0.0200 gateRaw=0.0064 inferPass=4 trainPass=60 skippedInfer=56 skippedIdle=0
```

`provider` is one of `infer+train`, `infer-only`, `train-only`, `skip`. The default line is
unchanged when no cadence/threshold is active and no skip has occurred.

## 4. Tests and commands run (Phase 2)

Offline, `TEMP=TMP=<repo>\renderer\target\tmp-test`:

```text
cargo fmt --manifest-path renderer\Cargo.toml -p redstone-ffx -- --check
  exit 0

cargo test --manifest-path renderer\Cargo.toml -p redstone-ffx --offline
  running 169 tests
  test result: ok. 169 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
  GPU probe binaries: 0 failed, all GPU cases #[ignore]d
```

All pre-existing tests (160 ffx, including the fixed-gate source contracts) remain unchanged and
pass. The nine Phase 1/Phase 2 CPU tests in `radiance_cache.rs` are:

- `closed_gate_inference_cadence_env_accepts_only_integers_in_range` — cadence parser accepts
  only `1..=600`, rejects zero/negative/fractional/text/overflow.
- `closed_gate_inference_max_gate_env_accepts_only_values_in_range` — threshold parser accepts
  only finite values in `0..=0.1` (`-0.0` -> `0.0`), rejects negative, `>0.1`, NaN/infinity and
  non-numeric text.
- `provider_pass_plan_skips_only_closed_gate_work_and_keeps_open_gate_full_inference` — full
  pass for hybrid, debug, positive effective gate (`1e-6`), reset and default training frames;
  idle skip; cadence training-only and infer-only frames; NaN/negative/`-0.0` gate treated
  closed.
- `max_gate_deadband_zeroes_tiny_gate_only_at_normal_bridge_view` — reported raw gates
  `0.0014`, `0.0064`, inclusive `0.02` clamp to exact zero at `max_gate=0.02`; `>0.02` stays
  unchanged; default `max_gate=0` preserves raw bits; hybrid/debug never clamp; invalid
  threshold sanitising.
- `max_gate_threshold_cadences_effective_closed_tiny_gate_without_grid_emission` — clamped
  tiny gates plan exactly like exact zero (training-only on non-cadence training frames, no
  inference/emit/metric; cadence frames full inference); raw gate above threshold restores full
  inference every frame; cadence 1 keeps frozen training frames.
- `max_gate_threshold_keeps_training_every_frame_across_the_reported_gate_timeline` — across
  gates `0, 0.0014, 0.0064, 0.0199, 0.02` and frames 1..=64 at cadence 16, training and
  dispatch remain true every frame, inference runs only on frame multiples of 16, and effective
  gate is exact zero; at `0.0201` every frame is the full pass.
- `closed_gate_cadence_removes_inference_from_a_full_warmup_without_losing_training` — 1800
  warm-up training frames at 2560x1440/res_div1/train 2048: cadence 16 keeps all 1800 training
  dispatches and ramp steps and runs 112 inference frames.
- `readback_copy_is_submitted_only_for_an_inference_frame_without_one_in_flight` — the stale
  diagnostic guard.
- `closed_gate_inference_plan_is_wired_into_record_frame` — source contract that the
  effective-gate clamp, pass plan, raw/effective gate log, readback guard and `last_inference`
  update are wired into production.

`cargo check -p redstone-native --offline` also compiled cleanly after Phase 1 (the struct fields
added to `NrcFrameStats` are additive and native does not construct it); native was unchanged in
Phase 2.

## 5. Runtime A/B plan for the next in-world run

No client launch, deploy, GPU probe, config edit or commit was performed by this worker. Run
paired launches of the same Phase 2 build at the same forest pose with `-GpuTiming`,
`rt_nrc=1`, `rt_path_trace=1`, LOD off, default passthrough. Use a **longer warm-up** than the
short Phase 1 run, e.g. at least 3000–5000 recorded frames (well past the 1800-frame full
coverage at 2560x1440/res_div1 and >30 hold-out epochs), and report the periodic lines and
`metric f=` lines, not only tail averages.

Suggested arms:

| arm | cadence | max gate | purpose |
|---|---:|---:|---|
| A control | 1 | 0 | frozen baseline |
| B Phase 1 | 16 | 0 | exact-zero skip (known 16 % skip in short run) |
| C Phase 2 candidate | 16 | 0.02 | treat tiny positive gate `<=0.02` as effectively closed |
| D ceiling (optional) | 16 | 0 | with `DX12_NRC_FIXED_GATE=0` pinned zero for the whole session |

What to verify:

1. **Mechanism / counters.** For C, before raw gate crosses 0.02, every non-cadence training
   frame should print `provider=train-only … maxGate=0.0200 gateRaw=0.0064` and `bridgeGate=0.0000`.
   At frame 780, if the raw gate timeline stays at `0.0014`/`0.0064` (`<=0.02`) from the start,
   cadence 16 should give roughly `inferPass≈49` (frame multiples of 16, plus any reset frames)
   and `skippedInfer≈731` with `trainPass=780`, versus Phase 1's `inferPass=657
   skippedInfer=123`. Once `gateRaw` prints `>0.0200`, C must switch to the full pass on every
   frame: `provider=infer+train`, `bridgeGate=gateRaw`, `inferPass` growing by 1 per frame and
   `skippedInfer` stopping. Record the crossing frame.
2. **Timing.** On C's deadband-skipped frames the provider inference, `NrcEmitGrid` and
   `NrcMetric` are all absent, so `nrc_update` should approach the pinned-zero cadence-16
   ceiling (arm D), substantially below Phase 1's 8.22 ms if most of the sampled window is
   `gateRaw<=0.02`. Report `nrc_update` mean/p50/p95, GPU frame mean, path_trace and rendered
   fps. Do not promise fps: Phase 1 changed fps while path_trace also moved from 6.35 to 4.59 ms
   and only 16 % of frames were skipped, so the fps delta was not isolated; a prior
   `nrc_res_div` A/B cut `nrc_update` 5–7 ms without moving fps.
3. **Visual quality / bounded deadband.** Compare captured frames from A/B/C at the same pose
   and frame. B vs A at exact zero should be pixel-identical (zero correction); C vs A while
   `gateRaw<=0.02` can differ only by the omitted correction, bounded by `0.04 * 0.02 = 0.0008`
   of display-linear value (0.08 %), and by the actual `gateRaw` (at `0.0064` the bound is
   `0.000256`, 0.0256 %). Check the capture diff max/mean and look for banding/flicker at the
   cadence boundary (every 16th frame computes fresh inference but still writes zero effective
   gate while in the deadband, so C's shader output is zero on every frame in the deadband; it
   should not alternate with a tiny nonzero correction). Verify masks and that no frame shows
   one-frame correction pops.
4. **Training-only convergence (must settle before enabling).** The Phase 1 short run had
   hold-out/training valid counts `n=0/1`, so it proved nothing about convergence. In the longer
   run, wait until `metric f=` shows stable `n_heldout`, `n_train` and `n_drift` (e.g. several
   consecutive lines with `n_drift>0` and `n_train` non-trivial), then compare the initial vs
   late `rel_l1_heldout`, `rel_l1_heldout_rolling`, `rel_l1_train` curves for A (full frozen),
   B and C (training-only on skipped frames). They should decline toward the noise floor, not
   stay flat or diverge; NaN/Inf or a frozen train error would indicate the provider's
   TRAINING-only dispatch does not actually train. Also watch `bridgeGate`/`gateRaw` confidence:
   a real model improvement should let confidence rise and eventually cross the 0.02 threshold,
   at which point C must resume full inference. If training-only does not converge, reject the
   cadence/threshold experiment even if timings look good.
5. **Safety.** Confirm no device removal, no validation errors, zero GPU timing anomaly/drop
   counters, and that default arm A is unchanged from the prior build (cadence/threshold env
   unset).

## 6. Not done / residual risk

- **No runtime GPU validation of the threshold in Phase 2.** The deadband changes rendered
  output by design for raw gates in `(0, max_gate]` (bounded above), unlike default exact-zero
  skipping; it is opt-in and needs visual-capture and timing validation.
- **The pivotal provider unknown remains:** whether FFX NRC 0.9.0 accepts a `TRAINING`-only
  dispatch without `INFERENCE` and actually updates weights. The API exposes the flags
  independently and training reads the training buffers, but only a longer in-world run with
  valid `n_heldout`/`n_train`/`n_drift` and declining error can confirm it. A silent no-op would
  still advance the ramp to 1.0 on schedule, so error curves, not just counters/fps, must gate
  enabling. If training-only fails, the default-on idle skip (no dispatch at all) remains safe
  and the cadence must be reworked.
- **Provider inference cost is not decomposed further** without GPU timestamping or SDK source:
  the breakdown attributes it to `Counters[0]` full-grid evaluation from the cadence and
  resolution A/B evidence, not from a new hardware counter run.
- **Deadband amplitude and threshold choice.** `0.02` is a suggested experiment, not a settled
  default; the accepted maximum `0.1` can omit up to 0.4 % display-linear correction on
  affected frames. A smaller threshold (e.g. `0.01`) reduces the bound but skips fewer early
  frames; a larger one saves more early frames at a higher quality cost. Runtime captures and
  timing should choose it.
- **Confidence refresh latency.** With cadence `N`, confidence updates only on inference frames
  (even inside the deadband), so a confidence-driven threshold crossing can lag by up to ~`N`
  frames plus readback lag; the ramp itself is evaluated every frame. Shorter cadences (4/8)
  may be better after measurement.
- **FPS is not promised.** Report GPU pass means and rendered fps together; the Phase 1 delta
  also included path_trace movement and noise.
