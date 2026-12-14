# FFX runtime pin port onto the hardened loader — 2026-12-14

Status: **opt-in runtime pin, default OFF** on `swarm/res-trust` (Rust renderer).
This subagent did **not** launch a client, create a D3D12 device or take a GPU/client lease:
everything below is analysis plus CPU-only tests. The port is not claimed to work in a client
until the lead runs the validation in "Client startup proof (lead)" below.

## Why the frozen `swarm/ffx-trust` gate hung

The ignored main-workspace diagnostic log (`mc-redstone-dx12/dll-diag.log`, append-only across
sessions, not committed) contains four sessions whose last visible line is
`[dx12-native] configureSurface ok` and then nothing at all:

```
[t=  705.6ms] [dx12-native] configureSurface ok handle=0x0000000100000001 1280x720 ...
[t=  860.7ms] [dx12-native] configureSurface ok handle=0x0000000100000001 1280x720 ...
[t=  877.0ms] [dx12-native] configureSurface ok handle=0x0000000100000001 1280x720 ...
[t= 1007.2ms] [dx12-native] configureSurface ok handle=0x0000000100000001 1280x720 ...
```

The one session on the same trust-branch build with `DX12_FFX_TRUST=off` continues ~19 ms after
`configureSurface`:

```
[t=  672.9ms] [dx12-native] configureSurface ok ...
[t=  692.3ms] [ffx-trust] policy=off: SHA-256/Authenticode/version checks skipped for '...\amd_fidelityfx_dx12.dll' ...
[t=  698.0ms] [dx12-fsr] loaded ...\amd_fidelityfx_dx12.dll (beside dx12_mc.dll)
[t=  698.1ms] [ffx-trust] policy=off: ... skipped for '...\amd_fidelityfx_upscaler_dx12.dll' ...
[t=  775.3ms] [dx12-fsr] loaded ...\amd_fidelityfx_upscaler_dx12.dll (beside dx12_mc.dll)
[t=  775.3ms] [dx12-fsr] ffx-api resolved: ...
[t=  935.0ms] [dx12-fsr] available upscaler versions (3): ...
[t= 1076.3ms] [dx12-fsr] context created ...
```

The diagnostic sink flushes every `evidence` line, so the absence of any `[ffx-trust]` line in
the hanging sessions is meaningful. In the frozen loader (`dfaf8d6`) the first `Module::load`
does, in this order: `resolve_candidate` (pure `std::fs::metadata`, also runs under `off`) →
`trust::check_candidate` (manifest lookup, `std::fs::metadata`, streamed SHA-256,
`GetFileVersionInfoSizeW` / `GetFileVersionInfoW` / `VerQueryValueW` from `version.dll`) →
`evidence(check.evidence_line())` → `LoadLibraryW`. Since `off` completes
`resolve_candidate`/`LoadLibraryW` and the hanging sessions emit no verdict line, the block is
inside `check_candidate`, and its only non-file-I/O calls are the OS version-resource APIs.

The OS version-resource APIs grab the Windows module-loader lock and may map/load libraries
internally; Mozilla banned these calls from its codebase for that reason
(<https://bugzilla.mozilla.org/show_bug.cgi?id=1370611>), and Chromium replaced
`GetFileVersionInfo` for loaded modules with an in-memory resource read to avoid grabbing the
loader lock (<https://chromium.googlesource.com/chromium/src/+/5b7de9e98e0ec2dab0715758d2d5f5d00158a7c0>).
That makes them a plausible deadlock/loader-recursion trigger in the JVM + D3D12 process, but
**there is no stack dump**; this is a narrowing from log evidence and API behaviour, not a
proven root cause.

What is proven: removing Authenticode alone did not fix the hang (`dfaf8d6` has no WinTrust/
crypto call), `off` always passes, and the silent point is the pre-`LoadLibrary` verify step.

## What changed in this port

The minimal hash/size/version pin is ported onto the current hardened loader (`a954704`,
`LoadLibraryExW` + absolute-only candidates + `GetModuleFileNameW` path confirmation). No
Authenticode, certificate, CRL/OCSP, HTTP or network code exists.

| File | Change |
|---|---|
| `renderer/crates/ffx/src/trust.rs` | New: embedded-manifest parse/validation, SHA-256, four-part file version, policy, `check_facts`/`check_candidate`, `[ffx-trust]` evidence, **pure-Rust PE `VS_FIXEDFILEINFO` parser** and tests |
| `renderer/crates/ffx/build.rs` | Extract the `docs/DLL-BUNDLE-NOTICES.md` section 8 pinned manifest JSON into `OUT_DIR` (build fails if the markers/JSON disappear) |
| `renderer/crates/ffx/src/loader.rs` | Policy-gated pre-load check on existing candidates; `Module.trust` verdict; provider `FfxError::Trust` propagates (no fall-through); unit tests for enforce/warn/off and missing-candidate behaviour |
| `renderer/crates/ffx/src/lib.rs` | `pub mod trust`; `FfxError::Trust { dll, reason }` |
| `renderer/Cargo.toml`, `renderer/crates/ffx/Cargo.toml`, `renderer/Cargo.lock` | `sha2` 0.10 + `serde_json` 1.0 only; no new `windows` features |
| `renderer/docs/FFX.md`, `docs/DLL-BUNDLE-NOTICES.md` | Loader contract / optional pin wording updated |

### Avoidance of the suspected deadlock path

The runtime gate itself is now **only** `std::fs` reads plus pure Rust:

* `std::fs::metadata`, a streamed `File::read` through `sha2::Sha256`;
* `std::fs::read` of the candidate bytes, parsed in memory for `RT_VERSION` →
  `VS_FIXEDFILEINFO` (`pe_file_version`). No `version.dll` call, no Win32 call, no loader lock,
  no module load, no worker thread, no `unsafe`.

A source-level test (`the_runtime_trust_path_has_no_crypto_network_or_loader_calls`) fails if
`WinVerifyTrust`, `CryptQueryObject`, `Cert*`, WinHTTP, `std::net`, `LoadLibrary`, `SearchPathW`,
`GetFileVersionInfo*`, `VerQueryValue*`, `GetModuleHandle*`, `GetModuleFileName*`,
`GetProcAddress`, `windows::Win32` or `thread::spawn` is reintroduced into `trust.rs`.

The existing hardened path check remains unchanged: `LoadLibraryExW` with
`LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`, `GetModuleFileNameW`
confirmation and `FfxError::LoadPathMismatch`. There is no `SearchPathW` anywhere on this branch.

### Policy / safe default

`DX12_FFX_TRUST`:

| Value | Behaviour |
|---|---|
| unset / empty / invalid | **off (default)** — identical to the hardened path-only loader; invalid values also log `runtime pin stays off` |
| `off` | skip the pin (default) |
| `warn` | check, log `[ffx-trust] ... FAIL ...`, still load the candidate |
| `enforce` | check before `LoadLibraryExW`; a mismatch/unreadable existing file is `FfxError::Trust`, never loaded, no fall-through |

Under `enforce` a missing file still advances through the search list and ends as
`FfxError::DllNotFound` (unchanged). The pin covers whichever modules the normal path loads
(loader + upscaler); `probe_redstone_dlls()` covers all five.

Not ported (deliberately out of the minimal scope): Authenticode/signer validation, the
provider-handle low-word version pin after `ffxCreateContext`, `GetModuleHandleW` resident-module
re-checks, and the Java-visible `ffx trust:` status segment. Those were part of the frozen branch
and are not needed for the file-identity gate.

## CPU evidence

* `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/test-renderer.ps1 -Package redstone-ffx`:
  **exit 0** — lib `123 passed; 0 failed; 1 ignored`, all integration binaries pass (GPU tests ignored).
* Real installed SDK 2.4.0 bundle check (CPU, no GPU/client):
  `DX12_FFX_TRUST_TEST_DIR=<DX12-26.4-factory dx12mod> cargo test -p redstone-ffx --lib trust::tests::the_real_bundle_matches_the_pinned_manifest -- --ignored --nocapture`
  → **1 passed in 1.21 s**; the pure PE parser returned the pinned versions and the SHA-256/size
  matched all five:
  `loader 2.3.0.4555 39184 E2191D3C...021ECB`;
  `upscaler 4.1.2.4555 57664272 AAD4FCCC...4CCACE`;
  `denoiser 1.2.1.4555 8993552 4CA5182D...0F853C`;
  `framegen 4.0.2.4555 29679376 E6843252...577BB6`;
  `radiancecache 0.9.0.4555 800528 C87394EB...D88F50`.
* `cargo fmt -p redstone-ffx -- --check` → clean.
* `cargo clippy -p redstone-ffx --all-targets --locked -- -D warnings` → clean.
* `cargo check --workspace --all-targets --locked` → clean.

New unit tests cover: embedded manifest/schema/pins, all five pinned hashes/sizes/versions,
manifest shape/value rejection, SHA-256 vectors, default-off and invalid policy resolution,
all-field mismatch reporting, mixed-SDK version rejection, the text-file rejection bound,
synthetic PE32+ version-resource parsing and malformed-truncation safety, the source-level
"no crypto/network/loader/version API" guard, and the ignored real-bundle check. Loader tests
cover `enforce` refusing an existing unpinned loadable DLL before the loader, `warn` loading it
with a failed verdict, `off` skipping checks and missing candidates remaining `DllNotFound`.

## Client startup proof (lead)

No client was launched by this task. To settle the default, run on the factory lane from this
worktree (the factory inherits `DX12_FFX_TRUST` into its step environment; `smoke` also installs
the hash-verified world and restores it):

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-trust
$env:DX12_FFX_TRUST = 'enforce'      # explicit opt-in; unset for the default-off control
python factory/cli.py doctor --json
python factory/cli.py run start --tier smoke
python factory/cli.py run wait --id <RUN-ID>
python factory/cli.py run report --id <RUN-ID> --json
```

Expected `dll-diag.log` evidence before the first frame (two modules on the normal path):

```
[ffx-trust] loader '<...>\dx12mod\amd_fidelityfx_dx12.dll' OK sha256=E219...021ECB version=2.3.0.4555 bytes=39184 policy=enforce
[dx12-fsr] loaded <...>\amd_fidelityfx_dx12.dll (beside dx12_mc.dll)
[dx12-fsr] load path verified: ...
[ffx-trust] upscaler '<...>\dx12mod\amd_fidelityfx_upscaler_dx12.dll' OK sha256=AAD4...4CCACE version=4.1.2.4555 bytes=57664272 policy=enforce
[dx12-fsr] loaded <...>\amd_fidelityfx_upscaler_dx12.dll (beside dx12_mc.dll)
[dx12-fsr] ffx-api resolved: ...
[dx12-fsr] context created ...
```

Pass criteria: the five-DLL test above still passes, the `[ffx-trust] ... OK` lines are present
under `enforce`, startup proceeds past `configureSurface` into `[dx12-fsr] context created` and
frame/present progress, and the same run with `DX12_FFX_TRUST` unset (or `off`) is unchanged.
A control with a deliberately wrong version/hash should produce `[ffx-trust] ... FAIL ...` and
`FfxError::Trust`, not a load.

Direct manual variant if not using `run start` (acquire/release a client lease and use the
factory's PID-scoped launch; do not touch a user client):

```powershell
$env:DX12_FFX_TRUST = 'enforce'
python factory/cli.py lease acquire --kind client --owner lead --note "ffx-trust enforce startup proof"
python factory/cli.py client launch
python factory/cli.py client stop
python factory/cli.py lease release --kind client --id <LEASE-ID>
```

(That variant assumes the DLL has already been built/deployed to `DX12-26.4-factory`; the
`run start --tier smoke` path builds, deploys and checks it.)

## Missing evidence for the root cause

To establish *why* `dfaf8d6` hung, what is still missing is a user-mode stack dump of the hung
`javaw.exe` captured while it sits after `configureSurface` with `DX12_FFX_TRUST=enforce`:

```powershell
# while the enforce run is stuck (get PID from Get-Process javaw)
procdump -ma -h <javaw-pid> C:\temp\ffx-trust-hang.dmp
# then, with Microsoft symbols:
windbg -y srv*C:\symbols*https://msdl.microsoft.com/download/symbols -z C:\temp\ffx-trust-hang.dmp `
  -c ".ecxr; ~*kvn; !analyze -v; q"
```

The relevant thread stack is needed to see whether it is blocked in `ntdll!Ldrp*` /
`LoadLibraryEx*` / `version.dll` (loader lock) or elsewhere (e.g. a file-system filter). Without
that dump the version-resource API is a strong suspect, not a proven cause. If the new pure-file
gate still hangs under `enforce`, the stack should also be captured before suspecting the pin;
if the client passes, `enforce` can then be considered for a default flip in a follow-up.
