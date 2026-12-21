# NRC inference cost and closed-gate inference cadence (2026-12-21)

Status: **implementation complete, CPU-tested; runtime A/B still pending**. The playable default
keeps the frozen full-grid inference path. An opt-in environment switch
(`DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE`) removes full-grid inference from bridge frames whose
correction gate is closed; it is default off until an in-world A/B validates the provider
behaviour and GPU timings.

Scope: `renderer/crates/ffx/src/radiance_cache.rs` and this note only. No native wiring, shader,
Java, config-UI, LOD, bench-script or Cargo.lock change was made. No commit.

## 1. What the ~8 ms `nrc_update` is

`NrcRuntime::record_frame` records the live stage inside `record_frame`'s caller pass
`GpuPass::NrcUpdate` (`renderer/crates/native/src/state.rs`). Before this change the Stage C
provider dispatch always set `FFX_RADIANCE_CACHE_DISPATCH_INFERENCE`; training was only an extra
flag on training frames:

```rust
let mut flags = FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
if do_train { flags |= FFX_RADIANCE_CACHE_DISPATCH_TRAINING; }
```

At the forest pose (`2560x1440`, `nrc_res_div=1`, `train_samples=2048`, `holdout_samples=256`)
`plan_grid` produces a `2560x1440 = 3,686,400`-cell grid. `NrcEmitGrid` runs one thread per grid
cell, writes a 44-byte `PredIn` record for every surface cell (`162 MB/frame` of inferred input
records at full coverage) plus the per-cell working buffers, and increments `Counters[0]` to
`grid_count + holdout + train`. The provider's INFERENCE pass then evaluates `Counters[0]`
records: the 3.69 M-cell grid is the input batch. The hold-out and training records are only
`256 + 2048 = 2304` of those records (0.06 %).

The closed correction gate did not remove that work. The shader already skips the dead
post-processing work in bridge normal view: `NrcBridgeDeferredTargets` avoids full-grid target
filtering in `EmitGrid`, Stage D2 calibration and prediction-copy are skipped on the host
(`bridge_stage_plan`), and `NrcGiModulate` writes the closed-gate early-out
(`GiTex = (0,0,0,1)`) before reading any prediction. But `NrcEmitGrid` and the provider
INFERENCE dispatch still ran in front of that early-out.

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
CPU-side `ffxDispatch` call returns after recording, so host wall time is not the 8 ms.

Stage-by-stage:

1. `NrcClearCounters` — one tiny group, keeps counters/metric canaries.
2. `NrcEmitGrid` — 3.69 M threads and ~162 MB of `PredIn` writes at full grid; only needed when
   something consumes full-grid inference records (provider inference, full-grid metric,
   full-grid target filtering). Its other outputs (`GridSlot`, `GridGeom`, `GridVis`,
   `GridTarget`) are not read on a closed-gate bridge normal-view frame once calibration,
   prediction copy, metric and target filtering are skipped.
3. `NrcTraceSamples` — 2304 hold-out/training records; writes its own `TrainIn`/`TrainTarget`
   and hold-out targets directly, independent of `EmitGrid`.
4. Provider `ffxDispatch` — INFERENCE over `Counters[0]` (full grid) plus TRAINING over the
   training records on training frames. This is the dominant GPU work.
5. `NrcMetric`, `NrcCopyPredictions`, `NrcCalib`, `NrcModulate` — the copy and calibration are
   already skipped in bridge normal view; metric is one group over hold-out/train; modulate is
   the closed-gate early-out on a full-screen grid. The periodic readback copies are only a few
   hundred bytes.

No GPU timing was taken in this task (live client/GPU runs are outside this worker's bounds).
The numbers above are the pre-existing measured evidence; the new mechanism is validated by CPU
unit tests and host counters only.

## 2. Mechanism implemented

### Pass plan (`provider_pass_plan`)

`record_frame` now computes a `ProviderPassPlan { dispatch, inference, training }` after the
frozen gate decision and before opening the command list. `closed_gate` means exactly the
shader's closed-gate condition in the normal bridge view:

```text
bridge && debug_view == 0 && !(bridge_gate > 0.0)
```

`bridge_gate` is the effective `Misc5.z` after `bridge_gate_value` (production ramp * confidence
or the `DX12_NRC_FIXED_GATE` test control). NaN and negative values count as closed; any
positive value, even tiny, counts as open.

| frame state | provider INFERENCE | provider TRAINING | provider dispatch | `NrcEmitGrid` | `NrcMetric` |
|---|---|---|---|---|---|
| hybrid, debug view, or gate > 0 | yes | `do_train` | yes | yes | yes |
| reset frame (any gate) | yes | `do_train` | yes | yes | yes |
| closed gate, default cadence, `do_train` | yes (frozen) | yes | yes | yes | yes |
| closed gate, default cadence, no train, no reset | no | no | **no** | no | no |
| closed gate, cadence `N`, `frame % N == 0` | yes | `do_train` | yes | yes | yes |
| closed gate, cadence `N`, other training frame | no | yes | yes (TRAINING only) | no | no |
| closed gate, cadence `N`, other non-training frame | no | no | **no** | no | no |

Key invariants:

- **Training and the ramp do not depend on the cadence.** `do_train`, `train_steps`, the
  learning-rate schedule and the training write in `NrcTraceSamples` are unchanged. Every
  training frame still passes `FFX_RADIANCE_CACHE_DISPATCH_TRAINING`; the ramp still reaches
  1.0 after the same `path_bridge_full_coverage_train_steps` training frames. The provider's
  TRAINING pass consumes `TrainIn`/`TrainTarget`/`Counters[1]`, which `NrcTraceSamples` writes
  without needing `NrcEmitGrid` or `PredOut`.
- **Confidence remains honest.** A frame without inference leaves `PredOut` stale, so its
  metric must not feed `path_bridge_confidence`. `NrcLiveState::last_inference` records whether
  the previous frame ran inference, and `readback_copy_due` submits a readback copy only for
  such a frame (and only when no copy is already pending). A skipped frame therefore cannot
  open or close the gate using a stale prediction. `NrcTraceSamples` still runs on every frame,
  so `HeldTarget`/`HeldPrev` measure frame-to-frame target drift without gaps; the next fresh
  inference frame produces a valid metric and confidence. A positive gate still runs the full
  frozen path on that same frame before `NrcModulate`.
- **Closed gate is invisible by construction.** In bridge normal view with `!(Misc5.z > 0)`,
  `NrcGiModulate` returns `GiTex = (0,0,0,1)` before reading `PredOut`. Skipping inference,
  emit and metric on those frames cannot change the composited correction (zero). On the first
  frame with a positive gate, inference is planned and dispatched at full grid, so the
  correction is computed fresh rather than reused from a skipped frame.
- **Open gate keeps the frozen cost.** With `gate > 0`, every frame runs INFERENCE over the full
  grid plus EMIT/METRIC, regardless of cadence. There is no visible-threshold cut below 0.05
  and no low-confidence grid reduction; quality once the gate is meaningful is unchanged.
- **Reset is never cadenced.** A reset frame runs full inference even at a closed gate.

### Default-on part (semantics-preserving)

With the cadence unset (or `1`), the only behavioural difference is on a closed-gate bridge
normal-view frame where **no training is queued and no reset is requested**: the provider
dispatch, `NrcEmitGrid` and `NrcMetric` are skipped. This is the exact case requested as a safe
default-on skip. Under the shipped `train_every=1` every frame trains, so the default steady
state records the identical dispatch sequence as before; the skip only matters when training is
disabled or `train_every > 1`. Hybrid NRC, debug views, positive gates and reset frames are
untouched. With `rt_nrc=1` and default config the current full-grid path remains the default
whenever training is queued or the gate is open.

### Experimental part (default off)

`DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=N`:

- unset, empty or `1`: default, no cadence (above);
- integer `2..=600`: while the bridge gate is closed at the normal view, full inference runs
  only when `frame % N == 0`; other frames run training-only (or skip entirely when no training
  is queued);
- invalid (`0`, negative, non-integer, `>600`): logged once and treated as `1`.

At `2560x1440`, `res_div=1`, `train_samples=2048`, a clean warm-up is 1800 training frames
(`path_bridge_full_coverage_train_steps`). With cadence 16, full inference would run on 112 of
those 1800 frames and be skipped on 1688 (93.8 % fewer full-grid inference/emit frames), while
all 1800 training frames and the ramp to 1.0 are preserved. The unit test
`closed_gate_cadence_removes_inference_from_a_full_warmup_without_losing_training` pins this
count. Once the gate becomes positive the cadence stops applying and the full frozen cost
returns. If the gate never becomes positive at a pose, the saving persists for that pose.

### Counters and log evidence

New public host-side accounting in `radiance_cache.rs` (not part of the frozen 33-float JNI
diag):

- `NrcFrameStats::{provider_dispatched, inference_dispatched, training_dispatched}` and
  `NrcFrameStats::inference` now reporting the grid records actually submitted (0 when
  skipped).
- `NrcUpdateCounters { frames, provider_dispatches, inference_passes, training_passes,
  inference_skipped_closed_gate, provider_skipped_idle }`, exposed by
  `NrcRuntime::update_counters()`; reset by `shutdown()` with the rest of the live state.
- When a cadence is active or any closed-gate inference skip has occurred, the bridge suffix of
  the periodic (`frame % 60 == 0`) `[dx12-nrc-gi] frame …` evidence line gains:

```text
provider=train-only cadence=16 inferPass=57 trainPass=60 skippedInfer=56 skippedIdle=0
```

`provider` is one of `infer+train`, `infer-only`, `train-only`, `skip`. The default line is
unchanged when no cadence is active and no skip has occurred.

## 3. Tests and commands run

Offline, `TEMP=TMP=<repo>\renderer\target\tmp-test`:

```text
cargo fmt --manifest-path renderer\Cargo.toml -p redstone-ffx -- --check
  exit 0

cargo test --manifest-path renderer\Cargo.toml -p redstone-ffx --offline
  running 165 tests
  test result: ok. 165 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
  GPU probe binaries: 0 failed, all GPU cases #[ignore]d

cargo check --manifest-path renderer\Cargo.toml -p redstone-native --offline
  Finished `dev` profile ... in 3.37s
  exit 0
```

Five new CPU tests in `radiance_cache.rs`:

- `closed_gate_inference_cadence_env_accepts_only_integers_in_range` — environment parser
  accepts only `1..=600`, rejects zero/negative/fractional/text/overflow.
- `provider_pass_plan_skips_only_closed_gate_work_and_keeps_open_gate_full_inference` —
  full pass for hybrid, debug, positive gate (1e-6), reset and default training frames; idle
  skip; cadence training-only and infer-only frames; NaN/negative/`-0.0` gate treated closed.
- `closed_gate_cadence_removes_inference_from_a_full_warmup_without_losing_training` —
  1800-frame warm-up at 2560x1440/res_div1/train 2048: cadence 16 keeps all 1800 training
  dispatches and 1800 ramp steps, runs 112 inference frames, removes >90 %.
- `readback_copy_is_submitted_only_for_an_inference_frame_without_one_in_flight` — the stale
  diagnostic guard.
- `closed_gate_inference_plan_is_wired_into_record_frame` — source contract that the plan,
  readback guard and `last_inference` update are wired into production, not dead helpers.

All pre-existing tests (160 ffx, including the fixed-gate source contracts) remain unchanged and
pass.

## 4. Expected runtime A/B (not yet run)

No client launch, deploy, GPU probe, config edit or commit was performed. To settle the
optimization, use paired launches of the same build at the same forest pose with `-GpuTiming`,
`rt_nrc=1`, `rt_path_trace=1`, LOD off, default passthrough:

1. **Ceiling / visual-equivalence pair:** set `DX12_NRC_FIXED_GATE=0` in both arms (gate pinned
   exactly zero for the bridge session) and compare
   `DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=1` vs `16`. Both arms should have identical rendered
   output (gate zero ⇒ zero correction); compare captures/masks and confirm the `*_1` arm's
   `bridgeGate=0.0000 targets=sampled-only … provider=train-only cadence=16 inferPass=…
   trainPass=… skippedInfer=… skippedIdle=…` lines. Expected: `nrc_update` mean drops by close
   to the whole full-grid inference + emit cost on the 15/16 skipped frames (subject to the
   per-frame training/trace/modulate floor); GPU-frame mean falls by at most the saved
   `nrc_update`; rendered fps may not move if another limiter dominates (the prior
   `nrc_res_div` A/B cut `nrc_update` by 5–7 ms without moving fps ~40).
2. **Natural-gate pair:** unset `DX12_NRC_FIXED_GATE`, compare cadence `1` vs `16` from a fresh
   bridge entry at the user forest pose. Expected saving is proportional to the fraction of
   sampled frames with `bridgeGate=0.0000`: during a clean 1800-frame warm-up, 1688/1800 frames
   omit full inference/emit; after the gate opens both arms run the frozen full path and cost
   converges. If the pose's measured confidence keeps the gate at zero, the saving persists;
   if it opens early, little steady-state fps change should be expected. Record `inferPass`,
   `trainPass`, `skippedInfer`, `skippedIdle` at the periodic lines as the mechanism proof.
3. **Quality check when the gate opens:** with a natural or forced positive gate
   (`DX12_NRC_FIXED_GATE=1` is the clean control), cadence must not change the render because
   `provider_pass_plan` always plans full inference at gate > 0; compare a fixed-gate-1 pair to
   confirm identical `nrc_update` and image (cadence has no effect there).

## 5. Not done / residual risk

- **No runtime GPU validation.** The pivotal unknown is whether the FFX NRC 0.9.0 provider
  accepts a `TRAINING`-only dispatch (no `INFERENCE`) when full-grid inference is skipped on
  cadence frames. The API exposes the flags independently and training reads the training
  buffers, but only an in-world run can confirm the provider's internal pass ordering and that
  training progresses without an INFERENCE flag. This is why the cadence is env-gated and
  default off. A silent failure mode to check specifically is a training-only dispatch that
  returns success but does not run the forward/backward pass for the training samples: the ramp
  would still advance to 1.0 on schedule while the network learned nothing. The natural-gate
  A/B must therefore also compare `rel_l1_heldout` / `rel_l1_train` before and after warm-up,
  not just fps and the absence of a device error. If it fails, the default-on idle skip (no
  dispatch at all) remains safe and the cadence must be reworked before enabling.
- **Provider inference cost itself is not decomposed further** without GPU timestamping or SDK
  source: the breakdown attributes it to `Counters[0]` full-grid evaluation from the cadence
  and resolution A/B evidence, not from a new hardware counter run.
- **Confidence refresh cadence.** With cadence `N`, the gate can only react to a fresh
  confidence readback on inference frames, so opening after a low-confidence stretch may be
  delayed by up to roughly `N` frames (plus the usual readback lag). The ramp/training clock is
  unaffected. This is a timing change during gate-closed frames only; once the gate is >0 every
  frame is fresh. Whether a shorter cadence (e.g. 4 or 8) gives a better warm-up tradeoff is a
  runtime choice.
- **FPS is not promised.** Even if `nrc_update` falls, earlier low-grid experiments showed
  `nrc_update` can drop 5–7 ms while rendered fps stays flat because of other limiters. The A/B
  must report both GPU pass mean and rendered fps.
