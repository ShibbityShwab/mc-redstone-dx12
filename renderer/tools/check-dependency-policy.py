#!/usr/bin/env python3
"""Offline dependency/licence policy gate for the Rust renderer.

This is the deterministic companion to ``renderer/deny.toml``.  It runs with
the Python standard library only and needs no network, cargo-deny or RustSec
database.  It verifies:

* the deny.toml licence allowlist is exactly the pinned licence set;
* the 41 locked registry packages, their checksums and their licence ids match
  ``renderer/third-party/packages.json`` and come only from crates.io;
* every canonical licence text (including Unicode-3.0 and Unlicense) exists
  and matches its pinned SHA-256;
* the workspace manifest declares the reconciled ``MIT OR Apache-2.0``
  expression recorded in the pin;
* the deterministic notice bundle and ``NOTICE`` section 6 are current
  (delegated to ``gen-third-party-notices.py --check``).

It is **not** a vulnerability/RustSec advisory scan.  cargo-deny is not
installed on the offline release host and has no advisory database there; see
docs/RELEASE-RESIDUALS-2026-12-14.md for the manual/CI plan.
"""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

RENDERER = Path(__file__).resolve().parents[1]
REPO = RENDERER.parent
DATA_FILE = RENDERER / "third-party" / "packages.json"
DENY_FILE = RENDERER / "deny.toml"
EXPECTED_WORKSPACE_LICENSE = "MIT OR Apache-2.0"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def read_text(path: Path) -> str:
    return path.read_bytes().decode("utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def main() -> int:
    errors: list[str] = []
    try:
        deny = tomllib.loads(read_text(DENY_FILE))
        data = json.loads(read_text(DATA_FILE))
        lock = tomllib.loads(read_text(RENDERER / "Cargo.lock"))
        manifest = tomllib.loads(read_text(RENDERER / "Cargo.toml"))
    except Exception as exc:  # noqa: BLE001 - report a gate failure, not a traceback
        print(f"FAIL: cannot read dependency policy inputs: {exc}", file=sys.stderr)
        return 1

    licenses = data.get("licenses", {})
    packages = data.get("packages", [])
    allow = deny.get("licenses", {}).get("allow", [])
    allow_set = {str(item) for item in allow}
    pinned_set = set(licenses)
    if allow_set != pinned_set:
        errors.append(
            "deny.toml licenses.allow differs from the pinned licence set: "
            f"allow={sorted(allow_set)} pinned={sorted(pinned_set)}"
        )
    if deny.get("licenses", {}).get("exceptions"):
        errors.append("deny.toml licenses.exceptions must stay empty (no per-crate waivers)")
    if deny.get("advisories", {}).get("ignore"):
        errors.append("deny.toml advisories.ignore must stay empty (no vulnerability waivers)")
    if deny.get("sources", {}).get("unknown-registry") != "deny":
        errors.append("deny.toml sources.unknown-registry must be deny")
    if deny.get("sources", {}).get("unknown-git") != "deny":
        errors.append("deny.toml sources.unknown-git must be deny")
    allowed_registries = deny.get("sources", {}).get("allow-registry", [])
    if allowed_registries != ["https://github.com/rust-lang/crates.io-index"]:
        errors.append("deny.toml sources.allow-registry must be crates.io only")

    for pkg in packages:
        key = f"{pkg.get('name')} {pkg.get('version')}"
        ids = pkg.get("licenses") or []
        if not ids:
            errors.append(f"{key}: no licence identifiers")
        for lic in ids:
            if lic not in allow_set:
                errors.append(f"{key}: licence {lic!r} is not allowlisted in deny.toml")
        checksum = str(pkg.get("checksum") or "")
        if not re.fullmatch(r"[0-9a-f]{64}", checksum):
            errors.append(f"{key}: missing/malformed Cargo.lock checksum")
        if pkg.get("elected") not in {"MIT", "Apache-2.0", "MIT AND Unicode-3.0"}:
            errors.append(f"{key}: unexpected distribution election {pkg.get('elected')!r}")

    for text, meta in licenses.items():
        path = RENDERER / "third-party" / meta["file"]
        if not path.is_file():
            errors.append(f"missing canonical licence text {meta['file']}")
        elif sha256_text(read_text(path)) != meta.get("sha256"):
            errors.append(f"licence text {meta['file']} no longer matches its pinned SHA-256")

    lock_registry = sorted(
        (p for p in lock.get("package", []) if str(p.get("source", "")).startswith("registry+")),
        key=lambda p: (p["name"], p["version"]),
    )
    lock_workspace = [p for p in lock.get("package", []) if not p.get("source")]
    expected_keys = sorted((p["name"], p["version"]) for p in packages)
    actual_keys = [(p["name"], p["version"]) for p in lock_registry]
    if actual_keys != expected_keys:
        errors.append(
            f"Cargo.lock registry inventory changed: {len(actual_keys)} locked vs "
            f"{len(expected_keys)} pinned"
        )
    if len(lock_workspace) != data.get("scope", {}).get("workspace_packages"):
        errors.append(
            f"Cargo.lock workspace package count {len(lock_workspace)} != pinned "
            f"{data.get('scope', {}).get('workspace_packages')}"
        )
    lock_by_key = {(p["name"], p["version"]): p for p in lock_registry}
    for pkg in packages:
        locked = lock_by_key.get((pkg["name"], pkg["version"]))
        if locked is None:
            continue
        if str(locked.get("source", "")) != CRATES_IO:
            errors.append(f"{pkg['name']} {pkg['version']}: unexpected source {locked.get('source')!r}")
        if str(locked.get("checksum", "")).lower() != str(pkg.get("checksum", "")).lower():
            errors.append(f"{pkg['name']} {pkg['version']}: Cargo.lock checksum differs from pin")

    workspace_license = (
        manifest.get("workspace", {}).get("package", {}).get("license")
    )
    pin_workspace = data.get("workspace_licence", {})
    if workspace_license != EXPECTED_WORKSPACE_LICENSE:
        errors.append(
            f"renderer/Cargo.toml workspace.package.license is {workspace_license!r}, "
            f"expected {EXPECTED_WORKSPACE_LICENSE!r}"
        )
    if pin_workspace.get("declared_in_cargo_toml") != EXPECTED_WORKSPACE_LICENSE:
        errors.append("packages.json workspace_licence.declared_in_cargo_toml is not reconciled")
    if pin_workspace.get("correct_spdx") != EXPECTED_WORKSPACE_LICENSE:
        errors.append("packages.json workspace_licence.correct_spdx is not the dual expression")

    generator = RENDERER / "tools" / "gen-third-party-notices.py"
    proc = subprocess.run(
        [sys.executable, str(generator), "--check"],
        cwd=str(REPO), capture_output=True, text=True, timeout=120, errors="replace",
    )
    generator_ok = proc.returncode == 0
    if not generator_ok:
        out = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip().splitlines()
        errors.append("notice generator --check failed: " + ("; ".join(out[-3:]) or "no output"))

    if errors:
        for error in errors:
            print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print(
        f"OK: offline dependency/licence policy: {len(packages)} registry packages pinned, "
        f"{len(licenses)} texts, allow={','.join(sorted(allow_set))}, "
        f"workspace={workspace_license}, notices current; NOT a RustSec advisory scan"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
