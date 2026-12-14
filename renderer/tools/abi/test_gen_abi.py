#!/usr/bin/env python3
"""Tests for the ABI inventory generator and its regeneration guards.

Run with:
    python -m unittest discover -s renderer/tools/abi -p "test_*.py"
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parents[2]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))

import gen_abi
import stub_audit


def make_method(
    name: str = "dx12TestExport",
    *,
    status: str = "implemented",
    wave: str = "W2",
    ret: str = "boolean",
    params: tuple[tuple[str, str], ...] = (("long", "ctx"),),
) -> gen_abi.Method:
    java = gen_abi.JavaMethod(name, ret, list(params))
    return gen_abi.Method(
        name=name,
        java=java,
        cpp=None,
        semantics="test export",
        crate="redstone-gpu",
        wave=wave,
        status=status,
    )


def implemented_chunk(method: gen_abi.Method) -> str:
    """A wired body with the canonical generated signature."""
    stub = gen_abi.render_stub(method)
    head = stub.split("{", 1)[0]
    return (
        head
        + "{\n"
        + "    env.with_env(|_env| -> JniResult<jboolean> { "
        + "Ok(crate::bridge::fake_export()) })\n"
        + "        .resolve::<ThrowRuntimeExAndDefault>()\n"
        + "}"
    )


def write_exports(root: Path, files: dict[str, str]) -> Path:
    exports = root / "exports"
    exports.mkdir(parents=True)
    for name, text in files.items():
        (exports / name).write_text(text, encoding="utf-8")
    return root


class PlanTests(unittest.TestCase):
    def test_preserves_implemented_body_verbatim(self) -> None:
        method = make_method()
        chunk = implemented_chunk(method)
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w2.rs": "//! test\n\nuse super::*;\n\n" + chunk + "\n"}
            )
            plan = gen_abi.plan_export_files(
                [method], native_src, {method.name: "implemented"}
            )
            self.assertEqual(plan.preserved_implemented, 1)
            self.assertIn(chunk, plan.contents["w2.rs"])
            self.assertEqual(plan.changed_files, [])

    def test_refreshes_a_canonical_stub(self) -> None:
        method = make_method(status="stub", ret="void", params=())
        stub = gen_abi.render_stub(method)
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w2.rs": "//! test\n\nuse super::*;\n\n" + stub + "\n"}
            )
            plan = gen_abi.plan_export_files([method], native_src, {method.name: "stub"})
            self.assertEqual(plan.refreshed_stubs, 1)
            self.assertIn(stub, plan.contents["w2.rs"])
            self.assertEqual(plan.changed_files, [])

    def test_status_stub_on_a_wired_body_is_a_hard_error(self) -> None:
        method = make_method(status="stub")
        chunk = implemented_chunk(method)
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w2.rs": "//! test\n\nuse super::*;\n\n" + chunk + "\n"}
            )
            with self.assertRaisesRegex(gen_abi.ExportPlanningError, "manifest status"):
                gen_abi.plan_export_files(
                    [method], native_src, {method.name: "implemented"}
                )

    def test_implemented_status_on_a_bare_stub_is_a_hard_error(self) -> None:
        method = make_method(status="implemented")
        stub = gen_abi.render_stub(method)
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w2.rs": "//! test\n\nuse super::*;\n\n" + stub + "\n"}
            )
            with self.assertRaisesRegex(gen_abi.ExportPlanningError, "bare stub"):
                gen_abi.plan_export_files([method], native_src, {method.name: "stub"})

    def test_signature_drift_is_a_hard_error(self) -> None:
        method = make_method()
        # Same name/symbol, wrong JNI parameter type: cannot safely regenerate.
        chunk = implemented_chunk(method).replace("_ctx: jlong", "_ctx: jint")
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w2.rs": "//! test\n\nuse super::*;\n\n" + chunk + "\n"}
            )
            with self.assertRaisesRegex(gen_abi.ExportPlanningError, "signature shape"):
                gen_abi.plan_export_files(
                    [method], native_src, {method.name: "implemented"}
                )

    def test_wave_move_is_a_hard_error(self) -> None:
        method = make_method(wave="W2")
        chunk = implemented_chunk(method)
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp), {"w3.rs": "//! test\n\nuse super::*;\n\n" + chunk + "\n"}
            )
            with self.assertRaisesRegex(gen_abi.ExportPlanningError, "manifest wave"):
                gen_abi.plan_export_files(
                    [method], native_src, {method.name: "implemented"}
                )


class AuditTests(unittest.TestCase):
    def test_comment_mention_of_crate_does_not_hide_a_stub(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            exports = Path(tmp)
            (exports / "w2.rs").write_text(
                "// Starts with a comment mentioning crate::bridge::fake\n"
                '#[unsafe(no_mangle)]\n'
                'pub extern "system" fn '
                + gen_abi.SYMBOL_PREFIX
                + "dx12Test(\n"
                "    mut env: EnvUnowned<'_>,\n"
                "    _class: JClass<'_>,\n"
                ") -> jint {\n"
                "    // crate::bridge::fake() is only a comment\n"
                "    env.with_env(|_env| -> JniResult<jint> { Ok(0) })\n"
                "        .resolve::<ThrowRuntimeExAndDefault>()\n"
                "}\n",
                encoding="utf-8",
            )
            rows = stub_audit.audit(exports)
            self.assertEqual(rows, [("w2.rs", "dx12Test", "STUB")])

    def test_allowlist_parser(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "allow.txt"
            path.write_text(
                "# comment\ndx12A # reason a\n\ndx12B # reason b\n", encoding="utf-8"
            )
            self.assertEqual(
                stub_audit.load_allowlist(path),
                {"dx12A": "reason a", "dx12B": "reason b"},
            )


class SignatureTests(unittest.TestCase):
    def test_render_and_parse_roundtrip(self) -> None:
        java = {"dx12AcquireSurface": gen_abi.JavaMethod("dx12AcquireSurface", "boolean", [("long", "surface")])}
        dump = gen_abi.render_signature_dump(java)
        self.assertIn("descriptor: (J)Z", dump)
        self.assertEqual(gen_abi.parse_signature_dump(dump), {"dx12AcquireSurface": "(J)Z"})

    def test_parse_javap_style_dump(self) -> None:
        javap = "\n".join(
            [
                "Compiled from \"Dx12Native.java\"",
                "public final class com.xgdt.dx12.dx12.Dx12Native {",
                "  public static native java.lang.String dx12CreateDevice();",
                "    descriptor: ()Ljava/lang/String;",
                "  public static native boolean dx12AcquireSurface(long);",
                "    descriptor: (J)Z",
                "}",
            ]
        )
        self.assertEqual(
            gen_abi.parse_signature_dump(javap),
            {"dx12CreateDevice": "()Ljava/lang/String;", "dx12AcquireSurface": "(J)Z"},
        )

    def test_descriptor_change_fails_snapshot_gate(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "java-signatures.txt"
            path.write_text(
                gen_abi.render_signature_dump(
                    {
                        "dx12AcquireSurface": gen_abi.JavaMethod(
                            "dx12AcquireSurface", "boolean", [("long", "surface")]
                        )
                    }
                ),
                encoding="utf-8",
            )
            gen_abi.validate_signatures(
                {
                    "dx12AcquireSurface": gen_abi.JavaMethod(
                        "dx12AcquireSurface", "boolean", [("long", "surface")]
                    )
                },
                path,
            )
            with self.assertRaisesRegex(SystemExit, "signature drift"):
                gen_abi.validate_signatures(
                    {
                        "dx12AcquireSurface": gen_abi.JavaMethod(
                            "dx12AcquireSurface", "boolean", [("int", "surface")]
                        )
                    },
                    path,
                )

    def test_reads_powershell_utf16_javap_dump(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "javap.txt"
            path.write_bytes(
                "public static native boolean dx12AcquireSurface(long);\r\n"
                "  descriptor: (J)Z\r\n".encode("utf-16")
            )
            self.assertEqual(
                gen_abi.parse_signature_dump(gen_abi.read_text_auto(path)),
                {"dx12AcquireSurface": "(J)Z"},
            )

    def test_cpp_java_signature_gate_and_exception(self) -> None:
        java = {"dx12Test": gen_abi.JavaMethod("dx12Test", "boolean", [])}
        cpp = {"dx12Test": gen_abi.CppExport("dx12Test", "void", [])}
        with self.assertRaisesRegex(SystemExit, "C\\+\\+/Java signature drift"):
            gen_abi.validate_cpp_signatures(java, cpp, {})
        self.assertEqual(
            gen_abi.validate_cpp_signatures(
                java, cpp, {"dx12Test": "known Java wins"}
            ),
            1,
        )
        with self.assertRaisesRegex(SystemExit, "stale"):
            gen_abi.validate_cpp_signatures(
                java, cpp, {"dx12Other": "stale"}
            )

    def test_repository_cpp_java_signatures_match(self) -> None:
        java = gen_abi.parse_java(
            REPO_ROOT
            / "java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        )
        cpp = gen_abi.parse_cpp_bridges(
            sorted((REPO_ROOT / "native/src").glob("jni_bridge*.cpp"))
        )
        exceptions = gen_abi.load_reason_list(
            TOOL_DIR / "data" / "cpp-java-signature-exceptions.txt",
            "C++/Java signature exceptions",
        )
        self.assertEqual(gen_abi.validate_cpp_signatures(java, cpp, exceptions), 197)
        self.assertEqual(set(exceptions), {"dx12AsyncSendCommandsReady"})


class RepositoryGateTests(unittest.TestCase):
    """Integration gates against the checked-in tree."""

    def _run(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(TOOL_DIR / "gen_abi.py"), *args],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
        )

    def test_contract_status_and_doc_gate(self) -> None:
        proc = self._run("--check")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("implemented=182", proc.stdout)
        self.assertIn("stubs=17", proc.stdout)
        self.assertIn("cpp_sigs=197", proc.stdout)
        self.assertIn("cpp_sig_exceptions=1", proc.stdout)
        self.assertIn("doc=fresh", proc.stdout)

    def test_regeneration_is_safe(self) -> None:
        proc = self._run("--check-regen")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("preserve_implemented=182", proc.stdout)
        self.assertIn("refresh_stubs=17", proc.stdout)

    def test_check_catches_manifest_status_drift(self) -> None:
        manifest = json.loads(
            (TOOL_DIR / "abi_manifest.json").read_text(encoding="utf-8")
        )
        for entry in manifest["methods"]:
            if entry["name"] == "dx12AcquireSurface":
                entry["status"] = "stub"  # source says implemented
                break
        with tempfile.TemporaryDirectory() as tmp:
            bad_manifest = Path(tmp) / "abi_manifest.json"
            bad_manifest.write_text(json.dumps(manifest), encoding="utf-8")
            proc = self._run("--check", "--manifest", str(bad_manifest))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("implementation-status drift", proc.stderr)
        self.assertIn("dx12AcquireSurface", proc.stderr)

    def test_check_catches_stale_doc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            stale_doc = Path(tmp) / "ABI.md"
            stale_doc.write_text("# stale\n", encoding="utf-8")
            proc = self._run("--check", "--doc", str(stale_doc))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("ABI doc is stale", proc.stderr)

    def test_check_catches_java_descriptor_drift(self) -> None:
        java = (REPO_ROOT / "java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java").read_text(
            encoding="utf-8"
        )
        java = java.replace(
            "public static native boolean dx12AcquireSurface(long surface);",
            "public static native boolean dx12AcquireSurface(int surface);",
        )
        with tempfile.TemporaryDirectory() as tmp:
            bad_java = Path(tmp) / "Dx12Native.java"
            bad_java.write_text(java, encoding="utf-8")
            proc = self._run("--check", "--java", str(bad_java))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("ABI signature drift", proc.stderr)
        self.assertIn("dx12AcquireSurface", proc.stderr)

    def test_verify_javap_accepts_the_snapshot(self) -> None:
        proc = self._run(
            "--verify-javap", str(TOOL_DIR / "data" / "java-signatures.txt")
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("javap OK", proc.stdout)

    def test_build_scripts_do_not_regenerate_exports(self) -> None:
        """A build may run a read-only gate, but must never invoke default regeneration."""
        write_safe = ("--check", "--check-regen", "--verify-dll", "--verify-javap", "--doc-only")
        offenders: list[str] = []
        for path in sorted((REPO_ROOT / "scripts").glob("*.ps1")) + sorted(
            (REPO_ROOT / "renderer").rglob("build.rs")
        ):
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
                if "gen_abi.py" in line and not any(flag in line for flag in write_safe):
                    offenders.append(f"{path.relative_to(REPO_ROOT)}: {line.strip()}")
        self.assertEqual(offenders, [], "\n".join(offenders))

    def test_stub_audit_gate(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(TOOL_DIR / "stub_audit.py"), "--json"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        self.assertEqual(
            (data["exports"], data["implemented"], data["stubs"], data["unaccounted"]),
            (199, 182, 17, []),
        )


if __name__ == "__main__":
    unittest.main()
