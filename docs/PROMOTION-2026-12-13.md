# Owner promotion note — 2026-12-13 (factory Phase 2, unified)

**One branch is ready for owner review: `factory-phase2-integration`.** Do not merge to `main` from
automation. The `docs-spec-pins` branch is now an ancestor (its spec layer was merged in at `0f3528f`),
so promoting this branch carries both the factory lane and the reference layer.

## Current tip

- `factory-phase2-integration` — merged state `0f3528f` (this note is the commit after it).
- No merge to `main`; owner gates unchanged.

## What is in this branch

- Factory Phase 2 lane: dedicated Prism instance + PID-scoped client, GPU sensors, controller loop,
  unit/shader/smoke/gfx/core/integration tiers, detached evidence runs, case ledger with clean-checkout
  acceptance (`case accept` only).
- **Spec/reference layer:** `docs/SPECS.md`, pinned `docs/specs/sources.json`, generated
  `docs/specs/anchors.json`, `scripts/specs.py`; unit-tier `static.spec_pins` fails if
  `java-mod/gradle.properties` drifts without a re-pin.
- **Graphics eval:** `gfx` tier (safe self-contained scenes → masks/PNG/health/pose), scene-isolation
  rule (≥256 blocks from benchmark poses), client watchdog (freeze / DEVICE LOST / runaway + PNGs).
- **Benchmark world:** factory-owned fixed-seed world (seed 20261213) installed from a hash-verified
  template before every client run; committed baseline re-recorded as the per-row median of 3 core
  matrices (see `docs/BENCHMARK-WORLD-2026-12-13.md`). User save untouched.
- **Offline lane (opt-in):** `client template` + `DX12_OFFLINE=1` replays Prism's EntryPoint stdin with
  dummy credentials via a restricted-handle `CreateProcess`; no sign-in, no account/token changes.
- **CASE-0003:** DEVICE_REMOVED root-caused (stale fence target → freed BLAS used by an in-flight
  dispatch) and fixed (release also requires a newer TLAS generation); accepted from a clean-checkout
  core gate + 10-minute soak.

## Evidence (current branch)

- `python factory/cli.py selftest --json` — 24/24 tests PASS.
- `python factory/cli.py check-static --json` — 12/12 checks pass (incl. `static.spec_pins`,
  `static.offline_launch`, `static.world_template`, context budget green).
- Unit tier `RUN-20261213-011030-a60a2c` — verdict pass, 15/15, `unit.controller_selftest` 24 tests,
  `static.spec_pins` pass.
- CASE-0003 acceptance `RUN-20261212-220524-a95a72` at `8d3b5fb` — pass 819 s, 130/130 soak rows,
  0 device removals, DRED armed; CASE-0010 (`RUN-20261212-211214-77ddce`), CASE-0011
  (`RUN-20261212-212742-a9accc`), CASE-0012 (`RUN-20261212-000903-fc11b6`), CASE-0013
  (`RUN-20261213-004210-44ca06`), CASE-0014 (`RUN-20261213-010328-a2425a`) all accepted from clean
  verifier checkouts.
- Offline smoke `RUN-20261213-010328-a2425a` — pass 97.5 s, no PrismLauncher process, `accounts.json`
  unchanged, template untracked; normal-lane smoke `RUN-20261213-005851-539160` pass 52.2 s.

## Owner gates (unchanged, nothing crossed)

- Shipped defaults: untouched.
- Visual quality: untouched; no comparison against the owner look in this batch.
- Dependencies/SDKs: none added/upgraded (Fabric API upstream drift is recorded in the registry; the
  repo pin remains `0.169.2+26.4`).
- Merge to main: not performed.

## Open / owner queue

- **CASE-0008** `DEVICE_HUNG` (0x887A0006): report-only recurrence capture remains armed; not closed on
  a single clean run. Triage in `docs/archive/TRIAGE-2026-12-12-DEVICE-HUNG.md`.
- Owner queue: **CASE-0002** (NRC composite visual artifacts — owner visual gate) and **CASE-0004**
  (RR+FG pair performance — owner performance gate).
- Nice-to-have follow-ups: make the offline lane the default after another clean-checkout core run;
  optionally shorten the 10-minute soak for iteration while keeping it for acceptance.
