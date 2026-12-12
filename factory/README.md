# Factory — repo-local autonomous software factory

This is the local control plane for **mc-redstone-dx12**. It is deliberately small:

- **No agent-composed shell.** Agents call `python factory/cli.py ... --json`; the CLI runs
  argument-list commands with `shell=False`. PowerShell is only used to invoke existing
  repository scripts (`check.ps1`, `bench-v2.ps1`, the native harness launchers).
- **Long work is detached.** `run start` returns a run id immediately. The runner writes
  `factory/runs/<id>/run.json`, logs, and a fat `report.json`/`report.md`. DSH restarts do
  not lose the run.
- **One GPU owner.** GPU/client work takes a lease stored in the shared git directory
  (`<git-common-dir>/factory-lease-*.json`), so all worktrees see it. A user hold file
  (`factory hold`) makes the factory refuse to touch the client while you play.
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
python factory/cli.py run start --tier unit  # detached CPU sensors
python factory/cli.py run wait --id <id>
python factory/cli.py run report --id <id>
python factory/cli.py tick --tier unit       # sensors -> cases
python factory/cli.py context --json         # injected vs on-demand agent context footprint
python factory/cli.py next --json            # highest-priority workable case (owner queue excluded)
python factory/cli.py case accept --id CASE-0001 --run RUN-... --json
```

`case accept` is the only way to close a case with evidence: every acceptance check must
appear in the run's `report.json` with status `pass`; otherwise it exits `1` and leaves the
case open. A run verdict alone is not enough.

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
| `unit` | native motion harness, texture-copy math harness, HLSL embed drift, scenario schema, required scripts, factory ledger, context budget | no |
| `shader` | authored-HLSL sun-cone harness (report-only; currently known red) | GPU lease |
| `smoke` | `scripts/check.ps1 -Fast` (build, deploy, one scenario, gate) | client lease |
| `core` | `scripts/check.ps1` (full matrix vs baseline) | client lease |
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

- **User client is sacred.** `smoke`/`core` refuse if a `javaw`/PrismLauncher is already
  running, or if a user hold is set. The existing deploy/check scripts kill those processes;
  the factory will not run them until the machine is in a known state.
- **Factory instance.** The policy expects `DX12-26.4-factory`; the deploy scripts currently
  kill all PrismLauncher/javaw, so a dedicated instance alone is not sufficient. Until a
  PID-scoped launcher exists, the integration lane is for a quiet machine.
- **No self-modification.** Changes to `factory/policy.json` or the evaluator are cases of
  their own and need owner approval. The factory does not edit its own gates.
- **No auto-merge.** `factory/auto` is the only auto-merge target, and it is not wired yet.

## Files

- `cli.py` — the whole CLI (stdlib only).
- `policy.json` — tiers, limits, owner gates, merge policy.
- `cases/` — committed case ledger.
- `tests/test_cli.py` — hermetic CLI tests (`python -m unittest discover -s factory/tests`).
- `runs/`, `STATUS.md` — ignored runtime output.

## DSH integration

The committed skill `.dsh/skills/redstone-factory/SKILL.md` tells DSH agents how to use
the CLI, what never to do (no shell composition), and which tiers to run when. The
controller pattern is: scheduled/human-triggered tick -> cases -> fixer in a worktree ->
verifier re-runs acceptance -> evidence bundle -> owner promotes. A third-party swarm
orchestrator (`dsh-swarm-orchestrator`) can be added later as the board; this CLI is the
sensor/lease/evidence layer either way.

## Not in v1

- Automatic code edits or auto-merge.
- PIX `pixtool`/RGP/RGD capture automation (doctor reports whether they are installed).
- PresentMon frame timing.
- Server/UI; DSH is the UI, this CLI is the machine interface.
