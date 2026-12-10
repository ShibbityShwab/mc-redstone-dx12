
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