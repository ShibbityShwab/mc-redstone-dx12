#!/usr/bin/env python3
"""Redstone Command Center HTTP server (stdlib only, Python 3.11+).

Serves the static frontend from ``eval/web`` and the JSON API in
``eval/CONTRACT.md``. All state lives in ``.eval/`` plus the live artifacts the
probes read from ``bench/``, ``factory/runs/`` and ``dll-diag.log``.

    python eval/evalctl.py serve [--host 127.0.0.1] [--port 8765] [--open]
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import threading
import time
import traceback
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, unquote, urlsplit

_HERE = Path(__file__).resolve().parent
_REPO_ROOT = _HERE.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from eval.lib import demo, suites  # noqa: E402
from eval.lib.common import (  # noqa: E402
    VERSION,
    iso_now,
    safe_job_id,
)
from eval.lib.probes import Probes  # noqa: E402
from eval.lib.runner import JobConflictError, Runner  # noqa: E402

# ---------------------------------------------------------------------------
# Artifact allow-list
# ---------------------------------------------------------------------------
ARTIFACT_ROOTS = (
    ".eval",
    "bench",
    "factory/runs",
    "factory/tmp",
    "docs/evidence",
    "eval/web",
)

ARTIFACT_MIME = {
    ".txt": "text/plain; charset=utf-8",
    ".log": "text/plain; charset=utf-8",
    ".jsonl": "text/plain; charset=utf-8",
    ".md": "text/plain; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".css": "text/css; charset=utf-8",
    ".js": "application/javascript; charset=utf-8",
    ".mjs": "application/javascript; charset=utf-8",
    ".html": "text/html; charset=utf-8",
    ".htm": "text/html; charset=utf-8",
}

STATIC_MIME = {
    ".html": "text/html; charset=utf-8",
    ".htm": "text/html; charset=utf-8",
    ".js": "application/javascript; charset=utf-8",
    ".mjs": "application/javascript; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".map": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".webp": "image/webp",
    ".ico": "image/x-icon",
    ".woff": "font/woff",
    ".woff2": "font/woff2",
    ".ttf": "font/ttf",
    ".txt": "text/plain; charset=utf-8",
}

MAX_BODY_BYTES = 2 * 1024 * 1024


class ArtifactDenied(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status
        self.message = message


def _within(child: Path, parent: Path) -> bool:
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


def resolve_artifact(repo_root: Path | str, raw_path: str | None) -> tuple[Path, str]:
    """Validate an artifact request against the strict allow-list.

    Returns (resolved file path, MIME type) or raises ArtifactDenied with an
    HTTP status. Denies absolute paths, drive letters, any ``..`` component or
    NUL, anything outside the repo, anything outside the allow-listed roots,
    symlink escapes, non-files, and extensions outside ARTIFACT_MIME.
    """
    root = Path(repo_root).resolve()
    if raw_path is None or not isinstance(raw_path, str) or not raw_path.strip():
        raise ArtifactDenied(400, "path is required")
    if "\x00" in raw_path:
        raise ArtifactDenied(400, "invalid path")
    text = raw_path.replace("\\", "/").strip()
    if text.startswith("/") or re.match(r"^[A-Za-z]:", text):
        raise ArtifactDenied(403, "absolute paths are not allowed")
    parts = [part for part in text.split("/") if part not in ("", ".")]
    if not parts:
        raise ArtifactDenied(400, "path is required")
    if any(part == ".." for part in parts):
        raise ArtifactDenied(403, "path traversal is not allowed")
    normalized = "/".join(parts)
    if not any(normalized == allowed or normalized.startswith(allowed + "/") for allowed in ARTIFACT_ROOTS):
        raise ArtifactDenied(403, "path is outside the artifact allow-list")

    candidate = root.joinpath(*parts)
    try:
        resolved = candidate.resolve(strict=True)
    except (OSError, RuntimeError):
        raise ArtifactDenied(404, "artifact not found")
    if not _within(resolved, root):
        raise ArtifactDenied(403, "path escapes the repository")
    rel = resolved.relative_to(root).as_posix()
    if not any(rel == allowed or rel.startswith(allowed + "/") for allowed in ARTIFACT_ROOTS):
        # Symlink pointing out of an allowed root into a non-allowed repo path.
        raise ArtifactDenied(403, "path is outside the artifact allow-list")
    if not resolved.is_file():
        raise ArtifactDenied(404, "artifact not found")
    mime = ARTIFACT_MIME.get(resolved.suffix.lower())
    if mime is None:
        raise ArtifactDenied(403, "file type is not allowed")
    return resolved, mime


class Center:
    """Server context: one runner + one probe set, shared by handler threads."""

    def __init__(
        self,
        repo_root: Path | str | None = None,
        eval_dir: Path | str | None = None,
        web_dir: Path | str | None = None,
        version: str = VERSION,
    ):
        self.repo_root = Path(repo_root or _REPO_ROOT).resolve()
        self.eval_dir = Path(eval_dir).resolve() if eval_dir is not None else self.repo_root / ".eval"
        self.web_dir = Path(web_dir).resolve() if web_dir is not None else self.repo_root / "eval" / "web"
        self.version = version
        self.started_monotonic = time.monotonic()
        self.runner = Runner(self.repo_root, self.eval_dir, version=version)
        self.probes = Probes(self.repo_root, self.eval_dir)

    def uptime(self) -> float:
        return time.monotonic() - self.started_monotonic

    def snapshot(self, after: int = 0) -> dict[str, Any]:
        return self.probes.snapshot(
            self.runner, after=after, uptime_sec=self.uptime(), version=self.version
        )

    def close(self) -> None:
        try:
            self.runner.shutdown(cancel_running=True)
        except Exception:
            pass


class CenterHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "RedstoneCommandCenter/" + VERSION
    timeout = 30

    # Access log is intentionally quiet (polling every second would spam the console).
    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    # ------------------------------------------------------------------
    # Response helpers
    # ------------------------------------------------------------------
    def _send_bytes(self, body: bytes, mime: str, status: int = 200, cache: str = "no-store") -> None:
        try:
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", cache)
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass

    def _send_json(self, payload: Any, status: int = 200) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self._send_bytes(body, "application/json; charset=utf-8", status)

    def _error(self, status: int, message: str, *, plain: bool = False) -> None:
        if plain:
            self._send_bytes((message + "\n").encode("utf-8"), "text/plain; charset=utf-8", status)
        else:
            self._send_json({"ok": False, "error": message}, status)

    def _send_file(self, path: Path, mime: str, cache: str) -> None:
        try:
            size = path.stat().st_size
            handle = open(path, "rb")
        except OSError:
            self._error(404, "file not found")
            return
        try:
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(size))
            self.send_header("Cache-Control", cache)
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            if self.command == "HEAD":
                return
            while True:
                chunk = handle.read(65536)
                if not chunk:
                    break
                self.wfile.write(chunk)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass
        finally:
            try:
                handle.close()
            except OSError:
                pass

    # ------------------------------------------------------------------
    # Request parsing
    # ------------------------------------------------------------------
    @property
    def center(self) -> Center:
        return self.server.center  # type: ignore[attr-defined]

    def _parsed(self) -> tuple[str, dict[str, list[str]]]:
        split = urlsplit(self.path)
        try:
            path = unquote(split.path)
        except Exception:
            path = split.path
        return path, parse_qs(split.query, keep_blank_values=True)

    def _read_json_body(self) -> tuple[Any, bool]:
        """Return (parsed body, ok). Empty body parses to {}."""
        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            return None, False
        if length < 0 or length > MAX_BODY_BYTES:
            return None, False
        raw = self.rfile.read(length) if length else b""
        if not raw.strip():
            return {}, True
        try:
            return json.loads(raw.decode("utf-8")), True
        except (ValueError, UnicodeDecodeError):
            return None, False

    @staticmethod
    def _int_param(query: dict[str, list[str]], name: str) -> int | None:
        values = query.get(name)
        if not values or values[0] == "":
            return 0
        try:
            value = int(values[0])
        except (TypeError, ValueError):
            return None
        return value if value >= 0 else None

    # ------------------------------------------------------------------
    # GET
    # ------------------------------------------------------------------
    def do_GET(self) -> None:  # noqa: N802
        try:
            self._handle_get()
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass
        except Exception:
            traceback.print_exc(file=sys.stderr)
            try:
                self._error(500, "internal server error")
            except Exception:
                pass

    def _handle_get(self) -> None:
        path, query = self._parsed()
        center = self.center

        if path == "/api/health":
            self._send_json({"ok": True, "version": center.version, "now": iso_now()})
            return

        if path == "/api/state":
            after = self._int_param(query, "after")
            if after is None:
                self._error(400, "after must be a non-negative integer")
                return
            try:
                snap = center.snapshot(after=after)
            except Exception:
                traceback.print_exc(file=sys.stderr)
                snap = center.probes.snapshot(None, after=after, uptime_sec=center.uptime(), version=center.version)
            self._send_json(snap)
            return

        if path == "/api/events":
            after = self._int_param(query, "after")
            if after is None:
                self._error(400, "after must be a non-negative integer")
                return
            # /api/events is the catch-up endpoint: return everything in the tail
            # after the cursor (the snapshot keeps its own smaller recent window).
            events, last_seq = center.probes.read_events(after, limit=1000)
            self._send_json({"events": events, "lastSeq": last_seq})
            return

        if path == "/api/artifact":
            raw = query.get("path", [None])[0]
            try:
                resolved, mime = resolve_artifact(center.repo_root, raw)
            except ArtifactDenied as exc:
                self._error(exc.status, exc.message, plain=True)
                return
            self._send_file(resolved, mime, "no-store")
            return

        if path == "/" or path == "/index.html":
            self._serve_static("index.html")
            return

        if path == "/web" or path == "/web/":
            self._serve_static("index.html")
            return

        if path.startswith("/web/"):
            self._serve_static(path[len("/web/"):])
            return

        if path.startswith("/api/"):
            self._error(404, "unknown API endpoint")
            return

        self._error(404, "not found", plain=True)

    def _serve_static(self, rel: str) -> None:
        center = self.center
        web_root = center.web_dir
        rel = rel.replace("\\", "/")
        if "\x00" in rel:
            self._error(400, "invalid path", plain=True)
            return
        parts = [part for part in rel.split("/") if part not in ("", ".")]
        if any(part == ".." for part in parts):
            self._error(403, "path traversal is not allowed", plain=True)
            return
        if not parts:
            parts = ["index.html"]
        candidate = web_root.joinpath(*parts)
        try:
            resolved = candidate.resolve()
        except (OSError, RuntimeError):
            self._error(404, "not found", plain=True)
            return
        if not _within(resolved, web_root.resolve()):
            self._error(403, "path escapes the web root", plain=True)
            return
        try:
            if resolved.is_dir():
                resolved = (resolved / "index.html").resolve()
                if not _within(resolved, web_root.resolve()):
                    self._error(403, "path escapes the web root", plain=True)
                    return
            if not resolved.is_file():
                self._error(404, "not found", plain=True)
                return
        except OSError:
            self._error(404, "not found", plain=True)
            return
        mime = STATIC_MIME.get(resolved.suffix.lower(), "application/octet-stream")
        self._send_file(resolved, mime, "no-cache")

    # ------------------------------------------------------------------
    # POST
    # ------------------------------------------------------------------
    def do_POST(self) -> None:  # noqa: N802
        try:
            self._handle_post()
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass
        except Exception:
            traceback.print_exc(file=sys.stderr)
            try:
                self._error(500, "internal server error")
            except Exception:
                pass

    def _handle_post(self) -> None:
        path, _query = self._parsed()
        center = self.center

        if path == "/api/jobs":
            self._post_jobs()
            return
        if path == "/api/demo":
            self._post_demo()
            return
        if path == "/api/settings":
            self._post_settings()
            return
        match = re.match(r"^/api/jobs/([^/]+)/cancel$", path)
        if match:
            job_id = match.group(1)
            if not safe_job_id(job_id):
                self._error(400, "invalid job id")
                return
            ok, message = center.runner.cancel_job(job_id)
            if ok:
                self._send_json({"ok": True, "id": job_id})
            elif message == "unknown job":
                self._error(404, f"unknown job {job_id}")
            else:
                # Already finished / owned by another process: keep the response
                # shape stable (HTTP 200, ok:false) so polling clients do not throw.
                self._send_json({"ok": False, "id": job_id, "error": message})
            return
        if path.startswith("/api/"):
            self._error(404, "unknown API endpoint")
            return
        self._error(404, "not found")

    def _post_jobs(self) -> None:
        center = self.center
        body, ok = self._read_json_body()
        if not ok:
            self._error(400, "invalid JSON body")
            return
        if not isinstance(body, dict):
            self._error(400, "body must be a JSON object")
            return
        if isinstance(body.get("job"), dict):
            raw_jobs: list[Any] = [body["job"]]
        elif isinstance(body.get("jobs"), list):
            raw_jobs = list(body["jobs"])
            if not raw_jobs:
                self._error(400, "jobs list is empty")
                return
        else:
            raw_jobs = [body]
        specs: list[dict[str, Any]] = []
        try:
            for index, raw in enumerate(raw_jobs):
                where = f"jobs[{index}]" if len(raw_jobs) > 1 else "job"
                specs.append(suites.validate_job_spec(raw, where=where, generate_id=True))
        except suites.SuiteError as exc:
            self._error(400, str(exc))
            return
        records: list[dict[str, Any]] = []
        try:
            for spec in specs:
                records.append(center.runner.submit(spec))
        except JobConflictError as exc:
            ids = [r["id"] for r in records]
            self._send_json({"ok": False, "error": str(exc), "ids": ids}, 409)
            return
        if len(records) == 1:
            self._send_json({"ok": True, "id": records[0]["id"]})
        else:
            self._send_json({"ok": True, "id": records[0]["id"], "ids": [r["id"] for r in records]})

    def _post_demo(self) -> None:
        center = self.center
        body, ok = self._read_json_body()
        if not ok:
            self._error(400, "invalid JSON body")
            return
        if body is None:
            body = {}
        if not isinstance(body, dict):
            self._error(400, "body must be a JSON object")
            return
        scenario = body.get("scenario")
        if scenario is not None and not isinstance(scenario, str):
            self._error(400, "scenario must be a string")
            return
        try:
            records = demo.start_demo(center.runner, scenario)
        except Exception as exc:
            traceback.print_exc(file=sys.stderr)
            self._error(500, f"could not start demo: {exc}")
            return
        ids = [r["id"] for r in records]
        self._send_json({"ok": True, "id": ids[0], "ids": ids, "scenario": scenario or "nightly", "simulated": True})

    def _post_settings(self) -> None:
        center = self.center
        body, ok = self._read_json_body()
        if not ok:
            self._error(400, "invalid JSON body")
            return
        if not isinstance(body, dict) or not isinstance(body.get("perfHold"), bool):
            self._error(400, "body must be {\"perfHold\": true|false}")
            return
        value = center.runner.set_perf_hold(body["perfHold"])
        self._send_json({"ok": True, "perfHold": value})


class CenterHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 64

    def __init__(self, server_address: tuple[str, int], center: Center):
        self.center = center
        super().__init__(server_address, CenterHandler)


def make_server(center: Center, host: str = "127.0.0.1", port: int = 8765) -> CenterHTTPServer:
    return CenterHTTPServer((host, int(port)), center)


def serve(
    repo_root: Path | str | None = None,
    host: str = "127.0.0.1",
    port: int = 8765,
    open_browser: bool = False,
) -> int:
    """Run the command center until Ctrl+C. Returns a process exit code."""
    center = Center(repo_root)
    try:
        httpd = make_server(center, host, port)
    except OSError as exc:
        print(f"could not bind {host}:{port}: {exc}", file=sys.stderr, flush=True)
        center.close()
        return 1
    actual_port = httpd.server_address[1]
    url = f"http://{host}:{actual_port}/"
    print(f"Redstone Command Center {center.version} listening on {url}", flush=True)
    print(f"repo: {center.repo_root}", flush=True)
    print("press Ctrl+C to stop (running jobs are cancelled; use the CLI for long runs)", flush=True)
    center.runner.events.append("ok", "runner", f"command center {center.version} listening on {url}")
    if open_browser:
        threading.Timer(0.5, lambda: webbrowser.open(url)).start()
    exit_code = 0
    try:
        httpd.serve_forever(poll_interval=0.25)
    except KeyboardInterrupt:
        print("stopping...", flush=True)
    except Exception:
        traceback.print_exc(file=sys.stderr)
        exit_code = 1
    finally:
        try:
            httpd.server_close()
        except Exception:
            pass
        center.close()
    return exit_code


def main(argv: list[str] | None = None) -> int:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
    except Exception:
        pass
    parser = argparse.ArgumentParser(description="Redstone Command Center server")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--open", action="store_true")
    args = parser.parse_args(argv)
    return serve(_REPO_ROOT, args.host, args.port, args.open)


if __name__ == "__main__":
    raise SystemExit(main())
