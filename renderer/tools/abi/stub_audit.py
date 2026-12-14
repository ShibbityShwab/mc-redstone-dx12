#!/usr/bin/env python3
"""Audit Rust JNI exports for bare stubs.

ABI presence is not implementation. This scans the generated export files and
classifies each export as implemented or a bare default return. Product exports
must either be implemented or listed in ``intentional_stubs.txt`` with a reason.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

FUNC = re.compile(
    r'pub\s+extern\s+"system"\s+fn\s+Java_com_xgdt_dx12_dx12_Dx12Native_(\w+)\s*\(',
)
DEFAULT = re.compile(
    r"Ok\(\s*(?:JNI_FALSE|0|0\.0|std::ptr::null_mut\(\)|false|\(\))\s*\)",
)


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


def audit(exports_dir: Path) -> list[tuple[str, str, str]]:
    rows: list[tuple[str, str, str]] = []
    for path in sorted(exports_dir.glob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for match in FUNC.finditer(text):
            name = match.group(1)
            body = split_body(text, match.end())
            # A body that calls a bridge/state/ffx/gpu function is implemented.
            implemented = bool(
                re.search(r"\b(?:crate::|bridge::|state::|ffx::|gpu::|rt::|mode::)\w", body)
            )
            # A bare stub has a default return and no real call.
            bare = bool(DEFAULT.search(body)) and not implemented
            rows.append((path.name, name, "STUB" if bare else "impl"))
    return rows


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--exports",
        type=Path,
        default=Path(__file__).resolve().parents[2] / "crates/native/src/exports",
    )
    parser.add_argument(
        "--allow",
        type=Path,
        default=Path(__file__).resolve().parent / "intentional_stubs.txt",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    rows = audit(args.exports)
    allow: dict[str, str] = {}
    if args.allow.exists():
        for line in args.allow.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            name, _, reason = line.partition("#")
            allow[name.strip()] = reason.strip()

    stubs = [(f, n) for f, n, s in rows if s == "STUB"]
    unknown = [(f, n) for f, n in stubs if n not in allow]
    if args.json:
        import json

        print(
            json.dumps(
                {
                    "exports": len(rows),
                    "implemented": len(rows) - len(stubs),
                    "stubs": len(stubs),
                    "intentional": len(stubs) - len(unknown),
                    "unaccounted": [{"file": f, "export": n} for f, n in unknown],
                },
                indent=2,
            )
        )
    else:
        print(f"exports={len(rows)} implemented={len(rows) - len(stubs)} stubs={len(stubs)}")
        for f, n in unknown:
            print(f"UNACCOUNTED {f}: {n}")
        for n, reason in sorted(allow.items()):
            print(f"intentional {n}: {reason}")
    return 1 if unknown else 0


if __name__ == "__main__":
    sys.exit(main())
