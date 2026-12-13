# FFX — AMD FidelityFX SDK 2.4 runtime and FSR4 upscaling (W5.1)

Status: **runtime + FSR4 context + synthetic dispatch delivered; in-game blit/present handoff
deferred to W5.2.** This document is the contract for `redstone-ffx`'s `api`/`loader`/`guarded`/
`upscale` modules and the FSR4 JNI wiring in `redstone-native`. It is the implementation record for
the first W5 milestone; the authoritative porting contract remains
`PORTING-MANIFEST-ffx.md` (sections 0-1, 7-14).

No Minecraft client was launched for this milestone. GPU evidence is the offscreen probe
`cargo test -p redstone-ffx --test fsr4_gpu -- --ignored` under a factory GPU lease on the
RX 9070 XT; the exact lines are in §7.

## 1. What is implemented

| Deliverable | State | Evidence |
|---|---|---|
| Data-driven loader for all five signed Redstone DLLs | **done** | `[dx12-fsr] dll probe *` lines for loader/upscaler/framegen/denoiser/radiancecache |
| Search order `DX12_*_DLL_DIR` → `dx12_mc.dll` dir → system path, absolute-path loads | **done** | `loader::tests::the_search_order_*`, `a_duplicate_env_*` |
| Deliberately leaked HMODULEs (no `FreeLibrary`) | **done** | `src/loader.rs` (`Module` has no `Drop`; `shutdown` keeps the runtime loaded) |
| FFX ABI bindings (`repr(C)`, layout-tested) | **done** | `api::tests::the_ffi_structs_match_the_sdk_c_layout` |
| `ffxQuery(GetVersions)` + provider version | **done** | probe: `available upscaler versions (3): 4.1.2[...], 3.1.6[...], 2.3.4[...]`; `provider='4.1.2'` |
| Clean `FfxError` for missing DLL/symbol/device; never crash | **done** | typed `FfxError`; runtime latches `available=0 reason=…` |
| SEH `ffx_dispatch_guarded` shim (`cc` TU) | **done** | `shim/ffx_guard.cpp`, linked into the cdylib; not an ABI export |
| FSR4 config + enable policy (`dx12Fsr4SetConfig`) | **done** | clamps 0-4; explicit Java push wins; env default is on |
| FSR4 context (`ensureContext` chain) | **done** | 1920x1080 probe context created in 76.0 ms on the RX 9070 XT |
| Honest availability/active/status (`dx12Fsr4IsAvailable/IsActive/GetFsr4Status`) | **done** | `active = enabled && context.is_some()`; no context → `false` |
| `fsr4Dispatch` descriptor port + SEH call | **done** | synthetic 857x482 → 1280x720 dispatch, readback 100% non-black, exact constant colour |
| Present-path dispatch (`dx12Fsr4Present`) | **deferred, honest `false`** | one-shot `[dx12-fsr] present path deferred: … reason=…` |
| Frame capture (depth + camera MV + jitter) | **deferred (W2 gap)** | probe supplies synthetic textures |
| Blit upscale-source handoff, output ring, `FfxDispatchGuard` | **deferred (W5.2)** | see §8 |
| FG / Ray Regeneration / NRC provider wiring | **deferred (later W5)** | loader knows their DLLs; entry points not bound |

## 2. Crate layout

`redstone-ffx` (`renderer/crates/ffx/`):

* `src/api.rs` — hand-written FFX 2.4 C ABI: headers, return codes, descriptor types/flags, the
  quality enum, `ffxApiGetResourceDX12` and the DXGI→FFX surface-format map. All structs are
  `#[repr(C)]` and pinned by size/offset tests.
* `src/loader.rs` — `DllSpec` table for the five signed binaries, candidate construction, Win32
  loading (`LoadLibraryW`/`GetProcAddress`/`GetModuleHandleExW`), `FfxLibrary` entry points,
  `GetVersions` and provider-version queries, `UpscaleContext` ownership.
* `src/guarded.rs` — the one SEH-guarded `ffxDispatch` call.
* `src/upscale.rs` — `Fsr4Config`, env/default policy, create flags, context state machine,
  dispatch descriptor construction, status text, reset latch, shutdown.
* `shim/ffx_guard.cpp` — the only C++ in the crate (`__try/__except`).
* `tests/fsr4_gpu.rs` — the lease-gated synthetic probe.

`redstone-native` owns one `redstone_ffx::upscale::Fsr4Runtime` in `Bridge` (not in `Session`, so
`dx12Fsr4SetConfig` works before a device and `dx12Fsr4IsActive` cannot create one). The JNI layer
only marshals booleans/strings and records the present-input and upscale-param pushes.

## 3. Loader contract

The five binaries are **never committed**. Each `DllSpec` has its own environment variable(s) and
file name(s), in this order:

| Key | Environment directory | File name(s) |
|---|---|---|
| `loader` | `DX12_FSR4_DLL_DIR`, `DX12_NRC_DLL_DIR`, `DX12_FG_DLL_DIR` | `amd_fidelityfx_dx12.dll`, `amd_fidelityfx_loader_dx12.dll` |
| `upscaler` | `DX12_FSR4_DLL_DIR` | `amd_fidelityfx_upscaler_dx12.dll` |
| `framegen` | `DX12_FG_DLL_DIR`, `DX12_FSR4_DLL_DIR` | `amd_fidelityfx_framegeneration_dx12.dll` |
| `denoiser` | `DX12_FSR4_DLL_DIR` | `amd_fidelityfx_denoiser_dx12.dll` |
| `radiancecache` | `DX12_NRC_DLL_DIR`, `DX12_FSR4_DLL_DIR` | `amd_fidelityfx_radiancecache_dx12.dll` |

For every file name the candidate list is: each environment directory, then the directory of the
module containing this code (`dx12_mc.dll`), then the bare file name on the system path. Env and
module-directory candidates are absolute paths, so a same-named DLL on `PATH` cannot win. A path
that appears twice (same env and module directory) is loaded once. The loader DLL and the upscaler
are the only modules loaded by the normal path; `probe_redstone_dlls()` is the explicit "all five"
gate used by the probe/offline harness, because preloading 37 MB of providers for a disabled
feature would repeat the oracle's mistake.

The loader preloads `amd_fidelityfx_upscaler_dx12.dll` from the same directory before
`ffxCreateContext`, pinning provider resolution to the signed binary we found. The loader DLL's
four required exports (`ffxCreateContext`, `ffxDestroyContext`, `ffxQuery`, `ffxDispatch`) are
resolved at load; `ffxConfigure` is optional and logged. HMODULEs are never freed: AMD's backend
keeps worker threads and unloading during shutdown has crashed the host
(`fsr4_upscale.cpp:1276-1277`).

`FfxError::DllNotFound` includes every candidate tried and the environment-variable hint, so a
deployment failure is one readable log line instead of an exception.

## 4. FFX ABI notes and hazards

* `FFX_API_ENTRY` is `__declspec(dllexport)` and there is no import library: every call is a
  `GetProcAddress` pointer. `FfxLibrary` stores the four required pointers; the raw dispatch
  pointer is crate-private and only reachable through `guarded::dispatch_guarded`.
* `ffxCreateContextDescUpscale`'s descriptor chain is **heap-owned by the context** until
  `ffxDestroyContext`. The oracle used stack descriptors; keeping them alive is a deliberate
  hardening permitted by the SDK's "pointers must remain live" contract.
* `ffxApiGetResourceDX12` is `static inline` and reimplemented in `api.rs`. It intentionally
  reproduces the buffer trap (`size = Width`, `stride = Height` = 1 for every legal D3D12 buffer);
  no FSR4 input is a buffer. The NRC port must introduce the stride-carrying `BufferContract`
  before binding buffers (`PORTING-MANIFEST-ffx.md` §7).
* **Device-pointer hazard:** `windows::Win32::…::ID3D12Device` is a transparent wrapper. Passing
  `device as *const ID3D12Device as *mut c_void` gives the address of the wrapper (an immediate
  access violation/hang in the loader); the provider needs `Interface::as_raw(device)`. The same
  rule applies to every COM interface field in an FFX descriptor. This was hit and fixed in this
  milestone; the first probe attempt hung in `ffxQuery(GetVersions)`.
* The upscaler provider version id is **not** the packed SDK version alone: the RX 9070 XT reports
  `id=0xf5a5ca1e01001002` for SDK 4.1.2. The low 32 bits are `FFX_UPSCALER_VERSION`
  (`0x01001002`); the high half is a provider hash. Log both name and id.
* `ffxApiGetSurfaceFormatDX12` maps `D32_FLOAT` to `R32_FLOAT` and `D24_UNORM_S8_UINT` to
  `R32_UINT`; depth inputs must still be a shader-readable 32-bit texture, not a DSV-only format.

## 5. FSR4 runtime

### 5.1 Enable policy (`fsr4EnabledByEnv`)

* `DX12_UPSCALER=fsr4…` or `DX12_FSR4=1` enables FSR4.
* With no override, FSR4 is **on by default** (the oracle's late-2026 policy); a missing DLL or an
  unsupported device degrades to the normal blit, not a crash.
* `dx12Fsr4SetConfig(enabled, quality)` makes Java authoritative in both directions; quality is
  clamped to `0..=4` and is display-only (FSR selects its mode from `renderSize/upscaleSize`).
  Sharpening stays off: the shipped config accepts `enableSharpening=false`, and the JNI surface
  has no sharpness field.

### 5.2 Context (`ensureContext`)

`ensure_context` mirrors `fsr4_upscale.cpp:614-705`:

* descriptor chain: `ffxCreateContextDescUpscale` → `ffxCreateContextDescUpscaleVersion`
  (`FFX_UPSCALER_VERSION`, 4.1.2) → `ffxCreateBackendDX12Desc(device)`;
* `maxRenderSize`/`maxUpscaleSize` are stored; dispatch may be smaller;
* one context per runtime; reuse when it covers the requested sizes and the create-flags equal;
* a larger size or a different colour-space flag set returns
  `FfxError::ContextRecreateRequired` **without recreating under an open command list**. The native
  session must `device.wait_idle`, call `shutdown()`, then dispatch again. This is the Rust
  equivalent of the oracle's `deviceWaitIdle`-before-recreate; the idle hook itself belongs to
  `redstone-gpu`, not this crate.
* the capability probe creates a conservative 1920x1080 context (the oracle did the same), so a
  normal 1280x720/1440p session reuses it; a 4K output needs the recreate path in W5.2.

Create flags (`chooseCreateFlags`): `AUTO_EXPOSURE | DEPTH_INVERTED` always; the RGBA8 world target
adds `NON_LINEAR_COLORSPACE`; floating-point colour or `DX12_FSR4_HDR=1` adds
`HIGH_DYNAMIC_RANGE`; `DX12_FSR4_DEBUG=1` adds `DEBUG_CHECKING`; `DX12_FSR4_FLAGS` overrides all.
The 26.4 world target is RGBA8, so `flags=0x128` is the shipped mode.

### 5.3 Dispatch descriptor

`UpscaleInputs` carries the command list, colour/depth/MV/output resources and the per-frame
parameters. `Fsr4Runtime::dispatch` fills the SDK descriptor field-for-field from
`fsr4Dispatch:904-945`:

| Field | Value |
|---|---|
| `color/depth/motionVectors` | `ffxApiGetResourceDX12(resource, COMPUTE_READ)` |
| `exposure/reactive/transparencyAndComposition` | null resources with `COMPUTE_READ` (auto-exposure is on) |
| `output` | `ffxApiGetResourceDX12(resource, UNORDERED_ACCESS)` |
| `jitterOffset` | `sign * jitter`, sign `-1` by default (`DX12_FSR4_JITTER_SIGN=1` flips it) |
| `motionVectorScale` | `(1, 1)` — the shared capture produces render-res pixel-space MVs |
| `renderSize`/`upscaleSize` | caller sizes, never the context maxima |
| `frameTimeDelta` | `16.667` ms (fixed 60 Hz approximation, exactly like the oracle) |
| `preExposure` | `1.0` |
| `reset` | caller pulse OR the runtime's reset latch (config change/first frame) |
| `cameraNear/Far/FovY` | caller capture values; non-finite/out-of-range values fall back to 0.05 / 1024.0 / 70° |
| `flags` | `0` (auto reactive/transparency masks are not supplied) |

The call goes through `guarded::dispatch_guarded`: `__try { ffxDispatch } __except` returns
`0xFFFFFFFF`, which becomes `FfxError::DispatchCrashed` and latches FSR4 off for the process. The
AMD backend leaves its root signature/descriptor heap/PSO bound on success **and** failure; this
milestone's dispatch is offscreen with its own command list, so no game draw state is exposed. The
in-game handoff must add `FfxDispatchGuard`/`rebindOwnDrawState` before recording the blit
(`PORTING-MANIFEST-ffx.md` §9).

### 5.4 Status and evidence

`status_text()` is the settings-page line and never claims a context:

* no probe yet: `FSR4: not initialised (no FidelityFX runtime probe yet)`
* missing DLL/symbol/provider: `FSR4: unavailable: <typed error>`
* context: `FSR4: ready provider='4.1.2' (id=0x…) maxUpscale=1920x1080 flags=0x128 enabled=1 active=1 frames=N`

`dx12Fsr4IsAvailable` creates the capability context (oracle semantics: available means "the
device can create an FSR4 context"); `dx12Fsr4IsActive` is `enabled && context.is_some()`.

## 6. SEH shim

Rust cannot express `__try/__except`; `shim/ffx_guard.cpp` is built by `cc` from `build.rs` and
linked as a static library. It exports exactly one C symbol, `ffx_dispatch_guarded`, called only by
`guarded.rs`. It is not an ABI export: the cdylib still exports **199** `Java_*` symbols
(`gen_abi.py --verify-dll`). The wrapper also runs the call under `catch_unwind` so a future
descriptor-builder panic cannot cross the FFX boundary.

## 7. GPU evidence (W5.1 probe)

Lease: factory GPU lease `66b94a2a62dd46fda958e4cb96bdde83`, owner `w5-fsr4`, on the AMD Radeon
RX 9070 XT (`vid=0x1002 did=0x7550`, RDNA4). Command (PowerShell, repo root):

```powershell
$env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
$env:DX12_LOG_VERBOSE = "1"
cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture
```

The probe loads all five DLLs, creates the FSR4 context, records a constant-colour/R32F-depth/
zero-MV 857x482 frame, dispatches through the SEH shim, copies the 1280x720 output to a READBACK
buffer, and reads it back. Mechanism lines (`dll-diag.log`; the probe's workspace is the test
binary's directory under `renderer/target/debug/build/redstone-ffx/<hash>/out/`):

```text
[dx12-fsr] gpu probe adapter="AMD Radeon RX 9070 XT" FL=D3D_FEATURE_LEVEL(49664) debug_layer=true dred=true
[dx12-fsr] dll probe loader=ok path='…\amd_fidelityfx_dx12.dll'
[dx12-fsr] dll probe upscaler=ok path='…\amd_fidelityfx_upscaler_dx12.dll'
[dx12-fsr] dll probe framegen=ok path='…\amd_fidelityfx_framegeneration_dx12.dll'
[dx12-fsr] dll probe denoiser=ok path='…\amd_fidelityfx_denoiser_dx12.dll'
[dx12-fsr] dll probe radiancecache=ok path='…\amd_fidelityfx_radiancecache_dx12.dll'
[dx12-fsr] ffx-api resolved: loader='…\amd_fidelityfx_dx12.dll' upscaler='…\amd_fidelityfx_upscaler_dx12.dll' exports=createContext/destroyContext/query/dispatch/configure
[dx12-fsr] available upscaler versions (3): 4.1.2[id=0xf5a5ca1e01001002], 3.1.6[id=0xf5a5ca1e00c01006], 2.3.4[id=0xf5a5ca1e00803004]
[dx12-fsr] creating context maxRender=1920x1080 maxUpscale=1920x1080 quality=Quality(1) flags=0x128 (auto-exposure|depth-inverted|non-linear)
[dx12-fsr] provider='4.1.2' id=0xf5a5ca1e01001002
[dx12-fsr] context created maxRender=1920x1080 maxUpscale=1920x1080 in 76.0 ms
[dx12-fsr] available=1 active=1 provider='4.1.2' id=0xf5a5ca1e01001002 maxRender=1920x1080 maxUpscale=1920x1080 flags=0x128
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 camera(near=0.050 far=1024.0 fov=70.00deg) provider='4.1.2' (50.66 ms, frames=1)
[dx12-fsr] synthetic dispatch ok: src=857x482 out=1280x720 reset=1 frames=1 first_dispatch_ms=50.66
[dx12-fsr] synthetic readback: coverage=100.0% center=[64, 128, 191, 64] corner=[64, 128, 191, 64] far=[64, 128, 191, 64] expected=[64, 128, 191] dSum=0 distinct=1 provider='4.1.2'
[dx12-fsr] device health: removed_reason=0x00000000 debug_layer=true dred=true
[dx12-fsr] validation: debug_layer=1 error_lines=0 sink='…\dll-diag-validation.log'
[dx12-fsr] gpu probe PASS: 857x482->1280x720 provider='4.1.2'
```

`cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture` → **1 passed**. Validation
sink: `corruption=0 error=0 warning=0` for the probe session; device removal reason 0. The first
dispatch is 50.7 ms (ML model/PSO warm-up); the context create is 76.0 ms. (The first, failed probe
attempt is what exposed the `ID3D12Device` wrapper-pointer hazard; it is not counted as evidence.)

## 8. Implemented vs deferred, and the exact W2 gaps

Deferred in this milestone, with the blocker:

1. **Rust frame capture**: the 98-float camera block, R32F depth copy and R16G16F motion-vector
   compute pass live in the frozen `ngx_dlss_render.*` and have no Rust port yet. The synthetic
   probe supplies its own textures; the in-game present path cannot claim `depth=REAL mv=REAL`
   until `redstone-rt::frame_capture` (manifest §5) lands.
2. **Blit upscale-source handoff**: `dx12Fsr4Present` returns `false` (Java keeps the normal
   present path). Wiring it needs: the 3-slot output ring, the 98-byte capture, transitions,
   the `gFsrBlitPathSuccesses` latch, `FfxDispatchGuard`/`rebindOwnDrawState` in `redstone-gpu`,
   and the HUD-after-upscale composite.
3. **Output ring / resource ownership**: `Fsr4Runtime::dispatch` takes caller-owned resources.
   The native handoff must own three display-resolution outputs per command-list slot and wait for
   idle before recreating them.
4. **Context recreate under idle**: `ensure_context` returns `ContextRecreateRequired` when a
   larger context or different flags are needed; the native layer must `device.wait_idle` then
   `shutdown()`/retry. This milestone's probe fits the 1920x1080 probe context, so the branch is
   unit-tested only through its error type.
5. **`FfxDispatchGuard`**: no `redstone-gpu` rebind wrapper exists yet; the offscreen probe cannot
   corrupt the game's draw state because it uses its own list, but the in-game dispatch must not
   ship without the guard.
6. **Present inputs**: `dx12Fsr4SetPresentInputs` records the handles/size (and logs on change)
   but does not validate them against the generation-checked registry; the handoff will resolve
   them exactly once per change.
7. **Upscale params/CAS**: `dx12SetUpscaleParams` records mode/sharpness (clamped) and logs, but
   the bilinear scaled blit remains the active path; no CAS or FSR4 sharpening is claimed.
8. **FG / RR / NRC**: the loader is data-driven for their DLLs and the probe loads all five, but
   their entry points/contexts/dispatches are not wired. `dx12AmdFg*`/`dx12Nrc*`/`dx12RtDenoise*`
   remain ABI v1 stubs.
9. **4K**: the capability context is 1920x1080; a 4K output takes the recreate path (gap 4).

The GPU probe itself creates a device/queue through `redstone-gpu` (dev-dependency only); the
production runtime does not depend on `redstone-gpu` and takes `&ID3D12Device`.

## 9. Next W5 step

Dependency order unchanged (`PORTING-MANIFEST-ffx.md` §11-§12):

1. extract `redstone-rt::frame_capture` (98-float block, depth/MV compute, motion policy) and keep
   the JNI aliases;
2. wire the FSR4 blit/present handoff (output ring + `FfxDispatchGuard` + latch + HUD-after-composite)
   and the context-recreate-under-idle path;
3. only then start Frame Generation (it consumes FSR4 output as its input colour).

The next milestone's gate is the manifest §11 FSR4 line:
`[dx12-fsr] blit-path dispatch ok … src=WxH out=WxH`, exactly one dispatch per frame, real captured
depth+camera MVs, and output size equal to the surface size.

## 10. Verification commands

From `renderer/` unless noted:

```text
cargo fmt --all -- --check
cargo test -p redstone-ffx --lib                    # 19 tests
cargo test -p redstone-native                        # 51 passed, 5 GPU-ignored
cargo test --workspace                               # all pass (GPU tests ignored)
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace
powershell -NoProfile -ExecutionPolicy Bypass -File ..\scripts\build-renderer.ps1
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
```

The probe test is `#[ignore]` so `cargo test --workspace` never touches the GPU; run it only with
the GPU lease and `DX12_FSR4_DLL_DIR` set.
