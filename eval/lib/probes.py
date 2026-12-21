"""Fault-tolerant live probes for the Redstone Command Center snapshot.

Every probe reads real filesystem state and returns partial/empty data on any
error - a snapshot must never answer HTTP 500 because a log, directory or
report is missing or malformed. Large logs (dll-diag.log is ~180 MB) are only
ever read from the tail. Directory scans are cached for about a second (worker
git probes slightly longer) so polling ``/api/state`` every second stays cheap
and does not block the request thread for long.
"""
from __future__ import annotations

import fnmatch
import json
import os
import re
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Callable
from urllib.parse import quote

from .benchcmd import sanitize_tag
from .common import (
    DEFAULT_QUALITY_PARALLEL,
    SNAPSHOT_SCHEMA,
    VERSION,
    EventLog,
    is_int,
    is_pid_alive,
    iso_from_epoch,
    iso_now,
    read_json,
    rel_posix,
    tail_lines,
    to_float,
)

MAX_RUNS = 12
MAX_MEDIA = 12
MAX_EVENTS = 200
DIAG_TAIL_BYTES = 262144
FACTORY_DIR = "factory"

_STATS_LINE_RE = re.compile(r"\[t=\s*([0-9]+(?:\.[0-9]+)?)ms\].*?\[dx12-fg\]\s+stats:\s*(.+)$")
_PNG_BENCH_RE = re.compile(r"^.+\.png$", re.IGNORECASE)


# ---------------------------------------------------------------------------
# dll-diag.log stats parsing
# ---------------------------------------------------------------------------
def parse_stats_line(line: str) -> tuple[float, dict[str, str]] | None:
    """Parse one ``[t=...ms] [dx12-fg] stats: k=v ...`` line."""
    match = _STATS_LINE_RE.search(line)
    if not match:
        return None
    t_ms = float(match.group(1))
    kvs: dict[str, str] = {}
    for token in match.group(2).split():
        if "=" in token:
            key, _, value = token.partition("=")
            kvs[key] = value
    return t_ms, kvs


def _num(kvs: dict[str, str], key: str) -> float | None:
    value = kvs.get(key)
    if value is None:
        return None
    return to_float(value.rstrip("xX%"))


def read_diag_stats(diag_path: Path, *, fresh_sec: float = 25.0) -> dict[str, Any] | None:
    """Read the last two stats lines from the tail of dll-diag.log.

    Returns None when the log is missing or has no stats line.
    """
    try:
        if not diag_path.is_file():
            return None
        lines = tail_lines(diag_path, max_bytes=DIAG_TAIL_BYTES)
    except OSError:
        return None
    parsed: list[tuple[float, dict[str, str]]] = []
    for line in reversed(lines):
        item = parse_stats_line(line)
        if item is not None:
            parsed.append(item)
            if len(parsed) == 2:
                break
    if not parsed:
        return None
    try:
        mtime = diag_path.stat().st_mtime
    except OSError:
        mtime = None
    latest_t, latest = parsed[0]
    prev = parsed[1] if len(parsed) > 1 else None
    age = (time.time() - mtime) if mtime is not None else None
    fresh = age is not None and age <= fresh_sec
    fps = None
    presented_fps = None
    if prev is not None and fresh:
        prev_t, prev_kvs = prev
        dt = (latest_t - prev_t) / 1000.0
        if dt > 0:
            r0, r1 = _num(prev_kvs, "rendered"), _num(latest, "rendered")
            p0, p1 = _num(prev_kvs, "presented"), _num(latest, "presented")
            if r0 is not None and r1 is not None and r1 >= r0:
                fps = round((r1 - r0) / dt, 1)
            if p0 is not None and p1 is not None and p1 >= p0:
                presented_fps = round((p1 - p0) / dt, 1)
    result: dict[str, Any] = {
        "fps": fps,
        "presentedFps": presented_fps,
        "guard": latest.get("guard") or "unknown",
        "statsAt": iso_from_epoch(mtime) if mtime is not None else None,
        "fresh": bool(fresh),
    }
    for key in ("rendered", "presented", "generated", "frameID", "prepareFail", "prepareOk", "hudFailures"):
        val = _num(latest, key)
        if val is not None:
            result[key] = int(val) if val == int(val) else val
    uplift = _num(latest, "uplift")
    if uplift is not None:
        result["uplift"] = uplift
    result["guardRotDeg"] = _num(latest, "guardRotDeg")
    result["guardTransBlocks"] = _num(latest, "guardTransBlocks")
    return result


def _git(path: Path, args: list[str], timeout: float = 2.0) -> str | None:
    try:
        kwargs: dict[str, Any] = {
            "cwd": str(path),
            "stdin": subprocess.DEVNULL,
            "stdout": subprocess.PIPE,
            "stderr": subprocess.DEVNULL,
            "timeout": timeout,
            "check": False,
        }
        if os.name == "nt":
            kwargs["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        proc = subprocess.run(["git"] + args, **kwargs)
        if proc.returncode != 0:
            return None
        return proc.stdout.decode("utf-8", errors="replace").strip()
    except Exception:
        return None


class Probes:
    def __init__(self, repo_root: Path | str, eval_dir: Path | str | None = None, *, cache_ttl: float = 1.0):
        self.repo_root = Path(repo_root).resolve()
        self.eval_dir = Path(eval_dir).resolve() if eval_dir is not None else self.repo_root / ".eval"
        self.events = EventLog(self.eval_dir / "events.jsonl")
        self.cache_ttl = float(cache_ttl)
        self._cache: dict[str, tuple[float, Any]] = {}
        self._cache_lock = threading.Lock()
        self._key_locks: dict[str, threading.Lock] = {}

    # ------------------------------------------------------------------
    # Cache helpers
    # ------------------------------------------------------------------
    def _key_lock(self, key: str) -> threading.Lock:
        with self._cache_lock:
            lock = self._key_locks.get(key)
            if lock is None:
                lock = threading.Lock()
                self._key_locks[key] = lock
            return lock

    def _cached(self, key: str, ttl: float, fn: Callable[[], Any]) -> Any:
        now = time.monotonic()
        with self._cache_lock:
            entry = self._cache.get(key)
            if entry is not None and now - entry[0] < ttl:
                return entry[1]
        with self._key_lock(key):
            now = time.monotonic()
            with self._cache_lock:
                entry = self._cache.get(key)
                if entry is not None and now - entry[0] < ttl:
                    return entry[1]
            try:
                value = fn()
            except Exception:
                value = None
            with self._cache_lock:
                self._cache[key] = (time.monotonic(), value)
            return value

    # ------------------------------------------------------------------
    # Jobs (.eval/jobs/*.json)
    # ------------------------------------------------------------------
    def read_jobs(self) -> list[dict[str, Any]]:
        jobs: list[dict[str, Any]] = []
        try:
            entries = list(os.scandir(self.eval_dir / "jobs"))
        except OSError:
            return jobs
        for entry in entries:
            name = entry.name
            if not name.endswith(".json") or name.startswith("."):
                continue
            try:
                if not entry.is_file():
                    continue
                data = read_json(Path(entry.path), default=None)
            except OSError:
                continue
            if isinstance(data, dict) and isinstance(data.get("id"), str) and isinstance(data.get("status"), str):
                jobs.append(data)
        jobs.sort(key=lambda j: (str(j.get("createdAt") or ""), str(j.get("id") or "")))
        return jobs

    def read_perf_hold(self) -> bool:
        data = read_json(self.eval_dir / "settings.json", default=None)
        if isinstance(data, dict) and isinstance(data.get("perfHold"), bool):
            return bool(data["perfHold"])
        return False

    # ------------------------------------------------------------------
    # Factory runs
    # ------------------------------------------------------------------
    def _read_runs(self) -> list[dict[str, Any]]:
        runs_dir = self.repo_root / FACTORY_DIR / "runs"
        try:
            entries = []
            for entry in os.scandir(runs_dir):
                if not (entry.is_dir() and entry.name.startswith("RUN-")):
                    continue
                try:
                    report_mtime = (Path(entry.path) / "report.json").stat().st_mtime
                except OSError:
                    continue
                entries.append((report_mtime, entry))
            entries.sort(key=lambda item: item[0], reverse=True)
        except OSError:
            return []
        runs: list[dict[str, Any]] = []
        for stat_mtime, entry in entries[:80]:
            run_dir = Path(entry.path)
            report_path = run_dir / "report.json"
            if not report_path.is_file():
                continue
            report = read_json(report_path, default=None)
            if not isinstance(report, dict):
                continue
            run_meta = read_json(run_dir / "run.json", default={})
            if not isinstance(run_meta, dict):
                run_meta = {}
            verdict = report.get("verdict") or run_meta.get("verdict") or "unknown"
            status = run_meta.get("status") or report.get("status") or verdict
            duration = report.get("durationSec")
            if duration is None:
                duration = run_meta.get("durationSec")
            duration_val = to_float(duration)
            runs.append(
                {
                    "runId": report.get("runId") or run_meta.get("runId") or entry.name,
                    "tier": report.get("tier") or run_meta.get("tier") or "unknown",
                    "status": status,
                    "verdict": verdict,
                    "durationSec": round(duration_val, 2) if duration_val is not None else None,
                    "finishedAt": report.get("finishedAt")
                    or run_meta.get("finishedAt")
                    or iso_from_epoch(stat_mtime),
                    "reportPath": report.get("reportPath") or rel_posix(report_path, self.repo_root),
                }
            )
            if len(runs) >= MAX_RUNS:
                break
        return runs

    def read_runs(self) -> list[dict[str, Any]]:
        value = self._cached("runs", self.cache_ttl, self._read_runs)
        return value if isinstance(value, list) else []

    # ------------------------------------------------------------------
    # Live client (factory client state + dll-diag.log stats tail)
    # ------------------------------------------------------------------
    def _client_state_candidates(self) -> list[tuple[float, Path]]:
        candidates: list[tuple[float, Path]] = []
        tmp_dir = self.repo_root / FACTORY_DIR / "tmp"
        try:
            for entry in os.scandir(tmp_dir):
                name = entry.name
                if not fnmatch.fnmatch(name.lower(), "client-*.json"):
                    continue
                if name.lower().endswith(".stopped.json") or not entry.is_file():
                    continue
                try:
                    candidates.append((entry.stat().st_mtime, Path(entry.path)))
                except OSError:
                    continue
        except OSError:
            pass
        runs_dir = self.repo_root / FACTORY_DIR / "runs"
        try:
            run_entries = [e for e in os.scandir(runs_dir) if e.is_dir() and e.name.startswith("RUN-")]
            run_entries.sort(key=lambda e: e.stat().st_mtime, reverse=True)
            for entry in run_entries[:30]:
                state = Path(entry.path) / "client-state.json"
                try:
                    if state.is_file():
                        candidates.append((state.stat().st_mtime, state))
                except OSError:
                    continue
        except OSError:
            pass
        candidates.sort(key=lambda item: item[0], reverse=True)
        return candidates

    def _read_clients(self) -> list[dict[str, Any]]:
        diag_path = self.repo_root / "dll-diag.log"
        stats = read_diag_stats(diag_path)
        seen_instances: set[str] = set()
        clients: list[dict[str, Any]] = []
        now = time.time()
        for mtime, path in self._client_state_candidates():
            state = read_json(path, default=None)
            if not isinstance(state, dict):
                continue
            instance = state.get("instance") or path.stem
            if not isinstance(instance, str) or instance in seen_instances:
                continue
            seen_instances.add(instance)
            pid = state.get("gamePid")
            alive = is_pid_alive(pid)
            # A client state file for an instance that exited long ago is not
            # useful clutter; keep recently stopped files visible as offline.
            if not alive and (now - mtime) > 3600:
                continue
            attach_stats = bool(alive) and stats is not None and not any(c["running"] for c in clients)
            client: dict[str, Any] = {
                "id": f"{instance}:{pid}",
                "name": instance,
                "pid": pid if is_int(pid) else None,
                "running": bool(alive),
                "tag": state.get("tag") or ("live" if alive else "stopped"),
                "fps": None,
                "presentedFps": None,
                "guard": "unknown",
                "updatedAt": iso_from_epoch(mtime),
                "instance": instance,
            }
            if attach_stats and stats is not None:
                client["fps"] = stats.get("fps") if stats.get("fresh") else None
                client["presentedFps"] = stats.get("presentedFps") if stats.get("fresh") else None
                client["guard"] = stats.get("guard") or "unknown"
                client["updatedAt"] = stats.get("statsAt") or client["updatedAt"]
                for key in ("rendered", "presented", "generated", "uplift", "prepareFail", "hudFailures", "frameID"):
                    if key in stats:
                        client[key] = stats[key]
                client["statsFresh"] = bool(stats.get("fresh"))
            clients.append(client)
            if len(clients) >= 4:
                break
        return clients

    def read_clients(self) -> list[dict[str, Any]]:
        value = self._cached("clients", self.cache_ttl, self._read_clients)
        return value if isinstance(value, list) else []

    # ------------------------------------------------------------------
    # Agent workstreams
    # ------------------------------------------------------------------
    def _read_workers(self) -> list[dict[str, Any]]:
        workers: list[dict[str, Any]] = []
        by_id: dict[str, dict[str, Any]] = {}
        now = time.time()
        worktrees_dir = self.repo_root / ".agents" / "worktrees"
        try:
            entries = [e for e in os.scandir(worktrees_dir) if e.is_dir() and not e.name.startswith(".")]
        except OSError:
            entries = []
        for entry in entries[:12]:
            wt_path = Path(entry.path)
            with_git = wt_path / ".git"
            branch = None
            dirty = 0
            last_commit = ""
            commit_epoch: float | None = None
            if with_git.exists():
                # Two git processes per worktree: `status --branch` gives branch +
                # dirty count together, and one log call gives hash + commit time.
                status_text = _git(wt_path, ["status", "--porcelain=v1", "--branch"], timeout=1.8)
                if status_text is not None:
                    status_lines = status_text.splitlines()
                    head_line = status_lines[0] if status_lines and status_lines[0].startswith("## ") else ""
                    if head_line:
                        head = head_line[3:].split("...")[0].strip()
                        if head.startswith("No commits yet on "):
                            head = head[len("No commits yet on "):].strip()
                        branch = head or None
                    dirty = len([
                        line for line in status_lines
                        if line.strip() and not line.startswith("## ")
                    ])
                log_text = _git(wt_path, ["log", "-1", "--format=%h%x1f%ct"], timeout=1.5)
                if log_text:
                    parts = log_text.split("\x1f")
                    last_commit = parts[0].strip()
                    if len(parts) > 1:
                        commit_epoch = to_float(parts[1].strip())
            status = "active" if (dirty > 0 or (commit_epoch is not None and now - commit_epoch < 900)) else "idle"
            worker = {
                "id": entry.name,
                "branch": branch or "unknown",
                "path": rel_posix(wt_path, self.repo_root),
                "dirty": dirty,
                "lastCommit": last_commit,
                "status": status,
            }
            workers.append(worker)
            by_id[entry.name] = worker
        workers_dir = self.repo_root / ".agents" / "workers"
        try:
            worker_entries = [e for e in os.scandir(workers_dir) if e.is_dir()]
        except OSError:
            worker_entries = []
        for entry in worker_entries[:12]:
            env = read_json(Path(entry.path) / "env.json", default=None)
            if not isinstance(env, dict):
                continue
            wid = env.get("id") or entry.name
            if not isinstance(wid, str):
                continue
            env_status = env.get("status") if env.get("status") in ("idle", "building", "active") else None
            if wid in by_id:
                if env_status:
                    by_id[wid]["status"] = env_status
                continue
            worker = {
                "id": wid,
                "branch": env.get("branch") if isinstance(env.get("branch"), str) else "unknown",
                "path": env.get("path") if isinstance(env.get("path"), str) else rel_posix(Path(entry.path), self.repo_root),
                "dirty": int(env.get("dirty") or 0) if is_int(env.get("dirty")) else 0,
                "lastCommit": env.get("lastCommit") if isinstance(env.get("lastCommit"), str) else "",
                "status": env_status or "active",
            }
            workers.append(worker)
            by_id[wid] = worker
        if not workers:
            # No worktrees/workers present: show the center itself.
            status_text = _git(self.repo_root, ["status", "--porcelain=v1", "--branch"], timeout=1.8) or ""
            status_lines = status_text.splitlines()
            branch = "unknown"
            if status_lines and status_lines[0].startswith("## "):
                branch = status_lines[0][3:].split("...")[0].strip() or "unknown"
            porcelain = "\n".join(
                line for line in status_lines if line.strip() and not line.startswith("## ")
            )
            log_text = _git(self.repo_root, ["log", "-1", "--format=%h"], timeout=1.2) or ""
            commit = log_text.split("\x1f")[0].strip()
            workers.append(
                {
                    "id": "center",
                    "branch": branch,
                    "path": ".",
                    "dirty": len([line for line in porcelain.splitlines() if line.strip()]),
                    "lastCommit": commit,
                    "status": "active",
                }
            )
        return workers[:16]

    def read_workers(self) -> list[dict[str, Any]]:
        value = self._cached("workers", max(self.cache_ttl, 4.0), self._read_workers)
        return value if isinstance(value, list) else []

    # ------------------------------------------------------------------
    # Media gallery
    # ------------------------------------------------------------------
    def _read_media(self) -> list[dict[str, Any]]:
        candidates: list[tuple[float, Path, str, str]] = []
        runs_dir = self.repo_root / FACTORY_DIR / "runs"
        try:
            run_entries = [e for e in os.scandir(runs_dir) if e.is_dir() and e.name.startswith("RUN-")]
            run_entries.sort(key=lambda e: e.stat().st_mtime, reverse=True)
            for entry in run_entries[:MAX_RUNS * 2]:
                watch = Path(entry.path) / "watch"
                try:
                    samples = [
                        s
                        for s in os.scandir(watch)
                        if s.is_file() and fnmatch.fnmatch(s.name.lower(), "sample-*.png")
                    ]
                except OSError:
                    continue
                for sample in samples[:4]:
                    try:
                        candidates.append(
                            (sample.stat().st_mtime, Path(sample.path), f"{entry.name} / {sample.name}", "factory-run")
                        )
                    except OSError:
                        continue
        except OSError:
            pass
        bench_dir = self.repo_root / "bench"
        try:
            bench_pngs = [
                e
                for e in os.scandir(bench_dir)
                if e.is_file() and "-" in e.name and _PNG_BENCH_RE.match(e.name)
            ]
            bench_pngs.sort(key=lambda e: e.stat().st_mtime, reverse=True)
            for entry in bench_pngs[:MAX_MEDIA]:
                try:
                    candidates.append(
                        (entry.stat().st_mtime, Path(entry.path), f"bench / {entry.name}", "bench")
                    )
                except OSError:
                    continue
        except OSError:
            pass
        candidates.sort(key=lambda item: item[0], reverse=True)
        media: list[dict[str, Any]] = []
        seen: set[str] = set()
        for mtime, path, label, source in candidates:
            rel = rel_posix(path, self.repo_root)
            if rel in seen:
                continue
            seen.add(rel)
            media.append(
                {
                    "id": rel,
                    "label": label,
                    "url": "/api/artifact?path=" + quote(rel, safe="/"),
                    "capturedAt": iso_from_epoch(mtime),
                    "source": source,
                }
            )
            if len(media) >= MAX_MEDIA:
                break
        return media

    def read_media(self) -> list[dict[str, Any]]:
        value = self._cached("media", self.cache_ttl, self._read_media)
        return value if isinstance(value, list) else []

    # ------------------------------------------------------------------
    # Events / metrics
    # ------------------------------------------------------------------
    def read_events(self, after: int = 0, limit: int = MAX_EVENTS) -> tuple[list[dict[str, Any]], int]:
        try:
            return self.events.read_after(after, limit=limit)
        except Exception:
            return [], after if is_int(after) else 0

    def _fallback_metrics(self) -> dict[str, list[float]]:
        fps: list[float] = []
        gpu: list[float] = []
        bench_dir = self.repo_root / "bench"
        try:
            files = [
                e
                for e in os.scandir(bench_dir)
                if e.is_file() and e.name.startswith("matrix-") and e.name.endswith(".jsonl")
            ]
            files.sort(key=lambda e: e.stat().st_mtime, reverse=True)
        except OSError:
            return {"fps": [], "gpuFrameMs": []}
        for entry in files[:3]:
            for line in tail_lines(Path(entry.path), max_bytes=65536):
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if not isinstance(row, dict):
                    continue
                if row.get("fpsValid") is not False:
                    fps_val = to_float(row.get("fps"))
                    if fps_val is not None:
                        fps.append(round(fps_val, 3))
                gpu_val = to_float(row.get("gpuFrameMs"))
                if gpu_val is not None:
                    gpu.append(round(gpu_val, 3))
        return {"fps": fps[-24:], "gpuFrameMs": gpu[-24:]}

    def read_metrics_arrays(self, jobs: list[dict[str, Any]]) -> dict[str, list[float]]:
        fps: list[float] = []
        gpu: list[float] = []
        for job in sorted(jobs, key=lambda j: str(j.get("createdAt") or "")):
            metrics = job.get("metrics")
            if not isinstance(metrics, dict):
                continue
            fps_val = to_float(metrics.get("fps"))
            if fps_val is not None:
                fps.append(fps_val)
            gpu_val = to_float(metrics.get("gpuFrameMs"))
            if gpu_val is not None:
                gpu.append(gpu_val)
        if fps or gpu:
            return {"fps": fps, "gpuFrameMs": gpu}
        fallback = self._cached("fallback-metrics", self.cache_ttl, self._fallback_metrics)
        if isinstance(fallback, dict):
            return {"fps": list(fallback.get("fps") or []), "gpuFrameMs": list(fallback.get("gpuFrameMs") or [])}
        return {"fps": [], "gpuFrameMs": []}

    # ------------------------------------------------------------------
    # Snapshot
    # ------------------------------------------------------------------
    def snapshot(
        self,
        runner: Any | None = None,
        *,
        after: int = 0,
        uptime_sec: float = 0.0,
        version: str = VERSION,
    ) -> dict[str, Any]:
        now = iso_now()
        # --- jobs: disk is the source of truth (covers CLI runs); overlay the
        # in-memory runner records (same or newer) when one is supplied.
        try:
            disk_jobs = self.read_jobs()
        except Exception:
            disk_jobs = []
        jobs_by_id: dict[str, dict[str, Any]] = {}
        for job in disk_jobs:
            try:
                jobs_by_id[str(job.get("id"))] = job
            except Exception:
                continue
        if runner is not None:
            try:
                for job in runner.list_jobs():
                    jobs_by_id[str(job.get("id"))] = job
            except Exception:
                pass
        jobs = sorted(jobs_by_id.values(), key=lambda j: (str(j.get("createdAt") or ""), str(j.get("id") or "")))
        if len(jobs) > 400:
            jobs = jobs[-400:]

        # --- settings / capacity
        perf_hold = False
        quality_slots = DEFAULT_QUALITY_PARALLEL
        if runner is not None:
            try:
                perf_hold = bool(runner.perf_hold)
            except Exception:
                perf_hold = self.read_perf_hold()
            try:
                quality_slots = int(runner.quality_parallel)
            except Exception:
                quality_slots = DEFAULT_QUALITY_PARALLEL
        else:
            perf_hold = self.read_perf_hold()
        quality_slots = max(1, min(3, quality_slots))

        running = [j for j in jobs if j.get("status") == "running"]
        lanes = {
            "performance": {
                "capacity": 1,
                "running": [j.get("id") for j in running if j.get("kind") == "performance"],
            },
            "quality": {
                "capacity": quality_slots,
                "running": [j.get("id") for j in running if j.get("kind") in ("quality", "parity")],
            },
            "correctness": {
                "capacity": quality_slots,
                "running": [j.get("id") for j in running if j.get("kind") == "correctness"],
            },
        }

        def safe(fn: Callable[[], Any], default: Any) -> Any:
            try:
                value = fn()
                return value if value is not None else default
            except Exception:
                return default

        clients = safe(self.read_clients, [])
        runs = safe(self.read_runs, [])
        workers = safe(self.read_workers, [])
        media = safe(self.read_media, [])
        events, last_seq = safe(lambda: self.read_events(after, MAX_EVENTS), ([], after))
        metric_arrays = safe(lambda: self.read_metrics_arrays(jobs), {"fps": [], "gpuFrameMs": []})

        summary = {
            "running": len(running),
            "queued": sum(1 for j in jobs if j.get("status") == "queued"),
            "passed": sum(1 for j in jobs if j.get("status") == "passed"),
            "failed": sum(1 for j in jobs if j.get("status") == "failed"),
            "activeClients": sum(1 for c in clients if c.get("running")),
            "qualitySlots": quality_slots,
        }
        return {
            "schema": SNAPSHOT_SCHEMA,
            "now": now,
            "generatedAt": now,
            "center": {
                "version": version,
                "uptimeSec": round(float(uptime_sec), 1),
                "repoRoot": str(self.repo_root),
                "perfHold": bool(perf_hold),
            },
            "summary": summary,
            "lanes": lanes,
            "jobs": jobs,
            "clients": clients,
            "runs": runs,
            "workers": workers,
            "media": media,
            "events": events,
            "lastSeq": last_seq,
            "metrics": metric_arrays,
        }
