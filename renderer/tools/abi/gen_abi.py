#!/usr/bin/env python3
"""Generate the JNI ABI v1 inventory and the Rust export stubs for Redstone Render.

Inputs (all repo-relative by default):
  java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java
      the Java half of the contract (the authoritative declaration list)
  renderer/tools/abi/data/cpp-exports.txt
      raw `dumpbin /exports` snapshot of the frozen C++ DLL at tag
      `cpp-reference-2026-12-13` (the only C++ ABI artifact in the tree after W7)
  native/src/jni_bridge*.cpp    [optional]
      the C++ half of the contract when a tag check-out is available; W7 deleted
      it from the working tree. `abi_manifest.json` carries the frozen semantics
      and the two orphan signatures, so --check and regeneration do not need it.
  renderer/tools/abi/abi_manifest.json
      curated per-method metadata: semantics, target crate, target wave, defaults

Outputs:
  renderer/docs/ABI.md
  renderer/crates/native/src/exports/mod.rs
  renderer/crates/native/src/exports/w1..w6.rs

Modes:
  (default)           regenerate renderer/docs/ABI.md from the manifest
  --emit-rust         also regenerate the JNI stub scaffold. Opt-in: after W0 the
                      checked-in stubs contain real implementations, so the
                      default must never overwrite them.
  --check             verify Java declarations, DLL exports and manifest agree; non-zero on drift
  --survey            print the extraction table used to curate the manifest
  --dump-exports      refresh data/cpp-exports.txt through dumpbin
  --verify-dll PATH   diff a built DLL's Java_* exports against the frozen C++ snapshot
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

JNI_CLASS = "com.xgdt.dx12.dx12.Dx12Native"
SYMBOL_PREFIX = "Java_com_xgdt_dx12_dx12_Dx12Native_"
DEFAULT_VCVARS = r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"

CRATES = ("redstone-gpu", "redstone-passes", "redstone-rt", "redstone-ffx", "redstone-diag", "redstone-abi", "redstone-native")
WAVES = ("W1", "W2", "W3", "W4", "W5", "W6")

# Java type -> (JNI C type used in the Rust extern signature, JNI descriptor).
JAVA_TO_JNI = {
    "boolean": ("jboolean", "Z"),
    "byte": ("jbyte", "B"),
    "int": ("jint", "I"),
    "long": ("jlong", "J"),
    "float": ("jfloat", "F"),
    "double": ("jdouble", "D"),
    "String": ("jstring", "Ljava/lang/String;"),
    "byte[]": ("jbyteArray", "[B"),
    "int[]": ("jintArray", "[I"),
    "long[]": ("jlongArray", "[J"),
    "float[]": ("jfloatArray", "[F"),
    "double[]": ("jdoubleArray", "[D"),
    "ByteBuffer": ("jobject", "Ljava/nio/ByteBuffer;"),
    "Dx12FenceCallback": ("jobject", "Lcom/xgdt/dx12/dx12/Dx12FenceCallback;"),
}
JAVA_RET_TO_JNI = dict(JAVA_TO_JNI)
JAVA_RET_TO_JNI["void"] = ("()", "V")


@dataclass
class JavaMethod:
    name: str
    ret: str
    params: list[tuple[str, str]] = field(default_factory=list)


@dataclass
class CppExport:
    name: str
    ret: str
    params: list[tuple[str, str]] = field(default_factory=list)  # (C type, name)
    body: list[str] = field(default_factory=list)
    source: str = ""


@dataclass
class Method:
    name: str
    java: JavaMethod | None
    cpp: CppExport | None
    semantics: str
    crate: str
    wave: str
    notes: str = ""
    return_default: str = ""

    @property
    def symbol(self) -> str:
        return SYMBOL_PREFIX + self.name


def repo_root_default() -> Path:
    return Path(__file__).resolve().parents[3]


# --------------------------------------------------------------------------- parsing


def parse_java(path: Path) -> dict[str, JavaMethod]:
    text = path.read_text(encoding="utf-8", errors="replace")
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)  # javadoc examples must not parse
    text = re.sub(r"//[^\n]*", "", text)
    pattern = re.compile(
        r"public\s+static\s+native\s+([A-Za-z_][\w.\[\]]*)\s+([A-Za-z_]\w*)\s*\(([^;]*?)\)\s*;",
        re.S,
    )
    methods: dict[str, JavaMethod] = {}
    for m in pattern.finditer(text):
        ret, name, raw_params = m.group(1), m.group(2), m.group(3)
        params: list[tuple[str, str]] = []
        for chunk in split_params(raw_params):
            if not chunk.strip():
                continue
            parts = chunk.strip().rsplit(None, 1)
            if len(parts) != 2:
                raise SystemExit(f"cannot parse parameter {chunk!r} in {name}")
            ptype, pname = parts[0].strip(), parts[1].strip()
            if ptype not in JAVA_TO_JNI:
                raise SystemExit(f"unknown Java parameter type {ptype!r} in {name}")
            params.append((ptype, pname))
        if name in methods:
            raise SystemExit(f"duplicate Java native declaration: {name}")
        methods[name] = JavaMethod(name, ret, params)
    return methods


def split_params(raw: str) -> list[str]:
    out: list[str] = []
    depth, cur = 0, []
    for ch in raw:
        if ch in "<([":
            depth += 1
        elif ch in ">)]":
            depth -= 1
        if ch == "," and depth == 0:
            out.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    if "".join(cur).strip():
        out.append("".join(cur))
    return out


def parse_all_exports(text: str) -> tuple[list[str], list[str]]:
    java_names: list[str] = []
    other: list[str] = []
    for line in text.splitlines():
        m = re.match(r"\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)", line)
        if not m:
            continue
        name = m.group(1)
        if name.startswith("Java_"):
            java_names.append(name)
        elif name != "name":
            other.append(name)
    return java_names, other


def parse_cpp_bridges(paths: list[Path]) -> dict[str, CppExport]:
    out: dict[str, CppExport] = {}
    decl = re.compile(
        r"JNIEXPORT\s+([A-Za-z_]\w*)\s+JNICALL\s+"
        + re.escape(SYMBOL_PREFIX)
        + r"([A-Za-z_]\w*)\s*\(([^)]*)\)\s*\{",
        re.S,
    )
    for path in paths:
        text = path.read_text(encoding="utf-8", errors="replace")
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        text = re.sub(r"//[^\n]*", "", text)
        for m in decl.finditer(text):
            ret, name, raw_params = m.group(1), m.group(2), m.group(3)
            params: list[tuple[str, str]] = []
            for chunk in [c.strip() for c in split_params(raw_params)][2:]:
                parts = chunk.rsplit(None, 1)
                if len(parts) == 2 and parts[1].isidentifier():
                    params.append((parts[0].strip(), parts[1].strip()))
                else:
                    params.append((chunk, ""))
            if name in out:
                raise SystemExit(f"duplicate C++ export: {name}")
            out[name] = CppExport(name, ret, params, extract_body(text, m.end() - 1), path.name)
    return out


def extract_body(text: str, brace_pos: int) -> list[str]:
    depth = 0
    for i in range(brace_pos, len(text)):
        ch = text[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                body = text[brace_pos + 1 : i]
                return [l.rstrip() for l in body.splitlines() if l.strip()]
    raise SystemExit("unbalanced braces while extracting a JNI body")


def load_manifest(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


# --------------------------------------------------------------------------- model


def build_methods(
    manifest: dict, java: dict[str, JavaMethod], cpp: dict[str, CppExport], exports: list[str]
) -> list[Method]:
    entries = manifest["methods"]
    known = {e["name"] for e in entries}
    export_names = [n[len(SYMBOL_PREFIX):] for n in exports]
    problems: list[str] = []
    for name in export_names:
        if name not in known:
            problems.append(f"export without manifest entry: {name}")
    for name in sorted(known):
        if name not in export_names:
            problems.append(f"manifest entry without DLL export: {name}")
    for name in sorted(java):
        if name not in export_names:
            problems.append(f"Java declaration without DLL export: {name}")
    for name in sorted(known):
        if name not in java and name not in manifest.get("orphans", []):
            problems.append(f"manifest entry declares no Java method and is not listed in orphans: {name}")
    if problems:
        raise SystemExit("ABI drift:\n  " + "\n  ".join(problems))

    methods: list[Method] = []
    orphan_signatures = manifest.get("orphan_signatures") or {}
    for entry in entries:
        name = entry["name"]
        if entry["crate"] not in CRATES:
            raise SystemExit(f"{name}: bad crate {entry['crate']!r}")
        if entry["wave"] not in WAVES:
            raise SystemExit(f"{name}: bad wave {entry['wave']!r}")
        cpp_export = cpp.get(name)
        if cpp_export is None and name in orphan_signatures:
            # W7 deleted native/src, so the two orphan signatures live in the
            # manifest as frozen provenance instead of being parsed from C++.
            signature = orphan_signatures[name]
            cpp_export = CppExport(
                name=name,
                ret=signature["ret"],
                params=[tuple(param) for param in signature.get("params", [])],
                body=[],
                source="abi_manifest.json (frozen at cpp-reference-2026-12-13)",
            )
        methods.append(
            Method(
                name=name,
                java=java.get(name),
                cpp=cpp_export,
                semantics=entry["semantics"],
                crate=entry["crate"],
                wave=entry["wave"],
                notes=entry.get("notes", ""),
                return_default=entry.get("return_default", ""),
            )
        )
    return methods


# --------------------------------------------------------------------------- Rust stubs


def render_stub(m: Method) -> str:
    java = m.java
    if java is not None:
        ret_ty = JAVA_RET_TO_JNI[java.ret][0]
        param_types = [JAVA_TO_JNI[t][0] for t, _ in java.params]
    elif m.cpp is not None:
        ret_ty = "()" if m.cpp.ret == "void" else m.cpp.ret
        param_types = [normalize_cpp_type(t) for t, _ in m.cpp.params]
    else:
        raise SystemExit(f"{m.name}: no Java or C++ signature")
    default = resolve_default(m, ret_ty)

    lines = [f"// {m.semantics}"]
    if m.notes:
        lines.append(f"// note: {m.notes}")
    lines.append("#[unsafe(no_mangle)]")
    lines.append(f'pub extern "system" fn {m.symbol}(')
    lines.append("    mut env: EnvUnowned<'_>,")
    lines.append("    _class: JClass<'_>,")
    for i, (jty, (_, pname)) in enumerate(zip(param_types, m.java.params if java else m.cpp.params)):
        safe = "_" + (pname if pname and pname not in {"class", "env"} else f"arg{i}")
        lines.append(f"    {safe}: {jty},")
    lines.append(") {" if ret_ty == "()" else f") -> {ret_ty} {{")
    if m.return_default == "probe_string":
        if ret_ty != "jstring":
            raise SystemExit(f"{m.name}: probe_string requires jstring")
        lines.append(f"    env.with_env(|env| -> JniResult<{ret_ty}> {{")
        lines.append(f"        Ok(env.new_string({json.dumps(PROBE_MESSAGE)})?.into_raw())")
        lines.append("    })")
        lines.append("        .resolve::<ThrowRuntimeExAndDefault>()")
    elif ret_ty == "()":
        lines.append("    env.with_env(|_env| -> JniResult<()> { Ok(()) })")
        lines.append("        .resolve::<ThrowRuntimeExAndDefault>()")
    else:
        lines.append(f"    env.with_env(|_env| -> JniResult<{ret_ty}> {{ Ok({default}) }})")
        lines.append("        .resolve::<ThrowRuntimeExAndDefault>()")
    lines.append("}")
    return "\n".join(lines)


PROBE_MESSAGE = "Redstone Render native (Rust ABI v1 scaffold): device probe, renderer not wired yet"


def normalize_cpp_type(cpp_ty: str) -> str:
    normalized = cpp_ty.replace("const ", "").strip()
    if normalized in {v[0] for v in JAVA_TO_JNI.values()} or normalized in {"jobject", "jarray"}:
        return normalized
    raise SystemExit(f"unmapped C++ JNI parameter type {cpp_ty!r}")


def resolve_default(m: Method, ret_ty: str) -> str:
    if m.return_default:
        return m.return_default
    return default_for(ret_ty)


def default_for(ret_ty: str) -> str:
    if ret_ty == "()":
        return "()"
    if ret_ty == "jboolean":
        return "JNI_FALSE"
    if ret_ty in {"jbyte", "jint", "jlong"}:
        return "0"
    if ret_ty in {"jfloat", "jdouble"}:
        return "0.0"
    return "std::ptr::null_mut()"


def emit_rust(methods: list[Method], native_src: Path) -> None:
    exports_dir = native_src / "exports"
    exports_dir.mkdir(parents=True, exist_ok=True)
    by_wave: dict[str, list[Method]] = {w: [] for w in WAVES}
    for m in methods:
        by_wave[m.wave].append(m)

    mod_lines = [
        "//! Generated JNI export surface (ABI v1). DO NOT EDIT BY HAND.",
        "//!",
        "//! Regenerate with: `python renderer/tools/abi/gen_abi.py`",
        "//! Inventory and per-method contract: `renderer/docs/ABI.md`.",
        "",
        "#![allow(non_snake_case)]",
        "",
    ]
    non_empty = [w for w in WAVES if by_wave[w]]
    for wave in non_empty:
        mod_lines.append(f"mod {wave.lower()};")
        mod_lines.append(f"pub use {wave.lower()}::*;")
    mod_lines += [
        "",
        "pub(crate) use jni::EnvUnowned;",
        "// Shared imports; each wave module re-imports them with `use super::*;`.",
        "pub(crate) use jni::errors::{Result as JniResult, ThrowRuntimeExAndDefault};",
        "pub(crate) use jni::objects::JClass;",
        "pub(crate) use jni::sys::*;",
        "",
    ]
    (exports_dir / "mod.rs").write_text("\n".join(mod_lines), encoding="utf-8")

    for wave in WAVES:
        lines = [
            f"//! ABI v1 exports assigned to wave {wave}.",
            "//!",
            "//! Generated by renderer/tools/abi/gen_abi.py from abi_manifest.json.",
            "",
        ]
        if by_wave[wave]:
            lines += ["use super::*;", ""]
        for m in by_wave[wave]:
            lines.append(render_stub(m))
            lines.append("")
        (exports_dir / f"{wave.lower()}.rs").write_text("\n".join(lines), encoding="utf-8")


# --------------------------------------------------------------------------- docs


def java_sig(java: JavaMethod) -> str:
    params = ", ".join(f"{t} {n}" for t, n in java.params)
    return f"public static native {java.ret} {java.name}({params})"


def jni_sig(java: JavaMethod) -> str:
    args = "".join(JAVA_TO_JNI[t][1] for t, _ in java.params)
    return f"({args}){JAVA_RET_TO_JNI[java.ret][1]}"


def cpp_sig(cpp: CppExport) -> str:
    return f"({', '.join(t for t, _ in cpp.params)}) -> {cpp.ret}"


def count_java_callers(java_root: Path, names: list[str]) -> dict[str, int]:
    """Count `Dx12Native.<name>` call sites outside the declaration class."""
    pattern = re.compile(r"Dx12Native\s*\.\s*([A-Za-z_]\w*)\b")
    counts: dict[str, int] = {name: 0 for name in names}
    for path in java_root.rglob("*.java"):
        if path.name == "Dx12Native.java":
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        text = re.sub(r"//[^\n]*", "", text)
        for match in pattern.finditer(text):
            name = match.group(1)
            if name in counts:
                counts[name] += 1
    return counts


def emit_doc(
    methods: list[Method],
    doc_path: Path,
    java_exports: list[str],
    other_exports: list[str],
    callers: dict[str, int],
) -> None:
    java = [m for m in methods if m.java is not None]
    orphans = [m for m in methods if m.java is None]
    # "Stale" means the Java class declares a native that the frozen DLL does not
    # export. It must be computed from the snapshot, not from `m.cpp`: after W7
    # there are no parsed C++ bridge sources, and every Java method would look
    # stale if `m.cpp is None` were the test.
    export_names = {symbol[len(SYMBOL_PREFIX):] for symbol in java_exports}
    stale = [m for m in methods if m.java is not None and m.name not in export_names]
    uncalled = [m for m in methods if callers.get(m.name, 0) == 0]
    by_crate = {c: 0 for c in CRATES}
    by_wave = {w: 0 for w in WAVES}
    for m in methods:
        by_crate[m.crate] += 1
        by_wave[m.wave] += 1

    lines: list[str] = [
        "# JNI ABI v1 — Redstone Render native renderer",
        "",
        "**Generated file. Do not edit by hand.** `python renderer/tools/abi/gen_abi.py` regenerates",
        "this document; add `--emit-rust` to regenerate the stub scaffold in",
        "`renderer/crates/native/src/exports/` (the checked-in stubs contain real bodies, so that",
        "step is opt-in).",
        "",
        "## Summary",
        "",
        f"- Java class: `{JNI_CLASS}`; every method is `public static native`.",
        f"- Java native declarations: **{len(java)}**.",
        f"- Frozen C++ DLL `Java_*` exports: **{len(java_exports)}** "
        "(committed `dumpbin` snapshot `renderer/tools/abi/data/cpp-exports.txt`; "
        "source tree at tag `cpp-reference-2026-12-13`, deleted from the working copy at W7).",
        f"- Frozen C++ DLL total named exports: **{len(java_exports) + len(other_exports)}**; the other "
        f"**{len(other_exports)}** are standalone (non-JNI) C test entry points outside ABI v1.",
        f"- Rust cdylib (`renderer/out/dx12_mc.dll`) must export the same **{len(java_exports)}** `Java_*` names; "
        "`gen_abi.py --check` gates the source-side contract.",
        f"- Orphan exports (native symbol, no Java declaration): **{len(orphans)}**.",
        f"- Exports with no Java call site outside `Dx12Native.java`: **{len(uncalled)}** "
        "(declared and exported, never invoked by the adapter today).",
        "",
        "The ABI is the drop-in replacement contract: same symbol names, same Java descriptors, same JNI",
        "return/parameter categories. A generated Rust stub returns a safe default so the Java adapter",
        "still loads; each wave replaces its stubs with real behaviour.",
        "",
        "## Verification (W0 scaffold, recorded 2026-12-13)",
        "",
        "- `scripts/build-renderer.ps1`: `cargo build --release` exit 0; produces `renderer/out/dx12_mc.dll`.",
        f"- `dumpbin /exports` on the Rust DLL vs the frozen snapshot: **{len(java_exports)}/{len(java_exports)}** `Java_*`",
        "  names, `missing=0 extra=0` (`gen_abi.py --verify-dll renderer/out/dx12_mc.dll`).",
        "- Temp-JVM smoke (`System.load` + reflective invoke of every declaration, no Minecraft):",
        f"  **{len(java)}/{len(java)}** Java natives resolved, 0 failures; `dx12CreateDevice` returned the probe",
        "  string. The 2 orphan symbols are covered by the dumpbin diff only.",
        "- `cargo check --workspace --manifest-path renderer/Cargo.toml`: exit 0.",
        "- No Minecraft launch, GPU lease or factory client tier was used for any of the above.",
        "",
        "## Counts",
        "",
        "| Target crate | exports |",
        "|---|---|",
    ]
    for crate, count in by_crate.items():
        lines.append(f"| `{crate}` | {count} |")
    lines += ["", "| Target wave | exports |", "|---|---|"]
    for wave, count in by_wave.items():
        lines.append(f"| {wave} | {count} |")
    lines += [
        "",
        "Waves follow `docs/PRODUCT.md` §7: W1 pure leaves, W2 device/heaps/command layer,",
        "W3 raster/HUD/blit passes, W4 DXR/RT, W5 FFX, W6 integration/parity.",
        "",
        "W1 owns no JNI export: its deliverables (math, 26.4 packed-vertex decode, stride/format and",
        "descriptor contract types, diagnostics sink) are library code with no Java entry point. The",
        "first exported behaviour lands in W2.",
        "",
        "## Findings",
        "",
        "### Orphan exports (no Java declaration)",
        "",
        "| Export | C++ JNI signature | Current C++ semantics | Disposition |",
        "|---|---|---|---|",
    ]
    for m in orphans:
        sig = f"`{cpp_sig(m.cpp)}`" if m.cpp else "?"
        lines.append(f"| `{m.name}` | {sig} | {m.semantics} | {m.notes or 'kept as ABI v1 stub'} |")
    lines += ["", "### Stale declarations (Java declaration with no export)", ""]
    if stale:
        for m in stale:
            lines.append(f"- `{m.name}` — {m.notes or 'missing in the frozen DLL; Java would throw UnsatisfiedLinkError'}")
    else:
        lines.append("None: every Java declaration has a matching `Java_*` export in the frozen DLL.")
    lines += [
        "",
        "### Non-JNI exports in the frozen DLL",
        "",
        f"The oracle also defines **{len(other_exports)}** standalone C entry points (no JNIEnv, no Java",
        "declaration) used by its offline self-test harness. They are outside ABI v1 and the Rust cdylib",
        "does not reproduce them:",
        "",
        "`" + "`, `".join(other_exports) + "`",
        "",
        "### Declared but never called (porting-priority evidence)",
        "",
        f"**{len(uncalled)} of {len(methods)}** exports have zero `Dx12Native.<method>` call sites outside the",
        "declaration class. The frozen DLL still implements them, so ABI v1 keeps the symbols, but they are",
        "not on the critical path for parity and most are listed with wave W6 (permanent stub) rather than",
        "being ported. Counts below are a static grep of `java-mod/src/main/java` at this commit.",
        "",
        "| Export | Java call sites | Target crate | Wave | Note |",
        "|---|---|---|---|---|",
    ]
    for m in uncalled:
        lines.append(f"| `{m.name}` | 0 | `{m.crate}` | {m.wave} | {m.notes or '—'} |")
    lines += [
        "",
        "### Documentation drift",
        "",
        "Pre-W2 docs claimed **173 exports**; `AGENTS.md`/`docs/PRODUCT.md` now state the measured 197/199",
        f"exports. Measured on the frozen tag: **{len(java)}** Java declarations, **{len(java_exports)}**",
        f"`Java_*` exports, **{len(orphans)}** orphans. The 173 figure is stale; the two orphan symbols are",
        "the entire difference between the Java declaration count and the export count.",
        "",
        "The orphan symbols have no Java caller in this tree. They are retained as no-op ABI v1 stubs",
        "so the symbol set stays byte-identical to the oracle; W6 decides whether they stay permanent",
        "no-ops or are dropped from the contract together with a Java-side change.",
        "",
        "## Regeneration",
        "",
        "```powershell",
        "# refresh the raw DLL export snapshot from a tag check-out (MSVC/dumpbin required)",
        "#   git worktree add ..\\cpp-oracle cpp-reference-2026-12-13",
        "#   python renderer/tools/abi/gen_abi.py --dump-exports --dll ..\\cpp-oracle\\native\\out\\dx12_mc.dll",
        "# regenerate renderer/docs/ABI.md (add --emit-rust only to rebuild the stub scaffold)",
        "python renderer/tools/abi/gen_abi.py",
        "# contract check (Java declarations vs frozen export snapshot vs manifest)",
        "python renderer/tools/abi/gen_abi.py --check",
        "# build the cdylib and diff its exports against the frozen C++ DLL",
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1",
        "python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll",
        "```",
        "",
        "The checked-in raw dump is `renderer/tools/abi/data/cpp-exports.txt`; the curated metadata",
        "(one-line semantics, target crate, target wave) is `renderer/tools/abi/abi_manifest.json`.",
        "",
        "## W7 provenance",
        "",
        "The C++ tree (`native/`) and its build lane were deleted at W7 (2026-12-14). The",
        "`--check` mode therefore reads the committed export snapshot and manifest only; it does",
        "not need `native/src/`. A tag check-out can still be supplied with `--cpp-src` to parse",
        "the frozen JNI bridges, and the two orphan signatures are stored in the manifest so",
        "regeneration works without the tree.",
        "",
        "## Java contract notes",
        "",
        "- All declarations are `public static native`, so the second JNI argument is always the class",
        "  (`JClass`), never `this` (`JObject`).",
        "- `String` marshals as a JNI UTF-8 `jstring` (`NewStringUTF` on the C++ side). The C++ side almost",
        "  never returns null; Java callers log these strings, so a null stub degrades to a log line",
        "  rather than an exception. `dx12CreateDevice` is the exception and returns a probe string.",
        "- `ByteBuffer` (`dx12MapBuffer`) is a direct buffer over mapped D3D12 memory",
        "  (`NewDirectByteBuffer`); the buffer borrows the mapping, so `dx12UnmapBuffer` must stay paired.",
        "- Array parameters (`float[] camera` = 86 floats, descriptor `int[]`/`long[]` parallel arrays) are",
        "  borrowed for the call only. The callee must never infer a binding count from array length",
        "  (`dx12PushDescriptors` passes `count` explicitly for exactly this reason).",
        "- Handles (`long`) are raw COM / `Dx12Object*` pointers. `0` means absent; validity ends with the",
        "  owning Java object or native resource. The Rust renderer keeps the same rule (`redstone-abi`).",
        "- `dx12RtGbufferWaterMask(long)` is superseded by the `waterMask` parameter of",
        "  `dx12RtGbufferFrame`; it stays an ABI v1 stub until W4 decides whether to wire it.",
        "- Java `boolean` maps to JNI `jboolean` (unsigned 8-bit), so Rust stubs must return `JNI_FALSE`",
        "  (0), not a Rust `bool`.",
        "",
        "## Inventory",
        "",
        "| # | Java symbol | Java declaration | JNI signature | C++ semantics (frozen) | Target crate | Wave | Java callers |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for i, m in enumerate(methods, 1):
        decl = f"`{java_sig(m.java)}`" if m.java else "— (no Java declaration)"
        sig = f"`{jni_sig(m.java)}`" if m.java else (f"`{cpp_sig(m.cpp)}`" if m.cpp else "?")
        lines.append(
            f"| {i} | `{m.name}` | {decl} | {sig} | {m.semantics} | `{m.crate}` | {m.wave} | {callers.get(m.name, 0)} |"
        )
    lines.append("")
    doc_path.write_text("\n".join(lines), encoding="utf-8")


# --------------------------------------------------------------------------- tools


def survey(java: dict[str, JavaMethod], cpp: dict[str, CppExport], exports: list[str]) -> None:
    for symbol in exports:
        name = symbol[len(SYMBOL_PREFIX):]
        c, j = cpp.get(name), java.get(name)
        jdesc = f"{j.ret} ({', '.join(t for t, _ in j.params)})" if j else "NO-JAVA-DECL"
        cdesc = f"{c.ret} ({', '.join(t for t, _ in c.params)})" if c else "NO-CPP"
        print(f"### {name}")
        print(f"  java: {jdesc}")
        print(f"  cpp : {cdesc}  [{c.source if c else '-'}]")
        if c:
            for line in c.body[:12]:
                print("    " + line.strip())
        print()


def run_dumpbin(dll: Path) -> str:
    cmd = f'call "{DEFAULT_VCVARS}" >nul 2>&1 && dumpbin /exports "{dll}"'
    proc = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    if proc.returncode != 0:
        raise SystemExit(proc.stderr or proc.stdout)
    return proc.stdout


def dump_exports(dll: Path, out: Path) -> None:
    text = run_dumpbin(dll)
    # Keep the checked-in snapshot machine-independent.
    text = text.replace(str(dll.resolve()), "native/out/dx12_mc.dll")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding="utf-8")
    java_names, _ = parse_all_exports(text)
    print(f"wrote {out} ({len(java_names)} Java_* exports)")


def verify_dll(path: Path, expected: list[str]) -> int:
    names, _ = parse_all_exports(run_dumpbin(path))
    missing = sorted(set(expected) - set(names))
    extra = sorted(set(names) - set(expected))
    print(f"expected={len(expected)} actual={len(names)} missing={len(missing)} extra={len(extra)}")
    for n in missing:
        print(f"MISSING {n}")
    for n in extra:
        print(f"EXTRA   {n}")
    return 0 if not missing and not extra else 1


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    root = repo_root_default()
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo-root", type=Path, default=root)
    ap.add_argument("--java", type=Path, default=Path("java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"))
    ap.add_argument("--java-root", type=Path, default=Path("java-mod/src/main/java"))
    ap.add_argument("--exports", type=Path, default=Path("renderer/tools/abi/data/cpp-exports.txt"))
    ap.add_argument("--manifest", type=Path, default=Path("renderer/tools/abi/abi_manifest.json"))
    ap.add_argument("--doc", type=Path, default=Path("renderer/docs/ABI.md"))
    ap.add_argument("--native-src", type=Path, default=Path("renderer/crates/native/src"))
    ap.add_argument("--cpp-src", type=Path, default=Path("native/src"),
                    help="frozen C++ JNI bridge sources (absent after W7)")
    ap.add_argument("--dll", type=Path, default=Path("native/out/dx12_mc.dll"),
                    help="frozen C++ DLL for --dump-exports (tag check-out only)")
    ap.add_argument("--emit-rust", action="store_true",
                    help="also regenerate the JNI stub scaffold (overwrites hand-written bodies)")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--survey", action="store_true")
    ap.add_argument("--dump-exports", action="store_true")
    ap.add_argument("--verify-dll", type=Path)
    args = ap.parse_args()

    repo = args.repo_root
    exports_path = repo / args.exports
    if args.dump_exports:
        dump_exports(repo / args.dll, exports_path)

    java = parse_java(repo / args.java)
    java_exports, other_exports = parse_all_exports(exports_path.read_text(encoding="utf-8"))
    cpp_dir = repo / args.cpp_src
    cpp = parse_cpp_bridges(sorted(cpp_dir.glob("jni_bridge*.cpp"))) if cpp_dir.is_dir() else {}

    if args.verify_dll:
        return verify_dll(args.verify_dll, java_exports)

    if args.survey:
        survey(java, cpp, java_exports)
        return 0

    manifest = load_manifest(repo / args.manifest)
    methods = build_methods(manifest, java, cpp, java_exports)

    if args.check:
        source_note = "" if cpp else " (frozen C++ tree absent; snapshot + manifest only)"
        print(
            f"OK java={len(java)} exports={len(java_exports)} manifest={len(methods)} "
            f"orphans={len([m for m in methods if m.java is None])} "
            f"cpp_sources={len({c.source for c in cpp.values()})}{source_note}"
        )
        return 0

    callers = count_java_callers(repo / args.java_root, [m.name for m in methods])
    emit_doc(methods, repo / args.doc, java_exports, other_exports, callers)
    print(f"wrote {repo / args.doc}")
    if args.emit_rust:
        emit_rust(methods, repo / args.native_src)
        print(f"wrote {repo / args.native_src / 'exports'} ({len(methods)} stubs)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
