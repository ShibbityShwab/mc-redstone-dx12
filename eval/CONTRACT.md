# Redstone Command Center — build contract (v1)

All paths are repo-relative. Python 3.11+ standard library only. No server framework or npm build.
The UI is static ES modules served by `eval/center_server.py`.

## Files and ownership

- Backend owner: `eval/center_server.py`, `eval/evalctl.py`, `eval/lib/**`, `eval/tests/**` (Python only).
- Frontend owner: `eval/web/**`.
- Lead owns `eval/CONTRACT.md`, `eval/suites/**`, `eval/scenarios/**`, `eval/README.md`, integration tests/docs.
- Runtime state lives in `.eval/` (git-ignored): `jobs/`, `events.jsonl`, `settings.json`, `artifacts/`.

## CLI (`python eval/evalctl.py ...`)

- `serve [--host 127.0.0.1] [--port 8765] [--open]`
- `plan --suite eval/suites/<name>.json` — validate and print JSON plan; launch nothing.
- `run --suite <path> [--dry-run] [--tag <prefix>]` — run suite through lane scheduler.
- `launch --profile playable|performance|quality [--instance DX12-26.4-factory] [--dry-run]`
  fastest in-world launch through existing `scripts/bench.ps1` machinery (`-NoBuild`, smoke-fps,
  `-KeepClient -PidScoped`); records launch timing.
- `status [--json]` — active jobs/runs summary.
- `selftest` — run Python unit tests offline (no client/GPU).

## Suite JSON

```json
{
  "schema": "redstone.eval.suite/1",
  "name": "nightly",
  "description": "...",
  "qualityParallel": 2,
  "jobs": [
    {"id":"perf-garden","kind":"performance","title":"Garden fps","type":"bench",
     "mode":"matrix","scenarios":"bench/scenarios/garden-artifact.json","tag":"eval-garden",
     "maxFps":240,"winWidth":2560,"winHeight":1440,"overrides":"..."},
    {"id":"quality-ab","kind":"quality","title":"Quality A/B","type":"bench",
     "mode":"parallel","instances":2,"scenarios":"bench/scenarios/smoke-fps.json","tag":"eval-quality"},
    {"id":"unit","kind":"correctness","title":"Unit tests","type":"command",
     "argv":["python","-c","print('ok')"]}
  ]
}
```

Kinds: `performance` (fps/timing) is **strictly serial and exclusive**: while one runs no other
GPU/client job may run. `quality`, `parity`, `correctness` may run concurrently up to
`qualityParallel` (default 2, clamp 1..3). Unknown kind is a validation error. `type:"bench"`
expands to `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/bench.ps1 ...` with
`-NoBuild` default true. `type:"command"` runs `argv` directly. No shell=True.

## Job record (`GET /api/state` → `jobs[]`)

```json
{"id":"...","title":"...","kind":"performance","lane":"performance","status":"queued|running|passed|failed|cancelled",
 "progress":null,"createdAt":"ISO","startedAt":"ISO|null","finishedAt":"ISO|null","durationSec":12.3,
 "exitCode":0,"logPath":".eval/jobs/<id>.log","artifact":"...","worker":"center",
 "metrics":{"fps":51.2,"gpuFrameMs":18.4,"maskRaw":0.95,"maskResolved":0.99},
 "tags":["..."],"error":null}
```

## HTTP API

- `GET /` and `/web/*` → frontend files; `GET /api/health` → `{ok,version,now}`.
- `GET /api/state?after=<eventSeq>` → snapshot:
  ```json
  {"schema":"redstone.eval.snapshot/1","now":"ISO","generatedAt":"ISO",
   "center":{"version":"...","uptimeSec":1,"repoRoot":"...","perfHold":false},
   "summary":{"running":0,"queued":0,"passed":0,"failed":0,"activeClients":0,"qualitySlots":2},
   "lanes":{"performance":{"capacity":1,"running":[]},"quality":{"capacity":2,"running":[]},"correctness":{"capacity":2,"running":[]}},
   "jobs":[],"clients":[{"id":"...","name":"...","pid":1234,"running":true,"tag":"...","fps":65.2,"presentedFps":130.1,"guard":"released","updatedAt":"ISO"}],
   "runs":[{"runId":"RUN-...","tier":"smoke","status":"pass","verdict":"pass","durationSec":142.9,"finishedAt":"ISO","reportPath":"..."}],
   "workers":[{"id":"...","branch":"...","path":"...","dirty":0,"lastCommit":"...","status":"idle|building|active"}],
   "media":[{"id":"...","label":"...","url":"/api/artifact?path=...","capturedAt":"ISO","source":"..."}],
   "events":[{"seq":1,"ts":"ISO","level":"info|ok|warn|error","source":"runner|client|factory|worker","message":"..."}],
   "metrics":{"fps":[],"gpuFrameMs":[]}}
  ```
- `GET /api/events?after=N` → `{events:[...],lastSeq:N}`.
- `POST /api/jobs` body = job/spec subset → `{ok,id}`; `POST /api/jobs/<id>/cancel` → `{ok}`.
  `POST /api/demo` optional `{scenario}` starts a safe scripted demo runner (no GPU/client needed).
- `GET /api/artifact?path=<repo-relative>` → file with strict allow-list (repo root; deny `..`;
  text/plain, image/png, image/jpeg, application/json, text/css, application/javascript, text/html).
  Only `.eval/`, `bench/`, `factory/runs/`, `factory/tmp/`, `docs/evidence/`, `eval/web/` are readable.
- `POST /api/settings` `{perfHold:true|false}` → persist `.eval/settings.json`; when true, runner
  holds new performance jobs (quality/correctness may still queue if no perf active).

## Live probes (backend)

- Jobs: `.eval/jobs/*.json` + `.eval/events.jsonl`.
- Existing factory runs: newest `factory/runs/RUN-*/report.json` (cap ~12).
- Client: parse last `[dx12-fg] stats:` lines of `dll-diag.log` for rendered/presented/uplift/guard;
  latest `factory/runs/*/watch/sample-*.png` + newest `bench/*-*.png` for media (cap ~12, cache
  directory scan; never read huge logs fully on each polling request — tail from end).
- LOD/locality line optional in client detail; ignore when absent.
- Workers: `.agents/worktrees/*/` + `.agents/workers/*/env.json` when present; else show center.
- Keep probes fault-tolerant: missing files/dirs → empty arrays, never HTTP 500.

## Frontend

Full-screen dark "mission control": header with live clock, connection light, repo/branch, fps lock
toggle, fullscreen button, layout presets. A **drag-and-drop / resizable tiled board** with tiles for
Live Client (screenshot + fps/presented/guard), Performance lane (exclusive lock + fps chart),
Quality lane (parallel slots/jobs), Benchmark Runs, Agent Workstreams, Artifacts gallery/lightbox,
Event stream/log tail. Tiles support maximize/restore, compact/wide/tall resize (grid column/row
span), reorder by drag, hide/show via layout menu; persist layout in `localStorage`; sensible default
fills a 1920×1080 full-screen viewport with no page scroll. Use only local assets/fonts (no CDN);
CSS variables; orange/red accent + teal/blue status, clean typographic hierarchy, subtle grid/glow,
accessible contrast/focus, reduced-motion support. Poll `/api/state` every 1000 ms, handle offline
gracefully with last-known data and retry. Must render a meaningful demo state when no live jobs
exist (from real scan results), and show empty states intentionally rather than blank tiles.

### Review hook for screenshots/tests

If `?demo=1` is present, frontend may fill missing visual areas with a polished clearly-labeled
synthetic preview (never mutate server data; show `DEMO PREVIEW` badge). Real server mode remains
default. Export `window.__EVAL_CENTER__ = {version}` for smoke tests.
