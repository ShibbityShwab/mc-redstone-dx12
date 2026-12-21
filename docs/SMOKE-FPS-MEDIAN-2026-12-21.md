# Factory smoke fps: same-build median measurement (2026-12-21)

## Purpose

The factory smoke gate used one 75-frame fps window after a 120-frame warm-up. On this
host the same DLL/config/profile produced 31.8-190.9 fps across launches (and roughly
50-119 fps within one launch), so a single window was not a stable regression signal.
The committed baseline is also old/profile-mismatched. This change fixes the **measurement**
only. It does not refresh `bench/baseline-matrix.jsonl`, change `factory/policy.json`,
change tolerance values, or edit renderer/Java sources.

See `docs/evidence/SMOKE-FPS-DIAGNOSIS-2026-12-21.md` for the original diagnosis.

## What the smoke tier now does

`python factory/cli.py run start --tier smoke` still calls `scripts/check.ps1 -Fast`, with
the same PID-scoped factory instance, world/save/watch/DRED guards and 15% fps tolerance.
The fps path inside `check.ps1` is now:

1. Build once (unless `-SkipBuild`), so every launch uses the same built payload.
2. Use `bench/scenarios/smoke-fps.json` for the default `-Fast` scenario. It has the same
   smoke pose/time/profile as `smoke.json`, but deliberately omits per-row `warmup` and
   `samples` so the bench profile knobs apply. (`smoke.json` keeps its short 120-frame
   per-row warm-up; it remains available for quick direct smoke runs.)
3. Launch `scripts/bench.ps1` **3 times by default** (`-SmokeFpsRepeats 3`; allowed 3..9)
   with distinct tags `<Tag>-r1`, `<Tag>-r2`, `<Tag>-r3` and:
   * `-WarmupFrames 600`
   * `-FpsFrames 600` (600-frame window; guaranteed >=2.5 s at the 240 fps cap and
     >=5 s at the shipped 120 cap, plus a recorded >=2 s validation floor)
   * `-MaxFps 240`
   * `-Samples 5 -SampleStride 14` (bench defaults, unchanged)
   * `-NoBuild`, and the existing instance/PID-scoped/client-state arguments.
4. Append each launch's unchanged row to `bench/matrix-<launch-tag>.jsonl`.
5. Aggregate the launches through the pure functions in `scripts/smoke-fps-lib.ps1`:
   * median fps is the gate value (even counts average the two middle values);
   * min, max, range and spread (`range / median * 100`) are recorded;
   * median of each launch's `frameTimesMs.p50` is recorded;
   * every launch's focus object and `maxFps` cap are recorded;
   * all launches must have `fpsValid=true`, one `smoke` row, warm-up >=600 frames,
     wall seconds >=2 and measured frames >=600;
   * all launches must have the same DLL SHA-256, jar name and effective profile.
     Per-launch jar SHA-256 is recorded but is not required to match: `deploy -SkipBuild`
     repackages the jar on every bench launch, so its zip hash legitimately changes while
     the DLL and effective config stay fixed.
6. Print one row per launch plus `SMOKE FPS MEDIAN ...`, then run the existing numeric
   gate against the same committed baseline row (`t-09000`) and 15% tolerance. Mask
   gates use the first launch's mask fields as before. The median is held in memory and
   is **never written to the baseline**.
7. Write `bench/matrix-<Tag>.fps-summary.json` with all samples, focus objects, spread,
   identity fields, validity errors and baseline delta. No-regression log-line checks
   read the channels from the final launch, as before.

`-KeepClient` is passed only to the final launch when repeats are enabled, so earlier
launches stop through the normal PID-scoped path and the final client remains in-world.

`scripts/bench.ps1` gained `-WarmupFrames`, `-FpsFrames`, `-Samples` and
`-SampleStride`. They write `bench_warmup`, `bench_frames`, `bench_samples` and
`bench_sample_stride`; ranges mirror Java's clamps and are rejected loudly if invalid.
Scenario-row `warmup`/`samples` values still take precedence, which is why the new
`smoke-fps.json` omits them.

## Output to read

Example console shape (numbers are illustrative):

```text
== smoke fps measurement (3 launch(es), same build/profile) ==
configured: warmup=600f window=600f minWindow=2s maxFps=240 baseline=118.8 tolerance=15.0%
  launch 1/3 tag=factory-smoke-RUN-...-r1 fps=81.2 p50=12.30ms seconds=7.39 frames=600 warmup=600 focus=False/allFrames=False maxFps=240
  launch 2/3 tag=factory-smoke-RUN-...-r2 fps=76.4 p50=13.10ms seconds=7.85 frames=600 warmup=600 focus=True/allFrames=True maxFps=240
  launch 3/3 tag=factory-smoke-RUN-...-r3 fps=44.0 p50=22.70ms seconds=13.64 frames=600 warmup=600 focus=False/allFrames=False maxFps=240
  SMOKE FPS MEDIAN 76.4 fps | min=44.0 max=81.2 range=37.2 spread=48.7% (range/median) | p50 median=13.10 ms | delta=-35.7%
smoke fps summary: ...\bench\matrix-factory-smoke-RUN-....fps-summary.json
```

Artifacts:

* `bench/matrix-<Tag>-rN.jsonl`: raw per-launch rows, including `windowFocus`,
  `frameTimesMs`, `seconds`, `fps`, `build`, `effectiveConfig` and masks.
* `bench/matrix-<Tag>.fps-summary.json`: aggregate and validation record.

## Commands

Factory smoke tier (does not refresh a baseline):

```powershell
python factory\cli.py run start --tier smoke --json
python factory\cli.py run wait --id <RUN-ID> --json
python factory\cli.py run report --id <RUN-ID> --json
```

Direct equivalent, with the same factory safety flags the CLI passes:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -Fast `
  -SmokeFpsRepeats 3 -InstanceId DX12-26.4-factory -PidScoped `
  -ClientStateFile bench\check-client-state.json
```

Five launches instead of the default three:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -Fast -SmokeFpsRepeats 5
```

Plan-only validation (no build, client, GPU work or writes):

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -Fast -DryRun
```

CPU-only tests:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\smoke-fps-lib.tests.ps1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -SelfTest
python -m unittest discover -s factory\tests -p test_cli.py -k SmokeFpsMedian -v
```

## Expected gate behavior / non-goals

* The old committed baseline is still compared; it is not silently updated. Until the
  owner approves a same-profile/same-settings baseline re-record, the smoke tier can
  still fail on the fps delta (or on a positive delta above tolerance). That failure is
  now based on a same-build median and reports spread and all raw samples.
* Spread is reported, not gated (a new hard threshold would turn host variance into a
  deterministic failure). The validity checks (repeat count, window length, warm-up,
  same DLL/profile, focus fields) are hard failures.
* The window is still frame-count-bounded in Java (no Java/renderer source edit was in
  scope); the 600-frame floor plus maxFps=240 makes it wall-clock >=2.5 s, and the
  aggregator rejects any launch that records <2 s or <600 measured frames.
* Factory integration also calls `check.ps1 -Fast`; it therefore gets the same 3-launch
  median measurement. Its watchdog allows 45 minutes and its check timeout is 2400 s.
* A future owner-approved baseline re-record must use the same 600-frame warm-up/window
  and maxFps=240 settings, or the comparison is not like-for-like.

## Residual risks

* Startup/chunk state may still differ between launches; the longer warm-up and median
  reduce but cannot eliminate host scheduling/frame-pacing variance.
* No client/GPU run was performed by this change, by design. The client-lane acceptance
  is the exact smoke command above when a client window is available.
* Jar SHA-256 differs per `deploy -SkipBuild` repackage; same-build validation uses the
  product DLL hash, jar name and effective config. If jar content changed without
  changing the DLL or jar name, the per-launch jar hashes are still recorded for audit
  but are not a hard equality check.
