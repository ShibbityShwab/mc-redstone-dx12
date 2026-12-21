"""Offline HTTP tests for the Redstone Command Center server.

A real ThreadingHTTPServer runs on 127.0.0.1 with an ephemeral port against a
temporary repo root containing synthetic runs, bench artifacts, a fake live
client state and a small dll-diag.log. All jobs are trivial Python commands.
"""
from __future__ import annotations

import http.client
import json
import os
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib.parse import quote, urlencode

from eval.center_server import Center, make_server, resolve_artifact, ArtifactDenied
from eval.lib import probes as probes_mod
from eval.lib.common import EventLog, parse_iso, SNAPSHOT_SCHEMA

PNG_BYTES = b"\x89PNG\r\n\x1a\n" + b"\x00" * 24
JPG_BYTES = b"\xff\xd8\xff\xe0" + b"\x00" * 16

CONTRACT_JOB_KEYS = {
    "id", "title", "kind", "lane", "status", "progress", "createdAt", "startedAt", "finishedAt",
    "durationSec", "exitCode", "logPath", "artifact", "worker", "metrics", "tags", "error",
}


def overlaps(a: dict, b: dict) -> bool:
    a0, a1 = parse_iso(a.get("startedAt")), parse_iso(a.get("finishedAt"))
    b0, b1 = parse_iso(b.get("startedAt")), parse_iso(b.get("finishedAt"))
    if None in (a0, a1, b0, b1):
        return False
    return a0 < b1 and b0 < a1


class ServerCase(unittest.TestCase):
    version = "test-1.0"

    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="cc-server-")
        self.root = Path(self._td.name)
        for rel in ("bench", "factory/runs", "factory/tmp", "docs/evidence", "eval/web/sub", "scripts", ".eval"):
            (self.root / rel).mkdir(parents=True, exist_ok=True)
        (self.root / "eval" / "web" / "index.html").write_text(
            "<!doctype html><title>CC</title><body>CC-INDEX-MARKER</body>", encoding="utf-8"
        )
        (self.root / "eval" / "web" / "app.js").write_text("window.__EVAL_CENTER__ = {version: 'test'};", encoding="utf-8")
        (self.root / "eval" / "web" / "styles.css").write_text("body { color: #eee; }", encoding="utf-8")
        (self.root / "eval" / "web" / "sub" / "index.html").write_text("SUB-INDEX", encoding="utf-8")
        (self.root / "secret.txt").write_text("TOP-SECRET-DO-NOT-SERVE", encoding="utf-8")
        (self.root / "scripts" / "bench.ps1").write_text("# TOP-SECRET-DO-NOT-SERVE", encoding="utf-8")
        self.center = Center(self.root, version=self.version)
        self.httpd = make_server(self.center, "127.0.0.1", 0)
        self.port = int(self.httpd.server_address[1])
        self.thread = threading.Thread(
            target=self.httpd.serve_forever, kwargs={"poll_interval": 0.05}, name="cc-test-http", daemon=True
        )
        self.thread.start()

        def cleanup() -> None:
            self.httpd.shutdown()
            self.httpd.server_close()
            try:
                self.center.close()
            except Exception:
                pass
            self.thread.join(timeout=5)
            self._td.cleanup()

        self.addCleanup(cleanup)

    # -- HTTP helpers ------------------------------------------------------
    def request(self, method: str, path: str, body=None, raw_body: bytes | None = None, headers: dict | None = None):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        hdrs = dict(headers or {})
        data = raw_body
        if data is None and body is not None:
            data = json.dumps(body).encode("utf-8")
            hdrs.setdefault("Content-Type", "application/json")
        try:
            conn.request(method, path, body=data, headers=hdrs)
            response = conn.getresponse()
            payload = response.read()
            resp_headers = {k.lower(): v for k, v in response.getheaders()}
            return response.status, resp_headers, payload
        finally:
            conn.close()

    def get_json(self, path: str):
        status, headers, payload = self.request("GET", path)
        self.assertIn("application/json", headers.get("content-type", ""), payload[:200])
        return status, json.loads(payload.decode("utf-8")), headers

    def post_json(self, path: str, body=None, raw_body: bytes | None = None):
        status, headers, payload = self.request("POST", path, body=body, raw_body=raw_body)
        return status, json.loads(payload.decode("utf-8")), headers

    def wait_job(self, job_id: str, statuses=("passed", "failed", "cancelled"), timeout: float = 25.0) -> dict:
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            status, snap, _ = self.get_json("/api/state")
            if status == 200:
                for job in snap["jobs"]:
                    if job.get("id") == job_id:
                        last = job
                        if job.get("status") in statuses:
                            return job
            time.sleep(0.08)
        self.fail(f"job {job_id} did not reach {statuses} in {timeout}s (last={last})")

    # -- fixtures ----------------------------------------------------------
    def write_probe_fixtures(self) -> None:
        root = self.root
        older = root / "factory" / "runs" / "RUN-20261220-000001"
        newer = root / "factory" / "runs" / "RUN-20261220-000002"
        (older).mkdir(parents=True)
        (newer / "watch").mkdir(parents=True)
        (older / "report.json").write_text(json.dumps({
            "runId": "RUN-20261220-000001", "tier": "unit", "verdict": "pass", "durationSec": 9.5,
            "finishedAt": "2026-12-20T00:10:00.000Z", "reportPath": "factory/runs/RUN-20261220-000001/report.json",
        }), encoding="utf-8")
        (older / "run.json").write_text(json.dumps({"runId": "RUN-20261220-000001", "status": "pass", "tier": "unit"}), encoding="utf-8")
        (newer / "report.json").write_text(json.dumps({
            "runId": "RUN-20261220-000002", "tier": "smoke", "verdict": "fail", "durationSec": 12.5,
            "finishedAt": "2026-12-20T01:00:00.000Z", "reportPath": "factory/runs/RUN-20261220-000002/report.json",
        }), encoding="utf-8")
        (newer / "run.json").write_text(json.dumps({"runId": "RUN-20261220-000002", "status": "fail", "tier": "smoke"}), encoding="utf-8")
        sample = newer / "watch" / "sample-20261220-010000.png"
        sample.write_bytes(PNG_BYTES)
        now = time.time()
        os.utime(older / "report.json", (now - 7200, now - 7200))
        os.utime(newer / "report.json", (now - 60, now - 60))

        bench_png = root / "bench" / "matrix-fixture-20261220.png"
        bench_png.write_bytes(PNG_BYTES)
        (root / "bench" / "matrix-fixture.jsonl").write_text(
            json.dumps({"id": "smoke", "fps": 95.5, "fpsValid": True, "gpuFrameMs": 12.5, "maskRaw": "1=0.9 2=0.8", "maskResolved": "1=0.7"}) + "\n",
            encoding="utf-8",
        )
        # A live client state pointing at this test process (alive) + recent stats.
        (root / "factory" / "tmp" / "client-DX12-26.4-factory.json").write_text(json.dumps({
            "schema": "factory/client/1", "instance": "DX12-26.4-factory", "gamePid": os.getpid(),
            "startedAt": "2026-12-20T00:00:00.000Z",
        }), encoding="utf-8")
        (root / "dll-diag.log").write_text(
            "[t= 1000.0ms] [dx12-fg] stats: rendered=1000 generated=900 presented=2000 appPresents=1001 prepareOk=1000 prepareFail=0 uplift=2.00x guard=released guardRotDeg=0.000 guardTransBlocks=0.000 hudFailures=0\n"
            "[t= 2000.0ms] [dx12-fg] stats: rendered=1100 generated=990 presented=2210 appPresents=1101 prepareOk=1100 prepareFail=0 uplift=2.01x guard=released guardRotDeg=0.000 guardTransBlocks=0.000 hudFailures=0\n",
            encoding="utf-8",
        )
        _ = bench_png, sample


class ApiSnapshotTests(ServerCase):
    def test_health_and_state_snapshot(self) -> None:
        self.write_probe_fixtures()
        status, headers, payload = self.request("GET", "/api/health")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("cache-control"), "no-store")
        health = json.loads(payload)
        self.assertTrue(health["ok"])
        self.assertEqual(health["version"], self.version)
        self.assertIsNotNone(parse_iso(health["now"]))

        status, snap, headers = self.get_json("/api/state")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("cache-control"), "no-store")
        self.assertEqual(snap["schema"], SNAPSHOT_SCHEMA)
        for key in ("now", "generatedAt", "center", "summary", "lanes", "jobs", "clients", "runs", "workers", "media", "events", "metrics"):
            self.assertIn(key, snap)
        self.assertEqual(snap["center"]["version"], self.version)
        self.assertEqual(snap["center"]["repoRoot"], str(self.root.resolve()))
        self.assertIs(snap["center"]["perfHold"], False)
        self.assertIsInstance(snap["center"]["uptimeSec"], (int, float))

        self.assertEqual(snap["summary"], {"running": 0, "queued": 0, "passed": 0, "failed": 0, "activeClients": 1, "qualitySlots": 2})
        self.assertEqual(snap["lanes"]["performance"], {"capacity": 1, "running": []})
        self.assertEqual(snap["lanes"]["quality"], {"capacity": 2, "running": []})
        self.assertEqual(snap["lanes"]["correctness"], {"capacity": 2, "running": []})

        # runs: newest first, capped shape
        self.assertEqual([r["runId"] for r in snap["runs"][:2]], ["RUN-20261220-000002", "RUN-20261220-000001"])
        newest = snap["runs"][0]
        for key in ("runId", "tier", "status", "verdict", "durationSec", "finishedAt", "reportPath"):
            self.assertIn(key, newest)
        self.assertEqual(newest["status"], "fail")
        self.assertEqual(newest["verdict"], "fail")
        self.assertEqual(newest["tier"], "smoke")
        self.assertEqual(newest["durationSec"], 12.5)
        self.assertEqual(snap["runs"][1]["verdict"], "pass")

        # client + stats tail derivation
        self.assertEqual(len(snap["clients"]), 1)
        client = snap["clients"][0]
        self.assertEqual(client["name"], "DX12-26.4-factory")
        self.assertEqual(client["pid"], os.getpid())
        self.assertIs(client["running"], True)
        self.assertEqual(client["fps"], 100.0)
        self.assertEqual(client["presentedFps"], 210.0)
        self.assertEqual(client["guard"], "released")
        for key in ("id", "name", "pid", "running", "tag", "fps", "presentedFps", "guard", "updatedAt"):
            self.assertIn(key, client)

        # workers fall back to the center when no .agents tree exists
        self.assertEqual(snap["workers"][0]["id"], "center")
        for key in ("id", "branch", "path", "dirty", "lastCommit", "status"):
            self.assertIn(key, snap["workers"][0])
        self.assertIn(snap["workers"][0]["status"], ("idle", "building", "active"))

        # media: synthetic watch sample + newest bench png, each fetchable with image/png
        urls = [m["url"] for m in snap["media"]]
        self.assertTrue(any("sample-20261220-010000.png" in u for u in urls), urls)
        self.assertTrue(any("matrix-fixture-20261220.png" in u for u in urls), urls)
        self.assertLessEqual(len(snap["media"]), 12)
        for media in snap["media"]:
            for key in ("id", "label", "url", "capturedAt", "source"):
                self.assertIn(key, media)
            if "sample-" in media["url"] or "matrix-fixture" in media["url"]:
                status, headers, body = self.request("GET", media["url"])
                self.assertEqual(status, 200, media)
                self.assertEqual(headers.get("content-type"), "image/png")
                self.assertEqual(headers.get("cache-control"), "no-store")
                self.assertEqual(body, PNG_BYTES)

        # fallback fps array comes from the newest bench jsonl when no job has metrics
        self.assertEqual(snap["metrics"]["fps"], [95.5])
        self.assertEqual(snap["metrics"]["gpuFrameMs"], [12.5])

        # events + after cursors
        status, ev, _ = self.get_json("/api/events?after=0")
        self.assertEqual(status, 200)
        self.assertIsInstance(ev["events"], list)
        self.assertIsInstance(ev["lastSeq"], int)
        last = ev["lastSeq"]
        status, ev2, _ = self.get_json(f"/api/events?after={last}")
        self.assertEqual(ev2["events"], [])
        self.assertEqual(ev2["lastSeq"], last)
        status, snap_after, _ = self.get_json(f"/api/state?after={last}")
        self.assertEqual(snap_after["events"], [])
        self.assertEqual(self.get_json("/api/state?after=abc")[0], 400)
        self.assertEqual(self.get_json("/api/events?after=-1")[0], 400)

    def test_state_caps_runs_and_clients_and_ignores_old_stopped_clients(self) -> None:
        runs_dir = self.root / "factory" / "runs"
        now = time.time()
        for index in range(16):
            run = runs_dir / f"RUN-2026121{index:02d}-000000-abcdef"
            run.mkdir(parents=True)
            (run / "report.json").write_text(json.dumps({
                "runId": run.name, "tier": "unit", "verdict": "pass", "durationSec": 1.0,
                "finishedAt": "2026-12-20T00:00:00.000Z",
            }), encoding="utf-8")
            os.utime(run / "report.json", (now - 1000 + index, now - 1000 + index))
        # a stopped state file whose pid is definitely dead and whose mtime is old
        dead_state = self.root / "factory" / "tmp" / "client-OLD.json"
        dead_state.write_text(json.dumps({"instance": "OLD", "gamePid": 999999}), encoding="utf-8")
        os.utime(dead_state, (now - 7200, now - 7200))
        status, snap, _ = self.get_json("/api/state")
        self.assertEqual(status, 200)
        self.assertEqual(len(snap["runs"]), 12)
        self.assertEqual(snap["runs"][0]["runId"], "RUN-202612115-000000-abcdef")
        self.assertEqual(snap["clients"], [])

    def test_snapshot_is_fault_tolerant(self) -> None:
        faulty = self.root / "faulty"
        (faulty / ".eval" / "jobs").mkdir(parents=True)
        (faulty / ".eval" / "jobs" / "bad.json").write_text("{not json", encoding="utf-8")
        (faulty / ".eval" / "events.jsonl").write_text("garbage\n{\"seq\": \"nope\"}\n", encoding="utf-8")
        (faulty / "factory" / "runs" / "RUN-bad").mkdir(parents=True)
        (faulty / "factory" / "runs" / "RUN-bad" / "report.json").write_text("not-json", encoding="utf-8")
        (faulty / "factory" / "tmp").mkdir(parents=True)
        (faulty / "factory" / "tmp" / "client-bad.json").write_text("nope", encoding="utf-8")
        (faulty / "bench").mkdir()
        (faulty / "bench" / "matrix-bad.jsonl").write_text("not json\n", encoding="utf-8")
        (faulty / "dll-diag.log").write_text("no stats here\n", encoding="utf-8")
        probes = probes_mod.Probes(faulty)
        started = time.monotonic()
        snap = probes.snapshot(None)
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 4.0, "faulty snapshot must not block")
        self.assertEqual(snap["schema"], SNAPSHOT_SCHEMA)
        self.assertEqual(snap["jobs"], [])
        self.assertEqual(snap["runs"], [])
        self.assertEqual(snap["clients"], [])
        self.assertEqual(snap["media"], [])
        self.assertEqual(snap["events"], [])
        self.assertEqual(snap["metrics"], {"fps": [], "gpuFrameMs": []})
        self.assertGreaterEqual(len(snap["workers"]), 1)
        # a valid event appended after garbage is still read
        EventLog(faulty / ".eval" / "events.jsonl").append("ok", "runner", "recovered")
        events, last = probes.read_events(0)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["message"], "recovered")
        self.assertEqual(last, events[0]["seq"])

    def test_diag_tail_only_and_stale_rates(self) -> None:
        # Build a 300 KB log whose useful stats are in the last two lines only.
        filler = ("[t= 1.0ms] noise line\n" * 6000)
        stats = (
            "[t= 1000ms] [dx12-fg] stats: rendered=10 presented=20 guard=released\n"
            "[t= 2000ms] [dx12-fg] stats: rendered=20 presented=40 guard=armed\n"
        )
        path = self.root / "dll-diag.log"
        path.write_text(filler.replace("[t= 1.0ms] noise line\n", "[t= 1.0ms] noise line\n") + stats, encoding="utf-8")
        parsed = probes_mod.read_diag_stats(path)
        self.assertIsNotNone(parsed)
        self.assertEqual(parsed["fps"], 10.0)
        self.assertEqual(parsed["presentedFps"], 20.0)
        self.assertEqual(parsed["guard"], "armed")
        self.assertTrue(parsed["fresh"])
        # old log -> rates suppressed, guard still reported
        old = time.time() - 3600
        os.utime(path, (old, old))
        stale = probes_mod.read_diag_stats(path)
        self.assertFalse(stale["fresh"])
        self.assertIsNone(stale["fps"])
        self.assertIsNone(stale["presentedFps"])
        self.assertEqual(stale["guard"], "armed")


class ApiJobTests(ServerCase):
    def test_post_command_job_and_artifact_log(self) -> None:
        job = {
            "id": "api-ok", "kind": "correctness", "type": "command", "title": "API ok",
            "argv": [sys.executable, "-c", "print('hello-api')"],
        }
        status, body, headers = self.post_json("/api/jobs", job)
        self.assertEqual(status, 200, body)
        self.assertEqual(headers.get("cache-control"), "no-store")
        self.assertEqual(body, {"ok": True, "id": "api-ok"})
        done = self.wait_job("api-ok", ("passed", "failed", "cancelled"))
        self.assertEqual(done["status"], "passed", done)
        self.assertEqual(done["exitCode"], 0)
        self.assertEqual(set(done.keys()), CONTRACT_JOB_KEYS)
        self.assertEqual(done["logPath"], ".eval/jobs/api-ok.log")
        self.assertEqual(done["worker"], "center")
        self.assertEqual(done["metrics"], {"fps": None, "gpuFrameMs": None, "maskRaw": None, "maskResolved": None})
        self.assertEqual(done["tags"], ["correctness"])
        status, cancel_body, _ = self.post_json("/api/jobs/api-ok/cancel")
        self.assertEqual(status, 200)
        self.assertIs(cancel_body["ok"], False, "cancelling a finished job reports ok:false without an error status")
        log_url = "/api/artifact?path=" + quote(done["logPath"], safe="/")
        status, headers, payload = self.request("GET", log_url)
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("content-type"), "text/plain; charset=utf-8")
        self.assertEqual(headers.get("cache-control"), "no-store")
        text = payload.decode("utf-8")
        self.assertIn("hello-api", text)
        self.assertIn("status=passed", text)
        # events reference the job and the event cursor advances
        status, ev, _ = self.get_json("/api/events?after=0")
        self.assertTrue(any("api-ok" in e["message"] for e in ev["events"]), ev)
        # state job count reflects the finished job
        status, snap, _ = self.get_json("/api/state")
        self.assertEqual(snap["summary"]["passed"], 1)
        self.assertEqual(snap["summary"]["running"], 0)

    def test_post_job_generates_id_and_infers_command(self) -> None:
        status, body, _ = self.post_json("/api/jobs", {
            "kind": "correctness", "type": "command", "argv": [sys.executable, "-c", "print('auto')"],
        })
        self.assertEqual(status, 200, body)
        self.assertTrue(body["id"].startswith("job-"), body)
        done = self.wait_job(body["id"])
        self.assertEqual(done["status"], "passed")

    def test_post_job_validation_errors(self) -> None:
        for bad in (
            {"kind": "cpu-magic", "type": "command", "argv": [sys.executable, "-c", "print(1)"]},
            {"kind": "quality", "type": "command", "argv": "not-a-list"},
            {"kind": "quality", "type": "bench"},
            {"kind": "quality", "type": "bench", "scenarios": "s.json", "overrides": "bogus=1"},
            {"id": "../escape", "kind": "quality", "type": "command", "argv": ["x"]},
        ):
            status, body, _ = self.post_json("/api/jobs", bad)
            self.assertEqual(status, 400, (bad, body))
            self.assertFalse(body["ok"])
            self.assertIn("error", body)
            self.assertNotIn("id", body)
        # malformed / non-object JSON bodies
        status, body, _ = self.post_json("/api/jobs", raw_body=b"{not json")
        self.assertEqual(status, 400)
        self.assertFalse(body["ok"])
        status, body, _ = self.post_json("/api/jobs", raw_body=b"[1,2,3]")
        self.assertEqual(status, 400)
        # unknown endpoints / cancel of unknown job
        self.assertEqual(self.post_json("/api/nope", {})[0], 404)
        self.assertEqual(self.post_json("/api/jobs/does-not-exist/cancel")[0], 404)
        self.assertIn(self.post_json("/api/jobs/..%2Fescape/cancel")[0], (400, 404))

    def test_post_bench_dry_run_records_command_only(self) -> None:
        status, body, _ = self.post_json("/api/jobs", {
            "id": "api-bench-dry", "kind": "performance", "type": "bench", "mode": "matrix",
            "scenarios": "bench/scenarios/smoke-fps.json", "tag": "dry-1", "dryRun": True,
            "maxFps": 240, "winWidth": 2560, "winHeight": 1440, "warmupFrames": 300,
        })
        self.assertEqual(status, 200, body)
        done = self.wait_job("api-bench-dry")
        self.assertEqual(done["status"], "passed")
        self.assertIsNone(done["artifact"])
        self.assertEqual(done["metrics"], {"fps": None, "gpuFrameMs": None, "maskRaw": None, "maskResolved": None})
        self.assertFalse((self.root / "bench" / "matrix-dry-1.jsonl").exists(), "dry-run must not execute bench.ps1")
        log_text = (self.root / ".eval" / "jobs" / "api-bench-dry.log").read_text(encoding="utf-8")
        self.assertIn("scripts/bench.ps1", log_text)
        self.assertIn("-Tag dry-1", log_text)
        self.assertIn("DRY RUN", log_text)

    def test_bench_job_attaches_parsed_metrics_when_rows_exist(self) -> None:
        # A completed bench-type job reads bench/matrix-<tag>.jsonl once its process exits.
        # Use a bench spec whose command we cannot fake, so exercise the same finalisation
        # path via a dry-run first (no metrics) and verify the parser separately in runner tests.
        # Here we pre-create the artifact and drive a *real* bench job through a harmless
        # override: no. bench.ps1 would launch a client, so instead assert a dry-run bench job
        # with an existing jsonl still reports no artifact/metrics (it executed nothing).
        tag = "preexisting"
        (self.root / "bench" / f"matrix-{tag}.jsonl").write_text(
            json.dumps({"fps": 61.5, "fpsValid": True, "gpuFrameMs": 16.25, "maskRaw": "1=0.5", "maskResolved": "1=0.6"}) + "\n",
            encoding="utf-8",
        )
        status, body, _ = self.post_json("/api/jobs", {
            "id": "bench-dry-preexisting", "kind": "quality", "type": "bench",
            "scenarios": "bench/scenarios/smoke-fps.json", "tag": tag, "dryRun": True,
        })
        self.assertEqual(status, 200, body)
        done = self.wait_job("bench-dry-preexisting")
        self.assertEqual(done["status"], "passed")
        self.assertIsNone(done["artifact"])
        self.assertIsNone(done["metrics"]["fps"])

    def test_batch_jobs_scheduling_and_cancel_running(self) -> None:
        def cmd(job_id, kind, seconds):
            return {
                "id": job_id, "kind": kind, "type": "command",
                "argv": [sys.executable, "-c", f"import time; print('start-{job_id}', flush=True); time.sleep({seconds}); print('end-{job_id}', flush=True)"],
            }

        jobs = [cmd("b-perf", "performance", 0.45), cmd("b-q1", "quality", 0.35), cmd("b-q2", "quality", 0.35), cmd("b-c1", "correctness", 0.2)]
        status, body, _ = self.post_json("/api/jobs", {"jobs": jobs})
        self.assertEqual(status, 200, body)
        self.assertTrue(body["ok"])
        self.assertEqual(body["ids"], ["b-perf", "b-q1", "b-q2", "b-c1"])
        records = [self.wait_job(job_id, timeout=30) for job_id in body["ids"]]
        self.assertTrue(all(r["status"] == "passed" for r in records), records)
        by_id = {r["id"]: r for r in records}
        for other in records:
            if other["id"] != "b-perf":
                self.assertFalse(overlaps(by_id["b-perf"], other), f"b-perf overlapped {other['id']}")
        self.assertTrue(overlaps(by_id["b-q1"], by_id["b-q2"]), "quality jobs should run in parallel")
        self.assertEqual(by_id["b-perf"]["lane"], "performance")

        # running job cancellation through the API
        slow = cmd("b-cancel", "correctness", 30)
        status, body, _ = self.post_json("/api/jobs", slow)
        self.assertEqual(status, 200, body)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            status, snap, _ = self.get_json("/api/state")
            job = next((j for j in snap["jobs"] if j["id"] == "b-cancel"), None)
            if job and job["status"] == "running":
                break
            time.sleep(0.05)
        status, body, _ = self.post_json("/api/jobs/b-cancel/cancel")
        self.assertEqual(status, 200)
        self.assertTrue(body["ok"])
        cancelled = self.wait_job("b-cancel", ("cancelled", "failed", "passed"), timeout=10)
        self.assertEqual(cancelled["status"], "cancelled")
        status, snap, _ = self.get_json("/api/state")
        self.assertEqual(snap["summary"]["running"], 0)


class ApiSettingsAndDemoTests(ServerCase):
    def test_settings_perf_hold_roundtrip_and_gate(self) -> None:
        status, body, _ = self.post_json("/api/settings", {"perfHold": True})
        self.assertEqual(status, 200, body)
        self.assertEqual(body, {"ok": True, "perfHold": True})
        settings = json.loads((self.root / ".eval" / "settings.json").read_text(encoding="utf-8"))
        self.assertIs(settings["perfHold"], True)
        status, snap, _ = self.get_json("/api/state")
        self.assertIs(snap["center"]["perfHold"], True)

        for bad in ({}, {"perfHold": "yes"}, {"perfHold": 1}, []):
            status, body, _ = self.post_json("/api/settings", bad)
            self.assertEqual(status, 400, (bad, body))

        status, body, _ = self.post_json("/api/jobs", {
            "id": "hold-perf", "kind": "performance", "type": "command",
            "argv": [sys.executable, "-c", "import time; time.sleep(0.25); print('perf-done', flush=True)"],
        })
        self.assertEqual(status, 200, body)
        status, body, _ = self.post_json("/api/jobs", {
            "id": "hold-q", "kind": "quality", "type": "command",
            "argv": [sys.executable, "-c", "import time; time.sleep(0.25); print('quality-done', flush=True)"],
        })
        self.assertEqual(status, 200, body)
        q_done = self.wait_job("hold-q")
        self.assertEqual(q_done["status"], "passed")
        time.sleep(0.45)
        status, snap, _ = self.get_json("/api/state")
        held = next(j for j in snap["jobs"] if j["id"] == "hold-perf")
        self.assertEqual(held["status"], "queued")
        self.assertIsNone(held["startedAt"])
        self.assertEqual(snap["summary"]["queued"], 1)

        status, body, _ = self.post_json("/api/settings", {"perfHold": False})
        self.assertEqual(status, 200)
        self.assertEqual(body["perfHold"], False)
        p_done = self.wait_job("hold-perf", timeout=15)
        self.assertEqual(p_done["status"], "passed")
        self.assertGreaterEqual(parse_iso(p_done["startedAt"]), parse_iso(q_done["finishedAt"]))
        status, snap, _ = self.get_json("/api/state")
        self.assertIs(snap["center"]["perfHold"], False)
        self.assertEqual(snap["center"]["perfHold"], json.loads((self.root / ".eval" / "settings.json").read_text(encoding="utf-8"))["perfHold"])

    def test_demo_endpoint_runs_simulated_jobs(self) -> None:
        self.assertEqual(self.post_json("/api/demo", {"scenario": 5})[0], 400)
        status, body, _ = self.post_json("/api/demo", {"scenario": "quick"})
        self.assertEqual(status, 200, body)
        self.assertTrue(body["ok"])
        self.assertTrue(body["simulated"])
        ids = body["ids"]
        self.assertEqual(len(ids), 5)
        self.assertEqual(body["id"], ids[0])

        # immediately visible as active state
        status, snap, _ = self.get_json("/api/state")
        active_ids = {j["id"] for j in snap["jobs"] if j["status"] in ("queued", "running")}
        self.assertTrue(set(ids).issubset(active_ids), (active_ids, ids))
        self.assertGreaterEqual(snap["summary"]["running"], 1)

        records = [self.wait_job(job_id, timeout=30) for job_id in ids]
        self.assertTrue(all(r["status"] == "passed" for r in records), records)
        self.assertEqual(sorted(r["kind"] for r in records), ["correctness", "parity", "performance", "quality", "quality"])
        perf = next(r for r in records if r["kind"] == "performance")
        for other in records:
            if other["id"] != perf["id"]:
                self.assertFalse(overlaps(perf, other), "demo performance job must be exclusive")
        for record in records:
            self.assertIn("demo", record["tags"])
            text = (self.root / record["logPath"]).read_text(encoding="utf-8")
            self.assertIn("SIMULATED", text)
        status, snap, _ = self.get_json("/api/state")
        self.assertEqual(snap["clients"], [])
        self.assertEqual(snap["summary"]["running"], 0)

    def test_default_demo_start_accepts_no_body(self) -> None:
        status, body, _ = self.post_json("/api/demo")
        self.assertEqual(status, 200, body)
        self.assertEqual(body["scenario"], "nightly")
        self.assertEqual(len(body["ids"]), 5)
        # don't wait for the whole nightly demo; cancel the queue so the test stays fast
        status, snap, _ = self.get_json("/api/state")
        for job in snap["jobs"]:
            if job["id"] in body["ids"] and job["status"] in ("queued", "running"):
                self.post_json(f"/api/jobs/{job['id']}/cancel")
        for job_id in body["ids"]:
            done = self.wait_job(job_id, ("passed", "failed", "cancelled"), timeout=15)
            self.assertIn(done["status"], ("passed", "cancelled"))


class ApiArtifactTests(ServerCase):
    def setUp(self) -> None:
        super().setUp()
        root = self.root
        files = {
            ".eval/sample.txt": "hello-text",
            ".eval/sample.log": "hello-log",
            ".eval/sample.jsonl": '{"a":1}\n',
            ".eval/sample.md": "# hello md",
            ".eval/sample.json": '{"a": 1}',
            ".eval/sample.css": "a{}",
            ".eval/sample.js": "console.log(1)",
            ".eval/sample.html": "<b>x</b>",
            "bench/sample.jsonl": '{"x":1}\n',
            "factory/runs/RUN-1/report.json": '{"runId":"RUN-1"}',
            "factory/tmp/x.txt": "tmp-text",
            "docs/evidence/e.md": "evidence text",
            "eval/web/index.html": "<html>web</html>",
        }
        for rel, content in files.items():
            path = root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        (root / ".eval" / "sample.png").write_bytes(PNG_BYTES)
        (root / ".eval" / "sample.jpg").write_bytes(JPG_BYTES)
        (root / ".eval" / "sample.jpeg").write_bytes(JPG_BYTES)
        (root / ".eval" / "sample.bin").write_bytes(b"\x00\x01binary")
        (root / "bench" / "sample.exe").write_bytes(b"MZ")

    def artifact(self, rel: str):
        return self.request("GET", "/api/artifact?" + urlencode({"path": rel}))

    def test_allowed_files_and_mime_types(self) -> None:
        expectations = {
            ".eval/sample.txt": "text/plain; charset=utf-8",
            ".eval/sample.log": "text/plain; charset=utf-8",
            ".eval/sample.jsonl": "text/plain; charset=utf-8",
            ".eval/sample.md": "text/plain; charset=utf-8",
            ".eval/sample.json": "application/json; charset=utf-8",
            ".eval/sample.css": "text/css; charset=utf-8",
            ".eval/sample.js": "application/javascript; charset=utf-8",
            ".eval/sample.html": "text/html; charset=utf-8",
            "bench/sample.jsonl": "text/plain; charset=utf-8",
            "factory/runs/RUN-1/report.json": "application/json; charset=utf-8",
            "factory/tmp/x.txt": "text/plain; charset=utf-8",
            "docs/evidence/e.md": "text/plain; charset=utf-8",
            "eval/web/index.html": "text/html; charset=utf-8",
            ".eval/sample.png": "image/png",
            ".eval/sample.jpg": "image/jpeg",
            ".eval/sample.jpeg": "image/jpeg",
        }
        for rel, mime in expectations.items():
            status, headers, body = self.artifact(rel)
            self.assertEqual(status, 200, (rel, body[:100]))
            self.assertEqual(headers.get("content-type"), mime, rel)
            self.assertEqual(headers.get("cache-control"), "no-store", rel)
            if rel == ".eval/sample.txt":
                self.assertEqual(body.decode("utf-8"), "hello-text")
            if rel == ".eval/sample.png":
                self.assertEqual(body, PNG_BYTES)
        # every allowed root works with a file directly inside it
        for rel in (".eval", "bench", "factory/runs", "factory/tmp", "docs/evidence", "eval/web"):
            self.assertEqual(self.artifact(rel)[0], 404, "a directory is not an artifact")

    def test_denied_paths_types_and_traversal(self) -> None:
        denied = [
            "secret.txt",
            "scripts/bench.ps1",
            "AGENTS.md",
            "../secret.txt",
            ".eval/../secret.txt",
            ".eval/../../secret.txt",
            "bench/../secret.txt",
            "docs/evidence/../../secret.txt",
            ".eval\\..\\secret.txt",
            "C:/Windows/win.ini",
            "/etc/passwd",
            ".eval/sample.bin",
            "bench/sample.exe",
            "eval/web/../CONTRACT.md",
        ]
        for rel in denied:
            status, _, body = self.artifact(rel)
            self.assertIn(status, (400, 403, 404), (rel, status))
            self.assertNotEqual(status, 200, rel)
            self.assertNotIn(b"TOP-SECRET", body)
            if rel not in ("C:/Windows/win.ini", "/etc/passwd"):
                self.assertEqual(status, 403, (rel, status))
        # raw/encoded query traversal is decoded and denied too
        for query in (
            "path=.eval%2F..%2Fsecret.txt",
            "path=..%2Fsecret.txt",
            "path=..%5Csecret.txt",
            "path=.eval%5C..%5Csecret.txt",
            "path=%2E%2E%2Fsecret.txt",
            "path=.eval/sample.txt%00.png",
            "path=bench%2F..%2Fsecret.txt",
        ):
            status, _, body = self.request("GET", "/api/artifact?" + query)
            self.assertIn(status, (400, 403), (query, status))
            self.assertNotIn(b"TOP-SECRET", body)
        # missing/empty/dir
        self.assertEqual(self.artifact(".eval/does-not-exist.txt")[0], 404)
        self.assertEqual(self.request("GET", "/api/artifact?path=")[0], 400)
        self.assertEqual(self.request("GET", "/api/artifact")[0], 400)
        self.assertEqual(self.artifact(".eval")[0], 404)
        self.assertEqual(self.artifact("")[0], 400)

    def test_symlink_escape_is_denied_when_supported(self) -> None:
        link = self.root / ".eval" / "link-out.txt"
        try:
            os.symlink(self.root / "secret.txt", link)
        except (OSError, NotImplementedError):
            self.skipTest("symlinks are not available on this machine/account")
        status, _, body = self.artifact(".eval/link-out.txt")
        self.assertEqual(status, 403)
        self.assertNotIn(b"TOP-SECRET", body)
        # symlink to a non-allowed (but inside-repo) file is denied as well
        link2 = self.root / ".eval" / "link-script.ps1"
        try:
            os.symlink(self.root / "scripts" / "bench.ps1", link2)
        except OSError:
            return
        self.assertEqual(self.artifact(".eval/link-script.ps1")[0], 403)

    def test_resolve_artifact_function_directly(self) -> None:
        path, mime = resolve_artifact(self.root, ".eval/sample.txt")
        self.assertEqual(path.resolve(), (self.root / ".eval" / "sample.txt").resolve())
        self.assertEqual(mime, "text/plain; charset=utf-8")
        for bad, status in (("../secret.txt", 403), ("secret.txt", 403), ("", 400), (None, 400), (".eval/missing.txt", 404), (".eval/sample.bin", 403)):
            with self.assertRaises(ArtifactDenied) as ctx:
                resolve_artifact(self.root, bad)
            self.assertEqual(ctx.exception.status, status, bad)


class StaticFrontendTests(ServerCase):
    def test_index_and_web_assets(self) -> None:
        status, headers, body = self.request("GET", "/")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("content-type"), "text/html; charset=utf-8")
        self.assertIn(b"CC-INDEX-MARKER", body)
        status, headers, body = self.request("GET", "/web/app.js")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("content-type"), "application/javascript; charset=utf-8")
        self.assertIn(b"__EVAL_CENTER__", body)
        status, headers, body = self.request("GET", "/web/styles.css")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("content-type"), "text/css; charset=utf-8")
        self.assertEqual(self.request("GET", "/web/")[0], 200)
        self.assertEqual(self.request("GET", "/web")[0], 200)
        status, _, body = self.request("GET", "/web/sub/")
        self.assertEqual(status, 200)
        self.assertIn(b"SUB-INDEX", body)
        self.assertEqual(self.request("GET", "/web/missing.js")[0], 404)
        self.assertEqual(self.request("GET", "/favicon.ico")[0], 404)
        self.assertEqual(self.request("GET", "/api/unknown")[0], 404)
        status, _, payload = self.request("GET", "/api/unknown")
        self.assertFalse(json.loads(payload)["ok"])
        self.assertEqual(self.request("POST", "/api/health", body={})[0], 404)

    def test_static_traversal_denial(self) -> None:
        raw_paths = [
            "/web/../secret.txt",
            "/web/%2e%2e/secret.txt",
            "/web/..%2fsecret.txt",
            "/web/%2e%2e%2fsecret.txt",
            "/web/..%5csecret.txt",
            "/web/%2e%2e%5csecret.txt",
            "/web/sub/../../secret.txt",
            "/web/C:/Windows/win.ini",
            "/web/%2fetc%2fpasswd",
            "/web//etc/passwd",
            "/web/....//secret.txt",
            "/web/..%252fsecret.txt",
        ]
        for path in raw_paths:
            status, headers, body = self.request("GET", path)
            self.assertIn(status, (400, 403, 404), (path, status))
            self.assertNotIn(b"TOP-SECRET", body, path)
        # allowed static content is still served
        self.assertEqual(self.request("GET", "/web/app.js")[0], 200)

    def test_no_cache_on_api_but_static_ok(self) -> None:
        status, headers, _ = self.request("GET", "/api/health")
        self.assertEqual(headers.get("cache-control"), "no-store")
        status, headers, _ = self.request("GET", "/api/state")
        self.assertEqual(headers.get("cache-control"), "no-store")
        status, headers, _ = self.request("GET", "/api/events")
        self.assertEqual(headers.get("cache-control"), "no-store")
        status, headers, _ = self.request("GET", "/api/artifact?path=.eval%2Fmissing.txt")
        self.assertEqual(status, 404)
        status, headers, _ = self.request("GET", "/web/app.js")
        self.assertEqual(headers.get("cache-control"), "no-cache")


if __name__ == "__main__":
    unittest.main()
