#!/usr/bin/env python3
"""Audit Rust JNI exports for bare stubs.

ABI presence is not implementation. This scans the generated export files and
classifies each export as implemented or a bare default return. Product exports
must either be implemented or listed in ``intentional_stubs.txt`` with a reason.

The JNI symbol prefix is a function of the declaration class (ABI v2 allows a
second class), so it is parameterised rather than hardcoded. The declaration
classes come from ``abi_manifest.json`` (``declaration_classes``) plus any
``--class`` / ``--prefix`` arguments. A ``Java_*`` export whose prefix matches
no declaration class is reported as ``UNREGISTERED`` and fails the audit: a
second class can never be invisible just because its prefix is unknown.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

TOOL_DIR = Path(__file__).resolve().parent
DEFAULT_MANIFEST = TOOL_DIR / "abi_manifest.json"

JNI_CLASS = "com.xgdt.dx12.dx12.Dx12Native"

# Any `Java_*` export, regardless of which class it belongs to. An export whose
# prefix matches no registered class is its own failure state (UNREGISTERED),
# so it cannot be skipped silently.
JAVA_FUNC = re.compile(r'pub\s+extern\s+"system"\s+fn\s+(Java_\w+)\s*\(')
# A typed-failure stub may return a documented negative sentinel (``-1``: no slot / no region /
# unavailable frame) instead of ``0``; anything else non-default still counts as a wired body.
DEFAULT = re.compile(
    r"Ok\(\s*(?:JNI_FALSE|0|-[1-9]\d*|0\.0|std::ptr::null_mut\(\)|false|\(\))\s*\)",
)
COMMENT = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)
# A real body reaches into the renderer; a stub only returns a default.
REAL_CALL = re.compile(r"\b(?:crate::|bridge::|state::|ffx::|gpu::|rt::|mode::)\w")

_MANGLED = {".": "_", "/": "_", "_": "_1", ";": "_2", "[": "_3"}


def jni_prefix_for_class(fqn: str) -> str:
    """Return the JNI symbol prefix for a fully-qualified Java class name.

    Applies the JVMS name mangling (``.``/``/`` -> ``_``, ``_`` -> ``_1``,
    ``;`` -> ``_2``, ``[`` -> ``_3``) so a class containing an underscore gets
    the escaped prefix the JVM will actually look up instead of a prefix that
    silently matches nothing.
    """
    fqn = fqn.strip()
    if not fqn or not re.fullmatch(r"[A-Za-z_$][\w$]*(\.[A-Za-z_$][\w$]*)*", fqn):
        raise ValueError(f"not a Java class name: {fqn!r}")
    mangled: list[str] = []
    for ch in fqn:
        if ch in _MANGLED:
            mangled.append(_MANGLED[ch])
        elif ch.isascii():
            mangled.append(ch)
        else:
            raise ValueError(
                f"non-ASCII Java class name {fqn!r} is not supported by this audit; "
                "register the mangled prefix with --prefix instead"
            )
    return "Java_" + "".join(mangled) + "_"


DEFAULT_PREFIX = jni_prefix_for_class(JNI_CLASS)


def split_body(text: str, start: int) -> str:
    brace = text.find("{", start)
    if brace < 0:
        return ""
    depth = 0
    for i in range(brace, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return text[brace + 1 : i]
    return text[brace + 1 :]


def normalize_prefixes(prefixes) -> tuple[str, ...]:
    """Validate and de-duplicate raw JNI prefixes (longest first for matching)."""
    out: list[str] = []
    for prefix in prefixes:
        prefix = str(prefix)
        if not prefix.startswith("Java_") or not prefix.endswith("_") or len(prefix) <= 6:
            raise ValueError(f"not a JNI symbol prefix: {prefix!r}")
        if prefix not in out:
            out.append(prefix)
    if not out:
        out.append(DEFAULT_PREFIX)
    return tuple(sorted(out, key=len, reverse=True))


def match_prefix(symbol: str, prefixes: tuple[str, ...]) -> tuple[str, str] | None:
    """Split a `Java_*` symbol into (declaration prefix, method name)."""
    for prefix in prefixes:
        if symbol.startswith(prefix) and len(symbol) > len(prefix):
            return prefix, symbol[len(prefix) :]
    return None


def audit(
    exports_dir: Path, prefixes: tuple[str, ...] | list[str] | None = None
) -> list[tuple[str, str, str]]:
    """Classify every export body.

    Returns ``(file, name, state)`` rows. ``name`` is the method name for a
    registered prefix and the full unmangled symbol for an ``UNREGISTERED``
    one. States: ``impl``, ``STUB``, ``UNREGISTERED``.
    """
    active = normalize_prefixes(prefixes or (DEFAULT_PREFIX,))
    rows: list[tuple[str, str, str]] = []
    for path in sorted(exports_dir.glob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for match in JAVA_FUNC.finditer(text):
            symbol = match.group(1)
            body = split_body(text, match.end())
            # Ignore comments so a note mentioning crate:: cannot mask a stub.
            code = COMMENT.sub("", body)
            # A body that calls a bridge/state/ffx/gpu function is implemented.
            implemented = bool(REAL_CALL.search(code))
            # A bare stub has a default return and no real call.
            bare = bool(DEFAULT.search(code)) and not implemented
            state = "STUB" if bare else "impl"
            matched = match_prefix(symbol, active)
            if matched is None:
                rows.append((path.name, symbol, "UNREGISTERED"))
            else:
                rows.append((path.name, matched[1], state))
    return rows


def load_allowlist(path: Path) -> dict[str, str]:
    """Parse intentional_stubs.txt into {export: reason}."""
    allow: dict[str, str] = {}
    if not path.exists():
        return allow
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, _, reason = line.partition("#")
        name = name.strip()
        if not name:
            continue
        if name in allow:
            raise SystemExit(f"duplicate intentional stub entry: {name}")
        allow[name] = reason.strip()
    return allow


def load_declaration_classes(manifest_path: Path | None = None) -> list[str]:
    """Read the declared Java classes from abi_manifest.json."""
    path = manifest_path or DEFAULT_MANIFEST
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    classes = data.get("declaration_classes")
    if classes is None:
        classes = [data["java_class"]] if data.get("java_class") else []
    if not isinstance(classes, list) or not all(isinstance(c, str) for c in classes):
        raise SystemExit(f"{path}: declaration_classes must be a list of class names")
    return [c for c in classes if c.strip()]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--exports",
        type=Path,
        default=TOOL_DIR.parents[1] / "crates/native/src/exports",
    )
    parser.add_argument(
        "--allow",
        type=Path,
        default=TOOL_DIR / "intentional_stubs.txt",
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help="manifest whose declaration_classes define the known JNI prefixes",
    )
    parser.add_argument(
        "--class",
        dest="classes",
        action="append",
        default=[],
        help="extra Java declaration class FQN (repeatable)",
    )
    parser.add_argument(
        "--prefix",
        action="append",
        default=[],
        help="extra raw JNI symbol prefix (repeatable; for exotic mangling)",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    classes = load_declaration_classes(args.manifest) + args.classes
    derived = [jni_prefix_for_class(c) for c in classes]
    try:
        prefixes = normalize_prefixes(derived + args.prefix)
    except ValueError as exc:
        raise SystemExit(str(exc)) from exc

    rows = audit(args.exports, prefixes)
    allow = load_allowlist(args.allow)

    stubs = [(f, n) for f, n, s in rows if s == "STUB"]
    unregistered = [(f, n) for f, n, s in rows if s == "UNREGISTERED"]
    unknown = [(f, n) for f, n in stubs if n not in allow]
    if args.json:
        print(
            json.dumps(
                {
                    "exports": len(rows),
                    "implemented": sum(1 for _, _, s in rows if s == "impl"),
                    "stubs": len(stubs),
                    "intentional": len(stubs) - len(unknown),
                    "unaccounted": [{"file": f, "export": n} for f, n in unknown],
                    "classes": classes,
                    "prefixes": list(prefixes),
                    "unregistered": [
                        {"file": f, "symbol": n} for f, n in unregistered
                    ],
                },
                indent=2,
            )
        )
    else:
        print(
            f"exports={len(rows)} implemented="
            f"{sum(1 for _, _, s in rows if s == 'impl')} stubs={len(stubs)}"
        )
        for f, n in unregistered:
            print(f"UNREGISTERED {f}: {n}")
        for f, n in unknown:
            print(f"UNACCOUNTED {f}: {n}")
        for n, reason in sorted(allow.items()):
            print(f"intentional {n}: {reason}")
    return 1 if unknown or unregistered else 0


if __name__ == "__main__":
    sys.exit(main())
