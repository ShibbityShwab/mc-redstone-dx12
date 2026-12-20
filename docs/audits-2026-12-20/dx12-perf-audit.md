# DX12 renderer and pass-scheduling performance audit (2026-12-20)

**Status.** Read-only audit of commit `8c31d02` in the main workspace. No client was launched, no GPU lease was acquired, no process was killed, and no source file was edited. The only file written by this task is this report.

**Scope.** `renderer/crates/gpu/**` (device, queues, fences, descriptors, barriers, uploads, command lists, pipeline/PSO cache, descriptor heaps), `renderer/crates/passes/**`, `renderer/crates/rt/src/rtpso.rs`, `path_trace.rs`, `gbuffer.rs`, `materials.rs`, `lights.rs`, `accel.rs`, and the dispatch/material loops in `renderer/crates/native/src/state.rs`. Java material-grid capture is included only where it drives native work.

**Evidence labels.** `[MEASURED]` is a code/doc/artifact/log observation from this checkout or the workspace diagnostic log at audit time. `[CODE]` is a static implementation fact. `[HYPOTHESIS]` is an expected gain or bottleneck that requires the measurement described in the work item.

---

## 1. Summary

The highest-confidence D3D12 performance problem is **material streaming, not the settled static frame**. In one live session in the workspace `dll-diag.log` at audit time (the last session then, t≈0–334 s, with opt-in path tracing active), the renderer logged:

- **4,400** `[rt-materials] section grids:` updates; final/max **1,551** sections and average **885.2** sections logged per rebuild; summed section count **3,894,668**. Because `MaterialStore::rebuild` copies and re-hashes every grid on every `set_grid`, this is at least **15,952,560,128 cell visits** (3,894,668 × 4,096) in one session.
- **354** `[rt-materials] path-trace lookup uploaded` events, growing from 115 to 1,551 grid sections. Every upload allocates a fresh committed UPLOAD buffer and calls **`device.wait_idle(None)`** before swapping it in (`renderer/crates/rt/src/rtpso.rs:1195-1265`, waits at `:1204` and `:1252`). A full-queue drain happens roughly once per second on average during streaming, and much more often during load bursts.
- Java `Dx12RtScene.uploadMaterialGrid` scans 4,096 block positions with `getBlockState`, allocates `new int[4096]` and a `HashMap`, and crosses JNI on every solid/cutout and translucent section upload when `rtx_lights` or `rt_lighting` is enabled (`java-mod/.../Dx12RtScene.java:122,291,363-404`). This is a joint X-031/X-030 problem and is the trigger for the Rust storm.

The next highest-confidence costs are:

1. **Startup pipeline/shader compilation.** The last session logged **99** `createGraphicsPipeline ok` calls covering **85 unique keys**, first at **654.7 ms** and last at **9,728.6 ms** (a 9.07 s span; median inter-call gap 13 ms, p95 248 ms, max 4,370 ms). The persistent PSO library is implemented and proven on this host, but **disabled by default** (`DEFAULT_ENABLED=false`, `DX12_PSO_CACHE` unset). More importantly, `state::create_graphics_pipeline` runs **HLSL `D3DCompile` for both stages and DXBC reflection before** `pipeline_cache.get_or_create` (`native/src/state.rs:5496-5561`), so turning on the PSO cache skips driver PSO creation but not the CPU compiler work. Compute pipelines compile HLSL every time and have no persistent cache; RTPSOs/compute RT pipelines have no disk cache either.
2. **Per-frame descriptor churn and RR writeback copies in the path-trace route.** G-buffer rewrites 17 descriptors every frame; path trace rewrites 11 descriptors every frame. After RR, four full-resolution RGBA16F native outputs are copied back into caller targets (`state.rs:3875-3967`). At the observed 1715×964 render size, four copies move **50.45 MiB read + 50.45 MiB write ≈ 100.9 MiB/frame** in copy traffic alone, before barriers and descriptor work. How many ms that costs is **unmeasured** because there are no per-pass GPU timestamps.
3. **A single DIRECT queue.** There is no product COPY or COMPUTE queue, and the async worker is only a submission/present lane. Current log windows show `submitAvg≈74 µs` versus `presentAvg≈5.25 ms`; the submission worker is not the hot CPU cost, but without GPU timestamps this does not show whether the GPU is busy or merely serialized.

**Important correction to prior art.** `docs/PRIOR-ART-D3D12-2026-12-14.md` says enhanced barriers are unavailable without Agility. That is stale for this OS runtime. The live `[dx12-caps]` line at audit time reports `options12=yes enhancedBarriers=yes(runtime)`, `agility=off runtime=os`; `docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md` records the same host fact. Current code still records legacy barriers one at a time. Enhanced barriers are therefore a **capability-available but unmeasured** optimization, not a runtime blocker. Do not migrate blindly; first measure barrier cost and batch legacy calls.

---

## 2. Measured facts vs hypotheses

### 2.1 Measured facts

- **[MEASURED] Host capabilities.** Live line from the workspace `dll-diag.log` at audit time:
  `[dx12-caps] fl=12_2 sm=6.8 dxr=1.1 mesh=1 vrs=2 samplerFeedback=1.0 shaderCache=0x7F(single-pso,library,auto-inproc,auto-disk,driver-managed,control-clear,session-delete) cachePlan=library options12=yes enhancedBarriers=yes(runtime) relaxedFormatCasting=yes waveOps=yes wave=32..64 totalLanes=4096 … workGraphs=1.0 execIndirect=1.1 agility=off preview=off runtime=os gate=ok notes=none adapter="AMD Radeon RX 9070 XT"`.
  Queue timestamp frequency is **100,000,000 Hz** (100 MHz). A real D3D12 timestamp query heap is created by the client: `[dx12-native] query pool (real heap size=6 readback=48B)`.
- **[MEASURED] PSO library probe.** Latest recorded GPU probe run `factory/runs/RUN-20261214-172208-7a11c4` passed 51/51 probes; its `gpu_probe_gpu-pso-library.stdout.log` says: `open_us=400 reopen_us=399 first_us=5295 second_us=142 file=3861B first={hits=0 misses=2 stores=2} second={hits=2 misses=0 stores=0}`. This is a debug test binary and a trivial PSO, so absolute times are not client timings; it does prove the library persists and reloads PSOs on this host/driver. An earlier recorded run in `docs/STATUS.md:656-660` reported 38.7 ms first PSO → 0.15 ms second on a different probe/configuration.
- **[MEASURED] Current PSO cache is off.** No `[dx12-pso] library open` line appears in the audited session; `DEFAULT_ENABLED=false` (`renderer/crates/gpu/src/pso_cache.rs:142-147`). `Session::create` calls `PipelineCache::with_persistent_library` (`state.rs:1573`), but `PsoCacheConfig::from_env()` returns `enabled=false` when the env var is unset (`pso_cache.rs:330-342`).
- **[MEASURED] Startup pipeline observations.** In the audited last session: 99 `createGraphicsPipeline ok` lines / 85 unique `PipelineKey` pairs over 9.07 s. The gaps include world-load waiting, so this is not a pure compile-time total; it establishes how many pipeline creations occur on the first-use path and that the window extends to ~9.7 s.
- **[MEASURED] Material storm.** As above: 4,400 logged material-grid updates; sum of logged section counts 3,894,668; at least 15.95 billion cell visits in `MaterialStore::rebuild`; 354 path-trace material uploads from 115 to 1,551 sections; median gap 221.5 ms, p95 4,190.2 ms, max 15,969.8 ms. The log has no explicit wait-duration line, so the wait time inside `device.wait_idle(None)` is not directly measured yet; the number of blocking drains and the O(all-sections) rebuild work are measured.
- **[MEASURED] Current live rendering status.** The same session has `rt_path_trace` running at 1715×964 (`[rt-path-trace] dispatch ok` and `[rt-denoise] path-trace 4-signal dispatch ok` repeatedly), `[dx12-fg] uplift=2.00x`, `prepareFail=0`, HUD callback counters equal, and `[dx12-async] fallback=prev:0 none:4 fails=0/0 timeouts=0`. Near t=331.6 s: `submitAvg=74us presentAvg=5250us` over 37,200 frames. Thus present owns most of the async worker time; there is no direct GPU-busy measurement.
- **[MEASURED] Factory status.** `factory/gpu-probes.json` contains 51 Rust `#[ignore]` GPU probes (20 in the shader subset). `factory/runs/RUN-20261214-172208-7a11c4/report.md` shows 51/51 passed, 51 validation sessions, 0 errors/corruption, warnings `{820:28, 1008:61, 971:2}`, DRED armed 51/51. Latest smoke `RUN-20261220-194555-5f797e` passed 10/10. The GPU probe runner invokes `cargo test` without `--release`; e.g. `gpu_probe_gpu-draw-path-perf.stderr.log` shows the unoptimized debug binary. Do not quote probe CPU timings as production frame costs.
- **[MEASURED] Installed tooling (read-only filesystem check).** PIX `C:\Program Files\Microsoft PIX\2612.02\pixtool.exe` exists; PresentMon is installed via WinGet (`presentmon.exe`); `C:\Windows\System32\d3d12sdklayers.dll` is present (4.8 MB). No `RadeonDeveloperPanelCLI.exe` was found under `C:\Program Files\AMD` (RGP/RDTS unavailable). `factory/policy.json:243` records that the C++ dx12host/PIX sensors were deleted at W7 and replaced by the Rust GPU-probe lane; there is currently no automated PIX/RGP factory sensor.
- **[MEASURED] Debug draw-path probe.** Latest `gpu_probe_gpu-draw-path-perf.stdout.log`: 2,161.03 ns/draw push+draw (2.567 ms/frame at 1188 draws), 475.76 ns/draw push only, 1,663.64 ns/draw draw only, 2,922.98 ns/draw terrain shape (4 CBV+3 SRV), SRV-table difference 146.89 ns/draw, heap.reserve 48.82 ns, reserve+copy 313.13 ns, transition_buffer 22.47 ns. This was a **debug build**; its own test comment requires release for meaningful timings. Docs record the client residual after native optimization as `drawIndexed` ~2.22 ms Rust vs 1.24 ms C++; MDI batching measured ~3 flushes/frame, native ~0.20 ms, with the remainder Java/JNI side (`docs/STATUS.md:820-843`).

### 2.2 Code facts

- **`passes` is a stub.** `renderer/crates/passes/src/lib.rs` is 3 lines (`//! Raster/HUD/blit/LOD passes (W3).` plus `#![allow(dead_code)]`). There is no shared pass graph/scheduler; pass orchestration lives in `renderer/crates/native/src/state.rs`, `rt/src/*`, `ffx/src/*`, and `gpu/src/cmd.rs`.
- **Queue topology.** `Device` owns one direct `Queue` and one fence (`gpu/src/device.rs:460-478`). `create_direct_queue` sets `D3D12_COMMAND_LIST_TYPE_DIRECT` (`device.rs:1369-1388`); `Queue::create` can only create another DIRECT queue (`device.rs:393-429`) and has no product call site. `renderer/crates/native/src/async_render.rs:297-327` runs one worker for `Close + ExecuteCommandLists + Signal + Present`; the comment states one direct queue/one recording context and one submission lane. There is no COPY/COMPUTE queue, no async compute scheduling, and no cross-queue fence graph. Uploads (`CopyScratch`, RT scene uploads, material snapshots) and all compute/RT work are recorded into the same game direct list or submitted on the same queue.
- **Blocking waits.** Most `wait_idle` calls in `state.rs` are not per-frame: resize/teardown/prewarm/readback paths (`state.rs:151,338,590,2430,2559,7284,7851,10812`). `state.rs:2430` is RR route-switch context recreate; `state.rs:10812` is RR-output resize; `state.rs:7284` is external swapchain reconfigure. The per-revision hot wait is path-trace `upload_material_snapshot`; G-buffer material capacity growth also waits (`rt/src/gbuffer.rs:998-1026`), as do resize paths (`gbuffer.rs:1873`, `surface_class.rs:418`, `hand_denoise.rs:798`). `ResourceStateTracker` and `CommandContext::begin` only wait their own ring slot's prior submission (`cmd.rs:1626-1669`), with a Win32 event created/closed per `Fence::wait` (`fence.rs:146-179`).
- **Barriers.** `CommandContext::encode_barrier` calls `ResourceBarrier` with a one-element slice for every transition or UAV barrier (`cmd.rs:1973-2004`); `OwnedBarrier` clones/AddRefs the resource for the call and drops it afterwards (`cmd.rs:940-1009`). The state tracker is cleared at every list begin (`resource.rs:3191-3194`) and returns every non-COMMON tracked resource to COMMON at `end()` (`resource.rs:3277-3288`, `cmd.rs:1706-1727`); `end_render_pass` restores each attachment individually (`cmd.rs:2881-2912`). `BarrierQueue` explicitly documents the one-barrier-at-a-time oracle behavior (`resource.rs:3049-3054`) even though D3D12 accepts arrays. No `ID3D12GraphicsCommandList7::Barrier` or `D3D12_BARRIER_*` usage exists in `renderer/crates/**`; only legacy calls exist. Enhanced barriers are reported supported by the live OS runtime.
- **Per-frame descriptors / pass rebinds.**
  - `GbufferRuntime::frame` writes 11 texture/buffer SRVs + 6 texture UAVs each frame (`rt/src/gbuffer.rs:1634-1697`), calls `compute::dispatch` which sets descriptor heap, compute root signature, PSO, 60 root DWORDs, and both descriptor tables (`rt/src/compute.rs:331-350`), and leaves the ForeignDispatch guard on drop, invalidating draw state (`cmd.rs:1233-1259`). Transitions: present inputs to ShaderRead, outputs to UnorderedAccess, then all outputs to ShaderRead (`gbuffer.rs:1699-1717,1761-1765`).
  - `path_trace::dispatch` writes 2 acceleration-structure SRVs + 5 buffer SRVs + 4 texture UAVs = 11 descriptors every frame (`rt/src/path_trace.rs:279-348`), transitions four outputs to UAV, binds its own heap/root signature/CBV/two tables/state object (`path_trace.rs:350-396`), then transitions four outputs back to SRV.
  - In `state::rt_dispatch_path_trace` (`state.rs:3739-3992`), after the path-trace dispatch, RR writes four native-owned RGBA16F outputs; the code transitions those outputs, runs RR, transitions outputs to ShaderRead, then calls `copy_texture_to_texture` four times to copy RR outputs back into caller raw targets, transitions each copied target back to ShaderRead and also transitions raw targets back to ShaderRead at the end (`state.rs:3875-3967`). At 1715×964, one RGBA16F texture is 13,226,080 B; four = 52,904,320 B = 50.45 MiB. Read plus write = ~100.9 MiB per frame for this writeback alone, excluding barrier/descriptor overhead.
  - Path-trace material/lights/entity uploads happen in `rt_dispatch_path_trace` before the dispatch (`state.rs:3802-3828`). Material upload has a revision early-out after first upload; entity boxes upload every frame.
- **Uploads / allocation.**
  - `Texture::create` and `Buffer::create` only call `CreateCommittedResource` (`gpu/src/resource.rs:1231-1314,1535-1610`); there is no placed-heap/suballocator path.
  - `CopyScratch` (`gpu/src/cmd.rs:848-929`): per-list bump allocator of 1 MiB UPLOAD blocks; `reserve` calls `push_block` → fresh `Buffer::create`, and `CommandContext::end` moves every block to the retire queue (`cmd.rs:1731-1734`). No reuse across frames/lists. A request >1 MiB gets a dedicated committed block. Up to 3 list slots may be in flight.
  - `copy_buffer_to_texture` always transitions the destination back to COMMON after the copy (`cmd.rs:2259-2261`), even if more copies to the same texture follow in the same list. `Buffer::map` caches `mapped_base` but callers commonly call `unmap()` after each write (`resource.rs:1735-1771`), forcing a new Map next time.
  - `rt::accel` BLAS build: up to 24 builds/frame (`accel.rs:460-468`); each built section creates 4 committed resources: vertex UPLOAD, index UPLOAD, BLAS DEFAULT, scratch DEFAULT (`accel.rs:561-621`). TLAS rebuild (`accel.rs:653-748`) builds a descriptor Vec, writes the complete instance buffer via Map/Unmap, calls `GetRaytracingAccelerationStructurePrebuildInfo`, and issues `BuildRaytracingAccelerationStructure` with `PREFER_FAST_TRACE` every time it is dirty; water TLAS repeats this (`:839-952`). Static settled scenes stop rebuilding the TLAS; this is primarily a streaming/load cost.
- **PSO / shader compilation.**
  - `state::create_graphics_pipeline` parses the descriptor, calls `graphics::compile_stage("vertex",…)` and `compile_stage("fragment",…)` (`state.rs:5501-5513`), reflects extra registers (`:5516-5517`), and only then calls `pipeline_cache.get_or_create` (`:5561`). `compile_stage` executes raw `D3DCompile` every invocation (`native/src/graphics.rs:602-693`); no cache by source/stage. `reflect_extra_registers` calls D3DReflect (`graphics.rs:744-816`).
  - `create_compute_pipeline` compiles HLSL (`state.rs:5748-5755`) and calls `ComputePipeline::create(&session.device, &desc, &mut session.roots)` (`:5756-5765`) with no identity/disk cache. RT compute pipelines have their own `ComputePipeline::create` that also creates a PSO without disk persistence.
  - `PsoLibrary::open` supports the graphics `ID3D12PipelineLibrary` persisted file when `DX12_PSO_CACHE=1`; it checks shader-cache LIBRARY, `ID3D12Device1`, adapter LUID, driver/runtime/FL/SM/compiler/renderer headers (`pso_cache.rs:422-585`). `DEFAULT_ENABLED=false` (`:142-147`). When enabled, `store_graphics` calls `flush` on the first 8 stores and every 24 afterward (`:657-671,1060-1063`); `flush` does `Serialize`, `encode_cache_file`, and `atomic_write`, whose `file.sync_all()` runs synchronously on the pipeline-creation/render thread (`:703-755,1015-1043`).
  - `PipelineKey` identity cache and graphics-only variants remain valid. RTPSO/SBT/root-signature construction happen lazily once per pipeline or only on sun-cone changes (`state.rs:3357-3394,10663-10739`), not per frame; no per-frame SBT upload or PSO rebuild was found.
- **Descriptor heaps.**
  - `CbvSrvUavHeap::create` (`gpu/src/descriptor.rs:582-618`) creates 262,144 shader-visible slots plus same-size CPU mirror (`heap.rs:71-75`). Every `create_texture_srv/uav` writes both heaps (`descriptor.rs:688-753`). `DrawHeap::oracle` creates 4 × (131,072 sync + 24,576 worker) = 622,592 shader-visible slots (`pipeline.rs:2880-2920`, `heap.rs:101-119`), ~20 MiB. `SRV_CBV_UAV_HEAP_SLOTS*32` + mirror + draw ring ≈ 8 + 8 + 20 MiB ~= 36 MiB before RTV/DSV/sampler. Existing draw path caches push plans (`PushPlan`) and the last SRV table (`SrvTableCache`), and `CommandContext::push_descriptors` avoids recopying identical repeated textures (`cmd.rs:1068-1212,3075-3334`). The remaining descriptor allocation/mirror cost is mostly startup/memory, not proven steady-state frame cost.
- **Per-frame per-draw CPU allocations / JNI.**
  - `state::push_descriptors` allocates a `Vec<DrawBinding>` per call (`state.rs:6619`); the JNI bridge already uses reusable thread-local `PushScratch` and raw GetArrayLength (`bridge.rs:1362-1379,1487-1640`). `state::draw_indexed_batch` allocates four `Vec`s per call (`state.rs:6870-6873`) and walks the CBV-buffer array twice (address resolution then transitions, `:6874-6929`). `state::dispatch_compute` allocates a `Vec<u32>` for constants each call (`state.rs:5881`). These are small versus Java/JNI marshalling and were not individually timed; docs already identify the remaining ~1 ms/frame as Java/JNI bookkeeping after native MDI batching.
- **Lights/entity boxes.**
  - `LightStore::build_grid` (`rt/src/lights.rs:159-225`) allocates data (2048 f32 = 8 KiB), counts (4096 u32 = 16 KiB), indices (98,304 u32 = 384 KiB), and the combined grid Vec (~400 KiB) when lights are enabled and count>0. `state.rs:3813-3815` clones the whole payload each path-trace/radiance frame, and `PathTracePipeline::upload_lights` writes both buffers word by word via Map/Unmap (`rtpso.rs:1317-1345`). With `lights=0` (logged on this pose) early return means negligible cost. `upload_entity_boxes` always allocates a 516-float Vec, maps, and writes the entire buffer each frame even when boxes are empty/unchanged (`rtpso.rs:1168-1186`).
- **Timestamps.**
  - `Device` logs timestamp frequency and exposes `timestamp_frequency()`; `Queue` gets frequency at creation (`device.rs:391-445,901-904`). Real timestamp heaps exist in the client. But `query_raw::QueryHeap::write` uses `ForeignDispatch::begin` (`native/src/query_raw.rs:144-166`), which invalidates the draw-state cache on every timestamp write, and maintains `HashSet`s. `QueryHeap::read` (`:181-311`) creates a new allocator and command list, calls `ResolveQueryData`, executes, signals the device fence, and **blocks in `fence.wait(value, READBACK_WAIT=5 s)`** for each contiguous submitted span. `dx12GetTimestampNow` remains a stub returning 0 (`state.rs:9705-9712`). There is no per-pass renderer timestamp instrumentation today.

### 2.3 Hypotheses and what would settle them

| Hypothesis | Confidence | How to settle |
|---|---|---|
| Material snapshot/upload storm causes world-load and streaming hitches; settled static-pose fps benefit is small | High for hitch existence; medium for magnitude | Coalesce rebuilds + remove wait_idle, compare scripted fly/stream p99 frame latency and `wait_idle` counts; also compare static pose A/A. |
| Startup shader compilation dominates the 9 s pipeline-creation window and PSO cache alone will not remove it | High for compile path; magnitude unmeasured | Add phase timers around D3DCompile, D3DReflect, CreateGraphicsPipelineState; A/B `DX12_PSO_CACHE=1`; time-to-first-frame/all-pipelines across cold/warm launches. |
| RR writeback copies + per-frame descriptor writes cost measurable ms | Medium | GPU timestamps around path trace, RR, copy block, G-buffer; compare copy-removed variant. Arithmetic traffic is ~100.9 MiB/frame at 1715×964. |
| Single direct queue serializes independent GPU work enough to matter | Low until measured | Per-queue timestamp tracks + PIX/RGP; look for queue idle bubbles and disjoint pass critical paths. |
| Enhanced barriers reduce flush/stall cost on RDNA4 here | Unknown | Barrier count + PIX/timestamps legacy vs capability-gated enhanced on same DLL and pose; accept only beyond A/A spread. |
| Descriptor mirror/heap footprint is an actual frame cost | Low | Peak live-slot counters, startup view-creation timing, memory working set; likely memory/startup only. |

---

## 3. Prioritized work items

### X-033.1 — Per-pass GPU timestamp ring + CPU phase counters (prerequisite; P1)

**Files:** `renderer/crates/gpu/src/device.rs`, `renderer/crates/gpu/src/cmd.rs`, `renderer/crates/native/src/query_raw.rs`, `renderer/crates/native/src/state.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/path_trace.rs`.

**Change.** Add an opt-in profiling ring owned by the session: one timestamp query heap per in-flight slot, short `EndQuery(TIMESTAMP)` markers around G-buffer, path trace, RR 4-signal, each RR writeback copy, FSR/FG blit/HUD, and list beginning/end. Record on the frame list; resolve into a readback slot when that frame's fence is known complete, and read the *previous* completed frame asynchronously. Do not reuse the existing one-shot `QueryHeap::read` (allocator+list+submit+fence wait per read, up to 5 s) and do not use the `ForeignDispatch`-based write path in the hot frame if it invalidates draw state; instead add a query method on `CommandContext` that writes `EndQuery` without invalidating. Add CPU timers/counters around JNI decode, descriptor writes, barriers, copies/uploads, `CreateGraphicsPipelineState`, `D3DCompile`/`D3DReflect`, and waits. Emit one machine-readable report.

**Expected gain.** No direct FPS change; decides which optimization below is real and supplies the before/after gate for X-030. Without this, the single-queue/barrier/mirror-copy gains are speculation.

**How to measure / acceptance.** One opt-in command/bench run at a fixed pose, foreground, >=3 same-binary interleaved repeats; report median/spread percentile per pass and frame plus counts of barriers, descriptor writes, copies, material rebuilds/waits, and allocations. No blocking `wait_idle` or blocking query read inside the recorded frame; zero added validation errors under `DX12_DEBUG_LAYER=1`/DRED; measure profiler-on/off A/A. Cross-check one capture with installed PIX `pixtool` and PresentMon; RGP is unavailable unless RDTS is installed.

**Risk.** Medium-low. Query write invalidating draw state is a performance bug; query/readback lifetime must span the 3-slot ring; debug-layer ERROR 1319 for unwritten query slots requires submitted-span tracking.

### X-030.1 — Coalesce/incrementalize material store; remove full snapshot rewrite and path-trace device drains (P1)

**Files:** `renderer/crates/rt/src/materials.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/native/src/state.rs`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtScene.java`.

**Change.** Make `MaterialStore` mutation incremental: keep a stable sorted section-index map, patch only the changed 16 KiB grid/flags in the CPU snapshot (or mark dirty and rebuild at most once per frame during upload), and update only the affected section-hash entry; stop rebuilding every grid inside every `set_grid`. For G-buffer, upload only changed section ranges to per-ring material buffers instead of rewriting every buffer on every revision. For path trace, replace the new committed buffer + `device.wait_idle(None)` swap with triple-buffered/per-set material storage or fence-retired buffers; never drain the whole queue. On Java side, cache a node's 4,096 block ids and upload only when changed/once per node, avoid allocating `new int[4096]` and a `HashMap` per layer; leave the existing `rtx_lights`/`rt_lighting` gate in place.

**Expected gain.** Removes **354 full-queue drains** and at least **15.95 billion cell visits** observed in one session; should eliminate world-load/chunk-streaming hitches. Settled static-pose FPS gain may be near zero—do not sell it as steady-state fps.

**How to measure / acceptance.** Instrument `rt.materials.revision`, `rt.material.rebuild.cells`, `rt.material.path_trace.upload`, `wait_idle` reason counters. On the same scripted fly/stream benchmark: zero `wait_idle` from material path; per-frame rebuild only when dirty; cumulative rebuilt cells drops from billions to near changed-byte work; CPU phase time and p99 frame latency improve beyond A/A spread; static pixel/mask parity within existing gates; validation clean. Add unit tests for add/remove/table rebuild/duplicate-id/hash consistency after incremental updates.

**Risk.** Medium-high. Incremental hashes/grids can desync from `MaterialStore` lookup. G-buffer material buffers are single copies shared by all three descriptor sets—in-place overwrite while an older frame is in flight is a tearing hazard; make them ringed/fenced. Path-trace old buffer drop must be protected by submission fences, not CPU scope.

### X-030.2 — Cut startup shader-compile/PSO cost; enable PSO cache after measured A/B (P1 startup)

**Files:** `renderer/crates/gpu/src/pso_cache.rs`, `renderer/crates/gpu/src/pipeline.rs`, `renderer/crates/native/src/graphics.rs`, `renderer/crates/native/src/state.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/compute.rs`.

**Change.** (1) No-code first: controlled same-DLL client A/B with `DX12_PSO_CACHE=1` vs unset, capturing time-to-first-frame, pipeline creation counts/timers, and `[dx12-pso]` hit/miss stats. (2) Move PSO cache flush off the render thread or defer the first 8 eager flushes until after startup; currently each early store can synchronously `Serialize` + `atomic_write` + `file.sync_all`. (3) Add an in-process compiled-stage cache keyed by stage/target/source hash/compiler version so repeated `createGraphicsPipeline` and `createComputePipeline` source pairs skip D3DCompile and D3DReflect; consider source-hash DXBC cache on disk. (4) Add persistent compute PSO support (the graphics library has no compute entry equivalent), and only then consider RTPSO/prewarm. (5) Keep the existing `PipelineKey`/`PsoCacheVersion` identity semantics; do not key by name.

**Expected gain.** Reduce the measured 99-call, 9.07 s startup/first-use window and stutter; probe proved 5.295 ms → 0.142 ms for a trivial PSO in debug and a real library hit on this driver. Steady-state fps should not change.

**How to measure / acceptance.** Phase timers around parse, D3DCompile, D3DReflect, root signature, CreateGraphicsPipelineState, CreateComputePipelineState, library load/flush; cold vs warm launches >=3 repeats, same DLL A/B; `[dx12-pso]` open/hit/miss/store/flush counters; image parity/no missing pipelines; PSO probe validation clean. Report debug-probe and in-client timings separately.

**Risk.** Medium. Cache invalidation must include renderer build/source hash/compiler version for new DXBC cache; synchronous flush can worsen first-draw stutter; duplicate/evicted pipeline handles and deferred PSO destruction must preserve cache semantics; PSO library thread-safety caveat (render thread only).

### X-030.3 — Remove redundant per-frame G-buffer/path-trace descriptor writes and RR writeback copies (P1)

**Files:** `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/path_trace.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/compute.rs`, `renderer/crates/native/src/state.rs`.

**Change.** Cache per-ring-set descriptor entries for G-buffer (17 views/frame) and path trace (11 views/frame): rewrite only when resource/view/address changes (e.g. TLAS ring slot advances); keep material/light/guide/output descriptors persistent for the set lifetime. Remove the four full-resolution RR writeback copies if FFX can target caller-owned outputs directly, or expose/consume native outputs in the composite rather than copying back. Where copies remain, keep source in CopySource and destination in CopyDest across all four, batch the eight transitions and issue together; avoid CopyDest→COMMON→ShaderRead round trips inside one list.

**Expected gain.** Removes 28 `Create*View` calls per frame and ~100.9 MiB/frame of copy traffic at 1715×964; likely small-to-moderate CPU and GPU savings. Measure before prioritizing further.

**How to measure / acceptance.** Counters for descriptor writes per pass and transition barriers; GPU timestamps for path trace, RR, writeback block, G-buffer; images/four RR signals within existing gates; resources survive 3 in-flight slots; validation clean including UAV hazards. Target descriptor writes/frame → 0 once cached; writeback removed or one batched path; GPU interval improvement beyond A/A spread.

**Risk.** Medium-high. Stale descriptor cache can bind the wrong texture/TLAS; the RR four-signal/reapply contract is under correctness work (R-002) so do not alias outputs into consumers without confirming FFX's distinct input/output expectations; keep required explicit hazards even when batching transitions.

### X-030.4 — Persistent per-slot upload ring, batched texture uploads, and avoid committed-resource churn (P1/P2)

**Files:** `renderer/crates/gpu/src/cmd.rs`, `renderer/crates/gpu/src/resource.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/rtpso.rs`.

**Change.** Replace per-list `CopyScratch` allocation/retirement with one persistent bounded staging ring per command-context slot (high-water-sized ≥1 MiB blocks); reuse a block only after the fence of the submission that referenced it. Keep a destination texture in COPY_DEST across consecutive uploads to the same texture and transition once at batch end. Keep UPLOAD buffers persistently mapped where ownership permits (Buffer already caches `mapped_base`; remove per-write Unmap where safe). Move RT BLAS/TLAS vertex/index/scratch uploads to reusable/placed memory; retain committed fallback for AS/FFX/swapchain. Longer term add a placed-resource suballocator (wgpu-hal/D3D12MA pattern; `gpu-allocator` windows-version skew needs a shim/fork) with deferred frees through the existing retire queue.

**Expected gain.** Fewer `CreateCommittedResource`/`Map`/transition/driver allocation calls during uploads and world load. Quantify with counters before claiming fps.

**How to measure / acceptance.** Counters `gpu.cmd.copy_scratch.block`, `gpu.buffer.created`, `gpu.texture.created`, `gpu.buffer.map/unmap`, `gpu.cmd.copy.repack`, `gpu.cmd.copy.to_texture`, `gpu.cmd.barrier.transition`; scripted load/fly and static poses. Staging blocks/frame trend to zero after warm-up; CPU upload phase/GPU copy timestamps improve; query `QueryVideoMemoryInfo` budget; debug-layer validation clean and no resource freed while in flight.

**Risk.** Medium-high. Slot reuse must wait the correct fence across shared contexts; upload heaps cannot transition; COPY_DEST batching must flush before SRV/RTV use; placed heaps require `GetResourceAllocationInfo` 64 KiB/texture alignment and deferred free.

### X-030.5 — Evaluate COPY queue and async COMPUTE overlap (P2 conditional)

**Files:** `renderer/crates/gpu/src/device.rs`, `renderer/crates/gpu/src/cmd.rs`, `renderer/crates/native/src/state.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/path_trace.rs`.

**Change.** Only after X-033.1 shows serialized GPU work: add a dedicated COPY queue + fence for texture/BLAS/TLAS uploads/readbacks, and evaluate a separate COMPUTE queue for genuinely independent work (non-blocking acceleration-structure builds or future independent denoise/training work). Keep explicit cross-queue fences and preserve FFX/swapchain ownership. Gate behind a flag with direct-queue fallback.

**Expected gain.** Potential overlap of copy/build work with compute/ray tracing; zero if dependencies serialize the passes or GPU is saturated. Do not implement before timestamps show headroom.

**How to measure / acceptance.** Per-queue GPU timestamps/cross-queue waits; same-pose A/B shows lower frame GPU interval without image change; validation/DRED clean; direct fallback proven. Do not move RR/path trace to async compute until their input/output dependencies and FFX queue behavior are verified.

**Risk.** High. Cross-queue resource state/lifetime hazards, more fences, FFX internal submissions may use the caller queue and not be designed for external migration.

### X-030.6 — Batch legacy barriers, then capability-gate enhanced barriers hot paths (P2 after measurement)

**Files:** `renderer/crates/gpu/src/cmd.rs`, `renderer/crates/gpu/src/resource.rs`, `renderer/crates/gpu/src/caps.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/rt/src/path_trace.rs`.

**Change.** First batch adjacent independent legacy transitions into arrays: end-of-list restore (`cmd.rs:1706-1727`), render-pass attachment restore (`:2881-2912`), G-buffer input/output transitions, path-trace/RR copy block transitions. Then add a capability-gated enhanced-barrier encoder using `ID3D12GraphicsCommandList7::Barrier` with explicit SYNC/ACCESS/layout only where useful (texture output transitions, UAV→SRV), enabled by env flag when `caps.options12.enhanced_barriers` (live host yes) and defaulting legacy until proven. Keep legacy fallback and existing tracker/COM-ref tests.

**Expected gain.** Fewer D3D12 calls/driver barrier batches; GPU effect unknown—barrier cost may be small. Review `gpu.cmd.barrier.transition/uav` counters and per-pass timestamps first.

**How to measure / acceptance.** Barrier counters + GPU timestamp/frame comparison under `DX12_DEBUG_LAYER=1`; validation clean, no missing content/device loss; legacy-vs-enhanced same DLL A/B accepted only above noise. Preserve the 64-byte/COM-ref/barrier-legality tests.

**Risk.** Medium-high. Enhanced barrier sync/access/layout semantics differ, COMMON promotion/aliasing rules differ; cross-submission state persistence needs fence proof; batching legacy arrays is legal only when no intervening use exists—watch RAW/UAV hazards.

### X-030.7 — Cache path-trace light grid/entity uploads and remove payload clones (P2 conditional)

**Files:** `renderer/crates/rt/src/lights.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/native/src/state.rs`.

**Change.** Cache packed LightData/LightGrid by (light-store revision, quantized camera cell/position) and re-upload only on change; reuse Vec scratch or write directly to persistently mapped per-set buffers; stop cloning the entire `LightPayload` each frame (`state.rs:3813-3815`). For entity boxes, skip allocation/map when unchanged/empty and reuse one buffer. Current logs report `lights=0` on this pose/session; gain is conditional on a `lights>0` scene.

**Expected gain.** With lights>0, removes roughly 0.8 MB/frame heap churn (8 KiB data + 16 KiB counts + 384 KiB indices + ~400 KiB grid + clone) and ~400 KiB/frame upload; with lights=0 only ~2 KiB entity-box Vec/map per frame remains.

**How to measure / acceptance.** Counters `rt.lights.uploads`, uploaded bytes/frame, allocations; fixed-camera static-light pose GPU timestamps and CPU phase time; `lights>0` outputs unchanged; validation clean.

**Risk.** Low-medium. Camera quantization can pop lighting at cell boundaries; per-set buffers must preserve earlier in-flight data; clear stale boxes when input becomes empty.

### X-030.8 — Shrink descriptor footprint: lazy CPU mirror and chunked/growable heaps after measuring peaks (P2)

**Files:** `renderer/crates/gpu/src/descriptor.rs`, `renderer/crates/gpu/src/heap.rs`, `renderer/crates/gpu/src/pipeline.rs`.

**Change.** Measure peak live SRV/UAV and push-ring slots first. Then make the CPU mirror lazy or write staged descriptors directly into the push-ring destination, eliminating the second `CreateShaderResourceView`/`CreateUnorderedAccessView` for views that never serve as `CopyDescriptorsSimple` sources; replace 262,144-slot monolithic heaps with demand-driven fixed-size chunks (wgpu-hal range allocator pattern, retaining `CpuReadableDescriptor` and NULL-tail contracts). Consider shrinking the 622,592-slot draw ring only after peak-slot data shows headroom.

**Expected gain.** Saves ~16 MiB descriptor memory for the two main heaps (~36 MiB descriptor memory total before RTV/DSV/sampler) and reduces view-creation startup CPU; expected no steady-state per-frame effect once descriptors are cached.

**How to measure / acceptance.** Instrument `srv_heap.live/capacity`, `draw_heap.slots_used`, `create_texture_view` calls and peaks across a busy world; A/B memory and startup; existing ERROR 538/654/690 tests clean; no black GUI/atlas exhaustion.

**Risk.** Medium. Removing mirror without converting every push texture path triggers ERROR 654; chunking can regress exhaustion behavior; shrinking push ring can break unusually large lists.

---

## 4. Quick wins

1. **Run a same-DLL client A/B with `DX12_PSO_CACHE=1` first** (no code change); verify `[dx12-pso]` hits before changing defaults. Expect startup/first-use improvement, not steady fps.
2. **Add a dirty flag to `MaterialStore` and rebuild once per frame** (or incrementally per section) instead of inside every `set_grid`; targets the measured 4,400 full rebuilds / 15.95 billion cell visits.
3. **Replace `device.wait_idle(None)` in `PathTracePipeline::upload_material_snapshot`** with fence-retired/triple-buffered upload; removes the 354 full GPU drains seen in one session.
4. **Skip `upload_entity_boxes` allocation/map when empty/unchanged**, and avoid cloning the whole `LightPayload` every frame in `rt_dispatch_path_trace`; low-risk path-trace cleanup.
5. **Batch adjacent `ResourceBarrier` transitions into arrays** for render-pass end, end-of-list restore, G-buffer outputs, and path-trace/RR copy blocks; keep legacy default and validate under debug layer.
6. **Persist fence events instead of `CreateEventW`/`CloseHandle` on every `Fence::wait`** (`renderer/crates/gpu/src/fence.rs:146-179`); low-risk when the 3-slot ring actually back-pressures the render thread.
7. **When enabling PSO cache, defer/serialize eager flushes off the render thread** (avoid first 8 synchronous `file.sync_all` writes during startup pipeline creation).
8. **In `state::draw_indexed_batch`, reuse scratch arrays across flushes** instead of four `Vec`s per call and avoid the duplicate CBV lookup pass; modest Java/JNI-dispatch cleanup (`state.rs:6870-6929`), behind the existing MDI client correctness gate.

---

## 5. Non-findings / things not to waste effort on yet

- **No per-frame SBT uploads or RTPSO rebuilds found.** SBTs and root signatures are built once per pipeline; only sun-cone parameter changes rebuild mask/radiance pipelines. SBT/root-signature cost is not a top bottleneck.
- **No per-frame frame-buffer readbacks found on the hot path.** Stats readbacks (`rt::stats`, mask/guide stats) are one-shot/diagnostic; the path-trace material buffer swap is the blocking wait that matters.
- **Persistent `update_material_snapshot` already early-outs on unchanged revision.** The problem is the number of revision changes during streaming and the full rebuild/drain on each change, not constant per-frame work when the world is settled.
- **The existing draw-state/push-plan/SRV-table cache is real.** Do not redo it. Client residual is documented as Java/JNI-side after the native MDI batch; backend work here should first target the measured material storm, startup compiler path, and path-trace/RR hot path.
- **Enhanced barriers are available but not automatically faster.** Keep legacy as default until a measured, validation-clean A/B exists.

---

## 6. Reproduction / measurement protocol used for recommendations

- Fixed-pose GPU timestamps: median and spread over >=3 same-binary interleaved launches, foreground/unoccluded, record `enableVsync`, `maxFps`, HDR format/state, warmup, DLL hash, scenario hash (guardrails in `docs/PERFORMANCE-GUARDRAILS-2026-12-14.md`). Treat sub-A/A-spread changes as inconclusive.
- Material/streaming lane: scripted camera fly/chunk-load sequence with `wait_idle` reason counters and `rt.material.*` rebuild/upload counters; report p50/p95/p99 frame time and CPU phase time; verify static pose separately.
- Validation/DRED gate: `factory` GPU/shader tiers already provide 51/51 probes, validation-log audit, DRED. Because those probes run debug binaries, run release-mode microbenchmarks separately for CPU timing claims. PIX (`pixtool.exe`) and PresentMon are installed; RGP/RDTS is not present, so no RGP claim is possible without installing it.
