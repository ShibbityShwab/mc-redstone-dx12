# NRC fixed-gate tail closure (2026-12-21)

Status: **closed, no reset-lock bug found**. This note answers the residual question left by
round 32 of `docs/FLEET-WAVE-2026-12-20.md` (around `8d0c03f`): the paired `DX12_NRC_FIXED_GATE`
capture on DLL `6b5251fd…` logged `RESET #4 reason=init` at frame 4180 in the `gate=0` arm after
the last sampled periodic `gateLock=fixed` line (frame 4140), so it was not clear whether the lock
still held across that reset.

**Answer:** `RESET #4` is the cache reset caused by *leaving* the path-trace bridge (and therefore
leaving the fixed-gate bridge session), not a reset inside the locked session. In the `gate=0` arm
it happens at frame 4180; the same route-exit reset happens at frame 4174 in the `gate=1` arm.
Between each arm's bridge-entry reset (`#3`) and that route-exit reset (`#4`) there is no other
reset, and the bridge session never runs another bridge frame after `#4`: frames 4180+ are hybrid
NRC. On a later bridge re-entry the code performs one fresh init reset and re-arms the lock. The
gate value itself is independent of reset-driven training progress, so a reset could not unpin it
even if one reached the provider.

No production code was changed. One CPU test was added in
`renderer/crates/ffx/src/radiance_cache.rs` to simulate the whole entry → locked resets → exit →
re-entry cycle and assert the pin holds.

## Runtime evidence

Source: the appended runtime sink `dll-diag.log` at the repo root (ignored, written by the Rust
`diag` crate, still being appended by the live client). The two fixed-gate sessions are present in
it in full. Line numbers below are from the snapshot read during this analysis; the file is
append-only, so timestamp/frame anchors are the stable identifiers. Each run is a separate process
with `amd_fg=0`, `rt_path_trace=1`, `rt_nrc=1`; the bench summaries and captures are in
`factory/runs/fleet-nrc-fixed-gate{0,1}.log`, `bench/matrix-fleet-nrc-fixed-gate{0,1}.jsonl` and
`docs/evidence/fleet-nrc-fixed-gate{0,1}-20261221.png` (100.6 fps vs 92.6 fps as already reported
in the fleet wave).

### gate=1 arm

- `520793–520795`: `path-trace bridge ON … forcing cache reset`, `RESET #3 at frame 397:
  reason=init`, then `fixed-gate control ARMED (DX12_NRC_FIXED_GATE=1.0000) … cache resets
  suppressed after the bridge-entry reset (#3 at frame 397)`.
- `521564`: last periodic bridge line, `frame 4140 … bridgeGate=1.0000 targets=full-grid
  calib=0 predCopy=0 guides=path-primary gateLock=fixed`.
- `521569`: the capture dump (`dumpSurfaceToPpm ok`) at frame ~4170, still inside the bridge
  session.
- `521581–521582`: `path-trace bridge OFF: back to the hybrid traced-target route; forcing cache
  reset`, immediately followed by `RESET #4 at frame 4174: reason=init`.
- `521588–521596`: post-reset frames 4180, 4190, 4200, 4210 are hybrid
  (`grid=429x241 (103389)`, no `bridgeGate`/`gateLock` fields, `resets=4`). The periodic line at
  frame 4200 (`521593`) has no bridge suffix.

### gate=0 arm

- `522573–522575`: `path-trace bridge ON … forcing cache reset`, `RESET #3 at frame 401:
  reason=init`, then `fixed-gate control ARMED (DX12_NRC_FIXED_GATE=0.0000) … (#3 at frame 401)`.
- `523302`: last periodic bridge line, `frame 4140 … bridgeGate=0.0000 targets=sampled-only
  calib=0 predCopy=0 guides=path-primary gateLock=fixed`.
- `523308`: the capture dump at frame ~4170, still inside the bridge session.
- `523320–523321`: `path-trace bridge OFF: back to the hybrid traced-target route; forcing cache
  reset`, immediately followed by `RESET #4 at frame 4180: reason=init`.
- `523326–523340`: post-reset frames 4180–4240 are hybrid (`grid=429x241 (103389)`, `resets=4`,
  no `bridgeGate`/`gateLock` fields). Frame 4200 (`523333`) is
  `[dx12-nrc-gi] frame 4200: 857x482 grid=429x241 (103389) inference~103389 train=2048 reset=0
  lr=0.002000 provider='0.9.0' frames=4200`, with no bridge suffix.

### Whole-window check

- Filtering `dll-diag.log` for `[dx12-nrc-gi] (RESET #|reset suppressed|fixed-gate control|
  path-trace bridge (ON|OFF))` over both sessions returns exactly: bridge ON + `RESET #3` + ARMED,
  bridge OFF + `RESET #4`, and nothing else. There is no `RESET #` between `#3` and `#4`, and no
  `reset suppressed by fixed-gate lock` line in either session (no reset condition fired inside
  the locked window of these two runs).
- Filtering for `[dx12-nrc-gi] frame (\d+):.*gateLock=fixed` returns **63 periodic bridge lines
  per arm**, frames **420 through 4140** in steps of 60 (the periodic cadence
  `frame % 60 == 0`), all with the arm's fixed `bridgeGate` value (1.0000 / 0.0000) and with
  `targets=full-grid` / `targets=sampled-only` respectively. No periodic bridge line exists after
  frame 4140 because the bridge route ends at frame 4174 / 4180; the next period would have been
  frame 4200, which is hybrid.

Excerpts (whitespace wrapped here only):

```
[t=  15723.2ms] [dx12-nrc-gi] RESET #3 at frame 397: reason=init ...
[t=  15723.2ms] [dx12-nrc-gi] fixed-gate control ARMED (DX12_NRC_FIXED_GATE=1.0000) ...
[t=  55094.3ms] [dx12-nrc-gi] frame 4140: 1280x720 grid=640x360 (230400) inference~230400 train=2048 reset=0 lr=0.002000 provider='0.9.0' frames=4140 bridgeGate=1.0000 targets=full-grid calib=0 predCopy=0 guides=path-primary gateLock=fixed
[t=  55575.0ms] [dx12-nrc-gi] path-trace bridge OFF: back to the hybrid traced-target route; forcing cache reset
[t=  55575.1ms] [dx12-nrc-gi] RESET #4 at frame 4174: reason=init ...
```

```
[t=  16011.4ms] [dx12-nrc-gi] RESET #3 at frame 401: reason=init ...
[t=  16011.4ms] [dx12-nrc-gi] fixed-gate control ARMED (DX12_NRC_FIXED_GATE=0.0000) ...
[t=  57951.6ms] [dx12-nrc-gi] frame 4140: 1280x720 grid=640x360 (230400) inference~230400 train=2048 reset=0 lr=0.002000 provider='0.9.0' frames=4140 bridgeGate=0.0000 targets=sampled-only calib=0 predCopy=0 guides=path-primary gateLock=fixed
[t=  58524.6ms] [dx12-nrc-gi] path-trace bridge OFF: back to the hybrid traced-target route; forcing cache reset
[t=  58524.7ms] [dx12-nrc-gi] RESET #4 at frame 4180: reason=init ...
[t=  58951.8ms] [dx12-nrc-gi] frame 4200: 857x482 grid=429x241 (103389) inference~103389 train=2048 reset=0 lr=0.002000 provider='0.9.0' frames=4200
```

The earlier fleet-wave note described the tail as teardown/re-entry not isolated; the paired
`bridge OFF` line immediately before `RESET #4` in both arms is that missing isolation.

## Code invariant (at HEAD `b6d6b05`, `renderer/crates/ffx/src/radiance_cache.rs`)

1. **Route transition forces the reset.** `record_frame` computes
   `bridge = inputs.path_indirect.is_some()` and `bridge_entered = bridge && !*path_bridge_active`.
   When `bridge != *path_bridge_active` it sets `frame_state.reset_next = true` (lines 4381–4398).
   Thus both bridge entry and bridge exit schedule an explicit `init` reset; `decide_reset` returns
   `Reset { reason: "init" }` for an explicit request and bypasses the cooldown (3659–3681).
2. **Exit clears the lock before the decision is filtered.** On any non-bridge frame
   `frame_state.fixed_gate_locked = false` (4399–4403). The lock-active predicate is
   `bridge && control_active && locked` (3865–3867); the raw outcome is passed through unchanged
   when inactive (3849–3858). So the hybrid frame after bridge OFF applies its route-change init
   reset — exactly the observed `RESET #4`. It does not leave a stale lock behind.
3. **Entry resets once, then arms.** On the first bridge frame after hybrid, `fixed_gate_locked`
   is false (cleared on exit, `shutdown` resets the whole frame state at 1250–1252, and the default
   is false at 2644). The entry frame's raw `init` reset is therefore applied, and only afterwards
   `fixed_gate_should_arm(bridge, bridge_entered, control_active, locked)` is true (3874–3881,
   4501–4518), setting the lock. A subsequent re-entry follows the same path.
4. **While locked, every reset class is dropped.** After the entry reset, `lock_active` is true on
   every bridge frame (4440–4442). `fixed_gate_lock_outcome` returns `(None, raw)` (3849–3858), so
   neither a `Reset` nor a cooldown `Suppressed` outcome reaches the provider bookkeeping at
   4444–4469; `reset_next` is cleared and `reset_suppressed` is counted instead (4485–4500).
   `train_steps` is only zeroed in the applied-reset branch, so it keeps running.
5. **The gate value cannot be unpinned by a reset anyway.** `params.misc5[2]` is assigned from
   `bridge_gate_value(...)` on every bridge frame (4549–4563). With `Some(value)` that function
   returns the clamped fixed value immediately, never reading `train_steps`, `grid_count`,
   `train_samples`, `bridge_confidence` or the ramp (3824–3841). Reset-driven training progress
   and hold-out confidence are therefore not inputs to the forced gate.
6. **Logging caveat.** `gateLock=fixed` in the periodic line is emitted whenever the control is
   active on a bridge frame (4738–4746); it is not a separate readout of `fixed_gate_locked`.
   The runtime proof that the lock held is the absence of any `RESET #` between `#3` and the
   route-exit `#4` (and absence of lock-suppression lines because no in-session condition fired),
   plus the code path above.

No fixed-gate wiring exists in `renderer/crates/native/src/state.rs`; the control is entirely
env-only inside `ffx::radiance_cache`, so that file was not touched.

## Test added

`radiance_cache::tests::fixed_gate_session_simulation_stays_pinned_across_reset_conditions_and_reentry`
in `renderer/crates/ffx/src/radiance_cache.rs`.

It drives the real `decide_reset` and the same fixed-gate helpers in `record_frame` order over a
`Sim` session for both `DX12_NRC_FIXED_GATE=0` and `=1`:

- bridge entry applies exactly one init reset and arms the lock;
- `scene-box`, `camera-jump`, `sun-jump` and `teleport(motion)` each produce a raw reset decision,
  are reduced to `None` while locked, do not increment `resets`, do not restart `train_steps`,
  and leave the forced gate exact;
- after outlasting the cooldown, a raw `Reset { reason: "camera-jump" }` (not merely a cooldown
  suppression) is still dropped and the gate stays exact;
- an explicit `reset_next = true` inside the session (the learning-rate config-change path,
  lines 748–758) is dropped and cleared;
- bridge exit clears the lock, applies the route-change init reset on the hybrid route, and
  reports no bridge gate; a bridge re-entry applies one new init reset, re-arms, and suppresses
  the next camera jump;
- independently, `bridge_gate_value(…, Some(value))` equals `value` for `value ∈ {0, 0.25, 1}`
  across `train_steps ∈ {0, 1, 1800, 100000}` and both zero/full confidence.

This is a CPU model test of the pure helpers plus `decide_reset`; the existing
`fixed_gate_control_is_wired_into_record_frame_with_default_fallback` source-contract test still
pins the call sites in the production method, and the four pre-existing fixed-gate tests remain
unchanged and green.

## Verification run

```
cargo fmt --manifest-path renderer\Cargo.toml --all -- --check
(exit 0, no output)

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-renderer.ps1 -Package redstone-ffx
  running 160 tests
  test result: ok. 160 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.18s
  ... GPU probe binaries: 0 failed, all #[ignore]d ...
  cargo test exit: 0

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-renderer.ps1 -Package redstone-native
  running 110 tests
  test result: ok. 88 passed; 0 failed; 22 ignored; 0 measured; 0 filtered out; finished in 0.16s
  cargo test exit: 0
```

A direct `cargo test -p redstone-ffx` from this shell first failed two `loader::tests` with
`create the loader test directory: PermissionDenied` under the short-path `%TEMP%`; the canonical
script sets `TMP/TEMP` to `renderer/.tmp` and all 160 tests passed. The targeted new test also
passed standalone (`1 passed; 0 failed`).

## Not done / residual risk

- No live client launch, deploy, stop, GPU test, or config edit was performed (per task bounds).
  FPS and image numbers from round 32 are unchanged; this note only closes the reset-lock tail
  question.
- No production change was needed; no commit was made.
- Runtime evidence covers these two fixed-gate runs only: no teleport/config-change reset
  condition actually fired inside their locked windows, so lock suppression of such an in-session
  event is proven by code and CPU simulation, not by an in-world occurrence. A future capture that
  logs `reset suppressed by fixed-gate lock …` inside a bridge session would be the direct runtime
  confirmation of that branch.
- `gateLock=fixed` is a control-active label, not a lock-state label. Renaming it or adding a lock
  state field to the periodic line was out of scope here and is not needed for this closure.
- The `dll-diag.log` evidence is an ignored runtime artifact and rotates/overwrites in normal use;
  the timestamp/frame anchors quoted above are the durable identifiers.
