
# HANDOFF STATE - 2026-12-10 late (round 50)

## What is shipped and green

* Redstone stack ON in the playable profile: FSR 4 Native AA (render_scale=100), Ray Regeneration
  (rt_denoise=1), Frame Generation (amd_fg=1), Radiance Caching (rt_nrc=1, nrc_gain=25).
* RR pop-in fixed (d811d7e): motion policy uses p99Px + resolution-scaled thresholds, off-box harness
  suite green, gate PASS.
* Build script auto-retries with repo-local TMP on LNK1104 (27b030c), used routinely.
* Gate PASS on the current build (0524cdf): 9/9 rows within tolerance, baseline `bench/baseline-matrix.jsonl`
  recorded for DLL 7bf3c179.
* Client left in-world, windowed Native AA 100%, save untouched (hash A09C073CE371ECA0...).

## Open items (priority order)

1. **RTGI radiance pipeline** (owner's actual request: global light sources, not a sun-cone mask).
   Scaffold landed: `rt_lighting` key (0=legacy mask default, 1=radiance mode) + Java push + JNI latch/log;
   block lights are traced with TLAS shadow rays into the NRC GI target (rtx_lights=1). Not yet done:
   * direct-lighting pass writing linear radiance for sun + sky dome + block lights,
   * denoise that radiance with FSR RR's radiance mode and compose linearly (legacy mask path as fallback),
   * feed NRC indirect from the same light list.
   The owner-reported camera-locked light streaks are architectural: the mask flips state frame-to-frame
   (penumbra 0.2% vs 15.7% alternating, rt_samples 4 and 8 identical) and then multiplies display-encoded
   colour - radiance-space denoise + linear composite is the fix, not threshold tuning.
2. **Local-light visual evidence**: implemented (n=5 traced lights, dll-diag shows `local lights: n=5 of 5`)
   but the A/B/A at dusk could not separate it from NRC training noise (noise floor |diff| 0.01460/20.22%
   vs effect 0.01123-0.01185/16%). Needs a lower-variance probe (NRC debug view isolating the light term,
   or an in-session toggle) before claiming the visual win.
3. **FG windowed rectangle**: not reproduced in 120+500 presented-buffer frames (PPM dump proves the FFX
   presented buffer is clean) nor in 180 DWM-composited screen captures during mouse-look. FI swapchain
   A/B knobs added (DX12_FG_SCALING / SC_FLAGS / BB) for the next live repro. Owner no longer reports it.
4. **RR pop-in owner sign-off**: owner said "is perfect right now no issues" at one point, then reported
   the light/streak issue - so pop-in is accepted, streaks remain open via item 1.
5. Remix phases after RTGI: material/albedo model from block textures, physical sky/atmosphere, RT
   reflections, optional NVIDIA-only remix_bridge.

## Useful env knobs for the next session

`DX12_RT_SUN_STATIC=1` (freeze cone dither), `DX12_FG_SCALING/SC_FLAGS/BB` (FI swapchain A/B),
`DX12_FG_DUMP_DIR/MAX/EVERY` (presented-frame PPM dump), `rtx_lights` (block lights),
`rt_lighting` (radiance pipeline selector, not implemented yet).
# HANDOFF STATE - 2026-12-10 (round 70)

## How to resume (fast path)

* Client is running in-world: windowed, Native AA `render_scale=100`, `amd_fg=1`, `rt_denoise=1`,
  `rt_nrc=1`, `nrc_gain=25`, `rtx_lights=0`, `rt_lighting=0`, `nrc_debug_view=0`. Save
  `A09C073CE371ECA0...` untouched.
* Deployed DLL: e580e305 (light-candidate grid wired into the per-frame NRC fill; intensity-ranked light
  selection; grid header). `main` = 95a5663.
* GATE IS PENDING on this DLL (last PASS was the previous build 7e8c5e5c). To finish:
  `.\scripts\bench-v2.ps1 -Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Tag baseline -UpdateBaseline`
  then `.\scripts\check.ps1 -SkipBuild -Tag gate -KeepClient`, then relaunch playable at render_scale=100
  with `bench-v2 -Scenarios smoke.json -KeepClient`. (~13 min; the owner has been steering long runs, so
  do it when the machine is free.)

## What is built and green

FSR 4 upscaling (render_scale presets), AMD Frame Generation, Ray Regeneration (pop-in fix d811d7e, p99
motion metric + resolution scaling), Radiance Caching at nrc_gain=25; build script TMP fallback; median gate
baseline + 15% fps tolerance; Remix feasibility plan; rt_lighting selector scaffold; rtx_lights collector ->
native buffer -> NRC GI target with TLAS shadow rays (debug view 9 probe: 11% -> 59.5% lit with intensity
ranking); FG windowed rectangle proven not in the FFX presented buffer (PPM dump) + FI swapchain A/B knobs;
strategy doc for Realms + AMD + Remix look; RTGI radiance spec; Horizon design notes; light candidate grid.

## Next code steps (in order, per goal)

1. `native/shaders/rt_lighting.hlsl` raygen: sun cone + sky dome + grid-gathered block lights -> RGBA16F
   radiance target (new RTPSO entry, layer mask parameter), legacy mask path stays default.
2. FSR RR radiance-mode denoise + linear composite in the Java shader-pack path; A/B/A with its own NRC
   noise floor; this fixes the camera-locked light/streak artifact.
3. LabPBR material model (`_n`/`_s`/emissive from existing resource packs) in the G-buffer + radiance pass.
4. Hillaire-style physical sky + clouds behind a flag; then RT reflections for water/glass.

## Non-negotiables

Real Java Edition client + Fabric, client-only (Realms = official vanilla server); no server-side changes;
no NVIDIA Remix runtime; no Rust client; no custom texture format (use LabPBR); never touch the user save;
keep scripts/check.ps1 green; re-baseline per accepted DLL; leave the client in-world.
