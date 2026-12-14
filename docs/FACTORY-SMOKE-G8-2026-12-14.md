# Post-cutover factory smoke: G8 masks, HUD gate, baseline (2026-12-14)

Scope: triage of factory tier `smoke` failure `RUN-20261214-172537-4c4b37`
(`redstone-render` @ `bdf53d72f0d0`, verdict **fail**, `smoke.check` fail). No client or GPU
run was made on this branch; the evidence is that run's artifacts plus CPU-only checks.

## Result

| symptom in the smoke report | root cause | change on this branch |
|---|---|---|
| `row 0 (smoke) has no baseline counterpart` | `bench/baseline-matrix.jsonl` (bdf53d7) was recorded from `sun-sweep.json` (ids `sun-280` ...), while `-Fast` maps `smoke` to baseline id `t-09000` (the canonical `sun-times.json` row). No `sun-sweep` row has the smoke pose/time (sunDeg 34.598562). That baseline was also recorded before the mask fix, so all 10 rows have empty mask fields. | `baseline-median.ps1` now refuses to write a baseline with mask-less `rt_shadows=1` rows; `check.ps1` names the `t-09000` mapping when the counterpart is absent. A valid Rust baseline must be recorded from the fixed build (command below); no numbers were fabricated. |
| `mask regression coverage is zero` / empty `maskRaw/maskHand/maskResolved` | `Bridge::rt_mask_stats` (and `rt_band_stats`) returned `None` whenever any bridge encoder was flagged open. In the shipped profile the client-tick sampler sees the previous frame's P61 deferred async submit still pending; the bridge list is flagged open and the worker still has to acquire the bridge lock to close/submit it. | removed the open-list rejection in `rt_mask_stats` and `rt_band_stats`; `rt::stats::read_rows` owns its allocator/list and fence wait and never waits on the caller's recording. Extended the ignored GPU probes to read back while an encoder is open. Documented in `renderer/docs/JNI-BRIDGE.md` row 41. |
| `dll-diag: HUD composite (pattern: \[dx12-hud\] composite ok)` | stale gate: that line is only emitted by the blit-route HUD composite. With the all-on shipped profile the FG present callback owns the HUD (same in the C++ oracle), so the blit route is skipped and only the callback stats prove the HUD draw. | `check.ps1` accepts either the blit `[dx12-hud] composite ok` line or `[dx12-fg] stats: ... hudRoute=callback ... hudCbDraws=N (N>0) ... hudFailures=0`. Fixture self-test extended with positive and negative cases. |

No waiver (`-AllowMaskDrop`) was used or added.

## 1. Mask readback (gate G8)

Failing run, row 0: `rt_shadows=1`, `rt_denoise=1`, `rt_hand_denoise=1`, yet
`maskRaw=maskHand=maskResolved=""` and `warnings` has three
`no mask texture available for sampling (rt_shadows off?)`. The run's `dll-diag.log` slice
(offset 990506912) contains **58** lines:

```text
[dx12-native] dx12RtMaskStats: skipped while a command list is open (it would wait on its own recording)
```

No format/handle error is logged. The guard in `renderer/crates/native/src/state.rs`
(`rt_mask_stats`, and the identical one in `rt_band_stats`) rejected the readback before it
looked at the texture.

Why the list is flagged open: `Dx12CommandEncoderBackend.submit()` uses the P61 deferred
async-submit handshake; it returns to the main thread with `pendingSubmit = true` while the
submit worker still runs `async_submit_frame` -> `end_command_list` under the bridge mutex.
The bench sampler (`Dx12BenchEntrypoint.onEndTick` -> `sampleOnce`) runs on the client tick
between frames, so `encoders.values().any(is_open)` is true in the shipped profile (surface +
FG/FSR4) even though no main-thread recording is in progress.

The guard's premise ("would wait on its own recording") is false:
`redstone_rt::stats::read_rows` creates its own fresh `CommandContext`/allocator/list,
`device.wait_idle`s, records the copy, submits on the queue and waits on its own fence
ticket. It never touches or waits on the caller's open encoder. The frozen oracle
(`native/src/dx12_rt_scene.cpp:2134`, tag `cpp-reference-2026-12-13`) did the readback
regardless of any open list, and the Rust ray-regen readback (`read_rgba16_pair`) already
does the same — in this very run `dx12RtDenoiseRadianceStats` returned a full
`rt-radiance slot=1 857x482 ...` summary while `dx12RtMaskStats` was skipping. Earlier Rust
parity rows also had masks when the shipped surface/async path was off
(`matrix-rust-frozen-allon.jsonl`, DLL `6bb93696…`, `render_scale=100 hdr=0 amd_fg=0`:
`maskRaw '1090=0.315 1109=0.312 1127=0.300'`, `maskHand ...`, `maskResolved ...`).

Changed:

- `renderer/crates/native/src/state.rs`: removed the open-list rejection from
  `rt_mask_stats` and `rt_band_stats`; added open-encoder readback assertions to
  `the_mask_export_path_builds_the_authored_pipeline` and
  `the_radiance_and_reflection_export_path_creates_pipelines_and_stats` (both GPU
  `#[ignore]` probes; the CPU suite compiles but does not run them).
- `renderer/docs/JNI-BRIDGE.md`: row 41 now records the removed deviation and why.

## 2. HUD composite gate

The failing run's `dll-diag.log` slice has no `[dx12-hud] composite ok` because the blit-route
composite is skipped while the FG callback owns the HUD. It does have the full proof the HUD
path ran:

```text
[dx12-hud] overlay set tex=0x0000000100000059 size=1280x720 (native GUI target)
[dx12-hud] pipeline ok rt=R10G10B10A2_UNORM fmt=24 ... variant=dx12BlitHudHdr pq=1 ...
[dx12-fg] HUD present callback ARMED by compose self-test: 16x16 copy+HUD draw, mismatch=0.00% (limit 0.01%) ... pq=1 paperWhite=203 nits; the blit stops drawing the HUD
[dx12-fg] stats: ... presented=1958 appPresents=997 ... uplift=2.04x ... hudRoute=callback hudCbPresents=1990 hudCbCopies=1990 hudCbDraws=1990 hudShadowCopies=962 hudFailures=0 hudMismatch=0.00% hudArmed=1 hudFailed=0
```

(9 `hudRoute=callback` stats lines in the run; last shown.)

The C++ oracle only emits `[dx12-hud] composite ok` in the `else` branch of
`amdFgCompositesHud()` (`dx12_surface.cpp:1697-1699`) and logs
`composite skipped in blit: HUD is composited after FG interpolation` on the callback route.
Rust's `framegen_hud_copy`/`compose_hud` does the same (`compose_hud =
present_callback.is_none()`), so the gate's single-route pattern was stale for the shipped
all-on profile. Changed `scripts/check.ps1`:

- HUD composite pattern accepts `[dx12-hud] composite ok` **or**
  `[dx12-fg] stats: ... hudRoute=callback ... hudCbDraws=N>0 ... hudFailures=0`.
- `-SelfTest` gained the callback positive fixture and three negatives (zero draws, callback
  failures, `hudRoute=blit` without the blit composite line).

## 3. Baseline mismatch

`bench/baseline-matrix.jsonl` at bdf53d7 has 10 rows whose ids are
`sun-280 sun-300 sun-325 sun-325 sun-350 sun-015 sun-040 denoise-on denoise-off sun-325-after-ab`
— the order/content of `bench/scenarios/sun-sweep.json` (requested sun angles), not the
canonical `sun-times.json` ids (`t-02000 ... t-09000-after-ab`). `check.ps1 -Fast` uses
`smoke.json` (one row `smoke`, `time=9000`, `sunDeg=34.598562`) and deliberately looks up
baseline id `t-09000`; the old committed C++ baseline's `t-09000` had the same sunDeg. No
sun-sweep row has sunDeg 34.598562 (`sun-015`=18.46, `sun-040`=55.57). The file is also
mask-less (see §1) and was the only Rust baseline on the branch. It is not a valid canonical
baseline.

- `scripts/baseline-median.ps1` (which records the median of 3 runs from `sun-times.json`)
  now refuses to write if any `rt_shadows=1` row lacks parseable `maskRaw`/`maskHand`/
  `maskResolved` series for the stages that row enables (28 fields would fail on the bdf53d7
  rows; the old C++ baseline passes all 9 rows).
- `scripts/check.ps1` gives the `t-09000` hint when `-Fast` has no counterpart.
- `scripts/check.ps1` also fails a non-`-Fast` run when a baseline row id does not match the
  current scenario id (so a baseline recorded from a different scenario file cannot be
  silently compared row-by-row as unrelated sun angles).
- No baseline numbers were invented and no mask-gate waiver was added. A valid Rust baseline
  needs one client/GPU recording on the fixed build; see the commands below.

## Checks run on this branch (CPU only)

- `scripts/build-renderer.ps1`: exit 0, `renderer/out/dx12_mc.dll` 3,049,984 B
  sha256 `a333cc86cfbfd2cf9501bbdbe071e5d61f9fbc517fadb08742e45a7b6125b901`.
- `scripts/test-renderer.ps1 -NoFailFast`: exit 0, 39 targets, 650 passed / 0 failed /
  61 ignored (GPU probes).
- `cargo fmt --all -- --check`: exit 0.
- `cargo clippy -p redstone-native --all-targets --locked -- -D warnings`: exit 0;
  `cargo clippy --workspace --all-targets --locked -- -D warnings`: exit 0.
- `scripts/check.ps1 -SelfTest`: exit 0, 44 checks (no build, no client, no launch).
- `scripts/baseline-median.ps1 -DryRun`: exit 0 (safety contract prints the exact 3 bench
  commands; no build, no client, no baseline write).

## Commands for the lead (client/GPU lane)

Run these from this worktree after integrating the branch, with the factory client/GPU
lease and no other client running. `baseline-median.ps1` builds/deploys via `bench.ps1`
itself and only drives `DX12-26.4-factory` through the PID-scoped client helper.

```powershell
$py = "$env:USERPROFILE\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"

# 1. Record the canonical Rust baseline (median of 3 launches, sun-times.json, masks required).
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\baseline-median.ps1 -Runs 3

# 2. Confirm every rt_shadows=1 row now has maskRaw/maskHand/maskResolved; then commit
#    bench/baseline-matrix.jsonl (9 rows t-02000 ... t-09000-after-ab).

# 3. Factory smoke gate (this is the tier that failed):
& $py factory/cli.py run start --tier smoke
& $py factory/cli.py run wait --id <RUN-ID>
& $py factory/cli.py run report --id <RUN-ID> --json

# Equivalent direct smoke check:
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -Fast -SkipBuild `
  -InstanceId DX12-26.4-factory -PidScoped -ClientStateFile bench\check-client-state.json

# 4. Full canonical gate after the baseline is committed:
& $py factory/cli.py run start --tier core
```

Expected after the fix: `bench/matrix-<tag>.jsonl` for `smoke` has non-empty
`maskRaw/maskHand/maskResolved` and no `no mask texture available for sampling` warning;
`dll-diag: HUD composite` matches the `[dx12-fg] stats` callback line; `check.ps1 -Fast` finds
baseline `t-09000` and compares one row with 3 mask series.
