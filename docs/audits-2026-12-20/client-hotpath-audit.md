# Client / Java hot-path and presentation-pacing audit — 2026-12-20

Read-only audit. No files were edited, no client was launched, no build was run, no lease was acquired, and no process was touched. Scope: `java-mod/src/main/java/com/xgdt/dx12/**`, with focused reading of `Dx12RtShadowDriver`, `Dx12PathTracePass`, `PathTraceEntityCapture`, `Dx12Backend`, `Dx12RenderPassBackend`, `Dx12CommandEncoderBackend`, `Dx12ShaderPackRenderer`, `Dx12GpuSurface`, `Dx12BenchEntrypoint`, config, mixins, and the native presentation/readback code needed to explain Java-visible costs.

The report separates:
- **Measured facts**: read from files/artifacts in this audit (line references and existing bench rows).
- **Prior measurements**: quoted from existing docs, not re-measured here.
- **Expected impact / hypotheses**: mechanism-based estimates that require profiling or paired benchmarks before being claimed as wins.

## Summary

Highest-value opportunities, in order:

1. **Stop the recurring blocking reflection-stats readback.** `Dx12RtShadowDriver.maybeDumpReflectionStats()` has no completion latch, so with `rtx_reflections=1` it calls `dx12RtReflectionStats()` at frames 60, 180, 300, … forever. Native `band_stats` → `read_rows` executes `device.wait_idle(None)`: a full GPU drain on a recurring cadence. Contrast `maybeDumpRadianceStats()`, which sets `radianceStatsCompleted`.
2. **Build the camera block once per frame.** `buildCameraBlock()` is invoked separately by G-buffer, RR/hand, and (when applicable) NRC. Each call advances `prevViewProj`, so the hybrid G-buffer + RR dispatch receives `prevViewProj == viewProj`. Native hand denoise already documents and works around this; native RR (`state.rs:2283-2289`) passes block `prev_view_proj` directly into `RtDenoiseCamera.with_history`. This is both wasted CPU/allocation and a motion-reprojection correctness hazard.
3. **Make presentation pacing observable in the benchmark.** Rows count only `LevelRenderEvents.END_MAIN` frames as `fps`; they do not record presented frames/FG uplift, vsync/present mode, HDR state, focus, minimisation, or occlusion. Existing recent rows at **28.20 fps** and **132.68 fps** are both `fpsValid=true` with no warnings. Until these fields and a foreground/unoccluded capture policy exist, throughput A/Bs can encode desktop state rather than renderer changes.
4. **Finish the descriptor-allocation cleanup in `Dx12ShaderPackRenderer` and its callers.** `Dx12RenderPassBackend` already reuses descriptor scratch arrays (prior audit §2.1 fixed there), but `Dx12ShaderPackRenderer.pushDescriptors()` still allocates six arrays on every call, and shader-pack/RT/path-trace callers allocate `List.of` + `Dx12TextureRef` records every draw.
5. **Remove per-pass shader-pack allocations and duplicate camera/matrix work.** `writeUniforms()` allocates matrix scratch, calls `levelProjection()` (which allocates a `PoseStack`), and calls `ShaderPackManager.settingValues(24)` (ArrayList + Setting records + float array) every pass. `execute()` builds a pass list, texture-name set and pipeline-key `StringBuilder` every frame.
6. **Stop doing the path-trace history copy when it cannot be used, then eliminate the stationary copy.** `Dx12PathTracePass.run()` copies the full RGBA16F linear result into history even when `wantHistory=false` (which is the normal case while the camera moves because `historyContinuous()` requires exact camera/frame continuity). Ping-pong would remove the stationary copy too.

Default-path caveats (so low-value noise is not chased):
- Normal gameplay does **not** poll config files per frame or log per frame. Config getters are plain fields. The sun-cone/NRC pollers read once, self-disable when their diagnostic key is absent, and only poll at 1 Hz when explicitly enabled (`rt_sun_cone_live=1`, `nrc_live=1`).
- Verbose readbacks (`dx12ReadbackTexturePixels`, atlas/lightmap dumps, mask series) are gated by `DX12_LOG_VERBOSE` or occur once during warm-up; they will distort any benchmark that enables them.
- Leftover `CameraUpdateDebugMixin`, `FogRendererUpdateDebugMixin`, `LevelRendererPrepareChunksDebugMixin` still reflect + `printf/flush` every 60 calls unconditionally; small but removable.
- `Dx12RenderPassBackend`'s six-array per-draw bug and `Dx12CompiledRenderPipeline`'s per-bind `flattenUniforms` bug from `docs/DX12-JAVA-AUDIT.md` are already fixed in current code; do not re-report those forms.

## Measured evidence

### Existing bench artifacts (read-only parse)

- `bench/matrix-factory-smoke-RUN-20261220-193748-6cf41f.jsonl`: `fps=28.198199`, `seconds=2.659744`, `fpsValid=true`, `warnings=[]`, `warmupFrames=120`, `sampleCount=3`.
- `bench/matrix-ptfast-1440.jsonl`: `fps=132.681682`, `seconds=0.59541`, `fpsValid=true`, `warnings=[]`, `warmupFrames=120`, `sampleCount=3`.
- Row keys are: `schema, mode, runTag, instance, index, id, timestamp, wallSec, frames, fps, fpsValid, seconds, poseRequested, camPose, playerHealth, playerAlive, yaw, pitch, sunRequested, worldTime, sunDeg, warmupFrames, sampleCount, sampleStride, settle, scene, maskRaw, maskHand, maskResolved, radiance, rt, built, effectiveConfig, build, capture, warnings`. There is no `enableVsync`, `presentedFrames`, `hdrStatus`, `focus`, `occlusion`, or `maxFps` field.
- The 132.68 fps row used a 0.595 s window (the high-rate rows are short-window samples).

Prior measured context (not re-run here): `docs/PERFORMANCE-GUARDRAILS-2026-12-14.md:21-73` records that the bench defaulted `MaxFps` to 120, never wrote/recorded `enableVsync`, and that row fps is rendered frames, not presented frames. `docs/RT-RESUME-2026-12-20.md:114-116` and `docs/PRIOR-ART-GI-RT-2026-12-20.md:166` record 28–115 fps swings at the same 720p smoke settings with foreground/occlusion on the FIFO swapchain as the suspected cause.

### Confirmed source facts

1. **Recurring blocking reflection readback**
   - `Dx12RtShadowDriver.maybeDumpReflectionStats()` (3610-3632) computes `since = frameIndex - reflectionStatsFrames` and returns only when `since < 60 || (since % 120) != 0`; it never sets a `completed` flag. `tryReflections()` calls it whenever `rtx_reflections=1` (979-981, 3590-3608).
   - Native `state.rs:4002-4040` (`rt_band_stats`) → `redstone_rt::stats::band_stats` (`renderer/crates/rt/src/stats.rs:369-384`) → `read_rows` → `device.wait_idle(None)` (`stats.rs:256`). Each probe also allocates a readback buffer and temporary command context.
   - `rtx_reflections` defaults to 0 (`Dx12Config.java:236`), so this is an opt-in-path bug, not default gameplay.

2. **Camera block double-build / RR previous-view matrix**
   - `buildCameraBlock()` is called at `Dx12RtShadowDriver.java:1640` (inside `tryGbuffer`), `1423` (inside `tryDenoise`), `1704` (inside `tryHandDenoise`), and `3138` (inside `tryNrc` only when neither denoiser ran).
   - `buildCameraBlock()` writes `this.prevViewProj` into the block (`1791-1797`) and then sets `this.prevViewProj.set(viewProj)` at the end (`1815`). A second call in the same frame therefore puts the current matrix in the block's `prevViewProj` slot.
   - Native `renderer/crates/rt/src/hand_denoise.rs:352-359` explicitly documents this double-call and keeps its own `last_view_proj` to work around it. Native `renderer/crates/rt/src/state.rs:2283-2289` passes `block.prev_view_proj` directly into `RtDenoiseCamera.with_history` for Ray Regeneration, and `rayregen.rs:3294` copies it into constants.
   - `writeUniforms()` independently calls `levelProjection()` twice (`Dx12RtShadowDriver.java:2001,2033`) and allocates `float[16]`, `Matrix4f` objects and vectors at `1998-2055`.
   - `Dx12ShaderPackRenderer.levelProjection()` (`1068-1070`) creates `new Matrix4f(...)` and `applyCameraBob()` (`1076-1118`) creates `new PoseStack()` on every call.

3. **Presentation state is invisible to Java benchmark rows**
   - `Dx12BenchEntrypoint.onInitializeClient()` (`228-232`) increments `frames` only on `LevelRenderEvents.END_MAIN`. `tickFps()` (`1089-1113`) computes `fps = rendered frames / seconds`; `finishScenario()` (`1376-1445`) writes it with `fpsValid`.
   - `Dx12GpuSurface.present()` (`303-347`) calls `dx12PresentSurface(handle)` (345) and gets no status. `configure()` (`93-114`) only logs the chosen mode. `Dx12GpuSurface` does not expose counters for Presented/Skipped/Occluded.
   - Native `renderer/crates/gpu/src/surface.rs:1577-1583` maps FIFO → `Present(1,0)` and MAILBOX → `Present(1,DXGI_PRESENT_DO_NOT_WAIT)`; `surface.rs:1604-1607` marks `DXGI_STATUS_OCCLUDED` suboptimal and only writes evidence; `native/src/state.rs:7405-7441` records outcome/status then returns `Ok(())`. The Java row cannot tell whether Present succeeded, was occluded, or was dropped.

4. **Descriptor scratch still allocates in `Dx12ShaderPackRenderer`**
   - `Dx12ShaderPackRenderer.pushDescriptors()` (`1301-1347`) allocates `types`, `buffers`, `offsets`, `lengths`, `texelFormats`, `views` at `1305-1310` on every call. `Dx12RenderPassBackend` already has grown scratch fields at `141-152` and uses them at `722-738`, so that prior finding is fixed only there.
   - Callers add per-frame `List.of(...)` + `new Dx12TextureRef(...)` records: `Dx12RtShadowDriver.java:1201-1236` (hybrid composite), `3508,3521-3535` (`trySkyReplace`), `Dx12PathTracePass.java:531-543,574-576` (two draws per frame), and `Dx12ShaderPackRenderer.java:374-377,401,423` (one per pass/input).
   - `Dx12RtShadowDriver.tryPathTrace()` allocates a fresh `Dx12PathTracePass.Frame` every frame (`1554-1600`).

5. **Shader-pack per-pass / per-frame allocation**
   - `Dx12ShaderPackRenderer.execute()` creates a new `passes` ArrayList (`280-285`), runs `passes.stream().anyMatch(...)` (`298`), scans inputs for `history_color` (`316-322`), and `uploadPackTextures()` builds a `LinkedHashSet` and substrings names every frame (`821-842`).
   - `pipelineFor()` allocates `int[] inputTypes` and a `StringBuilder`/String key every pass (`1175-1190`), even on a cache hit.
   - `writeUniforms()` allocates `float[16]`, a `Matrix4f viewProj`, an inverse matrix and calls `levelProjection()` every pass (`1015-1033`); `capturePreviousCamera()` calls `levelProjection()` again at frame end (`448-463`).
   - `writeUniforms()` calls `ShaderPackManager.settingValues(MAX_OPTIONS)` every pass (`1034-1037`). `settingValues()` (`ShaderPackManager.java:223-230`) calls `currentSettings()` (`208-220`), which allocates an `ArrayList`, and creates a new `ShaderPack.Setting` record per setting; `getSetting()` uppercases the option name through `option.toUpperCase(Locale.ROOT)` at `196`.
   - `dispatchComputePass()` allocates arrays for bindings/constants per compute pass (`613-652`), and `ssboList()` allocates a list + `SsboBinding` records each pass with buffers (`692-702`).
   - `LOGGER.debug("...", pass.name(), pipeline, pass.inputs())` at `386-387` has 3 arguments, which uses the varargs overload; harmless but avoidable in a per-pass loop.

6. **Path-trace pass allocations and unnecessary history copy**
   - `Dx12PathTracePass.run()` (`463-583`) allocates an `ArrayList` + 5–6 `Dx12TextureRef` records for the composite (`531-543`), then `List.of(...)` + one record for the tonemap (`574-576`), and calls `pushDescriptors` twice (12 more arrays with the current helper).
   - `historyContinuous()` (`298-312`) requires exact equality of frame index, camera position, right/up/forward and tanHalf values. While moving, `wantHistory=false`, yet `run()` still copies `linearTexture → historyTexture` every frame whenever `historyCopyBroken` is false (`548-560`) and sets `historyValid=true`. The copied history cannot be sampled next frame while motion continues. Skipping this copy while `wantHistory=false` loses nothing relative to the existing continuity test.
   - When stationary, the full render-resolution RGBA16F copy still runs each frame; ping-pong (write current linear into the non-sampled texture and swap) or MRT history output would remove it.

7. **Command encoder / render pass Java overhead**
   - `Dx12CommandEncoderBackend.ensureListOpen()` (`148-159`) calls `settlePendingSubmit()` and then `dx12IsListOpen(this.ctx)` every time a command is recorded. It is invoked from `createRenderPass`, every clear, copy, write, timestamp, etc.
   - `submit()` calls `dx12GetFenceValue(this.ctx)` at `768-770` every async frame, though `fenceBefore` is only used by `LOG_VERBOSE` logging. It then calls `dx12AsyncRenderBeginFrame` (772), blocks in `dx12AsyncRenderWaitRecordingReady(..., 5000)` (`806-810`), sends commands-ready (`830`), and defers `dx12AsyncRenderWaitComplete(..., 10000)` to `settlePendingSubmit()` next frame (`169-183`, called from `ensureListOpen` or submit).
   - `createRenderPass()` (`212-345`) constructs a `Dx12RenderPassPlan` every pass; its constructor allocates four arrays (`Dx12RenderPassPlan.java:88-91`). `firstColorAttachment()` (`379-387`) calls `plan.colorAttachments()` (`302-308`), which allocates an `ArrayList<Integer>` and boxes indices. `beginSubpassNative()` (`397-460`) allocates four more arrays per pass. `Dx12RenderPassBackend` adds a per-pass object plus two default-sized `HashMap`s (`92,100`).
   - `Dx12RenderPassBackend.pushDescriptors()` (`689-838`) calls `dx12PushDescriptors` whenever `anyDescriptorDirty`; every uniform/texture bind sets it true even if the value is unchanged (`648-682`, `524-529`). `setUniform(String,GpuBuffer)` calls `value.slice()` per bind (`538`). Terrain `ChunkSection` draws are queued into the native indexed batch, so this cost is concentrated in remaining non-batched terrain/entity/GUI/full-screen draws.
   - `Dx12CompiledRenderPipeline.buildBindings()` and `uniformNamesByBinding()` are cached (`54-80,154-189`), so the old `flattenUniforms`-per-bind problem is fixed.

8. **Staging upload churn**
   - `Dx12TransientMemory.uploadStaging()` (`142-165`) maps and unmaps the staging block for every upload; `Dx12GpuBuffer.map()` (`42-58`) crosses JNI for `dx12MapBuffer`, creates a `GpuBufferSlice`, a `MappedView` and an unmap lambda, then `try-with-resources` calls `dx12UnmapBuffer`.
   - `Dx12TransientMemory.rotate()` (`351-385`) adds the current 512 KiB staging block to `frame`, creates `new ArrayList<>()` every submit, and after `FRAMES_IN_FLIGHT=2` closes retired blocks. With uploads each frame, that is one 512 KiB UPLOAD committed buffer created per submit (`newStagingBlock` `233-240`) and destroyed two submits later, matching prior audit §2.12. This is deliberate frame-lifetime ownership, not a leak, but it is still avoidable driver/heap churn with a fence-safe pool or ring.
   - `allocateCpu()` allocates a fresh direct `ByteBuffer` every call (`108-113`); there is no in-repo caller, so its actual Minecraft 26.4 call frequency is not known from this tree.

9. **Path-trace entity/particle capture**
   - `PathTraceEntityCapture.update()` (`49-132`) runs only when `rt_path_trace=1`, and only on every second rendered frame (`tick++ & 1`). It allocates an `AABB` and an entity-list result via `level.getEntities(null, area, lambda)` (`81-85`).
   - `captureParticles()` (`134-200`) caches reflective `Field`s after first use (good), but copies every particle group queue into `new ArrayList<>(queue)` (`161-166`) on every update, even when the remaining slots are fewer than the queue size.
   - `upload(count)` (`235-246`) calls `dx12RtPathTraceSetEntityBoxes(SCRATCH, count)` every update, including when count and lastCount are both zero. At 120 fps, proxy enumeration/upload runs ~60 times/s while entity/particle positions advance at 20 game ticks/s; throttling to tick cadence is possible but needs visual validation.

10. **Config polling, logging, readbacks, locks**
    - Config: `Dx12Config` loads once in its constructor; getters are field reads (`Dx12Config.java:439-444,977-1168`). `pollSunConeLive()` (`Dx12RtShadowDriver.java:2716-2782`) runs every active RT frame, but on first call reads the properties file once solely to discover `rt_sun_cone_live` and self-disables (`self.sunConeLive=-1`) when absent. `pollNrcLive()` (`2338-2450`) does the equivalent for `nrc_live` and is skipped entirely on a successful path-trace frame (the path-trace branch returns at `1047-1053` before line 1124). `benchInitIfNeeded()` (`2877-2907`) reads once. Only with those diagnostic keys set does polling continue at 1 Hz; each poll re-reads the whole file, calls `Pattern.compile` per key (`readIntProperty`/`readProperty`, `2452-2473`), and allocates `liveKeys` + a signature StringBuilder.
    - Default logging: status lines every 5 s (`logPeriodic` `873-890`, `logFrameState` `1252-1269`); `dx12DiagDue()` reads the wall clock only once per 256 draw calls (`1072-1084`).
    - Verbose readbacks: `Dx12GpuSurface.blitFromTexture()` performs color + surface readbacks every 30 blits only when `DX12_LOG_VERBOSE` (`198-245`); `Dx12CommandEncoderBackend` atlas/lightmap dumps are verbose-gated (`478-488,842-881`); mask series readbacks run during warm-up (frames 120/180/240/300/360) and are bypassed on successful path trace (`bypassMaskStatsForPathTrace` `1296-1299`).
    - `maybeDumpGbufferStats()` (`2626-2648`) calls `dx12RtGbufferStatus()` every 8 frames until the returned string contains `"gbuffer guides"`; if that marker never appears it polls + allocates a String indefinitely.
    - Residual debug mixins: `CameraUpdateDebugMixin` (`20-59`), `FogRendererUpdateDebugMixin` (`20-44`), `LevelRendererPrepareChunksDebugMixin` (`19-76`) run reflection + `System.err.printf` + `flush` for the first 5 calls and every 60 calls unconditionally. `SectionRenderDispatcherGetSliceDebugMixin` increments counters on every `getRenderSectionSlice` call and prints on null slices. `CloudRendererShaderPackMixin` logs INFO every 120 calls even with no pack active (`30-35`).
    - Locks: `Dx12RtShadowDriver.WATER_MASK_LOCK` is taken by `noteWaterMask` on water-mask binds, `safeWaterMaskHandle()` per G-buffer frame (`1335-1344`), and `waterMaskView()` per sky pass (`1359-1374`); these are uncontended short critical sections, not a major bottleneck. `trySkyReplace` also allocates `new Dx12GpuTexture[1]` per frame (`3508`). `BlockMaterialLibrary.material()` synchronizes on `TEXTURES` (`92-103`) only on the `rtx_lights=1` collector path (every 30 frames) and first-load worker.
    - `Dx12RtShadowDriver.tryPathTrace()` calls `dx12RtxLightsCount()` every frame (`1592`); `writeUniforms()` also calls it when `rt_lighting=1` or `rtx_reflections=1` (`1976-1983`), and first radiance success logs another call (`2247`). Easy to cache once per frame.

11. **HUD / surface JNI details**
    - `Dx12HudTarget.isEnabled()` is `hudNative == 1` (`Dx12Config.java:543-545`), default 1. `beginFrame()` (`Dx12HudTarget.java:71-121`) clears the full window-resolution color+depth HUD target every GUI frame (`103-105`); `Dx12CommandEncoderBackend.clearColorAndDepthTextures` (`505-512`) records two native clears. `pushOverlay()` (`139-161`) calls `dx12SetHudOverlay(handle,width,height)` every blit even though the comment says the handle only changes on resize.
    - `Dx12GpuSurface.present()` calls `dx12Fsr4IsActive()` JNI every frame in which a blit ran (`318-326`) to decide whether the fallback present-upscale path is skipped. `pushFsr4Inputs()` (`272-301`) is already change-gated; `pushOverlay()` is not.

12. **Conditional paths**
    - `Dx12RtScene.uploadMaterialGrid()` (`363-414`) runs per accepted section upload when `rtx_lights=1` or `rt_lighting=1` on meshing workers; it does 4096 `getBlockState(new BlockPos(...))` calls (4096 allocations per section) plus a HashMap, in addition to the uploaded geometry.
    - `Dx12LodRenderer.renderFrame()` (`1216-1238`) allocates `Matrix4f` projection + `PoseStack` through `applyCameraBob`, `float[16] viewProj`, and fresh `long[]/int[]/byte[]` render-pass arguments every frame; `pushUniform` (`2755-2761`), `pushVoxelTexture` (`3013-3022`), `pushVoxelNoTexture` (`3028-3037`) allocate descriptor arrays every frame. LOD ships default off (`lod_enabled=0`), so this is conditional Lane L work.

## Prioritized work items

### X031-01 — Make reflection band stats readback one-shot (stop recurring `deviceWaitIdle`)
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`, `renderer/crates/rt/src/stats.rs`
- **Change:** In `maybeDumpReflectionStats()` (`3610-3632`) add a completion/attempt latch like `radianceStatsCompleted` and set it before calling `dx12RtReflectionStats`; ideally gate the probe behind `DX12_LOG_VERBOSE` or a dedicated diagnostic env var. Native `band_stats` → `read_rows` calls `device.wait_idle(None)` (`renderer/crates/rt/src/stats.rs:256`), so today `rtx_reflections=1` invokes a blocking readback at frames 60, 180, 300, … forever.
- **Acceptance:** With `rtx_reflections=1`, a session emits at most one `rtx_reflections band stats` call/log regardless of frame count; per-frame CPU timestamps show no spike on frame indices 60/180/300…; static grep confirms the completion latch; opt-in reflection probes/visual suite unchanged.
- **Risk:** Low-risk (diagnostic latch only; opt-in feature).

### X031-02 — Build the camera block once per frame and fix RR `prevViewProj`
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12ShaderPackRenderer.java`
- **Change:** Introduce one per-frame camera snapshot/`buildCameraBlock` call after state extraction and reuse it for G-buffer, RR/hand, NRC and `writeUniforms`; compute view/projection/invViewProj/basis once into preallocated JOML fields/`float[16]` instead of `new PoseStack()`/`Matrix4f` per call. This removes duplicate calls at `1423/1640/1704/3138` and the double `levelProjection` at `2001/2033`, and makes the RR camera block carry the true previous-frame matrix (native hand denoise already works around the duplicate).
- **Acceptance:** Instrument a counter: `buildCameraBlock` and `levelProjection` each run at most once per rendered frame; add a moving-camera test showing the camera block passed to `dx12RtDenoiseDispatch` has `prevViewProj != viewProj` while retaining previous-frame values; hybrid RR+hand+G-buffer image/motion parity and pixel/mask regression pass.
- **Risk:** Needs benchmark plus motion/image validation (correctness-sensitive, though duplication removal is mechanical).

### X032-01 — Add presentation/focus/occlusion truth to benchmark rows
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuSurface.java`, `renderer/crates/native/src/state.rs`, `renderer/crates/gpu/src/surface.rs`
- **Change:** Expose a lightweight JNI accessor for last `PresentOutcome`/counters (rendered vs presented, Presented/Skipped/Occluded/Failed, sync interval/flags, FG frames), and/or query DXGI present stats. Record in each row: effective `enableVsync`/`maxFps`/present mode, HDR status via `Dx12Backend.getHdrStatus()`, foreground/HWND minimised/occluded state, presented frames/uplift, fps-window frame count/seconds, and render-frame time percentiles. Mark rows invalid/flag when occluded or focus is lost during the sample window. Prefer a foreground, unoccluded benchmark lane as prior docs recommend; do not treat rendered-frame fps as player-visible fps when `amd_fg=1`.
- **Acceptance:** Rows contain `enableVsync`/presentMode/`hdrStatus`/focus+occlusion/`presentedFrames` and fps-window length; a script can reject a row whose window was occluded or whose rendered/presented counts disagree; paired foreground launches at a fixed cap reproduce within tolerance. The existing low-fps row (28.2 fps, `fpsValid=true`) would be flagged or explained by recorded state.
- **Risk:** Needs benchmark/harness plumbing; row-field additions and logging are low-risk, present-status JNI accessor needs ABI/test updates.

### X031-03 — Reuse descriptor scratch arrays and texture-ref objects in ShaderPackRenderer/path-trace draws
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12ShaderPackRenderer.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`
- **Change:** Move the six `int[]/long[]` scratch arrays in `Dx12ShaderPackRenderer.pushDescriptors` (`1305-1310`) into grown reusable fields/helper (same pattern as `Dx12RenderPassBackend:141-152`); run only on the render thread and pass to JNI synchronously. Add a handle-array overload or cache immutable `Dx12TextureRef` lists per resource/slot signature for shader-pack passes, `Dx12RtShadowDriver` composite/sky draws and `Dx12PathTracePass.run`; reuse a single `Dx12PathTracePass.Frame` field instead of allocating at `RtShadowDriver:1554`. Avoid the three-argument debug varargs call at `ShaderPackRenderer:386` if feasible.
- **Acceptance:** JFR/async-profiler over 300 steady frames shows zero steady-state allocations in `pushDescriptors` and `Dx12PathTracePass.run` after warm-up; JNI signature unchanged; shader-pack/path-trace image parity plus paired benchmark shows no regression.
- **Risk:** Low-risk for scratch arrays (thread-confined, JNI copies synchronously); needs benchmark for cached ref-list lifetime and pixel-parity checks.

### X031-04 — Cache shader-pack frame state and eliminate per-pass uniform/pipeline-key allocation
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12ShaderPackRenderer.java`, `java-mod/src/main/java/com/xgdt/dx12/shaderpack/ShaderPackManager.java`
- **Change:** In `Dx12ShaderPackRenderer.execute` (`276-445`) cache the enabled pass list and referenced texture-name set per pack/load; avoid `passes.stream()` per frame. In `writeUniforms` (`949-1056`) share one per-frame camera/matrix snapshot, reuse `float[16]`/Matrix4f scratch, and replace `settingValues(24)` with a cached primitive `float[24]` invalidated on `setSetting`/reload/select (or add `ShaderPackManager.fillSettingValues(float[])`). In `pipelineFor` (`1175-1190`) key by pass identity + cached binding signature instead of allocating `int[]` and StringBuilder/String every pass; `capturePreviousCamera` (`448-463`) should reuse the frame snapshot.
- **Acceptance:** With a shader pack active, JFR shows no steady-state per-pass allocations in `writeUniforms`/`pipelineFor`/`execute`; changing a shader-pack option still updates the uniform immediately (invalidation test); identical rendered output and paired benchmark shows no regression.
- **Risk:** Mostly low-risk with invalidation tests; needs benchmark to confirm CPU win (no-pack default unaffected).

### X031-05 — Stop path-trace history copy when it cannot be used; then remove stationary copy via ping-pong
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`
- **Change:** At `run()` `548-560`, copy `linearTexture` into `historyTexture` only when `wantHistory` is true; when false set `historyValid=false` and skip `dx12CopyTextureToTexture` (`historyContinuous` at `298-312` rejects moving cameras anyway). Next step: ping-pong two RGBA16F linear targets instead of copying history every frame, or write history as a second render target, removing the extra full-resolution copy entirely. Also pool the composite `ArrayList<Dx12TextureRef>`/records (with X031-03).
- **Acceptance:** GPU timestamps/copy counters show zero history copies during camera motion and no regression while stationary; before/after fixed-pose captures match within tolerance; motion ghosting/overlay test (R-001) still passes; second step needs A/B benchmark of memory bandwidth and history correctness.
- **Risk:** Low-risk for the `wantHistory` gate (no visual change expected); needs benchmark and pixel/motion validation for ping-pong.

### X031-06 — Reduce JNI/handshake overhead in command encoder open/submit
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java`
- **Change:** Mirror list-open state in Java after `settlePendingSubmit()`/`dx12BeginCommandList` and avoid `dx12IsListOpen` on every recorded clear/copy/render-pass call (`148-159`); gate `dx12GetFenceValue` at `768-770` behind LOG_VERBOSE/profiling since `fenceBefore` is only logged; keep the Java list state consistent across async submit. Profile `dx12AsyncRenderWaitRecordingReady` (`806-810`) and `dx12AsyncRenderWaitComplete` (`169-183`): if measurements show waiting, overlap or relax the handshake rather than blocking every frame.
- **Acceptance:** Add JNI call counters around ensureListOpen/fenceValue and a `DX12_PROF` frame breakdown; steady-state render shows no `dx12IsListOpen` calls after list open and no fence-value call unless verbose; command-layer unit tests (submit/fence/clear/copy/self-test) and multi-frame async smoke show no lost/early-reset list; handshake change only if benchmark proves a wait.
- **Risk:** Low-risk for fence gate and Java list flag if async transitions are unit-tested; needs benchmark/validation for handshake changes.

### X031-07 — Trim per-pass plan/backend allocations and String-keyed binding work
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassPlan.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java`
- **Change:** Avoid `plan.colorAttachments()` `List<Integer>` boxing in `firstColorAttachment` (`Dx12CommandEncoderBackend:295-298,379-387`; `Dx12RenderPassPlan:302-308`) by iterating the ByteList directly; reuse scratch arrays for `beginSubpassNative` (`402-405`) and pre-size/small-map the backend's `uniforms`/`textures` maps (`92-101`). Longer-term, replace per-binding String HashMap lookups in `setUniform`/`pushDescriptors` (`572-646,739-825`) with binding-ordinal indexed arrays, avoid `value.slice()` per GpuBuffer bind (`538`), and skip marking `anyDescriptorDirty` when the bound slice/pair is unchanged so `dx12PushDescriptors` JNI is reduced. Render-pass backend objects are per-pass, so scratch reuse must stay encoder/thread confined.
- **Acceptance:** JFR allocations/pass and JNI `dx12PushDescriptors` count before/after; world rendering pixel-identical; validation clean; benchmark shows no regression. At minimum list-boxing and array reuse can land independently with tests.
- **Risk:** Low-risk for list-boxing/scratch arrays and map pre-sizing; needs benchmark plus careful binding-equality tests for ordinal arrays/dirty suppression.

### X031-08 — Persistently map staging uploads and replace per-submit 512 KiB buffer churn with fence-safe reuse
- **Priority:** P1
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12TransientMemory.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuBuffer.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java`
- **Change:** Keep the staging block mapped for its lifetime and sub-allocate ByteBuffers from the persistent mapping, avoiding `stagingBlock.map(...)`/unmap and new `MappedView`+slice+lambda per `uploadStaging` (`Dx12TransientMemory:142-165`; `Dx12GpuBuffer:42-58`). Replace the one-new-512KiB-UPLOAD-buffer-per-submit path (`233-240,351-385`) with a fence-safe ring/pool sized by frames-in-flight (or a reusable upload heap with explicit fence retirement); reuse the per-frame `ArrayList` (`365`). `allocateCpu` (`108-113`) should use a per-frame arena if any caller is found.
- **Acceptance:** Instrument `dx12MapBuffer`/`dx12UnmapBuffer` calls and `CreateCommittedResource` counts: steady world uploads drop from ~1 map/unmap per upload and ~1×512KiB alloc/free per submit toward one block per N frames; GPU validation clean; no stale-uniform/terrain corruption under 3+ frames in flight; paired benchmark shows CPU/frame improvement.
- **Risk:** Needs benchmark and concurrency/lifetime validation (staging reuse has previously caused silent terrain corruption; do not ship without stress/validation).

### X031-09 — Trim PathTraceEntityCapture particle/entity enumeration and empty uploads
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java`
- **Change:** In `update`/`upload` skip `dx12RtPathTraceSetEntityBoxes` when `count==0 && lastCount==0`; replace `new ArrayList<>(queue)` per particle group (`161-166`) with direct iteration that stops at `MAX_BOXES` (or index iteration if supported), avoiding copies of full queues; consider reusing the AABB/predicate/result path if the API allows. Optionally throttle proxy refresh from every 2 rendered frames to game-tick cadence (~20 Hz), which needs visual validation.
- **Acceptance:** `DX12_PT_PROXIES=0` behavior unchanged; with no proxies and zero count, upload JNI calls stay zero after the first; allocation profile shows no per-particle-group ArrayList copies; path-trace smoke/capture deltas within tolerance; throttle variant needs fixed-pose/motion image check.
- **Risk:** Low-risk for zero-count skip/direct iteration; needs benchmark and visual check for cadence throttling.

### X031-10 — Cut HUD full-target clear/JNI overhead and cache overlay/FSR probes
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12HudTarget.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuSurface.java`
- **Change:** In `Dx12HudTarget.pushOverlay` (`139-161`) push `dx12SetHudOverlay` only when handle/size changes, with an explicit reset on target/device rebuild or failed state; avoid repeated `isEnabled()` calls. In `Dx12GpuSurface.present` cache the `dx12Fsr4IsActive` result per surface/config epoch instead of JNI every blitted frame (`318-326`). Evaluate replacing the two separate clear JNI calls in `beginFrame` (`103-105` → `Dx12CommandEncoderBackend:505-512`) with a single render-pass loadOp clear or dirty-region clearing; this changes GPU work and needs timing/visual proof.
- **Acceptance:** JNI counters show HUD overlay pushes only on resize/change and FSR-active probes reduced to config changes; HUD pixels/text/scissor capture parity; if clear strategy changes, GPU timestamps and full-screen resize/HUD tests pass and no stale HUD ghosting appears.
- **Risk:** Low-risk for overlay/FSR caching with reset tests; needs benchmark for clear strategy.

### X031-11 — Gate/remove leftover per-60-frame debug mixins and stray diagnostic probe
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/mixin/CameraUpdateDebugMixin.java`, `java-mod/src/main/java/com/xgdt/dx12/mixin/FogRendererUpdateDebugMixin.java`, `java-mod/src/main/java/com/xgdt/dx12/mixin/LevelRendererPrepareChunksDebugMixin.java`, `java-mod/src/main/java/com/xgdt/dx12/mixin/SectionRenderDispatcherGetSliceDebugMixin.java`, `java-mod/src/main/java/com/xgdt/dx12/mixin/CloudRendererShaderPackMixin.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`
- **Change:** Put the first three mixins behind `Dx12Native.LOG_VERBOSE` (or remove them from shipped jars): they do repeated `getDeclaredField`/`setAccessible`, `System.err.printf` and `flush` every 60 calls on render/near-render paths. Make `SectionRenderDispatcherGetSliceDebugMixin` counters/logging verbose-gated; log `CloudRendererShaderPackMixin` only when a pack actually replaces vanilla sky (or verbose); bound `maybeDumpGbufferStats` attempts instead of polling native status every 8 frames indefinitely until the marker string appears.
- **Acceptance:** Static grep shows no ungated reflection/printf/flush in these hot mixin hooks; default `latest.log` has no `[dx12-p32]`/cloud-mixin lines during steady play; enabling `DX12_LOG_VERBOSE` restores diagnostics; FPS/A-B measurement confirms no functional change.
- **Risk:** Low-risk (diagnostics only).

### X031-12 — Tidy optional live config pollers and per-frame light-count JNI
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`
- **Change:** For `pollNrcLive`/`pollSunConeLive` (`2338-2450,2716-2782`): cache the compiled `Pattern` per key (`readIntProperty`/`readProperty` currently compile a regex each call), make `liveKeys` static, use a preallocated signature StringBuilder, and keep polling strictly opt-in. Cache `dx12RtxLightsCount()` once per frame instead of calling in `writeUniforms` (`1980`), `tryPathTrace` (`1592`) and first radiance log (`2247`); skip the call when lights are off. Preserve the current default one-file-read-then-self-disable behavior.
- **Acceptance:** With no diagnostic keys, instrument file reads: exactly one probe per session per feature then zero; with the diagnostic key enabled, 1 Hz polls show no repeated Pattern compilation/object churn (JFR), and config changes still take effect within one second; light-count JNI calls per frame <=1 when needed and 0 when lights off.
- **Risk:** Low-risk (diagnostic-only; opt-in).

### X031-13 — Reduce conditional LOD and RT material-grid allocation during frame/remesh bursts
- **Priority:** P2
- **Files:** `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12LodRenderer.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtScene.java`
- **Change:** In `Dx12LodRenderer.renderFrame` reuse one `float[16] viewProj`, projection/pose scratch and prebuilt `long[]{color.handle()}`/`int[]{0}`/`byte[]{0}` pass arrays (`1216-1238,2755-2761,3013-3037`) instead of per-frame/per-push allocations; `writeUniforms` can share the camera snapshot. In `Dx12RtScene.uploadMaterialGrid` (`363-414`) reuse a `BlockPos.MutableBlockPos` instead of allocating 4096 `BlockPos` per accepted section, and cache block-key hashes/per-section palette so worker remesh bursts do not churn; this path runs only with `rtx_lights`/`rt_lighting` enabled.
- **Acceptance:** JFR with `lod_enabled=1` shows reduced steady allocations in `renderFrame`; material grid upload hash/telemetry identical and no BlockPos-per-cell allocation; paired LOD/material-enabled benchmark confirms no visual change and cleaner world-join/toggle hitch. LOD is default off; do not spend tuning time there before default-path items.
- **Risk:** Low-risk for array/MutableBlockPos reuse; needs benchmark for LOD GPU path and material-enabled worker burst.

## Quick wins (small, low-risk first)

- Add `reflectionStatsCompleted` latch to `maybeDumpReflectionStats()` (`Dx12RtShadowDriver.java:3610-3632`) — removes a recurring blocking `deviceWaitIdle` readback when `rtx_reflections=1`.
- In `Dx12PathTracePass.run`, only call `dx12CopyTextureToTexture` when `wantHistory` is true (`Dx12PathTracePass.java:548-560`); skip history copies while the camera is moving.
- Move the six descriptor arrays in `Dx12ShaderPackRenderer.pushDescriptors` (`1305-1310`) to grown reusable fields, matching `Dx12RenderPassBackend:141-152`.
- Reuse a single `Dx12PathTracePass.Frame` in `Dx12RtShadowDriver.tryPathTrace` (`1554`), and cache `dx12RtxLightsCount()` once per frame.
- In `PathTraceEntityCapture.upload`, skip the JNI call when `count==0 && lastCount==0`; replace per-group `new ArrayList<>(queue)` with bounded direct iteration (`161-166`).
- Cache `ShaderPackManager.settingValues(24)` as a reusable `float[24]` invalidated on option/pack change, and cache the enabled pass list/texture name set per loaded pack.
- Gate `CameraUpdateDebugMixin`, `FogRendererUpdateDebugMixin`, `LevelRendererPrepareChunksDebugMixin` and `CloudRendererShaderPackMixin` logging behind `DX12_LOG_VERBOSE`; bound `maybeDumpGbufferStats` retries.
- In `Dx12CommandEncoderBackend.submit`, move `dx12GetFenceValue` (`768-770`) inside LOG_VERBOSE/profiling; it is currently an unconditional per-frame JNI call used only in logs.
- Cache `Dx12HudTarget.pushOverlay` handle/size and skip `dx12SetHudOverlay` until resize/rebuild (`Dx12HudTarget.java:139-161`); cache `dx12Fsr4IsActive` in `Dx12GpuSurface.present` (`318-326`).
- Replace `new Dx12GpuTexture[1]` in `trySkyReplace` with a reusable scratch field and avoid per-pass `new PoseStack()` in `Dx12ShaderPackRenderer.levelProjection` by computing one frame camera snapshot.
- Avoid `plan.colorAttachments()` `List<Integer>` boxing in `firstColorAttachment` (`Dx12RenderPassPlan.java:302-308`) and reuse the four arrays in `beginSubpassNative`; pre-size the small per-pass HashMaps.
- In `Dx12RtShadowDriver.writeUniforms`, reuse preallocated `float[16]`/Matrix4f/Vector fields and compute `levelProjection` once per frame instead of twice (`1998-2055`).
- Record present-mode/vsync/HDR/focus/occlusion/presented-frames in `Dx12BenchEntrypoint` rows; until then, treat 28–130 fps rows without recorded present state as non-comparable.
- In `Dx12RtScene.uploadMaterialGrid` use one `MutableBlockPos` and precompute palette/hash per block instead of allocating 4096 `BlockPos` per section; only matters when `rtx_lights`/`rt_lighting` are enabled.

## Open questions / what would settle them

- Exact per-frame counts of `dx12IsListOpen`, `dx12PushDescriptors`, `dx12MapBuffer`, and `dx12SetHudOverlay`: add counters or async-profiler JNI sampling in a paired foreground run.
- Whether the RR camera-block `prevViewProj == viewProj` materially contributes to hybrid motion ghosting: compare a corrected single-build frame against current on a scripted pan; inspect native `rayregen.rs` history use (constants at `3294`) and log old/new matrices.
- Whether the 28–132 fps spread is primarily focus/occlusion, FIFO/vsync, or scene/thermal variance for these specific recent rows: only foregrounded, state-recorded paired launches with present-status counters can answer.
- Actual GPU cost of the per-frame HUD full-resolution color+depth clear and of the two path-trace full-resolution copies at the owner's 1440p/render_scale 67% operating point: GPU timestamp queries around `clearColorAndDepthTextures`, `dx12CopyTextureToTexture` (colorCopy and history), and tonemap pass.
- Whether Minecraft 26.4/vanilla makes meaningful use of `Dx12TransientMemory.allocateCpu` or `multiUploadStaging` in world; if not, defer arena work and prioritize staging map/pool.
