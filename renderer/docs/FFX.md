# FFX — AMD FidelityFX SDK 2.4 runtime, shared capture and FSR4 (W5.2)

Status: **runtime + frame capture + FSR4 blit/present handoff delivered; in-game client run pending
the lead's acceptance launch.** This document is the contract for `redstone-ffx`'s
`api`/`loader`/`guarded`/`capture`/`upscale` modules and the FSR4 JNI wiring in
`redstone-native`. The authoritative porting contract remains `PORTING-MANIFEST-ffx.md`
(sections 0-1, 5, 7-14).

No Minecraft client was launched for this milestone. GPU evidence is the offscreen probe
`cargo test -p redstone-ffx --test fsr4_gpu -- --ignored` (capture + FSR4) and
`capture_gpu.rs` (depth/MV readback), under a factory GPU lease on the RX 9070 XT; the exact lines
are in §7. The remaining in-game gap is **verification**, not missing code.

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
| FSR4 context (`ensureContext` chain) | **done** | 1920x1080 probe context created in 74.0 ms on the RX 9070 XT |
| Honest availability/active/status (`dx12Fsr4IsAvailable/IsActive/GetFsr4Status`) | **done** | `active = enabled && context.is_some()`; no context → `false` |
| `fsr4Dispatch` descriptor port + SEH call | **done** | synthetic 857x482 → 1280x720 dispatch, readback 100% non-black, exact constant colour |
| Shared frame capture: 98-float block, R32F depth copy, R16G16F camera MVs, depth-only fallback | **done** | `capture_gpu` probe: depth 413074/413074 non-zero, MVs finite and non-zero; `fsr4_gpu` capture line |
| JNI aliases `dx12DlssBeginFrame/CaptureFrame/Reset` | **done** | capture runs on Java's `DlssFrameCapture` 98-float block |
| FSR4 blit-path dispatch + 3-slot output ring + exactly-one-per-frame latch | **done** | `[dx12-fsr] blit-path dispatch ok #N` code path; §5.5 |
| Present fallback (`dx12Fsr4Present`) | **done (fallback)** | skips with the oracle latch when the blit path owns FSR4; otherwise acquires + dispatches |
| `rebindOwnDrawState` after each provider dispatch | **done** | `ForeignDispatch` guard drop invalidates the W2 draw state (no gpu edit needed) |
| Context recreate under device idle | **done (code)** | `ContextRecreateRequired` → `wait_idle` + `shutdown` + retry; not exercised above 1920x1080 |
| HUD-after-upscale ordering | **done** | output copy/blit, then `compose_hud_overlay(..., "fsr4")`; present fallback does not composite |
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
* `src/capture.rs` — the 98-float camera contract, R32F depth copy + R16G16F MV compute pass
  (build-time DXC `cs_6_0`), three slot resources, prev/cur matrix handling and the depth-only
  fallback. The JNI names stay `dx12Dlss*` for ABI v1, but the module is AMD-neutral.
* `src/upscale.rs` — `Fsr4Config`, env/default policy, create flags, context state machine,
  dispatch descriptor construction, status text, reset latch, shutdown.
* `shaders/mv_cs.hlsl` — the only shader in the crate; ported from the frozen `kMvShader`.
* `shim/ffx_guard.cpp` — the only C++ in the crate (`__try/__except`).
* `tests/capture_gpu.rs` / `tests/fsr4_gpu.rs` — lease-gated capture and capture+FSR4 probes.

`redstone-native` owns one `redstone_ffx::upscale::Fsr4Runtime` in `Bridge` (not in `Session`, so
`dx12Fsr4SetConfig` works before a device and `dx12Fsr4IsActive` cannot create one). The JNI layer
only marshals booleans/strings, reads the 98-float array, records the present-input/upscale-param
pushes, and owns the output ring + blit/present latches in `Session`/`Bridge`.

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
AMD backend leaves its root signature/descriptor heap/PSO bound on success **and** failure. In the
in-game path the native bridge wraps the dispatch in `redstone_gpu::cmd::ForeignDispatch`; its
`Drop` calls `DrawState::invalidate()`, the same rebind the oracle's `rebindOwnDrawState` did, so
the next recorded HUD copy/blit cannot inherit the provider's state. No `redstone-gpu` source change
was needed (the guard is already public).

### 5.4 Status and evidence

`status_text()` is the settings-page line and never claims a context:

* no probe yet: `FSR4: not initialised (no FidelityFX runtime probe yet)`
* missing DLL/symbol/provider: `FSR4: unavailable: <typed error>`
* context: `FSR4: ready provider='4.1.2' (id=0x…) maxUpscale=1920x1080 flags=0x128 enabled=1 active=1 frames=N`

`dx12Fsr4IsAvailable` creates the capability context (oracle semantics: available means "the
device can create an FSR4 context"); `dx12Fsr4IsActive` is `enabled && context.is_some()`.

### 5.5 Shared capture and the blit/present handoff

**Capture (`capture.rs`).** `dx12DlssBeginFrame` increments a frame id and clears the per-frame
capture; `dx12DlssCaptureFrame` reads Java's 98-float block, validates it (finite, near/far/FOV
positive), and records one 8x8 compute dispatch into the caller's open command list:

* `inDepth` (R32F SRV) → `outDepth` (R32F UAV) + `outMv` (R16G16F UAV);
* root constants: `curVP`, `invVPJittered`, `prevVP`, `renderSize` (52 DWORDs);
* first frame / reset uses `prev = cur` and emits exactly zero MVs; a synthetic depth-only frame
  never advances the previous matrix;
* capture textures are per command-list slot (3), created with `ALLOW_UNORDERED_ACCESS`; the game
  depth is restored to `COMMON` after the pass; a resize waits for device idle before recreating;
* if `dxc.exe` was absent at build time the artifact is empty and capture reports
  `CaptureError::ShaderUnavailable`; FSR4 then falls back to the bilinear path (documented, not a
  crash).

**Blit path (primary).** `dx12BlitSurface` first tries `fsr4_blit_path` when `dx12Fsr4IsActive`:
it looks up this frame's capture by **frame id** and only uses the blit's current slot as a hint.
If the shared list closed between `renderLevel` TAIL and the blit (a W2 submit rotates the ring),
the capture is still found in the recorded slot; this is the fix for the in-game
`mv=SYNTHETIC`/`capture missing` symptom. `dlss_capture_frame` also reopens a closed shared list
before recording, and every early return is logged once with the exact frame/slot/reason. If no
capture exists for the frame, the depth-only fallback from `dx12Fsr4SetPresentInputs`' depth hint
is used and logged once as such. The path then ensures the 1920x1080 capability context (recreating under
`device.wait_idle` when needed), ensures the 3-slot display output ring, records
`COMMON→NON_PIXEL` on colour, `COMMON→UAV` on output, dispatches through the SEH shim, restores
`UAV→COMMON`/`NON_PIXEL→COMMON`, then copies (same format/size) or full-screen-samples the output
into the back buffer. The HUD overlay is composited **after** that step (`"fsr4"` world path). Only
then does `gFsrBlitPathSuccesses` increment and `last_dispatch_frame` latch, so a second blit in the
same frame cannot dispatch twice. Any failure falls through to the existing bilinear path **without**
committing the latch.

**Present fallback.** Java 26.4 skips `dx12Fsr4Present` when the blit path already owns FSR4
(`dx12Fsr4IsActive`), so the normal case is the oracle's one-shot
`present-path skipped: already upscaled by blit path this process`. For a frame without
`dx12BlitSurface`, `dx12Fsr4Present` acquires the back buffer (lazy acquire), uses the same
capture/output-ring/dispatch/copy code with `compose_hud=false`, and returns `true` only after the
copy; every failure returns `false` so Java keeps the normal present path. `dx12DlssReset` clears
capture history and the FSR4 reset latch.

**W5.2 follow-up (in-game `mv=SYNTHETIC`).** The frozen Java calls `captureWorldDepth()` at
`renderLevel` TAIL (`GameRendererShaderPackMixin`), after `LevelRenderer.render` and after the W2
render pass can have closed/submitted the shared command list. The first native handoff returned
on `is_open() == false` before recording, and the blit could also see a different command-ring slot
(submits rotate the slot). Both are native-only gaps: `dlss_capture_frame` now reopens the shared
list (`CommandContext::begin` is idempotent), and `fsr4_blit_path` resolves the capture by frame id
regardless of the recorded slot. The native probe reproduces exactly this order — closed list,
capture stored in slot 1, blit in slot 2 — and reports `inputs=depth=REAL mv=REAL`.

The 19:20 client log that exposed the symptom contained **no** `[dx12-capture] called` or
`first frame ok` lines at all, only the `WARNING synthesised zero MV` emitted by the blit's
depth-only fallback. The instrumentation added here now emits `[dx12-capture] begin active=…` on
the first call and every active toggle, plus one `called frame/slot/open` line per capture entry.
If the next run shows `begin active=true` but no `called`, Java's `captureWorldDepth()` returned
before JNI (`frameActive`/`matricesReady`/shared encoder/surface/depth/camera); that is a Java-side
contract, not a native early return.

## 6. SEH shim

Rust cannot express `__try/__except`; `shim/ffx_guard.cpp` is built by `cc` from `build.rs` and
linked as a static library. It exports exactly one C symbol, `ffx_dispatch_guarded`, called only by
`guarded.rs`. It is not an ABI export: the cdylib still exports **199** `Java_*` symbols
(`gen_abi.py --verify-dll`). The wrapper also runs the call under `catch_unwind` so a future
descriptor-builder panic cannot cross the FFX boundary.

## 7. GPU evidence (W5.2 capture + FSR4 probe)

Lease: factory GPU lease `23a1735180eb416591b0d17bcd43b48f`, owner `w5-capture`, on the AMD Radeon
RX 9070 XT (`vid=0x1002 did=0x7550`, RDNA4). Command (PowerShell, repo root):

```powershell
$env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
$env:DX12_LOG_VERBOSE = "1"
cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture
```

The probe loads all five DLLs, creates the FSR4 context, records a constant-colour/R32F-depth/
**98-float camera block and the shared capture pass** at 857x482, dispatches FSR4 through the SEH
shim using the captured R32F depth + R16G16F MVs, copies the 1280x720 output to a READBACK buffer,
and reads it back. Mechanism lines (`dll-diag.log`; the probe's workspace is the test binary's
directory under `renderer/target/debug/build/redstone-ffx/<hash>/out/`):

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
[dx12-fsr] context created maxRender=1920x1080 maxUpscale=1920x1080 in 74.0 ms
[dx12-fsr] available=1 active=1 provider='4.1.2' id=0xf5a5ca1e01001002 maxRender=1920x1080 maxUpscale=1920x1080 flags=0x128
[dx12-capture] MV compute pipeline ready: shader=mv_cs DXIL=5084 B rootSig=b0/t0/u0,u1 constants=52D groups=8x8 slots=3
[dx12-capture] synthetic frame ok: depth=REAL mv=REAL slot=0 render=857x482 out=1280x720 slot=0 frame=1
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 camera(near=0.050 far=1024.0 fov=70.00deg) provider='4.1.2' (1258.32 ms, frames=1)
[dx12-fsr] synthetic dispatch ok: src=857x482 out=1280x720 reset=1 frames=1 first_dispatch_ms=1258.32
[dx12-fsr] synthetic readback: coverage=100.0% center=[64, 128, 191, 64] corner=[64, 128, 191, 64] far=[64, 128, 191, 64] expected=[64, 128, 191] dSum=0 distinct=1 provider='4.1.2'
[dx12-fsr] device health: removed_reason=0x00000000 debug_layer=true dred=true
[dx12-fsr] validation: debug_layer=1 error_lines=0 sink='…\dll-diag-validation.log'
[dx12-fsr] gpu probe PASS: 857x482->1280x720 provider='4.1.2'
```

`cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture` → **1 passed**; validation
sink `corruption=0 error=0 warning=0` for the probe session, device removal reason 0. The first
dispatch is ~1.26 s because the debug-layer run compiles the FSR4 ML pipeline; later dispatches are
~50 ms. The context create is 74.0 ms.

The standalone capture probe (`cargo test -p redstone-ffx --test capture_gpu -- --ignored`) proves
the MV pass with two different camera matrices:

```text
[dx12-capture] readback depth_nonzero=413074/413074 depth_bad=0 mv_nonzero=413074/413074 mv_bad=0 sample_mv=(0.000,48.094)
[dx12-capture] probe PASS: depth_nonzero=413074 mv_nonzero=413074 removed_reason=0x00000000
```

Both probes are validation-clean (`corruption=0 error=0 warning=0`); the capture-only probe's
ClearUAV sets up its CPU handle in a non-shader-visible heap, matching the debug-layer rule.

The **native blit path itself** is covered by an ignored `redstone-native` test (hidden window +
real swapchain, `the_native_blit_path_upscales_a_synthetic_frame`):

```text
[dx12-capture] begin active=true frame=1 notRendering=false
[dx12-capture] called frame=1 slot=0 ctx=0x… surface=0x… depth=0x… open=false
[dx12-capture] opened the closed shared list for capture (renderLevel TAIL ran after the render pass closed)
[dx12-capture] first frame ok: depth=REAL mv=REAL slot=1 stored=Some((1, 1)) out=1280x720
[dx12-capture] blit found the frame's capture in slot=1 (requested slot=2)
[dx12-fsr] output ring ready: 3x 1280x720 fmt=6 (allocated after device idle)
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 ...
[dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=1 reset=1 (50.64 ms)
[dx12-fsr] native blit probe center=[64, 128, 191, 64] (3x3 RGBA)
```

The probe deliberately submits the clears (closing the list) before capture, then submits the
capture and begins a new list for the blit (slots 0 → 1 → 2). `dlss_capture_frame` reopens the
closed list, and the blit finds the capture by frame id across slots; the FSR dispatch is
`depth=REAL mv=REAL`.
Validation for that probe session: `corruption=0 error=0` (the warnings are the process-exit
live-object inventory; ABI v1 has no destroy-device export). This exercises the real
`dx12BlitSurface` → capture → FSR4 → output ring → back-buffer copy → HUD slot, not just the
library-level dispatch.

## 8. Implemented vs deferred, and the exact W2 gaps

Deferred in this milestone, with the blocker:

1. **In-game acceptance**: the native blit path is offscreen-verified with a real swapchain and
   validation-clean, but no Minecraft client was launched in this task. The acceptance gate is the
   lead's factory-client run (§9) showing `[dx12-fsr] blit-path dispatch ok #…` and no double
   dispatch.
2. **Crate placement deviation**: manifest §5 names `redstone-rt::frame_capture`; this task's write
   scope put `capture.rs` in `redstone-ffx` instead. The six JNI aliases are kept and the module is
   neutral, so moving it into `redstone-rt` in W6 is a mechanical move, not a rewrite.
3. **Build-time DXC dependency**: the MV shader is compiled by `dxc.exe` from `ffx/build.rs`. Without
   DXC the artifact is empty, `CaptureError::ShaderUnavailable` is reported once, and FSR4 falls back
   to the bilinear path; the build still succeeds.
4. **Present fallback breadth**: it reuses the caller's open encoder (Java's shared encoder) and
   does **not** create a dedicated encoder like the oracle; a present-only frame with no open list
   returns `false` and uses the normal present. It also does not composite `hud_native` (the blit
   path owns that ordering); a no-blit frame with `hud_native=1` keeps the GUI in the main target
   fallback rather than the native overlay.
5. **Motion policy**: the frozen `rt_motion_policy` (max/p99 camera-motion reset, graduated relax,
   per-stage reset pulses) is not ported. FSR4 resets on config change, first frame, `dx12DlssReset`
   (level/size/camera jump from Java) and synthetic-MV frames; the motion-metric path is deferred.
6. **Unused capture API**: `dx12DlssSetExternalCapture`, motion snapshot/reset-pixel exports remain
   ABI-v1 stubs; FSR4 does not need them.
7. **Upscale params/CAS**: `dx12SetUpscaleParams` records mode/sharpness (clamped) and logs; the CAS
   pass and FSR4 sharpening are not wired.
8. **FG / RR / NRC**: the loader is data-driven for their DLLs and the probe loads all five, but
   their entry points/contexts/dispatches are not wired. `dx12AmdFg*`/`dx12Nrc*`/`dx12RtDenoise*`
   remain ABI v1 stubs.
9. **Recreate/resize paths**: context recreate (1920x1080 → 4K) and output-ring resize are
   implemented with `device.wait_idle`, but the probe uses 1280x720 so they are not exercised.
10. **HDR**: the output ring uses the colour-target format and a same-format copy or the scaled blit
    handles a format mismatch; HDR10 (R10G10B10A2 + PQ) was not measured in this task.
11. **Java-side capture gate**: if the next client run logs `[dx12-capture] begin active=true` but
    never `called`, `DlssFrameCapture.captureWorldDepth()` returned before JNI
    (`frameActive`/`matricesReady`/shared encoder/surface/depth/camera). Fixing that requires a
    Java-side log or changing the call order; it is outside this task's write scope.

`ForeignDispatch` (public `redstone-gpu` API) supplies the rebind guard; no `redstone-gpu` source
change was needed. The production runtime depends on `redstone-gpu` for `Texture`/`Device`/guard;
the GPU probes use the same path.

## 9. Next W5 step

1. **In-game acceptance (lead)**: run the factory client at `render_scale=67` with this DLL and
   verify `[dx12-fsr] blit-path dispatch ok #1: src=WxH out=WxH inputs=depth=REAL mv=REAL`,
   exactly one dispatch per frame, HUD above the world, validation/DRED clean, no `DEVICE_HUNG`.
2. **Motion policy + capture placement (W6)**: port `rt_motion_policy` and decide whether to move
   `capture.rs` into `redstone-rt` as the manifest names it.
3. **Frame Generation**: only after the FSR4 blit gate is green (FG consumes FSR4 output as input
   colour). Then RR/NRC.

Exact factory-client command for the lead (repo root, client lease + hold first, then copy the
new DLL and set the render scale):

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.2 FSR4 blit at render_scale=67" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native)=' }
$lines += 'render_scale=67', 'hud_native=1'
Set-Content -Path $cfg -Value $lines
python factory/cli.py client launch --instance DX12-26.4-factory --json
```

The acceptance gate is the manifest §11 FSR4 line:
`[dx12-fsr] blit-path dispatch ok … src=WxH out=WxH`, exactly one dispatch per frame, real captured
depth+camera MVs, output size equal to the surface size, and validation/DRED clean.

## 10. Verification commands

From `renderer/` unless noted:

```text
cargo fmt --all -- --check
cargo test -p redstone-ffx --lib                    # 24 tests
cargo test -p redstone-native                        # 51 passed, 6 GPU-ignored
cargo test --workspace                               # all pass (GPU tests ignored)
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace
cargo test -p redstone-ffx --test capture_gpu -- --ignored --nocapture   # GPU lease
cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture      # GPU lease + DLL dir
powershell -NoProfile -ExecutionPolicy Bypass -File ..\scripts\build-renderer.ps1
python tools/abi/gen_abi.py --verify-dll out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
```

The probe test is `#[ignore]` so `cargo test --workspace` never touches the GPU; run it only with
the GPU lease and `DX12_FSR4_DLL_DIR` set.
