# JNI-BRIDGE.md — W3 device/resource/command JNI session and handle registry

Status: **W3 deliverable** (real JNI bridge on top of the W2 renderer: device, resources and the
command-encoder subset). Implementation: `renderer/crates/native/src/{state.rs,bridge.rs}` plus
the wired bodies in `renderer/crates/native/src/exports/{w2.rs,w4.rs}`. Contract sources:
`renderer/docs/ABI.md`, `renderer/docs/DEVICE.md`, `renderer/docs/RESOURCES.md`,
`renderer/docs/COMMAND.md`, `renderer/docs/PORTING-MANIFEST-support.md` §3/§5/§6, and the frozen oracle
`native/src/{jni_bridge.cpp,dx12_device.cpp}` (tag `cpp-reference-2026-12-13`).

This wave replaces the W0 stubs that Java's `Dx12Device` constructor,
`Dx12Backend.selfTestJavaResources` and `Dx12Backend.selfTestCommandLayer` touch. The command
layer is a second generation-checked registry of W2 `CommandContext`s; the copy/upload/fence
exports are real, the clear/render-pass/draw exports stay ABI v1 stubs (they belong to the
pipeline and surface owners). The symbol set is unchanged (**199/199** `Java_*` exports;
`gen_abi.py --verify-dll`).

## 0. Summary

| Item | W3 delivery |
|---|---|
| Session | one `Device`/queue/fence per process in `OnceLock<Mutex<Bridge>>`; SRV/UAV + sampler heaps created with it |
| Handles | `(generation << 32) \| (slot + 1)`; slot + generation + kind validated on every use; `0` = absent |
| Errors | typed `BridgeError` → `java.lang.IllegalStateException` (oracle's `throwJava`); every export panic-safe through `EnvUnowned::with_env` |
| Device exports | `dx12CreateDevice`, `dx12GetCapabilities`, `dx12GetTimestampFrequency`, `dx12RunDxrSmokeTest` (W4 notice) |
| Resource exports | `dx12CreateTexture`, `dx12CreateBuffer`, `dx12CreateSampler`, `dx12CreateTextureView`, `dx12MapBuffer`, `dx12UnmapBuffer`, `dx12DestroyResource` |
| Command exports | `dx12CreateCommandEncoder`, `dx12DestroyCommandEncoder`, `dx12BeginCommandList`, `dx12BeginCommandListWithWait`, `dx12EndCommandList`, `dx12Submit`, `dx12GetFenceValue`, `dx12WaitForFence`, `dx12IsListOpen`, `dx12CopyBuffer`, `dx12WriteToTexture`, `dx12CopyBufferToTexture`, `dx12CopyTextureToBuffer`, `dx12CopyTextureToTexture` |
| Command model | each encoder is a W2 `CommandContext` (3-slot allocator/list ring, one open list); one process-wide `CommandSync` (open-list count + highest submitted queue-fence value) and one deferred-delete queue live in the session |
| Teardown | encoder destroy waits its last submission, closes a stray list, and drains the deferred queue when the whole queue is provably idle; `dx12DestroyResource` defers while a list is open or the GPU is behind |
| Evidence | two temp-JVM harnesses on a real AMD RX 9070 XT: direct-export **45/45** checks and real Java adapter **261/261** checks, both with a clean validation session (§5) |
| Remaining for the Java self-test chain | the surface self-test (9 exports) plus clears/render passes/draws, listed in §6 |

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
                  │    ├─ SamplerHeap::create(&device)               2,048 slots
                  │    ├─ CommandSync::new()                         open-list count + queue fence
                  │    └─ RetireQueue<DeferredObject>::new()         deferred deletes
                  └─ Bridge::resource_self_test()                     the oracle's probe

Java  Dx12Native.dx12CreateCommandEncoder()
        └─ state::create_command_encoder()
             └─ CommandContext::new(&device, session.sync.clone())
                  └─ registry handle → Bridge::encoders: HandleTable<CommandEncoder>
```

* `static BRIDGE: OnceLock<Mutex<Bridge>>` holds `Option<Session>` and the two handle tables
  (resources and command encoders). Creation is lazy: any resource/command export calls
  `ensure_session()` first, exactly like the oracle's
  `ensureDevice()` gate in `createTexture`/`createBuffer`/… The device is created **once**; later
  `dx12CreateDevice` calls reuse it and re-run the probe (`session=reused` in the log).
* `DeviceConfig::from_env()` keeps the W2 switches (`DX12_DEBUG_LAYER`, `DX12_DEBUG_GPU_VALIDATION`,
  `DX12_DRED`); Java pushes no device config, matching the oracle.
* The session creates the two heaps the resource subset needs. RTV/DSV heaps, the push ring and the
  pipeline caches belong to the W2 command/pipeline layer (`RESOURCES.md` §6) and are deliberately
  absent until those exports are wired.
* `Session` owns the `Device`; `Device` owns the direct queue and queue fence. The bridge never calls
  `wait_idle` on its own; GPU work only happens through the command exports below.
* A partial session is impossible: `Session::create` returns `Err` before it is stored, and the
  failed `Device` is dropped (ending any validation session it started). `BridgeError::Device`
  carries the typed `GpuError` to Java.
* `unsafe impl Send for Bridge` is the single auto-trait exception, with a SAFETY note in
  `state.rs`: all COM access (resources, command contexts, queues and fences) happens under
  `Mutex<Bridge>`, and the only raw pointer (`mapped_base`) is the mapping the ABI already hands
  to Java.

Exactly one device per process is the W2 contract (`DEVICE.md` §8: the validation session is
process-global). A second `dx12CreateDevice` does not create a second device.

## 1.1 Command encoders

| Aspect | W3 bridge behaviour |
|---|---|
| Registry | encoders are their own `HandleTable<CommandEncoder>`, so a resource handle passed as `ctx` is `WrongKind` ("a texture, not a command encoder"), not "stale" |
| Creation | `CommandContext::new` (three allocators + three lists + queue-fence clone); the session's `CommandSync` is cloned into it, so the oracle's process-wide open-list count and queue-fence value are shared by every encoder |
| Begin | `begin` is idempotent; the ring slot is `submits % 3`; it waits that slot's last submitted fence with the W2 5 s bound (`COMMAND.md` §3) and resets allocator + list |
| End | end-of-list `COMMON` restores, copy-scratch retirement, `list.Close()`, open-list count −1 |
| Submit | close → `ExecuteCommandLists` → `Fence::signal_next` → `sync.update_queue_fence`; **never waits**, returns the new queue-fence value (the oracle's `submitCommandList`, `dx12_device.cpp:2766-2834`) |
| Fence token | Java's `createFence` reads `dx12GetFenceValue` (the global queue fence, exactly the oracle's `currentQueueFenceValue`) and waits `value + 1` through `dx12WaitForFence`, which waits the device queue fence. A timeout is `false`, never an exception (`jni_bridge_p3.cpp:90-114`); a `timeoutNs = 0` poll is answered from `GetCompletedValue` with no wait event (vanilla's staged-buffer recycle polls every frame — the oracle's P60 fast path) |
| Teardown | `destroy` waits the context's last ticket, closes a stray open list, drains the context's own queue; the bridge then drains the **session** deferred queue only when `open_lists == 0 && fence completed >= queue fence` (the oracle's `flushPendingDeletes(force=true)` precondition), otherwise it flushes what the fence covers |

`Begin`/`End`/`Submit`/`IsListOpen` and every recording export validate the `ctx` handle first, so
a stale encoder throws `IllegalStateException` instead of recording into a dropped context.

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
| wrong kind | `dx12MapBuffer` on a texture, `dx12CreateTextureView` on a buffer, `dx12Submit` on a texture → `WrongKind` |
| double destroy | second call is a warn-only no-op (destructors must not throw) |

The resource registry stores `Object::{Texture, Buffer, Sampler, TextureView}`; the command
registry stores `CommandEncoder` (a W2 `CommandContext`). Two tables share the same handle layout
and generation rules, and a failed lookup consults the other table so the error names the actual
kind. A texture view keeps its `TextureView` (descriptor slot + handles) and releases the slot back
to the SRV heap on destroy; a sampler releases its sampler-heap slot. Java's view-count discipline
(`Dx12GpuTexture.addViews/removeViews`) is still what keeps the texture alive while views exist.

**Generation check is the point.** On the W3 harness run the self-test consumed generation 1 of
slots 0–3, so the first Java-created texture was `0x0000000200000001` (slot 0, generation 2) and a
call with the destroyed `0x…00000001` handle threw *stale* instead of operating on the new texture:

```text
[dx12-native] resource handle 0x0000000200000001 is stale: the object was destroyed and the slot reused
```

**Lifetime rules.** A handle is valid until `dx12DestroyResource` / `dx12DestroyCommandEncoder`;
the direct `ByteBuffer` from `dx12MapBuffer` is valid until the paired `dx12UnmapBuffer` (or
destruction) and must not be retained (`ABI.md`, ByteBuffer note). With the command layer live,
`dx12DestroyResource` no longer releases immediately when the GPU may still reference the object:
the registry entry moves to the session's W2 `RetireQueue` (the shared `CommandSync` supplies the
`queue_fence_value + 1` / open-list-sentinel rule of `RESOURCES.md` §9) and is released by the next
flush. `should_defer_release(open_lists, queue_fence, completed)` is the pure predicate:
`open_lists > 0 || completed < queue_fence`. A deferred object keeps its handle stale immediately
(the handle slot is retired when it is taken, not when the COM reference is released), so Java
cannot resurrect it while it is queued. Buffers are unmapped before deferral.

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
  open command list. `dx12DestroyCommandEncoder` follows the same rule (a failed fence wait is
  logged, not thrown).
* Command recording failures carry the W2 `CommandError` text through `BridgeError::Command`
  (`copyBufferToBuffer: …`, `copyBufferToTexture: no open command list`, …), so the Java message
  names the operation exactly like the oracle's `throwJava(env, "dx12CopyBuffer: " + err)`.
* `dx12WaitForFence` distinguishes a **timeout** (`GpuError::FenceTimeout` → `false`) from a real
  error (`WaitFailed`, device lost, … → `IllegalStateException`). Java's `GpuFence.awaitCompletion`
  uses `timeout = 0` as a poll and relies on `false`, not on an exception.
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
| `dx12DestroyResource` | every `close()` | kind-specific release (SRV/sampler slot returned; buffer unmapped); deferred through the session queue while a list is open or the GPU is behind |

### 4.2 Wired command layer

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateCommandEncoder` | `Dx12CommandEncoderBackend` ctor, `Dx12Device.timestampCtx` | `CommandContext::new(&device, sync.clone())` → registry handle; `IllegalStateException` on failure |
| `dx12BeginCommandList` | encoder ctor, `ensureListOpen` | `CommandContext::begin` (idempotent, ring slot, slot-fence wait, 5 s bound) |
| `dx12BeginCommandListWithWait` | ABI parity with the oracle (no 26.4 caller) | `begin_with_wait(device, waitForValue)` |
| `dx12EndCommandList` | `close()` | `CommandContext::end` (COMMON restore, staging retirement, `Close`) |
| `dx12Submit` | `submit()` | close + `ExecuteCommandLists` + signal; returns the new queue-fence value; no wait |
| `dx12GetFenceValue` | `createFence`, `submit()` diagnostics | the global queue-fence value (`CommandSync::queue_fence_value`), 0 before the device |
| `dx12WaitForFence` | `GpuFence.awaitCompletion` | device queue-fence wait with the Java nanosecond timeout; `false` on timeout |
| `dx12IsListOpen` | `ensureListOpen` | `CommandContext::is_open` |
| `dx12CopyBuffer` | `writeToBuffer`, `copyToBuffer`, `Dx12TransientMemory` | `copy_buffer_to_buffer` (`COPY_SOURCE`/`COPY_DEST`, DEFAULT destination restored to `GENERIC_READ`) |
| `dx12WriteToTexture` | `writeToTexture` | `copy_buffer_to_texture` with `srcWidth/srcHeight = width/height` (the oracle's mapping) |
| `dx12CopyBufferToTexture` | `copyBufferToTexture` | `copy_buffer_to_texture` (single legal footprint or the 512-aligned repack, `COMMAND.md` §5) |
| `dx12CopyTextureToBuffer` | `copyTextureToBuffer`, screenshots, lightmap dumps | `copy_texture_to_buffer`; the compact per-row layout is preserved (§7 #12) |
| `dx12CopyTextureToTexture` | `copyTextureToTexture`, RT colour copy | same-format sub-rect copy with both sides restored to `COMMON` |
| `dx12DestroyCommandEncoder` | `close()` | `CommandContext::destroy` (wait last ticket, close stray list) + deferred-queue drain when idle |

### 4.3 Still stubs (unchanged, ABI v1)

* **Clears / render pass (W2 `cmd`)**: `dx12ClearColorTexture*`, `dx12ClearDepthTexture*`,
  `dx12BeginRenderPass`, `dx12EndRenderPass`, `dx12WriteTimestamp`,
  `dx12CreateQueryPool`, `dx12GetTimestampNow`, `dx12ReadQueryValue*`.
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

Two harnesses (git-ignored temp path `renderer/.tmp/jni-harness/`) load `Dx12Native` from
`java-mod/build/classes/java/main` and the DLL as a classpath resource (the adapter's own
extraction path), so no game or Prism instance is involved:

* `JniHarness.java` calls `Dx12Native.dx12CreateDevice` and then the command self-test sequence
  (create buffer/texture, staging write, buffer copy, texture write, texture readback, submit,
  wait, map/readback, teardown) through the native exports only.
* `AdapterHarness.java` drives the **real Java adapter classes** — `Dx12CommandEncoderBackend`
  (ctor, `createFence`, `writeToBuffer`, `copyToBuffer`, `writeToTexture`, `copyTextureToBuffer`,
  `submit`, `close`), `Dx12GpuBuffer`, `Dx12GpuTexture` and `Dx12TransientMemory` — with the exact
  call sequence `Dx12Backend.selfTestCommandLayer` uses (`Dx12Backend.java:355-439`). This is the
  closest runnable form of that self-test without Minecraft.

```powershell
# from the repo root
python factory/cli.py lease acquire --kind gpu --owner w3-jni-command --ttl 300 --json
$env:DX12_WORKSPACE = (Get-Location).Path
$env:DX12_DEBUG_LAYER = "1"      # assert the validation session
$env:DX12_LOG_VERBOSE = "1"
# classes compiled against java-mod/build/classes/java/main + java-mod/build/compile-cp.txt;
# the classpath root also contains the built dx12_mc.dll as /dx12_mc.dll.
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" JniHarness
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" AdapterHarness
python factory/cli.py lease release --kind gpu --id <leaseId>
```

Final runs (DLL 779264 bytes sha256 `6ae1523a65698e30`, AMD Radeon RX 9070 XT, 2026-12-13):

```text
[harness] probe=AMD Radeon RX 9070 XT (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (map write/read verified); …
[harness] commandEncoder=0x100000001
[harness] fence before submit=0 target=1
[harness] submit returned fence=1
[harness] buffer readback ok (256 bytes, first=0x00 last=0xFF)
[harness] texture readback ok (8x8 RGBA8, row0[0]=0x00 row7[7]=0xFF)
[harness] texture->texture readback ok
[harness] exception ok: null command encoder -> java.lang.IllegalStateException: resource handle
          0x0000000000000000 is not registered (never created, or destroyed)
[harness] exception ok: texture handle used as command encoder -> java.lang.IllegalStateException:
          resource handle 0x0000000300000003 is a texture, not a command encoder
[harness] exception ok: negative copy size -> java.lang.IllegalStateException: invalid argument:
          size must not be negative (got -4)
[harness] exception ok: stale command encoder after destroy -> java.lang.IllegalStateException:
          resource handle 0x0000000100000001 is stale: the object was destroyed and the slot reused
[harness] command encoder teardown ok (stale handle rejected)
[harness] teardown drain: [t=     77.3ms] [dx12-native] drainPendingDeletes: released=1 (GPU idle)
[harness] deferred-delete teardown verified (defer -> idle drain)
[harness] validation: layer=on sink=…\dll-diag-validation.log sessionBegin=true corruption=0
          errors=0 warnings=0 clean=true
[harness] checks=45 failures=0
[harness] HARNESS OK
```

```text
[adapter] pid=12860
[dx12-java] copyToBuf srcBuf=200000001 srcOff=0 srcLen=256 dstBuf=200000002 dstOff=0
[dx12-java] submit: SYNC fallback (no active surface or previous frame pending) fence=0
[adapter] buffer readback ok first=0x00 last=0xFF
[adapter] texture readback ok row0[0]=0x00 row7[7]=0xFC
[dx12-java] close: begin
[dx12-java] close: after destroyCommandEncoder
[dx12-java] transientMemory.close: current=0 queuedFrames=1
[adapter] encoder/buffer/texture teardown ok
[adapter] validation: layer=on corruption=0 errors=0 warnings=0 clean=true
[adapter] checks=261 failures=0
[adapter] HARNESS OK
```

`dll-diag.log` (workspace = repo root) mechanism lines, JniHarness run:

```text
[t=     68.5ms] [dx12-cmd] context created: ring=3 queue_fence=0 open_lists=0
[t=     68.5ms] [dx12-native] createCommandEncoder ok handle=0x0000000100000001 ring=3 allocator/list slots
[t=     68.6ms] [dx12-cmd] list-begin submits=0 slot=0 wait=0 open_lists=1
[t=     68.6ms] [dx12-native] beginCommandList ok handle=0x0000000100000001 wait=0 open=true
[t=     71.0ms] [dx12-cmd] copyBufferToTexture packed-copy repack rows=8 row_bytes=32 pitch=256 scratch_off=0
[t=     71.1ms] [dx12-cmd] copyTextureToBuffer compact per-row readback (8x8 fmt=28 rowBytes=32 dstOff=0) —
              footprint RowPitch/Offset are NOT 256/512 aligned (S5 UB by spec; needs a padded readback allocation)
[t=     72.4ms] [dx12-cmd] list-end open_lists=0 pending=1
[t=     72.4ms] [dx12-cmd] submitCommandList: frame=1 queue_fence=1
[t=     72.4ms] [dx12-cmd] submit done v=1 qf=1
[t=     72.4ms] [dx12-native] submit ok handle=0x0000000100000001 fence=1 queue_fence=1 flushed=0
[t=     72.5ms] [dx12-native] destroy deferred handle=0x0000000200000005 until queue fence 2 (open lists or GPU work in flight)
[t=     72.6ms] [dx12-native] waitForFence poll value=1001 completed=0 -> false
[t=     75.7ms] [dx12-native] endCommandList ok handle=0x0000000100000001 open=false
[t=     77.0ms] [dx12-native] drainPendingDeletes: released=1 (GPU idle)
[t=     77.0ms] [dx12-native] destroyCommandEncoder done handle=0x0000000100000001 flushed=1 idle=true
```

The same command path through the real Java adapter (`AdapterHarness`), including Java's own log:

```text
[t=     66.0ms] [dx12-cmd] context created: ring=3 queue_fence=0 open_lists=0
[t=     67.1ms] [dx12-cmd] list-begin submits=0 slot=0 wait=0 open_lists=1
[t=     74.1ms] [dx12-cmd] copyBufferToTexture packed-copy repack rows=8 row_bytes=32 pitch=256 scratch_off=0
[t=     74.5ms] [dx12-cmd] copyTextureToBuffer compact per-row readback (8x8 fmt=28 rowBytes=32 dstOff=0) …
[t=     74.7ms] [dx12-cmd] submit done v=1 qf=1
[t=     74.7ms] [dx12-native] submit ok handle=0x0000000100000001 fence=1 queue_fence=1 flushed=0
[t=    319.6ms] [dx12-cmd] context destroyed: pending_at_destroy=1 dropped=1 submits=1
[t=    319.8ms] [dx12-native] destroyCommandEncoder done handle=0x0000000100000001 flushed=0 idle=true
[t=    320.4ms] [dx12-native] destroy buffer handle=0x0000000100000005 name="dx12-buf#5 524288B usage=0x12 heap=upload"
```

**Validation.** Both runs are clean over the whole recording/submit/teardown window:
`corruption=0 error=0 warning=0` (the harness reads the validation sink from its own
`[val-session] begin pid=…` line). After the JVM leaves `main`, the debug layer writes its
**process-exit live-object inventory** (`Process is terminating …`, `Live Producer/Live Object`
lines, all `sev=WARNING id=0`): 46 lines for the direct run, 42 for the adapter run. Those are the
objects the ABI v1 has no way to destroy — §7 #11 (no `destroyDevice` export) — not messages
about any recorded command; the oracle's C++ DLL avoided them only by running `destroyDevice` in
DllMain.

The harness also covers the ABI-boundary mip clamp, the re-map after a rejected map request, a
zero-timeout poll that must return `false` instead of throwing, and a deferred destroy of the
512 KiB staging block *after* submit (while the GPU is still working) that the encoder teardown
then drains.

Leases used and released: `502647cdc7fe4bdbbcbf4ee6994fe711`, `d5e715bb2676414f86f7786b20a27f00`.
No client/game was launched.

## 6. Remaining calls for the Java self-test chain

`Dx12Device`, `Dx12Backend.selfTestJavaResources` and the
`Dx12CommandEncoderBackend`/`Dx12TransientMemory` command path are covered. The remaining Java
self-test in `Dx12Backend.createDevice` is `selfTestSurface`, followed by the clears/render-pass
and draw exports the running client uses:

### 6.1 `selfTestSurface` (W2 `gpu::swapchain`/`gpu::surface`, W3 `dx12BlitSurface`)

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

### 6.2 Basic encoder path still stubbed (clears / render passes / draws)

`dx12ClearColorTexture`(+`Region`), `dx12ClearDepthTexture`(+`Region`), `dx12BeginRenderPass`,
`dx12EndRenderPass`, `dx12SetScissor`, `dx12SetPipeline`, `dx12SetVertexBuffer`,
`dx12SetIndexBuffer`, `dx12PushDescriptors`, `dx12Draw`/`dx12DrawIndexed`/`*Indirect`, the
timestamp query pool exports, and the async renderer bundle. The W2 recording APIs behind them
already exist (`COMMAND.md` §6/§7, `PIPELINE.md`); wiring them needs the per-context
`FrameViewAllocator`/`DrawHeap` lifetime work that the surface/pipeline waves own.

## 7. Deviations from the frozen oracle

| # | Oracle | Rust W3 | Why |
|---|---|---|---|
| 1 | `dx12CreateDevice` returns `"ERROR: …"` on a failed device and Java keeps going | throws `IllegalStateException` (probe returned only on success) | a failed device cannot serve any later export; the adapter already catches `Throwable` and falls back to GL. A silently dead renderer is the worse outcome |
| 2 | handles are raw `Dx12Object*`; stale = arbitrary memory | `(generation, slot)` + kind check; stale/wrong-kind throw | `PORTING-MANIFEST-support.md` §3 requires `Handle<T>` + registry + generation |
| 3 | `createBuffer` stores `size` and derives stride from `Height == 1` at the FFX boundary | `BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE = 1, size)` | the JNI ABI has no stride field; stride 1 is at least *explicit*. W5 must add a stride-carrying path for FFX buffers (`CONTRACTS.md` §1) |
| 4 | SRV mip range is `max(0, baseMip)`/`max(1, mipLevels)`, out-of-chain accepted | the range is clamped into the chain, once-warned | the typed `SrvViewDescription` rejects out-of-range mips; the ABI boundary must not fail where C++ succeeded |
| 5 | SRV created in a CPU-only mirror heap **and** the shader-visible heap | shader-visible heap only | the mirror existed only as a `CopyDescriptorsSimple` source for `pushDescriptors` (`RESOURCES.md` §7); the bridge has no push path yet. `CbvSrvUavHeap::create_with_cpu_mirror` is the switch when W3 draw state lands |
| 6 | `destroyObject` enqueues a deferred delete keyed by the queue fence | same mechanism, in the bridge: the session owns a W2 `RetireQueue` over the registry entries and releases when `open_lists == 0` and `completed >= queue_fence_value`; an object destroyed while a list is open gets the oracle's sentinel and is back-filled at flush | `RESOURCES.md` §9; `Destroy` cannot throw, so a *stale* handle is still a warn-only no-op unlike the oracle's UB on a dangling pointer |
| 7 | `EnsureDevice` creates draw/RTV/DSV heaps too | only the SRV/UAV + sampler heaps the resource subset uses | command/pipeline/surface layers own the rest (`RESOURCES.md` §6); creating unused 16k-slot heaps would hide their ownership |
| 8 | `mapBuffer(read=false, write=false)` maps and returns a pointer | `InvalidArgument` | the Java `MappedView` contract always sets one direction; a request with neither is a caller bug |
| 9 | `destroyObject(nullptr)`/`unmapBuffer(nullptr)` are silent | same (silent/warn), never throw | Java cleanup paths |
| 10 | `dx12RunDxrSmokeTest` runs the DXR scene | returns a W4 notice | the DXR scene is `redstone-rt` (W4); Java only logs the line (`Dx12Device.java:157`) |
| 11 | C++ globals are destroyed at DLL unload, so `destroyDevice` runs and the validation inventory is written | the `OnceLock` session is never dropped (Rust statics have no destructor on `FreeLibrary`/process exit) | there is no device-teardown export in ABI v1. A debug-layer run therefore misses `[val-session] end (inventory written)` and gets the layer's process-exit live-object inventory instead (§5); add an explicit teardown export (or a JVM shutdown hook) when W6 owns the lifecycle |
| 12 | `copyTextureToBuffer` compact per-row footprint (S5 residual: `RowPitch`/`Offset` not 256/512 aligned) | preserved bit-identically because the Java readback allocation is compact; the once-warned bridge line carries the numbers | the measured debug layer on this runtime does **not** flag the footprint, so the session stays clean; fixing it properly needs the padded readback contract on the Java side (`COMMAND.md` §5) |
| 13 | `dx12GetFenceValue`/`dx12WaitForFence` ignore `ctx` | both validate the encoder handle first, then use the device queue fence | the fence is device-global (the oracle's reason for ignoring `ctx`), but a stale/wrong-kind handle is a Java bug; failing fast is the registry contract and cannot change the waited value |
| 14 | `destroyCommandEncoder` only decrements the open-list count and flushes | `CommandContext::destroy` waits the context's last ticket, closes a stray list, then the bridge drains the session queue **only when the whole queue is idle**, else flushes | a one-shot encoder that submitted work would otherwise leave its post-submit deferred deletes pending until the next frame's submit (`queue_fence_value + 1`); draining on a provably idle queue is the oracle's `flushPendingDeletes(force=true)` precondition and what "teardown drains" means here |

The exception *class* matches (`java.lang.IllegalStateException`); only cases 1 (device failure)
and the handle-validation cases differ from "return 0 silently".

### 7.1 W2 surface gaps this wave had to work around

1. **Compact readback is not expressible legally.** `footprint::ReadbackPlan::plan` picks the
   per-row (spec-invalid) branch on `row_bytes % 256` alone, so a 256-aligned *staging* destination
   cannot select the legal single-copy branch — `CommandContext::copy_texture_to_buffer` has no
   padded-footprint form. The bridge keeps Java's compact layout (the only contract the ABI has)
   and logs the residual; on this runtime's debug layer the footprint is not flagged (§5), but a
   stricter validator could. Fix: padded readback allocation on the Java side, or a W2
   `copy_texture_to_buffer_padded`.
2. **`cmd::Retired` is resource-shaped.** It only carries `Texture`/`Buffer` (its own copy-scratch
   use), so deferring a destroyed sampler/texture-view needed a bridge-owned
   `RetireQueue<DeferredObject>`; `RetireQueue<T>` is generic but one shared queue type would avoid
   the second instance.
3. **No "is the device idle" predicate.** The teardown drain condition
   (`open_lists == 0 && completed >= queue_fence_value`) is computed in the bridge from
   `CommandSync` + `Device::fence()`; a W2 helper would keep that invariant in one place.
4. **`Fence::wait` has no event-free timeout path.** A zero-timeout poll creates and closes a Win32
   event when the value is unreached; W2's own per-frame consumers of `awaitCompletion(0)` would
   pay that. The bridge avoids `Fence::wait` for `timeoutNs = 0` (above).
5. **Empty-submit fence value.** `CommandContext::submit` returns the current queue-fence value for
   a closed list, the oracle returns `max(qf, 1)`; the both-cases stall is identical because
   nothing signals, but the "fence token = qf + 1" protocol assumes a following submit.

## 8. Regeneration hazard

`renderer/tools/abi/gen_abi.py` regenerates `exports/w2.rs` … `exports/w6.rs` from
`abi_manifest.json`; running it without flags **replaces the W3-wired bodies with stubs**. The
wired semantics live in `state.rs`/`bridge.rs`; after a regeneration, re-point the 25 export
bodies in §4.1/§4.2 (11 device/resource + 14 command) at `crate::bridge::*` (the only changed
lines are the function bodies/parameter names). `--check` and `--verify-dll` are unaffected — they
validate the symbol contract, which this wave does not change.

## 9. Verification (this task)

From the repo root unless noted. `cargo` commands run in `renderer/`.

```text
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
  cargo exit: 0; dx12_mc.dll 779264 bytes sha256=6ae1523a65698e30
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
cargo fmt --all -- --check                    # no diff
cargo test --workspace                        # all pass; 8 GPU/lease-gated tests ignored
cargo test -p redstone-native                 # 11 passed (handle table, clamp, zero caps,
                                              #   deferred-release predicate, two-handle split, args)
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo check --workspace                       # clean
```

CPU test evidence (no device): `state::tests::*` cover the zero/null handle, stale handle after
destroy, slot reuse generation bump, double-take, unknown index, mip clamp boundaries, the oracle's
zero capability line, a fresh bridge reporting no session/encoder, the `should_defer_release`
predicate (open list **or** GPU behind the queue fence), `get_mut_and_ref` (one mutable + one shared
handle, reversed order, same-object rejection, stale rejection), and the negative-argument errors.

## 10. Next W3 steps

1. **Surface layer**: wire `gpu::surface`/`swapchain` + `dx12BlitSurface` and re-run
   `selfTestSurface` against the real window; HDR format decision is already in W2.
2. **Clears / render passes**: wire `dx12Clear*`, `dx12Begin/EndRenderPass`, `dx12SetScissor` on
   `CommandContext::{clear_color_optimized, clear_depth, begin/end_render_pass}`; the per-context
   `FrameViewAllocator` and the `TextureDescription` clear hint already exist.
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
