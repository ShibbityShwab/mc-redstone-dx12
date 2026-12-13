# Owner promotion note — 2026-12-12 (factory Phase 2 + spec reference layer + device-hung triage)

Two branches are ready for owner review. **Do not merge to `main` from automation**; this note records
the exact order, tips and evidence so the owner can promote deliberately.

## Promotion order

1. **`factory-phase2-integration`** — tip `e9f9ca3`
   Phase 2 factory lane (dedicated Prism instance + PID-scoped client, GPU sensors, controller loop,
   device-hung report-only guard), plus the two client-readiness fixes found during the CASE-0008
   probes (`112308e`, `b1d0d73`) and the CASE-0003/0008 triage (`028784c`, `e9f9ca3`).
2. **`docs-spec-pins`** — tip `526ccd8`, plus this promotion note as the commit after it
   Everything in the factory branch (it is merged in as an ancestor) plus the pinned spec/reference
   layer, its `static.spec_pins` unit gate, and the accepted CASE-0009.

Because the docs branch contains the factory branch tip as an ancestor, promoting in this order makes
the second step a normal (or trivial) merge rather than a rebase. Nothing was merged to `main`.

## Evidence to check before promoting

**Factory branch (`e9f9ca3`)**

- `python factory/cli.py selftest --json` — 16/16 tests PASS.
- `python factory/cli.py check-static --json` — 8/8 static checks pass (branch predates the spec layer).
- Unit tick `RUN-20261212-171226-646381` — 12/12 pass (11 checks + report-only), including
  `unit.controller_selftest` (15 tests) and `static.context_budget` (injected ~6.5k tok of 40k).
- Integration acceptance `RUN-20261212-164428-f3e0d2` — PASS 73.7 fps (+2.6%), PID-scoped stops,
  user save tree unchanged; CASE-0005 accepted at `78e5ba7`.
- Shader acceptance `RUN-20261212-165323-eeb5a6` — dx12host 4/4 PASS, PIX artifact 328,509 B
  (`sha256 AC5BA369…`); CASE-0006 accepted. Controller acceptance `RUN-20261212-165352-b58806` —
  11/11; CASE-0007 accepted.
- CASE-0008 triage: 6/6 clean client sessions after an idle gap vs 4/4 hangs earlier; write-up in
  `docs/archive/TRIAGE-2026-12-12-DEVICE-HUNG.md`. Cases 0003/0008 stay open by design.
- Owner queue remains CASE-0002 and CASE-0004 (shipped defaults / visual quality) — not changed here.

**Docs branch (tip below)**

- Case 0009 accepted from clean-checkout unit run `RUN-20261212-172636-17a515` at candidate
  `7395463`: verdict pass 12/12, `static.spec_pins` pass (6 indexed sources / 1,304 docs /
  1,731 anchors in sync with `java-mod/gradle.properties`), `unit.controller_selftest` 16 tests,
  provenance `dirty=0`.
- `python scripts/specs.py verify --json` — 10/10 offline (installed `d3d12.h`, `javap 25.0.5.1`,
  Loom 26.4 jar oracles all present); `--online` was 15/15 at pin time (DirectX-Specs
  `c0f779a3`, Fabric docs `4cea4bd1`, Mojang 26.4 JSON sha1 `3a615621…`).
- `find "enhanced barriers"` resolves DirectX-Specs; `decl D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE`
  returns `0x400000` from the installed header.

## Owner gates (unchanged, nothing crossed)

- **Shipped defaults:** untouched (the renderer profile in `AGENTS.md` §4 remains the shipped all-on
  profile; no config default changed).
- **Visual quality:** untouched; no captured images were compared against the owner look in this batch.
- **Dependencies/SDKs:** none added or upgraded. The registry records that upstream Fabric API is
  `0.169.3+26.4.1` while the repo pins `0.169.2+26.4`; that upgrade remains an owner decision.
- **Merge to main:** not performed.

## Known open items handed back

- CASE-0003 `DEVICE_REMOVED` and CASE-0008 `DEVICE_HUNG` (0x887A0006) are triaged but not fixed; the
  current runs are clean, so there is no deterministic repro. Recurrence plan is in the triage doc.
- CASE-0001 sun-cone report-only known red, CASE-0002/CASE-0004 owner queue.
- `scripts/specs.py index` is the deliberate online re-pin (manual by design); `static.spec_pins`
  fails if `gradle.properties` moves without it.
- The readiness fixes change only how the factory waits for a launch; they do not change renderer code.
