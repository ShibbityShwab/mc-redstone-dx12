# Pinned Cargo third-party notice inventory

This directory is the offline source of truth for the Rust renderer's
third-party notices. It exists so the notice bundle can be regenerated
deterministically with no network, no Cargo registry and no `cargo` command.

| File | Purpose |
|---|---|
| `packages.json` | Pinned inventory for the 41 registry packages in `renderer/Cargo.lock`: version, declared/elected SPDX expression, role, checksum, links, authors, copyright notice and the SHA-256 of each packaged licence file. |
| `licenses/Apache-2.0.txt` | Canonical Apache License 2.0 text (also reproduced in `NOTICE` section 5). |
| `licenses/MIT.txt` | Canonical MIT text; per-package copyright lines live in `packages.json` and the generated bundle. |
| `licenses/Unicode-3.0.txt` | Unicode License V3 text required by `unicode-ident` (`(MIT OR Apache-2.0) AND Unicode-3.0`). |
| `licenses/Unlicense.txt` | The Unlicense text, included even though MIT is elected for the `Unlicense OR MIT` crates. |

Generated outputs (do not edit by hand):

* [`../THIRD-PARTY-NOTICES.md`](../THIRD-PARTY-NOTICES.md) - the complete,
  self-contained notice bundle for the Cargo dependencies.
* `NOTICE` section 6 in the repository root - the same material (minus the
  Apache-2.0 text already in section 5), so release packaging that copies
  `LICENSE`/`NOTICE` into the jar `META-INF/` and the release root ships the
  Rust notices automatically.

## Generate / verify

```powershell
# Regenerate both outputs from the pinned data (offline, deterministic).
python renderer/tools/gen-third-party-notices.py --write

# Verify the checked-in outputs and the Cargo.lock inventory.
python renderer/tools/gen-third-party-notices.py --check
```

`--check` exits non-zero when:

* `renderer/Cargo.lock` adds/removes a package or changes a checksum;
* a canonical licence text changed without re-pinning its SHA-256;
* `renderer/THIRD-PARTY-NOTICES.md` or the `NOTICE` section is stale;
* the pinned inventory is malformed.

It is suitable for a unit-tier factory check or CI. It does not invoke Cargo
and does not access the network.

## Refresh after a Cargo.lock change

The pinned file is intentionally not regenerated during normal builds. On a
host with the locked crates.io registry cache:

```powershell
python renderer/tools/refresh-third-party-inventory.py
python renderer/tools/gen-third-party-notices.py --write
python renderer/tools/gen-third-party-notices.py --check
```

`refresh-third-party-inventory.py` runs `cargo metadata --locked --offline` and
reads the local registry sources. A missing cache is a hard error, not a
network fallback. It preserves the canonical texts and re-pins their hashes,
and it re-applies the documented upstream-repository attribution for `jni`,
`jni-macros` and `jni-sys-macros`, whose crates.io tarballs ship no LICENSE
file.

## Rules

* **Election:** for `MIT OR Apache-2.0` / `Apache-2.0 OR MIT` /
  `Unlicense OR MIT`, the distributor elects MIT. `Unicode-3.0` is retained as
  an AND term for `unicode-ident`. All texts named by the declared expression
  are still reproduced, so no offered branch is silently dropped.
* **Determinism:** packages are sorted by `(name, version)`; outputs contain no
  timestamps or absolute paths; both files are written with CRLF and compared
  with LF normalisation.
* **Scope:** this bundle covers Cargo dependencies only. The Java/Gradle lane,
  DXC, AMD FidelityFX material and vendored XeSS headers are covered by
  `NOTICE`, `docs/DLL-BUNDLE-NOTICES.md` and `docs/PROVENANCE.md`.
* **Licence metadata:** `renderer/Cargo.toml` currently declares `MIT`; the
  reconciled workspace expression is `MIT OR Apache-2.0`. The decision and the
  one-line pending manifest change are recorded in
  [`docs/LICENSING-2026-12-14.md`](../../docs/LICENSING-2026-12-14.md).
