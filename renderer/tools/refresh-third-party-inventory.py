#!/usr/bin/env python3
"""Refresh the pinned Cargo third-party inventory (developer tool).

Runs ``cargo metadata --locked --offline`` and reads the local crates.io
registry cache to re-derive ``renderer/third-party/packages.json``. It never
touches the network: ``--offline`` makes a missing registry cache a hard error.
It does not edit the canonical licence texts or the generated notice outputs;
run ``gen-third-party-notices.py --write`` afterwards.

Use this only when ``renderer/Cargo.lock`` changes. The normal build and the
notice generator do not need Cargo, the registry or Python package downloads.
"""

from __future__ import annotations

import glob
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

RENDERER = Path(__file__).resolve().parents[1]
OUT = RENDERER / "third-party" / "packages.json"
LICENSE_ORDER = ["Apache-2.0", "MIT", "Unicode-3.0", "Unlicense"]

# The three jni-rs crates publish no LICENSE file in their crates.io tarball.
# Their copyright lines are from the upstream repositories at the pinned tags.
OVERRIDES = {
    ("jni", "0.22.4"): {
        "copyright": "Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors",
        "copyright_source": "https://github.com/jni-rs/jni-rs/blob/v0.22.4/LICENSE-MIT",
        "notes": "The crates.io tarball ships no LICENSE file; text and copyright were taken from the upstream repository at tag v0.22.4.",
    },
    ("jni-macros", "0.22.4"): {
        "copyright": "Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors",
        "copyright_source": "https://github.com/jni-rs/jni-rs/blob/v0.22.4/LICENSE-MIT",
        "notes": "The crates.io tarball ships no LICENSE file; text and copyright were taken from the upstream repository at tag v0.22.4 (same workspace as jni).",
    },
    ("jni-sys-macros", "0.4.1"): {
        "copyright": "Copyright (c) 2015 The rust-jni-sys Developers",
        "copyright_source": "https://github.com/jni-rs/jni-sys/blob/v0.4.1/LICENSE-MIT",
        "notes": "The crates.io tarball ships no LICENSE file; text and copyright were taken from the upstream repository at tag v0.4.1.",
    },
}


def normalise(data: bytes) -> str:
    text = data.decode("utf-8-sig")
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return text.rstrip("\n") + "\n"


def text_sha(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def license_ids(expression: str) -> list[str]:
    found = [
        spdx
        for spdx in LICENSE_ORDER
        if re.search(r"(?<![A-Za-z0-9.-])" + re.escape(spdx) + r"(?![A-Za-z0-9.-])", expression)
    ]
    if not found:
        raise SystemExit(f"unknown licence expression: {expression!r}")
    return found


def elected(expression: str) -> str:
    ids = license_ids(expression)
    chosen = ["MIT"] if "MIT" in ids else ids[:1]
    if "Unicode-3.0" in ids and "Unicode-3.0" not in chosen:
        chosen.append("Unicode-3.0")
    return " AND ".join(chosen)


def copyright_line(text: str) -> str | None:
    for line in text.splitlines():
        stripped = line.strip()
        if not re.match(r"(?i)^copyright\b", stripped):
            continue
        if "[yyyy]" in stripped or "{yyyy}" in stripped:
            continue
        if re.match(r"(?i)^copyright (\(c\)|©|20\d\d)", stripped):
            return stripped
    return None


def main() -> int:
    proc = subprocess.run(
        ["cargo", "metadata", "--locked", "--offline", "--format-version", "1"],
        cwd=RENDERER,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="strict",
    )
    if proc.returncode != 0:
        print(proc.stderr, file=sys.stderr)
        raise SystemExit(
            "cargo metadata --locked --offline failed; the pinned inventory was not refreshed. "
            "Populate the local crates.io registry cache first (cargo fetch) or keep the existing pin."
        )
    meta = json.loads(proc.stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    lock = tomllib.loads((RENDERER / "Cargo.lock").read_text(encoding="utf-8"))
    lock_pkgs = {
        (p["name"], p["version"]): p
        for p in lock["package"]
        if p.get("source", "").startswith("registry+")
    }

    def is_proc(pkg: dict) -> bool:
        return any("proc-macro" in (t.get("kind") or []) for t in pkg.get("targets") or [])

    runtime: set[str] = set()
    build: set[str] = set()
    seen: set[tuple[str, str]] = set()
    stack = [(p["id"], "runtime") for p in meta["packages"] if not p.get("source")]
    seen.update(stack)
    while stack:
        pid, mode = stack.pop()
        (runtime if mode == "runtime" else build).add(pid)
        pkg = packages[pid]
        next_mode = "build" if (mode == "build" or is_proc(pkg)) else "runtime"
        for dep in nodes[pid]["deps"]:
            kinds = dep.get("dep_kinds") or []
            dep_build = bool(kinds) and all(k.get("kind") == "build" for k in kinds)
            nm = "build" if (next_mode == "build" or dep_build) else "runtime"
            key = (dep["pkg"], nm)
            if key not in seen:
                seen.add(key)
                stack.append(key)

    def role_of(pkg: dict) -> str:
        if is_proc(pkg):
            return "proc-macro (build-time)"
        if pkg["id"] in runtime:
            return "linked"
        if pkg["id"] in build:
            return "build-time"
        return "unreachable"

    records = []
    for pkg in sorted(
        (p for p in meta["packages"] if p.get("source")),
        key=lambda p: (p["name"], p["version"]),
    ):
        name, version = pkg["name"], pkg["version"]
        src_dir = Path(pkg["manifest_path"]).parent
        files: list[Path] = []
        for pattern in ("LICENSE*", "LICENCE*", "COPYING*", "UNLICENSE*", "license-*"):
            files.extend(Path(f) for f in glob.glob(str(src_dir / pattern)))
        files = sorted({f for f in files if f.is_file()})

        def copyright_rank(path: Path) -> tuple[int, str]:
            filename = path.name.lower()
            if "mit" in filename:
                return (0, filename)
            if "unicode" in filename or "unlicense" in filename:
                return (1, filename)
            if "copying" in filename:
                return (2, filename)
            return (3, filename)

        license_files = []
        for path in files:
            text = normalise(path.read_bytes())
            license_files.append({"name": path.name, "sha256": text_sha(text)})
        copyright = None
        copyright_source = None
        for path in sorted(files, key=copyright_rank):
            candidate = copyright_line(normalise(path.read_bytes()))
            if candidate and copyright is None:
                copyright = candidate
                copyright_source = path.name

        declared = pkg["license"]
        record = {
            "name": name,
            "version": version,
            "declared": declared,
            "declared_normalised": "Unlicense OR MIT" if declared == "Unlicense/MIT" else declared,
            "elected": elected(declared),
            "licenses": license_ids(declared),
            "role": role_of(pkg),
            "source": pkg["source"],
            "checksum": lock_pkgs[(name, version)].get("checksum", ""),
            "crates_io": f"https://crates.io/crates/{name}/{version}",
            "repository": pkg.get("repository"),
            "authors": pkg.get("authors") or [],
            "copyright": copyright,
            "copyright_source": copyright_source,
            "license_files": license_files,
        }
        if (name, version) in OVERRIDES:
            record.update(OVERRIDES[(name, version)])
            record["license_files"] = license_files
        elif not license_files:
            print(
                f"WARNING: {name} {version} ships no licence file and has no "
                "attribution override; record its upstream copyright manually",
                file=sys.stderr,
            )
        if declared == "Unlicense/MIT":
            record["notes"] = (
                "The published Cargo.toml expression `Unlicense/MIT` is not valid SPDX; "
                "it is interpreted as `Unlicense OR MIT` and MIT is elected."
            )
        records.append(record)

    old = json.loads(OUT.read_text(encoding="utf-8")) if OUT.is_file() else {}
    manifest = tomllib.loads((RENDERER / "Cargo.toml").read_text(encoding="utf-8"))
    declared_in_manifest = manifest.get("workspace", {}).get("package", {}).get("license")
    workspace_licence = dict(
        old.get(
            "workspace_licence",
            {
                "correct_spdx": "MIT OR Apache-2.0",
                "status": "decision documented in docs/LICENSING-2026-12-14.md",
                "decision_record": "docs/LICENSING-2026-12-14.md",
            },
        )
    )
    if declared_in_manifest:
        workspace_licence["declared_in_cargo_toml"] = declared_in_manifest
    workspace_licence.setdefault("declared_in_cargo_toml", "MIT")
    workspace_licence.setdefault("correct_spdx", "MIT OR Apache-2.0")
    workspace_licence.setdefault("decision_record", "docs/LICENSING-2026-12-14.md")
    licenses = {}
    for spdx, meta_text in (old.get("licenses") or {}).items():
        path = RENDERER / "third-party" / meta_text["file"]
        licenses[spdx] = {
            "file": meta_text["file"],
            "url": meta_text["url"],
            "sha256": text_sha(normalise(path.read_bytes())),
        }
    if not licenses:
        raise SystemExit("existing packages.json has no licence texts; run the initial harvest first")

    data = {
        "schema": 1,
        "generated_by": "renderer/tools/refresh-third-party-inventory.py",
        "scope": {
            "workspace": "renderer/",
            "lockfile": "renderer/Cargo.lock",
            "workspace_packages": len([p for p in meta["packages"] if not p.get("source")]),
            "registry_packages": len(records),
            "election_policy": (
                "For OR expressions the distributor elects MIT (the least restrictive branch); "
                "AND terms such as Unicode-3.0 are retained. All texts named by the declared "
                "expression are still included in the bundle."
            ),
        },
        "workspace_licence": workspace_licence,
        "licenses": licenses,
        "packages": records,
    }
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(records)} registry packages); now run gen-third-party-notices.py --write")
    return 0


if __name__ == "__main__":
    sys.exit(main())
