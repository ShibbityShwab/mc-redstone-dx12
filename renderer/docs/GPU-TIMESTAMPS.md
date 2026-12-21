# GPU pass timestamps — opt-in async ring (X-033 / INF-01)

Status: **implemented and CPU-tested only**. This document describes exactly what was built,
how to enable it, what the numbers mean, and what has **not** been validated on a GPU.
X-033 follow-up adds the Java-emitted `world_raster` scope (the 26.4 main world render pass);
it is CPU-tested and pinned against the deobfuscated 26.4 client bytecode, but has not yet been
exercised in a live `-GpuTiming` run.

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
* **Java-emitted world scope**: the encoder reads `DX12_GPU_TIMING` once
  (`Dx12CommandEncoderBackend.GPU_TIMING_SCOPE_REQUESTED`, strict `"1"`). Off the default path
  makes no `dx12GpuTimingScope` JNI call, never evaluates the render-pass label supplier and
  records nothing on the command list; on, the two calls per main world pass go through the
  same `GpuPassTimers` ring.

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
  Java-emitted scope, `world_raster`, is the exception in *where* its timestamps come from (two
  `dx12GpuTimingScope` calls around the main render pass instead of a native dispatch wrapper) but
  not in what it measures: it brackets only the main world pass, and every other instrumented
  stage is recorded after that native pass has closed, so `world_raster` is disjoint from the
  other labels in the 26.4 frame order.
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

The whole-capture span is automatic for every capture.

### Still NOT instrumented

These remain open and are **absent**, not zero:

* Java-emitted world raster passes other than the main pass: the 26.4 frame graph's separate
  `Sky`/`Clouds` passes, the water-mask pre-pass, `Outline`, `See through features`,
  `Always on top features` and the refused OIT layout (`Dx12CommandEncoderBackend` and the
  Java-only LOD / shader-pack renderers). `world_raster` covers only `Main`/`Solid`; per-draw
  timestamps are deliberately not recorded (they would overflow any bounded capture and are not
  a per-pass measure);
* Java-driven draws/pipelines outside the main world pass (recorded through generic
  `dx12Draw*`/`dx12SetPipeline` exports in `exports/w2.rs`/`w6.rs` and `Dx12RenderPassBackend`),
  including the LOD and shader-pack passes. `dx12BeginRenderPass`/`dx12EndRenderPass` themselves
  stay uninstrumented for every other pass because the ABI carries no label for them;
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

The ring has 16 distinct labels; `world_raster` (ordinal 15) is appended after the 15 landed
labels so existing ordinals and report token order are unchanged. A capture holds at most 128
timestamps, including the final frame-end timestamp; the `redstone-gpu` contract test asserts
that two spans of every label plus the frame end fit (16 × 4 + 1 = 65). If extra repeated calls
push a capture past 128 queries, the existing whole-capture overflow drop applies
(`dropped_overflow`); no partial range is resolved.

## ABI

`Dx12Native.java` (ABI v2 addition, pinned in `renderer/tools/abi/abi_manifest.json` and
`data/java-signatures.txt`; `renderer/docs/ABI.md` is generated):

```java
public static native String dx12GpuTimingPoll();
public static final int GPU_TIMING_SCOPE_WORLD_RASTER = 1;
public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);
```

Native export: `renderer/crates/native/src/exports/w6.rs`
(`Java_com_xgdt_dx12_dx12_Dx12Native_dx12GpuTimingPoll`) → `state::gpu_timing_poll()`. The export
marshals the string itself; no `bridge.rs` change was made. The follow-up scope export
(`Java_com_xgdt_dx12_dx12_Dx12Native_dx12GpuTimingScope`) → `state::gpu_timing_scope(ctx, scope,
begin)` → `Bridge::gpu_timing_scope`: `scope = 1` resolves to `GpuPass::WorldRaster`
(`GpuPass::from_timing_scope`); `0`, unknown ids, a missing/closed encoder, a disabled session or
timing off are silent no-ops. It is `void` and never throws, submits or waits.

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
  unchanged, the 16-label table is exact (with `world_raster` appended at ordinal 15), and two
  spans of every label plus the frame end fit the 128-query slot. The follow-up adds
  `timing_scope_selectors_are_explicit_and_world_raster_is_appended` (scope id `1` maps only to
  `WorldRaster`; `0`, `2` and `u32::MAX` map to nothing; ordinal/label order pinned) and
  `world_raster_report_row_is_bounded_and_ordered_after_landed_labels` (all 16 labels in one
  capture produce 33 queries, `world_raster_us` is the last frame-line token and its span is
  exactly the adjacent begin/end ticks).
* `redstone-native --lib`: existing suite plus one CPU source-contract test
  (`gpu_timing_source_contract_labels_boundaries_and_docs`) that reads `state.rs` and this
  document, asserts every `GpuPass` label has a coverage-table row here, and asserts each new
  label's begin/end site brackets its intended dispatch/recording call. For `world_raster` it
  additionally pins the selector `1` on both sides, the Java `dx12GpuTimingScope` declaration,
  the strict `DX12_GPU_TIMING` gate, the exact `Main`/`Solid` label predicate, and that Java
  records the scope after `dx12BeginRenderPass` and before `dx12EndRenderPass` only for a
  non-refused `Main`/`Solid` pass. The GPU `#[ignore]`d probes remain ignored.
* Java (`Dx12BenchGpuTimingTest`, 9 tests): env gate; default-off row has only disabled markers;
  requested-but-native-disabled is not reported enabled; parsing four completed frames into
  per-pass and whole-capture summaries with exact count/mean/p50/p95/max/share; absent pass labels
  are not zero-filled; summary log line; warm-up drain keeps header facts; new window resets;
  malformed tokens ignored; bounded sample ring percentiles.
* Java (`Dx12WorldRasterTimingScopeTest`, 4 tests): strict env gate; `Main`/`Solid` accepted and
  the other 26.4 pass labels / case or whitespace variants rejected; scope selector `1` and the
  native declaration pinned; source-contract order of the scope open/close around the native
  render-pass calls, with the refused-pass guard and subpass transition covered.
* `python renderer/tools/abi/gen_abi.py --check` passes with the additive
  `dx12GpuTimingScope` entry alongside `dx12GpuTimingPoll` (and the existing additions).

Commands used are listed in the change report; all exited 0 except where noted.

## Runtime validation status (honest caveats)

This change was produced under a no-client/no-deploy/no-GPU-test instruction. Therefore:

* No matrix run with `DX12_GPU_TIMING=1` has been executed. There is **no** measured
  `gpuPassMs`/`gpuFrameMs` row, no A/B overhead measurement, and no determinism check across two
  runs.
* `world_raster` has not been observed in a live `-GpuTiming` run either: the label predicate is
  pinned to the deobfuscated 26.4 client's `LevelRenderer.addMainPass` (`Main`/`Solid`), not to a
  live capture. If a future client changes that label, `world_raster` will be **absent** from the
  rows (never zero or mislabelled), and the Java source-contract test only guards the predicate
  text, not the client's label string. Seeing a populated `world_raster_us` token in a
  `-GpuTiming` row (and `anomalies=0`) is what settles it.
* No D3D12 debug-layer run has exercised the ring, so "no query errors / ERROR 1319" and clean
  teardown are argued from the state machine and the submit ordering, not observed. The CPU tests
  cover the ordering rules; only a real run can confirm the runtime and driver behaviour.
* The `-GpuTiming` switch was exercised only by `-DryRun` and a child-environment inheritance
  probe in this change; it has not driven a live matrix run. No live run has confirmed the Java
  `matrix gate: ... gpuTiming=on(...)` line or produced populated `gpuPassMs` rows.
* No `bench_gpu_timing` config key exists; the bench switch sets the environment for the child,
  and the bench still needs `bench_matrix=1` as before.
* Expected residual risks once run on GPU: timestamp frequency/quantisation differs per GPU; an
  enabled validation layer may report the `EndQuery`/`ResolveQueryData` calls if the engine's list
  is in an unexpected state (it is outside render passes at submit by construction); `full_us`
  undercounts uninstrumented work before the first pass; the draw-state cache is invalidated at
  each pass boundary in timing-on runs, which is part of the timing-on overhead; FG-generated
  frames and other queues are absent as described.
