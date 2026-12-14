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


def export_fn(symbol: str, body: str, ret: str = "jint") -> str:
    """A minimal export body for stub-audit classification tests."""
    return (
        "#[unsafe(no_mangle)]\n"
        f'pub extern "system" fn {symbol}(\n'
        "    mut env: EnvUnowned<'_>,\n"
        "    _class: JClass<'_>,\n"
        f") -> {ret} {{\n"
        f"{body}\n"
        "}\n"
    )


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

    def test_leading_comments_and_attributes_are_preserved(self) -> None:
        method = make_method()
        chunk = (
            "// Binds packed SRV/UAV views and records one Dispatch.\n"
            "#[allow(clippy::too_many_arguments)]\n"
            + implemented_chunk(method)
        )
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
    def test_jni_prefix_derivation_and_escaping(self) -> None:
        self.assertEqual(
            stub_audit.jni_prefix_for_class("com.xgdt.dx12.dx12.Dx12Native"),
            gen_abi.SYMBOL_PREFIX,
        )
        self.assertEqual(
            stub_audit.jni_prefix_for_class("com.example.native_v2.NativeV2"),
            "Java_com_example_native_1v2_NativeV2_",
        )
        with self.assertRaises(ValueError):
            stub_audit.jni_prefix_for_class("not a class")

    def test_second_declaration_class_prefix_is_counted(self) -> None:
        other = stub_audit.jni_prefix_for_class("com.redstonerender.native.NativeV2")
        with tempfile.TemporaryDirectory() as tmp:
            exports = Path(tmp)
            (exports / "w6.rs").write_text(
                export_fn(gen_abi.SYMBOL_PREFIX + "dx12V1", "    crate::bridge::v1()")
                + export_fn(other + "dx12V2", "    env.with_env(|_env| -> JniResult<jint> { Ok(0) })"),
                encoding="utf-8",
            )
            rows = stub_audit.audit(exports, (gen_abi.SYMBOL_PREFIX, other))
            self.assertEqual(
                sorted((name, state) for _, name, state in rows),
                [("dx12V1", "impl"), ("dx12V2", "STUB")],
            )

    def test_unregistered_prefix_is_not_invisible(self) -> None:
        symbol = "Java_com_example_other_Other_dx12Ghost"
        with tempfile.TemporaryDirectory() as tmp:
            exports = Path(tmp)
            (exports / "w6.rs").write_text(
                export_fn(symbol, "    env.with_env(|_env| -> JniResult<jint> { Ok(0) })"),
                encoding="utf-8",
            )
            # The default audit only registers Dx12Native: the symbol must be
            # reported, not skipped because its prefix is unfamiliar.
            rows = stub_audit.audit(exports)
            self.assertEqual(rows, [("w6.rs", symbol, "UNREGISTERED")])

    def test_stub_audit_cli_fails_on_unregistered_prefix(self) -> None:
        symbol = "Java_com_example_other_Other_dx12Ghost"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exports = root / "exports"
            exports.mkdir()
            (exports / "w6.rs").write_text(
                export_fn(symbol, "    env.with_env(|_env| -> JniResult<jint> { Ok(0) })"),
                encoding="utf-8",
            )
            allow = root / "intentional_stubs.txt"
            allow.write_text("# empty\n", encoding="utf-8")
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL_DIR / "stub_audit.py"),
                    "--exports",
                    str(exports),
                    "--allow",
                    str(allow),
                    "--manifest",
                    str(root / "no-manifest.json"),
                    "--json",
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 1, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["prefixes"], [gen_abi.SYMBOL_PREFIX])
            self.assertEqual(
                data["unregistered"], [{"file": "w6.rs", "symbol": symbol}]
            )

    def test_manifest_declaration_classes_extend_the_audit(self) -> None:
        other = "com.redstonerender.native.NativeV2"
        other_prefix = stub_audit.jni_prefix_for_class(other)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exports = root / "exports"
            exports.mkdir()
            (exports / "w6.rs").write_text(
                export_fn(gen_abi.SYMBOL_PREFIX + "dx12V1", "    crate::bridge::v1()")
                + export_fn(other_prefix + "dx12V2", "    crate::bridge::v2()"),
                encoding="utf-8",
            )
            allow = root / "intentional_stubs.txt"
            allow.write_text("# empty\n", encoding="utf-8")
            manifest = root / "abi_manifest.json"
            manifest.write_text(
                json.dumps({
                    "java_class": "com.xgdt.dx12.dx12.Dx12Native",
                    "declaration_classes": [
                        "com.xgdt.dx12.dx12.Dx12Native", other,
                    ],
                }),
                encoding="utf-8",
            )
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL_DIR / "stub_audit.py"),
                    "--exports",
                    str(exports),
                    "--allow",
                    str(allow),
                    "--manifest",
                    str(manifest),
                    "--json",
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["exports"], 2)
            self.assertEqual(data["implemented"], 2)
            self.assertEqual(data["unregistered"], [])
            self.assertEqual(sorted(data["classes"]), sorted([gen_abi.JNI_CLASS, other]))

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

    def test_negative_default_is_a_typed_failure_stub(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            exports = Path(tmp)
            (exports / "w6.rs").write_text(
                export_fn(
                    gen_abi.SYMBOL_PREFIX + "dx12TypedFailure",
                    "    env.with_env(|_env| -> JniResult<jint> { Ok(-1) })",
                )
                + export_fn(
                    gen_abi.SYMBOL_PREFIX + "dx12UnexpectedValue",
                    "    env.with_env(|_env| -> JniResult<jint> { Ok(1) })",
                ),
                encoding="utf-8",
            )
            rows = stub_audit.audit(exports)
            self.assertEqual(
                sorted((name, state) for _, name, state in rows),
                [("dx12TypedFailure", "STUB"), ("dx12UnexpectedValue", "impl")],
            )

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


class AdditionTests(unittest.TestCase):
    """The v2 additions slot and its descriptor-anchor requirement."""

    def _manifest(self, *methods: gen_abi.Method, additions=()) -> dict:
        return {
            "java_class": gen_abi.JNI_CLASS,
            "declaration_classes": [gen_abi.JNI_CLASS],
            "additions": list(additions),
            "methods": [
                {
                    "name": method.name,
                    "semantics": method.semantics,
                    "crate": method.crate,
                    "wave": method.wave,
                    "status": method.status,
                }
                for method in methods
            ],
            "orphans": [],
        }

    def test_additions_slot_is_mandatory(self) -> None:
        with self.assertRaisesRegex(SystemExit, "additions"):
            gen_abi.load_additions({"methods": []})

    def test_addition_parsing(self) -> None:
        self.assertEqual(
            gen_abi.load_additions(
                {"additions": [{"name": "dx12New", "reason": "needed"}]}
            ),
            [{"name": "dx12New", "reason": "needed"}],
        )
        with self.assertRaisesRegex(SystemExit, "object"):
            gen_abi.load_additions({"additions": ["dx12New"]})
        with self.assertRaisesRegex(SystemExit, "without a name"):
            gen_abi.load_additions({"additions": [{"reason": "x"}]})

    def test_addition_requires_a_snapshot_anchor(self) -> None:
        java = {"dx12New": gen_abi.JavaMethod("dx12New", "boolean", [])}
        additions = [{"name": "dx12New", "reason": "needed"}]
        with self.assertRaisesRegex(SystemExit, "descriptor anchor"):
            gen_abi.validate_additions(additions, java, [], {})
        # With the anchor the same declaration is accepted.
        gen_abi.validate_additions(additions, java, [], {"dx12New": "()Z"})

    def test_addition_must_not_be_a_frozen_export(self) -> None:
        java = {"dx12New": gen_abi.JavaMethod("dx12New", "boolean", [])}
        additions = [{"name": "dx12New", "reason": "needed"}]
        with self.assertRaisesRegex(SystemExit, "already a frozen"):
            gen_abi.validate_additions(
                additions, java, [gen_abi.SYMBOL_PREFIX + "dx12New"], {"dx12New": "()Z"}
            )

    def test_addition_requires_a_java_declaration(self) -> None:
        additions = [{"name": "dx12New", "reason": "needed"}]
        with self.assertRaisesRegex(SystemExit, "no Java declaration"):
            gen_abi.validate_additions(additions, {}, [], {"dx12New": "()Z"})

    def test_addition_requires_a_reason(self) -> None:
        java = {"dx12New": gen_abi.JavaMethod("dx12New", "boolean", [])}
        with self.assertRaisesRegex(SystemExit, "no reason"):
            gen_abi.validate_additions(
                [{"name": "dx12New", "reason": ""}], java, [], {"dx12New": "()Z"}
            )

    def test_addition_name_must_not_need_jni_escaping(self) -> None:
        java = {"dx12_new": gen_abi.JavaMethod("dx12_new", "boolean", [])}
        with self.assertRaisesRegex(SystemExit, "_1"):
            gen_abi.validate_additions(
                [{"name": "dx12_new", "reason": "needed"}], java, [], {"dx12_new": "()Z"}
            )

    def test_addition_counts_as_an_export_not_an_orphan(self) -> None:
        alpha = make_method("dx12Alpha")
        new = make_method("dx12V2New")
        java = {"dx12Alpha": alpha.java, "dx12V2New": new.java}
        snapshot = {"dx12Alpha": "()Z", "dx12V2New": "()Z"}
        additions = [{"name": "dx12V2New", "reason": "needed"}]
        gen_abi.validate_additions(additions, java, [gen_abi.SYMBOL_PREFIX + "dx12Alpha"], snapshot)
        methods = gen_abi.build_methods(
            self._manifest(alpha, new, additions=additions),
            java,
            {},
            [gen_abi.SYMBOL_PREFIX + "dx12Alpha"],
            additions,
        )
        self.assertEqual([method.name for method in methods], ["dx12Alpha", "dx12V2New"])
        self.assertEqual([method.name for method in methods if method.java is None], [])

    def test_addition_must_be_implemented(self) -> None:
        addition = make_method("dx12V2New", status="stub")
        with self.assertRaisesRegex(SystemExit, "must be implemented"):
            gen_abi.validate_addition_status(
                [{"name": "dx12V2New", "reason": "needed"}],
                [addition],
                {"dx12V2New": "still a stub"},
            )

    def test_doc_reports_v2_mode_and_the_addition(self) -> None:
        alpha = make_method("dx12Alpha")
        new = make_method("dx12V2New")
        methods = [alpha, new]
        statuses = {method.name: "implemented" for method in methods}
        doc = gen_abi.render_doc(
            methods,
            [gen_abi.SYMBOL_PREFIX + "dx12Alpha"],
            [],
            {},
            statuses,
            {},
            [{"name": "dx12V2New", "reason": "needed for the v2 probe"}],
        )
        self.assertIn("ABI contract mode: **v2**", doc)
        self.assertIn("dx12V2New", doc)
        self.assertIn("needed for the v2 probe", doc)

    def test_check_fails_on_unsnapshotted_addition(self) -> None:
        java_path = (
            REPO_ROOT / "java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        )
        java = java_path.read_text(encoding="utf-8").replace(
            "public static native boolean dx12AcquireSurface(long surface);",
            "public static native boolean dx12AcquireSurface(long surface);\n"
            "    public static native boolean dx12V2Probe(long ctx);",
        )
        manifest = json.loads(
            (TOOL_DIR / "abi_manifest.json").read_text(encoding="utf-8")
        )
        # Append to the repository's declared v2 additions: replacing the list would drop
        # `dx12DrawIndexedBatch` from the contract and fail earlier with a different error.
        manifest["additions"].append(
            {"name": "dx12V2Probe", "reason": "unsnapshotted test addition"}
        )
        manifest["methods"].append({
            "name": "dx12V2Probe",
            "semantics": "test addition",
            "crate": "redstone-gpu",
            "wave": "W6",
            "status": "implemented",
        })
        with tempfile.TemporaryDirectory() as tmp:
            bad_java = Path(tmp) / "Dx12Native.java"
            bad_java.write_text(java, encoding="utf-8")
            bad_manifest = Path(tmp) / "abi_manifest.json"
            bad_manifest.write_text(json.dumps(manifest), encoding="utf-8")
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL_DIR / "gen_abi.py"),
                    "--check",
                    "--java",
                    str(bad_java),
                    "--manifest",
                    str(bad_manifest),
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("snapshot missing Java declaration", proc.stderr)
        self.assertIn("dx12V2Probe", proc.stderr)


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
        self.assertIn("implemented=141", proc.stdout)
        self.assertIn("stubs=59", proc.stdout)
        self.assertIn("cpp_sigs=197", proc.stdout)
        self.assertIn("cpp_sig_exceptions=1", proc.stdout)
        self.assertIn("additions=1", proc.stdout)
        self.assertIn("names=dx12DrawIndexedBatch", proc.stdout)
        self.assertIn("mode=v2", proc.stdout)
        self.assertIn("doc=fresh", proc.stdout)

    def test_contract_json_report(self) -> None:
        proc = self._run("--check", "--json")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads(proc.stdout)
        self.assertEqual(report["javaNatives"], 198)
        self.assertEqual(report["frozenExports"], 199)
        self.assertEqual(report["orphans"], 2)
        self.assertEqual(report["signatures"], 198)
        self.assertEqual(report["snapshot"], 198)
        self.assertEqual(report["cppSigs"], 197)
        self.assertEqual(report["cppSigExceptions"], ["dx12AsyncSendCommandsReady"])
        self.assertEqual(report["cppSigUnlisted"], 0)
        self.assertEqual(report["cppSigStale"], 0)
        self.assertEqual(report["additions"], ["dx12DrawIndexedBatch"])
        self.assertEqual(report["additionsMode"], "v2")
        self.assertEqual(report["doc"], "fresh")
        self.assertEqual(report["regen"], "safe")

    def test_regeneration_is_safe(self) -> None:
        proc = self._run("--check-regen")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("preserve_implemented=141", proc.stdout)
        self.assertIn("refresh_stubs=59", proc.stdout)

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
            (200, 141, 59, []),
        )
        self.assertEqual(data["unregistered"], [])
        self.assertEqual(data["classes"], [gen_abi.JNI_CLASS])
        self.assertEqual(data["prefixes"], [gen_abi.SYMBOL_PREFIX])

    def test_source_statuses_rejects_an_unregistered_prefix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp),
                {
                    "w6.rs": export_fn(
                        "Java_com_example_other_Other_dx12Ghost",
                        "    crate::bridge::ghost()",
                    )
                },
            )
            with self.assertRaisesRegex(SystemExit, "no registered JNI class prefix"):
                gen_abi.source_statuses(native_src)

    def test_source_statuses_counts_a_declared_second_class(self) -> None:
        other = stub_audit.jni_prefix_for_class("com.redstonerender.native.NativeV2")
        with tempfile.TemporaryDirectory() as tmp:
            native_src = write_exports(
                Path(tmp),
                {
                    "w6.rs": export_fn(
                        gen_abi.SYMBOL_PREFIX + "dx12Alpha",
                        "    crate::bridge::alpha()",
                    )
                    + export_fn(
                        other + "dx12V2New",
                        "    crate::bridge::v2_new()",
                    )
                },
            )
            statuses = gen_abi.source_statuses(
                native_src, (gen_abi.SYMBOL_PREFIX, other)
            )
            self.assertEqual(
                statuses, {"dx12Alpha": "implemented", "dx12V2New": "implemented"}
            )


if __name__ == "__main__":
    unittest.main()
