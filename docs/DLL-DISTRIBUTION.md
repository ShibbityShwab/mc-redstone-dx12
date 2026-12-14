# AMD FidelityFX signed-DLL distribution brief

Status: working-tree document (uncommitted) on branch `redstone-render`, 2026-12-14.
Scope: how the five AMD-signed DX12 FidelityFX DLLs are obtained, staged and loaded;
options for redistribution versus user-supplied installation; checksums and release
contents. This is an engineering and provenance brief, not legal advice. Licence
quotes are from repository files; where the files disagree, that is recorded.

The companion source/licence inventory is in [PROVENANCE.md](PROVENANCE.md).

## 1. Decision requested

Redstone Render needs five AMD-signed DX12 DLLs beside `dx12_mc.dll`:

```
amd_fidelityfx_dx12.dll                 (loader; SDK file amd_fidelityfx_loader_dx12.dll)
amd_fidelityfx_upscaler_dx12.dll
amd_fidelityfx_denoiser_dx12.dll
amd_fidelityfx_framegeneration_dx12.dll
amd_fidelityfx_radiancecache_dx12.dll
```

They total **97,176,912 bytes (~92.7 MiB)**. They are not in git and are not in the
mod jar. Today the user must fetch them from the FidelityFX SDK 2.4.0 and copy them
into the instance's `dx12mod/` directory.

The owner decision is:

* **Option A - user-supplied (status quo):** the release ships only the jar and
  `dx12_mc.dll`; the user obtains the five AMD DLLs from AMD.
* **Option B - release-bundled:** the release archive/installer carries the five
  pinned DLLs plus AMD's notice; they are **not committed to git**. This is the
  recommended option if the licence review in section 4 is accepted.
* **Option C - commit the DLLs to git:** not recommended; see section 5.

**Recommendation:** Option B, conditional on owner/legal sign-off that the
vendored FidelityFX SDK licence's exception grant covers the exact signedbin
files and that no additional AMD terms apply. If that sign-off is not available
before v1, ship Option A with a verified fetch/stage helper. Do not choose C.

The reason is product and support, not merely convenience: one install, exact
version pinning, and no dependence on an AMD driver's `System32` copy or on a
user correctly copying five files with two possible loader names.

## 2. The five DLLs: versions, sizes, hashes, signatures

Observed on this machine on 2026-12-14 in both the `DX12-26.4` and
`DX12-26.4-factory` instances. All five have a **valid Authenticode signature**
with signer `CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California,
C=US`.

| Deployed name | FileVersion | Bytes | SHA-256 | Role |
|---|---|---:|---|---|
| `amd_fidelityfx_dx12.dll` | 2.3.0.4555 | 39,184 | `E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB` | ffx-api loader |
| `amd_fidelityfx_upscaler_dx12.dll` | 4.1.2.4555 | 57,664,272 | `AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE` | FSR 4 upscaling / provider |
| `amd_fidelityfx_denoiser_dx12.dll` | 1.2.1.4555 | 8,993,552 | `4CA5182D5C8A855441E0C82673716E4776F9AFCFADFDB4225D2FC6113B0F853C` | Ray Regeneration / denoiser |
| `amd_fidelityfx_framegeneration_dx12.dll` | 4.0.2.4555 | 29,679,376 | `E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6` | Frame Generation + FI swapchain |
| `amd_fidelityfx_radiancecache_dx12.dll` | 0.9.0.4555 | 800,528 | `C87394EBF928E681CD66BEA3A3A90E9CE43D0B8682FC8A404BA4512B38D88F50` | Radiance Caching (NRC) |

Product versions exposed by the providers: upscaler 4.1.2, Ray Regeneration
1.2.1, Frame Generation 4.0.2, Radiance Caching 0.9.0. The loader is 2.3.0.
`README.md:100-103` and `native/third_party/fsr4/README.md:8-9` identify the SDK
as FidelityFX SDK **2.4.0** (2026-10-28), and `README.md:180-181` names the
component versions.

The deployed `dx12_mc.dll` is **not** signed (Authenticode `NotSigned`); the AMD
DLLs are. A release should therefore treat the AMD signatures as the vendor
provenance signal and add its own hash/signature record for `dx12_mc.dll`.

### 2.1 Where the observed files came from

* The local extracted SDK archive at `tools/fsr-sdk-2.4/signedbin/` (outside the
  repository) contains only three of the five:
  `amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_denoiser_dx12.dll`,
  `amd_fidelityfx_radiancecache_dx12.dll`. Their SHA-256 values match the table
  above.
* The other two (`upscaler`, `framegeneration`) were not present in that local
  archive; they were present in the installed Prism instances, with identical
  hashes in both instances.
* The loader's SDK filename is `amd_fidelityfx_loader_dx12.dll`; the product
  deploys it as `amd_fidelityfx_dx12.dll`. The native loader tries the product
  name first and the canonical SDK name second
  (`native/src/fsr4_upscale.cpp:296-299`), so either name works for the loader.

**Before publishing a hash list**, obtain the complete official FidelityFX SDK
2.4.0 archive and verify all five files against it. The two hashes not backed by
the local `signedbin/` directory are machine observations, not an official
manifest.

## 3. How the DLLs are deployed today

### 3.1 User-facing instructions

`README.md:100-103`:

```
AMD binaries are not committed. Fetch them from the FSR SDK 2.4.0 release
(Kits/FidelityFX/signedbin/): amd_fidelityfx_dx12.dll (loader),
amd_fidelityfx_upscaler_dx12.dll, amd_fidelityfx_denoiser_dx12.dll,
amd_fidelityfx_framegeneration_dx12.dll,
amd_fidelityfx_radiancecache_dx12.dll. Place them next to dx12_mc.dll.
```

`native/third_party/fsr4/README.md:25-42` additionally says the binaries are AMD
signed, must not be committed, and documents the runtime load order:
`DX12_FSR4_DLL_DIR` -> the `dx12_mc.dll` directory -> bare filename/system search.
It warns that a driver-installed `C:\Windows\System32\amd_fidelityfx_dx12.dll`
can be picked up by the system-search step (the provider version then carries a
` *` suffix). That is a real version-skew risk.

> **Rust product (2026-12-14).** `redstone_ffx::loader` orders candidates by **location**
> (environment directories for every accepted file name, then the `dx12_mc.dll` directory for
> every name). There is no bare-name/`PATH`/`System32`/CWD candidate and the old
> `DX12_ALLOW_SYSTEM_FFX` opt-in is retired. Every load uses `LoadLibraryExW` with
> `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`, and the loaded module's own
> `GetModuleFileNameW` path must equal the requested absolute path or the load fails closed
> (`FfxError::LoadPathMismatch`). Install QA proved the old file-name-first order let `System32`
> shadow a bundle that carried only the canonical `amd_fidelityfx_loader_dx12.dll` name
> ([INSTALL-QA-2026-12-14.md](INSTALL-QA-2026-12-14.md) F3,
> [INSTALL-FIX-2026-12-14.md](INSTALL-FIX-2026-12-14.md)); the frozen C++ oracle keeps the old
> order and is reference only.

### 3.2 Deploy script

`scripts/deploy-dx12-26.4.ps1:213-218` maps the five instance names to SDK source
names; `:220-236` finds and copies each, warning if missing; `:238` copies the
renderer DLL as `dx12_mc.dll`. The SDK-to-instance mapping is:

| SDK source | Instance target |
|---|---|
| `amd_fidelityfx_loader_dx12.dll` | `amd_fidelityfx_dx12.dll` |
| `amd_fidelityfx_upscaler_dx12.dll` | `amd_fidelityfx_upscaler_dx12.dll` |
| `amd_fidelityfx_denoiser_dx12.dll` | `amd_fidelityfx_denoiser_dx12.dll` |
| `amd_fidelityfx_framegeneration_dx12.dll` | `amd_fidelityfx_framegeneration_dx12.dll` |
| `amd_fidelityfx_radiancecache_dx12.dll` | `amd_fidelityfx_radiancecache_dx12.dll` |

`scripts/common.ps1:187-208` defines the search order: `-FsrDllDir`, then
`DX12_FSR_DLL_DIR`, then `<repo>/native/runtime`, then
`<repo>/tools/fsr-sdk-2.4/signedbin`, then legacy layouts, then
`.tmp/fsr4test`, `.tmp/rrprobe`, `remixfeas/opti`. These are machine-local
fallbacks; they are not a distribution contract. An earlier directory wins, so
a stale `native/runtime` or legacy copy can shadow the pinned SDK. Release
staging should pass `-FsrDllDir` pointing at the bundled directory and verify
the hashes after copying.

The deploy script now stages the AMD notice, licence, `FIDELITYFX-MANIFEST.json` and
`SHA256SUMS.txt` beside the DLLs, and installs the whole payload transactionally: every file is
staged under `<instance>\.minecraft\.dx12-install\staging`, hash-verified, then renamed into
place with a per-file backup. A failure rolls every rename back and exits nonzero, and a journal
lets the next run recover a deploy that was killed mid-commit
([INSTALL-FIX-2026-12-14.md](INSTALL-FIX-2026-12-14.md)). (The paragraph below about
"only copies DLLs" describes the pre-bundle script and no longer matches the tree.)

### 3.3 Factory and test lanes

* `factory/env.local.json:8` sets `DX12_FSR_DLL_DIR` to
  `<factory-instance>/.minecraft/dx12mod`, i.e. the factory assumes the instance
  is pre-provisioned.
* `factory/cli.py:2312-2316` passes that directory to
  `native/tests/build-and-run-dx12host.ps1` as `-FsrDllDir`.
* `native/tests/build-and-run-dx12host.ps1:36-40` defaults to the same factory
  instance path when no argument/environment variable is given.
* `native/tests/build-and-run-fg-hdr-probe.ps1:47-48` stages the framegeneration
  and loader DLLs for the FG HDR probe.

There is no download step in the factory; a clean machine without the DLLs fails
the FSR/NRC tests rather than fetching them.

### 3.4 Native load order and overrides

The native loaders search the same way for each provider:

* FSR 4 upscaling: `native/src/fsr4_upscale.cpp:267-286` searches
  `DX12_FSR4_DLL_DIR`, then the module directory, then the system search path;
  `:296-311` tries `amd_fidelityfx_dx12.dll` then
  `amd_fidelityfx_loader_dx12.dll`, and preloads the upscaler module.
* Frame Generation: `native/src/amd_fg.cpp:321-344` searches
  `DX12_FG_DLL_DIR`, module directory, then bare filename.
* Radiance Caching: `native/src/fsr_radiance_cache.cpp:232-250` searches
  `DX12_NRC_DLL_DIR`, then the module directory/system path.
* Ray Regeneration: `native/src/fsr_ray_regeneration.cpp:320` uses
  `DX12_FSR4_DLL_DIR`.

There is **no `WinVerifyTrust` or SHA-256 check of the AMD DLLs in the native
loaders**. The only hash checks in this area are for HLSL source text and for
benchmark evidence. A tampered or wrong-version DLL in a searched directory will
be loaded if it exports the right symbols.

### 3.5 What is in git and what is in the jar

* `.gitignore:9-10` ignores `*.dll`; `git ls-files '*.dll'` returns nothing.
* `native/runtime/` is absent; the SDK binaries are expected in one of the
  machine-local search paths.
* The built `redstonerender-*.jar` contains `dx12_mc.dll` but **not** any
  `amd_fidelityfx_*.dll`. The AMD DLLs are always external to the jar.
* `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java:44-81` extracts
  `dx12_mc.dll` from the jar into `<user.dir>/dx12mod/`, and overwrites the local
  file whenever the jar bytes differ. The jar is therefore the authoritative
  `dx12_mc.dll` at launch, not the separate copy installed by the deploy script.

## 4. Licence analysis (text only)

The five DLLs are the only AMD SDK binaries needed at runtime. The repository has
one AMD licence text:
`native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` (992 lines).

### 4.1 Structure of the text

* **Top grant, lines 1-35:** "The following license applies to all files except
  as noted below." It permits installation, reproduction, copying and
  distribution **in binary form only**, subject to:
  * no reverse engineering, decompilation or disassembly (line 7);
  * reproduction of the copyright notice, permission notice and disclaimers in
    the documentation/materials (line 9).
* **Exception list, lines 37-982:** the files "noted below". It explicitly lists
  the signed DX12 DLLs at lines 649-657:
  * `Kits\FidelityFX\signedbin\amd_fidelityfx_denoiser_dx12.dll`
  * `...\amd_fidelityfx_framegeneration_dx12.dll`
  * `...\amd_fidelityfx_loader_dx12.dll`
  * `...\amd_fidelityfx_radiancecache_dx12.dll`
  * `...\amd_fidelityfx_upscaler_dx12.dll`
  (plus the loader `.lib` and Vulkan variants, which this product does not use).
* **MIT-style grant, lines 983-992:** the exception list is "subject to the
  following license": permission to use, copy, modify, merge, publish,
  distribute, sublicense, and/or sell, provided the AMD copyright notice and
  permission notice are included in all copies or substantial portions.

### 4.2 What that means for this decision

On the vendored text, the five signed DX12 DLLs are not under the top
binary-only grant; they are under the exception list's MIT-style grant. That
grant permits redistribution with the copyright/permission notice. The
top grant's no-reverse-engineering clause should still be treated as applicable
policy even if the exception grant is the operative redistribution text; nothing
in this project proposes reverse engineering.

For a conservative notice package it is useful that both plausible readings
permit redistribution with notice: the top grant permits binary redistribution
with the copyright/permission/disclaimer text and a no-reverse-engineering
condition; the exception grant permits distribution (and modification) with the
copyright/permission text. Shipping the full licence file satisfies the notice
requirement on either reading. The legal question is which conditions apply,
not whether the file prohibits distribution outright.

The deployed loader is named `amd_fidelityfx_dx12.dll`, while the SDK file
listed in the exception is `amd_fidelityfx_loader_dx12.dll`. The deployed file
is a renamed copy. The exception grant's modification right covers a rename;
the top grant's "binary form only" wording would not. This is another reason
the exception grant, not the top grant, is the relevant text for the bundled
files.

This is a textual reading, not a legal conclusion. The exception list calls the
entries "source files" even though several are DLLs, and the repository does not
contain a separate AMD EULA or a signedbin-specific notice. Before relying on
it, the owner/legal reviewer should confirm:

1. The exception grant is intended to cover the signedbin DLLs, not only the
   listed source files.
2. The vendored licence is complete and current for SDK 2.4.0, with no additional
   EULA in the SDK archive that governs the DLLs.
3. The required notice is the MIT-style copyright/permission text at lines
   986-990 (or the full licence file), and whether the top grant's disclaimers
   must also be reproduced.
4. There are no export-control, trademark or driver-redistribution restrictions
   outside the licence text.

### 4.3 The repository currently contradicts itself

* `docs/PRODUCT.md:47` says "licence allows binary redistribution with notices,
  but whether we bundle or fetch them is an owner decision". This is consistent
  with the exception grant.
* `NOTICE:84-88` says the binaries are "NOT committed", "remain copyrighted and
  licensed by AMD", and "Nothing in this repository grants rights to those
  binaries." The last sentence is not consistent with the vendored MIT-style
  exception if it covers the DLLs.
* `LICENSE:69-72` says the binaries are "not committed", "AMD-copyrighted and
  AMD-licensed", and "obtained and loaded at runtime by the user". The "not
  committed" part can remain true for a release bundle, but the "obtained ...
  by the user" part would be false for Option B.
* `docs/PRODUCT.md:255-256` still lists "AMD DLL distribution - TBD".

Even for Option A, the `NOTICE:87-88` sentence should be corrected or narrowed:
the repository does contain a licence text that purports to grant rights,
whatever the owner decides about bundling.

### 4.4 Notice content if bundling

At minimum, the release must include AMD's copyright notice and the MIT-style
permission notice from `LICENSE-FidelityFX-SDK.md:986-990`, for the exact five
files and versions. A practical package is:

* the full `LICENSE-FidelityFX-SDK.md` (preserves both grants and disclaimers),
  plus
* a short `AMD-FIDELITYFX-NOTICE.txt` naming the five files, versions and
  SHA-256, and reproducing the copyright/permission text, plus
* the repository `LICENSE` and `NOTICE`, updated so they describe the chosen
  distribution model truthfully.

The deploy script would need to stage that notice into `dx12mod/` (or the release
root) alongside the DLLs.

## 5. Options

### Option A - user-supplied (status quo)

**Mechanics:** ship the jar + `dx12_mc.dll`; the user downloads SDK 2.4.0 and
copies the five DLLs into `dx12mod/`. `README.md:100-103` documents this.

**Pros**

* No AMD binary redistribution by this project.
* Smallest download (no ~92.7 MiB payload).
* The user's relationship with AMD's SDK terms stays direct.
* No need to update `NOTICE`/`LICENSE` for bundling (though the contradiction in
  `NOTICE:87-88` should still be fixed).

**Cons**

* Five manual files; easy to install four, the wrong loader name, or a stale
  version.
* The system-search fallback can silently use a driver-supplied DLL of a
  different version.
* No pinned version; support cannot know what was loaded unless the logs are
  captured.
* The product promise "one install" is not met.
* The user may not have the SDK archive, or may use a newer/older SDK.

**Risk:** medium operational/support risk; low redistribution risk.

### Option B - release-bundled, not committed (recommended, conditional)

**Mechanics:** the release zip/installer includes the five pinned AMD DLLs and
the AMD notice. `.gitignore` continues to ignore `*.dll`; no binary enters git
history. The installer copies the DLLs into `<instance>/.minecraft/dx12mod/`
next to `dx12_mc.dll`. The jar remains unchanged (it need not embed AMD DLLs).

**Pros**

* One install; exact SDK 2.4.0 component versions; deterministic runtime.
* Avoids driver `System32` shadowing and missing/wrong files.
* Hash/signature verification can be a release-QA gate.
* The licence text provides a notice-based redistribution path (subject to
  section 4.2 sign-off).
* 92.7 MiB is acceptable for a game renderer release.

**Cons**

* Must ship AMD's notice and update `NOTICE`/`LICENSE`/`README`.
* Adds ~92.7 MiB to every release; update size and bandwidth.
* The project becomes responsible for tracking AMD SDK point releases and
  security fixes.
* The exception grant must be confirmed; if it is not, this option is
  unavailable.
* A bundled copy can still be shadowed by `System32` if the module directory is
  not first in the loader search; the native loader does search the module
  directory before the system path, so the staged copy wins when present.

**Risk:** medium legal/notice risk (mitigated by sign-off and notice), low
technical risk; higher release size.

### Option C - commit the DLLs to git

**Mechanics:** remove `*.dll` from `.gitignore` and commit the five files.

**Why not:** ~92.7 MiB in every clone and in history; version updates rewrite
history or add new blobs; CI, code review and licence scanners all pay the cost;
the repository's stated position is that the binaries are not committed; and a
release archive already solves the distribution problem. Do not choose C.

## 6. Recommended release contents and reproducible install

### 6.1 Install layout

```
<instance>/.minecraft/
  mods/
    redstonerender-<version>-ourDLL.jar     # contains dx12_mc.dll + META-INF/LICENSE + NOTICE
    fabric-api-0.169.2+26.4.jar             # dependency, user/launcher supplies
  dx12mod/
    dx12_mc.dll                             # extracted from the jar on launch
    amd_fidelityfx_dx12.dll                 # loader
    amd_fidelityfx_upscaler_dx12.dll
    amd_fidelityfx_denoiser_dx12.dll
    amd_fidelityfx_framegeneration_dx12.dll
    amd_fidelityfx_radiancecache_dx12.dll
    AMD-FIDELITYFX-NOTICE.txt               # if Option B
    THIRD-PARTY-NOTICES.txt                 # Rust/Unicode/DXC notices
```

The jar's embedded `dx12_mc.dll` is authoritative: `Dx12Native.java:57-79`
compares the local file with the jar resource and overwrites the local file if
the bytes differ. The separate `dx12mod/dx12_mc.dll` copy is for load-path
stability; both should be the same build.

### 6.2 Release manifest

Publish a `SHA256SUMS` (or JSON manifest) covering at least:

| Artifact | Current observed value (example only) |
|---|---|
| `redstonerender-1.6-ourDLL.jar` | `50B63CE8DCA0330A4A5EB716F97ED2616D41973699400DF8EC88EC0735FBC18B` (2,521,577 bytes) |
| `dx12_mc.dll` | `F2423626A363F0478745712314C6E35216F6E2B03B7236C0D71035E861FD8889` (3,101,184 bytes) |
| loader | `E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB` |
| upscaler | `AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE` |
| denoiser | `4CA5182D5C8A855441E0C82673716E4776F9AFCFADFDB4225D2FC6113B0F853C` |
| framegeneration | `E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6` |
| radiancecache | `C87394EBF928E681CD66BEA3A3A90E9CE43D0B8682FC8A404BA4512B38D88F50` |
| `LICENSE`, `NOTICE`, `THIRD-PARTY-NOTICES.txt` | compute at release |

The jar/DLL values are the current working-tree build; they are not a release
promise. Recompute them from the exact release build and record the release
commit, Rust toolchain and DXC version beside them.

### 6.3 Build pins

* Java: `java-mod/gradle.properties:3-6` pins mod version 1.6, Minecraft 26.4,
  Fabric Loader 0.20.1, Fabric API 0.169.2+26.4. `java-mod/build.gradle:2` pins
  Loom 1.19.7. JDK 25 is required.
* Rust: `renderer/rust-toolchain.toml:1-4` pins Rust 1.100.0 and
  `x86_64-pc-windows-msvc`; `renderer/Cargo.lock` is committed and
  `scripts/build-renderer.ps1:38-42` builds with `--locked`.
* DXC: the current build recorded `dxcompiler.dll: 1.10(5607-b6a4228f)
  (1.10.2611.19) - 1.10.2611.19 (b6a4228f9)` in the generated
  `redstone-shaders` artifacts. Record this string in the release manifest.
* AMD: FidelityFX SDK 2.4.0, five file versions in section 2.
* GPU/driver: README targets AMD RDNA4 / Adrenalin 26.11.2; record the tested
  driver in release notes, not as a hard dependency.

### 6.4 Current-branch release-pipeline hazards

These are not code changes for this brief; they are checks the owner should
apply before packaging:

1. **The deploy script defaults to the C++ DLL.** `scripts/deploy-dx12-26.4.ps1:51-58`
   selects `native/build-native/bin/dx12_mc.dll` first, then
   `native/out/dx12_mc.dll`. On this machine the first exists and is the C++
   oracle (`1,942,528` bytes, SHA-256 `8036C52A...`). The Rust product is
   `renderer/out/dx12_mc.dll` (`3,101,184` bytes, SHA-256 `F2423626...`). Until
   the deploy script is updated, package with
   `-DllPath renderer/out/dx12_mc.dll` and verify the jar hash.
2. **The base jar embeds a stale DLL.** `java-mod/src/main/resources/dx12_mc.dll`
   is a 505,856-byte file with SHA-256 `F6C1B51E...`, ignored by git and copied
   into the ordinary `redstonerender-1.6.jar`. The deploy wrapper replaces it in
   `*-ourDLL.jar` with the selected DLL, so the wrapper output is currently
   correct. Do not publish the base jar. Better: remove the stale resource from
   the packaging path or make the build overwrite it with the exact release DLL.
3. **The deploy script does not stage AMD notices.** If Option B is chosen, add
   the notice to the `dx12mod/` copy step (`deploy-dx12-26.4.ps1:220-238`).
4. **`dx12_mc.dll` is unsigned.** The AMD DLLs are signed; the project DLL is not.
   For a public release, consider signing it or publishing a signed manifest
   with the hash and build provenance.

### 6.5 Verification commands

Release QA should fail closed if any of these do not match:

```powershell
$dir = "<instance>\.minecraft\dx12mod"
Get-ChildItem $dir -Filter 'amd_fidelityfx_*.dll' | ForEach-Object {
    $sig = Get-AuthenticodeSignature -LiteralPath $_.FullName
    [pscustomobject]@{
        Name      = $_.Name
        Version   = $_.VersionInfo.FileVersion
        Bytes     = $_.Length
        SHA256    = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash
        Signature = $sig.Status
        Signer    = $sig.SignerCertificate.Subject
    }
}
```

Expected signer: `CN=Advanced Micro Devices, O=Advanced Micro Devices,
S=California, C=US`; status `Valid`. Verify the jar's embedded `dx12_mc.dll`
separately (unzip or `System.IO.Compression.ZipFile`) and compare it with the
staged `dx12mod/dx12_mc.dll`.

Functional tests:

* Clean install with **no** SDK on the machine and **no** `System32` provider:
  the game must either work from the staged DLLs (Option B) or fail with a clear
  "missing AMD DLL" diagnostic (Option A).
* Remove one DLL at a time: the failure must name the missing file, not crash.
* Put a wrong-version DLL in `dx12mod/`: the release check should reject it; the
  native loader currently does not, so the installer/QA must.
* Upgrade from an older install: the jar must replace `dx12mod/dx12_mc.dll` and
  the installer must replace all five AMD DLLs atomically.
* Run the shipped profile and confirm the provider versions in
  `dll-diag.log`/`latest.log` match section 2.

## 7. Risks

| Risk | Option A | Option B | Mitigation |
|---|---|---|---|
| AMD redistribution terms not as read | low (no redistribution) | medium | legal sign-off on `LICENSE-FidelityFX-SDK.md:983-992`; archive the licence; ship the notice |
| Notice omission | low | medium | full AMD licence + copyright/permission text in release; update `NOTICE`/`LICENSE` |
| Wrong/missing DLL version | high | low | pin versions and hashes; install all five atomically; verify signatures |
| Driver `System32` shadowing | medium | low | module-directory first; install beside `dx12_mc.dll`; check provider version in logs |
| Stale `dx12_mc.dll` from jar | medium | medium | release pipeline uses `renderer/out`; remove stale resource; verify jar hash |
| Unsigned project DLL | medium | medium | code-sign or publish signed hash manifest |
| Release size / bandwidth | low | medium | 92.7 MiB payload; document in release notes |
| Update cadence / security fixes | low | medium | track FidelityFX SDK releases; re-pin hashes and re-test |
| User cannot find SDK (Option A) | high | none | verified fetch/stage helper or bundle |

## 8. Checklist

Owner/legal:

- [ ] Choose Option A or B; record it in `docs/PRODUCT.md` §10 and the owner
      decision log.
- [ ] If B, obtain written sign-off that the exception grant covers the five
      signedbin DLLs and that no additional AMD terms apply.
- [ ] Archive the exact SDK 2.4.0 licence and file manifest used for the release.
- [ ] Resolve the `NOTICE:87-88` contradiction either way.

Packaging:

- [ ] Verify all five DLLs against the official SDK 2.4.0 archive (the local
      `signedbin/` has only three).
- [ ] Verify Authenticode signer and SHA-256 for all five.
- [ ] Pin the SDK version, file versions and hashes in the release manifest.
- [ ] If B, add the AMD notice to the release and `dx12mod/`.
- [ ] Add the Rust/Unicode/DXC third-party notice bundle.
- [ ] Update `NOTICE`, `LICENSE`, `README.md` for the chosen option.
- [ ] Package with `-DllPath renderer/out/dx12_mc.dll`; do not ship the C++
      default or the base jar.
- [ ] Ensure the jar's embedded `dx12_mc.dll` equals the staged copy; publish
      both hashes.
- [ ] Keep all AMD DLLs out of git history.

Validation:

- [ ] Clean-machine install test with and without the SDK/System32 provider.
- [ ] Missing-DLL and wrong-version-DLL tests produce clear diagnostics.
- [ ] Upgrade test replaces all five DLLs and the project DLL.
- [ ] In-world run logs the expected provider versions.
- [ ] `SHA256SUMS` verification passes on a copy of the release.
- [ ] Release notes state the exact component versions and the redistribution
      option.

## 9. Open questions

1. Does the exception grant at `LICENSE-FidelityFX-SDK.md:983-992` cover the
   signedbin DLLs, and is it the complete AMD terms for SDK 2.4.0? (Q1 in
   [PROVENANCE.md](PROVENANCE.md))
2. If bundling, should the release be an installer, a zip, or both? The
   recommendation here is a release artifact, never a git commit.
3. Should the deployed loader be `amd_fidelityfx_dx12.dll` (current README and
   deploy target) or the canonical `amd_fidelityfx_loader_dx12.dll`? The native
   loader supports both, but the release should document one canonical name and,
   if necessary, an alias.
4. Should the release ship `dxcompiler.dll`? Current Rust builds bake DXIL and do
   not need it; a build without DXC falls back to a user/system copy. If shipped,
   it needs Microsoft/LLVM/UIUC notices.
5. Should `dx12_mc.dll` be code-signed for public releases? This is a supply-chain
   improvement, not a licence requirement.
6. Is the C++ oracle ever distributed to users, or only kept as a repository
   reference? If distributed, its Apache-2.0 obligations and the C++/Rust
   provenance split need a separate release note.
