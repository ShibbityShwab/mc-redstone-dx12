#!/usr/bin/env python3
"""Redstone Command Center CLI (stdlib only, Python 3.11+).

    python eval/evalctl.py serve [--host 127.0.0.1] [--port 8765] [--open]
    python eval/evalctl.py plan --suite eval/suites/<name>.json
    python eval/evalctl.py run --suite <path> [--dry-run] [--tag <prefix>]
    python eval/evalctl.py launch --profile playable|performance|quality [--instance ...] [--dry-run]
    python eval/evalctl.py status [--json]
    python eval/evalctl.py selftest
    python eval/evalctl.py demo [--scenario nightly|quick]   # extra: safe scripted demo, no GPU
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import threading
import time
import traceback
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
REPO_ROOT = _HERE.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from eval import center_server  # noqa: E402
from eval.lib import benchcmd, demo, suites  # noqa: E402
from eval.lib.common import (  # noqa: E402
    VERSION,
    EventLog,
    ensure_dir,
    iso_now,
    short_now_stamp,
)
from eval.lib.probes import Probes  # noqa: E402
from eval.lib.runner import Runner, child_environment  # noqa: E402


def _print_json(payload: Any) -> None:
    print(json.dumps(payload, ensure_ascii=False, indent=2), flush=True)


def _fail(message: str, code: int = 2, *, json_error: bool = True) -> int:
    if json_error:
        print(json.dumps({"ok": False, "error": message}, ensure_ascii=False), file=sys.stderr, flush=True)
    else:
        print(f"error: {message}", file=sys.stderr, flush=True)
    return code


def _progress_watcher(runner: Runner, stop_event: threading.Event) -> None:
    """Print terminal job transitions to stderr while the suite runs."""
    seen: dict[str, str] = {}
    while not stop_event.wait(0.2):
        try:
            jobs = runner.list_jobs()
        except Exception:
            continue
        for job in jobs:
            status = job.get("status")
            job_id = job.get("id")
            if job_id is None:
                continue
            previous = seen.get(job_id)
            if previous != status:
                seen[job_id] = status
                if status in ("passed", "failed", "cancelled"):
                    detail = f"exit {job.get('exitCode')}" if job.get("exitCode") is not None else "no exit code"
                    print(
                        f"[{status}] {job_id} ({job.get('durationSec')}s, {detail})",
                        file=sys.stderr,
                        flush=True,
                    )


def _run_jobs(specs: list[dict[str, Any]], quality_parallel: int, *, dry_run: bool) -> tuple[int, list[dict[str, Any]]]:
    runner = Runner(REPO_ROOT)
    done = threading.Event()
    watcher = threading.Thread(target=_progress_watcher, args=(runner, done), daemon=True)
    watcher.start()
    exit_code = 0
    records: list[dict[str, Any]] = []
    try:
        if dry_run:
            for spec in specs:
                spec["dryRun"] = True
        submitted = runner.submit_many(specs, quality_parallel=quality_parallel)
        ids = [r["id"] for r in submitted]
        records = runner.wait_for(ids)
        if any(r["status"] != "passed" for r in records):
            exit_code = 1
    except KeyboardInterrupt:
        print("interrupted - cancelling running jobs", file=sys.stderr, flush=True)
        runner.shutdown(cancel_running=True)
        exit_code = 130
        records = runner.list_jobs()
    finally:
        done.set()
        watcher.join(timeout=1.0)
        runner.shutdown(cancel_running=False)
    return exit_code, records


def _job_summaries(specs_by_id: dict[str, dict[str, Any]], records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for record in records:
        spec = specs_by_id.get(record.get("id", ""), {})
        out.append(
            {
                "id": record.get("id"),
                "title": record.get("title"),
                "kind": record.get("kind"),
                "status": record.get("status"),
                "exitCode": record.get("exitCode"),
                "durationSec": record.get("durationSec"),
                "logPath": record.get("logPath"),
                "artifact": record.get("artifact"),
                "metrics": record.get("metrics"),
                "error": record.get("error"),
                "argv": spec.get("argv"),
            }
        )
    return out


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------
def cmd_plan(args: argparse.Namespace) -> int:
    try:
        suite = suites.load_suite(args.suite)
    except suites.SuiteError as exc:
        return _fail(str(exc), 2)
    _print_json(suites.build_plan(suite))
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    try:
        suite = suites.load_suite(args.suite, tag_prefix=args.tag)
    except suites.SuiteError as exc:
        return _fail(str(exc), 2)
    specs = suite["jobs"]
    specs_by_id = {spec["id"]: spec for spec in specs}
    try:
        exit_code, records = _run_jobs(specs, suite["qualityParallel"], dry_run=bool(args.dry_run))
    except Exception as exc:
        traceback.print_exc(file=sys.stderr)
        return _fail(f"run failed: {exc}", 1)
    _print_json(
        {
            "ok": exit_code == 0,
            "suite": suite["name"],
            "dryRun": bool(args.dry_run),
            "tagPrefix": args.tag,
            "qualityParallel": suite["qualityParallel"],
            "jobs": _job_summaries(specs_by_id, records),
        }
    )
    return exit_code


def _append_launch_record(record: dict[str, Any]) -> None:
    eval_dir = ensure_dir(REPO_ROOT / ".eval")
    launches = eval_dir / "launches.jsonl"
    try:
        with open(launches, "a", encoding="utf-8", newline="\n") as handle:
            handle.write(json.dumps(record, ensure_ascii=False) + "\n")
    except OSError:
        pass
    EventLog(eval_dir / "events.jsonl").append(
        "ok" if record.get("exitCode") == 0 else "error",
        "runner",
        f"launch {record.get('profile')} on {record.get('instance')} finished in {record.get('durationSec')}s "
        f"(exit {record.get('exitCode')})",
    )


def cmd_launch(args: argparse.Namespace) -> int:
    tag = args.tag or f"launch-{args.profile}-{short_now_stamp()}"
    try:
        plan = benchcmd.launch_plan(args.profile, args.instance, tag=tag)
    except ValueError as exc:
        return _fail(str(exc), 2)
    if args.dry_run:
        out = dict(plan)
        out["dryRun"] = True
        _print_json(out)
        return 0
    started_iso = iso_now()
    started = time.monotonic()
    exit_code: int | None
    try:
        proc = subprocess.run(
            plan["argv"], cwd=str(REPO_ROOT), env=child_environment(plan["argv"]), check=False
        )
        exit_code = int(proc.returncode)
    except OSError as exc:
        print(f"failed to start launch: {exc}", file=sys.stderr, flush=True)
        exit_code = 127
    duration = round(time.monotonic() - started, 3)
    record = {
        "schema": "redstone.eval.launch-record/1",
        "profile": plan["profile"],
        "instance": plan["instance"],
        "tag": plan["tag"],
        "argv": plan["argv"],
        "overrides": plan["overrides"],
        "startedAt": started_iso,
        "finishedAt": iso_now(),
        "durationSec": duration,
        "exitCode": exit_code,
        "dryRun": False,
    }
    _append_launch_record(record)
    _print_json({"ok": exit_code == 0, "launch": record})
    return 0 if exit_code == 0 else 1


def cmd_status(args: argparse.Namespace) -> int:
    probes = Probes(REPO_ROOT)
    snapshot = probes.snapshot(None, after=0, uptime_sec=0.0, version=VERSION)
    if args.json:
        _print_json(snapshot)
        return 0
    center = snapshot["center"]
    summary = snapshot["summary"]
    print(f"Redstone Command Center status - {snapshot['now']}")
    print(f"repo: {center['repoRoot']}   perfHold: {center['perfHold']}   qualitySlots: {summary['qualitySlots']}")
    print(
        f"jobs: {summary['running']} running, {summary['queued']} queued, "
        f"{summary['passed']} passed, {summary['failed']} failed"
    )
    for job in snapshot["jobs"][-12:]:
        print(f"  [{job.get('status')}] {job.get('id')} ({job.get('kind')}) {job.get('durationSec')}s")
    print("clients:")
    if snapshot["clients"]:
        for client in snapshot["clients"]:
            print(
                f"  {client.get('name')} pid={client.get('pid')} running={client.get('running')} "
                f"fps={client.get('fps')} presented={client.get('presentedFps')} guard={client.get('guard')}"
            )
    else:
        print("  (none)")
    print("runs:")
    if snapshot["runs"]:
        for run in snapshot["runs"][:5]:
            print(
                f"  {run.get('runId')} tier={run.get('tier')} verdict={run.get('verdict')} "
                f"duration={run.get('durationSec')}s finished={run.get('finishedAt')}"
            )
    else:
        print("  (none)")
    print("workers:")
    for worker in snapshot["workers"]:
        print(f"  {worker.get('id')} [{worker.get('status')}] {worker.get('branch')} dirty={worker.get('dirty')}")
    return 0


def cmd_demo(args: argparse.Namespace) -> int:
    specs = demo.demo_specs(args.scenario)
    specs_by_id = {spec["id"]: spec for spec in specs}
    try:
        exit_code, records = _run_jobs(specs, 2, dry_run=False)
    except Exception as exc:
        traceback.print_exc(file=sys.stderr)
        return _fail(f"demo failed: {exc}", 1)
    _print_json(
        {
            "ok": exit_code == 0,
            "simulated": True,
            "scenario": args.scenario or "nightly",
            "jobs": _job_summaries(specs_by_id, records),
        }
    )
    return exit_code


def cmd_selftest(args: argparse.Namespace) -> int:
    tests_dir = _HERE / "tests"
    cmd = [sys.executable, "-m", "unittest", "discover", "-s", str(tests_dir), "-t", str(REPO_ROOT), "-v"]
    print("selftest: " + " ".join(cmd), flush=True)
    env = dict(os.environ)
    env["PYTHONPATH"] = str(REPO_ROOT) + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), env=env, check=False)
    if proc.returncode == 0:
        print("selftest: OK", flush=True)
    else:
        print(f"selftest: FAILED (exit {proc.returncode})", flush=True)
    return int(proc.returncode)


def cmd_serve(args: argparse.Namespace) -> int:
    return center_server.serve(REPO_ROOT, args.host, args.port, args.open)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="evalctl.py", description="Redstone Command Center CLI")
    parser.add_argument("--version", action="version", version=f"redstone-evalctl {VERSION}")
    sub = parser.add_subparsers(dest="command", required=True)

    p_serve = sub.add_parser("serve", help="serve the command center UI and API")
    p_serve.add_argument("--host", default="127.0.0.1")
    p_serve.add_argument("--port", type=int, default=8765)
    p_serve.add_argument("--open", action="store_true", help="open the UI in the default browser")
    p_serve.set_defaults(func=cmd_serve)

    p_plan = sub.add_parser("plan", help="validate a suite and print its JSON plan")
    p_plan.add_argument("--suite", required=True)
    p_plan.set_defaults(func=cmd_plan)

    p_run = sub.add_parser("run", help="run a suite through the lane scheduler")
    p_run.add_argument("--suite", required=True)
    p_run.add_argument("--dry-run", action="store_true", help="record/print commands only; execute nothing")
    p_run.add_argument("--tag", default=None, help="prefix applied to bench tags")
    p_run.set_defaults(func=cmd_run)

    p_launch = sub.add_parser("launch", help="fast in-world launch through scripts/bench.ps1")
    p_launch.add_argument("--profile", required=True, choices=sorted(benchcmd.LAUNCH_PROFILES))
    p_launch.add_argument("--instance", default="DX12-26.4-factory")
    p_launch.add_argument("--dry-run", action="store_true")
    p_launch.add_argument("--tag", default=None, help="override the bench tag (default launch-<profile>-<stamp>)")
    p_launch.set_defaults(func=cmd_launch)

    p_status = sub.add_parser("status", help="summarise jobs, clients, runs and workers")
    p_status.add_argument("--json", action="store_true")
    p_status.set_defaults(func=cmd_status)

    p_selftest = sub.add_parser("selftest", help="run the offline Python unit tests")
    p_selftest.set_defaults(func=cmd_selftest)

    p_demo = sub.add_parser("demo", help="run a short simulated demo job set (no GPU/client)")
    p_demo.add_argument("--scenario", default="nightly", choices=list(demo.DEMO_SCENARIOS))
    p_demo.set_defaults(func=cmd_demo)
    return parser


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
        except Exception:
            pass
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except KeyboardInterrupt:
        return 130
    except suites.SuiteError as exc:
        return _fail(str(exc), 2)
    except BrokenPipeError:
        return 0
    except Exception as exc:
        traceback.print_exc(file=sys.stderr)
        return _fail(f"unexpected error: {exc}", 1)


if __name__ == "__main__":
    raise SystemExit(main())
