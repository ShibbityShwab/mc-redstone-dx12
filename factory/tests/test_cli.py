import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CLI = Path(__file__).resolve().parents[1] / "cli.py"


def run_factory(repo: Path, *args: str, timeout: int = 60):
    proc = subprocess.run(
        [sys.executable, str(CLI), "--repo", str(repo), *args, "--json"],
        capture_output=True, text=True, timeout=timeout,
    )
    try:
        data = json.loads(proc.stdout) if proc.stdout.strip() else {}
    except json.JSONDecodeError:
        data = {"raw": proc.stdout, "stderr": proc.stderr}
    return proc.returncode, data, proc


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class FactoryCliTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name)
        (self.repo / "factory" / "cases").mkdir(parents=True)
        (self.repo / "factory" / "tests").mkdir(parents=True)
        write(self.repo / "factory" / "policy.json", "{}")
        subprocess.run(["git", "init"], cwd=self.repo, check=True, capture_output=True)

    def tearDown(self):
        self._tmp.cleanup()

    def test_case_lifecycle_and_dedupe(self):
        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "first", "--fingerprint", "x:1")
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["created"])
        case_id = data["case"]["id"]
        self.assertRegex(case_id, r"^CASE-\d{4}$")

        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "dup", "--fingerprint", "x:1")
        self.assertEqual(rc, 0, data)
        self.assertFalse(data["created"])
        self.assertEqual(data["case"]["id"], case_id)

        rc, data, _ = run_factory(self.repo, "case", "update", "--id", case_id, "--state", "triaged")
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["case"]["status"], "triaged")

        rc, data, _ = run_factory(self.repo, "case", "update", "--id", case_id, "--state", "review")
        self.assertNotEqual(rc, 0)
        self.assertIn("illegal case transition", data.get("error", ""))

        rc, data, _ = run_factory(self.repo, "case", "close", "--id", case_id, "--note", "test")
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["case"]["status"], "done")

        rc, data, _ = run_factory(self.repo, "case", "update", "--id", case_id, "--state", "working")
        self.assertNotEqual(rc, 0)

    def test_leases_are_exclusive(self):
        rc, data, _ = run_factory(self.repo, "lease", "acquire", "--kind", "gpu", "--owner", "test")
        self.assertEqual(rc, 0, data)
        lease_id = data["lease"]["leaseId"]

        rc, data, _ = run_factory(self.repo, "lease", "acquire", "--kind", "gpu", "--owner", "other")
        self.assertEqual(rc, 2, data)

        rc, data, _ = run_factory(self.repo, "lease", "renew", "--kind", "gpu", "--id", lease_id)
        self.assertEqual(rc, 0, data)

        rc, data, _ = run_factory(self.repo, "lease", "release", "--kind", "gpu", "--id", lease_id)
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["released"])

        rc, data, _ = run_factory(self.repo, "lease", "acquire", "--kind", "gpu", "--owner", "after")
        self.assertEqual(rc, 0, data)
        lease_id = data["lease"]["leaseId"]
        run_factory(self.repo, "lease", "release", "--kind", "gpu", "--id", lease_id)

    def test_user_hold(self):
        rc, data, _ = run_factory(self.repo, "client", "hold", "--reason", "playing")
        self.assertEqual(rc, 0, data)
        rc, data, _ = run_factory(self.repo, "client", "status")
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["hold"]["held"])
        rc, data, _ = run_factory(self.repo, "client", "release")
        self.assertEqual(rc, 0, data)
        rc, data, _ = run_factory(self.repo, "client", "status")
        self.assertFalse(data["hold"]["held"])

    def _make_static_fixture(self) -> None:
        for script in [
            "scripts/check.ps1", "scripts/bench-v2.ps1", "scripts/common.ps1",
            "scripts/deploy-dx12-26.4.ps1", "scripts/build-native-26.4.ps1",
            "native/tests/build-and-run.ps1",
            "native/tests/build-and-run-tex-copy-math.ps1",
            "native/tests/build-and-run-sun-cone.ps1",
        ]:
            write(self.repo / script, "# fixture\n")
        embeds = {
            "rt_sun_cone_shadow.hlsl": "rt_sun_cone_hlsl.h",
            "rt_lighting.hlsl": "rt_lighting_hlsl.h",
            "rt_reflections.hlsl": "rt_reflections_hlsl.h",
        }
        for source, header in embeds.items():
            text = "float4 main() { return 0; }\n"
            digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
            write(self.repo / "native" / "shaders" / source, text)
            write(self.repo / "native" / "src" / header,
                  "// GENERATED FILE\n// source sha256 = " + digest + "\n")
        write(self.repo / "bench" / "scenarios" / "ok.json",
              json.dumps({"pose": [0, 0, 0, 0], "scenarios": [{"id": "s", "time": 9000}]}))

    def test_static_checks_and_drift(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["ok"])
        self.assertEqual(len(data["checks"]), 5)

        header = self.repo / "native" / "src" / "rt_lighting_hlsl.h"
        write(header, "// GENERATED FILE\n// source sha256 = " + ("0" * 64) + "\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertFalse(data["ok"])
        self.assertTrue(any(c["id"] == "static.hlsl_embed_drift" and c["status"] == "fail"
                            for c in data["checks"]))

    def test_case_accept_requires_passing_evidence(self):
        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "accept-me",
                                  "--check", "unit.motion_harness")
        self.assertEqual(rc, 0, data)
        case_id = data["case"]["id"]
        rc, data, _ = run_factory(self.repo, "case", "update", "--id", case_id, "--state", "triaged")
        self.assertEqual(rc, 0, data)
        run_dir = self.repo / "factory" / "runs" / "RUN-TEST"
        run_dir.mkdir(parents=True)
        write(run_dir / "report.json", json.dumps({
            "schema": "factory/eval/1", "runId": "RUN-TEST", "verdict": "pass",
            "checks": [{"id": "unit.motion_harness", "status": "pass"}],
        }))
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id, "--run", "RUN-TEST")
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["case"]["status"], "done")
        self.assertTrue(any(e.get("runId") == "RUN-TEST" for e in data["case"]["evidence"]))

        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "do-not-accept",
                                  "--check", "shader.sun_cone")
        self.assertEqual(rc, 0, data)
        bad_case = data["case"]["id"]
        run_factory(self.repo, "case", "update", "--id", bad_case, "--state", "triaged")
        bad_dir = self.repo / "factory" / "runs" / "RUN-BAD"
        bad_dir.mkdir(parents=True)
        write(bad_dir / "report.json", json.dumps({
            "schema": "factory/eval/1", "runId": "RUN-BAD", "verdict": "fail",
            "checks": [{"id": "shader.sun_cone", "status": "fail"}],
        }))
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", bad_case, "--run", "RUN-BAD")
        self.assertEqual(rc, 1, data)
        self.assertIn("acceptance checks are not met", data.get("error", ""))

    def test_context_command(self):
        rc, data, _ = run_factory(self.repo, "context")
        self.assertEqual(rc, 0, data)
        self.assertGreater(data["context"]["totalChars"], 0)
        self.assertIn("approxTokens", data["context"])
        self.assertIsInstance(data["context"]["warnings"], list)

    def test_factory_state_fails_on_bad_case(self):
        self._make_static_fixture()
        write(self.repo / "factory" / "cases" / "broken.json", "{not json")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertTrue(any(c["id"] == "static.factory_state" and c["status"] == "fail"
                            for c in data["checks"]))

    def test_status_and_doctor_shape(self):
        rc, data, _ = run_factory(self.repo, "status")
        self.assertEqual(rc, 0, data)
        self.assertIn("cases", data)
        self.assertIn("leases", data)
        rc, data, _ = run_factory(self.repo, "doctor")
        # doctor may fail on environment prerequisites; shape and JSON must still be valid
        self.assertIn("checks", data)
        self.assertIn("ok", data)
        self.assertIsInstance(data["checks"], list)


if __name__ == "__main__":
    unittest.main()
