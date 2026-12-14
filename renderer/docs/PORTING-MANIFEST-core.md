# PORTING-MANIFEST-core — device / state core (W0 contract)

**Scope.** The D3D12 device, resources, barriers, command/fence layer, pipelines, draws, swapchain,
HDR, descriptor allocators, async executor, the JNI bridge pattern, and the Java counterparts that
pin their contracts. RT scene/SBT (`dx12_rt_scene.cpp`), FFX integrations, passes and shaders get
their own manifests; cross-references are marked *(other manifest)*. This is the `-core` slice of the
manifest set — `renderer/README.md` rule 1 means *this* file plus the sibling manifests, not a single
`PORTING-MANIFEST.md`.

**Oracle.** `native/` frozen at tag `cpp-reference-2026-12-13`. Read with `docs/PRODUCT.md` §7,
`renderer/README.md`, `AGENTS.md` §6. C++ cites are repo-relative; `C:` = `native/src/`,
`J:` = `java-mod/src/main/java/com/xgdt/dx12/dx12/`. Line counts are all-lines: `C:dx12_device.cpp`
7,480 (7,072 non-blank), `C:dx12_device.h` 992, `C:dx12_surface.cpp` 2,032, `C:dx12_hdr.cpp` 433,
`C:dx12_raytracing.cpp` 1,305, `J:Dx12Native.java` 1,357 lines / 197 native declarations; the frozen
DLL exports 199 `Java_*` symbols (2 orphans; `renderer/docs/ABI.md` is authoritative).

**Authority.** This file is the implementable contract. If a Rust module needs behaviour not recorded
here, that is a manifest bug — report it; do not infer semantics from the C++ (it is five years of
patches and several of its subsystems are dead; the async family was later ported — see §9). A ported
module is accepted only when its row's acceptance test is green.

## 1. Unit index

`L` = lines. Waves: W1 leaves, W2 device core, W3 raster/HUD/blit, W5 FFX, W6 integration.

| ID | C++ (L) | Responsibility / public surface | Rust target | Wave |
|---|---|---|---|---|
| C1 | `C:dx12_device.cpp` 52–1120 | `dbgLog*`/`setLogLevel`/`nowMs`, `setObjectDebugName`, validation sink (389–628), DRED dump (659–841), `dumpInfoQueueMessages` 842, `flushPendingDeletes` 867, crash filter 1050, `diagLogLine` (`C:dx12_diag_log.h`) | `redstone-diag` (`log`, `counters`, `validation`, `dred`, `crash`) | W1 |
| C2 | 1122–1513 | `ensureDevice` 1122, `destroyDevice` 1403, `deviceContextForJni` 1444, `deviceCapabilities` 1448, `get{Device,Queue}Handle`, `createHiddenWindow` 1471, `allocRtvHandle` 1498; the capability probe + graphics gate are `redstone-gpu::caps` (P0.1) | `redstone-gpu::device`, `::adapter`, `::caps`, `::handles` | W2 |
| C3 | 1514–2063 | format maps 1514/1582, `pickBufferHeapType` 1597, `initialStateFor` 1603, `textureFlags` 1611, `createTexture` 1631, `createBuffer` 1717, `createSampler` 1792, `createTextureView` 1830, `destroyObject` 1911, `map/unmapBuffer` 1953/1989, `runResourceSelfTest` 2001; pooled buffers 160–240 | `redstone-gpu::resource`, `::format`, `::descriptor` | W2 |
| C4 | 2064–2529 | `resourceBarrier` 2097, `blockSizeFor` 2122 (`isBlockCompressed` 2205, `rowBytes/rowCount` 2239/2249, `alignUp64` 2256), packed-row repack 2263–2340, `flushAndWait` 2351, `transitionTo` 2388 / `transitionBufferTo` 2444 / `transitionTextureTo` 2476, `deviceWaitIdle` 2485 | `redstone-gpu::barrier`, `::footprint` | W2 |
| C5 | 2530–2926 | `create/destroyCommandEncoder` 2530/2563, `beginCommandList(WithWait)` 2592/2616, `endCommandList` 2705, `submitCommandList` 2766, `waitForFenceValue` 2836, `wait/currentQueueFenceValue` 2869/2921 | `redstone-gpu::cmd`, `::fence` | W2 |
| C6 | 2927–3760 | `getTimestampNow` 2967, `copyBufferToBuffer` 3013, `makeRtv/DsvDesc` 3046/3067, `frameRtv/DsvFor` 3088/3122, clears 3152–3247, `uploadCompactRowsToTexture` 3248, `copyBufferToTexture` 3378, `copyTextureToBuffer` 3461, `copyTextureToTexture` 3555, `begin/endRenderPass` 3589/3713 | `redstone-gpu::copy`, `::frame_views`, `::render_pass` | W2 |
| C7 | 3760–3850 | `createQueryPool`/`writeTimestampToPool`/`readQueryValue(s)`, `GpuTimer` (`C:dx12_device.h` 566–577) + `gpuTimer*` 3802–3850, `getTimestampFrequency` | `redstone-gpu::query`, `redstone-diag::timer` | W2 |
| C8 | 3851–5032 | blend/compare/topology maps 3851–3922, `compileShaderBytecode` 3923 (D3DCompile vs_5_1/ps_5_1), `reflectShaderResourceUse` 3970, `createGraphicsPipeline` 4078–4894, compute pipeline 4911 | `redstone-gpu::pipeline` (+`redstone-shaders` for compile) | W2 |
| C9 | 5033–5637 | `dispatchCompute` 5033, `rebindOwnDrawState` 5145, `setPipeline` 5157, `setScissor` 5188, `setVertexBuffer` 5195, `setIndexBuffer` 5232, `pushDescriptors` 5250–5566, drawHeap writers 5567–5637 | `redstone-gpu::draw_state`, `::descriptor_ring` | W2 |
| C10 | 5638–5775 | `drawIndexedInstanced`/`drawInstanced`/`draw*Indirect(Count)` | `redstone-gpu::draw` | W2 |
| C11 | 5776–6131 | `dbgReadbackTexturePixels`, `dbgDumpPixelsToFile` (BMP + ASCII), `dbgReadbackBufferBytes` | **do not port** (§9) | — |
| C12 | 6132–6196 | `enumerateAdaptersJson` (settings UI adapter list) | `redstone-gpu::adapter::enumerate` | W2 |
| C13 | 6197–6621 | `BlitPipeline` (`C:dx12_device.h` 726–740), `initBlitPipeline` 6207–6490 (6 PSOs: SDR/HDR × blit/sharpen/HUD), `setBlitHdrParams` 6491, `blitBind{SourceTexture,RawTextureSRV}` 6507/6520, `set/getBlitUpscaleParams` | `redstone-passes::blit` (moves out of `gpu`) | W3 |
| C14 | 6618–7008 | bespoke `fg*` frame interpolation (`fgCreatePipeline` 6642, `fgEnsure` 6781, `fgCapture` 6863, `fgDraw` 6900), `set/getFrameGenParams` 6963 | **do not port** the bespoke path; `dx12SetFrameGenParams` is a compatibility shim over AMD FG state (§9) | — |
| C15 | 7009–7481 | `renderThreadFunc` 7009 (4-event state machine), `waitForPendingPresents` 7279, `signalQueueFence` 7294, `init/destroyAsyncRenderer` 7322/7364, `asyncRender*` 7388–7474, `currentDrawFrameSlot` 7457 | `redstone-native::async_render` — implemented 2026-12-14; not a product-path win | W2 |
| S1 | `C:dx12_surface.cpp` 48–977 | DComp helpers 84–155, `createSwapChainForWindow` 182 (tier table 185–188), `createSurface` 314, `surfacePresentModes` 511, `configureSurface` 516–886, `acquireSurfaceImpl` 887, `getBackBufferHandle` 962, `getActiveColorTextureHandle` 971 | `redstone-gpu::swapchain`, `::surface` | W2 |
| S2 | 978–1247 | `fsrPresentBlit` 1041, `fsr4PresentToBackbuffer` 1099, `fsr4PresentPathClaimed` 1225, `fsr4SetPresentInputs` 1232; state 998–1038 | `redstone-ffx::upscale::present` + `gpu::surface::present_hook` | W5 |
| S3 | 1254–1768 | `setHudOverlayTexture` 1254, `blitSurface`/`blitSurfaceReal` 1283/1312–1768 (FSR source select 1448, CAS 1560, HUD composite 1651–1712, FG shadow copy 1666) | `redstone-passes::blit`, `::hud_composite` | W3 |
| S4 | 1769–2032 | `presentSurfaceInternal` 1769, `presentSurface(Interpolated)` 1826/1830, `destroySurface(NoWaitIdle)` 1834/1875, `readbackSurfacePixels` 1886 | `redstone-gpu::surface::present`, `::teardown` | W2 |
| H1 | `C:dx12_hdr.cpp` 433 | config atomics 179–205, `pickOutput` 97, `hdrDetectOutput` 211, `hdrChooseSwapChainFormat` 222 (2 s TTL), `hdrApplyColorSpace` 287, `hdrStatusText` 322, pure PQ/sRGB math 349–430 | `redstone-gpu::hdr` (pure math → `redstone-hdr` leaf) | W1/W2 |
| R1 | `C:dx12_raytracing.cpp` 22–565 | DXR capability probe: BLAS+TLAS+RTPSO+SBT+`DispatchRays`+readback, `runDxrSmokeTest` 78 returns one line `DXR smoke: PASS/MISMATCH/FAIL …` | `tools/dx12host::dxr_smoke` | W4 |
| J1 | `C:jni_bridge*.cpp` (14 TUs, 199 exports) | `extern "C"` exports named `Java_com_xgdt_dx12_dx12_Dx12Native_*`; one TU per feature wave (`p3` 36, `p33` 42, `p5` 49, `p68` 15, `p6` 10, `nrc` 8, `amd_fg` 5, `gbuffer` 4, `rt_hand` 4, `p70` 6, `p69` 3, `p4` 2, base 15); shared idiom `fromHandle/toHandle/throwJava` (`C:jni_bridge.cpp` 10–31) | `redstone-abi` + `redstone-native` (`#[unsafe(no_mangle)]`, `catch_unwind`) | W0 |

## 2. Persistent state, ownership, fence and lifetime rules

- **Device singleton (C2).** `gCtx` holds device, queue, 7 descriptor heaps (2 of them vestigial, §9),
  2 command signatures, queue fence, adapter, `device5`, tiers (`C:dx12_device.h` 82–140). `ensureDevice`'s guard requires
  *all* heaps non-null (1128–1129) because a half-built context previously caused null-heap AVs.
  Rust: one `OnceCell<Device>`; every partial-init path returns `Err` and tears down.
- **Resource handles (C3).** Java `long` is a raw `Dx12Object*` (`C:dx12_device.h` 145–163). Lifetime is
  deferred and is the single most important state machine in this file (`flushPendingDeletes` 867–953):
  each `PendingDelete` carries a `requiredFence`; a destroy issued while a list is open is recorded with
  the sentinel `kFenceBlockedByOpenList`, which is back-filled to the *current* `queueFenceValue` only
  once `gOpenListCount == 0` (888–908); entries release when `requiredFence <= queueFence->GetCompletedValue()`
  (909). Descriptor slots are returned *before* the delete (929–937); buffers are recycled into a 96 MB
  `(heapType, capacity)` pool instead of deleted (941–943, pool 160–240). Re-entrancy is blocked by
  `gPdInProgress` (872) because three call sites converge here (`destroySurface` 1866, the render thread
  after present 7252, and the SRV-heap-exhaustion fallback 334). Rust: `Handle<T>` generation slot-map +
  `Retire{ required_fence }` queue; replace the whole-resource pool with a real suballocator.
- **Descriptor slots.** SRV 262,144 / sampler 2,048 / RTV 2,048 / DSV 256 are **process-wide** heaps
  with free-lists (265–274, 302–368); the per-frame draw heap is 4 sections × 155,648 slots
  (276–295) indexed by `fenceValue % 4`. RTV/DSV used inside a pass come from *per-context* heaps
  lazily created (16384 RTV / 4096 DSV each, `C:dx12_device.h` 357–377) — the ERROR 538 fix.
- **Command ring (C5).** 3 `(allocator, list, fence)` slots; `begin` waits the slot's own fence
  (`slotFence[3]`) then resets (`2616–2690`). One list per context. `gOpenListCount` increments in
  `begin` (2667) and decrements *only* on `listOpen 1→0` in `endCommandList` (2761). Rust:
  `SubmitRing<N>` owning allocator+list together; the counter becomes a borrow of the ring
  (`!Send` list inside a `Send` context is the whole point of the split).
- **State tracking (C4).** `ctx->resourceState: HashMap<ID3D12Resource*, STATE>`; cleared on begin
  (2671); only DEFAULT-heap resources are tracked (`transitionBufferTo` no-ops for UPLOAD/READBACK,
  2444). `endCommandList` returns every tracked resource to COMMON (2713–2739) — mandatory, non-promotable
  states do not decay. Rust: `StateTracker` keyed by resource id; **no** public "barrier to COMMON"
  API; the tracker emits the end-of-list flush.
- **Surface (S1/S4).** `kSurfaceBufferCount = 4` (`C:dx12_device.h` 839; needed for FG's 4 presents).
  Per-backbuffer `surfaceFences` (written in `submitCommandList` 2816–2824) and `surfacePresentFences`
  (display-controller completion, awaited in `destroySurface` 1846–1862).
  `presentSurface` resets `currentImageIndex = -1` (1807) — `configureSurface` treats a non-negative
  index as "acquired, do not resize" (577–584). Rust: make that a state machine
  (`Idle | Acquired(idx) | Presented`) instead of an int sentinel.
- **Async thread (C15).** Four manual-reset events coordinate main → render thread: begin, recording
  ready, commands ready, submit done (comments 410–418; `renderThreadFunc` 7009). The main thread owns
  recording; the render thread owns submit/present/FG and calls `flushPendingDeletes` (7252).
  `gAsyncOwnsPresent` (898–900) exists solely to stop Java from presenting twice.
- **HDR (H1).** Config in atomics (`gHdrMode`, `gPaperWhite`, `gPeakNits`); the format decision is
  cached 2 s per window (222–286). The swapchain format is immutable per surface: a change forces a
  full recreate (`C:dx12_surface.cpp` 543–556).

## 3. D3D12 objects, heaps, root signatures, descriptor ranges, PSO keys

| Thing | Shape as implemented | Rust form |
|---|---|---|
| Graphics root signature | `[0..n)` CBV **root descriptors** (b0…, no root constants) → one SRV table → one UAV table; static samplers for known regs; `ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT` (`4077–4312`) | `RootPlan` builder; table order derived, never hand-written |
| Compute root signature | `[0]` 32-bit constants b0 (`Num32BitValues = constCount`, omitted when 0) + `[1]` merged SRV/UAV table, one shader-visible heap sliced per in-flight slot (`4947–4969`; `C:dx12_device.h` 664–690) | `RootConstants<const N: usize>` (`N <= 64`, §4) |
| Descriptor ranges | SRV/UAV ranges emitted per binding; **extra 1-descriptor ranges appended at the table tail** for registers the DXBC reflection found but Java did not declare (ERROR 690 fix, `C:dx12_device.h` 613–621; `pushDescriptors` writes the matching NULLs) | one `RangePlan` type producing *both* the root signature and the table filler |
| PSOs | two per graphics pipeline (`withDepth`, `withoutDepth`, `C:dx12_device.h` 606–622); blit has 6; key is the parsed `PipelineDesc` (`C:dx12_device.h` 625–658). The Java-side cache keys on `RenderPipeline` **identity** + `FlipYKey` + `PipelineVariantKey` (`J:Dx12Device.java` 117–137, 328–401) | `PipelineKey` = `CreateInfo` hash (bindings, attachments, formats, topology, blend) — never a name |
| Command signatures | indexed `ByteStride = 20`, non-indexed `16`, no root signature (`1379–1396`) | typed argument structs with `size_of` assertions |
| Heaps | `srvHeap` + `srvCpuHeap` mirror (SHADER_VISIBLE / CPU-only), `rtvHeap` (persistent backbuffer RTVs), `frameRtvHeap`+`dsvHeap` (legacy global frame slots, superseded), `samplerHeap`, `drawHeap` (per-frame ring) (`1350–1371`) | one `Heaps` struct; CPU-mirror question is §6.3 |
| Blit pipeline | rootsig `SRV(t0) + sampler(s0) + b0` (+ `b1` paper white for HDR), full-screen quad VB/IB, 6 PSO variants (`C:dx12_device.h` 726–740) | `passes::blit::BlitPipelines` |

## 4. Hazards that bite *these* units (`AGENTS.md` §6)

| Hazard | Where it lives here | Rule for the port |
|---|---|---|
| **Buffer `Height == 1`; FFX derives stride from it** | `createBuffer` sets `Height = 1`, `Width` aligned 256 (`1744–1754`); capacity read back from `Width` (184–189) | `BufferDesc { size, stride, flags }` with `debug_assert(desc.Height == 1)` in the *only* creation path; FFX-bound buffers go through the same helper (W5) |
| **Vertex stride is corrected from the input layout** | `createGraphicsPipeline` computes `Dx12Pipeline::vertexStrides` from `inputElements` formats, overriding Java `getVertexSize()` (`4412–4479`); `setVertexBuffer` uses it (5195) | `StrideBytes(NonZeroU32)` carried *on the pipeline*, not passed at bind time; one `set_vertex_buffer(slot, view)` API, no stride argument |
| **`DeviceLimits` field order (26.4)** | Java-only: `maxTexelBufferElements` must be 2^27 or the staging buffer is zero-size (`J:Dx12Device.java` 988–993) | `redstone-abi` must not model limits; keep the Java record, re-verify with `javap` on every MC bump |
| **Per-context RTV/DSV heaps (ERROR 538)** | `CommandContext::frameRtvHeapOwn/dsvHeapOwn`, 16384/4096, reset per list (`C:dx12_device.h` 357–377; `3088–3151`) | the RTV/DSV allocator is *owned by* the context; no global counters exist in the Rust API surface. Regression: absence of `dsv heap exhausted` |
| **Foreign root signature after FFX** | `rebindOwnDrawState` 5145 (must be called after every provider dispatch) + `cachedPso` fast path that compares only the PSO pointer (`C:dx12_device.h` 346–350) | `rebind_own_draw_state()` as a must-call wrapper (RAII guard around every `ffx` call) and the fast path keyed on `(rootsig, pso, topology)` |
| **Descriptor identity / ERROR 690** | extra SRV/UAV ranges + NULL tail descriptors must move in lockstep (`header` 613–621) | one plan type; a proptest asserts `ranges.len() == filler.len()` |
| **Root constants budget = 64 DWORD** | compute `Num32BitValues` (`4952`) | `RootConstants<const N>` with `const { assert!(N <= 64) }`; graphics keeps CBV root descriptors, never fat constants |
| **Viewport vs scissor** | `beginRenderPass` sets viewport = full attachment, scissor = render area (`3589–3712`) | two distinct setters (`set_viewport_full`, `set_scissor(rect)`); regression = HUD item icon size (48 px = 16 × guiScale) |
| **Optimized clear values** | already implemented: `createTexture` builds a matching `D3D12_CLEAR_VALUE` for RT and DS resources (1666–1683) — this is what removed the 23 k `ClearRTV/ClearDSV` advisories | derive the clear hint from resource flags inside the single creation path; never a caller argument |
| **Discarded `HRESULT`** | `CreateSampler`'s return value is ignored (`1820`), and the same pattern recurs in the `Clear*` helpers | every fallible call returns `Result`; `#![deny(unused_must_use)]`; a `hr_logged!(…)` macro that records + counts |
| **No debug layer by default** | `DX12_DEBUG_LAYER=1` gate in `ensureDevice` 1136–1188, sink `dll-diag-validation.log` (389–628) | port the gate in W1 *before* any pass; without it validation evidence disappears |
| **SBT 64-byte alignment** | not in these units, but the DXR smoke test builds tables (`C:dx12_raytracing.cpp` 78–565) | pad table starts to 64 B in R1 so W4 inherits a correct example |
| **Reversed-Z sky** | the convention is hard-coded in the creation-time depth clear hint (`1677`: `DepthStencil.Depth = 0.0f` with a "reverse-Z far plane" comment); per-call clears take a raw `double` (3174) and compare ordinals come straight from Java (3885) | one `DepthConvention::REVERSED_Z` const (clear 0.0, compare GREATER_OR_EQUAL) referenced by pipeline *and* clear; no public signature takes a bare `f32` depth |

## 5. Acceptance tests (observable through the existing harness/log contracts)

| Unit | Mechanism (log line / counter) | Effect (harness) |
|---|---|---|
| C1/C2 | `dll-diag.log` exists at the resolved workspace path; `[dx12-val] session begin: adapter=… FL=…` and a `dll-diag-validation.log` inventory | factory `unit` tier green; `python factory/cli.py doctor --json` |
| C2 | `device: FL 12_2, DXR tier 1.0 (device5=1), mesh shader tier 1, VRS tier …, sampler feedback tier …` | title screen reached with the Rust DLL (PRODUCT §9.5) |
| C3 | start-up `dx12: … (D3D_FEATURE_LEVEL_12_X); <resource self-test result>` (`C:jni_bridge.cpp` 42–59) | atlas/font/HUD unchanged |
| C5/C6 | absence of `waitFence: TIMEOUT`, `dsv heap exhausted`, `srv heap exhausted`; `[dx12-flow] list-begin … slot=…` with `DX12_DBG_PASSFLOW=1` (`passFlowEnabled` 87) | 10-min soak: 0 DEVICE_REMOVED/HUNG (AGENTS §7.9) |
| C8 | pipeline create logging `createGraphicsPipeline … extraSrvRegs/extraUavRegs` (4250–4273) | no `setUniform(N) out of range` |
| C9 | draw-path counters; no foreign-root-signature DEVICE_HUNG after `ffx` | RR/NRC/FG runs stay alive |
| S1/S4 | `[dx12-hdr] config: mode=… paperWhite=203 nits`, `swapchain colour space set to 12`, `presentSurface: ok` | `bench.ps1 -Mode matrix` fps within noise of the committed baseline; HDR10 pixels on an HDR display |
| S3 | `[dx12-hud] composite ok #N: hud=WxH backbuf=WxH` and `[dx12-fsr] blit-path dispatch ok #N: src=857x482 out=1280x720` | HUD hearts/hotbar 0.00 % mismatch (as in §7.7) |
| H1 | `[dx12-hdr] surface format change … recreating swapchain` on toggle | toggling Windows HDR then resizing is stable |
| R1 | `DXR smoke: PASS …` | `dx12host` shader/RT self-test lane |

## 6. Open questions / spikes (blockers are marked ★)

1. ★ **Is the P33 async render thread worth porting?** (The P33 *bundle/executor* half is resolved:
   deleted 2026-12-14, `docs/P33-BUNDLE-DELETE-2026-12-14.md`; this question is about the live
   `async_render.rs` submitter.) It is ~470 lines of four-event state machine whose
   documented failure modes (`gAsyncOwnsPresent` double present, the async-timeout latch open in
   `docs/DX12-JAVA-AUDIT.md` §2.9) cost more debug time than the measured win. Plan: W2 ships synchronous
   submit; A/B against the oracle on `bench/scenarios/` with `-Determinism`; port C15 only on a
   measured win ≥ 3 %.
2. ★ **Resource lifetime model.** `flushPendingDeletes` + `gOpenListCount` + the 96 MB pool is the whole
   policy. Decide *before* `gpu::resource` freezes: `Arc<Resource>` + `Retire{queue_fence_value}` queue,
   or generation handles + a deferred queue. The pool must become a suballocator (each whole
   `CreateCommittedResource` is ≥ 64 KB + zero-init and was measured as the main-thread hotspot, 160–165).
3. **Can the `srvCpuHeap` mirror and the 262,144-slot SRV heap disappear?** CPU writes into a
   SHADER_VISIBLE heap are legal (already done for texel/strided SRVs, 5587–5637); the mirror exists for
   `CopyDescriptorsSimple` sources. If all descriptors are built in place, both the mirror and the
   out-of-proportion heap size go away — measure peak live descriptors first.
4. **Is `compositionMode` still needed?** DComp fallback exists because `CreateSwapChainForHwnd` returned
   `E_ACCESSDENIED` (Issue #11; `C:dx12_surface.cpp` 108–181, 588, 715, 795). It also disables FG. Retest
   on 26.4 + RDNA4; if unreproducible, drop it (~200 lines).
5. **Keep `readbackSurfacePixels`?** The BMP/ASCII dumpers die (§9) but the HDR texel decode
   (`hdrDecodeTexelToSdr8`) must live on as a diag test helper so HDR readbacks stay comparable to SDR.
6. **`hdrChooseSwapChainFormat`'s 2 s per-window cache** — confirm no consumer depends on the TTL once the
   decision belongs to `Surface`.
7. **Legacy `fg*` removal + ABI**: `J:Dx12Backend.java` 242 still pushes `frameGen`; the Rust export must
   exist and return "unsupported" rather than vanish, or the Java adapter NPEs on an old config file.
8. **`Map`-based upload path**: `mapBuffer`/`unmapBuffer` (1953/1989) return a raw pointer to a
   `NewDirectByteBuffer`; that is a lifetime-unsound API by construction. Spike a
   `write_buffer(&self, offset, &[u8])` + optional persistent-mapped ring, and keep the pointer API only
   in `redstone-native`.

## 7. Dependency-ordered porting sequence (device/state core)

Crate-level edges (compiler-enforced, no cycles): `diag` ← none; `gpu::{format,footprint,size}` ← none;
`gpu::{device,resource,barrier}` ← those; `gpu::{cmd,query}` ← resource; `gpu::pipeline` ← cmd +
`shaders`; `gpu::{surface,hdr}` ← cmd + device; `passes` ← gpu + shaders; `ffx` ← gpu (+ `ffx-sys`);
`abi`/`native` ← everything (boundary only, no logic).

1. `redstone-diag` + `redstone-gpu::{format, footprint, size, root_constants, depth_convention}` +
   `redstone-hdr` pure math — leaf units, no D3D12 calls, unit-tested (C1 subset, C3 maps, C4 math,
   H1 349–430).
2. `gpu::device` (C2) + `gpu::resource` (C3) + `gpu::barrier` (C4): the state tracker and the
   `BufferDesc`/`StrideBytes` contracts land here, before anything can create a buffer.
3. `gpu::cmd` (C5) + `gpu::copy` / `frame_views` / `render_pass` (C6) + `gpu::query` (C7).
4. `gpu::pipeline` (C8) + `gpu::draw_state` / `draw` / `descriptor_ring` (C9, C10) — depends on 2 and 3.
5. `gpu::adapter` (C12) + `gpu::swapchain`/`surface` (S1, S4) + `gpu::hdr` (H1) — depends on 3 (queue
   fences) and 2 (adapter).
6. `passes::blit` + `passes::hud_composite` (C13, S3) — depends on 4 and 5.
7. `ffx::upscale::present` (S2) behind `gpu::surface::present_hook` — depends on 6 and `ffx-sys`.
8. `gpu::async_thread` (C15) — last, only if §6.1 says yes.

## 8. Files that must be split during the port

| C++ file | Split into |
|---|---|
| `C:dx12_device.cpp` (7,480) | `gpu/{device,resource,barrier,cmd,copy,frame_views,render_pass,pipeline,draw_state,draw,query,adapter}.rs` + `diag/{log,validation,dred}.rs` + `passes/blit.rs` (C13) |
| `C:dx12_surface.cpp` (2,032) | `gpu/swapchain.rs` (creation/tier table/DComp), `gpu/surface.rs` (configure/acquire/present/teardown), `passes/blit.rs` + `passes/hud_composite.rs` (S3), `ffx/upscale/present.rs` (S2), `diag/readback.rs` |
| `C:dx12_device.h` (992) | one `types.rs`/`desc.rs` per module — the 992-line header is 5 unrelated declarations glued together |
| `C:dx12_raytracing.cpp` (1,305) | `dx12host/dxr_smoke.rs` only (R1); 566–1145 is deleted |
| `C:jni_bridge*.cpp` (14 files) | one `redstone-abi` module per feature (`device`, `cmd`, `surface`, `rt`, `ffx`, `diag`), no `pNN` names |
| `J:Dx12Device.java` (1,001) | pipeline cache → `Dx12PipelineCache`; limits/device info → `Dx12DeviceInfo` (Java-side only, out of Rust scope) |

## 9. Do not port (dead / superseded / out of product)

| Item | Cite | Why | Replacement |
|---|---|---|---|
| `SegmentedDescriptorAllocator` | `C:dx12_descriptor_allocator.{h,cpp}` (126/145) | **zero call sites** outside its own TUs (verified across all `.h/.cpp`) | `gpu::descriptor_ring` |
| `AsyncFenceManager` | `C:dx12_async_fence.cpp` (251) | **deleted 2026-12-14** — ported, then removed as an idle product path; the 42 exports are typed-failure stubs | ABI stubs only (`docs/P33-BUNDLE-DELETE-2026-12-14.md`); `gpu::fence::wait` remains the synchronous path |
| `MainCommandExecutor`, `BundleRecorder`, `PartitionedDescriptorAllocator` | `C:dx12_async_{executor,bundle,descriptor}.{h,cpp}` | **deleted 2026-12-14** — ported, then removed: the Java fast path that originally drove them was dead on 26.4 and the async path measured slower on different DLLs | ABI stubs only; product draws stay serial |
| Bespoke frame interpolation `fg*` | `C:dx12_device.cpp` 6618–7008 | superseded by FFX Frame Generation (`amd_fg`, `fgWrapped`) | `dx12SetFrameGenParams` is an implemented compatibility shim over AMD FG legacy knobs (§6.7) |
| DXR chess-box demo | `C:dx12_raytracing.cpp` 566–1145 | no Java caller; standalone-only (`dxrDemoStandalone` 1296) | delete; R1 smoke test is the capability proof |
| Debug readback/BMP/ASCII dumpers | `C:dx12_device.cpp` 5776–6131 | dev-loop-only; writes `dx12_dump_*.bmp` into the CWD | `diag/readback` texel decode only |
| NGX/DLSS init + capture | `ngxInitForDevice` call at `C:dx12_device.cpp` 1254 | non-goal, and a hard build dependency today (`PRODUCT.md` §6) | delete with the NGX tree; keep the shared depth/MV capture as `frame_capture` |
| Vestigial global frame RTV/DSV heaps | `gCtx.frameRtvHeap`/`dsvHeap`, created at `1361`/`1363`, checked at `1129` | **no allocation path reads them** — the per-context heaps replaced them in the ERROR 538 fix; 512 descriptors created and never used, and their mere existence re-invites the shared-counter bug | create only the per-context heaps |
| `.bak` translations | `C:dx12_surface.cpp.bak-precallback-fix`, `C:jni_bridge_p68.cpp.bak-20261209-water-shadow` | patch-stack artifacts | delete at cutover |

## 10. Sibling-manifest boundaries (resolved 2026-12-13)

The lead rulings are in `PORTING-MANIFEST.md` (the index). In short:

- **GPU contract:** `PORTING-MANIFEST-rt.md`'s `PORTING-MANIFEST-gpu.md` reference means **this
  `-core` file**; it is the device/heaps/PSO/`rebindOwnDrawState`/fence-ticket contract.
- **`dx12_surface.cpp` split (resolved):** L48–977 = `-core` → `redstone-gpu::{swapchain,surface}` (W2);
  L978–1247 = `-ffx` → `redstone-ffx::upscale::present` (W5); L1254–1768 = `-core`/`-support` split →
  `redstone-passes::{blit,hud_composite}` (W3). `-support` owns only the shader literals and the
  `[dx12-fsr]`/`[dx12-hud]` log-line string contracts; `-core` owns structure/state/fence/pass order.
- **`dx12_descriptor_allocator.{h,cpp}` (resolved): do not port.** It has zero call sites (verified
  across `native/`). Port descriptor-slot machinery from the per-context heaps + `pushDescriptors`
  instead; `-support` owns that detail and `-core` owns its placement/lifetime.
- Diagnostics are `-support`'s (`redstone-diag`). C1 here records only what `device.cpp` must *call* —
  call-site counters, the `DX12_DEBUG_LAYER` gate, `setObjectDebugName` — so the two files must not both
  implement a sink.
