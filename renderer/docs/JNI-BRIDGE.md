# JNI-BRIDGE.md — W3 device/resource JNI session and handle registry

Status: **W3 deliverable** (first real JNI bridge on top of the W2 renderer). Implementation:
`renderer/crates/native/src/{state.rs,bridge.rs}` plus the wired bodies in
`renderer/crates/native/src/exports/{w2.rs,w4.rs}`. Contract sources:
`renderer/docs/ABI.md`, `renderer/docs/DEVICE.md`, `renderer/docs/RESOURCES.md`,
`renderer/docs/PORTING-MANIFEST-support.md` §3/§5/§6, and the frozen oracle
`native/src/{jni_bridge.cpp,dx12_device.cpp}` (tag `cpp-reference-2026-12-13`).

This wave replaces the W0 stubs that Java's `Dx12Device` constructor and
`Dx12Backend.selfTestJavaResources` touch. Everything else stays an ABI v1 stub: the command,
pipeline, surface and RT/FFX exports are later waves, and the symbol set is unchanged
(**199/199** `Java_*` exports; `gen_abi.py --verify-dll`).

## 0. Summary

| Item | W3 delivery |
|---|---|
| Session | one `Device`/queue/fence per process in `OnceLock<Mutex<Bridge>>`; SRV/UAV + sampler heaps created with it |
| Handles | `(generation << 32) \| (slot + 1)`; slot + generation + kind validated on every use; `0` = absent |
| Errors | typed `BridgeError` → `java.lang.IllegalStateException` (oracle's `throwJava`); every export panic-safe through `EnvUnowned::with_env` |
| Device exports | `dx12CreateDevice`, `dx12GetCapabilities`, `dx12GetTimestampFrequency`, `dx12RunDxrSmokeTest` (W4 notice) |
| Resource exports | `dx12CreateTexture`, `dx12CreateBuffer`, `dx12CreateSampler`, `dx12CreateTextureView`, `dx12MapBuffer`, `dx12UnmapBuffer`, `dx12DestroyResource` |
| Evidence | temp-JVM harness, real AMD RX 9070 XT, **21/21 checks**, probe + `dll-diag.log` lines in §5 |
| Remaining for the Java self-test chain | 15 command exports + 9 surface exports, listed in §6 |

The W2 files are untouched: the bridge consumes `redstone-gpu` exactly as documented in
`DEVICE.md`/`RESOURCES.md`.

## 1. Session model

```text
Java  Dx12Native.dx12CreateDevice()
        └─ state::create_device()
             └─ with_bridge(|b| b.create_device_probe())
                  ├─ Session::create()        (once)
                  │    ├─ Device::create(DeviceConfig::from_env())   device+queue+fence
                  │    ├─ CbvSrvUavHeap::create(&device)             262,144 shader-visible slots
                  │    └─ SamplerHeap::create(&device)               2,048 slots
                  └─ Bridge::resource_self_test()                     the oracle's probe
```

* `static BRIDGE: OnceLock<Mutex<Bridge>>` holds `Option<Session>` and the handle table. Creation is
  lazy: any resource export calls `ensure_session()` first, exactly like the oracle's
  `ensureDevice()` gate in `createTexture`/`createBuffer`/… The device is created **once**; later
  `dx12CreateDevice` calls reuse it and re-run the probe (`session=reused` in the log).
* `DeviceConfig::from_env()` keeps the W2 switches (`DX12_DEBUG_LAYER`, `DX12_DEBUG_GPU_VALIDATION`,
  `DX12_DRED`); Java pushes no device config, matching the oracle.
* The session creates the two heaps the resource subset needs. RTV/DSV heaps, the push ring and the
  pipeline caches belong to the W2 command/pipeline layer (`RESOURCES.md` §6) and are deliberately
  absent until those exports are wired.
* `Session` owns the `Device`; `Device` owns the direct queue and queue fence. The bridge never calls
  `wait_idle`, submits no GPU work, and requires no command list.
* A partial session is impossible: `Session::create` returns `Err` before it is stored, and the
  failed `Device` is dropped (ending any validation session it started). `BridgeError::Device`
  carries the typed `GpuError` to Java.
* `unsafe impl Send for Bridge` is the single auto-trait exception, with a SAFETY note in
  `state.rs`: all COM access happens under `Mutex<Bridge>`, and the only raw pointer (`mapped_base`)
  is the mapping the ABI already hands to Java.

Exactly one device per process is the W2 contract (`DEVICE.md` §8: the validation session is
process-global). A second `dx12CreateDevice` does not create a second device.

## 2. Handle model

`jlong` handles are opaque, but they are not raw pointers anymore:

```text
handle = (generation << 32) | (slot_index + 1)      generation starts at 1, slot+1 keeps 0 = "none"
```

| Property | Behaviour |
|---|---|
| `0` | always "no object"; never registered, never dereferenced |
| slot reuse | `HandleTable::take` bumps the slot generation and pushes it on a free list |
| stale handle | slot generation mismatch → `StaleHandle`, thrown as `IllegalStateException` |
| out-of-range | `UnknownHandle` (corrupt/foreign `long`) |
| wrong kind | `dx12MapBuffer` on a texture, `dx12CreateTextureView` on a buffer → `WrongKind` |
| double destroy | second call is a warn-only no-op (destructors must not throw) |

The registry stores `Object::{Texture, Buffer, Sampler, TextureView}`. A texture view keeps its
`TextureView` (descriptor slot + handles) and releases the slot back to the SRV heap on destroy; a
sampler releases its sampler-heap slot. Java's view-count discipline
(`Dx12GpuTexture.addViews/removeViews`) is still what keeps the texture alive while views exist.

**Generation check is the point.** On the W3 harness run the self-test consumed generation 1 of
slots 0–3, so the first Java-created texture was `0x0000000200000001` (slot 0, generation 2) and a
call with the destroyed `0x…00000001` handle threw *stale* instead of operating on the new texture:

```text
[dx12-native] resource handle 0x0000000200000001 is stale: the object was destroyed and the slot reused
```

**Lifetime rules that did not change:** a handle is valid until `dx12DestroyResource`; the direct
`ByteBuffer` from `dx12MapBuffer` is valid until the paired `dx12UnmapBuffer` (or destruction) and
must not be retained (`ABI.md`, ByteBuffer note). Destruction in W3 releases COM references
immediately; once the command layer exists, `dx12DestroyResource` must route through the W2
deferred-delete queue (`retire_required_fence`, `RESOURCES.md` §9) instead.

## 3. Error propagation and panic safety

* Each export body is the generated `EnvUnowned::with_env(...).resolve::<ThrowRuntimeExAndDefault>()`
  shape. `with_env` wraps the closure in `catch_unwind`, so a Rust panic becomes a Java
  `RuntimeException`; unwinding into the JVM (process abort) cannot happen.
* `bridge::fail` logs the typed error to the diag sink, then throws
  `java.lang.IllegalStateException` with the error text — the same class the frozen `throwJava`
  used (`jni_bridge.cpp:26-29`). Returning `Ok(default)` after `ThrowNew` keeps the error policy
  from throwing a second exception over the pending one.
* Handle-returning exports return `0` on failure together with the pending exception; Java's
  resource constructors throw their own `IllegalStateException` for a zero handle, which now only
  happens if the JVM discards the return value.
* `dx12DestroyResource` / `dx12UnmapBuffer` are **best-effort**: unknown/stale/wrong-kind handles
  log `WARN` and return. A cleanup path must never throw, and `ABI.md` §4 forbids throwing with an
  open command list.
* Device-lost: `Buffer::map` returns a plain HRESULT (the buffer does not own the device), so
  `Bridge::map_buffer_ptr` calls `Device::report_device_lost("mapBuffer", hr)` and appends the
  returned `[dx12-device] DEVICE LOST …` line to the Java message — the `DEVICE.md` §5 rule.
  `Texture`/`Buffer` creation already does this inside `resource_failure`.

## 4. Implemented vs stub exports

### 4.1 Wired in W3

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateDevice` | `Dx12Device` ctor | creates/reuses the session, runs the resource self-test, returns `"<adapter> (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (…)"` |
| `dx12GetCapabilities` | `Dx12Device` ctor | W2 `DeviceCaps::capabilities()`; the oracle's zero line before a device |
| `dx12GetTimestampFrequency` | `Dx12Device` ctor | `Queue::timestamp_frequency()`; `0` before a device |
| `dx12RunDxrSmokeTest` | `Dx12Device` ctor (logs only) | `"DXR smoke test: not wired in W3 (Rust redstone-rt is W4) - … pending"` |
| `dx12CreateTexture` | `Dx12GpuTexture` ctor | `TextureDescription::from_java` + `Texture::create` |
| `dx12CreateBuffer` | `Dx12GpuBuffer` ctor | `BufferDescription::for_buffer(1, size)` + `Buffer::create` |
| `dx12CreateSampler` | `Dx12GpuSampler` ctor | `SamplerDescription::from_java` + `SamplerHeap::create_sampler` |
| `dx12CreateTextureView` | `Dx12GpuTextureView` ctor | `CbvSrvUavHeap::create_texture_srv`, mip range clamped (§7) |
| `dx12MapBuffer` | `Dx12GpuBuffer.map` | `Buffer::map`, returns `NewDirectByteBuffer(ptr, len)` over the persistent mapping |
| `dx12UnmapBuffer` | `GpuBufferSlice.MappedView.close` | `Buffer::unmap` |
| `dx12DestroyResource` | every `close()` | kind-specific release (SRV/sampler slot returned; buffer unmapped) |

### 4.2 Still stubs (unchanged, ABI v1)

* **Command layer (W2 `cmd`)**: `dx12CreateCommandEncoder`, `dx12DestroyCommandEncoder`,
  `dx12BeginCommandList`, `dx12EndCommandList`, `dx12Submit`, `dx12WaitForFence`,
  `dx12GetFenceValue`, `dx12IsListOpen`, `dx12WriteToTexture`, `dx12CopyBuffer`,
  `dx12CopyTextureToBuffer`, `dx12CopyBufferToTexture`, `dx12CopyTextureToTexture`,
  `dx12ClearColorTexture*`, `dx12ClearDepthTexture*`, `dx12BeginRenderPass`, `dx12EndRenderPass`,
  `dx12WriteTimestamp`, `dx12CreateQueryPool`, …
* **Pipeline layer (W2 `pipeline`)**: `dx12CreateGraphicsPipeline`, `dx12SetPipeline`,
  `dx12PushDescriptors`, `dx12SetVertexBuffer`, `dx12SetIndexBuffer`, `dx12SetScissor`,
  `dx12Draw*`, `dx12DestroyPipeline`.
* **Surface (W2 `swapchain`/`surface`)**: `dx12CreateSurface`, `dx12DestroySurface`,
  `dx12ConfigureSurface`, `dx12AcquireSurface`, `dx12PresentSurface`, `dx12BlitSurface`,
  `dx12SurfacePresentModes`, `dx12GetBackBufferHandle`, `dx12GetActiveSurfaceHandle`,
  `dx12ReadbackSurfacePixels`, `dx12ReadbackTexturePixels`.
* **Device raw handles**: `dx12GetDeviceHandle`, `dx12GetQueueHandle` — need
  `windows::core::Interface::as_raw`, i.e. a raw-handle accessor from `redstone-gpu` (this crate
  deliberately does not depend on `windows`). FFX (W5) consumes them.
* **Async renderer (W6/dead)**: `dx12InitAsyncRenderer`, the `dx12Async*` bundle/executor
  subsystem; `Dx12AsyncContext.init()` falls back to serial recording on `0` handles, which the W3
  session returns.
* **RT/FFX (W4/W5)** and the AMD-only NGX/XeSS stubs: untouched.

## 5. Temp-JVM evidence (no Minecraft, real GPU)

Harness source `renderer/.tmp/jni-harness/JniHarness.java` (git-ignored temp path). It loads
`Dx12Native` from `java-mod/build/classes/java/main` and the DLL as a classpath resource (the
adapter's own extraction path), so no game or Prism instance is involved.

```powershell
# from the repo root
python factory/cli.py lease acquire --kind gpu --owner w3-jni-core --ttl 300 --json
$env:DX12_WORKSPACE = (Get-Location).Path
$env:DX12_LOG_VERBOSE = "1"
# JniHarness.class compiled against java-mod/build/classes/java/main + java-mod/build/compile-cp.txt;
# classpath root also contains the built dx12_mc.dll as /dx12_mc.dll.
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" JniHarness
python factory/cli.py lease release --kind gpu --id <leaseId>
```

Final run (DLL sha256 `101def86c42e0d65`, AMD Radeon RX 9070 XT, 2026-12-13):

```text
[dx12] Native library loaded from: …\renderer\.tmp\jni-harness\work\dx12mod\dx12_mc.dll
[harness] loaded=true
[harness] probe=AMD Radeon RX 9070 XT (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (map write/read verified);
          tex=dx12-tex#1 64x64 fmt=6 usage=0xc mips=1 layers=1; srv=0 sampler=#0
          buffer(heap=upload size=1024 stride=1) gpu_work=0
[harness] caps=featureLevel=12_2;raytracing=1.1;device5=1;meshShader=1;vrs=2;samplerFeedback=1.0
[harness] timestampFrequency=100000000
[harness] dxrSmokeTest=DXR smoke test: not wired in W3 (Rust redstone-rt is W4) - BLAS/TLAS/RTPSO/DispatchRays/readback pending
[harness] texture=0x200000001
[harness] buffer=0x200000002
[harness] sampler=0x200000003
[harness] view=0x200000004
[harness] map write/read verified
[harness] exception ok: map past the declared size -> java.lang.IllegalStateException: map buffer: map range 0+8192
          is outside the 1024-byte buffer
[harness] destroy order view/sampler/buffer/texture ok
[harness] exception ok: unknown format ordinal -> java.lang.IllegalStateException: create texture: GpuFormat
          ordinal 55 has no standalone DXGI texture format
[harness] exception ok: stale texture handle -> java.lang.IllegalStateException: resource handle
          0x0000000200000001 is stale: the object was destroyed and the slot reused
[harness] exception ok: null buffer handle -> java.lang.IllegalStateException: resource handle
          0x0000000000000000 is not registered (never created, or destroyed)
[harness] bridge still serving after exceptions
[harness] checks=21 failures=0
[harness] HARNESS OK
```

The harness also exercises the ABI-boundary mip clamp (4-mip texture, `base=3, levels=4` → the
view was created, not rejected) and re-maps a buffer after a rejected map request.

`dll-diag.log` (workspace = repo root) mechanism lines from the same run:

```text
[t=     51.3ms] [dx12-device] device ready: adapter="AMD Radeon RX 9070 XT" FL=12_2 queue=direct fence=0 validation=0 dred=0
[t=     53.4ms] [dx12-native] session created: adapter="AMD Radeon RX 9070 XT" FL=12_2 queue=direct srv_heap=262144 slots sampler_heap=2048 slots
[t=     54.1ms] [dx12-gpu] dx12-tex#1 64x64 fmt=6 usage=0xc mips=1 layers=1 (default heap, optimized clear hint)
[t=     54.6ms] [dx12-gpu] dx12-buf#1 1024B usage=0x2a heap=upload stride=1 alloc=1024 initial=0xac3
[t=     54.6ms] [dx12-native] SELF-TEST OK (map write/read verified); tex=dx12-tex#1 64x64 fmt=6 usage=0xc mips=1 layers=1; srv=0 sampler=#0 buffer(heap=upload size=1024 stride=1) gpu_work=0
[t=     55.1ms] [dx12-native] createDevice: adapter="AMD Radeon RX 9070 XT" FL=12_2 session=created self_test=ok
[t=     60.9ms] [dx12-native] createTextureView clamped mip range (base=3 levels=4) to (base=3 levels=1) for a 4-mip texture; later clamps are silent
[t=     62.0ms] [dx12-native] create texture: GpuFormat ordinal 55 has no standalone DXGI texture format
[t=     62.3ms] [dx12-native] resource handle 0x0000000200000001 is stale: the object was destroyed and the slot reused
[t=     63.0ms] [dx12-native] destroy texture handle=0x0000000300000001 name="dx12-tex#4 8x8 fmt=6 usage=0x4 mips=1 layers=1"
```

Leases used (released after each run): `2423a2c8d4e44b79b1a64ecee5bea824`, `958228c940c94529a60eb5e947b030b6`,
`267049bacb8f4b46b94e36e68107ae41`. No client/JVM game was launched.

## 6. Remaining calls for the Java self-test chain

`Dx12Device` and `Dx12Backend.selfTestJavaResources` are covered. The next two Java self-tests in
`Dx12Backend.createDevice` need these exports (all currently stubs), in call order:

### 6.1 `selfTestCommandLayer` (W2 `gpu::cmd`/`gpu::copy`)

1. `dx12CreateCommandEncoder` — per-context allocator/list/fence (`CommandContext`).
2. `dx12BeginCommandList` — `ensureListOpen()` before the first copy.
3. `dx12CopyBuffer` ×2 — staging→src and src→dst.
4. `dx12WriteToTexture` — staging→texture (`Dx12TransientMemory.uploadStaging` also uses
   `dx12CreateBuffer` + `dx12MapBuffer`, which are wired).
5. `dx12CopyTextureToBuffer` — texture→readback buffer.
6. `dx12EndCommandList` + `dx12Submit` — close and execute, return the new fence value.
7. `dx12GetFenceValue` (fence token creation) and `dx12WaitForFence` (5 s timeout).
8. `dx12DestroyCommandEncoder`.
9. `dx12MapBuffer` on the READBACK buffer for verification (wired; needs MAP_READ, which the
   bridge already enforces).

### 6.2 `selfTestSurface` (W2 `gpu::swapchain`/`gpu::surface`, W3 `dx12BlitSurface`)

1. `dx12CreateSurface(hwnd)` — DXGI flip swapchain; `Dx12GpuSurface` also calls
   `dx12SurfacePresentModes`.
2. `dx12ConfigureSurface(640, 480, mode)`.
3. `dx12AcquireSurface`.
4. `dx12BlitSurface(ctx, surface, 0L)` — the `clearToRed` path (null source = clear only).
5. `dx12GetFenceValue` / `dx12WaitForFence` (5 s) for the submit.
6. `dx12PresentSurface`, `dx12DestroySurface`.
7. Diagnostics used by the surface class: `dx12GetBackBufferHandle`, `dx12GetActiveSurfaceHandle`,
   `dx12ReadbackSurfacePixels`, `dx12IsSurfaceSuboptimal`.

`dx12BlitSurface` is the first `redstone-passes` (W3) export and belongs to the blit owner; the
rest are W2. `dx12GetDeviceHandle`/`dx12GetQueueHandle` are only needed once FFX (W5) attaches.

## 7. Deviations from the frozen oracle

| # | Oracle | Rust W3 | Why |
|---|---|---|---|
| 1 | `dx12CreateDevice` returns `"ERROR: …"` on a failed device and Java keeps going | throws `IllegalStateException` (probe returned only on success) | a failed device cannot serve any later export; the adapter already catches `Throwable` and falls back to GL. A silently dead renderer is the worse outcome |
| 2 | handles are raw `Dx12Object*`; stale = arbitrary memory | `(generation, slot)` + kind check; stale/wrong-kind throw | `PORTING-MANIFEST-support.md` §3 requires `Handle<T>` + registry + generation |
| 3 | `createBuffer` stores `size` and derives stride from `Height == 1` at the FFX boundary | `BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE = 1, size)` | the JNI ABI has no stride field; stride 1 is at least *explicit*. W5 must add a stride-carrying path for FFX buffers (`CONTRACTS.md` §1) |
| 4 | SRV mip range is `max(0, baseMip)`/`max(1, mipLevels)`, out-of-chain accepted | the range is clamped into the chain, once-warned | the typed `SrvViewDescription` rejects out-of-range mips; the ABI boundary must not fail where C++ succeeded |
| 5 | SRV created in a CPU-only mirror heap **and** the shader-visible heap | shader-visible heap only | the mirror existed only as a `CopyDescriptorsSimple` source for `pushDescriptors` (`RESOURCES.md` §7); the bridge has no push path yet. `CbvSrvUavHeap::create_with_cpu_mirror` is the switch when W3 draw state lands |
| 6 | `destroyObject` enqueues a deferred delete keyed by the queue fence | immediate release | no command lists exist in W3, so nothing can reference the object; the deferred-delete queue is W2 `cmd` |
| 7 | `EnsureDevice` creates draw/RTV/DSV heaps too | only the SRV/UAV + sampler heaps the resource subset uses | command/pipeline/surface layers own the rest (`RESOURCES.md` §6); creating unused 16k-slot heaps would hide their ownership |
| 8 | `mapBuffer(read=false, write=false)` maps and returns a pointer | `InvalidArgument` | the Java `MappedView` contract always sets one direction; a request with neither is a caller bug |
| 9 | `destroyObject(nullptr)`/`unmapBuffer(nullptr)` are silent | same (silent/warn), never throw | Java cleanup paths |
| 10 | `dx12RunDxrSmokeTest` runs the DXR scene | returns a W4 notice | the DXR scene is `redstone-rt` (W4); Java only logs the line (`Dx12Device.java:157`) |
| 11 | C++ globals are destroyed at DLL unload, so `destroyDevice` runs and the validation inventory is written | the `OnceLock` session is never dropped (Rust statics have no destructor on `FreeLibrary`/process exit) | there is no device-teardown export in ABI v1. A debug-layer run therefore misses `[dx12-val] session end (inventory written)`; add an explicit teardown export (or a JVM shutdown hook) when W6 owns the lifecycle |

The exception *class* matches (`java.lang.IllegalStateException`); only cases 1 (device failure)
and the handle-validation cases differ from "return 0 silently".

## 8. Regeneration hazard

`renderer/tools/abi/gen_abi.py` regenerates `exports/w2.rs` … `exports/w6.rs` from
`abi_manifest.json`; running it without flags **replaces the W3-wired bodies with stubs**. The
wired semantics live in `state.rs`/`bridge.rs`; after a regeneration, re-point the eleven export
bodies in §4.1 at `crate::bridge::*` (the only changed lines are the function bodies/parameter
names). `--check` and `--verify-dll` are unaffected — they validate the symbol contract, which this
wave does not change.

## 9. Verification (this task)

From the repo root unless noted. `cargo` commands run in `renderer/`.

```text
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
  cargo exit: 0; dx12_mc.dll 639488 bytes sha256=101def86c42e0d65
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
cargo fmt --all -- --check                    # no diff
cargo test --workspace                        # all pass; GPU/lease-gated tests ignored
cargo test -p redstone-native                 # 8 passed (handle table, clamp, zero caps)
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo check --workspace                       # clean
```

CPU test evidence (no device): `state::tests::*` cover the zero/null handle, stale handle after
destroy, slot reuse generation bump, double-take, unknown index, mip clamp boundaries, the oracle's
zero capability line, and a fresh bridge reporting no session.

## 10. Next W3 steps

1. **Command layer**: wire §6.1 exports on top of `gpu::cmd` (`CommandContext`, the three-slot ring,
   deferred deletes) and re-run `selfTestCommandLayer` in the temp-JVM harness. This is also where
   `dx12DestroyResource` must move to the deferred-delete queue.
2. **Surface layer**: wire `gpu::surface`/`swapchain` + `dx12BlitSurface` and re-run
   `selfTestSurface` against the real window; HDR format decision is already in W2.
3. **Draw/pipeline**: `dx12CreateGraphicsPipeline`/`dx12SetPipeline`/`dx12PushDescriptors` with the
   draw ring; the SRV heap then needs `create_with_cpu_mirror` if `pushDescriptors` copies
   descriptors instead of writing them in place.
4. **Raw handle accessors**: add `Device::raw_device_handle`/`Queue::raw_handle` (or re-export the
   `Interface` trait) to wire `dx12GetDeviceHandle`/`dx12GetQueueHandle` for W5 FFX.
5. **Stride path**: a stride-carrying buffer export or a contract record for FFX buffers before W5
   (`CONTRACTS.md` §1).
6. **Threading**: the W2 async renderer, if ported, will call exports from a second thread; the
   bridge mutex already serializes, but `dx12MapBuffer`'s ByteBuffer crosses threads by design and
   must keep the ABI's "valid until unmap" rule.
7. **Teardown**: ABI v1 has no "destroy device" export, so the process-wide session lives until
   process exit and its `Device::Drop` (InfoQueue callback unregister + validation-session end)
   never runs. W6 needs either a new export or a JVM shutdown hook to close the validation
   inventory deterministically on debug-layer runs.
