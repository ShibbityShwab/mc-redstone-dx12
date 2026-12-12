---
name: redstone-factory
description: Run the repo-local factory loop for mc-redstone-dx12 - sensor tiers, cases, GPU/client leases, detached evidence runs, and owner gates.
whenToUse: Any time you triage, fix, verify, refactor or benchmark this repository; before launching the Minecraft client; when asked to run tests, prove a change, or work a factory case.
---

# Redstone factory

The machine interface is `python factory/cli.py`, always with `--json` when calling from an
agent or tool. **Never compose a PowerShell one-liner for factory work.** The CLI takes
arguments, runs without a shell, and returns one JSON object.

## Rules

1. **No agent-composed shell.** If the CLI does not have the operation, add it to the CLI
   (with a test) rather than writing `powershell -Command ...`. The only shell in the loop
   is the CLI invoking existing scripts with `-File` and an argument list.
2. **Quality before throughput.** Do not add triggers, bulk automation or merges while the
   acceptance gate is red. `case accept` is the only close; every acceptance check must pass
   in the run report. LLM judges and reviewer prose are advisory, never gates.
3. **Deterministic first.** If you correct the same thing twice, move it into `static.*` or
   `unit.*` (with a test) instead of adding another paragraph to a skill or AGENTS.md.
4. **Keep context small.** `context --json` reports injected vs on-demand tokens. Do not
   load whole reports or logs: use `run report --json` summary and read the failing check's
   evidence only. `next --json` bounds the next case.
5. **Read the state first.** `status --json` and `doctor --json`; if a prerequisite is
   missing, report it instead of guessing.
6. **Respect the GPU/client lease and the user hold.** `smoke`, `core`, `full`, `shader`
   and any GPU or client work need a lease. If `client status --json` reports a user hold or
   a running `javaw`/PrismLauncher, stop and ask; do not kill it.
7. **Fixers work in a worktree and produce a case-scoped diff.** The case has `scope`
   paths; do not touch files outside them. The verifier re-runs the acceptance tier from a
   clean checkout of the candidate branch.
8. **Evidence or it did not happen.** A case closes only with a report under
   `factory/runs/<id>/report.json` whose acceptance check passes, plus the mechanism log
   line, the effect number, and the no-regression result.
9. **Never merge to main.** The factory produces a branch and evidence. Owner gates:
   shipped defaults, visual-quality tradeoffs, dependencies/SDKs, merge to main.
10. **No self-modification.** Changes to `factory/policy.json`, `factory/cli.py` gates, or
    acceptance checks are their own cases and need owner approval. The factory is a
    byproduct of improving the renderer, not the product.

## Loop

- Inner: `run start --tier unit` (~10 s CPU), `run wait`, `run report`. Use after every
  native/static edit.
- Shader: `run start --tier shader` (GPU lease; report-only while CASE-0001 is red).
- Integration: `run start --tier smoke` (quiet machine, client lease), then `core` before
  proposing a merge. The client must not be yours or the user's at the same time.
- Sensor-driven backlog: `tick --tier unit` runs the tier, then creates/updates cases from
  failed checks. Work a case with `case show --id CASE-....`, then update it through
  `triaged -> working -> review -> done` (or `blocked`). `next --json` picks the highest-priority
  workable case and excludes the owner queue.
- `case accept --id CASE-... --run RUN-... --json` closes a case only when every acceptance
  check in the run report passes. It exits `1` and leaves the case open otherwise; never edit a
  case to `done` by hand instead.
- Owner queue: `status --json` shows cases with `needsOwner` or `blocked`.

## Case commands

```text
python factory/cli.py case list
python factory/cli.py case show --id CASE-0001
python factory/cli.py case update --id CASE-0001 --state working --owner <agent>
python factory/cli.py case update --id CASE-0001 --state review --note "acceptance run RUN-..."
python factory/cli.py case close --id CASE-0001 --note "evidence: RUN-..."
```

## Failure handling

- `0` pass, `1` gate fail, `2` refused/invalid, `3` nondeterministic (reserved),
  `4` partial/timeout, `5` internal.
- A `refused` run is not a pass. Report the refusal reason and fix the precondition
  (user hold, running client, lease held by another worktree).
- If a run times out, `run status`/`run logs` are the source of truth; do not re-launch
  blindly into the same client.

## Integration with DSH

- A controller session reads `status`, picks the highest-value ready case, and dispatches
  a fixer subagent in a worktree; the verifier is a separate agent.
- A scheduled tick (`schedule_create`) or a human message can start `tick --tier unit`;
  integration tiers are only started deliberately.
- The optional third-party `dsh-swarm-orchestrator` can provide the kanban/review board;
  this CLI remains the sensor/lease/evidence layer. Do not install two orchestrators into
  one DSH profile.
