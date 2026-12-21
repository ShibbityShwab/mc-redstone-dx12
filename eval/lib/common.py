"""Shared utilities for the Redstone Command Center backend.

Everything here is Python 3.11+ standard library only and Windows friendly.
Runtime state lives under ``<repo>/.eval`` and is written atomically (temp file
in the same directory + ``os.replace`` with short retries for Windows file
sharing violations).
"""
from __future__ import annotations

import json
import os
import re
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

VERSION = "1.0.0"
SNAPSHOT_SCHEMA = "redstone.eval.snapshot/1"
SUITE_SCHEMA = "redstone.eval.suite/1"
HEALTH_SCHEMA = "redstone.eval.health/1"

#: Job ids double as file names (``.eval/jobs/<id>.json``) so they are strictly
#: limited to a portable, traversal-free character set.
JOB_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
RUNTIME_DIRNAME = ".eval"

KINDS = ("performance", "quality", "parity", "correctness")
PERF_KIND = "performance"
NON_PERF_KINDS = ("quality", "parity", "correctness")
LANE_BY_KIND = {
    "performance": "performance",
    "quality": "quality",
    "parity": "quality",
    "correctness": "correctness",
}
DEFAULT_QUALITY_PARALLEL = 2


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


def iso_now() -> str:
    """UTC ISO-8601 timestamp with millisecond precision and a ``Z`` suffix."""
    return utc_now().isoformat(timespec="milliseconds").replace("+00:00", "Z")


def iso_from_epoch(epoch: float | int | None) -> str | None:
    if epoch is None:
        return None
    try:
        return (
            datetime.fromtimestamp(float(epoch), tz=timezone.utc)
            .isoformat(timespec="milliseconds")
            .replace("+00:00", "Z")
        )
    except (OverflowError, OSError, ValueError):
        return None


def parse_iso(value: Any) -> datetime | None:
    """Best-effort ISO-8601 parser; returns an aware UTC datetime or None."""
    if isinstance(value, datetime):
        return value if value.tzinfo else value.replace(tzinfo=timezone.utc)
    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(text)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.astimezone(timezone.utc)


def epoch_from_iso(value: Any) -> float | None:
    dt = parse_iso(value)
    return dt.timestamp() if dt else None


def clamp_int(value: Any, low: int, high: int, default: int) -> int:
    try:
        number = int(value)
    except (TypeError, ValueError):
        return default
    return max(low, min(high, number))


def is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def safe_job_id(value: Any) -> bool:
    return isinstance(value, str) and bool(JOB_ID_RE.match(value)) and ".." not in value


def ensure_dir(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def atomic_write_text(path: Path, text: str) -> None:
    """Write ``text`` to ``path`` atomically (same-dir temp + os.replace)."""
    ensure_dir(path.parent)
    fd, tmp_name = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
            handle.flush()
            try:
                os.fsync(handle.fileno())
            except OSError:
                pass
        last_error: OSError | None = None
        for attempt in range(12):
            try:
                os.replace(tmp_name, path)
                return
            except PermissionError as exc:  # Windows: reader holds the target briefly
                last_error = exc
                time.sleep(0.02 * (attempt + 1))
        if last_error is not None:
            raise last_error
    finally:
        try:
            if os.path.exists(tmp_name):
                os.unlink(tmp_name)
        except OSError:
            pass


def atomic_write_json(path: Path, payload: Any) -> None:
    atomic_write_text(path, json.dumps(payload, ensure_ascii=False, indent=2) + "\n")


def read_json(path: Path, default: Any = None) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return default


def read_text(path: Path, default: str = "") -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return default


def tail_lines(path: Path, max_bytes: int = 262144, max_lines: int | None = None) -> list[str]:
    """Return the last lines of a (possibly huge) text file without reading it all.

    Reads at most ``max_bytes`` from the end, decoding leniently. When the read
    starts mid-file the leading partial line is discarded.
    """
    try:
        size = path.stat().st_size
    except OSError:
        return []
    if size <= 0:
        return []
    start = max(0, size - max_bytes)
    try:
        with open(path, "rb") as handle:
            handle.seek(start)
            data = handle.read(size - start)
    except OSError:
        return []
    text = data.decode("utf-8", errors="replace")
    lines = text.splitlines()
    if start > 0 and lines:
        lines = lines[1:]
    if max_lines is not None and len(lines) > max_lines:
        lines = lines[-max_lines:]
    return lines


def rel_posix(path: Path | str, root: Path | str) -> str:
    try:
        rel = os.path.relpath(str(path), str(root))
    except ValueError:
        return str(path).replace("\\", "/")
    return rel.replace("\\", "/")


def to_float(value: Any) -> float | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        try:
            return float(value.strip())
        except ValueError:
            return None
    return None


def short_now_stamp() -> str:
    return utc_now().strftime("%Y%m%d-%H%M%S")


# ---------------------------------------------------------------------------
# Events (.eval/events.jsonl)
# ---------------------------------------------------------------------------

EVENT_LEVELS = ("info", "ok", "warn", "error")
EVENT_SOURCES = ("runner", "client", "factory", "worker")


class EventLog:
    """Append-only JSONL event log with a restart-safe monotonic sequence.

    Multiple processes (the server and a CLI ``run``) may append. Appends are
    serialised with an OS-level lock file where available and each event is a
    single line written under a per-line lock; readers simply parse complete
    lines from the tail and skip anything malformed.
    """

    def __init__(self, path: Path):
        self.path = Path(path)
        self._thread_lock = threading.Lock()
        self._seq = self._last_seq_from_disk()

    # -- internals ---------------------------------------------------------
    def _tail_raw(self, max_bytes: int = 262144) -> list[str]:
        return tail_lines(self.path, max_bytes=max_bytes)

    def _last_seq_from_disk(self) -> int:
        for line in reversed(self._tail_raw(65536)):
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            seq = obj.get("seq")
            if is_int(seq):
                return int(seq)
        return 0

    def _locked_append(self, line: str) -> None:
        ensure_dir(self.path.parent)
        lock_path = self.path.with_name(self.path.name + ".lock")
        lock_file = None
        try:
            if os.name == "nt":
                import msvcrt

                lock_file = open(lock_path, "a+b")
                deadline = time.monotonic() + 3.0
                while True:
                    try:
                        lock_file.seek(0)
                        msvcrt.locking(lock_file.fileno(), msvcrt.LK_NBLCK, 1)
                        break
                    except OSError:
                        if time.monotonic() >= deadline:
                            break
                        time.sleep(0.01)
            with open(self.path, "a", encoding="utf-8", newline="\n") as handle:
                handle.write(line + "\n")
                handle.flush()
        finally:
            if lock_file is not None:
                try:
                    import msvcrt

                    lock_file.seek(0)
                    msvcrt.locking(lock_file.fileno(), msvcrt.LK_UNLCK, 1)
                except OSError:
                    pass
                try:
                    lock_file.close()
                except OSError:
                    pass

    # -- public API --------------------------------------------------------
    def append(self, level: str, source: str, message: str) -> dict[str, Any]:
        level = level if level in EVENT_LEVELS else "info"
        source = source if source in EVENT_SOURCES else "runner"
        with self._thread_lock:
            self._seq = max(self._seq, self._last_seq_from_disk())
            self._seq += 1
            event = {
                "seq": self._seq,
                "ts": iso_now(),
                "level": level,
                "source": source,
                "message": str(message)[:2000],
            }
            try:
                self._locked_append(json.dumps(event, ensure_ascii=False))
            except OSError:
                # Never let logging break execution.
                pass
            return event

    def read_after(self, after: int = 0, limit: int = 200) -> tuple[list[dict[str, Any]], int]:
        """Return (events with seq > after, newest seq observed on disk)."""
        after = after if is_int(after) and after > 0 else 0
        lines = self._tail_raw()
        events: list[dict[str, Any]] = []
        for line in lines:
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            if not isinstance(obj, dict) or not is_int(obj.get("seq")):
                continue
            if obj["seq"] > after:
                events.append(obj)
        last_seq = events[-1]["seq"] if events else after
        # If nothing new was read, the file may still contain older events (seq
        # <= after); report the true newest seq observed from the tail.
        if not events:
            for line in reversed(lines):
                try:
                    obj = json.loads(line)
                except ValueError:
                    continue
                if isinstance(obj, dict) and is_int(obj.get("seq")):
                    last_seq = max(after, int(obj["seq"]))
                    break
        if len(events) > limit:
            events = events[-limit:]
        return events, last_seq

    def read_recent(self, limit: int = 120) -> list[dict[str, Any]]:
        events, _ = self.read_after(0, limit=limit)
        return events


# ---------------------------------------------------------------------------
# Small helpers shared by probes and runner
# ---------------------------------------------------------------------------

def is_pid_alive(pid: Any) -> bool:
    """Return True when a process with ``pid`` exists (not a zombie probe)."""
    if not is_int(pid) or pid <= 0:
        return False
    if os.name == "nt":
        try:
            import ctypes

            PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
            STILL_ACTIVE = 259
            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)  # type: ignore[attr-defined]
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, int(pid))
            if not handle:
                # Access denied still means the process exists.
                return ctypes.get_last_error() == 5  # type: ignore[attr-defined]
            try:
                code = ctypes.c_ulong(0)
                if kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                    return code.value == STILL_ACTIVE
                return True
            finally:
                kernel32.CloseHandle(handle)
        except Exception:
            pass
    try:
        os.kill(int(pid), 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def pid_alive(pid: Any) -> bool:  # alias, kept for callers/tests
    return is_pid_alive(pid)


def python_executable() -> str:
    return sys.executable or "python"


def json_dumps_compact(payload: Any) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def first(iterable: Iterable[Any]) -> Any:
    for item in iterable:
        return item
    return None
