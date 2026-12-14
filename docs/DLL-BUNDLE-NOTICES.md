# AMD FidelityFX signed-DLL bundle - notices, checksums and packaging

Status: owner-approved 2026-12-14. Basis: `docs/OWNER-DECISIONS.md` D8 ("bundle for
one-install v1, if you accept the notice edits"), the vendored AMD FidelityFX SDK
licence text at `native/third_party/fsr4/LICENSE-FidelityFX-SDK.md`, and the
provenance inventory in `docs/PROVENANCE.md` / `docs/DLL-DISTRIBUTION.md`.

This document is the **canonical record** for the bundled payload: the pinned
file list, versions, sizes and SHA-256, the AMD notice text that must travel with
the binaries, the machine-readable manifest that the build/deploy scripts read,
and the legal caveats. It is an engineering/compliance record, not legal advice,
and it does not represent review or approval by AMD.

## 1. Distribution model (owner decision D8)

The five AMD-signed FidelityFX DX12 binaries are **bundled with release
installations** and are **not committed to this repository**:

* `.gitignore` excludes `*.dll`; no AMD binary is in this repository's git
  history and none may be added to it.
* A release archive/installer carries the five pinned DLLs, AMD's notice, the
  full AMD licence text, and a SHA-256 manifest.
* At install time the five files are copied beside `dx12_mc.dll` in
  `<instance>/.minecraft/dx12mod/`, where the native loaders look first
  (`DX12_*_DLL_DIR` -> `dx12_mc.dll` directory -> system search path).
* The jar does **not** contain the AMD binaries. It does carry the AMD notice,
  the AMD licence and the pinned manifest in `META-INF/` so that the distributed
  jar is self-describing (see §5.3).

**User-supplied installs remain supported.** Nothing above requires a user to use
the bundled copy: `scripts/deploy-dx12-26.4.ps1 -FsrDllDir <dir>` and the
`DX12_*_DLL_DIR` environment variables still stage AMD DLLs from a local SDK
copy, and the native loaders still fall back to a user-installed copy. Both
bundled and user-supplied binaries are governed by AMD's terms, not by this
project's MIT/Apache-2.0 grants.

The product deploys the loader under the name `amd_fidelityfx_dx12.dll`
(SDK file: `amd_fidelityfx_loader_dx12.dll` - a renamed copy). The native loader
also accepts the canonical SDK name. Under the exception grant (§4) the rename
and redistribution are permitted with the AMD notice.

## 2. Pinned payload

Observed and verified on 2026-12-14 in both `DX12-26.4` and
`DX12-26.4-factory` instances; every file has a valid Authenticode signature
from `CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US`.
Component versions are those exposed by the FidelityFX SDK 2.4.0 providers
(`README.md` and `native/third_party/fsr4/README.md`).

| Deployed name | SDK name | FileVersion | Bytes | SHA-256 | Role |
|---|---|---:|---:|---|---|
| `amd_fidelityfx_dx12.dll` | `amd_fidelityfx_loader_dx12.dll` | 2.3.0.4555 | 39,184 | `E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB` | ffx-api loader |
| `amd_fidelityfx_upscaler_dx12.dll` | same | 4.1.2.4555 | 57,664,272 | `AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE` | FSR 4 upscaling |
| `amd_fidelityfx_denoiser_dx12.dll` | same | 1.2.1.4555 | 8,993,552 | `4CA5182D5C8A855441E0C82673716E4776F9AFCFADFDB4225D2FC6113B0F853C` | Ray Regeneration denoiser |
| `amd_fidelityfx_framegeneration_dx12.dll` | same | 4.0.2.4555 | 29,679,376 | `E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6` | Frame Generation + FI swapchain |
| `amd_fidelityfx_radiancecache_dx12.dll` | same | 0.9.0.4555 | 800,528 | `C87394EBF928E681CD66BEA3A3A90E9CE43D0B8682FC8A404BA4512B38D88F50` | Radiance Caching (NRC) |

**Total payload: 97,176,912 bytes (92.70 MiB).**

Caveat: the local extracted SDK archive used as a cross-check contained only
three of the five files (loader, denoiser, radiancecache); the upscaler and
framegeneration hashes are instance observations with identical hashes in both
instances. Before publishing a release, verify all five against the official
FidelityFX SDK 2.4.0 archive (`Kits/FidelityFX/signedbin/`). See §6.

### 2.1 Load-time enforcement (Rust renderer, audit gap B4)

`renderer/crates/ffx/src/trust.rs` extracts this document's §8 manifest at build
time (via `build.rs`, so this file is the only pin) and verifies every DLL
before loading it: exact size, SHA-256, the four-part `VS_FIXEDFILEINFO` file
version. The provider handle is version-pinned after `ffxCreateContext` (the
low 32 bits of the reported id must be the SDK 2.4.0 FFX API version).

**Authenticode is deliberately not a runtime check.** Two in-client
integrations of an Authenticode gate (`6777c58` with an online retry, then
`a8ae434` with cache-only/no-revocation flags and a 5 s worker) hung the Rust
startup after `configureSurface`; `DX12_FFX_TRUST=off` passed on the same DLL.
The load gate is now stat + SHA-256 + version-resource only: no certificate
store, CRL/OCSP, HTTP or worker-thread operation, and a source-level test fails
if a signature/certificate/loader API is reintroduced. The AMD signer and
Authenticode verdict remain **release-QA** checks (§7, and the deploy script's
`Get-AuthenticodeSignature` pass); the manifest's signer string is still parsed
and required. See `docs/FFX-TRUST-2026-12-14.md`.

`DX12_FFX_TRUST` selects the policy: `enforce` (default), `warn` or `off`. Under
`enforce`, a file that exists but fails the pin is a typed `FfxError::Trust`
logged as `[ffx-trust] … FAIL` and is never loaded; a bare-PATH candidate is
resolved before hashing and the loaded module path is checked against the file
that was hashed, so a same-named copy from another directory is rejected rather
than silently used. A mixed SDK cannot serve a context. `warn`/`off` are
explicit operator escape hatches for a user-supplied, differently pinned SDK,
not supported release configurations. The Java-visible `dx12GetFsr4Status`
string carries a one-line `ffx trust:` segment; no ABI symbol is added.

The frozen C++ oracle (`native/`) does not perform these checks. The Rust
renderer is the release lane; see `renderer/docs/FFX.md` §3.1.

## 3. AMD notice text (canonical)

This is the notice that must accompany the bundled binaries. The deploy script
extracts exactly this block (markers included) into
`AMD-FIDELITYFX-NOTICE.txt` in `dx12mod/`, the release root, and the jar's
`META-INF/`. Do not edit it without updating `NOTICE` §4 and re-running the
release checks.

<!-- AMD-FIDELITYFX-NOTICE-BEGIN -->
AMD FIDELITYFX SDK - NOTICE FOR BUNDLED SIGNED DX12 BINARIES
=====================================================================

This file accompanies the five AMD-signed FidelityFX DX12 binaries distributed
with Redstone Render releases (AMD FidelityFX SDK 2.4.0). They are not part of
this project's source repository and are governed by AMD's terms, not by this
project's MIT or Apache-2.0 licences.

  amd_fidelityfx_dx12.dll                   (SDK: amd_fidelityfx_loader_dx12.dll)
  amd_fidelityfx_upscaler_dx12.dll
  amd_fidelityfx_denoiser_dx12.dll
  amd_fidelityfx_framegeneration_dx12.dll
  amd_fidelityfx_radiancecache_dx12.dll

Versions, sizes and SHA-256 are recorded in FIDELITYFX-MANIFEST.json and
SHA256SUMS.txt installed with these files. The full AMD licence text is in
LICENSE-FidelityFX-SDK.md (also in this repository at
native/third_party/fsr4/LICENSE-FidelityFX-SDK.md).

Copyright (C)  Advanced Micro Devices, Inc. All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the “Software”), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED “AS IS”, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

Basis: native/third_party/fsr4/LICENSE-FidelityFX-SDK.md. The exception list
(lines 37-982) names the five signed DX12 binaries at lines 649-657 and puts
that list under the MIT-style grant at lines 983-992; the text above is that
grant. The deployed loader is a renamed copy of the SDK file (the SDK name is
shown in parentheses). Redstone Render relies on that exception grant; this
notice does not represent AMD review or approval of this distribution.
<!-- AMD-FIDELITYFX-NOTICE-END -->

## 4. Licence basis (text only)

`native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` (992 lines) is structured as:

1. **Top grant, lines 1-35.** Applies to all files "except as noted below";
   permits installation, reproduction, copying and distribution **in binary
   form only**; forbids reverse engineering, decompilation or disassembly;
   requires the copyright notice, permission notice and disclaimers to be
   reproduced in the documentation/materials.
2. **Exception list, lines 37-982.** Names the signed DX12 binaries at
   lines 649-657: `amd_fidelityfx_denoiser_dx12.dll`,
   `amd_fidelityfx_framegeneration_dx12.dll`,
   `amd_fidelityfx_loader_dx12.dll`,
   `amd_fidelityfx_radiancecache_dx12.dll`,
   `amd_fidelityfx_upscaler_dx12.dll` (plus the loader `.lib` and Vulkan
   variants, which this product does not ship).
3. **MIT-style grant, lines 983-992.** Puts the exception list under the
   copyright/permission text reproduced in §3.

Both plausible readings therefore permit redistribution with notice; the
conservative package ships the **full** licence file (both grants, the
disclaimers and the no-reverse-engineering condition) plus the notice text, so
either reading is satisfied. The exception grant, not the binary-only top
grant, is the operative text for a *renamed* loader because it grants the right
to modify.

## 5. Packaging

### 5.1 Bundle directory (not committed)

Default: `<repo>/vendor/fidelityfx-sdk-2.4.0/signedbin/`, overridable with
`-BundleDir` or `DX12_FSR_BUNDLE_DIR`. Create it from an official SDK 2.4.0
copy:

```powershell
.\scripts\deploy-dx12-26.4.ps1 -StageBundle -FsrDllDir <SDK signedbin dir>
```

`-StageBundle` copies each file under its **SDK name**, verifies size + SHA-256
against §2 first (fails closed), and writes `SHA256SUMS.txt`,
`AMD-FIDELITYFX-NOTICE.txt`, `LICENSE-FidelityFX-SDK.md` and
`FIDELITYFX-MANIFEST.json` beside them. No AMD binary enters git (`*.dll` is
ignored) and the bundle is a release artifact, not source; the notice/manifest/
sums text files would show as untracked if the bundle is staged inside the
checkout, so stage it outside the repository or add the bundle directory to
`.gitignore` (a follow-up outside this change's file scope).

```text
vendor/fidelityfx-sdk-2.4.0/signedbin/
  amd_fidelityfx_loader_dx12.dll
  amd_fidelityfx_upscaler_dx12.dll
  amd_fidelityfx_denoiser_dx12.dll
  amd_fidelityfx_framegeneration_dx12.dll
  amd_fidelityfx_radiancecache_dx12.dll
  AMD-FIDELITYFX-NOTICE.txt
  LICENSE-FidelityFX-SDK.md
  FIDELITYFX-MANIFEST.json
  SHA256SUMS.txt
```

### 5.2 Deploy / install

`scripts/deploy-dx12-26.4.ps1` resolves each DLL in this order:

1. the bundle directory (`-BundleDir` / `DX12_FSR_BUNDLE_DIR` / default path),
2. the existing search path (`-FsrDllDir`, `DX12_FSR_DLL_DIR`,
   `<repo>/native/runtime`, `<repo>/tools/fsr-sdk-2.4/signedbin`, legacy
   locations) - the **factory path**: on the factory instance
   `DX12_FSR_DLL_DIR` points at that instance's own `dx12mod/`, so the files are
   already in place and are kept;
3. an already-installed `dx12mod/<target>.dll`.

Bundle sources are verified against §2 and **fail closed** on mismatch.
Search-path and already-installed sources are verified too and warn on
mismatch (a factory instance may legitimately hold a different SDK); add
`-StrictFfxVerify` to fail closed everywhere, or `-SkipFfxVerify` to bypass
verification deliberately (never for a release).

When the DLLs are resolved or already installed, the script also stages into
`dx12mod/`: `AMD-FIDELITYFX-NOTICE.txt`, `LICENSE-FidelityFX-SDK.md`,
`FIDELITYFX-MANIFEST.json` and `SHA256SUMS.txt` (five DLLs + `dx12_mc.dll`).

The packaged `dx12_mc.dll` is chosen by `-DllSource` when `-DllPath` is not
given: `auto` (default) takes the newest of `renderer/out` (Rust product),
`native/out` and `native/build-native/bin` (frozen C++ oracle), so "build then
deploy" packages the build that was just produced; `rust` and `oracle` force a
lane. The resolved source, size and SHA-256 are printed, and an oracle
selection is called out as "not the Rust product".

### 5.3 Jar

The base jar (`redstonerender-<version>.jar`) is **not shippable**: Gradle copies
`java-mod/src/main/resources/dx12_mc.dll` (a stale 505,856-byte file) into it.
The deploy script repackages into `redstonerender-<version>-ourDLL.jar`, replacing
that entry with the selected DLL and refreshing `META-INF/LICENSE` and
`META-INF/NOTICE` from the repository (so a repackaged jar cannot ship an older
notice than the source tree), plus adding:

* `META-INF/AMD-FIDELITYFX-NOTICE.txt`
* `META-INF/LICENSE-FidelityFX-SDK.md`
* `META-INF/FIDELITYFX-MANIFEST.json`
* `META-INF/FIDELITYFX-SHA256SUMS.txt`

It then re-reads the packaged jar and fails unless `dx12_mc.dll` has exactly one
entry and its SHA-256 equals the selected DLL, `META-INF/LICENSE`/`NOTICE` equal
their repository files, and the four AMD notice/manifest entries are present.
The shipped jar/DLL pair therefore cannot drift. The AMD binaries are never
added to the jar.

### 5.4 Release distribution

```powershell
.\scripts\deploy-dx12-26.4.ps1 -NoLaunch -BundleDir .\vendor\fidelityfx-sdk-2.4.0\signedbin `
    -ReleaseDistDir .\dist\redstonerender-1.6
```

`-ReleaseDistDir` implies no launch and requires a verified bundle (source =
bundle, size + SHA-256 pinned). Add `-DllSource rust` when the release must
package the Rust product regardless of build times. It writes
(creates/overwrites, never deletes):

```text
dist/redstonerender-1.6/
  mods/redstonerender-1.6-ourDLL.jar
  dx12mod/
    dx12_mc.dll
    amd_fidelityfx_dx12.dll
    amd_fidelityfx_upscaler_dx12.dll
    amd_fidelityfx_denoiser_dx12.dll
    amd_fidelityfx_framegeneration_dx12.dll
    amd_fidelityfx_radiancecache_dx12.dll
    AMD-FIDELITYFX-NOTICE.txt
    LICENSE-FidelityFX-SDK.md
    FIDELITYFX-MANIFEST.json
    SHA256SUMS.txt
  LICENSE
  NOTICE
  DLL-BUNDLE-NOTICES.md
  LICENSE-FidelityFX-SDK.md
  AMD-FIDELITYFX-NOTICE.txt
  FIDELITYFX-MANIFEST.json
  SHA256SUMS.txt          # every file in the tree, relative paths
```

A **separate release script is not required**: the deploy script already builds
and repackages the jar, installs the DLLs and can now assemble the distribution.
A dedicated `release.ps1` would only be justified for code signing or archive
compression - neither is in this scope.

### 5.5 Build gate

`scripts/build-renderer.ps1` writes `renderer/out/dx12_mc.sha256` next to the
built product DLL, so a release manifest can consume the hash mechanically. If
the bundle directory exists, the script verifies it against §2 and reports the
payload total; a mismatch is a warning by default and a failure with
`-RequireBundle` (a release build should pass `-RequireBundle`).
`-VerifyBundle` runs only the payload check and exits without a cargo build;
`-BundleDir` overrides the location.

## 6. Legal caveat - needs owner/AMD confirmation

The bundle is implemented on the strength of AMD's licence text as vendored, not
on a legal opinion or an AMD statement. Before a public release, the owner (and,
for certainty, AMD) should confirm:

1. That the §983-992 exception grant is intended to cover the **signedbin
   binaries**, not only the listed source files (the list calls its entries
   "source files" though several are DLLs).
2. That the vendored licence is complete and current for SDK 2.4.0 and that the
   SDK archive carries no additional EULA governing the signedbin DLLs.
3. Whether the top grant's disclaimers and no-reverse-engineering condition must
   also be reproduced (the package ships the full licence, which covers this
   conservatively).
4. That no export-control, trademark or driver-redistribution restriction
   outside the licence text applies.
5. That the renamed loader (`amd_fidelityfx_dx12.dll`) is acceptable under the
   exception grant's modification right.

Until that confirmation exists, this document states only what the licence text
says. It is not a claim that AMD approved or reviewed this distribution.

## 7. Release QA checklist

Bundled DLLs:

- [ ] All five files verified against the official SDK 2.4.0 archive (the local
      `signedbin/` cross-check has only three).
- [ ] Size and SHA-256 match §2 (`-StageBundle` fails closed on mismatch).
- [ ] Authenticode: `Valid`, signer `CN=Advanced Micro Devices, ...`.
- [ ] Total payload 97,176,912 bytes.
- [ ] `AMD-FIDELITYFX-NOTICE.txt`, `LICENSE-FidelityFX-SDK.md`,
      `FIDELITYFX-MANIFEST.json`, `SHA256SUMS.txt` present in `dx12mod/` and at
      the release root.
- [ ] `SHA256SUMS.txt` verifies on a copy of the release tree.

Jar:

- [ ] Only `*-ourDLL.jar` is published; the base jar is not.
- [ ] Jar contains exactly one `dx12_mc.dll`, byte-identical to the released
      `dx12_mc.dll` (the deploy script enforces this).
- [ ] Jar `META-INF/` carries the AMD notice, AMD licence and pinned manifest.

Install:

- [ ] Clean machine, no SDK and no `System32` provider: the client runs from the
      bundled DLLs.
- [ ] Remove one DLL: the renderer fails with a typed `DllNotFound` naming the
      candidates, not a crash.
- [ ] Wrong-version DLL in `dx12mod/`: the Rust renderer fails closed with a
      typed `FfxError::Trust` naming the mismatched field under the default
      `DX12_FFX_TRUST=enforce`; the frozen C++ oracle still does not verify
      hashes and relies on release QA.
- [ ] Upgrade replaces all five DLLs and `dx12_mc.dll` atomically.
- [ ] Provider versions in `dll-diag.log` match §2.

Provenance:

- [ ] `dx12_mc.dll` comes from `renderer/out` (Rust product), not the frozen C++
      oracle; the deploy script prints the resolved source.
- [ ] Release notes state the SDK version, file versions, redistribution option
      and that the binaries are AMD-copyrighted.

## 8. Machine-readable pinned manifest

Read by `scripts/deploy-dx12-26.4.ps1`, `scripts/build-renderer.ps1` and the
release QA. Keep the markers and the JSON shape stable; update the table in §2
at the same time.

<!-- FIDELITYFX-PINNED-MANIFEST-BEGIN -->
{
  "schema": "redstone-fidelityfx-bundle/1",
  "sdk": "AMD FidelityFX SDK",
  "sdkVersion": "2.4.0",
  "sdkReleaseDate": "2026-10-28",
  "signer": "CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US",
  "totalBytes": 97176912,
  "files": [
    {
      "target": "amd_fidelityfx_dx12.dll",
      "sdkName": "amd_fidelityfx_loader_dx12.dll",
      "version": "2.3.0.4555",
      "bytes": 39184,
      "sha256": "E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB",
      "role": "ffx-api loader"
    },
    {
      "target": "amd_fidelityfx_upscaler_dx12.dll",
      "sdkName": "amd_fidelityfx_upscaler_dx12.dll",
      "version": "4.1.2.4555",
      "bytes": 57664272,
      "sha256": "AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE",
      "role": "FSR 4 upscaling"
    },
    {
      "target": "amd_fidelityfx_denoiser_dx12.dll",
      "sdkName": "amd_fidelityfx_denoiser_dx12.dll",
      "version": "1.2.1.4555",
      "bytes": 8993552,
      "sha256": "4CA5182D5C8A855441E0C82673716E4776F9AFCFADFDB4225D2FC6113B0F853C",
      "role": "Ray Regeneration denoiser"
    },
    {
      "target": "amd_fidelityfx_framegeneration_dx12.dll",
      "sdkName": "amd_fidelityfx_framegeneration_dx12.dll",
      "version": "4.0.2.4555",
      "bytes": 29679376,
      "sha256": "E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6",
      "role": "Frame Generation + FI swapchain"
    },
    {
      "target": "amd_fidelityfx_radiancecache_dx12.dll",
      "sdkName": "amd_fidelityfx_radiancecache_dx12.dll",
      "version": "0.9.0.4555",
      "bytes": 800528,
      "sha256": "C87394EBF928E681CD66BEA3A3A90E9CE43D0B8682FC8A404BA4512B38D88F50",
      "role": "Radiance Caching (NRC)"
    }
  ]
}
<!-- FIDELITYFX-PINNED-MANIFEST-END -->
