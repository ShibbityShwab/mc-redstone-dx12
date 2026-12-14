# Provenance and licensing inventory

Status: committed inventory, 2026-12-14; F4 notice-bundle resolution added on
branch `swarm/licenses`.
Scope: read-only audit of the repository at this checkout. This is an engineering
inventory, not legal advice. License statements below quote or summarise repository
files; where the files disagree, the disagreement is recorded as an open question.

The companion distribution decision is in [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md).

## 0. Summary

Redstone Render is a mixed-licence tree, not a uniform MIT project:

| Component | Files | Basis stated in this repository | Ships in v1? | Main open issue |
|---|---|---|---|---|
| Java mod | `java-mod/**` | MIT original work + Apache-2.0 portions ported from DirectXmod | yes (jar) | no file-by-file Apache change notices |
| Frozen C++ renderer | `native/**` (tag `cpp-reference-2026-12-13`) | Apache-2.0 portions from DirectXmod + MIT original work | not the rewrite target; reference/oracle | upstream commit is not pinned; no per-file headers |
| Rust renderer | `renderer/**` | workspace metadata declares MIT | current rewrite target; v1 scope still TBD | Rust is a behavioural port of Apache-2.0-derived C++; MIT-only metadata may be incomplete |
| Authored HLSL | `native/shaders/*.hlsl`, `renderer/crates/shaders/hlsl/*.hlsl` | original work, MIT unless translated | embedded in the DLL | one stale NRC hash header |
| DXC / DXIL | external `dxc.exe`; generated DXIL | Microsoft/LLVM tool licence; not committed | no (baked DXIL only) | build-tool version not recorded in the release manifest |
| AMD FidelityFX headers | `native/third_party/fsr4/**` | AMD MIT-style header notices + full SDK licence | yes (source repository) | none material for the vendored headers |
| AMD FidelityFX runtime DLLs | five `amd_fidelityfx_*.dll` | AMD licence; see [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) | only if the owner bundles them | repo files disagree on whether redistribution rights exist |
| Intel XeSS headers | `native/third_party/xess/**` | Intel Simplified Software License | yes (source repository) | licence text grants binary-form use; only source headers are vendored |
| NVIDIA NGX/DLSS | not committed | external build input | no | none if it stays external |
| Rust crates | `renderer/Cargo.lock` | 41 registry packages, all permissive expressions | linked into `dx12_mc.dll` | notice bundle generated (`renderer/THIRD-PARTY-NOTICES.md`, `NOTICE` §6); Unicode-3.0 text included; workspace SPDX decision pending manifest edit |
| Minecraft / Fabric | not redistributed | user supplies Minecraft, Fabric Loader and Fabric API | no | normal mod-ecosystem terms apply |

The strongest release blockers are (a) the AMD runtime-DLL decision and its notice
text, (b) the pending `renderer/Cargo.toml` SPDX edit (the Rust notice bundle
itself is generated and shipped in `NOTICE` section 6), and (c) the release
pipeline currently defaulting to the C++ DLL rather than the Rust DLL. Details
are in sections 6 and 7.

## 1. Repository-level licence and notice

### 1.1 Root `LICENSE`

[LICENSE](../LICENSE) is an MIT licence for original work, plus an explicit
third-party scope section:

* `LICENSE:1-21` - MIT text, copyright "2026 ShibbityShwab and contributors".
* `LICENSE:27-40` - MIT covers original work, including the Rust rewrite, build,
  deploy and benchmark tooling and documentation, but **not** code "copied or
  translated from upstream-derived code".
* `LICENSE:33-40` - the repository is "derived in part from the DirectXmod
  project" (`https://github.com/366862732/DirectXmod`, Apache-2.0); the Java mod
  is a source-level port and portions of `native/` descend from the upstream
  native DLL. Those portions remain Apache-2.0.
* `LICENSE:42-60` - list of changes made to upstream work.
* `LICENSE:65-75` - third-party material: AMD FidelityFX headers vendored under
  `native/third_party/fsr4/`; AMD runtime binaries "are not committed" and are
  "obtained and loaded at runtime by the user"; XeSS headers vendored; NGX/DLSS
  not committed.
* `LICENSE:76-79` - no affiliation or endorsement; no Mojang/Microsoft assets
  redistributed.

### 1.2 Root `NOTICE`

[NOTICE](../NOTICE) carries the Apache-2.0 attribution and change notice:

* `NOTICE:12-31` - upstream DirectXmod attribution, Apache-2.0, and the upstream
  NOTICE reproduced verbatim ("Copyright 2026 爱睡觉的白洲梓").
* `NOTICE:37-62` - the changes made in this repository (26.4 port, AMD Redstone
  integration, Rust rewrite, metadata fixes).
* `NOTICE:68-74` - original work MIT; DirectXmod-derived portions Apache-2.0;
  **"No file-by-file license header pass has been performed"**; the combined Java
  jar therefore declares `Apache-2.0` in `fabric.mod.json`.
* `NOTICE:80-88` - AMD SDK material. Line 84 says the runtime binaries are "NOT
  committed"; lines 85-88 say they remain AMD-copyrighted and AMD-licensed,
  obtained from the SDK and loaded by the user, and **"Nothing in this repository
  grants rights to those binaries."**
* `NOTICE:90-95` - XeSS headers vendored under `native/third_party/xess/LICENSE.txt`;
  no XeSS binary committed; NGX/DLSS not committed.
* `NOTICE:97-102` - trademarks and no-affiliation statement.
* `NOTICE:104-312` - Apache License 2.0 text. The redistribution conditions are at
  `NOTICE:200-232`; §4(b) requires modified files to carry prominent change
  notices (`NOTICE:208-210`) and §4(c) requires retention of copyright, patent,
  trademark and attribution notices (`NOTICE:211-215`).

### 1.3 Java mod metadata and packaging

* `java-mod/src/main/resources/fabric.mod.json:14` declares `"license": "Apache-2.0"`.
* `java-mod/build.gradle:41-50` copies the repository `LICENSE` and `NOTICE` into
  the jar under `META-INF/`, explicitly for Apache-2.0 §4(a)/(d).
* Built jars were inspected: `java-mod/build/libs/redstonerender-1.6.jar` and
  `redstonerender-1.6-ourDLL.jar` both contain `META-INF/LICENSE` and
  `META-INF/NOTICE`; they also contain `dx12_mc.dll`. They do **not** contain the
  five AMD DLLs.
* `java-mod/PORTING-NOTES.md:1-4` records the pre-rebrand upstream artifact
  (`DirectXmod-1.6.jar`, 1,415,077 bytes, 117 classes) and confirms this is a
  source-level port rather than a clean-room rewrite.

### 1.4 Rust workspace metadata

* `renderer/Cargo.toml:15-19` sets the workspace package licence to `MIT`:
  `license = "MIT"` (line 19), version `0.1.0`, edition 2024, rust-version 1.85.
* Nine workspace packages inherit that licence: `redstone-abi`, `redstone-diag`,
  `redstone-gpu`, `redstone-passes`, `redstone-rt`, `redstone-ffx`,
  `redstone-shaders`, `redstone-native`, and the `dx12host` tool.
* This is narrower than the root `LICENSE` statement that derived/translated
  portions remain Apache-2.0. See open question Q2.
* The workspace SPDX decision (declared `MIT`; reconciled expression
  `MIT OR Apache-2.0`) and the generated Cargo notice bundle are recorded in
  [LICENSING-2026-12-14.md](LICENSING-2026-12-14.md).

## 2. Frozen C++ reference

### 2.1 What is frozen

* Tag `cpp-reference-2026-12-13` is an annotated tag on commit
  `8e07de95a4d1968731a39b8fa951d3b16de3654c` (tagger date
  `Sun Dec 13 11:45:12 2026 +0700`), described as "Frozen C++ renderer oracle
  before the big-bang Rust rewrite (26.4, all Redstone features on)".
* `git diff cpp-reference-2026-12-13..HEAD -- native` is empty in this checkout:
  `native/` has not changed since the freeze.
* Inventory at this checkout: 72 files and 47,276 lines under `native/src/**`
  (`*.cpp`, `*.h`). The C++ tree is governed by `native/CMakeLists.txt`.
* `renderer/README.md:3-4` and `renderer/docs/PORTING-MANIFEST.md:3-4` both state
  that `native/` is the behavioural oracle and must not gain features.

### 2.2 Provenance basis

The only provenance statement is the repository-level text:

* `LICENSE:33-40` says the repository is derived in part from DirectXmod and that
  "portions of the native C++ renderer in `native/` descend from the upstream
  native DLL and have been substantially modified here."
* `NOTICE:12-31` reproduces the upstream attribution and NOTICE.
* `NOTICE:68-74` says no file-by-file header pass was performed.
* There is no upstream commit hash, upstream release tag, import manifest or
  per-file origin map in the C++ tree. The `cpp-reference-2026-12-13` tag pins
  this repository's snapshot, not the upstream revision it came from.
* A repository-wide search for SPDX/copyright headers in first-party sources
  found none in `native/src/**` or `java-mod/src/**`; the only files found with
  such markers were `native/src/third_party/dxc/dxcapi.h` (Microsoft/UIUC) and
  `java-mod/gradlew.bat` (Apache-2.0, Gradle wrapper).

### 2.3 Third-party material inside the C++ reference

* AMD FidelityFX SDK headers: 13 files under
  `native/third_party/fsr4/**` (`*.h`/`*.hpp`), plus the full licence at
  `native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` and a source map in
  `native/third_party/fsr4/README.md:3-23`.
* Intel XeSS headers: `native/third_party/xess/include/xess.h` and
  `xess_d3d12.h`, with `native/third_party/xess/LICENSE.txt`.
* Microsoft DXC header: `native/src/third_party/dxc/dxcapi.h:2-7` says
  "Copyright (C) Microsoft Corporation" and "distributed under the University of
  Illinois Open Source License. See LICENSE.TXT for details." **No `LICENSE.TXT`
  is vendored beside it.**
* NVIDIA NGX/DLSS: not committed. `native/CMakeLists.txt:26-46` requires an
  external `NGX_ROOT` containing `include/nvsdk_ngx.h` and
  `lib/Windows_x86_64/x64/nvsdk_ngx_d.lib`; `LICENSE:75` and `NOTICE:94-95` say
  it is not committed. It is a build-time input, not redistributed here.

### 2.4 Distribution consequence

If a C++ `dx12_mc.dll` built from `native/` is ever shipped, the Apache-2.0
obligations for the DirectXmod-derived portions apply to that binary as well as
to the source repository. The rewrite target is the Rust DLL (v1 scope is not
yet frozen, `docs/PRODUCT.md:253-256`), but the deploy script currently defaults
to the C++ build if it exists; see
[DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) section 6.

## 3. Rust crates

### 3.1 Build pins

* `renderer/Cargo.lock` is committed. `scripts/build-renderer.ps1:38-42` passes
  `--locked` when the lock file exists.
* `renderer/rust-toolchain.toml:1-4` pins `channel = "1.100.0"` and target
  `x86_64-pc-windows-msvc`.
* `cargo metadata --locked --offline` resolves 50 packages: 9 workspace packages
  and 41 registry packages. The inventory below comes from that metadata.

### 3.2 Declared licence inventory

All 41 registry packages declare permissive licences. There is no copyleft
licence in the lock file.

| Declared expression | Count | Packages |
|---|---:|---|
| `MIT OR Apache-2.0` | 33 | `cc`, `cfg-if`, `find-msvc-tools`, `jni`, `jni-macros`, `jni-sys`, `jni-sys-macros`, `log`, `proc-macro2`, `quote`, `rustc_version`, `semver`, `shlex`, `simdutf8`, `syn` (2.0.119 and 3.0.10), `thiserror`, `thiserror-impl`, `windows` 0.101.0 and its `windows-*` sub-crates, `windows-link` (0.101.0 and 0.2.1), `windows-sys` |
| `MIT` | 2 | `bytes`, `combine` |
| `Apache-2.0 OR MIT` | 1 | `simd_cesu8` |
| `Unlicense OR MIT` | 2 | `memchr`, `winapi-util` |
| `Unlicense/MIT` | 2 | `same-file`, `walkdir` |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 | `unicode-ident` |

Direct dependencies of `redstone-native` are `jni`, `thiserror`, `windows`,
`cc` (build), plus the local `redstone-*` path crates
(`renderer/crates/native/Cargo.toml:11-38`). `redstone-ffx` also uses `windows`
for the dynamic loader and D3D12 types, and `cc` for the MSVC SEH translation
unit (`renderer/crates/ffx/Cargo.toml:17-35`). Proc-macro and build-only crates
(`jni-macros`, `thiserror-impl`, `cc`, `find-msvc-tools`, `shlex`, the `windows-*`
proc-macro crates) are not linked into the DLL, but they are part of the source
build and should be covered by the source-distribution notice bundle.

### 3.3 Notice coverage (F4)

* Resolved by [`renderer/THIRD-PARTY-NOTICES.md`](../renderer/THIRD-PARTY-NOTICES.md)
  and `NOTICE` section 6: 41/41 registry packages with versions, links,
  checksums, copyright/attribution lines and all four licence texts
  (Apache-2.0, MIT, Unicode-3.0, Unlicense). The pinned inventory is
  `renderer/third-party/packages.json`; `renderer/tools/gen-third-party-notices.py
  --check` verifies it offline.
* The three jni-rs crates (`jni`, `jni-macros`, `jni-sys-macros`) ship no
  LICENSE file in their crates.io tarballs; their copyright/text attribution is
  taken from the upstream repositories at the pinned tags and recorded in the
  inventory.
* `same-file` and `walkdir` publish the non-SPDX expression `Unlicense/MIT`;
  the bundle interprets it as `Unlicense OR MIT` and elects MIT.
* The workspace metadata still declares `MIT`; the reconciled expression is
  `MIT OR Apache-2.0`. The one-line `renderer/Cargo.toml` edit remains pending
  because this branch is notices/docs-only; see
  [LICENSING-2026-12-14.md](LICENSING-2026-12-14.md).

### 3.4 Porting provenance

The Rust tree is not an independent clean-room implementation in the narrow
sense: it is a behavioural port of the frozen C++ oracle.

* `renderer/README.md:3-4` - the C++ tree is "used only as the behavioural
  oracle".
* `renderer/docs/PORTING-MANIFEST.md:3-4` - the target reproduces the same
  199-export JNI ABI.
* `renderer/docs/PORTING-MANIFEST.md:18-31` - per-module porting rulings, with
  the C++ tree retained as the behavioural reference.

The root `LICENSE:27-38` says MIT covers "new code that is not copied or
translated from upstream-derived code"; translated code from the
Apache-2.0-derived C++ remains Apache-2.0. The Rust workspace metadata declares
MIT only. This may be correct if the Rust code is treated as original, but it is
not documented per crate. See Q2.

## 4. Authored HLSL and DXC

### 4.1 Authored shader sources

C++-era authored HLSL (frozen, read-only):

* `native/shaders/rt_sun_cone_shadow.hlsl` (15,044 bytes)
* `native/shaders/rt_lighting.hlsl` (12,060 bytes)
* `native/shaders/rt_reflections.hlsl` (4,993 bytes)
* `native/shaders/nrc_gi.hlsl` (51,534 bytes)

Rust-era authored HLSL (`renderer/crates/shaders/hlsl/`):

* `dxr_smoke.hlsl`, `nrc_gi.hlsl`, `rr_gbuffer_prepare.hlsl`,
  `rr_gbuffer_resolve.hlsl`, `rr_prepare.hlsl`, `rt_gbuffer.hlsl`,
  `rt_hand_denoise_spatial.hlsl`, `rt_hand_denoise_temporal.hlsl`,
  `sun_mask_probe.hlsl`.

`renderer/docs/SHADERS.md:10-16` records 12 authored shaders embedded in the
catalog and 16 pending shader rows. The count includes the two NRC/RR families
with multiple entry points; `redstone-shaders` is the authoritative catalog.

The `.asm` and `.dxil` files in `native/shaders/` (`fixed.*`, `mine.*`, `new.*`,
`sun_cone_test.*`) are tracked scratch artifacts, not independent sources;
`renderer/docs/SHADERS.md:41` calls them scratch artifacts. Their provenance
follows the HLSL they were generated from.

### 4.2 Hash/provenance chain

* `native/shaders/embed-hlsl.ps1:26-30` reads the HLSL as UTF-8, normalises CRLF
  to LF, hashes the exact text with SHA-256, and writes the hash into the
  generated header (`native/src/rt_*_hlsl.h`). The runtime logs the hash.
* `native/shaders/embed-nrc.ps1:19-33` does the same for `nrc_gi.hlsl` into
  `native/src/nrc_gi_hlsl.h`.
* Current generated values:
  * `native/src/rt_sun_cone_hlsl.h:5` -> `bf0ea4ec027aed5a...`
  * `native/src/rt_lighting_hlsl.h:5` -> `93a61e95f8a7fc56...`
  * `native/src/rt_reflections_hlsl.h:5` -> `a97c110555e21d90...`
  * `native/src/nrc_gi_hlsl.h:5` -> `eba62f2b96d16632...`
* **Known inconsistency:** `renderer/docs/SHADERS.md:61` records the NRC source
  as SHA-256 `ba30a880...`, and `renderer/docs/SHADERS.md:369` calls the C++
  header stale (`eba62f2b...` recorded, `ba30a880...` source). The Rust catalog
  pins the source copy at `renderer/crates/shaders/hlsl/nrc_gi.hlsl`. Do not rely
  on the C++ NRC hash until the header is regenerated. This is a provenance
  defect, not a new licence issue.
* Rust `source_sha256` provenance is emitted by the shader catalog and the
  `provenance_line`/RTPSO logs, for example
  `renderer/crates/rt/src/rtpso.rs:182-214`, and the Ray Regeneration log at
  `renderer/crates/ffx/src/rayregen.rs:2335-2342`.

### 4.3 DXC

DXC is a build-time tool, not a committed dependency:

* `renderer/crates/shaders/build.rs:1-33` compiles catalogued RT shaders at build
  time with `dxc.exe`; discovery order is `DX12_DXC_EXE`, `DX12_DXC_DIR`,
  `<repo>/tools/dxc/bin/x64/dxc.exe`, the legacy layout beside the checkout, the
  highest Windows Kits `bin\\*\\x64\\dxc.exe`, then `PATH`.
* Missing DXC is not a build failure: the build emits an empty artifact table
  and consumers use the runtime `dxcompiler.dll` fallback. A found-but-failing
  DXC is a hard error (`renderer/crates/shaders/build.rs:19-24`).
* `renderer/docs/SHADERS.md:230-236` records the same build-time/runtime split.
* The current release build found DXC and baked 18 `BakedArtifact` entries. The
  generated build metadata records:
  `dxcompiler.dll: 1.10(5607-b6a4228f)(1.10.2611.19) - 1.10.2611.19 (b6a4228f9)`
  (`renderer/target/release/build/redstone-shaders-*/out/artifacts.rs`; this is a
  build artifact, regenerate it to verify).
* The tool itself is not in the repository. A local copy beside the checkout at
  `tools/dxc/` had Microsoft-signed binaries and the licence files
  `LICENCE-MIT.txt`, `LICENSE-LLVM.txt`, `LICENSE-MS.txt`; those are outside the
  repository and are not part of the release.
* `native/src/third_party/dxc/dxcapi.h:2-7` is the only DXC file in the repo. It
  is a Microsoft header under the University of Illinois Open Source License,
  whose `LICENSE.TXT` is not vendored. Add the UIUC text if this header remains
  in the distribution.
* The C++ RT path searches for `dxcompiler.dll` at runtime
  (`native/src/dx12_rt_scene.cpp:466-490`), and the Rust fallback does the same.
  Neither `dxcompiler.dll` nor `dxil.dll` is shipped. The current Rust release
  contains baked DXIL for the catalogued shaders; a release built without DXC
  would require a user/system `dxcompiler.dll` and would need its own notice and
  support story.
* `d3dcompiler_47.dll` is used through the OS (`D3DCompile`) for non-DXIL
  pipelines; it is a Windows component, not redistributed here.

## 5. AMD FidelityFX material

### 5.1 Headers

* 13 headers under `native/third_party/fsr4/**`; each carries AMD's copyright
  and MIT-style permission notice (for example
  `native/third_party/fsr4/api/include/ffx_api.h:1-20`).
* `native/third_party/fsr4/README.md:3-23` says the directory contains only
  public FidelityFX SDK v2.4.0 headers, lists the upstream paths, and says the
  header contents are unmodified.
* `native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` is the full SDK licence.
  It is structured in two grants:
  * lines 1-35: the top AMD grant applies to all files **except as noted below**;
    it permits binary-form redistribution with notice, forbids reverse
    engineering, and carries disclaimers;
  * lines 37-982: an exception list, including the five signed DX12 DLLs at
    lines 649-657;
  * lines 983-992: the exception list is subject to an MIT-style grant
    ("use, copy, modify, merge, publish, distribute, sublicense, and/or sell")
    with the copyright/permission notice requirement.
* This is the textual basis for the AMD DLL distribution question. It is
  analysed in [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) section 4; do not treat
  the top grant alone as the operative terms for the signedbin DLLs.

### 5.2 Runtime DLLs

The five AMD-signed DX12 DLLs are external to the repository:

* `amd_fidelityfx_dx12.dll` (loader; SDK file `amd_fidelityfx_loader_dx12.dll`)
* `amd_fidelityfx_upscaler_dx12.dll`
* `amd_fidelityfx_denoiser_dx12.dll`
* `amd_fidelityfx_framegeneration_dx12.dll`
* `amd_fidelityfx_radiancecache_dx12.dll`

They are not tracked by git (`.gitignore:9-10` ignores `*.dll`; `git ls-files
'*.dll'` is empty), `native/runtime/` is absent, and the built jars contain only
`dx12_mc.dll`, not the AMD DLLs. Versions, sizes, hashes and signature evidence
are in [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) section 2.

### 5.3 The repository's own statements disagree

* `docs/PRODUCT.md:47` says "licence allows binary redistribution with notices,
  but whether we bundle or fetch them is an owner decision".
* `NOTICE:85-88` says the binaries "remain copyrighted and licensed by AMD" and
  "Nothing in this repository grants rights to those binaries."
* `LICENSE:69-72` says they are "not committed", "AMD-copyrighted and
  AMD-licensed", and "obtained and loaded at runtime by the user."
* The vendored SDK licence at lines 983-992 does contain a licence text that
  purports to grant redistribution rights for the exception list. The three
  statements are therefore not consistent, regardless of which distribution
  option is chosen. This is Q1/Q5.

### 5.4 Other SDK material

* Intel XeSS: `native/third_party/xess/LICENSE.txt:1-9` is the Intel Simplified
  Software License (October 2022), which grants use and redistribution of the
  software "provided in binary form only", without modification. The repository
  vendors source headers (`xess.h`, `xess_d3d12.h`), and the header itself says
  use is governed by the licence and that copying/distributing without Intel's
  prior written permission is prohibited unless the licence provides otherwise
  (`native/third_party/xess/include/xess.h:1-9`). The vendored text therefore
  does not clearly grant redistribution of source-form headers. XeSS is not in
  the Rust product, but the headers remain in the source repository. See Q4.
* NVIDIA NGX/DLSS: not committed; build-time external only. No redistribution
  obligation in this repository beyond not shipping the SDK.

## 6. Gaps and open questions

| ID | Gap / question | Evidence | Why it matters |
|---|---|---|---|
| Q1 | Does the MIT-style exception at `LICENSE-FidelityFX-SDK.md:983-992` apply to the five signedbin DLLs, and is that the complete applicable AMD terms? | exception list lines 649-657; `docs/PRODUCT.md:47`; `NOTICE:87-88` | decides whether bundling is available; needs owner/legal sign-off |
| Q2 | Is the Rust workspace's MIT-only metadata correct for code translated from the Apache-2.0-derived C++ oracle? | `renderer/Cargo.toml:19`; `LICENSE:27-38`; `renderer/docs/PORTING-MANIFEST.md:3-4` | decision recorded: `MIT OR Apache-2.0`; one-line manifest edit pending (see `docs/LICENSING-2026-12-14.md`) |
| Q3 | How will Apache-2.0 §4(b)/(c) per-file change/attribution notices be satisfied for `java-mod/` and `native/`? | `NOTICE:68-74` admits no file-by-file pass; `NOTICE:208-215` | source and binary distribution compliance |
| Q4 | Do the vendored XeSS source headers have a redistribution basis under the Intel licence? | `LICENSE.txt:1-9`; `xess.h:1-9` | source repository distribution; remove or verify before release |
| Q5 | Should `NOTICE`/`LICENSE` be corrected even for the user-supplied option? | `NOTICE:87-88` vs the vendored MIT-style grant | the current text is internally inconsistent and may confuse users/legal |
| Q6 | Where is the upstream DirectXmod commit/tag pinned? | no upstream SHA/import manifest; only `LICENSE:33-40` and `java-mod/PORTING-NOTES.md:1-4` | reproducible provenance; Apache change notices |
| Q7 | Where is the Rust third-party notice bundle, including Unicode-3.0? | **Resolved:** `renderer/THIRD-PARTY-NOTICES.md`, `NOTICE` section 6, pinned `renderer/third-party/` | MIT/Apache/Unicode notice obligations |
| Q8 | Is the NRC header hash stale? | `native/src/nrc_gi_hlsl.h:5` `eba62f2b...` vs `SHADERS.md:61` `ba30a880...` | provenance claims do not match the source |
| Q9 | Which DXC version and licence texts ship/are recorded for a release built without DXC? | `renderer/crates/shaders/build.rs:19-33`; no release manifest | reproducibility and third-party notice |
| Q10 | Is the deploy/release pipeline using the Rust DLL or the C++ default? | `scripts/deploy-dx12-26.4.ps1:51-58`; `native/build-native/bin/dx12_mc.dll` exists | ships the wrong provenance/licence and an obsolete binary |
| Q11 | Is the `java-mod/src/main/resources/dx12_mc.dll` stale resource still intended? | 505,856-byte file, hash `F6C1...`; base jar embeds it; `Dx12Native.java:57-79` overwrites local DLL from jar | a base jar can overwrite a newer DLL with the stale one |
| Q12 | Is the DirectXmod URL in `LICENSE`/`NOTICE` live? | `docs/PRODUCT.md:45` calls the URL dead; `LICENSE:33-40` uses it | attribution/notice accuracy |

## 7. Recommended actions and checklist

Priority order:

1. **Decide the AMD DLL option** in [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md)
   and obtain owner/legal sign-off on the exception grant if bundling.
2. **Fix the release pipeline** so it ships `renderer/out/dx12_mc.dll` (Rust)
   explicitly, and so the jar's embedded DLL is the same file. The current deploy
   default selects `native/build-native/bin/dx12_mc.dll` when present.
3. **Add a third-party notice bundle** to the release: AMD (if bundling), Rust
   crates, Unicode-3.0, Unlicense/MIT choices, and DXC/UIUC if `dxcapi.h` ships.
4. **Reconcile the Apache-2.0 story**: either add per-file notices or document a
   defensible repository-wide notice approach; pin the upstream DirectXmod
   commit/tag.
5. **Resolve the Rust MIT vs Apache-derived question** per crate: the decision
   (`MIT OR Apache-2.0`) is recorded in `docs/LICENSING-2026-12-14.md`; apply
   the pending one-line `renderer/Cargo.toml` edit.
6. **Regenerate the NRC header** (or mark the C++ path stale) so the logged hash
   matches the source.
7. **Resolve XeSS**: verify Intel's terms for source headers or remove the
   vendored headers from the release tree.
8. **Pin DXC** in the release manifest (version, hash, licence) and document the
   no-DXC fallback.
9. **Remove the stale `java-mod/src/main/resources/dx12_mc.dll` path** or make the
   build overwrite it with the exact release DLL; never ship the base jar.
10. **Publish a release manifest** with SHA-256 for the jar, `dx12_mc.dll`, the
    five AMD DLLs (if bundled), and the notice files.

Release checklist:

- [ ] Owner/legal decision on AMD DLL distribution is recorded.
- [ ] AMD notice text (copyright + permission) is in the release if bundled.
- [ ] `NOTICE`/`LICENSE`/`README` describe the chosen option truthfully.
- [x] Rust third-party notice bundle generated from `renderer/Cargo.lock`.
- [x] Unicode-3.0, Unlicense/MIT and Apache-2.0 texts included as required.
- [ ] Apply the one-line `MIT OR Apache-2.0` change in `renderer/Cargo.toml`
      (docs-only branch left it pending).
- [ ] Apache modification notices for DirectXmod-derived files resolved.
- [ ] Upstream DirectXmod commit/tag pinned in a provenance file.
- [ ] NRC header hash regenerated; shader hashes logged and matched.
- [ ] DXC version/licence recorded; no unlicensed DXC binary shipped.
- [ ] XeSS header redistribution verified or headers removed.
- [ ] Release uses the Rust DLL and the jar contains the same bytes.
- [ ] Stale `java-mod/src/main/resources/dx12_mc.dll` removed from the release
      path.
- [ ] Release manifest and SHA-256 sums published.
- [ ] No AMD or other third-party binaries added to git history.
