# Device-loss triage — hybrid showroom (2026-12-14)

Branch `swarm/res-deviceloss`, based on main `803938a`. No client/GPU was launched from this
worktree; all evidence below comes from the lead's existing `dll-diag.log`.

## What actually failed

Both device-loss events in the log are the **`bench/showroom/scenarios/hybrid/allon.json`**
profile, not the ultimate/path-trace profile:

* `rt_shadows=1 rt_samples=4 rt_sun_angle=0.267 rt_denoise=1 rt_hand_denoise=1 rt_nrc=1`
* `hud_native=1`, FSR4, FG, HDR (HDR10/PQ, 1715x964 render -> 2560x1440 output)
* `rtx_lights=0`, `rt_lighting=0`, `rtx_reflections=0`; no `rtx_lights config: enabled=1`, no
  `[rt-lighting]` / `[rt-path-trace] RTPSO ready` line ever appears in either failing session.
  `rt_path_trace` never dispatches, so the C8/Stage-C path-trace code is not in this call path.

There are exactly two real loss events (each repeated by later JNI calls):

| event | log line | time | direct-queue command list |
|---|---:|---:|---|
| 1 | 8837980 | t=15213.0 ms | `dx12-cmdlist ring=0 ops=1794 done=1542 nextOp=DISPATCH(6)` |
| 2 | 8838324 | t=13675.7 ms | `dx12-cmdlist ring=1 ops=1890 done=1620 nextOp=DISPATCH(6)` |

Both `GetDeviceRemovedReason=0x887A0006` (GPU page fault/hung), both reported at
`CreateCommittedResource(buffer)`. `nextOp=DISPATCH(6)` is a plain compute `Dispatch` (not
`DispatchRays`, which is op 34). The only compute dispatch in this profile that traverses a TLAS
is **NRC's `NrcTraceSamples`** kernel (RayQuery against the NRC `t1` TLAS SRV). The
`getInterpolationCommandList()` / `AMD FSR AsyncComputeQueue` entry with `done=0` is consistent
with a queue waiting on a direct-queue fence that never signals after the fault; it is not
evidence of an async-queue fault.

DRED `pf-freed` (VA ranges matching `dred-pagefault`):

* Event 1 (`pagefault=0x274C40000`): `dx12-buf#4916/#4827/#3922/#3801/#3660` 524288 B
  `usage=0x12 heap=upload` (Java transient staging blocks) **and** `dx12-buf#4036` 282036 B
  `usage=0x800 heap=default` (**RAYTRACING_ACCELERATION** buffer — a BLAS/TLAS).
* Event 2 (`pagefault=0x276481000`): only `pf-freed[0] type=34 name=dx12-buf#1044 176268B
  usage=0x800 heap=default` (an acceleration-structure buffer). `usage=0x800` is
  `BufferUsage::RAYTRACING_ACCELERATION`; the only owner is `AccelScene`.

This is the same signature the frozen C++ oracle recorded for CASE-0003: its comment says the
capture had "a DRED page fault into six recently freed RESOURCE allocations" and "a DISPATCH
traversing a TLAS whose BLAS had been freed" (`dx12_rt_scene.cpp:161-215` at tag
`cpp-reference-2026-12-13`).

## Timing correlation: the mask-stats readbacks

`Dx12RtShadowDriver.maybeDumpMaskStats` samples at composites `120, 180, 240, 300, 360`
(`MASK_STATS_FIRST=120`, `MASK_STATS_STRIDE=60`, `MASK_STATS_SAMPLES=5`). Each sample calls
`dx12RtMaskStats` several times (raw / hand / denoised / nrc-gi), plus radiance stats. Those
calls run `rt::stats::read_rows` / `mask_stats`, which:

1. call `device.wait_idle(None)` — waits `Fence::next_value()`, the latest **handed-out**
   fence, which cannot cover a command list that is still open and unsubmitted (P61 defers the
   settlement, and `rt_mask_stats` explicitly runs while that encoder is open — see the comment
   at `state.rs:3495-3500`);
2. create a **fresh `CommandContext` + `CommandList`** and submit it on the same device queue,
   calling `signal_next` and therefore advancing the shared `FenceValues` counter between the
   frame submissions;
3. wait for their own ticket.

In event 2 the printed mask samples are at 12110 ms and 12870 ms (composites 120 and 180); the
next sample (composite 240) would be at ~13630 ms and the device is lost at 13675.7 ms. In
event 1 the samples are at 13358 / 14075 / 14793 ms and the loss is at 15213 ms. Both losses
cluster on the third sample, i.e. on the first frames where those interleaved readback fence
values exist.

## Root cause hypothesis (code references)

`AccelScene::flush_retire` (`renderer/crates/rt/src/accel.rs`) is the three-condition RT
retire gate. Before this change:

```rust
let completed = device.fence().get_completed();
let submitted = device.fence().next_value().saturating_sub(1);
...
if submitted != 0 && completed < submitted { return true; }
```

`FenceValues::advance` already returns the newly handed-out value and `current()` /
`next_value()` is the **latest handed-out** value (`renderer/crates/gpu/src/fence.rs:74-82`).
Subtracting one makes the gate accept `completed == latest - 1`. The frozen oracle requires the
GPU to have completed **every submit issued so far**:

```cpp
const UINT64 pfSubmitFence = pfDev.queueFence ? pfDev.queueFenceValue : 0;
...
if (pfSubmitFence != 0 && pfGpuDone < pfSubmitFence) { ... hold ... }
```

(`dx12_rt_scene.cpp` `flushPendingFrees`; the comment there says the old gate was fixed after
CASE-0003 because "under a GPU backlog the resource is referenced by dispatches submitted in
the following frames too".) With mid-frame stats readbacks inserting their own fence values,
`latest - 1` is routinely the readback's own fence — which `read_rows` has *already waited
for* — while the frame submitted after it is still in flight. That lets the gate release a
retired BLAS/TLAS/instance/scratch buffer while GPU work that can still traverse it is pending;
the next access is a DISPATCH page fault into the freed acceleration-structure range, matching
DRED exactly.

Secondary lifetime observations (not required for the fix above):

* `CommandContext::retire` (the encoder-owned queue that receives the 1 MiB packed-copy
  staging blocks at `end()`) had **no flush call site anywhere outside tests**. The blocks were
  only dropped at `destroy_command_encoder`, so the shared encoder leaked one 1 MiB UPLOAD
  block per packed copy for the whole session. Fixed here by flushing the encoder's context
  retire queue after each submit.
* `ensure_path_trace_rr_outputs` replaces the four native RGBA16F RR outputs on a size change
  without a `device.wait_idle`; only reachable from the ultimate `rt_path_trace` path (not in
  the two failing hybrid runs), left unchanged.
* The Java transient staging blocks observed in event 1 go through the W2 `RetireQueue` and
  `should_defer_release`, which uses `queue_fence_value` = latest handed-out (max of local and
  device counter) and is conservative; no hole found there.

## Change

* `renderer/crates/rt/src/accel.rs`
  * `flush_retire` now checks `completed < device.fence().next_value()` (latest handed-out),
    matching the oracle's `queueFenceValue` condition.
  * factored the gate into `pending_free_hold` + `RetireHold` so the exact "completed ==
    submitted - 1 must hold" regression is unit-tested (`accel::tests`,
    `retire_gate_requires_every_submitted_fence_and_a_newer_tlas`).
  * added a rate-limited evidence line
    `[rt-shadow] pending-free held: fence=<n> tlas=<n> gpuDone=<v> submit=<v> tlasSerial=<n> pending=<n>`
    (once per 600 builds when anything is held) to prove the gate is engaging in the next
    client run.
* `renderer/crates/native/src/state.rs`
  * after `submit_command_list` executes, flush the encoder's own `CommandContext` retire
    queue (`flush_deletes`); the session `Bridge::flush_deletes` path never touched it.

## Verification done on this machine (CPU only)

```
cargo fmt --all
cargo test -p redstone-rt --lib    # 129 passed; 0 failed; 1 ignored
cargo check -p redstone-native --lib   # exit 0
```

## Open / what would settle it

* Run the hybrid/allon showroom warmup with the patched DLL (same manifest, 1440p, FG/HDR on).
  With the fix, the early readback fences can no longer pass the retire gate while the newest
  frame is in flight; expect no `DEVICE LOST` on the first ~360-frame warmup and
  `[rt-shadow] pending-free held:` lines in `dll-diag.log` if a backlog exists.
* Falsification of the readback link: A/B disable the mask-stats series (`rt_mask_arm` in the
  bench trigger path, or comment out the `maybeDumpMaskStats` call) and run the same hybrid/allon
  profile. Loss disappearing only in that arm would support the fence-interleaving mechanism.
* The single largest residual uncertainty: the exact last-use frame for the freed BLAS in the
  presence of sparse TLAS rebuilds was not reproduced on the GPU here; the patch is the
  oracle-parity fence condition, not a proof from a fresh capture. A new loss with the gate at
  `next_value()` would rule this hypothesis out and should be captured with DRED again.
