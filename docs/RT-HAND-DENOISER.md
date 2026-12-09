# Hand denoiser stage for the DX12 RT shadow pipeline (`rt_hand_denoise`)

Status: **implemented, flag-gated (default off), measured.**
Target: Minecraft 26.3 / Direct3D 12 / Windows x64.

## Why

AMD's canonical FSR "Redstone" chain is

```
ray samples -> hand denoiser -> FSR Radiance Caching -> FSR Ray Regeneration
            -> FSR Upscaling -> FSR Frame Generation
```

Every stage was implemented **except the hand denoiser**: the raw 2-spp sun-cone
visibility mask went straight into AMD's ML denoiser, which then had to do 100 %
of the spatial+temporal work by itself. This adds the missing classical pre-filter
and feeds its output to Ray Regeneration, which is the order the architecture
expects.

## Architecture

```
dx12_rt_scene.cpp  rtDispatch            (unchanged, authored HLSL, spp=2, 1.5 deg cone)
      |  visibility RGBA16F @ render res
      v
rt_hand_denoise.cpp   PASS A  cross-bilateral spatial
      |                       weights = depth difference + depth-derived normal
      |                       (no signal-space term: a penumbra on ONE surface is
      |                        exactly what must be averaged)
      |  spatial R16F
      v
                      PASS B  temporal accumulation
                              reproject with the existing FSR4 camera MVs
                              3x3 neighbourhood colour clamp (TAA disocclusion rejection)
      |  history R16F ping-pong (2 textures, +1 frame of separation)
      v  R16F
fsr_ray_regeneration.cpp  signal input   (unchanged module, new caller wiring)
      v
composite -> FSR 4 upscale -> FSR FG -> HUD present callback      (order unchanged)
```

When `rt_denoise=0` the hand output is composited directly through the existing
R16_FLOAT composite pipeline, so the filter can be A/B'd against the raw mask on
its own.

Motion policy: a new backward-compatible stage id `NGX_MOTION_STAGE_HAND_DENOISE`
(= 2; 0/1 unchanged, arrays grew to `NGX_MOTION_STAGE_COUNT` = 3) makes a hard
renderer reset also drop this stage's history, and the graduated 32..64 px band
scales the maximum history weight (1.0 -> 0.5) instead of dropping it.

## Measured results

### Offscreen harness (real shaders + real AMD denoiser, fixed pose)

`rtHandDenoiseMeasureStandalone` in `dx12_mc.dll`; 1286x723, spp=2, 72 converged
frames, identical depth/MV/signal for every column. The noise region is a
constant-visibility (0.35) plateau; the raw stdev of 0.3375 matches the analytic
2-spp Bernoulli value `sqrt(0.35*0.65/2) = 0.3371`, which validates the synthetic
signal.

![raw | hand | hand+RR, same pose](rt-hand-measure-compare.png)

Left panel `raw` (coarse 0/0.5/1 speckle), middle `hand`, right `hand+RR`. The
fully shadowed band stays pure black and the fully lit band pure white in all
three: the filters remove variance without touching contrast.
`rt-hand-measure-zoom.png` is the same seam at 2x.

| path | stdev in shadow region | reduction vs raw | temporal crawl (mean &#124;dt&#124;) |
|---|---|---|---|
| raw mask | 0.3367 | — | 0.35173 |
| **hand only** | **0.0757** | **-77.5 %** | 0.04968 |
| raw + Ray Regeneration (today) | 0.1655 | -50.9 % | 0.08667 |
| **hand + Ray Regeneration (new)** | **0.0375** | **-88.9 %** | 0.01363 |

The hand stage makes AMD's denoiser **77.3 % cleaner** (0.1655 -> 0.0375) and
**84 % calmer** (crawl 0.08667 -> 0.01363) on identical input.

Anti-smear:

| probe | result |
|---|---|
| contrast kept, deep shadow (truth 0) | 0.0000 raw / 0.0000 hand / 0.0000 hand+RR |
| contrast kept, fully lit (truth 1) | 1.0000 / 0.9998 / 0.9998 |
| reprojection with matching 96 px MV | error 0.0421 vs 0.0390 at rest -> history is reused, not discarded |
| stale history (96 px MV, static scene) | error 0.0439 at f1 -> 0.0391 by f8 (rest level) -> rejected, no sustained ghost |

The depth step between the plateau and the ground is what keeps the 0.35 plateau
from bleeding into the fully shadowed ground: the deep-shadow mean stays at
exactly 0.0000.

### Does it buy back a halved ray budget? (`rt_samples=1`)

Same pose, same 72 converged frames, only the sample count changes:

| signal | stdev | vs `raw 2spp` |
|---|---|---|
| raw, 1 spp | 0.4768 | +41 % (worse) |
| raw, 2 spp | 0.3375 | — |
| **hand filter, 1 spp** | **0.1173** | **-65.2 % (better)** |
| hand + RR, 2 spp | 0.0376 | -88.9 % |
| hand + RR, 1 spp | 0.0574 | -83.0 % |

Honest verdict:

* **`rt_samples=1` + hand filter is decisively better than `rt_samples=2` raw**
  (0.1173 vs 0.3375, -65 %) — so the filter more than pays for halving the rays,
  and it even beats today's *denoised* path (`raw+RR` = 0.1658).
* It is **not** free at the very end of the chain: at the fully denoised output,
  1 spp stays 53 % noisier than 2 spp (0.0574 vs 0.0376). The residual is real
  and visible as a slightly finer grain, not as shimmer.
* So: "1 spp + hand ≈ 2 spp raw" — **true, comfortably**. "1 spp + hand ≈ 2 spp
  hand+RR" — **false**; 1 spp is a quality regression relative to the shipped
  chain, and should be treated as a performance lever for low-end GPUs, not as
  a free swap.

### In-engine

`rt-hand ok #N` every 600 frames while the camera metric also resets:

```
rt-hand ok #5400: in=1286x723 out=1286x723 fmt=R16_FLOAT spatial=3x3
  depth=REAL(1286x723,R32F) mv=REAL(1286x723,R16G16F) historyMax=0.77
  relax=1.00 frame=5400 resets=4(external-motion=3) motion: maxPx=5.9
```

Fast-motion frames from the same session (the shared metric, 64 px threshold):

```
ngx-motion: stage 2 resets history - maxPx=246.0 p99Px=221.8 (threshold 64.0 px, reset #14)
ngx-motion: stage 2 resets history - maxPx=148.9 p99Px=143.7 (... reset #16)
ngx-motion: stage 2 resets history - maxPx= 74.0 p99Px= 71.3 (... reset #18)
rt-hand ok #9600: ... resets=19(external-motion=18)
```

So a 246 px/frame event (3.8x the threshold) drops the hand history immediately,
and 18 of 19 resets over the run came from the shared policy rather than from
resizes.

No regressions (all unchanged from before this stage):

```
rt-shadow ok #5400: 1286x723 ... shader=authored spp=2 sunAngle=1.50deg
rt-denoise ok #5400: in=1286x723 out=1286x723 fmt=R16_FLOAT signal=specular-occlusion
[dx12-fsr] blit-path dispatch ok #6000: src=1286x723 out=1920x1080
[dx12-fg] stats: ... uplift=2.00x ... hudRoute=callback
```

Flag 0 (`rt_hand_denoise=0`): **0** `rt-hand` lines in the native sink and 0
hand lines in `latest.log`; Ray Regeneration falls back to
`in=RGBA16_FLOAT(raw mask)`.

## What it does and does not fix

Fixes: residual stochastic sun-visibility noise and shimmer at render
resolution, and the temporal crawl of that noise. It also makes the existing
2-spp signal behave like a much higher sample count, which is what would allow
`rt_samples=1` to be considered as a performance lever (measured above: the hand
filter turns a 1-spp signal into something 65 % cleaner than the 2-spp raw mask,
though still 53 % noisier than the full 2-spp denoised chain).

Does **not** fix, and cannot:

* **Entity / particle / hand / animated-geometry ghosting.** Minecraft motion
  vectors are camera-only, so this stage (like every MV-based TAA) has no
  information about them. Known and mitigated elsewhere.
* **Frame Generation interpolating shading discontinuities.** FG interposes
  frames between two real ones; a pre-filter cannot change what it is given.
* **Detail invention.** The signal is a single-channel visibility mask with no
  albedo/radiance input; the filter can only average samples, never recover
  information the rays did not sample.
* **Shadow softness physics.** Penumbra width still comes from the authored
  sun-cone HLSL (`rt_sun_angle`); this stage only removes variance inside it.

## Config

| key | type | default | meaning |
|---|---|---|---|
| `rt_hand_denoise` | 0/1 | **0** | enable the classical pre-filter (requires `rt_shadows=1`) |
| `rt_hand_denoise_strength` | 0..100 | **60** | spatial radius (`>=70` -> 5x5, else 3x3) and max history weight (`0.50 + 0.45 * s`) |

Native env overrides (read once, for A/B without touching the config):
`DX12_RT_HAND_DENOISE`, `DX12_RT_HAND_STRENGTH`.

## Files

New:
* `dx12native/native/src/rt_hand_denoise.{h,cpp}` - runtime (pipeline, dispatch, logging)
* `dx12native/native/src/rt_hand_denoise_measure.cpp` - offscreen measurement harness
* `dx12native/native/src/rt_hand_denoise_detail.h` - internal shared declaration
* `dx12native/native/src/jni_bridge_rt_hand.cpp` - JNI entry points

Modified:
* `dx12native/native/src/ngx_dlss_render.{h,cpp}` - `NGX_MOTION_STAGE_HAND_DENOISE` = 2
* `dx12native/native/src/fsr_ray_regeneration.{h,cpp}` - `rtDenoiseOffscreenDispatch` (measurement entry point)
* `dx12native/native/CMakeLists.txt`
* `dx12port-loom/.../config/Dx12Config.java` - 2 keys, fields, accessors, load/save, log line
* `dx12port-loom/.../dx12/Dx12Native.java` - native declarations
* `dx12port-loom/.../dx12/Dx12RtShadowDriver.java` - hand texture, pass ordering, RR hand-off, composite fallback
