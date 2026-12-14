#!/usr/bin/env python3
"""Generate the JNI ABI v1 inventory and the Rust export stubs for Redstone Render.

Inputs (all repo-relative by default):
  java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java
      the Java half of the contract (the authoritative declaration list)
  renderer/tools/abi/data/cpp-exports.txt
      raw `dumpbin /exports native/out/dx12_mc.dll` snapshot (the frozen C++ oracle)
  native/src/jni_bridge*.cpp
      the C++ half of the contract (JNI C signature). W7 deleted this tree from the
      working copy, so a normal checkout gates on the snapshot + the manifest's
      `orphan_signatures` only; point `--repo-root` at a `cpp-reference-2026-12-13`
      worktree to run the C++/Java signature comparison as well.
  renderer/tools/abi/abi_manifest.json
      curated per-method metadata: semantics, target crate, target wave, defaults
  renderer/tools/abi/data/java-signatures.txt
      javap-style descriptor snapshot of Dx12Native (the T2 signature gate)

Outputs:
  renderer/docs/ABI.md
  renderer/crates/native/src/exports/mod.rs
  renderer/crates/native/src/exports/w1..w6.rs

Modes:
  (default)           regenerate the doc + stubs from the manifest
  --check             verify Java declarations, DLL exports, manifest status and ABI.md agree;
                      non-zero on contract, implementation or document drift (no writes)
  --check-regen       prove regeneration would preserve every implemented body; non-zero if a
                      wired body or a signature/wave would be clobbered (no writes)
  --doc-only          regenerate renderer/docs/ABI.md only (never touches Rust exports)
  --dump-signatures   refresh data/java-signatures.txt from Dx12Native.java (reviewed ABI changes only)
  --verify-javap PATH diff a real `javap -p -s` dump against the Java source descriptors
  --survey            print the extraction table used to curate the manifest
  --dump-exports      refresh data/cpp-exports.txt through dumpbin (needs a tag
                      checkout: `--dll ../cpp-oracle/native/out/dx12_mc.dll`)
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

TOOL_DIR = Path(__file__).resolve().parent
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))
import stub_audit

JNI_CLASS = "com.xgdt.dx12.dx12.Dx12Native"
SYMBOL_PREFIX = "Java_com_xgdt_dx12_dx12_Dx12Native_"
DEFAULT_VCVARS = r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
SIGNATURE_SNAPSHOT = "renderer/tools/abi/data/java-signatures.txt"

CRATES = ("redstone-gpu", "redstone-passes", "redstone-rt", "redstone-ffx", "redstone-diag", "redstone-abi", "redstone-native")
WAVES = ("W1", "W2", "W3", "W4", "W5", "W6")
STATUSES = ("implemented", "stub")
INTENTIONAL_STUBS = TOOL_DIR / "intentional_stubs.txt"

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

# JNI C type -> JNI descriptor(s). `jobject`/`jarray` are deliberately
# permissive: JNI erases the concrete class/array type in those slots.
CPP_TO_JNI = {
    "jboolean": {"Z"},
    "jbyte": {"B"},
    "jint": {"I"},
    "jlong": {"J"},
    "jfloat": {"F"},
    "jdouble": {"D"},
    "jstring": {"Ljava/lang/String;"},
    "jbyteArray": {"[B"},
    "jintArray": {"[I"},
    "jlongArray": {"[J"},
    "jfloatArray": {"[F"},
    "jdoubleArray": {"[D"},
    "jobject": None,
    "jarray": None,
}
CPP_RET_TO_JNI = dict(CPP_TO_JNI)
CPP_RET_TO_JNI["void"] = {"V"}
CPP_SIGNATURE_EXCEPTIONS = TOOL_DIR / "data" / "cpp-java-signature-exceptions.txt"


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
    status: str
    notes: str = ""
    return_default: str = ""

    @property
    def symbol(self) -> str:
        return SYMBOL_PREFIX + self.name


def repo_root_default() -> Path:
    return Path(__file__).resolve().parents[3]


def read_text_auto(path: Path) -> str:
    """Read UTF-8 or a PowerShell-redirected UTF-16 javap dump."""
    data = path.read_bytes()
    if data.startswith((b"\xff\xfe", b"\xfe\xff")):
        return data.decode("utf-16")
    if data.startswith(b"\xef\xbb\xbf"):
        return data.decode("utf-8-sig")
    if data and data[0] == 0:
        return data.decode("utf-16-le", errors="replace")
    return data.decode("utf-8", errors="replace")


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


def declaration_prefixes(manifest: dict) -> tuple[list[str], tuple[str, ...]]:
    """Resolve the manifest's declaration classes to JNI symbol prefixes.

    The generator still emits ABI v1 symbols for ``JNI_CLASS`` only; the class
    list exists so a second declaration class can never be invisible to the
    stub audit. Anything else is a generator change, not a manifest edit.
    """
    classes = manifest.get("declaration_classes")
    if classes is None:
        classes = [manifest.get("java_class", JNI_CLASS)]
    if not isinstance(classes, list) or not classes:
        raise SystemExit("ABI manifest: declaration_classes must be a non-empty list")
    for cls in classes:
        if not isinstance(cls, str) or not cls.strip():
            raise SystemExit(f"ABI manifest: bad declaration class {cls!r}")
    if classes[0] != JNI_CLASS:
        raise SystemExit(
            f"ABI manifest: the generated v1 class must stay {JNI_CLASS!r} "
            "(a second class is audited by stub_audit.py, not generated here)"
        )
    prefixes: list[str] = []
    for cls in classes:
        try:
            prefix = stub_audit.jni_prefix_for_class(cls)
        except ValueError as exc:
            raise SystemExit(f"ABI manifest: {exc}") from exc
        if prefix not in prefixes:
            prefixes.append(prefix)
    return classes, tuple(prefixes)


def load_additions(manifest: dict) -> list[dict]:
    """Read the manifest's ``additions`` slot.

    Every v2 addition is an explicit ``{name, reason}`` record. The slot is
    mandatory (v1 writes ``[]``) so "no additions" is a statement the gate can
    check rather than an absent key that silently means the same thing.
    """
    if "additions" not in manifest:
        raise SystemExit(
            "ABI manifest is missing the `additions` slot; v1 must declare "
            "`\"additions\": []` so the v1/v2 mode is explicit"
        )
    raw = manifest["additions"]
    if not isinstance(raw, list):
        raise SystemExit("ABI manifest: additions must be a list of {name, reason} objects")
    additions: list[dict] = []
    for entry in raw:
        if not isinstance(entry, dict):
            raise SystemExit(
                f"ABI manifest: addition {entry!r} must be an object with name and reason"
            )
        name = str(entry.get("name", "")).strip()
        reason = str(entry.get("reason", "")).strip()
        if not name:
            raise SystemExit(f"ABI manifest: addition without a name: {entry!r}")
        additions.append({"name": name, "reason": reason})
    return additions


def validate_additions(
    additions: list[dict],
    java: dict[str, JavaMethod],
    frozen_exports: list[str],
    snapshot: dict[str, str],
) -> None:
    """Enforce the addition contract: new, anchored, implemented, not frozen.

    The snapshot entry is the descriptor anchor: without it a later descriptor
    change to the addition would be invisible, so an unsnapshotted addition is
    a hard failure even though the Java source declares it.
    """
    frozen_names = {name[len(SYMBOL_PREFIX):] for name in frozen_exports}
    problems: list[str] = []
    seen: set[str] = set()
    for addition in additions:
        name = addition["name"]
        reason = addition["reason"]
        if name in seen:
            problems.append(f"{name}: duplicate addition")
        seen.add(name)
        if not reason:
            problems.append(f"{name}: addition has no reason")
        if "_" in name:
            problems.append(
                f"{name}: addition method name contains '_' (JNI would escape it to "
                "_1); use a distinct name without escaping"
            )
        if name in frozen_names:
            problems.append(
                f"{name}: already a frozen v1 export; adopt it through `orphans`, "
                "not `additions`"
            )
        if name not in java:
            problems.append(f"{name}: addition has no Java declaration in {JNI_CLASS}")
        elif name not in snapshot:
            problems.append(
                f"{name}: addition has no descriptor anchor in {SIGNATURE_SNAPSHOT} "
                "(run --dump-signatures in the same reviewed change)"
            )
    if problems:
        raise SystemExit("ABI additions drift:\n  " + "\n  ".join(problems))


def validate_addition_status(
    additions: list[dict],
    methods: list[Method],
    allowlist: dict[str, str],
) -> None:
    """An addition is a shipped contract, never a stub."""
    by_name = {method.name: method for method in methods}
    problems: list[str] = []
    for addition in additions:
        name = addition["name"]
        method = by_name.get(name)
        if method is None:
            continue
        if method.status != "implemented":
            problems.append(f"{name}: addition must be implemented, not a stub")
        if name in allowlist:
            problems.append(f"{name}: addition must not be in {INTENTIONAL_STUBS.name}")
    if problems:
        raise SystemExit("ABI additions drift:\n  " + "\n  ".join(problems))


# --------------------------------------------------------------------------- model


def build_methods(
    manifest: dict,
    java: dict[str, JavaMethod],
    cpp: dict[str, CppExport],
    exports: list[str],
    additions=(),
) -> list[Method]:
    entries = manifest["methods"]
    known = {e["name"] for e in entries}
    addition_names = [
        addition["name"] if isinstance(addition, dict) else str(addition)
        for addition in additions
    ]
    export_names = [n[len(SYMBOL_PREFIX):] for n in exports]
    export_names += [name for name in addition_names if name not in export_names]
    problems: list[str] = []
    for name in export_names:
        if name not in known:
            if name in addition_names:
                problems.append(f"addition without manifest method: {name}")
            else:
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
    for entry in entries:
        name = entry["name"]
        if entry["crate"] not in CRATES:
            raise SystemExit(f"{name}: bad crate {entry['crate']!r}")
        if entry["wave"] not in WAVES:
            raise SystemExit(f"{name}: bad wave {entry['wave']!r}")
        if entry.get("status") not in STATUSES:
            raise SystemExit(f"{name}: bad status {entry.get('status')!r} (expected one of {STATUSES})")
        methods.append(
            Method(
                name=name,
                java=java.get(name),
                cpp=cpp.get(name),
                semantics=entry["semantics"],
                crate=entry["crate"],
                wave=entry["wave"],
                status=entry["status"],
                notes=entry.get("notes", ""),
                return_default=entry.get("return_default", ""),
            )
        )
    actual_orphans = sorted(m.name for m in methods if m.java is None)
    declared_orphans = sorted(manifest.get("orphans", []))
    if actual_orphans != declared_orphans:
        raise SystemExit(
            "ABI drift: manifest orphans "
            f"{declared_orphans!r} != actual orphans {actual_orphans!r}"
        )
    return methods


def source_statuses(
    native_src: Path, prefixes: tuple[str, ...] | None = None
) -> dict[str, str]:
    """Classify the checked-in Rust export bodies with stub_audit.py.

    Every declared class prefix is audited. A ``Java_*`` export under a prefix
    that no declaration class registers is a hard failure: it would otherwise
    be invisible to status accounting and the allowlist.
    """
    rows = stub_audit.audit(native_src / "exports", prefixes=prefixes)
    statuses: dict[str, str] = {}
    for filename, name, state in rows:
        if state == "UNREGISTERED":
            raise SystemExit(
                f"Rust export {name} in {filename} is under no registered JNI class "
                "prefix; add its declaration class to abi_manifest.json "
                "`declaration_classes` (or a --class to stub_audit.py)"
            )
        if name in statuses:
            raise SystemExit(f"duplicate Rust export {name} in {filename}")
        statuses[name] = "implemented" if state == "impl" else "stub"
    return statuses


def validate_manifest_statuses(
    methods: list[Method],
    source: dict[str, str],
    allowlist: dict[str, str],
) -> list[str]:
    problems: list[str] = []
    names = {m.name for m in methods}
    for name in sorted(names - set(source)):
        problems.append(f"manifest entry has no Rust export: {name}")
    for name in sorted(set(source) - names):
        problems.append(f"Rust export has no manifest entry: {name}")
    for method in methods:
        actual = source.get(method.name)
        if actual is None:
            continue
        if actual != method.status:
            problems.append(
                f"{method.name}: manifest status={method.status!r}, source audit={actual!r}"
            )
        if method.status == "stub":
            if method.name not in allowlist:
                problems.append(
                    f"{method.name}: stub is not listed in {INTENTIONAL_STUBS.name}"
                )
            elif not allowlist[method.name]:
                problems.append(f"{method.name}: intentional-stub entry has no reason")
        elif method.name in allowlist:
            problems.append(
                f"{method.name}: implemented export is still listed as an intentional stub"
            )
    for name in sorted(allowlist):
        if name not in names:
            problems.append(f"{INTENTIONAL_STUBS.name}: stale entry {name}")
        elif name in names and next(m for m in methods if m.name == name).status != "stub":
            problems.append(
                f"{INTENTIONAL_STUBS.name}: {name} is listed as a stub but manifest says implemented"
            )
    return problems


def require_status_agreement(
    methods: list[Method],
    native_src: Path,
    allowlist: dict[str, str],
    prefixes: tuple[str, ...] | None = None,
) -> dict[str, str]:
    source = source_statuses(native_src, prefixes)
    problems = validate_manifest_statuses(methods, source, allowlist)
    if problems:
        raise SystemExit("ABI implementation-status drift:\n  " + "\n  ".join(problems))
    return source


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


class ExportPlanningError(Exception):
    """The existing Rust export tree cannot be regenerated without losing code."""


@dataclass
class RustExport:
    name: str
    start: int  # first line of the leading comment block
    end: int  # one past the closing brace
    signature: str  # `pub extern ... (...)` up to the body brace
    body: str
    chunk: str


FUNC_RE = re.compile(
    r'pub\s+extern\s+"system"\s+fn\s+' + re.escape(SYMBOL_PREFIX) + r'(\w+)\s*\('
)


def _find_matching_brace(text: str, open_index: int) -> int:
    """Return the index of the `}` matching text[open_index], skipping strings/comments."""
    i = open_index
    depth = 0
    while i < len(text):
        ch = text[i]
        nxt = text[i + 1] if i + 1 < len(text) else ""
        # line comment
        if ch == "/" and nxt == "/":
            i = text.find("\n", i)
            if i < 0:
                return -1
            continue
        # (nested) block comment
        if ch == "/" and nxt == "*":
            level = 1
            i += 2
            while i < len(text) and level:
                if text.startswith("/*", i):
                    level += 1
                    i += 2
                elif text.startswith("*/", i):
                    level -= 1
                    i += 2
                else:
                    i += 1
            continue
        # raw string, with optional b prefix: r"..." / r#"..."# / br#"..."#
        if ch == "b" and (
            nxt == '"'
            or (nxt == "r" and i + 2 < len(text) and text[i + 2] in {'"', "#"})
        ):
            i += 1
            ch = text[i]
            nxt = text[i + 1] if i + 1 < len(text) else ""
        if ch == "r" and nxt == "#":
            j = i + 1
            while j < len(text) and text[j] == "#":
                j += 1
            if j < len(text) and text[j] == '"':
                hashes = j - (i + 1)
                terminator = '"' + "#" * hashes
                j = text.find(terminator, j + 1)
                if j < 0:
                    return -1
                i = j + len(terminator)
                continue
        if ch == "r" and nxt == '"':
            i += 2
            while i < len(text):
                if text[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            continue
        # normal string
        if ch == '"':
            i += 1
            while i < len(text):
                if text[i] == "\\":
                    i += 2
                elif text[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            continue
        # char literal vs lifetime
        if ch == "'":
            if (
                i + 2 < len(text)
                and (text[i + 1] == "\\" or text[i + 2] == "'")
            ):
                i += 1
                while i < len(text):
                    if text[i] == "\\":
                        i += 2
                    elif text[i] == "'":
                        i += 1
                        break
                    else:
                        i += 1
                continue
            i += 1
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return -1


def parse_rust_exports(text: str) -> tuple[str, dict[str, RustExport]]:
    """Split a generated exports file into its preamble and per-export chunks.

    A chunk includes the leading `//` comment block so an implemented function can
    be re-emitted byte-for-byte.
    """
    matches = list(FUNC_RE.finditer(text))
    exports: dict[str, RustExport] = {}
    first_start: int | None = None
    for match in matches:
        name = match.group(1)
        attr = text.rfind("#[unsafe(no_mangle)]", 0, match.start())
        if attr < 0:
            attr = text.rfind("#[no_mangle]", 0, match.start())
        if attr < 0:
            raise ExportPlanningError(f"{name}: no `#[unsafe(no_mangle)]` attribute")
        attr_line_start = text.rfind("\n", 0, attr) + 1
        attr_line_end = text.find("\n", attr)
        if attr_line_end < 0:
            attr_line_end = len(text)
        if text[attr_line_end:match.start()].strip():
            raise ExportPlanningError(f"{name}: attribute is not adjacent to the function")

        start = attr_line_start
        pos = start
        while pos > 0:
            prev = text.rfind("\n", 0, pos - 1) + 1
            line = text[prev:pos]
            # A chunk owns its leading `//` comment block *and* any outer attribute lines
            # (`#[allow(...)]`, `#[cfg(...)]`) directly above `#[unsafe(no_mangle)]`; otherwise a
            # stub refresh of the previous function would silently drop them.
            stripped = line.strip()
            if stripped.startswith("//") or stripped.startswith("#["):
                start = prev
                pos = prev
            else:
                break

        # Find the body brace at parenthesis depth zero.
        i = match.end()
        # FUNC_RE consumed the opening `(` of the parameter list.
        parens = 1
        while i < len(text):
            ch = text[i]
            if ch == "(":
                parens += 1
            elif ch == ")":
                if parens == 0:
                    break
                parens -= 1
            elif ch == "{" and parens == 0:
                break
            i += 1
        if i >= len(text) or text[i] != "{":
            raise ExportPlanningError(f"{name}: could not find the function body")
        end = _find_matching_brace(text, i)
        if end < 0:
            raise ExportPlanningError(f"{name}: unbalanced braces")
        if name in exports:
            raise ExportPlanningError(f"duplicate export: {name}")
        exports[name] = RustExport(
            name=name,
            start=start,
            end=end + 1,
            signature=text[match.start():i],
            body=text[i + 1:end],
            chunk=text[start:end + 1],
        )
        if first_start is None:
            first_start = start

    if not exports:
        return text, exports
    ordered = sorted(exports.values(), key=lambda e: e.start)
    last_end = 0
    for export in ordered:
        if export.start < last_end:
            raise ExportPlanningError(f"overlapping export chunks at {export.name}")
        last_end = export.end
    return text[:first_start], exports


def _split_top_level(text: str, delimiter: str = ",") -> list[str]:
    parts: list[str] = []
    current: list[str] = []
    stack: list[str] = []
    pairs = {"(": ")", "[": "]", "<": ">"}
    for ch in text:
        if ch in pairs:
            stack.append(pairs[ch])
        elif stack and ch == stack[-1]:
            stack.pop()
        if ch == delimiter and not stack:
            parts.append("".join(current))
            current = []
        else:
            current.append(ch)
    if "".join(current).strip():
        parts.append("".join(current))
    return parts


def signature_shape(signature: str) -> tuple[tuple[str, ...], str]:
    """Parameter types and return type, ignoring parameter names and formatting."""
    open_paren = signature.find("(")
    if open_paren < 0:
        raise ExportPlanningError("signature has no parameter list")
    depth = 0
    close_paren = -1
    for i in range(open_paren, len(signature)):
        if signature[i] == "(":
            depth += 1
        elif signature[i] == ")":
            depth -= 1
            if depth == 0:
                close_paren = i
                break
    if close_paren < 0:
        raise ExportPlanningError("signature has no closing parenthesis")
    types: list[str] = []
    for raw in _split_top_level(signature[open_paren + 1:close_paren]):
        param = raw.strip()
        if not param:
            continue
        if param.startswith("mut "):
            param = param[4:].strip()
        if ":" in param:
            param = param.split(":", 1)[1].strip()
        types.append(re.sub(r"\s+", " ", param))
    tail = signature[close_paren + 1:].strip()
    match = re.search(r"->\s*(.+)$", tail, re.S)
    ret = re.sub(r"\s+", " ", match.group(1)).strip() if match else ""
    return tuple(types), ret


def _signature_and_body(stub: str) -> tuple[str, str]:
    match = FUNC_RE.search(stub)
    if match is None:
        raise ExportPlanningError("generated stub has no function declaration")
    brace = stub.find("{", match.end())
    if brace < 0:
        raise ExportPlanningError("generated stub has no body")
    return stub[match.start():brace], stub[brace + 1:stub.rfind("}")]


def _code_only(body: str) -> str:
    return "\n".join(line.strip() for line in body.splitlines() if line.strip())


@dataclass
class ExportPlan:
    contents: dict[str, str]  # wave file name -> full text
    preserved_implemented: int = 0
    refreshed_stubs: int = 0
    added_stubs: int = 0
    custom_stubs: int = 0
    changed_files: list[str] = field(default_factory=list)


def plan_export_files(
    methods: list[Method],
    native_src: Path,
    source_statuses: dict[str, str],
) -> ExportPlan:
    """Build the safe regeneration plan.

    Implemented bodies are preserved verbatim. Only canonical generated stubs are
    refreshed. Any condition that would silently clobber a wired body (status says
    stub, signature changed, wave moved, unknown export) is a hard error.
    """
    exports_dir = native_src / "exports"
    by_name = {m.name: m for m in methods}
    by_wave: dict[str, list[Method]] = {w: [] for w in WAVES}
    for method in methods:
        by_wave[method.wave].append(method)

    preambles: dict[str, str] = {}
    originals: dict[str, str] = {}
    existing: dict[str, RustExport] = {}
    for path in sorted(exports_dir.glob("w*.rs")):
        wave = path.stem.upper()
        if wave not in WAVES:
            raise ExportPlanningError(f"{path.name}: not an ABI wave file")
        text = path.read_text(encoding="utf-8")
        try:
            preamble, functions = parse_rust_exports(text)
        except ExportPlanningError as exc:
            raise ExportPlanningError(f"{path.name}: {exc}") from exc
        preambles[wave] = preamble
        originals[wave] = text
        for name, export in functions.items():
            method = by_name.get(name)
            if method is None:
                raise ExportPlanningError(f"{path.name}: `{name}` has no manifest entry")
            if method.wave != wave:
                raise ExportPlanningError(
                    f"{name}: body is in {path.name} but manifest wave is {method.wave}; "
                    "move it manually or correct the manifest (the generator will not move code)"
                )
            existing[name] = export

    plan = ExportPlan(contents={})
    for wave in WAVES:
        wave_methods = by_wave[wave]
        if not wave_methods and wave not in originals:
            continue
        chunks: list[str] = []
        for method in wave_methods:
            expected_stub = render_stub(method)
            expected_sig, expected_body = _signature_and_body(expected_stub)
            export = existing.get(method.name)
            if export is None:
                if method.status != "stub":
                    raise ExportPlanningError(
                        f"{method.name}: manifest status is implemented but the Rust body is missing"
                    )
                chunks.append(expected_stub)
                plan.added_stubs += 1
                continue

            try:
                actual_shape = signature_shape(export.signature)
                expected_shape = signature_shape(expected_sig)
            except ExportPlanningError as exc:
                raise ExportPlanningError(f"{method.name}: {exc}") from exc
            if actual_shape != expected_shape:
                raise ExportPlanningError(
                    f"{method.name}: Rust signature shape {actual_shape!r} does not match "
                    f"the Java/manifest contract {expected_shape!r}; refusing to regenerate"
                )

            if _code_only(export.body) == _code_only(expected_body):
                if method.status != "stub":
                    raise ExportPlanningError(
                        f"{method.name}: manifest status is implemented but the body is a bare stub"
                    )
                chunks.append(expected_stub)
                plan.refreshed_stubs += 1
                continue

            source_status = source_statuses.get(method.name)
            if source_status != method.status:
                raise ExportPlanningError(
                    f"{method.name}: manifest status is {method.status!r} but source audit says "
                    f"{source_status!r}; update the manifest (or restore the body)"
                )
            if method.status == "implemented":
                # Preserve the existing chunk (comments included) exactly.
                chunks.append(export.chunk.rstrip())
                plan.preserved_implemented += 1
            else:
                # A hand-written no-op stub is still a stub; do not silently rewrite it.
                chunks.append(export.chunk.rstrip())
                plan.custom_stubs += 1

        if wave in originals:
            preamble = preambles[wave].rstrip()
            body = "\n\n".join(chunks)
            content = f"{preamble}\n\n{body}\n" if body else f"{preamble}\n"
        else:
            header = [
                f"//! ABI v1 exports assigned to wave {wave}.",
                "//!",
                "//! Generated by renderer/tools/abi/gen_abi.py from abi_manifest.json.",
                "",
                "use super::*;",
                "",
            ]
            content = "\n".join(header) + "\n\n".join(chunks) + "\n"
        plan.contents[f"{wave.lower()}.rs"] = content
        if originals.get(wave) != content:
            plan.changed_files.append(f"{wave.lower()}.rs")
    return plan


def _mod_rs(methods: list[Method]) -> str:
    by_wave = {w: [m for m in methods if m.wave == w] for w in WAVES}
    mod_lines = [
        "//! Generated JNI export surface (ABI v1). DO NOT EDIT BY HAND.",
        "//!",
        "//! Regenerate with: `python renderer/tools/abi/gen_abi.py`",
        "//! Inventory and per-method contract: `renderer/docs/ABI.md`.",
        "",
        "#![allow(non_snake_case)]",
        "",
    ]
    for wave in WAVES:
        if by_wave[wave]:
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
    return "\n".join(mod_lines)


def emit_rust(
    methods: list[Method],
    native_src: Path,
    source_statuses: dict[str, str],
) -> ExportPlan:
    plan = plan_export_files(methods, native_src, source_statuses)
    write_export_plan(plan, methods, native_src)
    return plan


def write_export_plan(plan: ExportPlan, methods: list[Method], native_src: Path) -> None:
    exports_dir = native_src / "exports"
    exports_dir.mkdir(parents=True, exist_ok=True)
    for filename, content in plan.contents.items():
        path = exports_dir / filename
        if not path.exists() or path.read_text(encoding="utf-8") != content:
            path.write_text(content, encoding="utf-8")
    mod_path = exports_dir / "mod.rs"
    mod_text = _mod_rs(methods)
    if not mod_path.exists() or mod_path.read_text(encoding="utf-8") != mod_text:
        mod_path.write_text(mod_text, encoding="utf-8")


# --------------------------------------------------------------------------- docs


def java_sig(java: JavaMethod) -> str:
    params = ", ".join(f"{t} {n}" for t, n in java.params)
    return f"public static native {java.ret} {java.name}({params})"


def jni_sig(java: JavaMethod) -> str:
    args = "".join(JAVA_TO_JNI[t][1] for t, _ in java.params)
    return f"({args}){JAVA_RET_TO_JNI[java.ret][1]}"


def render_signature_dump(java: dict[str, JavaMethod]) -> str:
    """Render a `javap -s`-style descriptor dump of the Java contract.

    This is the source-side equivalent of `javap -p -s` for Dx12Native: one
    native method line followed by its JNI descriptor. `--verify-javap` can
    diff a real javap dump against this format.
    """
    lines = [
        f"# javap -s equivalent for {JNI_CLASS}",
        "# Generated by renderer/tools/abi/gen_abi.py --dump-signatures.",
        "# Do not edit by hand. Descriptor changes are ABI v1 breaks.",
        f"# {len(java)} public static native declarations.",
        f"public final class {JNI_CLASS} {{",
    ]
    for name in sorted(java):
        method = java[name]
        params = ", ".join(f"{t} {n}" for t, n in method.params)
        lines.append(f"  public static native {method.ret} {name}({params});")
        lines.append(f"    descriptor: {jni_sig(method)}")
    lines.append("}")
    return "\n".join(lines)


def parse_signature_dump(text: str) -> dict[str, str]:
    """Parse `descriptor:` lines from a javap-style dump keyed by method name."""
    methods: dict[str, str] = {}
    pending: str | None = None
    for line in text.splitlines():
        stripped = line.strip()
        if " native " in f" {stripped} " and "(" in stripped:
            head = stripped.split("(", 1)[0].strip()
            pending = head.rsplit(None, 1)[-1]
            continue
        if stripped.startswith("descriptor:") and pending:
            methods[pending] = stripped.split(":", 1)[1].strip()
            pending = None
    return methods


def validate_signatures(
    java: dict[str, JavaMethod], signatures_path: Path
) -> dict[str, str]:
    """Compare the current Java descriptors to the checked-in snapshot."""
    if not signatures_path.exists():
        raise SystemExit(
            f"Java signature snapshot missing: {signatures_path} "
            "(run `gen_abi.py --dump-signatures`)"
        )
    expected = {name: jni_sig(method) for name, method in java.items()}
    actual = parse_signature_dump(read_text_auto(signatures_path))
    missing = sorted(set(expected) - set(actual))
    extra = sorted(set(actual) - set(expected))
    changed = sorted(
        name for name in set(expected) & set(actual) if expected[name] != actual[name]
    )
    problems: list[str] = []
    for name in missing:
        problems.append(f"snapshot missing Java declaration: {name} {expected[name]}")
    for name in extra:
        problems.append(f"snapshot has stale declaration: {name} {actual[name]}")
    for name in changed:
        problems.append(
            f"{name}: Java descriptor {expected[name]} != snapshot {actual[name]}"
        )
    if problems:
        raise SystemExit(
            "ABI signature drift:\n  "
            + "\n  ".join(problems)
            + "\n  (run `gen_abi.py --dump-signatures` only for a reviewed ABI change)"
        )
    return actual


def load_reason_list(path: Path, label: str) -> dict[str, str]:
    """Parse a `name # reason` file (intentional stubs or signature exceptions)."""
    if not path.exists():
        raise SystemExit(f"{label} missing: {path}")
    out: dict[str, str] = {}
    for line in read_text_auto(path).splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, _, reason = line.partition("#")
        name = name.strip()
        if not name:
            continue
        if name in out:
            raise SystemExit(f"{label}: duplicate entry {name}")
        out[name] = reason.strip()
    return out


def _cpp_type_matches(cpp_type: str, descriptor: str, *, is_return: bool = False) -> bool:
    mapping = CPP_RET_TO_JNI if is_return else CPP_TO_JNI
    if cpp_type not in mapping:
        return False
    allowed = mapping[cpp_type]
    if allowed is None:  # jobject / jarray
        if cpp_type == "jobject":
            return descriptor.startswith("L") and descriptor.endswith(";")
        return descriptor.startswith("[")
    return descriptor in allowed


def analyze_cpp_signatures(
    java: dict[str, JavaMethod],
    cpp: dict[str, CppExport],
    exceptions: dict[str, str],
) -> dict:
    """The structured result of the frozen-C++ vs Java descriptor comparison."""
    checked = 0
    used: set[str] = set()
    unlisted: list[str] = []
    for name in sorted(java):
        method = java[name]
        bridge = cpp.get(name)
        if bridge is None:
            continue
        checked += 1
        details: list[str] = []
        java_params = [JAVA_TO_JNI[t][1] for t, _ in method.params]
        if len(bridge.params) != len(java_params):
            details.append(
                f"parameter count C++={len(bridge.params)} Java={len(java_params)}"
            )
        else:
            for i, ((cpp_type, _), descriptor) in enumerate(
                zip(bridge.params, java_params)
            ):
                if not _cpp_type_matches(cpp_type, descriptor):
                    details.append(
                        f"param[{i}] C++={cpp_type} != Java={descriptor}"
                    )
        java_ret = JAVA_RET_TO_JNI[method.ret][1]
        if not _cpp_type_matches(bridge.ret, java_ret, is_return=True):
            details.append(f"return C++={bridge.ret} != Java={java_ret}")
        if details:
            if name in exceptions:
                used.add(name)
            else:
                unlisted.append(f"{name}: " + "; ".join(details))
    stale: list[str] = []
    missing_reason: list[str] = []
    for name, reason in sorted(exceptions.items()):
        if not reason:
            missing_reason.append(name)
        if name not in used:
            stale.append(name)
    return {
        "checked": checked,
        "unlisted": unlisted,
        "stale": stale,
        "missingReason": missing_reason,
        "exceptions": sorted(exceptions),
    }


def validate_cpp_signatures(
    java: dict[str, JavaMethod],
    cpp: dict[str, CppExport],
    exceptions: dict[str, str],
    report: dict | None = None,
) -> int:
    """Compare frozen C++ bridge types to the Java JNI descriptors.

    The Java declaration wins in ABI v1, but a divergence must be explicit:
    every accepted mismatch needs a reason in cpp-java-signature-exceptions.txt.
    """
    analysis = analyze_cpp_signatures(java, cpp, exceptions)
    if report is not None:
        report.update(analysis)
    problems: list[str] = list(analysis["unlisted"])
    for name in analysis["missingReason"]:
        problems.append(f"{name}: C++/Java signature exception has no reason")
    for name in analysis["stale"]:
        problems.append(f"{name}: stale C++/Java signature exception (no mismatch)")
    if problems:
        raise SystemExit(
            "ABI C++/Java signature drift:\n  "
            + "\n  ".join(problems)
            + "\n  (fix the frozen contract or add a documented exception)"
        )
    return analysis["checked"]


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


def render_doc(
    methods: list[Method],
    java_exports: list[str],
    other_exports: list[str],
    callers: dict[str, int],
    statuses: dict[str, str],
    allowlist: dict[str, str],
    additions: list[dict] | None = None,
) -> str:
    additions = additions or []
    mode = "v2" if additions else "v1"
    java = [m for m in methods if m.java is not None]
    orphans = [m for m in methods if m.java is None]
    # "Stale" means the Java class declares an ABI-v1 native that the frozen DLL does not
    # export. It is computed from the export snapshot, not from `m.cpp`: after W7 there
    # are no parsed C++ bridge sources, so `m.cpp is None` would mark every Java
    # declaration stale. A v2 addition is expected to be absent from the frozen snapshot
    # and is not stale either.
    addition_names = {entry["name"] for entry in additions}
    export_names = {symbol[len(SYMBOL_PREFIX) :] for symbol in java_exports}
    stale = [
        m
        for m in methods
        if m.java is not None
        and m.name not in export_names
        and m.name not in addition_names
    ]
    implemented = [m for m in methods if statuses[m.name] == "implemented"]
    stubs = [m for m in methods if statuses[m.name] == "stub"]
    uncalled = [m for m in methods if callers.get(m.name, 0) == 0]
    uncalled_implemented = [m for m in uncalled if statuses[m.name] == "implemented"]
    uncalled_stubs = [m for m in uncalled if statuses[m.name] == "stub"]
    by_crate = {c: 0 for c in CRATES}
    impl_by_crate = {c: 0 for c in CRATES}
    by_wave = {w: 0 for w in WAVES}
    impl_by_wave = {w: 0 for w in WAVES}
    for m in methods:
        by_crate[m.crate] += 1
        by_wave[m.wave] += 1
        if statuses[m.name] == "implemented":
            impl_by_crate[m.crate] += 1
            impl_by_wave[m.wave] += 1

    def status_cell(m: Method) -> str:
        return "implemented" if statuses[m.name] == "implemented" else "stub (intentional)"

    def orphan_disposition(m: Method) -> str:
        if statuses[m.name] == "implemented":
            return (
                "IMPLEMENTED (orphan): the Rust body is wired; it has no Java declaration or "
                "caller, so the adapter cannot reach it."
            )
        reason = allowlist.get(m.name, "intentional ABI v1 stub")
        return f"STUB (intentional orphan): {reason}"

    lines: list[str] = [
        "# JNI ABI v1 — Redstone Render native renderer",
        "",
        "**Generated file. Do not edit by hand.** `python renderer/tools/abi/gen_abi.py --doc-only`",
        "regenerates this document. `python renderer/tools/abi/gen_abi.py` also regenerates",
        "`renderer/crates/native/src/exports/`, preserving every implemented body byte-for-byte.",
        "",
        "## Summary",
        "",
        f"- Java class: `{JNI_CLASS}`; every method is `public static native`.",
        f"- Java native declarations: **{len(java)}**.",
        f"- Frozen C++ DLL (`native/out/dx12_mc.dll`, tag `cpp-reference-2026-12-13`) `Java_*` exports: **{len(java_exports)}**.",
        f"- Frozen C++ DLL total named exports: **{len(java_exports) + len(other_exports)}**; the other "
        f"**{len(other_exports)}** are standalone (non-JNI) C test entry points outside ABI v1.",
        f"- Rust cdylib (`renderer/out/dx12_mc.dll`) must export the same **{len(java_exports)}** `Java_*` names; "
        "`gen_abi.py --check` gates the source-side contract.",
        f"- Orphan exports (native symbol, no Java declaration): **{len(orphans)}**.",
        f"- ABI contract mode: **{mode}** — **{len(additions)}** declared v2 addition(s) on top of "
        f"the frozen **{len(java_exports)}** `Java_*` exports.",
        f"- **Implementation status (audited from the Rust source): {len(implemented)} implemented, "
        f"{len(stubs)} intentional stubs, 0 unaccounted.**",
        f"- Java descriptor snapshot: **{len(java)}** signatures pinned in "
        "`renderer/tools/abi/data/java-signatures.txt`.",
        f"- Exports with no Java call site outside `Dx12Native.java`: **{len(uncalled)}** "
        f"({len(uncalled_implemented)} implemented, {len(uncalled_stubs)} intentional stubs).",
        "",
        "The ABI is the drop-in replacement contract: same symbol names, same Java descriptors, same JNI",
        "return/parameter categories. A generated stub returns a safe default so the Java adapter still",
        "loads. `status` is a source-level audit, not a parity or acceptance claim: an implemented export",
        "is wired to Rust code, but may still be unused by the adapter or unverified on the GPU.",
        "",
        "## Additions (v2 slot)",
        "",
        "`renderer/tools/abi/abi_manifest.json` carries an `additions` list of "
        "`{ \"name\": ..., \"reason\": ... }` records. An addition is a symbol that is **not** in the",
        "frozen export snapshot. `gen_abi.py --check` requires every addition to be:",
        "",
        "- a new `public static native` method name in the frozen declaration class (a new name, never",
        "  an overload: the JVM resolves the short JNI name first);",
        "- present in the descriptor snapshot `renderer/tools/abi/data/java-signatures.txt` "
        "(`--dump-signatures` in the",
        "  same reviewed change). The snapshot is the descriptor anchor, so a later descriptor change to",
        "  an addition is still caught; an unsnapshotted addition fails the gate today;",
        "- absent from the frozen DLL export snapshot (a frozen name is adopted through `orphans`, not",
        "  `additions`);",
        "- `status: implemented` in the manifest, never a stub and never in `intentional_stubs.txt`.",
        "",
    ]
    if additions:
        lines += [
            "| Addition | Reason |",
            "|---|---|",
        ]
        for addition in additions:
            lines.append(f"| `{addition['name']}` | {addition['reason']} |")
        lines.append("")
    lines += [
        f"At this revision: **{len(additions)}** additions — **mode {mode}**.",
        "",
        "## Status audit",
        "",
        "`stub_audit.py` classifies each export body: **implemented** means the body calls crate code",
        "(`crate::…`); **stub** means a bare default return with no real call. Every stub must be listed",
        "with a reason in `renderer/tools/abi/intentional_stubs.txt`; a stub absent from that file is",
        "*unaccounted* and fails the audit.",
        "",
        "The manifest carries the same status per export. `gen_abi.py --check` fails if the manifest,",
        "the Rust source and the allowlist disagree, or if this document is stale.",
        "",
        "## Signature gate (T2)",
        "",
        "A symbol-name diff cannot see a re-signature: `int` → `long` keeps the same `Java_*` name but",
        "changes the JNI descriptor and the Rust parameter type. The gate therefore compares",
        "**descriptors**, not just names:",
        "",
        "- `renderer/tools/abi/data/java-signatures.txt` pins all 197 Java declarations as a",
        "  `javap -s`-style dump (`method(...)` + `descriptor: (args)ret`).",
        "- `gen_abi.py --check` rebuilds the descriptors from `Dx12Native.java`, compares them to the",
        "  snapshot, and also re-parses every Rust export to prove its signature shape matches the",
        "  Java/manifest contract (`--check-regen` shares the same parser).",
        "- `--check` also compares the frozen C++ bridge parameter/return types to the Java",
        "  descriptors. A known Java-vs-C++ divergence must be recorded with a reason in",
        "  `renderer/tools/abi/data/cpp-java-signature-exceptions.txt`; unlisted or stale entries fail.",
        "  A second accepted divergence is a contract decision (owner sign-off), not a routine tweak.",
        "  W7 deleted `native/`, so on a normal checkout `--check` reports `cpp_sources=0` and skips",
        "  this one comparison (the export snapshot, the manifest and the pinned",
        "  `orphan_signatures` still gate every symbol); point `--repo-root` at a",
        "  `cpp-reference-2026-12-13` worktree to run it.",
        "- `gen_abi.py --verify-javap PATH` accepts a real `javap -p -s` dump of the compiled",
        "  `Dx12Native.class` and compares it to the source-derived descriptors.",
        "",
        "`--verify-dll` remains a name/symbol-set check because `dumpbin /exports` has no descriptors;",
        "the descriptor chain is Java snapshot ↔ frozen C++ bridge types (tag checkout) → Rust export",
        "signature shape → compiled DLL.",
        "",
        "A descriptor change is an ABI v1 break. Regenerate the snapshot only for a reviewed ABI",
        "change; the review sees the descriptor diff in git.",
        "",
        "## Verification gates",
        "",
        "```powershell",
        "# contract + Java/C++/Rust signatures + status + allowlist + ABI.md (no writes)",
        "python renderer/tools/abi/gen_abi.py --check",
        "# same gate as a machine-readable report (what static.abi_contract consumes)",
        "python renderer/tools/abi/gen_abi.py --check --json",
        "# prove regeneration preserves every implemented body (no writes)",
        "python renderer/tools/abi/gen_abi.py --check-regen",
        "# source audit (exit 1 on an unaccounted stub)",
        "python renderer/tools/abi/stub_audit.py --json",
        "# optional real-class proof against a compiled Dx12Native (JDK 25)",
        "javap -p -s -classpath java-mod/build/classes/java/main com.xgdt.dx12.dx12.Dx12Native "
        "> renderer/tools/abi/data/java-signatures.javap.txt",
        "python renderer/tools/abi/gen_abi.py --verify-javap "
        "renderer/tools/abi/data/java-signatures.javap.txt",
        "```",
        "",
        f"At generation time: **{len(java)}** Java declarations (**{len(java) - len(additions)}** frozen), "
        f"**{len(java_exports)}** frozen `Java_*` exports, **{len(orphans)}** orphans,",
        f"**{len(implemented)} implemented / {len(stubs)} intentional stubs / 0 unaccounted**, and",
        "**0** descriptor differences. The old W0",
        "scaffold smoke record is historical; re-run the commands above (and `--verify-dll` against a",
        "freshly built DLL) for current evidence. No build script invokes this generator: regeneration is",
        "a manual maintenance step, never part of `cargo build` or `scripts/build-renderer.ps1`.",
        "",
        "The factory unit tier re-runs this gate as `static.abi_contract` (`python factory/cli.py",
        "check-static`): it pins the frozen count, the reviewed exception list, zero unlisted/stale",
        f"entries, the descriptor chain and `additions={len(additions)} mode={mode}`.",
        "",
        "## Counts",
        "",
        "| Target crate | exports | implemented | intentional stubs |",
        "|---|---|---|---|",
    ]
    for crate, count in by_crate.items():
        lines.append(
            f"| `{crate}` | {count} | {impl_by_crate[crate]} | {count - impl_by_crate[crate]} |"
        )
    lines += [
        "",
        "| Target wave | exports | implemented | intentional stubs |",
        "|---|---|---|---|",
    ]
    for wave, count in by_wave.items():
        lines.append(f"| {wave} | {count} | {impl_by_wave[wave]} | {count - impl_by_wave[wave]} |")
    lines += [
        "",
        "Waves follow `docs/PRODUCT.md` §7: W1 pure leaves, W2 device/heaps/command layer,",
        "W3 raster/HUD/blit passes, W4 DXR/RT, W5 FFX, W6 integration/parity. The wave is the generated",
        "file assignment, **not** a stub marker: implemented exports live in `w2.rs` through `w6.rs`.",
        "",
        "W1 owns no JNI export: its deliverables (math, 26.4 packed-vertex decode, stride/format and",
        "descriptor contract types, diagnostics sink) are library code with no Java entry point. The",
        "first exported behaviour lands in W2.",
        "",
        "## Findings",
        "",
        "### Orphan exports (no Java declaration)",
        "",
        "| Export | C++ JNI signature | Status | Current C++ semantics | Disposition |",
        "|---|---|---|---|---|",
    ]
    for m in orphans:
        sig = f"`{cpp_sig(m.cpp)}`" if m.cpp else "?"
        lines.append(
            f"| `{m.name}` | {sig} | {status_cell(m)} | {m.semantics} | {orphan_disposition(m)} |"
        )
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
        "### Intentional stubs",
        "",
        f"**{len(stubs)}** exports are deliberate ABI v1 stubs. Each has a reason in",
        "`renderer/tools/abi/intentional_stubs.txt`; `--check` fails if this table and the allowlist drift.",
        "",
        "| Export | Reason | Target crate | Wave | Java callers |",
        "|---|---|---|---|---|",
    ]
    for m in sorted(stubs, key=lambda x: x.name):
        reason = allowlist.get(m.name, "MISSING REASON")
        lines.append(f"| `{m.name}` | {reason} | `{m.crate}` | {m.wave} | {callers.get(m.name, 0)} |")
    lines += [
        "",
        "### Declared but never called (adapter reachability, not status)",
        "",
        f"**{len(uncalled)} of {len(methods)}** exports have zero `Dx12Native.<method>` call sites outside",
        "the declaration class. That is an adapter/product-path fact, not a stub classification:",
        f"{len(uncalled_implemented)} of these are implemented in Rust and {len(uncalled_stubs)} are",
        "intentional stubs. Counts below are a static grep of `java-mod/src/main/java` at this commit.",
        "",
        "| Export | Status | Java call sites | Target crate | Wave | Note |",
        "|---|---|---|---|---|---|",
    ]
    for m in uncalled:
        lines.append(
            f"| `{m.name}` | {status_cell(m)} | 0 | `{m.crate}` | {m.wave} | {m.notes or '—'} |"
        )
    lines += [
        "",
        "### Contract invariants",
        "",
        f"**{len(java)}** Java declarations (**{len(java) - len(additions)}** frozen + "
        f"**{len(additions)}** v2 additions) + **{len(orphans)}** orphan exports = "
        f"**{len(java_exports)}** frozen `Java_*` exports, in **mode {mode}**. `--check` fails if the",
        "Java list, the frozen export snapshot and the manifest disagree. Older revisions claimed 173",
        "exports; that figure is stale. `AGENTS.md` and `docs/PRODUCT.md` both state the current",
        "197 / 199 contract.",
        "",
        "The orphan symbols have no Java caller in this tree. They are retained for symbol parity with",
        "the oracle: one is implemented (`dx12DrawIndexedIndirectCount`) and one is an intentional stub",
        "(`dx12RtGbufferWaterMask`). Changing either requires a Java-side contract change.",
        "",
        "## Regeneration",
        "",
        "The generator is merge-safe by design. It parses every existing export body and:",
        "",
        "1. **preserves** an implemented body (and its comment block) byte-for-byte;",
        "2. **refreshes** only canonical generated stubs;",
        "3. **fails** if a manifest `status: stub` entry has a wired body, if a signature no longer",
        "   matches the Java/C++ contract, if an implemented body is missing, or if an export would",
        "   have to move between wave files.",
        "",
        "```powershell",
        "# refresh the raw DLL export snapshot (MSVC build tools / dumpbin required)",
        "python renderer/tools/abi/gen_abi.py --dump-exports",
        "# refresh the Java descriptor snapshot (reviewed ABI changes only)",
        "python renderer/tools/abi/gen_abi.py --dump-signatures",
        "# regenerate docs only (never touches Rust)",
        "python renderer/tools/abi/gen_abi.py --doc-only",
        "# regenerate docs + exports; implemented bodies are preserved",
        "python renderer/tools/abi/gen_abi.py",
        "# contract/status/doc gate (no writes; fails on drift)",
        "python renderer/tools/abi/gen_abi.py --check",
        "# prove the next regeneration would not clobber wired code (no writes)",
        "python renderer/tools/abi/gen_abi.py --check-regen",
        "# build the cdylib and diff its exports against the frozen C++ DLL",
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1",
        "python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll",
        "```",
        "",
        "The checked-in raw dump is `renderer/tools/abi/data/cpp-exports.txt`; the curated metadata",
        "(semantics, target crate, target wave, status) is `renderer/tools/abi/abi_manifest.json`.",
        "A status change is a reviewed change: update the manifest, the allowlist (if the status is",
        "`stub`) and this document together; `--check` enforces all three.",
        "",
        "## Java contract notes",
        "",
        "- All declarations are `public static native`, so the second JNI argument is always the class",
        "  (`JClass`), never `this` (`JObject`).",
        "- `String` marshals as a JNI UTF-8 `jstring` (`NewStringUTF` on the C++ side). Java callers log",
        "  these strings, so a null stub degrades to a log line rather than an exception.",
        "- `ByteBuffer` (`dx12MapBuffer`) is a direct buffer over mapped D3D12 memory",
        "  (`NewDirectByteBuffer`); the buffer borrows the mapping, so `dx12UnmapBuffer` must stay paired.",
        "- Array parameters (`float[] camera` = 86 floats, descriptor `int[]`/`long[]` parallel arrays) are",
        "  borrowed for the call only. The callee must never infer a binding count from array length",
        "  (`dx12PushDescriptors` passes `count` explicitly for exactly this reason).",
        "- Handles (`long`) are raw COM / `Dx12Object*` pointers. `0` means absent; validity ends with the",
        "  owning Java object or native resource. The Rust renderer keeps the same rule (`redstone-abi`).",
        "- `dx12RtGbufferWaterMask(long)` is an intentional orphan stub, superseded by the `waterMask`",
        "  parameter of `dx12RtGbufferFrame`.",
        "- Java `boolean` maps to JNI `jboolean` (unsigned 8-bit), so Rust code must return `JNI_FALSE`",
        "  (0) or `JNI_TRUE`, not a Rust `bool`.",
        "",
        "## Inventory",
        "",
        "| # | Java symbol | Status | Java declaration | JNI signature | C++ semantics (frozen) | Target crate | Wave | Java callers |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for i, m in enumerate(methods, 1):
        decl = f"`{java_sig(m.java)}`" if m.java else "— (no Java declaration)"
        sig = f"`{jni_sig(m.java)}`" if m.java else (f"`{cpp_sig(m.cpp)}`" if m.cpp else "?")
        lines.append(
            f"| {i} | `{m.name}` | {status_cell(m)} | {decl} | {sig} | {m.semantics} | "
            f"`{m.crate}` | {m.wave} | {callers.get(m.name, 0)} |"
        )
    lines.append("")
    return "\n".join(lines)


def emit_doc(
    methods: list[Method],
    doc_path: Path,
    java_exports: list[str],
    other_exports: list[str],
    callers: dict[str, int],
    statuses: dict[str, str],
    allowlist: dict[str, str],
    additions: list[dict] | None = None,
) -> None:
    doc_path.parent.mkdir(parents=True, exist_ok=True)
    doc_path.write_text(
        render_doc(
            methods,
            java_exports,
            other_exports,
            callers,
            statuses,
            allowlist,
            additions,
        ),
        encoding="utf-8",
    )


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


def load_cpp_bridges(repo: Path, manifest: dict) -> tuple[dict[str, CppExport], int]:
    """Frozen C++ bridge signatures, plus the number of translation units parsed.

    W7 deleted `native/`, so a normal checkout has no C++ bridge source: the
    snapshot (`data/cpp-exports.txt`) and the manifest remain the ABI source of
    truth. The two orphan symbols have no Java declaration, so their frozen
    signatures live in the manifest's `orphan_signatures` block instead of being
    parsed from the deleted tree. When the tree *is* present (a tag checkout), it
    wins and the C++/Java signature gate runs for real.
    """
    sources = sorted((repo / "native" / "src").glob("jni_bridge*.cpp"))
    bridges = parse_cpp_bridges(sources)
    for name, signature in (manifest.get("orphan_signatures") or {}).items():
        bridges.setdefault(
            name,
            CppExport(
                name=name,
                ret=signature["ret"],
                params=[tuple(param) for param in signature.get("params", [])],
                body=[],
                source="abi_manifest.json (frozen at cpp-reference-2026-12-13)",
            ),
        )
    return bridges, len(sources)


def verify_dll(path: Path, expected: list[str], additions: list[dict] | None = None) -> int:
    additions = additions or []
    names, _ = parse_all_exports(run_dumpbin(path))
    missing = sorted(set(expected) - set(names))
    extra = sorted(set(names) - set(expected))
    print(
        f"expected={len(expected)} actual={len(names)} missing={len(missing)} "
        f"extra={len(extra)} additions={len(additions)}"
    )
    for addition in additions:
        print(f"ADDITION {SYMBOL_PREFIX}{addition['name']} # {addition['reason']}")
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
    ap.add_argument(
        "--signatures",
        type=Path,
        default=Path("renderer/tools/abi/data/java-signatures.txt"),
    )
    ap.add_argument(
        "--cpp-signature-exceptions",
        type=Path,
        default=Path("renderer/tools/abi/data/cpp-java-signature-exceptions.txt"),
    )
    ap.add_argument("--manifest", type=Path, default=Path("renderer/tools/abi/abi_manifest.json"))
    ap.add_argument("--doc", type=Path, default=Path("renderer/docs/ABI.md"))
    ap.add_argument("--native-src", type=Path, default=Path("renderer/crates/native/src"))
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--check-regen", action="store_true")
    ap.add_argument("--doc-only", action="store_true")
    ap.add_argument("--dump-signatures", action="store_true")
    ap.add_argument("--verify-javap", type=Path)
    ap.add_argument("--survey", action="store_true")
    ap.add_argument("--dump-exports", action="store_true")
    ap.add_argument(
        "--dll",
        type=Path,
        default=Path("native/out/dx12_mc.dll"),
        help="with --dump-exports: the frozen C++ DLL to dump (tag checkout path)",
    )
    ap.add_argument("--verify-dll", type=Path)
    ap.add_argument(
        "--json",
        action="store_true",
        help="with --check, print a machine-readable contract report (success only)",
    )
    args = ap.parse_args()

    repo = args.repo_root
    exports_path = repo / args.exports
    if args.dump_exports:
        dump_exports(repo / args.dll, exports_path)

    java = parse_java(repo / args.java)
    java_exports, other_exports = parse_all_exports(exports_path.read_text(encoding="utf-8"))
    manifest = load_manifest(repo / args.manifest)
    cpp, cpp_sources = load_cpp_bridges(repo, manifest)

    if args.dump_signatures:
        signatures_path = repo / args.signatures
        signatures_path.parent.mkdir(parents=True, exist_ok=True)
        signatures_path.write_text(render_signature_dump(java), encoding="utf-8")
        print(
            "WARNING: rewrote the ABI v1 descriptor snapshot; "
            "only do this for a reviewed ABI change.",
            file=sys.stderr,
        )
        print(f"wrote {signatures_path} ({len(java)} Java descriptors)")
        return 0

    if args.verify_javap:
        expected = {name: jni_sig(method) for name, method in java.items()}
        actual = parse_signature_dump(read_text_auto(args.verify_javap))
        problems = [
            f"{name}: source {expected[name]} != javap {actual[name]}"
            for name in sorted(set(expected) & set(actual))
            if expected[name] != actual[name]
        ]
        problems += [
            f"javap missing: {name} {expected[name]}"
            for name in sorted(set(expected) - set(actual))
        ]
        problems += [
            f"javap extra native: {name} {actual[name]}"
            for name in sorted(set(actual) - set(expected))
        ]
        if problems:
            raise SystemExit("javap signature mismatch:\n  " + "\n  ".join(problems))
        print(f"javap OK java={len(java)} descriptors={len(actual)}")
        return 0

    if args.verify_dll:
        additions = load_additions(manifest)
        expected = list(java_exports) + [
            SYMBOL_PREFIX + addition["name"] for addition in additions
        ]
        return verify_dll(args.verify_dll, expected, additions)

    if args.survey:
        survey(java, cpp, java_exports)
        return 0

    declaration_classes, prefixes = declaration_prefixes(manifest)
    additions = load_additions(manifest)
    methods = build_methods(manifest, java, cpp, java_exports, additions)
    allowlist = stub_audit.load_allowlist(INTENTIONAL_STUBS)
    snapshot = validate_signatures(java, repo / args.signatures)
    validate_additions(additions, java, java_exports, snapshot)
    validate_addition_status(additions, methods, allowlist)
    statuses = require_status_agreement(
        methods, repo / args.native_src, allowlist, prefixes
    )
    cpp_exceptions = load_reason_list(
        repo / args.cpp_signature_exceptions, "C++/Java signature exceptions"
    )
    cpp_report: dict = {}
    if cpp_sources:
        checked_cpp = validate_cpp_signatures(java, cpp, cpp_exceptions, cpp_report)
    else:
        # W7 deleted the frozen C++ tree, so there is no bridge translation unit to
        # compare types against. The export snapshot, the manifest and the pinned
        # orphan signatures above still gate the contract; a `cpp-reference-2026-12-13`
        # checkout (--repo-root, or a worktree) restores the full comparison.
        checked_cpp = 0
    orphans = [m for m in methods if m.java is None]
    implemented = sum(1 for m in methods if statuses[m.name] == "implemented")
    stubs = len(methods) - implemented
    mode = "v2" if additions else "v1"
    addition_names = [addition["name"] for addition in additions]

    if args.check:
        try:
            plan = plan_export_files(methods, repo / args.native_src, statuses)
        except ExportPlanningError as exc:
            raise SystemExit(f"ABI signature/regeneration drift: {exc}") from exc
        callers = count_java_callers(repo / args.java_root, [m.name for m in methods])
        expected_doc = render_doc(
            methods,
            java_exports,
            other_exports,
            callers,
            statuses,
            allowlist,
            additions,
        )
        doc_path = repo / args.doc
        if not doc_path.exists():
            raise SystemExit(f"ABI doc missing: {doc_path} (run `gen_abi.py --doc-only`)")
        if doc_path.read_text(encoding="utf-8") != expected_doc:
            raise SystemExit(
                f"ABI doc is stale: {doc_path} (run `gen_abi.py --doc-only`)"
            )
        report = {
            "ok": True,
            "javaNatives": len(java),
            "frozenExports": len(java_exports),
            "otherExports": len(other_exports),
            "manifest": len(methods),
            "orphans": len(orphans),
            "implemented": implemented,
            "stubs": stubs,
            "unaccounted": 0,
            "signatures": len(java),
            "snapshot": len(snapshot),
            "cppSigs": checked_cpp,
            "cppSigExceptions": sorted(cpp_exceptions),
            "cppSigUnlisted": len(cpp_report.get("unlisted", [])),
            "cppSigStale": len(cpp_report.get("stale", [])),
            "additions": addition_names,
            "additionsMode": mode,
            "doc": "fresh",
            "regen": "safe",
            "declarationClasses": declaration_classes,
            "cppSources": cpp_sources,
        }
        if args.json:
            print(json.dumps(report, indent=2))
        else:
            additions_token = f"additions={len(additions)}"
            if addition_names:
                additions_token += " names=" + ",".join(addition_names)
            source_note = (
                "" if cpp_sources else " (frozen C++ tree absent; snapshot + manifest only)"
            )
            print(
                f"OK java={len(java)} exports={len(java_exports)} manifest={len(methods)} "
                f"orphans={len(orphans)} implemented={implemented} stubs={stubs} "
                f"unaccounted=0 signatures={len(java)} cpp_sigs={checked_cpp} "
                f"cpp_sig_exceptions={len(cpp_exceptions)} {additions_token} mode={mode} "
                f"doc=fresh regen=safe "
                f"cpp_sources={cpp_sources}{source_note}"
            )
        return 0

    if args.check_regen:
        try:
            plan = plan_export_files(methods, repo / args.native_src, statuses)
        except ExportPlanningError as exc:
            raise SystemExit(f"regeneration would clobber code: {exc}") from exc
        print(
            f"regen OK preserve_implemented={plan.preserved_implemented} "
            f"refresh_stubs={plan.refreshed_stubs} add_stubs={plan.added_stubs} "
            f"custom_stubs={plan.custom_stubs} changed_files={len(plan.changed_files)} "
            "(stub refreshes only)"
        )
        return 0

    callers = count_java_callers(repo / args.java_root, [m.name for m in methods])
    plan: ExportPlan | None = None
    if not args.doc_only:
        try:
            plan = plan_export_files(methods, repo / args.native_src, statuses)
        except ExportPlanningError as exc:
            raise SystemExit(f"regeneration would clobber code: {exc}") from exc
    emit_doc(
        methods,
        repo / args.doc,
        java_exports,
        other_exports,
        callers,
        statuses,
        allowlist,
        additions,
    )
    print(f"wrote {repo / args.doc} ({implemented} implemented, {stubs} intentional stubs)")
    if plan is not None:
        write_export_plan(plan, methods, repo / args.native_src)
        print(
            f"wrote {repo / args.native_src / 'exports'} "
            f"(preserved {plan.preserved_implemented} implemented, "
            f"refreshed {plan.refreshed_stubs} stubs, added {plan.added_stubs})"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
