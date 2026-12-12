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
            "scripts/factory-client.ps1",
            "native/tests/build-and-run.ps1",
            "native/tests/build-and-run-tex-copy-math.ps1",
            "native/tests/build-and-run-sun-cone.ps1",
        ]:
            write(self.repo / script, "# fixture\n")
        # The kill-scope contract reads real markers, so the fixture carries them.
        write(self.repo / "scripts" / "factory-client.ps1",
              "# fixture: Test-OwnedRow Stop-Process -Id FACTORY-CLIENT: "
              "factory refuses to kill an unowned -ProcessSnapshot\n")
        for name in ("scripts/check.ps1", "scripts/bench-v2.ps1", "scripts/deploy-dx12-26.4.ps1"):
            write(self.repo / name, "# fixture PidScoped factory-client.ps1\n")
        # Hermetic install root: the static factory-instance check must not read the host.
        instances = self.repo / "test-instances"
        mc = instances / "TestUser" / ".minecraft"
        write(mc / "saves" / "FrozenAB2" / "level.dat", "frozen")
        write(mc / "saves" / "New World" / "level.dat", "user-save")
        write(instances / "TestUser" / "instance.cfg", "name=TestUser\n")
        write(self.repo / "factory" / "policy.json", json.dumps({
            "repo": {"prismInstances": str(instances), "instance": "TestUser",
                     "factoryInstance": "TestFactory", "userSave": "New World",
                     "harnessSave": "FrozenAB2"},
        }))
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
        self.assertEqual(len(data["checks"]), 7)

        header = self.repo / "native" / "src" / "rt_lighting_hlsl.h"
        write(header, "// GENERATED FILE\n// source sha256 = " + ("0" * 64) + "\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertFalse(data["ok"])
        self.assertTrue(any(c["id"] == "static.hlsl_embed_drift" and c["status"] == "fail"
                            for c in data["checks"]))

    def test_static_checks_expose_factory_lane_contracts(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {c["id"]: c for c in data["checks"]}
        self.assertEqual(ids["static.factory_instance"]["status"], "warn")  # not provisioned yet
        self.assertEqual(ids["static.client_kill_scope"]["status"], "pass")

        # A name/wildcard kill in the PID-scoped path must fail the contract.
        write(self.repo / "scripts" / "factory-client.ps1",
              "# fixture Test-OwnedRow Stop-Process -Id FACTORY-CLIENT: "
              "factory refuses to kill an unowned -ProcessSnapshot\n"
              "Get-Process javaw | Stop-Process -Name javaw\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertFalse(data["ok"])
        bad = [c for c in data["checks"] if c["id"] == "static.client_kill_scope"]
        self.assertEqual(bad[0]["status"], "fail")

    def test_instance_provision_excludes_user_save(self):
        instances = self.repo / "test-instances"
        mc = instances / "DX12-26.4" / ".minecraft"
        write(mc / "saves" / "New World" / "level.dat", "user-level")
        write(mc / "saves" / "New World" / "region" / "r.0.0.mca", "user-region")
        write(mc / "saves" / "FrozenAB2" / "level.dat", "harness-level")
        write(mc / "logs" / "latest.log", "noise")
        write(mc / "mods" / "fabric-api.jar", "mod")
        write(mc / "dx12mod" / "dx12_mc.dll", "dll")
        write(instances / "DX12-26.4" / "instance.cfg", "name=DX12-26.4\n[UI]\n")
        write(self.repo / "factory" / "policy.json", json.dumps({
            "repo": {"prismInstances": str(instances), "instance": "DX12-26.4",
                     "factoryInstance": "DX12-26.4-factory", "userSave": "New World",
                     "harnessSave": "FrozenAB2"},
        }))
        user_level = mc / "saves" / "New World" / "level.dat"
        before = hashlib.sha256(user_level.read_bytes()).hexdigest()

        rc, data, _ = run_factory(self.repo, "instance", "provision")
        self.assertEqual(rc, 0, data)
        factory = instances / "DX12-26.4-factory"
        fmc = factory / ".minecraft"
        self.assertTrue((fmc / "saves" / "FrozenAB2" / "level.dat").is_file())
        self.assertFalse((fmc / "saves" / "New World").exists())
        self.assertFalse((fmc / "logs").exists())
        self.assertTrue((factory / "factory-instance.json").is_file())
        self.assertEqual(hashlib.sha256(user_level.read_bytes()).hexdigest(), before)
        self.assertIn("name=DX12-26.4-factory", (factory / "instance.cfg").read_text(encoding="utf-8"))

        # A second provision without --force is refused, not silently overwritten.
        rc, data, _ = run_factory(self.repo, "instance", "provision")
        self.assertEqual(rc, 2, data)

        rc, data, _ = run_factory(self.repo, "instance", "status")
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["factoryProvisioned"])

        # The static contract now sees a complete, isolated factory instance.
        rc, data, _ = run_factory(self.repo, "check-static")
        ids = {c["id"]: c for c in data["checks"]}
        self.assertEqual(ids["static.factory_instance"]["status"], "pass")

    def test_client_launch_refuses_non_factory_instance(self):
        write(self.repo / "factory" / "policy.json", json.dumps({
            "repo": {"factoryInstance": "DX12-26.4-factory", "instance": "DX12-26.4",
                     "prismInstances": str(self.repo / "test-instances")},
        }))
        rc, data, _ = run_factory(self.repo, "client", "launch", "--instance", "DX12-26.4",
                                  "--allow-unleased")
        self.assertEqual(rc, 2, data)
        self.assertIn("non-factory instance", data.get("error", ""))

    def test_client_tier_refuses_without_factory_instance(self):
        write(self.repo / "factory" / "policy.json", json.dumps({
            "repo": {"factoryInstance": "DX12-26.4-factory", "instance": "DX12-26.4",
                     "prismInstances": str(self.repo / "test-instances")},
        }))
        rc, data, _ = run_factory(self.repo, "run", "start", "--tier", "smoke")
        self.assertEqual(rc, 0, data)
        run_id = data["runId"]
        rc, data, _ = run_factory(self.repo, "run", "wait", "--id", run_id, "--timeout", "60")
        self.assertEqual(rc, 2, data)
        self.assertEqual(data["run"]["status"], "refused")
        report = json.loads((self.repo / "factory" / "runs" / run_id / "report.json").read_text(encoding="utf-8"))
        self.assertEqual(report["verdict"], "fail")
        self.assertTrue(any(c["id"] == "preflight" and c["status"] == "refused"
                            for c in report["checks"]))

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
        # Keep doctor hermetic: no host Prism directory or process table dependency.
        write(self.repo / "factory" / "policy.json", json.dumps({
            "repo": {"prismInstances": str(self.repo / "missing-instances"),
                     "factoryInstance": "DX12-26.4-factory", "instance": "DX12-26.4"},
        }))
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
