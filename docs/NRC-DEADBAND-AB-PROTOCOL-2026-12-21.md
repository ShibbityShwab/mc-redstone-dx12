# NRC closed-gate deadband: long-warm-up A/B protocol (2026-12-21)

Status: **protocol + offline analyzer only. No runtime GPU measurement was performed for this
document, and the defaults are unchanged.** The shipped configuration still leaves
`DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE` unset/`1` and
`DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE` unset/`0` (exact-zero semantics). The two switches
remain opt-in experiments. Nothing here is a claim that cadence 16 or the 0.02 deadband is a
measured win, is visually safe, or converges.

Scope of this change (new files only, on `swarm/nrc-protocol`):

- `eval/nrc_deadband.py` — stdlib-only planner + offline analyzer (`plan`, `analyze`);
- `eval/tests/test_nrc_deadband.py` — offline synthetic fixtures for pass/fail/inconclusive;
- `eval/scenarios/nrc-deadband-long.json` — the single fixed scenario used by every arm;
- `scripts/nrc-deadband-ab.ps1` — dry-run-by-default serial driver (never invoked with
  `-Execute` by this worker);
- this document.

No default, ABI pin, renderer shader, `radiance_cache.rs`, existing eval library, or existing
script was changed. No client was launched or stopped, and no GPU benchmark was run.

## 1. Why this A/B, and what is still open

`docs/NRC-INFERENCE-COST-2026-12-21.md` identifies full-grid provider inference, not training,
as the dominant part of the ~8–10 ms `nrc_update`. Two opt-in env switches were added:

- `DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE=N` — inside a closed effective gate, full inference
  (and `NrcEmitGrid` / `NrcMetric`) runs only every Nth frame; every training frame still trains;
- `DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE=T` — a raw bridge gate in `(0, T]` is written as an
  exact-zero effective gate (the "deadband"), so cadence skipping applies; `T` is accepted in
  `0..=0.1`, default `0` (exact zero only).

The earlier short runs were not an acceptance test. The Phase 1 forest run had only 123/780
frames exactly closed and `n=0/1` valid training/holdout samples; its 44.65→55.89 fps delta
also moved `path_trace` from 6.35 to 4.59 ms, so it was not an isolated cadence win. The
later 900-frame deadband trial showed declining held-out error and a fast `nrc_update`
(1.28 ms mean) but did not prove training-only convergence to a stable level, did not observe a
gate crossing above 0.02 in that short run, and had no long-run visual/flicker evidence.

The experiment must therefore settle four things, in this order:

1. **Training-only convergence** — on frames where inference/emit/metric are skipped, does the
   provider's TRAINING-only dispatch actually learn? Held-out rolling error must decline and
   settle, with non-zero `n_heldout`, `n_train` and `n_drift`; a frozen or diverging metric is
   a rejection even if timings improve.
2. **Mechanism and gate crossing** — do `provider=`, `cadence=`, `maxGate=`, `gateRaw=`,
   `bridgeGate=`, `inferPass=`, `trainPass=`, `skippedInfer=` match the selected arm before
   the raw gate crosses the threshold, and does C restore the full per-frame inference path
   after `gateRaw > 0.02`?
3. **Visual diff and flicker bound** — is A vs B inside the tiny exact-zero identity tolerance,
   is A vs C inside the bounded-deadband tolerance, and is there no one-frame pop/flicker at
   the cadence boundary? The deadband is explicitly not semantics-preserving: it omits up to
   `0.04 × max_gate` of display-linear pixel value (0.0008 at 0.02, 0.08 %), so a visual bound
   is part of acceptance, not a footnote.
4. **A real measured timing win** — `nrc_update` mean and p50, `gpuFrame` mean and p50, and
   rendered fps must all improve by the thresholds in §6, with geometry matched and GPU timing
   anomaly/drop counters zero. A noisy difference or an fps-only improvement is not a win.

If any of these is missing, `analyze` returns **inconclusive**, never pass. If one is measured
and wrong, it returns **fail**. A clean negative result is useful and must not be turned into a
default change.

## 2. Arms

Four arms, fixed order **A → B → C → D** (D optional/diagnostic). Each arm is one fresh,
serial, exclusive client launch on the same build (same `dllSha256` and `jarSha256`), same
2560×1440 window, same forest pose, same scenario profile, same DLL/jar, all-on path trace and
NRC, AMD FG off (so rendered fps is the measured cadence), LOD off as in the playable all-on
profile, and a stable-settled geometry. Environment variables are read at process start, so
they cannot be changed within one launch; changing them requires a new launch.

| arm | purpose | `..._CADENCE` | `..._MAX_GATE` | `DX12_NRC_FIXED_GATE` |
|---|---|---|---:|---:|
| **A** | control: frozen full-grid inference, exact-zero semantics | unset | unset | unset |
| **B** | exact-zero cadence 16 (any positive raw gate restores full inference) | `16` | `0` | unset |
| **C** | candidate: cadence 16 + deadband `0.02` | `16` | `0.02` | unset |
| **D** | optional diagnostic ceiling: raw gate pinned exact zero | `16` | `0` | `0` |

`DX12_NRC_PATH_BRIDGE=1` is pinned for every arm by the driver. D is **diagnostic only**: it
replaces the real gate/confidence dynamics with a permanently closed gate and is not a
shippable candidate. `analyze` does not require D unless `--require-d` is passed or the
manifest requires it; if D is supplied, its own mechanism/training gates must also pass.

Profile in `eval/scenarios/nrc-deadband-long.json`: pose `[130.65, 66.0, -484.32, -104.10,
38.70]`, time 9000, `render_scale=100`, `hud_native=1`, `upscale_mode=0`,
`upscale_sharpness=100`, `amd_fg=0`, `rt_shadows=1`, `rt_samples=8`, `rt_sun_angle=0.267`,
`rt_shadow_strength=100`, `rt_denoise=1`, `rt_hand_denoise=1`, `rt_hand_denoise_strength=100`,
`rt_nrc=1`, `nrc_res_div=1`, `nrc_gain=100`, `rt_lighting=0`, `rtx_lights=1`, `rtx_sky=1`,
`rtx_reflections=1`, `rt_path_trace=1`, `hdr=1`, `lod_enabled=0`. Do not edit this scenario
between arms.

## 3. Warm-up: 4000 frames, and why 1800 is a coverage ramp

**Recommendation: 4000 warm-up frames per arm; accept 3000–5000; 1800 is not enough to call
the network converged.**

At `nrc_res_div=1` (`2560×1440`, 3,686,400-cell grid), `train_samples=2048`,
`holdout_samples=256`, the training-cell stride schedule is coprime and covers every grid cell
over **1800 training frames**. That same 1800-frame clock is the bridge coverage ramp
(`path_bridge_full_coverage_train_steps`): the ramp reaches 1.0 at 1800. It is
*coverage-complete*, not *convergence-complete*.

- 4000 frames leave **2200 post-ramp frames** for the held-out/rolling error to settle and for
  confidence to rise and cross the 0.02 threshold (or not — that is a result).
- With `epoch=96`, 4000 frames span **≈41.7 hold-out epochs** (3000 → ≈31.25; 5000 → ≈52.1).
- At cadence 16, 1800 closed-gate frames contain **112 cadence inference frames** (multiples of
  16) and **1688 skipped inference frames**; all 1800 frames still train and the ramp is
  unchanged. That count is mechanical, not a measured saving.
- A 1800-frame run ends exactly when coverage finishes and cannot show a post-ramp trend; it
  must be reported as inconclusive for convergence (`min_warmup_frames=3000`).

The bench phase timeout defaults to 45 s, so a 4000-frame warm-up at 2560×1440 would time out.
The driver therefore writes `bench_phase_timeout_sec=300` (the valid maximum) into the
instance's `redstonerender.properties` for the run and restores the original file afterwards.
If you run `bench.ps1` manually, seed that key yourself before launching. Other timing args:
`-GpuTiming -FpsFrames 480 -Samples 5 -SampleStride 30 -StableSettle -SettleK 5
-SettleEpsilon 0 -SettleTimeoutFrames 900 -SettleWallSec 30 -NoBuild -PidScoped`. Scenario
row `warmup: 4000` takes precedence over `-WarmupFrames 900` (the CLI fallback is clamped to
900 and only applies when the scenario row has no positive warmup). `Dx12BenchEntrypoint`
aborts the GPU-timing/FPS window at a fixed 8 s, so the original `-FpsFrames 900` could never
complete at ~80 fps (r8 timed out at 641 frames and set `fpsValid=false`). The driver now uses
480 frames, which fits 8 s at ≥60 fps rendered and still exceeds the timing-sample minimum
(30); the warm-up and training horizon remain 4000 frames.

## 4. Running the protocol

First produce and inspect the plan (this writes nothing and launches nothing):

```powershell
python eval/nrc_deadband.py plan --json
python eval/nrc_deadband.py plan --include-d --json --output bench/nrc-deadband-plan.json
```

`plan` prints, for each arm, the exact environment (set and unset), the exact `bench.ps1`
PowerShell command, tag, expected JSONL/diag/latest.log/capture paths, and the driver commands.
The planner never launches a client or GPU. A per-arm `benchArgList` is included for tools.

Dry-run the driver (the default mode; no client, no writes, no directory creation):

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\nrc-deadband-ab.ps1 -DryRun -RunId ab1
```

Real run — **only inside an owned client/GPU window**, with no build, deploy or other GPU work
between arms:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\nrc-deadband-ab.ps1 -Execute -RunId ab1
# add -IncludeD to run the optional diagnostic ceiling; default is A, B, C only
```

`-Execute` is required for any real launch; `-DryRun` wins if both are given. The driver:

1. asks the Python planner for the arm list, scenario, env and argument vector;
2. saves and restores the NRC experiment env variables and the instance config;
3. writes `bench_phase_timeout_sec=300` for the run (4000 frames exceed the 45 s ceiling);
4. launches A, then B, then C (then D) **serially**, each as a separate `bench.ps1 -Mode matrix
   ... -NoBuild -PidScoped -GpuTiming -StableSettle` launch, clearing the other arm env vars;
5. after each launch, slices the new bytes of `<repo>/dll-diag.log` and copies
   `<instance>/.minecraft/logs/latest.log` into `bench/nrc-deadband/<runId>/arm-<X>/`;
6. writes `results-manifest.json` and runs `analyze`, leaving `report.json` and `report.txt`.

Artifacts per arm: `bench/matrix-<tag>.jsonl`, `bench/matrix-<tag>-<scenarioId>.png` (one still
from the bench capture), and the two harvested logs. The driver does not kill unrelated
clients, build, or deploy; it expects the prebuilt artifacts and the factory instance. It uses
the repo-local `scripts/common.ps1` for Python/instance resolution.

### Temporal flicker capture (required for a pass)

The bench harness saves only one PNG per scenario row. A single still can show a diff bound
but cannot prove that a one-frame correction pop does not occur at cadence boundaries.
`analyze` therefore treats missing temporal evidence as **inconclusive** (`visual.flicker`).
A full pass needs a fixed-pose capture burst for C (and preferably also A and B) covering at
least one multiple-of-16 cadence boundary — for example 32–48 consecutive frames at 2560×1440
around frames `…4016, 4017, …, 4048`, obtained with the existing client-watch/screenshot
machinery while holding the same pose and build. This automation is **not** implemented by
this worker; it remains a runtime step. Pass the burst to the driver with:

```powershell
-FlickerCsv "C=path\c-4016.png;path\c-4017.png;path\c-4018.png;..."
```

or add to a manifest:

```json
"flicker": [{"arm": "C", "frames": ["c-4016.png", "c-4017.png", "c-4018.png"],
             "frameIndices": [4016, 4017, 4018]}]
```

Without `frameIndices` the absolute adjacent-frame bound and one-frame-pop test still run;
the cadence-boundary ratio is then reported as not evaluated. With indices, adjacent pairs
that cross a multiple of 16 (`next // 16 > cur // 16`) are compared with the non-boundary
pairs.

### Manual fallback

If you run each arm by hand, keep the scenario, build, pose, window and flags identical and
follow the plan's per-arm commands. Set `$env:DX12_WORKSPACE` to the repo, ensure
`DX12_NRC_PATH_BRIDGE=1`, clear A's cadence/max-gate/fixed-gate variables, set only B/C/D's
variables from the table in §2, and record each arm's stdout JSONL path. Then analyze by
pointing at the artifacts:

```powershell
python eval/nrc_deadband.py analyze --manifest bench\nrc-deadband\ab1\results-manifest.json --output bench\nrc-deadband\ab1\report.json
# or paths only:
python eval/nrc_deadband.py analyze --bench A=bench\matrix-....jsonl --log A=... --capture A=... ...
```

The driver does not update baselines and does not run the report script's `-UpdateBaseline`.

## 5. Evidence formats and parsing

All parsing is read-only and stdlib-only. The parser was validated against the committed
`dll-diag.log` line shapes in `renderer/crates/ffx/src/radiance_cache.rs` and the Java
`nrc diag:` line in `Dx12RtShadowDriver.java`.

### 5.1 Rust periodic frame / provider evidence (`dll-diag.log`)

```text
[dx12-nrc-gi] frame 1560: 2560x1440 grid=2560x1440 (3686400) inference~3686400 train=2048 reset=0
  lr=0.002000 provider='0.9.0' frames=1560 bridgeGate=0.0005 targets=full-grid calib=0 predCopy=0
  guides=path-primary
```

When cadence > 1, max gate > 0, or any closed-gate inference skip occurred, the suffix is:

```text
 provider=train-only cadence=16 maxGate=0.0200 gateRaw=0.0064 inferPass=4 trainPass=60
 skippedInfer=56 skippedIdle=0
```

`bridgeGate` is the **effective** gate (`Misc5.z` after deadband); `gateRaw` is the pre-deadband
ramp×confidence. The unquoted `provider=` suffix is one of `infer+train`, `infer-only`,
`train-only`, `skip`; `provider='0.9.0'` earlier on the line is the provider version, not the
mode. The default control arm A normally prints no suffix (no cadence,
no threshold, no skip), so for A the analyzer expects no provider counters and only checks
that no cadence/threshold/skip is active. B/C/D must carry the full suffix; a missing field is
**inconclusive**, never silently ignored.

### 5.2 Rust metric evidence (`dll-diag.log`, every 10 frames)

```text
[dx12-nrc-gi] metric f=frame=1540 counters=3688690/2037 canary=0x00C0FFEE grid=3686400
  metric[held relL1=1.3449 roll=0.9777 n=253 train relL1=1.3801 n=2037] lr=0.002000 resets=11
  | gi ratio=3.1933 ...
```

This carries `rel_l1_heldout`, `rel_l1_heldout_rolling`, `n_heldout`, `rel_l1_train`, `n_train`,
`resets`, counters and canary. **It does not print `n_drift`.**

### 5.3 Java diagnostic (`latest.log`, every 10 s, System.err)

```text
[dx12-nrc] nrc diag: counters=3688690/2037 canary=0xc0ffee | heldout relL1=1.3449 absL1=...
  meanTarget=... n=253 | train relL1=1.3801 n=2037 roll=... lr=0.002000 resets=11 drift=... n=30
  | GI ratio=... | frames=...
```

This is the **only** current source of `rel_drift_heldout` (`drift=`) and `n_drift` (the `n=` after
`drift=`), and it carries no frame number. It is emitted only about every 10 s, so a 4000-frame
run at 40–70 fps yields roughly 8–15 such lines; some initial lines are all-zero pre-live
readbacks and are excluded. The analyzer therefore:

- uses the dense native `metric f=` series (every 10 frames) for the convergence trend when it
  is available, falling back to the Java series if only `latest.log` exists;
- uses the Java diag series as the supplementary drift/training-validity evidence, requiring
  at least two valid readbacks with non-zero `n_drift`, `n_train` and `n_heldout` and at least
  one in the late half;
- checks non-finite values and stale readbacks on both sources;
- requires `min_metric_samples=4` per selected trend series; fewer is inconclusive.

Structured `n_drift=`/`n_heldout=`/`n_train=`/`rel_l1_heldout=` fields, if a future logger adds
them, are also parsed. If neither source carries `n_drift`, training is **inconclusive** —
absence of drift evidence is not treated as success.

### 5.4 Bench JSONL (`matrix-<tag>.jsonl`)

The analyzer reads `harness/1` rows by scenario `id` (`nrc-deadband-long-forest` by default).
It uses `build.{dllSha256,jarSha256,adapter}`, `effectiveConfig`, `poseRequested`, `camPose`,
`yaw`, `pitch`, `warmupFrames`, `sampleCount`, `sampleStride`, `settle`, `scene`, `rt`,
`gpuPassMs.nrc_update`, `gpuFrameMs`, `gpuTiming*`, `fpsRendered`, `fpsValid`, `windowFocused`,
`warnings`, `capture.png`. One row per arm is expected; if a file has multiple rows, set
`rowIndex` in the manifest or give a path containing one matching row. `reportTag` is ignored.

## 6. Analyzer semantics and acceptance thresholds

Run:

```powershell
python eval/nrc_deadband.py analyze --manifest <manifest.json> --json --output <report.json>
```

Exit codes: **0 = pass, 1 = fail, 2 = inconclusive, 3 = input/usage error**. The report JSON is
`redstone.nrc-deadband.report/1` with `verdict`, `summary`, `gates[]` (each `id`, `status`,
`detail`, `evidence`), gate counts, failed/inconclusive gate ids, per-arm summaries/timings,
visual measurements, and the thresholds used. Verdict precedence: **fail > inconclusive >
pass**. A gate with missing files/fields/readbacks is inconclusive; a measured mismatch is
fail. `runtimeMeasurementPerformed` is always `false` in this offline report.

Defaults below can be overridden in a manifest `thresholds` object (only known keys; finite
numbers). Overriding thresholds in an ad-hoc run should be reported explicitly; the protocol
acceptance is the defaults.

### 6.1 Comparability, protocol and geometry

| gate | rule |
|---|---|
| `comparability.arms` | required bench rows exist (A, B, C; D optional unless required) |
| `comparability.build` | same `dllSha256`, `jarSha256`, adapter on every required arm; missing → inconclusive, difference → fail |
| `comparability.pose_profile` | same scenario id, serialized `effectiveConfig`, `poseRequested`, `camPose`, `yaw`, `pitch`, `warmupFrames`, `sampleCount`, `sampleStride`; missing → inconclusive, difference → fail. `warmupFrames < 3000` → inconclusive |
| `geometry.match` | identical `scene.atCapture.{sections,built,tris,tlas}` across arms; `captureDelta` and `sampleDelta` `sections/built/tris == 0` and `tlasChanged == false`; mismatch/non-zero → fail, missing → inconclusive |
| `protocol.settle` | `settle.mode == "stable"`, `settled == true`, `timedOut == false` on every arm; `built`-count settle is inconclusive because quiescence is not proven; a timeout is fail |

### 6.2 Mechanism counters (per arm)

For B/C/D, every frame evidence line must have the full provider suffix and:

- `cadence` equals 16; `maxGate` equals 0.02 (C) or 0 (B/D) within print precision 5e-5;
- `guides=path-primary`; `skippedIdle == 0`; `trainPass == frames` (training every frame);
  `inferPass + skippedInfer == frames`;
- **deadband-closed** means `gateRaw <= maxGate` (inclusive at 0.02). Then effective
  `bridgeGate` must be 0, `targets=sampled-only` (unless `reset=1`), and a non-cadence line
  must be `provider=train-only` (unless `reset=1`);
- **open** means `gateRaw > maxGate`. Then `bridgeGate` must equal `gateRaw` within print
  rounding (≤1.1e-4), `targets=full-grid`, and `provider=infer+train`;
- D additionally requires `gateRaw == 0` on every line;
- A (control) has no suffix; it must show no `cadence` other than absent/1, no `maxGate > 0`,
  no `skippedInfer > 0`, no `train-only`/`skip` provider mode, and `guides=path-primary`.

**Gate crossing.** For C, the crossing is the first open evidence line after ≥1 closed line.
At least two consecutive open evidence lines must be sampled; otherwise the restore path is
not sampled twice and the gate is inconclusive. If the live gate later falls back below 0.02,
that later closed line is still validated as a deadband line; the crossing is not invalidated.
No crossing observed → inconclusive. Every open line anywhere is independently required to be
`infer+train`/`full-grid`/`bridgeGate==gateRaw`. B only needs at least one exact-zero line and,
if positive lines occur, the same per-line open checks; D must never open.

**Interval deltas.** Counter deltas between 60-frame evidence lines are validated as bounds:
`trainPass` delta equals `frames` delta; `0 ≤ inferPass delta ≤ frames delta`; `skippedInfer`
delta equals `frames delta − inferPass delta`; `inferPass` delta is at least the number of
multiples of 16 in the frame interval (`floor(frame_b/16) − floor(frame_a/16)`). The analyzer
does **not** claim `inferPass delta == frames delta` for an open interval: the raw gate can
move between printed lines, and real 60-frame evidence shows occasional skipped frames after
an open checkpoint. The sound per-line checks above, plus the crossing requirement, are what
is proven. A dedicated per-frame counter trace would be needed to strengthen this.

### 6.3 Training-only convergence (per arm)

Training is gated on A, B, C (and D if required/present). A failure means the provider's
TRAINING-only path did not demonstrably learn, or the baseline is unhealthy.

- non-finite error values → fail;
- duplicate/out-of-order native metric frames, or ≥3 consecutive identical metric
  fingerprints while counters/frames advance → fail ("stale readback");
- `rel_l1_heldout` and `rel_l1_heldout_rolling` median in the late third vs the early third:
  both must decline by at least **10 %** relative; a non-decline is fail
  ("non-convergence") and a smaller decline is fail;
- late-third held-out error must not rise more than **25 %** across the tail (linear slope
  over the late third relative to late median) → otherwise fail;
- `rel_l1_train` late/early median must be **≤ 1.10**; divergence is fail;
- late Java diag readbacks must show non-zero `n_heldout`, `n_train`, `n_drift` (medians and at
  least two valid samples with at least one in the late half); missing/zero counts are
  **inconclusive**, not pass.

### 6.4 Timing

Per-arm evidence gate (`timing.<arm>.evidence`) requires:

- `gpuTimingEnabled == true`; `gpuTiming.nativeEnabled == true`; valid `frequencyHz > 0`;
- `gpuTiming.anomalies == 0` and `droppedNoSlot == droppedOverflow == droppedAbandoned ==
  droppedEmpty == 0`; any non-zero is **fail**; missing counters → inconclusive;
- `gpuFrameMs.count >= 30` and `gpuPassMs.nrc_update.count >= 30`; `gpuTiming.windowFrames >= 30`;
  mean/p50 positive; `nrc_update` mean must not exceed `gpuFrame` mean (label/stale guard);
- `fpsValid == true`, `windowFocused == true`, `fpsRendered > 0`, `warnings == []`; invalid
  window/fps → inconclusive; non-empty warnings → fail.

`reportDropped` is the 2048-entry timing-report ring rolling over, not a GPU drop: it is
reported for diagnostics and **does not gate** (the real example had `reportDropped=7` with
zero anomalies/drops). `pending` is also informational.

**No-regression** (`timing.no_regression`): for every required experimental arm, `nrc_update`
mean and `gpuFrame` mean may not regress by more than **5 %** vs A, and rendered fps may not
fall by more than 5 %.

**Candidate C vs A timing win** (`timing.candidate_C_gain`) requires all of:

| metric | required reduction/gain vs A |
|---|---:|
| `nrc_update` mean | ≥ **25 %** reduction |
| `nrc_update` p50 | ≥ **25 %** reduction |
| `gpuFrame` mean | ≥ **3 %** reduction |
| `gpuFrame` p50 | ≥ **2 %** reduction |
| rendered fps (`fpsRendered`, else `fps`) | ≥ **3 %** gain |

Missing any measurement → inconclusive; measured but below threshold (including "within
noise") → fail. B's and D's timing wins are reported as informational (`timing.arm_B_*`,
`timing.arm_D_*`), not required, but their no-regression checks still apply. This is a
practical-effect gate on aggregated harness statistics, not a significance test; the row does
not carry per-frame samples for a paired test. For a production claim, repeat the serial A/B/C
sequence at least three times and report the spread.

### 6.5 Visual diff bounds

All PNG comparisons decode 8-bit non-interlaced RGB/RGBA/gray with a stdlib PNG decoder in
`nrc_deadband.py`, compare channel values `0..255`, and report mean absolute channel diff
(`mean_abs_8bit`), max channel diff (`max_abs_8bit`), and fraction of channel samples differing
by more than 2 (`fraction_over_2`). Missing or unreadable captures → inconclusive; dimension
mismatch → fail.

| pair | gate | mean abs limit | max abs limit | fraction >2 limit |
|---|---|---:|---:|---:|
| A vs B | `visual.A_B_identity` | 0.5/255 | 4/255 | 0.5 % |
| A vs C | `visual.A_C_deadband` | `max(0.04 × 0.02 × 255, 0.5) = 0.5`/255 | `max(0.04 × 0.02 × 255, 4) = 4`/255 | 0.5 % |

The theoretical omitted-correction bound is `0.04 × max_gate` of display-linear value:
`0.0008` = 0.08 % at `max_gate=0.02`; at `gateRaw=0.0064` it is 0.000256 = 0.0256 %. The
analyzer's A/C thresholds add a 8-bit quantisation / paired-frame noise envelope (`0.5/255`
and `4/255`) on top of the theoretical 0.204-code-unit mean. **The PNG is display-encoded and
the comparison is in encoded channel units, not linear light; passing this gate is a visual
regression bound, not a colorimetric proof of the linear bound.** The omitted correction is
only bounded this way while the raw gate stays at or below 0.02; after a crossing C restores
the full correction and A/C should become equivalent again.

**Flicker** (`visual.flicker.<arm>`): each burst must have at least 3 frames. With adjacent
frame mean absolute diffs `d_i` in 8-bit units:

- every adjacent pair: `mean_abs_8bit ≤ 1.0` (`flicker_max_adjacent_mean_8bit`);
- one-frame pop: for an interior frame `i`, if both `d_{i-1}` and `d_i ≥ 0.5`
  (`pop_min_mean_8bit`) and the skip diff `i-1 → i+1` is `≤ 0.5 × min(d_{i-1}, d_i)` with
  `skip + 0.25 < min(...)`, the gate fails;
- if `frameIndices` are supplied: mean of cadence-crossing pairs (`next // 16 > cur // 16`)
  must be `≤ max(1.0, 2.0 × non-boundary pair mean)`
  (`flicker_cadence_ratio`). Without indices this ratio is reported as not evaluated, but the
  absolute adjacent bound and pop test still run.

No flicker burst supplied → `visual.flicker` inconclusive → overall verdict cannot be pass.
Bursts for A and B are optional; a C burst is the minimum timing-boundary evidence. A/B
still checks, when provided, must also be clean.

### 6.6 Visual evidence caveats

- The bench's single PNG per arm is captured after the scenario's sampling; it is one still,
  not a frame-matched pair across launches. A/B and A/C stills are therefore subject to
  Monte-Carlo/path-trace differences between launches; the identity/deadband thresholds are
  deliberately tiny, so a clean pass is strong evidence and a fail should be investigated
  (frame mismatch, scene drift, capture path) rather than waved through.
- Flicker capture automation is not provided. Acquire the burst in the runtime window
  described in §4 and add it to the manifest or `-FlickerCsv`.

## 7. Manifest schema

```json
{
  "schema": "redstone.nrc-deadband.results/1",
  "scenarioId": "nrc-deadband-long-forest",
  "requiredArms": ["A", "B", "C"],
  "arms": {
    "A": {"bench": "bench/matrix-...-A.jsonl", "logs": ["...dll-diag.log", "...latest.log"]},
    "B": {"bench": "...", "logs": ["...", "..."]},
    "C": {"bench": "...", "logs": ["...", "..."], "capture": "optional override"}
  },
  "captures": {"A": "arm-A.png", "B": "arm-B.png", "C": "arm-C.png"},
  "flicker": [{"arm": "C", "frames": ["c1.png", "c2.png", "c3.png"], "frameIndices": [4016, 4017, 4018]}],
  "thresholds": {"min_nrc_mean_reduction": 0.25}
}
```

`manifest` is optional if `--bench/--log/--capture/--frames` are supplied on the command line.
`--frames ARM=PATH` is repeatable and appends to that arm's flicker burst (no frame indices).
`--require-d` adds D to `requiredArms`. Logs are deduplicated by resolved path.

## 8. Tests and commands run for this deliverable

All offline, stdlib only, synthetic fixtures; no client/GPU/DLL/jar was launched:

```text
python -m unittest eval.tests.test_nrc_deadband -v
   Ran 38 tests ... OK

python -m unittest discover -s eval/tests -q
   (existing eval tests + the new tests; see completion report)

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\nrc-deadband-ab.ps1 -DryRun -RunId dryrun-test
   exit 0, prints the A/B/C serial plan; no launch, no config write, no directory created
```

Fixture coverage includes: valid pass (A/B/C and with optional D); geometry mismatch; non-zero
captureDelta; build/pose mismatch; missing counters; missing logs/captures/flicker; stale
metric readbacks (identical Java diag, duplicate native frames); non-convergence; diverging
training; missing drift evidence; zero training counts; short warm-up; built-count settle;
GPU anomaly/drop counters; swapped/stale timing labels; low timing sample count; no timing win;
candidate regression; A/B identity over bound; A/C deadband over bound; flicker over bound;
one-frame pop; post-crossing provider mismatch; bad effective gate inside deadband; closed
non-cadence inference; B exact-zero before/after positive gate; C crossing; no crossing →
inconclusive; CLI exit codes 0/1/2; paths-only CLI mode; plan arms/env/warmup/no-launch.

## 9. Exact next GPU steps

1. **Owner/window preparation.** Obtain the client/GPU window; ensure the factory instance and
   prebuilt DLL/jar are present and no other GPU benchmark is running. Record the build hashes
   from the bench rows; do not rebuild/redeploy between arms. The flags stay unset in the
   shipped configuration. This worker did not touch the client.
2. **Inspect the plan.** `python eval/nrc_deadband.py plan --include-d --json` (or without
   `--include-d` for the minimum three-arm test). Confirm scenario, profile, pose, 4000-frame
   warmup, tags and paths. The plan launches nothing.
3. **Dry-run the driver.** `powershell.exe -NoProfile -ExecutionPolicy Bypass -File
   scripts\nrc-deadband-ab.ps1 -DryRun -RunId ab1`. Confirm A, B, C (and optional D) are
   serial and the env matches §2; no write occurs.
4. **Execute A → B → C (optionally D).** With the window owned:
   `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\nrc-deadband-ab.ps1
   -Execute -RunId ab1` (`-IncludeD` for D). Each arm must be a fresh exclusive launch; the
   driver restores config/env afterwards. A failed/timed-out arm stops the sequence; fix the
   cause and restart from A, never splice arms from different builds/scenarios.
5. **Capture the temporal burst.** While the same build/pose is live (or in a dedicated
   follow-up run with the same C env), capture ≥3 consecutive fixed-pose frames — preferably
   32–48 — straddling a multiple of 16 at 2560×1440. Add via `-FlickerCsv` or manifest
   `flicker` with `frameIndices`. Without it the analyzer must say inconclusive.
6. **Analyze and record.** `python eval/nrc_deadband.py analyze --manifest
   bench\nrc-deadband\ab1\results-manifest.json --json --output bench\nrc-deadband\ab1\report.json`.
   Record verdict, exit code, gate details, the timings and the visual numbers. A pass means
   every threshold in §6 was met on this evidence; it does not by itself change a default.
7. **If pass, repeat before claiming a win.** Run the serial sequence at least three times
   (fresh windows/warm-ups) and compare `nrc_update` mean/p50, `gpuFrame` mean/p50, fps, held-out
   error, crossing frame and visual diffs across repeats. If any repeat fails a gate, report
   it. Any default change remains an owner gate; these switches stay opt-in and exact-zero by
   default in this change.
8. **If fail/inconclusive, do not flip defaults.** Address the specific gate: geometry/build
   mismatch → fix the harness setup; missing counters/logs/drift → harvest the right sink
   (`dll-diag.log` vs `latest.log`) and fix capture; stale readback → investigate provider
   diag; non-convergence → reject cadence/deadband regardless of timings; visual over-bound or
   pop → reject or reduce threshold/gain with new evidence; no timing win → no adoption.

## 10. Not done / residual risk

- **No runtime measurement of any arm.** Every number in the analyzer's passing tests is
  synthetic; the real-world questions in §1 remain open until the GPU steps above run.
- **No default change.** Both switches remain opt-in; A's documented default path and
  exact-zero semantics are untouched.
- **Sparse evidence.** Frame/provider lines print at scene start/end and every 60 frames;
  metric lines every 10 frames; Java diag only every 10 s. Interval inference counts are
  bounds, and a per-frame counter trace would be needed to prove "every frame" strictly.
- **n_drift availability.** Only the Java `nrc diag:` line in `latest.log` prints it today;
  if the driver's latest.log copy is missing or the line cadence yields fewer than two valid
  readbacks, training is inconclusive by design.
- **Visual comparison is display-encoded PNG channel math**, not a linear-light or perceptual
  proof; the theoretical 0.0008 bound is shown separately and the thresholds include an
  8-bit/paired-frame envelope. A/B/A-C single stills can also fail due to launch differences;
  investigate rather than weaken thresholds silently.
- **Flicker burst acquisition is manual/not automated here**; without it a pass is impossible.
- **Timing evidence is aggregate harness statistics** (480-row window; mean/p50/p95/max),
  not a paired per-frame test with confidence intervals. The 25 %/3 % gates are practical
  effect thresholds; repeats are recommended before a production claim. `reportDropped` may
  be non-zero on long runs and is explicitly not a drop/anomaly gate.
- **Driver `-Execute` was not exercised** in this worker (dry-run only); its config write,
  log slicing, bench invocation and analyzer call are untested against a live client and are
  the first thing to validate in the owned GPU window. It relies on the existing
  `bench.ps1 -PidScoped` client lifecycle and on being run from the intended checkout.
- **Phase timeout dependence.** A 4000-frame warm-up requires `bench_phase_timeout_sec=300`;
  the driver seeds and restores it, but manual runs must do the same or the warm-up phase
  times out. The driver's restore path is best-effort if the process is killed mid-run.
- **Bench report script** may still run its usual baseline report after each arm; it is
  read-only and does not update the baseline unless `-UpdateBaseline` is passed (the driver
  never passes it).

## r8 execution result (2026-12-21, after driver/analyzer fixes)

`-Execute -RunId r8 -TimeoutSec 1800` was exercised live with A/B/C. Driver/analyzer bugs found
and fixed: `--manifest` CLI mismatch (positional manifest), startup frame lines parsed as
mechanism evidence, and the scenario's unknown `hdr` profile key. Report:
`docs/NRC-DEADBAND-LONG-RUN-20261221.md` + `docs/evidence/nrc-deadband-long-r8-20261221/`.
**Verdict FAIL (6 pass, 13 fail, 1 inconclusive).** Candidate C mechanism passed (cadence16,
maxGate0.02, crossing frame660) but raw NRC mean reduction was only 5.84% (p50 −2.0%) with
invalid timing evidence (scene streaming warnings, fps window timeout), B closed-gate target
mismatch, non-converged/non-finite training metrics, jar hash mismatch from per-launch
repacking, and no flicker burst. Do not promote defaults from this run.
