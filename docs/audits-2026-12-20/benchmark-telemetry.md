# Benchmark and telemetry infrastructure audit — 2026-12-20

Scope: benchmark/diagnostics files named in the work request plus the benchmark, present/swapchain, timestamp-query, factory-tier, and report code they depend on. Audit was read-only: no client launched, no GPU/client lease acquired, no files changed during the audit. This report is the only file written afterward, per the lead's instruction.

Owner-observed problem being investigated: with the FIFO swapchain, desktop occlusion swings a 720p smoke from ~28–51 fps to ~107–115 fps with no code change.

## Summary

The harness currently produces **one short-window rendered-fps number per scenario**. It has no per-frame distribution, no GPU pass timestamps, no actual presented/display cadence, no per-row present/vsync/foreground/occlusion state, and no paired variance statistics.

The real GPU timestamp primitive exists only as a blocking JNI query-pool path for RenderPearl `TimerQuery`; `renderer/crates/rt/src/stats.rs` is mask/image readback, not timing. Current `dll-diag.log` confirms FIFO (`sync=1 flags=0 tearing=0`), zero `OCCLUDED` lines in ~3.7 MB, ~110 rendered fps, and nominal 2.00x FG presented counts. A row cannot distinguish the reported 28–51 fps throttled mode from 107–115 fps.

Highest-value order:

1. Async GPU pass timestamp ring.
2. Per-frame time percentiles in `harness/2` rows.
3. Controlled present mode plus per-row present/vsync telemetry.
4. Foreground/occlusion validity guard.
5. Paired AB/BA feature harness with noise-floor-aware statistics.
6. Feature tuning-key exposure plus per-feature artifacts.

`scripts/perf-throughput.ps1` already has small-scale AB/BA ordering, n>=3, spread/A/A checks, and option-restore logic worth reusing, but only for two fixed lanes.

## Top 6 improvements

1. **GPU pass timestamps per pass** via a multi-frame query-heap/readback ring recorded on the same command list as each pass, resolved asynchronously — never the existing per-read blocking resolve.
2. **Per-frame time series and percentiles** (`p50/p95/p99/max`, slow-frame counts, window seconds) over a 600-frame or otherwise wall-bounded window, with the 8 s fps timeout and 45 s phase budget adjusted.
3. **Rendered vs presented separated**: keep row `fpsRendered`, add nominal FG presented counts plus external PresentMon display-cadence/frame-type cross-check; never call the FG logical counter actual displayed fps.
4. **Present-mode/vsync control and recording**: bench-only present-mode/vsync override, actual mode/sync/flags/tearing/HDR/buffer state in every launch/row, and full `options.txt` snapshot/restore.
5. **Foreground/occlusion state and validity guard**: sample HWND foreground/minimized/cloaked/occluded state around the measurement window, record it in the row, and exclude invalid fps from gates instead of trusting an absent `OCCLUDED` log line.
6. **Paired AB/BA experiments and feature artifacts**: counterbalanced live-key sets and latched-key launches with repeated rounds, A/A noise floor, bootstrap CI, per-pass deltas, and one artifact directory per feature/variant.

## Findings

### F1 — MEASURED: the throughput metric is one 75-frame rendered-fps window

- `scripts/bench.ps1:258-260` writes `bench_frames=75`, `bench_samples=5`, `bench_sample_stride=14`, `bench_warmup=120`.
- `java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java:228-232` increments the frame counter from `LevelRenderEvents.END_MAIN`; `:1081-1113` measures one window after a 10-frame gap as `fps = (frames - fpsFrame0) / System.nanoTime()` until 75 frames, with a hard 8 s timeout.
- `finishScenario` at `:1376-1443` has no per-frame series, no p50/p95/p99/max, and no slow-frame counts. 75 frames at 120 fps is ~0.63 s, so one stall or occlusion event can dominate the result.
- Any increase to 600 frames must also raise the 8 s fps timeout (`:1108`) and account for the 45 s per-scenario phase budget (`:316`; `phaseTimedOut()` at `:1720-1722` uses the start-of-scenario timestamp).

### F2 — MEASURED: rendered fps and presented fps are different quantities, and only the former is in rows

- Row `fps` counts rendered END_MAIN frames/s. `scripts/showroom.py:1275-1276,1555` explicitly says it is rendered, not presented, and not a 1% low.
- With FG, `[dx12-fg] stats presented=rendered+generated` is a logical provider-callback count (`renderer/crates/ffx/src/framegen.rs:1127-1142,2067-2096`); `appPresents` counts app-level Present calls only. No scan-out/display completion is measured.
- `renderer/crates/native/src/async_render.rs:828-847` logs every 600 frames only `submitAvg`/`presentAvg` (CPU time around Execute+Signal and the Present call).
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderProf.java:22,104-135` logs 300-frame CPU-section averages to stderr only when `DX12_PROF` is enabled. Neither average is in JSONL.
- Measured from current `dll-diag.log`:
  - `[dx12-fg]` at `t=326818.3ms`: `rendered=36637 generated=36670 presented=73307`;
  - `[dx12-fg]` at `t=331822.5ms`: `rendered=37188 generated=37221 presented=74409` — 551 rendered frames over 5.004 s ≈ 110 rendered fps; 1102 nominal presented frames, not verified scan-outs.
  - `[dx12-async] frames=37200 submitted=37200 presented=37200 submitAvg=74us presentAvg=5250us fallback=prev:0 none:4 fails=0/0 timeouts=0`, with 600 frames per ~5.4 s.
- `factory/cli.py:4353-4367` only probes PIX/RGP/PresentMon availability in `doctor`; there is no PresentMon/PIX/RGP invocation anywhere under `scripts/`.

### F3 — MEASURED: FIFO/vsync/foreground state is neither controlled nor recorded

- `renderer/crates/gpu/src/swapchain.rs:122-123` defaults to `PresentMode::Fifo`; its mapping at `:188-193` is `Present(1,0)`. `Surface::present` uses the configured mode (`renderer/crates/gpu/src/surface.rs:1563-1583`).
- The FG FI swapchain is adopted with `allow_tearing=false` (`surface.rs:1133-1142,1215-1216`; `swapchain.rs:1067-1077`), so tearing/immediate is unavailable when FG owns presentation.
- `scripts/bench.ps1:271-301` sets `maxFps` and `inactivityFpsLimit:"minimized"` but never writes or records `enableVsync`. It restores only `inactivityFpsLimit` (`:649-651`), leaving other changed options behind.
- `scripts/perf-throughput.ps1:317-342,349-355,374-381` does snapshot/restore options and records `vsyncBefore` in `perf-state-<tag>.json`, but only for its two lanes and not in rows.
- Measured in current `dll-diag.log`: repeated `presentSurface: idx=1 sync=1 flags=0 tearing=0 suboptimal=0` every 30 presents (that evidence line is emitted every 30 presents at `surface.rs:1666-1675`); **0 `OCCLUDED` hits** in 3,745,986 bytes.
- The per-present line is Debug (`renderer/crates/native/src/state.rs:7425-7429`) and filtered at the default WARN level (`renderer/crates/diag/src/level.rs:32-33`).
- `OCCLUDED` is logged only if DXGI returns `PresentHr::Occluded` (`surface.rs:1604-1608`). There is no foreground/HWND/cloaked/minimized/occluded state in the row. `showroom.py:465-467` extracts only `present.last_sync`.

### F4 — MEASURED: GPU timestamp support exists but is not a profiler

- `renderer/crates/rt/src/stats.rs` only implements blocking texture readbacks (`read_image`/`read_rows` call `device.wait_idle` at `:118,256`) and mask/radiance statistics.
- `renderer/crates/gpu/src/device.rs:418-441,901-903` obtains timestamp frequency.
- `renderer/crates/native/src/query_raw.rs:66-127` creates a real `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap plus READBACK buffer; `:138-167` records `EndQuery`. `:216-312` resolves via a fresh allocator/command list, `ResolveQueryData`, fence wait, and `sync.update_queue_fence`.
- `renderer/crates/native/src/state.rs:4548-4697` exposes this through the JNI query-pool API used by `Dx12GpuQueryPool` / RenderPearl TimerQuery (`java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuQueryPool.java:34-55`; `Dx12CommandEncoderBackend.java:729-733`), with a CPU tombstone fallback.
- There are no mod-side call sites that timestamp renderer passes, no per-frame async readback ring, and no row fields. `dx12GetTimestampNow` is a tombstone returning 0 (`state.rs:9705-9712`; `query_raw.rs:30-33`), so `Dx12Device.getTimestampCalibrationOffset()` (`Dx12Device.java:420-428,529-533`) cannot align GPU ticks to CPU time.
- Renderer passes record onto the caller's encoder context (`state.rs:3401-3481` `rt_dispatch`; `:3739-3846` `rt_dispatch_path_trace`), which is the right place to add same-list timestamp writes.

### F5 — MEASURED: tuning coverage is too narrow for F-010..F-013

- The scenario/live whitelist is only 15 keys (`Dx12BenchEntrypoint.java:710-749`). Launch `-Overrides` accepts only `$profileKeys` (`scripts/bench.ps1:136-164,177-190`). `factory/cli.py:74-78` `ALLOWED_PROFILE_KEYS` matches that narrow set.
- `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java` defines many knobs the harness cannot sweep:
  - `upscale_mode`/`upscale_sharpness` (`:52-54,469-481`);
  - `nrc_*` tuning — res_div, train_samples/every, holdout, gain, albedo/roughness, learning rate/reset keys (`:119-143,760-905`);
  - `fg_interp_gate_px` (`:144-145,669-672`);
  - `rt_hand_denoise_strength` (`:114-115,725-729`);
  - `rt_denoise_penumbra` (`:104,630-633`);
  - `lod_*` (`:69-72`).
- `showroom.py:236-253` refuses manifest keys the live/override parsers do not find, so these cannot appear in a showroom state.
- FSR quality is derived from `render_scale` thresholds (`java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Backend.java:303`), not recorded as a resolved provider enum. `upscale_mode`/`upscale_sharpness` are CAS on the sampled present path, not FSR4 sharpness (`state.rs:2850-2865`).
- The hybrid manifest (`bench/showroom/showroom-1440p.json:71-183`) has only `on`, `on-b`, `rr-off`, `nrc-off`, `rt-off`, `fg-off`, `hdr-off`, `native-aa`, `all-off` — no FSR quality/sharpness, NRC tuning, FG gate, hand-denoise, or path-trace cost variants, and no per-feature cost artifact schema.

### F6 — MEASURED: pairing/variance is single-shot in showroom and only two lanes deep in perf-throughput

- `scripts/showroom.py` runs each launch once (`:1852-1931`), builds per-state fps arrays from single rows (`:1152-1166`), and gates a target on the median of single 75-frame values (`:1267-1283`).
- Pair fps deltas are raw single-window ratios (`:1122-1132`); the report itself says they are indicative only (`:1555-1592`). The `on-b` repeat is used only for the image delta (`:1134-1145`), so there is no fps A/A.
- `scripts/perf-throughput.ps1` is the only interleaved implementation: arm order reverses on alternate rounds (`:207-216`), each leg is a separate launch (`:358-373`), and summary computes per-launch medians, n>=3 warnings, spread and A/A checks (`:474-545`), but only for `lod` and `shipped` lanes, not feature axes.
- Gates disagree: `scripts/check.ps1:381,407-410` uses a 15% absolute fps tolerance against one committed baseline row and silently ignores null fps; `scripts/bench-matrix-report.py:39-45,269-270` uses 5%.
- `scripts/bench-matrix-report.py:51-55` `CONFIG_KEYS` is stale and omits `rt_lighting`, `rtx_lights`, `rtx_sky`, `rtx_reflections`, `rt_path_trace`, `hdr`, `hdr_paper_white_nits`, `upscale_*`, `nrc_*`, `fg_*`, so those drifts do not invalidate a baseline comparison.
- Current `bench/baseline-matrix.jsonl` has 9 rows (8 ids) from an older 120-frame-warmup run, fps 104.3–119.3, with no `rt_path_trace` field.

### F7 — MEASURED: factory tiers do not gate performance

- `factory/cli.py:3669-3871` `build_steps`: unit/shader/gpu do only correctness/static/probe work.
- `gfx` gates only `gfx.safety`/`gfx.masks` (`:1860-1909`), where fps is checked only as `>0`.
- `opt` calls `bench.ps1` with hardcoded `-MaxFps 120` and `-NoReport` (`:3596-3609`) and gates only NRC sky-identity/veil metrics (`:3632-3652`).
- `tick` defaults to unit only. No tier emits or gates per-pass timings, frame percentiles, foreground/present validity, or paired feature deltas.
- `factory/cli.py:4353-4367` only probes PIX/RGP/PresentMon availability in `doctor`.

### F8 — MEASURED: diagnostics/report schema/docs drift

- `renderer/crates/diag/src/level.rs:32-33` defaults to WARN; `renderer/crates/diag/src/lib.rs:125-134` `evidence()` bypasses the level filter and writes one append-only text log (`sink.rs:14-20,31-34,115-150`) with an optional `DX12_DIAG_MAX_MB` cap. There is no structured perf sink.
- `showroom.py:425-478` regex-parses a byte-offset slice of that log (`:1862-1887`) for presence/last values; `RE_WARN` (including OCCLUDED) is defined at `:422` but unused in `analyze_diag`; no timing fields are parsed.
- `docs/HARNESS.md:81-87` omits live key `rt_path_trace`; `:146` claims `rt_denoise=0` is the shipped default although `bench.ps1:142` and `Dx12Config` set 1; `:263-269` schema omits newer fields (`settle`, `scene`, `playerHealth`, `playerAlive`, `worldTime`, `yaw`, `pitch`); §9 “no renderer changes” is obsolete; the row schema string is still `harness/1` (`Dx12BenchEntrypoint.java:79`).

### F9 — INTERPRETATION of the observed swing (measured context + hypothesis)

The owner-reported ~28–51 vs ~107–115 fps at 720p with no code change is consistent with the measured high mode (current log ~110 rendered fps, 2.00x nominal FG; recent JSONL rows 107.3–125.5 fps) and with FIFO `sync=1`.

Hypothesis, not settled by static audit: back-pressure/DWM/desktop throttling when the window is occluded/minimized/not foreground (or another desktop-level throttle) produces the slow mode. The AFK cap is separately forced off (`bench.ps1:286-292`), so it is not that limiter. Absence of `OCCLUDED` log lines cannot clear a row because flip-model Present may not report it and no foreground state is sampled. A controlled foreground/occluded vs uncovered, FIFO vs Immediate/Mailbox experiment with per-pass timings is needed to attribute the swing.

## Work items

| ID | Title | Priority | Primary scope |
|---|---|---|---|
| INF-01 | Async GPU pass timestamp ring + per-pass cost breakdown | P1 | `renderer/crates/gpu`, `native`, `rt`, `ffx` |
| INF-02 | Per-frame time series and percentiles in versioned harness rows | P1 | `Dx12BenchEntrypoint.java`, `bench.ps1`, showroom/report |
| INF-03 | Bench present-mode control, actual telemetry, full option restore | P1 | `bench.ps1`, `Dx12GpuSurface.java`, `surface/swapchain`, `state.rs` |
| INF-04 | Foreground/occlusion validity guard for performance rows | P1 | native window probe, `Dx12BenchEntrypoint.java`, wrappers/reports |
| INF-05 | Paired AB/BA experiment engine with noise-floor-aware statistics | P1 | new `bench-paired.py`, showroom/report/check |
| INF-06 | Expose FSR/RR/FG/NRC tuning keys and emit per-feature artifacts | P1 | benchmark entry, `bench.ps1`, `factory/cli.py`, showroom manifests |
| INF-07 | Structured perf sink, schema versioning, documentation sync | P2 | `redstone-diag`, native state/async, showroom/report, HARNESS.md |
| INF-08 | Factory perf tier and reproducibility checks | P2 | `factory/cli.py`, perf-throughput, check, bench-paired |

### INF-01 — Async GPU pass timestamp ring + per-pass cost breakdown (X-033 core, P1)

**Files**

- `renderer/crates/gpu/src/cmd.rs`
- `renderer/crates/gpu/src/timing.rs` (new)
- `renderer/crates/gpu/src/lib.rs`
- `renderer/crates/gpu/src/device.rs`
- `renderer/crates/native/src/state.rs`
- `renderer/crates/native/src/async_render.rs`
- `renderer/crates/native/src/blit.rs`
- `renderer/crates/native/src/fg_hud.rs`
- `renderer/crates/native/src/exports/w2.rs`
- `renderer/crates/ffx/src/upscale.rs`
- `renderer/crates/ffx/src/rayregen.rs`
- `renderer/crates/ffx/src/radiance_cache.rs`
- `renderer/crates/ffx/src/framegen.rs`
- `renderer/crates/rt/src/path_trace.rs`
- `renderer/crates/rt/src/radiance.rs`

**Change:** Add a `GpuPassTimers` ring in `redstone-gpu`: allocate a large `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap plus readback slices for several frames in flight; add a `CommandContext` timestamp-write helper (or cache-preserving variant) that records `EndQuery` on the caller's open list; instrument named spans at native dispatch boundaries for world/raster, rt_shadow, gbuffer, path_trace, rr dispatch, nrc/radiance, fsr upscale, fg_prepare, hud/composite, blit/present, plus a whole-frame span. After submit, resolve only completed frames into the readback ring asynchronously and convert ticks with the existing queue timestamp frequency; never call `deviceWaitIdle` or the blocking `QueryHeap::read` per frame. Gate it behind a bench-only flag (`bench_gpu_timing` / `DX12_GPU_TIMING`) so off and shipped paths stay zero-overhead. Emit per-scenario summarized `gpuPassMs` (count, mean, p50, p95, max, share) into the row and an optional compact per-frame timing sink; add synthetic GPU tests for monotonic spans and off-path zero work.

**Acceptance:** A matrix run with `-GpuTiming` (new switch wired through `bench.ps1`) emits `gpuPassMs` with the named passes and `gpuFrameMs`; toggling `rt_path_trace=0`, `rt_nrc=0`, `rt_denoise=0`, `amd_fg=0` removes or zeroes the corresponding spans; sum of enabled pass spans agrees with the whole-frame span within 5–10% over ≥30 foreground-stable frames; two consecutive runs' median `gpuFrameMs` agree within 10%; no `deviceWaitIdle`/blocking `ResolveQueryData` wait inside the fps window; validation layer reports no query errors/ERROR 1319; `scripts/test-renderer.ps1` passes; timing-off A/B overhead <1% and timing-on <3%.

**Risk:** Writing through `ForeignDispatch` invalidates the draw-state cache (`query_raw.rs:138-143`), so writes must sit at pass boundaries or use a cache-preserving helper; query/readback lifetime must respect async submit and FG's present-thread work; FG generated frames execute off the app queue and will not appear as app spans, so pair with PresentMon; timestamp frequency/quantization varies by GPU.

### INF-02 — Per-frame time series and percentiles in versioned harness rows (X-033b, P1)

**Files**

- `java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java`
- `scripts/bench.ps1`
- `scripts/showroom.py`
- `scripts/bench-matrix-report.py`
- `docs/HARNESS.md`

**Change:** In `Dx12BenchEntrypoint`, record `System.nanoTime()` per rendered frame from the existing END_MAIN hook into a fixed preallocated ring when the fps phase begins. At phase end compute window duration, sample count, rendered fps, mean/median/p90/p95/p99/max/min frame ms, standard deviation/MAD, and counts above thresholds (e.g. >2x median). Add `frameMs:{n,windowSec,mean,p50,p90,p95,p99,max,slowOver2x}` and `fpsRendered` alongside compatibility `fps`. Add a `-PacingFrames`/`bench_frames` default of 600 for pacing runs (keep short default for smoke if desired), raise the `tickFps` 8 s timeout to scale with the requested frame count and adjust per-scenario phase timeout so 600 frames at 28 fps (~21 s) fits; reset or bound the phase timer per phase. Version the additive schema as `harness/2` (or explicitly versioned optional block) and update all readers.

**Acceptance:** A foreground-stable smoke run with the 600-frame pacing option yields `frameMs.n >= 600`; `1/fpsRendered ≈ frameMs.mean` within 5%; a fixture distribution with known intervals produces exact expected p50/p95/p99; a stalled frame increases p99/max and slow count without changing median beyond tolerance; old `harness/1` rows still load in `showroom.py report` and `bench-matrix-report.py`; `scripts/check.ps1 -SelfTest` and `python scripts/showroom.py selftest` pass; no per-frame log lines.

**Risk:** END_MAIN is render cadence, not display presentation; longer windows add runtime and can hit the 45 s phase timer unless both `tickFps` 8 s timeout and phase budget are fixed; frame-count windows are not wall-time bounded unless explicitly capped; masking/capture phases must stay outside the measured window.

### INF-03 — Bench present-mode control, actual present telemetry and full option restore (X-032b, P1)

**Files**

- `scripts/bench.ps1`
- `scripts/perf-throughput.ps1`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12GpuSurface.java`
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java`
- `renderer/crates/gpu/src/surface.rs`
- `renderer/crates/gpu/src/swapchain.rs`
- `renderer/crates/native/src/state.rs`
- `renderer/crates/native/src/bridge.rs`
- `renderer/crates/native/src/exports/w2.rs`
- `renderer/crates/native/src/exports/w3.rs`
- `scripts/showroom.py`

**Change:** Add an explicitly bench-only `-PresentMode fifo|mailbox|immediate` (and/or `-Vsync 0|1`) path in `bench.ps1`, applied before `dx12ConfigureSurface` (e.g. through a dedicated bench environment/config key consumed only by `Dx12GpuSurface.configure`, not a shipped default change). Record requested and resolved present mode, syncInterval, flags, tearing capability, buffer count, swap effect and HDR format in a per-launch state file and per-row `present` block. Extend `Surface` with cumulative counters for presented/skipped/occluded/suboptimal/modeChanged/failed and emit a periodic evidence line that includes the mode name and counters (rather than only `sync/flags` every 30 presents). Make `bench.ps1` snapshot all touched `options.txt` keys and restore them byte-for-byte; record `maxFps`, `enableVsync`, `inactivityFpsLimit`, window override, display resolution/refresh and HDR-active state in the launch artifact. Parse `[dx12-async]`/`[dx12-fg]`/present evidence into the report.

**Acceptance:** Foreground-stable FIFO run records `presentMode=FIFO syncInterval=1 flags=0`; a run in Immediate (or Mailbox) either records a distinct supported sync/flags/mode and demonstrably changes present timing, or records a clean documented refusal (e.g. FG external swapchain with `allow_tearing=false`); options.txt is identical byte-for-byte before and after the run; showroom/launch JSON includes requested vs actual present/HDR state; a deliberately wrong mode is impossible to hide; validation layer clean; shipped defaults unchanged outside bench flag.

**Risk:** `options.txt` `enableVsync` may not map cleanly to Minecraft 26.4's `GpuSurface.Configuration`; a benchmark-only override is required and must be inert outside bench mode; FG's FFX-created swapchain cannot enable tearing; Immediate without `ALLOW_TEARING` can be rejected/ineffective and must be recorded honestly.

### INF-04 — Foreground/occlusion validity guard for performance rows (X-032c, P1)

**Files**

- `renderer/crates/native/src/window_state.rs` (new)
- `renderer/crates/native/src/lib.rs`
- `renderer/crates/native/src/bridge.rs`
- `renderer/crates/native/src/state.rs`
- `renderer/crates/native/Cargo.toml`
- `java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java`
- `scripts/bench.ps1`
- `scripts/showroom.py`
- `scripts/bench-matrix-report.py`
- `scripts/check.ps1`

**Change:** Add a small Win32 window-state probe (native Rust helper exported to the bench entrypoint, or a scripted wrapper sidecar if native is deferred): sample at fps-window start, end and periodically (~250 ms) whether the Minecraft HWND is the foreground window, visible, minimized, DWM-cloaked, and unobscured by a top-level window/monitor bounds; compute lost-foreground frame/time counts. Add `window:{foreground,visible,minimized,cloaked,occluded,samples,lostFrames}` and `perfValid` to each row. When a perf row is not foreground/unoccluded, set `fpsValid=false` or `perfValid=false` with a warning and make showroom/check skip its fps comparison (mask/image data remain usable). In `bench.ps1`, log the probe result and, for perf lanes, attempt one documented foreground restore and refuse/re-run rather than emitting a false regression row. Do not infer occlusion from absence of a DXGI OCCLUDED log line.

**Acceptance:** A controlled test that minimizes or covers the client during the fps window produces a row with explicit foreground/occluded=false state and invalid fps/perf validity, and the report/gate explains and excludes it; an uncovered control row has valid state; row JSON contains the window block and lost-frame count; a foreground-loss event during capture leaves masks/images usable; `check.ps1` does not fail a regression purely because the window was occluded; probe never runs outside bench mode.

**Risk:** Occlusion detection heuristics can misclassify transparent overlays/always-on-top windows or multi-monitor positions; focus restoration can steal focus from the user and must be bounded to the bench lease; HWND lifetime/threading and DPI scaling; keep probe cost negligible and never block the render thread.

### INF-05 — Paired AB/BA experiment engine with noise-floor-aware statistics (X-033c / Q-041a, P1)

**Files**

- `scripts/bench-paired.py` (new)
- `scripts/showroom.py`
- `scripts/bench-matrix-report.py`
- `scripts/check.ps1`
- `scripts/perf-throughput.ps1`
- `scripts/bench.ps1`
- `bench/scenarios/feature-abba.json` (new/generated)

**Change:** Create a paired experiment runner/analyzer that invokes `bench.ps1 -Mode matrix` per leg (or reuses one in-session matrix for live-tunable keys) with a counterbalanced schedule: e.g. per round `A B B A` for live keys and alternating `A B` / `B A` launches for latched keys, repeated R=3–5 rounds with a fixed seed. Tag rows with `pairId`, `arm`, `round`, `orderIndex`. Compute per-pair effects on log fps/frame time (or per-pass GPU ms), then the median effect, bootstrap/percentile CI, per-arm spread, A/A null width, and an explicit `inconclusive` verdict when the CI covers zero or is below the noise floor. Emit both JSON (`schema: redstone-paired/1`) and markdown from one command. Reuse `perf-throughput.ps1`'s restore/state sidecar logic. Replace raw single-shot tolerance gates for performance in `check.ps1`/`bench-matrix-report.py` with this validity+paired verdict, while keeping mask/image gates unchanged.

**Acceptance:** Fixture self-test with identical A/A arms returns CI covering 0 and `inconclusive`; an injected 10% fps shift is detected with consistent sign and CI excluding noise; a real foreground-stable 3-round ABBA run for one live axis (e.g. `rt_nrc 1/0`) writes balanced order provenance, A/A floor, paired effect+CI, and per-pass deltas; `check.ps1` fails only when the effect exceeds the recorded noise floor, and a null/occluded run never becomes a regression; both 5% and 15% ad-hoc fps gates are removed or explicitly superseded.

**Risk:** Multiplies run time and thermal exposure; pairing cannot remove slow drift within a round, so ABBA order and round blocking are required; FG-generated frames add variance that is not captured by rendered-only stats; requires INF-02/03/04 fields first to avoid pairing invalid rows.

### INF-06 — Expose FSR/RR/FG/NRC tuning keys and emit per-feature artifacts (F-010..F-014 / Q-041b, P1)

**Files**

- `java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java`
- `scripts/bench.ps1`
- `factory/cli.py`
- `scripts/showroom.py`
- `bench/scenarios/feature-fsr.json` (new)
- `bench/scenarios/feature-nrc.json` (new)
- `bench/scenarios/feature-fg.json` (new)
- `bench/scenarios/feature-rr.json` (new)
- `bench/showroom/showroom-1440p-features.json` (new)
- `docs/HARNESS.md`

**Change:** Extend scenario/override validation and `Dx12BenchEntrypoint.applyOverrides` + `applyConfigRaw` + snapshot/restore (and `bench.ps1 $profileKeys`, factory `ALLOWED_PROFILE_KEYS`) with a declared set of feature tuning keys: `upscale_mode`, `upscale_sharpness`, `nrc_res_div`, `nrc_train_samples`, `nrc_train_every`, `nrc_holdout`, `nrc_gain`, `nrc_albedo`, `nrc_roughness`, `nrc_learning_rate` and related reset keys, `fg_interp_gate_px`, `rt_hand_denoise_strength`, `rt_denoise_penumbra`, `lod_*`; classify each as live or launch-latched and reject/warn uniformly. Add a feature manifest covering FSR render scales (100/67/50 or declared supported modes; record actual provider quality enum), RR hybrid vs path-trace four-signal on/off, FG on/off and gate tuning, NRC on/off plus tuning, hand denoise on/off, path-trace on/off, rtx_lights/rt_lighting where supported. Generate one artifact directory per feature/variant with scenario.json, rows.jsonl, perf.json (frame percentiles, gpuPassMs, rendered/presented fps, paired delta+CI, A/A null, validity), diag.txt, capture/contact sheet, plus a top-level `redstone-perf/1` report.

**Acceptance:** `showroom.py plan` lists every feature variant and `unavailable_reasons` rejects any unwired knob before launch; a small feature smoke run produces all artifact files for each variant; each on/off pair differs only in the intended effectiveConfig key(s), matches the requested value, has the corresponding mechanism line, and shows a non-empty per-pass delta where the feature executes; FSR quality enum readback agrees with render_scale; `python factory/cli.py check-static`/`check_scenarios` still passes; docs enumerate keys and live/latched status.

**Risk:** Warm-up/history reset requirements differ per feature; some keys may be dead or only read at load; FSR sharpness/RCAS/CAS may not map to current providers — label `not wired/unsupported` rather than claim a result; do not change shipped defaults without owner gate.

### INF-07 — Structured perf sink, schema versioning and documentation sync (X-033d / Q-042, P2)

**Files**

- `renderer/crates/diag/src/lib.rs`
- `renderer/crates/diag/src/perf.rs` (new)
- `renderer/crates/native/src/async_render.rs`
- `renderer/crates/native/src/state.rs`
- `renderer/crates/gpu/src/surface.rs`
- `scripts/showroom.py`
- `scripts/bench-matrix-report.py`
- `docs/HARNESS.md`

**Change:** Add a bounded machine-readable performance channel separate from the append-only text diag log (e.g. `perf-<tag>.jsonl` written off the render thread from an in-memory ring): per-frame or phase records containing monotonic time, rendered frame interval, GPU frame/pass ticks, present outcome/status/sync/flags, FG rendered/generated counters, and window/foreground state. Keep evidence lines for contract greps and respect `DX12_DIAG_MAX_MB`. Update `showroom.py analyze_diag` to parse async/FG/present blocks and expose them in row annotations; make `bench-matrix-report.py` derive compared config keys from `effectiveConfig` (or the full declared key set) so new keys invalidate baselines. Bump `harness/1` to `harness/2` and update `docs/HARNESS.md` §3 allowed keys (add `rt_path_trace`, all tuning keys), current default `rt_denoise=1`, §8 schema/fields, §9 no-renderer-change claim, and historical §10 measurements.

**Acceptance:** A matrix run writes both versioned JSONL perf data and markdown/JSON report; a schema validator accepts old `harness/1` and new rows; `showroom.py report` reads both; docs contain every currently accepted scenario key/type/default and explicitly distinguish live vs latched and rendered vs presented; no per-frame writes to `dll-diag.log` and log growth remains bounded; doc lint/self-tests and `factory/cli.py check_scenarios` pass.

**Risk:** New I/O can perturb frame timing — buffer and flush off-thread/at phase end; schema changes must keep existing scripts/case readers working; documentation edits can drift again unless generated from the same key registry.

### INF-08 — Factory perf tier and reproducibility checks (X-033e / Q-041c, P2)

**Files**

- `factory/cli.py`
- `scripts/perf-throughput.ps1`
- `scripts/check.ps1`
- `scripts/bench-paired.py`
- `docs/HARNESS.md`

**Change:** Add a `perf` factory tier (argparse choices + `build_steps` + report classification) that acquires the normal leases, runs a short foreground-guarded paired smoke matrix through `bench.ps1` with `-MaxFps 240`, explicit present-mode/vsync and HDR settings, `-GpuTiming`, and the paired analyzer; gate only validity/state (`foreground`, present mode, cap guard `max(fps)<0.85*MaxFps`), per-pass instrumentation presence, and paired effect bounds, not a noisy raw fps threshold. Stop hardcoding `-MaxFps 120` in `run_opt_ab` (`factory/cli.py:3608`) or make it explicit; keep `gfx` safety/masks semantics and `tick` unit default unchanged. Doctor should report PresentMon availability as a supported cross-check and print the bench schema versions.

**Acceptance:** `python factory/cli.py run start --tier perf --json` (plus wait/report) yields checks `perf.validity`, `perf.frame_ms`, `perf.gpu_passes`, `perf.paired` with attached JSON artifacts; an occluded/capped/invalid run fails validity before any threshold comparison; `opt` tier no longer silently caps at 120; `tick --tier unit` remains fast and non-client; `doctor --json` reports PresentMon/PIX/RGP status and schema versions.

**Risk:** Adds GPU/client wall time and lease contention; over-tight CI thresholds will create flaky gates; must keep owner-lane thresholds owner-gated and avoid changing existing case acceptance semantics.

## Quick wins

1. In `scripts/bench.ps1`, snapshot/restore all touched `options.txt` keys (at least `maxFps`, `enableVsync` if written, `guiScale`, `overrideWidth`, `overrideHeight`, `pauseOnLostFocus`, audio/inactivity), and write a launch-state JSON containing those values, display refresh and resolved HDR/present state; today only `inactivityFpsLimit` is restored (`bench.ps1:649-651`).
2. Fix `scripts/bench-matrix-report.py` config comparison by deriving compared keys from `effectiveConfig` (or adding `rt_path_trace`, `rt_lighting`, `rtx_*`, `hdr`, `upscale_*`, `nrc_*`, `fg_*`, `hdr_paper_white_nits`, `lod_*`); align its 5% fps tolerance with `check.ps1`'s 15% or, better, disable raw fps verdicts until paired validity exists.
3. For perf rows quickly increase the measurement window to 600 frames (`-PacingFrames`), remove/scale the hard 8 s timeout at `Dx12BenchEntrypoint.java:1108` and ensure `bench_phase_timeout_sec` is raised for long warm-ups; record window duration and `frames` so the 0.63 s limitation is visible in the row.
4. Extend the every-30-present evidence line in `renderer/crates/gpu/src/surface.rs:1666-1675` to include the mode name (`FIFO/MAILBOX/IMMEDIATE`), cumulative presented/skipped/occluded/suboptimal/failed counters, and make `showroom.py` parse `[dx12-async]`/`[dx12-fg]` into row annotations; currently only `last_sync` is parsed (`:465-467`).
5. In `scripts/showroom.py`, report the `on` vs `on-b` fps delta and make `near_fps_cap` a mechanical gap for performance targets rather than only a caveat (`:739-749,1267-1283`); print `n` and mark single-run values as samples.
6. Replace the hardcoded `-MaxFps 120` in `factory/cli.py:3608` `run_opt_ab` with a parameter/default 240 plus a cap guard, and add `perf` to the argparse tier choices; today the opt tier cannot expose a non-limited throughput number and `tick` only runs unit.
7. Update `docs/HARNESS.md` stale rows now: add live key `rt_path_trace` to §3, fix `rt_denoise=0` shipped-default claim at `:146`, document `harness` fields added since §8, and explicitly state `fps` is rendered not presented and `perf-throughput.ps1` is the only existing AB/BA path.
8. Add a cheap foreground/occlusion sidecar in `bench.ps1` immediately (Win32 `GetForegroundWindow`/`IsIconic`/`IsWindowVisible` sampled every 250 ms) and mark perf rows invalid when foreground is lost; this gives the missing axis for the 28–51 fps observation before the native probe lands.
