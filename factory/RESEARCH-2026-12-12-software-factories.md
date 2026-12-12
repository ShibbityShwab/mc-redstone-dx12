# Research note: software factories (Lauren Tan / Matt Palmer)

Source: <https://www.youtube.com/watch?v=7_kbBlaCQ9k>
Title: "Software factories, the future of engineering, and mindset with Lauren Tan"
Channel: Matt Palmer. Duration: 92:37. Accessed 2026-12-12.
Transcript: auto-generated English captions (2,917 snippets) fetched with
`youtube-transcript-api`; timestamps are approximate and caption text contains errors.
The full transcript is not committed; this note records the ideas that changed the factory.

## Why this talk matters here

The factory is not "an agent that writes code". It is **a trigger in a loop**, and its
value is bounded by the quality of that loop. The talk's practical contribution is an
ordering (quality -> trust -> automation) and a cost model (deterministic checks are cheap;
prose rules, skills, evals and human review are expensive). Our v1 is a local
implementation of the loop; this note records where the talk changed it.

## Principles taken into the factory

| Principle | Timestamps | What changed |
|---|---|---|
| A factory is a trigger + loop; fix the loop before automating it. | ~19:00-28:30, ~48:00 | `tick` triggers sensors -> cases; no auto-fix/auto-merge; triggers documented in policy. |
| Quality before throughput. Automating a low-trust loop just creates a review bottleneck and slop. | ~22:00-30:00 | Autonomy stays L1 (`autoMerge: false`) with explicit promotion criteria (10 core passes, 0 escaped regressions, owner sign-off). |
| Push verification into deterministic checks (types, static analysis, compilers, CI, tests, fuzzing, property tests) instead of prose rules and human review. | ~24:00-26:30, ~33:30-38:30, ~39:30-46:30 | Unit tier gained `static.factory_state` and `static.context_budget`; `case accept` requires every acceptance check to pass deterministically; LLM judges are advisory only. |
| Prose and context are expensive. AGENTS.md and skill descriptions are injected into every conversation; bad or bloated rules burn tokens. | ~40:00-42:00 | `factory context` measures injected vs on-demand chars/tokens; static check warns when budgets are exceeded. We keep the skill small and use `next` to bound case work. |
| When a skill/rule repeats, move it into a tool, script or template. | ~41:30-43:00 | The CLI is that layer; policy says repeated checks belong in `static.*`/`unit.*`, not in more prose. |
| The factory is a byproduct, not the product. Avoid "buy-hard" tool obsession; build the product, then automate the bottleneck. | ~64:00-70:30, ~72:00-80:00 | No swarm dashboard or third-party orchestrator in v1. The factory is repo-local and small; the renderer remains the product. |
| Observe the mistakes the factory and agents make; that is how the factory improves. | ~63:00-64:40 | `tick` turns failed checks into deduped cases; evidence and history are on disk; acceptance is the feedback signal. |
| Cloud/overnight execution gives "free progress" only on a high-trust loop. | ~28:00, ~84:00-86:00 | Local control plane for now; no unattended run until the trust criteria are met. |

Short quotes (captions may be imperfect):

- "A factory is a trigger in a loop." (~48:22)
- "You don't want to just automate a loop that produces slop." (~26:20)
- "Quality first ... before you even think about throughput." (~30:00)
- "Move ... the checks ... into things that are more deterministic." (~24:00)
- "The software factory is a byproduct for improving the thing that you're creating." (~69:45)
- "You haven't shipped anything and yet you want a software factory." (~67:30)
- "Mute the word factory" while building the product. (~79:40)

## Applied changes in this repository

- `factory/policy.json`: `principles`, `autonomy`, `evals`, `triggers`.
- `factory/cli.py`: `context` command; `static.factory_state`; `static.context_budget`;
  injected/on-demand context split; `case accept` remains the only deterministic close.
- `factory/README.md`, `.dsh/skills/redstone-factory/SKILL.md`, `AGENTS.md` §10 updated.
- `factory/tests/test_cli.py`: context and bad-ledger regression tests.

## Phase 2 changes (2026-12-12, branch factory-phase2-integration)

- **The loop's input is now trustworthy.** A dedicated Prism instance + PID/ownership-verified
  client path (`scripts/factory-client.ps1`) means the factory can run a client without sharing
  the user's kill surface; the `integration` tier re-proves refusal paths and the save guard.
- **Verification is pushed into deterministic sensors.** `static.*` grew the factory-instance,
  kill-scope and sensor contracts; the unit tier runs the CLI's own hermetic tests
  (`unit.controller_selftest`); the shader tier gained offscreen dx12host self-tests and a PIX
  capture sensor. A repeated correction now belongs in one of these, not in prose.
- **The controller loop exists but stays L1.** Cases are mirrored on the DSH team board;
  `dispatch` produces bounded fixer/verifier packets; `case accept` requires a pass verdict,
  a case-tied clean-checkout report and every acceptance check. A daily scheduled unit tick
  feeds the backlog; nothing auto-merges or auto-fixes.
- **Context budget unchanged.** The skill body grew by ~1 KB; policy grew by ~1 KB; the
  injected catalog line is untouched. `context --json` reports ~6.2 k injected tokens.

## Not done yet, and why

- No auto-fix loop, no auto-merge: the deterministic gate and trust history do not exist yet.
- No cloud/overnight worker: local control plane is the current choice; cloud is an option
  after the loop is high-trust.
- No third-party swarm/orchestrator installed: the talk's warning about factory tooling
  becoming the obsession applies; the repo-local CLI is enough until the loop is proven.
- UI property tests/fuzzing: the renderer harness is the runtime oracle today; a scenario
  fuzzer and visual/property checks are next in the integration lane, not in this commit.
