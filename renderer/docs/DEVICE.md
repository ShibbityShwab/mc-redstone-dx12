# DEVICE.md — W2 D3D12 device foundation

Status: **W2 deliverable** (device/adapter/fence). Implementation:
`renderer/crates/gpu/src/{adapter,device,error,fence}.rs`; host:
`renderer/tools/dx12host`. Contract sources: `renderer/docs/PORTING-MANIFEST-core.md`
C2/C3/C12, `renderer/docs/CONTRACTS.md`, `renderer/docs/DIAG.md`, and the frozen oracle
`native/src/dx12_device.cpp` (tag `cpp-reference-2026-12-13`).

This layer creates D3D12 objects. It submits **no GPU work** and loads no shaders. The first
`ExecuteCommandLists` belongs to `redstone-gpu::{cmd, copy, ...}` (W2 command/resource work).

## 1. API map

| Item | Module | Oracle |
|---|---|---|
| `AdapterLuid`, `AdapterInfo`, `AdapterList`, `AdapterSelection`, `preferred_adapter_index`, `select_index` | `adapter` | C12 `enumerateAdaptersJson` 6132–6181; `queryAdapterName` 629–645 |
| `DeviceConfig`, `ValidationPlan`, `resolve_validation_plan` | `device` | `ensureDevice` env gate 1136–1188, DRED gate 663–665 |
| `Device` | `device` | `ensureDevice` 1122–1398, `destroyDevice` 1403–1442 |
| `DeviceCaps`, `feature_level_text`, `ShaderModel`, `ShaderCacheSupport`, `Options12`, `WaveLanes`, `ArchitectureInfo`, `GraphicsGate`, `assess_graphics` | `caps` | capability probe 1259–1296, `deviceCapabilities` 1448–1460; P0.1 extension in `renderer/docs/DEVICE.md` §3.2 |
| `format`/`formats::{dxgi_format, vertex_dxgi_format, has_depth_aspect}` | `device` | C3 maps 1514–1595 |
| `Queue` | `device` | direct queue 1334–1342 |
| `Fence`, `FenceValues`, `reached` | `fence` | queue fence 1344–1348, `waitForFenceValue` 2836–2926 |
| `GpuError` | `error` | `hrText` 383–387 + failure returns; no panics |
| `device_smoke_test` | `device` | probe only; equivalent to `ensureDevice` + handle checks, no self-test resources |

`Device` owns the `ID3D12Device`/optional `ID3D12Device5`, the DXGI adapter bound by LUID, the
direct `Queue`, the queue `Fence`, the optional `ID3D12InfoQueue`(+`InfoQueue1`) and the
validation/DRED state. `Device::raw_*` accessors are the handoff to W2 resources/commands; they
are deliberately raw COM interfaces so the next modules do not re-wrap types.

## 2. Device creation sequence

`Device::create(config)` performs, in order:

1. `CreateDXGIFactory1` + `EnumAdapters1` ([`AdapterList::enumerate`]), then selection
   ([`AdapterSelection::Auto`] = policy below, or `Index(n)`).
2. **Run the RDNA4 product gate** ([`AdapterInfo::classify`] → [`product_gate`], PRODUCT §0.3,
   porting-manifest tier R0). It logs one `[dx12-gate] adapter class=… supported=…` evidence
   line for every session. A non-RDNA4 adapter is *refused* with the typed
   [`GpuError::UnsupportedAdapter`] (message carries `AMD RDNA4 + AMD FidelityFX SDK 2.4
   required`) and `gpu.adapter.refused`; nothing touches the adapter's debug layer, DRED or
   `D3D12CreateDevice`. The documented oracle/parity override
   `DX12_ALLOW_UNSUPPORTED_ADAPTER=1` (`ALLOW_UNSUPPORTED_ENV`) logs `[dx12-gate] OVERRIDE …`
   and increments `gpu.adapter.override` instead.
3. Resolve `DX12_DEBUG_LAYER`, `DX12_DEBUG_GPU_VALIDATION` and `DX12_DRED` into a
   [`ValidationPlan`]. GPU validation is ignored without the debug layer, exactly like the
   oracle.
4. Enable `ID3D12Debug3`/`ID3D12Debug1` and (optionally) GPU validation.
5. Arm `ID3D12DeviceRemovedExtendedDataSettings` **before** `D3D12CreateDevice`; the runtime
   consumes the settings at creation.
6. `D3D12CreateDevice(adapter, 12_2)`, then `12_1`. FL 12_0 and below are deliberately not
   accepted (product floor; see §9).
7. If creation failed with the debug layer on, log the failure and retry without the layer,
   disabling the validation session for this device (oracle 1209–1224).
8. Re-read the bound adapter by `ID3D12Device::GetAdapterLuid` + `EnumAdapterByLuid` (so the
   W2 swapchain uses the adapter that actually created the device).
9. Query `OPTIONS5` (DXR tier), `OPTIONS7` (mesh shader + sampler feedback), `OPTIONS6`
    (VRS), `SHADER_MODEL`, `SHADER_CACHE`, `OPTIONS12`, `OPTIONS21` (work graphs +
    execute-indirect tier), `OPTIONS1` (wave lanes) and `ARCHITECTURE1`; log the oracle's
    `device: FL …` and `deviceCapabilities()` lines, then
    the single `[dx12-caps] …` line. Run [`assess_graphics`]; a hard-requirement miss is the
    typed `GpuError::UnsupportedGraphicsCaps` (§3.2), every optional/Agility-only/preview
    capability is only a note in the line.
10. With the layer on: `ID3D12InfoQueue`, register the `ID3D12InfoQueue1` callback, start
    `redstone_diag::validation::begin`, drain creation-time messages once and clear them.
11. Create the direct queue and queue fence (initial value 0), log the timestamp frequency.

Failure of any step returns a typed `GpuError`; the partially built state is dropped and the
validation session is ended. Failures after device creation (queue/fence) also drain the
InfoQueue into the validation sink before returning, so the debug layer's last message is not
lost. A `D3D12CreateDevice` failure happens before an InfoQueue exists; its HRESULT is logged
and the debug-layer retry is attempted. There is no `unwrap`/`expect`/`panic!` on a fallible
path.

## 3. Adapter policy

The product target is an AMD RDNA4 GPU **and only RDNA4** (`docs/PRODUCT.md` §0.3): the device
layer refuses anything else. Selection stays permissive so diagnostics can inspect other
hardware; it is scored:

1. hardware adapters before software adapters (`DXGI_ADAPTER_DESC1::Flags & 2`),
2. vendor `0x1002` (AMD) before other vendors,
3. advisory RDNA4 name match (`RX 9…`, `RDNA4`, `RDNA 4`, `R9700`),
4. highest `DedicatedVideoMemory`, then lowest enumeration index.

The policy is pure CPU (`preferred_adapter_index`, `select_index`) and unit-tested without
DXGI. `AdapterInfo` reports name, vendor/device id, dedicated/shared memory, LUID in the
oracle's `%08X%08X` form, the RDNA4/software flags, and a one-line summary.

### 3.1 Product gate (RDNA4 only)

`AdapterInfo::classify` maps the DXGI descriptor onto `AdapterClass`:
`Rdna4` (vendor `0x1002` **and** an RDNA4 board name), `AmdNonRdna4` (AMD, other/future
architecture or APU), `NonAmd` (any other vendor), or `Software`
(`DXGI_ADAPTER_FLAG_SOFTWARE`, checked before the vendor because WARP can borrow a vendor id).
Only `Rdna4` is supported; `product_gate` returns `GpuError::UnsupportedAdapter` for every other
class, and `Device::create` enforces it before step 3 above.

DXGI exposes no architecture id, so the RDNA4 half is an advisory name match (`RX 9…`, `RDNA4`,
`RDNA 4`, `R9700`). The consequence is deliberate: an AMD board whose name does not match is
refused (fail closed), and the override exists for that case. The Java adapter mirrors the same
table (`java-mod/.../dx12/AdapterGate.java`) and the same requirement string; both sides are
unit-tested against the same name list.

The refusal is one line (`[dx12-gate] REFUSED …`) plus the typed error the JNI bridge turns into
an `IllegalStateException`. Java recognises it by the `AMD RDNA4 + AMD FidelityFX SDK 2.4
required` substring and re-throws the product message instead of the generic "self-test failed"
wrapper, so Minecraft's own "No supported graphics backend was found" dialog names the missing
hardware. `DX12_ALLOW_UNSUPPORTED_ADAPTER=1` is the only supported way to run the frozen C++
oracle/parity lane or an offscreen probe on other hardware; the shipped product never sets it.

`--list-adapters` deliberately does **not** create a device per adapter. The oracle's C12
filtered the list with `D3D12CreateDevice(... 12_0)`, but device creation is the GPU-lease
boundary; the list therefore includes every DXGI adapter and `--probe-device` proves D3D12
support for the selected one. This is the only intentional behaviour difference from C12.

### 3.2 Graphics capability gate (2026-12-14)

The adapter gate above is not the only product requirement. [`caps::assess_graphics`] is the
**graphics** half: it consumes the live [`DeviceCaps`] and refuses only what the shipped
renderer cannot work without.

| Requirement | Constant | Why |
|---|---|---|
| Feature level 12_1 | `REQUIRED_FEATURE_LEVEL` | Product floor; `D3D12CreateDevice` only tries 12_2/12_1 |
| DXR tier 1.0 | `REQUIRED_RAYTRACING_TIER` | RT sun shadows + Ray Regeneration are shipped, all-on by default |
| Shader model 6.5 | `REQUIRED_SHADER_MODEL` | Owned NRC compute artifacts target `cs_6_5` (`crates/shaders/src/catalog.rs`) |

Everything else is a **note**, never a refusal:

* `OPTIONS12` absent or `EnhancedBarriersSupported=FALSE` → `no-options12`/`no-agility`; the
  legacy barrier path stays. **Measured 2026-12-14:** the host OS inbox runtime (Windows 11
  26H2 build 26300, `D3D12Core.dll` 26100.9818) reports `EnhancedBarriersSupported=TRUE` with
  no Agility SDK loaded, so the line says `enhancedBarriers=yes(runtime)`: legacy barriers are
  a not-yet-migrated choice, not a host limit. See `docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md`;
* `OPTIONS21` → `workGraphs=1.0|none` and `execIndirect=…` in the caps line (`unsupported`
  when the runtime rejects the query). Work graphs are retail since Agility SDK 1.613.3 / SM
  6.8; whether the inbox runtime + driver exposes them is measured here, not assumed. The
  shipped renderer has no work-graph consumer yet, so this is informational only;
* no `SHADER_CACHE_SUPPORT_LIBRARY` → `shader-cache-library-unavailable`; PSO persistence
  would fall back to cached blobs (`ShaderCachePlan::SinglePso`) or automatic caches. The
  opt-in library cache (`DX12_PSO_CACHE=1`, default off) is a no-op in this case and keeps the
  in-memory identity cache (`PSO-CACHE.md`);
* wave lanes outside 32..64, no wave ops, a UMA adapter, or a feature level/shader model
  below the RDNA4 expectation → one of `fl-below-rdna4`, `sm-below-rdna4`,
  `wave-outside-rdna4`, `uma-adapter`, etc.;
* shader model 6.5 (>= floor) but < 6.6 → `sm-below-nrc-wmma`, mirroring the frozen NRC
  probe's warning; the Rust `cs_6_5` kernels still work.

The typed standards are `RDNA4_ASSUMPTIONS` (FL 12_2, SM 6.8 expectation, wave 32..64,
discrete, product does not use Agility-only features yet) and `UNUSED_RUNTIME_FEATURES` (the
features the product deliberately does not use today, with the factual requirement/reason:
enhanced barriers (available on the inbox runtime, not migrated), SM 6.9/6.10, DXR 1.2, fence
barriers, tight alignment, batched async command lists, shader-cache sessions, work graphs
(measured, no consumer) and the 1.722-preview clustered-geometry/partitioned-TLAS/indirect-AS
set). The evidence line carries `agility=off preview=off` unconditionally: it describes the
**product's** use of Agility/preview features, not what the runtime can do (hence
`enhancedBarriers=yes(runtime)` can appear next to `agility=off`).

A refusal logs `[dx12-caps] REFUSED <failures>` and returns
`GpuError::UnsupportedGraphicsCaps` whose message contains
`AMD RDNA4 + AMD FidelityFX SDK 2.4 required` (so the Java `AdapterGate` recognition keeps
working). The documented `DX12_ALLOW_UNSUPPORTED_ADAPTER=1` override applies to this gate too:
it logs `[dx12-caps] OVERRIDE …` and continues. On a supported RDNA4 board the gate is expected
to accept; the measured 2026-12-14 host line ends `gate=ok notes=none`.

`Device::graphics_gate()` exposes the typed verdict and `Device::caps_line()` returns the exact
line that was logged.

### 3.3 Opt-in side-by-side Agility runtime (`DX12_AGILITY_SDK=1`)

Default **off**. The renderer creates its device through the **D3D12 Independent Devices API**
(`crates/gpu/src/agility.rs` -> `D3D12GetInterface(CLSID_D3D12SDKConfiguration)` ->
`ID3D12SDKConfiguration1::CreateDeviceFactory` -> `ID3D12DeviceFactory::CreateDevice`) only when
all three env vars are set/valid:

| Env | Meaning |
|---|---|
| `DX12_AGILITY_SDK=1` (also `true`/`on`/`yes`) | opt in; unset or `0` keeps the OS inbox runtime |
| `DX12_AGILITY_SDK_VERSION` | must equal the side-by-side `D3D12Core.dll`'s `D3D12SDKVersion` (`619` for 1.619.6, `621` for 1.621.0, ...) |
| `DX12_AGILITY_SDK_PATH` | directory containing `D3D12Core.dll` (and `d3d12SDKLayers.dll` when `DX12_DEBUG_LAYER=1`) |

Wiring (`Device::create` in `device.rs`):

* The factory is resolved before validation configuration; adapter selection and the RDNA4
  product gate are unchanged.
* With Agility active, `DX12_DEBUG_LAYER`/`DX12_DRED` use the factory-scoped
  `GetConfigurationInterface(CLSID_D3D12Debug / CLSID_D3D12DeviceRemovedExtendedData)`; the
  global `D3D12GetDebugInterface` is not used for an independent device.
* Device creation tries `ID3D12DeviceFactory::CreateDevice(adapter, FL 12_2 then 12_1)`; any
  failure (bad/missing SDK path, factory failure, device failure with or without the debug
  layer) logs one `[dx12-device]` line and falls back to `D3D12CreateDevice` (the historical
  path).
* Evidence: `[dx12-device] Agility SDK runtime active: version=N path="..."` and
  `[dx12-device] ID3D12DeviceFactory::CreateDevice ok FL=12_2`; the caps line carries
  `runtime=agility(N)` (or `runtime=os` on the inbox runtime). `agility=off` keeps its meaning
  ("the shipped profile does not enable Agility-only features") and is not a runtime flag.
* Measured 2026-12-14 with `dx12host --probe-device` (GPU lease, no client): OS inbox
  `sm=6.8 dxr=1.1 workGraphs=1.0 runtime=os`; Agility 1.619.6 and 1.621.0 both create a device,
  `sm=6.9 dxr=1.1 workGraphs=1.0 runtime=agility(619|621) gate=ok smoke OK`; an invalid SDK path
  falls back to `runtime=os`. `DX12_DEBUG_LAYER=1` with Agility 1.619.6 reports
  `debug_layer=true dred=true info_queue=true` and succeeds. **DXR tier stays 1.1 and the
  maximum shader model is 6.9 on the current AMD driver (32.0.32029.2010)**, so DXR 1.2
  (OMM/SER) is not exposed and SM 6.10 is not reported. Full-client validation of the opt-in
  runtime with FFX/swapchain is still open.

## 4. Debug layer and validation sink

| Env | Effect |
|---|---|
| `DX12_DEBUG_LAYER=1` | enable `ID3D12Debug`; open `dll-diag-validation.log`; register the InfoQueue1 callback |
| `DX12_DEBUG_GPU_VALIDATION=1` | also enable GPU-based validation; ignored (with one line) without the debug layer |
| `DX12_DEBUG_LAYER_INFO=1` | handled by `redstone-diag`: record INFO/MESSAGE severities too |
| `DX12_DRED=1` | arm DRED without the debug layer |

Wiring:

* `ID3D12InfoQueue1::RegisterMessageCallback` → `redstone_diag::validation::record_raw`. The
  callback copies the description and never retains the D3D12 pointer; it cannot panic.
* `Device::drain_info_queue()` is the polling fallback / per-frame drain. With the callback
  registered it only clears; without it, it records through the same sink. W2 command code
  must call this once per frame (the oracle drains to stop multi-MB growth).
* `Device`'s `Drop` unregisters the callback, ends the validation session and writes
  `[dx12-val] session end (inventory written)`; the sink itself lives in `redstone-diag`.
* If the debug layer is requested but `D3D12GetDebugInterface` fails, the device continues
  without validation (one `[dx12-val]` line) — validation is never allowed to fail the device.

## 5. Device lost / DRED contract

`Device::report_device_lost(site, hr)`:

1. increments `gpu.device.lost`,
2. queries `GetDeviceRemovedReason` (0 when the device is alive),
3. when DRED is available, walks `GetAutoBreadcrumbsOutput` (12 nodes printed, total counted)
   and `GetPageFaultAllocationOutput` (6 existing + 6 freed allocation nodes), mapping command
   list/queue debug names and breadcrumb op names,
4. copies the last 24 stored InfoQueue messages,
5. calls `redstone_diag::dred::DeviceLostReport::report()`, which writes the line
   **immediately** (cap-exempt) and returns the same string.

The returned string must be appended to any error crossing JNI (`DIAG.md` §8). `GpuError::
DeviceLost` carries it. `device_failure` applies this automatically to `CreateCommandQueue` and
`CreateFence` failures when the HRESULT is one of DEVICE_REMOVED/HUNG/RESET.

`Queue::signal` and `Fence::wait` do not hold a `Device`, so on a device-lost HRESULT they
return a plain `GpuError::Hresult`; the W2 command layer must call
`Device::report_device_lost` at its own submit/wait site (that is where the oracle calls
`deviceStatusText`). Do not swallow the HRESULT.

DRED arming uses `D3D12GetDebugInterface` (Microsoft's documented accessor). The oracle's
`DXGIGetDebugInterface1` fallback for older runtimes is not ported; on a runtime without the
DRED settings interface the DRED line is logged and the device continues without breadcrumbs.

## 6. Fence contract

* `FenceValues` is an atomic monotonic counter starting at the fence's initial value; values
  are never reused. A process lifetime cannot reach the 2^64 wrap.
* `Fence::signal_next(&queue)` advances the counter and calls `ID3D12CommandQueue::Signal`,
  returning the value the caller must wait for. Call it immediately after
  `ExecuteCommandLists`, like the oracle's `++gCtx.queueFenceValue` + `Signal`.
* `Fence::wait(value, timeout)` first checks `GetCompletedValue` (inclusive `reached`), then
  uses `SetEventOnCompletion` + `WaitForSingleObject` with one event per call (the oracle
  creates a per-call event too). `None` = `INFINITE`; a finite timeout returns
  `GpuError::FenceTimeout { value, completed, timeout_ms }` instead of hanging or panicking.
* `Fence::wait_idle(timeout)` waits for the latest handed-out value; it is the `deviceWaitIdle`
  / shutdown primitive. `DEFAULT_WAIT_TIMEOUT` is 1 s, matching the oracle's shutdown grace.
* `Device::wait_idle` delegates to the queue fence. `Device::create_fence` creates additional
  fences with an explicit initial value.

With no GPU work submitted, the fence created by `Device::create` is already at value 0 and
`wait_idle` returns immediately.

## 7. Format maps

`formats::dxgi_format` reproduces the oracle's ordinal → `DXGI_FORMAT` table 0–54; ordinal 55
(`S8_UINT`) has no standalone DXGI format and returns `None`. The three-channel RGB/RGB16/
RGB32 *texture* formats are widened to the same-bit-width RGBA format (DXGI has no RGB
texture format). `formats::vertex_dxgi_format` keeps `RGB32_*` as exact 12-byte three-
component formats — the P25 fix; widening it to RGBA made POSITION overlap TEXCOORD and
dropped every triangle.

`Device::format_support(format)` returns the raw `FORMAT_SUPPORT1/2` bits plus
`render_target/depth_stencil/texture2d/shader_sample` predicates for W2 resources.

## 8. Consumers

| Future module | Consumes |
|---|---|
| W2 resources (`gpu::resource`, `gpu::barrier`) | `Device::raw_device`, `formats::*`, `Device::format_support`, `DeviceCaps`; `BufferDescription` remains the only buffer creation path |
| W2 swapchain (`gpu::swapchain`) | `Device::raw_adapter` (bound by LUID), `Queue::raw`/`timestamp_frequency`, `DeviceCaps`, `Device::create_fence` |
| W2 command (`gpu::cmd`, `gpu::copy`) | `Queue::raw`, `Fence::{signal_next, wait, wait_idle}`, `Device::drain_info_queue` (per frame) |
| W4 DXR | `Device::device5` when `caps.raytracing_tier >= 10`, `caps.summary()` diagnostics |
| W5 FFX | `Device::raw_device` + `Queue::raw`; any device-lost HRESULT goes through `Device::report_device_lost` |
| `redstone-native` | one `Device` per process (the manifest's `OnceCell<Device>`); every partial-init path returns `Err` |

Ownership rules:

* COM reference counts own the objects; `Device` does not need to outlive `Queue`/`Fence`
  values, but W2 keeps the device alive for the process.
* `Device` currently starts/ends the process-wide validation session. Exactly one `Device` per
  process is intended (manifest C2 singleton); creating two would make the second `Drop` end
  the first's session.
* `Drop` never waits for the GPU: this layer submits nothing. W2 command teardown owns
  `wait_idle` + deferred deletes.

## 9. `dx12host` and the deferred GPU run

Commands:

```powershell
cd renderer
cargo run -p dx12host -- --list-adapters   # DXGI only, no D3D12 device
cargo run -p dx12host -- --diag-selftest   # CPU only, writes one evidence line
cargo run -p dx12host -- --probe-agility   # Independent Devices probe; GPU LEASE REQUIRED
cargo run -p dx12host -- --help
```

`--probe-agility` is the **opt-in** Agility SDK probe (added 2026-12-14). It reads
`DX12_AGILITY_SDK_VERSION` (e.g. `621`) and `DX12_AGILITY_SDK_PATH` (the directory containing a
matching `D3D12Core.dll`), calls `D3D12GetInterface(CLSID_D3D12SDKConfiguration)` ->
`ID3D12SDKConfiguration1::CreateDeviceFactory` -> `ID3D12DeviceFactory::CreateDevice`, and prints
the independent device's SHADER_MODEL / DXR / OPTIONS12 / OPTIONS21. It is never called by the
renderer, creates no queue and submits no GPU work:

```powershell
$env:DX12_AGILITY_SDK_VERSION = "621"
$env:DX12_AGILITY_SDK_PATH = 'C:\path\to\D3D12'   # holds D3D12Core.dll
.\renderer\target\release\dx12host.exe --probe-agility
```

`--probe-device` creates a device and therefore needs the factory GPU lease. It was **not run**
in this task. The exact deferred command, from the repo root:

```powershell
python factory/cli.py lease acquire --kind gpu --owner w2-device --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
.\renderer\target\release\dx12host.exe --probe-device
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

Optional validation run (debug layer; no GPU work is submitted):

```powershell
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_WORKSPACE = (Get-Location).Path
.\renderer\target\release\dx12host.exe --probe-device
```

Expected evidence in `dll-diag.log`:

```text
[dx12-device] adapter selected: adapter[n] name="AMD Radeon RX 9070 XT" vendor=AMD vid=0x1002 ...
[dx12-device] D3D12CreateDevice ok FL=12_2
[dx12-device] device: FL 12_2, DXR tier 1.0 (device5=1), mesh shader tier 1, VRS tier 1, ...
[dx12-caps] fl=12_2 sm=6.8 dxr=1.1 … gate=ok notes=no-agility adapter="AMD Radeon RX 9070 XT" …
[dx12-device] queue: type=DIRECT timestamp_frequency=...
[dx12-device] fence: initial_value=0
[dx12-device] device ready: adapter="..." FL=12_2 queue=direct fence=0 validation=0 dred=0
[dx12-device] smoke probe ok: ... gpu_work=0
```

## 10. Verification (this task)

All commands from `renderer/` with the MSVC environment resolved the same way as
`scripts/build-renderer.ps1` (`vcvars64.bat` from the Build Tools):

```text
cargo fmt -p redstone-gpu -p dx12host -- --check          # no diff
cargo test -p dx12host                                    # 2 passed
cargo test --workspace                                    # all pass; 1 ignored (GPU)
cargo clippy --workspace --all-targets -- -D warnings     # clean
cargo check --workspace                                   # clean
cargo build -p dx12host --release                         # clean
```

GPU test counts: `redstone-gpu` 76 passed, **1 ignored**
(`device::tests::device_creation_and_fence_probe_require_a_lease`). The ignored test calls
`device_smoke_test()` and asserts FL >= 12_1, fence 0/0 and an immediate idle wait; run it only
under a lease:

```powershell
cargo test -p redstone-gpu -- --ignored device_creation_and_fence_probe_require_a_lease
```

CPU-only evidence gathered in this task (no device created):

```text
$ .\target\release\dx12host.exe --list-adapters
adapter[0] name="AMD Radeon RX 9070 XT" vendor=AMD vid=0x1002 did=0x7550 vram=16191MiB \
  luid=0001456600000000 rdna4=yes software=no preferred=yes
adapter[1] name="Microsoft Basic Render Driver" vendor=Microsoft vid=0x1414 did=0x008C ...

$ $env:DX12_WORKSPACE=...; .\target\release\dx12host.exe --diag-selftest
workspace: ...\renderer\target\dx12host-manual
counters:  [diag-counters] (none)
wrote:     [dx12-host] diag selftest ok pid=<pid> counters=0
```

## 11. Dependencies, unsafe and deviations

Dependencies added to `redstone-gpu`: `windows = "0.101.0"`, `thiserror` (workspace). `dx12host`
depends on `redstone-gpu` in addition to `redstone-diag`. `renderer/Cargo.lock` was regenerated
by the workspace (13 `windows*` packages at 0.101.0).

Feature list: `Win32_Foundation`, `Win32_Graphics_Direct3D12`, `Win32_Graphics_Dxgi`,
`Win32_Graphics_Dxgi_Common`, `Win32_System_LibraryLoader`, `Win32_System_Threading`, plus two
that the requested list does not imply:

* `Win32_Graphics_Direct3D` — `D3D12CreateDevice` takes `D3D_FEATURE_LEVEL` and the
  `D3D_FEATURE_LEVEL_12_2/12_1` constants from `Win32::Graphics::Direct3D`.
* `Win32_Security` — `CreateEventW` is declared under
  `#[cfg(all(feature = "Win32_Foundation", feature = "Win32_Security"))]` in `windows` 0.101,
  and the fence wait needs it.

The crate is `#![deny(unsafe_code)]`; `adapter.rs`, `device.rs` and `fence.rs` carry a documented
`#![allow(unsafe_code)]` for the D3D12/COM calls, and every `unsafe` block has a `SAFETY:`
comment. `error.rs` has no `unsafe`. The crate also denies `unsafe_op_in_unsafe_fn`.

Deviations/ambiguities:

| Item | Decision |
|---|---|
| Feature levels | Only 12_2 and 12_1 are accepted. The oracle fell back to 12_0/11_1/11_0; the product floor is 12_1, and a lower device is returned as `GpuError::DeviceCreation` |
| Preferred-adapter failure | Automatic selection is attempted once. If the preferred adapter cannot create a 12_1 device the call returns `GpuError::DeviceCreation`; a higher layer may retry with `AdapterSelection::Index(n)`. There is no silent fallback to a non-AMD adapter |
| Adapter list vs C12 | No per-adapter `D3D12CreateDevice` probe in `--list-adapters`; D3D12 support is proven by `--probe-device` |
| DRED fallback | `DXGIGetDebugInterface1` fallback for older runtimes is not ported; `D3D12GetDebugInterface` is the documented accessor on the target |
| `Device` singleton | The CLI creates one; the process-wide `OnceCell` is W2-native integration work. The validation session is process-global, so two live `Device`s are unsupported |
| Debug-layer retry | The layer cannot be disabled after `EnableDebugLayer`; like the oracle, the retry logs and disables the validation session/info-queue wiring, but the runtime may still have the layer attached |
| `DX12_DRED` | New env switch owned by this layer (`DIAG.md` only documented the oracle's `DX12_DRED` as W2 wiring) |

No C++/Java/other-crate file was modified.
