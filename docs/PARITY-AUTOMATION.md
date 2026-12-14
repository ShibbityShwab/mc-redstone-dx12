# C++/Rust parity automation

`scripts/parity-gate.ps1` is the sequential, repeatable runner for the W6 parity
gate. It deploys and runs the frozen C++ oracle and the Rust renderer through
`scripts/bench.ps1` in the factory PID-scoped lane, compares the present-surface
captures with `renderer/tools/parity_compare.py`, and writes JSON evidence,
captures and a cleanup record.

`renderer/docs/PARITY.md` remains the parity procedure and the source of the
recorded numbers. This document is the automation reference.

## Command

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1
```

Defaults: all four cases, `DX12-26.4-factory` (resolved from the factory CLI and
passed explicitly as `-InstanceId`), `native\out\dx12_mc.dll`,
`renderer\out\dx12_mc.dll`, evidence under
`factory\evidence\parity\<runId>\`. The execution policy on this machine is
Restricted, hence the `powershell.exe -File` form (AGENTS.md §4).

Gate cases only (skip the informational dynamic case):

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1 -Cases static,allon,hdrfg
```

Plan validation without acquiring a lease or launching anything:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1 -DryRun
```

`-Cases` is a single comma/semicolon-separated string on purpose: `-File` binds a
comma list as one argument, not as a `string[]`.

## Cases and thresholds

All captures are top-down present-surface dumps taken by the harness after its
sample series; both builds use the same pose, world time and scenario id.

| Case | Scenario | Profile (bench `-Overrides`) | Gate |
|---|---|---|---|
| `core-static` | `bench/scenarios/parity-static.json` | `amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0` | wall ROI PSNR >= 50 dB, MAE <= 0.002 |
| `allon-static` | `parity-static.json` | `amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1` | wall ROI PSNR >= 50 dB, MAE <= 0.002 |
| `hdrfg-static` | `parity-static.json` | `amd_fg=1;hdr=2;render_scale=100;hud_native=1;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1` | wall ROI PSNR >= 49 dB, MAE <= 0.002 |
| `allon-dynamic` | `parity-dynamic-long.json` | same as `allon-static` | informational (animated sky/water) |

Notes:

- `render_scale=100` is FSR 4 Native AA at 1:1. These are the overrides behind
  the 2026-12-14 evidence in `renderer/docs/PARITY.md` (50.30 dB all-on wall,
  49.59-49.82 dB HDR/FG wall), not the playable `render_scale=67` profile.
- The HDR/FG case uses `hdr=2` (force HDR10/PQ) and `amd_fg=1`. The 49 dB
  threshold accounts for the small deterministic PQ/FG frame-selection delta;
  the outlier rate is still expected to be near 0%.
- One client launch per case per build (8 total for the default set): the
  swapchain format is fixed at surface creation, so the HDR/FG state cannot be
  changed inside a launch. Runs are strictly sequential; fps is recorded for
  information but is not a gate.
- The dynamic case is informational by design (`parity_compare --mode dynamic`
  always exits 0). It still goes through the same settle proof, so a dynamic
  capture that never quiesces makes the run partial rather than silently green.
  This runner is the **single-capture** automation path. The separate
  `parity_repro.py` A/A tool has the `dynamic-masked` regression gate on the
  cloud+4px-halo/foliage/HUD-excluded dynamic pose; it needs 3+ captures per
  side and is not wired into this script
  (`renderer/docs/PARITY-REPRO.md` section 5).

## Stable settle (required by this gate)

Every bench launch is invoked with `-StableSettle` (and no per-scenario settle
keys are added, so the committed scenarios stay default-compatible). Bench's own
default remains the legacy `built` contract; this runner opts in explicitly.
`-StableSettle` makes the harness wait until the RT scene counters the bench can
see (sections/built/tris/TLAS plus the Java RT upload counters) stop moving for
`settleChecks` consecutive checks, bounded by frames and wall time, and record
the proof on the row in `settle` and the sampling/capture boundary counters in
`scene`.

A capture is parity evidence only when **both** builds record:

```text
settle.mode      == "stable"   (the switch actually reached the harness)
settle.settled   == true
settle.timedOut  == false
```

The runner enforces all three. If `settle.mode` is `built`/missing, if
`settle.settled` is false, or if `settle.timedOut` is true, the case is reported
`[INVALID]`, `measurementValid=false`, and the whole run ends `PARTIAL` (exit 4):
**parity is not claimed**, even when the PSNR/MAE numbers would have passed. The
exact reason (timeout frame/wall budget, last-window delta, missing proof) is
printed and stored in `manifest.json`.

The manifest records, per case and per build:

```text
cases[].runs.cpp.settle.settled       -> true/false
cases[].runs.cpp.settle.timedOut      -> true/false
cases[].runs.cpp.scene.captureDelta   -> counter movement sample-end -> capture
cases[].runs.cpp.scene.sampleDelta    -> counter movement first -> last sample
cases[].settle.valid / .issues        -> per-case proof verdict
settleInvalid                         -> every unproven case/build in the run
```

`settle` also carries `mode`, `k`, `checkFrames`, `epsilon`, `timeoutFrames`,
`wallSec`, `frames`, `checks`, `elapsedMs`, `stableWindowFrames`,
`windowDelta`, `sampleDelta`, `captureDeltaClean` and `valid`. A moved
`scene.captureDelta` is recorded and reported (`captureDelta=moved`); it does not
by itself fail the gate, but it means the captured PNG is not provably the
sampled scene state, so treat the row with suspicion. A move in
`scene.sampleDelta` is shown the same way.

## Safety model

1. **Read-only preflight.** The runner refuses before touching anything when:
   the user hold is set, an unowned/other-instance client or launcher is
   running, a non-stale client lease is held by another owner, the factory
   instance is not provisioned, or `-InstanceId` is not the factory instance.
   The user instance (`DX12-26.4`) is never a target.
2. **Client lease.** Lease acquisition and release go through
   `python factory/cli.py lease acquire|release --kind client`. A background
   heartbeat renews it every 15 s while this process is alive. This matters:
   the factory marks a lease stale 30 s after its heartbeat stops, and a
   CLI-acquired lease records the short-lived CLI PID, so without the heartbeat
   a long bench run would become steal-able. The runner also re-checks the lease
   before every launch; if it moved to another owner, it aborts, does not stop
   the (possibly no-longer-ours) client state file, restores config and exits.
3. **PID-scoped client.** Launch and stop go through
   `scripts/factory-client.ps1` with the factory CLI's state file
   (`factory\tmp\client-DX12-26.4-factory.json`). Only state-recorded PIDs whose
   identity still matches are stopped; an unowned process is reported, never
   killed.
4. **Config restore.** Before the first launch, `redstonerender.properties`,
   the legacy `gl4dx12.properties` and `options.txt` are copied byte-for-byte
   under `config-snapshot/`. In a `finally` block the runner restores them from
   those bytes (deleting `redstonerender.properties` only if the run created it
   by legacy migration). The snapshot is evidence, so a hard crash leaves a
   recoverable copy.
5. **Cleanup order.** Stop the client and verify with `client status`, restore
   config, stop the lease heartbeat, release the lease. A cleanup failure is
   surfaced as exit 5 with the reason; it is never silent.
6. **No tracked edits.** The runner writes only ignored evidence
   (`factory/evidence/...`) and transient harness files under `bench/` that it
   removes after copying them into the evidence. It never builds, switches
   branches, commits or pushes.

## Evidence layout

```text
factory/evidence/parity/<runId>/
  manifest.json                  gate JSON (see below)
  summary.txt                    human summary, failed metrics, verdict
  config-snapshot/               pre-run bytes of redstonerender.properties,
                                 gl4dx12.properties (if present), options.txt
  logs/<case>-<build>.bench.log  full bench output per launch
  logs/<case>.compare.err.log    parity_compare stderr
  runs/<case>-<build>/row.jsonl  the harness row (full settle/scene evidence)
  runs/<case>-<build>/done.json  harness completion record
  captures/<case>-<build>.png    evidence copy of the compared capture
  parity/<case>.json             parity_compare metrics JSON
```

`manifest.json` is the gate JSON. Key fields:

- `verdict`, `failedMetrics`, `settleInvalid`, `refusalReason`, `internalError`
- `lease` (id/owner/released/detail), `cleanup` (client stop, config restore,
  lease release), `git` (branch/head/dirty), `inputs` (DLL/jar hashes, bench and
  parity_compare hashes, `settleMode=stable`)
- `cases[]`: `id`, `gate`, `pass`, `measurementValid`, `overrides`,
  `thresholds`, `expectedConfig`, `parity.metrics`, `parity.gate`, `settle`,
  `failedMetrics`, and `runs.{cpp,rust}` with `settle`, `scene`, `fps`,
  `effectiveConfig`, capture paths, DLL/jar hashes and harness warnings.

## Exit codes

| Code | Verdict | Meaning |
|---|---|---|
| 0 | `pass` | Every selected gate case passed with a proven stable settle |
| 1 | `gate-fail` | Valid measurement, but wall PSNR/MAE missed the threshold; the exact metric is printed and stored |
| 2 | `refused` | Plan/precondition refusal (hold, unowned client, foreign lease, missing payload, wrong instance, evidence collision) |
| 4 | `partial` | A bench run failed or produced an invalid artifact, **or stable settle did not prove a quiescent scene**; parity is not claimed |
| 5 | `error` | Internal failure or cleanup failure (client still running, config not restored, lease not released) |

## Dry-run

`-DryRun` performs the whole plan check with no client, no lease, no config
writes and no evidence directory:

- resolves the repo, instance, state file, Python (numpy + Pillow probed),
  `parity_compare.py`, scenarios, both DLLs, the built Java jar and the offline
  launch template;
- reads the factory client state (read-only) and reports the blockers a live run
  would refuse on;
- invokes `bench.ps1 -DryRun` for every planned launch, so the parameter names,
  overrides, scenario path and `-StableSettle` switch are accepted before a
  client exists;
- prints the exact planned bench and `parity_compare.py` commands.

`-SkipBenchDryRun` skips the per-launch bench plan checks when only the path
resolution and command table are wanted (the dry run is then ~2 s instead of one
bench dry run per launch).

Payload/plan problems exit 2. Operational blockers (hold, running client,
foreign lease) are reported as `would refuse` but do not fail the dry run,
because they are runtime state, not script validity.

## Assumptions

- The two DLLs and the Java jar are already built: `native/out/dx12_mc.dll`,
  `renderer/out/dx12_mc.dll`, `java-mod/build/libs/redstonerender-*.jar`. The
  runner deploys with `-NoBuild`/`-SkipBuild`; it is not a build script.
- The dedicated factory instance is provisioned (`python factory/cli.py
  instance provision --json`) and `factory/offline-launch.json` exists (create
  it with `python factory/cli.py client template` while a factory client runs).
- The machine is quiet: no user playing, no other client/launcher, no user
  hold, no other client lease owner.
- The checkout has the `-StableSettle` bench support (w6-bench-settle). Without
  it the bench command fails immediately and the dry run reports it.
- Python with numpy + Pillow. The runner probes, in order: `-Python`,
  `DX12_PYTHON`, the bundled DSH runtime, then `Resolve-Dx12Python`. The
  system `python` on this host does not have numpy; the bundled runtime does.
- FPS and the RT scene counters are evidence, not gates; only wall ROI
  PSNR/MAE and the settle proof decide the gate.
- The dynamic-long case is informational; it can be skipped with `-Cases`.

## Troubleshooting

| Symptom | Meaning / action |
|---|---|
| `REFUSED: client lease held by ...` | Another agent owns the client. Wait or coordinate; do not bypass. |
| `REFUSED: user hold is set` | The user is playing. Release with `python factory/cli.py client release --json` after they finish. |
| `factory instance ... is not provisioned` | Run `python factory/cli.py instance provision --json`. |
| `offline launch template missing` | Run `python factory/cli.py client template` while a factory client is running. |
| `deployed DLL hash does not match the input` | A build changed between validation and deploy. Re-run against the intended DLLs. |
| `effective config mismatch` | The bench override did not land. Check `scripts/bench.ps1 -Overrides` handling before trusting the row. |
| `settle.mode=built (wanted stable)` | The checkout predates the stable-settle bench work, or the switch was dropped. Update the bench; do not claim parity on that row. |
| `settle.timedOut=true` | The RT scene never quiesced. The run is partial; inspect `settle.issues`, `windowDelta`, `scene.sampleDelta` and the bench warnings. Do not report the PSNR as a parity result. |
| `scene.captureDelta=moved` | The PNG is not provably the sampled scene state. Investigate streaming/animation; the gate records it rather than hiding it. |
| `client process(es) still present after stop` | The factory will not kill an unowned process. Inspect `python factory/cli.py client status --json`; do not hand-kill the user's client. |
| `evidence directory ... not empty` | Use a new run or pass `-Force` to reuse that directory. |

## Validated without launching

- PowerShell parser: OK (Windows PowerShell 5.1).
- `-DryRun`: all 8 planned bench invocations accept the parameters, overrides
  and `-StableSettle` (`bench plan exit=0`), `parity_compare.py --help` imports
  under the probed Python, exit 0, no lease acquired, no launch, no config
  writes.
- Refusal paths: unknown `-Cases` value, missing DLL, user-instance
  `-InstanceId`, and a non-empty evidence directory all exit 2 before any lease.
- Settle logic (unit-exercised with fake rows): settled/clean -> valid;
  `timedOut=true` -> invalid with the exact timeout message; `mode=built` ->
  invalid; missing settle/scene -> invalid; a nonzero `scene.captureDelta` is
  recorded as `moved` but does not by itself invalidate.
- Lease heartbeat (isolated throwaway git repo, no shared lease, no client):
  after 38 s with the renewer the lease stayed `stale=false`; after 35 s
  without renewal it flipped to `stale=true`, which is why the runner renews
  every 15 s.

## Open items

- The gate is not wired into a factory tier yet. It is a standalone script;
  `python factory/cli.py run start --tier ...` does not call it (factory tier
  integration is a separate change).
- `scene.captureDelta` movement is recorded but not a gate failure (only settle
  timeout/unproven settle is). Tighten after reviewing real rows.
- The HDR/FG 49 dB threshold is inherited from the recorded evidence; it has
  not been re-measured under stable settle. Re-measure before treating 49 dB as
  a tight bound.
