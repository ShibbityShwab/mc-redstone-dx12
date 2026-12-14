# COMMAND.md — W2 D3D12 command core

Status: **W2 deliverable** (command allocators/lists, ring, fence tickets, deferred deletes,
copies, clears, render passes). Implementation: `renderer/crates/gpu/src/cmd.rs`; host:
`renderer/tools/dx12host --command-smoke`. Contract sources:
`renderer/docs/PORTING-MANIFEST-core.md` C5/C6 (+ C9's draw-state recording), §2, §4;
`renderer/docs/RESOURCES.md`; `renderer/docs/FOOTPRINT.md`; `renderer/docs/CONTRACTS.md`;
and the frozen oracle `native/src/dx12_device.cpp` (tag `cpp-reference-2026-12-13`):
2530-2926 (encoder/ring/fence), 2927-3760 (copies, clears, render pass), 5033-5637
(dispatch + draw state), `dx12_device.h` 267-382 (`CommandContext`).

This layer owns the first `ExecuteCommandLists`. It records GPU work, submits it and signals
the device queue fence; it never waits inside `submit` and it never deletes a resource the GPU
may still reference.

## 1. API map

| Item | Module | Oracle |
|---|---|---|
| `CommandSync` (open-list count + highest queue-fence value) | `cmd` | `gOpenListCount` + `gCtx.queueFenceValue` 2667/2761/2799/2930 |
| `RetireQueue<T>`, `RetireStats`, `Retired` | `cmd` | `flushPendingDeletes` 867-953, `destroyObject` 1940-1946 |
| `FenceTicket` | `cmd` | `submitCommandList` 2833, `surfaceFences` 2813-2824 |
| `CommandContext::{new, begin, begin_with_wait, end, submit, wait_for_fence, wait_idle}` | `cmd` | 2530-2926 |
| `CommandContext::{retire, flush_deletes, drain_deletes, destroy}` | `cmd` | 2563-2590, 7252 |
| `CommandRing` (3 × allocator/list, `ring_slot`) | `cmd` | P55 2597-2614, 2766-2791 |
| `CommandContext::{transition_texture, transition_buffer, uav_barrier}` | `cmd` | 2388-2484, 3163-3169 |
| `CommandContext::{copy_buffer_to_buffer, copy_buffer_to_texture, copy_texture_to_buffer, copy_texture_to_texture}` | `cmd` | 3013-3587 |
| `CommandContext::{clear_color, clear_color_optimized, clear_color_region, clear_depth, clear_depth_region}` | `cmd` | 3152-3226 |
| `optimized_color_clear`, `color_clear_matches_hint` (optimized-clear pairing) | `cmd` | 1666-1683 + `ClearRTV` 3152-3226 |
| `ValidationCounts`, `ValidationMessage`, `ValidationSeverity`, `classify_validation_message`, `ValidationTail` | `cmd` | probe only (debug-layer assertion) |
| `ColorAttachment`, `DepthAttachment`, `CommandContext::{begin_render_pass, end_render_pass, set_scissor}` | `cmd` | 3589-3754 |
| `DrawState`, `ForeignDispatch`, `CommandContext::rebind_own_draw_state` | `cmd` (+ `pipeline`) | 5145-5155 |
| `CommandContext::{set_pipeline, set_vertex_buffer, set_index_buffer, push_descriptors, draw_indexed_instanced, draw_instanced, dispatch_compute}` | `cmd` | 5157-5775 |
| `CommandContext::{draw_indexed_indirect, draw_indirect, draw_indexed_indirect_count}` | `cmd` | 5711-5768 |
| `Device::command_signatures`, `CommandSignatures::{indexed, non_indexed}`, `DRAW_INDEXED_ARGUMENT_STRIDE` (20), `DRAW_ARGUMENT_STRIDE` (16) | `device` | 1378-1405 |
| `subresource_index`, `COPY_SCRATCH_*`, `COMMAND_WAIT_TIMEOUT` | `cmd` | 3420-3427, 2288, 2638 |
| `command_smoke`, `CommandSmokeReport` | `cmd` | probe only (`--command-smoke`) |

`CommandContext` holds the ring, the `ResourceStateTracker`, the per-context
`FrameViewAllocator`, the lazily created `DrawHeap`, the packed-copy staging blocks and one
retire queue. It does **not** own the `Device`; methods that need it take `&Device` explicitly,
which is also what keeps the CPU half testable without a device.

## 2. Ownership and lifetime

```
Device ──owns──> queue fence (ID3D12Fence) ──cloned raw──> CommandContext.queue_fence
   │                                                              │
   └──> CommandContext { ring: 3×(allocator, list, slot_fence)    │
                         tracker, resources: id → ID3D12Resource   │
                         frame_views, draw_heap, copy_scratch      │
                         retire: RetireQueue<Retired> }  ──shares──> CommandSync
```

* **One list open per context.** `begin` is idempotent, `end` is idempotent, `submit` closes
  first. A second `begin` while open is not an error (the oracle's P33 fix); a second
  `begin_render_pass` while a pass is open is a typed error.
* **Three slots, three frames in flight.** `begin` picks `ring_slot(submits)` (the oracle's
  `fenceValue % 3`), waits *that slot's* last submitted fence with a 5 s bound, then resets
  allocator and list. Frame N therefore reuses frame N−3's slot after its submission
  completed. `DX12_CMD_RING=0` (the oracle's A/B switch) is **not** ported: there is no
  call site left that wants the serial behaviour.
* **`Drop` does not wait.** Dropping a context releases the COM references it holds; a context
  that still has in-flight work or deferred objects logs one warning line and drains the
  queue. The shipped teardown path is `CommandContext::destroy(device)`: close a stray list,
  wait the last ticket, drain the queue.
* **The context's retire queue is private; the counters are shared.** Open-list count and
  queue-fence value live in `CommandSync` (`Arc<Mutex<..>>`, cloned by every context), so a
  destroy from context A that races context B's open list still takes the sentinel path.
  `RetireQueue<T>` itself is generic so the surface layer and W3 passes can each own one.

## 3. Ring and fence-ticket contract

1. `begin` → `begin_with_wait(device, slot.last_fence)`.
2. wait: `device.fence().wait(value, Some(5 s))`; a timeout returns
   `GpuError::FenceTimeout` **and** logs the oracle's grep-able
   `waitFence: TIMEOUT value=… completed=…`.
3. `allocator.Reset()` then `list.Reset(allocator, None)`; `list_open = true`;
   `sync.begin_list()`; tracker/frame views/staging reset; draw state invalidated.
4. `end` → tracker's `finish_list()` barriers (every tracked resource back to `COMMON`),
   staging blocks retired, `list.Close()`, `list_open = false`, `sync.end_list()`.
5. `submit` → (empty list: no `ExecuteCommandLists`, returns the current queue-fence value) →
   `ExecuteCommandLists` → `Fence::signal_next(queue)` → `sync.update_queue_fence(value)` →
   `slot.last_fence = value` → `FenceTicket`.
6. `wait_for_fence(device, ticket, timeout)` → `Fence::wait` with `COMMAND_WAIT_TIMEOUT`
   default; the completed value is inclusive.
7. **The token's source is the device counter, not only this sync group's submits.**
   `CommandContext::new` attaches the device queue fence's `Arc<FenceValues>` to its
   `CommandSync`; `CommandSync::queue_fence_value()` is the maximum of the values this group
   recorded and the device fence's latest handed-out value. The oracle had one process-wide
   `gCtx.queueFenceValue`, so a submit from a context with its own `CommandSync` (the DXR smoke
   probe in `Dx12Device`'s constructor, `redstone_rt::stats`/`sun_mask` helpers) still has to be
   visible to Java's `dx12GetFenceValue() + 1` token. Without the attachment the session's
   value could stay behind the device fence: the token was already complete, `awaitCompletion`
   returned before the self-test's own list executed, and the Java command-layer self-test
   intermittently read a zeroed READBACK buffer (`buffer copy readback mismatch at 1`, 2026-12-13
   23:02/23:17/23:25 — the passing 23:27 run was the same code winning the race).
   Regression: `crates/gpu/tests/self_test_command_layer_gpu.rs` reproduces the out-of-band
   submit first, then asserts the Java token equals the self-test submission's own signal and
   exercises the exact 256-byte buffer write→copy→readback and the 8x8 RGBA8 texture
   write→copy→readback 25 times. `cmd::tests::command_sync_mirrors_the_attached_device_fence_counter`
   pins the pure counter rule.

`FenceTicket` values are never reused, are monotonic, and are what the W2 surface records per
back buffer (the oracle writes `surfaceFences[currentImageIndex] = queueFenceValue` at
2813-2824). The handoff documented in `SURFACE.md` §5.1 is
`submit → ExecuteCommandLists → Signal(queue fence) → surface.note_submitted(ticket.value())`;
the last step belongs to the integration layer because `gpu::surface` is outside this task's
write scope, and `Surface::note_submitted(fence_value: u64)` takes exactly the ticket value.
A submit does not wait; the caller decides when to wait.

## 3.1 Asynchronous submit/present worker (W5.s)

`CommandContext` has two submit callers: `dx12Submit` (Java's synchronous fallback, on the render
thread) and the async worker (`async_render.rs`), which runs the oracle's `renderThreadFunc`
equivalent off the render thread:

| Phase | Render thread | Worker |
|---|---|---|
| begin | `dx12AsyncRenderBeginFrame(ctx)` | announces recording-ready |
| record | commands already recorded / list open | waits commands-ready (5 s guard) |
| submit | `dx12AsyncSendCommandsReady(ctx)` | `CommandContext::submit` → `end` + `ExecuteCommandLists` + `Signal` |
| settle | `dx12AsyncRenderWaitComplete` (deferred, next frame start) | publishes submit-done **before** Present |
| present | `dx12PresentSurface` skips (worker owns it) | `Surface::present` |
| acquire | `dx12AcquireSurface` waits `presented >= submitted` | — |

Rules this layer depends on:

* **Recording stays on the render thread.** The worker never calls `CommandContext::begin`,
  `begin_command_list` or any recording method: `allocator.Reset` would discard the frame the
  render thread just recorded (the oracle's P33 bug). It only closes, executes, signals and
  presents.
* **The bridge mutex is the serializer.** All worker GPU calls go through the same
  `Mutex<Bridge>` as every export, so the command context, the deferred-delete queue and the
  handle registry stay single-threaded; the worker is only off the render thread's critical path.
  The worker holds no control lock while calling the bridge, and the teardown gates take the
  control lock before the bridge lock, which keeps the lock order acyclic.
* **`flush_deletes` moves to the worker** (inside the bridge's `submit_command_list`, after
  `Execute+Signal`; `CommandContext::submit` itself still does not flush) and again after Present
  (`present_surface`). The oracle flushes after the present fence (`dx12_device.cpp:7252`) for
  exactly this reason: display-controller work can outlive the list.
* **Teardown quiesces first.** `dx12DestroySurface`/`dx12DestroyCommandEncoder`/
  `dx12ConfigureSurface` abandon an in-flight frame on that surface/context and wait the worker
  idle (10 s bound) before touching the swapchain or the registry. The worker holds only
  generation-checked `u64` handles, so a timed-out teardown ends in a typed handle error, never a
  use-after-free.
* **A settle timeout is recoverable.** If the worker is still waiting for commands, the timeout
  abandons the frame so the next `begin_frame` can engage again (the C++ audit item 2.9 left the
  context latched forever). If the worker is mid-submit, the latch stays: it still owns the list.

Verification (no client, no Minecraft):

```text
cargo test -p redstone-native --lib async_render::tests        # 8 thread-protocol tests
DX12_WORKSPACE=<repo> DX12_DEBUG_LAYER=1 cargo test -p redstone-native --lib \
  the_async_submitter_stress_offscreen_is_validation_clean -- --ignored --nocapture
```

The ignored test drives 240 offscreen frames of the exact production sequence on a hidden-window
swapchain, plus an unknown-context submit (typed failure), a settle timeout (latch recovery) and a
destroy with a frame in flight (prompt join). Evidence: `[dx12-async] destroy: … submitted=240
presented=240 submitFailures=1 presentFailures=0 …`, `debug_layer=1 error_lines=0`,
`removed_reason=0x00000000`. The JNI wiring and the full evidence are in
`JNI-BRIDGE.md` §19.

## 3.2 Parallel bundle recording and the main executor (W6 / P33)

`cmd` is also the parent-list half of the parallel-bundle subsystem. The typed objects live in
`redstone-gpu::{descriptor_partition, fence_manager, bundle, executor}`; the JNI surface is
`native/src/async_parallel.rs` and the contracts are `JNI-BRIDGE.md` §20.

| Piece | Type | Contract |
|---|---|---|
| descriptor partition | `descriptor_partition::PartitionedDescriptorAllocator` | draw heap split into 4 frame slots × N workers; `base = slot*frameSlots + syncReserve + worker*slotsPerRegion`; atomic bump, typed exhaustion, CPU-mirror SRV copies |
| fence manager | `fence_manager::AsyncFenceManager` | own `ID3D12Fence` + `SetEventOnCompletion` monitor thread; registration/timeout/cancel outcomes; callbacks invoked outside the lock |
| bundle recorder | `bundle::BundlePool` / `BundleRecorder` | per-worker `D3D12_COMMAND_LIST_TYPE_BUNDLE` allocators: 4 frame slots × 16 batches; **the 17th batch in one frame is a typed rejection**, not a reset of an in-flight allocator |
| executor | `executor::AsyncExecutor` | 4 × (`DIRECT` allocator, list) + own fence; non-blocking `try_begin_frame`; barriers then bundles in order; `end_frame` executes and signals |
| parent replay | `CommandContext::execute_bundle` | `ExecuteBundle` on the open list, then `DrawState::invalidate` (the bundle's PSO/root signature survive into the parent) |

Rules that are tests, not comments:

* **The parent list binds the bundle's heap.** A bundle does not inherit descriptor heaps; the
  recorder binds `DrawHeap::raw()` at `begin` and the session encoder already holds the same
  `Arc<DrawHeap>`. A mismatch is debug-layer ERROR 693 (caught by
  `crates/gpu/tests/parallel_bundle_gpu.rs`).
* **Buffers are prepared on the parent.** Bundles cannot contain `ResourceBarrier`; the caller
  transitions the CBV/vertex buffers and index buffers (and samples)
  through `CommandContext::{transition_buffer,transition_texture}` before replay — the
  `dx12AsyncPrepare*` exports do exactly that for Java.
* **Bundles replay in insertion order**, after every queued barrier, and `end_frame` never waits
  for the GPU. `try_begin_frame` refuses a slot whose previous fence has not completed.
* **One lock per worker.** `BundlePool` keeps `Mutex<BundleRecorder>` per worker, so the bridge
  mutex is the only cross-worker serializer; no path takes the bridge lock while holding a
  recorder (or vice versa).

Verification (GPU lease, no Minecraft):

```powershell
$env:DX12_WORKSPACE = (Resolve-Path ..).Path
$env:DX12_DEBUG_LAYER = "1"
cd renderer
cargo test -p redstone-gpu --test parallel_bundle_gpu -- --ignored --nocapture
cargo test -p redstone-native --lib state::tests::the_p33_parallel_subsystem_initializes_and_replays_a_bundle -- --ignored --nocapture
```

The first test records a known fullscreen red triangle into a bundle, replays it on a parent
render pass and asserts every one of the 512 read-back pixels is red (a missed `ExecuteBundle`
leaves the black clear). It also exercises the descriptor partition/CBV/SRV writers, the executor
ring (two frames, one bundle, two barriers) and the fence manager (signal 7 → wait → immediate
callback), and asserts the validation window is clean (`corruption=0 error=0 warning=0`) and DRED
has no breadcrumb/page fault. The second drives the same pieces through the JNI helpers and pins
the Java `Dx12AsyncContext` init gate (non-zero descriptor allocator and bundle pool), the typed
stale-handle paths, and the `dx12AsyncPrepare*`/`dx12ExecuteBundle` exports on a real encoder.
Evidence: `JNI-BRIDGE.md` §20.4.

## 4. Deferred deletes (`#921`)

The machine is `RetireQueue<T>::{retire, flush, drain_all}` plus `CommandSync`:

| situation at `retire` | `required_fence` | released when |
|---|---|---|
| any list open (process-wide count > 0) | `FENCE_BLOCKED_BY_OPEN_LIST` (`u64::MAX`) | the count reaches 0 **and** the value is back-filled to the current queue-fence value, then `required_fence <= completed` |
| no list open | `queue_fence_value + 1` | `required_fence <= completed` |

Rules that are tests, not comments:

* `flush(completed, sync)` back-fills the sentinel **only** when `sync.open_lists() == 0`;
  while any list is open a sentinel entry is never released, even for
  `completed = u64::MAX - 1`.
* The back-fill happens at most once per entry (`resolved_blocked` counter).
* Nothing is released while `required_fence > completed`; the entry stays queued.
* `drain_all` is the teardown path only (the caller guarantees GPU idleness); it is what
  `CommandContext::destroy` and `Drop` use.
* The queue is **not** flushed inside `end`/`submit`. The oracle flushes after the present
  fence (7252) because display-controller work can outlive the list; W2 callers run
  `flush_deletes()` at the same point.

`flush_deletes()` reads `ID3D12Fence::GetCompletedValue` from the context's cloned queue
fence, so it needs no `&Device` and can run from the render thread later.

## 5. Copies and clears

* **Buffer → buffer**: `CopyBufferRegion` with `COPY_SOURCE`/`COPY_DEST`; a DEFAULT-heap
  destination is returned to `GENERIC_READ` (the oracle's post-copy state, 3028-3037). Sizes
  and offsets must be 4-byte aligned (D3D12) and inside both buffers; both are typed errors.
* **Buffer → texture**: goes through `footprint::UploadPlan`. A compact source with
  `RowPitch % 256 == 0`, equal widths and a 512-aligned offset is one `CopyTextureRegion`;
  anything else is CPU-repacked into the context's 512-aligned **staging block** and copied
  with one legal footprint (the S5 fix). Blocks are 1 MiB, a request larger than a block gets a
  dedicated block, and `end` retires all of them. The destination is returned to `COMMON`
  explicitly (an explicit `COPY_DEST` does not decay, 3455-3457).
* **Texture → buffer**: `footprint::ReadbackPlan`. The 256-aligned pitch path is one copy; the
  compact per-row path is the oracle's documented **S5 residual** (spec-invalid footprint
  offsets) and is preserved bit-identically with a one-time `evidence` line, because fixing it
  needs the Java readback-allocation contract (Java-side, out of this task's scope).
* **Texture → texture**: same format, same mip, validated subresources; both sides return to
  `COMMON`.
* **Clears** use the per-context `FrameViewAllocator` (ERROR 538) and the
  `TextureDescription`-derived optimized clear hint; `clear_depth` takes a `ClearHint`
  (`ClearHint::REVERSED_Z_FAR` for the shipped reversed-Z profile) and rejects a colour hint
  at the type/error level, so the 23 k `ClearRTV/ClearDSV` advisories cannot return through
  this API. Region clears take a `ScissorRect`, not four raw integers.
* **The clear value must match the resource's creation-time optimized clear value** or the
  debug layer reports WARNING 820 (`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`) and D3D12
  silently loses the fast clear path. `clear_color_optimized` is the pairing-safe form: it
  reads the value from `TextureDescription::clear_hint`, the same value `resource.rs` passed
  to `CreateCommittedResource`, and rejects a texture with no colour hint
  (`CommandError::MissingClearHint`). `clear_color`/`clear_color_region` and a render pass'
  `ColorAttachment::with_clear` still accept arbitrary colours (W3 clears to fog/background
  colours), but a value that differs from the hint increments `gpu.cmd.clear.color.mismatch`
  and writes one `[dx12-cmd] clear value … differs from the optimized clear value …` evidence
  line, so the cost is visible without the debug layer. `color_clear_matches_hint` is the pure
  predicate behind both paths (bitwise comparison: `-0.0` against a `0.0` hint counts as a
  mismatch, the conservative direction).
* Every transition is planned by `ResourceStateTracker`: same-state transitions are
  suppressed, UPLOAD/READBACK heaps are never transitioned (the S3 guard), and the
  end-of-list `COMMON` restore is emitted by `end` for every tracked resource.
* **Acceleration-structure state (W4.1).** `ResourceState::RAYTRACING_ACCELERATION_STRUCTURE` is
  creation-time only: `ResourceStateTracker::transition` rejects any request whose target is that
  state and whose current/initial state is not (`TransitionError::AccelerationStructureTarget`).
  The rejection exists because the D3D12 debug layer reports ERROR 526 for such a barrier and the
  list then fails `Close` with `E_INVALIDARG`, losing the whole recording. Transitions *out* of AS
  state are legal and tracked normally; `decays_to_common` is false for AS (the state is sticky
  across command lists, which is what lets a TLAS built this frame be traversed next frame). A
  `BufferUsage::RAYTRACING_ACCELERATION` buffer therefore starts in AS state and is never handed
  to the tracker unless a pass explicitly moves it out.

## 6. Render passes: viewport ≠ scissor

`begin_render_pass(device, colors, depth, render_area)`:

* **viewport = the full attachment**, **scissor = `render_area`** (`PassViewport::for_attachment`,
  `CONTRACTS.md` §6). The API has no way to pass a sub-rectangle viewport; that is the
  GuiItemAtlas 48 px icon fix expressed as a type.
* Attachments: colour textures must carry `RENDER_ATTACHMENT`, depth must have a depth
  aspect, a pass needs at least one attachment, and the render area must be inside the
  attachment (typed error, never a silent clip).
* `ColorAttachment::clear(..)` / `DepthAttachment::clear(..)` clear before the pass; `None`
  means LOAD, which is what preserves the reversed-Z pre-clear (`depthClearFlag == 0`,
  3651-3666).
* `end_render_pass` returns every attachment to `COMMON` — `RENDER_TARGET`/`DEPTH_WRITE` are
  not promotable, and omitting the restore produced a per-frame validation ERROR and a TDR.
* `set_scissor(rect)` replaces the scissor only.

## 7. Draw-state recording (the C9 contract half)

* `set_pipeline(&Arc<GraphicsPipeline>, has_depth)` — the fast path compares
  `(root signature, PSO, topology)`, never the PSO pointer alone. A stale fast path after a
  provider dispatch was a `DEVICE_HUNG`.
* `set_vertex_buffer(slot, buffer, offset)` — **no stride argument**; the stride comes from the
  bound pipeline's corrected input layout (`PIPELINE.md` §3). A pipeline must be bound first.
* `push_descriptors(device, &[DrawBinding])` — validates the binding list against the
  pipeline's captured binding table (count and class per index), reserves a `PushTableLayout`
  from the `DrawHeap` ring, writes the real descriptors and the reflected **NULL tail**, binds
  the SRV/UAV root tables at their real ring offset, and inserts one UAV barrier per storage
  buffer. A count/class mismatch is a typed error instead of the oracle's silent wrong slot.
  The per-draw cost is covered in §7.2.
* `dispatch_compute(device, &ComputePipeline, constants, srvs, uavs, groups)` — validates
  counts, enforces the 64-DWORD constant budget through `RootConstantLayout`, writes the
  per-slot compute table (`slot = ring slot % 3`), dispatches, inserts the UAV barriers and
  invalidates the draw-state cache.
* `rebind_own_draw_state()` is the must-call restore. `ForeignDispatch::begin(&mut ctx)`
  returns a guard that holds the draw state, exposes the command list, and invalidates on
  drop — use it around every FFX/provider call (`success or failure`).

### 7.2 The per-draw fast path (LOD draw-throughput work)

The LOD profile (`1080p`, `lod_enabled=1`, RT/FG/HDR off, `render_scale=100`, 1188
`dx12PushDescriptors` + `dx12DrawIndexed` pairs per frame, async/bundle path idle) put the
Rust-vs-C++ gap in the serial per-draw path: `drawIndexed` 2.53 ms/frame vs the oracle's
1.24 ms. The GPU-layer profile is the leased test
`crates/gpu/tests/draw_path_perf_gpu.rs`, which records 1188 draws of the LOD shape
(one 256-byte-strided CBV + one `VoxelLod` SRV, then `DrawIndexedInstanced`) and a
terrain-like shape (4 CBV + 3 SRV), in release:

```powershell
python factory/cli.py lease acquire --kind gpu --owner w5-draw-perf --ttl 1800 --json
$env:DX12_WORKSPACE = (Resolve-Path ..).Path
cd renderer
cargo test --release -p redstone-gpu --test draw_path_perf_gpu -- --ignored --nocapture
```

Measured ns/draw (median of 12 rounds of 1188 draws; `DX12_DEBUG_LAYER=1` also passes with
`corruption=0 error=0 warning=0` and each frame's 64 texels exact):

| variant | before | after |
|---|---|---|
| push+draw, LOD shape (CBV+SRV) | 374–384 | 127–144 |
| push only, LOD shape | 253–257 | 37 |
| push+draw, terrain shape (4 CBV+3 SRV) | 886 | 166–214 |
| draw only (`DrawIndexedInstanced`) | 95–100 | 87–88 |
| `transition_buffer` micro | 25–32 | 2–8 |
| `DrawHeap::reserve` micro | 9.8 | 9.8 |
| SRV staging `CopyDescriptorsSimple` micro | 138–140 | 138–140 (skipped on a hit) |

What changed, and why it is semantics-preserving:

1. **The pipeline-derived push plan is cached per bound pipeline.** `DrawState::push_plan`
   holds the `PushTableLayout`, the expected `BindingClass` per entry, and the SRV/UAV root
   table indices, all computed once in `set_pipeline`. Every push still compares the live
   binding list against that class table and still returns the same typed
   `BindingCountMismatch`/`BindingClassMismatch` errors; the three binding-class scans and the
   layout construction merely moved off the draw path. A pipeline with more than
   `MAX_PUSH_BINDINGS` (24) entries uses `push_descriptors_unplanned`, the original per-draw
   validation.
2. **The last staged SRV table is reused within a list.** Vanilla's per-chunk-section draws
   bind the same atlas/lightmap/overlay views, so `SrvTableCache` keys
   `(srv_count, extra_srv, (view gpu handle, backing resource)…)` and reuses the same ring
   reservation's descriptors, skipping the `CopyDescriptorsSimple` copies and the ring
   reservation. A ring slot is written once per list (the bumped pointer never returns), so a
   cached table is byte-identical for the list's lifetime; `DrawState::invalidate` (called by
   `begin`, `executeBundle`, `rebind_own_draw_state`) clears the cache, and the next list
   selects a new ring section. Textures are still transition-tracked on every push (a texture
   used as an attachment between two pushes must come back to `SHADER_RESOURCE`), and UAV
   tables are never reused because their barriers are per draw.
3. **Descriptor-heap start handles are cached at creation.** `DescriptorHeap` stores
   `cpu_start`/`gpu_start`, so a copy or a table bind is pointer arithmetic instead of two COM
   `Get*DescriptorHandleForHeapStart` calls per descriptor.
4. **Transition same-state checks short-circuit in a per-context direct-mapped cache.**
   `CommandContext::state_cache` mirrors the tracker's `(ResourceId, state)` for the draw
   path; the tracker remains the only source of `StateBefore`, every state change updates the
   mirror (including the render-pass attachment restore to `COMMON`), and `begin`/`end` clear
   it. A cache miss falls through to the unchanged tracker path.
5. **Recording calls do not clone the COM list to check it.** `require_open` replaces the
   discarded `require_list` clone in `transition`, and the draw/draw-indexed methods borrow
   the list directly instead of `AddRef`/`Release` per call.

The JNI side (scratch arrays, lazy parallel-array reads) is in `JNI-BRIDGE.md` §4.6.1. The
remaining measured bottleneck after these changes is the D3D12 runtime's own
`DrawIndexedInstanced` (~87 ns/draw, the same call the oracle records) plus the Java-side
per-draw bookkeeping, which the native rewrite cannot remove.

### 7.1 Indirect draws

The two `ID3D12CommandSignature`s are created **once with the device** and live in
`Device::command_signatures()`, exactly like the frozen oracle's `gCtx.cmdSigIndexed` /
`cmdSigNonIndexed` (`dx12_device.cpp:1378-1405`):

| signature | argument type | record | byte stride |
|---|---|---|---|
| `indexed` | `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED` | `D3D12_DRAW_INDEXED_ARGUMENTS` (indexCount, instanceCount, startIndexLocation, baseVertexLocation, startInstanceLocation) | 20 |
| `non_indexed` | `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW` | `D3D12_DRAW_ARGUMENTS` (vertexCount, instanceCount, startVertexLocation, startInstanceLocation) | 16 |

`CommandContext::{draw_indexed_indirect, draw_indirect}` and the orphan
`draw_indexed_indirect_count` implement the oracle's contract
(`dx12_device.cpp:5711-5768`):

1. **Open list and open render pass are required** (`NoOpenList` / `NoRenderPass`); the
   `Device` supplies the signature, so the oracle's nullable `cmdSigIndexed` branch cannot
   occur.
2. **The argument range is validated before recording**: `offset % 4 == 0` (D3D12's argument
   alignment) and `offset + draw_count * stride <= commands.size()`; a violation is
   `CommandError::UnalignedIndirect` / `RangeOutOfBounds`. The counted variant validates the
   `UINT` count slot the same way (`countOffset % 4 == 0`, four bytes in the count buffer).
3. The argument buffer is transitioned to `INDIRECT_ARGUMENT` through the
   `ResourceStateTracker`; the counted variant transitions the count buffer too. `end` emits
   the tracked restore to `COMMON`, so a compute-written args buffer (the LOD path) is legal
   next frame without a manual barrier. The offscreen test reuses the same args/count buffers
   across three lists, so a missing restore would surface as the debug layer's "Before state …
   does not match" error; its validation window is clean.
4. `ExecuteIndirect(signature, draw_count, commands.raw(), offset, count_or_null, count_offset)`
   is recorded; a zero `draw_count` is a successful no-op (the D3D12 call would execute
   nothing) and does not touch the buffer's tracked state.
5. The counters are `gpu.cmd.draws` + `gpu.cmd.draws.indirect`, and
   `CommandStats::indirect_draws` appears as `indirect=` in `CommandStats::summary()`.

The JNI exports (`dx12DrawIndexedIndirect`, `dx12DrawIndirect`,
`dx12DrawIndexedIndirectCount`) return the ABI `jboolean`: every rejection above becomes
`false` with one logged `[dx12-native]` reason line, which is what the Java callers turn into
`IllegalStateException` (`JNI-BRIDGE.md` §4.6).

### 7.2 Compute dispatches through the JNI bridge (P69)

`dx12DispatchCompute` is the only packed-binding entry point in the ABI. Its contracts, from the
Java side down:

| Layer | Contract |
|---|---|
| Java | four parallel arrays per class, all in **elements**: `buffers[]`, `offsets[]`, `counts[]`, `strides[]`; `offsets` is the first structured element, `counts` the record count, `strides` the structured record size in bytes. `constants[]` is the `b0` DWORD block; `groupX/Y/Z` are thread-group counts. |
| JNI bridge | reads the arrays into `ComputeDispatchBinding`s, then `state::dispatch_compute` checks `srv.len == plan.srv_count()`, `uav.len == plan.uav_count()`, `constants.len <= plan.const_count()`, resolves every buffer handle as a `Buffer`, and converts element offsets/counts through `StrideBytes` (0 is rejected). Every failure is a returned `String`; success is `null`. |
| W2 `CommandContext::dispatch_compute` | writes this ring slot's SRVs then UAVs into the pipeline's shader-visible heap, transitions the buffers (`NON_PIXEL_SHADER_RESOURCE` / `UNORDERED_ACCESS`) through the tracker, binds `b0` first and the merged table second, records `Dispatch`, inserts one UAV barrier per UAV, invalidates the draw-state cache, and rebinds the context's own draw heap when it has one (the oracle's eager heap tail). |

The create side (`dx12CreateComputePipeline`) compiles the HLSL with `D3DCompile cs_5_1` (the
frozen oracle's `compileShaderBytecode` profile), builds the root signature/PSO and the
`COMPUTE_RING_SLOTS = 3` descriptor heap, and registers a handle. A failure returns `0` with one
error line; the Java callers fall back to CPU mesh generation (LOD) or skip the pass (shader
packs). The bridge compiles before creating the session, so bad HLSL cannot allocate a device.

The lease-gated probe is

```powershell
cd renderer
cargo test -p redstone-native --lib `
  state::tests::the_compute_dispatch_writes_a_uav_and_reads_it_back -- --ignored --nocapture
```

It compiles a `cs_5_1` shader that writes `0x00C0FFEE + threadId.x`, dispatches 4 groups, copies
the UAV to a READBACK buffer, and asserts `[00C0FFEE, 00C0FFEF, 00C0FFF0, 00C0FFF1]`; the wrong
create path (`b"definitely not HLSL"`) returns `0` first. Run it with `DX12_DEBUG_LAYER=1
DX12_DRED=1 DX12_LOG_VERBOSE=1` and `DX12_WORKSPACE` set to the repo root; the expected lines are
in `JNI-BRIDGE.md` §18.

## 8. `dx12host --command-smoke` and the deferred GPU run

```powershell
cd renderer
cargo run -p dx12host -- --command-smoke
```

The probe:

1. creates a 64×1 RGBA8 render-target texture (with its optimized clear hint), a 256-byte
   UPLOAD staging buffer and a 256-byte READBACK buffer,
2. **list 1 (ring slot 0)**: upload the staged row (single legal footprint: 256 B pitch,
   offset 0), copy the texture back into the readback buffer, clear the texture **with its
   creation-time optimized clear value** (`clear_color_optimized`), `submit`, wait the fence,
   read one byte (must be `0x7F`),
3. **list 2 (ring slot 1)**: copy the cleared texture back, `submit`, wait, read one byte
   (must be `0x00`, the `COLOR_ZERO` hint the creation path derived — distinct from the
   uploaded `0x7F`, which is what proves the clear executed),
4. after each fence wait bound the InfoQueue and read the **validation sink's** appended lines;
   when the debug layer is on, **any corruption/error/warning fails the probe**
   (`CommandError::ValidationDirty`) even if the readback is correct — the WARNING 820 that a
   mismatched clear raises is exactly what this assertion catches,
5. `destroy` the context and report counters. A failure **after** a submit always tears the
   context down (which waits the last ticket) before returning, so the probe's own error path
   cannot release resources with GPU work in flight (the debug-layer ERROR 921 final-release
   class seen in an earlier session of `dll-diag-validation.log`).

It was **not run** in this task (no GPU lease). The exact deferred command, from the repo
root after building the workspace:

```powershell
python factory/cli.py lease acquire --kind gpu --owner w2-command --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
.\renderer\target\release\dx12host.exe --command-smoke
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

The same probe under `cargo test` (also lease-gated):

```powershell
python factory/cli.py lease acquire --kind gpu --owner w2-command --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
cd renderer
cargo test -p redstone-gpu -- --ignored command_smoke
cargo test -p redstone-gpu -- --ignored root_signature_creation
cargo test -p redstone-gpu --test self_test_command_layer_gpu -- --ignored --nocapture
cargo test -p redstone-gpu --test indirect_draw_gpu -- --ignored --nocapture
```

`self_test_command_layer_gpu` is the Java command-layer self-test's offscreen twin: it first
submits through a context with its own `CommandSync` (the DXR smoke probe), then exercises the
256-byte buffer write→copy→readback and the 8x8 RGBA8 texture write→copy→readback 25 times,
asserting each Java `createFence` token equals its own submission's fence value (§3 rule 7).

`indirect_draw_gpu` is the `ExecuteIndirect` acceptance regression. It records three offscreen
passes into a 64×8 RGBA8 target — `draw_indexed_indirect` (20-byte args), the GPU-counted
`draw_indexed_indirect_count` and `draw_indirect` (16-byte args) — each clearing black and then
drawing the same fullscreen red triangle, so a missing/incorrect `ExecuteIndirect` leaves black
pixels and fails the readback. It also asserts the typed false paths (no list, no pass,
unaligned args, unaligned count, out-of-range count) and asserts the device is not removed.
With `DX12_DEBUG_LAYER=1` its `ValidationTail` window must be clean. Measured evidence on the
RX 9070 XT under the factory GPU lease:

```text
[dx12-device] command signatures: indexed_stride=20 draw_stride=16
PASS: drawIndexedIndirect + drawIndexedIndirectCount + drawIndirect each rendered the
      expected 512 pixels of 64x8 RGBA8; fence=3 validation=on clean=yes
      (corruption=0 error=0 warning=0 info=0 message=0 unknown=0) draws=3 indirect=3 barriers=41
```

Expected evidence (`dll-diag.log` plus stdout):

```text
[dx12-cmd] list-begin submits=0 slot=0 wait=0 open_lists=1
[dx12-cmd] submit done v=1 qf=1
[dx12-cmd] copy_buffer_to_texture packed-copy repack …        (only for compact rows)
[dx12-cmd] command smoke ok: adapter="AMD Radeon RX 9070 XT" fence=1+2 uploaded=0x7F
           cleared=0x00 validation=on sink=yes samples=0 clean=yes (corruption=0 error=0
           warning=0 info=0 message=0 unknown=0) lists=2/2 submits=2 empty=0 barriers=…
           copies=3 … gpu_work=1
```

Validation run (`DX12_DEBUG_LAYER=1`): the probe now **asserts** the session, not just the
readback. `Device::drain_info_queue` returns `(index, description)` and the runtime's stored
description for WARNING 820 carries no severity or id (the captured text is
`ID3D12CommandList::ClearRenderTargetView: The clear values do not match those passed to
resource creation. …`), so the probe reads the sink the `ID3D12InfoQueue1` callback feeds —
`[val] first sev=WARNING id=820 …` — starting at this process's `[val-session] begin` line
(`ValidationTail`). Any corruption/error/warning in that window returns
`CommandError::ValidationDirty` after writing a `command smoke validation DIRTY: …` evidence
line; a layer run whose sink cannot be observed returns `CommandError::ValidationUnobservable`
rather than claiming a clean session. `--command-smoke` prints
`validation: layer=on sink=true samples=… … clean=true` and exits 0 only then. In particular: no
`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE` (WARNING 820 — the probe clears with the
creation-time optimized value), no `Before state … does not match …` (end-of-list restore), no
`dsv heap exhausted` (per-context DSV heap), no `deleted prior to closing the command list`
(deferred deletes).

## 9. Verification (this task)

All commands from `renderer/` with the MSVC environment resolved like
`scripts/build-renderer.ps1` (`vcvars64.bat` from the Build Tools). Results are in the task
report; the CPU-only counts are:

```text
cargo test --workspace                                   # see report
cargo clippy --workspace --all-targets -- -D warnings     # clean
cargo check --workspace                                   # clean
cargo build --workspace --release --locked                # clean
```

`redstone-gpu`'s ignored (GPU) unit tests are five:
`device::tests::device_creation_and_fence_probe_require_a_lease`,
`descriptor::tests::resource_layer_probe_requires_a_lease`,
`surface::tests::surface_creation_present_and_resize_require_a_lease`, and the two added by
this task: `cmd::tests::command_smoke_probe_requires_a_lease` and
`pipeline::tests::root_signature_creation_requires_a_lease`; the two integration GPU tests are
`self_test_command_layer_gpu` and `indirect_draw_gpu` (§8). The CPU gates above execute no GPU
work; the leased run (§8) is the operator step that proves submission, and with
`DX12_DEBUG_LAYER=1` the probes themselves fail on any validation message that is not clean.

CPU tests added by this module (`cmd::tests`): ring/slot rotation, fence-ticket ordering,
open-list accounting, the deferred-delete machine (blocked while open, back-fill only at
count 0, release only at the fence, teardown drain), copy-plan selection (single copy vs
repack vs compact readback residual), subresource flattening, viewport/scissor, RECT range, and
clear-hint kind checking, the **optimized-clear/clear-value pairing** (`smoke_texture_clear_
value_matches_its_creation_hint`: the probe's hint is `COLOR_ZERO`, the pre-fix red clear is
detected as a mismatch, `-0.0` is conservative, hintless and depth textures have no pairing
rule) and the **debug-layer validation channels** (`validation_messages_are_classified_from_
the_debug_layer_text`: tag-style text, ERROR/CORRUPTION ids, the unknown/info non-failure rule
and the counts summary; `validation_sink_lines_carry_the_severity_the_infoqueue_drops`: the
**captured** WARNING 820 and ERROR 921 sink lines, session/totals/inventory lines ignored,
inventory replay deduplicated, clean window empty; `validation_tail_reads_only_the_probe_window`:
an old session's messages are outside the window, a missing pid yields no window, a partial
trailing line waits for its newline, repeats/totals do not change distinct counts).

The W5.s async submitter adds eight device-free protocol tests in
`native::async_render::tests` (round trip submit→present order, no-surface/previous-frame
fallback, settle-timeout unlatch, clear/teardown quiescence, typed submit failure without a
present, present failure that still completes the frame, the 5 s commands guard, and a 200-frame
submit/present alternation), plus the leased offscreen stress test in §3.1. A settle timeout while
the worker waits for commands must un-latch by design (the C++ audit item 2.9 latched the async
context forever); `clear` and the teardown gates rely on that.

## 10. Deviations and open items

| Item | Decision |
|---|---|
| Per-context fence | Not ported. The oracle keeps `ctx->fence` **and** the queue fence; one monotonically signalled queue fence proves the same ordering for a ring slot, and the W2 surface already records queue-fence values per back buffer |
| `DX12_CMD_RING=0` A/B switch | Not ported. The async worker (W5.s) uses the same three-slot ring as the synchronous path and does not need the switch |
| Async submitter lane count | One. The frozen `initAsyncRenderer` also spawns exactly one render thread and ignores `workerCount`; D3D12 has one direct queue and one recording context, so a second lane would race the frame handoff instead of adding throughput |
| Async settle timeout | Recovered. A timeout while the worker waits for commands abandons the frame so the next begin can engage (the C++ audit item 2.9 latched `gAsyncRenderCtx` forever); a timeout during submit keeps the latch because the worker still owns the list |
| Async bundle handle | A recorded bundle is returned as a generation-checked registry handle, not the oracle's raw `ID3D12GraphicsCommandList*`. Java only passes it back to `dx12ExecuteBundle`/`dx12AsyncExecutorAddBundle`, so the contract is unchanged and a stale bundle now fails typed instead of executing freed memory (`JNI-BRIDGE.md` §20.2) |
| Buffer-copy alignment | D3D12 requires 4-byte aligned offsets/sizes; the oracle forwarded whatever Java sent. Here a misaligned copy is a typed error instead of a debug-layer ERROR |
| `copy_texture_to_buffer` compact path | Preserved (S5 residual). Fixing needs the padded readback allocation contract on the Java side |
| `pushDescriptors` binding order | The oracle trusted the draw list to match the creation order; here a count/class mismatch is an error. Same result for the oracle's inputs, and the "setUniform(9) out of range" class cannot recur. The class table is precomputed per pipeline and the last identical SRV table is reused within a list (§7.2), so the check survives while its per-draw cost does not |
| `CopyBufferRegion` HRESULT | The `windows` wrapper returns `()` for `ExecuteCommandLists`/`Copy*`; device loss is detected at `Signal` and at the wait, and reported through `Device::report_device_lost` |
| D3D12 readback of `UPLOAD` sources for the repack | The oracle read through the mapping it held; `Buffer::map` exposes `MAP_WRITE` on an UPLOAD heap, and the repack reads through that write mapping before submission. Documented at the call site |
| Arbitrary-value colour clears | Allowed (W3 clears to fog/background colours) but counted (`gpu.cmd.clear.color.mismatch`) and logged once when the value differs from the creation-time hint; `clear_color_optimized` is the pairing-safe API. The optimized clear value is derived only by `resource.rs`, so it cannot be set by a caller argument (manifest §4) |
| Debug-layer severity in the probe | `Device::drain_info_queue` exposes `(index, description)` only and the stored 820 description has no severity/id, so the probe asserts on the **validation sink** window (`ValidationTail`: `[val] first sev=WARNING id=820 …`, from this process's `[val-session] begin` line onward). The sink is fed by the InfoQueue1 callback and flushes per line (`sink.rs`), so it is readable immediately after the fence wait. `classify_validation_message` still parses tag-style text (tests + future use) |
| `--command-smoke` | Not executed in this task; the exact lease command is §8 |
| Indirect argument validation | D3D12 requires a 4-byte aligned `ArgumentBufferOffset` and a fully in-bounds `drawCount * stride` range; the oracle forwarded both unchecked. Here they are typed `UnalignedIndirect`/`RangeOutOfBounds` errors surfaced as the export's `false`, so a Java LOD-args bug is attributable instead of a generic `ExecuteIndirect` debug-layer error |
| Zero indirect count | Skipped: the oracle called `ExecuteIndirect` with `MaxCommandCount = 0`; the Rust path records nothing and returns `Ok` (same visible result, no untracked args-buffer touch). Counted as `gpu.cmd.indirect.empty` |
| `dx12DrawIndexedIndirectCount` | The ABI's orphan export (no Java declaration) is wired to the real counted path rather than left a false stub; the GPU offscreen test executes it. No Java-side caller exists, so it is exercised only by `indirect_draw_gpu` |
