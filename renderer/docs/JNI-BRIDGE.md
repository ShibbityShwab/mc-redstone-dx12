# JNI-BRIDGE.md — W3 device/resource/command/pipeline/render-pass JNI session and handle registry

Status: **W3 deliverable** (real JNI bridge on top of the W2 renderer: device, resources, the
command-encoder subset, the surface/swapchain layer, the graphics-pipeline compiler/binder and the
render-pass / clear / draw recording layer, plus the fullscreen scaled present blit and the
`hud_native` overlay composite).
Implementation:
`renderer/crates/native/src/{state.rs,bridge.rs,graphics.rs,surface_raw.rs,blit.rs,query_raw.rs}` plus the wired bodies in
`renderer/crates/native/src/exports/{w2.rs,w3.rs,w4.rs}`. Contract sources:
`renderer/docs/ABI.md`, `renderer/docs/DEVICE.md`, `renderer/docs/RESOURCES.md`,
`renderer/docs/COMMAND.md`, `renderer/docs/PIPELINE.md`,
`renderer/docs/PORTING-MANIFEST-support.md` §3/§5/§6, and the frozen oracle
`native/src/{jni_bridge.cpp,jni_bridge_p4.cpp,dx12_device.cpp}` (tag `cpp-reference-2026-12-13`).

This wave replaces the W0 stubs that Java's `Dx12Device` constructor,
`Dx12Backend.selfTestJavaResources` and `Dx12Backend.selfTestCommandLayer` touch, and the W3.4 block
adds the render-pass / clear / draw exports the game's render loop records with (§4.6). The command
layer is a second generation-checked registry of W2 `CommandContext`s, the pipeline layer is a
fourth registry of W2 `GraphicsPipeline`s, and the render-pass layer records through W2's
`begin_render_pass`/`clear_*`/`set_*`/`push_descriptors`/`draw_*` on the encoder's open list.
Timestamp query pools are a fifth registry (§1.4): a real D3D12 timestamp heap when the session can
create one, a CPU tombstone otherwise, so 26.4's `TimerQuery` no longer crashes `Minecraft.<init>`
on a zero handle. `dx12SetHudOverlay` state is generation-checked and composites the pushed GUI
texture through the same present-blit pipeline (§6.7). The symbol set is unchanged (**199/199**
`Java_*` exports;
`gen_abi.py --verify-dll`).

## 0. Summary

| Item | W3 delivery |
|---|---|
| Session | one `Device`/queue/fence per process in `OnceLock<Mutex<Bridge>>`; SRV/UAV + sampler heaps and the oracle's single draw descriptor ring created with it |
| Handles | `(generation << 32) \| (slot + 1)`; slot + generation + kind validated on every use; `0` = absent |
| Errors | typed `BridgeError` → `java.lang.IllegalStateException` (oracle's `throwJava`); every export panic-safe through `EnvUnowned::with_env` |
| Device exports | `dx12CreateDevice`, `dx12GetCapabilities`, `dx12GetTimestampFrequency`, `dx12RunDxrSmokeTest` (real DXR path from W4.0, `RT.md`) |
| Resource exports | `dx12CreateTexture`, `dx12CreateBuffer`, `dx12CreateSampler`, `dx12CreateTextureView`, `dx12MapBuffer`, `dx12UnmapBuffer`, `dx12DestroyResource` |
| Command exports | `dx12CreateCommandEncoder`, `dx12DestroyCommandEncoder`, `dx12BeginCommandList`, `dx12BeginCommandListWithWait`, `dx12EndCommandList`, `dx12Submit`, `dx12GetFenceValue`, `dx12WaitForFence`, `dx12IsListOpen`, `dx12CopyBuffer`, `dx12WriteToTexture`, `dx12CopyBufferToTexture`, `dx12CopyTextureToBuffer`, `dx12CopyTextureToTexture` |
| Command model | each encoder is a W2 `CommandContext` (3-slot allocator/list ring, one open list); one session `CommandSync` (open-list count + highest submitted queue-fence value) and one deferred-delete queue live in the session. The session sync mirrors the **device** queue fence (`CommandContext::new` attaches the fence's `Arc<FenceValues>`), so a submit made by a context with its own sync (the DXR smoke probe, `redstone_rt::stats`/`sun_mask` helpers) is still visible to the JNI fence token |
| Teardown | encoder destroy waits its last submission, closes a stray list, and drains the deferred queue when the whole queue is provably idle; `dx12DestroyResource` defers while a list is open or the GPU is behind |
| Surfaces | a third generation-checked `HandleTable<Surface>`; `dx12CreateSurface` uses the window client rect and `HdrConfig::from_env(0, 203)`, `configure`/`acquire`/`present` map to the W2 state machine, and a successful configure sets the oracle's `gActiveSurface` |
| Blit | `dx12BlitSurface(ctx, surface, 0)` records the oracle's null-source **black** clear (`[0,0,0,1]`, `dx12_surface.cpp:1407-1415`); a same-size/same-format source is a `CopyTextureRegion`; **any other size/format is the fullscreen sampling blit** (`blit.rs`: lazily compiled fullscreen-triangle VS + one of six PS variants, `LinearClamp` static sampler, top-left UV) into the acquired back buffer — the `render_scale != 100` present path. The variants are the oracle's `pso`/`psoSharpen`/`psoHdr`/`psoHdrSharpen`/`psoHud`/`psoHdrHud` set (W5.8): HDR10 sRGB→PQ/Rec.2020 at the pushed paper white, CAS sharpening on the non-upscaler path, and the PQ HUD overlay. The exact-size fast path is bypassed when HDR or CAS is active (§7 #18) |
| HUD overlay | `dx12SetHudOverlay(tex, w, h)` stores the **generation-checked** handle of Java's native-resolution GUI colour target in the session (`HudOverlayState`, the oracle's `gHudTex`/`gHudW`/`gHudH`); `0` clears it, a stale/wrong-kind push disables it with one evidence line, and destroying that texture clears it. After the world blit (copy **or** scaled) the same open list composites the overlay full-screen with the oracle's premultiplied-alpha `ONE`/`INV_SRC_ALPHA` PSO (`BlitVariant::Hud`, one per back-buffer format) before the `COMMON`/present handoff — the `hud_native=1` path (§6.7) |
| Submit/present handoff | `dx12Submit` records the queue-fence ticket on the active surface's acquired back buffer (`Surface::note_submitted`, the oracle's `submitCommandList` write), so a reacquire can wait for in-flight GPU work; `dx12PresentSurface` flushes the deferred-delete queue after the present fence |
| Readback | `dx12ReadbackSurfacePixels` is the oracle's diagnostic serializing 3×3 sample (wait idle → one-shot copy to a READBACK buffer → fence wait → `int[36]`); HDR10 texels are 10-bit-channel scaled, not PQ-decoded |
| Ray tracing (W4.0–W4.10) | `dx12RunDxrSmokeTest` runs `redstone_rt::dxr` (BLAS → TLAS → RTPSO → 64-byte SBT → `DispatchRays` → readback, `DXR smoke: hit=… miss=…`). W4.1 adds the real scene: `dx12RtUpdateSection` decodes the 26.4 packed section stream into BLAS geometry (water splices the cached SOLID palette), `dx12RtBuildScene` records ≤24 BLAS builds + a 4-slot TLAS (+ a separate water TLAS) on the caller's open list with retire tickets, `dx12RtRemoveSection`/`dx12RtClearScene` drop geometry, and `dx12RtStats` returns `sections=%d built=%d tris=%d tlas=%s`. W4.2/W4.3 add the authored mask: `dx12RtEnsurePipeline` builds the sun-cone RTPSO from the build-time shader artifact (runtime DXC fallback for other define sets), `dx12RtDispatch` records it over the scene's active TLAS with the 336-byte `ShaderPackUniforms`, `dx12RtSetSunCone`/`dx12RtSetBuiltinMode` carry the driver's config, and `dx12RtMaskStats` returns the five-band summary + PGM dumps. W4.4/W4.5 add the other two independent state objects: `dx12RtxLightingConfigure` latches `rt_lighting`, `dx12RtDispatchRadiance` records `rt_lighting.hlsl` (two RGBA16F targets + the per-set light buffers) over the main TLAS, `dx12RtDispatchReflections` records `rt_reflections.hlsl` (water TLAS primary ray, main TLAS reflection, `SceneColor` at `t3`), and `dx12RtRadianceStats`/`dx12RtReflectionStats` return the shared five-band readback. W4.7/W4.8 add the two compute pipelines: `dx12RtGbufferConfigure/Frame/Status` record `rt_gbuffer.hlsl` into three guide rings (colour + visibility + water mask + the depth the mask dispatch received) and return the one-shot `gbuffer guides …` readback, and `dx12RtHandDenoiseConfigure/Dispatch/Status` record the spatial + temporal passes with guide fallbacks and history reset. W4.10 wires the LabPBR/light data: `dx12RtxMaterialsSet/Count` + `dx12RtSectionMaterials` + `dx12RtMaterialSections/At` + `dx12RtxMaterialAlbedoAt` fill the scene's material store (and classify `dx12RtGlassMask`), the G-buffer binds the five structured buffers at `t5..t9`, and `dx12RtxLightsConfigure/Set/Count` fill the 256-light store whose camera-centred grid the radiance dispatch uploads. Every failure is a `false`/`null` + one WARN/skip line (worker-thread uploads must not throw). Contract + GPU evidence: `RT.md` §8–§18 |
| Graphics pipelines | `dx12CreateGraphicsPipeline` parses the packed desc, `D3DCompile`s `vs_5_1`/`ps_5_1`, `D3DReflect`s the DXBC for the ERROR 690 pair and builds the W2 root signature + two depth-state PSOs behind a fourth generation-checked registry; `dx12SetPipeline` binds the matching PSO variant + root signature on W2's `(root, PSO, topology)` draw-state cache; `dx12DestroyPipeline` evicts the identity-cache entry and defers the PSO release while a list is open or the GPU is behind |
| Compute pipelines | `dx12CreateComputePipeline` `D3DCompile`s the HLSL as `cs_5_1` (entry `main`, flags 0), builds `ComputePipeline` (root signature through `RootSignatureCache`, PSO, `3 × (srv+uav)` shader-visible heap) and returns a fifth registry handle; `dx12DispatchCompute` flattens the four parallel binding arrays per class, validates them against the declared plan, and records the tracked-context `Dispatch` (returns `null`/diagnostic `String`); `dx12DestroyComputePipeline` defers the release while a list is open or the GPU is behind (§4.8/§18) |
| Render pass / draws | `dx12BeginRenderPass`/`dx12EndRenderPass`, the four `dx12Clear*` exports, `dx12SetScissor`/`dx12SetVertexBuffer`/`dx12SetIndexBuffer`, `dx12PushDescriptors`, `dx12Draw`/`dx12DrawIndexed`, and the real `dx12DrawIndexedIndirect`/`dx12DrawIndirect` (+ orphan `dx12DrawIndexedIndirectCount`) record through W2's render-pass/draw-state APIs; viewport = full attachment, scissor = render area, per-context frame RTV/DSV heaps, real push-ring descriptors + NULL tail, 20/16-byte `ExecuteIndirect` signatures created with the device (§4.6) |
| Timestamp queries | `dx12CreateQueryPool` registers a real `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap + READBACK buffer; `dx12WriteTimestamp` records `EndQuery` through W2's public `ForeignDispatch` raw-list guard; `dx12ReadQueryValue(s)` resolve through a one-shot list/fence and map back, skipping slots the bridge never wrote so the debug layer stays clean. A **CPU tombstone** (non-zero handle, writes counted, reads `0`) is the fallback when no device/heap exists, so `TimerQuery`'s `Minecraft.<init>` construction cannot throw. `dx12GetTimestampNow` stays `0` (§1.4/§4.7) |
| Evidence | eight temp-JVM harnesses on a real AMD RX 9070 XT: direct-export **45/45**, real Java adapter **261/261**, real `Dx12GpuSurface` surface **51/51**, the W3.3 pipeline harness **47/47**, the W3.4 render-pass harness **243/243**, the W3.6 timestamp-query harness **25/25** real + **13/13** tombstone, the W3 scaled-blit harness **83/83** in SDR and **83/83** in HDR10, and the W3.7 HUD-composite harness **139/139** in SDR and **139/139** in HDR10 (rendered pixels / real GPU timestamps + clean validation), all with a clean validation session (§5/§6.4/§6.5/§6.6/§6.7) |
| Remaining for the visible frame | `dx12GetTimestampNow` (documented `0` tombstone); the scaled present blit (§6.6), the `hud_native` overlay composite (§6.7), the FSR4 handoff (W5.2), **CAS sharpening and the HDR10 SDR→PQ transfer incl. the PQ HUD (W5.8, §6.6/§6.7)** are delivered, and the W2 rasterizer-state gap (§7.2 gap 1) is closed, so the pass/draw bridge is no longer the blocker for the P31 flipY GUI pipelines (§6.3). The **async submit/present worker** is wired since W5.s (§19) |

The W2 files are untouched: the bridge consumes `redstone-gpu` exactly as documented in
`DEVICE.md`/`RESOURCES.md`/`SURFACE.md`.

## 1. Session model

```text
Java  Dx12Native.dx12CreateDevice()
        └─ state::create_device()
             └─ with_bridge(|b| b.create_device_probe())
                  ├─ Session::create()        (once)
                  │    ├─ Device::create(DeviceConfig::from_env())   device+queue+fence
                  │    ├─ CbvSrvUavHeap::create(&device)             262,144 shader-visible slots
                  │    ├─ SamplerHeap::create(&device)               2,048 slots
                  │    ├─ DrawHeap::oracle(&device)                  622,592-slot push ring
                  │    ├─ RootSignatureCache / PipelineCache         the oracle's gCtx caches
                  │    ├─ CommandSync::new()                         open-list count + queue fence
                  │    └─ RetireQueue<DeferredObject>::new()         deferred deletes
                  └─ Bridge::resource_self_test()                     the oracle's probe

Java  Dx12Native.dx12CreateCommandEncoder()
        └─ state::create_command_encoder()
             └─ CommandContext::new(&device, session.sync.clone())
                  └─ set_draw_heap(session.draw_heap)             bound at every list begin
                  └─ registry handle → Bridge::encoders: HandleTable<CommandEncoder>

Java  Dx12Native.dx12CreateGraphicsPipeline(ByteBuffer)
        └─ state::create_graphics_pipeline(bytes)
             ├─ graphics::parse_desc                        packed desc → ParsedDesc
             ├─ graphics::compile_stage ×2                  D3DCompile vs_5_1 / ps_5_1
             ├─ graphics::reflect_extra_registers           D3DReflect → 690 SRV/UAV tail
             └─ PipelineCache::get_or_create(&device, &desc, &mut roots)
                  └─ registry handle → Bridge::pipelines: HandleTable<PipelineEntry>
```

* `static BRIDGE: OnceLock<Mutex<Bridge>>` holds `Option<Session>` and the five handle tables
  (resources, command encoders, timestamp query pools, surfaces, graphics pipelines). Creation is lazy: any export that
  needs GPU state calls `ensure_session()` first, exactly like the oracle's
  `ensureDevice()` gate in `createTexture`/`createBuffer`/… The device is created **once**; later
  `dx12CreateDevice` calls reuse it and re-run the probe (`session=reused` in the log).
* `DeviceConfig::from_env()` keeps the W2 switches (`DX12_DEBUG_LAYER`, `DX12_DEBUG_GPU_VALIDATION`,
  `DX12_DRED`); Java pushes no device config, matching the oracle.
* The session creates the two resource heaps, the oracle's process-wide draw descriptor ring
  (`DrawHeap::oracle`, 4 × (131,072 sync + 24,576 worker) = 622,592 shader-visible slots) and the
  W2 `RootSignatureCache`/`PipelineCache`. The ring matches the oracle's `gCtx.drawHeap`
  (`dx12_device.cpp:1368`, bound at every list begin at `:2696-2697`); every encoder is created
  with it, so `dx12SetPipeline`/`dx12PushDescriptors` record into the same heap.
  A **surface** owns its own persistent 2048-slot RTV heap and its own present/drain fence
  (W2 `Surface`), so no process-wide RTV heap is created here.
* `Session` owns the `Device`; `Device` owns the direct queue and queue fence. The bridge never calls
  `wait_idle` on its own; GPU work only happens through the command exports below.
  The one exception is the diagnostic readback, which waits the device idle and runs a one-shot
  copy list on the same queue (§1.2).
* A partial session is impossible: `Session::create` returns `Err` before it is stored, and the
  failed `Device` is dropped (ending any validation session it started). `BridgeError::Device`
  carries the typed `GpuError` to Java.
* `unsafe impl Send for Bridge` is the single auto-trait exception, with a SAFETY note in
  `state.rs`: all COM access (resources, command contexts, pipelines, root signatures, queues and
  fences) happens under `Mutex<Bridge>`, and the only raw pointer (`mapped_base`) is the mapping
  the ABI already hands to Java.

Exactly one device per process is the W2 contract (`DEVICE.md` §8: the validation session is
process-global). A second `dx12CreateDevice` does not create a second device.

## 1.1 Command encoders

| Aspect | W3 bridge behaviour |
|---|---|
| Registry | encoders are their own `HandleTable<CommandEncoder>`, so a resource handle passed as `ctx` is `WrongKind` ("a texture, not a command encoder"), not "stale" |
| Creation | `CommandContext::new` (three allocators + three lists + queue-fence clone); the session's `CommandSync` is cloned into it, so the oracle's process-wide open-list count is shared by every encoder, and the device fence's counter is attached to the sync so its queue-fence value also covers private-sync contexts |
| Begin | `begin` is idempotent; the ring slot is `submits % 3`; it waits that slot's last submitted fence with the W2 5 s bound (`COMMAND.md` §3) and resets allocator + list |
| End | end-of-list `COMMON` restores, copy-scratch retirement, `list.Close()`, open-list count −1 |
| Submit | close → `ExecuteCommandLists` → `Fence::signal_next` → `sync.update_queue_fence`; **never waits**, returns the new queue-fence value (the oracle's `submitCommandList`, `dx12_device.cpp:2766-2834`) |
| Fence token | Java's `createFence` reads `dx12GetFenceValue` (the global queue fence, exactly the oracle's `currentQueueFenceValue`) and waits `value + 1` through `dx12WaitForFence`, which waits the device queue fence. A timeout is `false`, never an exception (`jni_bridge_p3.cpp:90-114`); a `timeoutNs = 0` poll is answered from `GetCompletedValue` with no wait event (vanilla's staged-buffer recycle polls every frame — the oracle's P60 fast path). **The "global" value must include submits the session did not make:** `CommandSync::queue_fence_value()` returns `max(local, attached device counter)`, because the DXR smoke probe submits on a private `CommandSync` inside `Dx12Device`'s constructor. Before that attachment the Java self-test's token could be an already-completed value (the probe's `fence=1` while the session sync still read `0`), so `awaitCompletion` returned before the self-test's own list ran and the readback raced the copy (`buffer copy readback mismatch at 1`, 2026-12-13). Regression: `crates/gpu/tests/self_test_command_layer_gpu.rs` |
| Teardown | `destroy` waits the context's last ticket, closes a stray open list, drains the context's own queue; the bridge then drains the **session** deferred queue only when `open_lists == 0 && fence completed >= queue fence` (the oracle's `flushPendingDeletes(force=true)` precondition), otherwise it flushes what the fence covers |

`Begin`/`End`/`Submit`/`IsListOpen` and every recording export validate the `ctx` handle first, so
a stale encoder throws `IllegalStateException` instead of recording into a dropped context.

## 1.2 Surfaces

| Aspect | W3 bridge behaviour |
|---|---|
| Registry | a third `HandleTable<Surface>`; a texture/encoder handle passed as a surface is `WrongKind` ("… is a texture, not a surface") |
| Creation | `dx12CreateSurface(hwnd)` → `Surface::create(&Device, SurfaceConfig)`: the initial size is the window **client rect** (1×1 when empty, the oracle's `:432-441`), SDR unless `DX12_HDR` resolves otherwise, four flip-model buffers, `PresentMode::DEFAULT` (FIFO). It does not fetch back buffers; the first configure does (oracle `:506-508`) |
| Create failure | logs the typed error and returns `0` (never throws); `Dx12GpuSurface`'s constructor turns `0` into its own `IllegalStateException`, exactly like the frozen DLL (`jni_bridge_p5.cpp:47-58`) |
| Configure | `Surface::configure`; **every `Ok` outcome is Java `true`** — including `Unchanged`/`SkippedZeroSize`/`SkippedInvalidHeight`, because the oracle's early guards also `return true` (`:527-563`). A real failure is `false`, which Java converts to `SurfaceException` and the `surfaceIsInvalid` recovery path |
| Active surface | the oracle's `gActiveSurface`: set by a successful (`Configured`) configure, cleared by `dx12DestroySurface`; `dx12GetActiveSurfaceHandle` returns the **registry handle**, not the raw `Box<Surface>` pointer |
| Acquire | `Surface::acquire(&device, 5 s)`; the `Acquired` borrow is dropped immediately, the state machine keeps the surface `Acquired` until present |
| Submit handoff | `dx12Submit` writes its queue-fence ticket to the active surface's acquired back buffer (`Surface::note_submitted`; oracle `submitCommandList` `:2816-2824`) so the next acquire of that index waits only when the GPU is actually behind |
| Present | `Surface::present(&device, surface.vsync())`; occluded/mode-changed/failed status is logged and reflected by `dx12IsSurfaceSuboptimal`, a non-device-lost failure is not fatal (oracle `:1786-1824`); the deferred-delete queue is flushed after the present fence (oracle `:7252`) |
| Destroy | `Surface::teardown(&device, 1 s)` (queue drain + present fences + back-buffer release), then the `Surface` is dropped; the session deferred queue is drained only from a whole-queue idle state, else flushed |
| Blit / readback | the back buffer is a bare `ID3D12Resource` that W2's `Texture`-shaped clear/copy API cannot address, so `surface_raw.rs` records the clear/copy/readback commands and `blit.rs` the fullscreen sampling draw on the encoder's open list through the public `ForeignDispatch` guard (§7.1 gap 1). The blit's PSO/root signature/SRV are W2 objects (`PipelineCache`/`push_descriptors`), not a second descriptor cache |

`dx12BlitSurface` is fail-soft like the oracle: a stale/failed handle is logged and returns, because
the game's per-frame `blitFromTexture` must not turn a resize race into an exception. The null-source
clear value is the oracle's shipped `float black[4] = {0,0,0,1}`; the Java method name
`clearBackBuffer` and the `DIAG_CLEAR_BACKBUFFER_TO_GREEN` diagnostic are both compiled-out/misnamed
scaffolding in the frozen tree (`dx12_surface.cpp:31`, `:1410`).

The three present paths, in the order `Bridge::blit_surface` picks them:

| Source | Path | Evidence |
|---|---|---|
| `0` (null) | `ClearRenderTargetView(black)` on the acquired back buffer — the oracle's branch | `blitSurface ok … path=clear … (oracle null-source branch)` |
| same size **and** same DXGI format as the back buffer | `CopyTextureRegion` (`surface_raw::copy_to_back_buffer`) | `blitSurface ok … path=copy src=…` |
| any other size or format | fullscreen sampling blit (`blit.rs`) — the `render_scale != 100` present path | `[dx12-blit] fullscreen scaled blit ok …` (one-shot) + `blitSurface: scaled blit …` (DEBUG per frame) |

A failure to build/record the scaled path (unsupported back-buffer format, `D3DCompile`, PSO
creation, descriptor-heap exhaustion) is logged once and the oracle's black clear is recorded
instead, so the frame is always defined (`dx12BlitSurface` returns `void`; the game cannot observe
an exception). The pipeline is compiled and created **before** the first back-buffer barrier, so the
fallback never clears over a half-recorded frame.

## 1.3 Graphics pipelines

| Aspect | W3.3 bridge behaviour |
|---|---|
| Registry | a fourth `HandleTable<PipelineEntry>`; every entry owns an `Arc<W2 GraphicsPipeline>` (the cache holds the second reference). A texture/encoder/surface passed as a pipeline is `WrongKind` ("… is a texture, not a graphics pipeline") |
| Descriptor | `graphics::parse_desc` decodes the **writer's** layout (`Dx12Device.buildNativeDesc`, `dx12_device.cpp` frozen reader `jni_bridge_p4.cpp:45-164`): VS/PS HLSL source, colour targets/blend, depth state, topology, cull/polygon, input layout + semantic names, binding table. Every length/count/ordinal is range-checked at its byte offset (§7 #24) |
| Compile | `D3DCompile` from `d3dcompiler_47.dll` via `windows::Win32::Graphics::Direct3D::Fxc`: entry `main`, targets `vs_5_1`/`ps_5_1`, flags `0`/`0` — the oracle's exact call (`createGraphicsPipeline`, `dx12_device.cpp:4097-4100`, `compileShaderBytecode` 3923-3940). The ABI carries HLSL source text, so the compile step belongs to this boundary; `redstone-shaders` only catalogs/embeds sources |
| Reflection | `D3DReflect` + `ID3D11ShaderReflection` on both DXBC blobs; SRV/UAV registers the Java binding table does not declare are appended via `GraphicsPipelineDesc::with_extra_registers` (the ERROR 690 pair's first half, `PIPELINE.md` §5). A reflected-only pipeline returns `0` with the oracle's SKIP-POLICY line: this backend has no subpass/input-attachment binding path (§7.2 gap 2) |
| Build | `PipelineCache::get_or_create(&device, &desc, &mut roots)`: `RootSignaturePlan::graphics` (one shared root signature per plan) + the with-depth/without-depth PSO pair + corrected vertex strides + `CreateInfo` identity. `PIPELINE.md` §2/§3/§4 own those semantics; the bridge only fills the descriptor |
| Depth variants | the desc's `hasDepth` selects a `DepthState`; W2 creates `withDepth` from the declared format and `withoutDepth` with `DSVFormat=UNKNOWN`/depth off when the pipeline has colour attachments (otherwise it reuses the depth PSO, oracle 4878-4886) |
| Rasterizer | `cullEnabled` → `CullMode::from_enabled` (`false` → `CULL_MODE_NONE`, `true` → `CULL_MODE_BACK`) and `polygonMode` → `FillMode::from_ordinal` (0 fill, 1 wireframe) are passed to `GraphicsPipelineDesc::with_rasterizer` (§7.2 gap 1, closed). `front_counter_clockwise` is always `true`, the oracle's constant (4572-4573) and the client's Vulkan front face |
| Handle | the returned `jlong` is the registry handle, not the PSO pointer; two creates of an identical `CreateInfo` return two handles that share one W2 `Arc<GraphicsPipeline>` (same PSO pointers, evidence §5) |
| Set | `dx12SetPipeline(ctx, pipeline, hasDepth)` resolves the pipeline handle, then the encoder, then `CommandContext::set_pipeline(&pipeline, hasDepth)`: sets the root signature, the selected PSO and `IASetPrimitiveTopology`, and stores the pipeline for `set_vertex_buffer`'s derived stride. W2's fast path compares `(root signature, PSO, topology)`, never the PSO pointer alone |
| Destroy | evicts the pipeline's `CreateInfo` from `PipelineCache` (so a later create builds a fresh PSO) and drops the handle's `Arc`; while a list is open or the queue fence is behind, the `Arc` is deferred through the session's `RetireQueue<DeferredObject>` and released by the teardown/flush, so a PSO cannot be freed out from under an in-flight list |
| Errors | a malformed descriptor/ordinal throws `IllegalStateException` with the field name and byte offset; a `D3DCompile` or `CreateGraphicsPipelineState` failure logs and returns `0`, which `Dx12Device.compilePipeline` treats as "pipeline skipped for this session, non-fatal" (the 26.4 depth-bounds/OIT optional pipelines rely on that) |

**The Javadoc and the writer disagree.** The `Dx12Native.dx12CreateGraphicsPipeline` Javadoc
(`Dx12Native.java:881-912`) ends the layout at the input elements and the binding entries; the
actual packer (`Dx12Device.buildNativeDesc`, `Dx12Device.java:824-831`) writes a
`semanticCount` + per-name `i32 len; u8[len]` block **between** the input elements and the binding
entries, and the frozen reader consumes it (`native/src/jni_bridge_p4.cpp:119-141`). The Rust
parser follows the writers, not the Javadoc: the semantic names are what make the D3D12 input
elements (`SemanticName`/`SemanticIndex`) correct. Java pads the list up to the vertex format's
element count with `TEXCOORDn`, so the parser tolerates more names than elements (extras are
ignored) and fewer (missing names fall back to `TEXCOORD<location>`).

The create line is one evidence row per pipeline (mechanism, §5):

```text
[dx12-native] createGraphicsPipeline ok handle=0x… pso=0x… withDepth=0x… withoutDepth=0x…
              distinct=1 topo=TRIANGLES(4) raster=solid/none/ccw rt=[RGBA8_UNORM/maskF] depth=none
              inputs=2 bindings=[b0,t1] extra_srv=[] extra_uav=[] vs=624B ps=920B
              name="dx12Graphics key=…:…"
```

`pso=` is the variant matching the descriptor's depth state; both variant pointers and the W2
identity digest are in the same line so a debug-layer message is attributable without the Java
handle. The `raster=` field is the **W2 descriptor's** state (`fill/cull/winding`), not the parsed
bytes: it is the create line's evidence that the ABI's `cullEnabled`/`polygonMode` reached the
`D3D12_RASTERIZER_DESC` (§7.2 gap 1, closed).

## 1.4 Timestamp query pools

| Aspect | W3.6 bridge behaviour |
|---|---|
| Registry | a fifth `HandleTable<QueryPool>` (`dx12CreateQueryPool`); `0` is absent and a destroyed handle is stale. The pool table is separate from the resource table, so a resource handle passed as a pool is rejected as unregistered |
| Create | the session's `Device` creates a `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap (`Count = size`) plus a READBACK buffer of `size * 8` bytes, both owned by the entry. With **no device**, or on any heap/readback failure, the entry is a **CPU tombstone** instead: a positive size always returns a non-zero handle (the crash fix); a non-positive size throws `IllegalStateException`, the oracle's contract |
| Write | real: resolves the encoder, requires an open list, and records `EndQuery(TIMESTAMP, index)` through W2's public `ForeignDispatch` raw-list guard (the same access `surface_raw` uses); the guard invalidates the draw-state cache, which is why `TimerQuery` is the only in-tree writer (it writes at the frame boundaries). Tombstone: counts the write and touches no GPU state — a zero `ctx` is deliberately accepted |
| Read | validates `start/count` against `size`; only slots this bridge wrote **and whose list was submitted** are resolved, grouped into contiguous runs, so a read across unwritten/abandoned slots returns `0` instead of debug-layer ERROR 1319. Each run is a one-shot direct list (`ResolveQueryData` → READBACK buffer → execute → signal + 5 s fence wait → map); the fence value is folded into `CommandSync` so Java's `dx12GetFenceValue() + 1` token cannot be satisfied early. A GPU readback failure is logged once and degrades to zeros — a profiler read never aborts a frame |
| Destroy | validates the handle and drops the heap/readback; while a list is open or the queue fence is behind, the entry is deferred through the session's `RetireQueue<DeferredObject>`, exactly like resources and pipelines |
| `dx12GetTimestampNow` | documented W3 tombstone: returns `0` with one evidence line. The oracle created a temporary heap, recorded one `EndQuery` and resolved it in a one-shot submission; reproducing that per call needs a W2 query API to avoid a temporary heap in the frame path (§7.2 gap 11). The only consumer, `Dx12Device.getTimestampCalibrationOffset`, then computes `gpuNanos = 0` (a defined but uncalibrated offset, not a crash); no 26.4 init path calls it |
| Evidence | `[dx12-native] query pool (real heap size=6 readback=48B): real D3D12 GPU timestamp values; dx12GetTimestampNow stays a W3 tombstone (0)` on the real path, or `[dx12-native] query pool (W3 tombstone: timestamps return 0)` on the fallback (one line per process, §5) |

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
registry stores `CommandEncoder` (a W2 `CommandContext`); the surface registry stores `Surface` (a
W2 HWND-bound swapchain); the pipeline registry stores `PipelineEntry` (an `Arc` of a W2
`GraphicsPipeline`). The four tables share the same handle layout and generation rules, and a
failed lookup consults the others so the error names the actual kind (a texture in a `ctx` position
says "a texture, not a command encoder"; a texture in a surface position says "a texture, not a
surface"; a texture in a pipeline position says "a texture, not a graphics pipeline"). A texture
view keeps its `TextureView` (descriptor slot + handles) and releases the slot back to the SRV heap
on destroy; a sampler releases its sampler-heap slot. Java's
view-count discipline (`Dx12GpuTexture.addViews/removeViews`) is still what keeps the texture alive
while views exist.

**Known limitation (pre-existing, W3.1 design):** the four tables share one handle value space, so
`(generation, slot)` values can coincide across kinds (the first object and the first encoder are
both `0x0000000100000001`). An export that receives a handle from the *wrong* table therefore
resolves to a live object of the queried kind when the values coincide; the kind-naming diagnostic
above is best-effort (it fires when the queried table has no live slot of that value, which is the
common call-site-swap case). Java does not mix handles by design; a robust fix is a kind tag in the
handle index field (or one process-wide table), which is a W6 lifecycle decision, not a W3.3
change.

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
* `dx12CreateGraphicsPipeline` splits its failures along the Java caller's contract: a **malformed
  descriptor** (null/non-direct buffer, truncation, unknown length/count/ordinal, duplicate
  register) is `BridgeError::PipelineDesc` → `IllegalStateException` with the field name and byte
  offset; a **shader or PSO failure** logs and returns `0`, because
  `Dx12Device.compilePipeline` handles a zero handle as "pipeline skipped, non-fatal" and the 26.4
  optional pipelines depend on that path. A deterministic `PipelineError` data variant (empty
  bytecode, bad vertex format, duplicate register) is still thrown.
* `dx12SetPipeline` is **fail-soft** (`false`, error logged): unknown/stale/wrong-kind `ctx` or
  `pipeline`, no open list, or a W2 `CommandError`. `Dx12RenderPassBackend.applyPipeline` treats
  `false` as "skip this pass" and tries the alternate PSO variant; throwing there would abort a
  frame mid-record. This mirrors the oracle, which also returned `false` for every failure.
* Device-lost: `Buffer::map` returns a plain HRESULT (the buffer does not own the device), so
  `Bridge::map_buffer_ptr` calls `Device::report_device_lost("mapBuffer", hr)` and appends the
  returned `[dx12-device] DEVICE LOST …` line to the Java message — the `DEVICE.md` §5 rule.
  `Texture`/`Buffer` creation already does this inside `resource_failure`.

## 4. Implemented vs stub exports

### 4.1 Wired in W3 (plus the W4.0 DXR smoke)

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateDevice` | `Dx12Device` ctor | creates/reuses the session, runs the resource self-test, returns `"<adapter> (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (…)"` |
| `dx12GetCapabilities` | `Dx12Device` ctor | W2 `DeviceCaps::capabilities()`; the oracle's zero line before a device |
| `dx12GetTimestampFrequency` | `Dx12Device` ctor | `Queue::timestamp_frequency()`; `0` before a device |
| `dx12RunDxrSmokeTest` | `Dx12Device` ctor (logs only) | `redstone_rt::dxr::run_smoke(session.device)`: real BLAS/TLAS → RTPSO → SBT → `DispatchRays` → readback, compiled at runtime by DXC; returns `DXR smoke: hit=… miss=…` (or `DXR smoke: FAIL …`; no device session is a descriptive `skipped` line). The same line goes to `dll-diag.log`. Contract: `RT.md` |
| `dx12RtUpdateSection` | `Dx12RtScene.uploadSection` (chunk workers) | decodes `min(vertexStride * vertexCount, direct-buffer capacity)` bytes of the 26.4 packed face stream into `float3` + `u32` quad geometry; TRANSLUCENT uploads splice the node's cached SOLID palette; every rejection is `false` + one WARN line (no throw on a worker thread). Allocates **no** GPU object. |
| `dx12RtRemoveSection` | `Dx12RtScene.removeSection` | removes every layer of the node; its GPU buffers retire through the scene's frames + fence + newer-TLAS-serial gate |
| `dx12RtClearScene` | world exit / dimension change | clears sections **and** the palette cache, drops the active TLAS slot and bumps the TLAS serial |
| `dx12RtBuildScene` | `Dx12RtShadowDriver` (open list) | records ≤24 BLAS builds in key order and, when dirty, the next of the four TLAS slots (+ the independent water TLAS) on the caller's `CommandContext`; `false` on a build failure, which the driver counts as a dispatch failure |
| `dx12RtStats` | `Dx12RtShadowDriver` status lines | the oracle's `sections=%d built=%d tris=%d tlas=%s` (`sections` = distinct nodes) |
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

* **`dx12GetTimestampNow`**: returns the documented W3 tombstone `0` (§1.4). The query-pool
  exports themselves are wired (§4.7) on a real heap or the CPU tombstone.
* **Texture readback / dump / active colour**: `dx12ReadbackTexturePixels` (the surface siblings
  `dx12ReadbackSurfacePixels` and `dx12DumpSurfaceToPpm` are wired, §4.4/§17),
  `dx12DumpTextureToFile`, `dx12GetActiveColorTexture`. The texture readback is **not** the same
  copy path as the surface one: a `Texture` is owned by the W2 state tracker (its current state is
  not guaranteed `COMMON`, and the export carries no encoder), so it needs a tracked readback
  helper rather than `surface_raw`'s raw back-buffer copy. Its only caller is the verbose
  `DX12_LOG_VERBOSE=1` diagnostic in `Dx12GpuSurface`, with no bench/parity consumer.
* **HDR config push — wired in W5.8**: `dx12SetHdrConfig` stores the resolved `HdrConfig` on the
  bridge and applies it to live surfaces; `dx12GetHdrStatus` returns the mode + effective
  `fmt=`/`hdr=` + paper white (§7.1 gap 3, §7 #19).
* **Device raw handles**: `dx12GetDeviceHandle`, `dx12GetQueueHandle` — need
  `windows::core::Interface::as_raw`, i.e. a raw-handle accessor from `redstone-gpu` (this crate
  deliberately does not depend on `windows`). FFX (W5) consumes them.
* **Async submit/present worker — wired in W5.s (§19)**: `dx12InitAsyncRenderer`,
  `dx12DestroyAsyncRenderer`, the five `dx12AsyncRender*`/`dx12AsyncSendCommandsReady` handshake and
  `dx12ClearAsyncRenderCtx` drive a real worker thread (`async_render.rs`). The **parallel-bundle /
  executor / descriptor / fence** `dx12Async*` family is implemented in W6 (§20): the production
  `Dx12AsyncContext` constructor now receives a non-zero descriptor allocator and bundle pool, so
  its "P33 async init failed" fallback no longer triggers. The bundle recording/executor exports
  have no live Java caller in this tree because 26.4 removed the per-draw vertex/index arrays from
  `RenderPass.Draw`; the native subsystem is exercised by the W6 offscreen tests (§20.4).
* **RT beyond W4.10**: `dx12RtGlassMask` is wired and now non-empty when the scene has glass-classified
  translucency (the material store classifies it on either upload order, `RT.md` §18).
  `dx12RtGbufferConfigure/Frame/Status`, `dx12RtHandDenoiseConfigure/Dispatch/Status` and the
  material/light exports are wired. The Ray Regeneration family is fully wired: W5.4 landed
  `dx12RtDenoiseConfigure`/`Status`/`SmokeTest` (§13), and W5.6 landed the live
  `dx12RtDenoiseDispatch`, `dx12RtDenoiseRadianceDispatch` and `dx12RtDenoiseRadianceStats`
  (§15) on the shared G-buffer guides / FSR4 capture fallback. The offline
  `dx12RtHandDenoiseMeasure` is still a stub (the W4.8 GPU probe is the measurement). The mask,
  radiance, reflection and guide compute pipelines all run, and radiance uploads the real
  `lights=N` list.
* **FFX (W5)**: the FSR4 runtime/availability/status/config surface is wired (§11);
  the capture + blit handoff and the present fallback landed in W5.2, Frame Generation's
  provider/swapchain/context/`PrepareV2`/present-callback HUD landed in W5.3 (§12), and Ray
  Regeneration's provider/config/status/smoke-test landed in W5.4 (§13) and its live
  prepare/resolve/denoiser dispatch landed in W5.6 (§15). Radiance Caching's
  provider/context/worker-prewarm/44-12-4-contract landed in W5.5 (§14): `dx12NrcConfigure`,
  `dx12NrcPrewarm`, `dx12NrcEnsure`, `dx12NrcStatus` and `dx12NrcShutdown` are wired honestly, and
  W5.7 landed the live A–D frame path: `dx12NrcFrame` records the seven build-time kernels plus the
  provider on the caller's list and `dx12NrcDiag` returns the frozen 33-float array. The in-world
  `rt_nrc=1` acceptance run is `FFX.md` §12. The AMD-only NGX/XeSS stubs are untouched.

### 4.4 Wired surface layer

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateSurface` | `Dx12GpuSurface` ctor | `Surface::create` (client-rect size, SDR/HDR decision from env, 4 buffers); returns a registry handle or `0` with a logged error |
| `dx12SurfacePresentModes` | `Dx12GpuSurface` ctor | 26.4 DXGI contract for the newest surface: `int[] {0,1,2}` (`IMMEDIATE`, `MAILBOX`, `FIFO`) with `ALLOW_TEARING`, else `{1,2}`; `FIFO_RELAXED` is never advertised |
| `dx12ConfigureSurface` | `configure` | `Surface::configure`; `true` for every oracle success path (including unchanged/skip guards), `false` with a logged error otherwise |
| `dx12AcquireSurface` | deferred acquire in `clearBackBuffer`/`blitFromTexture` | `Surface::acquire(5 s)`; `false` on failure, which makes Java skip the frame and raise `SurfaceException` on the next acquire |
| `dx12BlitSurface` | `clearBackBuffer` (null source), `blitFromTexture` (source texture) | null source → the oracle's black clear; same-size/same-format source → `CopyTextureRegion`; otherwise the fullscreen sampling blit (`blit.rs`, the `render_scale != 100` present path, SDR + HDR10 PSOs). Records into the encoder's open list only. Both world paths then composite a pushed `hud_native` overlay (§6.7) before returning |
| `dx12SetHudOverlay` | `Dx12HudTarget.pushOverlay` (every blit, `hud_native=1`) | stores/clears the native-resolution GUI colour target in the session (`HudOverlayState`): generation- and kind-checked at push, `0` clears, a stale/wrong-kind handle disables the overlay with one evidence line, and destroying that texture clears it. Records nothing; the next `dx12BlitSurface` composites it |
| `dx12PresentSurface` | `present` | `Surface::present(vsync)` with the 26.4 table (`FIFO -> (1,0)`, `MAILBOX -> (1,DO_NOT_WAIT)`, immediate override for interpolated frames) + deferred-delete flush |
| `dx12DestroySurface` | `close` | `Surface::teardown` then COM release; best-effort, never throws |
| `dx12GetBackBufferHandle` | P6 diagnostics | acquired back buffer's raw COM pointer, `0` when none |
| `dx12IsSurfaceSuboptimal` | `isSuboptimal` | the W2 `suboptimal` flag (occluded/mode-changed/failure) |
| `dx12GetActiveSurfaceHandle` | P6 diagnostics | the registry handle of the last successfully configured surface, `0` after destroy |
| `dx12ReadbackSurfacePixels` | verbose P6 diagnostics | wait idle + one-shot whole-buffer copy + 3×3 RGBA sample (`int[36]`), `null` on failure; HDR10 is channel-scaled, not PQ-decoded |
| `dx12DumpSurfaceToPpm` | `Dx12BenchEntrypoint.capturePresentFrame`, `RtxPresentDump.tick` (env-gated) | wait the surface queue+present fences, one-shot whole-buffer copy of the presented back buffer, map, write a **top-down P6 PPM at the swapchain/window size**; SDR `R8G8B8A8`/`B8G8R8A8` channel order, `R10G10B10A2` PQ→SDR at the surface's paper white; `false` (logged) on any failure, never an exception (§17) |

The clear/copy/readback recording lives in `surface_raw.rs`; the handle validation, active-surface
bookkeeping and deferred-release rules live in `state.rs` (the same shape as the resource/command
layers).

### 4.5 Wired graphics-pipeline layer (W3.3)

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateGraphicsPipeline` | `Dx12Device.compilePipeline` (every `RenderPipeline`), `Dx12LodRenderer`, `Dx12ShaderPackRenderer` | `graphics::parse_desc` → `D3DCompile` VS/PS → `D3DReflect` extras → `PipelineCache::get_or_create` (root signature + PSO pair) → pipeline handle; malformed desc throws, compile/PSO failure returns `0` |
| `dx12SetPipeline` | `Dx12RenderPassBackend.applyPipeline`, `Dx12LodRenderer`, `Dx12RtShadowDriver`, `Dx12ShaderPackRenderer` | resolves `ctx` + pipeline, then `CommandContext::set_pipeline(&pipeline, hasDepth)` (root signature, selected PSO, `IASetPrimitiveTopology`, draw-state cache); `false` on any failure |
| `dx12DestroyPipeline` | `Dx12CompiledRenderPipeline.close`, `Dx12Device.clearPipelineCache`, `Dx12RtShadowDriver`/`Dx12ShaderPackRenderer` teardown | evicts the `CreateInfo` from `PipelineCache`, then releases the `Arc` immediately or through the session retire queue while a list is open / the GPU is behind; best-effort, never throws |

### 4.6 Wired render-pass / clear / draw layer (W3.4)

Every export below records into the encoder's open W2 `CommandContext` list; none of them creates a
device object except the per-context frame RTV/DSV views, which W2's `FrameViewAllocator` owns.

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12BeginRenderPass` | `Dx12CommandEncoderBackend.createRenderPass` (every subpass), `Dx12RtShadowDriver`, `Dx12LodRenderer`, `Dx12ShaderPackRenderer` | flattens the four parallel arrays (`colorTextures`/`colorMips`/`colorClearFlags`/`clearColors`) and the depth pair into `CommandContext::begin_render_pass`; `0` colour entries are skipped like the oracle's `if (!tex) continue`; per-attachment clear is `ClearRenderTargetView`/`ClearDepthStencilView` before the pass; `depthClearFlag == 0` is LOAD (the reverse-Z pre-clear survives) |
| `dx12EndRenderPass` | `submitRenderPass`, every pass owner's `finally` | `CommandContext::end_render_pass`: restores each attachment to `COMMON` (RENDER_TARGET/DEPTH_WRITE do not decay); idempotent outside a pass |
| `dx12ClearColorTexture` | `clearColorTexture`, `clearColorAndDepthTextures` | `clear_color` → frame RTV → transition → `ClearRenderTargetView` (whole attachment) |
| `dx12ClearColorTextureRegion` | `clearColorAndDepthTextures(…, regionX/Y/W/H)` (GuiItemAtlas stale slot) | `clear_color_region` with the ABI's rect; `w <= 0 || h <= 0` is the oracle's no-op |
| `dx12ClearDepthTexture` | `clearDepthTexture`, `clearColorAndDepthTextures` | `clear_depth` with `ClearHint::Depth { depth, stencil: 0 }` |
| `dx12ClearDepthTextureRegion` | the same region overload | `clear_depth_region` |
| `dx12SetScissor` | `Dx12RenderPassBackend.enableScissor` / `disableScissor`, the render-area re-apply in `createRenderPass` | `set_scissor` after clamping the rect like the D3D12 runtime (`max(0, x/y)`, empty → skipped, §7.2 gap 8); the viewport is never touched |
| `dx12SetVertexBuffer` | `Dx12RenderPassBackend.setVertexBuffer` | `set_vertex_buffer(slot, buffer, offset)`; **W2 derives the stride from the bound pipeline layout**, so Java's `stride` argument is logged only (the P25 fix, §7.2 gap 9) |
| `dx12SetIndexBuffer` | `Dx12RenderPassBackend.setIndexBuffer` | `set_index_buffer(buffer, indexType == 1)`; `indexType` outside `{0, 1}` is rejected by name |
| `dx12PushDescriptors` | `Dx12RenderPassBackend.pushDescriptors`, `Dx12ShaderPackRenderer.pushDescriptors` | flattens the six parallel arrays (`count` authoritative; arrays may be longer), maps type `0 → DrawBinding::ConstantBuffer`, `1/3/4/7 → Texture`, `2 → TexelBuffer`, `6 → StructuredBuffer`, `5 → StorageBuffer`, then `CommandContext::push_descriptors`: class/count validation, push-ring reservation, real descriptors + reflected NULL tail, root-table bind at the ring's real GPU offset, and the UAV barriers. The marshalling scratch and the per-draw fast path are §4.6.1 |
| `dx12Draw` | `Dx12RenderPassBackend.draw`, `Dx12RtShadowDriver` (fullscreen triangle) | `draw_instanced` (requires the open pass) |
| `dx12DrawIndexed` | `Dx12RenderPassBackend.drawIndexed` (the whole GUI/terrain hot path) | `draw_indexed_instanced`; `baseVertex` stays signed like D3D12 |
| `dx12DrawIndexedIndirect` | `Dx12LodRenderer.quadMode` (compute-written LOD index count), `Dx12RenderPassBackend.drawIndexedIndirect` | `CommandContext::draw_indexed_indirect`: open-list + open-pass checks, `commands` must be a buffer, `offset % 4 == 0` and `offset + drawCount * 20 <= size`, the args buffer transitioned to `INDIRECT_ARGUMENT` through the tracker, then `ExecuteIndirect(sigIndexed, drawCount, args, offset, null, 0)`; a zero `drawCount` is a successful no-op |
| `dx12DrawIndirect` | `Dx12RenderPassBackend.drawIndirect` | `CommandContext::draw_indirect`: the same contract with the 16-byte `D3D12_DRAW_ARGUMENTS` stride and the non-indexed signature |
| `dx12DrawIndexedIndirectCount` | **orphan** (no Java declaration, no Java caller) | `CommandContext::draw_indexed_indirect_count`: both the args buffer and the `UINT` count buffer transition to `INDIRECT_ARGUMENT`, then `ExecuteIndirect(sigIndexed, maxCommandCount, args, offset, countBuffer, countOffset)`. Wired so the ABI's second orphan is no longer a false stub; the offscreen GPU test covers it. |
| `dx12DestroyPipeline`/`dx12EndCommandList` | unchanged | see §4.2/§4.5 |

Semantics this layer reproduces (each one is a hazard from `AGENTS.md` §6):

* **Viewport = the full attachment, scissor = the render area.** The ABI carries one rect
  (`x, y, w, h`) and the oracle applied it to both; `Dx12CommandEncoderBackend.createRenderPass`
  now passes the full attachment and re-applies a sub-rectangle through `dx12SetScissor`
  (`Dx12CommandEncoderBackend.java:275-336`). `render_area_for` therefore maps
  `(0, 0, attachment)` → no render area (full scissor), a smaller rect → the pass scissor, and an
  out-of-bounds rect → full attachment with one debug line (never a failed pass; Java cannot
  observe a `void` export failing).
* **Per-context frame views.** RTVs/DSVs come from `FrameViewAllocator`, not a process-wide heap —
  the ERROR 538 class and the P24 black-screen bug (a shared RTV heap reused the surface's
  back-buffer view).
* **Per-attachment mip slices.** `colorMips[i]`/`depthMip` reach `rtv_for`/`dsv_for`, so the
  texture-atlas upload writes `mipViews[level]` instead of always mip 0.
* **A mip attachment sizes its pass from that level.** `colorMips[i] = k` means the viewport and
  scissor cover the *level* (`width >> k` x `height >> k`, `AttachmentSize::for_mip_level`), not
  the base texture. The base size made a 16×16 mip pass use a 64×64 viewport, so a mip render only
  kept the top-left quarter of each sprite: mip 0 (all near terrain) stayed correct while every
  distant surface sampled zoomed, dark atlas mips. The 26.4 atlas upload (`TextureAtlas.mipViews`,
  `Dx12CommandEncoderBackend.java:226-233`) is the only caller that passes a non-zero mip today.
  Evidence: the Java `MipViewportHarness` draws a left-half NDC quad into mip 1 of a 64×64 texture
  with the Java adapter's 32×32 pass rect — the frozen C++ oracle fills 16/32 columns, the pre-fix
  Rust build filled 32/32, the fixed build 16/32; `cargo test -p redstone-gpu --test
  mip_attachment_gpu -- --ignored` is the same regression at the W2 layer (validation clean).
* **Clear values.** The clear colour/flag pair is what Java sends; a value that differs from the
  texture's creation-time `D3D12_CLEAR_VALUE` still clears but loses the fast path (W2 logs one
  evidence line and counts `gpu.cmd.clear.color.mismatch`) — a harness clear to `(0,0,0,0)` matches
  the `COLOR_ZERO` hint, which is how the W3.4 validation run stays clean.
* **Push-descriptor lockstep.** The binding list order must equal the pipeline's declared table;
  W2 fails a mismatch instead of shifting slots. Java's parallel arrays may be longer than `count`
  (six reused scratch arrays per draw), so `count` alone is authoritative — the oracle's rule.
* **Draw state.** `dx12SetPipeline` is the only binder; `push_descriptors` requires it (W2 returns
  `NoPipeline` otherwise) and re-validates the CBV/SRV/UAV classes. No export in this layer calls
  foreign code, so there is nothing to `rebindOwnDrawState` after — the `ForeignDispatch` guard
  stays the W5 FFX contract (`COMMAND.md` §7).
* **Indirect draws.** The two `ID3D12CommandSignature`s are created once with the device
  (`D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED`, `ByteStride = 20`, and
  `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW`, `ByteStride = 16`, both with a null root signature — the
  frozen oracle's `dx12_device.cpp:1378-1405`). `CommandContext` records `ExecuteIndirect` with
  the signature it was handed, so the oracle's "no signature" failure branch is structurally
  impossible. The argument offset must be 4-byte aligned and the whole `drawCount * stride` range
  must fit the buffer; a mismatch is a typed `CommandError` returned as `false` (the Java callers
  throw `IllegalStateException`), not a generic debug-layer `ExecuteIndirect` error. End-of-list
  returns the args (and count) buffer from `INDIRECT_ARGUMENT` to `COMMON` through the normal
  tracker restore.
* **Deferred frees.** Nothing here destroys a resource; the destroy paths stay in §4.1/§4.5.

### 4.6.1 Per-draw marshalling and recording (LOD draw-throughput work)

The LOD profile (1188 `dx12PushDescriptors` + `dx12DrawIndexed` pairs per frame) put the
Rust-vs-C++ gap in this serial pair. `renderer/docs/COMMAND.md` §7.2 covers the command-layer
half; this is the JNI half:

* **A per-thread `PushScratch` replaces the seven per-push allocations.** The six parallel
  arrays are read into reusable `Vec`s (`read_ints_exact`/`read_longs_exact` resize, never
  reallocate in steady state), and `PushBindingRequest` entries are rebuilt in
  `scratch.requests` and passed to the state layer as a slice.
* **Only the arrays the present binding kinds use are copied.** Every one of the six lengths is
  still checked against `count` first (the oracle's caller-error contract, unchanged error
  text), then `buffers`/`offsets` are read only when a CBV/texel/structured/UAV entry exists,
  `lengths`/`texelFormats` only for texel/structured/UAV entries, and `views` only for texture
  entries. The LOD/terrain shape (CBV + texture) therefore skips two `Get*ArrayRegion` calls.
  A negative offset/length on a binding that does not read that field is no longer rejected —
  the value is not part of the binding's semantics, and the frozen oracle ignored it too.
* **The recording calls no longer clone the COM list to validate it.** `transition` uses a
  bool open-list check, and `draw_indexed_instanced`/`draw_instanced` borrow the list
  directly instead of one `AddRef`/`Release` per draw.
* **The six length checks are one raw `GetArrayLength` each, not three-table-call wrappers.**
  The oracle validated **all six** parallel arrays before reading any of them, so a short array
  is caller error even when the decoded binding kinds never read it; that contract and its
  `parallel array … has N entry/entries` text are preserved verbatim. What was removed is the
  `jni` crate safe `len()` wrapper's `ExceptionCheck` before *and* after every table call
  (eighteen table calls for six lengths, ~60–90 ns/push in `jni-bench`); `GetArrayLength` cannot
  raise, so one raw table call per array plus a single pre-batch pending-exception check is
  enough. After validation only the arrays the decoded kinds use are copied, which is the
  CBV+texture LOD/terrain shape skipping two `Get*ArrayRegion` calls.

Measured with the leased GPU profile (`crates/gpu/tests/draw_path_perf_gpu.rs`, release,
1188-draw rounds, median of 12): LOD-shape push+draw 374–384 → 127–144 ns/draw; terrain-shape
(4 CBV + 3 SRV) 886 → 166–188 ns/draw. The process-wide bridge lock is 8 ns and a handle
lookup 1.2 ns (`state::tests::bridge_lock_and_handle_lookup_profile`), so the remaining
Rust-only JNI overhead is the array-region calls, not the mutex or the registry.

That GPU profile calls the command layer directly and cannot see JNI, so the marshalling half is
measured separately by `renderer/tools/jni-bench` (its own Cargo workspace; a standalone cdylib
loaded by a real JVM, **no D3D12 device and no GPU lease**):

```
powershell.exe -NoProfile -ExecutionPolicy Bypass -File renderer\tools\jni-bench\run.ps1
```

Each cell is the median of 9 rounds × 400,000 calls; the range covers four runs on 2026-12-14
(JDK 25.0.5.1), which is the run-to-run spread to expect on this host. `guarded` is the shipped
shape (contract-preserving); `lean` is kept only to price the contract and is **not shippable**
(it accepts a short *unused* array — the verifier caught exactly that in an earlier revision):

| shape | noop | current (6 arrays) | **guarded (this branch)** | lean (contract-invalid) | raw regions | packed v2 candidate |
|---|---|---|---|---|---|---|
| LOD (1 CBV + 1 SRV) | 32.9–37.9 ns | 225–289 | **189–248** | 148–228 | 162–208 | 71–89 |
| terrain (4 CBV + 3 SRV) | 32.1–38.0 ns | 243–323 | **219–276** | 173–251 | 179–232 | 76–94 |

The pairwise delta is steadier than the absolutes under host load: guarded is **30–57 ns/push**
cheaper than current on the LOD shape, i.e. **0.27–0.34 → 0.22–0.29 ms/frame** at 1188 draws
(≈ 0.04–0.07 ms/frame). `jni-bench` also asserts the contract every run: a short `lengths[]`
that the LOD/terrain kinds never read is rejected by current/guarded/raw and accepted only by the
diagnostic lean variant.
The raw-region variant (raw length checks plus raw region reads) buys a further ~25–35 ns/push
over guarded for ~40 lines of `unsafe`; it is measured but deliberately not adopted.
The packed-direct-`ByteBuffer` shape (one `GetDirectBufferAddress` plus a linear parse) and the
combined push+draw export that would remove the second JNI transition are specified as an
additive ABI v2 in `ABI-V2-CANDIDATE.md` (a measurement annex to the normative
`docs/ABI-V2-PLAN.md`); **ABI v1 stays at 199 exports**.

The in-client `drawIndexed` timer (2.22 ms/frame) is larger than marshalling plus the GPU-layer
recording numbers combined, so this page does not claim it explains the LOD gap. Setting
`DX12_PROF=1 DX12_PROF_DRAW=1` adds `[dx12-java] P3 drawpath: pushes/frame=… pushJava=…ms
pushJni=…ms drawJni=…ms` to the profiler, which attributes the remainder on the next client run.

### 4.7 Wired timestamp query pools (W3.6)

`dx12CreateQueryPool`, `dx12DestroyQueryPool`, `dx12WriteTimestamp`, `dx12ReadQueryValue` and
`dx12ReadQueryValues` are wired to the fifth registry (§1.4): a real
`D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap plus a READBACK buffer when the session can create them, or
the CPU tombstone when it cannot. `dx12GetTimestampNow` stays `0` (§1.4).

This is the 26.4 `Minecraft.<init>` crash fix. `TimerQuery`'s constructor calls
`GpuDevice.createTimestampQueryPool(6)` → `new Dx12GpuQueryPool(6)` → `dx12CreateQueryPool(6)` and
throws `IllegalStateException("dx12CreateQueryPool returned a null handle")` on `0`; the stub
returned `0`, so the game died during init. A positive size now always yields a handle, and the
profiler's `writeTimestamp` / `getValues(rotation * 2, 2)` calls are either real GPU queries or
tombstone no-ops — never an exception. The debug-layer-clean path is proved by `QueryHarness` (§5):
the real run reads two timestamps that advance between submissions (`start=1400701520576`,
`end=1400701536096`, frequency 100 MHz), and the validation window reports
`corruption=0 errors=0 warnings=0`.

### 4.8 Wired compute pipelines / dispatch (W3.9)

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12CreateComputePipeline(byte[] cs, srvCount, uavCount, constCount)` | `Dx12LodRenderer.ensureCompute` (2 SRV / 3 UAV / 12 consts), `Dx12ShaderPackRenderer.computePipelineFor` (declared SSBOs + 4 consts) | `graphics::compile_compute` runs `D3DCompile` as `cs_5_1`, entry `main`, flags 0 (the frozen `compileShaderBytecode` profile); `ComputePipeline::create` shares the root signature through `RootSignatureCache`, builds the PSO and the `3 × (srv + uav)` shader-visible heap. The handle is registered in a fifth generation-checked table. `0` + one `[dx12-native] createComputePipeline …` error line on an empty source, a negative/oversized binding count (`srv + uav > 60`), `consts > 64`, a compile error or a PSO failure; compilation runs before the session exists, so a bad shader no longer creates a device. |
| `dx12DispatchCompute(ctx, pipeline, constants, 4×srv arrays, 4×uav arrays, groups)` | `Dx12LodRenderer.dispatchVertexBuild` (three passes), `Dx12ShaderPackRenderer.dispatchComputePass` | Flattens the arrays into element-unit `ComputeDispatchBinding`s (`offset/count/stride`), requires the arrays to match the pipeline's declared SRV/UAV counts, resolves each handle as a `Buffer`, and calls `CommandContext::dispatch_compute` (tracked transitions, per-ring-slot descriptors, `b0` then merged table, `Dispatch`, UAV barriers, draw-state invalidation). Returns `null` on success; every rejection is a diagnostic `String` (never an exception), which both Java callers chain. |
| `dx12DestroyComputePipeline(handle)` | `Dx12ShaderPackRenderer.close` | Removes the registry entry and drops the PSO/root signature/heap, or defers through the session `RetireQueue` while a list is open or the queue fence is behind. |

## 5. Temp-JVM evidence (no Minecraft, real GPU)

Eight harnesses (git-ignored temp path `renderer/.tmp/jni-harness/`) load `Dx12Native` from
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
* `SurfaceHarness.java` drives the **real `Dx12GpuSurface`** with an SDL3-created HWND
  (`SDL_CreateWindow` + `SDL_PROP_WINDOW_WIN32_HWND_POINTER`, the same windowing stack the 26.4
  client uses) through the exact call sequence `Dx12Backend.selfTestSurface` uses
  (`Dx12Backend.java:451-487`): `dx12CreateSurface`/`dx12SurfacePresentModes`, configure 640×480,
  acquire, `clearBackBuffer`, fence submit/wait, `present`, `close`. It then runs two more frames: a
  640×480 source through `blitFromTexture` (the game's per-frame copy path) and a 320×240 source
  (the documented clear fallback), reading the back buffer after each frame with
  `dx12ReadbackSurfacePixels`.
* `PipelineHarness.java` (W3.3) packs the `dx12CreateGraphicsPipeline` descriptor with the same
  little-endian writer `Dx12Device.buildNativeDesc` uses and drives the real `Dx12Native` class:
  a GUI-shaped pipeline (colour target, blend off, no depth, 2 vertex elements, CBV + SRV/sampler
  entries) and a depth-tested `SV_VertexID` fullscreen-triangle pipeline, the same descriptor twice
  (identity cache), malformed descriptors (throw) vs a rejected HLSL / undeclared-SRV shader
  (return `0`), `dx12CreateCommandEncoder` + `dx12SetPipeline` for every variant, and
  `dx12DestroyPipeline` immediate/deferred/double. Assertions additionally read `dll-diag.log`
  (§5 mechanism lines) and the validation sink (§5's `[val-session]` window).
* `RenderPassHarness.java` (W3.4) renders into a 64×64 RGBA8 target plus a D32 depth texture and
  reads the pixels back after every pass: clear+triangle, a clear-only pass, sub-rect and clamped
  scissors, a GUI-shaped VB+IB+CBV+SRV indexed draw with two CBV ring offsets, the P31 Y-flip cull
  measurement, depth LOAD/CLEAR/reset, region clears, a mip-slice attachment and the failure
  contracts — 243 checks. §6.4 has the flow, the exact run command and the evidence.
* `QueryHarness.java` (W3.6) constructs the real `Dx12GpuQueryPool` (the `TimerQuery` /
  `Minecraft.<init>` crash site), records two timestamps into two submitted lists, reads them back
  through both `Dx12Native` and the adapter wrapper, and exercises the argument/generation
  contracts — 25 checks. Its `QueryHarness tombstone` mode never calls `dx12CreateDevice`: it
  proves a non-zero handle, zero-valued reads and a write that needs no GPU — 13 checks, no lease.
* `BlitHarness.java` (W3) and `HudHarness.java` (W3.7) are the two present-path harnesses: both
  drive the **real `Dx12GpuSurface.blitFromTexture`** on an SDL3 HWND and read every presented
  frame back. `BlitHarness` covers the bilinear upscale, the exact-size copy, the format-mismatch
  and the shipped `render_scale=67` shapes (§6.6, 83 checks); `HudHarness` covers the
  `dx12SetHudOverlay` push plus the premultiplied-alpha composite, the null source, a destroyed /
  stale / wrong-kind overlay handle and the shipped shape with a 1280×720 GUI target (§6.7,
  139 checks). SDL natives: see the classpath note below.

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
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" PipelineHarness
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" RenderPassHarness
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" QueryHarness
& "<jdk25>\bin\java.exe" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>" QueryHarness tombstone
# SDL natives: lwjgl-sdl-natives-windows + lwjgl-natives-windows jars are appended to the classpath.
# The host's short-name TEMP breaks LWJGL's extract-path probe, so pass a plain tmpdir explicitly.
& "<jdk25>\bin\java.exe" "-Djava.io.tmpdir=<harness>\tmp" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>;<lwjgl-sdl-natives.jar>;<lwjgl-natives.jar>" SurfaceHarness
& "<jdk25>\bin\java.exe" "-Djava.io.tmpdir=<harness>\tmp" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>;<lwjgl-sdl-natives.jar>;<lwjgl-natives.jar>" BlitHarness
& "<jdk25>\bin\java.exe" "-Djava.io.tmpdir=<harness>\tmp" -cp "<harness>\classes;<harness>\resource-root;<java-mod classes>;<compile-cp>;<lwjgl-sdl-natives.jar>;<lwjgl-natives.jar>" HudHarness
python factory/cli.py lease release --kind gpu --id <leaseId>
```

Final runs (DLL 1191424 bytes sha256 `da668055b401d624`, AMD Radeon RX 9070 XT, 2026-12-13;
`DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1`, `DX12_WORKSPACE=<harness>\run`):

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

Timestamp query harness, real heap (same DLL/run environment):

```text
[query] mode=real D3D12 heap
[query] Dx12GpuQueryPool handle=0x100000001 size=6
[query] ok: Dx12GpuQueryPool construction (the Minecraft.<init> crash site)
[query] gpu timestamps start=1438371411864 end=1438371423865 frequency=100000000
[query] ok: write/read range is stable and monotonic
[query] ok: Dx12GpuQueryPool.getValues (TimerQuery.getStatus path)
[query] ok: create/read/destroy contract with generation checks
[query] checks=25 failures=0
[query] HARNESS OK
[t=    113.7ms] [dx12-native] query pool (real heap size=6 readback=48B): real D3D12 GPU timestamp
              values; dx12GetTimestampNow stays a W3 tombstone (0)
[t=    118.1ms] [dx12-native] submit: marked 1 timestamp slot(s) submitted for encoder 0x…0001
[t=    120.2ms] [dx12-native] readQueryValues ok start=0 count=1 fence=2
[t=    120.8ms] [dx12-native] readQueryValues ok start=5 count=1 fence=3
```

Timestamp query harness, tombstone (no device, no GPU lease):

```text
[query] mode=tombstone (no GPU)
[query] tombstone pool=0x100000001
[query] exception ok: read after destroy -> java.lang.IllegalStateException: resource handle
          0x0000000100000001 is stale: the object was destroyed and the slot reused
[query] ok: tombstone create/write/read/destroy is exception-free
[query] checks=13 failures=0
[query] HARNESS OK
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

Surface harness run on the W3 scaled-blit DLL (1,214,976 bytes sha256 `576aefbde8e70cd4`, AMD
Radeon RX 9070 XT, 2026-12-13, `DX12_DEBUG_LAYER=1`; the extra
`ID3D12CommandAllocator`/list for the readback is created and released by `surface_raw.rs`, not
the frame's command context). Frame 3 is the render-scale upscale, which is now a real presented
image instead of the old clear fallback:

```text
[surface] device probe: AMD Radeon RX 9070 XT (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (…)
[surface] sdlWindow=0x207fb443f00 hwnd=0xcc06da
[surface] handle=0x100000001 presentModes=[IMMEDIATE, FIFO, FIFO_RELAXED]
[surface] clear readback centre=(0,0,0,255) corner=(0,0,0,255) last=(0,0,0,255)
[surface] frame 1 presented, suboptimal=false
[surface] copy path=blitFromTexture
[surface] copy readback centre=(16,32,48,255) corner=(16,32,48,255)
[surface] frame 2 presented, suboptimal=false
[surface] scaled readback centre=(200,0,0,255) corner=(200,0,0,255)
[surface] frame 3 (render-scale upscale) presented
[surface] surface create/configure/acquire/clear/copy/present/destroy ok
[surface] validation: layer=on corruption=0 errors=0 warnings=0 non-clear-value-warnings=0 clean=true
[surface] checks=51 failures=0
[surface] HARNESS OK
```

The 51 checks are the original 43 plus the 9 back-buffer samples of the frame-3 upscale (one
assertion per sample, all `(200,0,0,255)`); validation is clean
(`corruption=0 errors=0 warnings=0`).

`dll-diag.log` mechanism lines for the same run (workspace = repo root):

```text
[dx12-native] createSurface ok handle=0x…0001 hwnd=0x0000000000CC06DA initial=1280x720
              tier=FLIP_DISCARD+TEARING fmt=28 hdr=0 buffers=0
[dx12-native] configureSurface ok handle=0x…0001 640x480 mode=0 buffers=4 resized=1
              recreated=0 formatChanged=0
[dx12-native] acquireSurface ok handle=0x…0001 idx=0 backBuffer=0x…250
[dx12-native] blitSurface: cleared acquired back buffer rgba=(0, 0, 0, 1)
[dx12-native] blitSurface ok handle=0x…0001 idx=0 path=clear rgba=(0, 0, 0, 1)
              (oracle null-source branch)
[dx12-native] readbackSurfacePixels ok handle=0x…0001 idx=0 640x480 fmt=28 fence=2
              centre=(0, 0, 0, 255)
[dx12-native] presentSurface ok handle=0x…0001 status=Presented sync=0 flags=512
[dx12-native] acquireSurface ok handle=0x…0001 idx=1 backBuffer=0x…150
[dx12-native] blitSurface: copied 640x480 source into the acquired back buffer
[dx12-native] blitSurface ok handle=0x…0001 idx=1 path=copy src=0x…0001 640x480 fmt=28
[dx12-native] readbackSurfacePixels ok … idx=1 fence=4 centre=(16, 32, 48, 255)
[dx12-blit] fullscreen blit pipeline ok rt=R8G8B8A8_UNORM fmt=28 pso=0x… srv_table=0
            sampler=LinearClamp topology=TRIANGLES draw=3 vertices vs=752B ps=700B
            (FSR/CAS/HUD are W5)
[dx12-native] blitSurface: scaled blit 320x240 fmt=28 -> back buffer 640x480 fmt=28
[dx12-blit] fullscreen scaled blit ok handle=0x…0001 idx=2 src=320x240 fmt=28 -> back buffer
            640x480 fmt=28 sampler=LinearClamp uv=top-left (FSR/CAS/HUD are W5)
[dx12-native] readbackSurfacePixels ok … idx=2 fence=6 centre=(200, 0, 0, 255)
[dx12-native] destroySurface done handle=0x…0001 flushed=0 idle=true
```

The readback proves the clear/copy/draw reached the swapchain (`CreateRenderTargetView`/barriers/
`CopyTextureRegion`/`DrawInstanced` on real back buffers), not merely that the calls returned.
`fence=2,4,6` shows the readback's own signal is folded into the shared queue-fence value, so Java's
`token = dx12GetFenceValue + 1` protocol can never be satisfied before the frame's submit
(§1.2). The `presentSurface` `flags=512` is `DXGI_PRESENT_ALLOW_TEARING` for the `IMMEDIATE`
present mode the self-test selects.

The W3.3 self-test clear was expected to be a likely `WARNING 820`
(`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`) because a DXGI-owned back buffer has no
`D3D12_CLEAR_VALUE` to match. On this runtime the debug layer does **not** flag swapchain
back-buffer clears (`warnings=0`), matching `SURFACE.md` §10; no clear value had to be adjusted.
If a future validator does flag it, the message is `id=820` and the harness already tolerates that
exact id while failing on every other warning/error.

Pipeline harness run (W3.3, DLL 1,025,024 bytes sha256 `a6bf3aaaab7fe443`, AMD Radeon RX 9070 XT,
2026-12-13, `DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1`; no Minecraft/client). `PipelineHarness`
drives the real `Dx12Native` class and packs the descriptor exactly like
`Dx12Device.buildNativeDesc`:

```text
[pipeline] pid=6112
[pipeline] probe=AMD Radeon RX 9070 XT (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (…)
[pipeline] gui=0x100000001
[pipeline] depth=0x100000002
[pipeline] guiAgain=0x100000003
[pipeline] exception ok: null descriptor ByteBuffer -> java.lang.IllegalStateException:
           invalid argument: dx12CreateGraphicsPipeline: descriptor ByteBuffer is null
[pipeline] exception ok: non-direct descriptor ByteBuffer -> java.lang.IllegalStateException:
           invalid argument: dx12CreateGraphicsPipeline: descriptor is not a direct ByteBuffer
           (Null pointer in GetDirectBufferAddress result)
[pipeline] exception ok: truncated descriptor -> java.lang.IllegalStateException:
           dx12CreateGraphicsPipeline: descriptor at byte 0: vsLen is 1000 but only 4 byte(s) follow
[pipeline] exception ok: unknown colour format -> java.lang.IllegalStateException:
           dx12CreateGraphicsPipeline: descriptor at byte 470: colorTarget[0].format ordinal 999 is
           invalid: GpuFormat ordinal 999 is outside 0..=55
[pipeline] exception ok: unknown topology -> java.lang.IllegalStateException:
           dx12CreateGraphicsPipeline: descriptor at byte 483: topology is 99, expected a
           PrimitiveTopology ordinal 0..=7
[pipeline] exception ok: unknown binding kind -> java.lang.IllegalStateException:
           dx12CreateGraphicsPipeline: descriptor at byte 579: entry[1].type is 9, expected a
           BindingKind ordinal 0..=7 (0=CBV, 1=SRV+sampler, 2=texel SRV, 3=sampled image,
           4=voxel LOD, 5=UAV, 6=structured SRV, 7=3D noise)
[pipeline] compile-failure handle=0x0
[pipeline] reflected-only handle=0x0
[pipeline] submit fence=0
[pipeline] stale encoder bind returned false
[pipeline] destroyed guiAgain while a list is open (deferred)
[pipeline] destroy paths exercised (immediate + deferred + double)
[pipeline] GUI PSO identity: 0x1BB0FA22280 vs 0x1BB0FA22280
[pipeline] validation: layer=on sink=…\dll-diag-validation.log sessionBegin=true corruption=0
           errors=0 warnings=0 clean=true
[pipeline] checks=47 failures=0
[pipeline] HARNESS OK
```

`dll-diag.log` mechanism lines for the same run (the GUI pipeline's HLSL uses `POSITION`/`TEXCOORD0`
inputs, a `b0` cbuffer, `t1`/`s1` texture+sampler and one RGBA8 target with no depth; the depth
pipeline is an `SV_VertexID` fullscreen triangle with D32 `GREATER_EQUAL` depth and cull on):

```text
[dx12-native] session created: adapter="AMD Radeon RX 9070 XT" FL=12_2 queue=direct
              srv_heap=262144 slots sampler_heap=2048 slots draw_heap=622592 slots
[dx12-native] createGraphicsPipeline ok handle=0x0000000100000001 pso=0x1BB0FA22280
              withDepth=0x1BB0FA208A0 withoutDepth=0x1BB0FA22280 distinct=1 topo=TRIANGLES(4)
              raster=solid/none/ccw rt=[RGBA8_UNORM/maskF] depth=none inputs=2 bindings=[b0,t1]
              extra_srv=[] extra_uav=[] vs=624B ps=920B name="dx12Graphics key=…:…"
[dx12-native] createGraphicsPipeline ok handle=0x0000000100000002 pso=0x1BB0FA4A530
              withDepth=0x1BB0FA4A530 withoutDepth=0x1BB0FA4B7F0 distinct=1 topo=TRIANGLES(4)
              raster=solid/back/ccw rt=[RGBA8_UNORM/maskF] depth=D32_FLOAT/write=1/cmp5 inputs=0
              bindings=[] extra_srv=[] extra_uav=[] vs=668B ps=488B name="dx12Graphics key=…:…"
[dx12-native] createGraphicsPipeline ok handle=0x0000000100000003 … (same PSO pointers/digest
              as handle …0001; the full line is in dll-diag.log)
[dx12-native] setPipeline ok ctx=0x0000000100000001 pipeline=0x0000000100000001
              pso=0x1BB0FA22280 hasDepth=0 topo=TRIANGLES fastPath=0
[dx12-native] setPipeline ok ctx=0x0000000100000001 pipeline=0x0000000100000002
              pso=0x1BB0FA4A530 hasDepth=1 topo=TRIANGLES fastPath=0
[dx12-native] setPipeline ok … pipeline=0x…0002 pso=0x1BB0FA4A530 hasDepth=1 fastPath=1
[dx12-native] setPipeline ok … pipeline=0x…0001 pso=0x1BB0FA208A0 hasDepth=1 fastPath=1
[dx12-native] setPipeline ok … pipeline=0x…0001 pso=0x1BB0FA22280 hasDepth=0 fastPath=1
[dx12-native] createGraphicsPipeline failed: vertex shader (D3DCompile vs_5_1) hr=0x80004005:
              … error X3000: unrecognized identifier 'this'; (returns 0; the Java frontend skips
              this pipeline)
[dx12-native] createGraphicsPipeline SKIP-POLICY extra_srv=[0] extra_uav=[] (bindings=0): the
              shader uses registers the Java binding table does not declare; this backend has no
              subpass/input-attachment binding path, returning 0 so the frontend skips the pipeline
              (oracle finishGraphicsPipeline)
[dx12-native] destroy deferred pipeline handle=0x0000000100000003 until queue fence
              18446744073709551615 (open lists or GPU work in flight) evicted=1
[dx12-native] destroy pipeline handle=0x0000000100000003 (deferred release)
[dx12-native] drainPendingDeletes: released=1 (GPU idle)
[dx12-native] destroy pipeline handle=0x0000000100000001 evicted=0
[dx12-native] destroy pipeline handle=0x0000000100000002 evicted=1
```

The two GUI create lines carry the **same** `pso=`/`withDepth=`/`withoutDepth=` pointers
(`0x1BB0FA22280` / `0x1BB0FA208A0` / `0x1BB0FA22280`) and the same W2 identity digest, which is the
`CreateInfo` identity cache doing its job (a second PSO would have a new pointer). The GUI pipeline's
`pso=` is the without-depth variant (`hasDepth=0`) while its `withDepth` variant is a distinct PSO
with `DSVFormat=UNKNOWN` — the §7.2 gap 3 comment applies to both. `fastPath=1` on the third bind
proves W2's `(root signature, PSO, topology)` fast path was hit by the repeated identical bind, and
the fifth bind re-selected the GUI without-depth PSO after the depth pipeline, i.e. the fast path
does not suppress a needed root-signature/PSO change. The deferred destroy line shows the
open-list sentinel (`u64::MAX`) and the teardown drain releasing exactly that one pipeline.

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

**Validation.** Every run is clean over the whole recording/submit/teardown window:
`corruption=0 error=0 warning=0` (the harness reads the validation sink from its own
`[val-session] begin pid=…` line). After the JVM leaves `main`, the debug layer writes its
**process-exit live-object inventory** (`Process is terminating …`, `Live Producer/Live Object`
lines, all `sev=WARNING id=0`): on the pipeline DLL (sha256 `a6bf3aaaab7fe443`) that is 39–54
objects depending on the harness (pipeline 39, `JniHarness` 47, `AdapterHarness` 43, surface 54;
the surface teardown releases its swapchain/back buffers before this inventory and reports
`idle=true`); the
pre-pipeline DLL measured 46/42/46 for the same three harnesses, so the shift is the session's new
draw ring + PSO/root-signature objects. Those are the objects the ABI v1 has no way to destroy —
§7 #11 (no `destroyDevice` export) — not messages about any recorded command; the oracle's C++ DLL
avoided them only by running `destroyDevice` in DllMain.

The harness also covers the ABI-boundary mip clamp, the re-map after a rejected map request, a
zero-timeout poll that must return `false` instead of throwing, and a deferred destroy of the
512 KiB staging block *after* submit (while the GPU is still working) that the encoder teardown
then drains.

Leases used and released: `502647cdc7fe4bdbbcbf4ee6994fe711`, `d5e715bb2676414f86f7786b20a27f00`
(command harnesses), `18ad98bbc97d4671b8b267492331e031` (surface harness) and
`8801f953a8234a29ab4681a52290b095` (W3.3 pipeline harness; the same DLL was then re-run through
`JniHarness` 45/45, `AdapterHarness` 261/261 and `SurfaceHarness` 43/43 as the no-regression
pass). No client/game was launched.

## 6. Remaining calls for the Java self-test chain

`Dx12Device`, `Dx12Backend.selfTestJavaResources` and the
`Dx12CommandEncoderBackend`/`Dx12TransientMemory` command path and `Dx12Backend.selfTestSurface`
are covered (§4.1/§4.2/§4.4/§4.5, §5). What remains before the game's own render loop can run on
the Rust DLL:

### 6.1 `selfTestSurface` — delivered (W3.3)

The sequence `Dx12Backend.selfTestSurface` performs is the §5 SurfaceHarness run, on a real SDL
HWND and the real `Dx12GpuSurface`:

1. `dx12CreateSurface(hwnd)` — DXGI flip swapchain (tier `FLIP_DISCARD+TEARING` in the run) and
   `dx12SurfacePresentModes` (`[0, 1, 2]` for the tearing tier).
2. `dx12ConfigureSurface(640, 480, mode)` — `ResizeBuffers` from the client-rect creation size
   (`resized=true, recreated=false`).
3. `dx12AcquireSurface` — deferred inside `clearBackBuffer`, index 0 then 1 then 2.
4. `dx12BlitSurface(ctx, surface, 0L)` — the oracle's black clear; readback `(0,0,0,255)`.
5. `dx12GetFenceValue` / `dx12WaitForFence` (5 s) for the submit.
6. `dx12PresentSurface` (`Presented`, `sync=0`, tearing flag for the IMMEDIATE mode the self-test
   picks), `dx12DestroySurface` (`idle=true` at destroy).
7. Diagnostics: `dx12GetBackBufferHandle`, `dx12GetActiveSurfaceHandle` (equals the surface handle
   after configure, `0` after destroy), `dx12ReadbackSurfacePixels`, `dx12IsSurfaceSuboptimal`.

`dx12BlitSurface` is the first `redstone-passes` (W3) export. `dx12GetDeviceHandle`/
`dx12GetQueueHandle` are only needed once FFX (W5) attaches.

### 6.2 Graphics-pipeline compile/bind — delivered (W3.3)

The chain every `Dx12Device.compilePipeline` call takes is the §5 `PipelineHarness` run through the
real `Dx12Native` class:

1. `dx12CreateGraphicsPipeline(desc)` for a GUI-shaped pipeline (2 vertex elements with
   `POSITION`/`TEXCOORD0`, one RGBA8 target with `writeMask=0xF`, no depth, one CBV + one
   SRV+static-sampler entry) → non-zero handle; `D3DCompile` `vs_5_1`/`ps_5_1` succeed and the PSOs
   are created.
2. The same for a depth-tested pipeline (`D32_FLOAT`, write on, `GREATER_EQUAL`, cull on, no input
   elements, `SV_VertexID` triangle) → non-zero handle.
3. The same descriptor twice → two handles sharing one cached `Arc<GraphicsPipeline>` (identical
   PSO pointers, §5).
4. A malformed descriptor (null/non-direct/truncated/unknown format/topology/binding kind) throws
   `IllegalStateException` with the field name and byte offset; a compiler-rejected HLSL returns
   `0` with the `D3DCompile` error line; a PS that statically uses an undeclared `t0` returns `0`
   with the SKIP-POLICY line.
5. `dx12SetPipeline(ctx, gui, false)` / `(ctx, depth, true)` / the repeated identical bind (fast
   path) / `(ctx, gui, true)` / `(ctx, gui, false)` all bind their variant and root signature on
   the open list; a zero/texture/stale pipeline handle returns `false` without touching the list.
6. `dx12DestroyPipeline` immediate (idle), deferred (open list → `RetireQueue` → teardown drain),
   and double destroy (warn-only) all behave; a stale handle is rejected (§2).

No draw is recorded: the pipeline is bound and the list is submitted empty. The actual
`dx12Draw*`/`dx12PushDescriptors` chain is the next block.

### 6.3 Game-loop calls still stubbed

The render-pass / clear / draw block (§4.6/§6.4) and the W2 rasterizer state (§7.2 gap 1, closed)
are delivered. What remains on the visible-frame path, in priority order:

1. **Indirect draws — delivered (now wired)**: `dx12DrawIndexedIndirect`/`dx12DrawIndirect` (and the
   orphan `dx12DrawIndexedIndirectCount`) record real `ExecuteIndirect` calls on the open list and
   pass; the GPU offscreen regression is `crates/gpu/tests/indirect_draw_gpu.rs` (§7.2 gap 7).
2. **FSR/CAS upscaling and the HDR10 SDR→PQ transfer — delivered (W5.2 + W5.8).** The fullscreen
   sampling blit (§6.6), the `hud_native` overlay composite (§6.7), the FSR4 handoff (W5.2), CAS
   sharpening and the HDR10 PQ present/overlay are wired; the HDR10 variants are measured (§6.6 +
   `FFX.md` §8.8). What remains of the wider block is the DLSS/XeSS providers and the AMD-FG HDR
   HUD route (`FFX.md` §9.2).
3. **HDR push — closed (W5.8)**: `dx12SetHdrConfig`/`dx12GetHdrStatus` (§7.1 gap 3).
4. **The async submit/present worker — delivered (W5.s)**: `dx12InitAsyncRenderer` starts a real
   worker and the five handshake exports drive the Java `submit()` flow (§19). The parallel-bundle
   family is implemented in W6 (§20): `Dx12AsyncContext` initializes on non-zero handles; its
   recorder/executor exports have no live Java caller only because 26.4 removed the per-draw
   vertex/index arrays. Timestamp query pools are delivered (§4.7/§6.5); only
   `dx12GetTimestampNow` remains a documented `0` tombstone.

### 6.4 Render-pass / draw harness — delivered (W3.4)

`renderer/.tmp/jni-harness/RenderPassHarness.java` drives the real `Dx12Native` class on a 64×64
RGBA8 render target plus a D32 depth texture, and **reads the pixels back** after every pass
(`dx12CopyTextureToBuffer` + `dx12MapBuffer`), so a call that silently records nothing fails the
run. The flows, in order:

1. `dx12BeginRenderPass` (colour clear `0,0,0,0` = the texture's optimized value) +
   `dx12SetPipeline` + `dx12Draw(3)` (fullscreen triangle) + `dx12EndRenderPass` + submit/wait →
   readback `(191,64,128,255)` at the centre **and** a corner (the pass really cleared and drew).
2. A clear-only pass over the drawn frame → readback `(0,0,0,0)`: the clear executed, not just the
   API call.
3. `dx12SetScissor(0,0,32,32)` then the same triangle → inside `(191,64,128,255)`, outside
   `(0,0,0,0)`: scissor-only clipping with the full-attachment viewport.
4. `dx12SetScissor(0,48,64,64)` (origin below the target) → row 55 drawn, row 10 clear: the
   D3D12 clamp, i.e. the render area is a clip rectangle and never a viewport.
5. GUI-shaped pipeline (2 vertex elements, `b0` CBV, `t1` SRV + static sampler, index buffer, 1×1
   albedo texture): `dx12SetVertexBuffer` + `dx12SetIndexBuffer` + `dx12PushDescriptors` +
   `dx12DrawIndexed(6)` → `(51,51,76,255)`; the identical draw with the CBV at ring offset 256 →
   `(25,102,153,255)`. Two different pixels from two pushes prove the table is bound at the
   **reservation's** GPU offset (the "every frame reads frame 0's descriptors" black-screen class).
6. The P31 winding check (W3.5): the same quad through the Y-flipped pipeline covers the first draw
   with its own tint `(5,10,15,255)` — `cullEnabled = false` reaches the PSO as `CULL_MODE_NONE`
   (§7.2 gap 1, closed). Before W3.5 this readback kept the first draw's colour because the
   hard-coded BACK cull dropped the flipped winding.
6b. The GUI-winding A/B in one pass: under the cull-off pipeline the control quad (screen-CCW)
   renders and the **top-left-first GUI quad order** (top-left → top-right → bottom-right →
   bottom-left, the order GUI quad helpers emit for a y-down icon/panel blit) renders over it with
   its own tint `(46,20,31,255)`; under the cull-on pipeline the control survives (front-facing via
   the oracle's `FrontCounterClockwise = TRUE`) and the top-left-first quad is dropped
   (back-facing), so the frame keeps the control's colour. Both windings vanilla is allowed to use
   therefore survive when it declares `cull: false`, and a cull-on pipeline still culls.
6c. `polygonMode = WIREFRAME` (the second half of gap 1): the same GUI quad through the wireframe
   PSO paints 189 of 4096 texels against the solid PSO's 4096 — the fill mode reached the PSO
   instead of being parsed and ignored.
7. Depth attachment in both modes: LOAD after `dx12ClearColorTexture` + `dx12ClearDepthTexture`
   pre-clears (the reverse-Z contract) and an explicit pass-time clear (`depthClearFlag = 1`,
   value `0.0`) → both draw. A strict `GREATER` pipeline at `z = 0.5` drawn again after
   `dx12ClearDepthTexture(0.0)` only passes because the plane was reset — a depth clear that did
   nothing would leave the frame black.
8. `dx12ClearColorTextureRegion`/`dx12ClearDepthTextureRegion` on `16,16 16×16` after the triangle →
   that rectangle is `(0,0,0,0)` and the rest stays `(191,64,128,255)` (the GuiItemAtlas stale-slot
   path; a whole-texture clear would blank everything).
9. `colorMips = {1}` on a 2-mip texture → `dx12CopyTextureToBuffer(mip = 1, 32×32)` reads
   `(191,64,128,255)`: the RTV really is the mip slice.
10. Failure contracts: a draw outside a pass is `false`; a negative count, a slot-99 vertex buffer,
    `indexType = 2`, a null buffer and a destroyed encoder are `false`; a degenerate scissor is
    skipped with one warning (§7.2 gap 8); a nested `dx12BeginRenderPass` is reported, never thrown;
    a texture handle passed as a texture view throws `IllegalStateException` naming the actual kind;
    the two indirect exports are now **wired**; the scratch harness's older
    `expectFalse` + W2-gap diag-line checks therefore predate this change and need updating
    before that harness is re-run. Their real coverage is the leased offscreen test
    `crates/gpu/tests/indirect_draw_gpu.rs` (`COMMAND.md` §7.1/§8).

```powershell
# from the repo root, after .\scripts\build-renderer.ps1
python factory/cli.py lease acquire --kind gpu --owner w3-render-pass --ttl 1800 --json
$env:DX12_WORKSPACE = (Get-Location).Path
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_LOG_VERBOSE = "1"
Copy-Item renderer\out\dx12_mc.dll renderer\.tmp\jni-harness\resource-root\dx12_mc.dll -Force
Remove-Item renderer\.tmp\jni-harness\run\dx12mod\dx12_mc.dll -Force -ErrorAction SilentlyContinue
cd renderer\.tmp\jni-harness\run     # user.dir; the loader extracts ..\resource-root\dx12_mc.dll
& "<jdk25>\bin\java.exe" -cp "..\classes;..\resource-root;<repo>\java-mod\build\classes\java\main;<compile-cp>" RenderPassHarness
python factory/cli.py lease release --kind gpu --id <leaseId>
```

The harness must be compiled once against `java-mod/build/classes/java/main` +
`java-mod/build/compile-cp.txt` (`javac -cp … -d renderer\.tmp\jni-harness\classes
renderer\.tmp\jni-harness\RenderPassHarness.java`).

W3.5 rasterizer run (DLL 1,149,440 bytes sha256 `ed280f2f5a1c8d9a`, AMD Radeon RX 9070 XT,
2026-12-13, `DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1`; no Minecraft/client):

```text
[renderpass] pid=7664
[renderpass] probe=AMD Radeon RX 9070 XT (D3D_FEATURE_LEVEL_12_2); SELF-TEST OK (…)
[renderpass] solid triangle readback centre=(191,64,128,255) corner=(191,64,128,255)
[renderpass] clear-only pass readback centre=(0,0,0,0)
[renderpass] sub-rect scissor readback inside=(191,64,128,255) outside=(0,0,0,0)
[renderpass] clamped scissor readback row55=(191,64,128,255) row10=(0,0,0,0)
[renderpass] GUI draw (CBV offset 0) readback=(51,51,76,255) expected=(51,51,77,255)
[renderpass] GUI draw (CBV offset 256) readback=(25,102,153,255) expected=(26,102,153,255)
[renderpass] [P31] Y-flipped GUI quad readback=(5,10,15,255) expected=(5,10,15,255) (cullEnabled=false applied; the pre-fix PSO kept (51,51,77,255))
[renderpass] [GUI winding] vanilla-order quad (top-left → top-right → bottom-right) readback=(46,20,31,255) -> RENDERED (cull off); a screen-CCW quad (the control draw) rendered in the same pass
[renderpass] [cull on] front-facing control + back-facing quad readback=(51,51,76,255) expected=(51,51,77,255) (back face dropped)
[renderpass] [wireframe] painted solid=4096 wireframe=189 (edges only)
[renderpass] depth LOAD (pre-cleared) pass readback=(191,64,128,255)
[renderpass] depth CLEAR pass readback=(191,64,128,255)
[renderpass] depth reset (GREATER z=0.5 after a 0.0 depth clear) readback=(191,64,128,255)
[renderpass] region clear readback inside=(0,0,0,0) outside=(191,64,128,255)
[renderpass] mip 1 readback=(191,64,128,255)
[renderpass] exception ok: texture handle used as a texture view -> java.lang.IllegalStateException:
             resource handle 0x0000000200000004 is a texture, not a texture view
[renderpass] diag: [dx12-native] createGraphicsPipeline ok … raster=solid/none/ccw rt=[RGBA8_UNORM/maskF] depth=none …
[renderpass] diag: [dx12-native] createGraphicsPipeline ok … raster=solid/back/ccw rt=[RGBA8_UNORM/maskF] depth=none …
[renderpass] diag: [dx12-native] createGraphicsPipeline ok … raster=wireframe/none/ccw rt=[RGBA8_UNORM/maskF] depth=none …
[renderpass] diag: [dx12-native] beginRenderPass (first) ctx=0x… colors=1 attachment=64x64 viewport=full scissor=0,0 64x64
[renderpass] diag: [dx12-native] pushDescriptors (first) ctx=0x… bindings=2 cbv=1 srv=1 uav=0
[renderpass] diag: [dx12-native] drawIndexed (first) ctx=0x… count=6 recorded on the open command list
[renderpass] validation: layer=on sink=…\dll-diag-validation.log sessionBegin=true corruption=0
             errors=0 warnings=0 clean=true
[renderpass] checks=243 failures=0
[renderpass] HARNESS OK
```

The same DLL then passed `PipelineHarness` 47/47 as the no-regression peer (its GUI create line also
reads `raster=solid/none/ccw` and its cull-on depth pipeline `raster=solid/back/ccw`), with
`corruption=0 errors=0 warnings=0`. The process-exit live-object inventory is the known §7 #11 gap
(no `destroyDevice` export); the per-session validation windows are clean. GPU lease
`a7f2292b65ed4c2e9d1e1c84bfee7694` (`--owner w2-raster`) was released after the runs; no
client/game was launched.

### 6.5 Timestamp query pools — delivered (W3.6)

`renderer/.tmp/jni-harness/QueryHarness.java` is the runnable form of the `Minecraft.<init>` /
`TimerQuery` sequence and of the pool contract, on the real `Dx12GpuQueryPool` class:

1. `dx12CreateDevice` + `dx12GetTimestampFrequency` (100,000,000 Hz on the RX 9070 XT).
2. `new Dx12GpuQueryPool(6)` — the exact class/call that threw `dx12CreateQueryPool returned a null
   handle` during init; the handle is non-zero (`0x100000001`) on both the real and tombstone paths.
3. `dx12BeginCommandList` + `dx12WriteTimestamp(ctx, pool, 0)` + `dx12Submit` + `dx12WaitForFence`,
   then the same for index 5 in a second submission. `dx12Submit` is the export that closes the
   list (Java never calls `dx12EndCommandList` before it on the frame path).
4. `dx12ReadQueryValue` 0 and 5 → two non-zero GPU ticks that advance between submissions
    (`1438371411864` → `1438371423865`, 120.0 µs at 100 MHz); `dx12ReadQueryValues(0, 6)` agrees at
   both indices and returns `0` for the four never-written slots (the ERROR-1319 guard, §1.4).
   `Dx12GpuQueryPool.getValues(0, 2)` — the `TimerQuery.getStatus` call — returns the same values.
5. Argument/generation contracts: size `-1`, index `6`, range `6..7`, negative start and a stale
   pool after destroy throw `IllegalStateException`; a double destroy is warn-only.
6. `QueryHarness tombstone` repeats 2–5 with **no `dx12CreateDevice` call**: non-zero handle,
   zero-valued reads, write accepted with `ctx = 0`, destroy/stale checks — 13 checks, no GPU.

Run command and evidence are §5; the debug-layer window for the real run is
`corruption=0 errors=0 warnings=0` (the process-exit live-object inventory is the known §7 #11).

### 6.6 Fullscreen scaled present blit — delivered (W3)

The missing `render_scale != 100` present path is `renderer/crates/native/src/blit.rs`. It is the
oracle's P22 fullscreen draw (`dx12_surface.cpp:1497-1617`, `initBlitPipeline` 6207-6489,
`blitBindSourceTexture` 6507-6517) rebuilt on the W2 objects:

| Piece | Implementation | Oracle |
|---|---|---|
| VS/PS | **catalog-owned HLSL** (`redstone-shaders` rows `BlitVs` + `BlitPs`/`BlitHudPs`/`BlitSharpenPs`/`BlitHdrPs`/`BlitHdrSharpenPs`/`BlitHdrHudPs`, in `crates/shaders/hlsl/`), `D3DCompile`d through the existing `graphics::compile_stage` (`vs_5_1`/`ps_5_1`, entry `main`, flags 0). `blit.rs` only maps a `BlitVariant` to its `ShaderId`; the 2026-12-14 follow-up removed its inline copies | `kBlitVS` + `kBlitPS`/`kBlitSharpenPS`/`kBlitHudPS` and `kHdrPrelude`+`kBlitHdrBody`/`kBlitHdrSharpenBody`/`kBlitHdrHudBody` in `dx12_blit_shaders.h` |
| Geometry | fullscreen **triangle** from `SV_VertexID` (`(-1,1)`, `(3,1)`, `(-1,-3)`), `DrawInstanced(3,1,0,0)`, no vertex/index buffer | 4-vertex quad + 6 indices, `DrawIndexedInstanced(6,1,0,0)` |
| UV | `tc` is `(0,0)` at the attachment top-left; the source is presented upright (no Y flip) | the quad's `(-1,1)→(0,0)` / `(1,-1)→(1,1)` mapping |
| Sampler | `BindingKind::SampledImage` → the W2 root signature's static `MIN_MAG_MIP_LINEAR` + `CLAMP` sampler (`s0`); `t0` is the one SRV table | the `D3D12_FILTER_MIN_MAG_MIP_LINEAR`/`CLAMP` static sampler, `t0` table |
| PSO | `PipelineCache::get_or_create` from a `GraphicsPipelineDesc` (one opaque-or-blended colour target, no depth, triangle list, cull off), one pipeline per (back-buffer format, variant): SDR `R8G8B8A8_UNORM` (GpuFormat 6) and HDR10 `R10G10B10A2_UNORM` (GpuFormat 48) × `pso`/`psoSharpen`/`psoHdr`/`psoHdrSharpen`/`psoHud`/`psoHdrHud` | the oracle's six-PSO set (`dx12_device.cpp:6402-6411`), cull none, `FrontCounterClockwise = FALSE` |
| Parameters | `b0` (sharpness, 1/srcW, 1/srcH) and `b1` (paper white, display peak, hdrEnabled) are **root CBVs** from one UPLOAD buffer (two 16-byte blocks per ring slot × draw, 256-byte aligned); the register layout is the oracle's cbuffer text verbatim | the oracle binds the same two cbuffers as **root constants** (root params 1/2, `initBlitPipeline` 6234-6247; `setBlitHdrParams` writes `b1`) |
| Descriptors | the SRV is written with `CreateShaderResourceView` into a private 3×2-slot shader-visible ring (one slot per command-ring slot × draw) and bound with `SetGraphicsRootDescriptorTable`; no descriptor is copied | `blitBindRawTextureSRV` writes the SRV straight into the draw ring and binds the table (the P24 fix: the handle must belong to the bound heap). The W2 `push_descriptors` texture path is **not** used: it copies from a shader-visible heap, which the debug layer rejects (ERROR 654) |
| Back buffer | raw `ForeignDispatch` block: `COMMON→RENDER_TARGET`, `OMSetRenderTargets`, full-attachment viewport/scissor, `DrawInstanced`, `RENDER_TARGET→COMMON` | the oracle's `transitionTo`/`RSSetViewports`/`OMSetRenderTargets`/draw/restore block |
| Source state | `transition_texture(source, ResourceUse::ShaderRead)` before the draw, `ResourceUse::Common` after | `transitionTextureTo(..., PIXEL|NON_PIXEL_SHADER_RESOURCE)` then `COMMON` (step 7) |
| CAS | `mode=1 && sharpness>0` selects `psoSharpen`/`psoHdrSharpen`; sharpening happens in SDR-encoded space before the PQ transfer, `clamp(±0.15)`, `saturate`; an FSR4 output never sharpens | `dx12_surface.cpp:1559-1585` |
| HDR10 | `R10G10B10A2_UNORM` + HDR active selects `psoHdr`/`psoHdrSharpen`/`psoHdrHud`: sRGB EOTF → Rec.709/2020 matrix → × paper white (203 default) → SMPTE ST 2084 PQ; the HUD de-premultiplies → PQ → re-premultiplies | `kHdrPrelude` + the three HDR bodies; `setBlitHdrParams` paper white |

The pipeline is **lazy** (first scaled blit) and the PSO is cached per format; a compile/PSO failure
is remembered so the per-frame path never retries. All fallible setup happens before the first
back-buffer barrier, so a failure leaves the acquired buffer in `COMMON` and the caller records the
oracle's black clear as a defined frame; the one-shot evidence line names the failure.

`renderer/.tmp/jni-harness/BlitHarness.java` drives the real adapter on a real SDL HWND and reads
every presented frame back through `dx12ReadbackSurfacePixels` (a real copy of the swapchain back
buffer). Flows and measured pixels (SDR run, DLL sha256 `576aefbde8e70cd4`):

1. **2× upscale** — 320×240 four-quadrant source (TL red, TR green, BL blue, BR white) into the
   640×480 SDR back buffer: readback corners `(255,0,0,255)`/`(0,255,0,255)`/`(0,0,255,255)`/
   `(255,255,255,255)` and centre `(159,191,191,255)` — the centre lands at source `(159.75,119.75)`,
   so the value proves linear filtering across the quadrant boundary, and the corner order proves
   the top-left UV orientation (a Y flip would swap red/blue).
2. **160× upscale** — 4×4 quadrant source: same corner colours and a `(128,128,128,255)` centre
   (an exact 4-quadrant average; a point sample would be one corner).
3. **Exact-size copy** — 640×480 source in the back-buffer format: the `CopyTextureRegion` fast
   path still produces the quadrant colours bit-exactly. On the HDR10 run the source is
   `RGB10A2_UNORM`, so the copy path is covered on both swapchain formats.
4. **Format-mismatch scaled path** — a 640×480 `RGBA16_FLOAT` source of `0.5` (same size, different
   format) → `(128,128,128,255)`: the branch is selected by the format too, and the ROPs convert.
5. **The shipped `render_scale=67` shape** — the surface is reconfigured to 1280×720 and a 857×482
   source (857 = 1280×0.67 rounded) is presented: the same four corner colours, so a non-integer
   scale ratio and non-256-byte-aligned source rows (3428 B) present correctly. This is the exact
   shape the client profile uses.
6. **Null source** — all nine samples `(0,0,0,255)`: the oracle's black clear branch.
7. **Fail-soft** — a destroyed source handle records no exception and the frame still presents.
8. **W2 state after the blit** — a 64×64 RGBA8 target clear + `dx12BeginRenderPass`/`dx12EndRenderPass`
   + readback `(64,128,191,255)`: the per-context command/render-pass state is intact after the raw
   back-buffer block (the `ForeignDispatch` guard invalidated the draw-state cache as designed).
9. **Diag assertions** — exactly one `[dx12-blit] fullscreen blit pipeline ok rt=…` line, one
   one-shot `[dx12-blit] fullscreen scaled blit ok … uv=top-left` line, four DEBUG scaled
   recordings, one `path=copy` recording, and zero fallback/failure lines.

The runs, `DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1` under the factory GPU leases
`36f0d9d86f314702adea66befadaee2f` (first pass), `d21f63786c3d45e382bb7a6ad229dcab` (final DLL)
and `47c2e45c02f749b184ff24c291433284` (render-scale shape), all `--owner w3-blit` and released
after the runs; no Minecraft client was launched:

```text
[blit] surface=0x100000001 format=28 (SDR)
[blit] 2x upscale readback TL=(255,0,0,255) TR=(0,255,0,255) BL=(0,0,255,255) BR=(255,255,255,255) centre=(159,191,191,255)
[blit] 4x4 upscale readback TL=(255,0,0,255) TR=(0,255,0,255) BL=(0,0,255,255) BR=(255,255,255,255) centre=(128,128,128,255)
[blit] exact-size copy readback TL=(255,0,0,255) TR=(0,255,0,255) BL=(0,0,255,255) BR=(255,255,255,255)
[blit] format-mismatch readback centre=(128,128,128,255) TL=(128,128,128,255)
[blit] render_scale=67 readback TL=(255,0,0,255) TR=(0,255,0,255) BL=(0,0,255,255) BR=(255,255,255,255)
[blit] fail-soft stale source: no exception, frame submitted
[blit] W2 pass-after-blit readback centre=(64,128,191,255)
[blit] diag: pipeline_lines=1 (expected 1, rt=R8G8B8A8_UNORM), scaled_evidence=1 (expected 1), scaled_frames=4 (expected 4), copy_frames=1 (expected 1), unavailable=0, failed=0
[blit] validation: layer=on corruption=0 errors=0 warnings=0 non-clear-value-warnings=0 clean=true
[blit] checks=83 failures=0
[blit] HARNESS OK
```

The `DX12_HDR=2` run created the forced HDR10 swapchain (`fmt=24`) and built the HDR10 PSO variant;
it repeats every flow above with the same 8-bit-scaled readback values and
`checks=83 failures=0`, `corruption=0 errors=0 warnings=0`:

```text
[blit] surface=0x100000001 format=24 (HDR10)
[blit] diag pipeline: [dx12-blit] fullscreen blit pipeline ok rt=R10G10B10A2_UNORM fmt=24 pso=0x… srv_table=0 sampler=LinearClamp topology=TRIANGLES draw=3 vertices vs=752B ps=700B (FSR/CAS/HUD are W5)
[blit] diag scaled: [dx12-blit] fullscreen scaled blit ok handle=0x… src=320x240 fmt=28 -> back buffer 640x480 fmt=24 sampler=LinearClamp uv=top-left (FSR/CAS/HUD are W5)
[blit] validation: layer=on corruption=0 errors=0 warnings=0 non-clear-value-warnings=0 clean=true
[blit] checks=83 failures=0
[blit] HARNESS OK
```

(Those two quoted lines are from the W3 scaled-blit DLL. W3.7 delivered the overlay composite and
shortened the suffixes to `(FSR/CAS are W5)` / `(FSR/CAS are W5; the hud_native overlay composites
separately)`; §9 lists the final W3.7 rerun of this harness, 83/83 in both formats.)

The same DLL then passed the whole no-regression suite (`JniHarness` 45/45, `AdapterHarness`
261/261, `PipelineHarness` 47/47, `RenderPassHarness` 243/243, `SurfaceHarness` 51/51,
`QueryHarness` 25/25 + 13/13 tombstone), each with a clean validation window (§9).

### 6.7 HUD-after-upscale composite — delivered (W3.7)

`hud_native=1` moves the GUI out of the render-resolution world target: the Java mixin swaps
`GuiRenderer`'s target for a window-native `TextureTarget` (`Dx12HudTarget.beginFrame`) and
`Dx12HudTarget.pushOverlay` hands its colour texture to the native layer **immediately before**
`dx12BlitSurface` — that is the call site this wave implements. The oracle's counterpart is
`setHudOverlayTexture` (`native/src/dx12_surface.cpp:1254-1281`) plus the `gHudTex` branch of
`blitSurfaceReal` (`:1681-1715`), with `psoHud`/`psoHdrHud` built by `initBlitPipeline`
(`dx12_device.cpp:6402-6411`) from a blend state that is `ONE`/`INV_SRC_ALPHA` for colour **and**
alpha (`:6342-6358`). `kBlitHudPS` is character-for-character `kBlitPS`
(`dx12_blit_shaders.h:60-66`): the GUI target's RGB is already premultiplied, so the blend state —
not a second shader — performs the composite.

| Piece | Implementation | Oracle |
|---|---|---|
| State | `state::Bridge::set_hud_overlay` → `Session.hud: HudOverlayState` (`handle/width/height` + `gHudCompositeOk`/`Fail`/`LastError` equivalents). `0` clears; a stale/wrong-kind handle disables with one line; destroying the pushed texture clears it | `gHudTex/gHudW/gHudH` + `setHudOverlayTexture` (raw `Dx12Object*`) |
| Export | `dx12SetHudOverlay(texture, width, height)` wired through `bridge::set_hud_overlay`; the size is evidence only (the whole texture is sampled) | `Java_…_dx12SetHudOverlay` → `setHudOverlayTexture` (`jni_bridge_p5.cpp:109-112`) |
| PSO | [`BlitVariant::Hud`](renderer/crates/native/src/blit.rs) — the same `CreateInfo` as the world blit plus `ColorTargetDescription::blended(format, PREMULTIPLIED_OVER)`, one PSO per back-buffer format (SDR `R8G8B8A8_UNORM`, HDR10 `R10G10B10A2_UNORM`) in the same `PipelineCache`/`RootSignatureCache` | `psoHud` / `psoHdrHud` in `BlitPipeline` |
| Blend | `SrcBlend=SrcBlendAlpha=ONE`, `DestBlend=DestBlendAlpha=INV_SRC_ALPHA`, `ADD`/`ADD` (Java ordinals `4/9/0`, the W2 `blend_factor`/`blend_op` table) | `createBlitPso(…, blend = true, …)` (`dx12_device.cpp:6342-6358`) |
| Geometry | the world blit's fullscreen triangle (`DrawInstanced(3,1,0,0)`), full-back-buffer viewport/scissor, `t0` + static `LinearClamp` `s0`, no Y flip | 4-vertex quad, `DrawIndexedInstanced(6,1,0,0)`, same root signature/sampler |
| Ordering | world blit (copy or scaled) → `Session::compose_hud_overlay` → back buffer back in `COMMON` → Java submits/presents. Both world branches composite; the null-source black clear does **not** (the oracle returns before the HUD block) | world draw → HUD draw → `RENDER_TARGET -> PRESENT` |
| Source state | overlay `-> PIXEL|NON_PIXEL_SHADER_RESOURCE` through the W2 tracker before sampling, `-> COMMON` after (the next frame's GUI pass starts from `COMMON`) | `blitBindSourceTexture` + step 7 `COMMON` restore |
| Recorder | `blit::record_hud_composite` reuses `record_fullscreen_sample` (the world blit's recorder), so the two draws differ only in the pipeline, the labels and the counter | the HUD block reuses the blit pipeline/root signature |
| HDR10 | **delivered (W5.8)**: `BlitVariant::HudHdr` runs the oracle's `kHdrPrelude + kBlitHdrHudBody` (de-premultiply → Rec.2020 ST 2084 PQ at the paper white → re-premultiply) with the same `(ONE, INV_SRC_ALPHA)` blend and the same `b1` block the world present used; the SDR overlay is byte-identical to W3 | `psoHdrHud` + `setBlitHdrParams` (b1 paper white) |
| Failure policy | every failure (stale handle, unsampled kind, PSO failure, recording failure) logs one `[dx12-hud] composite skipped:` line per **distinct** reason, counts `native.surface.hud.skipped`, and returns; the world frame still presents | `gHudCompositeFail` + `gHudLastError`, `[dx12-hud] composite skipped:` |

`renderer/.tmp/jni-harness/HudHarness.java` drives the real adapter on a real SDL HWND: it pushes
the overlay through the real export at the exact point `Dx12HudTarget.pushOverlay` does (after
`dx12BeginCommandList`, before `blitFromTexture`), records the blit on the same open list, and reads
the presented back buffer back (`dx12ReadbackSurfacePixels`). The world is a solid 320×240
`(64,128,192)` source upscaled into the 640×480 back buffer, so every back-buffer pixel has a known
destination before the overlay composites:

1. **premultiplied 50 % white** (`128,128,128,128`) over the world → **`(160,192,224)`** at all nine
   samples. `out = src + dst·(1−src.a) = 128 + 64·0.498, 128 + 128·0.498, 128 + 192·0.498`. A
   missing blend reads `(128,128,128)`, a `SRC_ALPHA` blend `(96,128,160)`, and no composite at all
   `(64,128,192)` — the harness asserts the measured value and both wrong alternatives.
2. **quadrant overlay** (y-down): TL opaque black → `(0,0,0)` (full cover), TR fully transparent →
   `(64,128,192)` (world untouched), BL opaque white → `(255,255,255)`, BR premultiplied 50 % blue
   → `(32,64,224)` on the four half-blended samples. A Y flip would swap the black and white
   corners.
3. **null overlay** (`dx12SetHudOverlay(0,0,0)`) → all nine samples `(64,128,192)` and no composite
   recorded.
4. **null source** (`clearBackBuffer` with an overlay pushed) → all nine `(0,0,0)`: the oracle's black
   clear is not overlaid.
5. **destroyed GUI target** → the destroy clears the overlay; the world still presents.
6. **stale handle** → `dx12SetHudOverlay` on the destroyed texture neither throws nor composites;
   one `[dx12-hud] overlay disabled: … is stale …` line.
7. **wrong kind** → a buffer handle is rejected the same way (`… is a buffer, not a texture`).
8. **the shipped shape** → the surface is reconfigured to 1280×720, an 857×482 (`render_scale=67`)
   world is presented with a 1280×720 overlay → `(160,192,224)`, i.e. the exact geometry of the
   profile the game ships.

Measured (DLL 1,228,288 bytes sha256 `820189721c29ea7b`, AMD Radeon RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1`; SDR swapchain `fmt=28` and forced HDR10 `DX12_HDR=2`
`fmt=24` both **139/139**, `corruption=0 errors=0 warnings=0`):

```text
[hud] surface=0x100000001 format=28 (SDR)
[hud] 50% white over world readback TL=(160,192,224,255) C=(160,192,224,255) BR=(160,192,224,255)
[hud] quadrant overlay readback TL=(0,0,0,255) TR=(64,128,192,255) BL=(255,255,255,255) BR=(32,64,224,255) centre=(32,64,224,255)
[hud] null overlay readback TL=(64,128,192,255) C=(64,128,192,255) BR=(64,128,192,255)
[hud] null source + overlay: black clear kept (no composite)
[hud] destroyed GUI target readback C=(64,128,192,255)
[hud] fail-soft stale overlay handle: no exception, world presented
[hud] fail-soft wrong-kind overlay handle: no exception
[hud] render_scale=67 + 720p overlay readback TL=(160,192,224,255) C=(160,192,224,255) BR=(160,192,224,255)
[hud] diag: pipeline_lines=1 (expected 1, rt=R8G8B8A8_UNORM), composite_ok=3 (expected 3),
       overlay_set=5 (expected 5), overlay_disabled=2 (expected 2), overlay_cleared=2 (expected 2),
       composite_skipped=0 (expected 0)
[hud] diag pipeline: [dx12-hud] composite pipeline ok rt=R8G8B8A8_UNORM fmt=28 pso=0x… blend=premult-alpha
       src=ONE dst=INV_SRC_ALPHA srv_table=0 sampler=LinearClamp draw=3 vertices vs=752B ps=700B
       (HDR10: SDR-only fallback, no PQ until W5)
[hud] diag composite: [dx12-hud] composite ok #1: hud=640x480 backbuf=640x480 world=direct
       blend=premult-alpha path=scaled
[hud] diag disabled: [dx12-hud] overlay disabled: resource handle 0x0000000200000007 is stale: the
       object was destroyed and the slot reused (the frame presents the world image only; Java
       re-pushes the GUI target before the next blit)
[hud] diag cleared: [dx12-hud] overlay cleared: GUI target 0x0000000200000007 destroyed (Java
       re-pushes the new target before the next blit)
[hud] validation: layer=on corruption=0 errors=0 warnings=0 non-clear-value-warnings=0 clean=true
[hud] checks=139 failures=0
[hud] HARNESS OK
```

The HDR10 run repeats every flow with the R10G10B10A2 blend PSO and the same 8-bit-scaled readback
values (`[hud] surface=… format=24 (HDR10: composite uses the R10G10B10A2 blend PSO, SDR-only
fallback)`, `pipeline ok rt=R10G10B10A2_UNORM fmt=24 … blend=premult-alpha`), **139/139**,
`corruption=0 errors=0 warnings=0`. Diag lines from the SDR run show the per-change push contract
and the frame ordering (`[dx12-native] blitSurface: scaled blit` is recorded before the
`[dx12-hud] composite ok` line; the harness asserts that index order):

```text
[dx12-hud] overlay set tex=0x0000000200000004 size=640x480 (native GUI target)
[dx12-hud] composite ok #1: hud=640x480 backbuf=640x480 world=direct blend=premult-alpha path=scaled
[dx12-hud] overlay disabled (tex=0): post-upscale composite off
[dx12-hud] overlay set tex=0x0000000100000008 size=1280x720 (native GUI target)
[dx12-hud] composite ok #3: hud=1280x720 backbuf=1280x720 world=direct blend=premult-alpha path=scaled
```

GPU lease `608af609e6634d76b586a4434b5955e3` (`--owner w3-hud`, 2400 s) was released after the runs;
no Minecraft client was launched. The same DLL then passed the whole no-regression suite (§9).

## 7. Deviations from the frozen oracle

| # | Oracle | Rust W3 | Why |
|---|---|---|---|
| 1 | `dx12CreateDevice` returns `"ERROR: …"` on a failed device and Java keeps going | throws `IllegalStateException` (probe returned only on success) | a failed device cannot serve any later export; the adapter already catches `Throwable` and falls back to GL. A silently dead renderer is the worse outcome |
| 2 | handles are raw `Dx12Object*`; stale = arbitrary memory | `(generation, slot)` + kind check; stale/wrong-kind throw | `PORTING-MANIFEST-support.md` §3 requires `Handle<T>` + registry + generation |
| 3 | `createBuffer` stores `size` and derives stride from `Height == 1` at the FFX boundary | `BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE = 1, size)` | the JNI ABI has no stride field; stride 1 is at least *explicit*. W5 must add a stride-carrying path for FFX buffers (`CONTRACTS.md` §1) |
| 4 | SRV mip range is `max(0, baseMip)`/`max(1, mipLevels)`, out-of-chain accepted | the range is clamped into the chain, once-warned | the typed `SrvViewDescription` rejects out-of-range mips; the ABI boundary must not fail where C++ succeeded |
| 5 | SRV created in a CPU-only mirror heap **and** the shader-visible heap | shader-visible heap only for the Java-facing views; the fullscreen present draws create their SRV directly in a private shader-visible ring (`blit.rs`) instead of copying descriptors | the debug layer rejects `CopyDescriptorsSimple` whose source is a shader-visible heap ([ERROR 654](https://learn.microsoft.com/windows/win32/direct3d12/descriptors): such a heap is CPU write-only), so `push_descriptors`' texture path is not used by the blit; `CbvSrvUavHeap::create_with_cpu_mirror` remains the switch if the W2 push path is fixed |
| 6 | `destroyObject` enqueues a deferred delete keyed by the queue fence | same mechanism, in the bridge: the session owns a W2 `RetireQueue` over the registry entries and releases when `open_lists == 0` and `completed >= queue_fence_value`; an object destroyed while a list is open gets the oracle's sentinel and is back-filled at flush | `RESOURCES.md` §9; `Destroy` cannot throw, so a *stale* handle is still a warn-only no-op unlike the oracle's UB on a dangling pointer |
| 7 | `EnsureDevice` creates draw/RTV/DSV heaps too | creates the SRV/UAV + sampler heaps and the oracle's 622,592-slot draw ring; per-frame RTV/DSV heaps stay with their owners (`RESOURCES.md` §6) | the draw ring is needed by `dx12SetPipeline`/`dx12PushDescriptors`, so it moved into the session with the pipeline layer; the per-context/per-surface RTV/DSV heaps remain where their lifetime is |
| 8 | `mapBuffer(read=false, write=false)` maps and returns a pointer | `InvalidArgument` | the Java `MappedView` contract always sets one direction; a request with neither is a caller bug |
| 9 | `destroyObject(nullptr)`/`unmapBuffer(nullptr)` are silent | same (silent/warn), never throw | Java cleanup paths |
| 10 | `dx12RunDxrSmokeTest` runs the oracle's 64×64 DXR scene from a precompiled embedded DXIL blob and falls back to the blob when DXC is missing | runs a real 64×64 DXR scene whose library is compiled at runtime by DXC (`lib_6_3`) and reports `hit=2048 miss=2048`; a missing DXC is `DXR smoke: FAIL …`, with **no** embedded-DXIL fallback | the W4.0 smoke is `redstone-rt`'s first hardware path (`RT.md` §3/§5). The oracle's fallback existed to keep a shipped feature alive; this line's job is to prove the authored path ran. The ABI shape is unchanged: a bare string Java only logs (`Dx12Device.java:157`) |
| 11 | C++ globals are destroyed at DLL unload, so `destroyDevice` runs and the validation inventory is written | the `OnceLock` session is never dropped (Rust statics have no destructor on `FreeLibrary`/process exit) | there is no device-teardown export in ABI v1. A client debug-layer run therefore misses `[val-session] end (inventory written)` and gets the layer's process-exit live-object inventory instead (§5); add an explicit teardown export (or a JVM shutdown hook) when W6 owns the lifecycle. The **GPU probes** do not depend on an export: they call `Bridge::release_probe_gpu_state` through the `ProbeSession` guard (`crates/native/src/state.rs`), so every probe session ends with its inventory and the factory gate can treat an incomplete session as a real crash |
| 12 | `copyTextureToBuffer` compact per-row footprint (S5 residual: `RowPitch`/`Offset` not 256/512 aligned) | preserved bit-identically because the Java readback allocation is compact; the once-warned bridge line carries the numbers | the measured debug layer on this runtime does **not** flag the footprint, so the session stays clean; fixing it properly needs the padded readback contract on the Java side (`COMMAND.md` §5) |
| 13 | `dx12GetFenceValue`/`dx12WaitForFence` ignore `ctx` | both validate the encoder handle first, then use the device queue fence | the fence is device-global (the oracle's reason for ignoring `ctx`), but a stale/wrong-kind handle is a Java bug; failing fast is the registry contract and cannot change the waited value |
| 14 | `destroyCommandEncoder` only decrements the open-list count and flushes | `CommandContext::destroy` waits the context's last ticket, closes a stray list, then the bridge drains the session queue **only when the whole queue is idle**, else flushes | a one-shot encoder that submitted work would otherwise leave its post-submit deferred deletes pending until the next frame's submit (`queue_fence_value + 1`); draining on a provably idle queue is the oracle's `flushPendingDeletes(force=true)` precondition and what "teardown drains" means here |
| 15 | `dx12CreateSurface` prints the error and returns `nullptr` | logs the typed error and returns `0` | identical observable behaviour: `Dx12GpuSurface`'s constructor throws its own `IllegalStateException` on a zero handle (`jni_bridge_p5.cpp:47-58`) |
| 16 | `dx12GetActiveSurfaceHandle` returns the raw `Dx12Surface*` | returns the registry handle | the value is opaque to Java and only fed back into the bridge's own exports (`dx12ReadbackSurfacePixels`); a stale one fails fast instead of dangling |
| 17 | `readbackSurfacePixels` decodes HDR10 PQ→SDR (`hdrDecodeTexelToSdr8`) | 10-bit channels are scaled to 8-bit, **no PQ decode** | the diagnostic contract predates the PQ present and only needs "black vs not black"; the HDR10 present writes PQ (W5.8), and the ignored GPU probes decode the codes with a test-only SMPTE ST 2084 reference (`blit::pq`) instead of changing this export |
| 18 | a non-null blit is a fullscreen shader draw (bilinear/CAS + FSR/DLSS/XeSS), so a smaller source is upscaled | same-size/same-format source → `CopyTextureRegion` (the exact-size fast path), **unless HDR10 or CAS is active**, because the copy cannot apply the PQ transfer or the unsharp mask; any other size/format → the fullscreen sampling blit (§6.6) selecting the oracle PSO (`pso`/`psoSharpen`/`psoHdr`/`psoHdrSharpen`); the `hud_native` overlay is a blend-enabled PQ/SDR variant of that same draw (§6.7) | **W5.8 closed the CAS and HDR10 halves**: `dx12SetUpscaleParams` now drives the sharpen variant exactly where the oracle applies it (`upscale_mode=1 && sharpness>0`, never over an FSR4 output), and the HDR10 variants are measured (PQ codes, HUD composite, CAS A/B; `FFX.md` §8.8) |
| 19 | Java's `hdr=` mode reaches native through `dx12SetHdrConfig` before the first surface | **wired (W5.8)**: the push is resolved through `DX12_HDR`/`DX12_HDR_PAPER_WHITE`, stored on the bridge, applied to every live surface (their next configure re-decides the format), and `dx12CreateSurface` uses it (falling back to the env when Java never pushed) | the oracle stores the mode/paper white in globals and decides at swapchain creation (`hdrSetConfig`, `dx12_hdr.cpp:179-200`); the Rust bridge keeps the same lifetime and the same environment override |
| 20 | `createGraphicsPipeline` prints to stderr and returns `nullptr` for **every** failure, including a truncated packed buffer | a malformed descriptor throws `IllegalStateException` with the field name and byte offset; a `D3DCompile`/`CreateGraphicsPipelineState` failure logs and returns `0` | the Java packer is the only writer of the buffer, so a zero handle would hide a packing bug. A compile/PSO failure is *not* a packing bug: Java handles `0` as "pipeline skipped, non-fatal" (the 26.4 optional pipelines need that path) |
| 21 | a pipeline handle is a raw `Dx12Pipeline*`; `destroyPipeline` deletes it immediately | a generation-checked registry handle around `Arc<W2 GraphicsPipeline>`; destroy evicts the `CreateInfo` and defers the `Arc` release through the session retire queue while a list is open or the queue fence is behind | `PORTING-MANIFEST-support.md` §3 (generation-checked handles) plus the same no-release-under-in-flight-work rule the resources use; the oracle could only rely on Java's teardown ordering |
| 22 | `setPipeline` returns false for a null pipeline / closed list; a dangling pointer is UB | also returns false (never throws) for an unknown/stale/wrong-kind pipeline handle; the error names the actual kind | `Dx12RenderPassBackend.applyPipeline` is mid-frame when this runs: a `false` skips the pass (and tries the alternate PSO variant), while a throw would abort the frame |
| 23 | a reflected-only pipeline (undeclared SRV/UAV, the ERROR 690 case) builds the `withDepth` PSO, then returns an invalid handle under the skip policy | logs the SKIP-POLICY line and returns `0` **without** building a PSO | the PSO has no consumer (the frontend contract is `handle == 0 -> do not draw`); building it would leak it into the identity cache and could add the debug layer's WARNING 680 that the oracle's single-variant build avoided |
| 24 | out-of-range blend-factor / blend-op / compare-op ordinals silently map to defaults; unknown topology maps to a triangle list | every ordinal is range-checked and rejected with its field name, value and byte offset | the values come from Java enums; an out-of-range one is a packer/version bug, and a silent default is a visual bug with no trace |
| 25 | `beginRenderPass` applies its one rect to **both** the viewport and the scissor | the rect is translated by `render_area_for`: `(0,0,W,H)` = the full attachment → no render area (W2 always sets the full-attachment viewport), a smaller rect → the pass scissor, an out-of-bounds rect → full attachment + one debug line | 26.4's render-pass contract is viewport = full attachment, scissor = render area; `Dx12CommandEncoderBackend.createRenderPass` already passes the full attachment and re-applies the area through `dx12SetScissor` (the GuiItemAtlas 48 px bug). Clamping instead of failing matters because the export is `void`: Java cannot observe the failure |
| 26 | a failed `beginRenderPass`/`endRenderPass`/`clear*` printed to stderr and the frame continued | same: the failure is logged (`report`, never thrown) and the next draw returns `false`, which is what `Dx12RenderPassBackend` already throws on | a throw from a `void` export would abort the frame inside vanilla's render loop before the pass's own recovery path; the oracle's observable behaviour was "pass skipped, draws fail" |
| 27 | `setScissor` passed the GL-style rect through (`D3D12_RECT{x, y, x+w, y+h}`) | the rect is clamped like the D3D12 runtime (`max(0, x/y)`, extent recomputed) and an empty result is skipped with one warning | `ScissorRect` is `u32`-only and rejects zero extent; clamping reproduces the runtime's own clipping for negative/oversized rects, and the empty case cannot be expressed (§7.2 gap 8) |
| 28 | `setVertexBuffer` used Java's `stride` unless the pipeline override existed | the ABI's `stride` is logged only; W2 always derives it from the bound pipeline's input layout | the P25 contract (`PIPELINE.md` §3): Java's `getVertexSize()` was wrong, and W2 has no stride argument on purpose |
| 29 | a negative draw/count argument was cast to `UINT` and wrapped | rejected by field name (`vertexCount`/`indexCount`/`instanceCount`/`firstVertex`/`firstInstance`), the export returns `false` | the oracle's wrap produced a ~4-billion-instance draw (GPU hang); a named rejection is diagnosable and cannot hang the device |
| 30 | `dx12CreateQueryPool` required `ensureDevice()` + a real `CreateQueryHeap`; any failure returned `nullptr` and Java threw | a positive size always returns a registry handle: a real timestamp heap when the device can create one, otherwise the CPU tombstone (non-zero handle, writes counted, reads `0`). A non-positive size still throws | the oracle's zero-handle failure is exactly what crashed 26.4 `TimerQuery` during `Minecraft.<init>`; the fallback keeps the export non-fatal while the normal path remains a real GPU query heap |
| 31 | `dx12GetTimestampNow` ran a temporary heap + one-shot `EndQuery`/resolve and returned a real GPU tick | returns `0` (`getTimestampCalibrationOffset` then computes `gpuNanos = 0`) | a per-call temporary heap needs a W2 query API (§7.2 gap 11); the only consumer is the profiler calibration, and real ticks are available through the wired query-pool exports |
| 32 | the HUD overlay is a raw `Dx12Object*` in `gHudTex`; a resize that destroyed the GUI target left a dangling pointer, and `destroyObject` never touched it | `Session.hud` stores the **generation-checked registry handle**; `dx12SetHudOverlay` validates kind + generation at push (a bad push disables the overlay with one line), the blit re-validates at use (a handle that dies between the push and the blit is skipped, not dereferenced), and `dx12DestroyResource` clears the overlay when the destroyed texture is the pushed one | the raw pointer was the one place in the surface path where a Java lifetime bug became UB instead of a defined frame; Java re-pushes every frame, so clearing is always safe |
| 33 | the HUD draw runs inside the world blit's `RENDER_TARGET` bracket (one barrier pair for both draws) | the composite is a second `COMMON -> RENDER_TARGET -> COMMON` bracket recorded after the world blit returns | the world blit's recorder must stay fail-soft per draw (§6.6): keeping the bracket open across two independent, individually fallible recordings would leave the back buffer in `RENDER_TARGET` when the second one fails. `COMMON`/`PRESENT` are the same value and the transition preserves content, so the frame is identical; the cost is one extra barrier pair per frame with the overlay on |
| 34 | HDR10 uses `psoHdrHud`, which de-premultiplies, converts Rec.709 SDR → Rec.2020 PQ at the pushed paper white, then re-premultiplies (and `setBlitHdrParams` fills `b1`) | **delivered (W5.8)**: `BlitVariant::HudHdr` is the oracle body (`kHdrPrelude + kBlitHdrHudBody`) with the same `(ONE, INV_SRC_ALPHA)` blend and the same `b1` paper-white block the world present used; the SDR overlay stays byte-identical | the HDR10 world present (`psoHdr`/`psoHdrSharpen`) landed in the same wave, so the overlay and the world share one transfer function; the measured composite over PQ black is `[0.2346, 0.2864, 0.1740]` against the analytic `[0.2341, 0.2860, 0.1737]` (`FFX.md` §8.8) |
| 35 | the composite evidence line names the producer: `world=fsr4\|dlss\|xess\|direct` | `world=direct` plus `path=scaled\|copy` naming the present branch that wrote the back buffer and `pq=0/1` naming the overlay transfer, in the contract's field order (`hud=… backbuf=… world=… blend=premult-alpha`, `PORTING-MANIFEST-support.md` §5) | the contract's no-regression form (`[dx12-hud] composite ok hud=1280x720 backbuf=1280x720`) is preserved verbatim; the `pq=` field is additive and the FSR4 producer name is on the `[dx12-fsr]` lines |
| 36 | `dx12RtUpdateSection` created the section's vertex/index buffers **during** the upload (on a chunk-worker thread) | the upload decodes and stores CPU geometry only; `dx12RtBuildScene` creates the VB/IB and the BLAS on the render thread | one process-wide bridge mutex serializes uploads (the oracle had a per-scene mutex and device calls are thread-free). Moving allocation out of the lock's long tail keeps worker stalls short and every D3D12 call on the render thread; the observable contract (`true`/`false` + one WARN) is unchanged |
| 37 | `dx12RtUpdateSection` returned `false` when no device existed | the export lazily creates the session device like the other W3 resource exports | the bridge convention (`dx12CreateTexture` etc.) is create-or-reuse; Java calls `dx12CreateDevice` first, so this only matters for an out-of-order startup, where creating is better than silently dropping the world's first chunks |
| 38 | `dx12RtEnsurePipeline`/`dx12RtDispatch` were stubs; the mask mechanics were proven by the leased `redstone_rt::sun_mask` probe over a real built TLAS | **wired in W4.3**: the authored `rt_sun_cone_shadow.hlsl` from the shader catalog, the oracle's 4-parameter root signature, and the real 336-byte `ShaderPackUniforms` CBV over `AccelScene::active_tlas()` | the authored HLSL, define set and uniform prefix now exist, so the shipped shader runs behind the game's exact dispatch instead of a synthetic stand-in (`RT.md` §10–§11) |
| 39 | the oracle compiles the mask at runtime with `dxcompiler.dll` (and falls back to a hard-shadow DXIL blob) | the RT libraries are compiled **at build time** (`shaders/build.rs`, one artifact per define set); the runtime DXC compile remains for define sets the build did not ship (live `rt_sun_angle`/`rt_samples`) and there is **no** embedded-DXIL fallback | a missing `dxcompiler.dll` used to silently degrade to different shadows; a missing build-time DXC now only changes which of the two identical-text paths runs, and a compile failure is a WARN + skipped dispatch, never different geometry |
| 40 | `rtEnsurePipeline` retires the old state object for 8 frames after a live `rt_sun_angle`/`rt_samples` change | same: `MaskPipeline` rebuilds on a define-key change and keeps up to 8 old pipelines alive (`RETIRE_DEPTH`) | a `DispatchRays` from a previous frame may still reference the old state object; dropping it immediately is a use-after-free |
| 41 | `rtMaskStats` blocks on `deviceWaitIdle` even if a command list is open | returns `null` (with one WARN) while any session encoder has an open list | waiting on a list that is still being recorded would deadlock the render thread; Java logs "mask readback unavailable" and retries on a later status sample |
| 42 | `rtMaskStats` writes the PGM to the diag working directory | writes `rt-shadow-mask.pgm` + `rt-shadow-mask-<label>.pgm` under `DX12_WORKSPACE` (falling back to the log directory) and appends `| wrote …` to the summary | the same artifact location the harness reads, and the summary now names both files instead of only the canonical one |
| 43 | the C++ radiance pass uploads `LightData`/`LightGrid` every frame from the Java light list and rebuilds the camera-centred grid | the Rust pass owns **zeroed** 8 KiB/400 KiB light buffers and `PassParams.w = 0`; the buffers are bound as real SRVs because the shader reads `LightGrid[cell]` even with zero lights | `dx12RtxLights*` are still ABI stubs (W4.10); binding null descriptors would be undefined, and the block-light term is correctly absent while `lightCount = 0` |
| 44 | `rt_lighting=0` left `gLightingMode` at 0 and `rtDispatchRadiance` skipped | `dx12RtxLightingConfigure(mode)` is **wired** to a process latch that `rt::radiance::dispatch` checks first, producing `[rt-lighting] dispatch skipped #N: rt_lighting disabled (legacy mask mode)` and `false` | the Java driver pushes the mode before dispatching; the skip cadence is the oracle's `#1` then every 600 |
| 45 | the radiance/reflection descriptor rotation is keyed by the **TLAS slot** (4 sets) | keyed by the command context's **uniform/frame ring slot** (3 sets, `HEAP_SETS`) | the ring gives the same protection (a set is rewritten only after 3 frames) without exporting the scene's TLAS slot to the dispatch; the descriptor heaps are 18/15 slots instead of 24/20 |
| 46 | `rt_sun_cone_shadow.hlsl` uses `mul(InvViewProj, v)` while `rt_lighting.hlsl` uses `mul(v, InvViewProj)` (the transpose), and `rt_reflections.hlsl` uses the camera basis | ported **as-is**; the GPU probe supplies a matrix valid for each shader's own convention and documents the mismatch (`RT.md` §14.5) | the port must reproduce the oracle's arithmetic; if radiance's world reconstruction is proven wrong by an A/B, the HLSL and the C++ oracle change together |
| 47 | `rtRadianceStats`/`rtReflectionStats` each had their own readback (C++ shares one) | one crate-internal `rt::stats::{read_rows,band_stats}` serves both exports and `rtMaskStats` (`RT.md` §14.3) | W2 has no public texture-readback API; keeping one implementation means the pitch/half/band rules cannot drift between the three diagnostics |

The exception *class* matches (`java.lang.IllegalStateException`); only cases 1 (device failure)
and the handle-validation cases differ from "return 0 silently". Case 20 is the pipeline half of
that same policy: malformed data throws, environment failures keep the oracle's zero-handle path.

### 7.1 W2 surface gaps this wave had to work around

1. **No back-buffer-shaped clear/copy/draw API.** `CommandContext::clear_color` and
   `copy_texture_to_texture` take a `&Texture`; a swapchain back buffer is a bare
   `ID3D12Resource` with an RTV owned by `gpu::Surface`. The bridge therefore records the blit's
   barriers/clear/copy (and the scaled blit's `OMSetRenderTargets`/viewport/`DrawInstanced`;
   `blit.rs`) on the encoder's open list through the public `ForeignDispatch` guard
   (`surface_raw.rs`), which keeps the one-open-list invariant and invalidates the draw-state
   cache. Fix: W2 `clear_back_buffer`/`copy_to_back_buffer`/`draw_fullscreen_to_back_buffer` (or a
   `Texture::wrap_external`) so the state tracker can own the back buffer's `COMMON` restore too.
2. **Compact readback is not expressible legally.** `footprint::ReadbackPlan::plan` picks the
   per-row (spec-invalid) branch on `row_bytes % 256` alone, so a 256-aligned *staging* destination
   cannot select the legal single-copy branch — `CommandContext::copy_texture_to_buffer` has no
   padded-footprint form. The bridge keeps Java's compact layout (the only contract the ABI has)
   and logs the residual; on this runtime's debug layer the footprint is not flagged (§5), but a
   stricter validator could. Fix: padded readback allocation on the Java side, or a W2
   `copy_texture_to_buffer_padded`.
3. **Resolved (W5.8): the HDR config push/status ABI.** `dx12SetHdrConfig` resolves the Java push
   through `DX12_HDR`/`DX12_HDR_PAPER_WHITE`, stores it on the bridge and applies it to every live
   surface (the next configure re-decides the format); `dx12CreateSurface` reads it, falling back
   to the environment when Java never pushed (so an automation-only `DX12_HDR=2` run is unchanged).
   `dx12GetHdrStatus` returns a non-empty line in every state, including the **effective**
   `fmt=`/`hdr=` pair, so a forced mode on an SDR panel cannot be misread as active HDR10.
4. **Resolved for the bilinear present path and the `hud_native` composite (W3/W3.7): the
   fullscreen sampling draws.** W2 still has no back-buffer-shaped draw API (gap 1), so the bridge
   records both through `ForeignDispatch` (`blit.rs`); the pipeline/SRV/sampler are W2 objects, so
   nothing here duplicates the descriptor, root-signature or PSO layers, and the overlay is a second
   `CreateInfo`/PSO variant of the same recorder, not a second renderer. A render-resolution source
   (the shipped `render_scale=67` path) is upscaled and presented and the native-resolution GUI
   target is composited over it (§6.6/§6.7, SDR and HDR10 measured). **Closed since:** the FSR4
   handoff (W5.2, `FFX.md` §5.5), CAS sharpening (`dx12SetUpscaleParams` now selects the sharpen
   PSO, W5.8), the HDR10 SDR→PQ transfer for the world **and** the overlay (`psoHdr`,
   `psoHdrSharpen`, `psoHdrHud`; W5.8, `FFX.md` §8.8). **Still open:** DLSS/XeSS and the AMD-FG
   HUD routes (`uiResource` / present-callback HDR PQ, `amd_fg.cpp:761-802`), which need
   `redstone-passes`/W6.
5. **`cmd::Retired` is resource-shaped.** It only carries `Texture`/`Buffer` (its own copy-scratch
   use), so deferring a destroyed sampler/texture-view needed a bridge-owned
   `RetireQueue<DeferredObject>`; `RetireQueue<T>` is generic but one shared queue type would avoid
   the second instance.
6. **No "is the device idle" predicate.** The teardown drain condition
   (`open_lists == 0 && completed >= queue_fence_value`) is computed in the bridge from
   `CommandSync` + `Device::fence()`; a W2 helper would keep that invariant in one place.
7. **`Fence::wait` has no event-free timeout path.** A zero-timeout poll creates and closes a Win32
   event when the value is unreached; W2's own per-frame consumers of `awaitCompletion(0)` would
   pay that. The bridge avoids `Fence::wait` for `timeoutNs = 0` (above).
8. **Empty-submit fence value.** `CommandContext::submit` returns the current queue-fence value for
   a closed list, the oracle returns `max(qf, 1)`; the both-cases stall is identical because
   nothing signals, but the "fence token = qf + 1" protocol assumes a following submit.
9. **No public present-fence wait.** `Surface` waits its present fences only inside
   `configure`/`teardown`/`Drop`; the diagnostic readback of an already-presented buffer has no
   way to order against the display controller. The bridge samples the acquired buffer (the safe
   case) and otherwise mirrors the oracle's index fallback. Fix: expose
   `Surface::wait_present_fences`.

### 7.2 W2 pipeline gaps this wave had to work around (item 1 closed in W3.5)

1. **Resolved (W3.5): `CreateInfo` had no rasterizer state.** W2's `build_graphics_pipeline`
   hard-coded `FillMode = SOLID`, `CullMode = BACK`, `FrontCounterClockwise = TRUE`
   (`renderer/crates/gpu/src/pipeline.rs`), while the ABI descriptor carries `cullEnabled` and
   `polygonMode`; Java's P31 fix forces `cull = false` for every `flipY` GUI pipeline
   (`Dx12Device.buildNativeDesc:862-872`), so the hard-coded BACK cull dropped those draws
   (`§6.4`, measured before the fix). `GraphicsPipelineDesc` now carries
   `RasterizerState { fill, cull, front_counter_clockwise }` (oracle mappings
   `dx12_device.cpp:4570-4581`); the bridge maps `cullEnabled`/`polygonMode` through
   `CullMode::from_enabled`/`FillMode::from_ordinal` and passes it, and the state is part of the
   `CreateInfo` identity. The default is the previous solid/cull-back/CCW PSO, so existing callers
   are unchanged. Both halves were measured (§6.4 items 6/6b/6c): cull-off renders both windings,
   cull-on keeps the CCW front face and drops the back face, and wireframe paints edges only.
   Still open: nothing on the bridge side — `PIPELINE.md` §3.1 owns the contract.
2. **No "reflected-only" build policy.** The oracle builds only the `withDepth` PSO for a
   reflected-only pipeline and then returns an invalid handle (`finishGraphicsPipeline`); W2's
   `get_or_create` always builds both variants (unless there are no RTVs). The bridge therefore
   skips the build entirely for the 690 case (§7 #23). A build option (e.g.
   `GraphicsPipelineDesc::without_depth_variant(false)`) would let W2 express the oracle's policy
   without the bridge bypassing the cache.
3. **No-depth pipelines' `withDepth` variant uses `DSVFormat = UNKNOWN`.** The oracle's
   `withDepth` PSO always declares `D32_FLOAT` ("always created; DSV=D32_FLOAT", `dx12_device.cpp`
   header note), even when the pipeline has no depth state, so a runtime `hasDepth = true` bind on
   a no-depth pipeline still matches a D32 DSV. W2 derives the DSV format from the declared
   `DepthState` (`PIPELINE.md` §11), so a no-depth pipeline's two variants are both
   `DSVFormat = UNKNOWN` PSOs. No 26.4 caller reaches the difference —
   `Dx12RenderPassBackend.applyPipeline` only asks for `hasDepth = true` when
   `pipelineHasDepth` — but the oracle's fallback bind would. Fix: make the `withDepth` variant's
   DSV format explicit in `CreateInfo`, defaulting to the declared depth format or `D32_FLOAT`.
4. **`IdentityCache` eviction is descriptor-only.** `remove(&desc)` drops the cache's `Arc`, but a
   second live registry handle may still own the same pipeline. The bridge evicts on every destroy
   and keeps the other handle valid through its own `Arc`; a later create rebuilds a PSO that the
   still-live handle could have shared. Fix: a refcount-aware
   `PipelineCache::release(&Arc<GraphicsPipeline>)` (or a weak cache), so the last handle's release
   is what evicts.
5. **`DrawState::heaps_bound` is private.** The bridge binds the process-wide draw ring at encoder
   creation (`set_draw_heap`; `begin` binds it), which is the oracle's list-begin
   `SetDescriptorHeaps`. There is no bridge-side way to assert "our heap is bound" before a draw;
   `dx12PushDescriptors` re-binds through `ensure_draw_heap`, so it works, but a `set_pipeline`
   followed by a draw with no push in between has no such check. Fix: a public
   `CommandContext::bind_draw_heap()` / `draw_state().heaps_bound()`.
6. **Compile/reflect ownership.** `PIPELINE.md` §11 assigns D3DCompile and DXBC reflection to
   `redstone-shaders`, but that crate is catalog/embed/hash only and the ABI hands **HLSL source
   text** to the JNI export, so this wave compiles in-process through `windows`
   (`Win32_Graphics_Direct3D_Fxc` + `Win32_Graphics_Direct3D11`). When `redstone-shaders` grows a
   compiler, the bridge should call it so there is one compile path and one cache.
7. **`ExecuteIndirect` recording API — closed.** `CommandContext::draw_indexed_indirect`,
   `draw_indirect` and `draw_indexed_indirect_count` keep the draw state valid (they are ordinary
   context methods, not a `ForeignDispatch` raw-list escape), create nothing per call, and take the
   device-lifetime `CommandSignatures` (20/16-byte strides). The bridge wires all three exports, so
   the LOD/GPU-driven path no longer fails at `Dx12LodRenderer.quadMode`. The false paths (no list,
   no pass, wrong-kind/stale buffer, unaligned/oversized argument range) are typed errors returned
   as `false`, and the offscreen GPU test asserts each one.
8. **`ScissorRect` cannot express an empty scissor.** `ScissorRect::new` rejects a zero extent,
   while D3D12 treats an empty `D3D12_RECT` as "clip everything" — the oracle's behaviour for a
   degenerate GUI region. The bridge skips the call with one warning (`native.scissor.empty`) and
   keeps the previous scissor. Fix: an `Empty` variant (or `ScissorRect::empty()`), or a documented
   "empty = skip" contract at the W2 boundary.
9. **`set_vertex_buffer` has no stride argument.** That is deliberate (P25), but it also means the
   bridge cannot honour a Java stride for a pipeline whose W2 input layout lacks the slot: W2
   returns `NoPipeline` and the export returns `false`, where the oracle bound Java's view anyway.
   No 26.4 path hits it (a fullscreen-`SV_VertexID` pipeline never calls `setVertexBuffer`), but a
   pipeline with a vertex format on the Java side and no matching element on the W2 side would.
10. **`push_descriptors` requires the W2 binding order.** The ABI sends Java's binding list, which
    `Dx12CompiledRenderPipeline.buildBindings()` derives from the shader modules, while the packed
    descriptor's order comes from `Dx12CompiledShader.entries()`. The oracle had the same positional
    coupling (root parameter indexes and table slots), so they agree in practice, but W2 now fails
    loudly (`BindingCountMismatch`/`BindingClassMismatch`) instead of shifting a slot. Fix: a
    single binding-table source on the Java side.
11. **No query-heap type or `EndQuery`/`ResolveQueryData` recording API.** The bridge creates the
    `ID3D12QueryHeap` and readback buffer through `Device::raw_device()`, records `EndQuery` through
    the public `ForeignDispatch` list guard (invalidating the draw-state cache), and resolves through
    its own one-shot list (`query_raw.rs`). Fix: W2 `QueryHeap` + `CommandContext::end_query` /
    `resolve_query_data` (and `Device::timestamp_now()`), so the bridge needs no raw D3D12 and a
    timestamp write no longer invalidates the draw state.

## 8. Regeneration hazard

`renderer/tools/abi/gen_abi.py` regenerates `exports/w2.rs` … `exports/w6.rs` from
`abi_manifest.json`; running it without flags **replaces the W3-wired bodies with stubs**. The
wired semantics live in `state.rs`/`bridge.rs`/`graphics.rs`/`surface_raw.rs`/`blit.rs`/
`query_raw.rs`; after a regeneration, re-point the **73** export bodies in
§4.1/§4.2/§4.4/§4.5/§4.6/§4.7/§4.8/§11
(11 device/resource + 14 command + 9 surface + 2 blit/readback + 3 pipeline + 14 render-pass/draw +
6 timestamp/query + 1 HUD overlay + 7 FSR4/upscale + 3 capture aliases (§11) + 3 compute
(§4.8)) at
`crate::bridge::*` (the only changed lines are the function bodies/parameter names). `--check` and
`--verify-dll` are unaffected — they validate the symbol contract, which this wave does not change.

## 9. Verification (this task)

From the repo root unless noted. `cargo` commands run in `renderer/`.

```text
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
  cargo exit: 0; dx12_mc.dll 1228288 bytes sha256=820189721c29ea7b
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
cargo fmt --all -- --check                    # no diff
cargo test --workspace                        # all pass; 5 GPU/lease-gated tests ignored
                                              #   (+3 ignored doc-tests)
cargo test -p redstone-native                 # 47 passed (12 graphics::tests + 26 state::tests +
                                              #   2 bridge tests + 7 blit::tests; includes the
                                              #   render-pass decoding, the tombstone query-pool
                                              #   contract, the blit PSO/root-signature plan and the
                                              #   HUD overlay state + blend/PSO-identity contract)
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo check --workspace                       # clean
```

CPU test evidence (no device): `state::tests::*` cover the zero/null handle, stale handle after
destroy, slot reuse generation bump, double-take, unknown index, mip clamp boundaries, the oracle's
zero capability line, a fresh bridge reporting no session/encoder, the `should_defer_release`
predicate (open list **or** GPU behind the queue fence), `get_mut_and_ref` (one mutable + one shared
handle, reversed order, same-object rejection, stale rejection), the negative-argument errors, the
surface present-mode ordinals (`[0, 1, 2]` for the tearing tier), the 256-byte readback row pitch, the row-major 3×3
RGBA sample layout, the HDR10 10-bit channel scaling (no PQ decode), and the surface wrong-kind
lookup fallback, plus the pipeline error classifier (data error vs D3D12 failure). W3.4 adds the
render-pass decoding tests: `(0,0,W,H)` → no render area / a sub-rect → scissor / an out-of-bounds
rect → the full attachment, the D3D12-like scissor clamp (negative origin, oversized extent, empty
result), the empty clear region as the oracle's no-op, the push-descriptor ordinal table
(`0/1/3/4/7/2/5/6`, unknown rejected), the positive structure stride, and the negative draw counts.
W3.6 adds `a_tombstone_query_pool_is_generation_checked_and_no_op_safe` (a no-device pool returns a
non-zero handle, counts a write with `ctx = 0`, reads `0`, rejects size/index/range, and is stale
after destroy with a generation-bumped slot reuse) and
`a_device_free_query_pool_keeps_timestamp_now_as_the_documented_zero`.

`graphics::tests::*` (12 tests, no device and no compiler) cover the packed layout round trip
(colour/blend/depth/topology/cull/polygon/elements/semantics/bindings), the corrected stride from
the layout (`max(offset + element size)`), the `TEXCOORD0` → `(TEXCOORD, 0)` split, `-1` unused
colour slots and a missing depth state, the tolerated forward-compat tail, truncation errors that
name the field and its byte offset, negative/zero/oversized lengths, too many colour targets,
unknown topology/polygon/write-mask/blend/compare/MSAA-ish ordinals, unknown colour/vertex/depth
formats, invalid UTF-8 semantic names, duplicate and out-of-range shader registers, the W2
descriptor's reflected extra SRV/UAV registers (§5's 690 pair), and the compact evidence-line
summaries. W3.5 adds the rasterizer test: the parsed `cullEnabled`/`polygonMode` reach the W2
descriptor as `solid/none/ccw` (the GUI descriptor), `solid/back/ccw` and `wireframe/back/ccw`,
and a cull-off descriptor has a different identity digest from a cull-on one. `redstone-gpu`'s
`pipeline::tests` add the D3D12 mapping, the preserved solid/cull-back/CCW default, and the
rasterizer's presence in `CreateInfo` identity (`PIPELINE.md` §10).

W3 scaled blit adds `blit::tests::*` (4 tests, no device and no compiler): the two swapchain
formats map to GpuFormat 6 (SDR) and 48 (HDR10) and everything else is rejected; the captured
`CreateInfo` is one opaque colour target of the back-buffer format, no depth, triangle list, no
vertex elements, and a root-signature plan with `cbv=0`, `srv=[t0]`, one `LinearClamp` static
sampler and no UAV/root constants (the oracle's blit root signature); the SDR/HDR10 descriptors
have different `PipelineKey`s while sharing the HLSL; and the fullscreen VS is `SV_VertexID`-only
with the top-left UV (`1.0 - uv.y*2` in clip space, no `1.0 - IN.tc.y` in the PS).

W3.7 HUD composite adds `blit::tests::*` (3 more, no device and no compiler): the `Hud` variant is
one colour target of the back-buffer format with `blend = Some(PREMULTIPLIED_OVER)` whose ordinals
are exactly `ONE`(4)/`INV_SRC_ALPHA`(9)/`ADD`(0) for colour and alpha, the same `t0` + `LinearClamp`
root plan, no vertex input and cull off; the blend state separates the present and overlay
`PipelineKey`s (and the HDR10 overlay variant is a third identity); the overlay shares the SDR world
blit's VS/PS bytecode and root layout, while the HDR10 bodies carry exactly one PQ transfer and the
SDR bodies none (`blit::tests::the_hdr_variants_apply_exactly_one_transfer_and_one_gamma_decode`).
W5.8 adds the six-variant identity/root-plan table (`the_six_variants_have_distinct_create_info_
identities_and_root_plans`), the CAS body/parameter packing and the ST 2084 reference values.
`state::tests::*`
adds 3: the `HudOverlayState` set/clear/destroy transitions (including "destroying a different
texture must not clear the overlay"), the `composite ok #N` log filter (#1–#3 then every 600th) and
the once-per-distinct-reason skip/reject lines, and a push before `dx12CreateDevice` that is
ignored without creating a session. `cargo test -p redstone-native`: **47 passed**.

GPU evidence (all on the final W3.7 DLL 1,228,288 bytes sha256 `820189721c29ea7b`, AMD Radeon
RX 9070 XT, `DX12_DEBUG_LAYER=1`, `DX12_LOG_VERBOSE=1`, factory GPU lease
`608af609e6634d76b586a4434b5955e3` `--owner w3-hud`, released): `HudHarness` **139/139 in SDR**
(`fmt=28`) and **139/139 in HDR10** (`DX12_HDR=2`, `fmt=24`), validation
`corruption=0 errors=0 warnings=0` in both (§6.7); `BlitHarness` **83/83 in SDR** and **83/83 in
HDR10** (§6.6); W3.6 `QueryHarness` 25/25 (real heap, 100 MHz) and `QueryHarness tombstone` 13/13
with no device. No-regression on the same DLL: `JniHarness` 45/45, `AdapterHarness` 261/261,
`PipelineHarness` 47/47, `RenderPassHarness` 243/243, `SurfaceHarness` 51/51 (its frame 3 still
asserts the 320x240 → 640x480 upscale reads back `(200,0,0,255)`), each with a clean validation
window (`corruption=0 errors=0 warnings=0`); the create lines read `raster=solid/none/ccw` and
`raster=solid/back/ccw`. Earlier waves' leases (`36f0d9d8…`, `d21f6378…`, `47c2e45c…`,
`a7f2292b…`) were released then; no Minecraft client was launched. The debug layer's process-exit
live-object inventory (all `id=0`) is the known §7 #11 gap (no `destroyDevice` export), not a
leak: each harness's own validation window (device creation → teardown) is clean.

## 10. Next W3 steps

The render-pass / clear / draw block (§4.6) and the rasterizer state (§7.2 gap 1) are done. Next,
in dependency order:

1. **FSR/CAS present hooks + HDR10 transfer — delivered (W5.2 + W5.8).** The bilinear scaled blit
   (§6.6), the `hud_native` composite (§6.7), the FSR4 handoff (`FFX.md` §5.5), CAS sharpening and
   the HDR10 SDR→PQ transfer for the world **and** the overlay (`psoHdr`/`psoHdrSharpen`/
   `psoHdrHud`) are in place, so `render_scale != 100` + `hud_native=1` presents the upscaled world
   with the native-resolution GUI on top in SDR and HDR10. Still open: the DLSS/XeSS providers and
   the AMD-FG HUD routes under HDR (live FG attach is refused on HDR10, so the blit composites the
   PQ HUD; `FFX.md` §9.2).
2. **Indirect draws — delivered (now wired, §7.2 gap 7)**: `CommandContext::draw_indexed_indirect`/
   `draw_indirect`/`draw_indexed_indirect_count` and the two device-lifetime command signatures;
   `dx12DrawIndexedIndirect`/`dx12DrawIndirect`/`dx12DrawIndexedIndirectCount` are wired and the
   GPU offscreen test reads the drawn pixels back.
3. **Empty scissor (§7.2 gap 8)**: an `Empty` scissor the bridge can record instead of skipping.
4. **Raw handle accessors**: add `Device::raw_device_handle`/`Queue::raw_handle` (or re-export the
   `Interface` trait) to wire `dx12GetDeviceHandle`/`dx12GetQueueHandle` for W5 FFX.
5. **Stride path**: a stride-carrying buffer export or a contract record for FFX buffers before W5
   (`CONTRACTS.md` §1).
6. **Threading — W5.s**: the async submit/present worker calls the bridge from a second thread
   (`async_submit_frame`/`async_present_frame`/`async_close_stray_list`); the bridge mutex
   serializes it, the worker holds only generation-checked `u64` handles, and teardown quiesces the
   frame before destroying a context/surface (§19). `dx12MapBuffer`'s ByteBuffer still crosses
   threads by design and keeps the ABI's "valid until unmap" rule.
7. **Teardown**: ABI v1 has no "destroy device" export, so the process-wide session lives until
   process exit and its `Device::Drop` (InfoQueue callback unregister + validation-session end)
   never runs. W6 needs either a new export or a JVM shutdown hook to close the validation
   inventory deterministically on debug-layer runs.
8. **HDR push/status — closed (W5.8)**: `dx12SetHdrConfig`/`dx12GetHdrStatus` are wired to the W2
   `HdrConfig`; `dx12CreateSurface` applies Java's `hdr=` mode (with the environment as the
   no-push/automation override, §7.1 gap 3 and §7 #19).
9. **W2 query-heap API (§7.2 gap 11)**: a W2 `QueryHeap` + `CommandContext::end_query` /
   `resolve_query_data` replaces `query_raw.rs`'s raw D3D12 + `ForeignDispatch`, stops timestamp
   writes from invalidating the draw-state cache, and lets `dx12GetTimestampNow` return a real tick
   without a temporary heap per call.

## 11. W5.2 FSR4 capture + blit/present wiring (this task)

`redstone-native` now depends on `redstone-ffx` (path dependency, same workspace). The bridge owns
one `redstone_ffx::upscale::Fsr4Runtime` **outside** `Session`, so config/status work before
`dx12CreateDevice` and `dx12Fsr4IsActive` can never create a device. The full runtime contract,
loader search order and GPU evidence are in `renderer/docs/FFX.md`; this section is the JNI
surface record.

### 11.1 Wired exports

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12Fsr4IsAvailable` | `DlssFrameCapture` (`srRequested` probe), settings status | Loads the ffx-api loader + preloads the upscaler, queries `GetVersions`, and creates the 1920x1080 capability context; returns `true` only when a context exists. Every failure is `false` + one `[dx12-fsr] available=0 reason=…` line; never throws. Without a device it returns `false` and logs `reason=no D3D12 device` once without creating a session. |
| `dx12Fsr4IsActive` | `Dx12GpuSurface` (decides whether FSR owns the blit source) | `config.enabled && context.is_some()`; no probe, no device creation. A pushed config, a loaded DLL or a version list alone is never "active". |
| `dx12Fsr4SetConfig(enabled, quality)` | `Dx12Backend.pushFsr4Config()` at init/render-scale change | Java is authoritative in both directions; quality is clamped `0..=4` (`NativeAA..UltraPerformance`) and logged only on change. Sharpening stays off (no JNI field). |
| `dx12GetFsr4Status` | settings page (0 direct call sites today) | One-line status; non-null in every state: `not initialised` / `unavailable: <error>` / `ready provider='…' (id=0x…) … enabled=… active=… frames=…`. |
| `dx12Fsr4SetPresentInputs(depth, mv, width, height)` | `Dx12GpuSurface` when the capture handles change | Records the push in `Bridge::fsr4_present_inputs` (depth/MV handles, render size, push count); logs once when the inputs change. The depth is the **depth-only fallback** when no frame capture exists. |
| `dx12Fsr4Present(ctx, surface, color, depth, mv, renderW, renderH)` | `Dx12GpuSurface.present()` | The present **fallback**: Java skips it when the blit path owns FSR4, in which case it returns `false` with the oracle's one-shot "already upscaled by blit path this process" latch. For a no-blit frame it acquires the back buffer and runs capture → FSR4 → output copy with `compose_hud=false`; returns `true` only after the copy, never on failure. |
| `dx12SetUpscaleParams(mode, sharpness)` | `Dx12Backend.pushUpscaleParams()` | Records the mode and clamps sharpness to `0..=1`, logs once on change. **W5.8**: `mode=1 && sharpness>0` selects the CAS variant on the non-upscaler sampled present (SDR `psoSharpen`, HDR `psoHdrSharpen`); it also bypasses the exact-size copy so the mask runs at 1:1. An FSR4 output is never sharpened (the oracle's rule). FSR4's own `enableSharpening` stays `false` (no JNI field). |

The seven FSR4/upscale bodies live in `crates/native/src/exports/w5.rs` (six) and `w3.rs`
(`dx12SetUpscaleParams`)
and call `crate::state::*` / `crate::bridge::fsr4_status`. They are hand-wired after generation; see
§8 for the regeneration hazard.

The shared-capture aliases are wired in the same file:

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12DlssBeginFrame(active, notRendering)` | `DlssFrameCapture.beginFrame` every frame | Advances the capture frame id, clears this frame's validity and (state change) resets FSR4 history. Logs the first call and every `active` toggle (`[dx12-capture] begin active=…`) so a later no-`called` log proves Java-side early return. No device/session creation. |
| `dx12DlssCaptureFrame(ctx, surface, depthTex, data)` | `DlssFrameCapture.captureWorldDepth` | Reads the 98-float block, validates it, resolves the encoder/surface/depth textures, and records the 8×8 depth+MV compute pass on the open list through `ForeignDispatch` (rebind on drop). Reopens the shared list if `renderLevel` TAIL runs after the W2 submit; every early return logs frame/slot/reason once. The blit finds the result by **frame id, independent of command-ring slot** (a submit can rotate it). Returns `false` on every failure; never throws. |
| `dx12DlssReset()` | Java level/size/camera-jump reset | Clears capture prev-matrix state **and** the FSR4 reset latch. |

### 11.2 State honesty rules

* `active=1` requires a live FFX context; `available=1` requires the context too (the oracle's
  "device can create a context" semantics).
* `dx12Fsr4SetConfig` does not create a device and does not reset the context; it sets the reset
  latch so the next dispatch carries `reset=true`.
* The blit path is primary: it increments `Fsr4PathState::blit_successes` only after the output is
  in the back buffer, sets `last_dispatch_frame`, and composes the HUD afterwards. A second blit in
  the same frame cannot dispatch again.
* The present fallback returns `true` only after its output copy; a failure is a logged `false`,
  never a false "FSR-upscaled" signal. It is skipped once the blit latch is non-zero (the oracle's
  process-wide latch).
* `dx12SetUpscaleParams` records the push and selects the CAS variant where the oracle does
  (`upscale_mode=1 && sharpness>0`, never over an FSR4 output).
* `Bridge::default()` has no session; the unit test
  `state::tests::fsr4_without_a_device_is_inactive_and_never_creates_one` pins that all three
  availability/active answers stay false and no device is created.

### 11.3 Verification (recorded 2026-12-13)

```text
cargo test -p redstone-ffx --lib        # 24 passed
cargo test -p redstone-native           # 51 passed, 6 GPU-lease tests ignored
cargo test --workspace                  # all pass (FSR4 GPU probe ignored)
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo fmt --all -- --check              # clean
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
```

GPU probe (factory GPU lease `23a1735180eb416591b0d17bcd43b48f`, owner `w5-capture`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`, `DX12_FSR4_DLL_DIR` = the `DX12-26.4-factory` `dx12mod` dir):

```text
cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture   # 1 passed
[dx12-fsr] available upscaler versions (3): 4.1.2[id=0xf5a5ca1e01001002], 3.1.6[id=0xf5a5ca1e00c01006], 2.3.4[id=0xf5a5ca1e00803004]
[dx12-fsr] provider='4.1.2' id=0xf5a5ca1e01001002
[dx12-fsr] context created maxRender=1920x1080 maxUpscale=1920x1080 in 74.0 ms
[dx12-capture] MV compute pipeline ready: shader=mv_cs DXIL=5084 B rootSig=b0/t0/u0,u1 constants=52D groups=8x8 slots=3
[dx12-capture] synthetic frame ok: depth=REAL mv=REAL slot=0 render=857x482 out=1280x720 slot=0 frame=1
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 camera(near=0.050 far=1024.0 fov=70.00deg) provider='4.1.2' (1258.32 ms, frames=1)
[dx12-fsr] synthetic readback: coverage=100.0% center=[64, 128, 191, 64] corner=[64, 128, 191, 64] far=[64, 128, 191, 64] expected=[64, 128, 191] dSum=0 distinct=1 provider='4.1.2'
[dx12-fsr] device health: removed_reason=0x00000000 debug_layer=true dred=true
[dx12-fsr] validation: debug_layer=1 error_lines=0
[dx12-fsr] gpu probe PASS: 857x482->1280x720 provider='4.1.2'
```

The native blit path is also covered by an ignored `redstone-native` test with a hidden window and
a real swapchain:

```text
cargo test -p redstone-native the_native_blit_path_upscales_a_synthetic_frame -- --ignored --nocapture
[dx12-capture] begin active=true frame=1 notRendering=false
[dx12-capture] called frame=1 slot=0 ctx=0x… open=false
[dx12-capture] opened the closed shared list for capture (renderLevel TAIL ran after the render pass closed)
[dx12-capture] first frame ok: depth=REAL mv=REAL slot=1 stored=Some((1, 1)) out=1280x720
[dx12-capture] blit found the frame's capture in slot=1 (requested slot=2)
[dx12-fsr] output ring ready: 3x 1280x720 fmt=6 (allocated after device idle)
[dx12-fsr] dispatch ok: src=857x482 out=1280x720 quality=Quality(1) reset=1 ...
[dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=1 reset=1 (50.64 ms)
[dx12-fsr] native blit probe center=[64, 128, 191, 64] (3x3 RGBA)
validation: corruption=0 error=0 (warnings are process-exit live objects)
```

Release DLL: `renderer/out/dx12_mc.dll`, 2,066,944 bytes, sha256 `2b001d71bf19510c`.

Delivered and offscreen-verified: shared capture, the 3-slot output ring, exactly-one-per-frame
latch, `ForeignDispatch` rebind, back-buffer copy, and the validation-clean native blit path. Pending
the lead's in-game acceptance run: the same sequence inside Minecraft (in-world HUD/overlay, HDR,
resize/recreate). **Closed since (W5.8):** CAS sharpening, the HDR10 SDR→PQ transfer (world +
overlay), and the FSR4→HDR10 present (`FFX.md` §8.8). Still deferred: RR/NRC provider calls, the
motion policy, the present fallback's dedicated encoder and HUD composite, HDR10 FG, and the FG HUD
present callback (the live FG surface, interpolation and `PrepareV2` landed in W5.3b, §12.4). No
Minecraft client was launched in this task; no in-game `[dx12-fsr] blit-path dispatch ok` line is
claimed until the lead runs the factory client.

## 12. W5.3 Frame Generation JNI wiring (this task)

`redstone-native` owns one `redstone_ffx::framegen::FramegenRuntime` next to the FSR4 runtime,
outside `Session`: Java pushes `dx12SetAmdFgConfig` from `Dx12Backend`'s constructor **before** any
surface exists, and the bridge must not create a device for a config push. `Bridge::configure_surface`
now attaches the FFX-created ForHwnd FrameInterpolation swapchain to the surface (release the
surface-owned swapchain first; adopt on success; restore it on any failure), and
`Bridge::blit_surface` runs `PrepareV2` at every world-path tail and registers the present-callback
HUD once the route has armed (W5.3c). Once attached, `dx12AmdFgIsActive` answers `true` and the
status line says `interpolation=on`. The FFX runtime contract, the adoption/teardown hazards and
the live HUD callback are in `renderer/docs/FFX.md` §6.8, §6.9 and §8.3.

### 12.1 Wired exports

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12SetAmdFgConfig(enabled)` | `Dx12Backend.pushAmdFgConfig()` before surface creation | Stores the latch (`enabled || DX12_AMD_FG`). When a device already exists (e.g. a live settings change) it loads `amd_fidelityfx_framegeneration_dx12.dll` through the existing loader once and logs the effect + swapchain provider versions; before `dx12CreateDevice` it defers the probe. Turning it off destroys both FG contexts immediately, so the present path equals `amd_fg=0`. Never throws. |
| `dx12SetAmdFgInterpGatePx(px)` | `Dx12Backend.pushAmdFgConfig()` | Clamps `0..=512`, ignores negative/NaN, logs on change; `DX12_FG_INTERP_GATE_PX` still overrides at use. |
| `dx12AmdFgIsActive()` | `Dx12Backend` status getter | `effective_enabled() && swapchain.is_some() && context.is_some()`. A config push, a loaded DLL or a version list alone is never "active". |
| `dx12AmdFgReset()` | `Dx12Backend` / level reset | Sets the FG reset latch consumed by the next `PrepareV2`. |
| `dx12GetAmdFgStatus()` | settings status | `status_text() + " \| " + amd_fg_stats_line()` like the oracle's JNI; the line now also carries the present-callback HUD counters (`hudRoute`, `hudCbPresents/Copies/Draws`, `hudShadowCopies`, `hudFailures`, `hudMismatch`, `hudArmed`, `hudFailed`) and `uplift=presented/rendered`. Non-empty in every state: `not initialised` / `unavailable: <error>` / `provider loaded; no swapchain` / `FI swapchain attached; FG context not created` / `ready provider='4.0.2' (id=0x…) … rendered=… generated=… presented=rendered+generated … interpolation=on|off`. |
| `dx12SetFrameGenParams(mode, weight)` | `Dx12Backend.pushFrameGenConfig()` | Legacy CPU interpolation is explicitly **not** ported (`PORTING-MANIFEST-core.md` C14): the push is recorded, logged once (first change), and has no GPU effect. |
| `dx12DlssReset()` (extended) | `DlssFrameCapture` level/size reset | Now also resets the FG history, matching the oracle's shared reset role. |

### 12.2 State honesty rules

* `dx12AmdFgIsActive` is `false` with no session, no swapchain or no context; the unit tests
  `state::tests::amd_fg_without_a_swapchain_is_inactive_and_never_creates_a_device` and
  `…_gate_and_legacy_params_are_recorded_honestly` pin both.
* `dx12GetAmdFgStatus` may load the provider (once, with a device) but never creates a device,
  swapchain or context.
* `generated` counts successful interpolation dispatches from FFX's present thread and
  `presented = rendered + generated`; app-level `Present` calls are a separate `appPresents`
  counter and are never reported as presented frames. With no capture `generated` stays 0 and the
  status says `interpolation=off` for that frame.
* `DX12_AMD_FG` and `DX12_FG_INTERP_GATE_PX` keep the oracle's override order; the config latch is
  Java's `amd_fg`.
* `dx12SetAmdFgConfig(false)` while a live surface presents only flips the latch
  (`set_config_while_attached`): the next `prepare` configures generation off and the next surface
  reconfigure tears the FI pair down under device idle. Destroying it synchronously under an
  in-flight Present would leave the surface presenting through a released object.
* The HUD counters are truthful and per FG attach epoch: they reset when a live resize destroys
  and recreates the FI pair, and `hudRoute` is the **effective** route (`callback` only while the
  callback is armed and not failed). `hudCbPresents` counts callback invocations; FFX issues one
  per presented frame (rendered + generated), so a snapshot taken immediately after the last
  `Present` can be one frame (2 presented frames) short (`FramegenRuntime::drain_presents` makes
  the probe exact). `hudMismatch` is the compose self-test measurement at arm time, not an
  estimate. `hudFailures>0` or `hudFailed=1` means the blit resumed the HUD (permanent fallback).
* No export and no export signature changed in W5.3c: the HUD callback is internal to
  `redstone-native`; the DLL still exports 199 `Java_*` symbols.

### 12.3 Verification (recorded 2026-12-13)

```text
cargo test -p redstone-ffx --lib        # 41 passed (17 new: FG ABI layout, config/gate, HUD decision, reset ring, counters, callback pointers)
cargo test -p redstone-native           # 54 passed, 8 GPU-lease tests ignored (3 new FG tests)
cargo test --workspace                  # all pass (GPU probes ignored)
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo fmt --all -- --check              # clean
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
```

GPU probe (factory GPU lease `17cc39978daf4939aa01335fecc11fcf`, owner `w5-fg`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`):

```text
cargo test -p redstone-ffx --test framegen_gpu -- --ignored --nocapture   # 1 passed
[dx12-fg] available framegeneration versions (2): 4.0.2[id=0xf600000001000002], 3.1.6[id=0xf600000000c01006]
[dx12-fg] available framegen-swapchain versions (2): 4.0.0[id=0xf65cdd1201000000], 3.1.7[id=0xf65cdd1200c01007]
[dx12-fg] FI swapchain created in 39.7 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] context created in 320.9 ms: ctx=0x… display=1280x720 maxRender=857x482 flags=0x9
[dx12-fg] prepare #1 frameID=1 render=857x482 depth=REAL mv=REAL … reset=1 dt=16.7ms -> OK
[dx12-fg] interpolation dispatch #1 frameID=1 reset=1 -> OK
[dx12-fg] gpu probe stats: rendered=8 generated=8 presented=16 presents=8 prepareOk=8 prepareFail=0 active=1 interpolation=on
[dx12-fg] gpu probe device health: removed_reason=0x00000000 debug_layer=true dred=true
[dx12-fg] gpu probe validation: debug_layer=1 error_lines=0
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=28 + FG context + 8 PrepareV2 presents provider='4.0.2'
```

### 12.4 W5.3b live-surface probe (this task)

The native live gate (`state::tests::the_native_framegen_live_path_prepares_and_interpolates`,
factory GPU lease `14c91b777ff84b8bb8d8aa3c9a593448`, RX 9070 XT, debug layer + DRED) creates a
hidden window/device/surface, adopts the FFX FI swapchain at configure, runs eight
capture → FSR4 → `PrepareV2` → callback → `Present` frames, then a live resize to 1024x576 and one
more frame:

```text
[dx12-fg] surface released its created swapchain before the FFX ForHwnd create (one flip-model swapchain per HWND)
[dx12-fg] FI swapchain created in 39.6 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] surface adopted external FI swapchain: 1280x720 fmt=28 buffers=4 tier=AMD-FG-EXTERNAL
[dx12-fg] LIVE FG surface attached: 1280x720 fmt=28 buffers=4 hwnd=0x…
[dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=1 reset=1
[dx12-fg] prepare #1 frameID=1 render=857x482 depth=REAL mv=REAL … -> OK
[dx12-fg] interpolation dispatch #1 frameID=1 reset=1 -> OK
[dx12-fg] native live probe stats: rendered=9 generated=9 presented=18 appPresents=9 prepareOk=9 prepareFail=0 status='AMD FG: ready … display=1024x576 … interpolation=on'
[dx12-fg] live surface detached for reconfigure: surface-owned swapchain restored
[dx12-fg] FI swapchain created in 39.8 ms: ctx=0x… buffers=4 fmt=28 effect=FLIP_DISCARD
[dx12-fg] LIVE FG surface attached: 1024x576 fmt=28 buffers=4 hwnd=0x…
[dx12-fg] WaitForPresents dispatch ok (safe teardown point)
[dx12-fg] DestroyContext(FG) done
[dx12-fg] DestroyContext(swapchain) done; FI swapchain released
```

`1 passed`; validation `corruption=0 error=0`, `removed_reason=0`. The fallback half
(`the_surface_restores_its_own_swapchain_after_a_released_fi_attach`) releases the surface-owned
swapchain exactly as the attach does, restores it, and presents through the normal path → `1 passed`.
The two measured hazards are recorded in `FFX.md` §6.8: one flip-model swapchain per HWND (release
before the FFX create) and FFX's async compute queue needing the `WaitForPresents` drain before
context destroy.

### 12.5 W5.3c present-callback HUD (this task)

Factory GPU lease `cfa01b27e3384eed9d5fa65f75bb157f`, owner `w5-fg-hud`, RX 9070 XT,
`DX12_DEBUG_LAYER=1`, `DX12_DRED=1`. The same native live probe now pushes a synthetic 1280x720 GUI
target (50 % premultiplied green) and asserts the callback gate:

```text
cargo test -p redstone-native --lib the_native_framegen_live_path_prepares_and_interpolates -- --ignored --nocapture
[dx12-fg] HUD present callback ARMED by compose self-test: 16x16 copy+HUD draw, mismatch=0.00% (limit 0.01%)
[dx12-fg] HUD shadow ring ready: 1280x720 fmt=28 slots=4 (present-callback source)
[dx12-fg] native live probe HUD epoch-1: rendered=8 generated=8 presented=16 hudCbPresents=16 hudCbCopies=16 hudCbDraws=16 hudFailures=0 hudShadowCopies=8 hudMismatch=0.00%
[dx12-fg] native live probe HUD compose pixel: rgba=[0, 128, 127, 255] (expected ~[0,128,128,255])
[dx12-fg] native live probe stats: rendered=9 generated=9 presented=18 appPresents=9 prepareOk=9 prepareFail=0 hudRoute=callback hudCbPresents=2 hudCbCopies=2 hudCbDraws=2 hudShadowCopies=1 hudMismatch=0.00%
[dx12-fg] native live probe device health: removed_reason=0x00000000
```

`1 passed`; validation `corruption=0 error=0`; DRED `removed_reason=0`. The epoch-1 snapshot is
taken after `drain_presents`, so the equality is exact before the live resize; the resize's new
epoch is asserted for a consistent copy/draw/present triple (its counters start at zero by
design). HUD route A/B: `DX12_FG_HUD=blit|off|0` keeps the pre-interpolation HUD and registers no
callback; `DX12_FG_HUD=ui` degrades to the blit with one log line (the swapchain `uiResource`
registration is W5.4). The DLL remains 2,202,112 bytes, sha256 `4ef1332bd445e0cf…`, exports
`expected=199 actual=199 missing=0 extra=0`; the only new native module is
`crates/native/src/fg_hud.rs` and the new FFX field is `PrepareInputs::present_callback`.

An in-game 140 s soak is the lead's acceptance gate; the exact factory command, the stats-line
greps (`uplift=2.00x`, `prepareFail=0`, `hudCbCopies==hudCbDraws==hudCbPresents`, presented within
2, `hudMismatch=0.00%`, `hudFailures=0`) and the no-freeze/TDR checks are in `FFX.md` §10.

## 13. W5.4 Ray Regeneration JNI wiring (this task)

`Bridge` owns one `redstone_ffx::rayregen::RayRegenRuntime` next to the FSR4/FG runtimes, outside
`Session` for the same reason: `dx12RtDenoiseConfigure` is pushed from `Dx12Backend` before a device
exists, and `dx12RtDenoiseStatus` must answer without creating one.

| Export | Behaviour in this milestone |
|---|---|
| `dx12RtDenoiseConfigure(enabled, signal, penumbraTenths)` | Clamps exactly like the frozen host (signal 0/1/2, unknown → dominant-light; penumbra tenths → pixels), records the config, resets the temporal state on a change, and logs one `[rt-denoise] config …` line. Never touches a device or a context. |
| `dx12RtDenoiseStatus()` | The runtime's one-line status (`RayRegen: not initialized …` / `… unavailable: …` / `… ready …`). A fresh bridge never says "ready"; enabling the config alone cannot make it active. |
| `dx12RtDenoiseSmokeTest()` | Runs `rayregen::run_synthetic_probe` on the **existing** session device: real denoiser context, real textures, 8 exposed + 8 occluded dispatches through the SEH guard, R16F readback. The probe destroys its own context before returning (no false active state) and logs the PASS/WEAK summary. Without a session it returns `RayRegen smoke: not run (no D3D12 device; call dx12CreateDevice first)` — unlike the frozen host it does not create a device implicitly. |
| `dx12RtDenoiseDispatch`/`RadianceDispatch`/`RadianceStats` | Unchanged ABI v1 stubs (`false`/`null`): the live path needs the shared G-buffer guides and the prepare/resolve shaders (`FFX.md` §9.3). |

Signatures are unchanged; the built DLL still exports exactly the 199 `Java_*` names
(`expected=199 actual=199 missing=0 extra=0`). Evidence:

* `cargo test -p redstone-native --lib ray_regen_without` — `1 passed`: a fresh `Bridge` reports
  `not initialized`, the config push creates no device, and `dx12RtDenoiseSmokeTest` refuses
  honestly without a session.
* `cargo test -p redstone-native --lib ray_regen_smoke_test_runs -- --ignored --nocapture` —
  `1 passed` on the factory GPU: the bridge-visible smoke-test path creates a real session device,
  runs the synthetic probe, records the provider, destroys the context and leaves
  `rayregen.is_active() == false`.
* `cargo test -p redstone-ffx --test rayregen_gpu -- --ignored --nocapture` — `1 passed` under the
  `w5-rr` GPU lease with `DX12_DEBUG_LAYER=1`: denoiser provider `FSR Ray Regeneration - 1.2.1`
  (`id=0x7456000100402001`), context in ~37 ms, `litMean=1.0000` / `occludedMean=0.0000`,
  `nonFinite=0`, `deviceRemoved=0`, `validationErrors=0` (`FFX.md` §8.4).

Not exercised: the three exports through a real JVM (no client was launched in this task); the
state-layer functions they call are unit-tested and the probe function they call is GPU-verified.

## 14. W5.5/W5.7 Radiance Caching JNI wiring

`Bridge` owns one `redstone_ffx::radiance_cache::NrcRuntime` next to the FSR4/FG/RR runtimes,
outside `Session` for the same reason: `dx12NrcConfigure` is pushed from `Dx12RtShadowDriver` when
the NRC stage activates, and `dx12NrcStatus` must answer without creating a device. Unlike the
config push, `dx12NrcPrewarm`/`dx12NrcEnsure` need the session device and refuse without it.

| Export | Behaviour in this milestone |
|---|---|
| `dx12NrcConfigure(22 args)` | Maps the Java argument order into `NrcConfig` (`enabled`, resDiv, train samples/every, holdout, debugView, gain, albedo, roughness, learning rate/half-life/floor, bbox snap, reset thresholds/cooldown, giFraction, mask depth/normal, display gamma, albedo prior), clamps exactly like `nrcGiConfigure`, and logs one `[dx12-nrc-gi] config …` line on a change. No device, no context, no GPU work. |
| `dx12NrcPrewarm(width, height)` | Loads the signed provider+loader, plans capacity (`5/2` grid headroom + holdout + train, rounded to 128) and starts the context create on a named worker thread. Returns `true` = **started**, never "ready". Without a session device it logs once and returns `false`. |
| `dx12NrcEnsure(width, height)` | Polls the worker; `false` while it compiles; once the context exists it checks the render size against the create-time capacity, allocates the five provider buffers and binds the 44/12/4 `BufferContract`, then `true`. A typed failure is logged once and returns `false` (Java retries and eventually latches the stage off). |
| `dx12NrcStatus()` | Polls a finished worker, then the runtime's one-line status. States: `not initialized`, `unavailable: …`, `context create failed: …`, `context compiling on a worker thread (… s elapsed …)`, `context ready, buffers pending`, and `provider/context/contract ready … \| live A-D frame path ready` or, once frames ran, `\| live frames=N counters=… canary=0x… relL1=… kAmb=… kSun=… ratio=…`. A fresh bridge never says ready. |
| `dx12NrcShutdown()` | Waits for device idle (bounded 30 s), destroys the context, drops the provider buffers and every live size state, keeps the signed DLL loaded (`PORTING-MANIFEST-ffx.md` §8). Clears the frame log latch so a fresh enable logs again. |
| `dx12NrcFrame(ctx, depthView, predTex, giTex, sceneColor, camera[86], w, h)` | Resolves the depth view to its backing texture and the three texture handles through the object table, reads the chunk TLAS VA + bounds from `Session.rt`, parses the shared 86-float camera block (negating `lightDirection` for `SunDir`), and records the frozen chain on the encoder's open list: `clear → emit → trace → provider inference(+training) → UAV barrier → rebind → metric → copy predictions → calib → modulate`. Requires `dx12NrcEnsure` to have returned true (no worker wait); returns `false` on a missing TLAS/texture/format, an artifact-less build, or a provider fault (Java then latches NRC off). |
| `dx12NrcDiag()` / `dx12NrcIndirectGain()` | The frozen 33-float array when a polled readback is ready (counters, canary, held-out/training error, rolling, drift, then the Stage-D2 ratio/kAmb/kSun/region means); `null` before the first readback (Java handles it). `IndirectGain` returns the user gain (the Stage-D2 terms already bake it in). |

Evidence (GPU leases `bc79ad83…` for W5.5, `a2c5bc30a5864ac0bed48d21be4c1485` for W5.7; RX 9070 XT,
debug layer on):

* `cargo test -p redstone-native --lib nrc_without_a_device_is_not_ready_and_never_creates_one` —
  `1 passed`: a fresh bridge reports `not initialized`, the config push creates no device, prewarm
  and ensure refuse without a session, and the deferred frame path returns `false`.
* `cargo test -p redstone-native --lib nrc_prewarm_ensure_bind_contract_and_shutdown -- --ignored
  --nocapture` — `1 passed` on the factory GPU: real session device, worker create in 17.7 s on the
  first (cold-shader-cache) run (the same worker takes ~67 ms with the driver cache warm),
  capacity `146,304/2,048` for `640x360`, five `[dx12-nrc] nrc: buffer … -> OK` lines, status
  `provider/context/contract ready … live A-D frame path ready`, then a clean destroy and
  `not ready` status. (This synthetic session has no TLAS, so `nrc_frame` refuses honestly there;
  the live probe below is the frame-path gate.)
* `cargo test -p redstone-ffx --test radiance_cache_gpu -- --ignored --nocapture` — `1 passed`:
  provider `0.9.0` (`id=0xaad1a2ce00009000`), context `flags=0x0`, 49,152/49,152 output words
  (old stride-1 law 4,098), deterministic, guard clean, finite, counters `[16384,0]`,
  `deviceRemoved=0`, `validationErrors=0` (`FFX.md` §8.5).
* `cargo test -p redstone-ffx --test radiance_cache_live_gpu -- --ignored --nocapture` — `1 passed`
  (W5.7): three live frames on a synthetic one-triangle TLAS with the seven build-time kernels;
  `counters=16704/2048` (14,400 grid + 256 hold-out + 2,048 training), `canary=0x00C0FFEE`,
  `gridEcho=14400`, prediction `maxRGB=0.03998`, composite `maxRGB=0.03323`, 0 non-finite,
  `deviceRemoved=0`, `validationErrors=0` (`FFX.md` §8.7).

Not exercised: the exports through a real JVM (no client was launched in this task); the state-layer
functions they call are unit-tested, the provider/contract path is GPU-verified, and the live A–D
chain is GPU-verified on a synthetic TLAS. The in-world `rt_nrc=1` acceptance command is
`FFX.md` §12.

## 15. W5.6 live Ray Regeneration JNI wiring (this task)

`Bridge::rt_denoise_dispatch` and `rt_denoise_radiance_dispatch` read the 86-float camera block,
resolve the caller's visibility/output (and the radiance/reference pair) through the handle table,
and call `redstone_ffx::rayregen::RayRegenRuntime::dispatch_live` on the encoder's open list. The
route is automatic:

| Condition | Route | Prepare / denoiser / resolve |
|---|---|---|
| `session.gbuffer.ready()` and every guide texture is at the render size | `direct-diffuse` | `rr_gbuffer_prepare` → `FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE` → `rr_gbuffer_resolve` |
| same, plus both RTGI radiance/reference handles | `radiance` | same with `dot(albedo, reference)` in the resolve |
| no ready G-buffer, but the FSR4 capture has depth+MV for this frame | `legacy` | `rr_prepare` → the configured standalone signal → the denoiser writes the caller's R16F output directly |
| neither | `false` | raw composite stays in use; one throttled `[rt-denoise] live dispatch failed #N` line |

The bridge records exactly one dispatch per Java call (the driver calls one of the two per frame).
It uses the encoder's `CommandContext` state tracker for every transition, records the three passes
on the open list, and wraps only the FFX call in `ForeignDispatch` so the provider's root
signature/descriptor heap are rebound on drop. A `ContextRecreateRequired` (a route switch changed
the denoiser's signal set) waits for the GPU, destroys the context, and returns `false` for that one
frame; the next frame creates the context for the new signal set. `dx12RtDenoiseRadianceStats` maps
to a blocking readback of the last direct-diffuse radiance ring and returns the C++
`rt-radiance slot=… meanRaw=… ratio(means)=… coverage=…` line.

Evidence (GPU lease `6b258bf8c41946fc8088740de652bb32`, RX 9070 XT, debug layer + DRED):

```text
cargo test -p redstone-native --lib ray_regen_live_bridge -- --ignored --nocapture
rr status: RayRegen: ready | signal=direct-diffuse maxRender=64x64 provider='FSR Ray Regeneration - 1.2.1' enabled=1 active=1 dispatches=4
rr radiance: rt-radiance slot=0 64x64 meanRaw=1.5000 meanDen=1.5000 maxRaw=1.500 maxDen=1.500 | ratio(means)=1.000 mean(den/raw)=1.000 within5%=100.0% coverage=100.0% -> denoiser preserves radiance scale
1 passed
```

The four-frame test clears a synthetic G-buffer/mask, aims the sun straight down (so the all-sky
guide normal `(0,1,0)` has N.L = 1), records three direct-diffuse frames and one radiance-mode frame
through the other JNI entry point, and asserts the dispatches record and the radiance readback
reports coverage. The offscreen shader-level probe is `renderer/docs/FFX.md` §8.6. The JNI
signatures are unchanged and the DLL still exports 199 `Java_*` names. Not exercised: the exports
through a real JVM and the in-game `resolved/raw` gate; the lead's factory client command is in
`FFX.md` §8.6.

## 16. W5.8 HDR10 PQ + CAS present (this task)

### 16.1 Exports

| Export | Java caller | Behaviour |
|---|---|---|
| `dx12SetHdrConfig(mode, paperWhiteNits)` | `Dx12Backend.pushHdrConfig()` before the first surface | Resolves `mode`/nits through `DX12_HDR`/`DX12_HDR_PAPER_WHITE` (env wins, like `hdrSetConfig`), logs the oracle's `[dx12-hdr] config:` line, stores the config on the bridge and applies it to every live `Surface` (their next configure re-decides and recreates the swapchain if the format changed). Never creates a device or a surface. |
| `dx12GetHdrStatus()` | settings/status page | One line, non-empty in every state: `HDR: off (hdr=0)` when mode 0, otherwise mode + `ACTIVE`/`display is in SDR mode` + panel peak/min + colour-space name + paper white + the **effective** `fmt=`/`hdr=` pair. The display probe runs on this user-triggered call (`IDXGIOutput6`), never per frame. |
| `dx12SetUpscaleParams(mode, sharpness)` | `Dx12Backend.pushUpscaleParams()` | Unchanged storage + clamp; `mode=1 && sharpness>0` now selects `psoSharpen` (SDR) / `psoHdrSharpen` (HDR) on the sampled world present and bypasses the exact-size copy (so CAS also runs at 1:1, as in the oracle). One `[dx12-blit] upscale params:` line on change; one `[dx12-blit] present mode:` line when the resulting present mode changes. |

### 16.2 Present selection

`blit_surface` computes `hdr = surface.is_hdr()` (the surface's **effective** format, not the config),
`paperWhite = surface.hdr_config().paper_white_nits`, and `sharpen = sharpen_requested(upscale)`:

| Condition | Variant |
|---|---|
| SDR, no CAS, any size | `pso` (bilinear; the byte-identical W3 path) |
| SDR, CAS | `psoSharpen` |
| HDR10, no CAS | `psoHdr` |
| HDR10, CAS | `psoHdrSharpen` |
| overlay, SDR | `psoHud` |
| overlay, HDR10 | `psoHdrHud` |

The FSR4 blit path always selects the non-sharpen variant (`psoHdr` under HDR) and forces the sampled
draw over the output copy when HDR is active: an FSR4 output is display-resolution and must not be
sharpened twice, and an exact-size copy cannot apply the PQ transfer.

`b1` carries the paper white, `displayPeakNits = 0` (the native layer has no display-peak accessor
and the shipped shader ignores it) and `hdrEnabled = 1`; `b0` carries the sharpness and the **source**
texel size, exactly the oracle's root-constant payloads bound as root CBVs.

### 16.3 Validation hazard found and fixed

The W3 blit bound its source SRV with `push_descriptors`, which copies with
`CopyDescriptorsSimple` out of the session's shader-visible SRV heap. The debug layer flags that as
**ERROR 654** ("SrcDescriptorRangeStart points to a descriptor heap type that is CPU write only"):
a shader-visible heap is CPU write-only, so it cannot be a copy source. The blit now owns a
private 6-slot shader-visible ring (3 command-ring slots × world/HUD) and writes the SRV with
`CreateShaderResourceView` (the oracle's `blitBindRawTextureSRV` shape), so the draw is
validation-clean. The world and HUD draws **must not share** a ring slot: sharing one let the HUD's
descriptor overwrite the world draw's before the list executed (caught by the HDR10 HUD probe, which
then read the GUI texture as the world).

### 16.3b W5.8b: the forced-HDR 538/527 gate

The isolated forced-HDR run that reported 538/527 (23:02) **failed DX12 backend creation**
(`buffer copy readback mismatch at 1` in the command-layer self-test, the known compact-readback S5
residual) and `latest.log` says `Using graphics backend OpenGL`. That run never rendered a DX12
frame; its validation sink (pid 15976) contains commands from the partially initialised native
session, not the PQ present.

The **valid** forced-HDR DX12 run (23:01, pid 5176) has **538 = 0**. Its 527s are on **named** world
targets (`dx12-tex#14` 857x482 fmt=51 depth, `dx12-tex#15` 857x482 fmt=6 colour) and are the
capture/blit state bug fixed here: the FSR4 capture (`capture.rs`) hard-coded `COMMON ->
NON_PIXEL` on the game depth and `fsr4_blit_path` the same on the game colour, while the frontend
world pass is still open (the Java capture hook runs at `renderLevel` TAIL) and the attachments are
`DEPTH_WRITE`/`RENDER_TARGET`. The pass's own restore then saw `COMMON` — the symmetric 527 pair.

**Real call order (verified in the Java sources).** `Dx12Device.createCommandEncoder()` returns one
cached `sharedCommandEncoder` and sets `Dx12Device.sharedEncoder` to it; that is the encoder
`RenderSystem.getDevice().createCommandEncoder()` hands to vanilla. So the frontend world pass, the
capture, the mod's own passes and the blit all record on the **same** `ctx`. The sequence is:
`Dx12CommandEncoderBackend.createRenderPass` → `dx12BeginRenderPass(ctx, [#15], depth #14)` (world
pass open; tracker #15 `RENDER_TARGET`, #14 `DEPTH_WRITE`) → mixin at `LevelRenderer.render` AFTER:
`DlssFrameCapture.captureWorldDepth()` → `Dx12Device.sharedEncoder()` → `dx12DlssCaptureFrame(ctx,
surface, #14, data)`; then `Dx12LodRenderer.renderFrame()`, `Dx12RtShadowDriver.renderFrame()`
(composite pass on #15), `Dx12ShaderPackRenderer.renderFrame()` — each with its own
`dx12BeginRenderPass`/`dx12EndRenderPass` on the same ctx → `submitRenderPass` →
`dx12EndRenderPass` → `blitFromTexture` → `dx12BlitSurface` → `fsr4_blit_path` → `dx12Submit`.

**Rule.** The capture and the blit transition the game colour/depth through the caller's
`CommandContext::transition_texture`, never a raw barrier. On one context every recorded transition
goes through that tracker, so its `Before` is exactly the state the debug layer sees; the tracker
also keeps #14/#15 at `DEPTH_WRITE`/`RENDER_TARGET` across the mod passes' own begin/end pairs
(which is why a "last pass I saw" map failed — the LOD/RT/shader-pack passes overwrite it and their
end clears it while the world pass is still open). `capture()`/`capture_depth_only()` only own the
depth transition when called with `Some(state)` (crate-level GPU probes); native passes `None` and
records `ShaderRead` -> capture -> `COMMON` through the tracker.

Probe: `state::tests::a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean`
covers same-encoder, same-encoder **with an inner pass on another encoder/target** (the clobbering
case), and cross-encoder, with the real game depth (fmt=51) and colour (fmt=6): every ordering
reports `error_lines=0`.

### 16.3c W5.8c: the last 14 SDR 527s — RR radiance diagnostics

After 16.3b, a valid all-on SDR run had 14 ERROR 527s left, all on `dx12-tex#4030..#4033 857x482
fmt=43 usage=0x20` (ring 0/1): `Before COMMON|PRESENT` vs a preceding
`NON_PIXEL|PIXEL_SHADER_RESOURCE`. Resource/owner: `redstone-ffx::rayregen::GbufSlot::create`
(live G-buffer route) makes **two RGBA16F UAV-only textures per slot** (`signal_rad`,
`denoised_rad`, the four consecutive `fmt=43 usage=0x20` names). Barrier:
`RayRegenRuntime::readback_radiance_stats` → `read_rgba16_pair`, a **private diagnostic command
list** that hard-coded `COMMON -> COPY_SOURCE` and restored `COPY_SOURCE ->
SHADER_RESOURCE`. The live W2 tracker (restored to `COMMON` by the game list's end-of-list restore)
never saw that `SHADER_RESOURCE`, so the **second** and later polls mismatched (2 errors per poll).

Fix: restore to `COMMON` (the tracker's between-frame state) instead of `SHADER_RESOURCE`. The
diagnostic list is not part of the game context, so "through the tracker" means leaving the resource
in the state the tracker holds, not recording the transition in it. The live probe now polls twice;
before the fix it reported `dx12-tex#12/#13 640x360 fmt=43 usage=0x20` 527s and `validationErrors`
> 0, after it `validationErrors=0` / `[val-totals] final total=0` with identical radiance numbers.

### 16.3d W5.8d: HDR10 Frame Generation

The FI swapchain is created by FFX (`ForHwnd`) and is **not** tagged with a colour space; a 10-bit
back buffer without PQ is presentable but visibly dark. `framegen::apply_pq_color_space` now runs
right after the create and **before** `ensure_context`/the first present:
`CheckColorSpaceSupport(RGB_FULL_G2084_NONE_P2020)` must report `PRESENT`, then `SetColorSpace1(12)`.
Failure destroys the swapchain context and latches `hdr_rejected`
(`amdFgHdrUnsupported`); `framegen_attach` falls back to the surface-owned HDR10 swapchain. SDR never
sets a colour space, so the SDR path is unchanged.

The present callback now has a PQ variant: `ensure_framegen_hud` builds
`BlitVariant::HudHdr` (`psoHdrHud` math, premultiplied `(ONE, INV_SRC_ALPHA)` blend) for an HDR10
back buffer and `FgHudState::new(..., pq=true, paper_white)` binds its own 16-byte `b1` upload block
as a root CBV (the SDR plan declares no CBV and keeps the SRV table at root 0 byte-identically). The
arming self-test uses `R10G10B10A2` world/output scratch, clears the world to the PQ code of blue
and compares `pq(green)·0.5 + pq(blue)·0.5` in 10-bit codes (tolerance 6/1023), so a PQ HUD that
silently writes SDR values fails the arm (0.01 % budget). Evidence on the RX 9070 XT:

```text
[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 (colourSpace=12, frame generation HDR ready, peak=1000 nits)
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=24 + FG context + 8 PrepareV2 presents provider='4.0.2'
[dx12-fg] HUD present callback ARMED by compose self-test: 16x16 copy+HUD draw, mismatch=0.00% pq=1 paperWhite=203 nits
[dx12-fg] PQ HUD probe: mismatchPpm=0 copies=3 draws=3 presents=3 shadowCopies=1 armed=1
[dx12-blit] PQ HUD validation: debug_layer=1 error_lines=0
[dx12-fg] gpu probe PASS: ForHwnd FI swapchain 1280x720 fmt=28 + FG context + 8 PrepareV2 presents provider='4.0.2'
```

`hdr_max_nits` (the PQ peak for `minMaxLuminance[1]`) is `max(paperWhite, 1000)`: `gpu::Surface`
does not expose the probed panel peak (`HdrOutput.max_luminance`), so a >1000-nit display would need
it threaded into `SwapChainRequest`. This is the one open colour-accuracy risk; the colour space and
the HUD transfer are proven.

### 16.4 Evidence

GPU probes (factory GPU lease, RX 9070 XT, `DX12_DEBUG_LAYER=1`, `DX12_DRED=1`); full log lines in
`FFX.md` §8.8:

```text
cargo test -p redstone-native --lib the_hdr10_present_writes_the_pq_curve_and_cas_energy -- --ignored
  PQ curve codes [0.0, 0.30303, 0.42815, 0.51320, 0.58065] for SDR [0, .25, .5, .75, 1];
  HDR CAS energy 22.49 -> 41.22 (1.833x); HUD composite [0.2346, 0.2864, 0.1740];
  validation error/corruption 0; removed_reason=0
cargo test -p redstone-native --lib cas_sharpening_increases_high_frequency_energy_on_the_sdr_present -- --ignored
  edge energy 53.29 -> 91.30 (1.713x); validation error/corruption 0; removed_reason=0
cargo test -p redstone-native --lib the_fsr4_world_output_is_pq_encoded_on_the_hdr10_swapchain -- --ignored
  provider SDR [64,128,191] -> PQ [0.37830, 0.42424, 0.50635] (expected [0.37844, 0.42431, 0.50681]);
  validation error/corruption 0; removed_reason=0
cargo test -p redstone-native --lib a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean -- --ignored
  world pass/capture/blit (same-encoder, inner-pass-on-top, cross-encoder): validation error_lines=0
cargo test -p redstone-native --lib the_forced_hdr_null_source_clear_and_present_is_validation_clean -- --ignored
  forced-HDR null-source clear/present: validation error_lines=0
```

`cargo test -p redstone-native --lib`: 65 passed, 17 GPU-ignored (the probes above plus the
pre-existing ones). The JNI signatures are unchanged; the release DLL exports **199** `Java_*` names
(`gen_abi.py --verify-dll`: expected=199 actual=199 missing=0 extra=0).

### 16.5 Validation debt that is not present-path (unchanged by W5.8/W5.8b)

A *valid* forced-HDR DX12 client run still shows, in `dll-diag-validation.log`:

| ID | Severity | Source | Owner |
|---|---|---|---|
| 654 | ERROR | `redstone-gpu::CommandContext::push_descriptors` copies a texture SRV from the session's **shader-visible** heap (CPU write-only → invalid copy source). Fires once per textured game draw, so thousands per session. The blit no longer uses that path (its own SRV ring), but the game/shader-pack chain does. | `redstone-gpu`: create the session heap with `CbvSrvUavHeap::create_with_cpu_mirror` and copy from the mirror |
| 820 | WARNING | W2 render-pass clears pass values that differ from the texture's creation-time `ClearHint` (derived from `(flags, format)` = zero for RTs; the game clears the world target with its sky colour). Present in SDR runs too (226 in the 14:50 SDR baseline). | Java clear value into `CreateCommittedResource` (Java/gpu) |

The isolated run the gate was based on (pid 15976) had **neither** of these only because its DX12
backend failed and the client fell back to OpenGL — it also has no `[dx12-blit]`/`[dx12-hud]` lines.
Re-run the gate only after `latest.log` shows `Using graphics backend DX12` and no `D3D12 self-test
failed`; its 538/527 must be 0 (this fix) while 654/820 are tracked W2 items, not HDR present bugs.

## 17. W5 present-surface capture (`dx12DumpSurfaceToPpm`)

`Dx12BenchEntrypoint.capturePresentFrame` prefers this export over `Screenshot.takeScreenshot`; the
screenshot path reads the pre-present render target at the render resolution and is vertically
flipped, so a Rust build without the dump produced an invalid C++/Rust parity capture (measured MAE
0.0207 / PSNR 25.1 dB after manually flipping the Rust PNG). The export now performs the frozen
oracle's whole path (`jni_bridge_p5.cpp:699-820`) instead of returning `false`.

### 17.1 Contract

| Aspect | Value |
|---|---|
| Source | the presented swapchain back buffer (the AMD-FG FI swapchain when one is adopted); never the pre-present render target |
| Selection | `Surface::capture_presented_index`: acquired index -> last presented -> last blit -> `GetCurrentBackBufferIndex`, the oracle's `currentImageIndex`/`lastBlitIndex` order |
| Ordering | surface queue-fence drain (signal + wait) **and** the recorded present fences, then a one-shot direct list: `COMMON -> COPY_SOURCE` -> `CopyTextureRegion` -> `COPY_SOURCE -> COMMON`; the device fence is signalled and waited (5 s bound) and the value folded into `CommandSync` so Java's fence token cannot complete early |
| Dimensions | the swapchain/window size (`1280x720` in the bench), **not** the render resolution |
| Orientation | row 0 of the file = the top of the window; no vertical flip (D3D12 texture row 0 is the top row and the staging copy preserves it) |
| SDR bytes | `R8G8B8A8_UNORM` -> RGB pass-through; `B8G8R8A8_UNORM` -> channels 0/2 swapped (oracle parity; the Rust swapchain never creates BGRA) |
| HDR10 bytes | `R10G10B10A2_UNORM` PQ codes -> per channel `PQ -> nits -> nits/paperWhite -> sRGB` (`hdrPqToSdr`), quantized with `to8`; the same luminance-only conversion as the oracle, no Rec.2020->Rec.709 matrix |
| Alpha | dropped (P6 is 24-bit) |
| File | `P6\n<w> <h>\n255\n` + `w*h*3` bytes, written through `<name>.tmp` and renamed, so Java's existence poll can never parse a partial file |
| Failure | `false` + one `[dx12-native]` error line (empty path, unsupported format, truncated readback, I/O); Java falls back to the vanilla screenshot |

### 17.2 `dx12ReadbackSurfacePixels` packed-int convention

`int[36]` = 3x3 samples in row-major order over `xs = {0, w/2, w-1}`, `ys = {0, h/2, h-1}` (top row
first), each sample `[r, g, b, a]` with 0..=255 values in that order (`int` values, no byte
reinterpretation). SDR texels keep RGBA byte order; HDR10 channels are 10-bit-scaled and **not**
PQ-decoded (section 7 #17). The readback and the dump share `read_back_buffer_bytes`, so they always
read the same buffer.

### 17.3 Evidence

```
[t=   127.4ms] [dx12-native] blitSurface ok handle=0x0000000100000001 idx=0 path=copy src=0x0000000200000001 1280x720 fmt=28
[t=   163.2ms] [dx12-native] dumpSurfaceToPpm ok path="...\dx12-present-dump-18152.ppm" idx=0 1280x720 fmt=28 hdrDecoded=0 paperWhite=203 bytes=2764816 rowOrder=top-down
[t=   168.9ms] [dx12-blit] present dump device health: removed_reason=0x00000000 debug_layer=true
[t=   172.1ms] [dx12-blit] present dump validation: debug_layer=1 error_lines=0 sink='...\dll-diag-validation.log'
```

`2764816 = 16` header bytes (`P6\n1280 720\n255\n`) `+ 1280*720*3`. The probe is
`the_present_dump_round_trips_a_known_top_and_bottom_row`: a synthetic 1280x720 surface with a red
top row and a blue bottom row (region clears), an exact-size copy into the acquired back buffer, a
present, then the real dump. Row 0 must be red and row 719 blue (a flip swaps them), and the 3x3
readback of the same buffer must report TL red / BL blue. The validation session for that run shows
`corruption=0 error=0`; the only advisories are the pre-existing WARNING 820 clear-value class
(section 16.5) plus the process-exit live-object report.

The forced-HDR10 probe (`the_present_dump_decodes_hdr10_pq_codes_back_to_sdr`) adds
`dumpSurfaceToPpm ok ... 1280x720 fmt=24 hdrDecoded=1 paperWhite=203 bytes=2764816 rowOrder=top-down`
and asserts the PPM's centre equals the 128 grey its SDR source held after the PQ encode/decode round
trip, with the same validation result. Run one GPU probe per invocation: the session is process-global.

### 17.4 Format gaps (reported, not fixed here)

* HDR10->SDR is the oracle's **per-channel** conversion: a wide-gamut Rec.2020 colour is not
  gamut-mapped to Rec.709, so an HDR10 PPM is luminance-comparable, not colour-managed.
* The 3x3 readback diagnostic does not PQ-decode HDR10 (section 7 #17); only the PPM dump does.
* `dx12ReadbackTexturePixels` / `dx12DumpTextureToFile` remain stubs (section 4.3); no
  capture/parity consumer.

## 18. W3.9 runtime compute pipelines (`dx12CreateComputePipeline` / `dx12DispatchCompute`)

The three P69 exports were bare stubs at the start of this wave; `Dx12LodRenderer.ensureCompute`
therefore always returned `false` and the LOD path used CPU mesh generation. They now run the full
`D3DCompile cs_5_1` → `ComputePipeline` → tracked `Dispatch` chain (§4.8).

### 18.1 CPU proof (no device)

```text
cargo test -p redstone-native --lib compute_shader_compilation -- --nocapture
test state::tests::compute_shader_compilation_uses_cs_5_1_and_bad_hlsl_returns_zero ... ok
```

The test asserts the compiled blob starts with the `DXBC` magic, the bad-HLSL error names
`D3DCompile cs_5_1`, the ABI path returns `0` for `b"this is not hlsl"`, and `bridge.session`
stays `None` (compile-before-session).

### 18.2 GPU proof (offscreen, RX 9070 XT, factory GPU lease `1e681bfc57a24d95a96d65637b1fcd2e`)

Run with `DX12_DEBUG_LAYER=1 DX12_DRED=1 DX12_LOG_VERBOSE=1` and `DX12_WORKSPACE=<repo>`:

```text
cargo test -p redstone-native --lib `
  state::tests::the_compute_dispatch_writes_a_uav_and_reads_it_back -- --ignored --nocapture

[dx12-native] createComputePipeline FAILED: compute shader (D3DCompile cs_5_1) hr=0x80004005: …
              error X3000: unrecognized identifier 'definitely'; (returns 0; …)
[dx12-gpu]    dx12-desc-heap type=srv flags=0x1 count=3 increment=32
[dx12-gpu]    compute pipeline created srv=0 uav=1 consts=0 ring_slots=3
[dx12-native] createComputePipeline ok handle=0x0000000100000001 pso=0x16870A22D70 \
              srv=0 uav=1 consts=0 dxbc=660B heapSlots=3 root=merged-srv/uav-table
[dx12-gpu]    dx12-buf#2 16B usage=0x400 heap=default stride=1 alloc=256 initial=0x0
[dx12-gpu]    dx12-buf#3 16B usage=0x9 heap=readback stride=1 alloc=256 initial=0x400
[dx12-gpu]    barrier res=id3 COMMON -> UA
[dx12-cmd]    dispatch srv=0 uav=1 consts=0 groups=4x1x1
[dx12-native] dispatchCompute ok ctx=0x0000000100000001 pipeline=0x0000000100000001 \
              srv=0 uav=1 consts=0 groups=4x1x1 (first dispatch; …)
[dx12-cmd]    submitCommandList: frame=1 queue_fence=1
[dx12-compute] dispatch readback ok: 4 words [00C0FFEE, 00C0FFEF, 00C0FFF0, 00C0FFF1]
[dx12-native] destroy compute pipeline handle=0x0000000100000001
[dx12-compute] UAV dispatch device health: removed_reason=0x00000000 debug_layer=true
[dx12-compute] UAV dispatch validation: debug_layer=1 error_lines=0 sink='…\dll-diag-validation.log'
```

`test result: ok. 1 passed; 0 failed` — the 4-word UAV readback is exact. The create-failure path
is the first line above: `0` returned, no panic, no device loss. The debug-layer session has
`corruption=0 error=0`; the WARNINGs in the sink are the process-exit live-object report (the test
process has no `dx12DestroyDevice` export to release the session), the same pattern as the other
GPU probes.

**Hazard observed while writing the probe:** `dx12EndCommandList` followed by `dx12Submit` is the
ABI's *empty-frame* path — `submit` executes only a still-open list
(`CommandContext::submit` skips a closed one). Java's `Dx12CommandEncoderBackend.submit()` calls
`dx12Submit` directly while recording is open, so the game path is correct; a probe that ends the
list first reads back uninitialized memory (it did, until the call was removed). Keep that ordering
in any new compute test.

### 18.3 Build / ABI state

```text
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
  cargo exit: 0; dx12_mc.dll 2,746,880 bytes sha256=0647ac41802410b7

python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
python renderer/tools/abi/stub_audit.py
exports=199 implemented=131 stubs=68        # was implemented=128 stubs=71
```

`dx12CreateComputePipeline`, `dx12DestroyComputePipeline` and `dx12DispatchCompute` are no longer
in the unaccounted-stub list (68 remaining are the W6 async bundle/descriptor/executor family,
the NGX/XeSS stubs and the texture-readback diagnostics). That is the §18 record; the current
count after the W5.s submitter wiring is in §19.4.

### 18.4 Deployment / compiler constraint

No `dxcompiler.dll` must ship for this feature. `D3DCompile` (`d3dcompiler_47.dll`) is the frozen
oracle's compute compiler and is part of Windows; the machine-local DXC under
`tools/dxc/bin/x64/dxcompiler.dll` is only used by the RT/DXR build-time shader artifacts. A
future move to SM 6.x compute would require a different contract (DXIL PSO + a runtime DXC loader)
and is **not** part of this ABI.

### 18.5 The real LOD shader (static compile check)

The `COMPUTE_SHADER` literal from `Dx12LodRenderer.java` (216 concatenated parts, 13,942 UTF-8
bytes) compiles with the same `D3DCompile /T cs_5_1 /E main` profile:

```text
Resource Bindings:
  OutVerts  UAV struct r/w  U0  u0  1
  Counter   UAV struct r/w  U1  u1  1
  Args      UAV struct r/w  U2  u2  1
  Build     cbuffer         CB0 cb0 1
dcl_thread_group 64, 1, 1
compilation object: 29,092 bytes (cs_5_1)
```

That is exactly the ABI call `dx12CreateComputePipeline(source, 2, 3, 12)` and the
`[numthreads(64,1,1)]` the LOD batch math uses. In the client smoke, the create line should read
`srv=2 uav=3 consts=12 dxbc=… root=b0+merged-srv/uav-table`, and the first dispatch should read
`srv=2 uav=3 consts=12` with `groups=<ceil(cellCount/64)>x1x1`; a fallback to CPU remains visible
as `[lod] GPU 建网失败` in `latest.log`.

## 19. W5.s async submit/present worker

The LOD benchmark (`lod_enabled=1`, RT/FG/HDR off, `render_scale=100`) measured the frozen C++ at
91.1 fps and the Rust DLL at 66.1 fps. The difference was the retired async renderer:
`dx12AsyncRenderBeginFrame` returned `JNI_FALSE`, so Java took its synchronous fallback
(`Dx12CommandEncoderBackend.submit`, `:688-702`) and `Close + ExecuteCommandLists + Signal +
Present` all ran on the render thread. The C++ oracle overlaps them with the next frame's CPU work
(`native/src/dx12_device.cpp:7009-7259`, `:7322-7470`).

### 19.1 Files and protocol

| Piece | Where |
|---|---|
| worker thread, four-phase handshake, counters, teardown | `renderer/crates/native/src/async_render.rs` |
| worker's GPU callbacks (bridge-locked) | `renderer/crates/native/src/state.rs` (`async_submit_frame`, `async_present_frame`, `async_close_stray_list`) |
| JNI wiring (8 exports) | `renderer/crates/native/src/exports/w2.rs` |
| offscreen stress test | `state::tests::the_async_submitter_stress_offscreen_is_validation_clean` (`#[ignore]`, GPU lease) |
| thread-protocol tests | `async_render::tests` (8 tests, no device) |

The protocol is the oracle's, including its P48 multi-frame order:

```text
render thread                                  worker thread

record commands (list already open)
dx12AsyncRenderBeginFrame(ctx)   --- begin --->  recording-ready
dx12AsyncRenderWaitRecordingReady <-- ready ---  wait commands-ready (5 s guard)
dx12AsyncSendCommandsReady       --- commands ->  Close + ExecuteCommandLists + Signal
                                                 <- submit-done (published BEFORE Present)
continue recording next frame                    Present
dx12AsyncRenderWaitComplete      <-- done -----  (Java settles at the next frame start)
dx12AcquireSurface               --- gate ------> wait presented >= submitted (100 ms bound)
```

`dx12AsyncRenderWaitComplete` returning before Present is what gives the overlap. Back-buffer
reuse is still safe: the acquire gate waits for the worker's `Present`, and the surface state
machine rejects an acquire of a buffer that is still `Acquired`; on a gate timeout Java skips that
frame's blit rather than writing a buffer twice (`Surface::acquire` documented in `SURFACE.md`
§5.1).

### 19.2 Wiring and guards

* `dx12InitAsyncRenderer(workerCount)` starts one submission lane (`async_render::init`). D3D12 has
  one direct queue and one recording context; the frozen oracle also spawned exactly one
  `gRenderThread` and ignored the parameter. The requested count is logged in the init/destroy
  evidence lines. `dx12DestroyAsyncRenderer` stops and joins it (idempotent).
* `dx12ClearAsyncRenderCtx` abandons the current frame without touching the command list, so
  Java's recording-ready fallback can take the list over (`dx12BeginCommandList` +
  `dx12Submit`).
* `dx12PresentSurface` skips when the worker owns the frame's Present (the oracle's
  `gAsyncOwnsPresent || gAsyncRenderCtx` guard, `jni_bridge_p5.cpp:344-366`); the guard is scoped
  to the frame's surface so a second surface still presents synchronously.
* `dx12Fsr4Present` uses the same guard before its present-path dispatch.
* `dx12ConfigureSurface`, `dx12DestroySurface` and `dx12DestroyCommandEncoder` abandon a frame that
  is in flight on that surface/context and wait the worker idle first (`quiesce_if_surface` /
  `quiesce_if_ctx`, 10 s bound). The worker holds only generation-checked `u64` handles, so even a
  timed-out teardown cannot produce a use-after-free — a late submit resolves to a typed
  `BridgeError::UnknownHandle`/`StaleHandle`.
* A settle timeout while the worker is still waiting for commands **unlatches** the frame (the C++
  audit item 2.9 leaves `gAsyncRenderCtx` set forever); a timeout during an actual submit/present
  keeps the latch, because the worker still owns the list.
* No call holds the control mutex while calling into the GPU state, and no call holds the bridge
  mutex while waiting on the control mutex: the worker releases the control lock before
  `submit`/`present`, and the JNI free functions take the control lock only before/after their
  bridge call. The two mutexes therefore cannot deadlock. A panic in one frame is caught, stops
  the worker, and leaves Java on the synchronous fallback.

### 19.3 Evidence (offscreen, no client)

With `DX12_DEBUG_LAYER=1` and `DX12_WORKSPACE=<repo>`:

```text
[dx12-async] init: worker=1 requested=1 (single submission lane; D3D12 has one direct queue)
[dx12-async] async frame engaged (first): ctx=0x… surface=0x… generation=1
[dx12-async] submit failed: resource handle 0xDEAD000000000001 is stale: …   (typed path)
[dx12-async] waitComplete TIMEOUT generation=242 phase=Recording submitted=240 presented=240
[dx12-async] destroy: requested=1 asyncFrames=244 submitted=240 presented=240 fallbackPrevious=0
             fallbackNoSurface=0 submitFailures=1 presentFailures=0 timeouts=1
             submitAvg=64us presentAvg=149us
[dx12-blit] async submitter stress validation: debug_layer=1 error_lines=0
[dx12-blit] async submitter stress device health: removed_reason=0x00000000 debug_layer=true
```

The test runs 240 offscreen frames (acquire → record clear → async begin/record/commands/settle →
present gate), a deliberate unknown-context submit, a settle timeout and a destroy with a frame in
flight. The validation sink records `corruption=0 error=0` (the only WARNINGs are the process-exit
live-object report, the same pattern every GPU probe has until a `dx12DestroyDevice` export
exists), and the DRED summary has no breadcrumb/page-fault.

### 19.4 Build / ABI state (W5.s)

```text
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
  cargo exit: 0; dx12_mc.dll 2,805,760 bytes sha256=ef082944180630ef
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
expected=199 actual=199 missing=0 extra=0
python renderer/tools/abi/gen_abi.py --check
OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
python renderer/tools/abi/stub_audit.py
exports=199 implemented=182 stubs=17
```

The 17 remaining stubs are the intentional list (`intentional_stubs.txt`): NGX/XeSS providers,
the texture-readback diagnostics, the two hidden-window probes and the orphan water-mask export.
The W6 parallel-bundle family is implemented (§20.1); the current count is §20.5.

## 20. W6 P33 parallel-bundle / descriptor / fence / executor subsystem

This is the native half of the frozen oracle's P33 path
(`native/src/dx12_async_{descriptor,fence,bundle,executor}.{h,cpp}` and
`native/src/jni_bridge_p33.cpp`). The 42 exports that were the audit's unaccounted stubs are now
implemented; two of them (`dx12AsyncDescriptorCreate`, `dx12AsyncBundlePoolCreate`) are on the
live `Dx12Device` constructor path through `Dx12AsyncContext`.

### 20.1 Implementation map

| Export family | JNI layer | Typed object (`redstone-gpu`) |
|---|---|---|
| `dx12AsyncDescriptor{Create,Destroy,RegionBase,Allocate,ResetFrame,GpuHandle,WriteCBV,WriteSRV}` | `async_parallel.rs` `p33_descriptor_*` | `descriptor_partition::PartitionedDescriptorAllocator` |
| `dx12AsyncFence{Create,Destroy,Signal,Wait,IsComplete,RegisterCallback}` | `async_parallel.rs` + `bridge::async_fence_register_callback` | `fence_manager::AsyncFenceManager` |
| `dx12AsyncBundlePool{Create,Destroy}`, `dx12AsyncBundle{Begin,End,SetPipelineState,SetDescriptorTable,SetVertexBuffer,SetIndexBuffer,Draw,DrawIndexed,DrawIndexedIndirect}`, `dx12AsyncBundleRecordPartition{,Shared}` | `async_parallel.rs` `p33_bundle_*` + `bridge::async_bundle_record_partition` | `bundle::BundlePool` / `bundle::BundleRecorder` |
| `dx12AsyncExecutor{Create,Destroy,TryBeginFrame,AddBundle,AddTransition,EndFrame,LastFenceValue,IsFrameInProgress,WaitFrame}` | `async_parallel.rs` `p33_executor_*` | `executor::AsyncExecutor` |
| `dx12ExecuteBundle`, `dx12AsyncPrepare{CBV,Index,TextureViews}`, `dx12AsyncCurrentFrame{Slot,Value}` | `async_parallel.rs` + `CommandContext::{execute_bundle,transition_buffer,transition_texture}` | `cmd::CommandContext` |

Ownership: `Bridge.parallel: ParallelState` holds four generation-checked `HandleTable`s
(descriptors, pools, fences, executors) plus one for recorded bundles. Every export resolves a
stale/unknown handle to the ABI's `false`/`0`/`-1` with one `[dx12-native] …` line — never a raw
pointer dereference.

### 20.2 Contracts the subsystem enforces

* **Descriptor partition.** `PartitionedDescriptorAllocator::new(draw_heap, workers)` splits
  each draw-heap section exactly like the oracle:
  `base = frameSlot * frameSlots + syncReserve + worker * slotsPerRegion`, with the shipped
  numbers `frameSlots=4`, `syncReserve=131072`, `slotsPerRegion=3072` for 8 workers
  (`heapSlots=622592`). Regions are disjoint; allocation is an atomic bump with a typed
  `Exhausted` instead of wrapping. `write_cbv` requires a 256-byte aligned range and a fully
  in-bounds buffer span; `write_srv` stages from the view's **CPU mirror**
  (`TextureView::copy_source`), so `CopyDescriptorsSimple` can never read a shader-visible heap
  (ERROR 654).
* **Bundle heap identity.** A D3D12 bundle does not inherit the parent's descriptor heaps. The
  recorder binds the session draw heap once at `begin`, and the parent list binds the *same* heap
  (Bridge encoders already `set_draw_heap(session.draw_heap)`); a mismatch is debug-layer
  ERROR 693 (`Bundle descriptor heaps must match direct command list descriptor heaps`) and was
  the first defect this test caught.
* **Allocator rotation.** Per worker: `4` frame slots × `16` batches = `64` allocator/list
  pairs. The 17th batch in one frame is a typed `QuotaExhausted` (the caller falls back to serial
  recording for that segment). The frame slot is `fenceValue % 4`, the same section the draw heap
  and the parent list use.
* **Executor ordering.** `end_frame` encodes every queued barrier **before** the bundles (bundles
  may not contain barriers), replays bundles in insertion order (overlap/blend is
  order-dependent), closes, executes and signals the executor's own fence. `try_begin_frame` is
  non-blocking: a slot whose previous submission has not completed returns `false`; it never
  waits on the GPU. `wait_frame`/`dx12AsyncExecutorWaitFrame` is the only blocking call.
* **Parent replay cache.** `dx12ExecuteBundle` invalidates the parent's `setPipeline` fast path
  (`cachedPso = nullptr` in the oracle) because the bundle's bindings survive into the parent
  list.
* **`dx12AsyncCurrentFrame{Slot,Value}`.** Both read the encoder's **last submitted queue-fence
  value** (`CommandContext::last_submit`), which is the oracle's `ctx->fenceValue`; the slot is
  `value % draw-heap sections`. A never-submitted encoder reports slot 0 / value 0.
* **JNI callback contract.** `dx12AsyncFenceRegisterCallback` stores a `Global<JObject>` and hands
  the fence manager a closure that calls `onFenceComplete(JZ)V` through
  `JavaVM::attach_current_thread`; the callback runs on the `dx12-async-fence` monitor thread.
  The manager never invokes it while holding its pending-callback lock, and the bridge mutex is
  released before the manager call, so a callback can safely call another native export.
  `timeoutMs == 0` means "no timeout" (the ABI's convention); an already-complete value fires
  the callback immediately on the registering thread.
* **No nested lock waits.** Blocking operations (`dx12AsyncFenceWait`,
  `dx12AsyncFenceRegisterCallback`'s immediate path, `dx12AsyncExecutorWaitFrame`) clone the
  `Arc` under the bridge lock and drop it before entering the object. Bundle recording takes only
  the target worker's `Mutex<BundleRecorder>` (bridge → worker order, never the reverse).

**Deviation from the frozen ABI:** `dx12AsyncBundleEnd` returns an opaque generation-checked
handle, not the raw `ID3D12GraphicsCommandList*`. `dx12ExecuteBundle`/`dx12AsyncExecutorAddBundle`
accept that handle and resolve it to a live COM list. Java never dereferences the value (it only
passes it back), so the contract is unchanged for every caller; a stale bundle now fails typed
instead of executing a freed list. This is what makes the export safe to keep across frames.

### 20.3 Java-facing behaviour

`Dx12AsyncContext` (constructed from `Dx12Device`) calls
`dx12AsyncDescriptorCreate(workers)` and `dx12AsyncBundlePoolCreate(workers)` with the default
8 workers. Both now return non-zero (evidence below), so the constructor logs
`[dx12] P33 async ready: 8 workers` instead of the previous
`[dx12] P33 async init failed (descriptor=0x0 bundle=0x0); falling back to serial recording`.
`frameSlot`/`frameValue`/`resetFrame` work; `close()` destroys the pool then the allocator.

**Remaining Java gap (reported, not stubbed):** the bundle recording/executor exports have no
live Java caller in the 26.4 tree. `Dx12RenderPassBackend.drawMultipleIndexed` is now a
compatibility shim because 26.4 removed `RenderPass.Draw`'s per-draw vertex/index buffers (the
`Dx12AsyncContext` javadoc still describes the 26.3 path). Therefore the native subsystem is
complete and validation-clean, but the LOD fps delta (62.6 vs C++ 91.1) cannot close from the
native side alone: the Java LOD/shader-pack recorder must be re-expressed against the 26.4
`RenderPass.Draw` contract and call the `dx12AsyncBundle*`/`dx12ExecuteBundle` exports. That is a
Java change outside this task's write scope.

### 20.4 Verification (no Minecraft, GPU lease)

```powershell
python factory/cli.py lease acquire --kind gpu --owner w6-bundle --ttl 900 --json
$env:DX12_WORKSPACE = (Get-Location).Path
$env:DX12_DEBUG_LAYER = "1"
cd renderer
cargo test -p redstone-gpu --lib
cargo test -p redstone-gpu --test parallel_bundle_gpu -- --ignored --nocapture
cargo test -p redstone-native --lib state::tests::the_p33_parallel_subsystem_initializes_and_replays_a_bundle -- --ignored --nocapture
python tools/abi/stub_audit.py --json
python tools/abi/gen_abi.py --check
python factory/cli.py lease release --kind gpu --id <leaseId>
```

Measured on 2026-12-14 (RX 9070 XT, `DX12_DEBUG_LAYER=1`):

```text
[dx12-async] descriptor allocator ready: handle=0x0000000100000001 workers=8 frameSlots=4
             syncReserve=131072 slotsPerRegion=3072 heapSlots=622592
[dx12-async] bundle recorder pool ready: handle=0x0000000100000001 workers=8 slotsPerWorker=64
[dx12-async] P33 init ok: descriptor=0x0000000100000001 pool=0x0000000100000001
[dx12-async] fence manager ready: handle=0x0000000100000001 fence=own queue=direct monitor=thread
[dx12-async] executor ready: handle=0x0000000100000001 framesInFlight=4 (allocator+list ring, own fence)
[dx12-async] fence manager destroyed: callbacks=1 pending=0 completed=1 timedOut=0 avgWait=0us

PASS: descriptor partition (4x2, 12288 slots/region), bundle replay rendered 512 red pixels of
      64x8, executor frames=2 bundles=1 barriers=2, fence value 7 completed;
      validation=on clean=yes (corruption=0 error=0 warning=0 info=0 message=0 unknown=0)
```

`cargo test --workspace` is green (the pre-existing `surface_dump` atomic-write test needs a
writable `TMP`/`TEMP`; it passes with `renderer/.tmp`), `cargo clippy --workspace --all-targets -- -D
warnings` is clean, `cargo fmt --all -- --check` is clean and `cargo build --workspace --release
--locked` succeeds.

### 20.5 Build / ABI state (W6)

```text
dumpbin /exports renderer/target/release/redstone_native.dll | Java_* -> 199
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=13
python renderer/tools/abi/stub_audit.py --json
  exports=199 implemented=182 stubs=17 intentional=17 unaccounted=[]
```

The 42 previously unaccounted W6 exports are implemented. `abi_manifest.json`/`ABI.md` still carry
their pre-W6 "dead" notes (not in this task's write scope); `gen_abi.py --check` passes because the
export surface and signatures did not change.
