# AMD FSR Frame Generation 4.0.2 — shadow / edge ghosting under fast motion

Owner: `fg-shadow-artifacts` subagent. Scope: `amd_fg.cpp` (+ additive accessors in
`ngx_dlss_render.{h,cpp}`). No RT shader file was modified.

Status: **H1, H2 and H4 are refuted with measurements; H3 is not supported by any
measurement I could make.** None of the four explains the reported ghosting, so §9 gives the
best surviving explanation and ships a flag-gated mitigation for it. No default behaviour was
changed except one always-on correctness fix in the reset decision (§5, the lead's call).

> **2026-12-21 follow-up:** the older C++-era `fg_interp_gate_px` mitigation described here is
> still present in the Rust renderer, but it defaults to 0 and is a pixel-displacement threshold.
> The Rust renderer now also ships a default-on **interactive-stability guard** that suspends
> generated frames during camera rotation/translation and resumes after two still frames
> (`DX12_FG_INTERACTIVE_GUARD=0` opts out). Audit, CPU tests and the still-required live A/B are
> in [FG-INTERACTIVE-GUARD.md](FG-INTERACTIVE-GUARD.md).

---

## 1. Verdicts

| # | Hypothesis | Verdict | Deciding evidence |
|---|---|---|---|
| H1 | `jitterOffset` wrong for post-upscale (jitter-free) input | **REFUTED in practice** (no measurable subpixel bias) | generated-vs-rendered shift = **+0.010 px**, exactly the +0.010 px measurement floor, versus the 0.2–0.5 px H1 predicts; edge-energy ratio 1.024 (not softer) |
| H2 | `FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE` missing | **REFUTED** | `depth-meta` log: derived far = reported far = 1024.00, `farErr=0.00%`, `infinite=0` in every sample |
| H3 | denoiser noise leaking into interpolated frames | **NOT SUPPORTED** | generated frames carry 0.46–0.73× the *normalised* high-frequency energy of rendered frames at the same pose, and the reset-ramp probe is flat-to-inverted (§4) |
| H4 | denoiser reset and FG reset desynchronise | **REFUTED** (empirically) | 6627 traced frames in arm F alone: 1177 denoiser / 1178 FSR4 / 1178 FG resets, **0** mismatched frames, RESET-DESYNC=0, 0 frameID gaps |

Shipped mitigation for the surviving hypothesis (§9): **g_interp_gate_px**, a config key
(default 0 = off, instance left at **48**) that stops frame generation above 48 px/frame of
measured displacement. Validated end to end from a normal launch: uplift 2.00x → **1.00x**
while engaged, gatedFrames climbing to 2717; at the shipped 48 px it stays 2.00x during
normal movement. Cost: no generated frames above the threshold, i.e. 1.0x exactly during fast
movement.

---

## 2. H1 — `jitterOffset` for a resolved (jitter-free) input: REFUTED in practice

**What the code does.** `amdFgPrepare()` sends `prep.jitterOffset = -1 * (jitterPx, jitterPy)`
where `jitterPx/jitterPy` come from the same capture struct FSR 4 uses
(`NgxDlssCapturedInputs::jitterPx`), i.e. `Halton(2,3) − 0.5 ∈ [−0.5, 0.5]` **render
pixels**, applied to the projection matrix in Java (`DlssFrameCapture.applyProjectionJitter`,
`dx = 2·jx/renderW`), and resolved away by FSR 4. Our MVs are jitter-free by construction
(the MV shader unprojects with the *jittered* inverse VP and reprojects with the
*unjittered* VPs). The premise is therefore factually true; whether FFX acts on it is what
the measurement decides.

**Method (the strongest test available without camera input).** `DX12_FG_ONLY_GENERATED=1`
makes every presented frame an interpolated one, so at the fixed spawn with a still camera:
C = `amd_fg=0` (rendered reference), A = all-interpolated with the camera jitter being sent.
`fg-align.py` fits a subpixel translation by SSD over a coarse→fine grid; its `--selftest`
recovers Fourier shifts of 0.2–1.4 px to within 0.05 px, and the C-vs-C control (two rendered
frames of the same still scene) puts the **measurement floor at ±0.010 px**.

**Result.**

| comparison | shift | edge-energy ratio (blur) |
|---|---|---|
| C vs C (control, rendered vs rendered) | dx=+0.010 px, dy=−0.010 px | 0.993 |
| C vs A (rendered vs **generated**, camera jitter sent) | **dx=+0.010 px, dy=+0.010 px** | **1.024** |

A wrong `jitterOffset` would have to show up as a 0.2–0.5 px bias on generated frames. The
measured bias is **exactly the noise floor**, and generated frames are 2 % *sharper* by edge
energy, not softer. **H1 is refuted** — the jitter offset is absorbed harmlessly.

Honest limitation of this test: with a still camera the model has zero motion to interpolate,
so a *motion-gated* jitter compensation (if such a thing existed inside FFX) could not be
observed here. There is no evidence for one, and AMD's reference integration passes the same
camera jitter with an upscaled input, so the practical conclusion stands. `DX12_FG_JITTER_MODE`
stays available (0=current, 1=zero, 2=output-pixel) but the default is unchanged.

Supporting fact: with `onlyPresentGenerated=1` and a still camera, 6 consecutive generated
frames were metric-identical (`lapVar 461.2 … 461.9`, flat-noise spread < 4 %) — FI of a still
scene is deterministic, so this test is not noise-limited.

---

## 3. H2 — infinite far plane: refuted

Measured per-run from the captured projection itself (convention-free): unproject NDC
z = 1 (near for reversed-Z) and NDC z = 0 (far) through the captured inverse projection and
take the view-space distance. Log line (12+ samples per run, every run identical):

```
depth-meta: reported near=0.0500 far=1024.00 fov=1.39626rad(80.00deg)
 | proj m22=0.000049 m23=-1.000000
 | invProj derived near=0.0500 far=1024.00 infinite=0 | farErr=0.00%
 -> finite far plane -> DEPTH_INFINITE must stay OFF
```

`cameraFar` (1024) and `cameraNear` (0.05) match the projection to 0.00 %, so
`#include FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE` **must not** be set. The flag-gate
`DX12_FG_DEPTH_INFINITE` exists only to reproduce the experiment; default off.

Side observation (not the artifact, worth a later look): on a subset of frames the captured
**inverse projection** implies near ≈ 0.07–0.11 while the vertical FOV swings 80° → 92°.
`options.txt` has `fovEffectScale=1.0`, so dynamic FOV is real; the far side never wobbled
(0.00 % error in every sample). Since FG uses `cameraNear/Far` only to linearise depth and
`cameraFovAngleVertical` per frame, this does not change the depth falloff we report.

---

## 4. H3 — shadow-signal noise reaching interpolated frames: NOT SUPPORTED

Two independent measurements say interpolated frames are *quieter* and *more stable* than
rendered ones, not noisier.

**(a) Fixed-pose, fixed-region comparison** (rendered anchor C vs all-interpolated A, same
spawn, same camera pose, 6 frames each; HF = mean |laplacian| inside a fixed rectangle;
"normalised" divides by mean² to remove the day/night gain difference):

| region | rendered mean / HF | generated mean / HF | normalised HF ratio |
|---|---|---|---|
| ground (low) | 50.9 / 1.234 | 100.9 / 2.228 | 0.46× |
| terrain (mid) | 47.1 / 1.869 | 84.8 / 3.110 | 0.51× |
| tree trunk | 57.0 / 1.899 | 98.8 / 4.180 | 0.73× |
| leaves | 58.2 / 3.885 | 56.3 / 4.924 | 1.35× |

Generated frames carry **less** relative high-frequency energy in flat/structural regions
(the ML interpolator smooths slightly) and their frame-to-frame spread is tiny
(ground region: 2.225–2.236 across 6 frames) while the rendered frames fluctuate by ~20 %
(1.098–1.347) — i.e. the interpolator *removes* the renderer's temporal noise instead of
amplifying it.

**(b) Reconvergence-ramp probe** (arm F: motion-reset threshold lowered to 10 px so walking
produces resets; 1177 denoiser resets in 113 s; 24 captures paired with
`sinceRenderReset`). `flatNoise` = mean |laplacian| inside flat, dark regions (content
independent), bucketed by frames since the last renderer reset:

| bucket | n | flatNoise | speckle | mean maxPx |
|---|---|---|---|---|
| 0 (reset frame) | 8 | 0.092 | 1.327 | 15.2 |
| 1-2 | 6 | 0.100 | 1.581 | 14.2 |
| 3-4 | 1 | 0.000 | 1.066 | 6.6 (n=1) |
| 5-8 | 3 | 0.124 | 1.753 | 5.9 |
| 9+ (steady) | 6 | **0.233** | 1.541 | 6.1 |

The direction is **opposite** to the reconvergence-ramp prediction: noise is lowest on and
just after the reset frame and highest in steady state. Caveat stated openly: the buckets are
confounded with motion magnitude (resets fire on fast frames; the steady bucket is mostly
near-still frames of a different view), and n is small outside the 0/1-2 buckets — so this is
"no support for the ramp", not a proof of its absence.

Arm G intended to validate the `DX12_FG_RESET_HOLD` mitigation under the same conditions, but
the player never exceeded the 10 px threshold in that run (peak maxPx 6.8, 30 denoiser resets,
`hold=0` everywhere, all captures in the 9+/never buckets), so **the hold fix is shipped
unvalidated** — it exists as an experiment, not as a proven improvement.

What the cross-run arms D (`rt_denoise_penumbra=30`) and E (`rt_denoise=0`) would add is a
comparison of shadow-signal randomness *between runs*. They were not run: the world clock
drifts ~15 % of a Minecraft day per run (C was night, A was dawn), so an absolute cross-run
shadow-noise number would measure the sun's position, not the denoiser. Stated as a
limitation, with the note that the per-frame `flatNoise`/`edgePeak` pairs *within* a run are
the valid form of that comparison.

**Verdict: H3 (as specified — denoiser noise leaking into interpolated frames) is not
supported by any measurement I could make.** The mechanism is real in principle but its
magnitude is below what these captures can see, and the direction of the evidence is
opposite.

---

## 5. H4 — reset coupling: refuted, plus a latent bug found and fixed

Counters from two sessions (`fg-trace` per frame, `RESET-DESYNC` on every occurrence):

| run | traced frames | FSR4 resets | FG resets | denoiser resets | desync frames | RESET-DESYNC |
|---|---|---|---|---|---|---|
| onlygen-jit0 | 3201 | 71 | 71 | 69* | 0 | 0 |
| onlygen-base | 3091 | 65 | 65 | 64* | 0 | 0 |
| user session | 0 (no trace) | 40 | 40 | 40 | 0 | 0 |

\* count difference is a log-segmentation artefact of an appended file; timestamps show
`rt-motion: RESET` followed ≤1 ms later by both stage lines, i.e. the same frame.

**Latent bug found while instrumenting** (the lead's wiring, recorded as such): the old
expression was `prep.reset = gResetPending || ngxDlssMotionTakeReset(FRAMEGEN)`. C++
short-circuits, so on any frame where `gResetPending` was true (init / resize / teleport) the
FG stage's policy state was **never advanced**, while the FSR4 stage's was — the two stage
cooldowns can drift apart from exactly those frames. It has not produced an observable
desync yet, but it is a real divergence seed. Fixed by the single per-frame decision path
below (both stages are now always advanced, and the result is cached per `frameID`). The lead
ruled this **always-on, not flag-gated**: a stage policy that silently fails to advance on
reset frames is a correctness bug, not a tuning knob.

Shipped:
* `fgResetDecisionForFrame(frame)` — one decision per frame, stored in a small atomic ring
  keyed by `frameID`; both `amdFgPrepare()` and `frameGenCallback()` read it, so prepare and
  the interpolation dispatch can never disagree (previously they were two independent calls
  that agreed only thanks to the per-frame cache).
* `DX12_FG_RESET_COUPLING=1` (default off) — enforce "renderer history dropped ⇒ FG resets
  this frame" even if FG's own stage says no.
* `DX12_FG_RESET_HOLD=K` (default 0 = off) — keep FG resetting K−1 frames after a renderer
  history drop (the H3 ramp mitigation; **unvalidated**, see §4).
* `RESET-DESYNC #n frameID=… fsr4MotionReset=… fgMotionReset=…` log + `resetDesync` counter
  in every trace and stats line.

**Large-sample confirmation (arm F, motion-reset threshold lowered to 10 px on purpose):**
6627 traced frames, **1177 denoiser resets, 1178 FSR4 resets, 1178 FG resets**, 1179
prep-reset frames, **0** frames with `motion=1 fsr4=0` or `motion=0 fsr4=1`, 0
`RESET-DESYNC` lines, 0 frameID gaps, 0 prepare failures. At ~10 resets/second the three
stages still move together.

---

## 6. Prepare-descriptor audit against `frame-interpolation-api.md`

| field | doc requirement | what we send | verdict |
|---|---|---|---|
| `frameID` | +1 exactly, **same value as `ffxConfigureDescFrameGeneration`** | one local `frameId` is used for both `cfg.frameID` and `prep.frameID` (same variable in the same frame), `+1` per rendered frame | OK (code-level identity; the `#` counters in the log differ by 1, which is the counter offset, not the frameID) |
| `flags` | `FfxApiDispatchFramegenerationFlags` | 0 by default, `DX12_FG_DEBUG_FLAGS` ORs AMD debug visualisation | OK |
| `commandList` | open D3D12 list | `ctx->commandList` (open, same list as the FSR4 output write) | OK |
| `renderSize` | size depth/MV are expected at | render res (1286×723), matches the MV/depth textures | OK |
| `jitterOffset` | "subpixel jitter offset applied to the camera" | camera jitter (see §2) | **H1** |
| `motionVectorScale` | scale from MV units to pixels | (1,1): MVs are render-pixel space | OK |
| `frameTimeDelta` | ms since last frame | measured between prepares, clamped 0.5–250 ms (7–17 ms observed) | OK |
| `reset` | camera moved discontinuously | per-frame decision with ring cache (§5) | OK |
| `cameraNear` | near plane distance | 0.05, **verified** against the projection | OK |
| `cameraFar` | far plane, only for non-infinite depth | 1024, **verified** (0.00 % error) | OK |
| `cameraFovAngleVertical` | radians, vertical | derived from projection `m11` (`2·atan(1/m11)`), per frame (80–92°), verified | OK |
| `viewSpaceToMetersFactor` | view units → metres | 1.0 (1 block = 1 m) | OK |
| `depth` | depth buffer | R32_FLOAT render-res copy, reversed-Z + `DEPTH_INVERTED` | OK |
| `motionVectors` | MV buffer | R16G16_FLOAT render-res, pixel space, current→previous, jitter-free | OK |
| `cameraPosition/Up/Right/Forward` | required, world space | from the capture, basis vectors rotated from the camera orientation | OK |
| input colour | `displaySize`, aspect = `renderSize` | 1920×1080, 16:9 both | OK |
| `generationRect` | content area | full display, correct for no black bars | OK |
| thread safety (§Thread safety) | prepare + swapchain `::present` must be externally serialised when a `frameGenerationCallback` is used | **no shared mutex**, but the engine's own submit/present handshake (`dx12_device.cpp` `gPresentMtx`/`gPresentCv`, `acquireSurface` waits for `submitted == presented`) serialises the calls: prepare is on the main thread, present + callbacks on the async render thread, and the next prepare cannot start before the previous present returned | OK in practice; hardening (a real mutex) noted as optional — do **not** expect this to change the artifact |

`ffxDispatchDescFrameGenerationPrepareCameraInfo` is the deprecated path; `PrepareV2` carries
the camera fields inline, which is what the doc asks for.

---

## 7. New instrumentation (all env-gated, all defaulting to current behaviour)

| switch | effect |
|---|---|
| `DX12_FG_TRACE=<stride>` | one `fg-trace` line per stride rendered frames (and on every reset frame): `frameID`, render size, `camJit`/`sentJit`/`jmode`, MV scale, `dt`, reset flags for prepare/pending/motion/fsr4/hold, motion metric, `synthMv`, `far`/`derivedFar`/`infinite`, `desync`, `sinceRenderReset`, `dnReset/dnResets/dnRelax` |
| `DX12_FG_JITTER_MODE` | 0 = camera jitter (current), 1 = force (0,0), 2 = scale to output pixels |
| `DX12_FG_ONLY_GENERATED=1` | `onlyPresentGenerated` → every presented frame is an interpolated one (removes the 50/50 parity ambiguity from every capture) |
| `DX12_FG_DEBUG_FLAGS=<bits>` | OR into `PrepareV2.flags`: 1 tear lines, **2 reset indicators**, 4 debug view, 16 pacing lines |
| `DX12_FG_DEPTH_INFINITE=1` | adds `ENABLE_DEPTH_INFINITE` (H2 experiment; must stay off per §3) |
| `DX12_FG_RESET_COUPLING=1` | enforce renderer-reset ⇒ FG-reset |
| `DX12_FG_RESET_HOLD=K` | keep FG resetting K−1 frames after a renderer history drop |
| `fg_interp_gate_px` (config) / `DX12_FG_INTERP_GATE_PX` (env override) | above `<px>` per-frame displacement, stop generating frames (real frames only) — the §9 mitigation, **config key** so normal Prism launches get it; default 0 = off, instance left at 48 |
| `DX12_FG_DEBUG=1` | FFX `ENABLE_DEBUG_CHECKING` + `ffxConfigureDescGlobalDebug` handler → FFX's own input warnings go to `dll-diag.log` (otherwise debugger TTY only) |

`depth-meta:` and `RESET-DESYNC` lines are emitted unconditionally (cheap, 1 per
20 prepares) because they are the evidence for §3 and §5.

---

## 8. Measurement traps found the hard way

1. **PrismLauncher reuses its GUI process** — env vars for run N+1 are silently dropped
   unless `prismlauncher.exe` is killed first (it launches the game with the environment it
   was started with). `fg-ab-run.ps1` now kills it.
2. **Title screen ≠ world.** Both the FG prepare counter and the FSR blit run on the title
   screen; only the *real* capture distinguishes them. Correct readiness test:
   `[dx12-fsr] blit-path dispatch ok … captured depth(MV-compute copy` (the menu uses the
   synthesised depth-only fallback). World load now takes ~110 s, not ~40 s.
3. **`DX12_FG_DEBUG_FLAGS` contaminates image metrics** — still-frame `lapVar` 1535 with
   debug flags vs 173–311 without. Measurement runs keep it 0.
4. **Minecraft pauses on lost focus** → captures become the pause menu with a blurred
   background. Instance `options.txt` now has `pauseOnLostFocus:false` (measurement aid;
   revert at the end).
5. A still-scene interpolated frame sequence is bit-identical ⇒ any softness there is real
   interpolation error, not measurement noise.

---

## 9. Next-best hypothesis, and the mitigation shipped for it

With H1–H4 all failing to explain the report, the best surviving explanation is the one that
also matches the user's own framing ("if I start moving **really fast**… can ghost
**sometimes**"):

**Motion-dependent interpolation of shading discontinuities with camera-only motion
vectors.** A shadow boundary is not a geometric edge, so the MVs are *correct* there; what the
model must invent at t+0.5 is the *shading* (the shadow mask) sampled from two frames that can
be tens of pixels apart. At large per-frame displacement the optical-flow/reprojection error
grows, and the interpolated shadow boundary becomes a blend of two masks — a ghost. It is
absent on rendered frames, appears only with FG on, only at high motion, and exactly at
shadow/object boundaries. Entity/particle ghosting is the same story with a stronger cause:
camera-only MVs give those objects **zero** motion, so FI reproduces them at the wrong place;
no reset heuristic can fix that without per-object MVs.

Evidence that would settle it: generated-vs-rendered capture pairs at high *angular* velocity
(>64 px/frame, so the reset band is active) with a shadow edge across the view, same pose.
That needs camera rotation driven by the test harness — mouse-look is read from raw input and
cannot be posted as window messages, so this is the one axis my tooling cannot drive; it needs
the user to pan fast during a `DX12_FG_ONLY_GENERATED=1` run.

**Mitigation shipped and validated — `fg_interp_gate_px` (config key, default 0 = off):**
while the per-frame motion metric is above `<px>` pixels, the FG path sets
`frameGenerationEnabled=false` and presents real frames only, so the client stops generating
frames exactly in the regime where the reported artifacts live, and resumes below the
threshold. **This is the shipped mitigation for the surviving hypothesis.** It is a *config
key*, not an env-only switch, so a player gets it from a normal Prism launch.

Plumbing (all four layers, verified end to end):

| layer | artifact |
|---|---|
| config | `Dx12Config` key `fg_interp_gate_px`, int 0..512, default **0**, loaded/saved like `amd_fg`, echoed in the `Config loaded:` line |
| push | `Dx12Backend.pushAmdFgConfig()` → `Dx12Native.dx12SetAmdFgInterpGatePx(int)` (own try/catch so a stale DLL can't break the `amd_fg` push) |
| JNI | `jni_bridge_amd_fg.cpp` → `amdFgSetInterpGatePx(float)` |
| native | `amd_fg.cpp` process-global, read every frame; `DX12_FG_INTERP_GATE_PX` env still **overrides** it (harness A/B unaffected) |

Validated from a **normal launch with no env vars set** (`env override off` in the native log):

```
[dx12-wm] Config loaded: ... amd_fg=1 fg_interp_gate_px=1
[dx12]    AMD FG config: amd_fg=1 fg_interp_gate_px=1
[dx12-fg] config: fg_interp_gate_px=1.0 (enabled; env override off) — above this per-frame
          displacement no generated frames are presented
[dx12-fg] interp gate: ENGAGED (fast motion: presenting real frames only) (threshold 1.0 px)
          -> frameGenerationEnabled=0
```

Mechanical proof without a human sprinting (distance threshold 1 px so walking always
crosses it, W held for 20 s; 5 s native stats windows):

| window | uplift | gatePx | gatedFrames |
|---|---|---|---|
| motion starts | 1.79x / 1.65x / 1.89x | 1.0 | 691 → 900 → 963 |
| W held steadily | **1.00x / 1.00x / 1.00x** | 1.0 | 1554 → 2137 → **2717** |
| threshold 48, same 20 s walk | **2.00x** in every window | 48.0 | 5 → 7 (brief spikes only) |

i.e. the gate really does remove generated frames while engaged (uplift 2.00x → 1.00x,
`rendered == presented`) and costs nothing below the threshold (48 px: still 2.00x; it engaged
for only a handful of frames at the world-load/walk spikes). No regression in the same runs:
`[dx12-fsr] blit-path dispatch ok … src=1286x723 out=1920x1080`, `hudRoute=callback`,
`prepareFail=0`, `RESET-DESYNC=0`.

**Cost, stated plainly:** above the threshold there are no generated frames, so the presented
rate equals the rendered rate — the 2.00x uplift collapses to 1.0x *exactly during fast
movement* (and returns immediately when the motion metric drops). That is the trade the
mitigation buys: artifact-free frames at speed in exchange for no frame generation at speed.
Default is 0 (off); the instance is left at **48** so the user actually gets it.

Other candidates, unchanged from the earlier ranking:

1. `fovEffectScale=1.0` + sprint/fly dynamic FOV: consecutive frames use different projections
   while `cameraFovAngleVertical` describes only the current one. Cheap A/B: `fovEffectScale=0`
   with the same motion; if the artifact shrinks, this is part of it.
2. FFX API thread-safety non-compliance (doc §Thread safety): serialize prepare and present
   with one mutex. Practically already serialized by the engine's submit/present handshake
   (`dx12_device.cpp` `gPresentMtx`/`gPresentCv`); do not expect an effect, but it is the
   documented contract and the cheapest remaining compliance item.

---

## 10. Files changed

| file | change |
|---|---|
| `dx12native/native/src/amd_fg.cpp` | diagnostic env switches (§7), `depth-meta` line + mismatch warning, single per-frame reset decision + atomic ring cache, reset coupling, reset hold, motion interp gate, `fg-trace`, desync counters, FFX debug-message callback, `#include "fsr_ray_regeneration.h"` |
| `dx12native/native/src/ngx_dlss_render.h` | additive: `proj[16]`/`invProj[16]` on `NgxDlssCapturedInputs`; `ngxDlssMotionStageResetThisFrame()` |
| `dx12native/native/src/ngx_dlss_render.cpp` | additive: populate those matrices; one-line wrapper around `ngxDlssMotionTakeReset` |
| `dx12port-loom/src/main/java/.../Dx12Config.java` | `fg_interp_gate_px` key: constant, field, getter/setter, load, save, `Config loaded:` echo |
| `dx12port-loom/src/main/java/.../Dx12Native.java` | `dx12SetAmdFgInterpGatePx(int)` native declaration |
| `dx12port-loom/src/main/java/.../Dx12Backend.java` | push the gate value in `pushAmdFgConfig()` (own try/catch) + log |
| `dx12native/native/src/jni_bridge_amd_fg.cpp` | JNI → `amdFgSetInterpGatePx` |
| `dx12native/native/src/amd_fg.h/.cpp` | `amdFgSetInterpGatePx`/`amdFgInterpGatePx`, gate read per frame, `interp gate:` transitions, periodic stats now carry `gatePx=`/`gatedFrames=` |
| `fg-ab-run.ps1`, `fg-chain.ps1`, `fg-chain2.ps1`, `fg-gate-test.ps1`, `fg-frame-metrics.py`, `fg-align.py`, `fg-ramp.py` | measurement harness (per-capture CSV pairing, in-world readiness on a rotated log, PrismLauncher env fix, fail-fast chain, public-config gate validation, image metrics, SSD subpixel alignment with selftest, ramp buckets with counts) |

Not touched: `dx12_rt_scene.cpp`, `rt_shadow_bytes.h` / `rt_sun_cone_hlsl.h`,
`fsr_ray_regeneration.cpp`, `fsr4_upscale.cpp`, `dx12_surface.cpp`, and the instance
`rt_sun_angle` / `rt_samples` keys (pinned by the lead).

## 11. Runbook: what was executed, and how to reproduce it

**Executed in the measurement window** (instance config pinned; `pauseOnLostFocus` disabled
for capture work and restored afterwards):

| arm | env | what happened |
|---|---|---|
| C `C-fgoff` | `DX12_FG_TRACE=3` | rendered anchor, 6 still + 14 motion captures, no-FG run |
| A `A-onlygen` | `TRACE=1;ONLY_GENERATED=1` | all-interpolated arm, 6 still + 14 motion |
| F `F-ramp` | `+ DX12_RT_DENOISE_MOTION_RESET=10 SOFT=5 COOLDOWN=2` | 1177 denoiser resets in 113 s, 6 still + 18 motion capturess |
| G `G-hold3` | F + `DX12_FG_RESET_HOLD=3` | threshold never crossed (peak maxPx 6.8) → hold fix unvalidated |
| B `B-jitoff` | `+ JITTER_MODE=1` | **not run**: A already measured at the ±0.010 px noise floor, so B cannot change the H1 verdict |
| D/E | `penumbra=30` / `rt_denoise=0` | **not run**: cross-run shadow-noise comparison is confounded by day/night drift (§4) |

Artifact lineage for the record: the runs measured `dx12native/out/dx12_mc.dll` =
804864 B, sha256 `BE6210CB…` (23:45), which is the merged tree (authored sun-cone HLSL) plus
the instrumentation listed in §7. After the runs, `dx12native/out/dx12_mc.dll` was updated to
805376 B, sha256 `75CE6294…` (00:11), which adds only `DX12_FG_INTERP_GATE_PX` (§9) and its
two stats fields — **not yet exercised in-engine**, default off.

Reproduction (each stage ~3 min including the ~2 min world load):

```powershell
powershell -ExecutionPolicy Bypass -File .\fg-chain.ps1                 # C, A, B, F, G
powershell -ExecutionPolicy Bypass -File .\fg-chain2.ps1                # F, G only (rerun)
# analysis
& $py fg-align.py C-fgoff-still-01.png A-onlygen-still-01.png            # H1 subpixel bias
& $py fg-align.py --selftest                                             # estimator proof
& $py fg-frame-metrics.py "C-fgoff-still-*.png" "A-onlygen-still-*.png"  # acuity per arm
& $py fg-ramp.py burst-F-ramp.csv                                        # H3 ramp buckets
```

Verdict rules used: H1 confirmed only if `|dx|` or `|dy| ≥ 0.15 px` on generated frames
(measured 0.010 px ⇒ refuted); H3 confirmed only if the post-reset buckets exceed the steady
bucket with n ≥ 3 per bucket (measured the opposite ⇒ not supported).

---
