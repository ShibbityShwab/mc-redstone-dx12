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
6. **Respect the GPU/client lease and the user hold.** `smoke`, `core`, `full`, `shader`, `gpu`
   and any GPU or client work need a lease. If `client status --json` reports a user hold or
   a running `javaw`/PrismLauncher, stop and ask; do not kill it.
7. **Fixers work in a worktree and produce a case-scoped diff.** The case has `scope`
   paths; do not touch files outside them. Use `dispatch --role fixer` to claim the case and
   get the bounded packet, and `dispatch --role verifier --candidate <commit>` for a clean
   checkout. The verifier is a different agent and re-runs the acceptance tier there.
8. **Evidence or it did not happen.** A case closes only with `case accept`: the run report
   must be verdict `pass`, tied to the case (`run start --case <id>`), produced from a clean
   checkout (`dirty=0`), and every acceptance check must be `pass`. Attach captures/logs
   with `case attach` (stored under the ignored `factory/evidence/<case>/`). A run verdict
   alone is not evidence.
9. **Never merge to main.** The factory produces a branch and evidence. Owner gates: shipped
   defaults, visual-quality tradeoffs, dependencies/SDKs, merge to main.
10. **No self-modification.** Changes to `factory/policy.json`, `factory/cli.py` gates, or
    acceptance checks are their own cases and need owner approval. The factory is a
    byproduct of improving the renderer, not the product.
11. **`case close` cancels; only `case accept` marks done.** Never hand-edit a case to
    `done`.

## Loop

- Inner: `run start --tier unit` (~10 s CPU), `run wait`, `run report`. Use after every
  native/static edit.
- Shader: `run start --tier shader` (GPU lease). Runs the offscreen dx12host self-tests
  (PASS-line classified), the PIX capture sensor (report-only) and the sun-cone harness
  (report-only while CASE-0001 is red), plus the 21-probe Rust GPU subset from
  `factory/gpu-probes.json`. The Rust probes are the GPU lane that survives the W7 C++
  cutover; do not delete the C++ steps early.
- Rust GPU probes: `run start --tier gpu` (GPU lease, no client). Builds the test binaries
  once, then runs one `#[ignore]` probe per cargo-test process (the D3D12 session is
  process-global) with `DX12_DEBUG_LAYER=1`, `DX12_DRED=1` and a per-probe
  `DX12_WORKSPACE`; `gpu.evidence` gates coverage and the validation/DRED aggregate. One
  probe, `scripts/gpu-probes.ps1 -Action probe ...`, only works while the factory holds the
  GPU lease.
- Integration: `run start --tier integration` (quiet machine, client lease): static
  contracts + user-hold refusal + unowned-kill refusal cases + save guard + one PID-scoped
  smoke run on `DX12-26.4-factory`. This is the acceptance lane for the integration lane
  itself and for any change to the client path.
- Sensor-driven backlog: `tick --tier unit` runs the tier, then creates/updates cases from
  failed checks. Work a case with `case show`, dispatch it, then move it through
  `triaged -> working -> review -> done` (or `blocked`). `next --json` picks the
  highest-priority workable case and excludes the owner queue.
- `case accept --id CASE-... --run RUN-... [--candidate <commit>] --json` is the only close:
  pass verdict + tied `caseId` + clean provenance + every acceptance check pass. `case
  close` only cancels.
- Owner queue: `status --json` shows cases with `needsOwner` or `blocked`.

## Case commands

```text
python factory/cli.py case list
python factory/cli.py case show --id CASE-0001
python factory/cli.py case update --id CASE-0001 --state working --owner <agent>
python factory/cli.py dispatch --case CASE-0001 --role fixer --owner <agent>
python factory/cli.py dispatch --case CASE-0001 --role verifier --candidate <commit>
python factory/cli.py case attach --id CASE-0001 --file <capture.wpix> --kind pix
python factory/cli.py case accept --id CASE-0001 --run RUN-... --candidate <commit>
python factory/cli.py case close --id CASE-0001 --note "cancelled, reason"   # cancel only
```

## Failure handling

- `0` pass, `1` gate fail, `2` refused/invalid, `3` nondeterministic (reserved),
  `4` partial/timeout, `5` internal.
- A `refused` run is not a pass. Report the refusal reason and fix the precondition
  (user hold, running client, lease held by another worktree).
- If a run times out, `run status`/`run logs` are the source of truth; do not re-launch
  blindly into the same client.

## Integration with DSH

- A controller session reads `status`, picks the highest-value ready case, and dispatches a
  fixer subagent with `dispatch --role fixer` in a worktree; the verifier is a separate agent
  using `dispatch --role verifier --candidate <commit>` and a clean checkout. Mirror each case
  into one DSH team task (scope paths as write scopes); the team board coordinates, the
  factory ledger is the system of record.
- A scheduled DSH tick runs `tick --tier unit` daily and reports case changes; integration
  tiers are only started deliberately on a quiet machine.
- The factory CLI stays the sensor/lease/evidence layer. Do not install two orchestrators
  into one DSH profile.
