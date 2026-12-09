# AMD FSR Ray Regeneration: why the resolved mask was ~0, and what shipped

Date: 2026-12-09. Client: DX12-26.4 (Minecraft 26.4, DX12). Scope: `fsr_ray_regeneration.cpp`,
`rt_gbuffer.cpp`, the harness. **Verdict: `rt_denoise=0` is the shipped default.** The
mechanism below is proven with numbers, and the denoiser cannot be used the way it was
being used without one more stage (see "What enabling would need").

## The mechanism (measured, not inferred)

`FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY` has a documented contract
(`ffx_denoiser.h`): input = **ray hit distance** (`FP16_MAX` = fully exposed), output =
visibility in [0,1]. The prepare pass encodes our binary sun mask correctly
(`vis * 65504`), and a new probe reads the bound resources back to prove it. The defect is
the **linear depth guide**:

1. Minecraft renders **reversed-Z**: a sky pixel (no geometry) keeps depth **exactly 0**
   (the raygen already documents this: `rt_sun_cone_hlsl.h:177`).
2. The prepare computed `linearDepth = curClip.w` by pushing that 0 through the inverse
   view-projection. With this frame's finite far plane that reconstructs the **far-plane
   point**, so sky texels got `linearDepth ≈ 1024`, not "no surface".
3. 1024 is **inside** `linearDepthBounds = [0.05, 2048]`, so the denoiser tried to denoise
   the sky as a surface 1 km away. It returned **0** for those texels.
4. In the measured views the set of `raw = 1` pixels *is* the sky (the ground is shadowed
   by the RT mask), so the resolved mask collapsed to 0 and the composite multiplied the
   whole frame by `1 - 0.55 ≈ 0.45`: the ~35 % darkening.

Proof from the in-engine probe (`dll-diag.log`, `rt-probe`, bench tag `fix2`):

```
rt-probe legacy/visibility 857x482 frame=1061 reset=0
  signal min=0.0000 mean=3516.13 max=65504.0000 zero=94.3% one=5.7%
  output min=0.0000 mean=0.0002 max=1.0000 zero=99.8% one=0.0% mid=0.2%
  depth  min=0.9588 mean=59.04 max=1024.0001
  LIT  n=5.4%  out=0.0032 depth(mean=956.48 min=3.92 max=1024.00) near<=64=1.1% far=98.9%
  DARK out=0.0000 depth(mean=8.08)
```

The lit pixels are 98.9 % far-field (>64 blocks, mean 956) and the denoiser returns
0.0032 for them. Offscreen, the same code path with `linearDepth ≈ 1` denoises normally
(noise std 0.500 → 0.224, −55.2 %).

Falsifiable unit test added to the standalone smoke test (`rtDenoiseSmokeTest`): a
synthetic "sky over geometry" scene, depth exactly 0 in the top half. Before the fix the
sky could not be expressed at all; after the fix:

```
SKY{sky_out=0.9986 ground_out=0.5012}  -> PASS
LIT out=0.9987 (100% of sky)   DARK out=0.0036
```

This confirms AMD's documented passthrough: absolute linear depth outside
`linearDepthBounds` ⇒ hit distance converted to visibility (`FP16_MAX → 1`).

## The fix that was kept

* `fsr_ray_regeneration.cpp` prepare: sky (`raw depth == 0`) now writes
  `linearDepth = 0` (and `prevLinZ = 0`), i.e. the "no surface" sentinel the contract's
  passthrough is for — instead of the far-plane distance.
* `rt_gbuffer.cpp` prepare: same rule for the shared G-buffer path.
* **Second real bug fixed:** the normal "face the camera" test mixed camera-relative
  world space (`P`) with the absolute camera position (`gCameraPos - P`). Both prepare
  paths now use `-P`. Measured: mean `N·L` **0.314 → 0.557**, positive fraction
  **59.8 % → 91.9 %**.
* `rt_gbuffer.cpp`: added the missing `rebindOwnDrawState` (audit finding S1 — the pass
  left its heap/root signature/PSO bound for later draws).
* Diagnostics: `rtDenoiseProbeStats()` reads back the signal, output, depth, normals,
  motion and raw depth, prints the dispatch descriptor, cross-tabulates lit/dark texels
  against depth and writes `rt-probe-{signal,output,lindepth,rawd}.pgm`. Called from the
  existing radiance-stats JNI so the harness records it in `bench/inproc-*.json`.

## What the fix changed in-engine — and why it is not enough

With the sentinel in place (bench tag `probe3`, `rt_denoise=1`):

```
signal zero=67.5% one=32.4% max=65504
depth  zero=27.2% max=1002.44
LINZ0  n=27.2% out=0.5354 sig=65471 lit=100.0%
RAWSKY n=27.2% out=0.5354 sig=65471 lit=100.0%
mask resolved 0.148..0.171   (raw 0.315)
image mean   0.3477
```

The sky's output moved from **0.000 → 0.535**, but it is a **noisy 0/1 field**
(~60 k texels at 1.0, ~58 k at 0.0 — no parity/block structure), not the clean 1.0 the
same input produces offscreen (0.9986). So the documented passthrough is not delivered
reliably through the in-game dispatch, and the resolved mask still does not look like the
raw/hand mask. Shipping that would trade a dark image for a shimmering sky.

## Shipped state

`rt_denoise=0` (the Java default was already 0; the instance and harness "shipped"
profiles were forcing 1). Everything else unchanged:
`render_scale=67, hud_native=1, rt_shadows=1, rt_samples=4, rt_sun_angle=0.267,
rt_denoise=0, rt_hand_denoise=1, gbuffer=0, amd_fg=0, rt_nrc=0, dx12_bench=0`.
Client left in-world. Baseline re-recorded with `-UpdateBaseline`.

### Before / after (harness, same pose where paired)

| leg | tag / time | rt_denoise | fps | raw | hand | resolved | image mean |
|---|---|---|---|---|---|---|---|
| baseline (old pose) | base720 18:31 | 1 | 119.36 | 0.244 | 0.244 | **0.000** | **0.2133** |
| raw reference (old pose) | raw720 11:33 | 0 | 119.60 | 0.245 | 0.244 | n/a | **0.3341 (+56.6 %)** |
| sky fix, denoiser on (pose B) | skyfix 19:03 | 1 | 119.39 | 0.211 | 0.211 | 0.001 | 0.2252 |
| same pose, raw | rawref 19:05 | 0 | 119.37 | 0.211 | 0.211 | n/a | **0.3241** |
| **shipped / re-baselined** | **final 19:09** | **0** | **119.49** | **0.211** | **0.211** | n/a | **0.3233** |

Paired at pose B: denoiser on 0.2252 → off **0.3233** (+43.6 % brighter). fps unchanged
(119.4 ± 0.1). The fixture's camera rotation drifted between 18:31 and 19:03 (another
agent had the client), so only the same-pose pairs are directly comparable; the re-baseline
is at the current fixture pose.

## What enabling the denoiser would need

1. **A resolve pass that owns sky/out-of-range texels** — write the raw mask for
   `linearDepth` outside the denoiser's range instead of trusting its passthrough (the
   offscreen path honours it, the in-game dispatch does not).
2. **Correct per-texel linear depth** — done here (view-space z, 0 sentinel for no
   surface). The sky was the biggest single contributor to the zero output.
3. **A real radiance contract** — the P2 `direct-diffuse` path still reads all-zero
   radiance (`gbuffer=1` no-op): its prepare gets `albedo * N·L ≈ 0` from the shared
   G-buffer. That path needs a live, correctly-oriented normal/albedo source before it can
   be evaluated.
4. Verify per-texel in-engine with `rtDenoiseProbeStats` (added) at both a sky-heavy and a
   terrain-lit pose; the offscreen smoke test is necessary but not sufficient (it passed
   while the in-game path failed).

Separate observation (not touched): in every measured view the raw RT mask marks nearly
all terrain as shadowed (the lit set is the sky), ~0.21–0.32 mean. The composite therefore
still darkens the ground by up to 0.45 even with `rt_denoise=0`. That is the RT sun
visibility itself, not the denoiser, and deserves its own pass.
