# Benchmarking Minecraft: Java Edition (research + what this repo now uses)

Date: 2026-12-12. Purpose: answer "is there a certified Minecraft Java benchmark we can adopt
instead of ad-hoc harness runs?" and record the resulting design.

## Short answer

There is **no official/Mojang benchmark** for Minecraft: Java Edition. What exists:

| Layer | Tool / API | What it gives us | Limits |
|---|---|---|---|
| Official capture | **F3 + L debug profiling** (`debug/profiling/<timestamp>.zip`, JFR-based) | engine/JVM/tick/render timings, reproducible format, documented by Minecraft Wiki | manual/keyboard trigger; not a scene-runner or a score |
| Official test API | **Fabric API client game tests** (`fabric-client-gametest-api-v1`, 1.21.4+) | scripted singleplayer scenarios, simulated input, **screenshot comparison with mean-squared-difference or exact mode** | needs a test entrypoint mod; not a performance score |
| Community harness | **mcenv/mch** ("highly-compatible lightweight benchmark harness for Minecraft: Java Edition") | dedicated benchmark world, repeatable run, community-maintained | third-party; not official/certified |
| Community world | GamerPotion's **FPS Stress Tester / FPS Test** map | fixed stress scene (rails/villagers/weather) used for A/B by players | map content changes per version; no mask/timing spec |
| Server profiling | **Spark** (`/spark profiler`, flame graphs, MSPT) and **Carpet** fake players | CPU/tick attribution, load generation without a player | no rendering/GPU view |
| Frame capture | **CapFrameX / PresentMon** (DXGI present-time capture), NVIDIA FrameView | frametime series, 1% low, stutter metrics for any Java client | external tool; needs capture discipline |
| General suites | Phoronix Test Suite etc. | broad system benchmarks | no Minecraft Java test; not applicable |

Verdict: the "certified benchmark" has to be **our own versioned harness spec** built on the
official capture primitives (F3+L/JFR, client game tests) plus an external frametime capture
(PresentMon/CapFrameX), with fixed scenes and deterministic gates. That is what the factory's
`bench-v2` + new scene suite now is.

Sources:
- Minecraft Wiki, Performance metrics (F3+L): https://minecraft.wiki/w/Performance_metrics
- Fabric API client gametest screenshot comparison: https://maven.fabricmc.net/docs/fabric-api-0.142.3+26.1/net/fabricmc/fabric/api/client/gametest/v1/screenshot/TestScreenshotComparisonOptions.html
- mcenv/mch benchmark harness: https://github.com/mcenv/mch
- GamerPotion FPS Stress Tester map: https://mineuniverse.net/map/gamerpotion-s-fps-stress-tester
- Spark profiler: https://www.sparkanalyzer.io/blog/spark-profiler-guide
- Carpet fake players (load testing): https://deepwiki.com/brucethemoose/Minecraft-Performance-Flags-Benchmarks/3.1-server-benchmarking

## What this repo now uses

`scripts/gfx-suite.py` runs **`bench/scenes/*.json`** through `bench-v2` and produces
`bench/gfx-suite/summary.json` + a contact sheet. A scene is self-contained and must be safe:

- fixed pose + time, frozen daylight/weather, peaceful, mob spawning off, keep-inventory,
  immediate respawn, fall damage off;
- a stone platform is filled under the pose, the area is cleared, and spawn is pinned to it;
- the client is launched with the feature profile fixed (no live toggling of RT/FG/NNR between
  rows: that froze a client once and is now avoided);
- every row records PNG capture, raw/hand/resolved shadow-mask means, fps, camera pose,
  **player health/alive**, and warnings; the suite exits non-zero if any row is unsafe or drifts.

Reference capture (shipped profile, 1280x720): `docs/images/gfx-scenes-contact-2026-12-12.png`

| scene | time | fps | mask raw/hand/res | health |
|---|---|---|---|---|
| arena-sunset | 12000 | 65.6 | 0.408 / 0.405 / 0.401 | 20, alive |
| arena-noon | 6000 | 83.5 | 0.936 / 0.942 / 0.902 | 20, alive |
| arena-look-north | 9000 | 67.6 | 0.816 / 0.821 / 0.765 | 20, alive |

Harness-safety fixes that came out of this:
- `Dx12BenchEntrypoint` now dismounts leftover vehicles before teleporting, treats the +1.62 eye
  height as expected, and warns/fails rows when the camera drifts from the requested pose or the
  player is hurt/dead.
- The harness save (`FrozenAB2` in the factory instance only, **never the user's New World**) was
  found with a saved survival player and no safe spawn; it is patched (backup taken) to creative,
  safe spawn (20, 71, -382), peaceful, and safe gamerules, including deleting the saved player so
  each launch starts clean instead of falling to death.

## Factory integration (gfx tier)

The suite is a first-class factory tier, not a side script:

```
python factory/cli.py run start --tier gfx --case CASE-<id> --json
```

Steps: `static.gfx_scenes` (scene contract) -> build native -> deploy -> `runtime.channels_start`
-> save guard -> `gfx.suite` (runs `scripts/gfx-suite.py`, DRED armed) -> `runtime.device_removed`
-> `runtime.dred.breadcrumbs` -> `gfx.safety` -> `gfx.masks` -> save guard. A case can only be
accepted from a `gfx` report whose suite/safety/masks checks pass. `static.gfx_scenes` is also part
of `check-static`, so a scene that lacks a platform/safe gamerules fails the unit tier immediately.
`bench/gfx-suite/` is ignored output; the summary/contact sheet are attached as case evidence.

## Next steps to make it a proper "certified" benchmark

1. Version the scene set + profile + build hashes in `bench/scenes/BENCHMARK-SPEC.md`; publish
   medians of >= 3 runs as the baseline for a given DLL/jar hash and GPU.
2. Add frametime capture (PresentMon/CapFrameX or an in-process long-tail sampler already partially
   present) and gate 1% low / p99 frame time in addition to fps and masks.
3. Add F3+L/JFR capture of at least one scene per suite and archive it with the run id.
4. Add screenshot comparison (Fabric client-gametest fuzzy comparison) as a regression gate for
   known-good scenes.
5. Run the suite only through the factory lane so health/pose/save guards and evidence capture are
   mandatory.
