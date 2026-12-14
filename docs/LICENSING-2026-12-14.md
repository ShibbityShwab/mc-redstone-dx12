# Licensing and Rust third-party notices (F4 resolution)

Status: resolution record for security finding **F4** (Rust licence / notice and
metadata gaps), branch `swarm/licenses`, 2026-12-14.

Scope: notices, licence and documentation artefacts only. No C++ or Java source
was edited. This is an engineering record, not legal advice; the workspace
licence decision below needs the owner's sign-off, and the AMD material remains
governed by `docs/DLL-BUNDLE-NOTICES.md` and its open legal caveat.

> **Post-cutover update (2026-12-14, `swarm/res-release` @ `9576cda`):** the
> one-line manifest reconciliation below is now **applied**. `renderer/Cargo.toml`
> declares `MIT OR Apache-2.0`; `renderer/third-party/packages.json` records the
> applied declared expression; the notice bundle and `NOTICE` section 6 were
> regenerated and `gen-third-party-notices.py --check` passes. F3 (allowlist +
> offline gate; no RustSec scan claimed) and F6 (release-time AMD Authenticode
> gate) are in the same commit. See
> [RELEASE-RESIDUALS-2026-12-14.md](RELEASE-RESIDUALS-2026-12-14.md) §1-§4.
> The owner/legal sign-off and the genuine cargo-deny/RustSec scan remain open.

Companion artefacts:

* [`renderer/THIRD-PARTY-NOTICES.md`](../renderer/THIRD-PARTY-NOTICES.md) - the
  complete generated Cargo notice bundle.
* [`renderer/third-party/README.md`](../renderer/third-party/README.md) - how the
  bundle is generated, checked and refreshed.
* [`renderer/third-party/packages.json`](../renderer/third-party/packages.json) -
  the pinned inventory.
* [`NOTICE`](../NOTICE) section 6 - the same notices, embedded for packaging.

## 0. Result

| F4 element | Status | Evidence |
|---|---|---|
| Complete Rust third-party notice bundle | **Closed** | 41/41 locked registry packages, 4 licence texts (including Unicode-3.0 and Unlicense), per-package versions, links and copyright notices in `renderer/THIRD-PARTY-NOTICES.md`; checksums and licence-file SHA-256 in `renderer/third-party/packages.json` |
| Deterministic, offline generator | **Closed** | `renderer/tools/gen-third-party-notices.py --check` passes with no network/cargo; pinned `packages.json` + `licenses/` are the inputs |
| Release packaging consumes the notices | **Yes, via `NOTICE` section 6** | Gradle copies `LICENSE`/`NOTICE` into the jar `META-INF/`; the deploy script refreshes and hash-verifies them and copies them to the release root. The standalone bundle is not copied as a separate file. |
| Workspace `license = "MIT"` vs Apache-2.0-derived port/jar | **Closed (applied 2026-12-14)** | Decision: `MIT OR Apache-2.0`. `renderer/Cargo.toml`, pin, bundle and `NOTICE` §6 now all declare it (`9576cda`); see §3.3 and [RELEASE-RESIDUALS-2026-12-14.md](RELEASE-RESIDUALS-2026-12-14.md) §1. |
| Unicode-3.0 text | **Closed** | `renderer/third-party/licenses/Unicode-3.0.txt`, reproduced in the bundle and in `NOTICE` section 6 |
| MIT/Apache/BSD variants | **Covered / none missing** | All packages offer MIT and/or Apache-2.0; 0 BSD-licensed crates in the lock. Per-package licence-file SHA-256 is pinned; the distinct packaged MIT texts differ only in copyright lines, titles and wrapping, which are covered per package. |

No package in the locked Rust graph is copyleft, BSD-licensed, git-sourced or
unknown-licensed.

## 1. Inventory and evidence

Commands run on this checkout:

```powershell
cd renderer
cargo metadata --locked --offline --format-version 1
python tools/gen-third-party-notices.py --check
```

`cargo metadata --locked --offline` resolves **50 packages = 9 workspace crates
+ 41 registry crates**. All 41 registry packages have a `Cargo.lock` checksum
and a crates.io source. The declared expressions are the six forms recorded in
the pin and in the bundle:

| Declared expression | Packages |
|---|---:|
| `MIT OR Apache-2.0` | 33 |
| `MIT` | 2 |
| `Unlicense OR MIT` | 2 |
| `Unlicense/MIT` (not valid SPDX) | 2 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 |
| `Apache-2.0 OR MIT` | 1 |

Role classification from the Cargo resolve graph: **22 linked** into
`dx12_mc.dll`, **14 build-time** and **5 proc-macro** packages. The build-time /
proc-macro crates do not end up in the DLL, but they execute while it is built,
so they are included in the source-build notice bundle as well.

The four licence texts are checked in under `renderer/third-party/licenses/`:
Apache-2.0, MIT, Unicode-3.0 and Unlicense. Unicode-3.0 is required by
`unicode-ident` 1.0.27 (`(MIT OR Apache-2.0) AND Unicode-3.0`); its copyright
line (`Copyright © 1991-2023 Unicode, Inc.`) is reproduced in the bundle.

## 2. Generated artefacts and determinism

### 2.1 Bundle

[`renderer/THIRD-PARTY-NOTICES.md`](../renderer/THIRD-PARTY-NOTICES.md) contains:

1. scope, lockfile SHA-256, coverage counts, election policy and the workspace
   SPDX note;
2. a 41-row inventory with package, version, declared SPDX expression, elected
   licence, role, crates.io link and repository link;
3. a per-package copyright/attribution table (copyright line from the packaged
   licence file, or the Cargo authors when the upstream MIT text has no
   copyright line);
4. the full Apache-2.0, MIT, Unicode-3.0 and Unlicense texts;
5. coverage, provenance, gap and verification notes.

### 2.2 Pinned data and generator

| Artefact | Role |
|---|---|
| `renderer/third-party/packages.json` | Pinned inventory: 41 packages, versions, declared/elected expressions, roles, checksums, links, authors, copyright lines and the SHA-256 of every packaged licence file. |
| `renderer/third-party/licenses/*.txt` | Canonical texts; their SHA-256 is pinned in `packages.json`. |
| `renderer/tools/gen-third-party-notices.py` | Deterministic formatter. `--write` regenerates the bundle and `NOTICE` section 6; `--check` verifies both and the `Cargo.lock` inventory. |
| `renderer/tools/refresh-third-party-inventory.py` | Developer-only refresh of `packages.json` after a lock change. Runs `cargo metadata --locked --offline` and reads the local registry cache; never falls back to the network. |

Determinism rules: packages sorted by `(name, version)`; no timestamps or
absolute paths in the output; canonical texts pinned by hash; LF/CRLF
normalised during comparison. The normal generator path needs neither network
nor a Cargo installation.

`--check` fails if the lockfile adds/removes a package or changes a checksum,
if a licence text changed without re-pinning, or if either output is stale. It
is safe for a build/CI gate; it is not wired into one yet (see §6).

### 2.3 Packaging hook without a build-system change

The bundle is embedded in `NOTICE` section 6 rather than only written to
`renderer/THIRD-PARTY-NOTICES.md`, because the existing packaging already ships
`NOTICE`:

* `java-mod/build.gradle:52-63` (`processResources`) copies the repository
  `LICENSE` and `NOTICE` into the jar's `META-INF/`.
* `scripts/deploy-dx12-26.4.ps1:427-439` deletes the Gradle-copied
  `META-INF/LICENSE` / `META-INF/NOTICE` and writes the current repository
  copies, so a repackaged jar cannot ship an older notice.
* `scripts/deploy-dx12-26.4.ps1:465-478` verifies that the jar's
  `META-INF/LICENSE` and `META-INF/NOTICE` are byte-identical to the repository
  files.
* `scripts/deploy-dx12-26.4.ps1:614-616` copies `LICENSE` and `NOTICE` to the
  release-distribution root.

Therefore the generated Rust notices ship in **both** required places (jar
`META-INF/` and release root) with no change to packaging code. The standalone
`renderer/THIRD-PARTY-NOTICES.md` is a source-distribution artefact and is not
separately copied; its content is the same as `NOTICE` section 6 except that
the Apache-2.0 text is referenced to `NOTICE` section 5 instead of duplicated.

## 3. SPDX and licence metadata reconciliation

### 3.1 Current statements

| Surface | Current statement | Assessment |
|---|---|---|
| Root `LICENSE` | MIT for original work; Apache-2.0 for DirectXmod-derived portions | Correct and unchanged; scope already excludes translated upstream code |
| `java-mod/src/main/resources/fabric.mod.json:14` | `"license": "Apache-2.0"` | Correct for the combined Java jar, which contains Apache-2.0-derived source |
| `renderer/Cargo.toml:19` | `license = "MIT"` (inherited by all 9 workspace crates) | **Too narrow**: the Rust renderer is a behavioural port of the Apache-2.0-derived C++ oracle, and a MIT-only statement does not record the Apache-2.0 obligations for any translated portions |
| Rust source files | no per-file SPDX headers | Unknown file-by-file provenance, same limitation already recorded for the Java/C++ trees; the repository-wide `NOTICE` change statement is the recorded approach |

The jar's `Apache-2.0` and the root `LICENSE`'s mixed grant were already
consistent. The conflict F4 found is specifically the Rust workspace metadata
against the porting provenance.

### 3.2 Decision

The correct SPDX expression for the Rust workspace and each of its crates is:

```text
MIT OR Apache-2.0
```

Reasons:

* MIT covers the original Rust work, consistent with the root `LICENSE`.
* Apache-2.0 covers portions translated from the Apache-2.0-derived C++ oracle
  and is the conventional Rust dual grant; a recipient may choose either
  branch, but the Apache-2.0 obligations (NOTICE retention, change notices)
  attach when that branch is relied on.
* It is the minimal change that stops the metadata claiming more than the
  project can grant. `MIT` alone would not record the Apache-2.0 obligations for
  translated code;
  `Apache-2.0` alone would drop the MIT grant for original work and overstate
  the upstream terms.
* A per-crate split (`MIT` for some crates, `Apache-2.0` for others) would need
  file-by-file provenance that does not exist (the same limitation as Q3 in
  `docs/PROVENANCE.md`), so it is not defensible as metadata today.

As with the Java jar, the combined binary is conservatively Apache-2.0 once
Apache-derived portions are present; the dual expression records that
recipients may also take the original Rust work under MIT.

### 3.3 Applied one-line manifest change (post-cutover update)

The original notices branch did not edit `renderer/Cargo.toml`; the owning
release pass applied the exact change on `swarm/res-release` (`9576cda`) and
updated `packages.json` + regenerated outputs:

```diff
--- a/renderer/Cargo.toml
+++ b/renderer/Cargo.toml
@@ -16,7 +16,7 @@
 [workspace.package]
 version = "0.1.0"
 edition = "2024"
 rust-version = "1.85"
-license = "MIT"
+license = "MIT OR Apache-2.0"
```

After applying it, the pin was updated (`declared_in_cargo_toml =
"MIT OR Apache-2.0"`, status applied) and `gen-third-party-notices.py --write`
followed by `--check` was run. The pin now matches the manifest and the dual
expression; the generated bundle states that `MIT OR Apache-2.0` is both the
declared and the reconciled expression.

If the owner instead rules that the Rust tree is a clean-room reimplementation
and no file is a translation, `MIT` would become defensible; that ruling must
then be recorded in this file and `NOTICE` rather than left implicit. The
recommended default is the dual expression, because the tree's own porting
manifest calls the C++ tree the behavioural oracle and no file-by-file
translation audit exists.

## 4. NOTICE and bundle layout

Repository `NOTICE` now has:

| Section | Content |
|---|---|
| 1 | DirectXmod upstream attribution and upstream NOTICE |
| 2 | Changes made in this repository |
| 3 | Licence scope (MIT original / Apache-2.0 derived; jar declares Apache-2.0) |
| 4 | Third-party SDK material (AMD FidelityFX, XeSS, NGX) |
| 5 | Apache License 2.0 text |
| 6 | **Rust Cargo third-party notices (generated block)** |

Section 6 is delimited by:

```text
<!-- RUST-THIRD-PARTY-NOTICES-BEGIN -->
...
<!-- RUST-THIRD-PARTY-NOTICES-END -->
```

The generator owns everything between the markers; `--check` fails if the
markers are absent, and `--write` appends the block on first use. Do not
hand-edit it. The block names all 41 packages with
versions grouped by the elected licence, lists every copyright/attribution
notice, and reproduces the MIT, Unicode-3.0 and Unlicense texts. The
Apache-2.0 text is section 5 of the same file, so there is exactly one copy in
the shipped `NOTICE`.

`renderer/THIRD-PARTY-NOTICES.md` is the source-distribution bundle. It is
self-contained: it includes the Apache-2.0 text as well as the MIT,
Unicode-3.0 and Unlicense texts, and it adds the per-package crates.io and
repository links that would be noisy in the plain-text NOTICE.

`renderer/third-party/packages.json` is the pinned evidence file: it records,
for every package, the SHA-256 of each licence file the crate actually shipped,
so a reviewer can distinguish "no licence text was required" from "we forgot
the text". The three jni-rs crates are the only ones with no packaged licence
file; their upstream tag and copyright line are recorded explicitly.

## 5. Coverage and known gaps

| Item | Status |
|---|---|
| Registry packages covered | **41/41**; every package has a version, declared and elected expression, checksum and links |
| Workspace packages excluded | **9/9** first-party crates (`redstone-*`, `dx12host`) correctly excluded from third-party notices |
| Licence texts | Apache-2.0, MIT, Unicode-3.0, Unlicense; all four pinned by SHA-256 and reproduced |
| Unicode-3.0 | Text + `Copyright © 1991-2023 Unicode, Inc.` included |
| BSD variants | **None in the locked graph** (0 BSD-licensed packages); a future lock that adds one must add its text to the bundle, and `--check` will flag the lock change |
| MIT variants | The packaged MIT files resolve to **10 distinct texts**; they differ only in copyright line, title and line wrapping. Those copyright lines are reproduced per package; the canonical MIT body is checked in once. |
| Apache-2.0 variants | The packaged Apache files resolve to **6 distinct texts** (one is a short reference notice in `shlex`); they differ in whitespace, URL and appendix boilerplate only. One canonical text is checked in and the per-file SHA-256 records the exact shipped variant. |
| jni, jni-macros, jni-sys-macros | crates.io tarballs ship no LICENSE file. Copyright/attribution taken from the upstream repositories at pinned tags `v0.22.4` / `v0.4.1`; recorded in the pin and the bundle. |
| Packages with no copyright line in the shipped MIT text | 9 packages; their Cargo authors are listed rather than inventing a copyright line |
| Non-SPDX published expression | `same-file` and `walkdir` publish `Unlicense/MIT`; interpreted as `Unlicense OR MIT`, MIT elected, and flagged as a dependency metadata defect |
| Java / Gradle lane | Out of F4 Rust scope. Test-only JUnit is EPL-2.0 and is not in the mod jar; F5 records the Java dependency-verification gap. |
| DXC / UIUC header | Out of F4 Rust scope; `docs/PROVENANCE.md` Q9 records the DXC notice gap. |
| AMD FidelityFX | Separate bundle and notice path (`docs/DLL-BUNDLE-NOTICES.md`); its legal caveat is unchanged and is not closed by this document. |
| Workspace manifest metadata | Correct expression decided and documented; one-line `Cargo.toml` edit pending (§3.3). |
| Automated gate | `--check` exists but is not yet wired into the factory/CI; recommend a unit-tier check (see §6). |

## 6. Release packaging and remaining actions

Release packaging **does consume the notices**, because the generated content
is in `NOTICE` section 6 and the existing pipeline ships `NOTICE` into the jar
`META-INF/` and the release root (§2.3). It does **not** separately copy
`renderer/THIRD-PARTY-NOTICES.md`; that file is for the source distribution and
reviewers, and its content is the same as the shipped section.

Remaining actions, in order:

1. **Owner/release agent:** the one-line `renderer/Cargo.toml` change and pin/
   notice refresh in §3.3 are **done** (`9576cda`). Owner/legal sign-off on the
   decision remains.
2. **Owner/release agent:** decide whether the generated Rust notices also need
   to be copied as `renderer/THIRD-PARTY-NOTICES.md` into the release root. The
   current text is already shipped through `NOTICE`, so this is a convenience,
   not a compliance gap.
3. **Factory/CI owner:** add `python renderer/tools/gen-third-party-notices.py
   --check` to the unit tier so a lockfile change cannot silently drop a
   package. This is a tooling change, not a notice change.
4. **Anyone changing `renderer/Cargo.lock`:** run
   `refresh-third-party-inventory.py` on a host with the registry cache, then
   the generator, and commit the regenerated bundle + `NOTICE` section. A
   missing registry cache is a hard failure, never a network fetch.

## 7. Reproduce the verification

```powershell
cd <repo>
python renderer/tools/gen-third-party-notices.py --check
# OK: 41 registry packages; 4 licence texts; bundle and NOTICE section current

git diff --stat -- NOTICE LICENSE renderer/THIRD-PARTY-NOTICES.md `
    renderer/third-party renderer/tools/gen-third-party-notices.py
```

The check verifies:

* the pinned package set and checksums against `renderer/Cargo.lock`;
* the SHA-256 of every canonical licence text against `packages.json`;
* both generated outputs against the renderer (CRLF-normalised comparison);
* that `NOTICE` still contains the generated marker block.

The security audit's F4 text is at
`docs/SECURITY-AUDIT-2026-12-14.md:272`; this document is the resolution record
for the notice-bundle half and the metadata decision. It does not modify the
audit's historical findings.
