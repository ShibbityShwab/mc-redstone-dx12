# Release install QA - Redstone Renderer 1.6 (Rust), non-client lane

| | |
|---|---|
| Date | 2026-12-14, Asia/Bangkok (build 13:57, QA run 14:08-14:09) |
| Branch / base | `swarm/install-qa` @ `b9d4f768394491b48540401efc5c3d22ad1af4d6` (QA files added after this run) |
| Product | Rust renderer `renderer/out/dx12_mc.dll`, Java mod `redstonerender-1.6`; frozen C++ `native/` not packaged |
| Bundle | pinned AMD FidelityFX SDK 2.4.0 signed DLLs, 5/5 verified (97,176,912 B) |
| Scratch root | `%TEMP%\install-qa-run7` (throwaway; the real `%APPDATA%\PrismLauncher\instances` was never passed) |
| Scope | install/upgrade/static/loader checks only. **No Minecraft launch, no GPU, no client lane, no save.** |
| Verdict | **FAIL** - supported layout passes the payload checks, but two deploy bugs and one loader fallback bug block the release install path |

> **Resolution (2026-12-14, branch `swarm/install-fix`).** F1, F2 and F3 are fixed, with regression
> tests in `scripts/qa-install.ps1` and `renderer/crates/ffx`; the same QA lane now reports
> **77/77 checks, 0 failures, 0 bugs** (`bench/install-fix/2026-12-14/`). The report below is kept
> as the evidence of the failing run; see [INSTALL-FIX-2026-12-14.md](INSTALL-FIX-2026-12-14.md)
> for the fixes, the new deploy semantics and the exact before/after evidence.

This run exercises the **release install path** against scratch Prism instance roots with
`scripts/deploy-dx12-26.4.ps1 -NoLaunch -PidScoped`. It deliberately does not claim the
renderer is feature- or image-complete; `docs/RELEASE-CANDIDATE-2026-12-14.md` and
`docs/STATUS.md` remain the release/quality records. The in-client checkpoint in
`docs/DLL-BUNDLE-NOTICES.md` §7 (provider versions in `dll-diag.log`, a real FSR context) is
still open because this lane does not launch the game.

## 1. Inputs and build

| Input | Value |
|---|---|
| Toolchain | rustc/cargo 1.100.0 (MSVC 2022 BuildTools), Temurin JDK 25.0.5.1+2, Gradle 9.9.3 |
| Bundle | `release-artifacts\bundle\fidelityfx-sdk-2.4.0\signedbin`; 5 files, 97,176,912 B |
| Rust DLL | `renderer\out\dx12_mc.dll`, **3,126,272 B**, sha256 `07dcabc89f7c750ec2335256057f9c9ef3d43b0d51fd9861b4533759531795a9` |
| Base Java jar | `java-mod\build\libs\redstonerender-1.6.jar`, **1,339,783 B**, sha256 `4a6499ffc0a79d4a9f418e796a3a5cacd956337e7103ef2f19e5e7d9e5a3c229` |
| Packaged jar | `redstonerender-1.6-ourDLL.jar`, **2,561,869 B**, sha256 `23eca3a340f770e94094c7d4efac93b78edd499e0e06f2ea1327754be1e98a8f` |
| Release dist | 18 files, 103,067,564 B, 17 `SHA256SUMS` lines |

Build commands (the QA script accepts `-SkipBuild` and reuses these artifacts):

```powershell
.\scripts\build-renderer.ps1 -BundleDir <bundle> -RequireBundle
$env:JAVA_HOME = '<JDK 25>'; $env:GRADLE_USER_HOME = '<gradle cache>'
cd java-mod; .\gradlew.bat build --no-daemon --console=plain
```

The QA run itself:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\qa-install.ps1 `
  -RepoRoot <repo> -BundleDir <bundle> `
  -ScratchRoot "$env:TEMP\install-qa-run7" -SkipBuild
```

Safety properties of the run:

* `-NoLaunch` (nothing is started) and `-PidScoped` (an unowned client/launcher is a refusal,
  never a kill). The script additionally refuses before any deploy if `javaw`/`prismlauncher`
  is running.
* The scratch instance root is under `%TEMP%`; the script rejects a root under
  `%APPDATA%\PrismLauncher\instances` and an instance id beginning `DX12-26.4`.
* A factory client was running during one attempt. The QA script refused to start; the run was
  repeated only after that process exited. The recorded QA run launched no client and used
  `-PidScoped`, so an unowned client/launcher would have been a refusal, not a kill.
* The seeded upgrade instance contains a `level.dat` marker only under the scratch root; the
  user's `DX12-26.4` / `DX12-26.4-factory` instances and saves were not read or written.

## 2. Result matrix

All 62 checks and their details are in
`bench/install-qa/2026-12-14/qa-checks.txt`; the machine-readable record is
`bench/install-qa/2026-12-14/qa-summary.json`.

| Check | Result | Evidence |
|---|---|---|
| Pinned bundle: 5/5 size+sha256+FileVersion, AMD Authenticode, notice/licence/sums/manifest | PASS | 97,176,912 B; 5 `Valid` signatures from `CN=Advanced Micro Devices, ...` |
| Clean install into `<instance>/.minecraft/mods/` | PASS | exactly one `*-ourDLL.jar`; 10 `dx12mod/` files |
| Release dist tree assembled by `-ReleaseDistDir` | PASS | 18 files, 17 sums; every hash verifies on the tree; jar equals the installed jar |
| Jar contains exactly one `dx12_mc.dll` and no AMD binaries | PASS | 164 entries; one `dx12_mc.dll` (3,126,272 B, sha `07dcabc8...`); 0 `amd_fidelityfx*`; no `.lib/.exp/.obj/.pdb` |
| Jar `META-INF/` AMD notice/licence/manifest/sums and repo `LICENSE`/`NOTICE` | PASS | notice byte-identical to the canonical block; `LICENSE`/`NOTICE` equal the repository files |
| Installed `dx12mod` notices/manifest/sums | PASS | notice canonical; licence equal to `native/third_party/fsr4/LICENSE-FidelityFX-SDK.md`; manifest `dx12McDll.sha256` equals the installed DLL; 6 sums verify |
| Normal upgrade over a seeded old install | PASS | old `redstonerender-0.9`/`DirectXmod` jars removed; five AMD DLLs + `dx12_mc.dll` replaced |
| Config/options/save/`instance.cfg` preservation across upgrade | PASS | all four hashes unchanged |
| Tampered bundle rejected before install | PASS | exit 1; log names the pinned mismatch; install tree hash unchanged |
| QA verifier rejects wrong-version installed DLL | PASS | loader copied as upscaler: size/hash/version all mismatch; rejected |
| QA verifier rejects wrong-hash installed DLL | PASS | one byte flipped in loader: hash, version, Authenticode and sums all fail; rejected |
| All five bundled DLLs load from installed `dx12mod/` | PASS | production loader resolved each absolute path under the installed `dx12mod/`; bytes 39,184 / 57,664,272 / 29,679,376 / 8,993,552 / 800,528 |
| Missing provider is a typed `DllNotFound` | PASS | `amd_fidelityfx_upscaler_dx12.dll not found (searched: ...); set DX12_FSR4_DLL_DIR ...`; no panic |
| Installed `dx12_mc.dll` loads | PASS | `LoadLibraryW` returned a non-zero handle |
| **Clean instance with no `mods/` directory** | **FAIL** | deploy wrote the packaged jar to a **file named `mods`** (2,561,869 B) and exited 0; see F1 |
| **Copy failure during upgrade** | **FAIL** | a locked denoiser destination left the old 16-byte file, exited 0, and the manifest/sums still claimed the pinned hash; see F2 |
| **Raw SDK-name bundle fallback** | **FAIL** | loader resolved the bare/System32 `amd_fidelityfx_dx12.dll` (1.0.1.39157, 6,667,280 B) before the bundle's canonical `amd_fidelityfx_loader_dx12.dll`; see F3 |

The supported layout (`.minecraft` already has `mods/`) is mechanically clean: the payload,
notices, manifest, sums, jar/DLL identity, and installed-DLL load all pass. The failures are
in the install tooling (F1/F2) and in the loader's fallback order (F3), not in the packaged
bytes.

## 3. Evidence details

Installed payload (from `qa-summary.json` / `qa-checks.txt`):

| File | Bytes | SHA-256 |
|---|---:|---|
| `mods/redstonerender-1.6-ourDLL.jar` | 2,561,869 | `23eca3a340f770e94094c7d4efac93b78edd499e0e06f2ea1327754be1e98a8f` |
| `dx12mod/dx12_mc.dll` | 3,126,272 | `07dcabc89f7c750ec2335256057f9c9ef3d43b0d51fd9861b4533759531795a9` |
| `dx12mod/amd_fidelityfx_dx12.dll` | 39,184 | `e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb` |
| `dx12mod/amd_fidelityfx_upscaler_dx12.dll` | 57,664,272 | `aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace` |
| `dx12mod/amd_fidelityfx_denoiser_dx12.dll` | 8,993,552 | `4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c` |
| `dx12mod/amd_fidelityfx_framegeneration_dx12.dll` | 29,679,376 | `e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6` |
| `dx12mod/amd_fidelityfx_radiancecache_dx12.dll` | 800,528 | `c87394ebf928e681cd66bea3a3a90e9ce43d0b8682fc8a404ba4512b38d88f50` |
| `dx12mod/FIDELITYFX-MANIFEST.json` | 3,397 | `037ebca833745e1110ee1dbf771235f98c996c733a6457b20013856cf1f84277` |
| `dx12mod/AMD-FIDELITYFX-NOTICE.txt` | 2,496 | canonical notice block |
| `dx12mod/LICENSE-FidelityFX-SDK.md` | 66,761 | equals `native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` |
| `dx12mod/SHA256SUMS.txt` | 576 | 5 AMD DLLs + `dx12_mc.dll`; all verify |

Loader evidence (production `redstone_ffx::loader`, no device):

```
test bundled_redstone_dlls_load_from_the_install_directory ... [install-qa] loader=ok path='...\dx12mod\amd_fidelityfx_dx12.dll' bytes=39184
[install-qa] upscaler=ok path='...\dx12mod\amd_fidelityfx_upscaler_dx12.dll' bytes=57664272
[install-qa] framegen=ok path='...\dx12mod\amd_fidelityfx_framegeneration_dx12.dll' bytes=29679376
[install-qa] denoiser=ok path='...\dx12mod\amd_fidelityfx_denoiser_dx12.dll' bytes=8993552
[install-qa] radiancecache=ok path='...\dx12mod\amd_fidelityfx_radiancecache_dx12.dll' bytes=800528
```

```
test a_missing_provider_is_a_typed_dll_not_found ... [install-qa] typed DllNotFound: amd_fidelityfx_upscaler_dx12.dll
  not found (searched: ...\empty-dll-dir\amd_fidelityfx_upscaler_dx12.dll [126], ... [126], amd_fidelityfx_upscaler_dx12.dll [126]);
  set DX12_FSR4_DLL_DIR to the directory containing the signed FidelityFX DLLs
```

The test binary is copied into the installed `dx12mod/` for the module-directory case, so
`GetModuleHandleExW`/`GetModuleFileNameW` see the **installed** directory exactly as the real
`dx12_mc.dll` host would. This is the non-client proof for bundled-DLL load; it is not a
substitute for a launched client (`System.load` from the jar and provider creation still need
the client lane).

## 4. Findings (production bugs)

### F1 - a fresh instance without `mods/` gets a jar written to a file named `mods`

Repro (scratch only):

```powershell
New-Item -ItemType Directory "$scratch\fresh\.minecraft"
deploy-dx12-26.4.ps1 -RepoRoot <repo> -SkipBuild -InstanceId fresh -PrismInstances $scratch `
  -DllSource rust -BundleDir <bundle> -NoLaunch -PidScoped -ClientStateFile "$scratch\client-state.json"
```

Observed: exit **0**; `Get-Item "$scratch\fresh\.minecraft\mods"` is a **file** (2,561,869 B,
the packaged jar), not a directory; the log then reports
`fabric-api: ...\.minecraft\mods` and a `Copy-Item : Cannot overwrite the item` error, but the
script still prints `packaged and installed; -NoLaunch given`. The instance has no
`mods/redstonerender-*.jar`, so the mod cannot load.

Root cause: `scripts/deploy-dx12-26.4.ps1` never creates `$mods` before
`Copy-Item -Destination $mods`; with an absent destination, PowerShell writes the source file
as a **file** named `mods`. `Resolve-Dx12FabricApi` then returns that file because
`Get-ChildItem <file> -Filter 'fabric-api-*.jar'` still returns the file. The copy errors are
non-terminating (`$ErrorActionPreference = 'Continue'`), so the script exits 0.

Suggested fix: `New-Item -ItemType Directory -Force -Path $mods` before the jar copy; filter
Fabric API candidates with `-File`; make the jar copy `-ErrorAction Stop` and verify
`$mods\*.jar` exists afterwards.

### F2 - a failed copy leaves a mixed install and still exits 0

Repro: after a normal upgrade, replace `dx12mod/amd_fidelityfx_denoiser_dx12.dll` with a
16-byte marker, hold it open with `FileShare.None`, and run the same deploy. Observed:

```
Copy-Item : The process cannot access the file ... because it is being used by another process.
dx12mod: amd_fidelityfx_denoiser_dx12.dll (8993552 bytes, sha256=4ca5182d...)
[dx12] packaged and installed; -NoLaunch given
```

Exit **0**; the file on disk is still the 16-byte marker (sha `9c20863921c9ec21...`), while
`FIDELITYFX-MANIFEST.json` and `SHA256SUMS.txt` claim the pinned denoiser hash
`4ca5182d5c8a8554...`. The jar was replaced first, so an installed client can get the new mod
with a stale/foreign provider. This is realistic: `deploy` force-stops the client and waits
2 s, but a DLL can still be mapped during shutdown; antivirus/indexers can also hold it.

Root cause: install copies are non-terminating; the script does not verify the destination
after copying; the old jar is removed before the payload is staged. There is no transaction or
rollback.

Suggested fix: stage the jar + `dx12mod` payload in a sibling temp directory, verify every
hash there, then swap/rollback; at minimum use `-ErrorAction Stop` for every install copy,
re-hash the installed files, write the notices only after the payload verifies, and exit
non-zero on any mismatch. Do not report `packaged and installed` unless the post-install
verification passes.

### F3 - the loader's second file name is tried on the system path before the first name's env directory

The installed layout uses `amd_fidelityfx_dx12.dll` (the target name), so the bundled install
passes. A bundle/install that carries only the canonical SDK name
`amd_fidelityfx_loader_dx12.dll` is different: `loader.rs::candidates` loops
`for file_name { for env var { ... }; module_dir; system_path }`, so the **system-path**
candidate for `amd_fidelityfx_dx12.dll` is tried before `$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll`.
On this machine `C:\Windows\System32\amd_fidelityfx_dx12.dll` exists (1.0.1.39157,
6,667,280 B, Microsoft-signed, sha `19627460951255a0...`), and the raw-SDK-name probe failed
with:

```
loader resolved 'amd_fidelityfx_dx12.dll' but the install layout is '<bundle>'
```

That is a silent driver/System32 version skew for the documented SDK-name fallback
(`native/third_party/fsr4/README.md` says both names are accepted). The fix is to order
candidates by location first: environment directories for **all** file names, then the module
directory for all file names, then the system path for all file names. The installed
`dx12mod/` layout is unaffected, which is why this is not the same severity as F1/F2.

## 5. What is still open

* **In-client install QA.** This lane did not launch Minecraft, so it did not verify
  `System.load` of the extracted jar DLL, a real FSR context, provider versions in
  `dll-diag.log`, or the user-visible behavior when a provider is missing. That remains a
  release gate (`docs/DLL-BUNDLE-NOTICES.md` §7) and needs the client/GPU lane.
* **Bundle provenance/legal sign-off.** The QA run verifies the pinned SHA-256 and AMD
  signatures of the local bundle; it does not re-derive the two hashes that were machine
  observations rather than official SDK archive values, and it does not resolve the legal
  caveats in `docs/DLL-BUNDLE-NOTICES.md` §6.
* **Reproducible archive hash.** `FIDELITYFX-MANIFEST.json` still contains
  `generatedAtUtc`, so the jar/manifest hash changes between runs even when every payload
  byte is stable. The run records one concrete hash, not a bit-reproducible archive.

## 6. Reproduce

```powershell
# Build (once)
.\scripts\build-renderer.ps1 -BundleDir <bundle> -RequireBundle
$env:JAVA_HOME = '<JDK 25>'; $env:GRADLE_USER_HOME = '<gradle cache>'
cd java-mod; .\gradlew.bat build --no-daemon --console=plain; cd ..

# QA (repeatable; exits 1 until F1/F2/F3 are fixed)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\qa-install.ps1 `
  -RepoRoot <repo> -BundleDir <bundle> -ScratchRoot "$env:TEMP\install-qa-<tag>" -SkipBuild
```

Evidence from this run: `bench/install-qa/2026-12-14/` (`qa-summary.json`,
`qa-checks.txt`, `run-console.txt`, per-step deploy/loader logs). Raw logs were produced under
`%TEMP%\install-qa-run7`; the committed copies are the evidence of record.

## 7. Mapping to the canonical release checklist

`docs/DLL-BUNDLE-NOTICES.md` §7 ("Install"):

| Canonical item | This lane |
|---|---|
| Clean machine, no SDK/System32 provider: client runs from bundled DLLs | partial: installed DLLs load through the production loader; no client launch |
| Remove one DLL: typed `DllNotFound` naming candidates, not a crash | PASS at loader layer (empty directory, canonical missing-provider test) |
| Wrong-version DLL in `dx12mod/`: release QA rejects it | PASS (QA verifier); the native loader itself still does not verify hashes |
| Upgrade replaces all five DLLs and `dx12_mc.dll` atomically | **FAIL** (F2); normal upgrade replaces all six, failure injection does not |
| Provider versions in `dll-diag.log` match §2 | not run (no client) |
| Only `*-ourDLL.jar` published; base jar not | PASS |
| Jar exactly one `dx12_mc.dll`; no AMD binaries; `META-INF` notices | PASS |

Jar/build checklist items not repeated here are in
`docs/RELEASE-CANDIDATE-2026-12-14.md`; this document adds the install-path evidence and the
three findings above.
