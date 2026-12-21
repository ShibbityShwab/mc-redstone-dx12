"""Offline tests for suite validation, the lane scheduler, cancellation,
bench command building, metric parsing and the CLI's read-only commands.

Every test runs against a temporary repo root and trivial Python commands -
no Minecraft client, GPU, PowerShell benchmark or network is touched.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from eval.lib import benchcmd, demo, suites
from eval.lib.common import (
    KINDS,
    SNAPSHOT_SCHEMA,
    is_pid_alive,
    iso_now,
    parse_iso,
    read_json,
)
from eval.lib.runner import (
    CANCELLED,
    FAILED,
    PASSED,
    QUEUED,
    RUNNING,
    JobConflictError,
    Runner,
    child_environment,
)
from eval.lib import probes as probes_mod

REPO_ROOT = Path(__file__).resolve().parents[2]
EVALCTL = REPO_ROOT / "eval" / "evalctl.py"


def sleep_argv(seconds: float, marker: str | None = None) -> list[str]:
    code = f"import time; time.sleep({seconds}); print('{marker or 'slept'}', flush=True)"
    return [sys.executable, "-c", code]


def cmd_job(job_id: str, kind: str = "correctness", *, seconds: float = 0.05, argv: list[str] | None = None, **extra):
    raw = {
        "id": job_id,
        "title": f"test {job_id}",
        "kind": kind,
        "type": "command",
        "argv": argv if argv is not None else sleep_argv(seconds, job_id),
    }
    raw.update(extra)
    return raw


def suite(jobs: list[dict], *, quality_parallel: int | None = 2, name: str = "unit") -> dict:
    doc = {"schema": "redstone.eval.suite/1", "name": name, "description": "tmp test suite", "jobs": jobs}
    if quality_parallel is not None:
        doc["qualityParallel"] = quality_parallel
    return suites.validate_suite(doc)


def overlaps(a: dict, b: dict) -> bool:
    a0, a1 = parse_iso(a["startedAt"]), parse_iso(a["finishedAt"])
    b0, b1 = parse_iso(b["startedAt"]), parse_iso(b["finishedAt"])
    if None in (a0, a1, b0, b1):
        return False
    return a0 < b1 and b0 < a1


def max_concurrency(records: list[dict]) -> int:
    events: list[tuple] = []
    for record in records:
        start, end = parse_iso(record["startedAt"]), parse_iso(record["finishedAt"])
        if start and end:
            events.append((start, 1))
            events.append((end, -1))
    # process ends (-1) before starts (+1) at the same instant
    events.sort(key=lambda item: (item[0], item[1]))
    current = best = 0
    for _, delta in events:
        current += delta
        best = max(best, current)
    return best


class TempRepoCase(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="cc-runner-")
        self.repo = Path(self._td.name)
        self.runner = Runner(self.repo)
        self.addCleanup(self._td.cleanup)
        self.addCleanup(lambda: self.runner.shutdown(cancel_running=True, timeout=8.0))


class SuiteValidationTests(unittest.TestCase):
    def test_valid_suite_normalises_defaults(self) -> None:
        doc = {
            "schema": "redstone.eval.suite/1",
            "name": "nightly",
            "description": "d",
            "qualityParallel": 9,
            "jobs": [
                {
                    "id": "perf-garden",
                    "kind": "performance",
                    "title": "Garden fps",
                    "type": "bench",
                    "mode": "matrix",
                    "scenarios": "bench/scenarios/garden-artifact.json",
                    "tag": "eval-garden",
                    "maxFps": 240,
                    "winWidth": 2560,
                    "winHeight": 1440,
                },
                {
                    "id": "quality-ab",
                    "kind": "quality",
                    "type": "bench",
                    "mode": "parallel",
                    "instances": 2,
                    "scenarios": "bench/scenarios/smoke-fps.json",
                    "tag": "eval-quality",
                },
                {"id": "unit", "kind": "correctness", "type": "command", "argv": ["python", "-c", "print('ok')"]},
            ],
        }
        result = suites.validate_suite(doc)
        self.assertEqual(result["schema"], "redstone.eval.suite/1")
        self.assertEqual(result["qualityParallel"], 3)  # clamped from 9
        self.assertEqual(result["qualityParallelRequested"], 9)
        perf, quality, unit = result["jobs"]
        self.assertEqual(perf["lane"], "performance")
        self.assertEqual(quality["lane"], "quality")
        self.assertEqual(unit["lane"], "correctness")
        self.assertEqual(perf["tags"], ["nightly"])
        # -NoBuild defaults on; no -Instances in matrix mode
        self.assertIn("-NoBuild", perf["argv"])
        self.assertNotIn("-Instances", perf["argv"])
        self.assertEqual(quality["bench"]["instances"], 2)
        self.assertIn("-Instances", quality["argv"])
        self.assertEqual(quality["argv"][quality["argv"].index("-Instances") + 1], "2")
        plan = suites.build_plan(result)
        self.assertEqual(plan["schema"], "redstone.eval.plan/1")
        self.assertEqual([j["id"] for j in plan["jobs"]], ["perf-garden", "quality-ab", "unit"])
        self.assertEqual(plan["jobs"][0]["benchTag"], "eval-garden")
        self.assertIsNone(plan["jobs"][2]["artifact"])

    def test_quality_parallel_default_and_clamp(self) -> None:
        def qp(value):
            doc = {"schema": "redstone.eval.suite/1", "name": "s", "jobs": [cmd_job("a")]}
            if value is not None:
                doc["qualityParallel"] = value
            return suites.validate_suite(doc)["qualityParallel"]

        self.assertEqual(qp(None), 2)
        self.assertEqual(qp(0), 1)
        self.assertEqual(qp(-5), 1)
        self.assertEqual(qp(1), 1)
        self.assertEqual(qp(2), 2)
        self.assertEqual(qp(3), 3)
        self.assertEqual(qp(99), 3)
        for bad in (True, "2", 2.5, None.__class__):
            with self.assertRaises(suites.SuiteError):
                qp(bad)

    def test_validation_errors(self) -> None:
        good = cmd_job("ok")

        def bad(mutator):
            doc = {"schema": "redstone.eval.suite/1", "name": "s", "jobs": [dict(good)]}
            mutator(doc)
            with self.assertRaises(suites.SuiteError) as ctx:
                suites.validate_suite(doc)
            return str(ctx.exception)

        self.assertIn("schema", bad(lambda d: d.update(schema="wrong/1")))
        self.assertIn("name", bad(lambda d: d.pop("name")))
        self.assertIn("unknown kind", bad(lambda d: d["jobs"][0].update(kind="gpu-magic")))
        self.assertIn("duplicate", bad(lambda d: d["jobs"].append(dict(good))))
        self.assertIn("argv", bad(lambda d: d["jobs"][0].pop("argv")))
        self.assertIn("argv", bad(lambda d: d["jobs"][0].update(argv="python -c print(1)")))
        self.assertIn("argv", bad(lambda d: d["jobs"][0].update(argv=[1, 2])))
        self.assertIn("invalid", bad(lambda d: d["jobs"][0].update(id="../evil")))
        self.assertIn("invalid", bad(lambda d: d["jobs"][0].update(id="a/b")))
        self.assertIn("invalid", bad(lambda d: d["jobs"][0].update(id="..")))
        self.assertIn("type", bad(lambda d: d["jobs"][0].update(type="shell")))
        self.assertIn("jobs", bad(lambda d: d.update(jobs=[])))
        self.assertIn("jobs", bad(lambda d: d.update(jobs="nope")))
        self.assertIn("scenarios", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench"})))
        self.assertIn("mode", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "mode": "parallelx", "scenarios": "s.json"})))
        self.assertIn("instances", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "mode": "parallel", "instances": 1, "scenarios": "s.json"})))
        self.assertIn("instances", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "mode": "parallel", "instances": 9, "scenarios": "s.json"})))
        self.assertIn("pidScoped", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "mode": "parallel", "instances": 2, "pidScoped": True, "scenarios": "s.json"})))
        self.assertIn("overrides", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "scenarios": "s.json", "overrides": "nonsense"})))
        self.assertIn("overrides", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "scenarios": "s.json", "overrides": "not_a_key=1"})))
        bench_base = {"id": "b", "kind": "quality", "type": "bench", "scenarios": "s.json"}
        self.assertIn("maxFps", bad(lambda d: d["jobs"].__setitem__(0, dict(bench_base, maxFps="fast"))))
        self.assertIn("maxFps", bad(lambda d: d["jobs"].__setitem__(0, dict(bench_base, maxFps=0))))
        self.assertIn("title", bad(lambda d: d["jobs"][0].update(title=5)))
        self.assertIn("tags", bad(lambda d: d["jobs"][0].update(tags="tag")))
        self.assertIn("dryRun", bad(lambda d: d["jobs"][0].update(dryRun="yes")))
        self.assertIn("clientStateFile", bad(lambda d: d["jobs"].__setitem__(0, {"id": "b", "kind": "quality", "type": "bench", "scenarios": "s.json", "clientStateFile": "../escape.json"})))

    def test_windows_powershell_children_get_a_clean_module_path(self) -> None:
        base = {
            "PSModulePath": r"C:\Program Files\PowerShell\7\Modules;C:\Windows\System32\WindowsPowerShell\v1.0\Modules",
            "SystemRoot": r"C:\Windows",
            "ProgramFiles": r"C:\Program Files",
            "USERPROFILE": r"C:\Users\tester",
            "KEEP_ME": "1",
        }
        if os.name != "nt":
            self.skipTest("Windows-only module path sanitising")
        env = child_environment(["powershell.exe", "-NoProfile", "-File", "scripts/bench.ps1"], base)
        parts = env["PSModulePath"].split(os.pathsep)
        self.assertTrue(parts[0].endswith(r"WindowsPowerShell\Modules"))
        self.assertTrue(any(p.lower().endswith(r"system32\windowspowershell\v1.0\modules") for p in parts))
        self.assertFalse(any("PowerShell\\7" in p for p in parts))
        self.assertEqual(env["KEEP_ME"], "1")
        self.assertEqual(base["PSModulePath"].split(os.pathsep)[0], r"C:\Program Files\PowerShell\7\Modules")
        py_env = child_environment(["python", "-c", "print(1)"], base)
        self.assertEqual(py_env["PSModulePath"], base["PSModulePath"])

    def test_bench_argv_exact_full_spec(self) -> None:
        raw = {
            "id": "p1",
            "kind": "performance",
            "type": "bench",
            "mode": "matrix",
            "scenarios": "bench/scenarios/x.json",
            "tag": "t1",
            "noBuild": True,
            "maxFps": 240,
            "winWidth": 2560,
            "winHeight": 1440,
            "warmupFrames": 300,
            "fpsFrames": 60,
            "overrides": "amd_fg=0;render_scale=100",
            "gpuTiming": True,
            "keepClient": True,
            "pidScoped": True,
            "clientStateFile": "factory/tmp/c.json",
            "instanceId": "DX12-26.4-factory",
        }
        spec = suites.validate_job_spec(raw, where="job")
        expected = [
            "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "scripts/bench.ps1",
            "-Mode", "matrix", "-Scenarios", "bench/scenarios/x.json", "-NoBuild",
            "-Overrides", "amd_fg=0;render_scale=100",
            "-MaxFps", "240", "-WinWidth", "2560", "-WinHeight", "1440", "-WarmupFrames", "300",
            "-FpsFrames", "60", "-Tag", "t1", "-GpuTiming", "-KeepClient", "-PidScoped",
            "-ClientStateFile", "factory/tmp/c.json", "-InstanceId", "DX12-26.4-factory",
        ]
        self.assertEqual(spec["argv"], expected)
        self.assertEqual(spec["bench"]["tag"], "t1")

        # noBuild false omits the switch; matrix never gets -Instances
        raw2 = dict(raw, id="p2", noBuild=False, mode="matrix", instances=3, gpuTiming=False, keepClient=False, pidScoped=False)
        raw2.pop("clientStateFile")
        spec2 = suites.validate_job_spec(raw2, where="job")
        self.assertNotIn("-NoBuild", spec2["argv"])
        self.assertNotIn("-Instances", spec2["argv"])
        self.assertNotIn("-GpuTiming", spec2["argv"])
        self.assertNotIn("-KeepClient", spec2["argv"])
        self.assertNotIn("-PidScoped", spec2["argv"])
        self.assertNotIn("-ClientStateFile", spec2["argv"])

        # parallel mode defaults to 2 instances
        spec3 = suites.validate_job_spec(
            {"id": "q1", "kind": "quality", "type": "bench", "mode": "parallel", "scenarios": "s.json"}, where="job"
        )
        self.assertEqual(spec3["argv"][spec3["argv"].index("-Instances") + 1], "2")

    def test_tag_prefix_is_applied_once(self) -> None:
        doc = {"schema": "redstone.eval.suite/1", "name": "s", "jobs": [
            {"id": "a", "kind": "quality", "type": "bench", "scenarios": "s.json", "tag": "eval-garden"},
            {"id": "b", "kind": "quality", "type": "bench", "scenarios": "s.json", "tag": "run1-eval-q"},
        ]}
        normal = suites.validate_suite(doc, tag_prefix="run1")
        self.assertEqual(normal["jobs"][0]["bench"]["tag"], "run1-eval-garden")
        self.assertEqual(normal["jobs"][1]["bench"]["tag"], "run1-eval-q")
        # no prefix: tag defaults to the job id
        plain = suites.validate_suite({"schema": "redstone.eval.suite/1", "name": "s", "jobs": [
            {"id": "job-x", "kind": "quality", "type": "bench", "scenarios": "s.json"}
        ]})
        self.assertEqual(plain["jobs"][0]["bench"]["tag"], "job-x")


class SchedulerTests(TempRepoCase):
    def test_performance_is_serial_exclusive_and_quality_runs_parallel(self) -> None:
        jobs = [
            cmd_job("perf-a", "performance", seconds=0.45),
            cmd_job("quality-b", "quality", seconds=0.35),
            cmd_job("perf-c", "performance", seconds=0.3),
            cmd_job("quality-d", "parity", seconds=0.35),
            cmd_job("correct-e", "correctness", seconds=0.35),
        ]
        records = self.runner.run_suite(suite(jobs, quality_parallel=2), timeout=30)
        by_id = {r["id"]: r for r in records}
        self.assertTrue(all(r["status"] == PASSED for r in records), records)

        # performance lane order follows submission order
        perf_a, perf_c = by_id["perf-a"], by_id["perf-c"]
        self.assertLessEqual(parse_iso(perf_a["finishedAt"]), parse_iso(perf_c["startedAt"]))
        # no job runs while a performance job runs, and no performance job overlaps anything
        for perf in (perf_a, perf_c):
            for other in records:
                if other["id"] != perf["id"]:
                    self.assertFalse(overlaps(perf, other), f"{perf['id']} overlapped {other['id']}")
        # nothing starts before perf-a; perf-c waits for quality-b; quality-d and correct-e share the 2 slots
        self.assertLessEqual(parse_iso(perf_a["finishedAt"]), parse_iso(by_id["quality-b"]["startedAt"]))
        self.assertLessEqual(parse_iso(by_id["quality-b"]["finishedAt"]), parse_iso(perf_c["startedAt"]))
        self.assertTrue(overlaps(by_id["quality-d"], by_id["correct-e"]), "non-perf jobs should use parallel slots")
        self.assertEqual(max_concurrency(records), 2)
        # lanes are recorded on each job
        self.assertEqual(by_id["quality-d"]["lane"], "quality")
        self.assertEqual(by_id["correct-e"]["lane"], "correctness")

    def test_performance_waits_for_running_quality_to_drain(self) -> None:
        self.runner.set_quality_parallel(2)
        q = self.runner.submit(suites.validate_job_spec(cmd_job("q-long", "quality", seconds=0.5), where="job"))
        p = self.runner.submit(suites.validate_job_spec(cmd_job("p-next", "performance", seconds=0.2), where="job"))
        records = self.runner.wait_for([q["id"], p["id"]], timeout=20)
        by_id = {r["id"]: r for r in records}
        self.assertTrue(all(r["status"] == PASSED for r in records))
        self.assertLessEqual(parse_iso(by_id["q-long"]["finishedAt"]), parse_iso(by_id["p-next"]["startedAt"]))
        self.assertFalse(overlaps(by_id["q-long"], by_id["p-next"]))

    def test_quality_parallel_cap_and_clamp(self) -> None:
        self.assertEqual(self.runner.set_quality_parallel(99), 3)
        self.assertEqual(self.runner.set_quality_parallel(0), 1)
        self.assertEqual(self.runner.set_quality_parallel(2), 2)

        jobs = [cmd_job(f"q{i}", "quality", seconds=0.4) for i in range(4)]
        started = time.monotonic()
        records = self.runner.run_suite(suite(jobs, quality_parallel=2), timeout=30)
        elapsed = time.monotonic() - started
        self.assertTrue(all(r["status"] == PASSED for r in records))
        self.assertLessEqual(max_concurrency(records), 2, "quality cap of 2 must never be exceeded")
        self.assertEqual(max_concurrency(records), 2, "two quality jobs should run at the same time")
        # Two waves of two jobs must beat the serial sum of the same jobs (wall clock
        # is not asserted directly because Python start-up time varies under load).
        total_job_time = sum(r["durationSec"] for r in records)
        self.assertLess(elapsed, total_job_time * 0.9, f"expected overlap: elapsed={elapsed:.2f}s total_job_time={total_job_time:.2f}s")
        self.assertEqual(self.runner.quality_parallel, 2)

    def test_perf_hold_pauses_performance_but_not_quality(self) -> None:
        self.assertTrue(self.runner.set_perf_hold(True))
        settings = read_json(self.repo / ".eval" / "settings.json")
        self.assertEqual(settings["perfHold"], True)
        perf = self.runner.submit(suites.validate_job_spec(cmd_job("held-perf", "performance", seconds=0.2), where="job"))
        quality = self.runner.submit(suites.validate_job_spec(cmd_job("free-quality", "quality", seconds=0.25), where="job"))
        q_rec = self.runner.wait_for([quality["id"]], timeout=15)[0]
        self.assertEqual(q_rec["status"], PASSED)
        time.sleep(0.35)
        held = self.runner.get_job(perf["id"])
        self.assertEqual(held["status"], QUEUED, "performance job must stay queued while perfHold is on")
        self.assertIsNone(held["startedAt"])
        self.assertIsNone(held["exitCode"])
        events, _ = self.runner.events.read_after(0, limit=500)
        self.assertTrue(any("held" in e["message"] and "perfHold" in e["message"] for e in events), events)

        # release the hold: the perf job runs after the quality job finished and alone
        self.assertFalse(self.runner.set_perf_hold(False))
        p_rec = self.runner.wait_for([perf["id"]], timeout=15)[0]
        self.assertEqual(p_rec["status"], PASSED)
        self.assertLessEqual(parse_iso(q_rec["finishedAt"]), parse_iso(p_rec["startedAt"]))
        self.assertEqual(read_json(self.repo / ".eval" / "settings.json")["perfHold"], False)

        # a fresh runner loads the persisted hold
        self.runner.set_perf_hold(True)
        other = Runner(self.repo)
        try:
            self.assertTrue(other.perf_hold)
        finally:
            other.shutdown(cancel_running=True)

    def test_hold_blocks_perf_queued_before_quality(self) -> None:
        self.runner.set_perf_hold(True)
        perf = self.runner.submit(suites.validate_job_spec(cmd_job("held-head", "performance", seconds=0.2), where="job"))
        quality = self.runner.submit(suites.validate_job_spec(cmd_job("behind-held", "quality", seconds=0.2), where="job"))
        records = self.runner.wait_for([quality["id"]], timeout=15)
        self.assertEqual(records[0]["status"], PASSED)
        self.assertEqual(self.runner.get_job(perf["id"])["status"], QUEUED)
        self.runner.set_perf_hold(False)
        self.assertEqual(self.runner.wait_for([perf["id"]], timeout=15)[0]["status"], PASSED)


class JobExecutionTests(TempRepoCase):
    CONTRACT_KEYS = {
        "id", "title", "kind", "lane", "status", "progress", "createdAt", "startedAt", "finishedAt",
        "durationSec", "exitCode", "logPath", "artifact", "worker", "metrics", "tags", "error",
    }

    def test_command_runs_without_shell_and_record_shape(self) -> None:
        tricky = "a; echo pwned && whoami | x"
        argv = [sys.executable, "-c", "import sys; print('ARG=' + sys.argv[1])", tricky]
        spec = suites.validate_job_spec(cmd_job("cmd-ok", argv=argv, title="Tricky arg"), where="job")
        record = self.runner.submit(spec)
        self.assertEqual(record["status"] in (QUEUED, RUNNING), True)
        done = self.runner.wait_for(["cmd-ok"], timeout=15)[0]
        self.assertEqual(done["status"], PASSED, done)
        self.assertEqual(done["exitCode"], 0)
        self.assertEqual(set(done.keys()), self.CONTRACT_KEYS)
        self.assertEqual(done["logPath"], ".eval/jobs/cmd-ok.log")
        self.assertEqual(done["worker"], "center")
        self.assertIsNone(done["progress"])
        self.assertIsNone(done["error"])
        self.assertIsNone(done["artifact"])
        self.assertEqual(done["metrics"], {"fps": None, "gpuFrameMs": None, "maskRaw": None, "maskResolved": None})
        self.assertEqual(done["tags"], ["correctness"])
        self.assertIsInstance(done["durationSec"], float)
        # the shell metacharacters arrived as one literal argv element
        log_text = (self.repo / ".eval" / "jobs" / "cmd-ok.log").read_text(encoding="utf-8")
        self.assertIn("ARG=" + tricky, log_text)
        self.assertEqual(log_text.count("pwned"), 2)  # once in the echoed command, once in ARG= output
        self.assertNotIn("uid=", log_text)
        self.assertIn("status=passed", log_text)
        # persisted state file is the same record
        on_disk = read_json(self.repo / ".eval" / "jobs" / "cmd-ok.json")
        self.assertEqual(on_disk, done)

    def test_failing_and_missing_commands_are_recorded(self) -> None:
        fail_spec = suites.validate_job_spec(cmd_job("cmd-fail", argv=[sys.executable, "-c", "import sys; print('bad'); sys.exit(3)"]), where="job")
        missing_spec = suites.validate_job_spec(cmd_job("cmd-missing", argv=["definitely-not-a-real-program-xyz"]), where="job")
        self.runner.submit(fail_spec)
        self.runner.submit(missing_spec)
        records = self.runner.wait_for(["cmd-fail", "cmd-missing"], timeout=15)
        by_id = {r["id"]: r for r in records}
        self.assertEqual(by_id["cmd-fail"]["status"], FAILED)
        self.assertEqual(by_id["cmd-fail"]["exitCode"], 3)
        self.assertIn("3", by_id["cmd-fail"]["error"])
        self.assertEqual(by_id["cmd-missing"]["status"], FAILED)
        self.assertIsNone(by_id["cmd-missing"]["exitCode"])
        self.assertIn("failed to start", by_id["cmd-missing"]["error"])
        self.assertIn("bad", (self.repo / ".eval" / "jobs" / "cmd-fail.log").read_text(encoding="utf-8"))

    def test_dry_run_records_commands_without_executing(self) -> None:
        marker = self.repo / "should-not-exist.txt"
        dry_cmd = cmd_job(
            "dry-cmd",
            argv=[sys.executable, "-c", f"open({str(marker)!r}, 'w').write('executed')"],
            dryRun=True,
        )
        bench_raw = {
            "id": "dry-bench",
            "kind": "performance",
            "type": "bench",
            "scenarios": "bench/scenarios/smoke-fps.json",
            "tag": "dry-bench",
            "dryRun": True,
        }
        records = self.runner.run_suite(suite([dry_cmd, bench_raw], quality_parallel=2), timeout=20)
        by_id = {r["id"]: r for r in records}
        self.assertTrue(all(r["status"] == PASSED and r["exitCode"] == 0 for r in records), records)
        self.assertFalse(marker.exists(), "dry-run command must not execute")
        self.assertFalse((self.repo / "bench" / "matrix-dry-bench.jsonl").exists())
        self.assertIsNone(by_id["dry-bench"]["artifact"])
        self.assertEqual(by_id["dry-bench"]["metrics"]["fps"], None)
        log_text = (self.repo / ".eval" / "jobs" / "dry-bench.log").read_text(encoding="utf-8")
        self.assertIn("DRY RUN", log_text)
        self.assertIn("scripts/bench.ps1", log_text)
        self.assertIn("-Mode matrix", log_text)
        self.assertIn("-Tag dry-bench", log_text)
        self.assertIn("-NoBuild", log_text)

    def test_duplicate_active_id_is_rejected(self) -> None:
        slow = suites.validate_job_spec(cmd_job("same-id", "performance", seconds=0.4), where="job")
        self.runner.submit(slow)
        with self.assertRaises(JobConflictError):
            self.runner.submit(slow)
        self.runner.wait_for(["same-id"], timeout=15)
        # finished ids may be overwritten by a later run
        quick = suites.validate_job_spec(cmd_job("same-id", "correctness", seconds=0.02), where="job")
        record = self.runner.submit(quick)
        self.assertEqual(record["status"], QUEUED)
        self.assertEqual(self.runner.wait_for(["same-id"], timeout=15)[0]["status"], PASSED)

    def test_cancel_queued_job(self) -> None:
        self.runner.set_perf_hold(True)
        perf = self.runner.submit(suites.validate_job_spec(cmd_job("held-cancel", "performance", seconds=0.2), where="job"))
        time.sleep(0.25)
        self.assertEqual(self.runner.get_job(perf["id"])["status"], QUEUED)
        ok, message = self.runner.cancel_job("held-cancel")
        self.assertTrue(ok, message)
        record = self.runner.get_job("held-cancel")
        self.assertEqual(record["status"], CANCELLED)
        self.assertIsNone(record["exitCode"])
        self.assertIsNone(record["startedAt"])
        self.assertEqual(record["durationSec"], 0.0)
        self.assertIn("cancelled", record["error"])
        self.runner.set_perf_hold(False)
        time.sleep(0.3)
        self.assertEqual(self.runner.get_job("held-cancel")["status"], CANCELLED, "cancelled job must never start")
        self.assertFalse((self.repo / ".eval" / "jobs" / "held-cancel.log").exists())
        ok, message = self.runner.cancel_job("held-cancel")
        self.assertFalse(ok)
        self.assertFalse(self.runner.cancel_job("no-such-job")[0])

    def test_cancel_running_job_kills_process_tree(self) -> None:
        child_pid_file = self.repo / "child.pid"
        parent_code = (
            "import subprocess, sys, time\n"
            "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
            "open(sys.argv[1], 'w').write(str(child.pid))\n"
            "print('parent-ready', flush=True)\n"
            "time.sleep(60)\n"
        )
        argv = [sys.executable, "-c", parent_code, str(child_pid_file)]
        self.runner.submit(suites.validate_job_spec(cmd_job("tree-kill", argv=argv), where="job"))
        deadline = time.monotonic() + 10
        pid = None
        while time.monotonic() < deadline:
            job = self.runner.get_job("tree-kill")
            if job["status"] == RUNNING and child_pid_file.exists():
                text = child_pid_file.read_text(encoding="utf-8").strip()
                if text:
                    pid = int(text)
                    break
            time.sleep(0.05)
        self.assertIsNotNone(pid, "child pid was never written")
        self.assertTrue(is_pid_alive(pid), "grandchild should be running before cancel")

        started = time.monotonic()
        ok, message = self.runner.cancel_job("tree-kill")
        self.assertTrue(ok, message)
        record = self.runner.wait_for(["tree-kill"], timeout=10)[0]
        self.assertEqual(record["status"], CANCELLED)
        self.assertLess(time.monotonic() - started, 8.0, "cancel should not wait for the 60s sleep")
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and is_pid_alive(pid):
            time.sleep(0.05)
        self.assertFalse(is_pid_alive(pid), "grandchild process must be dead after tree kill")
        log_text = (self.repo / ".eval" / "jobs" / "tree-kill.log").read_text(encoding="utf-8")
        self.assertIn("parent-ready", log_text)
        self.assertIn("status=cancelled", log_text)
        # queued/running flags cleared; runner still works
        ok, _ = self.runner.cancel_job("tree-kill")
        self.assertFalse(ok)
        self.runner.submit(suites.validate_job_spec(cmd_job("after-cancel", seconds=0.02), where="job"))
        self.assertEqual(self.runner.wait_for(["after-cancel"], timeout=10)[0]["status"], PASSED)

    def test_job_files_are_atomic_and_events_are_monotonic(self) -> None:
        jobs = [cmd_job(f"ev{i}", "quality", seconds=0.03) for i in range(3)]
        self.runner.run_suite(suite(jobs, quality_parallel=2), timeout=20)
        jobs_dir = self.repo / ".eval" / "jobs"
        names = sorted(p.name for p in jobs_dir.iterdir())
        self.assertEqual(names, ["ev0.json", "ev0.log", "ev1.json", "ev1.log", "ev2.json", "ev2.log"])
        lines = (self.repo / ".eval" / "events.jsonl").read_text(encoding="utf-8").splitlines()
        events = [json.loads(line) for line in lines if line.strip()]
        seqs = [e["seq"] for e in events]
        self.assertEqual(seqs, sorted(seqs))
        self.assertEqual(len(seqs), len(set(seqs)), "event seq must be unique")
        self.assertEqual(seqs[0], 1)
        self.assertTrue(all(e["source"] == "runner" for e in events))
        self.assertTrue(all(e["level"] in ("info", "ok", "warn", "error") for e in events))
        after, last = self.runner.events.read_after(seqs[-2])
        self.assertEqual([e["seq"] for e in after], [seqs[-1]])
        self.assertEqual(last, seqs[-1])
        # a fresh EventLog continues the sequence across restarts
        fresh = probes_mod.EventLog(self.repo / ".eval" / "events.jsonl")
        new_event = fresh.append("info", "runner", "after restart")
        self.assertEqual(new_event["seq"], seqs[-1] + 1)

    def test_cancelled_pending_jobs_do_not_leak_into_next_run(self) -> None:
        self.runner.set_perf_hold(True)
        specs = [suites.validate_job_spec(cmd_job("p-held", "performance", seconds=0.05), where="job")]
        self.runner.submit(specs[0])
        ok, _ = self.runner.cancel_job("p-held")
        self.assertTrue(ok)
        self.runner.set_perf_hold(False)
        self.runner.submit(suites.validate_job_spec(cmd_job("q-after", "quality", seconds=0.05), where="job"))
        rec = self.runner.wait_for(["q-after"], timeout=10)[0]
        self.assertEqual(rec["status"], PASSED)
        self.assertEqual(self.runner.get_job("p-held")["status"], CANCELLED)

    def test_quick_demo_specs_run_through_runner(self) -> None:
        specs = demo.demo_specs("quick")
        self.assertEqual(len(specs), 5)
        self.assertEqual([s["kind"] for s in specs], ["performance", "quality", "quality", "parity", "correctness"])
        for spec in specs:
            self.assertEqual(spec["type"], "command")
            self.assertEqual(spec["argv"][0], sys.executable)
            self.assertIn("SIMULATED", spec["argv"][-1])
            self.assertNotIn("bench.ps1", " ".join(spec["argv"][:-1]))
            self.assertIn("demo", spec["tags"])
        started = time.monotonic()
        records = self.runner.run_suite(suite(demo.demo_specs("quick"), quality_parallel=2), timeout=30)
        self.assertTrue(all(r["status"] == PASSED for r in records), records)
        self.assertLess(time.monotonic() - started, 15.0)
        for record in records:
            log = (self.repo / record["logPath"]).read_text(encoding="utf-8")
            self.assertIn("SIMULATED", log)
        perf = next(r for r in records if r["kind"] == "performance")
        others = [r for r in records if r["kind"] != "performance"]
        for other in others:
            self.assertFalse(overlaps(perf, other), "demo performance job must stay exclusive")


class BenchMetricsTests(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="cc-bench-")
        self.repo = Path(self._td.name)
        (self.repo / "bench").mkdir(parents=True)
        self.addCleanup(self._td.cleanup)

    def test_parse_matrix_rows(self) -> None:
        rows = [
            {"id": "a", "fps": 100.0, "fpsValid": True, "gpuFrameMs": 8.0, "maskRaw": "1=0.90 2=0.94", "maskResolved": "1=0.80 2=0.82"},
            {"id": "b", "fps": 110.0, "fpsValid": True, "gpuFrameMs": 10.0, "maskRaw": "3=0.96", "maskResolved": ""},
            {"id": "c", "fps": 999.0, "fpsValid": False, "gpuFrameMs": None, "maskRaw": "", "maskResolved": "4=0.86 5=0.88"},
        ]
        path = self.repo / "bench" / "matrix-t1.jsonl"
        path.write_text("\n".join(json.dumps(r) for r in rows) + "\nnot-json\n", encoding="utf-8")
        metrics, rels, count = benchcmd.collect_bench_metrics(self.repo, "t1", "matrix")
        self.assertEqual(count, 3)
        self.assertEqual(rels, ["bench/matrix-t1.jsonl"])
        self.assertEqual(metrics["fps"], 105.0)  # invalid-fps row ignored
        self.assertEqual(metrics["gpuFrameMs"], 9.0)
        # masks are averaged per row, then averaged across rows
        self.assertAlmostEqual(metrics["maskRaw"], ((0.90 + 0.94) / 2 + 0.96) / 2, places=4)
        self.assertAlmostEqual(metrics["maskResolved"], ((0.80 + 0.82) / 2 + (0.86 + 0.88) / 2) / 2, places=4)

    def test_parse_parallel_instance_files_and_missing(self) -> None:
        (self.repo / "bench" / "matrix-t2-i1.jsonl").write_text(
            json.dumps({"fps": 50.0, "fpsValid": False, "gpuFrameMs": 20.0, "maskRaw": "1=0.50"}) + "\n", encoding="utf-8"
        )
        (self.repo / "bench" / "matrix-t2-i2.jsonl").write_text(
            json.dumps({"fps": 60.0, "fpsValid": False, "gpuFrameMs": 30.0, "maskRaw": "1=0.70"}) + "\n", encoding="utf-8"
        )
        metrics, rels, count = benchcmd.collect_bench_metrics(self.repo, "t2", "parallel")
        self.assertEqual(count, 2)
        self.assertEqual(rels, ["bench/matrix-t2-i1.jsonl", "bench/matrix-t2-i2.jsonl"])
        self.assertIsNone(metrics["fps"], "parallel-mode fps is invalid and must not be reported")
        self.assertEqual(metrics["gpuFrameMs"], 25.0)
        self.assertAlmostEqual(metrics["maskRaw"], 0.6, places=4)
        self.assertIsNone(metrics["maskResolved"])

        empty, rels2, count2 = benchcmd.collect_bench_metrics(self.repo, "missing", "matrix")
        self.assertEqual(count2, 0)
        self.assertEqual(rels2, [])
        self.assertEqual(empty, {"fps": None, "gpuFrameMs": None, "maskRaw": None, "maskResolved": None})

    def test_metrics_from_rows_handles_numeric_and_dict_masks(self) -> None:
        metrics = benchcmd.metrics_from_rows([
            {"fps": 12, "maskRaw": 0.5, "maskResolved": {"a": 0.25, "b": 0.75}},
            {"fps": 12.0, "maskRaw": [0.7, 0.9], "maskResolved": "x=0.5;y=0.6"},
        ])
        self.assertEqual(metrics["fps"], 12.0)
        self.assertAlmostEqual(metrics["maskRaw"], (0.5 + (0.7 + 0.9) / 2) / 2, places=4)
        self.assertAlmostEqual(metrics["maskResolved"], (0.5 + (0.5 + 0.6) / 2) / 2, places=4)


class LaunchPlanTests(unittest.TestCase):
    def test_launch_profiles_build_expected_argv(self) -> None:
        for profile in ("playable", "performance", "quality"):
            plan = benchcmd.launch_plan(profile, "DX12-26.4-factory")
            argv = plan["argv"]
            self.assertEqual(argv[:8], ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "scripts/bench.ps1", "-Mode", "matrix"])
            self.assertEqual(argv[argv.index("-Scenarios") + 1], "bench/scenarios/smoke-fps.json")
            self.assertEqual(argv[argv.index("-WarmupFrames") + 1], "300")
            self.assertEqual(argv[argv.index("-FpsFrames") + 1], "60")
            self.assertEqual(argv[argv.index("-MaxFps") + 1], "240")
            self.assertEqual(argv[argv.index("-ClientStateFile") + 1], "factory/tmp/client-DX12-26.4-factory.json")
            self.assertEqual(argv[argv.index("-InstanceId") + 1], "DX12-26.4-factory")
            for switch in ("-NoBuild", "-KeepClient", "-PidScoped", "-KeepClient"):
                self.assertIn(switch, argv)
            self.assertTrue(plan["tag"].startswith(f"launch-{profile}"))
            overrides = argv[argv.index("-Overrides") + 1]
            self.assertIn("render_scale=", overrides)
            self.assertEqual(overrides, ";".join(f"{k}={v}" for k, v in benchcmd.LAUNCH_PROFILES[profile].items()))
        self.assertEqual(benchcmd.LAUNCH_PROFILES["playable"]["lod_enabled"], "1")
        self.assertEqual(benchcmd.LAUNCH_PROFILES["playable"]["render_scale"], "100")
        self.assertEqual(benchcmd.LAUNCH_PROFILES["performance"]["render_scale"], "50")
        self.assertEqual(benchcmd.LAUNCH_PROFILES["performance"]["rt_denoise"], "0")
        self.assertEqual(benchcmd.LAUNCH_PROFILES["quality"]["render_scale"], "100")
        with self.assertRaises(ValueError):
            benchcmd.launch_plan("ultra")

    def test_cli_launch_dry_run_prints_plan_only(self) -> None:
        launches_file = REPO_ROOT / ".eval" / "launches.jsonl"
        before = launches_file.read_bytes() if launches_file.exists() else None
        proc = subprocess.run(
            [sys.executable, str(EVALCTL), "launch", "--profile", "quality", "--instance", "DX12-26.4-factory", "--dry-run"],
            cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout)
        self.assertTrue(payload["dryRun"])
        self.assertEqual(payload["profile"], "quality")
        self.assertIn("-KeepClient", payload["argv"])
        self.assertIn("-PidScoped", payload["argv"])
        after = launches_file.read_bytes() if launches_file.exists() else None
        self.assertEqual(before, after, "dry-run must not record a launch")


class CliReadOnlyTests(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="cc-cli-")
        self.dir = Path(self._td.name)
        self.addCleanup(self._td.cleanup)

    def _write_suite(self, name: str, doc: dict) -> Path:
        path = self.dir / name
        path.write_text(json.dumps(doc), encoding="utf-8")
        return path

    def test_plan_command_prints_json_plan(self) -> None:
        path = self._write_suite("s.json", {
            "schema": "redstone.eval.suite/1", "name": "cli-plan", "qualityParallel": 2,
            "jobs": [{"id": "c1", "kind": "correctness", "type": "command", "argv": [sys.executable, "-c", "print(1)"]}],
        })
        proc = subprocess.run([sys.executable, str(EVALCTL), "plan", "--suite", str(path)], cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        plan = json.loads(proc.stdout)
        self.assertEqual(plan["schema"], "redstone.eval.plan/1")
        self.assertEqual(plan["suite"], "cli-plan")
        self.assertEqual(plan["jobs"][0]["argv"], [sys.executable, "-c", "print(1)"])

    def test_plan_command_rejects_bad_suite(self) -> None:
        path = self._write_suite("bad.json", {"schema": "redstone.eval.suite/1", "name": "bad", "jobs": [{"id": "x", "kind": "nope", "type": "command", "argv": ["x"]}]})
        proc = subprocess.run([sys.executable, str(EVALCTL), "plan", "--suite", str(path)], cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(proc.stdout.strip(), "")
        error = json.loads(proc.stderr)
        self.assertFalse(error["ok"])
        self.assertIn("unknown kind", error["error"])

    def test_status_json_is_snapshot(self) -> None:
        proc = subprocess.run([sys.executable, str(EVALCTL), "status", "--json"], cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        snap = json.loads(proc.stdout)
        self.assertEqual(snap["schema"], SNAPSHOT_SCHEMA)
        for key in ("now", "generatedAt", "center", "summary", "lanes", "jobs", "clients", "runs", "workers", "media", "events", "metrics"):
            self.assertIn(key, snap)
        self.assertEqual(snap["lanes"]["performance"]["capacity"], 1)
        self.assertIsInstance(snap["jobs"], list)


if __name__ == "__main__":
    unittest.main()
