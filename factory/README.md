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
python factory/cli.py run start --tier gpu   # detached Rust GPU probes (no client)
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
| `unit` | Rust CPU suite (`cargo test --workspace`), authored-shader sources, scenario schema, required scripts, factory ledger, factory instance + kill-scope + sensor contracts, GPU-probe manifest contract, spec-registry pins, W6 ABI/stub audit + descriptor-chain contract, validation-log policy, parity evidence freshness, LOD floor + feature status, context budget | no |
| `shader` | static contracts + the Rust shader-catalog suite + authored-HLSL source contracts **plus the 21-probe shader-set Rust `#[ignore]` GPU probes** from `factory/gpu-probes.json`. The C++ `dx12host`/PIX/sun-cone sensors were deleted with `native/` at W7 | GPU lease |
| `gpu` | complete offscreen Rust `#[ignore]` GPU-probe suite: build once, one cargo-test process per probe with `DX12_DEBUG_LAYER=1`, `DX12_DRED=1` and a per-probe `DX12_WORKSPACE`; validation sink audited with the W6 policy, DRED armed/no-breadcrumbs required | GPU lease, no client |
| `smoke` | `scripts/check.ps1 -Fast` on the factory instance: build, deploy, one scenario, numeric gate, save guard | client lease |
| `gfx` | safe graphics benchmark: static scene contract, build/deploy, `scripts/gfx-suite.py` safe scenes (masks/PNG/health/pose), then `gfx.safety` + `gfx.masks` + device-removal/DRED gates | client lease |
| `core` | `scripts/check.ps1` (full matrix vs baseline; one automatic recheck of a flaky gate failure) plus the committed 10-minute `case-0003-soak.json` matrix (skipped if the gate failed), then the `runtime.device_removed` + `runtime.dred.breadcrumbs` gates (DRED armed via `DX12_DRED=1`) | client lease |
| `integration` | deterministic lane proof: static contracts, user-hold refusal, unowned-kill refusal cases, save guard, then one PID-scoped smoke run | client lease |
| `full` | core plus determinism work (not yet wired in v1) | client lease |

`unit` is the inner loop (a warm `cargo test --workspace` run is tens of seconds). `smoke`/`core` are the expensive integration lane and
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

- **Rust CPU suite** (`scripts/test-renderer.ps1`, unit tier): `cargo test --workspace`.
  Every GPU probe under `renderer/crates/*/tests/*_gpu.rs` is `#[ignore]`d in the source, so
  this never creates a device or takes a GPU lease. The same script with
  `-Package redstone-shaders` is the shader tier's catalog check.
- **ABI contract** (`unit.abi_contract`, unit tier): `renderer/tools/abi/gen_abi.py --check`
  compares the Java declarations, the committed `data/cpp-exports.txt` snapshot and the
  curated manifest. After W7 the snapshot is the only remaining C++ ABI artifact.
- **Rust GPU probes** (`factory/gpu-probes.json` + `scripts/gpu-probes.ps1`): the 51
  `#[ignore]`d `cargo test` probes under `renderer/crates` are classified in the committed
  manifest; `static.gpu_probes` fails on any unclassified ignored test. The runner builds
  the test binaries once, then executes one probe per cargo-test process (the D3D12
  bridge/session is process-global). `shader` runs the 21-probe representative set; `gpu`
  runs all 51. Classification is the cargo `1 passed; 0 failed` line plus the probe's
  `dll-diag-validation.log` audited by `renderer/tools/validation/audit_log.py` (0
  errors/corruption, a complete session, and only the policy's documented warning classes —
  820 and the provider-scoped 1008, see `renderer/docs/DIAG.md` §5) plus
  `[dx12-dred] DRED enabled` / no `DEVICE LOST` in `dll-diag.log`. Missing debug layer, DXC
  or signed AMD DLLs is reported as a skip with the missing dependency, never as a pass;
  `gpu.evidence` fails the run when no probe actually executed.
- **W6 static gates (CPU-only).** `static.abi_stub_audit` imports the canonical
  `renderer/tools/abi/` parsers and gates 200 exports / 198 Java / 2 orphans with 0
  unaccounted stubs. `static.abi_contract` re-runs `gen_abi.py --check --json` and pins
  `cpp_sigs=197`, exactly 1 reviewed Java/C++ exception, 0 unlisted/stale, the
  descriptor chain (198/198) and the additions mode (`additions=1 mode=v2`,
  `dx12DrawIndexedBatch`); the
  `abiContract` expectations live in `policy.json`. After W7 there is no C++ bridge
  source, so the generator reports `cpp_sigs=0` and the gate records the comparison as
  skipped (never as a smaller contract); a `cpp-reference-2026-12-13` checkout restores
  it. `static.validation_log_policy` reads
  `renderer/tools/validation/{policy,evidence}.json` (0 ERROR/CORRUPTION, warning 820
  documented W2 debt; a local sink log is re-audited when present).
  `static.parity_evidence` recomputes `renderer/tools/parity/evidence.json` static gates
  and fails stale captures. `static.lod_floor` / `static.feature_status` verify
  `renderer/tools/status/features.json`: shipped features live, LOD above its
  60 fps / 0.65x-oracle floor. Evidence age/ABI counts live in `policy.json` `w6`.
- **W7 gap closed:** the C++ `dx12host` offscreen self-tests and the PIX capture sensor were
  deleted with `native/`. Their replacement is the manifest-driven Rust `#[ignore]` GPU-probe
  lane (`factory/gpu-probes.json` + `scripts/gpu-probes.ps1`), gated by `static.gpu_probes` and
  executed by the `shader` (21-probe set) and `gpu` (all 51) tiers; see
  `docs/W7-MERGE-CANDIDATE-2026-12-14.md` §3.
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
- `gpu-probes.json` — authoritative Rust `#[ignore]` GPU-probe inventory (probe/exclusion
  classification, per-probe timeout, dependency requirements, shader/gpu sets).
- `cases/` — committed case ledger.
- `tests/test_cli.py` — hermetic CLI tests (`python -m unittest discover -s factory/tests`).
- `runs/`, `evidence/`, `tmp/`, `STATUS.md`, `env.local.json` — ignored runtime/machine output.
- `../scripts/factory-client.ps1` — PID/ownership-verified client launch/stop.
- `../scripts/build-renderer.ps1`, `../scripts/test-renderer.ps1` — Rust DLL build and CPU test suite.
- `../scripts/gpu-probes.ps1` — MSVC/cargo wrapper for one Rust probe or the build/list
  action; the factory GPU lease is acquired/released by `run start`, not by the script.
- `../renderer/tools/abi/gen_abi.py` — JNI ABI source contract (`unit.abi_contract`).
- `../scripts/client-watch.ps1` — client watchdog for smoke/gfx/core/integration: screenshots, frame/log stall, hung window, DEVICE LOST, working set; `guard.client_watch` fails a run that froze/device-lost/ran away.
- **Offline lane (always):** client tiers replay a machine-local captured javaw template with dummy credentials through `CreateProcess` with a restricted handle list, so factory runs never sign in to Prism/Microsoft. A missing template is a refusal, not a Prism fallback (clean checkouts set `DX12_OFFLINE_TEMPLATE`). The hash-verified benchmark world is installed before every launch. Startup UI is skipped (`onboardAccessibility:false`, `tutorialStep:none`, `narrator:0`, `skipMultiplayerWarning:true`). Details: docs/OFFLINE-CLIENT-2026-12-13.md.
actory/offline-launch.json is absent. Benchmark-world reset (guard.world_install) runs before every client launch either way.
- ../docs/SPECS.md, ../docs/specs/sources.json, ../docs/specs/anchors.json, ../scripts/specs.py — pinned spec/reference layer (static.spec_pins).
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
