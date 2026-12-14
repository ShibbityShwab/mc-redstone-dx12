# Release install fixes - F1/F2/F3 (2026-12-14, non-client lane)

| | |
|---|---|
| Date | 2026-12-14, Asia/Bangkok |
| Branch | `swarm/install-fix` (based on the QA branch `swarm/install-qa` @ `ad4ec02`) |
| Inputs | Rust DLL `renderer/out/dx12_mc.dll` **3,126,272 B**, sha256 `07dcabc8...`; base jar `redstonerender-1.6.jar` **1,339,783 B**, sha256 `4a6499ff...`; pinned FidelityFX SDK 2.4.0 bundle, 5/5 signed files, 97,176,912 B |
| Scope | install/upgrade/loader only. **No Minecraft launch, no GPU, no client, no save.** |
| Verdict | **PASS** - `scripts/qa-install.ps1` reports **77/77 checks, 0 failed, 0 bugs** (the finding run: 62 checks, 3 bugs) |

This closes the three production findings of [INSTALL-QA-2026-12-14.md](INSTALL-QA-2026-12-14.md). The
payload bytes, the jar contents, the notices and the pinned bundle were already correct; the defects
were in the install tooling (F1/F2) and in the native loader's fallback order (F3).

## 1. F1 - a fresh instance without `mods/` got a file named `mods`

**Before:** `Copy-Item -Destination $mods` with an absent destination makes PowerShell create a
**file** named `mods`, the copy errors were non-terminating (`$ErrorActionPreference = 'Continue'`), and
the script still printed `packaged and installed` and exited 0. `Resolve-Dx12FabricApi` then reported
that file as the installed Fabric API because `Get-ChildItem <file>` returns the file.

**After** (`scripts/deploy-dx12-26.4.ps1`):

* `Assert-Dx12Directory` creates `mods\` and `dx12mod\`; when either path is a **file** it throws
  `refusing to install: <path> is a FILE (<n> bytes), not a directory` and exits 1. The check runs
  before the client-stop block, so a doomed install never takes an in-world session with it.
* The jar and every `dx12mod\` file are staged and renamed into place, never `Copy-Item`-ed onto a
  path that may not be a directory.
* `scripts/common.ps1:Resolve-Dx12FabricApi` searches only a real `mods\` **directory** (`-PathType
  Container`, `-File`).

Evidence (`bench/install-fix/2026-12-14/deploy-modsfile.txt`; QA phase 2b): exit 1, the file named
`mods` is untouched, no `dx12mod\` is created, and a fresh instance with no `mods\` now deploys
successfully (QA phase 1: `clean no-mods deploy exits 0`, `mods/` is a directory, exact install tree).

## 2. F2 - a failed copy left a mixed install and still exited 0

**Before:** the old jar was deleted, then the packed jar and the five DLLs were copied with
non-terminating errors; a locked destination DLL left the stale file in place while
`FIDELITYFX-MANIFEST.json`/`SHA256SUMS.txt` claimed the pinned hash - and the script exited 0.

**After** - the install is transactional:

1. **Stage.** Every payload file (jar, `dx12_mc.dll`, the resolved AMD DLLs, notice, licence, manifest,
   sums, optional fabric-api) is written to
   `<instance>\.minecraft\.dx12-install\staging\` and hash-compared there against the payload it was
   copied from. A staging mismatch aborts before anything installed changes.
2. **Plan + journal.** Every destination becomes an op (`install` or `remove`) with its expected
   SHA-256, size and an `existed` flag, written to `.dx12-install\journal.json` with
   `state=committing`. A transaction lock (`<instance>\.minecraft\.dx12-install.lock`, held with
   `FileShare.None`) makes a second deploy fail instead of interleaving renames.
3. **Commit by rename.** For each op the previous file is moved to `.dx12-install\backup\<rel>` and the
   staged file is renamed into place (same volume). Renames retry for ~6 s so a DLL that is still
   mapped during client shutdown does not turn into a failed upgrade.
4. **Verify.** Every installed file is re-hashed; the installed `FIDELITYFX-MANIFEST.json` and
   `SHA256SUMS.txt` are parsed and each named file re-hashed. Only then is the journal set to
   `state=verified`, the backup removed and `packaged and installed` printed.
5. **Rollback.** Any failure undoes the completed renames in reverse (restore the backup, delete a file
   this deploy created - `existed` is recorded *before* the first rename so a pre-existing identical
   file is never deleted), removes the staging/lock, and exits **1** with
   `STATE: INSTALL FAILED`.
6. **Crash recovery.** A deploy killed mid-commit leaves the journal; the next run restores
   `state=committing` (or cleans up `state=verified`) before touching the instance.

Evidence (`bench/install-fix/2026-12-14/`):

```
# locked denoiser (deploy-locked-denoiser.txt), QA phase 3
install: FAILED [RuntimeException] install: cannot move previous dx12mod\amd_fidelityfx_denoiser_dx12.dll
  (... -> ...\.dx12-install\backup\dx12mod\amd_fidelityfx_denoiser_dx12.dll) after 12 attempts:
  The process cannot access the file because it is being used by another process.
install: rolled back the partial install (restored 4 file(s), removed 0 new file(s))
STATE: INSTALL FAILED
# QA checks: exit=1; locked file untouched (denoiser sha=9c20863921c9ec21);
# mods/ and dx12mod/ tree hashes byte-identical to the pre-attempt state; no staging left.

# simulated kill mid-commit (deploy-crash-recover.txt), QA phase 3c
install: recovered an interrupted deploy (state=committing): restored 1 file(s), removed 0 new file(s)
install: verified 11 file(s) against the staged payload; 11 replaced, 0 removed
[dx12] packaged and installed; -NoLaunch given
```

The QA lane's previous locked-file expectation (`denoiser == pinned`) was wrong: a file held with
`FileShare.None` cannot be renamed or replaced, so the only correct outcome is "fail nonzero, leave the
previous install byte-identical". The check now asserts exactly that (locked file untouched, both tree
hashes unchanged, no staging leftovers) and is followed by a recovery deploy that installs the pinned
set.

## 3. F3 - a System32 loader DLL shadowed the bundle's canonical SDK name

**Before:** `loader.rs::candidates` looped `for file_name { for env var { … }; module_dir; system_path }`,
so the **bare** `amd_fidelityfx_dx12.dll` on the system search path was tried before
`$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll`. On this machine
`C:\Windows\System32\amd_fidelityfx_dx12.dll` exists (1.0.1.39157, 6,667,280 B), so a bundle that
carried only the canonical SDK name resolved the driver copy.

**After** (`renderer/crates/ffx/src/loader.rs`):

* Candidates are ordered **by location first**: every environment directory (`DX12_FSR4_DLL_DIR`,
  `DX12_NRC_DLL_DIR`, `DX12_FG_DLL_DIR`) for **all** accepted file names, then the `dx12_mc.dll`
  directory for all file names, then - opt-in only - the bare system-path names.
* The bare-name fallback is **off by default**. The release installs and hash-verifies the five signed
  DLLs, so `System32` is a driver version skew, not a fallback. `DX12_ALLOW_SYSTEM_FFX=1` restores it
  for a developer machine that deliberately relies on the driver copy.
* The typed `DllNotFound` names every absolute candidate it tried and ends with
  `system search path (skipped: DX12_ALLOW_SYSTEM_FFX=1 allows a driver copy)`.

Evidence (`bench/install-fix/2026-12-14/loader-no-system32.txt`, QA phase 6) - the production loader run
from a directory with no FidelityFX DLLs, environment directories pointed at an empty directory:

```
[install-qa] strict DllNotFound: amd_fidelityfx_dx12.dll not found (searched:
  <empty>\amd_fidelityfx_dx12.dll [126], <empty>\amd_fidelityfx_loader_dx12.dll [126],
  <scratch>\strict-dir\amd_fidelityfx_dx12.dll [126],
  <scratch>\strict-dir\amd_fidelityfx_loader_dx12.dll [126],
  system search path (skipped: DX12_ALLOW_SYSTEM_FFX=1 allows a driver copy));
  set DX12_FSR4_DLL_DIR/DX12_NRC_DLL_DIR/DX12_FG_DLL_DIR to the directory containing the signed FidelityFX DLLs
[install-qa] opt-in system fallback loaded 'amd_fidelityfx_dx12.dll'
```

The same binary with `DX12_ALLOW_SYSTEM_FFX=1` resolves the bare name, which proves the switch (and that
the default really refused a copy that is present). The installed-layout cases are unchanged: all five
DLLs still load from the installed `dx12mod\` (module directory) and from a staged bundle (environment
directory), and the raw-SDK-name bundle now resolves inside the bundle instead of `System32`
(`loader-sdk-name-bundle.txt`).

## 4. Regression tests

| Test | What it pins |
|---|---|
| `loader::tests::the_search_order_is_env_then_module_dir_and_no_system_path_by_default` | location-first order, no bare candidate by default |
| `loader::tests::an_env_sdk_name_beats_the_bare_system32_loader_name` | F3 order: env `amd_fidelityfx_loader_dx12.dll` precedes the bare `amd_fidelityfx_dx12.dll` |
| `loader::tests::the_loader_tries_both_sdk_file_names_in_every_location` | both loader names probed in the module directory |
| `loader::tests::the_system_path_fallback_is_explicit_opt_in` | `DX12_ALLOW_SYSTEM_FFX` parsing (`1/true/yes/on`, everything else off) |
| `loader::tests::the_framegen_search_order_prefers_its_own_env_then_the_fsr4_dir` | updated to the location-first list |
| `tests/install_loader.rs::the_product_does_not_fall_back_to_a_system_copy` (QA mode `strict`) | F3 at the production loader, on a machine whose System32 has the DLL |
| `qa-install.ps1` phase 1 / 2 | fresh instance without `mods\` deploys and produces the exact tree |
| `qa-install.ps1` phase 2b | a **file** named `mods` is refused nonzero, nothing installed, file untouched |
| `qa-install.ps1` phase 3 | locked destination: exit 1, locked file untouched, `mods/`+`dx12mod/` byte-identical, no staging |
| `qa-install.ps1` phase 3c | simulated kill mid-commit: next run recovers, then installs and verifies |
| `qa-install.ps1` phase 6 | installed/bundle/strict/missing loader modes |

Commands:

```powershell
# Rust (no GPU, no client)
cd renderer; cargo test -p redstone-ffx          # 92 lib tests + the tests above

# Full non-client install QA against a scratch Prism root (never the real instances dir)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\qa-install.ps1 `
  -BundleDir <repo>\release-artifacts\bundle\fidelityfx-sdk-2.4.0\signedbin `
  -ScratchRoot "$env:TEMP\install-fix-qa" -SkipBuild
```

Result: **77 checks, 0 failed, 0 bugs** (`bench/install-fix/2026-12-14/qa-checks.txt`,
`qa-summary.json`, `run-console.txt`).

## 5. Behaviour changes to know about

* `deploy-dx12-26.4.ps1` now exits **1** where it used to exit 0 with a broken tree. A retry after the
  lock is released succeeds; the journal makes a killed deploy self-healing.
* The product no longer loads a FidelityFX DLL from `System32`/`PATH` unless
  `DX12_ALLOW_SYSTEM_FFX=1`. Machines that relied on the AMD driver copy must install the pinned
  bundle (the supported layout) or set the variable deliberately.
* New instance-local paths: `.minecraft\.dx12-install\` (staging/backup/journal, removed after success)
  and `.minecraft\.dx12-install.lock`. Nothing outside `mods\`, `dx12mod\` and those two paths is
  written; `config/`, `options.txt`, `saves/` and `instance.cfg` keep their hashes (QA phase 3).
* The factory lane is untouched: `-PidScoped` still refuses on an unowned client, and when the install
  source *is* the instance's own `dx12mod\` the files are verified in place, not re-copied.

## 6. Not settled

* **In-client install QA** (`System.load` of the extracted DLL, real FSR context, provider versions in
  `dll-diag.log`) still needs the client/GPU lane; this work is non-client by scope.
* **Reproducible jar hash.** `FIDELITYFX-MANIFEST.json` still embeds `generatedAtUtc`, so the packaged
  jar hash changes between runs even with identical payload bytes. Pre-existing and unchanged here.
* **Bundle provenance/legal sign-off** ([DLL-BUNDLE-NOTICES.md](DLL-BUNDLE-NOTICES.md) §6) is
  unchanged.

## 7. Files changed

* `scripts/deploy-dx12-26.4.ps1` - directory contract, staged/verified/transactional install, journal
  recovery, post-install verification, nonzero failure exit.
* `scripts/common.ps1` - `Resolve-Dx12FabricApi` only reads a real `mods\` directory.
* `renderer/crates/ffx/src/loader.rs` - location-first candidates, opt-in system path, typed error note.
* `renderer/crates/ffx/tests/install_loader.rs` - strict System32 regression test (QA mode `strict`).
* `scripts/qa-install.ps1` - phases 2b/3/3c, strict loader mode, hardened jar verifier, updated header.
* `renderer/docs/FFX.md` §3, `renderer/docs/PORTING-MANIFEST-ffx.md`, `docs/DLL-DISTRIBUTION.md` §3,
  `docs/INSTALL-QA-2026-12-14.md` (resolution note), `docs/STATUS.md` §2.
* `bench/install-fix/2026-12-14/` - QA evidence (`qa-checks.txt`, `qa-summary.json`, per-step logs).
