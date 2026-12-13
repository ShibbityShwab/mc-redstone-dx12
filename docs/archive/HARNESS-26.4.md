# Status: HISTORICAL - SUPERSEDED (archived 2026-12-13).

This is the v1 single-pass harness spec for the removed `scripts/bench-inproc.ps1` workflow.
It is kept unchanged as evidence. The current harness is `scripts/bench.ps1` (spec: `docs/HARNESS.md`).

---

# Unattended test harness — DX12-26.4

One command per pass. The client runs **unfocused in the background** and the
harness never takes the mouse or keyboard: no menu clicks, no chat, no
`SetForegroundWindow`, no `PrintWindow`.

```
.\bench-inproc.ps1 -Tag p2-fix                  # one pass, compare vs baseline
.\bench-inproc.ps1 -Tag p2-fix -UpdateBaseline  # record the baseline
.\bench-inproc.ps1 -Tag gb1 -Profile gbuffer1   # same pass on gbuffer=1
.\bench-inproc.ps1 -Tag raw -Profile rawmask    # rt_denoise=0 reference
.\bench-inproc.ps1 -Tag base -KeepClient        # leave the client in-world
```

A pass is ~40-55 s: client start ~25 s, world open ~2 s (cached), settle ~1 s,
steady-state series ~3 s, 300-frame fps window ~2.5 s, screenshot+JSON ~1 s.

## Session settings the harness expects

* window **1280x720** (`options.txt: overrideWidth/overrideHeight`), render
  scale 67 → render target 858x482, FSR 4 to 1280x720, HUD native 1280x720.
  UPDATE these numbers if the profile changes; the bench records the actual
  sizes.
* `pauseOnLostFocus:false` — the client keeps rendering when the window is not
  foreground, so a background pass is not corrupted by the pause menu.
* One instance only (`DX12-26.4`). The harness kills only `javaw` and
  `prismlauncher`.

## How the automation works (all in-process)

| Step | Mechanism | File |
|---|---|---|
| open the world from the title screen | `Minecraft.createWorldOpenFlows().openWorld("FrozenAB2")` on the client tick, gated by `dx12_bench=1` | `com/xgdt/dx12/bench/Dx12BenchEntrypoint.java` |
| fixed scenario: time 3000, `advance_time=false`, `advance_weather=false`, clear weather, creative, `save-all` | server command dispatcher `Commands.performPrefixedCommand(...)`; no chat input | `Dx12RtShadowDriver.benchApplyScenarioAndArm` |
| settle wait | poll `dx12RtStats()` `built=` until the TLAS stops growing (3 checks, 30 frames apart) | `benchTick` phase 0 |
| steady-state evidence | 5-sample mask series at frames 120/180/240/300/360 (raw / hand / resolved) + radiance transfer readback | `Dx12RtShadowDriver` + native `rtMaskStats` / `rtDenoiseRadianceStats` |
| framerate | render frames counted over the `bench_frames` window divided by `System.nanoTime` | `benchTick` phase 1 |
| frame capture | `Screenshot.takeScreenshot(mainRenderTarget, ...)` → `bench/inproc-<tag>.png` (render res, bottom-up; `bench-image-stats.py --flip` writes a `-view.png`) | `benchFinish` |
| result | `bench/inproc-<tag>.json` (fps, pose, sunDeg, mask series, radiance ratio, RT stats) | `benchFinish` |

The wrapper adds the no-regression lines (FSR `src=... out=...`, HUD target
sizes, water-mask format when a water surface is in view), computes image
brightness, writes `bench/result-<tag>.json` and compares against
`bench/baseline-inproc.json` (fps ±5 %, brightness ±3 %, raw mask mean ±10 %,
resolved mask mean ±20 %).

## Debugging knobs

| Key | Effect |
|---|---|
| `dx12_bench=1` | enables the whole unattended pass (cleared by the wrapper afterwards) |
| `bench_tag` | artifact name |
| `bench_world` | save folder to open (default `FrozenAB2`) |
| `bench_warmup` / `bench_frames` | frames after the series before the fps window / frames measured |
| `bench_quit` | reserved (kept 0: the wrapper stops the client) |
| `rt_mask_arm=1` | on-demand re-arm of the steady-state series (used by `bench-26.4.ps1` in a live session) |
| `DX12_RT_GBUF_RESOLVE_GAIN` | native override of the radiance→visibility gain (shipped 1.0) |

Artifacts per pass: `bench/inproc-<tag>.json`, `bench/inproc-<tag>.png`,
`bench/inproc-<tag>-view.png`, `bench/result-<tag>.json`, and (when
`rt_denoise`/`gbuffer` are on) the `rt-shadow-mask-*.pgm` series in the
workspace root.

## Why this replaced the click harness

The first harness (Prism `JoinWorldOnLaunch` + `mc-join.ps1` menu clicks + chat
commands + `PrintWindow`) was flaky and slow: Prism's quickplay only works when
the launcher was freshly started, the world list can race the click, chat typing
needs window focus, and a background window pauses the game. `mc-join.ps1` /
`mc-send.ps1` / `mc-click.ps1` remain only as interactive fallbacks.

## Fixture

`FrozenAB2` is a copy of the user's `New World` with cheats enabled and the
daylight cycle frozen; the original save is never touched (verify with its
level.dat SHA-256 if in doubt). The player pose is whatever the save holds,
which is stable across passes.
