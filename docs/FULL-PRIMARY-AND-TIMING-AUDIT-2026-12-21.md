# Full-primary preview quality/cost audit + world-subpass GPU timing gap (2026-12-21)

Status: **read-only audit, report only.** This unit made no product-code, test, config, shader,
instance, client or GPU change; it did not launch, stop, deploy or GPU-test the live client. The
only write is this new document.

Snapshot: `main` at `026d36e`, clean at the start of the audit. Other agents were editing LOD Java
and the NRC-only path-signal path while this audit ran, so the working tree was dirty by the end
(`Dx12LodRenderer`, `LodRegionCache`, `LodVoxelCache`, `Dx12PathTracePass`, `PathTracePreviewModesTest`,
`state.rs`, `path_trace.rs`, `rtpso.rs`, `rt_path_trace.hlsl`). **All source line numbers below are
pinned to `HEAD 026d36e`** (read with `git show HEAD:<path>` where the working tree had concurrent
edits). Evidence JSONL/PNG files under `docs/evidence/` and `bench/` were not modified by anyone
during the audit except as already recorded.

---

## 0. Executive summary

1. **The previously reported "denoise costs +3.9 ms, auto exposure +0.8 ms" is not supported by the
   existing timing rows.** In the only three timing captures the step attributed to denoise
   (`fleet-full-primary-timing-autonodenoise` → `fleet-full-primary-timing-auto`) also doubled the
   path-traced TLAS geometry (`sections 517→973`, `tris 1,019,676→2,099,754`, +106%), and the
   +3.927 ms whole-frame delta is almost entirely inside the `path_trace` span (+3.807 ms). That span
   wraps only the native DXR dispatch (`renderer/crates/native/src/state.rs:4529-4543`), not the
   Java preview pass where the denoise shader runs. The uninstrumented residual
   (`gpuFrame − Σ labelled pass means`) is **0.545 / 0.725 / 0.722 ms** across the three rows —
   flat across the auto-nodenoise → auto+denoise step. Treat +3.9 ms / +0.8 ms as unverified upper
   bounds from a confounded, single-run-per-variant experiment, not as measured costs.
   The real measured cost in those rows is the path-trace stack itself: `path_trace + path_trace_rr +
   nrc_update` = **93.1–93.9 %** of the GPU frame.
2. **Full-primary remains opt-in experimental, not a default-look candidate.** Auto exposure and the
   guide-edge 3×3 filter clearly fix the old crush-to-black and reduce speckle, but the captures still
   show hard/ragged silhouettes, black holes and fragmentation in water, residual speckle, and the
   absence of carrier-class content (real entity meshes, clouds in the path sky, vanilla
   normal/roughness). Keep guided as the shipped default.
3. **Bounded, non-colliding next steps are mostly zero-code measurements plus Java-only changes
   after the current `Dx12PathTracePass` worker lands** (no HLSL/ABI edits now): re-baseline cost at
   fixed geometry; compute auto exposure once per frame instead of once per pixel; per-pixel history
   validity (coverage/guide gate) and clamp experiments; temporal exposure smoothing; then optional
   look defaults (Reinhard is the best-balanced of the existing captures).
4. **World-subpass timing mapping is correct and matches the 26.4 bytecode labels; the absent six are
   mostly structural on the DX12 backend, not missing hooks.** `world_sky` is now observed
   (0.033/0.036 ms), confirming the selector path works beyond `world_raster`. But 26.4 registers the
   `Clouds` frame-graph pass only when `GameRenderer.useImprovedTransparency()` is true, and the
   DX12 `GameRendererOitMixin` forces that to false — on the classic path clouds are drawn inline
   inside the `Main` pass (`world_raster`) instead. `water mask`, `see through` and
   `always-on-top depth` are OIT-feature streams that a plain classic forest pose does not submit;
   `Outline` needs a glowing entity; `Always on top features` needs always-on-top features/gizmos.
   The largest timing gap for this audit is elsewhere: **the full-primary preview's own two passes
   have no GPU label at all**, so preview cost cannot be isolated from pass rows.

---

## 1. What the full-primary path actually does (code facts)

All line numbers are `HEAD 026d36e`.

### 1.1 Reconstruction, guide and emission

`Dx12PathTracePass.FULL_PRIMARY_PS` (`java-mod/.../Dx12PathTracePass.java:450-639`):

```
diffuse  = diffuseAlbedo * (NonNeg(DirectDiffuse) + NonNeg(IndirectDiffuse))
specular = specularF0RGB  * (NonNeg(DirectSpecular) + NonNeg(IndirectSpecular))
covered  = diffuse + specular
sky      = NonNeg(DirectDiffuse.rgb)            // guide sentinel 0
radiance = covered ? covered : sky              // then optional 3x3 denoise
radiance += NonNeg(PrimaryEmission.rgb)         // t6, before exposure
```

- **Guide**: `PrimaryGuide` t5 is an RGBA8_UNORM copy of native u6 (`rgb` = linear diffuse albedo
  8-bit, `a = 128 | round(F0*127)`; `a = 0` = sky/uncovered). RGB F0 comes from `PrimarySpecularGuide`
  t8 (RGBA16F copy of native u9, sqrt-encoded). Fallback is scalar legacy alpha / scalar F0.
- **Emission**: `PrimaryEmission` t6 is an RGBA16F copy of native u10, added linearly before exposure.
- **History**: `FULL_PRIMARY_HISTORY_PS` (`Dx12PathTracePass.java:646-658`) adds t7 and:
  `ch = clamp(history, current*0.75-0.02, current*1.25+0.02)`, `current = lerp(current, ch, 0.65)`.
  There is no coverage or guide validation of the history sample and no motion reprojection.
- **Denoise**: `DenoiseFullPrimary` (`Dx12PathTracePass.java:568-597`) reconstructs all eight
  neighbours with the same re-apply formula and weights them only by the decoded first-bounce guide:
  `w = exp(-(|dAlbedo|² + 2|dF0|²) / (2·0.12²))`, skipping a neighbour whose coverage flag differs.
  The centre keeps weight 1; the result is `sum / max(weightSum, 1e-5)`. It never looks at radiance
  and has no normal/roughness or depth input.
- **Tone-map**: `TONEMAP_FULL_PRIMARY_TEMPLATE_PS` (`Dx12PathTracePass.java:669-769`) reads the
  RGBA16F linear buffer at t0, multiplies by `FullPrimaryAutoExposure()` (default on) and manual
  `DX12_PT_FULL_PRIMARY_EXPOSURE`, then ACES (default) or Reinhard, then one sRGB encode.
- **Auto exposure** (`Dx12PathTracePass.java:696-751`): **every tone-map pixel** evaluates the same
  8×8 stratified grid of 64 `LinearColor.Load` points; luminance is clamped `[0.01, 64]`, samples
  with `lum <= 0.75` are used when at least 8 remain, `avgLum = exp(mean(log(lum)))`,
  `gain = clamp(key / max(avgLum, 0.01), 0.05, 8.0)`, key default `0.10`. It is deterministic and
  spatially uniform but has **no temporal term and no logging/readback of the computed gain**.
- **History gate** (`historyContinuous`, `Dx12PathTracePass.java:1487-1505`): requires
  `historyValid`, same size/format/mode, `frameIndex == last + 1`, and **exact float equality** of
  camera position, right/up/forward basis and tan-half-FOV. Any camera movement, bob/FOV change or
  dropped frame takes the history-less path and re-seeds the ping-pong buffer.
- **Path tracer itself**: one path per pixel, up to 2 continuations (`PathParams.x = 2.0`, set in
  `writeConstants`; HLSL `maxBounces = clamp(int(PathParams.x), 0, 4)` at
  `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:2585`), firefly clamp 64. Primary rays go through
  the **jittered/bobbed inverse view-projection** captured by `DlssFrameCapture` (HLSL raygen
  `rt_path_trace.hlsl:2177-2221`), so FSR4 subpixel jitter is present; the frame salt is included in
  the RNG. The header still calls temporal accumulation "a future path-history texture; this pass is
  one path per pixel" (`rt_path_trace.hlsl:97-98`).

### 1.2 What the path carries vs what "no carrier" drops

The docs in `PATH-TRACE-PREVIEW-MODES.md` §3 say "raster texture detail (per-texel maps are not in the
path guide either)". As of this snapshot that is **only true for normal/roughness-style per-texel
maps, not for base colour**:

- `rt_path_trace.hlsl:1314-1326` (`ResolveHitSurface`) = `LoadMaterial` → `ResolveAtlasAlbedo`
  (`:866-873`, samples the stitched block atlas t11) → `ApplyLabPbrTextures` (`:1094-1144`, `_s`/`_n`
  sidecars only when a pack supplies them). `rt_path_trace.hlsl:2561` sets
  `primaryDiffuseAlbedo = albedo` after all three, and the guide written to u6 is that 8-bit sampled
  albedo. The captures visibly contain block textures, consistent with this.
- What is genuinely missing from full-primary because it ignores `SceneColor`:
  - **real entity/block-entity/held-item meshes** — only flat AABB proxies are in the main TLAS
    (`rt_path_trace.hlsl` header `:66-80`), so a close held item or mob is a large flat-coloured box;
  - **raster sun-shadow mask / carrier shading**, translucent carrier colour, any screen-space raster
    effects;
  - **normal/roughness maps for vanilla packs** — roughness stays block-average/heuristic and the
    denoiser cannot see a normal; LabPBR `_s`/`_n` only help when a pack supplies them;
  - **clouds/weather/ground bounce in the path sky** — `SkyRadiance()` is a single-scattering
    Rayleigh/Mie atmosphere plus sun disk/glow and night stars with explicitly "no clouds" (header
    `:93-96`); full-primary displays this sky, not the raster sky, so clouds that the raster renderer
    draws in the main pass are not visible in full-primary captures.
- Per-texel base albedo is sampled at lower LOD by ray footprint (`AtlasPrimaryFootprint`),
  passes through an 8-bit guide, and is re-applied once; that quantization is visible as slightly
  banded/soft block textures but is not the "no textures" failure older notes describe.

---

## 2. What the existing captures say about quality

### 2.1 Pixel statistics (computed from the committed PNGs; reproduces the FLEET-WAVE table)

Metrics are over all 2560×1440 pixels of the saved capture. `luma` = Rec.709 on the sRGB bytes;
`lapMean` = mean |4·L − N−S−E−W| (absolute Laplacian, 8-bit luma units); `fracLap>8` = fraction of
pixels whose Laplacian exceeds 8; `gradMean` = mean √(Δx²+Δy²). Laplacian/gradient are relative
noise/sharpness proxies, only comparable at matched tone-map and scene; they are not ground truth.

| capture | variant | mean RGB | median luma | p90 | p99 | dark <8 | clip ≥250 | lapMean | lap p99 | fracLap>8 | gradMean |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `fleet-full-primary-vanilla` | old R19: manual 1.0, auto off, denoise off | 52.13 | 15.19 | 160.34 | 220.44 | 22.08 % | 0.00 % | 3.580 | 48.06 | 7.05 % | 2.532 |
| `fleet-full-primary-manual-e2` | manual exposure 2.0, auto off, denoise default | 69.68 | 28.85 | 201.69 | 220.52 | 8.29 % | 0.00 % | 5.695 | 68.14 | 14.99 % | 4.064 |
| `fleet-full-primary-auto` | **new default** auto key 0.10, ACES, denoise 1.0 | 94.83 | 57.18 | 229.52 | 235.81 | 3.96 % | 0.24 % | 5.077 | 53.57 | 14.59 % | 4.586 |
| `fleet-full-primary-auto-k05` | auto key 0.05, ACES, denoise 1.0 | 72.25 | 32.96 | 202.61 | 219.52 | 7.00 % | 0.00 % | 3.864 | 44.72 | 9.76 % | 3.195 |
| `fleet-full-primary-auto-reinhard` | auto key 0.10, Reinhard, denoise 1.0 | 86.55 | 59.84 | 185.88 | 219.52 | 2.33 % | 0.00 % | 4.424 | 42.50 | 12.87 % | 3.519 |
| `…-timing-old` (bench png) | auto off, exposure 1.0, denoise off; 1.019 M tris | 52.05 | 15.01 | 160.34 | 220.52 | 20.09 % | 0.00 % | 3.824 | 47.61 | 8.24 % | 2.646 |
| `…-timing-autonodenoise` (bench png) | auto on, denoise off; 1.020 M tris | 94.31 | 58.32 | 228.95 | 235.52 | 4.60 % | 0.23 % | **7.871** | **78.20** | **24.97 %** | **5.740** |
| `…-timing-auto` (bench png) | auto on, denoise 1.0; 2.100 M tris | 91.54 | 53.55 | 230.09 | 236.45 | 5.72 % | 0.25 % | 5.068 | 54.62 | 14.39 % | 4.472 |

Interpretation, with the important geometry caveat:

- **Auto exposure fixes the crush-to-black**: at effectively the same ~1.02 M-triangle scene,
  old → auto-nodenoise moves mean 52.05 → 94.31, dark<8 20.09 % → 4.60 %, clip 0.00 % → 0.23 %.
  Pairwise image MAE is 43.14/255 (92.9 % of pixels change >2). This is the change the round-26
  slice was for. The actual GPU gain is not logged, so the predicted 4.0× cannot be confirmed from
  the screenshots.
- **Denoise is real and measurable at matched geometry/tone-map**: `fleet-full-primary-auto`
  (1.019 M tris, denoise on) vs `timing-autonodenoise` (1.020 M tris, denoise off) is an almost
  exact scene match. High-frequency energy drops: lapMean **7.871 → 5.077 (−35.5 %)**, fracLap>8
  **24.97 % → 14.59 %**, gradMean 5.740 → 4.586. Pairwise MAE is 8.04/255 with median 1 and p99 146
  — the filter changes only noisy/edge pixels, not global brightness. But **14.6 % of pixels still
  have Laplacian > 8 after denoise**, so residual speckle is substantial.
- **Reinhard is the better-balanced optional look**: vs ACES default at key 0.10, Reinhard has
  0.00 % clip (ACES 0.24 %), lower p90 (185.9 vs 229.5), higher median (59.84 vs 57.18), lower
  dark<8 (2.33 % vs 3.96 %) and lower lapMean (4.42 vs 5.08). Pairwise MAE ACES↔Reinhard is 19.73
  (94.7 % >2), i.e. a global look change, not noise. It is a legitimate default candidate only with
  owner visual approval.
- **Key 0.05 is too dark** (mean 72.25, dark 7.0 %); key 0.10 is the better current target for ACES.
  No key between 0.05 and 0.10 was captured.
- **Non-timing capture set has different scene sizes** (e.g. vanilla 1.445 M tris, e2 1.392 M,
  auto 1.019 M, k05 1.147 M, Reinhard 1.015 M), so comparisons across those rows are less clean
  than the two timing-matched pair above. Do not read small frame-time differences from the
  non-timing rows as shader costs.

### 2.2 Why it is still noisy

1. **One path per pixel, two continuations, 64 firefly clamp.** The four RR signals are the only
   stochastic radiance estimate; firefly clamping clips but does not remove variance. RR is an ML
   denoiser over albedo-free signals, not an unbiased converged integrator.
2. **The 3×3 filter only averages where the guide is nearly equal, and the guide includes the
   per-texel base albedo.** Inside textured dirt/leaves/water the 8-bit albedo differences between
   neighbouring texels can be 0.1–0.3, making `w = exp(-d²/(2·0.12²))` small. The pixels that most
   need denoising (textured detail areas) therefore get the least spatial averaging. Flat same-albedo
   surfaces benefit most.
3. **The history clamp is relative to the current noisy sample with only ±25 % (+0.02) range, before
   a 0.65 history weight.** Any fresh sample more than ~25 % away from the accumulated value clamps
   history to the boundary, so accumulation is a truncated EMA, not an average over the full
   history. A bright outlier can pull the result up for several frames
   (`lerp(cur, 1.25·cur+0.02, 0.65) = 1.1625·cur+0.013`), and the effective sample count stays
   small under large variance.
4. **Temporal accumulation exists only when the camera is bit-identical.** The exact float equality
   in `historyContinuous` means the committed captures (frozen camera, warm-up 120 frames) are the
   best case. Any pan/strafe — and in the user instance any view bobbing/FOV change — drops history
   and leaves one 3×3-filtered frame per frame. Expect visibly more noise in motion than any of
   these screenshots show. (`options.txt` in the factory instance has `bobView:false`,
   `fovEffectScale:0.0`; the live instance backup has `bobView:true`, so this matters in normal play.)
5. **The auto-exposure statistic itself is noisy and unsmoothed.** 64 point samples of a noisy
   linear buffer; the geometric mean is sensitive to samples crossing the 0.75 highlight cutoff
   (litCount changes discretely), and the gain has no temporal filter. With a static camera the
   gain can jitter frame to frame; bright sky is excluded by design, so the target is driven by
   the terrain cells only. This is a flicker risk rather than a static-capture noise contributor.

### 2.3 Why silhouettes/water are ragged and there are black holes

- **Coverage is binary at the guide level and the filter refuses cross-coverage neighbours.**
  `DecodeDedicatedGuide` sets `covered` from bit 7 of the guide alpha; `DenoiseFullPrimary` does
  `if (nCovered != covered) continue;`. A pixel whose 1-spp primary ray hits either sky or terrain
  gets no blend and no coverage fraction. With FSR4 jitter the same screen pixel can flip
  covered/uncovered across frames on an edge, so there is no stable sub-pixel coverage.
- **History does not know about coverage or material.** `FULL_PRIMARY_HISTORY_PS` reads the previous
  pixel's RGB at the same integer coordinate and clamps only by the current radiance range. With
  FSR4 jitter changing at edges, history can hold an uncovered (bright sky) sample at a pixel that is
  now covered (or the reverse). The clamp softens the mismatch but does not reject it; that can leave
  bright/dark fringes and ragged, shimmering silhouettes. Material differences across jittered
  neighbours have the same problem (history has no guide to compare against).
- **RR operates on the four signals, not on the coverage sentinel or the preview guide.** The
  dedicated guide gates the 3×3 filter only; the RR provider's spatial/temporal filtering can mix
  direct-diffuse radiance across a sky/terrain boundary before the preview ever sees it. There is no
  confidence gate around coverage edges or dielectric (water/glass) pixels.
- **Water/glass primary hits go through the same four-signal RR path** with a Fresnel split
  (`diffuseAlbedo = 1−F`, `F0 = F`) and no indirect continuation for dielectric entries. The auto
  capture shows the result: black mottled holes, cyan/blue fragments and torn edges across the
  water surface — much worse than the terrain. Whether this is raw transport or RR's response is
  not isolated by the existing captures. A zero-code A/B exists: `DX12_PT_RR_BYPASS=1` forces raw
  signals (see `rayregen.rs` decision table), but it also removes the main denoiser, so compare
  structure/black holes, not noise.
- **Proxies are flat AABBs.** The large beige polygon in the lower-right of the auto capture is a
  held-item/entity proxy box at close range; this is the "no carrier" look, not a denoiser artefact.
- **Sky is cloudless and near-white at the default key.** Auto exposure excludes samples above 0.75
  scene-linear; the ACES output sits around p90 229.5 and clips 0.24 % of pixels at ≥250. Reinhard
  avoids the clip.

### 2.4 "No carrier" is partly contract, partly stale documentation

Full-primary deliberately replaces the raster image, and current docs still describe an older
snapshot. For triage:

| Content | In full-primary today | Source |
|---|---|---|
| block base-colour texture | **present** via path atlas sample → 8-bit guide | `rt_path_trace.hlsl:866-873,1314-1326,2561` |
| LabPBR `_s`/`_n` per-texel roughness/F0/emission/normal | present when a pack supplies them; vanilla has none | `:1094-1144` |
| vanilla normal/roughness/AO, raster shadow mask | absent | guide carries only albedo + RGB F0 |
| real entity/block-entity/held-item meshes | absent; flat AABB proxies | HLSL header `:66-80` |
| raster sky, clouds, weather | absent; physical `SkyRadiance()` without clouds | `:93-96,1478+` |
| water/glass carrier colour | absent; dielectric path transport only | raygen dielectric branch |
| emission | present (u10/t6), added after denoise, before exposure | `rt_path_trace.hlsl:2706`, Java `:631-635` |

So "no carrier" is not primarily a texture problem any more; it is entities/held items, sky/clouds,
normal/roughness, and raster-only shading. Do not spend a texture-atlas port on this; it is already
there.

---

## 3. Cost audit: what the existing GPU-timing rows actually measure

### 3.1 The three rows, with geometry and pass sums

Source: `docs/evidence/fleet-full-primary-timing-{old,autonodenoise,auto}-20261221.jsonl`.
Same pose/camera (`20.17,70.24,-381.82`, yaw 45, pitch 0), max-quality all-on, `-GpuTiming`,
75 window frames, `anomalies=0`, all drop counters 0, same DLL hash `6b5251fd…`; jar hashes differ
per row (likely non-reproducible jar timestamps; not proven source-identical).

| row (environment) | rt sections / tris | fps | gpuFrame mean | p50 / p95 | path_trace | path_trace_rr | nrc_update | Σ labelled | residual (gpuFrame − Σ) |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| old: auto off, exposure 1.0, denoise off | 515 / 1,018,772 | 31.87 | 28.357 | 28.151 / 30.938 | 12.324 | 6.608 | 7.598 | 27.812 | **0.545** |
| auto on, denoise off | 517 / 1,019,676 | 30.69 | 29.175 | 28.435 / 35.723 | 12.854 | 6.629 | 7.674 | 28.450 | **0.725** |
| auto on, denoise 1.0 | **973 / 2,099,754** | 25.65 | 33.102 | 32.474 / 38.960 | **16.660** | 6.751 | 7.659 | 32.380 | **0.722** |

Deltas:

- old → auto-nodenoise: tris +904 (+0.1 %), gpuFrame **+0.818 ms**, path_trace **+0.530 ms**,
  RR +0.021, NRC +0.076, residual +0.181.
- auto-nodenoise → auto+denoise: tris **+1,080,078 (+105.9 %)**, gpuFrame **+3.927 ms**,
  path_trace **+3.807 ms**, RR +0.122, NRC −0.015, residual **−0.004 ms**.

### 3.2 Why the "+3.9 ms denoise / +0.8 ms auto-exposure" attribution is wrong or unproven

1. **`path_trace` wraps only the native DXR dispatch.** `state.rs:4529` begins `GpuPass::PathTrace`
   immediately before `redstone_rt::path_trace::dispatch(...)` and `state.rs:4543` ends it right
   after. The Java full-primary preview is recorded later by `Dx12PathTracePass.run`
   (`Dx12PathTracePass.java:1961-2014`) as two separate render passes (composite/history to RGBA16F,
   then tone-map to the display colour target). Those `dx12BeginRenderPass` calls pass no descriptor
   label, so `Dx12CommandEncoderBackend.timingScopeForPassLabel(null)` returns 0
   (`Dx12CommandEncoderBackend.java:437-455`) and no timestamp is recorded for either preview pass.
   The denoise and auto-exposure shader work is therefore **not inside `path_trace` and not in any
   other label**; it can only appear in the whole-frame residual.
2. **The residual does not move when denoise is turned on** (0.725 → 0.722 ms). If the preview
   passes cost ~3.9 ms of GPU time on the same submitted list, `gpuFrame − Σ labelled` would rise
   by about that amount. It does not. That is consistent with the preview being cheap-ish (all
   point loads heavily cached, 3.7 M pixels at 2560×1440) or with a timing artefact, but it flatly
   contradicts a 3.9 ms preview cost. The +3.807 ms `path_trace` move is instead accompanied by
   +1.08 M triangles (+106 %), a direct DXR traversal cost driver.
3. **The old → auto-nodenoise +0.818 ms is also not localised to auto exposure**; 65 % of it is in
   `path_trace` (+0.530 ms) although auto exposure only runs in the uninstrumented tone-map pass
   and the triangle count changed by only 0.09 %. It may be real (an extra full-screen 64×-load/log
   pass is not free), or run-order/clock/session drift: the three rows are single runs, not repeated
   or counterbalanced (timestamps: auto+denoise 03:34:23Z ran **before** old 03:35:20Z and
   auto-nodenoise 03:36:17Z), and the jars differ.
4. **The real measured cost is DXR + RR + NRC.** In all three rows
   `path_trace + path_trace_rr + nrc_update` = 26.53/28.36 = **93.6 %** (old),
   27.16/29.18 = **93.1 %** (auto-nodenoise), 31.07/33.10 = **93.9 %** (auto+denoise).
   Any full-primary look-dev that does not also reduce those three cannot move the frame much.

**Conclusion:** do not change denoise/auto-exposure defaults or spend a worker on optimizing the
3×3 filter based on these numbers. The first task is a controlled re-measure (E0 below), which is
zero-code and can be done on the next quiet client window.

### 3.3 Why `gpuFrameMs` is still the right primary metric — and its limits

- `gpuFrameMs` is the first recorded timestamp to the frame-end timestamp written before
  `ResolveQueryData` on the same submission (`GPU-TIMESTAMPS.md` "Whole capture"). It includes all
  uninstrumented preview/world passes between them, so the whole-frame A/B is valid even though the
  preview lacks labels.
- It excludes AMD Frame Generation generated/presented frames (they run off the app queue) and
  `fps` is Java rendered-frame cadence; compare like for like and keep `-GpuTiming` constant across
  variants.
- Timing-on itself adds `EndQuery`/`ResolveQueryData` and draw-state cache invalidation at each span
  boundary; overhead is not measured here and is constant across variants.
- `gpuPassMs` only contains observed labels; absent is not zero. `windowFrames=75` here; keep
  checking `anomalies` and `dropped*` per row.

---

## 4. Prioritised bounded next experiments (no current-worker collisions)

Current workers own `Dx12PathTracePass.java`, `rt_path_trace.hlsl` and the NRC-only path mode. **None
of the code proposals below should be started until those edits are merged and the tree is quiet**;
E0 is zero-code and can run now on a quiet client. Every env switch is read once at JVM class
initialization, so each variant needs a client restart.

### E0 — Re-baseline the cost with a geometry-matched, repeated A/B (zero code; highest priority)

- **When:** next quiet client window; one DLL/jar build for all variants (do not rebuild per variant
  if avoidable; record DLL and jar hashes). Same pose, same resource pack, same weather/time, frozen
  camera, `-GpuTiming`, max-quality all-on.
- **Variants (restart between each; ≥3 launches or interleaved A/B/A):**
  1. default full-primary: `DX12_PT_FULL_PRIMARY=1` (auto key 0.10, ACES, denoise 1.0)
  2. denoise off: `DX12_PT_FULL_PRIMARY=1`, `DX12_PT_FULL_PRIMARY_DENOISE=0`
  3. auto off: `DX12_PT_FULL_PRIMARY=1`, `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0`
     (exposure 1.0 is fine for cost; image will be the old dark look)
  4. both off: `DX12_PT_FULL_PRIMARY=1`, `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0`,
     `DX12_PT_FULL_PRIMARY_DENOISE=0`
  5. optional: `DX12_PT_FULL_PRIMARY_TONEMAP=reinhard` (look-only, measure fps too)
- **Acceptance:** each row's `rt` field must have the same sections/tris as the baseline within
  ~1–2 % (reject/re-run rows where TLAS geometry differs — this is exactly what invalidated the
  old row 3). Report per variant: `gpuFrameMs` mean/p50/p95, `path_trace`, `path_trace_rr`,
  `nrc_update`, residual, `fps`, `gpuTiming` drop counters. The deltas old→3 and 2→1 (same geometry)
  are the defensible auto-exposure and denoise costs. If residual doesn't move, preview cost is
  small; if it moves, that is the first real measurement of it.
- **Risk:** none (no code). Cost: a few client launches. The pose must have a stable TLAS
  (warm-up + settle built) so chunks do not stream between variants.

### E1 — Auto exposure: evaluate the 8×8 grid once per frame, and log the gain (Java-only; after merge)

- **Why:** the grid is identical for every tone-map pixel but recomputed at every pixel today
  (`Dx12PathTracePass.java:714-750` called at `:758`): ~64 loads + 64 logs × 3.7 M pixels at 1440p.
  A 1×1 (or 16×16→reduce) gain target computed by the same function and sampled by the tone-map
  turns that into 64 loads + 64 logs per frame. This is bounded to `Dx12PathTracePass` Java text
  and PSO plumbing, no HLSL/ABI if kept as a second tiny shader template.
- **Expected runtime validation:** image equality against current build at the same pose (same 64
  sample coordinates/formula; target MAE ≤0.1–0.2/255, or documented tie differences from write
  precision); `gpuFrameMs` delta in E0's geometry-matched set; gain value becomes loggable (a
  second readback or a tiny mapped constant) so `autoKey` calibration can be checked against the
  observed 4.0× prediction instead of inferred from PNGs.
- **Risk:** new transient 1×1 resource/PSO and readback path; keep it behind an env flag, default
  old path until image equality passes. Do not change the sampling formula in the same change.

### E2 — Auto-exposure temporal stability (Java-only; after merge)

- **Why:** no temporal term today; noisy 64-sample geometric mean + discrete highlight cutoff can
  flicker. Add an env-gated gain EMA (e.g. `gain = lerp(prevGain, newGain, a)` with a clamp on
  per-frame ratio, reset on camera cut/teleport/mode/size change), or at minimum log per-frame gain
  so flicker is measurable first.
- **Validation:** static pose 600-frame trace of the logged gain: frame-to-frame step p95 and
  stddev before/after; then a quick pan/teleport for lag; A/B same-pose screenshot mean does not
  shift. Build E1's gain readback first; do not tune `autoKey` from a single screenshot.
- **Risk:** exposure lag/overshoot on sudden light change (door/cave/flash), and an extra persistent
  scalar. Keep default off or owner-approved; a clamp on per-frame gain ratio and a scene-change
  reset are the safe guards.

### E3 — History per-pixel validity and clamp/weight experiments (Java-only; after merge)

- **Why:** `FULL_PRIMARY_HISTORY_PS` has no per-pixel coverage/guide check and the ±25 % clamp +
  0.65 weight is a truncated EMA. With FSR4 jitter, coverage and guide change across frames at
  edges; that is a direct suspect for ragged/haloed silhouettes. Proposed tests, in order:
  1. Gate history by coverage: write the coverage flag (or a small guide hash) into an unused
     history channel on the current frame and reject (or down-weight) history where coverage/guide
     differs. The current RGBA16F history alpha is always 1.0 after the history block, so alpha is
     available without a new resource.
  2. Make clamp lower/upper and history weight env constants (defaults unchanged: 0.25/0.02/0.65)
     and sweep wider windows/higher weights only for geometry-identical static captures. This
     quantifies how much the clamp is leaving on the table; it is not a default change.
  3. Optionally widen only for pixels whose 3×3 guide neighbourhood is uniform, keeping tight
     clamps near edges/detail.
- **Validation:** same-pose captures: edge-band pixel difference and Laplacian metrics, silhouette
  crop review; motion/ghost test: strafe/pan across a flat coloured wall and a high-contrast tree
  line (the repo already has `flatbox-strafe` and `max-quality-motion` scenarios) — ghosting is an
  immediate reject regardless of noise gain. Per-pixel history reset is the key seen in the
  existing ghost-history history.
- **Risk:** rejecting history at edges removes temporal anti-aliasing and can make jaggies sharper;
  stronger history without motion vectors can ghost on animated water/entities/sun motion. Keep
  every variant env-gated, default unchanged until image review; do not enable by default from
  static captures alone.

### E4 — Denoise weighting / detail-retention experiment (Java-only; after merge)

- **Why:** with per-texel albedo in the guide, the 3×3 weight may reject same-material neighbours
  in textured areas (the noise remains where it is most visible) while accepting same-albedo
  shading boundaries. Experiment: add an env-gated weight floor for same-coverage, same-material
  neighbourhoods, or compute d2 from a lightly smoothed guide; compare E0-style fixed geometry and
  denoise strengths 0.5/1.0. Do not add normal/roughness gating here — those guides are not bound.
- **Validation:** static noise proxies (lapMean/fracLap>8) in textured vs flat screen regions at
  matched brightness; visual detail retention; E0 cost delta for any extra loads. Reject if cost
  rises without a clear noise win.
- **Risk:** more blur across shading boundaries that share an albedo (sun-shadow edges on one
  material), detail loss; the current filter is deliberately guide-only. Keep off by default.

### E5 — Look defaults and sky (env-only until owner review; larger sky change is HLSL, later)

- **Reinhard as full-primary default candidate:** existing captures favour it for clipping/median
  (see §2.1); env-only A/B first, then a one-line Java default change only with owner sign-off. Keep
  guided/default preview unaffected either way.
- **Sky/clouds:** path sky has no clouds and the raster clouds drawn inline in the main pass are not
  in full-primary. Options: document the limitation and leave full-primary as an experimental
  preview; or, as a separate HLSL task after the current worker, either composite the raster sky for
  uncovered pixels only or add clouds to `SkyRadiance()`. Validate with a cloud-visible sky pose and
  exposure statistics; risk of double exposure/clipping if the raster sky is already tonemapped.
- **Exposure target:** do not change `AUTO_KEY` from 0.10 without a multi-pose sweep (currently
  only 0.05 and 0.10 exist); 0.05 is already too dark on the forest capture.

### E6 — Larger quality work (HLSL/ABI; explicitly later, separate worker, not now)

Coverage-aware silhouette AA in the full-primary composite (blend sky/surface by 3×3 coverage
fraction instead of discarding cross-coverage neighbours); path-owned normal/roughness guide for
history/denoise (u4/u5 already exist natively but are not copied to Java); real entity/block-entity
meshes; real clouds. These need the HLSL/ABI owners and are out of scope for the current worker set.

### 4.1 Environment commands for E0/E-quality matrix (for the lead's later quiet-client run)

All env vars are read once at class initialization; restart between variants.

```powershell
# 1 default: auto key 0.10, ACES, denoise 1.0, history Stage-C
$env:DX12_PT_FULL_PRIMARY='1'
# 2 denoise off (isolate 3x3)
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_DENOISE='0'
# 3 auto exposure off (isolate grid; exposure 1.0 for cost)
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE='0'
# 4 both off (old R19 path)
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE='0'; $env:DX12_PT_FULL_PRIMARY_DENOISE='0'
# 5 look-only: Reinhard
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_TONEMAP='reinhard'
# 6 diagnostic: raw signals, no RR, for ragged/black-hole attribution (not a cost row)
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_RR_BYPASS='1'
# 7 control: guided preview
Remove-Item Env:DX12_PT_FULL_PRIMARY -ErrorAction SilentlyContinue
```

Run with the standard matrix harness at the same pose (e.g. a one-scenario variant of
`bench/scenarios/live-forest-profile.json`), `-GpuTiming`, enough warm-up/settle; check the
`[rt-path-trace] preview mode=FULL_PRIMARY …` log line, `rt` tri count, `gpuTiming` counters and the
capture PNG. `DX12_PT_RR_BYPASS=1` is a diagnostic quality attribution only; it removes the RR
denoiser and is expected to be noisier.

---

## 5. World-subpass GPU timing gap audit

### 5.1 What is implemented

- Seven selectors were appended after `world_raster` (selector 1) in commit `c97d3e0`:
  selectors 2..8 = `world_sky`, `world_clouds`, `world_water_mask`, `world_outline`,
  `world_see_through`, `world_always_on_top`, `world_always_on_top_depth`
  (`Dx12CommandEncoderBackend.java:437-455`, `Dx12Native.java:1397-1401`,
  `renderer/crates/gpu/src/timing.rs` label table).
- Java maps a 26.4 render-pass descriptor label to a selector only for exact strings `Main`/`Solid`
  → 1, `Sky` → 2, `Clouds` → 3, `Water mask` → 4, `Outline` → 5, `See through features` → 6,
  `Always on top features` → 7, `Integrate always on top depth` → 8. `null`, unlabelled passes,
  `Terrain` (OIT), `Blit sky`, `Blit clouds`, `Entity Outline`, GUI/HUD/LOD and case/whitespace
  variants map to 0 and record nothing.
- `beginRenderPassTimingScope(plan)` is called immediately after `dx12BeginRenderPass` in
  `beginSubpassNative` (`Dx12CommandEncoderBackend.java:550-553`), and the matching close is emitted
  in `submitRenderPass` (`:562-571`) and in `nextSubpass` (`Dx12RenderPassBackend.java:359-364`).
  Refused passes (`refusalReason != null`) never open the scope. `createRenderPass` is the single
  path for these passes; `Dx12Device.createCommandEncoder()` returns a shared singleton encoder, so
  the separate `CommandEncoder`s that `executeOutline` / `executeSeeThrough` /
  `executeAlwaysOnTop` create in 26.4 do not split the capture.
- The 26.4 labels in the client bytecode match the Java strings exactly:
  `lambda$addSkyPass$1 → "Sky"`, `lambda$addCloudsPass$1 → "Clouds"`,
  `lambda$executeWaterMask$0 → "Water mask"`, `lambda$executeOutline$0 → "Outline"`,
  `lambda$executeSeeThrough$0 → "See through features"`,
  `lambda$executeAlwaysOnTop$0 → "Always on top features"`,
  `lambda$executeAlwaysOnTop$1 → "Integrate always on top depth"`; the main pass label supplier
  `lambda$addMainPass$1(boolean improvedTransparency)` returns `"Solid"` when improved transparency
  is on and `"Main"` otherwise. **The mapping is not the bug.**

### 5.2 Runtime evidence actually observed

`docs/evidence/matrix-fleet-forest-perf-profile-20261221.jsonl` (before) and
`matrix-fleet-forest-perf-after-rrskip-20261221.jsonl` (after), user forest pose
`130.65,66,-484.32 yaw -104.1 pitch 38.7`, max-quality all-on, `-GpuTiming`, 75 window frames,
`anomalies=0`, all drop counters 0:

| label | before mean / p95 / count | after mean / p95 / count | observed? |
|---|---:|---:|---|
| `world_raster` | 0.285 / 0.341 / 75 | 0.301 / 0.435 / 75 | yes |
| `world_sky` | 0.033 / 0.057 / 75 | 0.036 / 0.059 / 75 | yes |
| `world_clouds` | — | — | no |
| `world_water_mask` | — | — | no |
| `world_outline` | — | — | no |
| `world_see_through` | — | — | no |
| `world_always_on_top` | — | — | no |
| `world_always_on_top_depth` | — | — | no |

Earlier `fleet-world-raster-timing-20261221.jsonl` (before `c97d3e0` in the build) has
`world_raster` 0.259 ms but no appended labels — that row is not evidence about the seven.
The pre-`c97d3e0` full-primary timing rows (03:34–03:36Z, six hours before the 09:48Z commit) have
no world labels either; do not cite them as missing-label evidence.

### 5.3 Why the remaining six are absent — 26.4 bytecode verdict

Disassembled read-only from the local Gradle client jar
`~/.gradle/caches/fabric-loom/minecraftMaven/net/minecraft/minecraft-client-deobf/26.4/minecraft-client-deobf-26.4.jar`
with `javap -p -c net.minecraft.client.renderer.LevelRenderer` (exit 0). Offsets are bytecode
offsets inside the named methods.

| label | 26.4 creation / call condition (bytecode) | verdict for absence |
|---|---|---|
| `world_sky` | emitted when `addSkyPass` runs (`improvedFog=true`, `render()` bci 630-645); inside its lambda, the `Sky` render pass is created only when `shouldRenderSky()` is true, otherwise the target is cleared and the lambda returns without a pass (bci 14-53 of the lambda) | observed: passes the hook; absent on a pose where sky is blocked (no sky pass) is expected |
| `world_clouds` | `addCloudsPass` is called **only if `local 7 = GameRenderer.useImprovedTransparency()`** (render() bci 13-16 sets local 7; bci 648-658 calls addCloudsPass). The lambda also returns without a render pass when `shouldRenderClouds()` is false (cloudStatus OFF or cloudColor alpha ≤0). On the classic path, clouds are instead drawn **inline inside the main pass** by `CloudRenderer.render(cloudStatus, renderPass)` in `executeClassicTransparency` (bci 111-129 of that method) | **structurally unreachable on DX12 default**: `GameRendererOitMixin` forces `useImprovedTransparency()` false, so `Clouds` is never a separate frame-graph pass. Its cost is inside `world_raster` (Main). Not pose-dependent and not a missing hook |
| `world_water_mask` | separate `Water mask` pass is created only inside `PreparedFrame.executeWaterMask` path when the lambda's `hasAnyWaterMask()` is true (lambda$addMainPass$0 bci 199-215) | almost certainly absent because classic translucency submits no OIT water-mask features; part of the improved-transparency stream. Needs an OIT diagnostic/water pose to confirm the hook |
| `world_outline` | `executeOutline` is called unconditionally (bci 432-434) but returns immediately unless `currentFrameRendersEntityOutline`; that flag is `PreparedFrame.hasAnyOutline() && LevelRenderState.shouldShowEntityOutlines` (render() bci 109-133, executeOutline bci 1-8) | feature-dependent: needs a glowing/outlined entity visible. The plain forest pose had none → not executed, not missing hook. Easy to test |
| `world_see_through` | `executeSeeThrough` only when `PreparedFrame.hasAnySeeThrough()` (lambda bci 437-449) | OIT/feature stream; classic forest pose has no see-through features → not executed. Needs OIT diagnostic |
| `world_always_on_top` | `executeAlwaysOnTop` only when the outer render boolean and the always-on-top feature state allow it (lambda bci 451-462; `frameHasAlwaysOnTopGizmos()` bci 221-257); in a plain view with no gizmos/always-on-top features it is not called | feature/gizmo-dependent; needs e.g. an always-on-top gizmo or debug primitive. Not shown by the forest pose |
| `world_always_on_top_depth` | second pass inside `executeAlwaysOnTop`, created only when its boolean param is true (executeAlwaysOnTop bci 122-257); the `always_on_top_depth` target is only set up on the improved-transparency path in frame setup (render() bci 313-532) | at best feature/gizmo-dependent; with `useImprovedTransparency()` false and no always-on-top features it is absent. Treat as effectively OIT/feature-gated; OIT diagnostic needed |

Additional notes:

- `GPU-TIMESTAMPS.md` lines 3-11 and the "This slice" runtime-status section still say none of the
  seven has been observed; that is stale after the forest profile runs (`world_sky` observed). The
  doc should be updated later by the timing owner (not this unit).
- The seven labels are not a way to measure OIT cost on DX12: `Terrain` (the only OIT pass) is
  refused and unlabelled by design, and the OIT feature streams above are exactly what is absent.
- For full-primary cost the bigger gap is **no label on the preview's own composite/history and
  tone-map passes**. If E0 confirms the preview is material, a bounded timing change would be two
  appended `GpuPass` labels (and selectors, if the Java scope helper is reused) for
  `path_preview_composite`/`path_preview_tonemap`, or a native wrapper around the Java draws. That
  requires timing-table/ABI test updates and belongs to the timing owner; not done here.
- The `path_trace` label also does not include the guide/emission/specular copy calls issued right
  after dispatch in `Dx12PathTracePass.run`; those are unlabelled Java-visible JNI calls. Only
  `path_trace_rr_copy` (the four RR output writebacks) is labelled.

### 5.4 Next pose/runtime checks (for the lead on a quiet client; none run here)

1. **`world_outline` hook check** — pose with a glowing entity (potion/spectral arrow or a
   Glowing-tagged mob) in view and entity outlines enabled so `hasAnyOutline() &&
   shouldShowEntityOutlines` is true. Expected: `world_outline` appears in `gpuPassMs` alongside
   `world_raster`; `anomalies=0`, drop counters 0. If it does not, the `Outline` label/predicate
   needs bytecode re-check.
2. **`world_always_on_top` hook check** — enable an always-on-top gizmo/debug primitive (F3+B
   hitboxes / F3+G chunk borders are the obvious candidates; use whichever the 26.4 debug renderer
   routes through `frameHasAlwaysOnTopGizmos()`), without changing `improvedTransparency`. Expected:
   `world_always_on_top` appears; do not expect `world_always_on_top_depth` unless the OIT target
   exists.
3. **OIT-label diagnostic (only with owner approval, after saving options; not this unit)** — set
   the vanilla option `improvedTransparency:true` (options currently `false`) and launch a
   diagnostic client with `DX12_ALLOW_OIT=1`; the OIT `Terrain` pass is then refused (no label by
   design, translucent geometry missing). Expected: `world_clouds`, possibly `world_water_mask`,
   `world_see_through`, `world_always_on_top_depth` appear if their feature streams populate. This
   distinguishes "labels not mapped" from "passes not executed". **Do not judge visuals/look on
   this run**; restore the option afterwards (`options.pre-baseline.bak` / current `false`).
4. **Current default re-check after any merge** — a fresh `-GpuTiming` full-primary run on a build
   containing `c97d3e0` should now list `world_raster` + `world_sky`; check `world_clouds` stays
   absent (expected), record `rt` sections/tris, `gpuTiming` counters, and keep the row for the
   timing doc update. A water pose with default classic transparency should still not produce
   `world_water_mask` — that absence is expected, not a regression.
5. **If full-primary preview cost matters** — add the two preview timing labels as a separate
   timing-owner change, then measure E0 again; until then use whole-frame geometry-matched A/B.

### 5.5 Residual risks / limits of this timing audit

- Bytecode control-flow conclusions are from the locally cached deobfuscated 26.4 jar; a different
  client build or option set can change which passes execute (and labels are exact-match by design,
  so a rename becomes absent, never mis-attributed).
- No live client/GPU run by this unit: which of the feature-gated passes actually executes on DX12
  is inferred from bytecode + options (`improvedTransparency:false`, `renderClouds:"true"`,
  `bobView:false`, `fovEffectScale:0.0` in the factory instance) plus the observed rows, not
  observed for the OIT diagnostic.
- The forest rows show `world_sky` observed **twice** (before and after RR skip), with `world_raster`
  present; other poses/frames in those runs may have produced other labels transiently — the rows
  only summarise labels observed in the 75-frame window. Absence in a window is not proof a pass
  never runs at any pose.
- `world_sky`'s `0.033/0.036 ms` is tiny and confirms the scope path; it says nothing about the
  cost of the inline sky blit/clouds that live inside `world_raster`.

---

## 6. Commands run for this audit (all read-only, exit 0 unless noted)

- `git rev-parse --short HEAD; git branch --show-current; git status --porcelain` → `026d36e`,
  `main`; clean at start, concurrent files dirty at end (listed at top).
- Python/Pillow image-stat script over nine full-primary PNGs (the five `docs/evidence` captures,
  the three `bench/matrix-fleet-full-primary-timing-*` captures and `fleet-full-primary-20261221.png`,
  all 2560×1440): produced
  §2.1/§2.2 numbers; reproduces the FLEET-WAVE table's mean RGB / median / p90 / dark / clip values
  exactly (mean RGB 52.13 / 69.68 / 94.83 …). Saved only to `%TEMP%`, not the repo.
- Pairwise image-difference script over `fleet-full-primary-auto` vs `…timing-autonodenoise`
  (same ~1.02 M tris): MAE 8.04, median 1, p99 146; old vs auto-nodenoise MAE 43.14.
- `javap -p -c -classpath <minecraft-client-deobf-26.4.jar> net.minecraft.client.renderer.LevelRenderer`
  → 4,062 lines, exit 0; read `addSkyPass`, `addCloudsPass`, `addMainPass` lambda, `executeOutline`,
  `executeSeeThrough`, `executeAlwaysOnTop`, `executeClassicTransparency`, `executeOit`, label
  lambdas, and `render()`'s local-7 `useImprovedTransparency` flow.
- `git show HEAD:...` reads of `Dx12PathTracePass.java`, `rt_path_trace.hlsl`, `state.rs` to pin
  line numbers against concurrent working-tree edits.
- No test suite, Rust build, DXC compile, client launch, deploy, config edit or GPU test was run.

## 7. What was not done / residual risk

- No controlled GPU A/B was run (client is live and off-limits to this unit); every cost conclusion
  about the preview is a statistical argument from the three existing rows plus the instrumented
  span boundaries, not a new measurement. E0 is the gate.
- No live verification of the OIT/outline/always-on-top label hypotheses; they rest on bytecode and
  option files. The OIT diagnostic requires changing a persisted vanilla option and is left to the
  owner/lead.
- No motion-capture or animation-ghost evidence was evaluated; all captures are frozen-camera and
  the history gate makes those the best case. The proposed history/exposure changes must pass motion
  and flicker tests, not only static screenshots.
- The two leading shader-level quality fixes (per-pixel history validity, coverage-aware silhouette
  AA) are not implemented here; they touch `Dx12PathTracePass`/HLSL currently owned by other workers
  and need their own implementation + test/A-B rounds after merge.
- The existing `PATH-TRACE-PREVIEW-MODES.md` §3 statement "per-texel maps are not in the path guide"
  should be narrowed to normal/roughness/non-base maps when the docs owner next edits it; this
  report did not modify that file.
