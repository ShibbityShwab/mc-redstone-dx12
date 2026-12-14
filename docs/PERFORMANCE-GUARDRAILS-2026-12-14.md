# Performance guardrails — what a valid throughput number is (2026-12-14)

Read-only analysis: `scripts/bench.ps1`, `bench/baseline-matrix.jsonl`, the bench audit
([PARITY-BENCH-ANALYSIS-2026-12-14.md](PARITY-BENCH-ANALYSIS-2026-12-14.md)), the LOD profile
decomposition in [STATUS.md](STATUS.md) §2, the live instance config, and the display mode.
**No client was launched and no GPU probe ran.** The numbers below are recomputed from the
committed artifacts or read from the tree; every claim carries its file:line.

This is a gate layer on top of [HARNESS.md](HARNESS.md), not a replacement for it.

---

## 0. The one rule

> A throughput number is a **(median, spread) over n ≥ 3 same-binary launches at an operating
> point where neither the frame limiter nor the present path can bind, with its A/A partner
> printed beside it.** Everything else is a mechanism hint.

---

## 1. Why no `fps` row in the corpus is a throughput number

### 1.1 The harness writes its own cap

`bench.ps1` defaults `-MaxFps` to **120** (`scripts/bench.ps1:39`) and writes `maxFps:120` into
`options.txt` on every run (`:246`). No row in the 77-row corpus exceeds **119.97 fps** and
**42/77 sit ≥ 118** (audit §4.5) — those rows measure the limiter. The fps window is a fixed
**75 frames** (`bench_frames=75`, written at `:231`; measured at
`Dx12BenchEntrypoint.java:832-853`), so at 120 fps it is **0.63 s**: the higher the rate, the
shorter and noisier the window.

`-MaxFps` is also **never restored**: the epilogue restores the shipped profile keys and
`inactivityFpsLimit` only (`scripts/bench.ps1:604-612`). A `-MaxFps 240` run leaves 240 behind for
every later run and for the player.

### 1.2 The present path is neither controlled nor recorded

Live instance (`%APPDATA%\PrismLauncher\instances\DX12-26.4\.minecraft\options.txt`, read today):

```
maxFps:120   enableVsync:true   pauseOnLostFocus:false   guiScale:0
overrideWidth:1280   overrideHeight:720   inactivityFpsLimit:"minimized"
```

`bench.ps1` never writes and no row ever records `enableVsync` (`Set-Options`, `:238-268`). The
present mode is vanilla's, resolved from that option into the DX12 present path
(`Surface::present(vsync, ...)`, `renderer/crates/gpu/src/surface.rs:1562-1573`, which logs
`sync={sync_interval}`). On *this* machine the panel is **2560×1440 @ 240 Hz** (WMI, 2026-12-14),
so the 120 limiter binds before vsync does — but on a 60/120 Hz panel the same flag would cap or
quantise every row silently, and with Frame Generation the FI swapchain is adopted with
`allow_tearing = false` (`renderer/crates/gpu/src/swapchain.rs:1048`), so its `Present` is
synchronous too.

Two more unrecorded axes sit in the same place:

* **HDR.** `hdr=1` (shipped default) means *auto*: the swapchain is HDR10 only if the window's
  monitor currently reports a PQ/scRGB colour space, and the format is fixed at surface creation
  (`Dx12Config.java:114-121`). The resolved state is available (`Dx12Backend.getHdrStatus()` →
  `HDR: ... fmt=<dxgi> hdr=<0|1>`, `renderer/crates/native/src/state.rs:8271-8311`) but is not in
  any row. SDR and HDR10 rows are not on one scale: the config axis alone is 25.96 dB
  (audit §4.3).
* **Focus/occlusion.** `pauseOnLostFocus:false` keeps the game rendering when unfocused, but a
  minimised or occluded window can be throttled by the OS, and an occluded present is only a log
  line (`presentSurface: OCCLUDED`), never a row field. `inactivityFpsLimit:"minimized"` is
  correctly forced (`:257-259`) so the vanilla AFK cap cannot bite in-world.

### 1.3 The row's `fps` is *rendered* frames, not presented frames

The frame counter increments on `LevelRenderEvents.END_MAIN`
(`java-mod/.../bench/Dx12BenchEntrypoint.java:196-200`) and `fps = measured frames / seconds`
(`:850-853`). With `amd_fg=1` the presented rate is roughly 2× and is **not in the row** (the
native `frames()` reports presented = rendered + generated). A shipped-profile row therefore says
"the renderer produced 74 frames/s", never "the player saw 74 fps".

### 1.4 The canonical baseline was sampled inside NRC/RR warm-up

`bench/baseline-matrix.jsonl` is **9 rows from one launch** (`runTag hdr-default`, one DLL
`8036c52a`), `warmupFrames=120` (160 on `denoise-on`), fps mean **79.14**, min 75.21, max 85.52 —
a 13.0 % range. That range is **sky-state spread** (the 9 rows are 9 different `time`s), not
repeatability, and 120 frames ≈ 1.5 s is inside NRC's prewarm, which exceeds 2,400 frames
(`docs/STATUS.md:206-214`; a 4,800-frame warmup timed out). AGENTS §2 rule 7 ("measure at steady
state") is violated by the baseline itself (audit C9).

The baseline also has **no `lod_enabled` key in any row**. `effectiveConfig` is "every non-`bench_`
key in the file" (`Dx12BenchEntrypoint.java:1295-1321`), so an absent key means "absent from the
file", not "off": the row cannot prove `lod_enabled` was 0 even though 0 is the code default
(`Dx12Config.java:179,1109`).

### 1.5 Between-launch spread is the dominant error term

Six rows with an identical recorded config and identical DLL differ by **3×** (35.55 vs 119.24,
39.24 vs 119.62; audit §4.6), and the frozen C++ oracle builds 845–978 sections at one fixed pose
(audit §4.1). Nothing in a row explains either. Two consequences:

1. a cross-launch A/B with no A/A partner is not evidence;
2. where the axis is live-tunable, the cost must be measured **inside one launch**
   (`docs/OPT-BOUNDS-2026-12-13.md:43-48`: interleaved same-session, n ≥ 3, median + spread, no
   cross-session comparisons, 1920×1080 Native AA — that document also records that the old
   "31 % RR cost" was a *1280×720 / 120-fps-cap artifact*).

---

## 2. What a valid throughput run needs (the knob list)

| # | Knob | Value | Why |
|---|---|---|---|
| 1 | `-MaxFps` | a value well above the operating point (240) — **not 0** | `0` is not a documented `options.txt` value for this slider; 240 is a standard Minecraft cap. "Uncapped in 26.4" is still unverified (audit §7 M4), so **prove it**: `max(fps) < 0.85 × maxFps`, else the launch is invalid. |
| 2 | `enableVsync` | `false` for the tuning lane; **as shipped and recorded** for the owner lane | never written or recorded today; a FIFO present can quantise/back-pressure the loop |
| 3 | `hdr` | `0` (SDR) for the tuning lane; `1` as shipped for the owner lane | auto mode depends on the monitor's colour space and is latched at surface creation |
| 4 | focus | window visible and unoccluded; no `OCCLUDED` present during the fps window | `pauseOnLostFocus:false` is not a throttle-proof state |
| 5 | warmup | 600 frames (LOD lane) / 1800 frames (all-on lane) | 120 is inside NRC/RR prewarm; >2,400 also needs a raised phase timeout |
| 6 | phase timeout | `bench_phase_timeout_sec=120` when warmup > 45 s | warmup is wall-clock capped at 45 s (`Dx12BenchEntrypoint.java:108`, `:284`, clamp 5–300) |
| 7 | operating point | median fps in **[40, 95]**, so the 75-frame window is ≥ 0.8 s | a 2.1 s window at 36 fps is fine; a 0.3 s window at 240 fps is not |
| 8 | n | **≥ 3 launches per arm, interleaved**; n → 5 when the arm's spread > half the band | one launch per arm is the audit's LOD mistake |
| 9 | A/A partner | the n launches of one arm *are* the A/A (same DLL, same config) — print its spread | no cross-vendor number without it (audit §8) |
| 10 | identity | one DLL (`build.dllSha256`) and one jar for both arms; `lod_enabled` **written** so the row proves the arm | the "Rust" side of the corpus is 23 binaries |

Not negotiable: `rt_sun_cone_live=0` (harness-owned), `inactivityFpsLimit="minimized"`,
`pauseOnLostFocus=false`, `guiScale:0`, one instance (`-Mode matrix` forces it, `:99`), and no
other client on the machine (AGENTS §2 rule 1).

---

## 3. The measurement matrix

Two lanes, both ~30 min of unattended machine time. Lane L is the tuning lane; Lane S is the only
number the owner plays. The helper in §7 emits these commands (`-Mode plan`) and runs them
(`-Mode run`).

### Lane L — LOD on/off (cost + mechanism)

Operating point: **1920×1080**, `render_scale=100`, `hud_native=0`, RT/FG/HDR off
(`hdr=0` override), i.e. the corpus `core` config `100/0/0/0/0/0/0` moved to a point where the
limiter cannot bind. Scenario: `bench/scenarios/perf-lod.json` — two identical rows per launch
(`time=9000`, `warmup=600`, `capture=false`), so every launch also yields an in-session repeat.

| arm | how | n |
|---|---|---|
| C++ oracle, `lod_enabled=0` | frozen C++ DLL, seeded config | 3 launches |
| C++ oracle, `lod_enabled=1` | same DLL, only the seed differs | 3 launches |
| Rust, `lod_enabled=0` | `renderer/out/dx12_mc.dll` | 3 launches |
| Rust, `lod_enabled=1` | same DLL | 3 launches |

Interleave the four arms round-robin and reverse the order on alternate rounds (thermal/clock
drift must hit both arms). Cost per arm: ~65 s/launch (600-frame warmup + 2 rows + no capture),
**~13 min total**. Choose the operating point with **one probe launch of the fastest arm**
(C++ `lod_enabled=0`) *before* the 12: if its median is > 95 fps, step the ladder up
(1920×1080 → 2560×1440) and re-run **every** arm there. All four arms must share one operating
point — a per-arm resolution would make the cost ratios incomparable. The binding reason is the
75-frame window length (0.8 s at 95 fps), not the limiter.

`lod_enabled` is **launch-latched today**: it is not in the scenario `profile` whitelist
(`docs/HARNESS.md:81-87`; an unknown key is warned and ignored,
`Dx12BenchEntrypoint.java:634-635`), it has no `applyConfigRaw` case (`:1338-1360`), and
`bench.ps1 -Overrides` rejects it (`:166-179` checks against `$profileKeys`). It is read once at
config load (`Dx12Config.java:1109`) and gates `Dx12LodRenderer.renderFrame`
(`Dx12LodRenderer.java:1013`). So the axis is seed-file + relaunch, and the seed **must be
restored** — `bench.ps1` never touches the key, so a leftover `1` would silently turn every later
run into a LOD run.

### Lane S — shipped all-on (the owner's number)

Operating point: **1280×720**, shipped profile `67/1/1/1/1/1/1` (`scripts/bench.ps1:126-153`),
`amd_fg=1`, `hdr=1` as shipped, `enableVsync:true` as shipped (recorded), `-MaxFps 240`.
Scenario: `bench/scenarios/perf-shipped.json` — three skies (`t-06000`, `t-09000`, `t-15000`),
`warmup=1800`, `capture=false`.

| arm | n |
|---|---|
| C++ oracle, shipped | 3 launches |
| Rust, shipped | 3 launches |

~2.2 min/launch (launch + 3 × (1800-frame warmup + ~3 s)), **~13 min total**. Warmup 1800 ≈ 24 s
at 75 fps, safely under the 45 s phase timeout; 2400 is the alternative when
`bench_phase_timeout_sec=120` is seeded.

If the frozen C++ DLL cannot be produced on this machine, **the cross-vendor band is "not
measured", not "passed"**. Fall back to a paired Rust-vs-Rust run across two DLLs (the same
launch, same rows, id-matched) and report the ratio against `baseline-matrix.jsonl` as `CHECK`
only — that baseline was measured with a 120-frame warmup and is not a like-for-like reference.

### Currencies (use the right one)

| question | metric | not this |
|---|---|---|
| did a change make LOD cheaper? | `C = 1 − med(fps_on)/med(fps_off)` **within one binary** | cross-vendor fps at the cap |
| did the shipped profile regress? | id-paired `fps` ratio against the same-method C++ arm | mean vs `79.14` (different warmup) |
| is LOD submission-bound or pixel-bound? | resolution sweep 720p / 1080p / 1440p on the LOD-on arm: fps invariant ⇒ submission-bound; scales with pixels ⇒ GPU-bound | `drawIndexed` ms alone — it is main-thread wall clock and can block on the command ring |

---

## 4. Acceptance bands

### Lane L (LOD)

| id | check | threshold | today |
|---|---|---|---|
| L1 | validity | both arm medians ∈ [40, 95]; `max(fps) < 0.85 × maxFps` | — |
| L2 | repeatability (A/A) | per-arm `(max−min)/median ≤ 3 %` at n=3, else n=5 | unmeasured |
| L3 | LOD cost | `C_side = 1 − med(fps_on)/med(fps_off)`, ± the per-launch range | C++ 23.8 %, Rust 44.7 % (**provisional**, see below) |
| L4 | tuning win | `abs(ΔC) ≥ max(3 pp, measured spread of C)` with L2 passing on both arms | — |
| L5 | W7 wording | `fps_R(lod=1) ≥ 0.90 × fps_C(lod=1)` at the same operating point | 0.68–0.73 ⇒ **FAIL** |

The 23.8 % / 44.7 % in L3 are what the corpus *implies* if the limiter-bound off-arm (≈ 119.5) is
used as the denominator: `1 − 91.06/119.5` and `1 − 66.09/119.5`. They are **provisional**: the
denominator is limiter-bound, C++ is n=1, and the "Rust" value is one of three DLLs
(61.80 / 62.56 / 66.09, audit C4). The frame-time probe and the fps probe disagree — profiled
frames of 13.39 vs 14.99 ms imply −11 %, while the fps rows say −27 % (audit C5) — which is
exactly why neither is a throughput measurement yet. Since `lod_enabled=0` ships (owner decision
D4, `docs/OWNER-DECISIONS.md:24`), L5 is **waived, not accepted**; it gates any claim that LOD-on
is at parity.

### Lane S (shipped all-on)

| id | check | threshold | today |
|---|---|---|---|
| S1 | limiter | `maxFps=240` written and `max(fps) < 204`; fps < 95 for a ≥ 0.8 s window | — |
| S2 | state parity | same resolved `fmt=/hdr=` on both arms; the lane's `enableVsync`/display come from `bench/perf-state-<tag>.json` (the runner never varies them per leg) — missing state ⇒ no comparison | not recorded in rows |
| S3 | repeatability | per-arm spread ≤ 2.5 % at n=3, else n=5 | Rust unknown (audit D9) |
| S4 | gate | `med(fps_R)/med(fps_C) ≥ 0.95` on the same 3-sky set, and no id-paired row < 0.90 | **no Rust row exists** |
| S5 | baseline | vs `baseline-matrix.jsonl` is `CHECK`, never PASS/FAIL | 79.14 ± (75.21–85.52) |

S3's 2.5 % and S4's 5 % are provisional until the first A/A exists; they are the same 5 %
tolerance the report already applies per row (`scripts/bench-matrix-report.py:40`). **If S3 fails,
the band widens to `5 % + measured spread` and both numbers are printed** — never silently.

### Decision rules

1. Any arm with n < 3 is a **sample**, printed with `n=`, never a verdict.
2. If the two arms differ in any recorded key other than the intended one, the pair is a *config
   experiment* — name the axis, do not quote a ratio.
3. An effect below the A/A spread of the metric is **inconclusive**, not "small".
4. A launch whose rows carry `fpsValid=false`, a `warmup phase timed out`, or
   `settle timeout (TLAS never stopped growing)` *on an RT-on row* is **discarded**, not averaged.
   (On RT-off rows that warning fires always — it is a harness artefact, audit §4.8.)

---

## 5. What every quoted number must carry

`arm | dllSha256 | scenario path+sha | maxFps | vsync | hdr fmt=/hdr= | warmup | n | median |
spread | A/A`

Forbidden without a caveat:

* any `fps` at ≥ 0.85 × `maxFps` ("capped");
* `fps` from an FG row described as the player-visible rate;
* a cross-vendor ratio whose per-side A/A is unknown or larger than the gap;
* a comparison between two different `warmup` values, two different `hdr`/`fmt` states, or two
  different DLLs (the corpus's "LOD sync 66.1" is a third DLL, audit C4);
* an fps delta from a run with a second client on the GPU.

---

## 6. Harness changes this needs (ranked, all small)

1. **`lod_enabled` as an in-session profile key** — add it to the scenario whitelist and to
   `applyConfigRaw` (`Dx12BenchEntrypoint.java:600-637,1338-1360`) and to `$profileKeys`
   (`bench.ps1:126-153`). Four lines; converts Lane L from 12 launches to 6 and makes the LOD cost
   a *within-launch* ratio (the OPT-BOUNDS protocol). Validate it once against the relaunch delta
   before trusting it.
2. **Row fields (audit M0 subset that changes the arithmetic)** — `maxFps`, `enableVsync`,
   `hdrStatus` (`Dx12Backend.getHdrStatus()`), `lod_enabled` unconditionally, `presentedFrames`,
   `DX12_PROF`, window focus/occlusion, `displayRefreshHz`, git commit, scenario sha.
3. **Restore `maxFps`/`enableVsync` in the epilogue** (`bench.ps1:604-612`) — today a run edits the
   player's options and leaves them.
4. **Make the fps window wall-clock-bounded** (e.g. `min(75 frames, 2 s)`) so high-fps rows are not
   sampled over 0.3 s.

---

## 7. Exact commands

Helper: [`scripts/perf-throughput.ps1`](../scripts/perf-throughput.ps1) — `plan` prints the legs
and the thresholds, `run` seeds/restores `lod_enabled` + the options and invokes `bench.ps1` once
per leg, `summarize` reads `bench/matrix-<tag>*.jsonl`. `plan` and `summarize` never launch a
client.

```powershell
# 0. what would run (no client): legs, commands, thresholds
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 -Mode plan -Lane lod

# 1. Lane L — LOD off/on, Rust and the frozen C++ oracle, 3 interleaved launches each
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 `
    -Mode run -Lane lod -Sides rust,cpp -Launches 3 -MaxFps 240 `
    -Scenario bench\scenarios\perf-lod.json -WinWidth 1920 -WinHeight 1080 `
    -DllPath renderer\out\dx12_mc.dll -NoBuild

# 2. Lane S — shipped all-on, same n, same method on both sides
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 `
    -Mode run -Lane shipped -Sides rust,cpp -Launches 3 -MaxFps 240 `
    -Scenario bench\scenarios\perf-shipped.json -WinWidth 1280 -WinHeight 720 `
    -DllPath renderer\out\dx12_mc.dll -NoBuild

# 3. verdicts + A/A + limiter checks from the rows on disk
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 -Mode summarize -Lane lod
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 -Mode summarize -Lane shipped
```

One leg, expanded (what `-Mode run` issues per arm):

```powershell
# seeded first: lod_enabled=<0|1>, and bench_phase_timeout_sec=120 when the warmup can exceed
#               the 45 s phase budget (the runner seeds it at warmup >= 1500 frames)
#               in <instance>\.minecraft\config\redstonerender.properties
#               maxFps:240 (+ enableVsync:false for the tuning lane) in options.txt
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 -Mode matrix `
    -Scenarios bench\scenarios\perf-lod.json -Tag perf-lod-rust0-r1 `
    -Overrides "hdr=0;render_scale=100;hud_native=0" -WinWidth 1920 -WinHeight 1080 -MaxFps 240 `
    -NoBuild -DllPath renderer\out\dx12_mc.dll
# then restore lod_enabled / maxFps / enableVsync to the snapshot, always
```

Evidence to expect in the logs (mechanism, not throughput):

* `[dx12-native] presentSurface ok ... sync=0 flags=...` — vsync is off for this launch
  (`renderer/crates/native/src/state.rs:6863-6865`);
* `HDR: ... fmt=28 hdr=0` (or `fmt=24 hdr=1`) — the resolved present format;
* `[dx12-java] P50 render n=300 frameInterval=... frame=... [world=...] present=...` and
  `[dx12-java] P51 world ...` — the profiler lane (`java-mod/.../dx12/Dx12RenderProf.java:112-131`).
  Profiled rows compare only against profiled rows of the **same** binary: the profiler's own cost
  was 11.4 % on C++ and 1.4 % on Rust (audit C5), so absolute ms across profiler states are not
  comparable.

---

## 8. What this document does not settle

* The absolute LOD cost of either renderer (needs Lane L; the −27 % is one C++ sample against
  three Rust DLLs).
* Whether "uncapped" has a legal `options.txt` value in 26.4 (audit M4) — hence the
  `max(fps) < 0.85 × maxFps` guard rather than trust in 240.
* The shipped-profile Rust number (needs Lane S; audit D9 says it does not exist).
* Why the same config/DLL spread is 3× (audit §4.6) — the new row fields are the prerequisite.
