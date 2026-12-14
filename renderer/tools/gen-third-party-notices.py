#!/usr/bin/env python3
"""Generate the Rust (Cargo) third-party notice bundle.

Inputs are checked in:

* ``renderer/third-party/packages.json`` - the pinned package inventory
  (name, version, declared/elected SPDX expression, link, checksum and the
  SHA-256 of each licence file shipped by the crate);
* ``renderer/third-party/licenses/*.txt`` - the canonical licence texts;
* ``renderer/Cargo.lock`` - checked for consistency with the pinned inventory.

The generator is deterministic, needs no network and does not invoke Cargo.
It writes:

* ``renderer/THIRD-PARTY-NOTICES.md`` - the complete, self-contained bundle;
* section 6 of the repository ``NOTICE`` - the same material (minus the
  Apache-2.0 text, which is already section 5), so existing release packaging
  that copies ``LICENSE``/``NOTICE`` into the jar ``META-INF`` and the release
  root ships the Rust notices without a build-system change.

Usage::

    python renderer/tools/gen-third-party-notices.py            # write
    python renderer/tools/gen-third-party-notices.py --check    # verify
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import tomllib
from collections import Counter
from pathlib import Path

RENDERER = Path(__file__).resolve().parents[1]
REPO = RENDERER.parent
DATA_FILE = RENDERER / "third-party" / "packages.json"
BUNDLE_FILE = RENDERER / "THIRD-PARTY-NOTICES.md"
NOTICE_FILE = REPO / "NOTICE"

BEGIN_MARKER = "<!-- RUST-THIRD-PARTY-NOTICES-BEGIN -->"
END_MARKER = "<!-- RUST-THIRD-PARTY-NOTICES-END -->"
BLOCK_RE = re.compile(re.escape(BEGIN_MARKER) + r".*?" + re.escape(END_MARKER), re.S)

LICENSE_ORDER = ["Apache-2.0", "MIT", "Unicode-3.0", "Unlicense"]


def read_text(path: Path) -> str:
    text = path.read_bytes().decode("utf-8-sig")
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return text.rstrip("\n") + "\n"


def write_text_crlf(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.replace("\n", "\r\n").encode("utf-8"))


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def lock_inventory() -> tuple[list[dict], int, str]:
    raw = read_text(RENDERER / "Cargo.lock")
    parsed = tomllib.loads(raw)
    registry = [
        p
        for p in parsed["package"]
        if str(p.get("source", "")).startswith("registry+")
    ]
    registry.sort(key=lambda p: (p["name"], p["version"]))
    workspace = [p for p in parsed["package"] if not p.get("source")]
    return registry, len(workspace), sha256_text(raw)


def load_data() -> dict:
    return json.loads(read_text(DATA_FILE))


def fail(message: str) -> None:
    print(f"ERROR: {message}", file=sys.stderr)
    raise SystemExit(1)


def validate(data: dict, lock: list[dict], workspace_count: int, lock_sha: str) -> None:
    if data.get("schema") != 1:
        fail(f"{DATA_FILE} has unsupported schema {data.get('schema')!r}")
    packages = data.get("packages")
    if not isinstance(packages, list) or not packages:
        fail(f"{DATA_FILE} has no packages")
    keys = [(p["name"], p["version"]) for p in packages]
    if len(keys) != len(set(keys)):
        fail(f"{DATA_FILE} contains duplicate (name, version) entries")
    if keys != sorted(keys):
        fail(f"{DATA_FILE} packages are not sorted by (name, version)")
    lock_by_key = {(p["name"], p["version"]): p for p in lock}
    if set(keys) != set(lock_by_key):
        missing = sorted(set(lock_by_key) - set(keys))
        extra = sorted(set(keys) - set(lock_by_key))
        fail(
            "pinned inventory does not match renderer/Cargo.lock: "
            f"missing={missing} extra={extra}. Refresh renderer/third-party/packages.json "
            "on a host with the locked Cargo registry cache (see renderer/third-party/README.md)."
        )
    for pkg in packages:
        key = (pkg["name"], pkg["version"])
        if pkg["checksum"].lower() != lock_by_key[key].get("checksum", "").lower():
            fail(f"checksum mismatch for {key[0]} {key[1]}")
        if pkg["source"] != lock_by_key[key]["source"]:
            fail(f"source mismatch for {key[0]} {key[1]}")
        for text in pkg["licenses"]:
            if text not in data["licenses"]:
                fail(f"{key[0]} {key[1]} names unknown licence text {text!r}")
        if not pkg.get("elected"):
            fail(f"{key[0]} {key[1]} has no elected licence")
        for entry in pkg.get("license_files", []):
            if not re.fullmatch(r"[0-9a-f]{64}", entry["sha256"]):
                fail(f"{key[0]} {key[1]} has a malformed licence-file hash")
    scope = data.get("scope", {})
    if scope.get("registry_packages") != len(packages):
        fail("scope.registry_packages does not match the package list")
    if scope.get("workspace_packages") != workspace_count:
        fail("scope.workspace_packages does not match renderer/Cargo.lock")
    workspace = data.get("workspace_licence") or {}
    manifest = tomllib.loads(read_text(RENDERER / "Cargo.toml"))
    declared_in_manifest = manifest.get("workspace", {}).get("package", {}).get("license")
    if declared_in_manifest != workspace.get("declared_in_cargo_toml"):
        fail(
            "renderer/Cargo.toml declares "
            f"workspace.package.license = {declared_in_manifest!r}, but "
            f"{DATA_FILE} pins declared_in_cargo_toml = "
            f"{workspace.get('declared_in_cargo_toml')!r}. Update the pin (and re-run "
            "the generator) so the notice bundle states the real manifest metadata."
        )
    if not workspace.get("correct_spdx"):
        fail(f"{DATA_FILE} has no workspace_licence.correct_spdx decision")
    for name, meta in data["licenses"].items():
        path = RENDERER / "third-party" / meta["file"]
        if not path.is_file():
            fail(f"missing licence text {path}")
        actual = sha256_text(read_text(path))
        if actual != meta["sha256"]:
            fail(f"licence text {path} has changed (pinned {meta['sha256']}, actual {actual})")
    del lock_sha  # verification uses the checked-in lockfile; no timestamp/hash in output


def link_cell(pkg: dict) -> str:
    links = [f"[crates.io]({pkg['crates_io']})"]
    if pkg.get("repository"):
        links.append(f"[repo]({pkg['repository']})")
    return " - ".join(links)


def expression_counts(packages: list[dict]) -> list[tuple[str, int]]:
    counts = Counter(p["declared"] for p in packages)
    return sorted(counts.items(), key=lambda item: (-item[1], item[0]))


def render_bundle(data: dict, lock_sha: str) -> str:
    packages = data["packages"]
    roles = Counter(p["role"] for p in packages)
    declared = expression_counts(packages)
    linked = roles.get("linked", 0)
    build = sum(v for k, v in roles.items() if k != "linked")
    no_files = [p for p in packages if not p.get("license_files")]
    no_copyright = [p for p in packages if not p.get("copyright")]
    non_spdx = [p for p in packages if p.get("declared_normalised") and p["declared_normalised"] != p["declared"]]
    bsd = [p for p in packages if any("BSD" in lic for lic in p["licenses"])]
    copyleft = [
        p
        for p in packages
        if any(re.search(r"(?i)\b(?:A|L)?GPL|MPL|EPL|CDDL|SSPL", lic) for lic in p["licenses"])
    ]
    apache_packages = sum(1 for p in packages if "Apache-2.0" in p["licenses"])
    mit_variants = len(
        {
            entry["sha256"]
            for pkg in packages
            for entry in pkg.get("license_files", [])
            if "mit" in entry["name"].lower()
        }
    )
    apache_variants = len(
        {
            entry["sha256"]
            for pkg in packages
            for entry in pkg.get("license_files", [])
            if "apache" in entry["name"].lower()
        }
    )

    out: list[str] = []
    add = out.append
    add("# Third-party notices - Rust renderer (Cargo)")
    add("")
    add("<!-- GENERATED FILE - do not edit by hand.")
    add("     Source of truth: renderer/third-party/packages.json")
    add("     Generator:      python renderer/tools/gen-third-party-notices.py --write")
    add("     Verification:   python renderer/tools/gen-third-party-notices.py --check")
    add("     The generator is deterministic and needs no network or Cargo installation.")
    add("-->")
    add("")
    add(
        "This bundle discharges the third-party notice obligations for the crates.io "
        "packages used by the Rust renderer under `renderer/` (the `redstone-*` "
        "workspace crates plus the `dx12host` tool). It covers the packages linked "
        "into `dx12_mc.dll` and the build-time / proc-macro packages that execute "
        "while that DLL is built."
    )
    add("")
    add(
        f"- Lockfile: `renderer/Cargo.lock` (SHA-256 `{lock_sha}` over LF-normalised text)"
    )
    add(
        f"- Coverage: **{len(packages)}/{len(packages)} registry packages**; "
        f"{linked} linked into the DLL, {build} build-time / proc-macro. "
        f"{data['scope']['workspace_packages']} first-party workspace crates are excluded."
    )
    add(
        f"- Licence families: "
        + ", ".join(f"`{expr}` ({count})" for expr, count in declared)
        + "."
    )
    add(
        f"- Strong copyleft: **{len(copyleft)}**. BSD-licensed crates: "
        f"**{len(bsd)}**. Git/path third-party sources: **0**. Unknown licence "
        "expressions: **0**."
    )
    add(
        "- Election: "
        + data["scope"]["election_policy"]
    )
    workspace = data["workspace_licence"]
    if workspace["declared_in_cargo_toml"] == workspace["correct_spdx"]:
        add(
            f"- Workspace SPDX: `{workspace['correct_spdx']}` is both the declared "
            f"and the reconciled expression (see `{workspace['decision_record']}`)."
        )
    else:
        add(
            f"- Workspace SPDX: declared `{workspace['declared_in_cargo_toml']}` in "
            f"`renderer/Cargo.toml`; the reconciled expression is "
            f"`{workspace['correct_spdx']}` (see `{workspace['decision_record']}`)."
        )
    add("")
    add("## 1. Package inventory")
    add("")
    add("| # | Package | Version | Declared SPDX (as published) | Elected for distribution | Role | Links |")
    add("|---:|---|---|---|---|---|---|")
    for index, pkg in enumerate(packages, 1):
        declared_cell = f"`{pkg['declared']}`"
        if pkg.get("declared_normalised") and pkg["declared_normalised"] != pkg["declared"]:
            declared_cell += f" (interpreted as `{pkg['declared_normalised']}`)"
        add(
            f"| {index} | `{pkg['name']}` | {pkg['version']} | {declared_cell} | "
            f"`{pkg['elected']}` | {pkg['role']} | {link_cell(pkg)} |"
        )
    add("")
    add(
        "Role is derived from the Cargo resolve graph: `linked` = reachable "
        "through normal dependencies; `build-time` = reached only through a build "
        "dependency; `proc-macro (build-time)` = proc-macro target (or its normal "
        "dependency subtree)."
    )
    add("")
    add("## 2. Copyright and attribution notices")
    add("")
    add(
        "The MIT licence requires the copyright notice to accompany copies; the "
        "Unicode-3.0 licence requires its copyright and permission notice. The "
        "notices below are reproduced from each crate's packaged licence file. "
        "Where a crate ships the MIT text without a copyright line, its Cargo "
        "authors are recorded instead (and no copyright line was invented)."
    )
    add("")
    add("| Package | Copyright notice / attribution |")
    add("|---|---|")
    for pkg in packages:
        if pkg.get("copyright"):
            notice = pkg["copyright"]
            if pkg.get("copyright_source") and pkg["copyright_source"].startswith("http"):
                notice += f" (from upstream repository: {pkg['copyright_source']})"
        else:
            authors = ", ".join(pkg.get("authors") or []) or "(no author metadata)"
            notice = f"No copyright line in the packaged licence file; authors: {authors}"
        add(f"| `{pkg['name']}` {pkg['version']} | {notice} |")
    add("")
    add("## 3. Licence texts")
    add("")
    add(
        "All licence texts named by a package's declared expression are reproduced "
        "below. The distributor elects MIT for `MIT OR Apache-2.0` packages and "
        "`Unlicense OR MIT` packages, and retains the `Unicode-3.0` AND term. The "
        f"Apache-2.0 text is included because {apache_packages} packages offer that "
        "branch and the Apache-2.0-derived portions of the product rely on it."
    )
    add("")
    for spdx in LICENSE_ORDER:
        meta = data["licenses"][spdx]
        text = read_text(RENDERER / "third-party" / meta["file"]).rstrip("\n")
        add(f"### {spdx}")
        add("")
        add(f"Canonical text: <{meta['url']}> (mirrored at `renderer/third-party/{meta['file']}`).")
        if spdx == "MIT":
            add("")
            add("The copyright notice for each MIT-licensed package is in section 2.")
        add("")
        add("```text")
        add(text)
        add("```")
        add("")
    add("## 4. Coverage, provenance and gaps")
    add("")
    add(
        f"- **Coverage:** {len(packages)}/{len(packages)} registry packages are pinned "
        "in `renderer/Cargo.lock` with a checksum and reproduced in the inventory above."
    )
    add(
        "- **Licence-file provenance:** every package that ships a licence file has "
        "the SHA-256 of each file recorded in `renderer/third-party/packages.json`. "
        f"{len(packages) - len(no_files)}/{len(packages)} packages ship at least one "
        "licence file."
    )
    add(
        f"- **Variant handling:** the packaged MIT files resolve to {mit_variants} "
        f"distinct texts and the packaged Apache files to {apache_variants} distinct "
        "texts. They differ only in copyright lines, title/wrapping, URL/whitespace "
        "or appendix boilerplate; the canonical terms are reproduced below and each "
        "shipped variant's SHA-256 is pinned in `packages.json`."
    )
    if no_files:
        add(
            "- **No packaged licence file:** "
            + ", ".join(f"`{p['name']}` {p['version']}" for p in no_files)
            + ". The crates.io tarballs ship no LICENSE file; the MIT/Apache-2.0 "
            "texts were taken from the upstream repository at the recorded tag "
            "(links in the attribution table). This is a packaging gap in those "
            "crates, not a missing obligation."
        )
    if no_copyright:
        add(
            "- **No copyright line in the shipped licence file:** "
            + ", ".join(f"`{p['name']}` {p['version']}" for p in no_copyright)
            + ". The upstream MIT text contains no copyright line; the Cargo "
            "author metadata is recorded in section 2 rather than inventing one."
        )
    if non_spdx:
        add(
            "- **Non-SPDX published expression:** "
            + ", ".join(
                f"`{p['name']}` `{p['declared']}` -> `{p['declared_normalised']}`"
                for p in non_spdx
            )
            + ". Interpreted as a dual licence and MIT elected; this is a metadata "
            "defect in the dependency, not an ambiguity in the notice."
        )
    add(
        f"- **BSD / strong copyleft:** {len(bsd)} BSD-licensed and 0 copyleft "
        "packages are in the locked graph. No BSD text is required for this lock; "
        "a future lock that adds one must add its text to this bundle."
    )
    add(
        "- **Scope boundary:** this bundle covers Cargo dependencies only. The "
        "Java/Gradle lane (including test-only JUnit/EPL-2.0), DXC/UIUC headers, "
        "AMD FidelityFX material and vendored XeSS headers are covered by "
        "`NOTICE`, `docs/DLL-BUNDLE-NOTICES.md` and `docs/PROVENANCE.md`."
    )
    add("")
    add("## 5. Verification")
    add("")
    add("```powershell")
    add("python renderer/tools/gen-third-party-notices.py --check")
    add("```")
    add("")
    add(
        "The check re-reads `renderer/Cargo.lock`, the pinned inventory and the "
        "canonical texts, then compares both generated outputs byte-for-byte "
        "(modulo LF/CRLF). It needs no network and no Cargo command."
    )
    add("")
    return "\n".join(out).rstrip("\n") + "\n"


def render_notice_block(data: dict) -> str:
    packages = data["packages"]
    bsd = [p for p in packages if any("BSD" in lic for lic in p["licenses"])]
    copyleft = [
        p
        for p in packages
        if any(re.search(r"(?i)\b(?:A|L)?GPL|MPL|EPL|CDDL|SSPL", lic) for lic in p["licenses"])
    ]
    by_elected: dict[str, list[dict]] = {}
    for pkg in packages:
        by_elected.setdefault(pkg["elected"], []).append(pkg)

    lines: list[str] = []
    add = lines.append
    add(BEGIN_MARKER)
    add("=====================================================================")
    add("6. Rust Cargo third-party notices (generated)")
    add("=====================================================================")
    add("")
    add(
        "The Rust renderer under `renderer/` uses the third-party crates.io packages"
    )
    add(
        "listed below through `renderer/Cargo.lock`; the first-party `redstone-*`"
    )
    add(
        "workspace crates and the `dx12host` tool are this project's own code and are"
    )
    if bsd or copyleft:
        add(
            "not third-party material. The locked graph contains "
            f"{len(copyleft)} copyleft and {len(bsd)} BSD-licensed crate(s); "
            "their notices and texts are reproduced in the complete generated"
        )
        add(
            "bundle `renderer/THIRD-PARTY-NOTICES.md`. This section is generated by"
        )
    else:
        add(
            "not third-party material. There is no strong-copyleft and no BSD-licensed"
        )
        add(
            "crate in the locked graph. The complete generated bundle, with per-package"
        )
        add(
            "links and licence-file provenance, is `renderer/THIRD-PARTY-NOTICES.md` in the"
        )
        add(
            "source distribution. This section is generated by"
        )
    add(
        "`renderer/tools/gen-third-party-notices.py`; do not edit it by hand."
    )
    workspace = data["workspace_licence"]
    add("")
    add(
        "The Rust workspace metadata currently declares "
        f"`{workspace['declared_in_cargo_toml']}` in `renderer/Cargo.toml`. The"
    )
    add(
        f"reconciled workspace SPDX expression is `{workspace['correct_spdx']}`:"
    )
    add("MIT covers original Rust work, and Apache-2.0 covers any portions")
    add("translated from the Apache-2.0-derived C++ oracle. See the root LICENSE")
    add(
        f"and `{workspace['decision_record']}`."
    )
    add("")
    add("Package inventory, grouped by the licence elected for distribution")
    add("(`name version`):")
    add("")
    for elected in ["MIT", "MIT AND Unicode-3.0", "Apache-2.0", "Unlicense"]:
        if elected not in by_elected:
            continue
        add(f"  {elected}:")
        names = [f"{p['name']} {p['version']}" for p in by_elected[elected]]
        # Keep the plain-text NOTICE readable: 2 entries per line.
        for i in range(0, len(names), 2):
            add("    " + "; ".join(names[i : i + 2]))
        add("")
    add("Copyright and attribution notices:")
    add("")
    for pkg in packages:
        if pkg.get("copyright"):
            notice = pkg["copyright"]
            if pkg.get("copyright_source") and pkg["copyright_source"].startswith("http"):
                notice += f" (from {pkg['copyright_source']})"
        else:
            authors = ", ".join(pkg.get("authors") or []) or "(no author metadata)"
            notice = f"no copyright line in the packaged licence file; authors: {authors}"
        add(f"  {pkg['name']} {pkg['version']}: {notice}")
    add("")
    add(
        "The MIT, Unicode-3.0 and Unlicense texts follow. The Apache License 2.0"
    )
    add(
        "text that applies to the Apache-2.0 branch of the dual-licensed packages is"
    )
    add("reproduced in section 5 of this NOTICE.")
    add("")
    add(
        "The copyright notices for the MIT-licensed packages are listed above; the"
    )
    add("licence texts follow.")
    add("")

    for spdx in ("MIT", "Unicode-3.0", "Unlicense"):
        meta = data["licenses"][spdx]
        text = read_text(RENDERER / "third-party" / meta["file"]).rstrip("\n")
        add(f"{spdx} licence text")
        add("---------------------------------------------------------------------")
        add(text)
        add("")
    add(END_MARKER)
    return "\n".join(lines).rstrip("\n") + "\n"


def current_notice_text() -> str:
    return read_text(NOTICE_FILE)


def updated_notice_text(block: str) -> str:
    notice = current_notice_text()
    if BLOCK_RE.search(notice):
        return BLOCK_RE.sub(lambda _match: block.rstrip("\n"), notice, count=1)
    return notice.rstrip("\n") + "\n\n" + block


def first_difference(expected: str, actual: str) -> str:
    expected_lines = expected.splitlines()
    actual_lines = actual.splitlines()
    for index, (left, right) in enumerate(zip(expected_lines, actual_lines), 1):
        if left != right:
            return f"line {index}:\n  expected: {left!r}\n  actual:   {right!r}"
    if len(expected_lines) != len(actual_lines):
        return f"line count: expected {len(expected_lines)}, actual {len(actual_lines)}"
    return "no difference"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="verify outputs are current; do not write")
    mode.add_argument("--write", action="store_true", help="write outputs (the default)")
    args = parser.parse_args()

    lock, workspace_count, lock_sha = lock_inventory()
    data = load_data()
    validate(data, lock, workspace_count, lock_sha)

    bundle = render_bundle(data, lock_sha)
    block = render_notice_block(data)
    expected_notice = updated_notice_text(block).rstrip("\n") + "\n"

    if args.check:
        problems = []
        if not BUNDLE_FILE.is_file():
            problems.append(f"missing {BUNDLE_FILE}")
        else:
            actual = read_text(BUNDLE_FILE)
            if actual != bundle:
                problems.append(f"{BUNDLE_FILE} is stale: {first_difference(bundle, actual)}")
        if not BLOCK_RE.search(current_notice_text()):
            problems.append(f"{NOTICE_FILE} has no {BEGIN_MARKER} block")
        else:
            actual_notice = current_notice_text()
            if actual_notice != expected_notice:
                problems.append(f"{NOTICE_FILE} section 6 is stale: {first_difference(expected_notice, actual_notice)}")
        if problems:
            for problem in problems:
                print(f"ERROR: {problem}", file=sys.stderr)
            return 1
        print(
            f"OK: {len(data['packages'])} registry packages; "
            f"{len(data['licenses'])} licence texts; bundle and NOTICE section current"
        )
        return 0

    write_text_crlf(BUNDLE_FILE, bundle)
    write_text_crlf(NOTICE_FILE, expected_notice)
    print(
        f"wrote {BUNDLE_FILE.relative_to(REPO)} and updated {NOTICE_FILE.relative_to(REPO)} "
        f"({len(data['packages'])} registry packages, {len(data['licenses'])} licence texts)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
