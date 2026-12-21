"""Lane scheduler and job runner for the Redstone Command Center.

Lanes
-----
* ``performance`` jobs are strictly serial AND exclusive: a performance job
  starts only when nothing else is running, and while it runs nothing else
  starts. New non-performance jobs also wait while a performance job is queued
  (quality/correctness jobs that were queued earlier run first), so a perf job
  cannot be starved and never overlaps with anything.
* ``quality``/``parity`` (lane ``quality``) and ``correctness`` (lane
  ``correctness``) jobs run concurrently up to the suite's ``qualityParallel``
  (default 2, clamped 1..3), globally across both non-perf lanes.
* ``perfHold`` (persisted in ``.eval/settings.json``) holds queued
  performance jobs; non-performance jobs may still run while no perf job is
  active. Lifting the hold lets the perf job run once running jobs drain.

Cancellation
------------
Queued jobs are cancelled immediately. Running jobs get their whole process
tree killed: on Windows ``taskkill /PID <pid> /T /F`` (argv list, no shell)
with a ``proc.kill()`` fallback, on POSIX the process group is signalled
(the child is started in a new session).
"""
from __future__ import annotations

import os
import shlex
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Iterable

from . import benchcmd
from .common import (
    DEFAULT_QUALITY_PARALLEL,
    KINDS,
    LANE_BY_KIND,
    PERF_KIND,
    VERSION,
    EventLog,
    atomic_write_json,
    atomic_write_text,
    clamp_int,
    ensure_dir,
    is_int,
    is_pid_alive,
    iso_now,
    read_json,
    safe_job_id,
    short_now_stamp,
)

QUEUED = "queued"
RUNNING = "running"
PASSED = "passed"
FAILED = "failed"
CANCELLED = "cancelled"
TERMINAL_STATUSES = (PASSED, FAILED, CANCELLED)
ACTIVE_STATUSES = (QUEUED, RUNNING)

_METRIC_KEYS = ("fps", "gpuFrameMs", "maskRaw", "maskResolved")


def child_environment(argv: list[str], base: dict[str, str] | None = None) -> dict[str, str]:
    """Return the environment for a child process.

    Windows PowerShell 5.1 scripts (bench/deploy/factory wrappers) use built-in
    cmdlets such as ``Get-FileHash`` from its own module path. When the
    command-center / evalctl process is started from PowerShell 7, the inherited
    PSModulePath points at PowerShell 7 modules first and Windows PowerShell
    cannot autoload its Utility module, so those cmdlets disappear. Sanitise
    PSModulePath only for ``powershell.exe`` children; Python, cargo and pwsh
    children keep the caller's environment unchanged.
    """
    env = dict(os.environ if base is None else base)
    if os.name != "nt" or not argv:
        return env
    exe = Path(argv[0]).name.lower()
    if exe not in ("powershell.exe", "powershell"):
        return env
    system_root = env.get("SystemRoot") or env.get("WINDIR") or r"C:\Windows"
    program_files = env.get("ProgramFiles") or r"C:\Program Files"
    parts = [
        str(Path(program_files) / "WindowsPowerShell" / "Modules"),
        str(Path(system_root) / "System32" / "WindowsPowerShell" / "v1.0" / "Modules"),
    ]
    user_profile = env.get("USERPROFILE")
    if user_profile:
        parts.insert(0, str(Path(user_profile) / "Documents" / "WindowsPowerShell" / "Modules"))
    env["PSModulePath"] = os.pathsep.join(parts)
    return env


class JobConflictError(RuntimeError):
    """A job with this id is already active."""


def empty_metrics() -> dict[str, float | None]:
    return {key: None for key in _METRIC_KEYS}


def _display_command(argv: list[str]) -> str:
    try:
        if os.name == "nt":
            return subprocess.list2cmdline(argv)
        return shlex.join(argv)
    except Exception:
        return " ".join(argv)


class Job:
    __slots__ = (
        "spec",
        "record",
        "seq",
        "proc",
        "cancel_requested",
        "thread",
        "hold_announced",
        "_start_monotonic",
    )

    def __init__(self, spec: dict[str, Any], record: dict[str, Any], seq: int):
        self.spec = spec
        self.record = record
        self.seq = seq
        self.proc: subprocess.Popen | None = None
        self.cancel_requested = False
        self.thread: threading.Thread | None = None
        self.hold_announced = False
        self._start_monotonic: float | None = None


class Runner:
    """Owns the scheduler thread, job records, logs and events under ``.eval``."""

    def __init__(self, repo_root: Path | str, eval_dir: Path | str | None = None, *, version: str = VERSION):
        self.repo_root = Path(repo_root).resolve()
        self.eval_dir = Path(eval_dir).resolve() if eval_dir is not None else self.repo_root / ".eval"
        self.jobs_dir = ensure_dir(self.eval_dir / "jobs")
        self.artifacts_dir = ensure_dir(self.eval_dir / "artifacts")
        self.settings_path = self.eval_dir / "settings.json"
        self.events = EventLog(self.eval_dir / "events.jsonl")
        self.version = version

        self._lock = threading.RLock()
        self._cv = threading.Condition(self._lock)
        self._jobs: dict[str, Job] = {}
        self._seq = 0
        self._stop = False
        self.quality_parallel = DEFAULT_QUALITY_PARALLEL
        self._perf_hold = False
        self._settings_mtime: int | None = None
        self._refresh_settings_locked(force=True)
        self._scheduler = threading.Thread(target=self._scheduler_loop, name="eval-scheduler", daemon=True)
        self._scheduler.start()

    # ------------------------------------------------------------------
    # Settings (perfHold persisted in .eval/settings.json)
    # ------------------------------------------------------------------
    def _stat_mtime(self) -> int | None:
        try:
            return self.settings_path.stat().st_mtime_ns
        except OSError:
            return None

    def _refresh_settings_locked(self, force: bool = False) -> None:
        mtime = self._stat_mtime()
        if not force and mtime == self._settings_mtime:
            return
        self._settings_mtime = mtime
        data = read_json(self.settings_path, default=None)
        if isinstance(data, dict) and isinstance(data.get("perfHold"), bool):
            self._perf_hold = bool(data["perfHold"])

    @property
    def perf_hold(self) -> bool:
        with self._cv:
            self._refresh_settings_locked()
            return self._perf_hold

    def set_perf_hold(self, enabled: bool) -> bool:
        if not isinstance(enabled, bool):
            raise ValueError("perfHold must be true or false")
        with self._cv:
            self._refresh_settings_locked()
            self._perf_hold = enabled
            atomic_write_json(self.settings_path, {"perfHold": enabled, "updatedAt": iso_now()})
            self._settings_mtime = self._stat_mtime()
            if not enabled:
                for job in self._jobs.values():
                    if job.record["status"] == QUEUED and job.record["kind"] == PERF_KIND:
                        job.hold_announced = False
            self.events.append(
                "warn" if enabled else "ok",
                "runner",
                "perfHold enabled - new performance jobs are held" if enabled else "perfHold released - performance lane may run",
            )
            self._cv.notify_all()
            return self._perf_hold

    def set_quality_parallel(self, value: int) -> int:
        with self._cv:
            self.quality_parallel = clamp_int(value, 1, 3, DEFAULT_QUALITY_PARALLEL)
            self._cv.notify_all()
            return self.quality_parallel

    # ------------------------------------------------------------------
    # Job submission / lookup
    # ------------------------------------------------------------------
    def _active_in_state_file(self, job_id: str) -> bool:
        path = self.jobs_dir / f"{job_id}.json"
        if not path.exists():
            return False
        data = read_json(path, default=None)
        if not isinstance(data, dict):
            return False
        status = data.get("status")
        if status == QUEUED:
            return True
        if status == RUNNING:
            # A "running" record whose pid file is missing or whose process is
            # gone was left behind by a killed/crashed runner; do not let it
            # block a rerun with the same id forever.
            pid_file = self.jobs_dir / f"{job_id}.pid"
            try:
                pid = int(pid_file.read_text(encoding="utf-8").strip())
            except (OSError, ValueError):
                return False
            return is_pid_alive(pid)
        return False

    def submit(self, spec: dict[str, Any]) -> dict[str, Any]:
        """Queue a normalized job spec and return its record copy."""
        if not isinstance(spec, dict) or not safe_job_id(spec.get("id")):
            raise ValueError("normalized job spec with a safe id is required")
        job_id = spec["id"]
        kind = spec.get("kind")
        if kind not in KINDS:
            raise ValueError(f"unknown kind {kind!r}")
        with self._cv:
            existing = self._jobs.get(job_id)
            if existing is not None and existing.record["status"] in ACTIVE_STATUSES:
                raise JobConflictError(f"job {job_id!r} is already active")
            if self._active_in_state_file(job_id):
                raise JobConflictError(f"job {job_id!r} is already active (state file)")
            self._seq += 1
            now = iso_now()
            record: dict[str, Any] = {
                "id": job_id,
                "title": spec.get("title") or job_id,
                "kind": kind,
                "lane": LANE_BY_KIND[kind],
                "status": QUEUED,
                "progress": None,
                "createdAt": now,
                "startedAt": None,
                "finishedAt": None,
                "durationSec": None,
                "exitCode": None,
                "logPath": f".eval/jobs/{job_id}.log",
                "artifact": None,
                "worker": "center",
                "metrics": empty_metrics(),
                "tags": list(spec.get("tags") or [kind]),
                "error": None,
            }
            job = Job(dict(spec), record, self._seq)
            self._jobs[job_id] = job
            self._persist_job(job)
            self.events.append("info", "runner", f"job {job_id} queued ({kind}, {spec.get('type')})")
            self._cv.notify_all()
            return self._copy_record(job.record)

    def submit_many(self, specs: Iterable[dict[str, Any]], *, quality_parallel: int | None = None) -> list[dict[str, Any]]:
        if quality_parallel is not None:
            self.set_quality_parallel(quality_parallel)
        records = []
        for spec in specs:
            records.append(self.submit(spec))
        return records

    def _copy_record(self, record: dict[str, Any]) -> dict[str, Any]:
        copy = dict(record)
        copy["metrics"] = dict(record.get("metrics") or {})
        copy["tags"] = list(record.get("tags") or [])
        return copy

    def get_job(self, job_id: str) -> dict[str, Any] | None:
        with self._lock:
            job = self._jobs.get(job_id)
            return self._copy_record(job.record) if job else None

    def list_jobs(self) -> list[dict[str, Any]]:
        with self._lock:
            jobs = sorted(self._jobs.values(), key=lambda j: (j.record["createdAt"], j.seq))
            return [self._copy_record(j.record) for j in jobs]

    def active_jobs(self) -> list[dict[str, Any]]:
        return [j for j in self.list_jobs() if j["status"] in ACTIVE_STATUSES]

    # ------------------------------------------------------------------
    # Cancellation
    # ------------------------------------------------------------------
    def cancel_job(self, job_id: str) -> tuple[bool, str]:
        """Cancel a queued/running job. Returns (ok, message)."""
        with self._cv:
            job = self._jobs.get(job_id)
            if job is None:
                # Jobs submitted by another process (e.g. a CLI run) are visible
                # through their state files, but this runner holds no process
                # handle for them and must not clobber their records.
                path = self.jobs_dir / f"{job_id}.json"
                data = read_json(path, default=None)
                if isinstance(data, dict):
                    return False, "job is owned by another process"
                return False, "unknown job"
            status = job.record["status"]
            if status == QUEUED:
                job.cancel_requested = True
                self._finish_locked(job, CANCELLED, None, error="cancelled before start")
                return True, "cancelled while queued"
            if status != RUNNING:
                return False, f"job already {status}"
            if job.cancel_requested:
                return True, "cancel already requested"
            job.cancel_requested = True
            proc = job.proc
            self.events.append("warn", "runner", f"cancel requested for job {job_id}")
        if proc is not None and proc.poll() is None:
            self._kill_process_tree(proc)
        return True, "cancelling"

    def cancel_all(self) -> int:
        ids = [j["id"] for j in self.active_jobs()]
        count = 0
        for job_id in ids:
            ok, _ = self.cancel_job(job_id)
            count += 1 if ok else 0
        return count

    @staticmethod
    def _kill_process_tree(proc: subprocess.Popen) -> None:
        """Kill ``proc`` and every child it spawned. Best effort, never raises."""
        pid = proc.pid
        try:
            if proc.poll() is not None:
                return
        except Exception:
            return
        if os.name == "nt":
            try:
                subprocess.run(
                    ["taskkill", "/PID", str(pid), "/T", "/F"],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=10,
                    check=False,
                )
            except Exception:
                pass
        else:
            try:
                import signal

                os.killpg(os.getpgid(pid), signal.SIGKILL)
            except Exception:
                pass
        try:
            if proc.poll() is None:
                proc.kill()
        except Exception:
            pass

    # ------------------------------------------------------------------
    # Persistence
    # ------------------------------------------------------------------
    def _persist_job(self, job: Job) -> None:
        try:
            atomic_write_json(self.jobs_dir / f"{job.record['id']}.json", job.record)
        except OSError:
            pass

    def _pid_path(self, job_id: str) -> Path:
        return self.jobs_dir / f"{job_id}.pid"

    def _finish_locked(
        self,
        job: Job,
        status: str,
        exit_code: int | None,
        *,
        error: str | None = None,
        metrics: dict[str, float | None] | None = None,
        artifact: str | None = None,
    ) -> None:
        record = job.record
        now = iso_now()
        record["status"] = status
        record["exitCode"] = exit_code
        record["finishedAt"] = now
        if job._start_monotonic is not None:
            record["durationSec"] = round(max(0.0, time.monotonic() - job._start_monotonic), 3)
        elif record["durationSec"] is None:
            record["durationSec"] = 0.0
        if metrics is not None:
            record["metrics"] = metrics
        if artifact is not None:
            record["artifact"] = artifact
        record["error"] = error
        self._persist_job(job)
        if status == CANCELLED:
            self.events.append("warn", "runner", f"job {job.record['id']} cancelled")
        elif status == PASSED:
            self.events.append("ok", "runner", f"job {job.record['id']} passed in {record['durationSec']}s")
        else:
            self.events.append(
                "error",
                "runner",
                f"job {job.record['id']} failed (exit {exit_code}): {error or 'non-zero exit'}",
            )
        self._cv.notify_all()

    # ------------------------------------------------------------------
    # Scheduler
    # ------------------------------------------------------------------
    def _pick_locked(self) -> list[Job]:
        queued = [j for j in sorted(self._jobs.values(), key=lambda j: j.seq) if j.record["status"] == QUEUED]
        if not queued:
            return []
        running = [j for j in self._jobs.values() if j.record["status"] == RUNNING]
        if any(j.record["kind"] == PERF_KIND for j in running):
            return []

        first_blocking_perf = None
        for index, job in enumerate(queued):
            if job.record["kind"] == PERF_KIND and not self._perf_hold:
                first_blocking_perf = index
                break

        if first_blocking_perf == 0:
            # Performance job at the head of the queue: requires an empty board.
            return [] if running else [queued[0]]

        if first_blocking_perf is None:
            eligible = [j for j in queued if j.record["kind"] != PERF_KIND]
        else:
            eligible = [j for j in queued[:first_blocking_perf] if j.record["kind"] != PERF_KIND]

        free = max(0, self.quality_parallel - len(running))
        return eligible[:free]

    def _scheduler_loop(self) -> None:
        while True:
            with self._cv:
                if self._stop:
                    return
                self._refresh_settings_locked()
                picks = self._pick_locked()
                if picks:
                    for job in picks:
                        self._start_locked(job)
                    continue
                # Announce held performance jobs once each (no event spam).
                if self._perf_hold:
                    for job in self._jobs.values():
                        if (
                            job.record["status"] == QUEUED
                            and job.record["kind"] == PERF_KIND
                            and not job.hold_announced
                        ):
                            job.hold_announced = True
                            self.events.append(
                                "warn", "runner", f"job {job.record['id']} held: perfHold is enabled"
                            )
                self._cv.wait(timeout=0.2)

    def _start_locked(self, job: Job) -> None:
        record = job.record
        record["status"] = RUNNING
        record["startedAt"] = iso_now()
        job._start_monotonic = time.monotonic()
        self._persist_job(job)
        self.events.append("info", "runner", f"job {record['id']} running")
        thread = threading.Thread(target=self._run_job, args=(job,), name=f"eval-job-{record['id']}", daemon=True)
        job.thread = thread
        thread.start()

    # ------------------------------------------------------------------
    # Worker
    # ------------------------------------------------------------------
    def _log_path(self, job_id: str) -> Path:
        return self.jobs_dir / f"{job_id}.log"

    def _run_job(self, job: Job) -> None:
        record = job.record
        job_id = record["id"]
        spec = job.spec
        argv: list[str] = list(spec["argv"])
        log_path = self._log_path(job_id)
        log = None
        exit_code: int | None = None
        status = FAILED
        error: str | None = None
        try:
            log = open(log_path, "w", encoding="utf-8", newline="\n")
            log.write(f"# redstone command center job {job_id}\n")
            log.write(f"# title: {record['title']}\n")
            log.write(f"# kind: {record['kind']} (lane {record['lane']})\n")
            log.write(f"# started: {record['startedAt']}\n")
            log.write(f"# cwd: {self.repo_root}\n")
            log.write(f"$ {_display_command(argv)}\n")
            log.flush()

            if spec.get("dryRun"):
                log.write("# DRY RUN - command was recorded, not executed\n")
                log.flush()
                exit_code = 0
                status = PASSED
            else:
                popen_kwargs: dict[str, Any] = {
                    "cwd": str(self.repo_root),
                    "env": child_environment(argv),
                    "stdin": subprocess.DEVNULL,
                    "stdout": log,
                    "stderr": subprocess.STDOUT,
                    "shell": False,
                    "close_fds": True,
                }
                if os.name == "nt":
                    popen_kwargs["creationflags"] = (
                        getattr(subprocess, "CREATE_NO_WINDOW", 0)
                        | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
                    )
                else:
                    popen_kwargs["start_new_session"] = True
                try:
                    proc = subprocess.Popen(argv, **popen_kwargs)
                except OSError as exc:
                    exit_code = None
                    error = f"failed to start: {exc}"
                    status = FAILED
                    log.write(f"# failed to start: {exc}\n")
                    log.flush()
                else:
                    with self._cv:
                        job.proc = proc
                        if job.cancel_requested:
                            cancelled_before_register = True
                        else:
                            cancelled_before_register = False
                    try:
                        atomic_write_text(self._pid_path(job_id), f"{proc.pid}\n")
                    except OSError:
                        pass
                    if cancelled_before_register:
                        self._kill_process_tree(proc)
                    exit_code = proc.wait()
                    with self._cv:
                        job.proc = None
                    try:
                        self._pid_path(job_id).unlink(missing_ok=True)
                    except OSError:
                        pass
                    with self._cv:
                        cancelled = job.cancel_requested
                    if cancelled:
                        status = CANCELLED
                        error = "cancelled"
                    elif exit_code == 0:
                        status = PASSED
                    else:
                        status = FAILED
                        error = f"exit code {exit_code}"

            # Bench jobs: parse bench/matrix-<tag>.jsonl rows for metrics.
            metrics: dict[str, float | None] | None = None
            artifact: str | None = None
            bench = spec.get("bench")
            if bench and not spec.get("dryRun"):
                try:
                    if status != CANCELLED:
                        collected, rels, _rows = benchcmd.collect_bench_metrics(
                            self.repo_root, bench["tag"], bench.get("mode", "matrix")
                        )
                        metrics = collected
                        artifact = rels[0] if rels else spec.get("artifact")
                except Exception as exc:  # metrics are best effort, never fail the job here
                    log.write(f"# metrics parse failed: {exc}\n")
            elif bench and spec.get("dryRun"):
                artifact = None

            duration = (
                round(max(0.0, time.monotonic() - job._start_monotonic), 3)
                if job._start_monotonic is not None
                else 0.0
            )
            # The child wrote straight to the inherited handle, so move the
            # parent's file position to the real end before appending the footer.
            log.flush()
            try:
                log.seek(0, os.SEEK_END)
            except (OSError, ValueError):
                pass
            log.write(f"\n# finished: {iso_now()} exit={exit_code} status={status} duration={duration}s\n")
            log.flush()
            with self._cv:
                self._finish_locked(job, status, exit_code, error=error, metrics=metrics, artifact=artifact)
        except Exception as exc:  # last-resort: never leave a job stuck in running
            try:
                if log is not None:
                    log.write(f"\n# runner exception: {type(exc).__name__}: {exc}\n")
                    log.flush()
            except Exception:
                pass
            with self._cv:
                self._finish_locked(job, FAILED, exit_code, error=f"{type(exc).__name__}: {exc}")
        finally:
            try:
                if log is not None:
                    log.close()
            except Exception:
                pass

    # ------------------------------------------------------------------
    # Waiting
    # ------------------------------------------------------------------
    def wait_for(self, job_ids: Iterable[str], timeout: float | None = None) -> list[dict[str, Any]]:
        ids = list(dict.fromkeys(job_ids))
        deadline = None if timeout is None else time.monotonic() + timeout
        with self._cv:
            while True:
                records = [self._jobs[i].record for i in ids if i in self._jobs]
                if all(r["status"] in TERMINAL_STATUSES for r in records) and len(records) == len(ids):
                    return [self._copy_record(r) for r in records]
                remaining = None if deadline is None else deadline - time.monotonic()
                if remaining is not None and remaining <= 0:
                    raise TimeoutError(f"jobs not finished within {timeout}s: {ids}")
                self._cv.wait(timeout=0.2 if remaining is None else min(0.2, remaining))

    def wait_until_idle(self, timeout: float | None = None) -> list[dict[str, Any]]:
        """Wait until no job is queued or running (held perf jobs count as queued)."""
        deadline = None if timeout is None else time.monotonic() + timeout
        with self._cv:
            while True:
                if not any(j.record["status"] in ACTIVE_STATUSES for j in self._jobs.values()):
                    return self.list_jobs()
                remaining = None if deadline is None else deadline - time.monotonic()
                if remaining is not None and remaining <= 0:
                    raise TimeoutError(f"runner not idle within {timeout}s")
                self._cv.wait(timeout=0.2 if remaining is None else min(0.2, remaining))

    # ------------------------------------------------------------------
    # Run suites
    # ------------------------------------------------------------------
    def run_suite(self, suite: dict[str, Any], *, timeout: float | None = None) -> list[dict[str, Any]]:
        """Submit every job in a normalized suite and wait for all to finish."""
        records = self.submit_many(suite["jobs"], quality_parallel=suite.get("qualityParallel"))
        return self.wait_for([r["id"] for r in records], timeout=timeout)

    # ------------------------------------------------------------------
    # Shutdown
    # ------------------------------------------------------------------
    def shutdown(self, *, cancel_running: bool = True, timeout: float = 8.0) -> None:
        with self._cv:
            self._stop = True
            self._cv.notify_all()
        if cancel_running:
            self.cancel_all()
        deadline = time.monotonic() + timeout
        threads: list[threading.Thread] = []
        with self._lock:
            for job in self._jobs.values():
                if job.thread is not None and job.thread.is_alive():
                    threads.append(job.thread)
        for thread in threads:
            remaining = max(0.0, deadline - time.monotonic())
            thread.join(timeout=remaining)
        self._scheduler.join(timeout=max(0.0, deadline - time.monotonic()))
