# Release candidate 1.6 (Rust-only) - packaging checklist and evidence

| | |
|---|---|
| Date | 2026-12-14, Asia/Bangkok (13:03-13:12) |
| Branch / commit | `swarm/release` @ `c039e8b1ea2e099a0f69ccfbc26f7ac3bc1b4e9a` (`cpp-reference-2026-12-13-149-gc039e8b`) |
| Base | `redstone-render` tip (same commit); `main` is **not** the Rust tree (see §7.4) |
| Product | Redstone Renderer 1.6, Rust renderer `renderer/` (frozen C++ `native/` deleted at W7; the oracle is tag `cpp-reference-2026-12-13` only) |
| Scope | build + package + mechanical release verification only. No Minecraft launch, no GPU work, no client lease |
| Verdict | **Packaging PASS / release BLOCKED** (blockers in §7) |

This document records a reproducible packaging run of the Rust-only release candidate and the
mechanical checks the release gate must pass. It deliberately does **not** claim the renderer is
feature- or image-complete: `docs/STATUS.md` §2 tracks the remaining Rust/C++ gaps, and the install
checks in `docs/DLL-BUNDLE-NOTICES.md` §7 that need a client were not run here.

---

## 1. Inputs and build

Toolchain on the packaging machine:

| Tool | Version / path |
|---|---|
| rustc / cargo | 1.100.0 (`0ef1bc386` / `3acc79c0c`) |
| JDK | Temurin 25.0.5.1+2 LTS |
| Gradle | 9.9.3 (wrapper `gradle-9.9.3-bin.zip`) |
| MSVC | Visual Studio 2022 BuildTools, `vcvars64.bat` |
| Execution policy | Restricted; every script run through `powershell.exe -NoProfile -ExecutionPolicy Bypass -File` |

The five AMD DLLs were staged from verified copies (the repository has none):

* `amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_denoiser_dx12.dll`,
  `amd_fidelityfx_radiancecache_dx12.dll` - the extracted SDK copy at
  `...\default-workspace\tools\fsr-sdk-2.4\signedbin` (outside the repo);
* `amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll` - the
  `DX12-26.4-factory` Prism instance's `dx12mod\` (identical hashes in `DX12-26.4`).

All five matched `docs/DLL-BUNDLE-NOTICES.md` §8 by size and SHA-256, and all five had a valid
Authenticode signature from `CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US`.
Total 97,176,912 bytes. Bundle: `<artifacts>\bundle\fidelityfx-sdk-2.4.0\signedbin`.

Commands (paths abbreviated; `<repo>` = this worktree, `<artifacts>` =
`...\default-workspace\mc-redstone-dx12-swarm\release-artifacts`):

```powershell
# Rust renderer, release build gated on the pinned AMD bundle
scripts\build-renderer.ps1 -RepoRoot <repo> `
    -BundleDir <artifacts>\bundle\fidelityfx-sdk-2.4.0\signedbin -RequireBundle

# Java mod
$env:JAVA_HOME = '<jdk-25>'
$env:GRADLE_USER_HOME = '<main-checkout>\.gradle'
java-mod\gradlew.bat build --no-daemon --console=plain

# Package + install into a scratch instance root (never the real Prism instances dir)
scripts\deploy-dx12-26.4.ps1 -RepoRoot <repo> `
    -InstanceId release-scratch -PrismInstances <artifacts>\prism-instances `
    -JdkHome '<jdk-25>' -GradleUserHome '<main-checkout>\.gradle' -SkipBuild `
    -DllSource rust `
    -BundleDir <artifacts>\bundle\fidelityfx-sdk-2.4.0\signedbin `
    -FsrDllDir <artifacts>\fsr-source -StageBundle `
    -ReleaseDistDir <artifacts>\dist\redstonerender-1.6 -NoLaunch
```

Observed:

* Rust: `ffx bundle: 5/5 pinned SDK 2.4.0 files, 97176912 bytes, notice+licence present`;
  `cargo exit: 0`; `Finished release profile ... in 23.07s`.
  `renderer\out\dx12_mc.dll` = **3,119,104 B**, sha256
  `1d13f447829e8a3bff9846d249d709539d882cd75be55cae99ab3c7a2f632298`;
  `renderer\out\dx12_mc.sha256` matches. `renderer\out\dx12_mc.pdb` (11,104,256 B) exists but is not
  shipped in the dist.
* Java: `BUILD SUCCESSFUL in 14s` (6 tasks). Base jar `redstonerender-1.6.jar` =
  1,325,485 B, sha256 `03c6d1760daa880bc9445e5a2734000cf06b14da4a203494f42ede2d84ca8623`,
  151 entries, **0** `dx12_mc.dll`, **0** AMD binaries. It is not shippable and is not published.
* Deploy: resolved DLL source **rust**; 5/5 AMD files `pinned` (source `bundle`); 33 mixins in config;
  base jar embeds no DLL; repackaged jar 2,545,279 B. `release dist: ... files=18 sums=17
  bytes=103032932`. Install into the scratch instance succeeded.

The scratch instance root is a throwaway directory under `<artifacts>\prism-instances`; the real
`%APPDATA%\PrismLauncher\instances` was not written. No `javaw.exe` or `prismlauncher.exe` was running
before either packaging run (checked), so the deploy script's launcher-stop block had nothing to stop.

---

## 2. Release tree (run 1)

`<artifacts>\dist\redstonerender-1.6`, 18 files, **103,032,932 bytes**:

Full path on this machine:
`C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\release-artifacts\dist\redstonerender-1.6`.

| Bytes | SHA-256 | Path |
|---:|---|---|
| 2,496 | `7f56e41935bc49af167f996eca0d23ea5146053f941fe8c9cc0c4457744c70ff` | `AMD-FIDELITYFX-NOTICE.txt` |
| 19,001 | `b38de3375155ad817421c7766261c3b57e0e6fa6f35fb46fe6054c0f4ef7f1d8` | `DLL-BUNDLE-NOTICES.md` |
| 8,993,552 | `4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c` | `dx12mod/amd_fidelityfx_denoiser_dx12.dll` |
| 39,184 | `e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb` | `dx12mod/amd_fidelityfx_dx12.dll` |
| 29,679,376 | `e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6` | `dx12mod/amd_fidelityfx_framegeneration_dx12.dll` |
| 800,528 | `c87394ebf928e681cd66bea3a3a90e9ce43d0b8682fc8a404ba4512b38d88f50` | `dx12mod/amd_fidelityfx_radiancecache_dx12.dll` |
| 57,664,272 | `aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace` | `dx12mod/amd_fidelityfx_upscaler_dx12.dll` |
| 2,496 | `7f56e41935bc49af167f996eca0d23ea5146053f941fe8c9cc0c4457744c70ff` | `dx12mod/AMD-FIDELITYFX-NOTICE.txt` |
| 3,119,104 | `1d13f447829e8a3bff9846d249d709539d882cd75be55cae99ab3c7a2f632298` | `dx12mod/dx12_mc.dll` |
| 3,397 | `3ce904f580455f5c47259ae165ef0a6c02aceaca16ae806224e95c6fa6c1d3bd` | `dx12mod/FIDELITYFX-MANIFEST.json` |
| 66,761 | `b8933184884f58f13677cc43b7c5bed84bae7e74c6b8829822e5fbdf88ceb6cd` | `dx12mod/LICENSE-FidelityFX-SDK.md` |
| 576 | `de108ba9370e5ab3ac52953c39476732f47b19343bc54dbfb09ab8977f3d2f79` | `dx12mod/SHA256SUMS.txt` |
| 3,397 | `3ce904f580455f5c47259ae165ef0a6c02aceaca16ae806224e95c6fa6c1d3bd` | `FIDELITYFX-MANIFEST.json` |
| 4,678 | `fdf3ffbef19265ef598c4c47b9b70da0d4c3349612809b94585111cc1e5e696a` | `LICENSE` |
| 66,761 | `b8933184884f58f13677cc43b7c5bed84bae7e74c6b8829822e5fbdf88ceb6cd` | `LICENSE-FidelityFX-SDK.md` |
| 2,545,279 | `aaccd50fb812e9e002d4a50ddf114b399a37f97ff9e5e4b4a3f353e8c0b38c55` | `mods/redstonerender-1.6-ourDLL.jar` |
| 20,451 | `b6759d3d98bbbee25290c25e29e5bbff531b12cec982efc232004178d04c0e3c` | `NOTICE` |
| 1,623 | `f468ba84033cf2b04739bbc73ba65b99f5e3cfb908af387e650f3e13512c5707` | `SHA256SUMS.txt` |

Root `LICENSE`, `NOTICE`, `DLL-BUNDLE-NOTICES.md` and both copies of the AMD licence are byte-identical
to the repository files. The AMD notice (root and `dx12mod/`) is byte-identical to the canonical
`AMD-FIDELITYFX-NOTICE` block in `docs/DLL-BUNDLE-NOTICES.md` §3.

---

## 3. Verification matrix (run 1)

Every check below was recomputed from the files on disk (hashes with `Get-FileHash`, signatures with
`Get-AuthenticodeSignature`, jar entries read with `System.IO.Compression.ZipFile`), not copied from
the deploy log.

| Check | Result | Evidence |
|---|---|---|
| Five AMD DLLs present in `dx12mod/` | PASS | names exactly as manifest `target` |
| Five AMD DLL sizes/SHA-256 equal the pinned manifest | PASS | 5/5; total 97,176,912 B = `totalBytes` |
| Five AMD Authenticode signatures | PASS | status `Valid`; signer `CN=Advanced Micro Devices, ...` |
| Five AMD `FileVersion` equal pinned versions | PASS | 2.3.0.4555 / 4.1.2.4555 / 1.2.1.4555 / 4.0.2.4555 / 0.9.0.4555 |
| AMD notice present at root and in `dx12mod/` | PASS | 2,496 B, sha `7f56e419...`; canonical text |
| Full AMD licence present at root and in `dx12mod/` | PASS | 66,761 B, sha `b8933184...` = `renderer/LICENSES/AMD-FIDELITYFX-SDK.md` |
| `LICENSE`, `NOTICE`, `DLL-BUNDLE-NOTICES.md` current | PASS | hashes equal the repository files |
| `FIDELITYFX-MANIFEST.json` (root + `dx12mod/`) | PASS | 5 files; `dx12McDll.source = "rust"`; `dx12McDll.sha256` = shipped DLL; all 5 file sources `bundle` |
| `dx12mod/SHA256SUMS.txt` | PASS | 6 lines (5 AMD + `dx12_mc.dll`); all verify |
| `SHA256SUMS.txt` covers every file | PASS | 17 lines = 18 files - 1 (itself); no duplicate, missing or stale paths; all hashes match |
| `SHA256SUMS.txt` verifies on a copy | PASS | tree copied, 17/17 hashes recomputed and matched on the copy |
| `mods/` contains exactly one jar, the `-ourDLL` jar | PASS | `redstonerender-1.6-ourDLL.jar`; base jar absent |
| Jar `dx12_mc.dll` count | PASS | exactly **1** entry, 3,119,104 B; byte-identical to `dx12mod/dx12_mc.dll` |
| Jar contains AMD binaries | PASS | **0** entries matching `amd_fidelityfx*`; the only `.dll` entry is `dx12_mc.dll` (no `.lib/.exp/.obj/.pdb`) |
| Jar `META-INF/` AMD material | PASS | `AMD-FIDELITYFX-NOTICE.txt` (canonical), `LICENSE-FidelityFX-SDK.md`, `FIDELITYFX-MANIFEST.json`, `FIDELITYFX-SHA256SUMS.txt` (6 lines) |
| Jar `META-INF/LICENSE` and `NOTICE` | PASS | byte-identical to the repository files |
| Jar metadata | PASS | `fabric.mod.json`: id `redstonerender`, version `1.6`, `depends.minecraft >=26.4`, no `modmenu` entrypoint; 156 entries |
| Packaged DLL is the Rust product | PASS | equals `renderer/out/dx12_mc.dll` and its sidecar; not the C++ oracle (1,942,528 B / `8036c52a...`) |
| ABI exports of the shipped DLL | PASS | `gen_abi.py --verify-dll`: expected 199, actual 199, missing 0, extra 0 |
| Stub inventory | PASS | `stub_audit.py --json`: 199 exports, 182 implemented, 17 intentional stubs, 0 unaccounted |
| `-NoLaunch` install into a clean instance | PASS | scratch `.minecraft` received `mods/<jar>` + 10 `dx12mod/` files; no config/log files written; nothing launched |

The deploy script's own checks (jar re-read, embedded-DLL hash equality, `META-INF` entries,
`LICENSE`/`NOTICE` equality, AMD bundle verification) also passed; this matrix is an independent
recomputation of the same properties.

---

## 4. Clean re-run

A second packaging run used a **fresh scratch instance** (`release-scratch-clean`) and a **fresh dist
directory** (`<artifacts>\dist-clean\redstonerender-1.6`), with the same inputs:

* 18 files, 103,032,935 bytes; all checks in §3 pass again;
* identical sha256 for the Rust DLL, the five AMD DLLs, both AMD notices, the AMD licence and
  `LICENSE`/`NOTICE`;
* the only differing files are `FIDELITYFX-MANIFEST.json` (root and `dx12mod/`) and the two files that
  contain its hash (the jar and the root `SHA256SUMS.txt`).

Cause: `FIDELITYFX-MANIFEST.json` embeds `generatedAtUtc` (run 1 `2026-12-14T06:05:06Z`, run 2
`2026-12-14T06:05:48Z`). Inside the jar, exactly one entry differs between runs:
`META-INF/FIDELITYFX-MANIFEST.json`. The jar is therefore 2,545,279 B in run 1 and 2,545,282 B in run 2
and the two jar hashes differ. **Payload bytes are reproducible; archive bytes are not.** If a
bit-reproducible release archive is required, derive the manifest timestamp from the commit (or drop it
from the hashed content) - follow-up, not fixed in this branch.

Run 2 manifest hashes: `dc2b02411f694f5f19ff777da339c678d2bed436b726bfef9f997d771b10cf64` (root and
`dx12mod/`); jar `ca0b1ac5cae258656746eaf48a4fac1eaba863e0d3fd7b0b6468a72eae4f9c2e`;
root sums `3d03545e4cb0b08eca8863be4a7f4d346cada752ded7193180e38fd58a8a6019`.

---

## 5. Fail-closed check (clean checkout without the bundle)

`-ReleaseDistDir` without `-BundleDir`/`-FsrDllDir`/`-StageBundle` on a fresh scratch instance exits
**1** before building or installing anything:

```
[dx12] ffx bundle: <repo>\vendor\fidelityfx-sdk-2.4.0\signedbin  (not staged)
[dx12] WARNING missing AMD FidelityFX DLL amd_fidelityfx_dx12.dll ...
ffx payload: 0/5 resolved, 0 bytes, 0 match the pinned manifest
release packaging needs the five verified AMD DLLs: resolved 0/5, verified 0/5.
```

No dist directory was created. This is the intended gate, and it is exactly why a clean checkout
cannot currently produce the release artifact by itself (§7.3).

---

## 6. Safety and scope notes

* No Minecraft process was started; no `javaw.exe`/`prismlauncher.exe` was running during either run.
* The real Prism instances directory was never passed to the deploy script. `-PrismInstances` pointed at
  a throwaway root under `<artifacts>`, and `-InstanceId` was `release-scratch`/`release-scratch-clean`.
  No `instance.cfg`, `options.txt`, save or log was touched there (the scratch instance has only `mods/`
  and `dx12mod/`).
* `-SkipInstance` does not exist. **`-NoLaunch`/`-ReleaseDistDir` is not a pure packaging mode**: the
  script still installs into the selected instance and, in the default lane, force-stops a running
  `prismlauncher` and any `javaw` whose command line contains the instance name
  (`scripts/deploy-dx12-26.4.ps1:505-546`) before the `exit 0` at line 656. On a machine where a user
  client is running, use `-PidScoped` or add a real package-only mode; this run was safe only because
  no client/launcher was running. This is a tooling hazard for CI, not a defect of the produced
  artifacts.
* The dist is an instance overlay (`mods/` + `dx12mod/` + notices). It does not contain Fabric API,
  Minecraft or the loader; the target instance must already have them.
* No code was changed by this work; only this document is added to the branch.

---

## 7. Blockers (release cannot ship as this candidate)

### 7.1 AMD legal confirmation - owner action, open

`docs/DLL-BUNDLE-NOTICES.md` §6 lists five questions that must be answered before shipping the
redistributed AMD binaries (exception-grant scope, completeness/currentness of the vendored SDK 2.4.0
licence, whether the top grant's disclaimers/No RE apply, export-control/trademark/driver terms, and
the renamed loader `amd_fidelityfx_dx12.dll`). The document explicitly says it is not AMD review or
approval. The package ships the full licence and the canonical notice, which is the conservative
posture, but it is not a legal opinion. Until the owner (and preferably AMD) confirms, the bundled
variant is not releasable.

### 7.2 Code signing - open

* `dx12mod/dx12_mc.dll` Authenticode status is **NotSigned**; it has no `FileVersion`/`ProductVersion`
  resource.
* The jar is unsigned (0 `META-INF/*.SF|RSA|DSA|EC` entries).
* No signing tooling or key is used anywhere in `scripts/` (no `signtool`, `jarsigner` or
  `Set-AuthenticodeSignature` reference).

Only the five AMD DLLs carry vendor signatures. A public release needs a signing decision (certificate,
identity, SmartScreen reputation) and a reproducible signing step; the SHA-256 record here is a hash
inventory, not a trust anchor for `dx12_mc.dll`.

### 7.3 Clean-checkout bundle availability - open

* The five AMD DLLs are **not in git**: `git ls-files '*.dll'` = 0, `git ls-files '*fidelityfx*'` = 0,
  and `vendor/fidelityfx-sdk-2.4.0/signedbin` does not exist in the checkout.
* The only original complete 5-file set on this machine (outside the staged bundle) is in the two Prism
  instances' `dx12mod/` directories; the extracted official SDK copy at
  `tools/fsr-sdk-2.4/signedbin` (outside the repo) has only **3/5** (loader, denoiser, radiancecache).
  In particular the upscaler and framegeneration hashes used here are the machine-observed values
  recorded in the pinned manifest, not hashes re-derived from the official SDK 2.4.0 archive.
* Consequence: a clean checkout (or CI) cannot build the release dist without an out-of-band bundle;
  §5 demonstrates the fail-closed result. Resolve by obtaining the official SDK 2.4.0 archive, verifying
  all five files against §8, and publishing the bundle through a release channel with its own checksums
  (or explicitly switching to user-supplied AMD DLLs, option A).

### 7.4 Release base ambiguity - needs confirmation

Literal git `main` is **`8e07de9` = tag `cpp-reference-2026-12-13`**, the frozen C++ oracle, and it has no
`renderer/Cargo.toml`. The Rust tree is on `redstone-render`; `swarm/release` is at `c039e8b`, 149
commits past that tag. This RC was built from `swarm/release` because that is the assigned branch, but
"from the current main" cannot mean git `main` if the deliverable is Rust-only. Confirm the intended
cut commit before publishing, and do not merge this release work to `main` (the C++ reference branch)
by accident.

### 7.5 In-client install QA not run - needs client lane

Everything in `docs/DLL-BUNDLE-NOTICES.md` §7 under "Install" needs a launched client and was not run:
bundled-DLL load from `dx12mod/` (no SDK/System32 fallback), the typed `DllNotFound` on a missing DLL,
rejection of a wrong-version DLL, atomic upgrade, and the provider versions in `dll-diag.log`. This was
explicitly out of scope (no client/GPU); it remains a release gate.

### 7.6 Renderer quality/parity is not certified here - owner gate

This document verifies packaging, not the renderer. `docs/STATUS.md` §2 records the current Rust/C++
behavioural and visual differences and the remaining open items; the shipped-default decision and
visual-quality gate are owner decisions (`factory/policy.json`). A packaging-clean artifact is not a
quality-clean release.

### 7.7 Reproducibility - follow-up

The jar and root `SHA256SUMS.txt` change between otherwise identical runs because the embedded
`FIDELITYFX-MANIFEST.json` records `generatedAtUtc` (§4). Payload files are stable. If the release
process requires a deterministic archive hash, fix the timestamp before the next RC.

---

## 8. Reproduce / re-verify

1. Ensure no `javaw.exe`/`prismlauncher.exe` is running (see §6), or use `-PidScoped`.
2. Stage a verified bundle (§1) and run the three commands in §1; expect
   `release dist: ... files=18 sums=17`.
3. Recompute the checks independently:

```powershell
$dist = '<artifacts>\dist\redstonerender-1.6'
# SHA256SUMS covers every file
Get-ChildItem $dist -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($dist.Length).TrimStart('\','/').Replace('\','/')
    if ($rel -ne 'SHA256SUMS.txt') { (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + $rel }
} | Compare-Object (Get-Content "$dist\SHA256SUMS.txt")
# signatures
Get-ChildItem "$dist\dx12mod\amd_fidelityfx_*.dll" |
    ForEach-Object { Get-AuthenticodeSignature $_.FullName } |
    Format-Table Path, Status, @{n='Signer';e={$_.SignerCertificate.Subject}}
# jar entries
Add-Type -AssemblyName System.IO.Compression.FileSystem
$z = [IO.Compression.ZipFile]::OpenRead("$dist\mods\redstonerender-1.6-ourDLL.jar")
$z.Entries | Where-Object { $_.FullName -match '(?i)\.(dll|lib|exp|obj|pdb)$' } |
    Format-Table FullName, Length
$z.Dispose()
```

Expected: `Compare-Object` prints nothing; five `Valid` AMD signatures; the only jar binary entry is
`dx12_mc.dll` at 3,119,104 B.

Evidence logs from this run (outside the repository, not committed):

| File | What it is |
|---|---|
| `<artifacts>\deploy-release-run1.log` | first packaging run console output |
| `<artifacts>\deploy-release-run2-clean.log` | clean re-run console output |
| `<artifacts>\deploy-release-negative.log` | fail-closed run without the bundle |
| `<artifacts>\verify-run1.log`, `<artifacts>\verify-run2-clean.log` | independent verification output (all PASS) |
| `<artifacts>\abi-verify.log` | `gen_abi.py --verify-dll` output (199/199) |

---

## 9. Summary for the owner

* Build and packaging are mechanically sound: Rust DLL built with the 5/5 bundle gate, Java jar built,
  release dist assembled on a scratch instance with `-NoLaunch`, and every hash/signature/notice/jar/
  checksum property independently verified. A clean re-run reproduces all payload bytes.
* Do not publish yet. The named blockers are AMD legal confirmation, code signing, and clean-checkout
  bundle availability (the official SDK archive is still needed to verify 2/5 files and to make the
  release reproducible from a fresh checkout). Two additional items need decisions: the release base
  (`main` is the frozen C++ oracle) and in-client install QA.
