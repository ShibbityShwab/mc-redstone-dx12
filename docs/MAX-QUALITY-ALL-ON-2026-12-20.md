# Max-quality all-on profile and tuning (2026-12-20, earlier pass)

> Superseded in part by [FLEET-WAVE-2026-12-20.md](FLEET-WAVE-2026-12-20.md): the later fleet wave
> added physical path-trace sky, the albedo-free RR contract, typed hit attributes, material upload
> ring and ping-pong preview history, and made the NRC bridge opt-in (`DX12_NRC_PATH_BRIDGE=1`;
> default now logs the experimental bridge disabled). Current rendered range at max quality is
> ~46–58 fps; see the fleet note for final evidence.

Owner request: turn everything on, go to maximum quality, and keep tuning/refining. This records the
live profile, measurements, and the defects the all-on profile exposed. The live client is left
in-world on this profile; repository defaults are intentionally unchanged (shipped defaults are an
owner gate and the benchmark baseline).

## Live profile (instance `DX12-26.4-factory`)

| Group | Setting | Live value | Reason |
|---|---|---|---|
| Resolution / upscale | `render_scale` | **100** | Native 2560×1440 world render / FSR 4 Native AA path (no 1.5× reduction). |
| | `upscale_mode` / `upscale_sharpness` | 0 / **100** | Fallback blit bilinear; sharpness maxed for fallback. |
| | `hud_native` | 1 | Native-resolution HUD. |
| Display | `hdr` / `hdr_paper_white_nits` | 1 (auto) / 203 | HDR10 automatically when Windows HDR is available; SDR otherwise. |
| Frame Generation | `amd_fg` | 1 | AMD FSR Frame Generation swapchain active. |
| | `fg_interp_gate_px` | **32** | Motion gate, 720p-equivalent px (64 px threshold at 1440p). Engages during active camera movement; still interpolates when static. |
| RT / RR | `rt_shadows`, `rt_denoise`, `rt_hand_denoise` | 1, 1, 1 | RT geometry/shadows, AMD RR 1.2.1 and hand denoiser enabled; the path-trace route uses four-signal RR. |
| | `rt_samples` | **8** | Maximum sun-cone samples. |
| | `rt_sun_angle` | 0.267° | Physical sun radius; intentionally not maxed. |
| | `rt_shadow_strength` | **100%** | Full shadow strength. |
| | `rt_hand_denoise_strength` | **100%** | Maximum hand-denoise history weight (hybrid path; motion resets active). |
| Path tracing | `rt_path_trace`, `rtx_lights` | 1, 1 | DXR path tracer owns the frame; block-light emitter list; four-signal RR. |
| | `rtx_sky`, `rtx_reflections` | 1, 1 (gated) | Flags left enabled, but both passes are hybrid-only and explicitly ignored under path trace with one-shot notices (see below). |
| NRC | `rt_nrc`, `nrc_res_div`, `nrc_train_every` | 1, **1** (full res), **1** (every frame) | Maximum NRC settings, but NRC is hybrid-only and reports effective-off under path trace (see below). |
| LOD | `lod_enabled`, `lod_distance`, `lod_quality` | 1, **1024** (unlimited), **2** (high/per-chunk) | Distant LOD on at maximum quality/unlimited distance. |
| Internal | `rt_lighting` | 0 | Legacy hybrid RTGI radiance A/B path, superseded by the path tracer; left off so it cannot conflict. |

Scenarios (under `bench/scenarios/`): `max-quality-smoke.json`, `max-quality-motion.json`,
`max-quality-motion-ablate.json` (diagnostic), plus the earlier path-trace/motion/UI probes.

Important honest status: **all user-facing toggles are enabled, but the path-trace route does not
consume NRC, display-sky replacement or the reflection probe.** Those three are real passes only
on the hybrid route. In path-trace mode they are now explicitly gated and logged rather than
silently broken. A true NRC↔path-indirect bridge and true path-trace sky/reflection integration
remain open work (F-013-A, P-022, P-023).

## Measured at 2560×1440 window / 2560×1440 render (Radeon RX 9070 XT)

| Run | Rendered fps | FG presented uplift | Notes |
|---|---|---|---|
| max-quality (old DLL, gate 48) | 68.1 | ~1.90× | `rtx_reflections` rejected every frame (1,297 times, RGBA16F mismatch). |
| max-quality3 (sky wired experiment, older DLL) | 60.1 | ~1.73× (presented ~104) | Static capture looked clean, but real upward-looking views exposed sky-mask seams; experiment reverted. |
| final static max-quality (`max-quality-final-live`, DLL `fb063f…`) | 54.4 | gate on; static interpolation active | Clean real-window screen; RR four-signal OK at 2560×1440, reflections=0/0, one-shot notices. |
| scripted motion, moderate 2°/frame + 0.08 pitch (DLL `fb063f…`) | 32.6 (13 s incl. chunk streaming) | interpolation off via gate | Real-window snapshots during motion are clean; surface-dump PNG is not reliable here (see below). |
| scripted motion, fast 4°/frame + 0.15 pitch (DLL `fb063f…`) | 63.5 | interpolation off via gate | Real-window snapshots clean; RR resets every above-threshold frame. |

Single-run rendered fps varies 54–68 at native 1440p with 8 shadow samples + full path tracing
(presenter foreground/occlusion variance, X-032). FG adds ~1.7–1.9× presented cadence when
stationary; while the camera moves fast the gate intentionally stops interpolating to protect
quality. Final live evidence:
[evidence/max-quality-live-final-20261220.webp](evidence/max-quality-live-final-20261220.webp);
real-window motion frames:
[moderate](evidence/max-quality-motion-live-moderate-20261220.webp),
[moderate-2](evidence/max-quality-motion-live-moderate2-20261220.webp),
[fast](evidence/max-quality-motion-live-fast-20261220.webp).

## What all-on tuning exposed and what was fixed

1. **`rtx_reflections` probe rejected every frame under path trace (fixed).**
   The legacy probe expects the hybrid RGBA16F scene-colour copy and was never composited on the
   path-trace route; it was one rejected JNI call per frame plus thousands of diag warnings. The
   driver now requires `!pathTraceOn` for the probe, logs one-shot
   `rtx_reflections probe ignored while rt_path_trace=1`, and leaves reflections to the four RR
   signals. Final stats show `reflections=0/0` and no rejected dispatch in the run. Tooltip is
   hybrid-only in English and Chinese.
2. **`rtx_sky` is hybrid-only; wiring it into the path-trace carrier caused seams, so it is now
   explicitly gated (not wired).** `trySkyReplace()` is a display-referred atmosphere pass with a
   heuristic cloud-preservation matte. An initial attempt to feed `skyCopy` into
   `Dx12PathTracePass.run` made static captures look richer, but real upward-looking views showed
   large sky-region seams where the heuristic stopped replacing sky near the zenith. That wiring
   was reverted for the path trace: it now keeps the clean vanilla world carrier, and the driver
   logs one-shot `rtx_sky replacement ignored while rt_path_trace=1`. Hybrid `rtx_sky=1` is
   unchanged. Tooltip says hybrid-only; true path-trace sky radiance remains P-022.
3. **NRC reports effective-off on path-traced frames (not yet bridged).**
   Driver logs once: `rt_nrc effective=off on path-traced frames: Radiance Caching is hybrid-only
   until the path-indirect bridge lands (F-013-A)`. Tooltip says the same in both languages. The
   flag stays on for the next bridge slice but NRC is not doing work on this route.
4. **Motion ghosting was Frame Generation interpolation plus insufficient RR history reset
   (fixed by gate 32 + per-frame RayRegen reset).** With gate 48 at native 1440p the threshold was
   96 px and common active-motion p99 values of 60–90 px let interpolation remain on; combined
   with RR's six-frame hard-reset cooldown (five accumulated frames at 4°/frame) the live screen
   showed ghost chunks and trails. Changes:
   - `MotionPolicyConfig::config_for_stage(RayRegen)` now uses `cooldown_frames = 1`, so RR drops
     history on every above-threshold frame (unit test extended: 7 resets over frames 7–13 while
     NRC at the same 80 px metric stays at 0 resets and cooldown 6).
   - Live gate is **32** (64 px at 1440p): moderate/fast camera motion engages it; static frames
     keep interpolation. `prepareOk` remains 100%, `interpolation=off` in gated stats.
   - Real-window CUA captures taken every 0.7 s during the scripted moderate and fast sweeps are
     clean (linked above), and the first live frame is clean.
   - **Benchmark caveat found:** the presented-swapchain PPM dump (`capturePresentFrame`) taken
     while the FFX FI swapchain is actively presenting motion can contain a stale/generated
     swapchain buffer even when the real window is clean. Mid-motion bench PNGs therefore showed
     ghosting while CUA window captures did not; ablations with `amd_fg=0` produced clean bench
     captures. Treat bench PNGs captured during active FG motion as telemetry artifacts, not
     visual verdicts; use real-window captures (or disable FG for the run) for motion imagery.
     `motionDuringCapture` scenario support and the ablation file are kept for this diagnostic.
5. **Mid-motion capture support added to the bench** (`motionDuringCapture` scenario boolean) so
   camera motion continues through the capture phase. Note the FG capture caveat above.

## Verification

- `java-mod/gradlew.bat -p java-mod test --no-daemon --offline`: BUILD SUCCESSFUL, JUnit 69 tests,
  0 failures/errors/skipped.
- Rust `redstone-ffx` lib: 115 passed, 0 failed; focused RayRegen policy test passed; native
  release rebuilt to DLL `fb063fb12d53ac05554af7ce13315aa166d1fe4b40d91d56872e5e8a3213536d`.
- Java jar rebuilt and installed; final bench run tag `max-quality-final-live` PASS criteria, static
  capture ok, 54.4 rendered fps, `dispatches=1 composites=1 denoise=1/1 reflections=0/0`.
- Final live instance config aligned to the profile above (gate 32); client left in-world.
- `rtx_sky` / `rtx_reflections` notices and NRC effective-off notice observed in the final launch
  log; zero reflection rejection lines from the final launch.

## Still open after this tuning pass

- NRC ↔ path-trace bridge (F-013-A): real training/inference from path indirect signals.
- True path-trace sky/atmosphere radiance and path-owned reflections (P-022), replacing the gated
  hybrid probes.
- RR 1.2.1 albedo-free four-signal contract and path-hit guides (R-002 / F-011-A/B).
- Material attributes/LabPBR on hits, real entity TLAS geometry (P-020–P-022).
- Fix/replace bench presentation capture for FG motion; GPU timestamps/percentiles (X-032/033).
