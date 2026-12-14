# FFX loader hardening (P0.2) - 2026-12-14

Scope: `renderer/crates/ffx/src/loader.rs` in the Rust renderer. No client was launched, no D3D12
device was created and no GPU lease was taken: every check below is CPU/offscreen. The frozen
runtime-trust branch is **not** merged here (see "Trust-policy boundary").

## What changed

1. **Guarded load.** `load_library` now calls
   `LoadLibraryExW(path, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)`
   instead of plain `LoadLibraryW`. The search flags apply to that one load (and that module's
   transitive imports): the DLL's own directory plus `System32`. `SetDefaultDllDirectories` /
   `SetDllDirectory` are still never called - the process belongs to the JVM and other mods.
2. **Loaded-path confirmation.** After a successful load, `confirm_loaded_path` reads
   `GetModuleFileNameW(handle)` and requires it to be the requested absolute path (case-insensitive,
   `/` == `\`, trailing separators ignored; a single `canonicalize` fallback accepts the same file
   via an 8.3 alias or symlinked directory). A mismatch is the new fail-closed
   `FfxError::LoadPathMismatch`; the loader returns immediately and does **not** fall through to the
   next candidate. The `DllSpec`/provider-preload/leaked-HMODULE semantics are unchanged.
3. **No system-path fallback at all.** `CandidateKind::SystemPath`, the
   `DX12_ALLOW_SYSTEM_FFX` opt-in and the `searched`-list note are removed. Candidates are only
   (a) absolute environment directories and (b) the `dx12_mc.dll` directory. A relative override is
   skipped instead of being resolved against the process CWD (the Minecraft instance directory,
   i.e. the planting vector).
4. **Upscaler create is guarded.** `FfxLibrary::create_upscale_context` now calls
   `guarded::create_guarded` like FG/RR/NRC, instead of invoking the raw `ffxCreateContext`
   pointer. A provider fault during upscaler create becomes `FfxError::ContextCreateCrashed`
   (feature unavailable) instead of a lost client.
5. **Provider mismatch propagates.** In `load_for`, a `LoadPathMismatch` from the provider preload
   is returned, not downgraded to "not preloaded" - otherwise `ffxCreateContext` could map an
   unknown provider copy. A *missing* provider keeps the previous honest-unavailable behaviour,
   and the stale log text is corrected (the SDK searches the app/loader directories, not just the
   loader's).

Files:

* `renderer/crates/ffx/src/loader.rs` - mechanics, helpers, four new/updated unit tests.
* `renderer/crates/ffx/src/lib.rs` - `FfxError::LoadPathMismatch`.
* `renderer/crates/ffx/tests/install_loader.rs` - strict QA mode now asserts the retired opt-in is
  inert.
* `renderer/docs/FFX.md` §2/§3, `renderer/docs/PORTING-MANIFEST-ffx.md` §8,
  `docs/DLL-DISTRIBUTION.md` §3.1 - normative loader contract.
* `scripts/qa-install.ps1` - strict-phase check renamed to the new invariant.

## Trust-policy boundary (deliberately unchanged)

* **No runtime Authenticode, certificate-store, network or SHA-256/version enforcement was added.**
  The `swarm/ffx-trust` work (`dfaf8d6` and the two reverted attempts) stays frozen: two in-client
  attempts hung startup and `DX12_FFX_TRUST=off` passed on the same DLLs.
* The new `FfxError::LoadPathMismatch` is a **load-path identity** gate only: it proves the mapped
  module is the file the search order selected, nothing about who built it. There is no trust
  verdict, no manifest, no signature and no worker thread in the loader.
* Signature/hash/version checks remain **deploy/release** concerns:
  `Get-AuthenticodeSignature` in the deploy script, the pinned manifest and `SHA256SUMS` in
  `docs/DLL-BUNDLE-NOTICES.md` / release QA. Those were not modified.
* Loading is per-load `LoadLibraryExW` flags; no process-wide DLL-directory policy is set.

## Evidence

### Unit tests (CPU, no GPU, no FFX binaries)

```
cargo test -p redstone-ffx --lib
test result: ok. 103 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

New/updated loader tests:

* `loader::tests::path_comparison_is_case_and_separator_insensitive_and_rejects_siblings` - pure
  string contract: same path different case, `/` vs `\`, trailing separator; different file,
  sibling directory (`dx12mod2`) and a `System32` copy are all refused; a bare name can never equal
  a verified absolute path.
* `loader::tests::a_loaded_module_path_is_read_back_and_compared_with_the_verified_path` - loads a
  real (harmless, non-FFX) DLL through the hardened loader, reads its `GetModuleFileNameW` path,
  accepts the matching absolute path and gets a typed `LoadPathMismatch` naming both paths for a
  different requested path.
* `loader::tests::a_provider_planted_beside_the_product_directory_is_never_loaded` - stages the
  provider file name in the product directory and a *valid, loadable* poison copy in a sibling
  "instance CWD" directory. The production candidate list contains only the product path; the
  module loaded is the product file (confirmed by `GetModuleFileNameW`), the poison is loadable but
  is refused as the verified file, and a missing product file is a typed `DllNotFound` whose
  `searched` list never names the planted directory.
* `loader::tests::the_search_order_is_env_then_module_dir_and_never_a_bare_name` and
  `a_relative_environment_directory_is_not_a_candidate` - the candidate list is absolute-only.
* `loader::tests::the_error_text_names_the_missing_dll_candidates_and_the_required_export` now also
  pins the `load refused:` error text.

### Real signed bundle maps through the hardened loader (CPU, no device)

Ignored QA test run directly against the real five-DLL bundle
(`DX12-26.4-factory\.minecraft\dx12mod`), no client and no device:

```
[install-qa] loader=ok          ...\dx12mod\amd_fidelityfx_dx12.dll bytes=39184
[install-qa] upscaler=ok        ...\dx12mod\amd_fidelityfx_upscaler_dx12.dll bytes=57664272
[install-qa] framegen=ok        ...\dx12mod\amd_fidelityfx_framegeneration_dx12.dll bytes=29679376
[install-qa] denoiser=ok        ...\dx12mod\amd_fidelityfx_denoiser_dx12.dll bytes=8993552
[install-qa] radiancecache=ok   ...\dx12mod\amd_fidelityfx_radiancecache_dx12.dll bytes=800528
test result: ok. 1 passed
```

`dll-diag.log` from that run (the production evidence sink):

```
[t=      0.0ms] [dx12-fsr] loaded ...\dx12mod\amd_fidelityfx_dx12.dll (via DX12_FSR4_DLL_DIR)
[t=      0.0ms] [dx12-fsr] load path verified: '...\dx12mod\amd_fidelityfx_dx12.dll' == requested absolute path (LoadLibraryExW: DLL dir + System32 dependency search)
[t=     97.7ms] [dx12-fsr] loaded ...\dx12mod\amd_fidelityfx_upscaler_dx12.dll (via DX12_FSR4_DLL_DIR)
[t=     97.8ms] [dx12-fsr] load path verified: '...\dx12mod\amd_fidelityfx_upscaler_dx12.dll' == requested absolute path (LoadLibraryExW: DLL dir + System32 dependency search)
[t=    146.1ms] [dx12-fsr] loaded ...\dx12mod\amd_fidelityfx_framegeneration_dx12.dll (via DX12_FG_DLL_DIR)
[t=    146.1ms] [dx12-fsr] load path verified: ...
[t=    164.7ms] [dx12-fsr] loaded ...\dx12mod\amd_fidelityfx_denoiser_dx12.dll (via DX12_FSR4_DLL_DIR)
[t=    164.7ms] [dx12-fsr] load path verified: ...
[t=    170.1ms] [dx12-fsr] loaded ...\dx12mod\amd_fidelityfx_radiancecache_dx12.dll (via DX12_NRC_DLL_DIR)
[t=    170.1ms] [dx12-fsr] load path verified: ...
```

This is also the first CPU-level answer to prior-art open question 1 for the *load* half: the
`LOAD_LIBRARY_SEARCH_*` flags do not break loading the real `amd_fidelityfx_dx12.dll` loader or the
four providers. It does not prove the loader's own `ffxCreateContext`-time provider resolution
(that needs a device; see Open).

### Strict install-QA mode (System32 driver copy present)

This machine has `C:\Windows\System32\amd_fidelityfx_dx12.dll` (6,667,280 B). The strict QA mode
runs from a directory with no FidelityFX DLLs and points the env directories at an empty one:

```
[install-qa] strict DllNotFound: amd_fidelityfx_dx12.dll not found (searched:
  ...\empty\amd_fidelityfx_dx12.dll [126], ...\empty\amd_fidelityfx_loader_dx12.dll [126],
  ...\strict-dir\amd_fidelityfx_dx12.dll [126], ...\strict-dir\amd_fidelityfx_loader_dx12.dll [126]);
  set DX12_FSR4_DLL_DIR/DX12_NRC_DLL_DIR/DX12_FG_DLL_DIR to the directory containing the signed FidelityFX DLLs
[install-qa] no system-path fallback even with DX12_ALLOW_SYSTEM_FFX=1: (same typed error)
test result: ok. 1 passed
```

### Tooling

```
cargo fmt -p redstone-ffx -- --check            -> clean
cargo clippy -p redstone-ffx --lib --tests -- -D warnings -> clean
cargo check --workspace --all-targets           -> clean
cargo test -p redstone-ffx --test install_loader -> 1 passed, 3 ignored (QA modes)
```

`cargo fmt --all --check` still reports two pre-existing unformatted files outside this change
(`crates/gpu/src/pipeline.rs`, `crates/native/src/state.rs`); they were left untouched.

## Default / shipping behaviour

Hardened-absolute-only loading and the loaded-path confirmation are **always on** - no flag. The
`DX12_ALLOW_SYSTEM_FFX` switch is retired; setting it is inert. Upstream still loads from the
`dx12_mc.dll` directory (the release layout) or an explicit absolute `DX12_*_DLL_DIR`. If a
provider is missing, FFX degrades exactly as before (typed `DllNotFound`, native blit / feature off).

## Open

1. **Provider resolution after the flags needs a device.** Prior-art open question 1: the flags
   constrain the loader DLL's imports, not the `LoadLibrary` calls it makes internally at
   `ffxCreateContext`. The provider is preloaded by absolute path first, so AMD's documented
   "already-loaded module" rule pins it, but only a lease-gated offscreen GPU probe (or one
   in-client smoke) can measure a planted wrong provider. Not run here (no client/GPU).
2. **Dated docs still describe the old opt-in.** `docs/INSTALL-FIX-2026-12-14.md`,
   `docs/STATUS.md`, `docs/W7-REVIEW-2026-12-14.md` and `docs/SECURITY-AUDIT-2026-12-14.md` are
   records of their date; the forward-looking contract is `renderer/docs/FFX.md` §3,
   `renderer/docs/PORTING-MANIFEST-ffx.md` §8 and `docs/DLL-DISTRIBUTION.md` §3.1.
3. **`dxcompiler.dll` is still loaded from the system search path** by
   `renderer/crates/rt/src/dxr/dxc.rs` (security-audit F7 second half). Out of scope for the FFX
   loader; it needs the same hardened treatment or a `System32`-only absolute load.
4. **Env overrides are trusted configuration.** `DX12_FSR4_DLL_DIR` etc. are not signed/hashed at
   runtime by design (see the trust boundary); the release does not need them because the bundle is
   deployed beside `dx12_mc.dll`.
5. Fixture temp directories (`%TEMP%\redstone-ffx-loader-*`) keep two 55 KB `version.dll` copies
   mapped until the test process exits, so the test's best-effort delete leaves them behind. They
   are inert and removed by the next test run's `remove_dir_all`.
