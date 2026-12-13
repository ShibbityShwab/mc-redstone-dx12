# NRC GI composite — visual integration status (2026-12-09, v2)

**Verdict: not shippable. `rt_nrc` stays 0. No improvement is claimed, because no
valid measurement of the image was obtained — and one measurement that *was*
obtained says the albedo path does not do what it must.**

---

## 1. What was built

The prediction is no longer added on top of the tonemapped colour. It is applied
in place of a fraction of the existing lighting, in linear light, with a
silhouette-aware bilateral upsample and a measured (not guessed) conversion into
scene units.

### Native (`dx12native/native`)

`shaders/nrc_gi.hlsl` — two new entry points, all seven compile clean with the
same `dxc -T cs_6_5 -HV 2018 -O3` arguments the runtime uses:

| entry | job |
|---|---|
| `NrcEmitGrid` (extended) | additionally writes two per-cell tables: `GridGeom` (world position + unit normal, 2 records/cell) and `GridVis` (one traced sun-visibility ray per cell) |
| `NrcGiCalib` (new) | 16 groups × 256 threads; per-frame sums used to *measure* the illuminant and the scene-unit conversion, plus the per-region evidence numbers |
| `NrcGiModulate` (new) | full-resolution: bilateral upsample of the quarter-res prediction, per-pixel albedo, tonemap-aware terms, debug views |

`src/nrc_gi.{h,cpp}`, `src/jni_bridge_nrc.cpp` — SRV `t2` = scene colour copy
(RGBA8_UNORM), UAVs `u12/u13/u14/u15` = `GridGeom` / `GridVis` / `GiCalib` /
full-res composite-term texture; `NrcGpuParams` 240 B → 272 B (`Misc3/4/5`);
readback extended with the 16×20 calibration partials and the host-side
reduction; `gi f=` log line; `displayGamma`, `giFraction`, mask tolerances,
`albedoPrior`, `debugView` 0..7 config.

The `ffxDispatch` guard is untouched: `bindOurs()` is still re-issued after the
provider dispatch, and the two new passes run after that re-bind.

### Java

`Dx12RtShadowDriver`: the NRC composite shader is rewritten to evaluate
`out = scene*(1 - giFraction*gain*mask) + prediction*albedo*gain*mask` in linear
light (`pow` out, `pow` back in, gamma from `Misc.x`); a full-resolution
`nrcGi` RGBA16F target is allocated and passed; the `{3,3,3}` root signature is
kept; new knobs are live-tunable through the existing `nrc_live=1` poller.
`Dx12Config`: `nrc_gi_frac`, `nrc_mask_depth`, `nrc_mask_normal`,
`nrc_display_gamma`, `nrc_albedo_prior`, `nrc_debug_view` 0..7, and `nrc_gain`
redefined as the calibrated blend (0 = image untouched, 100 = calibrated), not
the old "albedo × gain" multiplier.

### Correct composite, stated

```
out_display = encode_gamma( decode_gamma(scene) * (1 - giFraction*gain*mask)
                            + prediction * albedo * ratio * gain * mask )
ratio = giFraction * Σ scene_luma / Σ (prediction*albedo)_luma   (measured/frame)
```

The prediction is therefore applied **in place of** a fraction of the lighting,
not on top of it: at gain 0 the output is the untouched image, and the mean added
light equals the mean removed light by construction, so the term cannot brighten
or darken the frame as a whole — only move light around.

Tonemap: the "invert the tonemap for the addition" option was taken (the
preferred "add before tonemapping" is unreachable — this composite runs after the
whole world render, whose shaders have already encoded the RGBA8_UNORM target).

Debug views, all through the same composite shader (`GiTex.a = 0` shows the value
alone): 1 prediction, 2 albedo, 3 masking weight, 4 raw bilinear prediction (the
old behaviour), 5 GI term, 6 surface normal, 7 sun visibility.

---

## 2. What was measured

One launch, fixed pose, `rt_nrc` live-toggled, 2,089 NRC frames, cache trained
from scratch. The pipeline is healthy:

```
nrc diag: counters=225954/1965 canary=0xc0ffee | heldout relL1=0.9920 ...
gi f=2089 gain=1.50 frac=0.35 mode=0 | ratio=0.1262 kAmb=0.2364 kSun=0.0138 n=225414
  | term/scene flat=0.195/0.095 sh=0.430/0.126 side=0.447/0.265 corner=0.540/0.185
  | sceneLit=0.095 sceneSh=0.106
```

- Stage D2 runs every frame, `ratio` and the illuminant are measured, no
  `composite pipeline creation failed`, no `NRC DISABLED`, 0 `DEVICE_HUNG` /
  `DEVICE_REMOVED` (the only such strings in `dll-diag.log` belong to the
  standalone `nrc-gi-selftest` host, not the client).
- No regression elsewhere: `rt-hand ok … 1286x723`, `rt-denoise ok … 1286x723`,
  `rendered=535 presented=1067 in 5.0s … uplift=1.99x hudRoute=callback`.

### Why there is no image evidence

1. **The captures are not the game.** `nrc-capture.ps1` raises the window with
   `SetForegroundWindow`, which the Windows foreground lock refused: most shots
   are of this DSH browser window (all the debug views are byte-near-identical,
   mean luma 114.6). The two that did show the game show *different screens*
   (`Friends List` modal then the `Game Menu`), because the user was operating
   the machine. No A/B pair exists.
2. **The cache did not converge in this session**, so even a valid pair would
   have measured an untrained predictor: `held` went 0.83 → 0.62 (f=409) → 1.04
   (f=2009), `drift` 0.08 (vs 0.033–0.058 in the converged runs). Sun at
   `sunY=0.951` (near zenith) — a different regime from the converged runs.

### The one measurement that does bear on the design

`kSun = 0.0138` (initial 0.55) with mean linear scene luma **0.101 on the cells
classified sun-visible and 0.129 on those classified sun-occluded**. The
visibility probe produces no positive separation between lit and shadowed
up-facing surfaces in this frame, so the illuminant calibration collapses to
ambient-only and

```
albedo = scene_linear / (kAmb * skyView)   ∝ scene
```

i.e. the per-pixel albedo degenerates into a re-parameterisation of the image it
is supposed to modulate. When that happens `prediction * albedo` becomes a
multiplicative modulation of the scene rather than albedo-modulated irradiance —
the *same class of defect* as `nrc_albedo=60`, just less obviously constant.

Two candidate causes, not separable without one controlled run: the per-cell
`SunVisibility` ray is wrong (inverted / mis-scaled), or the up-facing population
at this pose is dominated by cells the ray classifies identically. Either way
this must be resolved before the albedo term can be defended.

---

## 3. What would be needed

1. A controlled measurement window: fixed pose, game **paused** (no menu
   navigation, no user input), window guaranteed foreground — or capture via
   `PrintWindow`/`CopyFromWindow` instead of `CopyFromScreen`.
2. A converged cache at the measured pose (`held relL1` ≲ 0.25) before any A/B is
   taken — with the target-drift floor reported alongside.
3. The visibility probe verified first via debug view 7 on that fixed pose; until
   `kSun` is meaningfully positive, the albedo term is not doing physical work.
4. Real material albedo from a G-buffer (or a per-block lookup). Every albedo
   this client can synthesise is either constant (the original defect) or a
   ratio of the rendered colour (circular). That remains the structural blocker.

## 4. Repo state

- Source tree: builds clean (native `ninja` + `gradlew build`); HLSL entry
  points all compile.
- `dx12native/out/dx12_mc.dll` has been restored to the **user-verified** binary
  (`sha256 5044F1F7…`, 1,017,856 B) exactly as it sits in the instance, so a
  `-SkipBuild` deploy reproduces the build whose RT shadows were verified.
- The tree contains one fix **not** present in that binary: the bilateral weight
  now uses the plane-distance test (`dot(P_nbr - P, N)`) instead of a relative
  view-distance difference, which otherwise rejects grazing ground near the
  horizon. With `rt_nrc=0` the NRC stage is inert, so this cannot affect the
  shipped image.
- `gl4dx12.properties` (now `redstonerender.properties`) ends at `rt_nrc=0`, `nrc_live=0`, with the RT shadow
  config exactly as specified (`rt_shadows=1 rt_denoise=1
  rt_denoise_penumbra=0 rt_hand_denoise=1 rt_hand_denoise_strength=60
  rt_sun_angle=1.5 rt_samples=2`).
- RT shadow files were not touched.
