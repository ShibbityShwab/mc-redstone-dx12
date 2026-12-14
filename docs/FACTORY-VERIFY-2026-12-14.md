# Factory verification — 2026-12-14 (CPU-only)

Scope: repo-local factory **CPU lane** on branch `redstone-render` at `ea3c773`
(`parity(W6): long-warm settle isolates RTGI radiance gap`). No GPU/client lease, no
Minecraft launch, no commit/push, no factory state or config edits. All commands were
read-only except the factory's own run artifacts under the gitignored `factory/runs/`.

Local time is Asia/Bangkok (UTC+7); factory timestamps are UTC (`Z`).

## Verdict

| # | Check | Command | Exit | Result |
|---|---|---|---|---|
| 1 | Factory status | `python factory/cli.py status --json` | 0 | 14 cases: 13 done, 1 cancelled, 0 open; no leases, no user hold; 10 runs before sweep |
| 2 | Context budget | `python factory/cli.py context --json` | 0 | injected 5,041 tok / 20,162 chars of the 40,000-char injected budget; warnings 0 |
| 3 | Doctor | `python factory/cli.py doctor --json` | 0 | 28 checks, **0 fail, 1 warn** (RDTS/RGP not installed) |
| 4 | Unit tier | `run start --tier unit` → `run wait` | 0 / 0 | **PASS**, 15/15 steps, 19.79 s (`RUN-20261214-123219-40cb01`) |
| 5 | Static contracts | `python factory/cli.py check-static --json` | 0 | **12/12 pass**, 0 fail |
| 6 | Spec registry (offline) | `python scripts/specs.py verify --json` | 0 | 10/10 pass, 0 warn |
| 7 | Rust formatting | `cargo fmt --all --check` (in `renderer/`) | 0 | clean |
| 8 | Rust workspace tests | `cargo test --workspace --no-fail-fast` (in `renderer/`) | **101** | 578 passed, **1 failed**, 54 ignored, 35 targets |

Overall: the factory CPU lane is green (checks 1–6). The one red (check 8) is an
**execution-environment artifact, not a renderer defect** — see below. No GPU/client
tier ran, so this report says nothing about device loss/hang, shader correctness,
visual parity or performance at `ea3c773`.

## Environment and tree state

* Windows, Python 3.12.10, Windows PowerShell 5.1.26100, git 2.56.0, rustc/cargo 1.100.0.
* At sweep start the tracked tree was clean; two pre-existing untracked scratch scripts
  (`_analyze_diag.py`, `_analyze_diag2.py`) were present. Factory `status` therefore
  reports `dirty=2`: this is **not** a `dirty=0` checkout and cannot back `case accept`.
* From 12:33:24 local another agent began editing this shared checkout (first changes:
  `rt_gbuffer.hlsl`, `Dx12AsyncContext.java`, `gbuffer_gpu.rs`, `Dx12BenchEntrypoint.java`,
  `bench.ps1`, plus a new `clear_value_probe_windows.rs`); edits continued while this
  report was written. Checks 1–6 and the full Rust suite finished by 12:33:15,
  **before** those edits; only the isolated re-run of the already-failing test executed
  against the edited tree.

## Unit tier detail (`RUN-20261214-123219-40cb01`)

`factory/runs/RUN-20261214-123219-40cb01/report.json` — verdict `pass`, 15 steps:

| Step | Key result |
|---|---|
| `unit.motion_harness` | HARNESS PASS, 0 failures (motion scenarios incl. reversed-Z/GL depth) |
| `unit.tex_copy_math` | RESULT: PASS, 122 checks, 0 failures |
| `unit.controller_selftest` | 25 factory CLI tests OK |
| `static.hlsl_embed_drift` | 3/3 embed headers match their HLSL source |
| `static.scenario_schema` | 44 scenario files valid, 5 warnings (below) |
| `static.scripts_present` | 11/11 harness scripts present |
| `static.factory_state` | policy + 14 case files valid |
| `static.context_budget` | 5,041 injected tok, within budget, 0 warnings |
| `static.factory_instance` | `DX12-26.4-factory` isolated (`FrozenAB2` only, user save excluded) |
| `static.client_kill_scope` | PID/ownership-only kill path verified |
| `static.sensors` | dx12host PASS-line + PIX capture contracts intact |
| `static.gfx_scenes` | `bench/scenes/arena-scenes.json` self-contained (3 scenarios) |
| `static.offline_launch` | restricted-handle `CreateProcess` lane wired; no account changes |
| `static.world_template` | resettable hash-verified world template + manifest |
| `static.spec_pins` | MC 26.4 / loader 0.20.1 / API 0.169.2+26.4 / Java 25 in sync |

Non-failing warnings:

1. `rt_sun_cone_live` is flagged "unknown profile key" in 4 scenarios
   (`popin.json`, `popin-hand.json`, `popin-hand-far.json`, `soak-clean.json`). It is a
   real key: written by `scripts/bench.ps1:146` and polled at runtime by
   `java-mod/.../Dx12RtShadowDriver.java:2511`. The scenario schema's known-key list does
   not include runtime-polled properties — a sensor gap, not a scenario bug.
2. `glass-probe-long.json` has `samples=10` outside 1..8; the runner clamps it.

## Rust workspace test failure (extra CPU check)

`surface_dump::tests::the_write_is_atomic_and_replaces_an_existing_file`
(`renderer/crates/native/src/surface_dump.rs:487`) panics in
`std::fs::create_dir_all(std::env::temp_dir())` with
`Os { code: 5, kind: PermissionDenied }`. It reproduces deterministically (0.00 s) and is
environmental, not renderer logic:

| Where the same binary runs | `%TEMP%` write |
|---|---|
| `renderer/target/debug/build/.../redstone_native-*.exe` | denied (`code 5`) |
| copy of that binary in `%TEMP%` | OK |
| small plain-Rust probe under `renderer/target/` | denied |
| same probe in `%TEMP%` / from a workspace-external path | OK |
| probe under `renderer/target/` writing **inside the workspace** | OK |

So binaries executed from inside this workspace are denied writes to `%TEMP%` while
workspace writes and host-executed binaries are fine. The suite is otherwise green:
**578 passed / 1 failed / 54 ignored** across 35 targets (32 ignored tests carry
"GPU lease required"). Treat the failure as a sandbox/TEMP artifact pending a clean-
environment rerun; do not file it as a renderer regression.

## Intentionally not run

* Tiers `shader`, `smoke`, `core`, `gfx`, `opt`, `integration` — all need a GPU/client
  lease and/or a Minecraft launch, and were out of scope.
* `tick --tier unit` — it creates/updates case files when a check fails. Used explicit
  `run start --tier unit` instead so the factory ledger stayed untouched.
* PIX/RGP capture, DLL build/deploy, client launch, offline-lane replay.
* `specs.py verify --online` (network) and the 32 GPU-lease-ignored cargo tests.
* `cargo test` is CPU-only but is **not** part of the factory unit tier; it was run
  manually, read-only, as an additional check.

## Most important risk

**A green CPU lane is the only thing verified at HEAD, and it carries no renderer
evidence.** The last GPU-lane pass is `RUN-20261213-012142-e840e4` (shader tier,
2026-12-13 01:21 local); the last smoke pass is 12/13 01:03 local. HEAD is **145 commits
past that shader run** (35 commits today), and the factory unit tier never compiles or
tests `renderer/` — its Rust suite, run manually, already shows one red test (environment)
and skips 32 tests behind a GPU lease. The next `shader`/`smoke`/`gfx` run on a clean
checkout is what would falsify this report; until then "CPU contracts intact" must not be
read as "the renderer works".

## Reproduce

From the repo root (`redstone-render` @ `ea3c773`, tracked tree clean):

```powershell
python factory/cli.py status --json
python factory/cli.py context --json
python factory/cli.py doctor --json
python factory/cli.py check-static --json
python scripts/specs.py verify --json

$run = python factory/cli.py run start --tier unit --json | ConvertFrom-Json
python factory/cli.py run wait --id $run.runId --json
python factory/cli.py run report --id $run.runId --json

cd renderer
cargo fmt --all --check
cargo test --workspace --no-fail-fast   # expect the one TEMP-denial failure here
```

Expected: checks above return exit 0 with `verdict: pass` for the unit run; the Rust
suite returns 101 only for `surface_dump::tests::the_write_is_atomic_and_replaces_an_existing_file`.
No GPU lease is requested by any of these commands.
