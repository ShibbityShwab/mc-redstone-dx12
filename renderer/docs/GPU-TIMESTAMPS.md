# GPU pass timestamps — opt-in async ring (X-033 / INF-01)

Status: **implemented and CPU-tested; only the prior `world_raster` scope has live GPU evidence**.
This document describes exactly what was built, how to enable it, what the numbers mean, and what
has **not** been validated on a GPU. X-033 follow-up added the Java-emitted `world_raster` scope
(the 26.4 main world render pass); a later slice appended the seven remaining LevelRenderer world
frame-graph passes (`world_sky`, `world_clouds`, `world_water_mask`, `world_outline`,
`world_see_through`, `world_always_on_top`, `world_always_on_top_depth`). `world_raster` has been
observed in a live `-GpuTiming` run (`fleet-world-raster-timing`: n=75, mean 0.259 ms, anomalies=0,
dropped=0/0/0). The seven appended labels are CPU-tested and pinned against the deobfuscated 26.4
client bytecode, but have **not** been exercised in a live `-GpuTiming` run.

Scope: an asynchronous timestamp ring in `redstone-gpu`
(`renderer/crates/gpu/src/timing.rs`), pass-boundary instrumentation in
`renderer/crates/native/src/state.rs`, additive JNI exports (`dx12GpuTimingPoll` and, for the
Java-emitted world pass, `dx12GpuTimingScope`), and additive bench row fields in
`Dx12BenchEntrypoint.java`. `scripts/bench.ps1 -GpuTiming` sets (or, when the
switch is absent, clears) `DX12_GPU_TIMING` for the launched bench client. No `bench_gpu_timing`
config key was added: both the Java bench and the native session already read the same
environment gate, and the PowerShell switch owns that environment for the child process.

## Enable

```powershell
# The native session reads this once, when Session::create() runs (first dx12CreateDevice).
$env:DX12_GPU_TIMING = "1"
# The Java bench reads the same variable in readGate(); it polls only when it is exactly "1".

# Or let the benchmark harness own the gate for the bench client it launches:
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\sun-sweep.json -GpuTiming -Tag gputiming
```

Only the exact value `1` enables anything (`gpu_timing_requested_value` /
`Dx12BenchEntrypoint.gpuTimingRequestedValue`). Unset, `0`, `true`, ` 1` and every other value keep
the default path. Without `-GpuTiming`, `scripts/bench.ps1` removes any inherited
`DX12_GPU_TIMING` from its own environment before launching a client, so a stray shell value cannot
turn timing on for a default bench run. With `-GpuTiming`, it sets `DX12_GPU_TIMING=1` before the
deploy/factory launch and all parallel-slot `Start-Process` launches; those children inherit the
block, so the value reaches prismlauncher -> javaw -> `dx12_mc.dll` and the Java bench. The Java
gate log line `gpuTiming=on(DX12_GPU_TIMING=1)` confirms the child received it. A `-DryRun` never
launches a client but prints the chosen gate.

* **Off path**: `Session::create` does not call `GpuPassTimers::create`; `Session.gpu_timing` is
  `None`; no `ID3D12QueryHeap` and no readback buffer exist. Every instrumented pass boundary is
  one `Option::is_none` test (`CommandEncoder::gpu_pass_begin/end` return immediately). The Java
  bench never calls `dx12GpuTimingPoll`; rows carry `gpuTimingEnabled=false`, `gpuPassMs=null`,
  `gpuFrameMs=null` and a `gpuTiming` meta block with `requested=false`.
* **On path**: one timestamp heap and one readback buffer per device session. If heap/readback
  creation fails, a warning is logged and timing stays disabled for that session; the session
  itself never fails because of timing.
* **Java-emitted world scopes**: the encoder reads `DX12_GPU_TIMING` once
  (`Dx12CommandEncoderBackend.GPU_TIMING_SCOPE_REQUESTED`, strict `"1"`). Off the default path
  makes no `dx12GpuTimingScope` JNI call, never evaluates the render-pass label supplier and
  records nothing on the command list; on, two calls per recognised world raster pass go through
  the same `GpuPassTimers` ring with the pass's selector (1 for `world_raster`, 2..8 for the
  appended labels).

## Mechanism

`GpuPassTimers` (in `redstone-gpu`) owns:

* one `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap of `TIMING_HEAP_QUERIES = 8 × 128 = 1024` queries;
* one `READBACK` buffer of `1024 × 8 = 8192` bytes, split into 8 slices of 128 `UINT64` values;
* `TimingRingCore`, a pure-CPU state machine for slot lifetime, open spans and ordering.

Recording:

1. A pass boundary calls `begin_pass` / `end_pass` (or `*_on_list` where the caller already holds a
   `ForeignDispatch` guard, as the FSR 4 path does). The core allocates the next local query index
   of the active capture's slot and returns the heap index. The wrapper writes one
   `ID3D12GraphicsCommandList::EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, heap_index)` on the
   caller's **already open** list. No submit, no resolve and no wait happens here.
2. A capture is created lazily by the first `begin_pass` and is bound to the calling command
   encoder by a process-unique `CommandEncoder::timing_key` (assigned from an `AtomicU64`, never
   reused). A pass boundary from another encoder while a capture is open **abandons** that
   unresolved capture (no resolve was ever recorded for it) and starts a fresh capture for the new
   encoder; the old encoder's later begin/end/resolve calls are ignored. The one exception is a
   capture that has already recorded its `ResolveQueryData` on its owner's list and is waiting for
   that submit: its slot must not be reused yet, so a foreign boundary in that short window is
   ignored. Either way a submission can never resolve a query that was not performed on its own
   list (the debug layer's ERROR 1319 case) and a late resolve can never overwrite a newer
   capture's readback slice.
3. `Bridge::submit_command_list` asks the ring, before `CommandContext::submit` closes and
   executes the list, to record the frame-end timestamp (`EndQuery`) and **one**
   `ResolveQueryData(TIMESTAMP, first_heap_index, query_count, readback, slot_offset)` for the
   capture on that same open list. The normal submit then closes and executes the list once. The
   ring never submits a command list of its own and never creates an allocator/list per frame.
4. After the submit returns its fence ticket, `on_submitted(key, fence)` moves the capture into
   the slot's pending state with that fence value.

Reaping:

5. `poll(device)` reads `ID3D12Fence::GetCompletedValue` (non-blocking), takes every pending slot
   with `fence <= completed`, maps its 8-byte-aligned readback slice, copies the ticks out and
   pushes a `FrameTiming` into a bounded report queue (1024 entries). Slots become free only
   after their data has been copied out.
6. `drain_report()` renders the queued frames as `gpuTiming v1` text (below).

There is **no** `device.wait_idle`, `Fence::wait`, `WaitForSingleObject` or blocking
`QueryHeap::read` anywhere in this path. `poll` is called from `dx12GpuTimingPoll`,
`Bridge::gpu_timing_poll_text`, and once at the start of `submit_command_list` so completed slots
are recycled even when Java polls rarely.

### Ring policy (never blocks)

* 8 slots × 128 timestamps. A capture with no free slot when its first pass begins is dropped whole
  (`dropped_no_slot`). A capture that would exceed 128 queries is dropped whole at the overflowing
  write (`dropped_overflow`); later spans in the same list may start a new capture, which is why a
  frame line is a capture, not a Java frame.
* A capture whose list is explicitly ended (`dx12EndCommandList`), destroyed
  (`dx12DestroyCommandEncoder`), or whose submit fails is aborted and its slot is freed
  (`dropped_abandoned`); no resolve is ever recorded for it. A submit of an already closed list
  also aborts any capture owned by that encoder.
* A submit that owns a capture but recorded no pass span is not resolved (`dropped_empty`).
* Timestamps whose end tick is smaller than their start tick are clamped to a zero-length span and
  counted as `anomalies`; they never wrap. Missing readback data is counted the same way and the
  frame reports no whole span.
* Two encoders recording instrumented passes concurrently cannot both be measured on one list:
  the later encoder's first pass abandons the earlier unresolved capture (counted in
  `dropped_abandoned`). Single-encoder frames, the normal case, are unaffected.
* On session teardown the timing field is declared before `device` in `Session`, so the heap and
  readback are released before `Device::drop` ends a validation session / writes its inventory.

### How timestamps are recorded and the cache hazard

`EndQuery`/`ResolveQueryData` are reached through the existing `ForeignDispatch` raw-list guard
(the same guard `query_raw.rs` uses). Its `Drop` invalidates the command layer's draw-state cache,
so the next tracked draw re-binds its PSO/root signature. That is correct (the cache is only an
optimisation) and is acceptable at pass boundaries in an opt-in bench mode; the off path never
enters the guard. `query_raw.rs`'s blocking `QueryHeap::read` path is **not** used.

## Conversion

The timestamp frequency is captured once at ring creation from the direct queue
(`ID3D12Device` → `Device::timestamp_frequency()` → `ID3D12CommandQueue::GetTimestampFrequency`,
already logged as `[dx12-device] queue: type=DIRECT timestamp_frequency=…`).

`microseconds = raw_ticks × 1_000_000 / frequency`. A zero frequency converts every value to zero
instead of guessing. `f64` is used only for the final division so common 10 MHz / 100 MHz counters
keep sub-microsecond resolution. The report prints `_us` values with three decimals; the Java bench
divides by 1000 and stores milliseconds rounded to six decimals.

## What each number means

* **Pass span** (`<pass>_us`): GPU time between two `EndQuery` timestamps recorded immediately
  before and after the native dispatch/recording call on the app's direct-queue command list. It
  includes the queue-side work recorded inside that wrapped call (barriers, clears, copies,
  uploads on the same list), not just shader execution. If a pass is recorded more than once in a
  capture, its spans are summed for that capture. Spans are deliberately non-nested: each new
  boundary wraps a call that encloses none of the other instrumented calls listed below. The one
  Java-emitted scopes (`world_raster` and the appended world frame-graph passes) are the exception
  in *where* their timestamps come from (two `dx12GpuTimingScope` calls around each recognised
  render pass instead of a native dispatch wrapper) but not in what they measure: each scope
  brackets only its own render pass, and every other instrumented stage is recorded after that
  native pass has closed, so the Java-emitted labels are disjoint from the native labels and from
  each other in the 26.4 frame order.
* **Whole capture** (`full_us` → row `gpuFrameMs`): first recorded timestamp in the capture to the
  frame-end timestamp written immediately before `ResolveQueryData`. It covers the whole command
  list from the first instrumented pass to the end of the list, including uninstrumented work in
  that window; it excludes work recorded before the first instrumented pass.
* **Absent means absent**: a pass with no recorded span in a capture is omitted from that frame
  line and never appears as zero. `gpuPassMs` only contains labels observed in the window.

### Instrumented pass boundaries

| label | recorded around (begin/end placement) | native site |
|---|---|---|
| `rt_shadow` | the authored sun-cone shadow mask dispatch: begin immediately before `redstone_rt::sun_mask::dispatch`, end immediately after it | `Bridge::rt_dispatch` |
| `rt_radiance` | the RTGI radiance / legacy mask dispatch: begin immediately before `redstone_rt::radiance::dispatch`, end immediately after it (light upload before begin is excluded) | `Bridge::rt_dispatch_radiance` |
| `rt_reflections` | the water reflection dispatch: begin immediately before `redstone_rt::reflections::dispatch`, end immediately after it | `Bridge::rt_dispatch_reflections` |
| `path_trace` | the opt-in DXR path-trace dispatch only: begin immediately before `redstone_rt::path_trace::dispatch`, end immediately after it | `Bridge::rt_dispatch_path_trace` |
| `path_trace_rr` | the AMD Ray Regeneration dispatch of the four raw signals (both attempts if a context recreate is required; the existing rare recreate `wait_idle` is inside this span): begin before the first RR attempt, end after the last | `Bridge::rt_dispatch_path_trace` → `rayregen_path_trace.dispatch_path_trace` |
| `path_trace_rr_copy` | the four denoised-output writeback copies: begin before the writeback loop, end after it | `Bridge::rt_dispatch_path_trace` |
| `fsr_upscale` | the FSR 4 upscale dispatch: begin immediately before `fsr4.dispatch` and end immediately after it, on the raw list the existing `ForeignDispatch` guard already holds (output transitions before/after are excluded) | `fsr4_blit_path` |
| `gbuffer` | the shared G-buffer guide pass: begin immediately before `gbuffer.frame(...)`, end immediately after it (the optional surface-class classifier recorded before the G-buffer pass is excluded) | `Bridge::gbuffer_frame` |
| `rt_denoise` | the legacy single-signal / radiance-pair Ray Regeneration denoiser: begin before constructing `LiveDispatchInputs` and calling `rayregen.dispatch_live(...)`, end immediately after that call; the rare context-recreate `wait_idle`/`shutdown` after a failed attempt is outside this span | `Bridge::rt_denoise_dispatch_common` (called by `dx12RtDenoiseDispatch` and `dx12RtDenoiseRadianceDispatch`) |
| `hand_denoise` | the hand denoiser's two-pass recording call: begin immediately before `hand_denoise.dispatch(...)`, end immediately after it | `Bridge::hand_dispatch` |
| `nrc_update` | the Radiance Caching update: begin before constructing `NrcFrameInputs` and calling `radiance_cache.record_frame(...)`, end immediately after that call (stages A-D plus provider inference/training recorded by the call); no blocking readback is included | `Bridge::nrc_frame` |
| `present_blit` | the final world-image write into the acquired back buffer: in the FSR 4 blit route, begin immediately before the FSR-output `surface_raw::copy_to_back_buffer` or `blit::record_scaled_blit`, end immediately after that call; in the non-FSR route the same placement wraps the fullscreen `blit::record_scaled_blit` and the exact-size `surface_raw::copy_to_back_buffer` (transitions and PSO lookup are outside; a fallback black clear is not wrapped) | `fsr4_blit_path` and `Bridge::blit_surface` |
| `hud_composite` | the native HUD overlay composite draw: begin immediately before `blit::record_hud_composite(...)`, end immediately after it, on every present route that calls `Session::compose_hud_overlay` (FSR 4, scaled blit, exact copy). Absent when no overlay is pushed, the FG callback route owns the HUD, or the composite fails before recording | `Session::compose_hud_overlay` |
| `fg_prepare` | FFX Frame Generation's `Prepare` recording on the app-queue list only: begin after the existing raw-list guard is obtained and immediately before `framegen.prepare(&inputs)`, end immediately after that call on the same list; generated/interpolated frames are not included | `framegen_prepare_frame` |
| `rt_build` | the `dx12RtBuildScene` call's BLAS-build / TLAS-rebuild batch: begin immediately before `rt.build(device, &mut encoder.context)`, end immediately after it. Recorded only on an open app-queue list. When the scene has no pending BLAS and no dirty TLAS, the wrapped call records no build commands and the two adjacent timestamps yield a near-zero span; this is an empty batch, not CPU build time | `Bridge::rt_build_scene` |
| `world_raster` | **the Java-emitted 26.4 main world render pass**: begin immediately after `dx12BeginRenderPass` returns for a pass whose descriptor label is `Solid` or `Main`, end immediately before the matching `dx12EndRenderPass` (including across a `nextSubpass` re-begin). Covers all world raster draws recorded inside that pass: sky, solid/cutout/translucent terrain, entities/block entities and other features emitted in the main pass, plus passes' scissor/viewport/binding state changes. Excludes the begin/end attachment transitions, clears and end-of-pass restore; excludes every separate pass (water mask, sky/cloud frame-graph passes, outline, see-through, always-on-top, OIT, LOD, shader pack, RT composite, FSR, HUD, GUI), the camera depth/MV capture, and all native RT/FFX/NRC dispatches, which 26.4 records after the main pass has closed. Emitted through `dx12GpuTimingScope(ctx, scope=1, begin)` only when `DX12_GPU_TIMING=1` at Java class initialization; the default-off path makes no JNI call and no command-list change | `Dx12CommandEncoderBackend.beginSubpassNative` / `submitRenderPass` / `Dx12RenderPassBackend.nextSubpass` |
| `world_sky` | the Java-emitted 26.4 `Sky` render pass (`LevelRenderer.addSkyPass` label supplier): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass` (and re-opened across a subpass transition). Covers only the sky pass recorded inside that native pass; attachment transitions, clears, end-of-pass restore and the `Blit sky` debug-group draw inside the main pass are excluded. Emitted through `dx12GpuTimingScope(ctx, scope=2, begin)` | same |
| `world_clouds` | the Java-emitted 26.4 `Clouds` render pass (`LevelRenderer.addCloudsPass`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass`. Covers only the clouds pass; the `Blit clouds` debug group is not a separate pass and is excluded | same |
| `world_water_mask` | the Java-emitted 26.4 `Water mask` pre-pass (`LevelRenderer.executeWaterMask`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass`. Covers the water-mask draw only; the frontend `WaterMaskSampler` uses in later passes are excluded | same |
| `world_outline` | the Java-emitted 26.4 `Outline` pass (`LevelRenderer.executeOutline`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass` | same |
| `world_see_through` | the Java-emitted 26.4 `See through features` pass (`LevelRenderer.executeSeeThrough`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass` | same |
| `world_always_on_top` | the Java-emitted 26.4 `Always on top features` pass (`LevelRenderer.executeAlwaysOnTop`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass` | same |
| `world_always_on_top_depth` | the Java-emitted 26.4 `Integrate always on top depth` pass (second `createRenderPass` in `LevelRenderer.executeAlwaysOnTop`): begin immediately after `dx12BeginRenderPass`, end immediately before the matching `dx12EndRenderPass` | same |

The whole-capture span is automatic for every capture.

### Still NOT instrumented

These remain open and are **absent**, not zero:

* Java-emitted render passes outside the bounded world-raster label set: the refused OIT layout
  (`Terrain`), the Java-only LOD / shader-pack renderers, GUI/HUD render passes created outside
  the mapped labels, and every pass with an unknown or null descriptor label. `world_raster`
  covers only `Main`/`Solid`; the appended scopes cover only the exact labels `Sky`, `Clouds`,
  `Water mask`, `Outline`, `See through features`, `Always on top features` and
  `Integrate always on top depth`. `Blit sky` / `Blit clouds` are debug groups inside the main
  pass, not render passes, and `Entity Outline` is a texture-target name, not a descriptor label;
  none of them is a scope. Per-draw timestamps are deliberately not recorded (they would overflow
  any bounded capture and are not a per-pass measure);
* Java-driven draws/pipelines outside the covered world passes (recorded through generic
  `dx12Draw*`/`dx12SetPipeline` exports in `exports/w2.rs`/`w6.rs` and `Dx12RenderPassBackend`),
  including the LOD and shader-pack passes. `dx12BeginRenderPass`/`dx12EndRenderPass` themselves
  stay uninstrumented; the Java encoder emits `dx12GpuTimingScope` only for the mapped world
  labels, so the native layer never needs a label string from the ABI;
* the optional `DX12_RT_SURFACE_CLASS=1` classifier dispatch before the G-buffer pass, the
  FSR 4 capture MV/depth compute (`dlss_capture_frame`), and `fg_dlss` capture work unless listed
  above;
* resource uploads, clears that are not inside a wrapped call, and the fallback black clear;
* FFX Frame Generation interpolation/present work, which executes off the app queue on FFX's own
  queue/thread. FG-generated frames are **absent by construction**; `gpuFrameMs` describes one
  application-queue submission, never presented-frame cadence. `fg_prepare` covers only FFX's
  app-queue `Prepare` recording, not generated-frame work or the present callback's HUD draws.
  Pair with PresentMon for presented frames;
* anything on another device queue, compute-only helper lists, copy queues, or driver-internal
  work.

A capture is per command-list submission. If one Java frame submits several instrumented lists, or
a list is submitted without any instrumented pass, the frame lines reflect submissions, not Java
frames (a capture with no span produces no line).

The ring has 23 distinct labels. `world_raster` keeps ordinal 15 and selector 1; the seven
appended labels take ordinals 16..22 and selectors 2..8 in this order: `world_sky`,
`world_clouds`, `world_water_mask`, `world_outline`, `world_see_through`, `world_always_on_top`,
`world_always_on_top_depth`. Existing ordinals and report token order are unchanged. A capture
holds at most 128 timestamps, including the final frame-end timestamp; the `redstone-gpu`
contract test asserts that two spans of every label plus the frame end fit
(23 × 4 + 1 = 93). If extra repeated calls push a capture past 128 queries, the existing
whole-capture overflow drop applies (`dropped_overflow`); no partial range is resolved.

## ABI

`Dx12Native.java` (ABI v2 addition, pinned in `renderer/tools/abi/abi_manifest.json` and
`data/java-signatures.txt`; `renderer/docs/ABI.md` is generated):

```java
public static native String dx12GpuTimingPoll();
public static final int GPU_TIMING_SCOPE_WORLD_RASTER = 1;
public static final int GPU_TIMING_SCOPE_WORLD_SKY = 2;
public static final int GPU_TIMING_SCOPE_WORLD_CLOUDS = 3;
public static final int GPU_TIMING_SCOPE_WORLD_WATER_MASK = 4;
public static final int GPU_TIMING_SCOPE_WORLD_OUTLINE = 5;
public static final int GPU_TIMING_SCOPE_WORLD_SEE_THROUGH = 6;
public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP = 7;
public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH = 8;
public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);
```

The appended selectors are `static final int` constants only; the JNI method signature
`dx12GpuTimingScope(long, int, boolean)` is unchanged, so no ABI signature or manifest change is
needed.

Native export: `renderer/crates/native/src/exports/w6.rs`
(`Java_com_xgdt_dx12_dx12_Dx12Native_dx12GpuTimingPoll`) → `state::gpu_timing_poll()`. The export
marshals the string itself; no `bridge.rs` change was made. The follow-up scope export
(`Java_com_xgdt_dx12_dx12_Dx12Native_dx12GpuTimingScope`) → `state::gpu_timing_scope(ctx, scope,
begin)` → `Bridge::gpu_timing_scope`: `GpuPass::from_timing_scope` resolves `scope = 1` to
`GpuPass::WorldRaster` and `scope = 2..8` to `WorldSky`, `WorldClouds`, `WorldWaterMask`,
`WorldOutline`, `WorldSeeThrough`, `WorldAlwaysOnTop` and `WorldAlwaysOnTopDepth`; `0`, unknown
ids, a missing/closed encoder, a disabled session or timing off are silent no-ops. It is `void`
and never throws, submits or waits.

Text format (`gpuTiming v1`), one header line then zero or more frame lines:

```text
gpuTiming v1 enabled=1 freq=10000000 slots=8 max_queries=128 frames=12 dropped_no_slot=0 dropped_overflow=0 dropped_abandoned=0 dropped_empty=0 pending=1 anomalies=0 report_dropped=0
f seq=10 full_us=1234.500 rt_shadow_us=12.250 path_trace_us=900.000 path_trace_rr_us=120.000 world_raster_us=512.000
```

* The call is a **drain**: it returns only captures completed since the previous call. It never
  waits for in-flight captures; call it again later.
* Tokens are space-separated `key=value`. Header `frames` and `dropped_*` / `anomalies` are
  session-cumulative; `pending` is the current in-flight count; `report_dropped` counts completed
  captures dropped from the 1024-entry report queue before a drain.
* Disabled session, no session, or unavailable ring: exactly `gpuTiming v1 enabled=0\n`.
* Unknown header tokens and frame tokens are ignored by the Java parser for forward compatibility.

## Bench row fields and log line

Added to every matrix row by `gpuTimingRow(acc)` (order: after `fgCaptureCaveat`):

| field | type | meaning |
|---|---|---|
| `gpuTimingEnabled` | boolean | `true` only when `DX12_GPU_TIMING=1` was read by Java **and** the native header reported `enabled=1`. `false` on every default-off row. |
| `gpuPassMs` | object \| null | per-pass summary keyed by native label; `null` when disabled or no pass samples in the window. Each entry: `count`, `mean`, `p50`, `p95`, `max`, and `share` (pass mean ÷ whole-capture mean) when the frame mean is positive. |
| `gpuFrameMs` | object \| null | whole-capture-span summary (`count`, `mean`, `p50`, `p95`, `max`); `null` when disabled or no frame samples. |
| `gpuTiming` | object | always present meta block: `requested`, `nativeEnabled`, `nativeDisabledSeen`, `frequencyHz`, `windowFrames`, `headerFrames`, `droppedNoSlot`, `droppedOverflow`, `droppedAbandoned`, `droppedEmpty`, `pending`, `anomalies`, `reportDropped`, `caveat`. |

Percentiles use the nearest-rank convention of the existing `FrameTimeRecorder`
(`index = ceil(q·n) − 1`, clamped). Sample rings hold at most 4096 samples per label and overwrite
the oldest.

**Sampling window.** When timing is requested, the bench polls the native ring from `tickFps`
(each 20 Hz tick while the fps window is open) and once more at window end. At window start it
drains once and discards those samples, so warm-up captures do not count; header facts (enabled,
frequency, session-cumulative counters) are retained. Captures reaped during the window are
asynchronously completed submissions, so a capture begun just before the window can land in it and
the last few in-flight captures at window end are simply absent until the next poll/window (the
ring never waits for them). This is why the row's `windowFrames` can be smaller than `benchFrames`.

**Log line** (`System.err`, so it reaches `latest.log`): when `DX12_GPU_TIMING=1`,

```text
[bench] scenario '<id>' gpuTiming frames=4 freqHz=10000000 frameMs[count=4 mean=3.500 p50=3.000 p95=5.000 max=5.000] rt_shadow[count=4 mean=0.475 ...] ... dropped(noSlot=1 overflow=0 abandoned=2 empty=0) anomalies=3 pending=1
```

Disabled or requested-but-native-disabled runs log the matching `gpuTiming disabled …` /
`gpuTiming requested but native ring disabled …` line instead.

**Bench switch.** `scripts/bench.ps1 -GpuTiming` sets `DX12_GPU_TIMING=1` for every bench client
it launches; omitting it clears `DX12_GPU_TIMING` from the script environment first. The script
prints `gpu timing: on (-GpuTiming; DX12_GPU_TIMING=1 inherited by the bench client)` or
`gpu timing: off (DX12_GPU_TIMING cleared from the bench client environment)` in the launch plan,
including `-DryRun`. The existing Java gate log line (`matrix gate: ... gpuTiming=on(...)`) is
the in-client confirmation that the variable reached the child. `Dx12BenchEntrypoint` row
semantics are unchanged; no Java file was modified for the switch. `-Mode parallel` is still
image-only (GPU contention makes pass timings incomparable between slots).

## Tests added and run

CPU-only (no GPU, no client, no deploy):

* `redstone-gpu` unit tests (`timing::tests`): strict env gate; idle core does no work;
  ring slots are reused only after `poll` observes the fence complete; captures are reaped in
  sequence order; stray end/abort consume no query; abort/empty/overflow never resolve or leak a
  slot; nested begin; a foreign encoder abandons an unresolved capture but cannot steal a planned
  one; tick conversion with queue frequency and backwards-tick clamping; absent passes omitted
  from the report format; every pass label covered once; the first seven labels/ordinals are
  unchanged and the 23-label table is exact (`world_raster` keeps ordinal 15; the seven appended
  labels take ordinals 16..22). `timing_scope_selectors_are_explicit_and_world_pass_labels_are_appended`
  pins selectors 1..8 and their pass/ordinal/label mapping (`0`, `9` and `u32::MAX` map to nothing;
  the 15 native labels have no timing selector). `world_raster_report_row_is_bounded_and_ordered_after_landed_labels`
  records the original 16 labels into 33 queries with `world_raster_us` last, and
  `every_label_twice_still_fits_the_slot_and_appended_labels_report_in_order` records all 23
  labels twice: 93 queries plus the frame-end timestamp fit the 128-query slot, every label sums
  its two spans, and the appended labels report after `world_raster` in ordinal order.
* `redstone-native --lib`: existing suite plus one CPU source-contract test
  (`gpu_timing_source_contract_labels_boundaries_and_docs`) that reads `state.rs` and this
  document, asserts every `GpuPass` label has a coverage-table row here, and asserts each new
  label's begin/end site brackets its intended dispatch/recording call. For all eight Java-emitted
  scopes it pins selectors 1..8 and the corresponding `GpuPass` variants on both sides, the Java
  `GPU_TIMING_SCOPE_WORLD_*` constants and label-to-selector switch arms, the
  `dx12GpuTimingScope` declaration, the strict `DX12_GPU_TIMING` gate, the exact `Main`/`Solid`
  predicate, the refused-pass guard, and that Java records each scope after `dx12BeginRenderPass`
  and before `dx12EndRenderPass` (and closes/re-opens it around a subpass transition). The GPU
  `#[ignore]`d probes remain ignored.
* Java (`Dx12BenchGpuTimingTest`, 9 tests): env gate; default-off row has only disabled markers;
  requested-but-native-disabled is not reported enabled; parsing four completed frames into
  per-pass and whole-capture summaries with exact count/mean/p50/p95/max/share; absent pass labels
  are not zero-filled; summary log line; warm-up drain keeps header facts; new window resets;
  malformed tokens ignored; bounded sample ring percentiles.
* Java (`Dx12WorldRasterTimingScopeTest`, 5 tests): strict env gate; `Main`/`Solid` accepted by
  the world-raster predicate; all eight selectors `1..8` and their Java constants / native
  declaration pinned; every mapped 26.4 label maps to its selector and unknown, case/whitespace
  variant, refused OIT (`Terrain`), debug-group (`Blit sky`/`Blit clouds`), texture-target
  (`Entity Outline`) and non-world (`GUI`/`HUD`/`LOD`) labels stay at `0`; source-contract order
  of the scope open/close around the native render-pass calls, with the refused-pass guard and
  subpass transition covered.
* `python renderer/tools/abi/gen_abi.py --check` passes with the additive
  `dx12GpuTimingScope` entry alongside `dx12GpuTimingPoll` (and the existing additions).

Commands used are listed in the change report; all exited 0 except where noted.

## Runtime validation status (honest caveats)

### Previously landed scopes

* The async ring and the 15 native labels have live `-GpuTiming` evidence from the 2026-12-20
  round-6/follow-up runs (e.g. `fleet-gpu-timing2`, `fleet-nrc-update-perf`,
  `fleet-rr-path-guides`): `gpuTimingEnabled=true`, 100 MHz, zero dropped slots/overflow/abandoned
  and zero anomalies on those runs.
* `world_raster` (selector 1) **has** been observed in a live `-GpuTiming` run
  (`fleet-world-raster-timing`, 2026-12-21, max-quality all-on; evidence
  `docs/evidence/fleet-world-raster-timing-20261221.jsonl`): `gpuTimingEnabled=true`, anomalies=0,
  dropped=0/0/0, `world_raster` n=75 mean 0.259 ms, p95 0.295, max 0.330. The label predicate is
  pinned to the deobfuscated 26.4 client's `LevelRenderer.addMainPass` (`Main`/`Solid`), and that
  run confirms the Java->native scope path end to end for selector 1.

### This slice (the seven appended world frame-graph labels)

This slice was produced under a no-client/no-deploy/no-GPU-test instruction. Therefore:

* **None of `world_sky`, `world_clouds`, `world_water_mask`, `world_outline`,
  `world_see_through`, `world_always_on_top` or `world_always_on_top_depth` has been observed in a
  live `-GpuTiming` run.** They are implemented and CPU-tested only. No measured `gpuPassMs` row
  exists for them, and no A/B overhead or determinism check was run for this slice.
* Their label strings and selectors are pinned to the deobfuscated 26.4 client bytecode
  (`LevelRenderer.addSkyPass`, `addCloudsPass`, `executeWaterMask`, `executeOutline`,
  `executeSeeThrough`, `executeAlwaysOnTop`) and to Java/native source-contract tests, not to a
  live capture. If a future client renames a label, that label is **absent** from the rows (never
  zero or misattributed); the tests guard only the predicate text, not the client's string at
  runtime. A populated `<label>_us` token in a `-GpuTiming` row (with `anomalies=0` and
  `dropped_overflow=0`) is what would settle each one.
* The native `EndQuery`/`ResolveQueryData` ordering is unchanged: the new scopes only invoke the
  existing `dx12GpuTimingScope` path with different selectors. No D3D12 debug-layer run has
  exercised the new calls, so "no query errors / ERROR 1319" and clean teardown remain argued from
  the state machine and the already-observed selector-1 path, not observed for the new labels.
* No `bench_gpu_timing` config key exists; the bench switch sets the environment for the child,
  and the bench still needs `bench_matrix=1` as before. No bench script or config UI was changed
  by this slice.
* Residual risks once the new labels are run on GPU: the selector runs inside an already-open
  command list at the same pass boundaries as `world_raster`; the draw-state cache is invalidated
  at each instrumented pass boundary in timing-on runs (part of the timing-on overhead, and now
  also at the seven additional pass boundaries); timestamp quantisation/overhead differs per GPU;
  an over-full capture is still dropped whole (`dropped_overflow`, no partial resolve); `full_us`
  still excludes uninstrumented work before the first recorded span, and FG-generated frames and
  other queues remain absent as described above.
