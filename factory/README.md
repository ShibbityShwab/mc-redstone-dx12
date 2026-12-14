# Factory — repo-local autonomous software factory

This is the local control plane for **mc-redstone-dx12**. It is deliberately small:

- **No agent-composed shell.** Agents call `python factory/cli.py ... --json`; the CLI runs
  argument-list commands with `shell=False`. PowerShell is only used to invoke existing
  repository scripts (`check.ps1`, `bench.ps1`, the native harness launchers).
- **Long work is detached.** `run start` returns a run id immediately. The runner writes
  `factory/runs/<id>/run.json`, logs, and a fat `report.json`/`report.md`. DSH restarts do
  not lose the run.
- **One GPU owner.** GPU/client work takes a lease stored in the shared git directory
  (`<git-common-dir>/factory-lease-*.json`), so all worktrees see it. A user hold file
  (`factory hold`) makes the factory refuse to touch the client while you play.
- **The user client is sacred.** The integration lane runs a dedicated Prism instance
  (`DX12-26.4-factory`) through `scripts/factory-client.ps1`, which records the launcher and
  game PIDs it created and stops only PIDs whose live identity still matches. An unowned
  javaw/PrismLauncher is a refusal, never a kill. Every client run fingerprints the user's
  save tree before and after.
- **Cases are durable.** `factory/cases/*.json` is the ledger. `factory tick` turns failed
  sensor checks into cases (deduped by fingerprint) and updates existing ones.
- **The factory never merges to main.** It produces branches and evidence; the owner
  promotes. Shipped defaults, visual-quality tradeoffs, dependencies and main merges are
  owner gates.

## Quick start

```powershell
python factory/cli.py doctor                 # environment audit (JSON with --json)
python factory/cli.py status                 # cases, runs, leases, user hold
python factory/cli.py check-static           # fast static contracts
python factory/cli.py instance provision     # create DX12-26.4-factory (excludes the user save)
python factory/cli.py instance status        # factory/user instances, dll + save hashes
python factory/cli.py client status          # PID ownership, hold, lease, factory instance
python factory/cli.py client launch --allow-unleased   # diagnostic; run start does this for real
python factory/cli.py client stop            # stops only state-recorded PIDs
python factory/cli.py run start --tier unit  # detached CPU sensors
python factory/cli.py run wait --id <id>
python factory/cli.py run report --id <id>
python factory/cli.py tick --tier unit       # sensors -> cases
python factory/cli.py next --json            # highest-priority workable case (owner queue excluded)
python factory/cli.py dispatch --case CASE-0005 --role fixer     # bounded fixer packet + claim
python factory/cli.py dispatch --case CASE-0005 --role verifier --candidate <commit>
python factory/cli.py case attach --id CASE-0005 --file <wpix|log|json>  # evidence (copied to factory/evidence)
python factory/cli.py case accept --id CASE-0001 --run RUN-... --candidate <commit> --json
```

`case accept` is the only way to reach `done`: the run report must have verdict `pass`, a
`caseId` equal to the case (start acceptance runs with `run start --case <id>`), a clean
provenance (`dirty=0`, i.e. a verifier's clean candidate worktree), and every acceptance
check `pass`. `case close` only **cancels** a case; it never records acceptance. A run verdict
alone is not enough.

## Design principles

These come from the software-factory discussion in
[RESEARCH-2026-12-12-software-factories.md](RESEARCH-2026-12-12-software-factories.md) and are
encoded in `policy.json`:

1. **A factory is a trigger in a loop.** Fix the loop before automating it; v1 has triggers
   (`tick`, `run start`) but no auto-fix or auto-merge.
2. **Quality before throughput.** Automation of a low-trust loop creates review bottlenecks
   and slop. The factory stays L1 until the promotion criteria are met.
3. **Deterministic first.** Types, static analysis, compilers, tests and the harness are
   gates; prose rules, skills, LLM judges and human review are the expensive top of the
   cost pyramid. `case accept` only reads deterministic checks.
4. **Keep context small.** AGENTS.md and skill descriptions are injected every conversation.
   `factory context` reports injected vs on-demand size; the static check warns over budget.
5. **The factory is a byproduct.** The renderer is the product. Do not add dashboards,
   orchestrators or more prose unless they shorten the loop.

For agents and tools, always pass `--json` (one object on stdout). Exit codes:
`0` pass, `1` gate fail, `2` refused/invalid transition, `3` nondeterministic (reserved),
`4` partial/timeout, `5` internal.

## Tiers

| Tier | What runs | Client/GPU |
|---|---|---|
| `unit` | native motion harness, texture-copy math harness, HLSL embed drift/immutability, scenario schema, required scripts, factory ledger, factory instance + kill-scope + sensor contracts, spec-registry pins, W6 ABI/stub audit, validation-log policy, parity evidence freshness, LOD floor + feature status, context budget | no |
| `shader` | offscreen `dx12host` GPU self-tests (PASS-line classified), PIX capture sensor (report-only), authored-HLSL sun-cone harness (report-only; known red) | GPU lease |
| `smoke` | `scripts/check.ps1 -Fast` on the factory instance: build, deploy, one scenario, numeric gate, save guard | client lease |
| `gfx` | safe graphics benchmark: static scene contract, build/deploy, `scripts/gfx-suite.py` safe scenes (masks/PNG/health/pose), then `gfx.safety` + `gfx.masks` + device-removal/DRED gates | client lease |
| `core` | `scripts/check.ps1` (full matrix vs baseline; one automatic recheck of a flaky gate failure) plus the committed 10-minute `case-0003-soak.json` matrix (skipped if the gate failed), then the `runtime.device_removed` + `runtime.dred.breadcrumbs` gates (DRED armed via `DX12_DRED=1`) | client lease |
| `integration` | deterministic lane proof: static contracts, user-hold refusal, unowned-kill refusal cases, save guard, then one PID-scoped smoke run | client lease |
| `full` | core plus determinism work (not yet wired in v1) | client lease |

`unit` is the inner loop (~10 s). `smoke`/`core` are the expensive integration lane and
require absolute ownership of the client. Use `factory client hold` before playing; use
`factory client release` afterwards.

## Evidence

`factory/runs/<id>/report.json` contains: verdict, per-check status/detail/tails, gate
failures, report-only failures, provenance (git branch/head/dirty, Python, platform,
host), artifact paths. `report.md` is the human view. Logs are under `runs/<id>/logs/`.

Failure cases are created by `tick` with a stable fingerprint (`<tier>:<check-id>`), the
owning file scope, and the acceptance check. A case is the unit of work for a fixer agent;
the verifier must re-run the acceptance tier from a clean state before the case is closed.

## Safety model

- **User client is sacred.** `smoke`/`core`/`integration` refuse when a user hold is set or
  when any `javaw`/PrismLauncher is already running. The factory launch path is
  `scripts/factory-client.ps1`: it starts the dedicated instance itself, records the
  launcher + game PIDs with executable path and command-line hashes, and later stops only
  PIDs whose live identity still matches. Name/wildcard kills are a static-contract failure
  (`static.client_kill_scope`).
- **Factory instance.** `instance provision` copies the primary Prism instance into
  `DX12-26.4-factory`, excludes the user's save (`New World`), keeps the harness save
  (`FrozenAB2`), records a provenance marker and verifies the user save hash is unchanged.
  The factory lane only ever targets that instance; a non-factory `--instance` is refused.
- **Save guard.** Every client-tier run fingerprints the user save tree before and after
  (`guard.save_before` / `guard.save_after`); a change fails the run.
- **Device-hung sensor (report-only).** `guard.device_hung` scans this run's `dll-diag.log`
  and the factory client's `latest.log` for `DEVICE LOST` / `GetDeviceRemovedReason=
  0x887A0005|0x887A0006`. The renderer's teardown can hang after a healthy measurement
  (CASE-0008); this never gates the run, but it is visible in `reportOnlyFailures`. After a
  reported hang, re-provision the factory instance (`instance provision --force`) before the
  next acceptance run: the abandoned session is unsaved and the next run can start cold.
- **No self-modification.** Changes to `factory/policy.json` or the evaluator are cases of
  their own and need owner approval. The factory does not edit its own gates.
- **No auto-merge.** `factory/auto` is the only auto-merge target, and it is not wired yet.

## Sensors

- **dx12host offscreen self-tests** (`native/tests/build-and-run-dx12host.ps1`): builds the
  no-JVM loader and runs `dxrSmokeTestStandalone`, `fsr4SmokeTestStandalone`,
  `rtDenoiseSmokeTestStandalone`, `nrcGiSelfTestStandalone` against the built DLL on its own
  D3D12 device. Classification is on the PASS lines, never the exit code: process teardown
  can crash after a successful export. One work directory per run keeps `dll-diag.log` and
  the PGM/PPM dumps from mixing.
- **PIX capture** (`native/tests/build-and-run-pix-capture.ps1`): PIX GPU captures are
  Present-delimited and pixtool has no daemon, so the sensor launches the committed
  Present-capable fixture `native/tools/pix_present_test.cpp` and captures in one pixtool
  invocation. Gate is artifact-based (`wpix` > 100 KiB + `png`); event lists/counters need
  Windows Developer Mode and are not gated. Report-only until it has a pass history.
- **W6 static gates (CPU-only).** `static.abi_stub_audit` imports the canonical
  `renderer/tools/abi/{gen_abi.py,stub_audit.py}` parsers and gates the 199-export /
  197-Java / 2-orphan ABI contract with 0 unaccounted stubs. `static.validation_log_policy`
  reads `renderer/tools/validation/{policy.json,evidence.json}` and the classifier
  `audit_log.py`: 0 ERROR/CORRUPTION classes, warning 820 documented W2 debt only; a local
  sink log is re-audited when present. `static.parity_evidence` recomputes the
  `renderer/tools/parity/evidence.json` static gates (wall PSNR/MAE, HDR/FG 49 dB override),
  verifies capture PNGs, and fails stale evidence. `static.lod_floor` /
  `static.feature_status` read `renderer/tools/status/features.json`: shipped features must
  be live, and LOD must stay above its 60 fps / 0.65x-oracle regression floor while the
  optimization target remains documented. Evidence age limits are in `policy.json` `w6`;
  changing an ABI count or freshness band is an owner-gated policy change.
- Captures/logs are run artifacts; attach them to the case with `case attach` (copied under
  the ignored `factory/evidence/<case>/` so the case JSON records size + sha256).

## Controller loop

- **Scheduled tick:** a DSH scheduled task runs `tick --tier unit` daily (09:00 Asia/Bangkok)
  and reports/via `next` when it creates or updates cases. Scheduled ticks never start
  client/GPU tiers.
- **Dispatch:** the controller (DSH session) is the only dispatcher. `dispatch --role fixer`
  validates state, claims the case (`new -> triaged -> working`) and prints a bounded packet
  (scope, acceptance checks, branch, evidence contract). `dispatch --role verifier
  --candidate <commit>` prints the clean-checkout + run + accept commands; the verifier must
  be a different agent from the fixer.
- **Close:** only `case accept`, with a `pass` verdict, a case-tied run, clean provenance,
  and every acceptance check `pass`. `case close` cancels.
- The shared DSH team board mirrors cases for coordination (task per case, scope paths as
  write scopes); `factory/cases` is still the system of record.

## Machine environment

Worktrees are clean checkouts, so toolchain assets that live beside the main checkout are
supplied through a git-ignored `factory/env.local.json` (or `FACTORY_ENV_FILE` when running
from a verifier worktree). The file is paths only, never secrets; it is documented in the
committed examples below. This host additionally needs `DX12_GRADLE_JDK_HOME` (a standard
runtime for the Gradle daemon) because the full JDK at `remixfeas/jdk` ships a patched
`java.base` whose NIO writability checks deny everything (Fabric Loom/tiny-remapper then
opens its output jars read-only). Gradle's toolchain still uses the full JDK for `javac`,
configured via `org.gradle.java.installations.paths` in the ignored GRADLE_USER_HOME.

## Files

- `cli.py` — the whole CLI (stdlib only).
- `policy.json` — tiers, sensors, controller loop, limits, owner gates, merge policy.
- `cases/` — committed case ledger.
- `tests/test_cli.py` — hermetic CLI tests (`python -m unittest discover -s factory/tests`).
- `runs/`, `evidence/`, `tmp/`, `STATUS.md`, `env.local.json` — ignored runtime/machine output.
- `../scripts/factory-client.ps1` — PID/ownership-verified client launch/stop.
- `../native/tests/build-and-run-dx12host.ps1`, `../native/tests/build-and-run-pix-capture.ps1` — GPU sensors.
- `../scripts/client-watch.ps1` — client watchdog for smoke/gfx/core/integration: screenshots, frame/log stall, hung window, DEVICE LOST, working set; `guard.client_watch` fails a run that froze/device-lost/ran away.
- **Offline lane (always):** client tiers replay a machine-local captured javaw template with dummy credentials through `CreateProcess` with a restricted handle list, so factory runs never sign in to Prism/Microsoft. A missing template is a refusal, not a Prism fallback (clean checkouts set `DX12_OFFLINE_TEMPLATE`). The hash-verified benchmark world is installed before every launch. Startup UI is skipped (`onboardAccessibility:false`, `tutorialStep:none`, `narrator:0`, `skipMultiplayerWarning:true`). Details: docs/OFFLINE-CLIENT-2026-12-13.md.
actory/offline-launch.json is absent. Benchmark-world reset (guard.world_install) runs before every client launch either way.
- `../native/tools/pix_present_test.cpp` — Present-capable fixture for the PIX capture sensor.
- ../docs/SPECS.md, ../docs/specs/sources.json, ../docs/specs/anchors.json, ../scripts/specs.py — pinned spec/reference layer (static.spec_pins).
- ../renderer/tools/abi/{gen_abi.py,stub_audit.py,abi_manifest.json,intentional_stubs.txt} — ABI v1 inventory + bare-stub audit (static.abi_stub_audit).
- ../renderer/tools/validation/{audit_log.py,policy.json,evidence.json} — validation-sink classifier, W2-debt policy, committed evidence summary (static.validation_log_policy).
- ../renderer/tools/parity/evidence.json + ../renderer/tools/parity_compare.py + ../renderer/docs/PARITY.md — W6 parity metrics, thresholds, captures (static.parity_evidence).
- ../renderer/tools/status/features.json — shipped-feature status matrix and LOD regression floor (static.feature_status, static.lod_floor).
- **Benchmark world:** client tiers run `guard.world_install` first: a hash-verified template (fixed seed 20261213, fresh factory terrain) beside the Prism instance is copied over the factory save every run (manifest `bench/worlds/FrozenAB2.manifest.json` committed; world files not). A run cannot mutate the baseline world; the user save is untouched. Baseline is the per-row median of 3 core matrices (`docs/BENCHMARK-WORLD-2026-12-13.md`).
- `../bench/scenes/*.json` + `../scripts/gfx-suite.py` — safe scene suite (platform, safe spawn/gamerules) and runner; artifacts in `../bench/gfx-suite/`.
- `../docs/BENCHMARKING-2026-12-12.md` — no official Minecraft Java benchmark; the `gfx` eval spec.

## DSH integration

The committed skill `.dsh/skills/redstone-factory/SKILL.md` tells DSH agents how to use
the CLI, what never to do (no shell composition), and which tiers to run when. The
controller pattern is: scheduled/human-triggered tick -> cases -> `dispatch --role fixer` in a
worktree -> `dispatch --role verifier --candidate <commit>` in a clean checkout ->
`case accept` with the verifier's passing report -> owner promotes. A third-party swarm
orchestrator can provide the board later; this CLI remains the sensor/lease/evidence layer.

## Not in v1

- Automatic code edits, automatic verifier dispatch, or auto-merge.
- PIX GPU capture of the in-world client: pixtool requires launch-wrapping (attach GPU
  capture is refused; offscreen capture is impossible), so that is recorded as a future
  lane change rather than silently changing the launch path. The capture sensor proves the
  PIX path on a committed Present fixture; RGP/RGD is still absent on this host.
- PresentMon frame timing.
- Server/UI; DSH is the UI, this CLI is the machine interface.
