# Redstone Evaluation Command Center

A local-first evaluation loop and full-screen command center for Redstone Renderer.
No npm, no CDN, no database: Python standard library + static ES modules + existing bench/factory machinery.

## Start here

```powershell
# from the repo root
python eval/evalctl.py serve --host 127.0.0.1 --port 8765
# open http://127.0.0.1:8765/       (real live data)
# or   http://127.0.0.1:8765/?demo=1 (clearly badged preview when some areas are empty)
```

The server probes the real repository while running: the live `dll-diag.log` client telemetry,
newest run/game captures, factory reports, agent worktrees and eval jobs. Missing files simply
produce intentional empty states; they never break the page.

### Controls

- **F / Fullscreen button** — browser Fullscreen API (requires a real click/keypress; headless Chrome refuses it).
- **1–4** — Overview / Performance / Quality / Ops layout presets.
- **Layout** — show/hide tiles, reset layout. Layout, tile spans and order persist in `localStorage`.
- **Drag grip** or arrow keys on a focused grip — reorder tiles. **Size** cycles compact/wide/tall.
- **Maximize** or double-click a header — focus tile; **Esc** restores. Artifact click opens a lightbox (arrows navigate).
- **Perf lock** — pauses new performance jobs so you can play; clarity/correctness jobs can still run when no perf job is active.
- **New benchmark** — safe preview in demo mode, or quality/performance presets through the backend.
- **Space** — pause event autoscroll. **Esc** also closes the lightbox/maximized view.

## Evaluation lanes

| Kind | Treatment | Why |
|---|---|---|
| `performance` | **Global exclusive lock, capacity 1** | fps/timing measurements must not compete with another GPU client, quality capture, or background benchmark. Queued perf waits for running jobs to finish; while a perf job is running no other lane starts. |
| `quality` | Parallel up to `qualityParallel` | parity, image/mask captures and visual reviews can run concurrently (the existing bench parallel mode launches up to 3 instances with a VRAM guard). |
| `parity`, `correctness` | Parallel up to `qualityParallel` | deterministic output checks, unit tests, non-timing verification. |

Use `perfHold=true` (`POST /api/settings` or the header lock) to keep a human play session clear of perf jobs.
Cancellation is process-tree scoped on Windows; jobs owned by another runner process report that honestly and are not killed.

## Deterministic evaluation

**Flagship REDSTONE SHOWCASE:** six authored taxing environments / 27 fixed shots — Lumen Atrium,
Soul Forge, Crimson Horde (212 mobs + 10 armor stands), Redstone Foundry (570 lamps, dense block
entities), Crystalline Cavern (glass/water/ice) and Vista Skyloop (floating-arch flythrough) — live in
`eval/scenarios/showcase/` with `showcase-performance.json` and `showcase-quality.json` suites.
See `docs/BENCHMARK-SHOWCASE-2026-12-21.md` for the catalog, target bug surfaces, determinism contract
and first-run cautions. They are statically validated against the MC 26.4 jar; first in-world capture
and baseline recording are pending a quiet GPU window.

`eval/world-benchmark.json` pins:

- world `FrozenAB2`, tree SHA-256 `eafb3de89ac86778ed85ce01d63ea318cf35146dfb082eccf2868808f58a43a9`, 36 files / 9,484,368 bytes (fresh factory copy excludes players/logs);
- reset through `scripts/world-template.ps1 -Action install` (the factory tiers already do this before each launch; the user's own save is never touched);
- scenario `eval/scenarios/benchmark-tour.json`: camera `[68.16, 70.67, -300.81, 27.0, 31.65]`, world rules fixed, three stops in one launch — noon 6000, golden 9000, night 18000 — each with fixed warmup 180/sample 1 and a capture;
- explicit launch overrides in the suite (no scenario `profile` override): 2560×1440, render scale 100, all-on path trace/NRC-only/FG guard/shadows/RR/sky/lights/HDR, LOD 1024 quality 2. No implicit profile drift.

`eval/suites/nightly.json` is the production evaluation:

1. **quality-tour-parallel** — one command launching the tour on up to three parallel clients for images/masks (never for fps claims);
2. **perf-tour** — the same deterministic tour measured on the exclusive serial lane with `-GpuTiming`, 240 uncapped max fps, 2560×1440;
3. **unit-ffx / unit-eval** — CPU-only correctness checks in parallel with quality capture.

```powershell
python eval/evalctl.py plan --suite eval/suites/nightly.json
python eval/evalctl.py run  --suite eval/suites/nightly.json
python eval/evalctl.py status --json
```

Every job writes `.eval/jobs/<id>.json`, `.eval/jobs/<id>.log`, and appends `.eval/events.jsonl`.
Bench jobs record parsed `metrics` (fps, GPU frame mean, mask averages). Real launches append `.eval/launches.jsonl`.

### Fast launch

```powershell
python eval/evalctl.py launch --profile playable --dry-run   # show exact command, launch nothing
python eval/evalctl.py launch --profile playable            # prebuilt -NoBuild, smoke-fps scenario, KeepClient
```

The launch path reuses the proven PID-scoped `scripts/bench.ps1 -NoBuild -KeepClient -PidScoped` machinery
(no compile, no deploy, single in-world launch). Profiles: `playable`, `performance`, `quality`
(see `eval/lib/benchcmd.py`). Launch timing and command are logged.

### Safe demo

```powershell
python eval/evalctl.py run --suite eval/suites/demo.json
python eval/evalctl.py demo --scenario quick   # or POST /api/demo while the server is running
```

The demo suite uses CPU-only Python jobs to prove the scheduler: correctness jobs overlap up to capacity;
performance jobs never overlap any other job. The dashboard's `?demo=1` preview is explicitly badged and never replaces real data.

## Architecture

| Path | Responsibility |
|---|---|
| `eval/evalctl.py` | CLI entry: `serve`, `plan`, `run`, `launch`, `status`, `selftest`, `demo` |
| `eval/lib/runner.py` | lane scheduler, process-tree cancellation, atomic job state, events, logs |
| `eval/lib/benchcmd.py` | safe argv construction for bench/launch; no shell strings |
| `eval/lib/probes.py` | fault-tolerant live host probes: client telemetry, captures, runs, worktrees |
| `eval/center_server.py` | ThreadingHTTPServer + JSON API + static serving + artifact allow-list |
| `eval/tests/` | 47 offline tests (parallelism/exclusivity, dry-run argv, cancel tree, API, traversal denial) |
| `eval/web/` | zero-dependency mission-control frontend |
| `eval/suites/`, `eval/scenarios/`, `eval/world-benchmark.json` | suite/scene definitions and deterministic world pin |
| `scripts/worker-isolation.ps1`, `scripts/worker-lock.ps1` | isolated per-worker Gradle/Loom caches + exclusive resource lock |

Runtime data is written to `.eval/` (git-ignored). The server never edits game files or user saves.

## API quick reference

- `GET /api/health`, `GET /api/state?after=<seq>`, `GET /api/events?after=<seq>`
- `POST /api/jobs` (single job or `{job}`/`{jobs}`), `POST /api/jobs/<id>/cancel`
- `POST /api/settings {"perfHold":true}`, `POST /api/demo {"scenario":"quick"}`
- `GET /api/artifact?path=<repo-relative>` restricted to `.eval/`, `bench/`, `factory/runs/`, `factory/tmp/`, `docs/evidence/`, `eval/web/` with image/text/json MIME types; traversal/symlink escapes denied.

See `eval/CONTRACT.md` for exact shapes.

## Verification

```powershell
python eval/evalctl.py selftest          # 47 tests, OK
python eval/evalctl.py plan --suite eval/suites/nightly.json
python eval/evalctl.py run --suite eval/suites/demo.json
node --check eval/web/app.js
```

The real command center was exercised against this repository on 2026-12-21: `/api/state` reported the
live factory client (~38.8 rendered / 77.6 presented fps at the time), 12 factory runs, 12 media artifacts,
4 worktrees. The recorded screenshot is `docs/evidence/eval-command-center-20261221.png` (1920×1080,
real backend plus simulated demo jobs). Chrome/CDP checks confirmed no page scroll at 1920×1080 and zero
console errors. Fullscreen and physical drag have standard-browser/API limitations documented by the frontend validation.

## Parallel worker safety

Gradle/Loom caches are **not** safe to share between concurrent worktree builds. The isolation incident
and runbook are in `docs/WORKER-ISOLATION-2026-12-21.md`:

- each worker gets persistent `.agents/workers/<id>/gradle-user`, `project-gradle`, `cargo-target`, `tmp`;
- `scripts/worker-isolation.ps1 -Action init|status|build-java|test-java|build-rust|clean -Worker <id>` routes every build to its own caches;
- the verified golden caches are copied once (~1.1 GiB per worker, measured 3.1 s), reused across tasks, and never mutated by isolated builds;
- `scripts/worker-lock.ps1 -Name gpu` / client locks protect exclusive resources; the evaluation runner's performance lane and factory lease are separate layers for the same rule.

Use this tool for any future swarm that needs concurrent Java builds; read-only reviews, docs, UI and separate Rust crates remain parallel-safe.
