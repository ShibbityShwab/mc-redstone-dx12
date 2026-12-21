import hashlib
import importlib.util
import json
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from datetime import date, datetime, timezone
from pathlib import Path
from unittest import mock

CLI = Path(__file__).resolve().parents[1] / "cli.py"


def load_cli_module():
    """Import cli.py in-process so the runtime gates can be unit-tested without a client."""
    spec = importlib.util.spec_from_file_location("factory_cli_under_test", CLI)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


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


def write_png(path: Path, width: int = 1280, height: int = 720) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    signature = b"\x89PNG\r\n\x1a\n"
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    chunk = (struct.pack(">I", len(ihdr)) + b"IHDR" + ihdr
             + struct.pack(">I", zlib.crc32(b"IHDR" + ihdr) & 0xFFFFFFFF))
    path.write_bytes(signature + chunk)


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
        self.assertEqual(data["case"]["status"], "cancelled")
        self.assertIn("accept", data["summary"])
        self.assertIn("passing run", data["summary"])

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
            "scripts/check.ps1", "scripts/bench.ps1", "scripts/common.ps1",
            "scripts/deploy-dx12-26.4.ps1", "scripts/build-renderer.ps1",
            "scripts/test-renderer.ps1",
            "scripts/factory-client.ps1",
            "renderer/Cargo.toml",
            "renderer/crates/shaders/src/catalog.rs",
        ]:
            write(self.repo / script, "# fixture\n")
        # Authored shaders now live in the Rust crate; the static contract reads them.
        shaders = [
            "rt_sun_cone_shadow", "rt_lighting", "rt_reflections", "nrc_gi",
            "rr_prepare", "rr_gbuffer_prepare", "rr_gbuffer_resolve", "dxr_smoke",
            "sun_mask_probe", "rt_gbuffer", "rt_hand_denoise_spatial",
            "rt_hand_denoise_temporal",
        ]
        for slug in shaders:
            write(self.repo / "renderer" / "crates" / "shaders" / "hlsl" / f"{slug}.hlsl",
                  "float4 main() { return 0; }\n")
        write(self.repo / "renderer" / "crates" / "shaders" / "src" / "catalog.rs",
              "// fixture: include_str!(\"../hlsl/dxr_smoke.hlsl\")\n"
              "pub const SAMPLE: &str = include_str!(\"../hlsl/dxr_smoke.hlsl\");\n")
        write(self.repo / "scripts" / "client-watch.ps1",
              "# fixture IsHungAppWindow DEVICE LOST watch.json frozen screenshots\n")
        # The kill-scope contract reads real markers, so the fixture carries them.
        write(self.repo / "scripts" / "factory-client.ps1",
              "# fixture: Test-OwnedRow Stop-Process -Id FACTORY-CLIENT: "
              "factory refuses to kill an unowned -ProcessSnapshot "
              "# offline DX12_OFFLINE offline-launch.ps1 templatePath helper\n")
        write(self.repo / "scripts" / "offline-template.ps1",
              "# fixture CommandLineToArgvW offline-launch/2 stdin assetIndex "
              "FactoryBench\n")
        write(self.repo / "scripts" / "offline-launch.ps1",
              "# fixture CreateProcessW PROC_THREAD_ATTRIBUTE_HANDLE_LIST offline-stdin.txt\n")
        write(self.repo / "scripts" / "world-template.ps1",
              "# fixture snapshot install status treeSha256 bench-template players\n")
        for name in ("scripts/check.ps1", "scripts/bench.ps1", "scripts/deploy-dx12-26.4.ps1"):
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
            "w6": {"abiExports": 2, "abiJavaNatives": 1, "abiOrphans": 1},
            "abiContract": {"exports": 2, "javaNatives": 1, "orphans": 1,
                            "cppSigs": 1, "cppSigExceptions": [],
                            "additionsMode": "v1", "additions": []},
            "evals": {"gateChecks": [
                "static.abi_stub_audit", "static.abi_contract",
                "static.validation_log_policy",
                "static.parity_evidence", "static.lod_floor",
                "static.feature_status",
            ]},
        }))
        write(self.repo / "bench" / "scenarios" / "ok.json",
              json.dumps({"pose": [0, 0, 0, 0], "scenarios": [{"id": "s", "time": 9000}]}))
        # Safe graphics benchmark fixture: the static contract reads the scene file.
        write(self.repo / "scripts" / "gfx-suite.py",
              "# fixture summary.json unsafe_rows playerHealth scene\n")
        write(self.repo / "bench" / "scenes" / "arena-scenes.json", json.dumps({
            "profile": {},
            "scenarios": [{
                "id": "arena", "time": 9000, "pose": [20.0, 70.0, -382.0, 45.0, 0.0],
                "samples": 3, "warmup": 120, "capture": True,
                "commands": [
                    "gamerule doMobSpawning false",
                    "gamerule fallDamage false",
                    "fill 16 69 -386 24 69 -378 minecraft:stone",
                    "effect give @s minecraft:resistance 999999 4 true",
                    "setworldspawn 20 70 -382",
                    "spawnpoint @s 20 70 -382",
                ],
            }],
        }))

        # Spec registry fixture: matches gradle.properties so static.spec_pins is green.
        write(self.repo / "java-mod" / "gradle.properties",
              "minecraft_version=26.4\nloader_version=0.20.1\n"
              "fabric_api_version=0.169.2+26.4\n")
        required_sources = ["d3d12-spec", "learn-directx", "jls25", "jvms25", "jni25",
                            "fabric-docs", "fabric-meta", "minecraft-26-4-version"]
        write(self.repo / "docs" / "specs" / "sources.json", json.dumps({
            "schema": "mc-redstone-dx12/specs/1",
            "repoPins": {"minecraft": "26.4", "fabricLoader": "0.20.1",
                         "fabricApi": "0.169.2+26.4", "javaMajor": 25},
            "sources": [{"id": sid, "title": sid, "authority": "canonical",
                         "useFor": ["fixture"]} for sid in required_sources],
            "oracles": [{"id": oid, "title": oid} for oid in (
                "windows-sdk-d3d12-headers", "jdk-javap", "loom-remapped-client-jar")],
        }))
        write(self.repo / "docs" / "specs" / "anchors.json", json.dumps({
            "schema": "mc-redstone-dx12/specs-anchors/1",
            "sources": {"d3d12-spec": {
                "documentCount": 1, "anchorCount": 0,
                "documents": [{"title": "fixture", "url": "https://example.invalid/"}]}},
        }))
        write(self.repo / "docs" / "SPECS.md", "# fixture specs guide\n")
        write(self.repo / "scripts" / "specs.py", "# fixture specs tool\n")

        # W6 parity/native-quality fixtures. Copy the canonical tools so the
        # gates exercise the real parsers, then give them a tiny valid contract.
        real = CLI.parents[1]
        # Release hygiene fixture: copy the canonical licence/dependency pin and
        # generator so static.release_hygiene exercises its real parser.
        for rel in (
            "renderer/Cargo.toml",
            "renderer/Cargo.lock",
            "renderer/THIRD-PARTY-NOTICES.md",
            "renderer/deny.toml",
            "renderer/tools/gen-third-party-notices.py",
            "renderer/tools/check-dependency-policy.py",
            "NOTICE",
        ):
            (self.repo / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(real / rel, self.repo / rel)
        shutil.copytree(real / "renderer" / "third-party",
                        self.repo / "renderer" / "third-party", dirs_exist_ok=True)
        for source, target in (
            ("renderer/tools/abi/gen_abi.py", "renderer/tools/abi/gen_abi.py"),
            ("renderer/tools/abi/stub_audit.py", "renderer/tools/abi/stub_audit.py"),
            ("renderer/tools/validation/audit_log.py",
             "renderer/tools/validation/audit_log.py"),
            ("renderer/tools/parity_compare.py", "renderer/tools/parity_compare.py"),
        ):
            (self.repo / target).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(real / source, self.repo / target)
        write(self.repo / "java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java",
              "package com.xgdt.dx12.dx12;\n"
              "public final class Dx12Native {\n"
              "  public static native int dx12Alpha();\n"
              "}\n")
        write(self.repo / "renderer/tools/abi/data/cpp-exports.txt",
              "   1  0  00001000 "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Alpha\n"
              "   2  0  00001010 "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Orphan\n")
        # The frozen bridges are the C++ half of the descriptor chain.
        write(self.repo / "native/src/jni_bridge_fixture.cpp",
              "JNIEXPORT jint JNICALL "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Alpha("
              "JNIEnv* env, jclass clazz) { return 0; }\n"
              "JNIEXPORT jboolean JNICALL "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Orphan("
              "JNIEnv* env, jclass clazz) { return 0; }\n")
        write(self.repo / "renderer/tools/abi/abi_manifest.json", json.dumps({
            "abi_version": 1,
            "java_class": "com.xgdt.dx12.dx12.Dx12Native",
            "declaration_classes": ["com.xgdt.dx12.dx12.Dx12Native"],
            "additions": [],
            "methods": [
                {"name": "dx12Alpha", "semantics": "fixture", "crate": "redstone-gpu",
                 "wave": "W6", "status": "stub"},
                {"name": "dx12Orphan", "semantics": "fixture orphan",
                 "crate": "redstone-abi", "wave": "W6", "status": "stub"},
            ],
            "orphans": ["dx12Orphan"],
        }))
        write(self.repo / "renderer/tools/abi/intentional_stubs.txt",
              "dx12Alpha # fixture intentional stub\n"
              "dx12Orphan # fixture intentional orphan stub\n")
        write(self.repo / "renderer/tools/abi/data/java-signatures.txt",
              "# fixture descriptor snapshot\n"
              "public final class com.xgdt.dx12.dx12.Dx12Native {\n"
              "  public static native int dx12Alpha();\n"
              "    descriptor: ()I\n"
              "}\n")
        write(self.repo / "renderer/tools/abi/data/cpp-java-signature-exceptions.txt",
              "# fixture: no accepted Java/C++ divergences\n")
        # Canonical generated stubs; the real generator then emits ABI.md and
        # normalises the export tree, so --check has a complete contract to gate.
        write(self.repo / "renderer/crates/native/src/exports/w6.rs",
              "//! fixture exports\n"
              "\n"
              "use super::*;\n"
              "\n"
              "#[unsafe(no_mangle)]\n"
              "pub extern \"system\" fn "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Alpha(\n"
              "    mut env: EnvUnowned<'_>,\n"
              "    _class: JClass<'_>,\n"
              ") -> jint {\n"
              "    env.with_env(|_env| -> JniResult<jint> { Ok(0) })\n"
              "        .resolve::<ThrowRuntimeExAndDefault>()\n"
              "}\n"
              "\n"
              "#[unsafe(no_mangle)]\n"
              "pub extern \"system\" fn "
              "Java_com_xgdt_dx12_dx12_Dx12Native_dx12Orphan(\n"
              "    mut env: EnvUnowned<'_>,\n"
              "    _class: JClass<'_>,\n"
              ") -> jboolean {\n"
              "    env.with_env(|_env| -> JniResult<jboolean> { Ok(JNI_FALSE) })\n"
              "        .resolve::<ThrowRuntimeExAndDefault>()\n"
              "}\n")
        proc = subprocess.run(
            [sys.executable,
             str(self.repo / "renderer" / "tools" / "abi" / "gen_abi.py")],
            cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr or proc.stdout)

        write(self.repo / "docs/STATUS.md",
              "# fixture status\n"
              "RT/FSR4/FG+HUD/RR/HDR live; validation errors 0; ABI 0 unaccounted.\n"
              "LOD performance target is **not met**; documented residual.\n")
        write(self.repo / "renderer/tools/validation/policy.json", json.dumps({
            "schema": "factory/validation-policy/1",
            "failOnError": True,
            "failOnCorruption": True,
            "maxEvidenceAgeDays": 30,
            "ignoreIds": ["0"],
            "allowedWarnings": {"820": {
                "disposition": "documented-w2-debt", "doc": "docs/STATUS.md"}},
            "zeroClassIds": ["527", "538", "654"],
        }))
        validation_log = (
            "=== dx12 validation log opened (append) pid=1 gpu_validation=0 ===\n"
            "[t=1ms] [val-session] begin pid=1 layer=1 gpu_validation=0 info=0\n"
            "[t=2ms] [val] first sev=WARNING id=820 count=1 desc=fixture\n"
            "[t=3ms] [val-totals] final total=2 unique=1 corruption=0 error=0 "
            "warning=2 info=0 overflow_unique=0\n"
            "[t=4ms] [val] sev=WARNING id=820 count=2 desc=fixture\n"
            "[t=5ms] [val-session] end pid=1 total=2 unique=1\n"
        )
        log_path = self.repo / "dll-diag-validation-fixture.log"
        write(log_path, validation_log)
        log_bytes = log_path.read_bytes()
        now = datetime.now(timezone.utc).isoformat()
        write(self.repo / "renderer/tools/validation/evidence.json", json.dumps({
            "schema": "factory/validation-evidence/1",
            "recordedAt": now,
            "sourceLog": "dll-diag-validation-fixture.log",
            "sourceLogBytes": len(log_bytes),
            "sourceLogSha256": hashlib.sha256(log_bytes).hexdigest(),
            "sourceLogMtime": now,
            "sessionCount": 1,
            "sessions": [{"session": 1, "pid": 1, "complete": True, "error": 0,
                          "corruption": 0, "warnings": {"820": 2}, "ignored": {}}],
            "errors": 0, "corruption": 0, "warnings": {"820": 2},
            "classification": "pass", "violations": [],
        }))

        today = date.today().isoformat()
        for scenario in ("parity-static", "parity-dynamic", "parity-dynamic-frozen",
                         "parity-dynamic-long"):
            write(self.repo / f"bench/scenarios/{scenario}.json", json.dumps({
                "scenarios": [{"id": scenario, "time": 9000}]}))
        write(self.repo / "renderer/docs/PARITY.md",
              "# fixture parity\n"
              "Static gate: wall PSNR >= 50 dB and wall MAE <= 0.002.\n"
              "HDR/FG uses `--min-wall-psnr 49`.\n"
              "Scenario: `bench/scenarios/parity-static.json`.\n")
        write_png(self.repo / "docs/evidence/parity-static.png")
        write_png(self.repo / "docs/evidence/parity-allon.png")
        write_png(self.repo / "docs/evidence/parity-hdrfg.png")
        write(self.repo / "renderer/tools/parity/evidence.json", json.dumps({
            "schema": "factory/parity-evidence/1",
            "maxAgeDays": 30,
            "staticGate": {"minWallPsnr": 50.0, "maxWallMae": 0.002},
            "records": [
                {"id": "static-wall", "gated": True, "recordedAt": today,
                 "minWallPsnr": 50.0, "maxWallMae": 0.002, "wallPsnr": 58.75,
                 "wallMae": 0.00031, "wholePctGt005": 0.08, "pass": True,
                 "evidence": ["docs/evidence/parity-static.png"]},
                {"id": "allon-wall", "gated": True, "recordedAt": today,
                 "minWallPsnr": 50.0, "maxWallMae": None, "wallPsnr": 50.30,
                 "wallMae": None, "wholePctGt005": 0.0, "pass": True,
                 "evidence": ["docs/evidence/parity-allon.png"]},
                {"id": "allon-hdrfg", "gated": True, "recordedAt": today,
                 "minWallPsnr": 49.0, "maxWallMae": 0.002, "wallPsnr": 49.59,
                 "wallMae": 0.0017, "wholePctGt005": 0.0, "pass": True,
                 "evidence": ["docs/evidence/parity-hdrfg.png"]},
            ],
        }))
        write(self.repo / "renderer/tools/status/features.json", json.dumps({
            "schema": "factory/feature-status/1",
            "recordedAt": today,
            "maxAgeDays": 30,
            "allowedStatuses": ["live", "opt-in", "experimental", "residual",
                                "disabled"],
            "docClaims": ["RT/FSR4/FG+HUD/RR/HDR live", "validation errors 0",
                          "ABI 0 unaccounted",
                          "LOD performance target is **not met**"],
            "shippedProfile": ["fsr4_upscale"],
            "features": [
                {"id": "fsr4_upscale", "label": "FSR 4", "status": "live",
                 "config": "render_scale", "evidence": "docs/STATUS.md"},
                {"id": "lod", "label": "LOD", "status": "live",
                 "config": "lod_enabled", "evidence": "docs/STATUS.md",
                 "floor": {"minFps": 60.0, "minOracleRatio": 0.65,
                           "measuredFps": 62.9, "oracleFps": 91.1,
                           "recordedAt": today}},
            ],
        }))
        # Rust GPU probe manifest fixture: one lib probe, classified exactly.
        write(self.repo / "scripts" / "gpu-probes.ps1",
              "# fixture GPU-PROBES BUILD: PASS GPU-PROBES PROBE: PASS\n"
              "# --ignored --exact DX12_DEBUG_LAYER\n"
              "# factory/gpu-probes.json drives the real set\n")
        write(self.repo / "renderer/crates/gpu/src/device.rs",
              "pub fn fixture_probe_contract() {}\n"
              "\n"
              "#[cfg(test)]\n"
              "mod tests {\n"
              "    #[test]\n"
              "    #[ignore = \"GPU lease required: fixture probe\"]\n"
              "    fn fixture_probe() {}\n"
              "}\n")
        write(self.repo / "factory" / "gpu-probes.json", json.dumps({
            "schema": "factory/gpu-probes/1",
            "description": "fixture",
            "build": {"action": "build", "timeoutSec": 2400},
            "defaultTimeoutSec": 180,
            "sets": {"shader": "fixture", "gpu": "fixture"},
            "probes": [{
                "id": "fixture-probe",
                "package": "redstone-gpu",
                "target": "lib",
                "test": "device::tests::fixture_probe",
                "file": "renderer/crates/gpu/src/device.rs",
                "sets": ["shader", "gpu"],
                "requires": [],
                "timeoutSec": 120,
            }],
            "excluded": [],
        }))

    def test_static_checks_and_drift(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        self.assertTrue(data["ok"])
        self.assertEqual(len(data["checks"]), 20)

        # W7: the authored shader sources live in the Rust crate. Deleting one is the
        # drift the static contract must catch.
        (self.repo / "renderer" / "crates" / "shaders" / "hlsl" / "rt_lighting.hlsl").unlink()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertFalse(data["ok"])
        self.assertTrue(any(c["id"] == "static.shader_sources" and c["status"] == "fail"
                            for c in data["checks"]))

    def test_static_checks_expose_factory_lane_contracts(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {c["id"]: c for c in data["checks"]}
        self.assertEqual(ids["static.factory_instance"]["status"], "warn")  # not provisioned yet
        self.assertEqual(ids["static.client_kill_scope"]["status"], "pass")
        self.assertEqual(ids["static.sensors"]["status"], "pass")
        self.assertEqual(ids["static.spec_pins"]["status"], "pass")

        # Breaking the surviving sensor contract must fail.
        write(self.repo / "scripts" / "client-watch.ps1", "# fixture with no contract\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad_sensors = [c for c in data["checks"] if c["id"] == "static.sensors"]
        self.assertEqual(bad_sensors[0]["status"], "fail")
        # restore the sensor fixture for the rest of the assertions below
        write(self.repo / "scripts" / "client-watch.ps1",
              "# fixture IsHungAppWindow DEVICE LOST watch.json frozen screenshots\n")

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

    def test_release_hygiene_gate(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        check = {c["id"]: c for c in data["checks"]}["static.release_hygiene"]
        self.assertEqual(check["status"], "pass", check)
        self.assertIn("MIT OR Apache-2.0", check["detail"])
        self.assertIn("NOT a RustSec advisory scan", check["detail"])
        self.assertFalse(check["data"]["rustsecScanRan"])

        # Reverting the reconciled workspace SPDX expression must fail closed.
        manifest = self.repo / "renderer" / "Cargo.toml"
        text = manifest.read_text(encoding="utf-8")
        manifest.write_text(text.replace('license = "MIT OR Apache-2.0"',
                                         'license = "MIT"'), encoding="utf-8")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.release_hygiene"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("workspace.package.license", bad["detail"])

    def test_w6_static_gates_and_drift(self):
        self._make_static_fixture()
        w6_checks = ("static.abi_stub_audit", "static.abi_contract",
                     "static.validation_log_policy",
                     "static.parity_evidence", "static.lod_floor",
                     "static.feature_status")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {c["id"]: c for c in data["checks"]}
        for check_id in w6_checks:
            self.assertEqual(ids[check_id]["status"], "pass", ids[check_id])
        self.assertIn("0 unaccounted", ids["static.abi_stub_audit"]["detail"])
        self.assertIn("820", ids["static.validation_log_policy"]["detail"])
        self.assertEqual(ids["static.parity_evidence"]["data"]["records"][0]["pass"],
                         True)
        self.assertAlmostEqual(ids["static.lod_floor"]["data"]["oracleRatio"], 0.69,
                               places=2)
        self.assertEqual(ids["static.feature_status"]["data"]["features"], 2)

        # The unit tier and the policy eval list must carry the new gates.
        mod = load_cli_module()
        unit_ids = [step["id"] for step in mod.build_steps(self.repo, "unit", False)]
        for check_id in w6_checks:
            self.assertIn(check_id, unit_ids)
        policy = json.loads((self.repo / "factory" / "policy.json").read_text(
            encoding="utf-8"))
        for check_id in w6_checks:
            self.assertIn(check_id, policy["evals"]["gateChecks"])

        # Removing a stub's allowlist entry must expose it as unaccounted.
        write(self.repo / "renderer/tools/abi/intentional_stubs.txt", "# empty\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.abi_stub_audit"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("unaccounted", bad["detail"])
        write(self.repo / "renderer/tools/abi/intentional_stubs.txt",
              "dx12Alpha # fixture intentional stub\n"
              "dx12Orphan # fixture intentional orphan stub\n")

        # A local sink log with a real ERROR class must fail on re-audit.
        write(self.repo / "dll-diag-validation-fixture.log",
              "=== dx12 validation log opened (append) pid=2 gpu_validation=0 ===\n"
              "[t=1ms] [val-session] begin pid=2 layer=1 gpu_validation=0 info=0\n"
              "[t=2ms] [val] first sev=ERROR id=543 count=1 desc=fixture\n"
              "[t=3ms] [val-totals] final total=1 unique=1 corruption=0 error=1 "
              "warning=0 info=0 overflow_unique=0\n"
              "[t=4ms] [val-session] end pid=2 total=1 unique=1\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.validation_log_policy"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("re-audit", bad["detail"])
        write(self.repo / "dll-diag-validation-fixture.log",
              "=== dx12 validation log opened (append) pid=1 gpu_validation=0 ===\n"
              "[t=1ms] [val-session] begin pid=1 layer=1 gpu_validation=0 info=0\n"
              "[t=2ms] [val] first sev=WARNING id=820 count=1 desc=fixture\n"
              "[t=3ms] [val-totals] final total=2 unique=1 corruption=0 error=0 "
              "warning=2 info=0 overflow_unique=0\n"
              "[t=4ms] [val] sev=WARNING id=820 count=2 desc=fixture\n"
              "[t=5ms] [val-session] end pid=1 total=2 unique=1\n")

        # A wall PSNR below the documented gate must fail even if pass was true.
        evidence_path = self.repo / "renderer/tools/parity/evidence.json"
        parity = json.loads(evidence_path.read_text(encoding="utf-8"))
        parity["records"][0]["wallPsnr"] = 49.0
        write(evidence_path, json.dumps(parity))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.parity_evidence"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("gate is fail", bad["detail"])
        parity["records"][0]["wallPsnr"] = 58.75

        # Stale parity evidence must fail freshness.
        parity["records"][0]["recordedAt"] = "2020-01-01"
        write(evidence_path, json.dumps(parity))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        self.assertIn("days old",
                      {c["id"]: c for c in data["checks"]}["static.parity_evidence"]["detail"])
        parity["records"][0]["recordedAt"] = date.today().isoformat()
        write(evidence_path, json.dumps(parity))

        # A LOD measurement below the floor must fail.
        features_path = self.repo / "renderer/tools/status/features.json"
        features = json.loads(features_path.read_text(encoding="utf-8"))
        lod = next(row for row in features["features"] if row["id"] == "lod")
        lod["floor"]["measuredFps"] = 55.0
        write(features_path, json.dumps(features))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.lod_floor"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("floor", bad["detail"])
        lod["floor"]["measuredFps"] = 62.9

        # A shipped feature that is no longer live must fail status.
        features["features"][0]["status"] = "disabled"
        write(features_path, json.dumps(features))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.feature_status"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("disabled", bad["detail"])
        features["features"][0]["status"] = "live"
        write(features_path, json.dumps(features))

        # Restored fixtures are green again.
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)

    def test_abi_contract_sensor_and_drift(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {c["id"]: c for c in data["checks"]}
        check = ids["static.abi_contract"]
        self.assertEqual(check["status"], "pass", check)
        self.assertIn("cpp_sigs=1", check["detail"])
        self.assertIn("exceptions=0", check["detail"])
        self.assertEqual(check["data"]["report"]["additionsMode"], "v1")
        self.assertEqual(check["data"]["report"]["cppSigExceptions"], [])
        self.assertEqual(check["data"]["report"]["cppSigUnlisted"], 0)

        # A stale Java/C++ exception fails the canonical gate; the sensor
        # surfaces the gate's own output instead of re-implementing it.
        exceptions_path = (
            self.repo / "renderer/tools/abi/data/cpp-java-signature-exceptions.txt"
        )
        write(exceptions_path, "dx12Alpha # stale fixture exception\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.abi_contract"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("gen_abi.py --check failed", bad["detail"])
        self.assertTrue(
            any("stale" in err for err in bad["data"]["errors"]), bad["data"]["errors"]
        )
        write(exceptions_path, "# fixture: no accepted Java/C++ divergences\n")

        # An addition must carry a descriptor anchor in the snapshot: a new
        # Java native plus an additions entry still fails --check today.
        java_path = (
            self.repo / "java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        )
        manifest_path = self.repo / "renderer/tools/abi/abi_manifest.json"
        original_java = java_path.read_text(encoding="utf-8")
        original_manifest = manifest_path.read_text(encoding="utf-8")
        write(
            java_path,
            original_java.replace(
                "  public static native int dx12Alpha();",
                "  public static native int dx12Alpha();\n"
                "  public static native boolean dx12Beta();",
            ),
        )
        manifest = json.loads(original_manifest)
        manifest["additions"] = [
            {"name": "dx12Beta", "reason": "fixture v2 addition"}
        ]
        manifest["methods"].append({
            "name": "dx12Beta", "semantics": "fixture v2 addition",
            "crate": "redstone-gpu", "wave": "W6", "status": "implemented",
        })
        write(manifest_path, json.dumps(manifest))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.abi_contract"]
        self.assertEqual(bad["status"], "fail")
        self.assertTrue(
            any("snapshot missing Java declaration" in err
                for err in bad["data"]["errors"]),
            bad["data"]["errors"],
        )
        write(java_path, original_java)
        write(manifest_path, original_manifest)

        # The sensor owns the policy expectation: a mode mismatch is a failure.
        policy_path = self.repo / "factory" / "policy.json"
        policy = json.loads(policy_path.read_text(encoding="utf-8"))
        policy["abiContract"]["additionsMode"] = "v2"
        write(policy_path, json.dumps(policy))
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.abi_contract"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("additionsMode", bad["detail"])
        policy["abiContract"]["additionsMode"] = "v1"
        write(policy_path, json.dumps(policy))

        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)

    def test_runtime_device_removal_and_dred_gates(self):
        self._make_static_fixture()
        mod = load_cli_module()
        run_dir = self.repo / "factory" / "runs" / "RUN-TEST"
        run_dir.mkdir(parents=True)
        ctx = {"runId": "RUN-TEST", "runDir": str(run_dir), "tier": "core"}
        self.assertEqual(mod.record_runtime_channels_start(self.repo, ctx)["status"], "pass")

        dll = self.repo / "dll-diag.log"
        write(dll, "[diag log opened] build=test\n"
                   "[dx12-dred] DRED enabled for this device: auto-breadcrumbs=FORCED_ON "
                   "page-fault=FORCED_ON\n")
        self.assertEqual(mod.check_runtime_device_removed(self.repo, ctx)["status"], "pass")
        self.assertEqual(mod.check_runtime_dred(self.repo, ctx)["status"], "pass")

        # A removal with DRED breadcrumbs: device_removed fails, dred passes.
        with open(dll, "a", encoding="utf-8") as handle:
            handle.write("[dx12-device] DEVICE LOST at mapBuffer: hr=HRESULT 0x887A0005 | "
                         "GetDeviceRemovedReason=HRESULT 0x887A0006 | dred[2] cmdlist=render "
                         "| dredNodes=2\n")
        self.assertEqual(mod.check_runtime_device_removed(self.repo, ctx)["status"], "fail")
        self.assertEqual(mod.check_runtime_dred(self.repo, ctx)["status"], "pass")

        # A removal without breadcrumbs must fail the DRED gate.
        with open(dll, "a", encoding="utf-8") as handle:
            handle.write("[dx12-device] DEVICE LOST at mapBuffer: hr=HRESULT 0x887A0005 | "
                         "GetDeviceRemovedReason=HRESULT 0x887A0006\n")
        self.assertEqual(mod.check_runtime_dred(self.repo, ctx)["status"], "fail")

        # Re-arming the offset without a DRED line must fail: the gate needs proof.
        self.assertEqual(mod.record_runtime_channels_start(self.repo, ctx)["status"], "pass")
        self.assertEqual(mod.check_runtime_dred(self.repo, ctx)["status"], "fail")

    def test_core_tier_includes_soak_and_runtime_gates(self):
        self._make_static_fixture()
        mod = load_cli_module()
        steps = mod.build_steps(self.repo, "core", False)
        ids = [step["id"] for step in steps]
        for expected in ("runtime.channels_start", "guard.world_install",
                         "guard.client_watch_start", "guard.save_before", "core.check",
                         "core.soak", "guard.device_hung", "runtime.device_removed",
                         "runtime.dred.breadcrumbs", "guard.save_after"):
            self.assertIn(expected, ids)
        check = next(step for step in steps if step["id"] == "core.check")
        self.assertEqual(check["env"].get("DX12_DRED"), "1")
        self.assertEqual(check.get("retries"), 1)
        soak = next(step for step in steps if step["id"] == "core.soak")
        self.assertEqual(soak["script"], "scripts/bench.ps1")
        self.assertIn("case-0003-soak.json", " ".join(soak["args"]))
        self.assertEqual(soak.get("skipIfPriorFail"), ["core.check"])

    def test_gfx_tier_wires_suite_and_gates(self):
        self._make_static_fixture()
        mod = load_cli_module()
        steps = mod.build_steps(self.repo, "gfx", False)
        ids = [step["id"] for step in steps]
        for expected in ("static.gfx_scenes", "gfx.build_renderer", "gfx.deploy",
                         "runtime.channels_start", "guard.world_install",
                         "guard.client_watch_start", "guard.save_before", "gfx.suite",
                         "guard.client_watch", "guard.device_hung",
                         "runtime.device_removed", "runtime.dred.breadcrumbs", "gfx.safety",
                         "gfx.masks", "guard.save_after"):
            self.assertIn(expected, ids, ids)
        deploy = next(step for step in steps if step["id"] == "gfx.deploy")
        self.assertEqual(deploy["env"].get("DX12_DRED"), "1")

    def test_gfx_suite_checks_gate_safety_and_masks(self):
        self._make_static_fixture()
        mod = load_cli_module()
        ctx = {"runId": "RUN-GFX", "runDir": str(self.repo / "factory" / "runs" / "RUN-GFX"),
               "tier": "gfx"}
        write(self.repo / "bench" / "gfx-suite" / "capture.png", "png")
        summary = {"scenes": [{"scene": "arena", "rows": [{
            "id": "arena", "playerHealth": 20.0, "playerAlive": True,
            "capture": "bench/gfx-suite/capture.png", "warnings": [],
            "maskRaw": 0.5, "maskHand": 0.5, "maskResolved": 0.5, "fps": 80.0,
        }]}]}
        write(self.repo / "bench" / "gfx-suite" / "summary.json", json.dumps(summary))
        self.assertEqual(mod.check_gfx_safety(self.repo, ctx)["status"], "pass")
        self.assertEqual(mod.check_gfx_masks(self.repo, ctx)["status"], "pass")

        summary["scenes"][0]["rows"][0]["playerHealth"] = 4.0
        write(self.repo / "bench" / "gfx-suite" / "summary.json", json.dumps(summary))
        self.assertEqual(mod.check_gfx_safety(self.repo, ctx)["status"], "fail")

        summary["scenes"][0]["rows"][0].update({"playerHealth": 20.0, "maskRaw": 1.5})
        write(self.repo / "bench" / "gfx-suite" / "summary.json", json.dumps(summary))
        self.assertEqual(mod.check_gfx_masks(self.repo, ctx)["status"], "fail")

    def test_gfx_scene_contract_static(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {check["id"]: check for check in data["checks"]}
        self.assertEqual(ids["static.gfx_scenes"]["status"], "pass")

        scene = self.repo / "bench" / "scenes" / "arena-scenes.json"
        scene.write_text(json.dumps({"scenarios": [{
            "id": "unsafe", "time": 9000, "pose": [0, 70, 0], "capture": True,
            "commands": ["tp @s 0 70 0"],
        }]}), encoding="utf-8")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = [check for check in data["checks"] if check["id"] == "static.gfx_scenes"]
        self.assertEqual(bad[0]["status"], "fail")

        # A scene that builds near a committed benchmark pose must fail too: that is
        # how the gfx platform silently invalidated the core baseline once.
        command_list = ["gamerule doMobSpawning false", "gamerule fallDamage false",
                        "fill 0 69 -2 2 69 2 minecraft:stone",
                        "effect give @s minecraft:resistance 999999 4 true",
                        "setworldspawn 0 70 0", "spawnpoint @s 0 70 0"]
        scene.write_text(json.dumps({"scenarios": [{
            "id": "near-baseline", "pose": [0.0, 70.0, 0.0], "capture": True,
            "commands": command_list,
        }]}), encoding="utf-8")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = [check for check in data["checks"] if check["id"] == "static.gfx_scenes"]
        self.assertEqual(bad[0]["status"], "fail")
        self.assertIn("256", bad[0]["detail"])

    def test_client_watch_wiring_and_verdict(self):
        self._make_static_fixture()
        mod = load_cli_module()
        for tier in ("smoke", "gfx"):
            ids = [step["id"] for step in mod.build_steps(self.repo, tier, False)]
            self.assertIn("guard.client_watch_start", ids, (tier, ids))
            self.assertIn("guard.client_watch", ids, (tier, ids))
        good = {"samples": 10, "clientSeen": True, "frozen": False, "deviceLost": False,
                "runaway": False, "maxStallSec": 2.0, "maxWorkingSetMb": 4000,
                "screenshots": ["watch/sample.png"], "reason": "stopped"}
        self.assertEqual(mod.client_watch_verdict(good)[0], "pass")
        self.assertEqual(mod.client_watch_verdict(dict(good, frozen=True))[0], "fail")
        self.assertEqual(mod.client_watch_verdict(dict(good, deviceLost=True))[0], "fail")
        self.assertEqual(mod.client_watch_verdict(dict(good, clientSeen=False))[0], "warn")
        self.assertEqual(mod.client_watch_verdict(None)[0], "warn")

    def test_offline_launch_contract_static(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {check["id"]: check for check in data["checks"]}
        self.assertEqual(ids["static.offline_launch"]["status"], "pass")

        write(self.repo / "scripts" / "offline-template.ps1", "# empty\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = [check for check in data["checks"] if check["id"] == "static.offline_launch"]
        self.assertEqual(bad[0]["status"], "fail")

    def test_world_template_contract_static(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        ids = {check["id"]: check for check in data["checks"]}
        self.assertEqual(ids["static.world_template"]["status"], "pass")

        write(self.repo / "scripts" / "world-template.ps1", "# empty\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = [check for check in data["checks"] if check["id"] == "static.world_template"]
        self.assertEqual(bad[0]["status"], "fail")

    def test_spec_pins_fail_on_gradle_drift(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        # A version bump without re-pinning the spec registry must fail the unit tier.
        write(self.repo / "java-mod" / "gradle.properties",
              "minecraft_version=26.5\nloader_version=0.20.1\n"
              "fabric_api_version=0.169.2+26.4\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = [c for c in data["checks"] if c["id"] == "static.spec_pins"]
        self.assertEqual(bad[0]["status"], "fail")
        self.assertIn("gradle.properties", bad[0]["detail"])

    def test_gpu_probe_manifest_drift_is_deterministic(self):
        self._make_static_fixture()
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 0, data)
        check = {c["id"]: c for c in data["checks"]}["static.gpu_probes"]
        self.assertEqual(check["status"], "pass", check)
        self.assertIn("1 probes", check["detail"])
        self.assertIn("0 unclassified", check["detail"])

        # A new ignored test that the manifest does not classify must fail.
        write(self.repo / "renderer/crates/rt/tests/new_probe.rs",
              "#[test]\n#[ignore = \"GPU lease required: new probe\"]\n"
              "fn a_new_probe() {}\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.gpu_probes"]
        self.assertEqual(bad["status"], "fail")
        self.assertIn("unclassified", bad["detail"])

        # Removing the fixture probe's #[ignore] must expose a stale manifest.
        write(self.repo / "renderer/crates/rt/tests/new_probe.rs", "// removed\n")
        write(self.repo / "renderer/crates/gpu/src/device.rs",
              "pub fn fixture_probe_contract() {}\n"
              "\n"
              "#[cfg(test)]\n"
              "mod tests {\n"
              "    #[test]\n"
              "    fn fixture_probe() {}\n"
              "}\n")
        rc, data, _ = run_factory(self.repo, "check-static")
        self.assertEqual(rc, 1, data)
        bad = {c["id"]: c for c in data["checks"]}["static.gpu_probes"]
        self.assertIn("missing", bad["detail"])

        # A C++-only checkout has no renderer/crates; the lane is not applicable
        # there and must not turn its unit tier red.
        mod = load_cli_module()
        shutil.rmtree(self.repo / "renderer" / "crates")
        not_applicable = mod.check_gpu_probes(self.repo)
        self.assertEqual(not_applicable["status"], "pass", not_applicable)
        self.assertIn("not applicable", not_applicable["detail"])

    def test_gpu_tier_wiring_keeps_the_rust_lane(self):
        self._make_static_fixture()
        mod = load_cli_module()
        gpu_ids = [step["id"] for step in mod.build_steps(self.repo, "gpu", False)]
        for expected in ("static.gpu_probes", "gpu.build", "gpu.probe.fixture-probe",
                         "gpu.evidence"):
            self.assertIn(expected, gpu_ids, gpu_ids)
        self.assertNotIn("guard.world_install", gpu_ids)
        self.assertNotIn("gpu.check", gpu_ids)

        shader_ids = [step["id"] for step in mod.build_steps(self.repo, "shader", False)]
        for expected in ("shader.renderer_catalog", "gpu.build", "gpu.probe.fixture-probe",
                         "gpu.evidence"):
            self.assertIn(expected, shader_ids, shader_ids)
        # W7: the C++ dx12host/PIX/sun-cone sensor steps are deleted with native/.
        for gone in ("shader.dx12host", "shader.pix_capture", "shader.sun_cone"):
            self.assertNotIn(gone, shader_ids, shader_ids)

        unit_gpu_ids = [step["id"] for step in mod.build_steps(self.repo, "unit", True)]
        self.assertIn("gpu.probe.fixture-probe", unit_gpu_ids)
        self.assertIn("static.gpu_probes", unit_gpu_ids)

    def test_gpu_probe_runner_classifies_without_a_gpu(self):
        self._make_static_fixture()
        mod = load_cli_module()
        manifest = json.loads((self.repo / "factory" / "gpu-probes.json").read_text(
            encoding="utf-8"))
        probe = manifest["probes"][0]
        run_id = "RUN-GPU-TEST"
        run_dir = self.repo / "factory" / "runs" / run_id
        run_dir.mkdir(parents=True)
        ctx = {"runId": run_id, "runDir": str(run_dir), "tier": "gpu"}
        gpu_root = run_dir / "gpu-probes"
        gpu_root.mkdir()
        environment = {"cargo": "cargo", "dxcAvailable": True, "ffxDir": None,
                       "ffxMissing": ["amd_fidelityfx_dx12.dll"], "debugLayer": True,
                       "passEnv": {}}
        write(gpu_root / "environment.json",
              json.dumps({"schema": "factory/gpu-probe-env/1", "mode": "gpu",
                          "probes": ["fixture-probe"], "environment": environment}))
        original = mod.run_process
        self.addCleanup(setattr, mod, "run_process", original)

        validation_ok = (
            "[val-session] begin pid=1 layer=1 gpu_validation=0 info=0\n"
            "[val] first sev=WARNING id=820 count=1 desc=fixture\n"
            "[val-totals] final total=1 unique=1 corruption=0 error=0 "
            "warning=1 info=0 overflow_unique=0\n"
            "[val-session] end pid=1 total=1 unique=1\n"
        )

        def fake_result(rc=0, timed_out=False, validation=validation_ok,
                        dred="[dx12-dred] DRED enabled for this device\n"):
            def fake(cmd, cwd, timeout_sec, out_path, err_path, env=None):
                workspace = Path(env["DX12_WORKSPACE"])
                workspace.mkdir(parents=True, exist_ok=True)
                (workspace / "dll-diag-validation.log").write_text(
                    validation, encoding="utf-8")
                (workspace / "dll-diag.log").write_text(dred, encoding="utf-8")
                out_path.parent.mkdir(parents=True, exist_ok=True)
                out_path.write_text(
                    "running 1 test\ntest fixture_probe ... ok\n"
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                    encoding="utf-8")
                err_path.write_text("", encoding="utf-8")
                return {"exitCode": rc, "timedOut": timed_out, "durationSec": 0.1,
                        "stdoutPath": str(out_path), "stderrPath": str(err_path),
                        "stdoutTail": out_path.read_text(encoding="utf-8"),
                        "stderrTail": ""}
            return fake

        mod.run_process = fake_result()
        result = mod.make_gpu_probe_step(self.repo, probe)(self.repo, ctx)
        self.assertEqual(result["status"], "pass", result)
        self.assertEqual(result["data"]["dred"], "armed")
        self.assertEqual(result["data"]["validation"]["errors"], 0)

        # A dirty validation session fails even when cargo exits 0.
        mod.run_process = fake_result(validation=validation_ok.replace(
            "error=0", "error=1").replace(
            "warning=1", "warning=0").replace(
            "[val] first sev=WARNING id=820 count=1 desc=fixture\n",
            "[val] first sev=ERROR id=543 count=1 desc=fixture\n"))
        dirty = mod.make_gpu_probe_step(self.repo, probe)(self.repo, ctx)
        self.assertEqual(dirty["status"], "fail", dirty)
        self.assertIn("validation", dirty["detail"])

        # No DRED armed line is a failure even if the probe passed.
        mod.run_process = fake_result(dred="[dx12-device] device ready\n")
        no_dred = mod.make_gpu_probe_step(self.repo, probe)(self.repo, ctx)
        self.assertEqual(no_dred["status"], "fail", no_dred)
        self.assertIn("DRED", no_dred["detail"])

        # A timeout is an error, not a test failure.
        mod.run_process = fake_result(rc=-999, timed_out=True)
        timeout = mod.make_gpu_probe_step(self.repo, probe)(self.repo, ctx)
        self.assertEqual(timeout["status"], "error", timeout)
        self.assertIn("timeout", timeout["detail"])

        # A signed-DLL probe is skipped, not failed, when the bundle is absent.
        fsr_probe = dict(probe, requires=["fsr4"])
        skipped = mod.make_gpu_probe_step(self.repo, fsr_probe)(self.repo, ctx)
        self.assertEqual(skipped["status"], "skipped", skipped)
        self.assertIn("FidelityFX", skipped["detail"])

        # A missing debug layer is a skip at probe level and a hard error at build
        # level; it must never look like a CPU-only pass.
        no_layer = dict(environment, debugLayer=False)
        write(gpu_root / "environment.json",
              json.dumps({"schema": "factory/gpu-probe-env/1", "mode": "gpu",
                          "probes": ["fixture-probe"], "environment": no_layer}))
        layer_skip = mod.make_gpu_probe_step(self.repo, probe)(self.repo, ctx)
        self.assertEqual(layer_skip["status"], "skipped", layer_skip)
        self.assertIn("debug layer", layer_skip["detail"])

        # The evidence gate needs at least one executed probe.
        write(run_dir / "run.json", json.dumps({"runId": run_id, "steps": [
            {"id": "gpu.probe.fixture-probe", "status": "pass",
             "data": {"validation": {"sessions": 1, "errors": 0, "corruption": 0,
                                     "warnings": {"820": 1}}, "dred": "armed"}},
        ]}))
        evidence = mod.make_gpu_evidence_step("gpu")(self.repo, ctx)
        self.assertEqual(evidence["status"], "pass", evidence)
        self.assertIn("1/1", evidence["detail"])
        self.assertEqual(evidence["data"]["dredArmed"], 1)

        write(run_dir / "run.json", json.dumps({"runId": run_id, "steps": [
            {"id": "gpu.probe.fixture-probe", "status": "skipped",
             "detail": "D3D12 debug layer unavailable"},
        ]}))
        no_evidence = mod.make_gpu_evidence_step("gpu")(self.repo, ctx)
        self.assertEqual(no_evidence["status"], "fail", no_evidence)
        self.assertIn("no GPU probe passed", no_evidence["detail"])

        write(run_dir / "run.json", json.dumps({"runId": run_id, "steps": []}))
        missing = mod.make_gpu_evidence_step("gpu")(self.repo, ctx)
        self.assertEqual(missing["status"], "fail", missing)
        self.assertIn("missing", missing["detail"])

    def test_validation_policy_scopes_third_party_warnings(self):
        """An allowed warning id stays scoped to the resources it is documented for.

        GPU run RUN-20261214-141420-d69ea3 failed four probes on two warning ids. Id 1008 is
        recorded inside AMD's signed denoiser/radiance-cache DLLs against their own
        `FFX_RESOURCE`/`NRC_Params` buffers, so the committed policy documents it for exactly
        those names; the same id against a resource this renderer names stays a violation. Id
        1328 was our own NRC live path creating buffers in a UAV state D3D12 ignores, so it is
        zero-class and must never be allowed.
        """
        repo_root = CLI.parents[1]
        policy = json.loads((repo_root / "renderer/tools/validation/policy.json").read_text(
            encoding="utf-8"))
        allowed = policy["allowedWarnings"]
        self.assertIn("820", allowed)
        self.assertIn("1008", allowed)
        self.assertEqual(allowed["1008"].get("disposition"), "third-party-provider-internal")
        self.assertTrue(allowed["1008"].get("descContains"))
        self.assertTrue((repo_root / allowed["1008"]["doc"]).exists())
        self.assertIn("1328", policy["zeroClassIds"])
        self.assertNotIn("1328", allowed)

        spec = importlib.util.spec_from_file_location(
            "factory_validation_audit_under_test",
            repo_root / "renderer/tools/validation/audit_log.py")
        audit = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(audit)

        def sink(messages, warning_total):
            body = "".join(f"[t={index + 2}ms] {message}\n"
                           for index, message in enumerate(messages))
            return (
                "[t=1ms] [val-session] begin pid=1 layer=1 gpu_validation=0 info=0\n"
                f"{body}"
                f"[t=9ms] [val-totals] final total={warning_total} unique={len(messages)} "
                f"corruption=0 error=0 warning={warning_total} info=0 overflow_unique=0\n"
                "[t=9ms] [val-session] end pid=1 total=0 unique=0\n"
            )

        def warning(ident, count, description, repeat=False):
            tag = "val-count" if repeat else "val"
            return (f"[{tag}] sev=WARNING id={ident} count={count} "
                    f"desc=ID3D12CommandList::ResourceBarrier: {description}")

        provider_desc = ("Called on the same subresource(s) of Resource(0x000001FE816B3550:"
                         "'{name}') in separate Barrier Descs which is inefficient")
        provider = sink([
            warning(1008, 1, provider_desc.format(name="FFX_RESOURCE")),
            warning(1008, 3, provider_desc.format(name="NRC_Params")),
        ], warning_total=4)
        result = audit.classify_text(provider, policy)
        self.assertEqual(result["classification"], "pass", result["violations"])
        self.assertEqual(result["warnings"], {"1008": 4})

        ours = sink([warning(1008, 1, provider_desc.format(name="dx12-tex#7"))],
                    warning_total=1)
        result = audit.classify_text(ours, policy)
        self.assertEqual(result["classification"], "fail", result)
        self.assertTrue(any("documented only for" in v for v in result["violations"]),
                        result["violations"])

        uav = sink(["[val] first sev=WARNING id=1328 count=1 desc=ID3D12Device::"
                    "CreateCommittedResource: Ignoring InitialState "
                    "D3D12_RESOURCE_STATE_UNORDERED_ACCESS"], warning_total=1)
        result = audit.classify_text(uav, policy)
        self.assertEqual(result["classification"], "fail", result)
        self.assertTrue(any("id=1328" in v for v in result["violations"]),
                        result["violations"])

        # One id can carry many distinct descriptions (id 0 prints one line per live object).
        # Their counts must add up to the totals line instead of reading as unclassified.
        live = sink([f"[val] first sev=WARNING id=0 count=1 desc=Live Object at 0x{addr:08X}, "
                     f"Refcount: 0." for addr in (0x1000, 0x2000, 0x3000)], warning_total=3)
        result = audit.classify_text(live, policy)
        self.assertEqual(result["classification"], "pass", result["violations"])
        self.assertEqual(result["warnings"], {})
        self.assertEqual(result["ignoredWarnings"], {"0": 3})

    def test_gpu_tier_dry_run_acquires_and_releases_the_lease(self):
        """End-to-end tier dry run with a fake cargo process (no GPU touched)."""
        self._make_static_fixture()
        mod = load_cli_module()
        original_run = mod.run_process
        original_pids = mod.process_pids
        original_env = mod.gpu_environment
        self.addCleanup(setattr, mod, "run_process", original_run)
        self.addCleanup(setattr, mod, "process_pids", original_pids)
        self.addCleanup(setattr, mod, "gpu_environment", original_env)
        mod.process_pids = lambda names: []
        mod.gpu_environment = lambda repo: {
            "cargo": "cargo.exe", "dxcExe": None, "dxcDir": None,
            "dxcAvailable": True, "ffxDir": None, "ffxMissing": [],
            "debugLayer": True, "passEnv": {},
        }

        def fake_run(cmd, cwd, timeout_sec, out_path, err_path, env=None):
            out_path.parent.mkdir(parents=True, exist_ok=True)
            err_path.parent.mkdir(parents=True, exist_ok=True)
            if "build" in cmd:
                text = "GPU-PROBES BUILD: PASS\n"
            else:
                workspace = Path(env["DX12_WORKSPACE"])
                workspace.mkdir(parents=True, exist_ok=True)
                (workspace / "dll-diag-validation.log").write_text(
                    "[val-session] begin pid=1 layer=1 gpu_validation=0 info=0\n"
                    "[val] first sev=WARNING id=820 count=1 desc=fixture\n"
                    "[val-totals] final total=1 unique=1 corruption=0 error=0 "
                    "warning=1 info=0 overflow_unique=0\n"
                    "[val-session] end pid=1 total=1 unique=1\n",
                    encoding="utf-8")
                (workspace / "dll-diag.log").write_text(
                    "[dx12-dred] DRED enabled for this device via D3D12GetDebugInterface\n",
                    encoding="utf-8")
                text = ("running 1 test\ntest fixture_probe ... ok\n"
                        "test result: ok. 1 passed; 0 failed; 0 ignored\n")
            out_path.write_text(text, encoding="utf-8")
            err_path.write_text("", encoding="utf-8")
            return {"exitCode": 0, "timedOut": False, "durationSec": 0.05,
                    "stdoutPath": str(out_path), "stderrPath": str(err_path),
                    "stdoutTail": text, "stderrTail": ""}

        mod.run_process = fake_run
        run_id = "RUN-GPU-E2E"
        run_dir = self.repo / "factory" / "runs" / run_id
        (run_dir / "logs").mkdir(parents=True)
        run = {"schema": "factory/run/1", "runId": run_id, "tier": "gpu",
               "caseId": None, "includeGpu": False, "status": "queued",
               "verdict": None, "createdAt": "2026-12-14T00:00:00Z",
               "updatedAt": "2026-12-14T00:00:00Z", "heartbeat": 0,
               "pid": None, "steps": [], "durationSec": 0.0,
               "reportPath": str(run_dir / "report.json"),
               "logPath": str(run_dir / "runner.log")}
        write(run_dir / "run.json", json.dumps(run))

        class Args:
            repo = str(self.repo)
            run_id = "RUN-GPU-E2E"

        rc = mod.run_exec(Args())
        self.assertEqual(rc, 0)
        finished = json.loads((run_dir / "run.json").read_text(encoding="utf-8"))
        report = json.loads((run_dir / "report.json").read_text(encoding="utf-8"))
        self.assertEqual(finished["status"], "pass", finished)
        self.assertEqual(report["verdict"], "pass", report)
        ids = {c["id"]: c["status"] for c in report["checks"]}
        self.assertEqual(ids["gpu.build"], "pass")
        self.assertEqual(ids["gpu.probe.fixture-probe"], "pass")
        self.assertEqual(ids["gpu.evidence"], "pass")
        self.assertIn("gpu", finished.get("lease", {}).get("kind", ""))
        lease_path = Path(subprocess.check_output(
            ["git", "-C", str(self.repo), "rev-parse", "--git-common-dir"],
            text=True).strip())
        if not lease_path.is_absolute():
            lease_path = self.repo / lease_path
        self.assertFalse((lease_path / "factory-lease-gpu.json").exists(),
                         "the dry run must release the GPU lease")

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

    def _make_case_and_run(self, checks, *, verdict="pass", dirty=0, case_id=None,
                           run_id="RUN-TEST", head="a" * 40):
        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "accept-me",
                                  *[arg for c in checks for arg in ("--check", c)])
        self.assertEqual(rc, 0, data)
        cid = data["case"]["id"]
        rc, data, _ = run_factory(self.repo, "case", "update", "--id", cid, "--state", "triaged")
        self.assertEqual(rc, 0, data)
        run_dir = self.repo / "factory" / "runs" / run_id
        run_dir.mkdir(parents=True, exist_ok=True)
        write(run_dir / "report.json", json.dumps({
            "schema": "factory/eval/1", "runId": run_id, "verdict": verdict,
            "caseId": case_id if case_id is not None else cid,
            "provenance": {"git": {"branch": "factory/x", "head": head, "dirty": dirty}},
            "checks": [{"id": c, "status": "pass"} for c in checks],
        }))
        return cid, head

    def test_case_accept_requires_passing_evidence(self):
        case_id, head = self._make_case_and_run(["unit.renderer_tests"])
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id,
                                  "--run", "RUN-TEST", "--candidate", head[:12])
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["case"]["status"], "done")
        self.assertTrue(any(e.get("runId") == "RUN-TEST" for e in data["case"]["evidence"]))
        self.assertTrue(any(e.get("candidate") == head for e in data["case"]["evidence"]))

    def test_accept_rejects_dirty_untied_or_failed_report(self):
        # Dirty checkout: not a clean candidate worktree.
        case_id, _ = self._make_case_and_run(["unit.renderer_tests"], dirty=3,
                                             run_id="RUN-DIRTY")
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id, "--run", "RUN-DIRTY")
        self.assertEqual(rc, 2, data)
        self.assertIn("dirty checkout", data.get("error", ""))
        # Run not tied to the case.
        case_id, head = self._make_case_and_run(["unit.renderer_tests"],
                                                case_id="CASE-9999", run_id="RUN-UNTIED")
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id, "--run", "RUN-UNTIED")
        self.assertEqual(rc, 2, data)
        self.assertIn("not tied", data.get("error", ""))
        # Verdict fail even though the acceptance check line says pass.
        case_id, _ = self._make_case_and_run(["shader.renderer_catalog"], verdict="fail",
                                             run_id="RUN-VERDICT")
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id, "--run", "RUN-VERDICT")
        self.assertEqual(rc, 1, data)
        self.assertIn("verdict is not pass", data.get("error", ""))
        # Failing acceptance check.
        case_id, _ = self._make_case_and_run(["shader.renderer_catalog"], run_id="RUN-CHECK")
        bad_dir = self.repo / "factory" / "runs" / "RUN-CHECK"
        write(bad_dir / "report.json", json.dumps({
            "schema": "factory/eval/1", "runId": "RUN-CHECK", "verdict": "fail",
            "caseId": case_id,
            "provenance": {"git": {"branch": "factory/x", "head": "a" * 40, "dirty": 0}},
            "checks": [{"id": "shader.renderer_catalog", "status": "fail"}],
        }))
        rc, data, _ = run_factory(self.repo, "case", "accept", "--id", case_id, "--run", "RUN-CHECK")
        self.assertEqual(rc, 1, data)

    def test_dispatch_packet_and_claim(self):
        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "dispatch-me",
                                  "--check", "unit.renderer_tests")
        self.assertEqual(rc, 0, data)
        case_id = data["case"]["id"]
        rc, data, _ = run_factory(self.repo, "dispatch", "--case", case_id, "--role", "fixer",
                                  "--owner", "fixer-1")
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["role"], "fixer")
        self.assertEqual(data["case"]["status"], "working")
        self.assertIn("unit", data["brief"])
        self.assertIn("unit.renderer_tests", data["brief"])
        self.assertIn("factory/", data["branch"])
        self.assertIn("worktree", data["commands"])

        rc, data, _ = run_factory(self.repo, "dispatch", "--case", case_id, "--role", "verifier")
        self.assertEqual(rc, 2, data)  # candidate required
        rc, data, _ = run_factory(self.repo, "dispatch", "--case", case_id, "--role", "verifier",
                                  "--candidate", "b" * 40)
        self.assertEqual(rc, 0, data)
        self.assertEqual(data["role"], "verifier")
        self.assertIn("run start --tier unit", data["commands"]["run"])

    def test_case_attach_copies_evidence(self):
        rc, data, _ = run_factory(self.repo, "case", "new", "--title", "attach-me")
        self.assertEqual(rc, 0, data)
        case_id = data["case"]["id"]
        src = self.repo / "factory" / "runs" / "RUN-A" / "capture.wpix"
        write(src, "fake-wpix-bytes")
        rc, data, _ = run_factory(self.repo, "case", "attach", "--id", case_id,
                                  "--file", str(src), "--kind", "pix", "--label", "pix-selftest")
        self.assertEqual(rc, 0, data)
        ev = data["evidence"]
        self.assertEqual(ev["kind"], "pix")
        self.assertEqual(ev["bytes"], len("fake-wpix-bytes"))
        self.assertTrue((self.repo / ev["artifact"]).is_file())
        rc, data, _ = run_factory(self.repo, "case", "show", "--id", case_id)
        self.assertTrue(any(e.get("kind") == "pix" for e in data["case"]["evidence"]))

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


class WindowsPowerShellEnvTest(unittest.TestCase):
    def test_pwsh7_module_roots_are_removed_from_psmodulepath(self):
        cli = load_cli_module()
        mixed = r"C:\Program Files\PowerShell\7\Modules;C:\Windows\system32\WindowsPowerShell\v1.0\Modules"
        with mock.patch.dict(
            cli.os.environ,
            {"PSModulePath": mixed, "ProgramFiles": r"C:\Program Files", "SystemRoot": r"C:\Windows"},
            clear=True,
        ):
            with mock.patch.object(cli.os, "name", "nt"):
                cli.normalize_windows_powershell_env()
                parts = cli.os.environ["PSModulePath"].split(cli.os.pathsep)
        self.assertFalse(any("PowerShell\\7" in part for part in parts), parts)
        self.assertIn(r"C:\Program Files\WindowsPowerShell\Modules", parts)
        self.assertIn(r"C:\Windows\system32\WindowsPowerShell\v1.0\Modules", parts)


class SmokeFpsMedianPowerShellTest(unittest.TestCase):
    """The factory smoke fps median is proven in PowerShell without a client launch."""

    def test_powershell_aggregation_unit_tests(self):
        repo = Path(__file__).resolve().parents[2]
        script = repo / "scripts" / "smoke-fps-lib.tests.ps1"
        self.assertTrue(script.exists(), script)
        powershell = shutil.which("powershell.exe")
        if not powershell:
            self.skipTest("Windows PowerShell is required for the smoke fps aggregation tests")
        proc = subprocess.run(
            [powershell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script)],
            cwd=str(repo), capture_output=True, text=True, timeout=120, errors="replace")
        self.assertEqual(proc.returncode, 0, (proc.stdout or "") + "\n" + (proc.stderr or ""))
        self.assertIn("SMOKE FPS LIB TESTS PASS", proc.stdout)

    def test_smoke_fps_scenario_leaves_measurement_knobs_to_bench(self):
        repo = Path(__file__).resolve().parents[2]
        scenario = json.loads((repo / "bench" / "scenarios" / "smoke-fps.json").read_text(
            encoding="utf-8"))
        row = scenario["scenarios"][0]
        self.assertEqual(row["id"], "smoke")
        # bench_warmup / bench_frames are ignored when the scenario row sets warmup/samples.
        self.assertNotIn("warmup", row)
        self.assertNotIn("samples", row)
        self.assertEqual(scenario["pose"], [20.17, 68.62, -381.82, 45.0])
        self.assertEqual(row["time"], 9000)

    def test_check_fast_dry_run_plans_three_long_launches(self):
        repo = Path(__file__).resolve().parents[2]
        script = repo / "scripts" / "check.ps1"
        powershell = shutil.which("powershell.exe")
        if not powershell:
            self.skipTest("Windows PowerShell is required for the check.ps1 dry-run test")
        proc = subprocess.run(
            [powershell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
             "-Fast", "-DryRun"],
            cwd=str(repo), capture_output=True, text=True, timeout=120, errors="replace")
        out = (proc.stdout or "") + "\n" + (proc.stderr or "")
        self.assertEqual(proc.returncode, 0, out)
        launches = [line for line in (proc.stdout or "").splitlines()
                    if line.startswith("would run:")]
        self.assertEqual(len(launches), 3, out)
        self.assertIn("smoke-fps.json", launches[0])
        for index, command in enumerate(launches, start=1):
            self.assertIn(f"-Tag check-r{index}", command)
            self.assertIn("-WarmupFrames 600", command)
            self.assertIn("-FpsFrames 600", command)
            self.assertIn("-MaxFps 240", command)
            self.assertIn("-NoBuild", command)
        self.assertNotIn("build renderer", out)
        self.assertNotIn("client launched", out)


if __name__ == "__main__":
    unittest.main()
