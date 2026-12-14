# FFX — AMD FidelityFX SDK 2.4 runtime, shared capture, FSR4, Frame Generation, Ray Regeneration and Radiance Caching (W5)

Status: **runtime + frame capture + FSR4 blit/present handoff + the FG provider/swapchain/context
foundation delivered; Ray Regeneration (W5.4) has its provider, context, honest status and a
synthetic prepare/dispatch/readback probe, with the live G-buffer path deferred; Radiance Caching
(W5.5) has its provider, worker-thread context prewarm, the 44/12/4 buffer contract and honest JNI
wiring, and (W5.7) the **live A–D frame path** — seven build-time `cs_6_5` kernels recorded in the
frozen order against the caller's depth/predTex/giTex and the chunk TLAS — with a synthetic GPU
probe that passes end to end. W5.8 adds the **HDR10 PQ present** (`psoHdr`/`psoHdrSharpen`/
`psoHdrHud` equivalents), the **CAS sharpening stage** used by `dx12SetUpscaleParams`, and the wired
`dx12SetHdrConfig`/`dx12GetHdrStatus` ABI (§8.8). In-game client run pending the lead's acceptance
launch and the FG live-surface handoff (§9.2); the exact NRC acceptance command is §12.** This document is the
contract for `redstone-ffx`'s
`api`/`loader`/`guarded`/`capture`/`upscale`/`framegen`/`rayregen`/`contract`/`radiance_cache`
modules and the FSR4/FG/RR/NRC JNI wiring in `redstone-native`. The authoritative porting contract
remains `PORTING-MANIFEST-ffx.md` (sections 0-3, 5, 7-14).

No Minecraft client was launched for this milestone. GPU evidence is the offscreen probe
`cargo test -p redstone-ffx --test fsr4_gpu -- --ignored` (capture + FSR4) and
`capture_gpu.rs` (depth/MV readback) plus, for W5.3, `framegen_gpu.rs` (ForHwnd FI swapchain +
FG context + `PrepareV2` + presents), under a factory GPU lease on the RX 9070 XT; the exact lines
are in §8. W5.4/RR adds a synthetic provider probe (`rayregen_gpu.rs`, §8.4); W5.5/NRC adds the
provider+contract probe (`radiance_cache_gpu.rs`, §8.5) and W5.7 the **live A–D probe**
(`radiance_cache_live_gpu.rs`, §8.7). W5.8's HDR10/CAS evidence is the three ignored
`redstone-native` GPU probes (§8.8), not an FFX provider. The remaining in-game gap is
**verification and the live-surface handoff** (plus HDR10 FG), not the provider binding.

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
| FG provider load + effect/provider versions (`dx12SetAmdFg*`, status) | **done** | `[dx12-fg] available framegeneration versions (2): 4.0.2[...], 3.1.6[...]`; `[dx12-ffx] ffx-api resolved … framegen='…'` |
| FG ForHwnd-first FrameInterpolation swapchain + FG context | **done** | `FI swapchain created … buffers=4 fmt=28 effect=FLIP_DISCARD`; `context created … provider='4.0.2'` |
| Live surface adoption of the FFX FI swapchain (release-first, resize, teardown) | **done (offscreen)** | `surface adopted external FI swapchain … tier=AMD-FG-EXTERNAL`; live resize detaches/reattaches; teardown drains `WaitForPresents` |
| FG `Configure` + `PrepareV2` per rendered frame at the blit tail | **done** | `prepare #1 … depth=REAL mv=REAL … -> OK`; `prepareOk == rendered`, `prepareFail=0` |
| FG interpolation callback / frame uplift | **done (offscreen)** | `interpolation dispatch #1 … -> OK`; `rendered=9 generated=9 presented=18` (2.00×), no fake `generated` |
| FG clean fallback when FI creation fails | **done** | release → failed attach → `restore_created_swapchain` → normal present (dedicated probe) |
| FG HUD present-callback + shadow-ring draw | **done** (SDR + HDR10 PQ) | decision layer `framegen::hud`; callback copy/HUD draw live; `HudHdr` PQ variant + PQ arming self-test (§9.2) |
| Ray Regeneration provider + descriptor contract (`api`/`loader`/`rayregen`) | **done** | denoiser version line, provider id `0x7456000100402001`, context created in ~37 ms, 16 synthetic dispatches (§8.4) |
| RR JNI `dx12RtDenoiseConfigure` / `Status` / `SmokeTest` | **done (honest)** | config/status never create a device or claim a context; the smoke test runs the synthetic probe on the session device and releases its context |
| RR live route (G-buffer guides + prepare/resolve CS) | **deferred (next step)** | needs the shared G-buffer textures and the `rt_gbuffer`/capture ABI accessors; the synthetic probe synthesises the guides and reports the gap (§9.3) |
| NRC source pin + **seven build-time `cs_6_5` artifacts** (W5.7) | **done** | pinned `renderer/crates/shaders/hlsl/nrc_gi.hlsl` = frozen SHA-256 `ba30a880…`; one `-T cs_6_5 -E <entry>` artifact per kernel, sizes 4,408 / 9,976 / 13,488 / 7,836 / 4,944 / 9,348 / 13,620 B (oracle 4,396 / 9,852 / 13,356 / 7,828 / 4,932 / 9,292 / 13,212); `find_shader_entry` lookup + catalog tests (§8.7) |
| Radiance Caching provider + loader side by side (W5.5) | **done** | `radiance-cache module preloaded …` / `ffx-api resolved`; `ffxQuery(GetVersions)`: `0.9.0[id=0xaad1a2ce00009000]` |
| NRC context on a worker thread, heap-owned descriptors, `FFX_RADIANCECACHE_VERSION`, no WMMA force | **done** | `ffxCreateContext -> OK … in 17961.7 ms … version=0x00009000 … flags=0x0 (no WMMA force)` (§8.5) |
| 44/12/4 `BufferContract` (explicit stride, `Height == 1` handling, read-back + D3D12 `Width` assertion, typed rejection) | **done** | 5 x `[dx12-nrc] nrc: buffer … dx12_default_stride=1 (desc.Height) -> OK`; `contract::tests` + compile-fail doctest |
| NRC synthetic inference dispatch through the SEH guard | **done** | `predictionOutputs` written 49,152/49,152 words (old stride-1 law 4,098), diff=0, guard dirty=0, finite=49,152, counters `[16384,0]`, validation 0, DRED 0 (§8.5) |
| NRC JNI `Configure` / `Prewarm` / `Ensure` / `Status` / `Shutdown` / `Frame` / `Diag` | **done** | config/status never create a device; prewarm/ensure need the session device; `dx12NrcFrame` resolves the four Java textures + TLAS + 86-float camera block and records the A–D chain; `dx12NrcDiag` returns the frozen 33-float array (§9.4) |
| NRC live A–D frame path (`clear → emit → trace → provider → metric → copy → calib → modulate`) | **done (GPU-proven)** | `radiance_cache_live_gpu`: counters `16704/2048` (= 14,400 grid + 256 hold-out + 2,048 training), canary `0x00C0FFEE`, grid echo 14,400, prediction maxRGB 0.03998 / composite maxRGB 0.03323, 0 non-finite, DRED 0, validation 0 (§8.7) |
| NRC in-world `rt_nrc=1` acceptance | **pending (lead run; this task launched no client)** | exact factory command + gates in §12 |
| HDR10 present: `psoHdr`/`psoHdrSharpen`/`psoHdrHud` equivalents (sRGB→Rec.2020 PQ at the paper white, HUD de-/re-premultiply) | **done (W5.8)** | `[dx12-blit] present mode: hdr=1 …`; PQ probe codes `[0, 0.30303, 0.42815, 0.51320, 0.58065]` for SDR `[0,.25,.5,.75,1]` (ST 2084 reference ±4/1023); HUD composite `[0.2346, 0.2864, 0.1740]` vs analytic `[0.2341, 0.2860, 0.1737]`; §8.8 |
| FSR4 output → HDR10 PQ (sampled draw, never the SDR copy) | **done (W5.8)** | provider SDR `[64,128,191]` → PQ `[0.37830, 0.42424, 0.50635]` (expected `[0.37844, 0.42431, 0.50681]`); §8.8 |
| CAS sharpening via `dx12SetUpscaleParams` (SDR + HDR, non-upscaler path only) | **done (W5.8)** | edge energy `53.29 → 91.30` (SDR, 1.713×) and `22.49 → 41.22` (HDR PQ, 1.833×); validation 0; §8.8 |
| `dx12SetHdrConfig` / `dx12GetHdrStatus` wired (env override, paper-white clamp, effective format in status) | **done (W5.8)** | `[dx12-hdr] config: mode=2 (force) paperWhite=203 nits`; status `HDR: mode=2 ACTIVE \| panel peak=465 nits … \| fmt=24 hdr=1`; §8.8 |

## 2. Crate layout

`redstone-ffx` (`renderer/crates/ffx/`):

* `src/api.rs` — hand-written FFX 2.4 C ABI: headers, return codes, descriptor types/flags, the
  quality enum, `ffxApiGetResourceDX12` and the DXGI→FFX surface-format map. All structs are
  `#[repr(C)]` and pinned by size/offset tests.
* `src/loader.rs` — `DllSpec` table for the five signed binaries, candidate construction, Win32
  loading (`LoadLibraryExW` with DLL-dir + System32 dependency search, loaded-path confirmation,
  `GetProcAddress`/`GetModuleHandleExW`), `FfxLibrary` entry points, `GetVersions` and
  provider-version queries, `UpscaleContext` ownership.
* `src/guarded.rs` — the one SEH boundary shared by every `ffxDispatch` **and** every
  `ffxCreateContext` (upscaler, FG, RR, NRC).
* `src/capture.rs` — the 98-float camera contract, R32F depth copy + R16G16F MV compute pass
  (build-time DXC `cs_6_0`), three slot resources, prev/cur matrix handling and the depth-only
  fallback. The JNI names stay `dx12Dlss*` for ABI v1, but the module is AMD-neutral.
* `src/upscale.rs` — `Fsr4Config`, env/default policy, create flags, context state machine,
  dispatch descriptor construction, status text, reset latch, shutdown.
* `src/framegen.rs` — `FramegenConfig` (config latch + `DX12_AMD_FG`/`DX12_FG_INTERP_GATE_PX`
  overrides), the provider/effect version probe, the ForHwnd-first FrameInterpolation swapchain
  and FG context (`amd_fg.cpp:1586-1934`), the per-frame `Configure` + `PrepareV2` descriptor
  (`:2048-2417`), honest counters/status, and the `hud` decision scaffolding.
* `src/rayregen.rs` — `RtDenoiseSignal`/`RtDenoiseConfig`/`RtDenoiseCamera`, the denoiser context
  state machine (`fsr_ray_regeneration.cpp:529-631`), the `ffxDispatchDescDenoiser` chain through
  the SEH guard (`:1972-2125`), the depth-guide AV guard, honest status text, and the synthetic
  prepare/dispatch/readback probe (`:3337-3877`, synthesised guides — see §8.4/§9.3).
* `src/contract.rs` — the documented FFX **buffer** contract (`BufferContract`,
  `ProviderBuffer`): the Radiance Caching 44 B / 12 B / 2 x u32 record layouts, `Height == 1`
  handling, the stride/size rewrite + read-back assertion, the D3D12 `Width` check, typed
  `ContractError`s and the compile-fail doctest that forbids building an FFX buffer without a
  contract. Tried and failed twice before: this is the stride-1 trap (§4).
* `src/radiance_cache.rs` — NRC 0.9.0: the `NrcConfig` port of `NrcGiConfig` (defaults + clamps),
  grid/capacity planning (`plan_grid`/`plan_capacity`/`NrcPlan`), the worker-thread context prewarm,
  `NrcBuffers` (the five provider buffers), the honest `NrcRuntime` state machine/status, the
  **live A–D frame path** (`NrcLiveState`: root signature CBV(b0)/SRV(t0..t2)/UAV(u0..u15), seven
  PSOs, the 544 B `NrcGpuParams` cbuffer, per-size working buffers, the polled readback copy and the
  frozen calibration reduction), and the two GPU probes (§8.5, §8.7, §9.4).
* `src/barrier.rs` — the `OwnedBarrier` transition/UAV helpers shared by the RR and NRC probes (the
  `windows` bindings own one COM reference per barrier; leaking it per frame is not acceptable).
* No shader sources: the capture MV shader is catalog-owned at
  `renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl` and compiled by the `redstone-shaders` build
  script (`ShaderId::MvCs`, `cs_6_0 -E main`); `capture.rs` looks the artifact up with
  `find_shader_entry`.
* `shim/ffx_guard.cpp` — the only C++ in the crate (`__try/__except`).
* `tests/capture_gpu.rs` / `tests/fsr4_gpu.rs` / `tests/framegen_gpu.rs` / `tests/rayregen_gpu.rs`
  / `tests/radiance_cache_gpu.rs` / `tests/radiance_cache_live_gpu.rs` — lease-gated capture,
  capture+FSR4, FG swapchain/context/`PrepareV2`, RR context/dispatch/readback, the NRC
  context/contract/inference probe, and the live NRC A–D probe on a synthetic TLAS.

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

Candidates are ordered by **location first, file name second**: every environment directory for
all accepted file names, then the directory of the module containing this code (`dx12_mc.dll`) for
all file names. There is **no** bare-name/`PATH`/`System32`/CWD candidate and no opt-in that adds
one: the release installs the five signed DLLs, so `C:\Windows\System32\amd_fidelityfx_dx12.dll`
(installed by the AMD driver, a different version from the SDK 2.4 bundle) is a version skew, not a
fallback. The 2026-12-14 install QA proved the old file-name-first order let that driver copy shadow
a bundle that carried only the canonical `amd_fidelityfx_loader_dx12.dll` name
(`docs/INSTALL-QA-2026-12-14.md` F3). Only **absolute** environment directories are candidates; a
relative override would be resolved against the process working directory (the JVM's instance
directory), so it is ignored. A path that appears twice (same env and module directory) is loaded
once.

Every load is `LoadLibraryExW(absolute_path, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
LOAD_LIBRARY_SEARCH_SYSTEM32)`: the module's own imports resolve from that module's directory plus
`System32`, not the process search order. The flags are scoped to the load; the loader never calls
`SetDefaultDllDirectories`/`SetDllDirectory`, because the process belongs to the JVM and other mods.
After the load the loader reads the module's own path with `GetModuleFileNameW` and requires it to
equal the requested absolute path (case-insensitive, `/` == `\`, trailing separators ignored; a
canonicalisation fallback accepts the same file via an 8.3 alias or symlinked directory). A
mismatch is `FfxError::LoadPathMismatch` and the load is refused — there is no fall-through to
another location and no `System32` fallback. This is a **path-identity** check, not a
signature/hash/version trust gate: bundle hashing and Authenticode remain deploy/release QA
(`docs/DLL-BUNDLE-NOTICES.md`). A missing provider fails as the typed `DllNotFound` whose
`searched` list names every absolute candidate. The loader DLL and the upscaler are the only modules
loaded by the normal path; `probe_redstone_dlls()` is the explicit "all five" gate used by the
probe/offline harness, because preloading 37 MB of providers for a disabled feature would repeat
the oracle's mistake.

The loader preloads `amd_fidelityfx_upscaler_dx12.dll` from the same directory before
`ffxCreateContext`, pinning provider resolution to the signed binary we found. The loader DLL's
four required exports (`ffxCreateContext`, `ffxDestroyContext`, `ffxQuery`, `ffxDispatch`) are
resolved at load; `ffxConfigure` is optional and logged. HMODULEs are never freed: AMD's backend
keeps worker threads and unloading during shutdown has crashed the host
(`fsr4_upscale.cpp:1276-1277`).

`FfxLibrary::load()` wraps `load_for(&UPSCALER_DLL)`; `load_framegen()` is the same loader with
`amd_fidelityfx_framegeneration_dx12.dll` preloaded and `ffxConfigure` **required** (the FG host
configures callbacks and the interpolation rect every frame, so a DLL without configure is
unusable). `query_versions(device)` asks for the upscale descriptor type;
`query_versions_for(create_desc_type, device)` asks for any effect — FG queries
`FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION` and
`…FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12`, which are *two independent providers*.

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
  no FSR4 input is a buffer. **NRC buffers go through `contract::BufferContract` instead**: the only
  constructor for an FFX-visible buffer takes the contract, rewrites `description.stride`/`size`,
  reads both back, asserts the raw description was `stride == 1` (i.e. the resource really is a
  `Height == 1` buffer) and the D3D12 `Width == alloc_bytes`, and returns a typed
  `ContractError` otherwise (`PORTING-MANIFEST-ffx.md` §7). There is no `Default` and no
  `stride: 1` fallback; a `compile_fail,E0061` doctest pins that the contract argument is
  mandatory.
* **NRC context-create latency:** the first `ffxCreateContext(radiancecache)` compiles the provider's
  kernels and measured **17,961.7 ms** (probe) / **17,710.9 ms** (live wiring) on the RX 9070 XT —
  the frozen host's "~20 s" figure is real, not folklore. With the driver's shader cache warm the
  same probe measures **67.1 ms**, which is why the frozen host's later log lines read ~31 ms. The
  cost is unpredictable per process, so `NrcRuntime::prewarm` creates the context on a named worker
  thread, and `ensure` reports `Ok(false)` while it compiles. The context owns its heap descriptor
  chain **and** a COM reference to the device (the retained backend descriptor holds a raw
  `ID3D12Device*`; the frozen host relies on the engine device outliving the context, the Rust port
  makes that explicit).
* **NRC ordering hazard:** the frozen probe creates every D3D12 object and uploads every buffer
  *before* the first radiance-cache context; creating a new command list after the provider was
  initialised made `Close()` return `E_INVALIDARG` on that host (`fsr_radiance_cache.cpp:894-901`).
  The Rust probe follows the same order (allocator/list/readbacks/uploads first, context next, then
  reuse the list).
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
  FSR4's own sharpening stays off: the shipped config accepts `enableSharpening=false`, and the JNI
  surface has no sharpness field. The `dx12SetUpscaleParams` CAS stage is a **separate** fullscreen
  pass in `blit.rs` and never runs over an FSR4 output (W5.8, §5.6).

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
  depth is transitioned **from and back to its actual state** — `DEPTH_WRITE` while the frontend
  world pass is still open (the Java hook at `renderLevel` TAIL) or `COMMON` after it ends — never
  hard-coded to `COMMON` (W5.8b, below); a resize waits for device idle before recreating;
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
`actual→NON_PIXEL` on colour (the world colour can still be a `RENDER_TARGET` attachment here),
`COMMON→UAV` on output, dispatches through the SEH shim, restores `UAV→COMMON`/`NON_PIXEL→actual`,
then copies (same format/size) or full-screen-samples the output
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

**Capture/blit state (W5.8b, the tracker rule).** The capture hook and the blit run on the **same**
`Dx12CommandEncoderBackend` as the frontend render pass — `Dx12Device.createCommandEncoder()`
returns one cached `sharedCommandEncoder` and `Dx12Device.sharedEncoder()` is that instance, which
is also the encoder `RenderSystem.getDevice().createCommandEncoder()` hands to vanilla. The real
frame order (verified in the Java sources) is:

1. `Dx12CommandEncoderBackend.createRenderPass` → `ensureListOpen()` + `dx12BeginRenderPass(ctx,
   [#15 world colour], depth #14)` — the world pass is open; the context tracker now records
   `#15 RENDER_TARGET`, `#14 DEPTH_WRITE`.
2. Mixin at `LevelRenderer.render` AFTER (still inside `renderLevel`, i.e. before the vanilla
   depth clear and before `submitRenderPass`): `DlssFrameCapture.captureWorldDepth()` →
   `Dx12Device.sharedEncoder()` → `dx12DlssCaptureFrame(ctx, surface, #14, data)`. Then
   `Dx12LodRenderer.renderFrame()`, `Dx12RtShadowDriver.renderFrame()` (composite pass on **#15**),
   `Dx12ShaderPackRenderer.renderFrame()` (more passes on #15) — every one calls
   `dx12BeginRenderPass`/`dx12EndRenderPass` **on the same ctx**, so the world pass's #14/#15 stay
   `DEPTH_WRITE`/`RENDER_TARGET` in the tracker while other passes come and go.
3. `submitRenderPass` → `dx12EndRenderPass(ctx)`; `blitFromTexture` → `dx12BlitSurface(ctx, #15)` →
   `fsr4_blit_path`; `dx12Submit(ctx)`.

The capture and the FSR4 colour transition therefore **must use the caller's
`CommandContext::transition_texture`**, not raw barriers: on one context every recorded transition
goes through that tracker, so the tracker's `Before` is exactly the state the debug layer will see.
`state::tests::a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean` covers
three orders over six frames: same-encoder; same-encoder **plus an inner pass on another target on
another encoder** (the mod passes' begin/end, which defeat any "last pass I saw" heuristic); and
cross-encoder. All report `error_lines=0`.

Before this fix the capture hard-coded `COMMON -> NON_PIXEL` on #14 and the blit the same on #15,
so the still-open world pass produced debug-layer **ERROR 527 in both directions** every frame
(`dx12-tex#14` depth, `dx12-tex#15` colour): the barrier's `Before` (COMMON) did not match the real
`DEPTH_WRITE`/`RENDER_TARGET`, and the pass's own restore then saw `COMMON`. A "remember the last
`dx12BeginRenderPass` attachments" tracker was tried first and does **not** work: the LOD/RT/
shader-pack passes overwrite it and their end clears it while the world pass is still open.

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

### 5.6 W5.8 HDR10 present and CAS (the sampled present path)

The FSR4 output is presented by the same fullscreen draw as any render-resolution source
(`crates/native/src/blit.rs`, oracle `blitSurfaceReal`). W5.8 completes that draw's variant set, so
the FSR4 world output reaches an HDR10 back buffer correctly and `dx12SetUpscaleParams` is real:

* **Variants**: `pso` (SDR bilinear, byte-identical to W3), `psoSharpen` (SDR CAS),
  `psoHdr` (SDR→Rec.2020 PQ), `psoHdrSharpen` (CAS then PQ), `psoHud` (SDR premultiplied over) and
  `psoHdrHud` (de-premultiply → PQ → re-premultiply). The bodies are the oracle's
  `kBlitPS`/`kBlitSharpenPS`/`kHdrPrelude`+`kBlitHdr*` text; `SHADERS.md` §3.1 maps them.
* **Transfer**: sRGB EOTF → Rec.709/2020 matrix → × paper white (`hdr_paper_white_nits`, default
  203) → SMPTE ST 2084 PQ. The world target is SDR-encoded, so this is the inverse of the world's
  encode, not a second gamma. `b1` carries `{paperWhiteNits, displayPeakNits=0, hdrEnabled=1}`;
  the native layer reports 0 for the peak because it has no display-peak accessor and the shader
  ignores the field (documented in `JNI-BRIDGE.md` §16.2).
* **CAS**: `upscale_mode=1 && sharpness>0` selects the sharpen variant on the non-upscaler path
  (and bypasses the exact-size copy so 1:1 sharpening still runs, as in the oracle); an FSR4 output
  is never sharpened (already display-resolution; the oracle skips every SR output too).
* **FSR4 + HDR**: the FSR4 blit path forces the sampled draw over the output copy when the surface
  is HDR10, so the PQ variant is always the one that writes the back buffer. The measured
  end-to-end probe is in §8.8.
* **ABI**: `dx12SetHdrConfig` resolves/stores the Java push (environment wins, like
  `hdrSetConfig`), `dx12CreateSurface` uses it, and `dx12GetHdrStatus` reports the mode plus the
  **effective** `fmt=`/`hdr=` pair so a forced mode on an SDR panel is not misread as active HDR10.

## 6. Frame Generation runtime

`redstone-ffx/src/framegen.rs` ports the frozen `amd_fg.*` state machine without the parts that
belong to the live surface. The hard rules from the oracle are encoded in types, not comments:

* `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12` + the swapchain version desc is the
  **only** creation path. The wrap path is absent: on FG 4.0.2.4555 + Adrenalin 26.11.2 the wrap
  provider returns `FFX_API_RETURN_ERROR_RUNTIME_ERROR` and takes the process down on failure
  (`amd_fg.cpp:1526-1549`); a silent wrap-then-fallback would hide which model is live.
* `frameID` increments by exactly one per prepare and a gap logs a warning (`:2056-2062`); the
  per-frame `reset` decision is a single latch shared by configure and prepare.
* `ffxDispatch(PrepareV2)` goes through the SEH shim; the caller owns the depth/MV transitions and
  the own-draw-state rebind (`ForeignDispatch` in the JNI path).
* No FFX call is ever made from inside a future present callback: the callback samples a private
  HUD shadow ring (below), never `GetBuffer`/the swapchain.

### 6.1 Config, gate and create flags

`dx12SetAmdFgConfig(enabled)` stores Java's latch; `effective_enabled()` is
`config || DX12_AMD_FG` (`amdFgSetConfig:1346-1356`). Turning it off destroys both contexts
immediately, so the present path becomes identical to `amd_fg=0`. `dx12SetAmdFgInterpGatePx`
clamps to `0..=512`, ignores negatives/NaN, and `DX12_FG_INTERP_GATE_PX` (when `>= 0`) overrides
the Java value at use (`fgInterpGatePx:209-214`). `dx12SetFrameGenParams` is recorded and logged
once: the legacy CPU interpolator is explicitly **not** ported (`PORTING-MANIFEST-core.md` C14).

`build_create_flags(back_buffer_format, inputs)` reproduces `buildCreateFlags:1774-1808`:
`DEPTH_INVERTED` always, `ASYNC_WORKLOAD_SUPPORT` on by default (`DX12_FG_ASYNC=0` removes it),
`HIGH_DYNAMIC_RANGE` forced for a `R10G10B10A2` back buffer (and kept even when
`DX12_FG_FLAGS` overrides the rest), optional `DEBUG_CHECKING`, and the `DX12_FG_*` MV/depth
knobs. The shipped SDR flags are `0x9` (`depth-inverted|async`).

### 6.2 Provider and status

`FramegenRuntime::probe(device)` loads `amd_fidelityfx_framegeneration_dx12.dll` and queries
`ffxQuery(GetVersions)` for the effect and swapchain descriptor types, logging one line per
effect. `status_text()` reports, in order: a live context (provider id, display/maxRender, format,
flags, frameID and counters, `interpolation=on|off`), an attached
swapchain without a context, a loaded provider without a swapchain, a typed failure
(`unavailable: …`), or `not initialised`. `is_active()` is
`effective_enabled() && swapchain.is_some() && context.is_some()` — a config push, a loaded DLL or
a queried version never claims activity.

### 6.3 FrameInterpolation swapchain (ForHwnd-first)

`create_swapchain(device, factory, queue, request)` builds `DXGI_SWAP_CHAIN_DESC1` from
`SwapChainRequest` (size, DXGI format, buffer count 4, `FLIP_DISCARD`, `STRETCH`, flags) and issues
the `ForHwnd` desc with the `FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION` (4.0.0) chained behind it,
exactly like `amdFgCreateSwapchainForHwnd:1643-1657`. FFX writes an `IDXGISwapChain4*` with one
transferred reference; the runtime owns it and releases it only **after** the swapchain context is
destroyed. The real `GetDesc1` buffer count/format is re-read and logged. Recreating goes through
`FramegenRuntime::quiesce()` — configure-disable → clear callbacks → `WaitForPresents` → destroy FG
context → destroy swapchain context → release COM — never a cold destroy (see §6.10).

The create call is SEH-guarded (`guarded::create_guarded`): the provider has a crash record on
create failure, and a guarded create turns that into `FfxError::ContextCreateCrashed` plus a
fallback instead of a lost client. The descriptor chain is heap-owned by the context state until
destroy (SDK contract).

### 6.4 FG context

`ensure_context(device, display, max_render, dxgi_format)` mirrors
`amdFgEnsureContext:1812-1934`: create desc → version (`FFX_FRAMEGENERATION_VERSION`, 4.0.2) →
backend DX12. The call site passes a **DXGI** format (28/24); the FFX `FfxApiSurfaceFormat`
(10/17) is derived internally with `surface_format_from_dxgi`, so the wrong-unit mistake cannot be
made at a call site (the first probe shipped `28` as if it were the FFX enum; the provider accepted
it, but the descriptor was wrong). Reuse while the display/format match and `maxRender` covers the
request; recreate otherwise (the caller must be at a GPU-idle point — the oracle's `deviceWaitIdle`
before recreate, `:1824-1829`). The recreate first runs the FG-only quiesce (disable configure,
clear FG callback pointers, `WaitForPresents`) and destroys the old context; the proxy swapchain is
not touched because an FI swapchain has no `ResizeBuffers` (a display-size change goes through
`create_swapchain`, which quiesces the whole pair). `ERROR_PARAMETER` latches the runtime off until
a config/size change (manifest §13 R5). The first create compiles driver shaders: measured **4.6 s
cold / 0.31 s warm** on the RX 9070 XT, which is why the production call site must be surface
configure, never frame 1. The provider version is queried on the created context and logged.

### 6.5 Per-frame `Configure` + `PrepareV2`

`prepare(&PrepareInputs)` is `amdFgPrepare:2048-2417` including the interpolation callback:

| Field | Value |
|---|---|
| `frameID` | strict `+1`; a gap logs `WARNING frameID gap` |
| frame time | measured `Instant` delta clamped to `0.5..250 ms` (or the caller's value) |
| `ffxConfigureDescFrameGeneration` | swapchain = the FFX-created one, `generationRect` = display, `allowAsyncWorkloads` from the create bit, `frameGenerationCallback = frame_generation_callback`, `frameGenerationEnabled = have_capture && callbacks_ready` |
| `ffxDispatchDescFrameGenerationPrepareV2` | `renderSize`, jitter (sign −1 default, `DX12_FG_JITTER_SIGN`), `motionVectorScale=1` (`DX12_FG_MV_SCALE`), camera near/far/fov sanitised, camera basis, depth/MV as `COMPUTE_READ` FFX resources |
| `reset` | caller pulse OR the runtime latch (config change/first frame/last failure) |

`PrepareStats` reports `dispatched` (depth+MV existed), `interpolating` (this configure enabled
generation), `reset`, frame id and counters; a frame without capture still configures the swapchain
for the frame ID with `frameGenerationEnabled=false` and reports `dispatched=false` (the oracle's
no-input path). The configure and dispatch both return typed errors; a failure increments
`prepareFail` and logs once per distinct message.

**Counters are frame-based, not submit-based:** `rendered` counts configured frames, `generated`
counts successful `ffxDispatchDescFrameGeneration` calls from the callback, and
`presented = rendered + generated` (the oracle's `gRendered + gGenerated`). The FI swapchain
presents the generated frames internally, so app-level `Present` calls are counted separately as
`appPresents`; they must never be reported as presented frames.

### 6.5.1 The frame-generation callback

`frame_generation_callback` is `frameGenCallback:1248-1333`. It runs on **FFX's present thread** and
therefore cannot borrow the runtime or take the process bridge mutex (the presenting thread already
holds it — that would deadlock). Everything it needs lives in a boxed, atomic `CallbackContext`
whose address is stable:

* the packed `frameID << 1 | reset` ring (8 slots, `kResetRingCount`), written by `prepare` and read
  by the callback so both use the same per-frame reset decision;
* the raw `ffxDispatch`/`ffxQuery` pointers plus the FG/swapchain contexts, attached after each
  create;
* the generated/callback/failure counters and the display size / HDR transfer settings.

The callback sets `numGeneratedFrames=1`, the transfer function (Srgb, or PQ + peak nits under
HDR10), the default `generationRect`, queries the interpolation texture on the **swapchain**
context only when FFX did not prefill `outputs[0]`, then dispatches
`ffxDispatchDescFrameGeneration` under the SEH shim. A provider code or SEH fault is counted and
returned; it never returns `FFX_API_RETURN_OK` on a failure path.

The **present** callback is *not* registered yet: the HUD is still composited by the blit before
the prepare dispatch, so GUI pixels are interpolated (the oracle's `off` route). Removing that
artifact is the remaining HUD step in §9.2.

### 6.6 HUD / present-callback decision and live composite (W5.3c)

`framegen::hud` owns the route decision and the native `fg_hud` module (§6.9) owns the live
compose:

* `route_from_env(DX12_FG_HUD)` → `callback` (default), `ui`, or `blit`/`off`;
  `effective_route` forces `callback` under HDR10 because FFX's UI-composition pass has no SDR→PQ
  conversion (`amd_fg.cpp:773-798`);
* `want_present_callback(route, hdr, callback_failed)` — the callback must be registered on every
  frame of the callback route because the swapchain only delegates the frame copy when it exists;
* `composites_hud(...)` with `HudArming { armed, failed }` reproduces
  `amdFgCompositesHud:1386-1397`: the blit stops drawing the HUD only after a first successful
  compose, and any failure is a permanent fallback (a frame without a HUD is worse than a HUD
  inside the interpolation);
* `ShadowRing` (4 slots) reproduces `amdFgHudShadowCopy:2005-2042`: the game queue copies the HUD
  into the next slot, the present callback samples the last completed slot. **Never `GetBuffer` in
  the callback** — that hang was proven with the standalone probe (S4, `amd_fg.cpp:1097-1105`).

The live draw is [`crates/native/src/fg_hud.rs`](../crates/native/src/fg_hud.rs) (§6.9). It is
registered on the FG context only while the callback route is armed; a failed arm or a failed
callback permanently restores the blit composite, and the blit skips the HUD only while
`composites_hud()` is true, so there is never a double HUD or a HUD-less frame.

### 6.7 JNI wiring

`redstone-native::Bridge` holds one `FramegenRuntime` outside `Session` (Java pushes
`dx12SetAmdFgConfig` before the device exists; it must never create a device). `dx12SetAmdFgConfig`
stores the latch and probes the provider when a device already exists; `dx12GetAmdFgStatus` probes
once after `dx12CreateDevice` if needed and returns
`status_text() + " | " + stats_line()` like `jni_bridge_amd_fg.cpp:44-48`;
`dx12AmdFgIsActive` is `false` without a live swapchain/context; `dx12AmdFgReset` sets the reset
latch (also called from `dx12DlssReset`); `dx12SetFrameGenParams` records the legacy mode/weight
and logs that it has no GPU effect. Once a surface adopts the FI swapchain (§6.8) the same exports
report `active=1` and `interpolation=on`, and `dx12AmdFgIsActive` becomes true for
`Dx12GpuSurface`.

### 6.8 Live surface adoption (W5.3b)

`Bridge::configure_surface` calls `framegen_attach` after the surface-owned swapchain is
configured (never before the first frame of a size). The measured DXGI constraint is that a window
can have only **one** flip-model swapchain driving presentation: FFX's ForHwnd create returns
`FFX_API_RETURN_ERROR_RUNTIME_ERROR` while the surface-owned swapchain is alive. The attach
therefore releases the surface swapchain first, creates the FI pair, and adopts it; any failure
(DLL/provider/context/adoption) calls `restore_created_swapchain` so the normal present path stays
available, logging one typed line.

Adoption (`gpu::Surface::adopt_external_swapchain`) validates the real `GetDesc1` (flip model,
2..=16 buffers, the surface format), drains the queue/present fences, installs the FI swapchain
with `allow_tearing=false`, and rebuilds the back-buffer/RTV/fence tables from its real buffer
count. `gpu::SwapChain::adopt_external` marks it `tier="AMD-FG-EXTERNAL"` and refuses
`ResizeBuffers`.

A live resize (`configure` with a different size) detaches in this order: device idle → surface
drops its FI reference → `FramegenRuntime::shutdown`/`quiesce` disables generation, clears the
callbacks, drains (`WaitForPresents`), destroys the FG then swapchain contexts and releases the COM
swapchain → surface recreates its own swapchain → `configure` resizes it → a new FI pair is created
and adopted at the new size. A **same-size** configure is the oracle's `Unchanged` path and keeps
the live pair (no needless context recreation).

Teardown has one measured hazard with `ASYNC_WORKLOAD_SUPPORT` on: FFX runs prepare/interpolation
on its own compute queue, and destroying the contexts while that queue is in flight final-releases
`FFX_MLFI_PASS_*` PSOs still referenced by GPU work (validation ERROR 921) and then faults inside
`ffxDestroyContext`. The SDK's Shutdown section adds the second half: the disable `ffxConfigure`
internally waits for the proxy swapchain's interpolation/UI-composition work, and a race on the
proxy swapchain can show up as an infinite wait in the `Dx12CommandPool` destructor. §6.10 is the
enforced order; `quiesce` is called by `shutdown`, `create_swapchain` and the FG-only
`ensure_context` recreate, and the probe is validation-clean with that drain.

Disabling `amd_fg` while a live surface presents only flips the latch
(`set_config_while_attached`): the next `prepare` configures `frameGenerationEnabled=false`, and
the swapchain/context pair is torn down on the next surface reconfigure. Destroying it under an
in-flight Present would leave the surface presenting through a released object.

### 6.9 Present-callback HUD (W5.3c)

`crates/native/src/fg_hud.rs` implements the frozen host's shipped route: the GUI is composited
**after** interpolation, on every presented frame (real and generated), and the worlds are never
fed the HUD (`amd_fg.cpp:1043-1240`).

**Frame flow** (`Bridge::blit_surface`):

1. At the start of the world path, `Session::ensure_framegen_hud` (only when `amd_fg` is active and
   `DX12_FG_HUD` resolves to `callback`) gets the `BlitVariant::Hud` PSO for the back-buffer format,
   creates `FgHudState` on first use, and arms it with a **16x16 compose self-test**: a blue world is
   copied + drawn through the real raw-list path into a scratch output, read back, and the
   premultiplied-HUD pixels must match `(0, 128, 128, 255)` within 3/255. The measured mismatch is
   recorded (`0.00 %`); a failure is permanent, logs once, and the blit keeps the HUD.
2. `compose_hud = !(fg_hud_active && fg_hud_composites())` is passed into the FSR4 / scaled / copy
   paths, so the blit draws the HUD **only before the first successful arm**.
3. At the blit tail (all four world-path tails), `Session::framegen_hud_copy` creates/reuses a
   4-slot shadow ring (recreated under `device.wait_idle` on HUD size/format change), copies the
   pushed GUI texture into the next slot on the game queue (`COPY_SOURCE → shadow COPY_DEST →
   PIXEL_SHADER_RESOURCE`), and returns the FFX registration
   (`frameGenerationCallbackUserContext = FgHudState`).
4. `framegen_prepare_frame` passes `present_callback` in `PrepareInputs`; the runtime writes
   `ffxConfigureDescFrameGeneration.presentCallback`/`presentCallbackUserContext` each frame.

**Callback** (`present_callback`, FFX's present thread, no bridge lock, no swapchain calls):
the descriptor's `command_list`, `currentBackBuffer`, `outputSwapChainBuffer` and their FFX states
are mapped to D3D12 states; `dst → COPY_DEST`, `src → COPY_SOURCE`, `CopyResource`, then
`src` restored, `dst → RENDER_TARGET`; a per-frame RTV (13-slot ring in a private heap) is created,
the HUD PSO/root signature (`srv_table=0`, static `LinearClamp` sampler) and its dedicated
SRV heap are bound with the last completed shadow slot, and one fullscreen triangle
(`DrawInstanced(3,1,0,0)`) blends premultiplied `ONE/INV_SRC_ALPHA`. `dst` is restored to the state
the descriptor declared. The helper counts `presents`, `copies` (src != dst), and `draws`.
Any failure marks the route failed permanently and still returns `FFX_API_RETURN_OK`, so a broken
HUD draw can never make the provider drop a frame; the next frame's configure omits the callback
and the blit draws the HUD again.

**Route**: `DX12_FG_HUD=callback` is the default; `off`/`0`/`blit` keeps the old pre-interpolation
composite (A/B control and permanent fallback). `ui` (the swapchain `uiResource` registration) is
not implemented in this milestone and degrades to the blit with one log line. The callback route
needs no swapchain access, so the S4 `GetBuffer`-in-callback hang cannot occur here.

**Counters and evidence**: the combined line is emitted as `[dx12-fg] stats:` at most once every
5 s from `present_surface` while the live FI surface presents, and is included verbatim in
`dx12GetAmdFgStatus`:

```text
stats: rendered=8 generated=8 presented=16 appPresents=8 frameID=8 prepareOk=8 prepareFail=0
uplift=2.00x hudRouteCfg=callback gatePx=0.0 interpolation=on
hudRoute=callback hudCbPresents=16 hudCbCopies=16 hudCbDraws=16 hudShadowCopies=8
hudFailures=0 hudMismatch=0.00% hudArmed=1 hudFailed=0
```

`hudRoute` is the **effective** route (`callback` only when armed and not failed). `hudCbPresents`
counts callback invocations, which FFX issues once per presented frame, so at every snapshot
`hudCbCopies == hudCbDraws == hudCbPresents`, and over any steady-state interval
`delta(hudCbPresents) == delta(presented)`. The FI swapchain presents on its own thread, so a
single snapshot can lag the in-flight frames by a few; the in-game soak accepts a bounded absolute
lag and compares the 5 s deltas (10), while the native probe dispatches
`FramegenRuntime::drain_presents` (`WaitForPresents`) to make the absolute equality exact. The
counters are **per FG attach epoch** (a live resize destroys/recreates the pair and resets them);
an in-game soak has no resize, so the equality holds for the session.

**HDR10 FG (W5.8d) is implemented.** The ForHwnd FI swapchain is `R10G10B10A2` and gets
`SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 = 12)` **before** the FG context create
(`apply_pq_color_space`, the oracle's `hdrApplyColorSpace`; a rejected space is a latched failure and
the plain HDR10 swapchain is used). The present callback uses the `HudHdr` PSO
(`psoHdrHud`: de-premultiply → sRGB→linear → Rec.2020 → × paper white → ST 2084 → re-premultiply)
with `b1` bound from a dedicated 16-byte upload block, so the GUI stays crisp in PQ; the arming
self-test asserts PQ codes (`pq(green)·0.5 + pq(blue)·0.5`). The SDR `psoHud` path is byte-identical
to W5.3c. Evidence: §9.2 (probe split: FFX HDR10 FI/context/PrepareV2/presents + native PQ HUD
compose).

### 6.10 Teardown order (`quiesce`)

`FramegenRuntime::quiesce()` is the only path that destroys a live FG pair. It executes
`QuiesceStep` in this exact order, which is CPU-tested (`framegen::tests::the_quiesce_plan_*`,
`the_quiesce_order_*`, `the_fg_only_quiesce_*`) and recorded in `last_quiesce_steps()`:

| # | Step | Evidence / contract |
|---|---|---|
| 1 | `ffxConfigure(FG ctx)`: `frameGenerationEnabled=false`, `presentCallback=null`, `frameGenerationCallback=null`, `HUDLessColor={}`, current proxy swapchain, last accepted `frameID` | SDK "Shutdown" (`frame-interpolation-api.md:373-409`); the call waits for proxy interpolation/UI-composition GPU work; sample `fsrapirendermodule.cpp:1433-1440` |
| 2 | Clear the callback atomics (full pair, or only the FG pointers for an `ensure_context` recreate) | No late provider callback can dispatch into a context that is about to be destroyed; the clear must never be after the destroy |
| 3 | `ffxDispatch(WaitForPresents)` on the swapchain context | The explicit DX12 flush; missing it is `EXECUTION ERROR #921 OBJECT_DELETED_WHILE_STILL_IN_USE` inside `ffxDestroyContext` |
| 4 | `ffxDestroyContext(FG)` | Sample `:1448`; docs `:404` |
| 5 | `ffxDestroyContext(swapchain)` | `destroyContextsLocked` (`amd_fg.cpp:1749-1764`); the swapchain doc's "then call `ffxDestroyContext` on the proxy swap chain context" |
| 6 | Drop the owned `IDXGISwapChain4` reference (release COM) | FFX transferred one reference; it must outlive the swapchain context |

`quiesce()` (pair) is called from `shutdown` (`dx12DestroySurface`, failed attach, `amd_fg=0`), from
`create_swapchain` before a new FI swapchain is created, and from the configure-surface detach via
`shutdown`. `ensure_context` on a size/format recreate runs the FG-only scope (steps 1-4; the live
proxy swapchain and its callback pointers stay attached). The caller still owns the GPU-idle
requirement for its **own** queue; steps 1-3 cover FFX's internal queues/thread. The in-client
resize-after-present probe and its expected counters are §8.9.

**Concurrency:** `quiesce` is called on the runtime's single owner thread (the render thread); it is
the native-side equivalent of the sample's `FGContextScopeLock` (`frame-interpolation-api.md` "Thread
safety"). The frame-generation callback runs on FFX's present thread but only touches the
`CallbackContext` atomics (never the bridge mutex or the swapchain), and the disable configure +
callback clear + `WaitForPresents` is the handshake that proves it is not running before
`ffxDestroyContext`; the crate deliberately has no process-wide FFX lock.

**`ui` route:** the swapchain `uiResource` registration is not implemented in this milestone
(`hud::HudRoute::Ui` is refused and degrades to the blit). When it lands, `quiesce` must also send
`ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 { uiResource: {}, flags: 0 }` on the
swapchain context before step 4 — the oracle does that at `amdFgShutdown:1955-1964`, and AMD's
shutdown guidance says to disable "frame generation **and UI composition**" before destroying.

## 7. SEH shim

Rust cannot express `__try/__except`; `shim/ffx_guard.cpp` is built by `cc` from `build.rs` and
linked as a static library. It defines two C symbols, `ffx_dispatch_guarded` and
`ffx_create_guarded`, called only by `guarded.rs` (raw provider pointers are `pub(crate)`). They are
**not** ABI exports: the cdylib still exports **199** `Java_*` symbols (`gen_abi.py --verify-dll`,
`extra=0`). The dispatch wrapper also runs the call under `catch_unwind` so a future descriptor-builder
panic cannot cross the FFX boundary. The create guard exists for the FG swapchain/context create: the
wrap provider has a proven crash-on-failure record, and a guarded create reports
`ContextCreateCrashed` and falls back to plain present.

This is the only C++ translation unit in the crate and in the shipped DLL. It is a waived exception
boundary, not renderer code: the product waiver, the CPU-only proof
(`cargo test -p redstone-ffx --lib guarded::tests`, which calls this TU with a faulting stand-in and
gets `SEH_CRASHED` back), the rejected Rust-only alternatives (vectored-exception-handler boundary,
guard thread, abort/process isolation) and the risk register are in
`docs/FFX-SEH-WAIVER-2026-12-14.md`. Coverage is dispatch + create only; after a caught fault the
context is poisoned and the feature latches off for the process.

## 8. GPU evidence (W5.2 capture + FSR4, W5.3 Frame Generation)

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

### 8.1 W5.3 Frame Generation provider probe (offscreen)

Lease: factory GPU lease `17cc39978daf4939aa01335fecc11fcf`, owner `w5-fg`, on the AMD Radeon
RX 9070 XT. Command (PowerShell, repo root):

```powershell
$env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
cargo test -p redstone-ffx --test framegen_gpu -- --ignored --nocapture
```

The probe loads the signed loader + framegen provider, queries both effects' versions, creates the
FI swapchain over a hidden HWND (**ForHwnd, no wrap attempt**), creates the FG context, then runs
8 frames of clear → `Configure` → `PrepareV2` (real R32F depth + R16G16F MVs) → fence wait →
`Present`. Mechanism lines (`renderer/target/debug/build/redstone-ffx/<hash>/out/dll-diag.log`):

```text
[dx12-ffx] ffx-api resolved: loader='…\amd_fidelityfx_dx12.dll' framegen='…\amd_fidelityfx_framegeneration_dx12.dll' exports=createContext/destroyContext/query/dispatch/configure
[dx12-fg] available framegeneration versions (2): 4.0.2[id=0xf600000001000002], 3.1.6[id=0xf600000000c01006]
[dx12-fg] available framegen-swapchain versions (2): 4.0.0[id=0xf65cdd1201000000], 3.1.7[id=0xf65cdd1200c01007]
[dx12-fg] ForHwnd swapchain desc: 1280x720 fmt=28 buffers=4 scaling=0 flags=0x0 (ForHwnd-first; wrap path not attempted)
[dx12-fg] FI swapchain created in 39.7 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] gpu probe FI swapchain desc: buffers=4 fmt=28 effect=4 scaling=0 alpha=0 flags=0x0
[dx12-fg] context create begin: display=1280x720 maxRender=857x482 dxgi=28 fmt=10 flags=0x9 (depth-inverted|async) version=0x01000002 …
[dx12-fg] provider='4.0.2' id=0xf600000001000002
[dx12-fg] context created in 320.9 ms: ctx=0x… display=1280x720 maxRender=857x482 flags=0x9
[dx12-fg] prepare #1 frameID=1 render=857x482 depth=REAL mv=REAL jitter=(-0.37,0.21) mvScale=1.000 reset=1 dt=16.7ms -> OK (1.18 ms)
[dx12-fg] frameGenCallback first call: frameID=1 reset=1 transfer=0
[dx12-fg] interpolation dispatch #1 frameID=1 reset=1 -> OK
[dx12-fg] gpu probe: interpolation texture available (resource=0x… state=0x2)
[dx12-fg] gpu probe stats: rendered=8 generated=8 presented=16 presents=8 prepareOk=8 prepareFail=0 active=1 interpolation=on
[dx12-fg] gpu probe status: AMD FG: ready provider='4.0.2' (id=0xf600000001000002) display=1280x720 maxRender=857x482 fmt=10(dxgi=28) flags=0x9 frameID=8 rendered=8 generated=8 presented=16 appPresents=8 prepareOk=8 prepareFail=0 enabled=1 active=1 interpolation=on
[dx12-fg] gpu probe device health: removed_reason=0x00000000 debug_layer=true dred=true
[dx12-fg] gpu probe validation: debug_layer=1 error_lines=0 sink='…\dll-diag-validation.log'
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=28 + FG context + 8 PrepareV2 presents provider='4.0.2'
```

`cargo test -p redstone-ffx --test framegen_gpu -- --ignored --nocapture` → **1 passed**; device
removal reason 0, validation `error_lines=0`. The **first** context create of the process took
**4.63 s** (driver shader compile) and the second run **0.31 s** — exactly the oracle's
"0.08-4.6 s, prewarm, never in frame 1" warning. `generated=8` for 8 rendered frames is the
provider-level 2.00× interpolation proof; it runs through the real callback, the reset ring and the
SEH shim (not a synthetic count).

### 8.2 W5.3b live-surface probe (surface adoption + per-frame PrepareV2 + resize + teardown)

Lease: factory GPU lease `14c91b777ff84b8bb8d8aa3c9a593448`, owner `w5-fg-live`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_FSR4_DLL_DIR` = the `DX12-26.4-factory` `dx12mod` dir.

```powershell
cargo test -p redstone-native --lib the_native_framegen_live_path_prepares_and_interpolates -- --ignored --nocapture
```

The probe creates a real hidden window, device and surface; `dx12ConfigureSurface` releases the
surface-owned swapchain and adopts the FFX-created FI swapchain; eight frames run
capture → FSR4 → `PrepareV2` → the frame-generation callback → `Present`; then a **live resize**
to 1024x576 detaches/recreates/reattaches the pair and presents one more frame. Mechanism lines:

```text
[dx12-fg] surface released its created swapchain before the FFX ForHwnd create (one flip-model swapchain per HWND)
[dx12-fg] FI swapchain created in 39.6 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] context created in 367.2 ms: ctx=0x… display=1280x720 maxRender=1280x720 flags=0x9
[dx12-fg] surface adopted external FI swapchain: 1280x720 fmt=28 buffers=4 tier=AMD-FG-EXTERNAL
[dx12-fg] LIVE FG surface attached: 1280x720 fmt=28 buffers=4 hwnd=0x… (ForHwnd FI swapchain adopted; PrepareV2 runs at the blit tail)
[dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=1 reset=1 (44.04 ms)
[dx12-fg] prepare #1 frameID=1 render=857x482 depth=REAL mv=REAL jitter=(-0.00,-0.00) mvScale=1.000 reset=1 dt=16.7ms -> OK (1.17 ms)
[dx12-fg] frameGenCallback first call: frameID=1 reset=1 transfer=0
[dx12-fg] interpolation dispatch #1 frameID=1 reset=1 -> OK
[dx12-fg] native live probe stats: rendered=9 generated=9 presented=18 appPresents=9 prepareOk=9 prepareFail=0 status='AMD FG: ready … display=1024x576 … interpolation=on'
[dx12-fg] native live probe device health: removed_reason=0x00000000
[dx12-fg] live surface detached for reconfigure: surface-owned swapchain restored
[dx12-fg] surface released its created swapchain before the FFX ForHwnd create (one flip-model swapchain per HWND)
[dx12-fg] FI swapchain created in 39.8 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] context created in 281.9 ms: ctx=0x… display=1024x576 maxRender=1024x576 flags=0x9
[dx12-fg] LIVE FG surface attached: 1024x576 fmt=28 buffers=4 hwnd=0x…
[dx12-fg] live teardown: waiting device idle before destroying the FG pair
[dx12-fg] WaitForPresents dispatch ok (safe teardown point)
[dx12-fg] DestroyContext(FG) done
[dx12-fg] DestroyContext(swapchain) done; FI swapchain released
```

`cargo test -p redstone-native --lib the_native_framegen_live_path_prepares_and_interpolates -- --ignored`
→ **1 passed**; validation `corruption=0 error=0` (the remaining warnings are the process-exit
live-object inventory; ABI v1 has no destroy-device export). The fallback half is its own probe:

```powershell
cargo test -p redstone-native --lib the_surface_restores_its_own_swapchain_after_a_released_fi_attach -- --ignored --nocapture
```

It releases the surface-owned swapchain exactly as the attach does, restores it through
`restore_created_swapchain`, and presents a frame through the normal path → **1 passed**.

### 8.3 W5.3c present-callback HUD probe (same hidden-window live path)

Lease: factory GPU lease `cfa01b27e3384eed9d5fa65f75bb157f`, owner `w5-fg-hud`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_FSR4_DLL_DIR` = the `DX12-26.4-factory` `dx12mod` dir.
The probe is the same hidden-window live path as §8.2 plus a synthetic 1280x720 GUI target cleared
to 50 % premultiplied green (`dx12SetHudOverlay`), so the composited pixel is deterministic.

```powershell
cargo test -p redstone-native --lib the_native_framegen_live_path_prepares_and_interpolates -- --ignored --nocapture
```

→ **1 passed**. Mechanism lines (abridged):

```text
[dx12-hud] overlay set tex=0x… size=1280x720 (native GUI target)
[dx12-hud] composite pipeline ok rt=R8G8B8A8_UNORM fmt=28 pso=0x… blend=premult-alpha src=ONE dst=INV_SRC_ALPHA srv_table=0 sampler=LinearClamp draw=3 vertices
[dx12-fg] HUD present callback ARMED by compose self-test: 16x16 copy+HUD draw, mismatch=0.00% (limit 0.01%) pso=0x…; the blit stops drawing the HUD
[dx12-fg] HUD shadow ring ready: 1280x720 fmt=28 slots=4 (present-callback source)
[dx12-fg] native live probe HUD epoch-1: rendered=8 generated=8 presented=16 hudCbPresents=16 hudCbCopies=16 hudCbDraws=16 hudFailures=0 hudShadowCopies=8 hudMismatch=0.00%
[dx12-fg] native live probe HUD compose pixel: rgba=[0, 128, 127, 255] (expected ~[0,128,128,255])
[dx12-fg] native live probe stats: rendered=9 generated=9 presented=18 appPresents=9 prepareOk=9 prepareFail=0 hudRoute=callback hudCbPresents=2 hudCbCopies=2 hudCbDraws=2 hudShadowCopies=1 hudMismatch=0.00%
[dx12-fg] native live probe device health: removed_reason=0x00000000
```

Assertions: the epoch-1 snapshot (after `drain_presents`, before the resize)
`hudCbPresents == hudCbCopies == hudCbDraws == presented == 16`, `hudShadowCopies == 8` (one per
rendered frame), `hudFailures=0`, armed and not failed, self-test mismatch `≤ 0.01 %`; the resize
then recreates the pair and its epoch is asserted for a consistent copy/draw/present triple too.
The direct compose check (last shadow copy over a blue world into a 16x16 scratch target, read
back) asserts the HUD pixels after interpolation. No `GetBuffer`/swapchain call is reachable from
the callback (the descriptor only carries resources and the command list), so the S4 re-entry
hang cannot reproduce; the probe completes in < 1 s with no deadlock. Validation:
`corruption=0 error=0` (warnings are the pre-existing clear-value/perf advisories and the
process-exit live-object inventory); DRED `removed_reason=0x00000000`.

### 8.4 W5.4 Ray Regeneration provider + synthetic prepare/dispatch/readback

Lease: factory GPU lease `31810386fd884c84a287729c3c9054c2`, owner `w5-rr`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_FSR4_DLL_DIR` = the `DX12-26.4-factory` `dx12mod` dir.
`amd_fidelityfx_denoiser_dx12.dll` FileVersion `1.2.1.4555` (ProductVersion 1.2.1.0), SHA-256
`4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c`.

What is ported:

* `api.rs` — the full `ffx_denoiser.h` 1.2.1 C ABI: create/dispatch/configure/query descriptors, the
  four signal descriptors used by the frozen host, every `FFX_DENOISER_SIGNAL_*` flag, both dispatch
  flags and `ffxConfigureDescGlobalDebug`; all sizes/offsets are pinned by tests.
* `loader.rs` — `FfxLibrary::load_denoiser`, `create_denoiser_context` (heap-owned descriptor chain
  kept for the context lifetime), `configure_global_debug`, `destroy_denoiser_context`.
* `rayregen.rs` — signal/config clamps (`fsr_ray_regeneration.cpp:2410-2424`), one context per signal
  set + max render size (`:529-631`), the common `ffxDispatchDescDenoiser` with the chained
  dominant-light / AO / specular-occlusion signal descriptor (`:1972-2125`), the frame-index/reset
  contract, `NON_ENCODED_ALBEDO` for the dominant signal, and the **depth-guide AV guard**: a
  D32/D24 guide is rejected in Rust before `ffxDispatch`, because the provider AVs on it and Rust
  cannot catch that outside the SEH shim.
* `redstone-native` — `dx12RtDenoiseConfigure` records the clamped config (no device needed);
  `dx12RtDenoiseStatus` reports honestly and never creates a device or a context;
  `dx12RtDenoiseSmokeTest` runs the synthetic probe on the existing session device and destroys its
  own context before returning. `dx12RtDenoiseDispatch`/`RadianceDispatch`/`RadianceStats` remain
  ABI v1 stubs until the live G-buffer path lands.

Evidence — `cargo test -p redstone-ffx --test rayregen_gpu -- --ignored --nocapture` → **1 passed**:

```text
[rt-denoise] available denoiser versions (1): FSR Ray Regeneration - 1.2.1[id=0x7456000100402001]
[rt-denoise] provider version from ffxQuery(GetVersions): 'FSR Ray Regeneration - 1.2.1' id=0x7456000100402001 (GetProviderVersion returned no data; the frozen host logged '(null)' id=0 for the same provider)
[rt-denoise] context created in 37.4 ms (signal=dominant-light-visibility maxRender=640x360)
[rt-denoise] dispatch ok: 640x360 signal=dominant-light-visibility in=R16_FLOAT(hitDistance) frame=0 reset=1 provider='FSR Ray Regeneration - 1.2.1' (1.11 ms, dispatches=1)
[rt-denoise] synthetic exposed readback: mean=1.0000 min=1.0000 max=1.0000 nonFinite=0 pixels=230400
[rt-denoise] synthetic occluded readback: mean=0.0000 min=0.0000 max=0.0000 nonFinite=0 pixels=230400
[rt-denoise] synthetic probe: PASS adapter='AMD Radeon RX 9070 XT' provider='FSR Ray Regeneration - 1.2.1' signal=dominant-light-visibility size=640x360 frames=16 output{litMean=1.0000 litMin=1.0000 litMax=1.0000 occludedMean=0.0000 nonFinite=0} deviceRemoved=0x00000000 debugLayer=1 validationErrors=0
```

The two-phase readback is the effect check: `FP16_MAX` hit distance (fully exposed) resolves to
visibility 1.0, and rewriting the signal to 0 with a fresh temporal history resolves to 0.0. A
provider that ignored its input, returned a constant, or never ran would not produce that pair.
`GetProviderVersion` returns OK without filling the descriptor on this provider — the frozen C++
host logged `'(null)' (id=0)` for exactly the same call (`dll-diag.log:8711760`), so the name/id
come from `ffxQuery(GetVersions)` and the log line says so. Validation recorded no
error/corruption and DRED no device removal.

**Synthetic vs live — the exact gap.** The probe creates the real context, real D3D12 textures, the
real descriptor chain, a real SEH-guarded dispatch and a real readback, but the *guide contents* are
CPU constants: the frozen host's prepare/resolve compute shaders (`kPrepareShader` legacy
`fsr_ray_regeneration.cpp:728-900`; `kGbPrepareShader`/`kGbResolveShader` `:902-1054`) are not
ported yet. The bounded stop is deliberate; the live RR path still needs:

1. the shared G-buffer guide textures/accessors (`gbufNormals`, `gbufDiffuseAlbedo`,
   `gbufSpecularAlbedo`, `gbufLinearDepth`, `gbufMotion`) from `redstone-rt` — not present in the
   Rust tree yet, and owned by the W2 capture work;
2. the two prepare/resolve DXIL artifacts in `redstone-shaders` (`rr_prepare_cs`,
   `rr_gbuffer_prepare_cs`, `rr_gbuffer_resolve_cs` are still `PENDING_SHADERS` entries);
3. the `dx12RtDenoiseDispatch`/`RadianceDispatch` JNI wiring (the `rayregen` runtime is ready; the
   exports are stubs because Java still passes raw handles that need the W2 capture/ABI accessors).

### 8.5 W5.5 Radiance Caching provider + 44/12/4 contract + synthetic inference

Lease: factory GPU lease `bc79ad83f05d4e898a26d76e7a8c42d6`, owner `w5-nrc`, on the AMD Radeon
RX 9070 XT. Commands (repo root → `renderer/`):

```powershell
$env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
cargo test -p redstone-ffx --test radiance_cache_gpu -- --ignored --nocapture
cargo test -p redstone-native --lib nrc_prewarm_ensure_bind_contract_and_shutdown -- --ignored --nocapture
```

Both pass (`1 passed` each). Mechanism lines from the probe binary's `dll-diag.log` (NRC split into
provider/contract evidence and the readback):

```text
[dx12-nrc] gpu probe adapter="AMD Radeon RX 9070 XT" debug_layer=true dred=true
[dx12-nrc] radiance-cache module preloaded: '…\amd_fidelityfx_radiancecache_dx12.dll' (expected provider 0.9.0 / FFX_RADIANCECACHE_VERSION=0x00009000)
[dx12-nrc] ffx-api resolved (createContext/destroyContext/query/dispatch/configure)
[dx12-nrc] available radiance-cache versions (1): 0.9.0[id=0xaad1a2ce00009000]
[dx12-nrc] nrc: buffer predictionInputs   size=720896    stride=44  elements=16384   alloc=786432    dx12_default_stride=1 (desc.Height) -> OK
[dx12-nrc] nrc: buffer predictionOutputs  size=196608    stride=12  elements=16384   alloc=262144    dx12_default_stride=1 (desc.Height) -> OK
[dx12-nrc] nrc: buffer trainInputs        size=90112     stride=44  elements=2048    alloc=155648    dx12_default_stride=1 (desc.Height) -> OK
[dx12-nrc] nrc: buffer trainTargets       size=24576     stride=12  elements=2048    alloc=90112     dx12_default_stride=1 (desc.Height) -> OK
[dx12-nrc] nrc: buffer sampleCounters     size=8         stride=4   elements=2       alloc=256       dx12_default_stride=1 (desc.Height) -> OK
[dx12-nrc] ffxCreateContext -> OK (rc=0) in 17961.7 ms maxInferenceSamples=16384 maxTrainingSamples=2048 version=0x00009000 (0.9.0) flags=0x0 (no WMMA force)
[dx12-nrc] provider version from ffxQuery(GetVersions): '0.9.0' id=0xaad1a2ce00009000 (GetProviderVersion returned no data, like the frozen host)
[dx12-nrc] readback: predictionOutputs words changed vs sentinel(0xdeadbeef): 49152 / 49152 (first=0 last=49151 contiguous=1)
[dx12-nrc] readback: word-count law -> measured=49152, documented 3 x N=49152, old stride-1 law=4098
[dx12-nrc] readback: guard region (beyond 196608 B): dirty words=0 (no out-of-bounds write)
[dx12-nrc] readback: values finite=49152 nonFinite=0 min=0.026611 max=0.039734; sampleCounters before=[16384,0] after=[16384,0]
[dx12-nrc] synthetic probe: PASS … deviceRemoved=0x00000000 debugLayer=1 validationErrors=0 (17988.0 ms, context 17961.7 ms, dispatch 0.09 ms)
```

The **stride proof** is the `write{words=49152/49152 …}` line: `3 x 16,384` documented words were
written, contiguously, with the 64 KiB guard region untouched. The stride-1 law would have written
`2 + max(32, N/4) = 4,098` words, so the measured extent is 12x the broken behaviour and exactly
the documented one. Two identical dispatches differ in **0** words (the frozen "non-determinism"
was the stride-1 bug), every one of the 49,152 words decodes to a finite `f32`
(`min=0.026611 max=0.039734`), and the app-owned counters are still `[16384, 0]` (no `CLEAR_*`
flag was passed, so the provider must not touch them). Validation recorded 0 error/corruption lines
and DRED 0 device removal. The live `dx12Nrc*` wiring run (native test) measured the same contract
at render `640x360`: planned capacity `146,304` prediction records / `2,048` training, five contract
lines, `provider/context/contract ready` status, then a clean destroy.

`GetProviderVersion` returns OK without filling the descriptor on this provider too (the frozen
denoiser did the same); the name/id above therefore come from `ffxQuery(GetVersions)` and the line
says so.

### 8.6 W5.6 live Ray Regeneration: prepare/resolve + direct-diffuse on the shared G-buffer

Lease: factory GPU lease `6b258bf8c41946fc8088740de652bb32`, owner `w5-rr-live`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_FSR4_DLL_DIR` = the `DX12-26.4-factory` `dx12mod` dir.

The legacy `rr_prepare` pass was extracted **verbatim** from the frozen C++ literal (the only
change is the entry rename `void main` → `void CSMain`). Since 2026-12-14 the two G-buffer passes
are a documented rewrite: the default branch is still the oracle's albedo-modulated
DIRECT_DIFFUSE model, and the opt-in `DX12_RT_COMPOSITE=1` branch (`gPad.x == 1`) implements AMD's
unmodulated radiance contract (`denoising.md` 5.1.1). The catalog/parity tests keep the frozen
C++ literal hashes pinned and pin the authored rewrite separately (`docs/RT-COMPOSITE-2026-12-14.md`):

| Shader | Source | Bytes | Lines | SHA-256 | DXIL |
|---|---|---|---|---|---|
| `rr_prepare` (legacy) | `renderer/crates/shaders/hlsl/rr_prepare.hlsl` | 6,624 | 137 | `8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8` | 8,604 B |
| `rr_gbuffer_prepare` | `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl` | 2,865 | 74 | `ee21a7ef733092020291945f3b33627c8fe6857a1e642cd19d6ac6123fa67d76` | 4,828 B |
| `rr_gbuffer_resolve` | `renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl` | 4,500 | 103 | `6db26a42567a1108ceaef048bf4af8f401dfbd060aef6aad722da0c06ded8243` | 5,372 B |

`build.rs` compiles them with `-T cs_6_0 -O3 -HV 2018 -E CSMain`; the legacy `PENDING_SHADERS`
rows are gone. The runtime records **one dispatch per frame** in this order (all on the game's open
list, with the W2 state tracker):

1. `rr_gbuffer_prepare` (SRV t0..t7 = normals, diffuse albedo, visibility, placeholders, linear
   depth, radiance/reference; UAV u0 = `signalRad`) or `rr_prepare` (SRV t0..t2 = capture depth,
   capture MVs, mask; UAV u0..u5 = the six legacy guides). `gPad.x` is 0 for the default
   albedo-modulated signal and 1 for the `DX12_RT_COMPOSITE=1` unmodulated signal;
2. explicit texture UAV barrier + SRV transitions for the written guides;
3. the denoiser through the SEH shim (`DIRECT_DIFFUSE` for the G-buffer route with
   sqrt-encoded albedo; the configured standalone signal for the legacy route), wrapped in
   `ForeignDispatch` so the provider's root signature/heap are rebound on drop;
4. `rr_gbuffer_resolve` (SRV t0/t1/t2/t4/t5/t7, UAV u1 = the caller's R16F output) and the final
   UAV barrier + `PIXEL|NON_PIXEL_SHADER_RESOURCE` transition. The resolve forces visibility 1 on
   the G-buffer linear-depth 0 sky sentinel. `gPad.x` selects the matching albedo-modulated
   (default) or albedo-free (opt-in) expected-radiance model.

The per-frame guide ring is 3 slots (one per command-list slot), each pass owns its own descriptor
heap, and every size/route gets its own set of textures (old sets are kept alive rather than freed
mid-flight).

Historical evidence from the earlier verbatim artifacts —
`cargo test -p redstone-ffx --test rayregen_live_gpu -- --ignored --nocapture` → **1 passed**
(the DXIL byte counts in these captured lines predate the 2026-12-14 gated rewrite; current
sizes are in the table above):

```text
[rt-denoise] creating context version=1.2.1 maxRender=640x360 signal=direct-diffuse(0x2) flags=0x0
[rt-denoise] context created in 71.8 ms (signal=direct-diffuse maxRender=640x360)
[rt-denoise] live pipeline ready: shader=rr_gbuffer_prepare ... DXIL=4792 B rootSig=b0/t0..t7/u0..u1 constants=16D
[rt-denoise] live pipeline ready: shader=rr_gbuffer_resolve ... DXIL=5248 B rootSig=b0/t0..t7/u0..u1 constants=16D
[rt-denoise] dispatch ok: 640x360 route=direct-diffuse signal=RGBA16F(radiance) frame=0 reset=1 slot=0 provider='FSR Ray Regeneration - 1.2.1'
[rt-denoise] live probe: PASS adapter='AMD Radeon RX 9070 XT' route=direct-diffuse size=640x360 frames=12 rawMean=0.7665 resolvedMean=0.7645 resolved/raw=0.997 skyMean=1.0000 nonFinite=0 coverage=76.7% radianceRatio=0.998 deviceRemoved=0x00000000 debugLayer=1 validationErrors=0
[rt-denoise] live probe radiance: rt-radiance slot=2 640x360 meanRaw=0.3835 meanDen=0.3827 maxRaw=0.500 maxDen=0.500 | ratio(means)=0.998 mean(den/raw)=0.789 within5%=26.1% coverage=76.7% -> denoiser preserves radiance scale
```

The synthetic scene is a 1-spp noisy visibility target over a smooth gradient with a sky band at
the 0 depth sentinel and a depth slope. The chain preserves the mean (`resolved/raw = 0.997`), the
sky sentinel resolves to exactly 1.0, all 230,400 output texels are finite, radiance coverage is
76.7 %, and `ratio(means) = 0.998` (the denoiser preserves the radiance scale). Validation recorded
0 errors/corruptions; DRED reports no removal. **This is not the in-game gate**: the game's
content produces `resolved/raw = 0.93 ±0.03`; accept it with the client command below.

#### RR diagnostics readback: the last 527s on `fmt=43 usage=0x20` (W5.8c)

After the capture/blit fix, a valid all-on SDR run still had **14** ERROR 527s, all on
`dx12-tex#4030..#4033 857x482 fmt=43 usage=0x20` (ring 0/1): `Before COMMON|PRESENT` vs a preceding
`NON_PIXEL|PIXEL_SHADER_RESOURCE`. Those four are the **Ray Regeneration live G-buffer radiance
slots**: `rayregen::GbufSlot::create` makes two per slot (`signal_rad`, `denoised_rad`, RGBA16F
ordinal 43, render size, UAV-only usage 0x20) — 2 slots × 2 textures, created consecutively.

Owner/barrier: `RayRegenRuntime::readback_radiance_stats` (the periodic `dx12RtDenoiseRadianceStats`
diagnostic) → `read_rgba16_pair`, which records its copy on a **private diagnostic command list**:
`COMMON -> COPY_SOURCE`, copy, then `COPY_SOURCE -> NON_PIXEL|PIXEL_SHADER_RESOURCE`. The live
dispatch's last transitions leave both textures in `SHADER_RESOURCE` in the **game context's** W2
tracker, which is restored to `COMMON` by the end-of-list restore. The readback's final
`-> SHADER_RESOURCE` was invisible to that tracker, so the **next** poll's `COMMON -> COPY_SOURCE`
already mismatched (2 errors per poll, 14 = 7 polls).

Fix: the readback now restores to `COMMON` — the state the live-path tracker believes between
frames — so consecutive polls are consistent. The first poll was always valid; the second exposed
the ordering. The probe now polls **twice** (`run_live_gbuffer_probe`), which reproduced
`dx12-tex#12/#13 640x360 fmt=43 usage=0x20` 527s before the fix and reports
`validationErrors=0`, `total=0` after it, with `meanRaw=0.3835 meanDen=0.3827 ratio(means)=0.998`
unchanged (the readback is diagnostics-only; no render/pixel path changes).

The JNI path was exercised separately on the same GPU
(`cargo test -p redstone-native --lib ray_regen_live_bridge -- --ignored --nocapture` → **1
passed**): three `dx12RtDenoiseDispatch` frames plus one `dx12RtDenoiseRadianceDispatch` frame on
a cleared G-buffer/mask reported `RayRegen: ready | signal=direct-diffuse ... dispatches=4` and,
after the radiance-mode frame,
`rt-radiance slot=0 64x64 meanRaw=1.5000 meanDen=1.5000 ... coverage=100.0%` (the direct-diffuse
ring measured `meanRaw=3.0000`, `coverage=100.0%`).

#### In-game acceptance command (lead; no client was launched by this task)

From the repo root, with `renderer/out/dx12_mc.dll` built (below):

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.6 RR live acceptance (rt_denoise=1)" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native|amd_fg|hdr|rt_denoise|rt_nrc|rt_shadows)=' }
$lines += 'render_scale=67', 'hud_native=1', 'amd_fg=0', 'hdr=0', 'rt_shadows=1', 'rt_denoise=1', 'rt_nrc=0'
Set-Content -Path $cfg -Value $lines
python factory/cli.py client launch --instance DX12-26.4-factory --json
Start-Sleep -Seconds 60
python factory/cli.py client stop --json
```

Acceptance greps in `dll-diag.log` (workspace = repo root under the factory):

```powershell
$den = (Select-String -Path .\dll-diag.log -Pattern '\[rt-denoise\] dispatch ok:').Line
if ($den.Count -lt 2) { throw 'RR never dispatched (check [rt-denoise] live dispatch failed lines)' }
$den[-1]
if ($den[-1] -notmatch 'route=direct-diffuse') { throw 'RR fell back to the legacy route' }
$rad = (Select-String -Path .\dll-diag.log -Pattern 'rt-radiance slot=').Line
$rad[-2..-1]
# The mask series (Java `MASK SAMPLE` / `MASK RADIANCE`) gives the means; the gate is
# resolved/raw = 0.644/0.689 = 0.93 +/-0.03, coverage >= 50%, ratio(means) ~= 1.00.
if ((Select-String -Path .\dll-diag.log -Pattern 'DEVICE_HUNG|DEVICE_REMOVED|887A0006|TDR').Count -gt 0) { throw 'device loss/TDR' }
```

The mask-stage means are the Java `MASK SAMPLE`/`MASK RADIANCE` lines (the first 120 composites are
the denoiser warm-up and are intentionally not sampled). Do not accept a `ratio(means)` far from
1.00 or a resolved mean far from the raw mask mean: that is a resolve/denoiser scale bug, not
image quality. If the mask ratio sits outside `0.90..0.96`, the first A/B is
`rt_hand_denoise=0`: with the hand stage on, the ML input is the hand-denoised signal, so the
raw-vs-den comparison is no longer the frozen host's measured pair.

#### Dynamic-radiance alignment: G-buffer guide contract (W6 tail)

The default RR direct-diffuse signal is `albedo * N·L * visibility` (legacy route) or `albedo *
RTGI radiance` (radiance mode); with the opt-in `DX12_RT_COMPOSITE=1` it is the unmodulated
`N·L * visibility` / RTGI radiance (`docs/RT-COMPOSITE-2026-12-14.md`). Either way the
**G-buffer guides are the radiance signal's input**. Two
camera-space defects in the first Rust G-buffer port biased that signal by the camera's world
position (the oracle had already fixed both; `native/src/rt_gbuffer.cpp:301-344, 403-410`):

1. The face-the-camera test was `dot(N, CameraPos - P)` while `P` is **camera-relative**
   (`viewProj = projection * viewRotation`, no translation). With the camera away from the world
   origin this flips normals; `N·L`-positive dropped from 85.5% to **3.0%** in the offscreen A/B.
2. The LabPBR section-grid lookup quantised the raw camera-relative `P`, so it probed section
   `(0,0,0)` and missed; the oracle adds `gCameraPos` first. A/B: band albedo **0.521** (estimate +
   table blend) instead of the table's **0.691**.

The normals also now use the oracle's per-axis nearest-neighbour silhouette guard (sky neighbours
drop that side; the opposite side is used when available; the view vector is the both-axes-gone
fallback) instead of the all-four fallback to `+Y`.

Probes (`renderer/crates/rt/tests/gbuffer_gpu.rs`, GPU lease):

```powershell
$env:DX12_WORKSPACE = (Resolve-Path ..).Path
cargo test -p redstone-rt --test gbuffer_gpu -- --ignored --nocapture --test-threads=1
# 4 passed: guides/probe, material override, camera-position invariance, world-space material grid
cargo test -p redstone-rt --test radiance_gpu -- --ignored --nocapture --test-threads=1
# 1 passed: RTGI radiance/reference + block lights raise the shadowed band
```

`the_guides_do_not_depend_on_the_camera_world_position` reports
`origin=offset` for every guide and `radiance proxy: origin=0.205209 offset=0.205209`; with the old
facing test the same test reports `offset: only 3.003% normals face the sun`. The material probe
reports `linRGB=0.250/0.500/0.749` at every band with the camera at `x = 16`.

**Why the reported 6% must not be chased as a radiance weight.** Both renderers sample
`dx12RtDenoiseRadianceStats` **once per harness sample** (3 per scenario, the JSON keeps the last),
and the signal carries the 1-spp sun-cone dither. In the C++ long-warm session the three post-pose
readbacks were `0.3393 / 0.3464 / 0.3654` (**+7.7% within 35 frames**, coverage
22.0/22.8/24.6%); the Rust session was `0.3445 / 0.3413 / 0.3439` (coverage 23.4/22.3/23.4). The
committed JSON rows show the gap flipping sign with the run: warm `cpp 0.3455 / rust 0.3474`
(Rust +0.5%), long-warm `cpp 0.3654 / rust 0.3439` (−5.9%) — the C++ last sample itself is +7.7%
above the first two samples of its own session. All post-pose readbacks in the recent workspace log
span `0.3173..0.3731` raw and `20.9..24.8%` coverage. A single-frame comparison cannot resolve 1%;
compare the **mean of the radiance readbacks** (or raise the harness sample count), not the last
sample. The guide fix above removes a real camera-position-dependent bias; it does not (and should
not) rescale brightness.

Remaining differences in this chain:

- NRC local block lights are still deferred on the Rust side (`light_misc[0] = 0` in
  `renderer/crates/ffx/src/radiance_cache.rs:3658`; the C++ NRC packs the live count). This only
  contributes when `rtx_lights=1`, which the parity profile runs with `0`, so it cannot explain the
  measured gap. Implementing it needs `redstone-ffx` (out of this task's write scope).
- The G-buffer motion guide is `MISSING` in the Rust ABI (the oracle uses the FSR4 capture's
  `REAL(camera-only)` MVs). At a static pose the C++ probe shows `motion zero=100%`, so it cannot
  explain a static-pose radiance delta; it will matter for camera-motion denoising.
- The octahedral encoder keeps the correct `SignNotZero` instead of the oracle's `sign`; it only
  changes the `-Z` octant and the sun has `Sun.z == 0`, so it cannot change `N·L`.
- Animated clouds/foliage and the ~0.4% RT-scene triangle difference are content/temporal, not
  radiance weighting: the C++→C++ mean moves +0.45% between the warm and long-warm runs, more than
  the C++→Rust left-region delta (0.28–0.32%).

### 8.7 W5.7 live Radiance Caching: the seven kernels on a synthetic TLAS

This is the A–D frame path itself, not a provider smoke test. The probe builds a real provider
context (worker prewarm + capacity plan), a constant R32_FLOAT depth, an RGBA8 scene-colour copy,
caller-owned RGBA16F prediction/composite targets, and a one-triangle BLAS + one-instance TLAS, then
records **three** frames through `NrcRuntime::record_frame`:

```text
clear counters -> emit grid -> trace samples -> provider inference(+training) -> UAV barrier
-> rebind -> metric -> copy predictions -> calib -> modulate
```

Command (renderer/; factory GPU lease `a2c5bc30a5864ac0bed48d21be4c1485`):

```powershell
$env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
cargo test -p redstone-ffx --test radiance_cache_live_gpu -- --ignored --nocapture
```

`1 passed`; mechanism lines from the probe binary's `dll-diag.log`:

```text
[dx12-nrc-gi] context ready after 100.4 ms (NRC 0.9.0 maxInferenceSamples=38400 maxTrainingSamples=2048)
[dx12-nrc-gi] nrc: buffer predictionInputs   size=1689600  stride=44 elements=38400 alloc=1755136 …
[dx12-nrc-gi] nrc: buffer predictionOutputs  size=460800   stride=12 elements=38400 alloc=526336  …
[dx12-nrc-gi] live state ready: render 320x180 grid 160x90 (14400 cells) holdout=256 train=2048 shaders=NrcClearCounters,NrcEmitGrid,NrcTraceSamples,NrcMetric,NrcCopyPredictions,NrcGiCalib,NrcGiModulate
[dx12-nrc-gi] live pipeline ready: rootSig=CBV(b0)/SRV(t0..t2)/UAV(u0..u15) slots=19
[dx12-nrc-gi] RESET #1 at frame 1: reason=init …
[dx12-nrc-gi] live diag: frame=2 counters=16704/2048 canary=0x00C0FFEE grid=14400 metric[held relL1=0.8247 roll=0.8248 n=256 train relL1=0.8224 n=2048] lr=0.002000 resets=1 | gi ratio=1.1593 kAmb=0.2000 kSun=0.5500 n=14400 …
[dx12-nrc-gi] live probe: PASS … counters=16704/2048 canary=0x00C0FFEE gridEcho=14400 … prediction{mean=0.27637 max=1.00000 maxRGB=0.03998 nonFinite=0 pixels=14400} composite{mean=0.18441 max=0.64990 maxRGB=0.03323 nonFinite=0 pixels=57600} deviceRemoved=0x00000000 debugLayer=1 validationErrors=0 (174.8 ms)
[dx12-nrc-gi] live status: NrcCache: provider/context/contract ready | provider='0.9.0' maxInference=38400 maxTraining=2048 | grid=160x90(14400) render=320x180 resDiv=2 holdout=256 train=2048/1 | live frames=3 counters=16704/2048 canary=0x00C0FFEE relL1=0.8247 kAmb=0.2000 kSun=0.5500 ratio=1.1593
```

What the numbers prove:

* **The kernels ran and saw the host's parameters.** `Counters[2] = 0x00C0FFEE` is written only by
  `NrcClearCounters`; `Counters[3] = asuint(gridCount)` and `MetricBuf[8..10] =
  gridCount/gridW/renderW` are the shader-side echo of the root CBV (`gridEcho=14400`,
  `grid=14400`, `render=320x180`).
* **Dense occupancy and counters.** Constant depth 0.5 makes every grid cell a surface, so
  `counterInference = 14,400 grid + 256 hold-out + 2,048 training = 16,704` and
  `counterTraining = 2,048` exactly.
* **The provider wrote real predictions.** `prediction{maxRGB=0.03998}` is `NrcCopyPredictions`
  reading `PredOut`; every value is finite (the copy kernel guards NaN/negatives and writes alpha=1).
* **Stage D2 produced composite terms.** `composite{maxRGB=0.03323, maxRGBA=0.64990}` is
  `NrcGiModulate` writing `rgb = prediction*albedo*gain*ratio` and `a = 1 - giFraction*gain*mask`
  at full resolution; the calibration reduction produced `ratio=1.1593` from the first readback.
* **No crash and no false positive.** The provider ran through the SEH guard, the readback copy is
  polled (never waited on), validation recorded 0 errors, DRED 0 removals.

The readback path is deliberately **not** the frozen queue-signal-at-record-time approach: the
previous frame's counters/metric/predictions/calibration are copied by a second command list
submitted at the start of the next frame (queue order: frame N kernels → copy → frame N+1 kernels),
with a dedicated fence polled by `dx12NrcDiag`. This makes the numbers one-to-two frames old but
never blocks the render thread.

### 8.8 W5.8 HDR10 PQ and CAS present probes

Lease: factory GPU `bb3b6f98301f47bba72b3a1e9132edcb`, owner `w5-hdr`, AMD Radeon RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_WORKSPACE=<renderer>`. No Minecraft client was launched.
Three ignored `redstone-native` unit tests; each creates a real hidden-window flip swapchain, blits a
synthetic 857x482 source into a 1280x720 back buffer, and reads the whole row back.

**Forced HDR10 PQ curve, HDR CAS and the HUD overlay**
(`DX12_HDR=2 cargo test -p redstone-native --lib the_hdr10_present_writes_the_pq_curve_and_cas_energy -- --ignored --nocapture`):

```text
[dx12-hdr] config: mode=2 (force) paperWhite=203 nits
[dx12-hdr] hdr=force: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=12 …, peak=465 nits, paperWhite=203 nits)
[dx12-hdr] swapchain colour space set to 12 (PQ/P2020 HDR10), support=0x1
[dx12-blit] present mode: hdr=1 paperWhite=203 nits cas=0 sharpness=0.00 variant=dx12BlitHdr (SDR copy fast path bypassed)
[dx12-blit] pipeline ok rt=R10G10B10A2_UNORM fmt=24 … variant=dx12BlitHdr pq=1 sharp=0 blend=opaque rootParams=cbv1+srv1 …
[dx12-blit] SRV ring ready: 6 slots (shader-visible, written with CreateShaderResourceView; no descriptor copy source)
[dx12-blit] present mode: hdr=1 paperWhite=203 nits cas=1 sharpness=1.00 variant=dx12BlitHdrSharpen …
[dx12-blit] pipeline ok rt=R10G10B10A2_UNORM fmt=24 … variant=dx12BlitHdrSharpen pq=1 sharp=1 … ps=3096B
[dx12-blit] HDR10 CAS A/B probe: pqEnergy off=22.49 on=41.22 ratio=1.833 paperWhite=203 codes=[0.0, 0.3030303, 0.4281525, 0.51319647, 0.58064514]
[dx12-hud] pipeline ok rt=R10G10B10A2_UNORM fmt=24 … variant=dx12BlitHudHdr pq=1 … blend=premult-alpha
[dx12-hud] composite ok #1: hud=1280x720 backbuf=1280x720 world=direct blend=premult-alpha path=scaled pq=1
[dx12-blit] HDR10 HUD composite probe: over black=[0.2346041, 0.2864125, 0.17399804, 1.0] without HUD=[0.0, 0.0, 0.0, 1.0]
[dx12-blit] HDR10 PQ+CAS device health: removed_reason=0x00000000 debug_layer=true
[dx12-blit] HDR10 PQ+CAS validation: debug_layer=1 error_lines=0
[dx12-blit] HDR10 probe status: HDR: mode=2 ACTIVE | panel peak=465 nits min=0.000 | colourSpace=12 (RGB_FULL_G2084_NONE_P2020 (HDR10/PQ)) | paperWhite=203 nits | fmt=24 hdr=1
```

What the numbers prove: the five constant SDR sources quantize to 8-bit codes and map to
`[0, ~0.303, ~0.428, ~0.513, ~0.581]`, i.e. the ST 2084 reference for 203-nit paper white
(`sdr_to_pq`, ±4/1023); the curve is strictly increasing; a 0.5 SDR grey is **not** ~0.5 (PQ is
active, no double gamma); the HUD's premultiplied green over PQ black lands on the analytic
Rec.2020→PQ value; removing the overlay returns the world to PQ black; CAS raises the band-edge
energy by 83 % in PQ code space while flat band interiors keep their exact code.

**SDR CAS A/B** (`cargo test -p redstone-native --lib cas_sharpening_increases_high_frequency_energy_on_the_sdr_present -- --ignored --nocapture`):

```text
[dx12-blit] present mode: hdr=0 paperWhite=203 nits cas=0 sharpness=0.00 variant=dx12Blit (SDR copy fast path eligible)
[dx12-blit] present mode: hdr=0 paperWhite=203 nits cas=1 sharpness=1.00 variant=dx12BlitSharpen (SDR copy fast path bypassed)
[dx12-blit] pipeline ok rt=R8G8B8A8_UNORM fmt=28 … variant=dx12BlitSharpen pq=0 sharp=1 … ps=1816B
[dx12-blit] CAS A/B probe: edgeEnergy off=53.29 on=91.30 ratio=1.713 row=360 width=1280
[dx12-blit] CAS SDR A/B validation: debug_layer=1 error_lines=0
```

**FSR4 output → HDR10 PQ** (`cargo test -p redstone-native --lib the_fsr4_world_output_is_pq_encoded_on_the_hdr10_swapchain -- --ignored --nocapture`, needs `DX12_FSR4_DLL_DIR`):

```text
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 … provider='4.1.2' (51.92 ms)
[dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=1 reset=1
[dx12-blit] FSR4 output ring samples: centre=[64, 128, 191] left=[64, 128, 191] … (constant provider output)
[dx12-blit] HDR back buffer samples: x=638/640/642 [0.37829912, 0.42424244, 0.50635386, …]
[dx12-blit] FSR4 HDR10 sample: providerSDR=[64, 128, 191] backBufferPQ=[0.37830, 0.42424, 0.50635] expectedPQ=[0.37844, 0.42431, 0.50681]
[dx12-blit] FSR4 HDR10 validation: debug_layer=1 error_lines=0
```

The expected value applies the Rec.709→Rec.2020 matrix before PQ (a per-channel `sdr_to_pq` is only
correct for grey); the back buffer is within one 10-bit code on every channel and is visibly far
from the SDR values, proving the FSR4 world output is PQ-encoded, not copied.

All three probes: `removed_reason=0x00000000`, debug-layer ERROR/CORRUPTION lines 0. The probes also
found and fixed a pre-existing W3 validation error (ERROR 654: `CopyDescriptorsSimple` reading a
shader-visible heap); the blit now writes its SRV directly into a private ring, the oracle's
`blitBindRawTextureSRV` shape (`JNI-BRIDGE.md` §16.3).

### 8.8b The forced-HDR gate: what the 538/527 log actually is (W5.8b)

The first isolated forced-HDR run (23:02) shows in `latest.log`:

```text
[dx12] D3D12 self-test failed
java.lang.IllegalStateException: buffer copy readback mismatch at 1
com.mojang.renderpearl.api.device.BackendCreationException: DX12 self-test failed
Using graphics backend OpenGL, using drivers: 3.3.0 Core Profile Context 26.11.2.261114
```

That run **never rendered through DX12**: the backend failed its command-layer self-test (the known
compact-readback S5 residual, `JNI-BRIDGE.md` §7.2 gap 2) and Minecraft fell back to OpenGL. Its
validation sink (pid 15976) still records 538/527 pairs on *unnamed* resources — commands from the
partially initialised native session, not the PQ present (the sink's own diag has no surface/blit
lines for it).

The **valid** forced-HDR DX12 run (23:01, pid 5176) has **538 = 0**; its errors are 527 on the
**named** world targets (`dx12-tex#14` 857x482 fmt=51 depth, `dx12-tex#15` 857x482 fmt=6 colour) and
654/820. The 527 pairs are the capture/blit state bug fixed in §5.5 (the barrier's `Before` was
hard-coded `COMMON` while the frontend world pass was still open). The same 527 pair appears in
SDR runs with the shipped profile (276 on #14, 132 on #15) — it is not HDR-specific. The probe
`state::tests::a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean` now covers
same-encoder, inner-pass-on-top and cross-encoder orders and reports `error_lines=0`:

```text
[dx12-blit] cross-encoder pass/capture/blit frame 0..5 complete
[dx12-blit] cross-encoder pass/capture/blit device health: removed_reason=0x00000000 debug_layer=true
[dx12-blit] cross-encoder pass/capture/blit validation: debug_layer=1 error_lines=0
```

Remaining non-zero ids in a valid run are W2-wide, not present-path:

* **654** — `redstone-gpu::CommandContext::push_descriptors` copies a texture SRV from the session's
  shader-visible heap; a shader-visible heap is CPU write-only and cannot be a
  `CopyDescriptorsSimple` source. It fires for every textured draw of the game/shader-pack chain
  (the blit no longer uses that path). Fix: create the session heap with
  `CbvSrvUavHeap::create_with_cpu_mirror` and copy from the mirror — a `redstone-gpu` change.
* **820** — W2 render-pass clears use values that differ from the texture's creation-time
  `ClearHint` (the hint is derived from `(flags, format)` and is zero; the game clears the world
  target with its sky colour). It is a WARNING, present in SDR runs too (226 in the 14:50 SDR
  baseline). Fix: pass the Java clear value into `CreateCommittedResource` (Java/gpu scope).

### 8.9 FG resize-after-present in-client probe (documented; **not run in this task**)

This is the one FG path the GPU probes do not cover, and the reason the `quiesce()` change exists:
the old code destroyed the FG/swapchain contexts with no flush on a resize
(`PRIOR-ART-FFX-2026-12-14.md` F3/P0.3). The hidden-window `framegen_gpu` probe exercises
`shutdown` after presents (now through `quiesce`) but never recreates the pair; the native live
probe calls `drain_presents()` before its resize, so the "resize with presents still in flight"
state is not exercised by either. **This task ran no client and no GPU probe; this section is the
procedure and the expected evidence.** It is deliberately not an ignored test: the surface/COM
ownership the in-client path exercises only exists after `dx12ConfigureSurface` adoption.

**Procedure (client lane, one agent owns the instance):**

1. Deploy the build with the shipped `amd_fg=1` profile (or `DX12_AMD_FG=1`), plus the usual
   validation environment: `DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_LOG_VERBOSE=1`.
2. Enter the world and let at least **120 rendered frames** present (about 60 s at 2x) without
   pausing, so FFX's present thread has a real backlog.
3. Resize the window with a drag (or F11 fullscreen) so the client issues a different-size
   `dx12ConfigureSurface`; **do not** call `drain_presents`/`WaitForPresents` first.
4. Wait ~5 s (≥60 rendered frames at the new size), resize back, wait ~5 s, then quit normally.

**Expected `dll-diag.log` lines, once per resize (the new quiesce evidence).** The surface drops
its adopted reference first (`surface dropped its adopted FI swapchain reference`); the COM object
stays alive through the destroy because the runtime holds its own reference, and the runtime
releases that reference last. Then:

```text
[dx12-fg] quiesce begin: scope=pair fgContext=1 fiSwapchain=1 frameID=<N> order=[configure-disable,clear-callbacks,wait-presents,destroy-fg,destroy-swapchain,release-com]
[dx12-fg] quiesce: configure frameGenerationEnabled=false callbacks=null HUDLessColor=empty swapchain=0x… frameID=<N> -> OK (waits for proxy presents)
[dx12-fg] quiesce: callback state cleared before any destroy (no frame-generation callback can dispatch past this point)
[dx12-fg] WaitForPresents dispatch ok (safe teardown point)
[dx12-fg] DestroyContext(FG) done
[dx12-fg] DestroyContext(swapchain) done
[dx12-fg] quiesce: FI swapchain COM reference released (release-com)
[dx12-fg] quiesce done: scope=pair clean=1 executed=[configure-disable,clear-callbacks,wait-presents,destroy-fg,destroy-swapchain,release-com]
[dx12-fg] live surface detached for reconfigure: surface-owned swapchain restored
[dx12-fg] FI swapchain created in … ms: ctx=0x… buffers=4 fmt=…
[dx12-fg] LIVE FG surface attached: <new>×<new> fmt=… buffers=4 hwnd=0x…
```

`clean=1` is required. If the disable configure fails (`clean=0`), the following
`WaitForPresents` step is still the flush; capture the configure error text and the validation
stack, because the ordering is then the only protection.

**Expected counters** (the counters are cumulative for the runtime; compare per-epoch deltas around
each resize, and drain once inside the epoch before the snapshot):

| Counter | Expected | Why |
|---|---|---|
| `prepareFail` | `0` (no delta across either resize) | a failure means the recreate handed the new context bad inputs |
| `generated` | `> 0` in every post-resize epoch; target `delta(generated) == delta(rendered)` | interpolation is live after the recreate, not just the real-frame path |
| `presented` | `delta(presented) == delta(rendered) + delta(generated)` | the FI swapchain presents both classes internally |
| `hudCbPresents == hudCbCopies == hudCbDraws` | equal to the epoch's `presented` after a drain | the 4-slot HUD callback is re-armed on the new attach epoch; no mid-teardown callback |
| `hudShadowCopies` | `delta == delta(rendered)` | one copy per rendered frame |
| `hudFailures` | `0`; `hudMismatch == 0.00%` | a failure permanently falls back to the blit |
| validation | `error_lines=0` in the session; **no `921` / `OBJECT_DELETED_WHILE_STILL_IN_USE`**, no `Dx12CommandPool` destructor hang | the two documented failure modes the flush prevents |
| DRED | `removed_reason=0x00000000` | no device loss/TDR |
| `client-watch` | no 45 s stall, frame/log progress across both resizes | distinguishes a hang from an error |
| `[dx12-fg] stats` | `uplift` 1.90-2.10x, `prepareFail=0`, `interpolation=on` | steady state after both resizes |

**What would settle it:** one factory-client run of the procedure, with the `quiesce begin/done`
pair present exactly twice (`clean=1`), validation `error_lines=0` and the counter deltas above. If
`#921` appears, record whether the preceding quiesce line says `clean=0` (disable configure failed)
or `clean=1` (the flush ran but the surface still held a reference) — that separates the FFX order
from the surface/COM ownership as the cause.

## 9. Implemented vs deferred, and the exact W2 gaps

### 9.1 Deferred in this milestone

Deferred in this milestone, with the blocker:

1. **In-game acceptance**: the native blit path is offscreen-verified with a real swapchain and
   validation-clean, but no Minecraft client was launched in this task. The acceptance gate is the
   lead's factory-client run (§10) showing `[dx12-fsr] blit-path dispatch ok #…` and no double
   dispatch.
2. **Crate placement deviation**: manifest §5 names `redstone-rt::frame_capture`; this task's write
   scope put `capture.rs` in `redstone-ffx` instead. The six JNI aliases are kept and the module is
   neutral, so moving it into `redstone-rt` in W6 is a mechanical move, not a rewrite.
3. **Build-time DXC dependency**: the catalog-owned MV shader is compiled by `dxc.exe` from
   `redstone-shaders/build.rs` (not `ffx/build.rs` since the 2026-12-14 audit). Without DXC the
   catalog's `MvCs` artifact is absent, `CaptureError::ShaderUnavailable` is reported once, and FSR4
   falls back to the bilinear path; both builds still succeed.
4. **Present fallback breadth**: it reuses the caller's open encoder (Java's shared encoder) and
   does **not** create a dedicated encoder like the oracle; a present-only frame with no open list
   returns `false` and uses the normal present. It also does not composite `hud_native` (the blit
   path owns that ordering); a no-blit frame with `hud_native=1` keeps the GUI in the main target
   fallback rather than the native overlay.
5. **Motion policy**: the frozen `rt_motion_policy` (max/p99 camera-motion reset, graduated relax,
   per-stage reset pulses) is ported in `redstone-ffx::motion` and owned by `FrameCapture`; NRC
   consumes the shared pulse (the `teleport(motion)` reset branch, §9.4). FSR4 still resets on
   config change, first frame, `dx12DlssReset` (level/size/camera jump from Java) and synthetic-MV
   frames; moving FSR4/FG/denoise onto the shared pulse is W6 capture-placement work.
6. **Unused capture API**: `dx12DlssSetExternalCapture` and the motion snapshot/reset-pixel helpers
   have no Java native in ABI v1 and are intentionally not exported; FSR4 does not need them.
7. **Upscale params/CAS — delivered (W5.8)**: `dx12SetUpscaleParams` records mode/sharpness
   (clamped) and selects the CAS fullscreen variant on the non-upscaler present
   (`upscale_mode=1 && sharpness>0`, `psoSharpen`/`psoHdrSharpen`), never over an FSR4 output.
   FSR4's own sharpening remains off (no JNI field, shipped `enableSharpening=false`).
8. **FG HUD callback / in-game acceptance**: the live surface, FI swapchain adoption, per-frame
   `PrepareV2`, interpolation callback, resize and fallback are wired and offscreen-proven (§8.2),
   and the present callback now copies the frame and composites the HUD after interpolation on
   every presented frame (§6.9/§8.3). What remains is the lead's in-game soak (§10), the HDR10 FG
   variant, and the `ui` route. Ray Regeneration's provider/context/status/smoke-test are wired and
   offscreen-proven (§8.4), and its live prepare/resolve/denoiser dispatch exports are wired
   (W5.6, §8.6). Radiance Caching's provider/context/contract/prewarm/shutdown **and the live A–D
   frame path** are wired and offscreen-proven (§8.5/§8.7); what remains is the in-world `rt_nrc=1`
   acceptance run (§12).
9. **Recreate/resize paths**: context recreate (1920x1080 → 4K) and output-ring resize are
   implemented with `device.wait_idle`, but the probe uses 1280x720 so they are not exercised.
10. **HDR — delivered for the surface present (W5.8)**: the FSR4 output ring is the world format
    (RGBA8), so an HDR10 back buffer always takes the sampled blit; `psoHdr`/`psoHdrSharpen`/
    `psoHdrHud` apply sRGB→Rec.2020 ST 2084 PQ at the pushed paper white, and the
    `dx12SetHdrConfig`/`dx12GetHdrStatus` ABI is wired (§8.8). **Still deferred:** the HDR10
    **Frame Generation** path (PQ FI swapchain + PQ HUD in the present callback, §9.2).
11. **Java-side capture gate**: if the next client run logs `[dx12-capture] begin active=true` but
    never `called`, `DlssFrameCapture.captureWorldDepth()` returned before JNI
    (`frameActive`/`matricesReady`/shared encoder/surface/depth/camera). Fixing that requires a
    Java-side log or changing the call order; it is outside this task's write scope.

`ForeignDispatch` (public `redstone-gpu` API) supplies the rebind guard. The W5.3b surface work
added narrow `redstone-gpu` support: `SwapChain::adopt_external`/`is_external`,
`SwapChainFormat::from_dxgi`, and `Surface::{adopt_external_swapchain,
release_swapchain_for_external, release_external_swapchain, restore_created_swapchain,
is_external_swapchain}`. Nothing else in the GPU layer changed.

### 9.2 W5.3c HUD callback: implemented, and what remains

The W5.3b surface work needed no redesign (the narrow
`adopt_external_swapchain`/`restore_created_swapchain` pair on `gpu::Surface` was sufficient):
`Surface` adopts the FFX `IDXGISwapChain3` with descriptor validation and a rebuilt
back-buffer/RTV/fence table; `configure_surface` releases/creates/adopts under device idle and
restores the surface-owned swapchain on every failure; a live resize detaches in the safe order;
and `blit_surface` runs `framegen_prepare_frame` (capture lookup, `PrepareInputs`, dispatch inside
`ForeignDispatch`, one prepare per capture frame) at every world-path tail. The
`FrameGenCallback` dispatches the interpolated frame and the counters stay truthful
(`presented = rendered + generated`, app presents separate).

W5.3c adds the present callback on top of that (details 6.9, evidence 8.3):

* `FgHudState` owns the HUD PSO/root signature, a dedicated SRV heap (4 shadow slots + one
  synthetic self-test slot), an RTV heap, a private fence, and the atomics the callback shares
  with the present thread;
* arming is a real 16x16 copy+HUD compose read back and compared to `(0,128,128,255)`; any error
  leaves the route permanently failed and the blit keeps the HUD;
* the game queue copies the live GUI texture into a 4-slot shadow ring each prepared frame, and
  the callback samples the last completed slot (never the Java-owned target);
* the callback copies `currentBackBuffer -> outputSwapChainBuffer`, draws the premultiplied HUD
  with the callback's own command list, restores the descriptor states, and never touches the
  swapchain or the bridge lock;
* the blit composites the HUD only while `composites_hud()` is false, so there is no double HUD
  and no HUD-less frame.

**W5.8d — HDR10 FG (implemented, offscreen-proven):**

* the FFX-created ForHwnd FI swapchain gets `SetColorSpace1(12)` (PQ/P2020) right after creation,
  before the FG context (`framegen.rs::apply_pq_color_space`, mirroring `hdrApplyColorSpace`). The
  support check is the oracle's; a rejection destroys the swapchain context, latches
  `hdr_rejected` (`amdFgHdrUnsupported`) and the plain HDR10 swapchain stays;
* the present callback uses the `HudHdr` pipeline with `b1 = { paperWhiteNits, 0, hdrEnabled=1, 0 }`
  from its own upload block; the compose path is variant-agnostic, so SDR stays byte-identical;
* the arming self-test creates `R10G10B10A2` world/output scratch, clears the world with the PQ
  code of blue, composites the SDR premultiplied-green HUD through the real `HudHdr` PSO and
  compares 10-bit codes against `pq(green)·0.5 + pq(blue)·0.5` (tolerance 6/1023);
* `framegen_attach` no longer refuses HDR10; `hdr_max_nits` (the PQ peak for
  `minMaxLuminance[1]`) is `max(paperWhite, 1000)` because `gpu::Surface` does not expose the
  probed panel peak (documented risk, §16.4 JNI-BRIDGE).

Probe evidence (RX 9070 XT, `DX12_DEBUG_LAYER=1`, `DX12_DRED=1`):

```text
[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 (colourSpace=12, frame generation HDR ready, peak=1000 nits)
[dx12-hdr] gpu probe: FI swapchain colourSpace=12 (PQ/P2020; R10G10B10A2) applied before the FG context
[dx12-fg] gpu probe stats: rendered=8 generated=8 presented=16 presents=8 prepareOk=8 prepareFail=0 active=1 interpolation=on
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=24 + FG context + 8 PrepareV2 presents provider='4.0.2'
[dx12-fg] HUD present callback ARMED by compose self-test: 16x16 copy+HUD draw, mismatch=0.00% (limit 0.01%) pso=.. pq=1 paperWhite=203 nits
[dx12-fg] PQ HUD probe: mismatchPpm=0 copies=3 draws=3 presents=3 shadowCopies=1 armed=1 pixelCode=[132, 41, 70, 221]
[dx12-blit] PQ HUD validation: debug_layer=1 error_lines=0
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=28 + FG context + 8 PrepareV2 presents provider='4.0.2'
```

Remaining here:

* **In-game acceptance**: the lead runs the forced-HDR FG 140 s gate below; this task launched no
  client.
* **`hdr_max_nits`**: the panel peak is not exposed by `gpu::Surface`, so the PQ peak is the paper
  white bounded by the oracle's 1000-nit fallback. A display with a >1000-nit peak would need the
  probed `HdrOutput.max_luminance` threaded into `SwapChainRequest`.
* **`ui` route**: registering the HUD as the swapchain's `uiResource` is not implemented;
  `DX12_FG_HUD=ui` degrades to the blit with one log line.
* **Counters across a live resize**: they are per FG attach epoch (the pair is destroyed and
  recreated); the soak has no resize, so the gate equality holds for the session.

**Forced-HDR FG 140 s gate** (repo root; this task launched no client):

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.8d forced-HDR FG 140 s gate" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native|amd_fg|hdr|rt_shadows|rt_denoise|rt_hand_denoise|rt_nrc|upscale_mode)=' }
$lines += 'render_scale=67','hud_native=1','amd_fg=1','hdr=2','rt_shadows=1','rt_denoise=1','rt_hand_denoise=1','rt_nrc=1','upscale_mode=0'
Set-Content -Path $cfg -Value $lines
Remove-Item .\dll-diag-validation.log -ErrorAction SilentlyContinue
python factory/cli.py client launch --instance DX12-26.4-factory --json
Start-Sleep -Seconds 140
python factory/cli.py client status --json
python factory/cli.py client stop --json
```

Acceptance: `latest.log` shows `Using graphics backend DX12` (a GL fallback invalidates the run);
`[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 (colourSpace=12 …)`, `[dx12-fg] LIVE FG surface
attached … fmt=24`; the last two `[dx12-fg] stats:` lines show `uplift=2.00x`, equal
`hudCbPresents`/`hudCbCopies`/`hudCbDraws` deltas, `hudMismatch=0.00%`, `prepareFail=0`; the
validation sink has 0 `id=527`/`id=538` (654/820 are the documented W2 debt). The SDR regression is
the same block with `'amd_fg=1','hdr=0'` (and the existing §10 soak acceptance unchanged).

### 9.3 W5.4 Ray Regeneration: implemented vs deferred

Implemented and offscreen-proven (§8.4): the signed denoiser provider load + version enumeration,
the dominator-light context, the common + chained signal descriptors, the SEH-guarded dispatch, the
frame-index/reset contract, the depth-guide rejection, the honest JNI
`dx12RtDenoiseConfigure`/`Status`/`SmokeTest`, and the two-phase synthetic readback.

Deferred, with the blocker:

1. **Live dispatch (W5.6, done)**: `dx12RtDenoiseDispatch`/`RadianceDispatch` are wired on the
   game's open list, using the shared G-buffer guides when the pass is ready and the FSR4 capture
   depth/MV for the legacy fallback. `dx12RtDenoiseRadianceStats` reads the radiance ring back.
   The exact route selection and the record order are in §8.6; the only remaining live risk is the
   in-game acceptance run.
2. **Prepare/resolve shaders (W5.6, done)**: `rr_prepare`, `rr_gbuffer_prepare` and
   `rr_gbuffer_resolve` are authored `.hlsl` files in `renderer/crates/shaders/hlsl/` and compiled
   to build-time `cs_6_0` DXIL artifacts (`SHADERS.md` §5). `rr_prepare` stays verbatim; the
   G-buffer pair is a documented gated rewrite since 2026-12-14 (`DX12_RT_COMPOSITE=1`, default
   off keeps the old albedo-modulated model; see `docs/RT-COMPOSITE-2026-12-14.md`).
3. **Direct-diffuse route (W5.6, done)**: the G-buffer prepare writes `signalRad`, the denoiser runs
   `DIRECT_DIFFUSE`, and the resolve divides by the expected lit radiance and applies the sky
   sentinel. Default: `albedo*N·L*sun` / `dot(albedo, reference)` in radiance mode. With
   `DX12_RT_COMPOSITE=1`: the unmodulated radiance (`N·L*vis*sun` / RTGI radiance) and the
   albedo-free expected model (`3*N·L*sun` / channel sum of the reference).
4. **NRC**: the source resync landed in W5.4; W5.5 landed the provider/context, the 44/12/4
   `BufferContract` and a synthetic inference dispatch (§9.4). The A–D stages, the live composite
   and the diag readback remain deferred.
5. **RR acceptance gate**: the manifest's `resolved/raw = 0.93 ±0.03` / radiance-coverage gate is a
   *live* measurement; the synthetic chain now preserves the mean (`0.997` at 640x360) but that is
   not the in-game gate. The client command below is the acceptance run.

### 9.4 W5.5/W5.7 Radiance Caching: implemented vs deferred

Implemented and GPU-proven (§8.5, §8.7):

* the signed `amd_fidelityfx_radiancecache_dx12.dll` + loader side by side through the data-driven
  search order, `ffxQuery(GetVersions)` (`0.9.0`, provider id `0xaad1a2ce00009000`), the provider
  message hook, and a real `FFX_RADIANCECACHE_VERSION` (`0x00009000`) context with a **heap-owned**
  descriptor chain, flags `0` (no `TRY_FORCE_WMMA`), created on a named worker thread;
* `NrcConfig` — the complete `NrcGiConfig` port (defaults + `nrcGiConfigure` clamps) and the 22-value
  `dx12NrcConfigure` mapping;
* grid/capacity planning that reproduces the frozen engine's numbers exactly
  (`857x482 -> grid 429x241 = 103,389`, `capacity 260,864/2,048`; `1280x720 -> 578,304/2,048`);
* `BufferContract` + `ProviderBuffer` — the five provider buffers at the documented 44/12/4 B
  layout, explicit stride, `Height == 1` handling, read-back and D3D12 `Width` assertions, typed
  rejection, compile-fail doctest (§4);
* the inference/training dispatch through the SEH guard, the UAV barrier + copy readback, the
  sentinel/guard analysis and the determinism check;
* **the seven per-entry `cs_6_5` artifacts** in `redstone-shaders` (one `-E <entry>` compile each,
  looked up by `find_shader_entry(ShaderId::NrcGi, entry)`; catalog tests pin the seven names and a
  ±10% size band against the oracle's runtime compiles, `SHADERS.md` §2);
* **the live A–D frame path** (`NrcRuntime::record_frame`): the frozen record order on the caller's
  `CommandContext`, the 544 B `NrcGpuParams` cbuffer (frozen offsets), the CBV+2-table root
  signature with 19 descriptors, per-size working buffers (`heldTarget`/`heldPrev`/`gridSlot`/
  `heldSlot`/`trainSlot`/`metric`/`gridGeom`/`gridVis`/`giCalib`), the scene-box/reset/learning-rate
  heuristics **including the shared motion pulse**, and the host-side calibration reduction
  (`kAmb`/`kSun`/`ratio`/region means) from the polled readback;
* the JNI surface: `dx12NrcConfigure` records/clamps; `dx12NrcPrewarm` starts the worker (and
  refuses without a session device); `dx12NrcEnsure` allocates the five buffers and binds the
  contract, returning `false` while the worker compiles and logging a typed failure once;
  `dx12NrcStatus` polls and never claims more than exists; `dx12NrcFrame` resolves the four texture
  handles + TLAS + 86-float camera block and records the chain; `dx12NrcDiag` returns the frozen
  33-float array; `dx12NrcShutdown` drains the device and destroys the context, keeping the signed
  DLL loaded (`PORTING-MANIFEST-ffx.md` §8);
* **the shared camera-motion metric and reset pulse**: `rt_motion_policy`'s frustum-lattice metric
  (4/8/16-block planes, p99, render-height scaling, convention-free NDC-z discovery) and its
  per-stage policy (hysteretic latch, graduated `relax`, `cooldown_frames`) are `redstone-ffx::motion`,
  computed once per capture from the exact `curVP`/`prevVP`/`invVP` the MV shader used
  (`FrameCapture::record`) and queried by NRC as `NrcFrameInputs::motion_reset`. This enables the
  frozen `teleport(motion)` branch (`motion && cameraDelta > 4` blocks), the shared cooldown
  suppression counter/log, the `DX12_RT_DENOISE_MOTION_{RESET,SOFT,COOLDOWN}` overrides and the
  resolution scaling; a fast look-around produces the pulse but no translation and therefore never
  invalidates the world-space cache.

**Reset-cadence evidence (2026-12-14, warm all-on).** The A/B left NRC at **4 resets on the frozen
C++ oracle vs 2 in the port** for the same warm scene. The oracle's own log names the missing class:
`RESET #3 at frame 395: reason=teleport(motion) detail=8.4789 … motion=1` — an 8.48-block pose
relocation inside an unchanged scene box, below the 16-block `camera-jump` threshold, caught only by
the shared pulse. The port now takes that branch: CPU tests pin the metric (static camera = exactly
0 px; rotation and translation > 0; the metric doubles at 1440p), the policy (latch/hysteresis, one
reset per 6-frame cooldown, graduated relax) and the NRC decision (pulse alone does not reset; pulse
plus `cameraDelta > 4` does; cooldown suppression is counted and logged). The in-world before/after
is the warm dynamic all-on bench pair in §10 item 7; this task launched no client.

Deferred, with the blocker:

1. **In-world acceptance**: the live path is GPU-proven offscreen but has not run inside Minecraft;
   §12 is the exact lead command and gate. The host's own number is
   `counterInference == grid + holdout + training` (the manifest's `== gridCount` shorthand omits
   the traced sets).
2. **Local block lights**: `LightMisc.x` is always 0 in this milestone, so `LocalLights()` returns
   0; wiring the frozen `rtx_lights` block (8 nearest lights) is a follow-on, not an A–D risk.
3. **Pulse consumers beyond NRC**: the shared metric/policy is live (one pulse per captured frame,
   owned by `FrameCapture`) and NRC consumes it, but FSR4, frame generation and the hand denoiser
   still reset on their own latches / `dx12DlssReset`. Moving them onto
   `FrameCapture::take_motion_reset` is W6 capture-placement work (the same ordering the FG attach
   and the `ui` route touch). No JNI export changed: the frozen `ngxDlssMotionSnapshot` /
   reset-pixel helpers were internal C++ APIs with no Java native, so the 199-export ABI is
   unchanged.
4. **Capacity-defining config changes**: `res_div`/`train_samples`/`holdout_samples` are baked into
   the provider at create time; `ensure`/`record_frame` return `ContextRecreateRequired` when the
   current render needs more records than the context was created for. A full recreate-under-idle
   loop is the same shape RR already documents. A `dx12NrcShutdown` that races the context worker
   logs once and detaches; the worker holds its own device reference, so the only cost is one
   provider context leaking until process exit (the frozen host had the same bound).
5. **`dx12NrcIndirectGain`**: returns the user gain (frozen `nrcGiIndirectGain`). The Stage-D2 terms
   already bake the gain in, so the Java composite must not scale by it again.
6. **The NRC acceptance gate's image part** (held-out `relL1` falling, mean-preserving composite) is
   a *live* measurement. The offscreen probe validates the chain, counters, canary, finite targets
   and calibration plumbing, not image quality or convergence.

## 10. Next W5 step

1. **In-game 140 s soak (lead; this task launched no client)**: run the factory client at
   `render_scale=67`, `hud_native=1`, `amd_fg=1`, `hdr=0` (the FG HUD callback is verified on the
   SDR swapchain) and verify the gate in the block below. Then run the W5.8 HDR acceptance
   (`hdr=1` or `hdr=2`, `amd_fg=0`) and check the `[dx12-hdr]`, `[dx12-blit] present mode:` and
   `[dx12-hud] composite ok … pq=` lines (`FFX.md` §8.8 lists the expected values).
2. **HDR10 FG (still deferred)**: PQ FI swapchain (`SetColorSpace1(PQ/P2020)` before the context
   create) + a PQ present-callback HUD. W5.8 delivered the **blit** PQ HUD (`psoHdrHud`
   equivalent), which is what runs today because `framegen_attach` refuses HDR10; opening the FG
   gate needs the callback's PQ PSO/self-test and the FI colour space.
3. **Motion policy (ported) + capture placement (W6)**: `rt_motion_policy` is live in
   `redstone-ffx::motion` and NRC consumes the pulse; decide whether `capture.rs` moves into
   `redstone-rt` as the manifest names it and whether FSR4/FG/hand-denoise move onto
   `take_motion_reset`.
4. **`ui` route (optional)**: register the HUD as the swapchain's `uiResource` and A/B it against
   the callback route; `DX12_FG_HUD=ui` currently degrades to the blit.
5. **RR live path (W5.6, done offscreen)**: the three shaders are build-time artifacts, the
   G-buffer/capture routes are wired, and the three JNI dispatch exports are live. What remains is
   the **in-game acceptance run** (the command below with `rt_denoise=1`) and the legacy-route GPU
   validation if a client ever runs without a ready G-buffer.
6. **NRC in-world acceptance (the immediate W5.7 follow-on)**: run the §12 factory command with
   `rt_nrc=1`, then verify `NrcCache: provider/context/contract ready`, the `[dx12-nrc-gi] frame 1`
   line, the periodic `metric f=`/`gi f=` lines, and the Java `nrc diag:` line (counters, canary,
   `relL1` trend, `ratio`). The offscreen chain is green (§8.7); the in-world gate is the image
   part (`relL1` falling over a run, mean-preserving composite, no DEVICE_HUNG/TDR). The remaining
   non-image follow-on is the local-light block (§9.4 item 2); the shared motion pulse now feeds the
   reset decision and its other consumers are §9.4 item 3.
7. **Warm dynamic reset-cadence A/B (lead; this task launched no client)**: the normal-animation
   parity scenario with the full stack (not `tick freeze`), the same pair that produced the 4-vs-2
   resets. Read `[dx12-nrc-gi] RESET #… reason=…`, the suppression line and the per-stage
   `[dx12-motion]` pulse lines from `dll-diag.log`; compare `resets`, `drift` and the GI ratio in
   the `metric f=` lines.

   ```powershell
   # C++ oracle leg
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
     -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -Tag cpp-warm-allon `
     -PidScoped -InstanceId DX12-26.4-factory -NoBuild `
     -DllPath native\out\dx12_mc.dll `
     -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0"

   # Rust leg (the same command, Rust DLL + tag)
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
     -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -Tag rust-warm-allon `
     -PidScoped -InstanceId DX12-26.4-factory -NoBuild `
     -DllPath renderer\out\dx12_mc.dll `
     -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0"
   ```

   `nrc_gain=25`, `upscale_mode=0`, `rt_shadow_strength=55`, `rt_sun_angle=0.267` and
   `rt_samples=4` are the instance/profile values of the recorded pair; the harness pins the last
   three and the instance keeps the first two.

**After W5.8**: CAS sharpening and the HDR10 present (world, FSR4 output and the blit HUD) are
implemented and offscreen-proven (§8.8); `dx12SetHdrConfig`/`dx12GetHdrStatus` are wired. What
remains of the presentation story is **HDR10 Frame Generation** (PQ FI swapchain colour space + a
PQ present-callback HUD, gated at `framegen_attach` today) and the **in-world `hdr=1` visual gate**
(the queue for that is `bench.ps1` profile + `hdr=1`, `DX12_HDR=1`, a real HDR-enabled panel; this
task had no client). The next W6 step is the live in-world acceptance: run the factory client with
`render_scale=67`, `hud_native=1`, `hdr=1` (and a second run with `hdr=2` for the forced path),
confirm `[dx12-hdr] hdr=auto|force: HDR10 swapchain … colourSpace=12`, the `[dx12-blit] present
mode: hdr=1 …` line, `[dx12-hud] composite ok … pq=1`, and 0 `error=` in the validation sink; then
`amd_fg=1` only after the PQ FI swapchain lands.

**W5.8b 527 gate — SDR first, then forced HDR** (repo root; the implementing task launched no
client — these are the lead's commands). The SDR run is the one that exposed the 276/132 527 pairs
with `rt_shadows=1, rt_denoise=1, rt_nrc=1, amd_fg=1, hdr=1`; run it first because it needs no HDR
panel and it exercises the same capture/blit sequence.

*SDR (hdr=0 — forces an SDR swapchain even if Windows HDR is on):*

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.8b SDR 527 gate" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native|amd_fg|hdr|rt_shadows|rt_denoise|rt_hand_denoise|rt_nrc|upscale_mode)=' }
$lines += 'render_scale=67','hud_native=1','amd_fg=1','hdr=0','rt_shadows=1','rt_denoise=1','rt_hand_denoise=1','rt_nrc=1','upscale_mode=0'
Set-Content -Path $cfg -Value $lines
Remove-Item .\dll-diag-validation.log -ErrorAction SilentlyContinue
python factory/cli.py client launch --instance DX12-26.4-factory --json
Start-Sleep -Seconds 40
python factory/cli.py client status --json
python factory/cli.py client stop --json
```

*Forced HDR (hdr=2, FG off):* same block with `'amd_fg=0','hdr=2'`.

Then (both runs):

Expected in `latest.log` (Prism instance) and the repo-root sinks:

1. `Using graphics backend DX12` and **no** `D3D12 self-test failed` / `buffer copy readback
   mismatch`. A GL fallback invalidates the run: that is the 23:02 run, which never rendered through
   DX12 (its 538/527 sink is not evidence for the present path).
2. `dll-diag.log`: `[dx12-hdr] hdr=force: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=12 …)`,
   `[dx12-blit] present mode: hdr=1 … variant=dx12BlitHdr`, `[dx12-hud] composite ok … pq=1`.
3. `dll-diag-validation.log`: `(Select-String -Path .\dll-diag-validation.log -Pattern 'id=538').Count`
   and `-Pattern 'id=527'` must both be **0** (the W5.8b cross-context fix). `id=654` and `id=820`
   are **not** expected to be 0 yet: 654 is the W2 `push_descriptors` shader-visible-heap copy
   (every textured game draw) and 820 is a clear-hint WARNING; both are W2/Java-scope and appear
   in SDR runs too (§8.8b).

Exact factory-client soak command (repo root; run it from a checkout with the W5.3c commit and
`renderer/out/dx12_mc.dll` built). It acquires the client lease, installs the DLL, writes the
profile, launches, soaks for **140 s**, stops, and leaves both logs for the greps below.

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.3c FG HUD 140 s soak" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native|amd_fg|hdr)=' }
$lines += 'render_scale=67', 'hud_native=1', 'amd_fg=1', 'hdr=0'
Set-Content -Path $cfg -Value $lines
python factory/cli.py client launch --instance DX12-26.4-factory --json
Start-Sleep -Seconds 140
python factory/cli.py client status --json          # must report the client alive here
python factory/cli.py client stop --json
```

Acceptance (from the last two `[dx12-fg] stats:` lines, which are emitted every ~5 s while the live
FI surface presents; `dll-diag.log` is at the repo root because the factory sets
`DX12_WORKSPACE=<repo>`). The FI swapchain presents on its own thread, so `hudCbPresents` can lag
`presented` by the frames still in flight; over a 5 s interval the **deltas** must be equal, which
is the steady-state form of `copies == draws == presents == presented`:

```powershell
$stats = (Select-String -Path .\dll-diag.log -Pattern '\[dx12-fg\] stats:').Line
if ($stats.Count -lt 2) { throw 'fewer than two stats lines (client did not run the live FG path)' }
$last = $stats[-1]; $prev = $stats[-2]
$last
function Field($line, $name) { [int][regex]::Match($line, "$name=(\d+)").Groups[1].Value }
$presented = Field $last 'presented'; $cbs = Field $last 'hudCbPresents'
$copies = Field $last 'hudCbCopies';   $draws = Field $last 'hudCbDraws'
$dPresented = $presented - (Field $prev 'presented')
$dCbs       = $cbs - (Field $prev 'hudCbPresents')
if ($last -notmatch 'uplift=2\.00x')      { throw 'uplift is not 2.00x' }
if ($last -notmatch 'prepareFail=0')      { throw 'prepareFail != 0' }
if ($last -notmatch 'hudRoute=callback')  { throw 'HUD callback route not active' }
if ($last -notmatch 'hudMismatch=0\.00%') { throw 'HUD mismatch != 0.00%' }
if ($last -notmatch 'hudFailures=0')      { throw 'HUD callback failures' }
if ($copies -ne $cbs -or $draws -ne $cbs) { throw 'copies/draws/presents differ' }
if ($dPresented -ne $dCbs)                { throw "steady-state delta mismatch: +$dPresented presented vs +$dCbs callbacks" }
if ($presented - $cbs -gt 8)              { throw "callback lag too large: $presented vs $cbs" }
if ((Select-String -Path .\dll-diag.log -Pattern '\[dx12-fg\] HUD present callback ARMED').Count -lt 1) { throw 'HUD never armed' }
if ((Select-String -Path .\dll-diag.log -Pattern 'DEVICE_HUNG|DEVICE_REMOVED|887A0006|TDR').Count -gt 0) { throw 'device loss/TDR' }
$instance = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft"
if ((Select-String -Path "$instance\logs\latest.log" -Pattern 'DEVICE_HUNG|DEVICE_REMOVED|887A0006|TDR').Count -gt 0) { throw 'device loss in latest.log' }
```

The stats line also shows `uplift=2.00x` only while the provider is actually interpolating; over
140 s at `render_scale=67` it should hold on every line after the first few. Freeze check: the
stats line appears every ~5 s, so the last two lines must be within ~10 s of the stop, and
`client status --json` must have reported the PID alive at 140 s (a stall > 45 s would also fail
the factory's `client-watch.ps1 -FreezeSec 45`). The `LIVE FG surface attached` / `ARMED` /
`hudRoute=callback` lines prove the route ran; `hudMismatch=0.00%` is the compose self-test measured
at arm time. `amd_fg=0` is unaffected: the blit still composites the HUD and no callback is
registered (W5.2 path unchanged; covered by the native probes).

## 11. Verification commands

From `renderer/` unless noted:

```text
cargo fmt --all -- --check
cargo test -p redstone-ffx --lib                    # 79 tests (+ 1 compile-fail doctest)
cargo test -p redstone-native                        # 65 passed, 17 GPU-ignored (W5.8 + W5.8b + W5.8d probes)
cargo test -p redstone-shaders                       # 24 lib + 12 catalog + doctest
cargo test --workspace                               # all pass (GPU tests ignored; +NRC doctest)
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace
cargo test -p redstone-native --lib the_hdr10_present_writes_the_pq_curve_and_cas_energy -- --ignored --nocapture
  # forced HDR10 PQ curve + HDR CAS A/B + PQ HUD composite (§8.8); DX12_HDR=2, debug layer + DRED
cargo test -p redstone-native --lib cas_sharpening_increases_high_frequency_energy_on_the_sdr_present -- --ignored --nocapture
  # SDR CAS A/B on a synthetic band edge (§8.8)
cargo test -p redstone-native --lib the_fsr4_world_output_is_pq_encoded_on_the_hdr10_swapchain -- --ignored --nocapture
  # FSR4 output -> PQ back buffer against the provider's own SDR values (§8.8); needs DX12_FSR4_DLL_DIR
cargo test -p redstone-native --lib a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean -- --ignored --nocapture
  # cross-context world pass/capture/blit state ordering (§8.8b); needs DX12_FSR4_DLL_DIR
cargo test -p redstone-native --lib the_forced_hdr_null_source_clear_and_present_is_validation_clean -- --ignored --nocapture
  # forced-HDR null-source clear/present state (§8.8b)
cargo test -p redstone-native --lib the_hdr10_present_callback_hud_arms_and_composes_in_pq -- --ignored --nocapture
  # HDR10 present-callback HUD: PQ arming self-test + 3 counted composes (§9.2 W5.8d)
cargo test -p redstone-ffx --test framegen_gpu framegen_hdr10_for_hwnd_swapchain_context_and_prepare -- --ignored --nocapture
  # PQ/P2020 FI swapchain + HDR FG context + 8 PrepareV2 presents (§9.2 W5.8d)
cargo test -p redstone-ffx --test framegen_gpu framegen_for_hwnd_swapchain_context_and_prepare -- --ignored --nocapture
  # SDR FG regression: identical counters on fmt=28
cargo test -p redstone-ffx --test capture_gpu -- --ignored --nocapture   # GPU lease
cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture      # GPU lease + DLL dir
cargo test -p redstone-ffx --test framegen_gpu -- --ignored --nocapture  # GPU lease + DLL dir
cargo test -p redstone-ffx --test rayregen_live_gpu -- --ignored --nocapture  # GPU lease + DLL dir (section 8.6)
cargo test -p redstone-ffx --test rayregen_gpu -- --ignored --nocapture  # GPU lease + DLL dir (§8.4)
cargo test -p redstone-ffx --test radiance_cache_gpu -- --ignored --nocapture  # GPU lease + DLL dir (§8.5)
cargo test -p redstone-ffx --test radiance_cache_live_gpu -- --ignored --nocapture  # GPU lease + DLL dir (§8.7)
cargo test -p redstone-native --lib ray_regen_smoke_test_runs -- --ignored --nocapture
  # the JNI-path smoke test on a real session device; must leave rayregen.is_active() == false
cargo test -p redstone-native --lib ray_regen_live_bridge -- --ignored --nocapture
  # the JNI-path live direct-diffuse chain on a synthetic G-buffer; dispatches=3, radiance coverage=100%
cargo test -p redstone-native --lib nrc_prewarm_ensure_bind_contract_and_shutdown -- --ignored --nocapture
  # the JNI-path radiance-cache wiring on a real session device (§8.5); destroys its context
cargo test -p redstone-native --lib the_native_framegen_live_path_prepares_and_interpolates -- --ignored --nocapture
cargo test -p redstone-native --lib the_surface_restores_its_own_swapchain_after_a_released_fi_attach -- --ignored --nocapture
  # the first probe is the HUD present-callback gate too (§8.3): epoch-1
  # hudCbPresents == hudCbCopies == hudCbDraws == presented, hudMismatch=0.00%,
  # hudFailures=0, compose pixel ~[0,128,127,255], validation corruption=0 error=0, DRED 0
powershell -NoProfile -ExecutionPolicy Bypass -File ..\scripts\build-renderer.ps1
python tools/abi/gen_abi.py --verify-dll out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
```

The probe tests are `#[ignore]` so `cargo test --workspace` never touches the GPU; run one only with
the GPU lease and `DX12_FSR4_DLL_DIR` set. `DX12_FG_HUD=blit` (or `off`/`0`) is the A/B control:
it keeps the pre-interpolation HUD and registers no present callback; the default `callback`
route is the one the probe asserts. The **W5.8d build** (HDR10 FG) produced a
2,667,520-byte `dx12_mc.dll`, `sha256(0b9b6d9a1c3877dc13f2ea31906103d50710a64124c781804a96f7e18dc407e0)`; exports are unchanged
at 199 (`missing=0 extra=0`), so the JNI ABI is
untouched. The first NRC context create measured **17.96 s** on the RX 9070 XT; with the driver's
shader cache warm the same probe takes ~0.1 s (67.1 ms create). A cold probe run is ~18 s, not
because of any soak.

## 12. In-world NRC acceptance run (lead; this task launched no client)

Prerequisite: the W5.7 `renderer/out/dx12_mc.dll` installed in the factory instance, a quiet
machine, and the factory client lease. The NRC chain is offscreen-green (§8.7); this run is the
image/acceptance gate. Run it from the repo root, **without `rt_denoise`** first (the NRC chain only
needs the depth buffer + chunk TLAS; `rt_shadows=1` keeps the RT path and its TLAS warm), and with
`render_scale=100` so the composite is 1:1.

```powershell
python factory/cli.py lease acquire --kind client --owner lead --ttl 3600 --json
python factory/cli.py client hold --reason "W5.7 NRC rt_nrc=1 acceptance" --json
Copy-Item renderer/out/dx12_mc.dll "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod\dx12_mc.dll" -Force
$cfg = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\config\redstonerender.properties"
$lines = Get-Content $cfg | Where-Object { $_ -notmatch '^(render_scale|hud_native|amd_fg|hdr|rt_shadows|rt_denoise|rt_nrc|rt_samples|rt_sun_angle)=' }
$lines += 'render_scale=100', 'hud_native=1', 'amd_fg=0', 'hdr=0',
          'rt_shadows=1', 'rt_denoise=0', 'rt_nrc=1', 'rt_samples=4', 'rt_sun_angle=0.267'
Set-Content -Path $cfg -Value $lines
python factory/cli.py client launch --instance DX12-26.4-factory --json
Start-Sleep -Seconds 120
python factory/cli.py client status --json          # must report the client alive
python factory/cli.py client stop --json
```

Acceptance (from `dll-diag.log` at the repo root; the factory sets `DX12_WORKSPACE=<repo>`):

```powershell
$log = '.\dll-diag.log'
$ready = (Select-String -Path $log -Pattern 'NrcCache: provider/context/contract ready').Line
if (-not $ready) { throw 'NRC never became ready (check dx12NrcEnsure / context lines)' }
$first = (Select-String -Path $log -Pattern '\[dx12-nrc-gi\] frame 1:').Line
if (-not $first) { throw 'dx12NrcFrame never recorded a frame' }
$metric = (Select-String -Path $log -Pattern '\[dx12-nrc-gi\] metric f=').Line
if ($metric.Count -lt 2) { throw 'fewer than two metric lines (stage B/metric did not run long enough)' }
$metric[-1]
$gi = (Select-String -Path $log -Pattern '\[dx12-nrc-gi\] gi f=').Line
$gi[-1]
# The Java side logs the same counters every ~10 s (its label depends on the Java side; the
# authoritative numbers are the `metric f=`/`gi f=` lines above):
$java = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\logs\latest.log"
$diag = (Select-String -Path $java -Pattern 'nrc diag:|NRC diag|NrcCache:').Line
if ($diag) { $diag[-1] } else { Write-Warning 'no Java diag line; check dll-diag.log metric f= instead' }
if ((Select-String -Path $log -Pattern 'DEVICE_HUNG|DEVICE_REMOVED|887A0006|TDR').Count -gt 0) { throw 'device loss/TDR' }
```

Gates (all must hold):

1. `NrcCache: provider/context/contract ready` once, then no `NRC DISABLED`/`live frame failed`
   lines after the first frame.
2. The first frame line shows the real render size and `inference~=grid+holdout+train` shape; the
   Java `nrc diag:` line shows `canary=0xc0ffee` and `counters` = grid + holdout + train (the
   exact numbers depend on `render_scale`; `res_div=2` by default).
3. Over the run, `metric f=` shows held-out `relL1` trending **down** and `gi f=` shows
   `term/scene` **low on flat lit ground and higher in shadow/side/corner**; a flat ~equal ratio means
   the term is not correlated with geometry.
4. `DEVICE_HUNG|DEVICE_REMOVED|887A0006|TDR` = 0 in `dll-diag.log`, `latest.log` and
   `dll-diag-validation.log` (validation ERROR/CORRUPTION counts 0).
5. Image check (deferred to the owner's visual gate): NRC on vs off should not lift blacks; the
   Stage-D2 composite is mean-preserving by construction (`gi.a` attenuation + `gi.rgb` addition).

A failure of (1) is a bridge/texture-resolution bug (the frame exits the first `record_frame`), of
(2) a cbuffer/grid mismatch, of (3) a training/calibration issue; the offscreen §8.7 probe already
separates provider/contract failures from the bridge.
