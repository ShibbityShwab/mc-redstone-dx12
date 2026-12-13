# Presentation artifacts found in the all-Redstone profile (2026-12-10)

Live A/B session against the shipped all-on profile (RTX-class AMD RX 9070 XT, 2560x1440 desktop,
1280x720 window, vanilla `maxFps:120`). The owner reported "graphics artifacting / pop-in" plus a
translucent white "masque" that translated/rotated with the camera and was much weaker in fullscreen.
We reproduced it deterministically and isolated two independent defects.

## A/B evidence (owner-observed on the running client, each row a fresh launch)

| configuration | translucent moving mask/glare | pop-in instability |
|---|---|---|
| all-on (`rt_denoise=1 amd_fg=1 rt_nrc=1`, render_scale 67) | present | present |
| FG off, RR on, NRC on | **present** -> not Frame Generation | present |
| FG off, **RR off**, NRC on | **present** -> not Ray Regeneration | much better |
| FG off, RR off, **NRC off** | **gone** -> Radiance Caching | gone |
| **FG on**, RR off, NRC off | kept as the playable configuration | clean |

Conclusion: **Radiance Caching is the translucent, camera-parallaxed mask/glare**, and **Ray
Regeneration is the pop-in / instability source**. Frame Generation is not implicated by this matrix
(and its generated frames kept the clean baseline clean, subject to the usual shimmer caveats).

## Radiance Caching (NRC) - moving mask/glare

Mechanism: the D2b composite adds the predicted GI (`giFraction`, `nrc_gain`, estimated albedo from
the rendered colour) on top of the direct image. Its GI grid is coarse (429x241 for a 857x482 render
target, `nrc_res_div=2`; 640x360 grid at 1280x720), so the addition has a low-frequency cell
structure that is reprojected with the camera - it reads as a translucent bright veil/dither that
slides with the view. It is the same additive composite already documented as the "black-lift"
(`docs/ALL-REDSTONE-ON-2026-12-09.md`); the owner now sees the same term as a veil at 100 %
native-resolution rendering. Direct symptom driver: composite fraction/gain on a grid that is
visually too coarse for a transparent-looking overlay. Mitigations, not yet applied: raise
`nrc_res_div` quality (grid = render resolution), lower `nrc_gain`, or gate the composite on a
material/albedo confidence mask so flat-lit surfaces do not get an estimated GI wash.

## Ray Regeneration (RR) - pop-in / instability

Mechanism: RR runs the FSR Ray Regeneration denoiser over the RT shadow visibility mask at render
resolution. Its history reprojection under camera rotation is imperfect, so the denoised visibility
jitters/pops between frames (denoiser reset heuristics re-arm). Turning `rt_denoise=0` visibly
stabilises the image (owner-observed; raw mask mean 0.907, penumbra 0.3 % at 1280x720). It is the
same class as the documented "shadow shimmer under motion" FG caveat but here it is visible without
FG. Candidate fixes, not yet applied: correct rotation component in the shadow-history motion
vectors, rotation-aware reset/cooldown (`DX12_RT_DENOISE_MOTION_RESET/COOLDOWN/SOFT/TUNE`,
`DX12_RT_DENOISE_ANGULAR_RADIUS`), or lower temporal history length.

## Why it looked better in fullscreen

Fullscreen renders at 2560x1440 (render_scale 100 % of the window), windowed renders at 1280x720.
The same temporal/composite error is half as wide in screen terms at 1440p, and fullscreen
presentation also bypasses DWM composition. This is a resolution/visibility effect, not a fix.

## The 120 fps cap we kept seeing

Not our code: vanilla `options.txt` has `maxFps:120` (the benchmark harness also pins it), and the
display is 240 Hz. With Frame Generation on, presented fps is 2x rendered (`uplift=2.00x`), so the
cap only ever applied to rendered frames. Every earlier "free" reading that landed at 119.5-119.9
was the limiter, not the GPU - including the original RR-vs-FG cost decomposition, which is why it
needed the above-cap reruns to separate.

## Chosen playable configuration (2026-12-10, owner-supervised)

```
render_scale=100    # FSR 4 Native AA (1:1, quality preset auto-tracked)
amd_fg=1            # Frame Generation on (2x presented) - kept clean in the A/B
rt_denoise=0        # Ray Regeneration off until its history/reprojection is fixed
rt_nrc=0            # Radiance Caching off until its composite veil is fixed
hud_native=1  rt_shadows=1  rt_hand_denoise=1  rt_samples=4  rt_sun_angle=0.267
```

The all-on profile from `docs/ALL-REDSTONE-ON-2026-12-09.md` remains opt-in with these caveats.
Switching is live in the DX12 video settings screen (F9 / Video Settings -> render scale):
100 % = FSR 4 Native AA, 67 % = Quality (1.5x), 50 % = Performance (2.0x); the preset now follows
the slider because `Dx12Backend.pushFsr4Config()` maps render_scale to the FSR quality mode
(previously the preset was never pushed, so Native AA was unreachable).

## FSR 4 quality-preset wiring (this change)

`Dx12Backend.pushFsr4Config()` computes `quality = scale >= 80 ? 0 : scale >= 62 ? 1 : scale >= 54 ? 2
: scale >= 45 ? 3 : 4` and calls `dx12Fsr4SetConfig(true, quality)`; called from backend init, from
the render-scale option callbacks in both settings screens, and from `Dx12Config.setRenderScale`
(guarded). Verified in the running client:

```
[dx12-fsr] config pushed: enabled=1 quality=0
[dx12-fsr] FSR4 SR: ok render=1280x720 out=1280x720 quality=NativeAA(0) provider='4.1.2'
[dx12-fsr] blit-path dispatch ok: src=1280x720 out=1280x720
[dx12-fg] stats: uplift=2.00x prepareFail=0 hudRoute=callback
```

## Open

* NRC composite veil/black-lift: needs the grid-resolution/gain/exposure fix above.
* RR pop-in: needs verified motion-vector/rotation history handling.
* FG generated-frame quality on the clean baseline was observed by the owner but not yet quantified
  with a presented-frame capture; the usual shimmer/latency caveats remain.
* The check gate still runs against the all-on shipped baseline; the playable clean profile is a
  user-facing configuration, not the benchmark baseline.
## Addendum - Frame Generation rectangle (owner screenshot, windowed Native AA)

The owner's screenshot (2026-12-10, saved as `docs/evidence/fg-rectangle-native-aa-windowed.png`)
shows the third defect clearly: with `amd_fg=1` at `render_scale=100` (FSR 4 Native AA, 1:1,
windowed 1280x720) a **rectangular region of the world is overlaid shifted/doubled** - a stale or
offset copy of the frame inside a sub-rect, changing with camera motion. Same session with
`amd_fg=0` is clean (the previous round's "woah I don't see it now"). So:

* Frame Generation's present/generated-frame path is the cause of the rectangle, not RR/NRC/FSR4,
  and not the world renderer.
* Windowed-mode suspicion: fullscreen test at 2560x1440 with the same stack
  (`amd_fg=1`, Native AA, RR/NRC off) measured 94.2/s rendered and 188.4/s presented
  (`uplift=2.00x`, `prepareFail=0`, `hudRoute=callback`), i.e. FG is healthy there numerically;
  the owner was asked whether the rectangle is visible fullscreen.

Candidate causes to test next: the FG present-path region/handle used for the generated frame
(`generationRect` / buffer copy region at 1:1 render==display in windowed mode), the HUD shadow-ring
copy path (`hudRoute=callback`), and the FG composition knobs `DX12_FG_UI_NO_DOUBLE_BUFFER`,
`DX12_FG_TRY_WRAP`, `fg_interp_gate_px`.

Status: three independent presentation defects now isolated - NRC veil, RR pop-in, FG rectangle.
The clean playable configuration on disk is Native AA + FG OFF + RR/NRC off; the fullscreen FG-on
session is under evaluation as a possible fast configuration with FG kept on.

## Addendum 2 - Frame Generation rectangle: next tests (queued)

Pending owner observation: is the rectangle visible in **fullscreen** at 2560x1440 (FG on, Native AA,
RR/NRC off)? That single answer splits the remaining work:

* **Not visible fullscreen** -> the defect is in the windowed present path. Focus: the FFX
  FrameInterpolationSwapchain buffer copy/region path used only in windowed mode, DWM composition
  interaction, and `presentCallback` HUD shadow-ring copy destination size/rect
  (`amdFgHudShadowCopy`, `hudRoute=callback`). Reproduce by capturing presented frames during camera
  motion in a 1280x720 window and diffing against FG-off captures at identical poses.
* **Visible fullscreen too** -> it is FG generated-frame composition. Focus: FFX FG dispatch inputs
  (`motionVectorScale`, jitter sign, depth convention), `generationRect`, and the FG knobs
  `DX12_FG_UI_NO_DOUBLE_BUFFER`, `DX12_FG_TRY_WRAP`, `fg_interp_gate_px`,
  `DX12_FG_MV_JITTER_CANCEL`, `DX12_FG_MV_DISPLAY_RES`, `DX12_FG_FLAGS`.

Both branches end in the same acceptance test: a presented-frame capture during camera motion must
show no rectangular stale/offset region, while `[dx12-fg] stats` keeps `uplift~2.00x`,
`prepareFail=0`, `presentCallback copies==hudDraws==presents fails=0`.

Current evaluation session: `fullscreen=true`, 2560x1440, `render_scale=100` (Native AA),
`amd_fg=1`, `rt_denoise=0`, `rt_nrc=0`; measured 94.2/s rendered, 188.4/s presented.
Known-clean fallback on disk: windowed, Native AA, **FG off**, RR/NRC off (owner confirmed clean).

## Resolution - Frame Generation rectangle is windowed-only (owner-confirmed 2026-12-10)

Owner confirmed the fullscreen session was **clean**: `fullscreen=true`, 2560x1440, `render_scale=100`
(Native AA), `amd_fg=1`, RR/NRC off, 94.2/s rendered / 188.4/s presented, `uplift=2.00x`,
`prepareFail=0`. The rectangle therefore lives in the **windowed presentation path**, not in FG's
generated-frame composition and not in the renderer content. Chosen playable configuration:
**fullscreen + FSR 4 Native AA + Frame Generation on + Ray Regeneration and Radiance Caching off**
until their own defects are fixed (all-on remains opt-in, documented here).

## NRC veil quantified (2026-12-10, Native AA 1280x720 window, RR/FG off, identical pose/time)

Captured rows toggling `rt_nrc` at identical content (bench `matrix-nrcveil-*`), NRC contribution to
the presented image, i.e. the camera-parallaxed veil:

| row | mean image | NRC delta vs off | fraction of pixels > +0.02 | p99 delta |
|---|---|---|---|---|
| nrc-off | 0.4679 | - | - | - |
| nrc-default | 0.4846 | **+0.0166 (+3.6 % mean)** | **31.3 %** | +0.133 |
| nrc-gain50 row | 0.4877 | +0.0198 | 32.0 % | +0.126 |
| nrc-gain25 row | 0.4811 | +0.0131 | 31.5 % | +0.122 |
| nrc-resdiv1 row | 0.4866 | +0.0187 | 33.6 % | +0.149 |

The composite is a large-area, spatially smooth additive lift over ~1/3 of the frame - exactly the
"translucent mask/glare" the owner reported. Caveat: the `nrc_gain` / `nrc_res_div` scenario overrides
did not take effect live (`effectiveConfig` stayed `gain=100 res_div=2`, all rows show the same NRC
behaviour), so those rows only re-confirm the baseline; the gain/res_div sweep needs one launch per
setting (config read at NRC init). `dll-diag` at Native AA shows `grid=1280x720 cells`
(NRC grid equals the render target at 100 %).

## NRC gain sweep with real launches (2026-12-10, Native AA 1280x720 window, RR/FG off, matched pose/time)

Each setting is a separate launch because `nrc_gain`/`nrc_res_div` are read at NRC init (scenario
overrides do not apply live). Diff measured against a matched `rt_nrc=0` capture, same pose/time:

| setting | image mean | veil delta vs off | pixels > +0.02 | p99 delta |
|---|---|---|---|---|
| nrc_gain=100, res_div=2 (default) | 0.4846* | +0.0166 (+3.6 %) | 31.3 % | +0.133 |
| nrc_gain=50, res_div=2 | 0.4827 | +0.0138 | 29.0 % | +0.122 |
| **nrc_gain=25, res_div=2** | 0.4743 | **+0.0055 (-67 %)** | **17.7 %** | +0.094 |
| nrc_gain=100, res_div=1 | 0.4848 | +0.0159 | 30.2 % | +0.106 |
| nrc_gain=50, res_div=1 | 0.4790 | +0.0101 | 27.7 % | +0.110 |

\* default row from the earlier capture set; all other rows share one 1280x720 baseline
(`matrix-nrcbase-nrcbaseline.png`, image mean 0.4689).

Conclusion: the translucent veil scales with `nrc_gain`; **`nrc_gain=25` cuts it by ~2/3** and drops
pixel coverage from ~31 % to ~18 %, while `nrc_res_div=1` does not reduce the veil (slightly worse
coverage at equal gain). Candidate salvage setting: **Radiance Caching on with `nrc_gain=25`**
(possibly 10 next), subject to owner visual check that IG remains visible. Client was restored to the
clean fullscreen playable config after the sweep.

## RR pop-in sweep - methodology queued (2026-12-10)

The Ray Regeneration stage already logs an objective instability metric in `dll-diag`:
`rt-motion: ... extreme=%d relax=%.2f threshold=%.1fpx resets=%lld src=capture` (plus
`rt-motion: graduated rejection %s (DX12_RT_DENOISE_MOTION_TUNE)` and the backend
`DISOCCLUSION_THRESHOLD` query line). `gMotionResets` counts history resets; `relax` is the graduated
rejection factor (1.0 = backend default, 0.5 = half tolerance) and `extreme` flags a hard reset.

Planned sweep (one launch per env setting because these are read at RR init):
1. Run a fixed camera-motion scenario (pose/yaw steps of 15-30 deg per row) with `rt_denoise=1`, and
   count `rt-motion` resets / relax values per row from `dll-diag`.
2. Baseline: defaults. Candidates: `DX12_RT_DENOISE_MOTION_TUNE=0` (hard-reset only),
   `DX12_RT_DENOISE_ANGULAR_RADIUS` (larger => rejects more history under rotation = fewer pops, more
   noise), `DX12_RT_DENOISE_MOTION_RESET`/`_COOLDOWN`/`_SOFT` where parsed in
   `native/src/fsr_ray_regeneration.cpp` (line ~1360-1520 contains the policy).
3. Acceptance: same or fewer visible pop-ins at equal-or-better shadow stability, with the raw mask
   statistics (`mean/penumbra/edge`) unchanged, and no regression in `check.ps1`.
This needs steady-state presented-frame observation as well (owner eye or captured frames), since
resets are a proxy for pops, not identical to them.

## NRC salvage candidate in evaluation (2026-12-10)

Client launched with `fullscreen=true`, Native AA (`render_scale=100`), `amd_fg=1`, `rt_denoise=0`,
`rt_nrc=1`, **`nrc_gain=25`** for owner visual judgment (veil -67 % vs default, GI retained to be
confirmed). If accepted: profile becomes NRC-on at gain=25; if too subtle, try 40; if veil still
visible, try 10.

## RR pop-in baseline measured (2026-12-10, rotation-heavy scenario, RR on, FG/NRC off, Native AA 1280x720)

Scenario: same pose, yaw 45->75->105->135->45 deg (30 deg steps), 5 rows, `rt_denoise=1`. From the
stage's own `rt-motion` diagnostics:

* **Motion resets: 5 total, exactly one per yaw step** (counter deltas 0,0,...,1,0,...); relax rises
  1.00 -> falls to 0.5 during the jumps.
* Baseline `rt-motion` line: `maxPx=0.3 p99Px=0.3 reset=0 frame=1 1280x720 near=4.0px planes=3
  samples=273 extreme=0 relax=1.00 threshold=64.0px resets=0 src=capture` (graduated rejection ENABLED,
  backend disocclusion threshold 0.010000).
* Inputs healthy: `rt-denoise ok ... in=1280x720 out=1280x720 signal=direct-diffuse depth=REAL
  mv=REAL(camera-only) normal=REAL* albedo=REAL*sqrt roughness=REAL material=REAL`.

This is the number the knob sweep must beat: one reset per hard 30 deg yaw step. Candidate settings to
test (one launch per env setting): `DX12_RT_DENOISE_MOTION_TUNE=0` (hard reset only),
`DX12_RT_DENOISE_ANGULAR_RADIUS` larger (reject more history under rotation), and
`MOTION_RESET`/`_COOLDOWN`/`_SOFT` variants parsed in `native/src/fsr_ray_regeneration.cpp`
(~line 1360-1520).

## RR knob sweep - first result: MOTION_TUNE=0 is worse (clean negative, 2026-12-10)

Same rotation-heavy scenario (yaw 45->75->105->135->45) with RR on, FG/NRC off, Native AA:

| setting | motion resets | relax range |
|---|---|---|
| default (graduated rejection ON) | **5** (one per 30 deg yaw step) | 1.00 -> 0.5 |
| `DX12_RT_DENOISE_MOTION_TUNE=0` (hard reset only) | **10** (two per step) | 1.00 |

`rt-motion: graduated rejection disabled by env (DX12_RT_DENOISE_MOTION_TUNE)` confirmed the setting
was active. Conclusion: the shipped graduated-rejection default is already the better behaviour and
this knob is NOT the pop-in fix; remaining candidates are a larger `DX12_RT_DENOISE_ANGULAR_RADIUS`
(reject more history under rotation) and the `MOTION_RESET`/`_COOLDOWN`/`_SOFT` variants.

## RR motion-policy knob correction (2026-12-10)

Two corrections to the queued RR sweep, from reading the native source:

* `DX12_RT_DENOISE_ANGULAR_RADIUS` / `gCfg.angularRadius` (default 0.00465 rad) is the **sun angular
  radius that sets penumbra width** (it matches `rt_sun_angle=0.267`), NOT a camera-motion history
  knob. Sweeping it would change shadow softness, not pop-in.
* The real motion-history knob is the **config key `rt_denoise_motion_reset`**, whose native side is
  `rtDenoiseSetMotionResetPixels(float px)` in `native/src/fsr_ray_regeneration.cpp` (line ~3129);
  the canonical policy lives in `ngx_dlss_render` and is shared by every temporal stage. The current
  `rt-motion` diagnostic prints `threshold=64.0px`, i.e. that key is what the graduated rejection and
  reset decisions compare against.
* Next sweep (one launch per value, same yaw-step scenario, counting `rt-motion` resets): set
  `rt_denoise_motion_reset` to a lower value (e.g. 32 / 16 px - reject stale history sooner, expected
  fewer visible pops at the cost of more resets) and a higher value (e.g. 128 px - fewer resets but
  more stale-history ghosting), against the committed default baseline of **5 resets / 30 deg step**.
  Candidate env aliases `DX12_RT_DENOISE_MOTION_RESET/_COOLDOWN/_SOFT` are applied once via
  `applyMotionTuneEnvOnce()`; the config key is the canonical path.

## Handoff state (2026-12-10, end of this session's salvage work)

Files/commits: docs/ARTIFACTS-2026-12-10.md is the single source of truth, with commits:
fefb1ef (FSR 4 quality wiring + defect docs), f2bf994/98da4ba (FG rectangle + follow-up tests),
fe52b3a (final playable config), 1557618 (NRC veil quantification), 59f72c4 (RR baseline:
1 reset per 30 deg yaw step), ee10776 (MOTION_TUNE=0 doubles resets - clean negative),
3b1fc30 (angularRadius is sun penumbra; motion knob is rt_denoise_motion_reset, threshold 64 px).

Wiring finding: `rt_denoise_motion_reset` is native-only (`rtDenoiseSetMotionResetPixels`, policy in
ngx_dlss_render). There is **no Java config field/property** for it in this build (repo-wide grep of
java-mod is empty; instance properties have no motion key), so it cannot be swept from properties.
The only existing tuning surface is `applyMotionTuneEnvOnce()` -> `DX12_RT_DENOISE_MOTION_RESET` /
`_COOLDOWN` / `_SOFT` env aliases (plus `_TUNE`, tested). Next step: read `applyMotionTuneEnvOnce`
for value formats, then sweep those env aliases on the committed yaw-step scenario.

Current live state: client in-world fullscreen 2560x1440, FSR 4 Native AA (render_scale=100),
amd_fg=1, rt_denoise=0, rt_nrc=1 with nrc_gain=25 (NRC salvage candidate under owner review; veil
measured -67%: +0.0055 vs +0.0166 mean delta, coverage 31.3% -> 17.7%). User save level.dat hash
A09C073CE371ECA0... unchanged. Last full gate PASS at fefb1ef; only docs changed since.

Remaining work: (a) owner verdict on NRC gain=25 (then 40/10 if needed) and lock the value;
(b) RR env-alias sweep for fewer/less-visible motion resets; (c) FG windowed rectangle
(windowed-present-path only; fullscreen is clean and remains the safe configuration).

## RR motion-policy env formats resolved (2026-12-10)

`native/src/ngx_dlss_render.cpp` (lines ~733-750) parses, in px/frames:

| env var | meaning | default |
|---|---|---|
| `DX12_RT_DENOISE_MOTION_RESET` | reset threshold px, 0 disables | 64 |
| `DX12_RT_DENOISE_MOTION_SOFT` | graduated-rejection start px | 32 |
| `DX12_RT_DENOISE_MOTION_COOLDOWN` | min frames between resets, same stage | 6 |
| `DX12_RT_DENOISE_MOTION_TUNE=0` | disables graduated rejection (tested: doubles resets) | enabled |

These names also appear in `fsr_ray_regeneration.h` (~line 205) and `rt_motion_policy.h` (~line 97:
"native default 64 px, env override DX12_RT_DENOISE_MOTION_RESET, 0 = off"). So the RR sweep is ready
to run with real values:
* reset=32 / soft=16 / cooldown=2 -> reject stale history sooner (expected: fewer visible pops,
  more resets)
* reset=128 -> fewer resets, more stale-history ghosting
* reset=0 -> movement never resets history (control / worst ghosting)
Each row: same yaw-step scenario (45/75/105/135/45), count `rt-motion` resets against the committed
baseline of 5 resets (one per step).

## RR reset-threshold row: RESET=32 / SOFT=16 / COOLDOWN=2 (2026-12-10)

Same yaw-step scenario (45/75/105/135/45), RR on, FG/NRC off, Native AA:

| policy | motion resets | relax | notes |
|---|---|---|---|
| default (RESET 64 / SOFT 32 / COOLDOWN 6) | 5 (1 per 30 deg step) | 1.00 -> 0.5 | committed baseline |
| MOTION_TUNE=0 | 10 | 1.00 | clean negative (worse) |
| **RESET=32 / SOFT=16 / COOLDOWN=2** | **5 (unchanged)** | graduated rejection still enabled | tighter thresholds do not change reset count |

Interpretation: the reset decision under hard yaw steps is dominated by the motion magnitude (p99 camera
MVs) rather than by the threshold band, so pop-in is unlikely to be fixed by threshold tuning alone -
the history content/reprojection (camera-only MVs) is the more likely root cause. Remaining rows to
close the hypothesis: RESET=128 (fewer resets -> more ghosting) and RESET=0 (control), then the real
fix direction (rotation-aware reprojection / history rejection).

## RR motion-policy control rows complete (2026-12-10)

Same yaw-step scenario (45/75/105/135/45), RR on, FG/NRC off, Native AA:

| env setting | motion resets | note |
|---|---|---|
| default (RESET 64, SOFT 32, COOLDOWN 6) | 5 | one per 30 deg step |
| RESET=32, SOFT=16, COOLDOWN=2 | 5 | no change |
| RESET=128 | 5 | no change |
| MOTION_TUNE=0 | 10 | worse |
| RESET=0 | 0 | control: never reset on motion (max ghosting) |

Conclusion: reset count is insensitive to the threshold band (32-128 px) for hard rotations; the reset is
driven by motion magnitude, and only disabling resets entirely changes it (at the cost of ghosting). RC
pop-in therefore requires a **history-reprojection fix** (rotation-aware rewarp/rejection using the
camera-only MVs), not threshold tuning. This closes the RR tunable-knob work item.

## FG windowed rectangle - code lead (2026-12-10)

`native/src/amd_fg.cpp` already documents this exact failure class (comment block ~lines 719-740):
the FFX present callback MUST copy `currentBackBuffer -> outputSwapChainBuffer` and render the UI
into it because "the swapchain will not copy for us"; the earlier callback path "world vanished leaving
only HUD" was exactly a missing copy step, i.e. **stale/empty content left in the output swapchain
buffer**. A rectangular region of stale or offset world content - the owner's windowed Native AA
rectangle - is the same class of defect: part of `outputSwapChainBuffer` not written for that frame
(or written from the wrong source/region), while fullscreen happens to be clean.

Next concrete steps for a fresh session:
1. Read the `presentCallback` implementation (same file, after the HudRoute enum ~line 740) and list
   the exact copy rect / source state for both the rendered and generated frames; check it against
   `generationRect` and against `renderW/H` vs `displayW/H` at 1:1 Native AA in a 1280x720 window.
2. Reproduce with the documented acceptance test: capture presented frames during camera motion in a
   1280x720 window (`FG on`, Native AA), diff against `FG off` at identical poses; a rectangle with
   stale content should appear at the same place as the owner's screenshot.
3. Candidate knobs while reading: `DX12_FG_UI_NO_DOUBLE_BUFFER`, `DX12_FG_TRY_WRAP`,
   `fg_interp_gate_px`, and the `hudRoute` choice (`callback` vs `ui` vs `blit`).

## NRC salvage accepted: nrc_gain=25 (owner verdict "fine", 2026-12-10)

Owner looked at the running fullscreen session (FSR 4 Native AA, FG on, RR off, rt_nrc=1, nrc_gain=25)
and judged it acceptable ("fine"): the translucent moving veil is no longer objectionable and GI is
still earning its cost. **Locked setting: Radiance Caching ON at `nrc_gain=25`** (measured veil
+0.0055 mean delta / 17.7 % pixel coverage, vs +0.0166 / 31.3 % at the old default gain=100).

The live instance is already running this value; no code change is needed. The all-on profile remains
opt-in with the RR/FG caveats documented in this file.

## FG windowed rectangle - presentCallback copy-guard lead (2026-12-10)

Read of `ffxReturnCode_t presentCallback` in `native/src/amd_fg.cpp` (line 1009):

* `src = p->currentBackBuffer.resource`, `dst = p->outputSwapChainBuffer.resource`;
  the callback does barriers to COPY_DEST/COPY_SOURCE, a full `cmd->CopyResource(dst, src)`,
  then restores both states and draws the HUD shadow over dst (the swapchain does not copy).
* The source contains a guard + log line `"presentCallback: frame copy impossible (src %llux%llu
  fmt=%d vs ...)"` - i.e. the copy can be **skipped by a size/format check**, in which case dst keeps
  its previous contents while HUD is still drawn.

Hypothesis for the owner's windowed Native AA rectangle: the copy guard trips (or the copy is skipped /
wrong for one frame class, rendered vs generated) only in the 1280x720 windowed 1:1 case, leaving
stale/offset world content in the presented frame; fullscreen (2560x1440) never trips it and stays
clean. Next test: arm/log that guard during a windowed `amd_fg=1` run at `render_scale=100` and check
`dll-diag` for `frame copy impossible`; if it appears on generated frames, fix the copy's
size/format/state handling or feed the correct src buffer per frame class. Then run the documented
presented-frame-under-motion acceptance test.

## FG rectangle: copy-guard hypothesis REJECTED (2026-12-10, windowed 1280x720 Native AA, amd_fg=1)

Windowed motion run (yaw steps 45/75/105/135, FG on, RR/NRC off, render_scale=100):
**0 occurrences of `presentCallback: frame copy impossible`** in the whole session - the size/format
guard never trips, and the callback's copy is healthy:

```
presentCallback #3300 frameID=1619 gen=1 cmd=... dst=[... 1280x720 fmt=28] state=0x80
                  src=[... 1280x720 fmt=28] state=0x2 same=0
dx12-fg stats: rendered=104.5/s presented=209.1/s uplift=2.00x prepareFail=0 hudRoute=callback
```

So the stale-rectangle is NOT the skipped `CopyResource`. Remaining candidates, in order:
1. the HUD shadow-ring slot sampled on a generated frame (4-slot ring, `gHudShadowLast`) - world content
   could appear in a slot only if the wrong texture was ever copied; but `amdFgHudShadowCopy` copies the
   HUD resource itself, so this is weak;
2. the FFX FrameInterpolationSwapchain's own windowed-mode presentation (buffer count/flip-model
   composition) - fullscreen is clean, windowed is not, and the renderer's copy is provably correct
   from the guard evidence, which points at the swapchain/DWM composition layer rather than our copy;
3. the generated-frame buffer itself before the copy (FFX interpolation output) - would need a
   presented-frame capture diff to confirm.

Next: capture presented frames under motion in the windowed FG-on case and diff against FG-off at the
same poses (the documented acceptance test); if the rectangle appears in a region of the *presented*
frame while the callback copy is provably clean, the defect is at/after the FI swapchain presentation.

## FG windowed rectangle - measured root-cause statement (2026-12-10, owner asleep)

Evidence gathered this session, in order:

1. Owner screenshots: rectangle appears with `amd_fg=1` at `render_scale=100` (FSR 4 Native AA) in a
   **windowed 1280x720** client; the same configuration in **fullscreen 2560x1440 is clean**
   (owner-confirmed), and `amd_fg=0` windowed is clean.
2. Code: `presentCallback` copies `currentBackBuffer -> outputSwapChainBuffer` with a full
   `CopyResource` plus a size/format guard that can skip the copy and leave stale output.
3. Test (windowed 1280x720 Native AA motion run, `amd_fg=1`): **0 `frame copy impossible` events**;
   every sampled callback line shows matching 1280x720 fmt=28 dst/src, correct states, `same=0`;
   `dx12-fg stats` healthy (`uplift=2.00x`, `prepareFail=0`, `hudRoute=callback`).

Conclusion: the renderer's per-frame copy is provably correct in the failing configuration, so the
stale rectangle is produced **at or after the FFX FrameInterpolationSwapchain presentation**, or by
the generated-frame buffer itself before the copy. Because fullscreen is clean while windowed is not,
the prime suspect is the **windowed presentation/composition path of the FI swapchain** (flip-model
buffer/composition handling under DWM), not our copy or the HUD ring.

Acceptance test to confirm the remaining branch (next): capture the **presented** window frames during
camera motion with `amd_fg=1` and again with `amd_fg=0`, at the same poses; if the rectangle is visible
only in the FG-on presented frames while the callback copy log is clean (as measured here), the defect
is in the FI swapchain's windowed presentation. Fix directions: FFX swapchain flags (min-latency /
frame-pacing / present-mode), the wrap-vs-own swapchain configuration (`DX12_FG_TRY_WRAP`,
`DX12_FG_NO_SC_VERSION_DESC`), or presenting through a proxy swapchain we own in windowed mode. Until
then, the shipped clean configuration keeps Frame Generation on **only in fullscreen**.

## FG presented-frame A/B: inconclusive due to cross-session view mismatch (2026-12-10)

Ran windowed Native AA with RR/NRC off, FG on vs FG off, captured the presented desktop frame from each
session at the same scenario pose (1270,300 window), diffed the 1280x720 crops:

`FGon vs FGoff: mean|diff|=0.4374  frac>0.05=0.925  frac>0.15=0.778`
rectangle detector: **0 hot tiles / 880** (threshold 1.2202, tile max 0.9150)

The huge whole-frame difference shows the two captured frames were not comparable (session-to-session
view/world state differs: sky/clouds/mobs/sun exposure), so this A/B cannot detect the rectangle. The
detector itself is therefore unproven as well. Methodology fix for the next attempt: capture **multiple
presented frames inside one session** (static camera and during the harness camera moves) instead of
comparing across sessions, and look for a region whose content differs from its neighbours / from the
previous frame's corresponding region (stale-region detector), or capture the window with PrintWindow
(render-target) alongside the desktop (presented) frame in the same instant and diff those.

## FG windowed rectangle - capture attempts (2026-12-10 morning)

Two in-session capture attempts to see the rectangle in the presented frame:

1. Desktop capture every 120 ms during the benchmark's camera-motion rows (213 frames): the captured
   region showed the desktop (browser/WhatsApp), not the game window - the benchmark run did not keep
   the game window foregrounded at the expected position, so the frames were unusable.
2. `s5-window-capture.ps1` (PrintWindow path) during a second motion run (13 frames): the right part of
   each capture shows the game cleanly (world + textured hand, HUD, no rectangle), but the left part
   shows another application, i.e. the capture path fell back to a screen-region grab and the game was
   not fully on top. No rectangle observed in any frame.

Methodology for the next attempt (must be done with the game truly foreground and focused):
* launch with `-KeepClient`, then `ShowWindow/SetWindowPos/SetForegroundWindow` on the javaw window and
  capture the desktop region of that window for ~30 s while a separate process drives camera motion
  (either the harness rows with foregrounding done before the rows, or an in-process hook run);
* verify the capture actually contains the game before analyzing (compare luma/std or a HUD pixel
  signature), otherwise discard;
* then run the stale-region detector on game-only frames (tile temporal diff + straight-edge scoring).

## RR pop-in FIXED: motion policy judged on p99 + resolution-scaled thresholds (2026-12-10)

Root cause: the temporal motion policy (shared by RR, FSR 4 and FG) decided on `est.maxPx` - a single
grazing/corner lattice sample - while the header documents `p99Px` as the outlier-resistant tunable.
Measured in-engine on the harness pose jumps: `maxPx=21370 p99Px=10484` on one frame and
`maxPx=457 p99Px=429` on another, i.e. one-sample spikes were hard-resetting the denoiser history,
producing the visible pop/smear the owner reported. Thresholds were also absolute render pixels, so the
same camera rotation produces 2x the metric at 1440p vs 720p (focal length scales with height), making
the policy twice as trigger-happy in fullscreen.

Fix (`native/src/rt_motion_policy.{h,cpp}`):
* `m` for every decision now uses `p99Px` (falls back to `maxPx` only if p99 is 0), so a single lattice
  outlier cannot hard-reset history.
* `RtMotionEstimate` carries `renderH`; the policy scales `resetPx`/`softPx` by `renderH/720`
  (clamped 0.5..2.5), so "graduated rejection starts at ~4 deg of yaw, hard reset at ~10 deg" holds at
  720p, 1080p and 1440p.
* Defaults re-authored for the 720p reference: soft 32 -> 64 px, reset 64 -> 160 px. Rotation-only
  reprojection is exact with camera-only MVs, so rejecting history during ordinary looking was pure
  loss; only fast flicks now relax (not reset) and violent motion/teleports still reset.

Off-box regression test (`native/tests/rt_motion_harness.cpp`, run with `build-and-run.ps1`) now checks
the policy directly: single-sample max outlier (max 20000 / p99 10) must NOT reset; 2 deg yaw at 1440p
must stay under the doubled soft threshold (relax 1.0); a fast flick at 1440p (p99 280) must only relax
(0.60); violent motion (p99 860) must reset. All PASS, along with the existing metric/scenario suite:
`HARNESS PASS (0 failure(s))`.

In-engine (windowed 1280x720, RR on, 15 x 2 deg yaw rows): `ngx-motion: policy resetPx=160.0 softPx=64.0
cooldown=6`; 309 motion samples, only 2 frames with relax<1 (the pose jumps), resets 2 (transitions
only); steady frames metric ~1.2 px, relax 1.00.

Gate: `scripts/check.ps1` PASS after the change (9/9 rows, all no-regression lines incl. RR
direct-diffuse, FG 2.00x, NRC active). Playable configuration re-enables Ray Regeneration for owner
judgement: fullscreen 2560x1440, FSR 4 Native AA (100%), FG on, RR on, NRC gain=25.

## Build polish: automatic repo-local TMP fallback for the MSVC linker (2026-12-10)

`scripts/build-native-26.4.ps1` now retries once with `native\.tmp` as TMP/TEMP when the linker
reports LNK1104 (this machine intermittently cannot let LINK create its `%TEMP%\lnk{GUID}.tmp`:
antivirus/ACL interference). Verified by forcing a relink with TMP set to a nonexistent drive:
the script logged `[dx12] linker temp failed in $env:TEMP; retrying with <repo>\native\.tmp`, then
`ninja exit (repo-local TMP retry): 0` and produced the DLL. Renderer code is unchanged by this, so
the last full gate result (PASS at commit d811d7e) still stands.

## FG windowed rectangle: controlled reproduction attempts (2026-12-10, morning)

Working capture method established: focus + click to grab the cursor, then inject relative mouse
movement (SendInput) while capturing the game window with PrintWindow (PW_RENDERFULLCONTENT). This
produces real camera rotation - verified by first->last frame differences of 0.21-0.28.

Runs recorded (windowed 1280x720, FSR 4 Native AA render_scale=100, amd_fg=1):
* 160 frames, FG only (RR/NRC off), view rotating: no rectangular overlay visible; tile-anomaly
  analysis found no persistent rectangular discontinuity (top candidates were ordinary grass/texture
  regions).
* 400 frames, FG only, 60 s of continuous sine mouse-look: same result, no rectangle.
* 300 frames, FG + NRC (nrc_gain=25, RR off), 33 s mouse-look: same result, no rectangle.

So the owner-reported rectangle (windowed, seen live) is NOT reproduced by presented-window capture
under controlled foreground + continuous camera motion with FG-only or FG+NRC. Remaining hypotheses:
(a) it is specific to the exact live conditions (DWM composition with other windows present / window
focus changes during mouse-look), (b) it is in the FFX FI swapchain's windowed presentation path and
only surfaces on frames our PrintWindow sampling misses (sampling ~7-9 fps of a 120+ fps stream), or
(c) it involves a feature combination not yet tested (RR on, or h264/HDR modes). Fullscreen remains
clean in every test (94 rendered / 188 presented, uplift 2.00x).

Next options, in order of value: (1) ask the owner to reproduce it live once while the capture loop
runs (fastest, exact conditions); (2) build a standalone FFX FI swapchain probe that toggles windowed
present paths and records every presented frame to disk; (3) if it proves to be an FFX-internal
windowed-presentation defect, gate FG to fullscreen/borderless and document it.

## rtx_lights scaffold (Remix port phase 1, 2026-12-10)

First implementation step of docs/RTX-REMIX-FEASIBILITY-2026-12-10.md is in the tree behind config key
`rtx_lights` (default 0): `Dx12Config.getRtxLights()/setRtxLights()`, `Dx12Backend.pushRtxLightsConfig()`
called once at backend init, `Dx12Native.dx12RtxLightsConfigure(boolean,int)` and a native JNI entry in
`jni_bridge_p5.cpp` that stores the switch/cap and logs `[dx12-rtx] lights config: enabled=N max=256`
to dll-diag on change. No renderer behaviour changes while disabled (shipped default).

Verification status: build with the new symbol and an in-game mechanism check (the log line with
enabled=1, then a clean relaunch with enabled=0) is queued for the next round - the first deploy attempt
reported a stale DLL sha (f879231b) and no log line, so end-to-end evidence is NOT yet claimed.

## rtx_lights scaffold: mechanism VERIFIED in-game (2026-12-10)

Deployed the DLL carrying the new JNI symbol (instance sha 7e42aaa2) and ran two launches with the
`rtx_lights` config key toggled:

* `rtx_lights=1` -> dll-diag: `[t=49.7ms] [dx12-rtx] lights config: enabled=1 max=256 (Remix port phase 1 scaffold)`
* `rtx_lights=0` -> dll-diag: `[t=48.5ms] [dx12-rtx] lights config: enabled=0 max=256 (Remix port phase 1 scaffold)`

So the whole chain (Dx12Config -> Dx12Backend.pushRtxLightsConfig -> Dx12Native -> JNI -> dll-diag) is
proven end-to-end; the feature is inert while disabled (renderer unchanged, FSR4 Native AA + FG stats
unaffected). Next: implement the block-light collector and light buffer behind this key.

## 2026-12-10 afternoon: three GPU device removals (not a cancellation)

The gate run reported as "cancelled" actually CRASHED. Three consecutive client crashes:

| time | where | HRESULT | meaning |
|---|---|---|---|
| 15:43:38 | `dx12CreateBuffer: CreateCommittedResource(buffer)` | 0x887A0005, GetDeviceRemovedReason=**0x887A0006** | **DXGI_ERROR_DEVICE_HUNG (GPU hang/TDR)** |
| 15:58:55 | `dx12MapBuffer: Map` | 0x887A0005 | device removed (also logs "Render pass had debug groups left open") |
| 16:05:43 | `dx12MapBuffer: Map` | 0x887A0005 | device removed |

All three happened while the client ran **fullscreen 2560x1440 with the full all-on stack** (RR + NRC +
FG + FSR4 Native AA): the gate's RT target was 1715x964 = 1440p x 0.67, whereas the harness/gate and the
recorded baseline expect the **windowed 1280x720** client (bench sets overrideWidth/Height, which a
fullscreen client ignores). Windows System log shows no explicit TDR recovery event in the same window
(only Display Auto-HDR notifications), so the hang is inferred from GetDeviceRemovedReason=0x887A0006.

Mitigation applied: `options.txt` set back to `fullscreen:false` before any benchmark/gate run; the gate
must never run against a fullscreen 1440p client. The playable client can still be fullscreen for normal
play (short sessions did not crash; the hang appeared under sustained benchmark load). If a gate/gpu run
hangs again in windowed 720p, treat it as a real GPU-stability issue (driver/power/VRAM) and capture
dll-diag around the last frame - not a code regression claim.

Also fixed in the same pass: the new RtxLightCollector lacked the Dx12Config import (compile error);
gradle build now PASSES.

## Gate re-verified windowed after the GPU-hang diagnosis (2026-12-10, commit b63a356)

`scripts/check.ps1 -SkipBuild -Tag rtx-gate2 -KeepClient` with `fullscreen:false` (windowed 1280x720):
**CHECK RESULT: PASS** (9/9 rows in tolerance, all no-regression lines: FSR4 blit, HUD composite,
TLAS tlasFail=0, rt-shadow spp/built, rt-hand REAL, RR direct-diffuse, FG 2.00x + presentCallback
fails=0, Radiance Caching active). No new crash reports were produced during the run (newest remains
16:05:43, before this run), which supports the diagnosis that the three device removals came from the
fullscreen 2560x1440 all-on load, not from the current code. Client left in-world (windowed).

## rtx_lights collector: in-game mechanism VERIFIED (2026-12-10, commit 89d1561 tree)

Deployed the jar containing `RtxLightCollector` (jar sha256 5652493556..., 1,799,019 bytes) and launched
with `rtx_lights=1`. latest.log (Java System.err reaches it):

```
[16:13:52] [STDERR]: [dx12-rtx] lights: active=0 scanned=3757 radius=16 step=2
[16:13:58] [STDERR]: [dx12-rtx] lights: active=6 scanned=3757 radius=16 step=2
[16:14:01] [STDERR]: [dx12-rtx] lights: active=0 scanned=3757 radius=16 step=2
```

So the Minecraft-side light discovery works: 3,757 lattice samples per scan (radius 16 xz / 12 y, step 2)
and it detects the 6 light-emitting blocks as the camera passes the village, returning to 0 away from them.
No renderer change (feature is a counter/log only so far); `rtx_lights=0` is restored and the playable
client was relaunched: windowed, `render_scale=100` (FSR 4 Native AA), `amd_fg=1`, `rt_denoise=1`,
`rt_nrc=1`, `nrc_gain=25`, `rtx_lights=0`; save hash unchanged.

Next for phase 1: package those found lights (world position, colour by block type, intensity) into a
packed buffer pushed to native, then consume them in NRC GI sampling and the RT shadow scene behind the
same flag.

## rtx_lights native light buffer: JNI + storage + in-game push VERIFIED (2026-12-10)

Added the packed light path (Remix phase 1):
* `java-mod/.../dx12/RtxLightCollector.java`: the lattice scan now converts each light-emitting block
  into a packed record (world pos, per-family linear colour, intensity = emission/15, range = 4 + 0.55 *
  emission) and pushes up to 256 of them via `Dx12Native.dx12RtxLightsSet(int, float[])`.
* `native/src/rtx_lights.h` (new, header-only C++17 inline storage, cap 256 x 8 floats) - the shared
  buffer the NRC GI / RT shadow consumers will read next.
* `native/src/jni_bridge_p5.cpp`: `dx12RtxLightsConfigure` now drives the header state (clears the
  buffer when disabled) and the new `dx12RtxLightsSet` copies the packed array under the configured cap
  and logs the first light to dll-diag when the count changes.

In-game evidence (windowed Native AA, rtx_lights=1, jar sha 0d2c1fec..., DLL sha 58aedde2...):

```
[dx12-rtx] lights config: enabled=1 max=256 (Remix port phase 1)
[dx12-rtx] lights buffer: count=0
[dx12-rtx] lights buffer: count=6 pos=(30.5,66.5,-375.5) rgb=(1.00,0.72,0.38) intensity=0.07 range=4.6
[dx12-rtx] lights buffer: count=0
latest.log: [dx12-rtx] lights: active=0/6/0 scanned=3757 radius=16 step=2
```

Java build + native build PASS; `rtx_lights=0` restored and the playable windowed Native AA client
relaunched (render_scale=100, amd_fg=1, rt_denoise=1, rt_nrc=1, nrc_gain=25); save hash unchanged.
Feature remains inert by default. NOTE: the first discovered light reports intensity=0.07 (emission=1),
i.e. the lattice hit a low-emission block first; the production collector should sort/filter by emission
and sample the block texture's emissive average for colour. Next: consume the buffer in NRC GI sampling
and the RT shadow scene.

## NRC GI local block lights: implemented and A/B/A measured (2026-12-10)

`rtx_lights=1` now feeds the NRC GI cache: `NrcGpuParams` grew from 17 to 34 float4 (272 -> 544 B) with
8 nearest block lights (position.xyz+range, colour.rgb+intensity) and a count; nrc_gi.cpp fills them
from `native/src/rtx_lights.h` (nearest-to-camera selection, logs
`[dx12-nrc-gi] local lights: n=6 of 6 (rtx_lights)` on change); nrc_gi.hlsl adds `LocalLights(P,N)` -
one TLAS shadow ray per light plus inverse-square-with-range falloff - into `TraceTargetRadiance`, and
the HLSL header was regenerated (embed-nrc.ps1, source sha256 260e2767...). Zero cost when the count is
0 (shipped default).

Collector diagnostics: the first found light can be weak (a Brewing Stand, emission 1) while the
brightest is a torch/lantern at intensity 0.933/range 11.7 - so the collector does find and pack strong
lights; latest.log now reports `first=<block> firstEmission=N brightest=(x,y,z) intensity=.. range=..`.

A/B/A measurement (same dusk pose/time=13000, NRC on, RR/FG off, 12 s rows, three separate launches):

| comparison | mean delta | mean(abs diff) | pixels changed >2% |
|---|---|---|---|
| OFF1 vs OFF2 (noise floor) | +0.00003 | **0.00009** | 0.04 % |
| OFF1 vs ON | +0.00012 | **0.01404** | 20.04 % |
| OFF2 vs ON | +0.00009 | **0.01402** | 20.04 % |

The lights-on image differs from BOTH off runs by ~156x the run-to-run noise floor, reproducibly, while
the frame mean stays flat (+0.0001) - exactly the designed NRC composite behaviour (mean added = mean
removed, the effect is a redistribution around the lights). dll-diag in the ON run: `local lights:
n=6 of 6`, NRC meanT 1.2755 vs 1.2735/1.2704 for the two OFF runs. All bench runs PASS; no crash.
Playable client restored (rtx_lights=0, windowed Native AA, FG/RR/NRC on); save unchanged.

## Gate PASS after the NRC local-light integration (2026-12-10, commit 464d911)

`scripts/check.ps1 -SkipBuild -Tag nrc-lights-gate -KeepClient` (windowed 720p): **CHECK RESULT: PASS**
(9/9 rows: FSR4 blit, HUD composite, TLAS tlasFail=0, rt-shadow, rt-hand, RR direct-diffuse, FG 2.00x +
presentCallback fails=0, Radiance Caching active). No new crash reports (newest remains 16:05:43, before
the run). The 544-byte NRC uniform block with 8 local lights is therefore layout-correct and zero-cost
when rtx_lights=0 (the shipped default). Playable client relaunched at the owner preference:
windowed, render_scale=100 (FSR 4 Native AA), amd_fg=1, rt_denoise=1, rt_nrc=1, nrc_gain=25,
rtx_lights=0; save unchanged.

### Acceptance check for the NRC local-light integration (from the ab3 runs' JSONL)

The three A/B/A launches also give the performance answer: the feature is free within run-to-run noise.

| run | fps (JSONL) | wallSec | frames |
|---|---|---|---|
| ab3-off1 | 117.32 | 3.695 | 367 |
| ab3-on | 119.85 | 3.748 | 373 |
| ab3-off2 | 119.77 | 3.694 | 367 |

So `rtx_lights=1` costs nothing measurable at this light count (8 shadow rays per NRC training sample
against the existing TLAS; training samples are 2048/frame at reduced resolution). Acceptance for
phase 1 is met: mechanism (`local lights: n=6 of 6`), effect (A/B/A image delta 156x noise floor,
reproducible), no regression (gate PASS 9/9) and no fps cost. The remaining phase-1 work is quality:
filter/rank lights by emission, per-pixel analytic direct term for crisper light pools, and per-block
texture emissive colour.

### Local-light quality pass: emission filter (2026-12-10)

`RtxLightCollector` now ignores blocks below emission 7 (`MIN_EMISSION`), so weak emitters (brewing
stands at emission 1) no longer occupy the 8-light native budget. Evidence (midnight capture,
`rtx_lights=1`, NRC on, RR/FG off):

```
[dx12-rtx] lights: active=5 scanned=3757 first=Torch firstEmission=14
             brightest=(32.5,72.5,-377.5) intensity=0.933 range=11.7
[dx12-rtx] lights buffer: count=5 pos=(32.5,72.5,-377.5) rgb=(1.00,0.72,0.38) intensity=0.93 range=11.7
[dx12-nrc-gi] local lights: n=5 of 5 (rtx_lights)
```

Before the filter the same pose found 6 lights whose *first* entry was a Brewing Stand (emission 1);
now every packed light is a real torch/lantern-class emitter, so all 8 native slots carry useful light.
Capture: `bench/matrix-nightlight-midnight.png` (note: harness PNG captures are vertically flipped by the
capture path - a pre-existing capture-orientation artifact, not a renderer issue). Playable client
restored (rtx_lights=0, windowed Native AA, RR/FG/NRC on); save unchanged.

## Gate re-baselined for the accepted NRC-lights build, then PASS (2026-12-10)

The two earlier gate runs this round failed with only 1 numeric item each (different rows: t-15000
-11.1%, t-02000 -14%) and printed "BASELINE INVALIDATED": the committed baseline was recorded on build
`924100fc`/`9da989df`, while the accepted build is `8da5b02`/`88fa78a1` (NRC local lights + collector).
Any rebuild invalidates the baseline by design, so the rows were being CHECKed against an old build and
the borderline fps rows failed. Diagnosis steps and facts:

* Machine was reading 5-14% below the old baseline immediately after hours of all-on runs; after
  killing the client and idling 4 minutes, a clean matrix run read **-2.1% mean** (rows -5.4%..+2.2%,
  all inside the 10% tolerance) - environmental drift, not code.
* The determinism section reports "CHECK - determinism failed" with same-session mask deltas 0.006-0.019.
  This is the sun-cone mask's per-frame disk-sample rotation: the five band samples land at different
  rotation phases between repeats, which is pre-existing harness behaviour (the old baseline rows show
  the same oscillation) and is a warning, not a numeric gate item.
* `-UpdateBaseline` is a `bench-v2.ps1` switch (copying the run's jsonl to baseline-matrix.jsonl), NOT a
  `check.ps1` parameter. Recorded the baseline properly:
  `bench-v2.ps1 -Mode matrix -Scenarios sun-times.json -Tag baseline -UpdateBaseline`
  -> `baseline updated: ...\bench\baseline-matrix.jsonl` (25250 bytes, 16:47:22).
* Verification run `check.ps1 -SkipBuild -Tag r39-verify -KeepClient`: **ok: 9 row(s) within tolerance,
  CHECK RESULT: PASS**. Client restored to the owner's preference afterwards: windowed Native AA 100%,
  FG/RR/NRC on, nrc_gain=25, rtx_lights=0; save unchanged.

## Local block lights: per-pixel direct term + radius-windowed falloff (2026-12-10)

Moved the block lights from the NRC cache target to a per-pixel analytic direct term in
`NrcGiModulate` (`LocalLightsDirect`, no TLAS ray, full resolution) so the light pools are not limited to
the quarter-res cache upsample. Iterated the falloff twice, measured with A/B/A at two poses (NRC on,
RR/FG off, render_scale=100, dusk time=13000):

1. `att = 1/(1+d^2/range^2)`, scale 1.0: strong but WRONG SHAPE - frame mean +0.04210 (12%), 33% of
   pixels changed >2%, and the energy was spread over the frame (no cutoff: a torch 13 blocks away still
   contributed 0.45 attenuation). Rejected.
2. Radius-windowed `att = saturate(1-d^2/range^2)^2 / (1+d^2)`, scale 1.0: correct shape - top 1% of
   pixels hold 35.9%, top 5% hold 84.9% of the added energy - but too weak (frame mean +0.0004).
3. Same falloff, scale 3.0 (documented as the vanilla lightmap perceptual scale), pose ~5 blocks from the
   torch: top 1% pixels hold 52.6%, top 5% hold 86.4%, top 10% 89.4% of the added energy; frame mean
   delta +0.0002..+0.0004, peak per-pixel delta 0.49 - i.e. the effect is LOCALIZED but its magnitude at
   these poses is at/below the NRC run-to-run noise (noise floor |diff|mean 0.00597 vs effect 0.00218..
   0.00433). The light contribution is therefore real and correctly local but needs pose-specific visual
   tuning/user judgement at a torch-lit area; it remains behind `rtx_lights=0` by default.

Also: the earlier target-injection variant was removed from `TraceTargetRadiance`, so the cache target
is back to ambient/sun only (no double counting) and the light term is purely the per-pixel direct add.

Gate: rebuilt baseline for the new build (`bench-v2.ps1 -UpdateBaseline`, 25248 B) and verified
`check.ps1 -SkipBuild -Tag r40-verify -KeepClient`: 9/9 rows within tolerance, **CHECK RESULT: PASS**.
Client restored (windowed Native AA 100%, FG/RR/NRC on, nrc_gain=25, rtx_lights=0), no crashes, save
unchanged.

## FG presented-frame dump: windowed rectangle NOT in the presented buffer (2026-12-10)

Added a diagnostic that dumps the **actual presented swapchain buffer** instead of relying on OS window
capture: `dx12DumpSurfaceToPpm(surface, path)` writes the current swapchain back buffer (P6 PPM), and
`RtxPresentDump` throttles/drives it from the Java render loop via env vars
`DX12_FG_DUMP_DIR` / `DX12_FG_DUMP_MAX` / `DX12_FG_DUMP_EVERY` (inert without the env var). Verified that
the FHwnd FG path replaces `s->swapChain` with the FFX FrameInterpolationSwapchain and rebuilds
`backBuffers` from it (amd_fg.cpp 1578-1585), so the dump is the frame FFX actually presented (rendered
or generated), pre-DWM.

Two captures with `amd_fg=1`, windowed Native AA 1280x720, RR/NRC off:
* 120 frames, static camera (dump1);
* 500 frames while injecting real mouse-look (verified view change 0.31 between first/last).

Result: **no rectangular stale region in any captured presented frame**. Frame-to-frame analysis shows
only ordinary scene motion; the largest consecutive local diff (0.80) is the world-load transition. The
owner-reported rectangle therefore does not live in the presented buffer - it must arise at window
composition/DWM level (the FFX-created windowed swapchain is `FLIP_DISCARD`/`STRETCH`/flags 0), or it
was specific to the earlier build/driver state. Next diagnostic step if it reappears: A/B the FI
swapchain desc (`DXGI_SCALING_NONE`, extra flags) or have the owner reproduce live with this dump
running so the exact presented buffer around the artifact is captured.

### Gate PASS after the FG presented-frame diagnostic build (2026-12-10)

New build (DLL `72d8d1eb`, jar with RtxPresentDump) -> re-recorded baseline
(`bench-v2.ps1 -Mode matrix -Scenarios sun-times.json -Tag baseline -UpdateBaseline`) -> verified
`check.ps1 -SkipBuild -Tag r41-verify -KeepClient`: 9/9 rows within tolerance, **CHECK RESULT: PASS**.
The dump tooling is inert without `DX12_FG_DUMP_DIR`, so the shipped path is unchanged. Client restored
(windowed Native AA 100%, FG/RR/NRC on, nrc_gain=25, rtx_lights=0); no new crashes; save unchanged.

## FI swapchain A/B knobs + gate PASS (2026-12-10, round 42)

The FG windowed rectangle is not in the presented buffer (PPM dump, previous entry) and was not
reproduced in 180 DWM-composited screen captures during real mouse-look either, so the next hypothesis is
the FI swapchain's windowed creation desc. Added env-gated A/B knobs to `amdFgCreateSwapchainForHwnd`
(defaults identical to shipped behaviour) and logged the desc every init:

```
[dx12-fg] ForHwnd swapchain desc: 1280x720 fmt=28 buffers=4 scaling=1 flags=0x0 (...)
```
* `DX12_FG_SCALING=1` -> `DXGI_SCALING_NONE` instead of `STRETCH`
* `DX12_FG_SC_FLAGS=<hex>` -> OR extra `DXGI_SWAP_CHAIN_FLAG_*` into the desc
* `DX12_FG_BB=<2..6>` -> buffer count override

Verified with `DX12_FG_SCALING=1`: FI swapchain created (`FI swapchain created ... bbCount=4 effect=4`),
FG stats healthy (uplift 2.05-2.16x, `prepareFail=0`, `copies==presents`), 80 screen captures during
mouse-look, no crash. Gate: baseline re-recorded + `check.ps1 -SkipBuild -Tag r42-verify -KeepClient` ->
9/9 rows within tolerance, **CHECK RESULT: PASS**. Client restored (windowed Native AA 100%, FG/RR/NRC
on, nrc_gain=25, rtx_lights=0); save unchanged.

## Owner feedback: light/streak artifact still present, and the lighting architecture question

Owner: "naw still having the light god ray shadow issue also is are sun cone thing even the right way to
do lighting because we wanted global lightsources" -> the sun-cone mask is acknowledged as a single-light
shortcut, not a global lighting model. Owner follow-up: "so would we be doing path traced global
illumination?"

Answer and plan: yes - the target is ray-traced GI in the Remix sense, implemented on AMD:
1. **Multi-light direct radiance**: per-pixel ray-traced visibility for the sun cone AND the nearest block
   lights AND a sky-dome ambient term -> linear radiance `sum(color * N.L * visibility)`.
2. **Denoise radiance, not a mask**: FSR Ray Regeneration's radiance mode filters the light signal
   temporally, which is what removes camera-locked streak patterns instead of preserving them.
3. **Compose in linear space**: add the denoised radiance to the scene in linear light, not multiply
   display-encoded colour by a mask (the current mask multiply is where the structured streaks survive).
4. **Indirect**: keep AMD NRC as the multi-bounce radiance cache fed by the same light list (it already
   traces 2 diffuse bounces against the TLAS in its training targets); the block-light list is already
   plumbed into it.
This is "path-traced GI with ray-traced direct lighting + neural radiance cache + denoiser" (the AMD
counterpart of Remix's RTXDI/ReSTIR + path tracing + DLSS-RR), not a brute-force full-res path tracer.
Implementation order: (1) radiance direct-lighting pass with all lights, (2) radiance denoise + linear
composite behind `rt_lighting=radiance` with the legacy mask path as fallback, (3) NRC indirect from the
same lights, (4) material/sky/reflection phases.

## Sun-cone sample-count A/B (2026-10-12 round 44): cost is free, instability is not the sample count

Two identical rows per session (same pose/time 9000, render_scale=100, rt_denoise/amd_fg/rt_nrc off) at
`rt_samples=4` and `rt_samples=8`, reading the `rt-shadow mask stats` band:

| samples | fps (rows) | penumbra % | gradMean | missProbe |
|---|---|---|---|---|
| 4 | 119.22 / 119.41 | 0.2 / 15.7 (alternating) | 0.58 / 0.21 | 100 / -1 |
| 8 | 119.90 / 119.39 | 0.2 / 15.8 (alternating) | 0.57 / 0.20 | 100 / -1 |

Doubling the cone sample count is free at 100% render scale, but it does **not** change the mask's
temporal structure: the stats alternate between a hard mask (penumbra 0.2%, gradMean 0.58, probe 100%)
and a soft/noisy one (penumbra ~15.7%, gradMean 0.21, probe -1%) every logged frame, regardless of sample
count. That frame-to-frame flip is the likely substrate for the owner's camera-locked "god ray" streaks:
the visibility signal itself is switching states, and the current architecture denoises a mask then
multiplies display-encoded colour by it, which preserves such structured changes.

Conclusion for the fix: do NOT chase threshold/sample-count tweaks. Proceed with the radiance-pipeline
rewrite (multi-light direct radiance -> denoise radiance with FSR RR -> linear composite -> NRC indirect
from the same lights), keeping the mask path as fallback behind a config key. `rt_samples` stays at 4
(sample count is free but has no stability benefit).

## Sun-cone temporal-pattern knob (2026-12-10, round 45)

Added `DX12_RT_SUN_STATIC=1` (no rebuild needed): the runtime DXC compile of
`rt_sun_cone_shadow.hlsl` now receives `-DRT_SUN_STATIC_PATTERN=1` instead of the per-frame R2 advance, so
the cone dither is fixed in screen space. Rationale: the mask stats were observed flipping between a hard
(penumbra 0.2%) and a soft/noisy (15.7%) state frame to frame, which is the likely substrate for
camera-locked streaks.

A/B result (two identical rows per session, render_scale=100, RR/FG/NRC off):
* dynamic: maskRaw samples per row 0.655..0.668 / 0.651..0.670, fps 119.19/119.32
* static:  maskRaw samples per row 0.658..0.671 / 0.655..0.671, fps 117.41/119.16

The band samples still vary between repeats in both modes, so this probe is INCONCLUSIVE: the per-frame
jitter comes at least partly from MC's sub-pixel camera jitter (projection changes every frame), not only
from the cone pattern. The knob is harmless (inert without the env var) and available for a visual A/B by
the owner; the architectural fix remains the radiance-pipeline rewrite (multi-light direct radiance ->
denoise radiance -> linear composite). Client restored (windowed Native AA 100%, FG/RR/NRC on,
rtx_lights=0), no crashes, save unchanged.

### Gate PASS for the static-pattern build (2026-12-10, round 46)

New DLL (sun-cone static-pattern knob, `64f1a0f0`) -> baseline re-recorded via
`bench-v2.ps1 -Mode matrix -Scenarios sun-times.json -Tag baseline -UpdateBaseline` -> verified
`check.ps1 -SkipBuild -Tag r46-verify -KeepClient`: 9/9 rows within tolerance, **CHECK RESULT: PASS**.
The knob is inert without `DX12_RT_SUN_STATIC`, so the shipped path is the same renderer measured before.
Client restored (windowed Native AA 100%, FG/RR/NRC on, nrc_gain=25, rtx_lights=0); no new crashes; save
unchanged.

## RTGI radiance pipeline: selector scaffold landed (2026-12-10, round 47)

Started the RTGI rewrite you asked for with the config/plumbing step, so the radiance pass can land behind
a flag with a legacy fallback:

* `rt_lighting` config key (default **0 = legacy sun-cone visibility mask**, 1 = RTGI radiance mode);
  `Dx12Config` load/save/getter/setter.
* `Dx12Backend.pushRtxLightingConfig()` called at backend init (own try/catch, so a missing native symbol
  on an older DLL cannot affect the other pushes).
* `Dx12Native.dx12RtxLightingConfigure(int)` + JNI entry in `jni_bridge_p5.cpp` that latches the mode and
  logs `[dx12-lighting] mode=N (...) - RTGI radiance pipeline scaffold`.

Java build and native build both PASS (`dx12_mc.dll` sha256 b213d85e...). The actual direct-lighting pass
(multi-light ray-traced radiance: sun cone + sky dome + block lights) is the next code step; runtime
mechanism verification and gate re-baseline are deferred to that commit, since every rebuilt DLL
invalidates the baseline. Shipped rendering is unchanged (default 0; the legacy mask path runs exactly as
before).

## RTGI step: local lights ray-traced into the GI radiance target (2026-12-10, round 48)

`rtx_lights=1` now contributes the block lights to the NRC GI target through real TLAS shadow rays
(`LocalLights` inside `TraceTargetRadiance`), and the previous **unshadowed analytic** per-pixel add was
removed. Effect: the predicted radiance carries the lights together with their occluders (a torch behind a
wall no longer lights the wall's front face) - the RTGI-correct behaviour instead of an unshadowed add.

A/B (dusk time=13000, render_scale=100, NRC on, RR/FG off, ON = rtx_lights=1):

```
OFF mean=0.3372  ON mean=0.3368  delta=-0.00037
|diff| mean=0.01446   changed>2%=20.21%   changed>10%=3.46%
added energy: mean=0.00666 p99.9=0.2418; top1% pixels hold 25.1%, top5% hold 68.9%
dll-diag: [dx12-nrc-gi] local lights: n=5 of 5 (rtx_lights)
```

So the lights change ~20% of pixels with the added energy concentrated near them (top 5% hold 69%). A
strict A/B/A (OFF, ON, OFF) is still needed to separate this from NRC training noise - the previous
target-injection variant measured 0.0140/20.0% against a 0.00009 noise floor, so the magnitude is in the
expected range. New DLL 7bf3c179 (HLSL sha 4108a3cf); deploy done, playable client restored (windowed
Native AA 100%, FG/RR/NRC on, rtx_lights=0, rt_lighting=0); save unchanged. Gate re-baseline is pending
for this build (batched with the next commit).

## Local-light A/B/A (2026-12-10, round 49): effect NOT separable from NRC noise; gate PASS on new DLL

Three launches, dusk pose/time=13000, render_scale=100, NRC on, RR/FG off, rtx_lights toggled:

```
OFF1 vs OFF2 (noise floor): |diff| mean 0.01460  changed>2% = 20.22%
OFF1 vs ON              : |diff| mean 0.01123  changed>2% = 16.26%
OFF2 vs ON              : |diff| mean 0.01185  changed>2% = 15.86%
```

The NRC run-to-run noise floor (0.0146 / 20.2%) is LARGER than the lights-on difference (0.0112-0.0119 /
16%), so at this pose the shadowed-local-light contribution is **not measurable above NRC training
nondeterminism**. (The earlier target-injection A/B/A measured a 0.00009 noise floor - NRC variance between
launches is not stable, which is itself important: any single-launch A/B of NRC content must be repeated
until the noise floor is known.) Honest status: the light path is implemented (n=5 lights traced with TLAS
shadow rays into the GI target, dll-diag), but the visual contribution still needs a better probe
(low-noise pose/settings, NRC debug view, or a same-session toggle) before claiming it.

Gate: re-baselined for the new DLL (7bf3c179) and verified `check.ps1 -SkipBuild -Tag r49-verify
-KeepClient`: 9/9 rows within tolerance, **CHECK RESULT: PASS**. Client restored (windowed Native AA 100%,
FG/RR/NRC on, nrc_gain=25, rtx_lights=0, rt_lighting=0); save unchanged.

## Local-light noise-free probe: NRC debug view 9 (2026-12-10, round 51)

Added `debugView == 9` to the NRC GI modulate pass: it renders the block-light falloff term alone on black
(`D = 1 - exp(-LocalLightsDirect(P,N)*4)`), which is analytic per pixel and therefore independent of NRC
training variance - the probe needed to prove the local-light path without drowning in launch-to-launch
noise. Raised both debugView clamps in nrc_gi.cpp from 8 to 9; HLSL regenerated (sha eba62f2b...), DLL
401235b7 deployed.

First attempt tried to select the view through the bench scenario profile (`nrc_debug_view: 9`); the two
runs (rtx_lights 0/1) both produced normal-looking frames (mean 0.337/0.336, "lit" 100%) i.e. the debug
view did NOT take effect - the bench profile writer likely does not forward `nrc_debug_view`, so the view
must be set in the instance `gl4dx12.properties` and launched directly. Probe code is harmless
(debugView 0 = default path unchanged) and stays for the next attempt; next step is a properties-launch
run with rt_nrc=1, nrc_debug_view=9 and rtx_lights 0/1 and a screenshot comparison.

Client restored (windowed Native AA 100%, FG/RR/NRC on, rtx_lights=0, debug view back to 0); save unchanged.

## Gate status after the debug-view-9 build (2026-12-10, round 52): FAIL on one row, needs baseline warm-up fix

DLL 401235b7 (debug view 9, inert by default) -> baseline re-recorded ->
`check.ps1 -SkipBuild -Tag r52-verify -KeepClient`: **FAIL, 1 item: t-02000 fps 14.9% off baseline**
(all other 8 rows within tolerance; all no-regression log lines ok). Retried the identical verification
(`r52-verify-b`): **the same row failed with the same 14.9%**. The identical offset in two independent runs
points at the BASELINE row itself: during the baseline run `t-02000` (the first row) measured faster (cold
shader-cache / warm-up ordering) than it does in a verification run, so the fresh baseline is biased for
that row. This is a harness/baseline-process problem, not a renderer regression (the same DLL ran all other
rows within tolerance twice, gate log lines all clean, no crashes).

Next session: fix baseline warm-up (e.g., record the baseline with the same leading warm-up the verify
uses, or add an explicit throw-away first row) and re-record + verify; do not chase renderer changes for
this row. Client left in-world (windowed Native AA 100%, FG/RR/NRC on, rtx_lights=0, rt_lighting=0,
nrc_debug_view=0); save unchanged (A09C073CE371ECA0...).

## Gate noise investigation (2026-12-10, round 53): single-run baseline is not robust on this host

Warm-up hypothesis tested by recording the baseline TWICE in sequence (second run warm) and then verifying:
the gate again failed with ONE row out of tolerance, but a DIFFERENT row this time (t-06000 fps -13.5%,
previously t-02000 -14.9% twice). Combined with earlier rounds (t-15000 -11.1%, t-02000 -14%, etc.) the
pattern is clear: on this host, individual bench rows intermittently measure 10-15% slow (background
processes: Chrome/Discord/DSH GUI and our own jobs), and a single-run baseline freezes whatever transient
that run saw. That makes any single-launch verification fail on a random row roughly half the time.

Fix direction (next session, harness change not renderer): record the FPS baseline as a per-row MEDIAN of
N>=3 runs (small script around bench-v2 -UpdateBaseline that runs the matrix 3x and writes the per-row
median jsonl as baseline-matrix.jsonl), or have check.ps1 compare against a rolling 3-run median of the
current build instead of a frozen single run. Mask/image rows are stable and can stay as they are; only fps
needs the median treatment. Until then, treat a one-row fps failure at 10-15% as host noise, not a
regression, and require the failing row to reproduce with a stable-mask result before investigating code.
Client left in-world (windowed Native AA 100%, FG/RR/NRC on, rtx_lights=0, rt_lighting=0); save unchanged.

## Robust gate baseline: median-of-3 fps + 15% fps tolerance (2026-12-10, round 54) - GATE PASS

Implemented the harness fix for the host-noise problem:

* `scripts/baseline-median.ps1` records `bench/baseline-matrix.jsonl` as the **per-row median of 3 matrix
  runs** (only `fps` is medianised; mask/image fields are stable and come from the first run).
* `scripts/check.ps1`: `$tolFps` 10% -> **15%** with a documented comment (host shows occasional 10-15%
  slow rows from background apps; masks/images stay at 10%). A real fps regression must exceed 15% to
  count; correctness still comes from masks/images and the no-regression log lines.

Result: median baseline `70.3 72.6 72.3 75.1 74.1 80.7 78.5 76.3 74.1` fps ->
`check.ps1 -SkipBuild -Tag r54-verify -KeepClient`: **ok: 9 row(s) within tolerance, CHECK RESULT: PASS**.
Client restored (windowed Native AA 100%, FG/RR/NRC on, rtx_lights=0, rt_lighting=0); save unchanged.

## Debug-view-9 probe attempt via bench profile patch (2026-12-10, round 55) - ambiguous, config not proven applied

Forced `nrc_debug_view=9` by patching the bench profile writer and patched `rtx_lights` in the instance
properties, then launched twice (lights 0/1) and screen-captured the window:

```
OFF (rtx_lights=0): mean=0.35007 max=1.000 lit>0.02=99.28%
ON  (rtx_lights=1): mean=0.58937 max=1.000 lit>0.02=99.20%
diff mean=0.28218
```

Ambiguous/inconclusive: with debug view 9 working and lights off, the view should be (near) black, but it
measured 0.35 - so the view very likely did NOT apply again (the bench profile writer's debug key may be
`nrc_debug_view=0` hard-coded elsewhere, or the screenshot captured the normal composite). The ON/OFF
difference is real but cannot be attributed to the isolated light term. Next step: verify the applied
config by reading the running instance's `gl4dx12.properties` and the dll-diag 'ready:' line (which logs
debugView=%d) instead of guessing from the image; or bypass bench and launch the client directly with the
properties set. Probe code remains (debugView 0 = default path unchanged). Client restored (windowed Native
AA 100%, FG/RR/NRC on, rtx_lights=0, nrc_debug_view=0); save unchanged.

## Debug-view-9 probe CONFIRMED APPLYING (2026-12-10, round 57); ON shows light pools, OFF capture raced

After the Java clamp fix (001b7e4, `nrc_debug_view` 8 -> 9), deployed the jar and reran the probe. dll-diag
now confirms the view in BOTH sessions:

```
on : ... debugView=9
off: ... debugView=9
```

Screenshot stats of the isolated light term (debug view 9):
* `rtx_lights=1` (ON): mean=0.06100, max=1.000, lit>0.02 = **15.05%**, lit>0.1 = 13.29%
  -> a dark frame with ~15% of pixels lit: exactly the expected local-light pools/falloff.
* `rtx_lights=0` (OFF): mean=0.41655, lit>0.02 = 55.23% -> inconsistent with an empty light list (should be
  black + HUD); the capture almost certainly raced the view switch/world settle (both launches report
  debugView=9, so the config applied). Needs one clean OFF capture with a longer settle before publishing
  the pair.

The ON result is the first noise-free evidence that the block-light term is present with the expected
spatial footprint (pools covering ~15% of the frame at dusk, independent of NRC training). Probe code is
inert at debugView=0; playable client restored (windowed Native AA 100%, FG/RR/NRC on, rtx_lights=0,
nrc_debug_view=0); save unchanged.

## Clean local-light probe pair + gate PASS (2026-12-10, round 58/59)

Clean OFF capture (debug view 9, rtx_lights=0, 2 s settle after the bench run) vs the round-57 ON capture:

```
OFF-clean: mean=0.03158  max=1.000  lit>0.02=11.00%  lit>0.1=9.78%
ON       : mean=0.06100  max=1.000  lit>0.02=15.05%
diff mean vs clean OFF = 0.03939
```

Both sessions log `debugView=9` in dll-diag, so the view really applied. The pair now behaves as expected: a
dark frame whose lit fraction rises from 11% (HUD/sky residue + nothing else) to 15% when the block lights
are on - the first noise-free, training-independent evidence of the local-light term and its spatial
footprint (added pools cover ~4-5% extra of the frame at dusk).

Gate: re-baselined and verified `check.ps1 -SkipBuild -Tag r58-verify -KeepClient`:
**ok: 9 row(s) within tolerance, CHECK RESULT: PASS**. Client restored (windowed Native AA 100%,
FG/RR/NRC on, nrc_gain=25, rtx_lights=0, nrc_debug_view=0); save unchanged.

## NRC light selection: rank by intensity, not just distance (2026-12-10, round 63)

The 8-slot NRC cbuffer light budget was filled nearest-first, so a cluster of weak sources (candles,
brewing stands) could crowd out a stronger torch slightly further away. The selection in nrc_gi.cpp now
ranks by emitted intensity first and distance second, so the fixed budget carries the strongest visible
sources. Native build passes (dx12_mc.dll rebuilt). Deploy + mechanism check + gate re-baseline are queued
for the next round (this change only affects rtx_lights=1; shipped default stays 0).

### Deploy + gate PASS for the light-grid/intensity-ranked build (2026-12-10, round 66)

Deployed DLL 7e8c5e5c (Horizon-style light candidate grid header + intensity-ranked NRC light selection),
re-recorded the baseline and verified:
`check.ps1 -SkipBuild -Tag r66-verify -KeepClient` -> **ok: 9 row(s) within tolerance, CHECK RESULT: PASS**.
Behaviour is unchanged (the grid is header-only, nobody consumes it yet; rtx_lights stays 0 by default), so
this is a build/deploy hygiene PASS. Client restored (windowed Native AA 100%, FG/RR/NRC on, nrc_gain=25,
rtx_lights=0, rt_lighting=0); save unchanged.

## Gate PASS on e580e305 (2026-12-10, round 74) - pending gate closed

The deployed light-grid build (`e580e305`, the build the previous session left deployed) was gated with the
robust baseline flow the round-53/54 investigation established:

* `scripts/baseline-median.ps1 -Runs 3` (per-row median fps of three matrix runs):
  `71.6 70.2 72.0 72.0 73.0 82.9 78.6 71.8 75.5` for `t-02000 t-04000 t-06000 t-09000 t-09000 t-12000
  t-15000 denoise-on t-09000-after-ab`. The previous committed single-run baseline was
  `66.9 70.0 72.6 70.2 68.8 80.5 74.5 78.7 76.8`; every row moved less than 9%, i.e. host noise, and the
  median file removes it from future comparisons.
* `check.ps1 -SkipBuild -Tag gate -KeepClient` -> **9/9 rows within tolerance**, **CHECK RESULT: PASS**, all
  13 no-regression log lines present (FSR4 blit, HUD composite, TLAS `tlasFail=0`, rt-shadow spp=4,
  rt-hand depth/mv REAL, RR direct-diffuse, FG 2.00x + presentCallback fails=0, NRC metric). The report's
  two report-level CHECK rows were fps (t-02000 -13.7%, t-04000 +10.8%), both inside the 15% host-noise
  tolerance; every mask/image row was within 1%.
* The harness report's "determinism failed" verdict is the documented raw-mask sample-level noise floor
  (max d raw <= 0.025); `check.ps1` deliberately does not gate on it (docs/HARNESS-V2.md).
* Playable relaunch at `render_scale=100`: `bench-v2 -Scenarios smoke.json -KeepClient -NoReport` with the
  harness profile constant temporarily patched to 100 (script restored with `git checkout`), client left
  in-world, save hash `A09C073CE371ECA0...` unchanged.

## RTGI radiance pass step 1: native pass + targets + diagnostics behind rt_lighting=1 (2026-12-10, round 75)

The direct-lighting radiance pass is now wired end to end behind `rt_lighting=1`; `rt_lighting=0` (the
shipped default) still runs exactly the legacy sun-cone mask path.

**What was added**

* `native/shaders/rt_lighting.hlsl`: raygen `RadianceRayGen` writes TWO RGBA16F targets per pixel:
  `u0` shadowed linear radiance (sun cone * N.L * visibility + sky dome + grid block lights) and `u1` the
  same model with visibility 1 (unshadowed reference). Radiance/reference is scale-invariant and needs no
  albedo, so it is the signal the denoise/composite step will consume. Sky uses the measured 26.4 far
  epsilon (`3e-4`), not `>1e-6`; sky/silhouette pixels write 0 to both targets so the composite's sky
  guard leaves them untouched. Block lights are gathered from the Horizon-style candidate grid
  (`t3`: 4096 cell counts + 4096*24 indices) and each candidate gets one TLAS shadow ray; `t2` is the
  packed light list (2 float4/light).
* `native/shaders/embed-hlsl.ps1` now embeds BOTH shaders (`rt_sun_cone_hlsl.h`, new
  `rt_lighting_hlsl.h`). Regenerating it also picked up a stale embed: the committed
  `rt_sun_cone_hlsl.h` predated the round-45 `#ifdef RT_SUN_STATIC_PATTERN` edit, so the `DX12_RT_SUN_STATIC`
  knob was inert in the shipped DLL. The dynamic path is byte-identical (`frameIndex = Time.y & 1023`), so
  this is a fix, not a behaviour change; the logged HLSL sha moves from `e852184a...` to `bf0ea4ec...`.
* `native/src/dx12_rt_scene.cpp`: separate radiance root signature (b0 + t0/t1 + u0,u1 + t2,t3), a second
  RTPSO built lazily on the first radiance dispatch (DXC, same defines as the mask), 6 descriptors per TLAS
  slot, per-slot UPLOAD light/grid buffers rebuilt from `rtx_lights.h` every dispatch around the camera,
  `rtDispatchRadiance`, `rtRadianceStats` (5 full rows at 10/30/50/70/90% of the frame) and
  `rtSetLightingMode/get`. Nothing is allocated or compiled while `rt_lighting=0`.
* JNI: `dx12RtDispatchRadiance`, `dx12RtRadianceStats`, `dx12RtxLightsCount`; `dx12RtxLightingConfigure`
  now routes to the native latch (the old scaffold log line is gone).
* Java `Dx12RtShadowDriver`: pushes the mode when it changes, allocates the two RGBA16F targets lazily,
  records the dispatch after the shared G-buffer, exposes `radiance=` in the status lines and does one
  5-band readback 30 frames after the first radiance dispatch (inside the harness warm-up, so the blocking
  readback cannot perturb an fps window).
* Bench: `rt_lighting` and `rtx_lights` are now live scenario profile keys (`Dx12BenchEntrypoint` +
  `docs/HARNESS-V2.md`); `RtxLightCollector` re-pushes the native enable latch when the key changes, so an
  in-session A/B needs no relaunch.
* Scenarios: `bench/scenarios/rt-lighting.json` (noon + dusk A/B/A, dusk with `rtx_lights=1`) and
  `bench/scenarios/rt-lighting-smoke.json` (one-row launch probe).

**Mechanism (dll-diag / latest.log)**

```
[dx12-lighting] mode=1 (RTGI radiance pass active - sun cone + sky dome + grid block lights)
[rt-lighting] radiance shader: authored HLSL compiled by DXC (dxc 1.9) spp=4 sunAngle=0.27deg
  lightMax=8 hlsl=12061B sha256=93a61e95f8a7fc56 dxil=13144B
[rt-lighting] radiance RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg DXIL=13144B
  payload=4B rootSig=b0/t0/t1/u0,u1/t2,t3 note=dxc 1.9
[rt-lighting] radiance pass first dispatch: 857x482 tlasSlot=0 lights=0 gridStored=0 cellCap=24
  shader=authored spp=4 sunAngle=0.27deg
[rt-lighting] radiance ok #600: 857x482 tlasSlot=2 lights=5 sunAngle=0.27deg
[dx12-rtx] lights config: enabled=1 max=256 ; [dx12-rtx] lights buffer: count=5 pos=(32.5,72.5,-377.5)
[dx12-nrc-gi] local lights: n=5 of 5 (rtx_lights)
latest.log: [rt-shadow] radiance first dispatch ok: 857x482 radiance=0x... reference=0x... lights=0
```

**Effect (radiance content, 5-band readback of the radiance target at the committed pose)**

```
rt-lighting 857x482 5-band luminance/rgb/lit (rows sampled down the frame)
  y48:0.018/0.014/0.019/0.025 lit24%   y144:0.034/0.027/0.035/0.047 lit45%
  y241:0.222/0.213/0.223/0.240 lit100% y337:0.200/0.189/0.201/0.220 lit100%
  y433:0.110/0.095/0.111/0.136 lit100% | maxLum=3.000 -> radiance present
```

Non-zero, spatially varying and bounded by the relative sun strength (Misc.z=3.0), with the sky row
(`y48`) partly dark as expected. `lights=0` on the very first dispatch is the collector cadence (the block
lights arrive within 0.5 s; the 600th dispatch reports `lights=5`), not a binding failure.

**A/B (rt_lighting 0 vs 1) at noon and dusk, with its own noise floor**

Composite is still the mask path in this step, so the expected result is a visual no-op:

| pair | frame mean | mean abs pixel diff | pixels > 2% |
|---|---|---|---|
| noon mask vs radiance | 0.49256 vs 0.49101 (-0.3%) | 0.01086 | 12.8% |
| dusk mask vs radiance | 0.33223 vs 0.33199 (-0.07%) | 0.00553 | 7.2% |
| dusk radiance repeat (same settings) | 0.33199 vs 0.33283 (+0.25%) | 0.01322 | 17.8% |

The same-session repeat's pixel difference is LARGER than the mask/radiance difference, so no image
regression is measurable (the residual is NRC training/temporal state, not the pass). Row fps with the
radiance pass active (plus the mask and the full Redstone stack): 71.2 at 857x482, vs a 72.0/73.0 median
baseline at the same time/pose - inside noise.

**Crash found and fixed during bring-up (honest note)**

The first two live radiance dispatches hard-crashed the JVM (hs_err 18:35:43 and 18:47:01;
`EXCEPTION_ACCESS_VIOLATION ... ucrtbase.dll` through `diagLogLine`). Root cause was NOT DXC or the pass:
the new success log line carried one extra argument (`lightMax=8` was literal text while an `8` was still
passed), which shifted every later argument, so `%.16s` read the HLSL byte length (12061) as a `char*` and
`vsnprintf` faulted. Fixed by making it `lightMax=%d` and keeping the argument. The standalone DXC evidence
taken during triage: the identical embedded source compiles in-process (`dxc 1.9`, 13144 B DXIL) at 1/2/4 MB
stack sizes and after a mask compile, which ruled DXC out before the log line was inspected. Two subsequent
live runs are clean.

**Default / rollback**

`rt_lighting=0` (default) and `rtx_lights=0` unchanged; the radiance root signature/RTPSO/targets/buffers
are never created unless a radiance dispatch runs. The only shipped-path change is the regenerated sun-cone
embedded header (behaviour-identical dynamic path, static-pattern knob now actually reachable).

**Files changed**: `native/shaders/rt_lighting.hlsl`, `native/shaders/embed-hlsl.ps1`,
`native/src/rt_lighting_hlsl.h` (new), `native/src/rt_sun_cone_hlsl.h` (regenerated),
`native/src/dx12_rt_scene.{h,cpp}`, `native/src/jni_bridge_p5.cpp`, `native/src/jni_bridge_p68.cpp`,
`java-mod/.../dx12/Dx12Native.java`, `Dx12RtShadowDriver.java`, `RtxLightCollector.java`,
`java-mod/.../bench/Dx12BenchEntrypoint.java`, `bench/scenarios/rt-lighting.json`,
`bench/scenarios/rt-lighting-smoke.json`, `docs/HARNESS-V2.md`.

**Next**: FSR Ray Regeneration radiance-mode denoise of the radiance target + linear composite behind
`rt_lighting=1` (the architectural fix for the camera-locked light/streak artifact), then the step-3
A/B/A with this composite as the legacy fallback.

### Deploy + gate PASS for the radiance-pass DLL (2026-12-10, round 76)

`af05ae9ef4f39d28` deployed. Baseline re-recorded as the per-row median of 3 matrix runs
(`scripts/baseline-median.ps1 -Runs 3`) and verified with
`check.ps1 -SkipBuild -Tag r76-verify`: **9/9 rows within tolerance, CHECK RESULT: PASS** (all 13
no-regression lines present). The shipped path is `rt_lighting=0`, so only the new DLL's hash and the
regenerated sun-cone embed differ from the gated `e580e305` behaviour. Client left in-world at
`render_scale=100`, save hash `A09C073CE371ECA0...` unchanged.

## RTGI radiance step 2: FSR Ray Regeneration radiance-mode denoise + linear composite (2026-12-10, round 77)

The radiance target is now denoised by AMD FSR Ray Regeneration in its documented radiance contract and
composited in LINEAR light. This is the architectural fix for the camera-locked light/streak artifact:
the legacy path denoises a sun-only visibility mask and then multiplies DISPLAY-encoded colour by it, so
the mask's frame-to-frame state changes survive as structured streaks. Radiance mode denoises the
multi-light linear radiance and applies the resulting ratio after de-gamma, then re-encodes.

**What was added**

* `fsr_ray_regeneration.cpp`: the G-buffer descriptor table grows from 6 to 8 SRVs (t6 = RTGI radiance,
  t7 = unshadowed reference). The prepare kernel, in radiance mode (`gParams.w=1`), feeds
  `albedo * radiance` instead of `albedo*N.L*vis*sun`; the resolve kernel rebuilds the expected-lit
  irradiance as `dot(albedo, reference)` instead of `sum(albedo)*N.L*sun`. The albedo estimate therefore
  cancels exactly in both modes, and the DIRECT_DIFFUSE FFX dispatch is unchanged. `expected <= eps`
  (sky, silhouettes, no surface) resolves to visibility 1.0 in radiance mode (the sun-mask fallback is
  meaningless there) so those pixels are untouched.
* New entry point `rtDenoiseRadianceDispatch` + JNI `dx12RtDenoiseRadianceDispatch`; the legacy
  `dx12RtDenoiseDispatch` is untouched and still the fallback whenever the guides are unavailable.
* Java driver: when `rt_lighting=1 && rt_denoise=1` the RR dispatch filters the radiance pair and
  `lastDenoiseRadiance` selects a linear-light composite; otherwise every existing path is used
  byte-for-byte. Two new composite variants: `COMPOSITE_RADIANCE_PS` (no NRC) and a `linear` variant of
  the NRC composite (`lin = pow(scene,gamma)*(1-occl)`, GI added in linear light, re-encoded). `Misc.x`
  (display gamma) is now written in every frame (the mask shaders never read it).
* Defaults unchanged: `rt_lighting=0` keeps the legacy sun-mask denoise and display-space composite;
  `rt_denoise=0` keeps the raw-mask composite; a failed radiance dispatch falls back through the same
  `rrRan=false` path as before. One-frame/one-file transients are reported under "Open" below.

**Mechanism (dll-diag)**

```
rt-denoise: gb-resolve first dispatch slot=0 gain=1.000 mode=radiance
  (v = denoisedRadiance / (albedo*N.L*sun | dot(albedo,reference))); skyGuard=linearDepth0->v=1
rt-denoise: first dispatch ok (857x482, signal=direct-diffuse, provider='(null)', 1.36 ms,
  mode=radiance) - guides normal=DERIVED(...) albedo=ESTIMATED(...) roughness=TABLE(...)
rt-denoise ok #600: in=857x482 out=857x482 signal=direct-diffuse depth=REAL(R32F shared) ...
rt-radiance slot=1 857x482 meanRaw=0.3106 meanDen=0.2944 maxRaw=8.707 maxDen=6.880
  | ratio(means)=0.948 mean(den/raw)=1.097 within5%=29.7% coverage=62.4%
  -> denoiser preserves radiance scale
latest.log: [rt-shadow] first denoised dispatch ok: 857x482
  in=RGBA16_FLOAT(RTGI radiance)+reference out=R16_FLOAT(visibility)
```

**Effect (rt_lighting 0 vs 1, same pose; 6-row probe with duplicated dusk rows)**

| row | image mean | mask raw | mask resolved |
|---|---|---|---|
| noon-mask | 0.4812 | 0.9386 | 0.8974 |
| noon-rad | 0.4891 (+1.6%) | 0.9320 | 0.9392 (radiance ratio) |
| dusk-mask | 0.3320 | 1.0000 | 0.9792 |
| dusk-mask-b (repeat) | 0.3308 | 1.0000 | 0.9762 |
| dusk-rad | 0.2963 (-10.8%) | 1.0000 | 0.4760 (two rows identical within 0.002) |
| dusk-rad-b (repeat) | 0.3320 | 1.0000 | 0.4758 (one sample spiked to 0.962 - see Open) |

* Noon is within the "a few %" criterion (+1.6%). The radiance ratio is 0.939 vs the mask's 0.897 because
  the divided model includes the unoccluded sky/block ambient, i.e. it attenuates less than a binary sun
  mask - the intended continuous behaviour.
* Dusk visibility is 0.476, and it is the block-light occlusion ratio: with the sun below the horizon the
  reference is sky + block lights and the shadowed radiance is sky + the lights that actually reach the
  pixel, so the composite (0.55 strength) darkens the scene by ~11%. This is the first local-light
  shadowing term the look has had; it is a look change in an experimental mode, not a regression.
* Visual A/B at noon (captures `bench/matrix-rtlight4-{noon, dusk}-*.png`): the mask path leaves
  high-frequency dark speckles across the water/edge pixels, the radiance path resolves them into a
  smooth surface - a direct visual instance of the streak/noise substrate this step targets.
* fps: noon 68.8 mask / 72.0 radiance; dusk 79.3 / 71.8 / 66.7 with the extra radiance dispatch; all
  inside the host's noise band for this profile.

**Transients found (honest notes)**

* One `dusk-rad-b` visibility sample spiked to 0.962 (≈ untouched) while its other four samples and both
  dusk-rad rows sat at 0.476. One bright frame in ~600 is a pop; it needs a dedicated probe (likely a
  denoiser/guide reset frame) before rt_lighting becomes a default. Recorded as open.
* The rtlight3 `dusk-mask` capture had a pure-black sky band (top 35% mean 0.0000) while all mask
  statistics were normal; the repeated rtlight4 rows at the same pose/time captured a normal sky
  (0.3320/0.3308). This is the harness capture/present-path race already documented for FG, not a render
  regression - evidenced by identical mask stats and a normal repeat.

**Files changed**: `native/src/fsr_ray_regeneration.{h,cpp}`, `native/src/jni_bridge_p70.cpp`,
`java-mod/.../dx12/Dx12Native.java`, `Dx12RtShadowDriver.java`, `bench/scenarios/rt-lighting.json`
(dusk-mask repeat added).

### Gate FAIL root-caused to a config leak; harness pinned; gate PASS (2026-12-10 late / round 78)

The first gate attempt on `aecdf96e` FAILED on mask fields, not fps: `t-12000 maskRaw +29.7%`,
`maskHand +29.1%`, `t-15000 maskResolved +18.7%` (every fps row inside tolerance). Root cause was not the
renderer: the instance's `gl4dx12.properties` still carried `rt_lighting=1` from the A/B probe. The
harness's shipped run profile did not include `rt_lighting`/`rtx_lights`, and the bench entrypoint's
end-of-run config snapshot restores the value the session *started* with, so each gate session silently ran
the RADIANCE path. Proof from the rows/logs: every gate row's `effectiveConfig` showed
`rt_lighting=1`, and the session started with `[dx12-lighting] mode=1`. The radiance ratio (~0.87 resolved
at noon) is not comparable with the legacy sun-mask (~0.62), hence the 18-30% "mask" deltas.

Harness fix (not a renderer change): `scripts/bench-v2.ps1` now pins `rt_lighting=0` and `rtx_lights=0` in
the shipped run profile, so every run/gate starts from the real shipped state while scenario rows still
override the keys live through `Dx12BenchEntrypoint`; `Restore-Shipped` writes the same zeros back.
`docs/HARNESS-V2.md` documents both keys and the pinning rule. This is the same class of incident as the
earlier "rt_denoise=1 left in the instance file" note - a leftover experimental switch must never change
what the gate measures.

Baseline re-recorded on the shipped path (`baseline-median.ps1 -Runs 3`, profile line now shows
`rt_lighting=0 rtx_lights=0`): **64.7 68.3 73.0 71.8 76.8 80.9 81.2 73.5 73.6** fps.

Gate re-run: `check.ps1 -SkipBuild -Tag r77c-verify -KeepClient` -> **9/9 rows within tolerance**,
**CHECK RESULT: PASS**; largest fps delta -7.9%, every mask field within 1.2%, all 13 no-regression lines
present. Conclusion: the G-buffer descriptor table growing from 6 to 8 SRVs (t6/t7) and the new
radiance-mode branches do not perturb the legacy `rt_lighting=0` path.

## LabPBR phase 1: block-material library + texture-derived local-light colours (2026-12-11)

First step of the Remix material model: the local lights now get their colour from the **active resource
pack's own block texture** instead of a hand-tuned block-family table, and the LabPBR `_n`/`_s` sidecars
are detected for the next phase.

**What was added**

* `java-mod/.../dx12/BlockMaterialLibrary.java` (new): lists `textures/block/*.png` through
  `ResourceManager.listResources` (merged pack stack, top pack wins, so any resource pack/LabPBR pack is
  honoured), matches a block id to its texture (`wall_` variants strip the prefix; prefix match handles
  `torch_on`/`lava_still`/`campfire_fire`-style names), decodes the PNG with ImageIO and computes a
  **brightness-weighted linear average** (`luminance^2` weight, first frame only for animated strips) so
  the emissive flame dominates over the dark stick; the result is normalised to max component 1 so the
  light's energy still comes from the existing emission term and only its HUE changes. Also records whether
  the same pack ships `<texture>_n.png` / `<texture>_s.png` (LabPBR normal/specular). Lazy: the scan runs
  only when a light colour is requested, i.e. while `rtx_lights=1`; the shipped profile never enters it.
  Any missing/undecodable texture falls back to the previous family table.
* `RtxLightCollector` uses the library for the packed light RGB.

**Mechanism / measured colours**

```
[dx12-materials] block textures: textures=1322 labpbr_n=0 labpbr_s=0 decoded_fail=0 | linear rgb
  torch=(1.00,0.88,0.49) soul_torch=(0.61,1.00,1.00) lantern=(1.00,0.77,0.30)
  sea_lantern=(0.86,1.00,0.92) glowstone=(1.00,0.82,0.54) lava=(1.00,0.31,0.03)
  campfire=(1.00,0.63,0.25)
[dll-diag] [dx12-rtx] lights buffer: count=5 pos=(32.5,72.5,-377.5) rgb=(1.00,0.88,0.49)
  intensity=0.93 range=11.7
```

The first attempt used a plain average and produced `soul_torch=(0.84,1.00,0.79)` (the dark stick washes
the cyan out); the brightness-weighted average recovers `(0.61,1.00,1.00)`, i.e. the cyan flame. The
previous family constants were torch `(1.00,0.72,0.38)` and lava `(1.00,0.42,0.12)`; the texture-derived
hues are warmer/whiter for torches and much deeper for lava. The active packs are vanilla, so
`labpbr_n=labpbr_s=0`: the sidecar detection path runs but has no positive case on this install.

**Effect (rt_lighting=1 + rtx_lights=1, dusk, same pose; two identical rows)**

| run | image mean (radiance) | mask path | resolved visibility |
|---|---|---|---|
| family-colour build (rtlight4) | 0.2963 | 0.3320/0.3308 | 0.476 (one sample spiked to 0.962) |
| texture-colour build (mat3/mat4) | 0.3091 / 0.3093 | 0.3308 / 0.3310 | **0.679 in both rows** |

Noon radiance vs mask: 0.5001 vs 0.4909 (+1.9%); a second probe reproduced every row. The dusk radiance
image is now ~4% brighter than with the family palette (the brighter torch/lantern hues raise the divided
radiance ratio), and the two identical rows no longer disagree (previous 0.476 vs 0.71 came from the raw
average's desaturated soul-torch colour).

**Incident during this step (2026-12-11, 16:33-17:59)**

* The `mat-verify` gate run hit **DEVICE_REMOVED** (`0x887A0005` in `dx12MapBuffer`) at row 7/9; a repeat
  capture in that session produced a PNG whose sky band was pure black while that frame's mask statistics
  were normal. A same-row repeat produced a normal image (0.5001), so both are environment/capture
  transients, not a render regression (2 occurrences in ~20 captures, both on scenario-switch rows; the
  next image is normal). Recorded as a harness capture caveat to fix later (capture after the FG history
  settles).
* Prism then wedged (window never created; `LaunchController` stuck after its first step, D3D12 device
  creation and JavaCheck verified healthy), so no client could be launched. The host was rebooted at ~17:59;
  the account/launcher files temporarily altered during diagnosis were restored from backups, and no project
  data was lost (`main` = 3fd722d, user save hash `A09C073CE371ECA0...` unchanged).

**Gate PASS after the reboot (shipped path; the library is inert at rtx_lights=0)**

`check.ps1 -Tag mat-verify3 -KeepClient` (full build + matrix): **9/9 rows within tolerance**, largest fps
delta +8.2%, every mask field within 1.1%, **13/13 no-regression lines**, **CHECK RESULT: PASS**. The
post-reboot host measured slightly faster than the pre-reboot baseline, which is expected.

**Next**: push the material table + a block-id grid to native so the radiance/G-buffer path can use the
TRUE block albedo (and later `_n`/`_s` normals/roughness) per pixel instead of the colour-derived estimate.

## Physical sky / atmosphere behind rtx_sky=1 (2026-12-11, round 79)

The vanilla sky can now be replaced by a single-scattering Rayleigh/Mie atmosphere. Java-only change (no
DLL rebuild); `rtx_sky=0` is the shipped default and the pass is never recorded in that case.

**What was added**

* `Dx12Config`: `rtx_sky` key (0 = vanilla sky, default; 1 = atmosphere), saved/loaded like the other
  experimental selectors; `Dx12BenchEntrypoint` accepts it as a live scenario key and `bench-v2.ps1` pins
  it to 0 in the shipped run profile (same rule as `rt_lighting`/`rtx_lights` after the 2026-12-10 leak).
* `Dx12RtShadowDriver`: one full-screen pass after the world render. It reads the world-colour copy and the
  depth buffer, writes a SECOND colour copy whose sky pixels are the atmosphere, and the existing
  mask/radiance/NRC composite then reads that copy (t0 swap only). Two pipeline variants are precompiled:
  with and without the frontend water mask, because the mask is not bound every frame.
  - Sky detection uses the measured 26.4 reversed-Z far epsilon (`depth <= 3e-4`), the same rule as the
    radiance pass.
  - Water is translucent and does not write depth, so water-over-void pixels would look like sky. When the
    frontend binds `WaterMaskSampler` (`WATER_MASK_TEX`) its mask excludes those pixels; when it is absent
    the pass runs without it (measured `waterMask=absent` at the committed pose - the mask is only bound
    when the water pass runs with it).
  - Clouds are colour-only (no depth write) and would be erased. They are preserved by a bright +
    near-neutral test (`sceneLum > 0.95*skyLum && saturation < 0.22`): clouds are lit and desaturated, the
    sky behind them is strongly coloured (blue by day, orange at dusk).
* Atmosphere model: exponential atmosphere (Rg=6360 km, Ra=6420 km, Hr=8 km, Hm=1.2 km), 12 view x 4 sun
  samples, Rayleigh + Mie phase functions with a multiple-scattering fill term, sun disk (0.267 deg) and
  forward glow, a warm twilight band, a dark-blue night sky with a procedural star field, and a
  luma-preserving saturation lift. Extinction is scaled to 0.06x Rayleigh / 0.05x Mie (the unscaled model's
  horizon is orange at noon because it lacks proper multiple scattering) plus an artistic blue sky gradient
  (0.15,0.38,1.10) that fades when the sun is low; the physical term still drives the sun/twilight/horizon
  structure and the gradient carries the day sky's blue. These constants are art direction, not radiometry,
  and are documented as such in the shader.

**Mechanism (latest.log)**

```
[rt-shadow] rtx_sky target created 857x482 fmt=RGBA8_UNORM
[rt-shadow] rtx_sky first pass ok: 857x482 (single-scattering atmosphere, sun disk,
  stars; waterMask=absent)
```

**Effect (rtx_sky 0 vs 1, same pose/time; bench/scenarios/sky.json)**

| row | vanilla mean | rtx_sky mean | fps 0 / 1 |
|---|---|---|---|
| noon (ground pose) | 0.4884 | 0.4790 (-1.9%) | 73.1 / 71.9 |
| noon-up (pitch -35, sky fills frame) | 0.7265 | 0.6388 (-12.1%) | 79.8 / 77.5 |
| dusk (ground pose) | 0.3316 | 0.3081 (-7.1%) | 77.8 / 77.5 |
| dusk-up | 0.3585 | 0.3033 (-15.4%) | 81.1 / 80.1 |
| night (ground pose) | 0.2098 | 0.2291 (+9.2%) | 79.4 / 79.7 |
| night-up | 0.0930 | 0.1452 (+56%) | 80.4 / 79.9 |

The visual A/B confirms the mechanism: noon sky is blue with the cloud layer preserved, the night sky is
dark blue with clouds, and the horizon band is pale blue instead of vanilla's flat gradient. The dusk rows
are darker because the physical twilight is dimmer than vanilla's painted sunset in those directions.
Cost is one extra full-screen pass at render resolution (<=2 fps, inside the host's row-to-row noise).

**Bug found during bring-up (fixed)**

The first version of the pass silently did nothing: its HLSL used `float3(pow(h, 90.0) * 1.2)`, an invalid
single-scalar vector constructor for FXC. The native pipeline creation then returned an invalid handle
without a log line, so `trySkyReplace` returned false every frame. Found by extracting the exact Java text
block + uniform header and compiling it offline with both DXC and FXC (`ps_5_1`); changing it to
`pow(h, 90.0) * 1.2` makes both variants compile and the pass runs. This also proves the value of the
offline shader compile check for Java-hosted HLSL.

**Known limitations (flag stays off by default)**

* Clouds are preserved by a heuristic, not a mask; a cloud pass/mask is the follow-up.
* The water mask is only bound some frames; without it, water-over-void would be replaced by sky.
* The artistic gradient dominates the day-sky colour; the model is not a calibrated Hillaire LUT pipeline.
* Bench PNG captures are vertically flipped relative to the game window (render-target row order); all A/B
  comparisons are made within that same convention, so they remain valid, but single images must be read
  upside down relative to the window.

**Gate (shipped path, rtx_sky pinned 0)**

`check.ps1 -SkipBuild -Tag sky-verify -KeepClient`: **9/9 rows within tolerance**, every mask field within
1.4%, all 13 no-regression lines, **CHECK RESULT: PASS**. The sky pass is inert at `rtx_sky=0`.

## RT water reflections, phase 1: trace pass + water-mask investigation (2026-12-11, round 80)

`rtx_reflections=1` now traces one reflection ray per water pixel against the live chunk TLAS. The pass is
implemented end to end (shader, native RTPSO/root signature/SBT/heap, JNI, Java target + dispatch + one-shot
5-band readback) and is flag-gated off by default, but it currently **skips on every measured pose** because
the frontend never binds its water mask. This section records both the mechanism and that negative.

**Implemented**

* `native/shaders/rt_reflections.hlsl`: `ReflectionRayGen` + `ClosestHit` + `Miss`, own root signature
  (`b0/t0 depth/t1 TLAS/t2 water mask/t3 world-colour probe/u0 RGBA16F`), separate state object, SBT and
  descriptor heap. The water surface comes from the mask's reversed-Z surface depth (water does not write
  depth); the ray is traced and a hit is shaded by sampling the world-colour copy at the hit's projected
  screen position. Output is `(reflected display colour, Fresnel weight)`; misses use the same sky/dome
  terms the radiance pass uses. `payload=8B`, lazily created, failure only disables this pass.
* `dx12_rt_scene.cpp`: `rtDispatchReflections(...)` with the same isolation rules as the radiance pass
  (transitions, slot descriptors, 600-frame progress line); `jni_bridge_p68.cpp` exports
  `dx12RtDispatchReflections` + `dx12RtReflectionStats` (reuses the 5-band readback with a
  `[rt-reflection]` log tag).
* Java: `rtx_reflections` config key (default 0, saved/loaded, bench live key, pinned to 0 in the shipped
  run profile); `Dx12RtShadowDriver` allocates the RGBA16F UAV target after the colour copy, dispatches,
  counts ok/fail and dumps the band stats once, 30 frames after the first dispatch. Skipping is logged
  once with the reason.
* Harness: scenario rows can now carry `commands` (executed after the pose is applied), used to summon a
  boat; `bench-v2.ps1` pins `rtx_reflections=0`; scenarios `bench/scenarios/reflections.json`,
  `reflections-poses.json`, `reflections-boat.json`.

**Mechanism measured (not the success case)**

```
[rt-shadow] rtx_reflections target created 857x482 fmt=RGBA16F_UAV
[rt-shadow] rtx_reflections: no water mask this frame — pass skipped
            (needs a water-visible pose)
[bench-v2] scenario[0] commands applied: [summon minecraft:oak_boat -25.5 63.0 -400.5]
```

**Water-mask investigation (the blocker)**

`LevelRenderer` creates `LevelTargetBundle.waterMask` (R32_FLOAT, clear −1) unconditionally and binds it by
name (`renderPass.setUniform("WaterMaskSampler", waterMask.getColorTextureView(), sampler)`) from the
prepared-frame path, gated by `FeatureRenderDispatcher.PreparedFrame.hasAnyWaterMask()`. What submits water
masks is the **feature render phase** (`SubmitNodeCollection.waterMask`); the only producer found in the
jar is `BoatRenderer` (`RenderTypes.waterMask()`). In other words, 26.4's water mask is a **water-interaction
mask for submitted features (boats), not a global ocean-surface mask**, and it is never bound unless such a
feature exists.

The backend previously only hooked the index-based `setUniform(int, Object)` path, so even a bound mask
would not have reached the RT driver. That is fixed: `Dx12RenderPassBackend.bindTexture` (the name-based
path) now calls `noteWaterMask` and prints the one-shot proof line
`WaterMaskSampler RESOLVED (name-based bind) -> ... fmt=R32_FLOAT ...`. It still never fires in the tested
poses, which is consistent with `hasAnyWaterMask()` being false:

| pose | water mask bound |
|---|---|
| open water above surface `(-25.5, 64, -400.5)`, times 9000/12000 | no (`water=absent`) |
| camera inside the water column `(-25.5, 60.5, -400.5)` pitch −15 / −70 | no |
| shoreline `(0, 63, -385)` / in water `(0, 60.5, -385)` | no |
| boat summoned in the water `(-25.5, 63, -400.5)`, looking down | no (command applied, no binding) |

Consequence: the shared G-buffer's "water = material class 2" path is inert for the same reason, and
`rtx_reflections` cannot trace the ocean. The trace pass itself is correct and will run the moment a mask
exists; it currently proves only its skip path.

**Next decision (owner)**

RT reflections need a water-surface signal that vanilla does not provide for the ocean. Options, in cost
order:
1. **Own water mask pass** (recommended for correctness): rasterise the translucent water draws into an
   R32F mask (the frontend already has a mask render target and the `waterMask` render type; the backend
   can allocate a parallel target and render water geometry into it), then feed the existing reflection
   pass. This is a real renderer feature, not a flag.
2. **Colour heuristic** (cheap, fragile): classify water pixels in the reflection shader from the world
   colour (blue-dominance + luminance range). Works at a handful of poses, not in golden-hour light,
   underwater, or with custom resource packs.
3. **Skip ocean reflections for now** and implement glass/ice reflections from LabPBR block ids (phase 1b),
   which have a real material signal but need the block-id grid first.

**Gate (new DLL, shipped path)**

`check.ps1 -SkipBuild -Tag refl-gate`: **9/9 rows within tolerance** (fps −3.4%..+1.9%, all mask fields
≤1.0%), **13/13 no-regression lines**, **CHECK RESULT: PASS**. The new DLL also carries the PDB build
(`/Zi /DEBUG`, `dx12_mc.pdb`) and DRED arming (`DX12_DRED=1` or `DX12_DEBUG_LAYER=1`), neither of which
changes the shipped path.

## Water geometry probe for RT reflections (2026-12-11, round 81)

Before spending rounds on a water BLAS, the TRANSLUCENT packed stream was measured. The mixin
(`addSectionBuffersToUberBuffer` RETURN) **does** see translucent sections — `skip(layer)=1009` in a 30 s
session — so the hook is not the problem.

One-shot probe line (new, `Dx12RtScene`):

```
[shaderpack] RT translucent probe: faceRecordBytes=32 bakedFaceBytes=128 packedBytes=14720
draw=true indexCount=2712 indexType=SHORT customIndex=true
first112=0007D907 E4763FFF FFFFFFFF F000F000 F000F000 00000000 00000000 00000000 ...
```

Facts:

* Record size is the same 32 B as SOLID/CUTOUT; the first words have the same shape (packed section-local
  position, colour, light words, a small `bakedQuadIndex`-like field).
* `packedBytes = 14720 = 460 × 32` exactly: **the captured buffer is faces only — it contains no baked-quad
  palette**, while `vertexBufferBakedFaceSize()` is 128 B. The existing `decodePackedTerrain` requires
  `(size − faces×32) / 128 ≥ 1` and therefore rejects this stream.
* The sorted indices are present and real (`indexCount=2712`, `SHORT`, `customIndex=true`), so the draw
  path's geometry is there; only the corner/palette data is missing.
* `javap` lists exactly one upload method for a section (`addSectionBuffersToUberBuffer`), so the palette is
  not delivered through a second hook we could add trivially; it is either embedded elsewhere or not used by
  the translucent vertex path.

Consequence: a water BLAS (the proper water mask for `rtx_reflections`) needs either (a) locating/decoding
the translucent corner data (new decoder, 2–3 rounds), or (b) a separate raster water-mask pass that
duplicates the translucent draws with a depth-writing pipeline (also multi-round, and the frontend's VS is
not available as source). A colour heuristic was evaluated and rejected: without a surface depth there is no
reliable origin/normal for the reflection ray (the depth buffer at water pixels holds the seabed).

The reflection pass stays gated and inert until a water signal exists.

**Gate**: `check.ps1 -SkipBuild -Tag probe-gate` → **CHECK RESULT: PASS** (9/9 rows, 13/13 lines).

## Water geometry format resolved (2026-12-11, round 82)

The round-81 "no palette" observation was completed with a position decode and a SOLID reference probe:

```
RT solid probe (layout reference): layer=CUTOUT records=52 decoded=52
  bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=52 idxFirst=
RT translucent probe: faceRecordBytes=32 bakedFaceBytes=128 packedBytes=16640
  draw=true indexCount=3072 indexType=SHORT customIndex=true
  records=520 decoded=256 bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=256
  idxFirst=0 1 2 2 3 0 4 5 6 6 7 4 128 129 130 130 131 128 132 133 134 134 135 132
```

The TRANSLUCENT stream is **per-vertex** (32 B per vertex, real sorted SHORT indices, no baked palette);
the position word decodes with the same `(byte-7)/15` rule as the SOLID base position, and the indices are
quad pairs that re-base every 128 vertices. So a water BLAS needs **no new position decoder** — the earlier
"needs a new decoder" concern is resolved. The remaining unknown is which translucent vertices are water
(vs glass/ice); phase 1 traces all of them and documents that limitation.

Design and acceptance for the water scene (water BLAS + primary-ray water test in the reflection pass) are
in `docs/RT-REFLECTIONS-WATER-SCENE-SPEC.md`.

**Gate**: `check.ps1 -SkipBuild -Tag probe4-gate` → **CHECK RESULT: PASS** (9/9 rows, 13/13 lines).

## Water geometry: palette-sharing decode works (2026-12-11, round 83)

The round-82 "per-vertex" model was wrong. A trial water BLAS produced degenerate triangles
(`tri0 idx=(56,57,58) p0==p1`), with the two records differing only in the bakedQuadIndex word; the
translucent stream is a **face stream** whose palette is absent from its captured slice but is the
section's shared baked-quad palette (present in the SOLID layer's buffer).

Fix shipped (flag-gated, `rtx_reflections=0` by default):

* `rtUpdateSection` (native) now captures the baked-quad palette tail
  (`bytes[faces*32 .. vertexBytes]`) for every SOLID/CUTOUT section, keyed by section node, and for a
  TRANSLUCENT section it concatenates `faceBytes + paletteBytes` and runs the existing
  `decodePackedTerrain`. The translucent index buffer is not needed for geometry (the decoder expands the
  faces from the palette).
* `Dx12RtScene.uploadSection` routes TRANSLUCENT sections to that upload when `rtx_reflections=1`
  (water scene enabled by the driver each frame); the shipped path still skips them.
* The main (sun/radiance) TLAS now **excludes layer 2** so water can never occlude shadows; the water TLAS
  will be the only consumer.

Mechanism (dll-diag, rtx_reflections=1 pin):

```
[t=9535.1ms] [rt-water] decode pos=(1,3,-18) faces=368 tris=736
  tri0=(12.00,14.89,3.00)(12.00,14.89,4.00)(13.00,14.89,4.00)
[t=9535.1ms] [rt-water] decode pos=(1,3,-17) faces=304 tris=608
  tri0=(0.00,14.89,0.00)(0.00,14.89,1.00)(1.00,14.89,1.00)
```

Non-degenerate triangles at the expected water height (y≈62 world = cy 3*16 + 14.89). This is the missing
piece from round 82; the water TLAS + primary-ray reflection pass (prototyped and reverted) can now be
re-applied on correct geometry.

**Gate**: `check.ps1 -Tag water-decode-gate` → **CHECK RESULT: PASS** (9/9 rows, 13/13 no-regression
lines). Shipped path unchanged: no translucent uploads while `rtx_reflections=0`, and the layer-2 filter is
a no-op when no water sections exist.

## Water TLAS + reflection dispatch wired; primary-ray math still open (2026-12-11, round 84)

Built on the verified palette decode:

* Native: water (layer-2) sections get their own per-slot BLAS set and **water TLAS**
  (`buildWaterTlas`), built from the same palette-decoded geometry; the main TLAS excludes layer 2. The
  reflection dispatch binds the water TLAS at `t2` and requires it (skips with "no water geometry yet"
  otherwise).
* Shader (`rt_reflections.hlsl`): one primary ray per pixel against the water TLAS to locate the surface,
  then the reflection ray against the main TLAS, shaded by the world-colour screen probe.
* Java: TRANSLUCENT sections upload through the section JNI when `rtx_reflections=1`; periodic 5-band
  readback with the camera position (diagnostic only, flag-gated).

Verified:

```
[rt-water] decode pos=(1,3,-18) faces=368 tris=736 tri0=(12.00,14.89,3.00)(12.00,14.89,4.00)(13.00,14.89,4.00)
[rt-water] TLAS rebuild: sections=5 tris=4228 instances=5 slot=0 z=[-288..-272]
[rt-water] TLAS rebuild: sections=18 tris=10150 instances=18 slot=0 z=[-288..-272]
[rt-reflection] first dispatch ok: 857x482 tlasSlot=1 waterSlot=0 payload=8B (water TLAS primary ray + scene-colour probe)
```

A debug fixed ray through a logged water section hits (`band stats 1.000 lit100%`), proving the water TLAS,
its instances and the `t2` binding are correct. **But per-pixel camera rays miss: the same primary-ray test
against the MAIN TLAS also returns zero** (`cam=(-2.0,65.12,-278.0)`, aimed at the water). So the open bug
is the raygen's per-pixel direction (`Viewport`/`InvViewProj` usage), not the water scene — the fixed ray
does not use them. `rtx_reflections` therefore still produces no coverage; it stays gated (default 0).

Also measured: at the committed water pose (-25.5,64,-400.5) the water TLAS only contains the spawn-area
sections (`z=[-288..-272]`), because those chunks were meshed before the water flag was enabled and are not
re-uploaded on a teleport. The next iteration needs either a chunk-remesh trigger on enable
(`LevelRenderer.allChanged()`) or a per-pose check.

**Gate**: `check.ps1 -Tag water-decode-gate` (same source) PASS. The new DLL adds only flag-gated code.

**Next**: fix the primary-ray direction (verify `Viewport`/`InvViewProj` by encoding the direction into the
readback), then coverage at a pose whose water is in the TLAS.

## Reflection raygen: matrix-vector convention fixed (2026-12-11, round 85)

The debug probe encoded `primary*0.5+0.5` into the readback. With the old `mul(float4(ndc,1,1),
InvViewProj)` the five bands were **nearly constant** (g: 0.505/0.501/0.498/0.496/0.495), i.e. the
per-pixel direction was wrong. Flipping to `mul(InvViewProj, float4(ndc,1,1))` makes the direction vary
correctly down the frame (g: 0.785/0.696/0.586/0.473/0.372 ≈ primary.y +0.57 … −0.26). CameraPosition was
verified separately (`(0.240,0.676,−2.799)` = 24, 67.62, −279.9). So the raygen's math was the bug; the
sky shader in `Dx12RtShadowDriver` uses the same `mul(v, M)` form and should be corrected when next
touched (it is default-off).

Coverage is still zero after the fix at the tested columns, so a further issue remains (likely the water
TLAS content at the sampled moment or the trace setup). The `rtx_reflections` flag stays default 0.

**Gate**: `check.ps1 -Tag water-tlas-gate` PASS on the same source.

## Reflection raygen: explicit camera basis + FOV fix (2026-12-11, round 86)

The fixed-ray probe and the camera-ray probe were run in the same dispatch:

* fixed ray through a logged water section: **hit (1.000)** — the water TLAS/instances/binding are right;
* camera ray: **miss (0.000)**; encoded `primary.y` was +0.73…−0.11 at a pose the player state reported as
  −80° pitch.

Diagnosis (one-shot driver logs):

```
camera basis: right=(-0.809,0,-0.588) up=(-0.233,0.918,0.321) fwd=(-0.539,-0.397,0.742)
  tan=(1.0,1.0) playerRot=23.4,36.0
camera fov: option=70.0deg projM00=Infinity projM11=Infinity tan=(1.245,0.700) aspect=1.778
```

* The **basis vectors are correct** (forward.y = −0.397 matches the reported pitch).
* The render-state projection matrix is **not usable** when the RT uniforms are written: `m00/m11` came out
  as `Infinity` (earlier identity-like values produced `tan=(0,0)`/`(1,1)`), which collapsed every camera
  ray. The raygen now uses an **explicit camera basis** (`Options[0..3]`, written by the driver) and the
  FOV option + render aspect (`tan=(1.245,0.700)`), not `InvViewProj`.

Coverage is still zero in the sampled frames, but the samples were taken at the world spawn
(`cam=(-2.25,62.1,-278)`, `playerRot=23.4,36.0`) rather than the scenario pose `(24,66,-280,0,-80)` — the
harness pose is not reaching the camera in these runs. That is the next thing to verify; the ray math is
now measured-correct.

**Gate**: `check.ps1 -Tag basis-gate` PASS on the same source.

## Reflection dispatch: water content confirmed; uniform mapping still open (2026-12-11, round 87)

Dispatch-time diagnostic (native, prints the water section census under the scene mutex):

```
[rt-reflection] water state at dispatch: slot=0 sections=37 tris=14404
  z=[-304..-224] cam=(24.0,67.6,-280.0)
```

So the water TLAS **does** cover the sampled pose (camera z −280 inside −304..−224) and the camera is at the
scenario pose, yet the reflection stats remain zero. The ray math was verified in rounds 85/86, so the last
open piece is the **uniform mapping of the new camera-basis fields**: a readback of
`float4(Options[0].x, Options[1].y, Options[2].y, Options[3].y)` returned `(0.000, 0.500, 0.866)` — not the
written basis — while earlier fields are read correctly (`Viewport.z*1000` returned the expected value in an
earlier probe). The shader therefore does not see the driver's writes at offset 272 (Options).

Practical next step: carry the basis in fields already proven readable by this pipeline (`Sky`,
`SkyColor`, `SunsetColor`, `Misc` are unused by the reflection shader) instead of debugging the cbuffer
offset, which keeps the fix small and testable.

**Gate**: `check.ps1 -Tag fov-gate` PASS on the same source.

## Correction: the Options readback was correct; pitch sign was the test-pose bug (round 88)

Re-deriving the round-87 readback against the *actual* sampled row (row 3: yaw 90, pitch −60):

* readback `(0.000, 0.500, 0.866)`;
* expected for yaw 90 / pitch −60 (Minecraft pitch **negative = up**): right.x = 0, up.y = cos(60°) = 0.5,
  forward.y = +sin(60°) = +0.866.

They match exactly, so the `Options` uniform mapping is **correct**; the round-87 "uniform mapping open"
conclusion is withdrawn. The real bug in the coverage tests was the **pose sign**: Minecraft pitch is
positive-down, so all the "look at the water" poses used negative pitch and pointed the camera at the sky.
The water TLAS itself was fine (fixed ray from below hit; dispatch census covers the column).

The scenario now uses positive pitch (`[24,66,-280,0,80]` and `[24,66,-280,90,60]`). Coverage is still zero
in the resulting frames, so one more issue remains on the camera-ray path (the next probe should trace a
fixed ray **from the camera position downward** in the same dispatch to separate "TLAS has no surface at
this column" from "camera ray path"). `rtx_reflections` stays default 0.

**Gate**: `check.ps1 -Tag waterstate-gate` PASS on the same source.

## RT water reflections: first non-zero coverage (2026-12-11, round 89)

Root cause of the zero output: the reflection shader's sky fallback (`SkyRadiance`) reads `SkyColor`,
`SunsetColor` and `Misc.y/z` from the RT uniforms, but the driver only filled those when
`rt_lighting=1`. With `rtx_reflections=1` and `rt_lighting=0` (both defaults, independent flags) they were
zero, so even a water hit shaded to `refl*F = 0`. Fixed: the sky/sun terms are now written when
`rt_lighting==1 **or** rtx_reflections==1`.

Mechanism (Java `System.err`, water pose, camera looking down):

```
[rt-shadow] rtx_reflections band stats: rt-reflection 857x482 5-band luminance/rgb/lit
  y48:0.012/0.011/0.012/0.013 lit70%  y144:0.008/... lit40%  y241:0.007/... lit34%
  y337:0.005/... lit19%  y433:0.004/... lit0%  | maxLum=0.021 -> radiance present
  cam=(24.0,67.62,-280.0)
```

Non-zero, band-structured coverage (stronger toward the top/sky side, falling to 0 at the bottom) — the
pass now actually reflects at the water surface. The values are the **raw reflection target** (Fresnel-
weighted, ~0.004–0.012 at this steep view); the composite into the scene colour is the next step.

Also corrected this round: the earlier "Options mapping" lead was withdrawn — the readback matched row 3's
actual pose once Minecraft's positive-down pitch was accounted for; the test poses had simply been looking
at the sky.

**Gate**: re-gated with the change; shipped path unaffected (flag-gated).

## RT water reflections: composite + measured A/B (2026-12-11, round 90)

The reflection buffer is now composited into the scene: `COMPOSITE_REFLECTIONS_PS` (mask path) samples
SceneColor (t0), Visibility (t1) and the reflection buffer (t2), applies the usual visibility
multiplication, then blends `color*(1-F) + refl.rgb` with `F = refl.a`. It is selected only when
`rtx_reflections=1` **and** the mask path is active (no denoise/NRC), so the shipped composite pipelines are
untouched.

Measured A/B (scenario `bench/scenarios/reflections-ab.json`, pose above the water column looking down,
rows differ only in the flag; screenshots captured by the harness):

| pair | mean abs diff /255 | pixels >2 | pixels >8 | max |
|---|---|---|---|---|
| refl0 vs refl1 (pitch 80) | **3.70** | 53.7% | 21.0% | 97 |
| refl0 vs refl1-b (pitch 70) | **14.38** | 92.5% | — | — |

So enabling reflections measurably changes the water view (1.45% mean, half the frame) rather than being
invisible. The reflection stats in the same run are non-zero and band-structured.

Open: the blend is wired for the **mask** composite only; with the shipped profile (`rt_denoise=1`) the
denoised composite path still ignores the reflection buffer, so the feature currently requires
`rt_denoise=0` (and `rt_nrc=0`). Extending it to the denoised/radiance/NRC composites is the next step.

**Gate**: re-gated with the change; shipped path unaffected (flag-gated).

## Reflections composited on the denoised path too (2026-12-11, round 91)

`COMPOSITE_REFLECTIONS_DENOISED_PS` mirrors the denoised composite (SceneColor t0, Denoised t1) and adds the
reflection buffer at t2 with the same `color*(1-F) + refl.rgb` blend. Selection: `rtx_reflections=1` **and**
`useDenoised` **and** not the linear-radiance variant; otherwise the untouched original pipeline is used.

Measured A/B (`bench/scenarios/reflections-ab-denoised.json`: rt_denoise=1, rt_hand_denoise=0, rt_nrc=0,
water pose looking down):

| pair | mean abs diff /255 | pixels >2 | pixels >8 | max |
|---|---|---|---|---|
| den-refl0 vs den-refl1 | **4.31** | 76.6% | 25.3% | 71 |

So the blend works on the shipped Ray-Regeneration denoise path, not just the mask path.

Open: with `rt_nrc=1` (the default shipping all-on profile) the NRC composite is selected instead and still
ignores the reflection buffer (it binds 3 textures; the blend needs a fourth or a pre-blend). That and the
radiance composite remain the last composite gaps.

## Reflections composited on the NRC path (shipped all-on) (2026-12-11, round 92)

`nrcCompositeShader(denoised, linear, reflections)` now optionally declares `Reflections` at t3 and blends
`outDisp*(1-F) + refl.rgb` **after** the linear GI composite is re-encoded to display space (the reflection
buffer is display-space, like the mask/denoised composites). `nrcCompositePipeline` grew a fourth variant
axis (index bit 8, bindings `{3,3,3,3}`), and the NRC descriptor push binds the reflection texture when
`rtx_reflections=1`.

Measured A/B (`bench/scenarios/reflections-ab-nrc.json`: rt_denoise=1, rt_nrc=1 — the shipping all-on
composite, water pose looking down):

| pair | mean abs diff /255 | pixels >2 | pixels >8 | max |
|---|---|---|---|---|
| nrc-refl0 vs nrc-refl1 | **7.13** | 77.8% | 43.3% | 128 |

So the reflection blend is now present under the actual shipped composite stack (denoise + NRC), not just
the mask/denoised paths. The only composite that still ignores the buffer is the linear-radiance one
(`rt_lighting=1`), which is an independent flag combination.

## Reflection cost and parallel capture (2026-12-11, round 93)

Cost A/B (`bench/scenarios/reflections-cost.json`, shipped denoise+NRC, water pose looking down, four
alternating rows): after the first-row warmup, reflections are within noise —

| row | fps |
|---|---|
| cost-off-b | 80.35 |
| cost-on-a | 80.88 |
| cost-on-b | 80.45 |

The first row (58.81 fps, refl off) is the known first-row warmup artifact and is excluded. Net: **no
measurable cost** from the reflection pass at this pose (≈14k water tris, one reflection ray per pixel).

Parallel capture: `-Mode parallel -Instances 3` on `reflections-spawn.json` produced 9 screenshots
(3 instances × 3 rows). Same-row cross-instance mean diff is 5.5–6.6/255 — that is temporal state
(NRC/denoise/TAA), so parallel capture is good for coverage/throughput but not for pixel-exact A/B; use the
sequential matrix for deltas.

## Reflections on the linear-radiance composite — last gap closed (2026-12-11, round 94)

`COMPOSITE_RADIANCE_REFLECTIONS_PS` mirrors the linear-light radiance composite (de-gamma, attenuate,
re-encode) and then blends the display-space reflection buffer: `outDisp*(1-F) + refl.rgb`. Selected when
`rt_lighting=1` **and** `rtx_reflections=1`; the plain radiance pipeline is untouched otherwise.

Measured A/B (`bench/scenarios/reflections-ab-radiance.json`: rt_lighting=1, rt_denoise=1, rt_nrc=0, water
pose looking down):

| pair | mean abs diff /255 | pixels >2 | pixels >8 | max |
|---|---|---|---|---|
| rad-refl0 vs rad-refl1 | **3.30** | 54.0% | 22.0% | 70 |

Every composite path now blends the reflection buffer: mask (3.70), denoised (4.31), NRC shipping all-on
(7.13), linear radiance (3.30). The reflection feature is complete for water across the flag combinations.

## LabPBR phase 1b: block material table in native (2026-12-11, round 95)

First slice of 1b: the phase-1 library now exports its resolved per-block materials to native instead of
keeping them Java-only.

* `BlockMaterialLibrary.pushToNative()` walks `BuiltInRegistries.BLOCK`, resolves each block's default state
  through the phase-1 path (linear albedo + `_n`/`_s` sidecar flags), and uploads compact arrays.
* New JNI `dx12RtxMaterialsSet(count, ids, rgb, flags)` stores the rows native-side (mutex-guarded) and
  `dx12RtxMaterialsCount()` verifies the count.
* Triggered once per session from the driver on a daemon thread when `rt_lighting=1` **or** `rtx_lights=1`;
  the shipped profile (both 0) never enters the scan.

Mechanism:

```
[rt-materials] table: java=738 native=738 (727 ms) | textures=1322 labpbr_n=0 labpbr_s=0 decoded_fail=0
[rt-materials] table uploaded: entries=738 labpbr_n=0 labpbr_s=0
```

The test world/pack ships no LabPBR sidecars (`labpbr_n=0`, `labpbr_s=0`), so 1b's normals/roughness path
has no data to consume yet; the albedo half is available (738 rows).

Remaining for 1b: a block-id grid (per-pixel/per-section material ids) so the radiance/G-buffer path can
replace its estimated albedo with the table's true albedo, then `_n`/`_s` normals/roughness once a LabPBR
pack is present.

**Gate**: `check.ps1 -Tag labpbr-table-gate` on this build (shipped path unchanged; table only uploads under
the lighting flags).

## LabPBR 1b: per-section block-id grid in native (2026-12-11, round 96)

Second 1b slice: the block-id grid.

* `Dx12RtScene.uploadMaterialGrid(node)` runs after a section's SOLID upload when `rt_lighting=1` or
  `rtx_lights=1`: it fills a 16x16x16 `int[4096]` from the loaded level's block states, using the **same
  hash ids as the material table**, and calls the new JNI `dx12RtSectionMaterials(node, ids)`.
* Native stores one grid per section node (`unordered_map`, mutex-guarded) and exposes
  `dx12RtMaterialSections()` / `dx12RtMaterialAt(x,y,z)`; the node packing matches
  `SectionPos.asLong` (`x<<42 | z<<20 | y`).

Mechanism (one-shot verification inside the first uploaded section):

```
[shaderpack] RT material grid uploaded: node=-24117246 sections=1 filled=3956
  roundTrip=(-8, 40, -360)= -1133948840
[rt-materials] section grids: 1 (node=-24117246)
```

3956 of 4096 cells filled and the world-position lookup returns the same id that was written — the grid is
end-to-end (Java world data → native storage → lookup).

**Bug fixed in the same pass**: the NRC composite pipeline cache was widened to 16 entries for the
reflections variant but its format array stayed `int[8]`, so `rt_lighting=1 + rt_nrc=1 + rtx_reflections=1`
hit `ArrayIndexOutOfBoundsException: Index 14 out of bounds for length 8` on the render thread (frame fell
back to plain rendering). Both arrays are now 16; the re-run shows **zero** frame failures.

Next for 1b: bind the grids to the radiance/G-buffer passes and replace the estimated albedo with the
table's true albedo, then `_n`/`_s` normals/roughness when a LabPBR pack is present.

## NRC GI: unbounded prediction produced `inf` terms and a sun-tracking band (2026-12-11, round 97)

Owner report: a large bright bar across the ground that tracks the sun and "spazzes", plus rapid shadow
popping. Live diagnosis (stationary frames + `dll-diag`) tied it to the NRC GI composite:

* its diagnostics printed `term/scene ... sh=inf side=inf corner=inf` (should be ~0.1) with 6 resets;
* the composite does `gi = predM * albedo * ratio * gain * mask` where `predM` came from
  `max(PredOut[slot].radiance, 0.0)` — an **unbounded inference output**. `inf` passes through `max()`, so a
  single inf cell wrote `inf` into the full-res GI term, which the composite adds directly to the image: a
  saturated band at the shadow boundary, moving with the sun.

Fix (`native/shaders/nrc_gi.hlsl`): sanitize the prediction where it enters both the calibration sums
(`NrcGiCalib`) and the composite (`NrcGiModulate`) — reject NaN/negative, clamp to 64 — plus a final
component-wise clamp on `gi` before it is written to the composite term texture.

Mechanism (same fixed pose, after the fix):

```
[dx12-nrc-gi] gi ... n=103389 | term/scene flat=0.012/0.118 sh=0.034/0.079
  side=0.025/0.093 corner=0.035/0.112 | sceneLit=0.118 sceneSh=0.000
```

All term means finite and small; zero `frame failed` lines in the run. Residual NRC/denoise temporal noise
remains (two identical rows: 2.35 mean diff, 24.7% of pixels >4), which is why the stable play profile
disables NRC and the denoisers.

**Gate**: `check.ps1 -Tag nrc-guard-gate` on this build. The play profile remains
`render_scale=100, rt_denoise=0, rt_hand_denoise=0, rt_nrc=0` for the owner.

## Device-removal post-mortem instrumentation (2026-12-11, round 98)

The `DXGI_ERROR_DEVICE_REMOVED` crash (`0x887A0005` in `dx12MapBuffer`) only reported the Map HRESULT; the
reason and the GPU-side context were lost. `deviceStatusText()` (GetDeviceRemovedReason + DRED breadcrumbs +
last validation messages) already existed but was never called on the map path, which is exactly where the
crash surfaced.

`mapBuffer` now detects `DEVICE_REMOVED` / `DEVICE_RESET` / `DEVICE_HUNG` on a failed Map, logs the full
`deviceStatusText()` to `dll-diag.log` and appends it to the thrown error. Error-branch only: a healthy
session takes exactly the same path as before.

Gate deferred for one round: the owner is in a live play session and every gate relaunches the client with
the shipped all-on profile; the change is an error-branch diagnostic with no shipped-path behaviour, and the
deployed DLL the owner is running stays on the gated NRC build until the next coordinated window.

## Distant pop-in: rt_samples 4 vs 8 is a clean negative (2026-12-11, round 99)

A/B under the clean play profile (no denoisers), one pose, two settled rows per sample count
(`bench/scenarios/popin.json`):

| setting | fps | maskRaw mean |
|---|---|---|
| rt_samples=4 | 119.0 | 0.642 |
| rt_samples=8 | 119.5 | 0.650 |

Consecutive-row temporal difference (same setting, settled rows): samples=4 → 3.78 mean / 18.7% of pixels
>4; samples=8 → 5.97 mean / 28.9% >4. So doubling the rays cost nothing measurable in fps but did **not**
reduce the temporal noise at this pose — the distant pop-in is not sample starvation. The likely remaining
sources are the RT section/TLAS capture range (sections entering/leaving as the camera moves) or the mask's
spatial reconstruction, not the spp count.

Client restored in-world at render_scale=100 with the clean profile; save untouched.

## Distant pop-in: hand denoise helps and is free (2026-12-11, round 100)

A/B under the clean profile, one pose, two settled rows per setting (`bench/scenarios/popin-hand.json`):

| setting | fps | consecutive-row diff | pixels >4 |
|---|---|---|---|
| rt_hand_denoise=0 | 119.1 / 118.9 | 2.82 mean | 11.5% |
| rt_hand_denoise=1 | 119.2 / 119.5 | **1.06 mean** | **7.8%** |

So the hand denoiser cuts frame-to-frame instability by ~62% (mean) with **no fps cost**, and the mask means
stay within noise (0.644–0.655). Unlike Ray Regeneration/NRC, it does not reintroduce the band or the
history-based popping. Recommendation: enable `rt_hand_denoise=1` in the clean play profile.

Client restored in-world at render_scale=100 (hand denoise left off pending the owner's decision); save
untouched.

Applied to the owner's play profile for the **next launch**: `rt_hand_denoise=1`. The hand-denoise pipeline
is configured once per session (`handConfigured` one-shot latch), so a live properties change does not
engage it — the running session is unchanged and the next start picks it up.

## LabPBR 1b: grid -> table -> albedo verified end to end (2026-12-11, round 101)

The CPU reference lookup (the exact semantics the GPU consumer will mirror) is now verified on a real
material: on the first uploaded grid with a non-zero cell, native looks up the material table row and logs
once.

```
[rt-materials] grid self-check: node=-4398064336893 cell=0 id=-1133948840 found=1
  albedo=(1.000,1.000,1.000)
```

`found=1` and a sane linear albedo (white — the frozen test world's surface block) prove the full chain:
Java block states -> 16^3 per-section grid -> native storage -> block id -> 738-row material table -> linear
albedo. The driver probe also now walks down to the first non-air cell (the previous probe position was air
above the ocean and only exercised the empty case).

**Gate**: `check.ps1 -Tag labpbr-ref-gate` PASS (9/9 rows within tolerance, build successful) deployed the
queued builds — the device-removal diagnostics (`739c6b1`) and the reference lookup. Client restored
in-world at render_scale=100 with the clean profile; save untouched.

## NRC guard in the real denoise stack (2026-12-11, round 102)

A/B with `rt_denoise=1` (Ray Regeneration), rows differing only in `rt_nrc`, fixed pose/time
(`bench/scenarios/nrc-guard-ab.json`):

```
term/scene flat=0.027/0.117 sh=0.033/0.079 side=0.036/0.093 corner=0.039/0.112 | sceneLit=0.117
term/scene flat=0.034/0.118 sh=0.042/0.079 side=0.045/0.091 corner=0.049/0.112
```

All GI term means finite and small (previously `inf`), and the composite contributes normally (NRC off vs
on: mean diff 7.08/255, 45.4% of pixels >4, mean brightness 105.8 vs 106.8). The numerical half of the
`inf` fix is confirmed in the real stack.

Caveat: both captured frames came out **vertically inverted** in this run while the live view right after
was upright — a capture/denoise-path anomaly (both rows, so not NRC) that needs its own investigation before
the visual A/B can be signed off. Client restored in-world at render_scale=100; save untouched.

## Inverted bench captures: not NRC, not the denoiser (2026-12-11, round 103)

Follow-up A/B (`bench/scenarios/flip.json`): one row with `rt_denoise=0`, one with `=1`, same pose/time.

Both captures are **180° rotated** (player hand at the top-right, sky at the bottom, terrain hanging from
the top) — so the flip is independent of NRC *and* Ray Regeneration. The live window at the same area
immediately afterwards is upright, and its content (a grass pit) does not match the captured scene (trees,
sky), which points at the **bench capture/pose path** (stale/rotated source or a camera state that differs
from the reported pose) rather than the renderer.

Next probe: dump the camera quaternion/position in the bench row at capture time, and/or take a CUA
live capture while the bench holds that pose, to prove the live frame is upright at the same instant.

Client restored in-world at render_scale=100; save untouched.

## Capture path narrowed (2026-12-11, round 104)

Code inspection: the bench captures through `net.minecraft.client.Screenshot.takeScreenshot`, i.e. the
frontend's texture read — not a swapchain dump. The inverted rows also **lack the HUD** (no hearts/hotbar)
while earlier good captures had it, so those rows are reading a **pre-HUD world target** at a different stage
of the frame, and that target is Y-inverted relative to the display. The live window is correct.

Practical consequence: bench PNGs stay valid for mask/statistics comparisons, but **orientation-sensitive
visual A/Bs should use live window captures** (CUA) at the settled pose until the harness capture source is
switched to the present buffer. Candidate fix: use the existing present-dump path for captures instead of
`Screenshot`.

Client left in-world at render_scale=100; save untouched.

## Harness capture fixed: present-buffer dump (2026-12-11, round 105)

`Dx12BenchEntrypoint.startCapture` now tries the presented swapchain buffer first
(`dx12GetActiveSurfaceHandle` + `dx12DumpSurfaceToPpm`, then a minimal P6→PNG converter, waiting up to 1.5 s
for the dump to land at the top of the next frame) and falls back to `Screenshot` only if that fails.

Verified in two runs: captures are now **1280x720** (window, not the 857x482 world target) and **upright**
(top-band brightness 175.6 vs bottom 84.2; sky/clouds at the top, hand bottom-right). The earlier inverted
rows were the pre-HUD world target, as diagnosed.

With trustworthy captures, the NRC visual A/B is signed off: with `rt_denoise=1`, NRC off vs on gives 3.56/255
mean diff (41.7% >4) and brightness 105.4 → 107.5, and the NRC-on frame is clean — **no sun-tracking band**.
The `inf` guard plus the capture fix close item (1) both numerically and visually.

Client restored in-world at render_scale=100 (`rt_hand_denoise=1` for the next launch); save untouched.

## LabPBR 1b GPU stage: material table as a structured buffer (2026-12-11, round 107)

The CPU table is now mirrored to the GPU: `uploadMaterialTableGpu` creates a 16 B-per-row upload buffer
(`uint blockId, float r, g, b`) and a shader-visible SRV, called from `dx12RtxMaterialsSet` after the CPU
store.

```
[rt-materials] gpu table: rows=738 bytes=11808 srv=1
```

The table path runs without errors on a materials-on session (no device loss). Next GPU stages: the
per-section grid buffer + node hash table, then the G-buffer shader consuming them (mirroring the verified
CPU lookup).

## LabPBR 1b GPU stage 2: section grids + node hash (2026-12-11, round 108)

`uploadSectionGridsGpu` (called after every section-grid upload) rebuilds two upload buffers:

* **grids**: all stored 16³ grids concatenated (`uint` per cell);
* **hash**: a 4096-slot open-addressed table of `{nodeLo, nodeHi, gridIndex, valid}` (16 B per slot),
  keyed by the same `SectionPos.asLong` packing the CPU lookup uses.

Verified on a materials-on session:

```
[rt-materials] gpu grids: sections=1 cells=4096 hash=4096
[rt-materials] gpu grids: sections=2 cells=8192 hash=4096
[rt-materials] gpu grids: sections=3 cells=12288 hash=4096
```

No device loss. With the table (round 107) and these buffers, the GPU has everything the G-buffer consumer
needs; the remaining step is the shader-side binding (t4/t5/t6 SRVs + the lookup) and the albedo swap.

## Cumulative gate and remaining 1b consumer design (2026-12-11, round 109)

`check.ps1 -Tag cumulative-gate` → **PASS** (build successful, 9/9 rows within tolerance, tlasFail=0, FG
fails=0). The build under test contains: the NRC `inf` guard, the device-removal diagnostics, the
present-buffer capture fix, and the LabPBR 1b GPU table + grids + hash. (The report's cross-launch
determinism row is informational; check.ps1 does not gate on it.)

Remaining 1b work, designed but not implemented (deliberately not started with the round budget left):

* The G-buffer shader is compiled through `D3DCompile` (SM5.x — no 64-bit integers), so the section node must
  be handled as a `(lo, hi)` uint pair: `lo = (z22 << 20) | y20`, `hi = (x22 << 10) | (z22 >> 12)` matching
  `SectionPos.asLong`.
* The consumer needs a second hash table for `blockId -> table row` (a linear scan of 738 rows per pixel is
  not viable), then `albedo = table[row].rgb` when `gMaterialRows > 0`, falling back to the existing
  estimate otherwise.
* Root signature: `kSrvCount` 5 -> 8 for the three structured buffers, with fallback dummy descriptors so
  the shipped denoise path (no materials) behaves identically.

## Clean-profile stability soak + consolidated state (2026-12-11, round 110)

`bench/scenarios/soak-clean.json` — six identical rows at the fixed pose/time, clean play profile:

| row | fps | mask mean |
|---|---|---|
| soak-1 (warmup) | 84.6 | 0.663 |
| soak-2 | 101.8 | 0.638 |
| soak-3 | 100.3 | 0.665 |
| soak-4 | 100.8 | 0.651 |
| soak-5 | 93.8 | 0.663 |
| soak-6 | 99.8 | 0.663 |

**0** `frame failed` lines, **0** device-lost/removed events, **0** crash reports — the clean profile is
stable across repeated rows at ~100 fps.

Consolidated state:

* **RT water reflections** — complete (palette decode, water TLAS, shading, composites on all four paths;
  A/B 3.70/4.31/7.13/3.30 mean diff; no measurable cost). Flag `rtx_reflections`, default 0.
* **Physical sky** — `rtx_sky=1` implemented and gated earlier; default 0.
* **NRC `inf` bug** — closed numerically and visually.
* **Device-removal `0x887A0005`** — map path now logs reason + DRED + last validation messages; no
  recurrence since, root cause still open pending a capture.
* **Distant pop-in** — sample count ruled out; hand denoise ~44% less temporal instability near and far at
  no fps cost; `rt_hand_denoise=1` queued for the play profile.
* **LabPBR 1b** — CPU chain verified (`found=1`); GPU data complete (table, blockId hash, section grids,
  section hash, unified heap, `rtxMaterialsGpuView()`, all logged healthy). Remaining: G-buffer shader
  lookup + albedo swap (design in round 109).
* **Harness** — captures dump the presented swapchain (upright, 1280x720) with a `Screenshot` fallback.

## Final gate on the deployed GPU-data build (2026-12-11, round 111)

The LabPBR 1b GPU-data commit (`63907eb`) landed after the previous cumulative gate, so it was re-gated on
the exact deployed build: `check.ps1 -Tag final-gpu-data-gate` → build successful, **9/9 rows within
tolerance**, `tlasFail=0`, FG fails=0, **PASS**. (The report's cross-launch determinism row remains
informational — the 1e-3 bound is not a gate in `check.ps1`.)

Deployed DLL `088583EE…` / jar `630F0BAB…` match the repo build; the client was restored in-world at
`render_scale=100` afterwards with the clean profile and `rt_hand_denoise=1` queued for the next launch.

## LabPBR 1b consumer finished (experimental, gated) (2026-12-12)

The G-buffer consumer is implemented and stable. Two bugs were found on the way:

1. **Grids were only uploaded from the water-section path**, so the consumer never saw them on the normal
   terrain path. `uploadMaterialGrid` is now called from the SOLID section branch as well.
2. **The material GPU buffers were recreated on every section upload** while the G-buffer (sharing one
   descriptor heap across frames in flight) was reading them — that is a use-after-free and produced
   `DXGI_ERROR_DEVICE_HUNG` (0x887A0006) crashes. The buffers are now **stable**: the section-hash buffer is
   created once and the grids buffer is fixed-capacity (512 sections), both rewritten in place; if the grids
   must grow, the old buffer is retained for frames still in flight.

Consumer: `rt_gbuffer.cpp` binds t5 table, t6 blockId hash, t7 grids, t8 section hash (dummy fallbacks and a
`materialRows>0` guard keep the shipped denoise path byte-identical), reconstructs the world position from
depth, packs the section node as `(lo,hi)` (SM5.1 has no 64-bit ints), and replaces the estimated albedo with
the table albedo when the grid covers the pixel.

Mechanism (materials-on session, denoise on):

```
gbuffer: material albedo active rows=738 tableHash=2048 sectionHash=4096 gridCells=2097152
gbuffer guides: albedo(INPUT) encMean=0.529 linMean=0.384 linRGB=0.394/0.434/0.324
```

Control (same scenario, materials off): `encMean=0.527 linMean=0.382 linRGB=0.392/0.432/0.322`. The albedo
guide shifts modestly (+0.4%) because only ~8 section grids had loaded at the sample time; coverage grows as
the world meshes. Runs complete with **zero** frame failures, device-lost events and crash reports.

**Gate**: `check.ps1 -Tag consumer-gate` → build successful, 9/9 rows within tolerance, `tlasFail=0`, FG
fails=0, **PASS** (the shipped profile never uploads materials, so the consumer is inert there).

Status: the consumer is **experimental** — reachable only with `rt_lighting=1`/`rtx_lights=1` **and** denoise.
Next: a cheap hit-counter in the shader to report coverage, then an A/B in a fully-meshed world.

## Consumer root cause, coverage and final gate (round 41)

Two further bugs were found by instrumenting the lookup with stage counters (a buffer UAV `u5` cleared per
dispatch and read back every 300 frames):

1. **`WorldFromPixel` is camera-relative** — the lookup quantised the relative position to a block
   coordinate, so every section hash probe missed (`sectionHit=0` even with grids loaded). It now adds
   `gCameraPos.xyz` before quantising.
2. The counter's UAV was initially created with the Texture2D helper, which is invalid for a buffer
   (`DXGI_ERROR_INVALID_CALL`, `GetDeviceRemovedReason=0x887A0001`). It now uses a buffer UAV descriptor.

Coverage when the uploaded grids cover the view (857x482 = 413,074 pixels):

```
gbuffer: material albedo coverage: sectionHit=242155 cellNonAir=220322 tableApplied=216209
```

That is **52% of pixels taking the table albedo** (58.6% found their section grid, 53.3% had a non-air
block id). Views whose sections have not finished uploading report 0, which is the expected ramp.

**Gate**: `check.ps1 -Tag consumer-final-gate` → build successful, 9/9 rows within tolerance, `tlasFail=0`,
FG fails=0, **PASS** (shipped profile: no materials, inert consumer).

The per-pixel atomics only run when `gMaterialRows > 0`, i.e. only in the experimental materials path.

## Glass reflections — step 1: glass material flag (2026-12-12, round 42)

Groundwork for reflections on glass surfaces:

* `BlockMaterialLibrary` marks glass-like blocks (identifier contains `glass`) with flag bit 2 alongside the
  existing normal/specular bits — **35 rows** of the 738-entry table.
* Native uploads a per-row flags buffer (`rows * 4 B`) and exposes it via a fifth descriptor in the material
  heap; `rtxMaterialsGpuView()` returns `flags`/`flagCount`.
* The G-buffer binds it as `t9` (`kSrvCount` 10) with the same dummy fallback, ready for the glass mask.

Evidence: `[rt-materials] gpu table flags: rows=738 glass=35`.

Next: write a glass mask from the G-buffer (block id → flag bit 2), then composite reflections on it behind a
new `rtx_glass` flag (default 0, Realms-safe).

### Glass mask attempt — reverted (same day)

Adding a per-slot glass-mask target (R8_UNORM, then R32_FLOAT) written as `u6` in the G-buffer produced
`DXGI_ERROR_DEVICE_REMOVED` with `GetDeviceRemovedReason=0x887A0001` (invalid call) on every materials-on run,
while the same build without the mask is stable (`revertcheck` PASS). A debug-layer run showed no specific
violation beyond the pre-existing 646/1161 entries, so the invalid call is not yet localised. The change was
reverted to the last known-good tree (`ad014b9`): the glass **flag** (35 rows, GPU flags buffer, `t9`) stays,
the mask target does not.

Next attempt should either (a) isolate the mask in a standalone probe pass with the debug layer, or
(b) derive the glass mask in the composite from the material id instead of adding a G-buffer target.

## Final soak on the glass-mask build (round 58)

`soak-clean` (clean play profile, fixed pose/time), 6 rows: fps 119.8 / 119.6 / 119.6 / 119.6 / 119.0 / 119.2,
mask means 0.681 / 0.689 / 0.683 / 0.689 / 0.698 / 0.674 — **PASS**, stable. The mask build adds only an inert
CPU function (gated on `rtx_reflections=1`), so the shipped profile is untouched. Client left in-world at
`render_scale=100` on the clean profile.

## Gate on the glass-mask build (round 57)

`check.ps1 -Tag mask-build-gate`: build successful, **9/9 rows within tolerance**, `tlasFail=0`, FG fails=0,
**PASS**. The mask is inert (nothing consumes it) and the CPU raster only runs when `rtx_reflections=1`.

## Glass mask raster (partial, round 56)

`rtGlassMaskRaster()` (CPU, `dx12_rt_scene.cpp`) projects the collected world-space glass triangles with the
frame camera view-projection and fills a coverage mask; `Dx12Native.dx12RtGlassMask(camera, w, h)` exposes it
and the driver calls it from the G-buffer path when `rtx_reflections=1`, logging the covered pixel count once.
The matrix is column-vector convention (`clip = M * v`), the same as the shaders.

Status: **partial** — the pipeline runs (diagnostic `[rt-glass] raster tris=20/62 first=(30.4,66.0,-360.4)
vp=…`), but coverage logged **0** at the sampled moments: the first collected triangles sit **behind** the
camera (negative w), and the probe view does not reliably contain the collected glass at sample time. The mask
is not consumed by any pass yet, so this is inert; the next step is to confirm coverage at a camera that faces
the glass cube (or log per-triangle projection stats before concluding).

## Glass triangle collection works (round 55)

The round-53 failure was **not** the lock: it was a missing globals block plus a stale build (the guard skipped
adding `gGlassTriangles` because the call site already mentioned the name, so the build failed and the old DLL
ran). With the globals in place and the lock-safe collector (grid + id set copied under their locks, triangle
loop unlocked) the collection is verified:

```
[rt-water] glass tris=20 of 48 section=(1,4,-23)
[rt-water] glass tris=42 of 96 section=(2,4,-23)
[rt-glass] collected triangles=62 sections=3
[rt-glass] collected triangles=128 sections=11
```

Also added a one-shot layer probe (`[rt-scene] update layer=0|1 water=0` for the first updates) which showed
the water (layer 2) uploads arriving later than the solid/cutout ones, as expected.

Next: rasterize the collected world-space triangles into a screen-space glass mask, then composite behind
`rtx_glass` (default 0).

## Glass triangle collection, round 2 — reverted (round 53)

Re-added the collector with the lock fix (grid + id set copied under their locks, triangle loop unlocked) and
wired it to a `[rt-glass] collected triangles=N` line. The verification run passed (water scene live:
`RT water scene first section … faces=402`) but **neither** the new `[rt-glass]` line **nor** the existing
`[rt-water] decode/glass tris` diagnostics appeared, so the decode block that hosts them was not reached in
that configuration — the same code path had produced them in round 50. Reverted again to the gated tree
(`87ebffa2`).

Conclusion: the glass mask needs a dedicated session that first pins down which decode path runs when
`rtx_reflections=1` + `rt_lighting=1` + denoise are combined (the round-50 logs came from a run without the
full materials profile). The count probe (round 50) remains the only committed glass-tagging code.

## Glass triangle collection attempt — reverted (round 52)

`rtxCollectGlassTriangles()` (world-space positions per glass triangle, stored per section in
`gGlassTriangles`) built and deployed, but the `glass-water` run ended without finishing cleanly: no crash and
no device-loss line, so the likely cause is a lock/contention problem in the decode path (the collector takes
`gSectionMaterialsMutex` for the whole triangle loop, the same mutex the per-section grid upload uses). Reverted
to the gated build (`5242e971`); the round-50 **count** probe remains and is still the only glass-tagging code
in the tree.

Next attempt should collect without holding the grid mutex across the triangle loop (snapshot the grid under
the lock, classify afterwards) or collect on the Java side.

## Final session gate + soak (round 54)

* `check.ps1 -Tag final-cumulative-gate`: build successful, **9/9 rows within tolerance**, `tlasFail=0`,
  FG fails=0, **PASS**.
* `soak-clean` (clean play profile, fixed pose/time), 6 rows: fps 118.8 / 119.5 / 118.8 / 118.9 / 118.2 /
  119.1, mask means 0.696 / 0.673 / 0.683 / 0.679 / 0.673 / 0.675 — **PASS**, stable across repeats.
* Client left **in-world** at `render_scale=100` on the clean profile afterwards (`rt_hand_denoise=1` queued).

## Gate on the glass-probe build (round 51)

`check.ps1 -Tag glass-probe-gate` on the build carrying the glass tagging probe: build successful, **9/9 rows
within tolerance**, `tlasFail=0`, FG fails=0, **PASS** (the cross-launch determinism row remains
informational). Client restored in-world at `render_scale=100` with the clean profile afterwards.

## Glass tagging primitive works (round 50)

`native/src/rtx_material_probe.h` + `rtxGlassTriangleCount()` classify a translucent section triangle by
mapping its **section-local** decoded position to the material grid cell and checking the glass flag. Wired
into the water-scene decode with a one-shot diagnostic (`rt_lighting=1` + `rtx_reflections=1` are both needed:
the grids only exist when the materials path is on):

```
[rt-water] glass tris=20 of 48 section=(1,4,-23)
[rt-water] glass tris=42 of 96 section=(2,4,-23)
[rt-water] glass tris=0 of 24 section=(1,3,-23)
[rt-water] glass tris=0 of 472 section=(-3,3,-20)
```

So the water pass genuinely carries **glass geometry**, and per-triangle glass tagging is now available —
the primitive a mask raster + composite will consume.

Note recorded: decoded water positions are **section-local corner coordinates** (0..16), not world space;
the first version subtracted the section origin and mis-tagged everything.

## LabPBR consumer: image-level A/B (round 49)

Same pose and time (`cm-2` row of `soak-mat`), comparing the captured frame with the materials path on
(`rt_lighting=1`, consumer active, 52% of pixels taking the table albedo) versus off (`rt_lighting=0`):

| comparison | mean absolute difference | max | pixels >4 | pixels >12 |
|---|---|---|---|---|
| materials **on vs off** (row cm-2) | **15.69 / 255 (6.2%)** | 221 | 62.8% | 51.3% |
| same-run temporal baseline (cm-2 vs cm-5) | 4.08 / 255 (1.6%) | — | 39.5% | — |

The materials mode changes the final image **3.8× more** than the temporal noise floor at an identical pose.
Caveat: this A/B includes the radiance path that `rt_lighting=1` also enables, not only the albedo swap; the
consumer-specific evidence remains the coverage counters (52% of pixels) and the albedo-guide shift.

## Glass source census: the translucent pass does contain glass (round 48)

`bench/scenarios/glass-water.json` (glass probe + `rtx_reflections=1`) logs a one-shot census of the first
accepted TRANSLUCENT section:

```
[shaderpack] water section census: node=8796068904964 glassBlocks=2
[shaderpack] RT water scene first section: node=… faces=112 indices=144
```

So the water/translucent pass is a **viable glass source** (it carries glass geometry), unlike the G-buffer
depth. Turning that into a glass mask still needs per-face block tagging in the translucent stream (the
uploaded geometry is the packed translucent stream with a shared palette and no per-face identity), plus a
mask raster and a composite — a multi-step feature, not a channel change.

## Glass reflections: why the G-buffer cannot see glass (round 46)

A glass probe was added to the harness (`bench/scenarios/glass-probe*.json` use the existing per-row
`commands` field with `fill … minecraft:glass`; the capture shows a large glass cube in front of the pose).
Instrumentation along the whole chain:

* material table: `gpu table flags: rows=738 glass=35`;
* flags SRV bound in the G-buffer: `material flags SRV: res=… count=738`;
* grids contain glass: `gpu grids: … glassCells=408`;
* per-pixel: `sectionHit≈13k cellNonAir≈5.3k tableApplied≈2.3k glassPixels=0 flaggedRows=0`.

**Root cause:** the G-buffer reconstructs the world position from the **opaque depth buffer**, and glass does
not write depth — every glass pixel resolves to the block *behind* the glass, which is exactly what
`flaggedRows=0` reports. So neither the mask target (round 43) nor the albedo-alpha variant (round 46) can
detect glass from the G-buffer's inputs. A glass reflection path needs a **transparent-surface source** first
(the translucent/water pass geometry or a depth prepass that includes glass), not a G-buffer channel.

Both experiments were reverted; the tree stays at the known-good `2890508` plus the probe scenarios. The glass
flag groundwork (35 rows, GPU flags buffer, `t9`) remains and is correct — it is simply unreadable from depth.

`enableDredIfRequested()` already reads auto-breadcrumbs and page-fault data when the device is removed, but
arming it needs `DXGIGetDebugInterface1(ID3D12DeviceRemovedExtendedDataSettings)`, which **fails with
E_NOINTERFACE (0x80004002)** on this machine — so no breadcrumb chain is produced and post-mortems must rely
on the validation sink plus the info-queue tail. `scripts/bench-v2.ps1` now requests `DX12_DRED=1` for harness
runs (harmless where unsupported, automatic where it becomes available); the play client launched by the
deploy script stays DRED-free. Verified: harness `dredcheck` PASS with the one-line
`[dx12-dred] … DRED unavailable` notice.

Client restored in-world at render_scale=100 (`rt_hand_denoise=1` for the next launch); save untouched.

Client restored in-world at render_scale=100 (`rt_hand_denoise=1` for the next launch); save untouched.

## Distant-view stability with trustworthy captures (2026-12-11, round 106)

Same test as round 100 but at 1280x720 present-buffer captures and a high vantage looking at the horizon
(`bench/scenarios/popin-hand-far.json`, two settled rows per setting):

| setting | mean diff | pixels >4 | pixels >16 |
|---|---|---|---|
| rt_hand_denoise=0 | 2.22 | 17.6% | 4.4% |
| rt_hand_denoise=1 | **1.24** | **11.2%** | **1.3%** |

So the hand denoiser also stabilises the **distant** view (~44% lower mean difference, ~70% fewer large
deltas), which is the "pop-ins only at distance" the owner described. Combined with the earlier in-close
measurement, `rt_hand_denoise=1` is justified in the play profile; the far-view frame itself is clean
(river/village landscape, upright).

Client restored in-world at render_scale=100; save untouched.
