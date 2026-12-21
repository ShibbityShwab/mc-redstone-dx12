# Path-trace preview modes — full primary radiance and material debug (2026-12-21)

Status: implemented in `Dx12PathTracePass.java`, Java-tested and DXC-syntax-checked; **not run
on a GPU or in the live client** (this change touched no shader pack, config, or instance).
**Round 17 (2026-12-21):** the guide now comes from a dedicated full-resolution RGBA8_UNORM
texture written by the path raygen (`u6`), copied into this pass by
`dx12RtPathTraceGuideCopy`, and sampled as `PrimaryGuide : register(t5)`; the legacy in-band
alpha decoding is only the per-frame fallback when that dedicated guide is unavailable. See
`PATH-TRACE-RR-ALBEDO-2026-12-20.md` "Round 17" for the root cause and fix.

**Round 18 / PT-08/P-020d (2026-12-21):** additive primary emission now travels in a dedicated
full-resolution RGBA16F linear-HDR channel written by the path raygen (`u10`), copied into this
pass by `dx12RtPathTraceEmissionCopy`, and sampled as `PrimaryEmission : register(t6)` in guided
and full-primary. History is always `t7`. Full-primary adds emission before exposure -> ACES ->
sRGB; guided adds an ACES-fitted emission contribution in display-linear space; material debug
ignores it. See `PT-08-PRIMARY-EMISSION.md`. The four RR signals, guide u6 and RR guides u7..u9
are unchanged.

**Round 23 / P-020c (2026-12-21):** LabPBR `_s` **alpha** sampled near-zero at runtime (probe
wall mean 0.5 / max 48) although the uploaded bytes contained 551,936 emissive texels and the
`_s` RGB/G channels sampled correctly. Primary emission now comes from a dedicated t14
**emissive atlas** — an RGBA8_UNORM copy of `_s` with the alpha byte replicated into **R=G=B**
(`A=255` unused) — sampled through `.r` with the same UV clamp / mip / footprint LOD / bilinear
filter as the other LabPBR sidecars. `DX12_PT_LABPBR_DEBUG=alpha` now reads `t14.r` when bound and
falls back to the sampled `_s` alpha only when the atlas is absent; `metal`/`rgb` still read `_s`.
No Java preview-mode source changed. See `PT-08-PRIMARY-EMISSION.md` and
`renderer/docs/P-020c-LABPBR.md` "Round 23".

**Round 26 / full-primary quality slice (2026-12-21):** opt-in `DX12_PT_FULL_PRIMARY=1` now
defaults to **shader-side auto exposure** (8x8 highlight-robust log-average luminance, key 0.10),
a **guide-edge-aware 3x3 spatial denoise** of the re-applied reconstruction, and keeps the
existing Stage-C history. `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0` restores the manual-only path,
`DX12_PT_FULL_PRIMARY_AUTO_KEY` tunes the luminance target,
`DX12_PT_FULL_PRIMARY_TONEMAP=aces|reinhard` selects the transfer (ACES default), and
`DX12_PT_FULL_PRIMARY_DENOISE=0..1|off|on` controls the filter strength (1.0 default). All are
compiled into full-primary pipelines only; with `DX12_PT_FULL_PRIMARY` unset the guided/default
preview shaders and pipelines are unchanged. See §3.3, §3.4 and §8.

**Round 27 / full-primary cost + stability hooks (2026-12-21):** the full-primary 8x8
auto-exposure grid is now evaluated **once per frame** by a 1x1 gain pass (`FULL_PRIMARY_GAIN_PS`)
into a 1x1 RGBA16F target that the tone-map reads at `t1` (r = final gain, g = raw gain,
b = robust average luminance); the old per-pixel evaluation remains as the
`DX12_PT_FULL_PRIMARY_GAIN_PASS=0` fallback. Optional gain EMA
(`DX12_PT_FULL_PRIMARY_EXPOSURE_EMA`, default off) and a gain readback log
(`DX12_PT_FULL_PRIMARY_GAIN_LOG`, default on every 30 frames) were added. The full-primary
Stage-C history now carries an opt-in coverage/guide-tag validity gate
(`DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE`, default off) and env-gated clamp/weight sweep hooks
(defaults unchanged: 0.75 / 1.25 / 0.02 / 0.65). Guided/default, material/emission debug and
NRC-only paths are untouched. Details, commands and residuals:
`FULL-PRIMARY-QUALITY-IMPROVEMENTS-2026-12-21.md`.

**Round 31 / coloured-metal F0 slice (2026-12-21):** the first-bounce specular guide is now full
RGB. The path raygen writes `rgb = sqrt(saturate(F0.rgb))` to its RR specular-albedo guide (`u9`)
and the new additive export `dx12RtPathTraceSpecularGuideCopy` copies that same RGBA16F texture
into this pass's `t8` target; guided, full-primary and material-debug then re-apply F0 per channel
(so LabPBR gold/copper metal shows its tint; the material-debug F0 panel shows the true RGB F0).
When the copy is unavailable the shaders fall back to the scalar 7-bit `u6`/legacy F0 replicated
across RGB, exactly the pre-colour behaviour. The four albedo-free RR signal RGB values, `u6`,
`u7`, `u8`, the history `t7` binding, and all existing env switches are unchanged. Details and
ABI impact: `PATH-TRACE-COLOURED-F0-2026-12-21.md`.

## 1. Environment switches

All switches are read **once at class initialization** into `static final` fields
(`Dx12PathTracePass`), so the values are JVM-thread-safe and cannot change mid-process. Changing a
mode therefore means restarting the client / test JVM; the new process starts with no Stage-C
history. The in-class pipeline caches are also keyed by mode and the history validity tag is
mode-tagged, so even if the mode source ever became mutable a stale PSO or history buffer from
another mode could not be reused.

| Variable | Values | Default | Meaning |
|---|---|---|---|
| `DX12_PT_FULL_PRIMARY` | `1`/`on`/`true`/`yes` (trimmed, case-insensitive) | off | Replace the guided-raster preview with full primary radiance reconstruction. |
| `DX12_PT_MATERIAL_DEBUG` | off: unset/blank/`0`/`off`/`false`/`no`; mosaic: `1`/`on`/`true`/`yes`/`mosaic`/`material`/`all`; single views: `albedo`/`diffuse` (`2`), `f0`/`specular` (`3`), `metal`/`metallic` (`4`); `emission`/`emissive` = raw emission debug view | off | Show the decoded primary material guide instead of the lit preview. Material debug takes precedence over full-primary if both are set; the `emission` alias enters the dedicated raw emission debug view (see §4.1). Unknown values are off, never a silent remap. |
| `DX12_PT_EMISSION_DEBUG` | off: unset/blank/`0`/`off`/`false`/`no`; raw: `1`/`on`/`true`/`yes`/`raw`/`linear`; brightness: `2`/`brightness`/`bright`/`aces`/`tonemap` | off | Diagnostic view of the copied primary-emission channel `t6` (see §4.1). Takes precedence over material debug, full-primary and guided; never uses history. Unknown values are off. |
| `DX12_PT_FULL_PRIMARY_EXPOSURE` | positive finite float | `1.0` | Exposure multiplier in the dedicated full-primary tone-map only. Zero, negative, NaN/Inf, unparsable or blank values fall back to `1.0`. |
| `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE` | explicit off: `0`/`off`/`false`/`no`; anything else (including unset/blank) = on | `on` (full-primary only) | Enables the shader-side 8x8 highlight-robust log-average auto exposure in the full-primary tone-map. With `EXPOSURE` it is a fine-tune bias (`gain = autoGain * PT_EXPOSURE`); `=0` makes `EXPOSURE` the only multiplier (old manual path). Ignored by guided/debug modes. |
| `DX12_PT_FULL_PRIMARY_AUTO_KEY` | positive finite float | `0.10` | Scene-linear luminance target for auto exposure: `autoGain = clamp(key / max(geometricMeanLuma, 0.01), 0.05, 8.0)`. 0.10 maps to about 0.39 sRGB average after the ACES fit. Invalid/blank values fall back to `0.10`. |
| `DX12_PT_FULL_PRIMARY_TONEMAP` | `aces` (also `0`/`filmic`/blank) or `reinhard` (`1`) | `aces` | Full-primary display transfer fit after exposure: Narkowicz ACES (default, unchanged) or classic Reinhard `x/(1+x)`. Unknown values fall back to ACES. |
| `DX12_PT_FULL_PRIMARY_DENOISE` | off: `off`/`false`/`no`; on: `on`/`true`/`yes`; float strength clamped to `[0,1]` | `1.0` (full-primary only) | Strength of the guide-edge-aware 3x3 spatial filter applied to the re-applied full-primary radiance before emission addition and Stage-C history/tonemap. `0`/`off` disables it and restores the old reconstruction text; invalid/blank values fall back to `1.0`. Ignored by guided/debug modes. |
| `DX12_PT_FULL_PRIMARY_GAIN_PASS` | explicit off: `0`/`off`/`false`/`no`; anything else = on | `on` (full-primary + auto exposure) | Evaluate the 8x8 auto-exposure statistic once per frame in the 1x1 gain pass and consume the gain at tone-map `t1`. `=0` restores the old per-tone-map-pixel evaluation of the same grid. Ignored when auto exposure is off or outside full-primary. |
| `DX12_PT_FULL_PRIMARY_EXPOSURE_EMA` | off: blank/`0`/`off`/`false`/`no`; on: `on`/`true`/`yes` (= 0.25); float alpha clamped `[0,1]` | `0` (off) | Smooth the auto-exposure gain against the previous frame: `gain = lerp(prevGain, rawGain, alpha)`, seeded raw on the first frame, after a frame gap, resize, mode change or single-frame camera translation > 16 blocks. Requires the gain pass. |
| `DX12_PT_FULL_PRIMARY_EXPOSURE_EMA_STEP` | positive finite float clamped `[1,16]`; `0`/`off`/`false`/`no` disables the clamp (sentinel 1000000) | `2.0` | Maximum per-frame gain ratio while the EMA is on (`[prev/step, prev*step]`); `1` freezes the gain, invalid values fall back to 2.0. |
| `DX12_PT_FULL_PRIMARY_GAIN_LOG` | explicit off: `0`/`off`/`false`/`no`; anything else = on | `on` (full-primary gain pass) | Log the previous completed 1x1 gain via `dx12RtRadianceStats` (`r=finalGain, g=rawGain, b=avgLum`) on a diagnostics cadence. Blocking readback; set `=0` for clean throughput A/B runs. |
| `DX12_PT_FULL_PRIMARY_GAIN_LOG_INTERVAL` | integer clamped `[1,600]` | `30` | Frames between gain-log readbacks. Invalid/blank values fall back to 30. |
| `DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE` | `1`/`on`/`true`/`yes`; anything else off | `off` | Reject the full-primary Stage-C history sample when the current pixel's coverage bit or guide-material tag (stored in linear-buffer alpha: 0 = sky, 0.5..1.0 = 256-level hash of quantized diffuseAlbedo + RGB F0) differs from the stored alpha, or when the history RGB is non-finite. Default off keeps the exact old clamp/mix. |
| `DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_LO` | finite float clamped `[0,1]` | `0.75` | Lower history clamp factor: `lo = max(0, current*LO - BIAS)`. 0.75 is the old `current*0.75 - 0.02`. |
| `DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_HI` | finite float clamped `[1,10]` | `1.25` | Upper history clamp factor: `hi = current*HI + BIAS`. 1.25 is the old `current*1.25 + 0.02`. |
| `DX12_PT_FULL_PRIMARY_HISTORY_BIAS` | finite float clamped `[0,1]` | `0.02` | Additive bias on both history clamp sides. |
| `DX12_PT_FULL_PRIMARY_HISTORY_WEIGHT` | finite float clamped `[0,1]` | `0.65` | History mix weight: `current.rgb = lerp(current.rgb, clamp(hist.rgb, lo, hi), WEIGHT)`. |

With both mode variables unset the selected mode is `GUIDED`: the `COMPOSITE_PS` /
`COMPOSITE_HISTORY_PS` / `TONEMAP_PS` bodies and the guided-raster formula are used, and no
preview-mode log line is printed. Round 17 adds a `#define PT_GUIDE_DEDICATED 1|0` prefix (and,
when dedicated, the `PrimaryGuide : register(t5)` SRV) to the same bodies; the default guided
preview now applies the guide broadly because the guide no longer depends on RR preserving the
direct alphas. When the dedicated copy is unavailable the `PT_GUIDE_DEDICATED 0` branch is
the pre-round-17 text (legacy alpha decoding).

## 2. What the signals and the guide contain (the contract the modes rely on)

Source of truth: `renderer/crates/shaders/hlsl/rt_path_trace.hlsl` and
`docs/PATH-TRACE-RR-ALBEDO-2026-12-20.md`.

- All four RR RGB signals are **first-bounce-albedo/F0-free**: direct diffuse is
  `(1/pi) * (sunIrradiance * N.L + localBlockLight)` (plus the later-bounce radiance in the
  indirect signals); direct specular is the GGX `D*G/(4*N.V*N.L)` lobe without Fresnel/F0;
  indirect diffuse/specular remove the bounce-0 throughput factor but keep subsequent-bounce
  albedo/F0/emission.
- The removed first-bounce guide is written by the raygen to a **dedicated full-resolution
  RGBA8_UNORM texture** (`u6`, `OutPrimaryGuide`, owned persistently by `PathTracePipeline`):
  `rgb` = linear diffuse albedo (8-bit), `a = 128 | round(saturate(F0) * 127)` on a covered
  primary hit, and the all-zero texel is the **primary-sky / uncovered sentinel** (bit 7 is the
  coverage flag, so a black guide can never collide with sky). RR never reads or writes it.
  `dx12RtPathTraceGuideCopy` copies it into this pass's own RGBA8_UNORM target after the
  path-trace/RR dispatch; `DecodeDedicatedGuide` (identical in all three shaders, pinned by
  `PathTraceDedicatedGuideTest`) decodes it from `PrimaryGuide : register(t5)`.
- **Legacy fallback only:** the pre-round-17 in-band packing is still written to the
  direct-signal alphas: `DirectDiffuse.a` = low 16-bit half word, `DirectSpecular.a` = high
  16-bit half word of a 31-bit payload `R8 | G8<<8 | B8<<16 | F0_7<<24`. If
  `dx12RtPathTraceGuideCopy` returns false (no dedicated guide / copy not recorded) the pass
  compiles the `PT_GUIDE_DEDICATED 0` pipeline for that frame and `DecodePrimaryGuide` decodes
  those alphas instead. Round 16 proved the RR provider does not reliably carry this payload
  through its passes (most pixels came back zero), so it is never the primary route.
- `diffuseAlbedo` is linear `BaseColor * (1-metalness)` for opaque surfaces. Since the Round 31
  coloured-F0 slice the specular guide is a `float3`: the full resolved `f0` =
  `lerp(dielectric, albedo, metalness)` (LabPBR metal F0 is albedo-tinted: gold ≈
  `[1.0, 0.77, 0.34]`, copper ≈ `[0.95, 0.64, 0.54]`). It travels sqrt-encoded in `u9`
  (`rgb = sqrt(saturate(F0.rgb))`, `a = 1`) and is copied to Java's `t8` target by
  `dx12RtPathTraceSpecularGuideCopy`; `DecodeSpecularGuide` squares the channels. When that copy
  is unavailable the scalar 7-bit `specularF0` from `u6`/legacy alphas is replicated into RGB
  (the pre-colour fallback; for opaque hits it is `f0.x`, i.e. the red channel). For water/glass
  primary hits the guide is the first-interface Fresnel split: `diffuseAlbedo = 1-F`,
  `specularF0.rgb = (F, F, F)`.
- **Primary sky**: `DirectDiffuse.rgb` holds the physical `SkyRadiance()` (sun disk + glow +
  night stars, clamped by the firefly limit), the guide payload is zero and all other buckets are
  zero. It must not be multiplied by the guide.
- **Primary emission is not in any RR signal** (it is additive and cannot be re-modulated by the
  first-bounce guide). Since round 18 it is written to the dedicated RGBA16F `u10` channel:
  `rgb` = terrain `LoadMaterial`/LabPBR or proxy emission clamped to `[0,64]`, `a = 1` on a
  covered primary hit, zero on sky and zero RGB on primary dielectric entries. It never passes
  through RR. `dx12RtPathTraceEmissionCopy` copies it to Java's RGBA16F target, sampled at `t6`;
  if the copy is unavailable the shader's `PT_EMISSION_AVAILABLE=0` branch leaves the previous
  emission-free formula exact for that frame.
- **Dynamic entity/particle proxies** are flat-shaded opaque AABB cubes using their proxy face
  colour/emission material; they pack the same guide layout and reconstruct through the same
  formula. Emission on proxies is likewise absent from the primary signals.
- There are **no direct/indirect scaling constants** in the contract. The only later scales are
  the preview's own display transfer (full-primary) or the existing debug view transforms.

## 3. `DX12_PT_FULL_PRIMARY=1` — full primary radiance reconstruction

`FULL_PRIMARY_PS` ignores `SceneColor` entirely and reads only the four RR-denoised signal
textures plus the dedicated guide texture (`PrimaryGuide`, or the legacy direct alphas in the
fallback branch):

```hlsl
float3 diffuse  = diffuseAlbedo * (NonNeg(DirectDiffuse.rgb) + NonNeg(IndirectDiffuse.rgb));
float3 specular = specularF0 // float3: RGB F0 from t8 when PT_F0_GUIDE_DEDICATED=1
                * (NonNeg(DirectSpecular.rgb) + NonNeg(IndirectSpecular.rgb));
float3 radiance = covered ? (diffuse + specular) : NonNeg(DirectDiffuse.rgb);
radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb); // PT_EMISSION_AVAILABLE=1
```

(Round 31: `specularF0` is a `float3`, decoded from `PrimarySpecularGuide : register(t8)` when
the RGB guide copy is available and otherwise replicated from the scalar 7-bit u6/legacy F0. The
3x3 denoise compares `float3 dF0` with `2.0 * dot(dF0, dF0)`; every other line above is
unchanged.)

- `NonNeg(c) = max(c, 0.0)` is applied per bucket before weighting (RR can ring negative), not
  after the sum, so the guide weights each denoised bucket once.
- The guide is re-applied **once, after RR**; raw (RR-skipped) signals take the identical path.
- Covered: opaque/terrain, flat proxies, and dielectric/water primary hits all use the same
  formula. For water this is exactly `(1-F) * transmitted + F * reflected`, reproducing the
  shader's demodulated Fresnel split.
- Sentinel (`covered == false`): `radiance = NonNeg(DirectDiffuse.rgb)` — the physical sky
  radiance directly, with no guide factor, no carrier blend and no ambient/specular heuristic.
- Primary emission is already linear scene radiance and is added **before** the dedicated
  exposure/ACES/sRGB transfer. The emission buffer is zero on sky, so the sentinel path is
  unchanged. A zero-emission surface gains exactly zero. `DX12_PT_FULL_PRIMARY_EXPOSURE` now
  scales the combined reconstruction + emission in the one tone-map; emission is clamped to 64
  at the source, so extreme emissive colours roll off through ACES rather than hard-clipping in
  scene units.
- No `sceneLinear`, `diffuseGain`, `tint`, `PT_AMBIENT_*` or `PT_SPECULAR_SCALE` term exists in
  this shader. Unlike the guided default this is a **replacement** of the lit image, not a
  modulation of the raster carrier: raster texture detail (per-texel maps are not in the path
  guide either), entity meshes, water carrier colour and raster sun-shadow masks are not used.
  The walk-away sky comes from `SkyRadiance()` in `DirectDiffuse.rgb`, not from the raster sky.

### 3.1 Exposure, tone-map and encode

The reconstruction target is RGBA16F **linear scene radiance** (`sunStrength = 4.0` in the
driver, firefly clamp 64 per bucket). `TONEMAP_FULL_PRIMARY_PS` replaces the default guided
`TONEMAP_PS` for this mode only:

1. read the linear HDR pixel: `c = max(LinearColor.Load(p).rgb, 0.0)`;
2. when auto exposure is on (default for full-primary, §3.3):
   `c *= FullPrimaryAutoExposure()`; `PT_EXPOSURE` (the `DX12_PT_FULL_PRIMARY_EXPOSURE` value,
   default 1.0) is then applied as a fine-tune bias. With `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0`
   the auto factor is compiled out and `PT_EXPOSURE` is the only multiplier, exactly the previous
   manual path;
3. display fit: Narkowicz ACES (same constants already present in `COMPOSITE_PS`):
   `saturate((x * (2.51*x + 0.03)) / (x * (2.43*x + 0.59) + 0.14))` on `c * PT_EXPOSURE`, or —
   only with `DX12_PT_FULL_PRIMARY_TONEMAP=reinhard` — the classic `x / (1 + x)` on the same
   exposed input (compiled `#if PT_FULL_TONEMAP_REINHARD`, default 0 = ACES);
4. one sRGB OETF encode (`1.055*pow(c, 1/2.4)-0.055`, linear segment at 0.0031308) into the
   display colour target.

So the full-primary route is **linear HDR -> (auto exposure) * manual exposure -> ACES|Reinhard
-> sRGB once**. The default route stays **carrier sRGB-decode -> linear modulation -> sRGB
encode only** (no exposure/ACES; the tone-map test and `PathTraceToneMap` document why double
tone-mapping was removed).

For **guided** (`COMPOSITE_PS`), the carrier result is display-linear. The primary emission is
therefore exposed/tone-mapped on its own with the same Narkowicz ACES fit and added before the
existing sRGB encode: `outColor += AcesFitted(NonNeg(PrimaryEmission.rgb))`. Zero emission adds
exactly zero, so default non-emissive pixels keep the previous guided formula; emissive blocks
get a visible white-hot/coloured additive contribution that rolls off instead of clipping.

HDR/paper-white: the output target is the same display-referred colour target the guided preview
writes. Value `1.0` after ACES/sRGB is SDR white and the HDR paper-white anchor; the existing later
HDR blit multiplies linear display values by `paperWhiteNits` for all world pixels, so no nits
value is baked into this pass. Very bright reconstructed pixels are compressed by ACES before that
blit and therefore roll off toward paper white instead of hard-clipping at 1.0 in scene units.

### 3.2 History

`FULL_PRIMARY_HISTORY_PS` is `FULL_PRIMARY_PS` plus the existing Stage-C history binding and the
same relative linear-HDR clamp/mix:

```
lo = max(0, current * 0.75 - 0.02); hi = current * 1.25 + 0.02
current.rgb = lerp(current.rgb, clamp(history.rgb, lo, hi), 0.65)
```

It is selected only while the original camera/size/frame-continuity gate passes and the history
was written by the same preview mode. Any camera cut, resize, frame gap, failed dispatch, or mode
change makes the frame history-less and re-seeds the ping-pong buffer. In steady state with a
static camera the blend converges toward the reconstructed radiance; a single fresh frame is
exact. Material debug never selects a history pipeline.

### 3.3 Auto exposure (`DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE`, default on for full-primary)

The auto exposure is **shader-side** in `TONEMAP_FULL_PRIMARY_TEMPLATE_PS`: no new render pass,
texture, buffer, readback or JNI export was added. Every tone-map pixel evaluates the same 8x8
stratified grid of `Load` points from the linear-HDR buffer (`LinearColor.GetDimensions` gives
the extent; points are cell centres clamped to the last texel). Because all pixels use the same
deterministic sample set, the derived scale is global and spatially uniform — there is no
per-pixel light adaptation and no flicker *within* a frame.

The statistic is a highlight-robust geometric mean of luminance:

```
for each of the 64 grid points:
    lum = clamp(dot(max(LinearColor.Load(g).rgb, 0), Luma(0.2126,0.7152,0.0722)), 0.01, 64.0)
    logAll += log(lum);  if (lum <= 0.75) { logLit += log(lum); litCount++; }
logSum/count = (litCount >= 8) ? (logLit / litCount) : (logAll / 64.0)
avgLum       = exp(logSum / count)
autoGain     = clamp(PT_FULL_AUTO_KEY / max(avgLum, 0.01), 0.05, 8.0)
```

- Luminance is floored at 0.01 and capped at 64 (the path shader's firefly clamp) before the log
  average, so a black or one-pixel-hot frame cannot produce NaN/Inf or an unbounded gain.
- Samples above **0.75 scene-linear** (bright sky, haze, emissive highlights) are excluded when
  at least 8 of the 64 samples remain. This keeps a bright sky from crushing the terrain toward
  black: the target key applies to the non-highlight part of the frame. If fewer than 8 samples
  remain (mostly bright frames) the full-frame log average is used.
- `PT_FULL_AUTO_KEY` (`DX12_PT_FULL_PRIMARY_AUTO_KEY`, default **0.10** scene-linear) is the
  average-luminance target. With the Narkowicz ACES fit, 0.10 maps to about 0.126 display-linear
  / 0.39 sRGB average; the gain is clamped to `[0.05, 8.0]` so near-black frames get at most 8x
  and very bright frames at least 0.05x. The default was calibrated offline against the existing
  round-19 vanilla capture (`docs/evidence/fleet-full-primary-vanilla-20261221.png`): inverting
  its sRGB output and the exposure-1.0 Narkowicz ACES fit per channel gives pre-exposure scene
  luminance; the shader's exact 8x8 grid has 62/64 samples below the 0.75 highlight cutoff with
  geometric mean 0.0250, so key 0.10 predicts gain 4.0x, output mean 0.373 vs 0.203 at exposure
  1.0, median 0.223 vs 0.0596, p90 0.900 vs 0.629, and 0.00% per-channel clipped pixels (key
  0.13 predicts 5.2x, mean 0.411 and 1.14% clipped). This is an offline inversion of an existing
  display-referred capture, not a radiance readback; the lead's live capture decides the final
  appearance.
- The manual `DX12_PT_FULL_PRIMARY_EXPOSURE` (default 1.0) is applied **after** the auto gain as
  an artistic bias; setting it to 0.5/2.0 halves/doubles the calibrated brightness.
  `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0` compiles the auto branch out, restoring the old
  `PT_EXPOSURE`-only tone-map exactly (verified by the `manual_old` DXC variant).
- Cost: 64 RGBA16F point loads and 64 `log` evaluations per tone-map pixel (the same sample
  values for every pixel, so most loads hit cache). This is unmeasured on the GPU; disable auto
  exposure with `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0` for a throughput-sensitive run. It is not
  a histogram/percentile or temporal adaptation: no exposure history is stored, so a sudden
  scene change changes exposure on the next frame. That is acceptable for the opt-in still-
  preview use and is the main reason this remains experimental.
- The computed gain is GPU-side and is **not logged**; the once-only mechanism log prints the
  selected mode, key, tonemap and denoise strength so an A/B run is attributable.

### 3.4 Spatial denoise (`DX12_PT_FULL_PRIMARY_DENOISE`, default 1.0 for full-primary)

`FULL_PRIMARY_PS` adds a small 3x3 spatial filter between the re-applied reconstruction and the
additive emission:

```
radiance = covered ? (diffuse + specular) : NonNeg(dd.rgb);      // unchanged
#if PT_FULL_DENOISE
denoised = DenoiseFullPrimary(p, radiance, covered, diffuseAlbedo, specularF0);
radiance = lerp(radiance, denoised, PT_FULL_DENOISE_STRENGTH);
#endif
#if PT_EMISSION_AVAILABLE
radiance += NonNeg(PrimaryEmission.rgb);                         // unchanged, after the filter
#endif
```

- Each of the eight neighbours is reconstructed with the identical reapply-once contract
  (`FullPrimaryNeighbour`, using the same dedicated-guide decoder or legacy fallback). A
  neighbour is skipped if its coverage sentinel differs from the centre (`nCovered != covered`),
  so sky/covered silhouettes are never blurred into one another.
- The weight depends only on the decoded first-bounce guide:
  `d2 = |nDiffuseAlbedo - diffuseAlbedo|^2 + 2*(nSpecularF0 - specularF0)^2`,
  `w = exp(-d2 / (2*0.12^2))`; the centre tap keeps weight 1 and the result is
  `sum / max(weightSum, 1e-5)`. It does not use the noisy radiance as an edge stop, so noisy
  specular/water pixels of the same material still average, while a different albedo/F0
  (material boundary) is strongly rejected. The filter cannot blur texture detail because
  full-primary has no carrier textures; it can soften shading boundaries that share a guide
  (e.g. a sun-shadow edge on one material) — that is the deliberate trade-off for noise
  reduction.
- `DX12_PT_FULL_PRIMARY_DENOISE` accepts a strength in `[0, 1]` (blend toward the filtered
  result), `on`/`true`/`yes` = 1.0 and `off`/`false`/`no`/`0` = 0. Blank/invalid/non-finite
  values fall back to the default 1.0. With strength 0 the `#if PT_FULL_DENOISE` block is
  compiled out and the reconstruction source is the old one (`manual_old` DXC variant).
- Stage-C history (`FULL_PRIMARY_HISTORY_PS`) is deliberately unchanged: the filter runs once
  per fresh frame before the existing relative clamp
  (`lo = max(0, current*0.75-0.02)`, `hi = current*1.25+0.02`) and 0.65 history mix. History is
  only selected for a camera-continuous, same-size, same-mode frame sequence and there are no
  motion vectors, so raising the history weight or widening the clamp window would trade noise
  for ghosting the unit cannot measure; the static-camera history accumulation plus the new
  spatial filter is the bounded noise change.
- Cost: eight extra reconstructions per pixel, each 4 signal loads + 1 guide load (+ decoder),
  i.e. up to 40 extra texture loads per full-primary pixel; unmeasured on the GPU. Disable with
  `DX12_PT_FULL_PRIMARY_DENOISE=0`.

## 4. `DX12_PT_MATERIAL_DEBUG=1|albedo|f0|metal` — decoded material guide view

This view ignores all radiance RGB buckets and shows only what `DecodeDedicatedGuide` recovered
from the dedicated guide texture (or, only in the `PT_GUIDE_DEDICATED 0` fallback, what
`DecodePrimaryGuide` recovered from the direct alphas). It uses the existing `TONEMAP_PS` (plain
sRGB encode, no ACES, no
exposure), so the linear guide values are displayed with the correct sRGB transfer, and it never
blends Stage-C history.

- Uncovered/sky sentinel (`payload == 0`): constant dark blue-gray
  `float3(0.012, 0.016, 0.024)` (linear). Visibility is therefore visible as a silhouette and a
  black metallic diffuse panel is distinguishable from the background.
- `DX12_PT_MATERIAL_DEBUG=1` (default/mosaic) splits the screen at `uv.x * 3` into three vertical
  thirds:
  - **left third — diffuseAlbedo**: `float4(diffuseAlbedo, 1.0)`. With LabPBR metallic this is
    `BaseColor * (1-metalness)`, so a fully metallic block goes black here.
  - **middle third — specularF0 (RGB, Round 31)**: `F0View(float3)` returns the true RGB F0
    colour: a neutral dielectric stays dark gray (0.04 default), a LabPBR gold/copper metal shows
    its warm albedo-tinted F0. Before the coloured-F0 slice this panel was the fixed warm
    monochrome `float3(F0, F0*0.82, F0*0.40)` of the scalar 7-bit F0; when the RGB guide copy is
    unavailable the panel is that old scalar look replicated across RGB.
  - **right third — derived high-F0 / metal-likely mask**:
    `m = smoothstep(0.08, 0.50, max(specularF0.r, max(specularF0.g, specularF0.b)))`,
    `lerp(float3(0.02,0.06,0.16), float3(0.08,0.95,0.35), m)`. Dielectric F0 is <= 0.07 in this
    path (0.04 default, 0.055 specular, 0.07 glass), so the mask is dark blue for dielectrics and
    green/yellow as the strongest F0 channel rises above the dielectric ceiling.
- Single views: `albedo`/`2` = diffuseAlbedo full screen; `f0`/`3` = true RGB F0 full screen;
  `metal`/`4` = metal-likely mask full screen.

Honest limits of this debug view:

- It is a **guide view, not a metalness/roughness/normal G-buffer**. `metal-likely` is derived
  from the strongest F0 channel only: a LabPBR metal with a low block albedo can produce an F0
  below 0.50 and show only partially green, and a grazing water hit can have F = F0 high enough
  to look "metal-likely" even though it is a dielectric Fresnel guide.
- **Roughness and shading normal are not available in the four signal alpha channels.** The path
  shader writes them to the NRC bridge guide textures `OutGuideNormal` (u4) and `OutGuideAlbedo`
  (u5), but this pass binds only the four signals and the Java-visible guide contract has no
  handles to u4/u5. Adding those bindings would be a native ABI/descriptor change and was out of
  scope; no new ABI was added. Per-texel LabPBR normal/roughness maps are also not part of the
  decoded payload (only block-average values feed the scalar F0/albedo guide).
- The debug view is intentionally not lit: it makes metallic LabPBR (`diffuseAlbedo -> 0`,
  `F0 -> albedo`) visually obvious in a screenshot without depending on exposure or RR quality.
  Since Round 31 the F0 panel is the full RGB F0 (gold/copper tint visible); it falls back to the
  scalar 7-bit value replicated across RGB only when the `t8` copy is unavailable.

### 4.1 `DX12_PT_EMISSION_DEBUG=1|brightness` — primary-emission channel view

Round 21. A diagnostic that reads only the copied emission target (`PrimaryEmission : register(t6)`,
the RGBA16F copy of native `u10`) and writes the display-linear result consumed by the plain
`TONEMAP_PS` sRGB encode. It never reads `SceneColor`, the four RR signals, the guide, or a
radiance bucket, and never blends Stage-C history (`wantHistory` excludes the mode; the history
pipeline is never selected).

- `1`/`on`/`true`/`yes`/`raw`/`linear` (`EMISSION_DEBUG_RAW`) — `return saturate(raw.rgb * 0.25)`:
  raw linear emission at quarter scale (linear 1.0 -> 0.25, linear 4.0 -> 1.0 white).
- `2`/`brightness`/`bright`/`aces`/`tonemap` (`EMISSION_DEBUG_BRIGHTNESS`) —
  `return AcesFitted(raw.rgb * 2.0)`: the same Narkowicz fit the guided preview applies to the
  emission, with a 2x exposure so small values are visible.
- `raw.a < 0.5` (primary sky / uncovered: `u10` alpha is the covered-hit flag, 1 covered, 0 sky)
  -> constant dark blue-gray `float3(0.012, 0.016, 0.024)`: sky is distinguishable from a
  covered, genuinely black (zero-emission) hit.
- `PT_EMISSION_AVAILABLE 0` (the per-frame `dx12RtPathTraceEmissionCopy` returned false) ->
  solid magenta `(1, 0, 1)`: `t6` was not written this frame, so the shader reads nothing.
- `DX12_PT_MATERIAL_DEBUG=emission` (or `emissive`) selects the same raw view without setting the
  emission env var; `DX12_PT_EMISSION_DEBUG` wins when both are set. Precedence overall:
  emission debug > material debug > full-primary > guided.
- The view embeds `#define PT_EMISSION_DEBUG_VIEW 1|2` into `EMISSION_DEBUG_BASE_PS` (static
  env read once at class init). It reuses the dense seven-input preview pipeline (t0..t6):
  `compositePipeline` selects `EMISSION_DEBUG_PS` for `MODE_EMISSION_DEBUG`; the existing
  mode-keyed PSO cache cannot reuse another mode's pipeline, and the full-primary tone-map is
  not used.

Use it to attribute a missing emission effect in one run (details and the decision table are in
`PT-08-PRIMARY-EMISSION.md` "Round 21"): the loader's `_s.emissiveTexels` summary and the native
`LabPBR _s atlas uploaded: ... emissive(1..254)=...` breadcrumb show whether the LabPBR alpha
reached the atlas bytes; the debug view shows whether it reached `t6`; the default/full-primary
captures show whether the preview consumes it.

### Round 23 — reading the `alpha` probe with the emissive atlas

The round-23 probe established that the sampled `_s` `.a` channel is the broken link (RGB/G
sample fine). The fix is a separate t14 emissive atlas (RGBA8_UNORM, `R=G=B=_s alpha`, `A=255`,
same layout/dimensions/UVs as `t12`). `PathTracePipeline::labpbr_flags()` sets bit 2
(`LabPbrAtlasFlags.x & 4`) when it is bound; `SampleLabPbrSidecars` reads `t14.r` for emission
and only falls back to `_s.a` when bit 2 is clear; `DX12_PT_LABPBR_DEBUG=alpha` does the same.

Read the next A=100 vs A=0 run as follows (all with `DX12_PT_EMISSION_DEBUG=1`):

| Finding | Conclusion |
|---|---|
| `LabPBR emissive atlas uploaded: ... t14` and `... emissive=bound` / `LabPBR emissive atlas checked: t14 bound=true` are logged | the derived atlas exists and is bound; the upload path ran. |
| `alpha` probe wall lands in the expected ≈ 89–99 band in the `EMISSION_DEBUG` raw view (linear × 0.25 → sRGB; A=100/255 × 0.25 encodes to ≈ 88, the G=128 metal control measured mean 89 / p99 101) instead of the previous mean 0.5 / max 48 | the t14 `.r` **sampling** path works; emission is reaching `u10` in alpha mode. |
| `alpha` probe still black while `metal` (G=128) is bright and `t14 bound=true` | the loss is in the t14 derivation/upload/copy (or the probe branch), not in `.a` sampling anymore — inspect the derived bytes/breadcrumb next. |
| `emissive=absent` while `specular=bound` | the `_s` upload did not derive/bind the emissive atlas (stale DLL or upload error; check the `LabPBR _s atlas uploaded` / upload-failed lines). |
| Default guided/full-primary view still black on the wall while `alpha` probe is bright | the loss is downstream of the sampled texel (sentinel threshold, u10 write, `t6` copy, preview consumer) — use the Round 21 table. |

No new environment switch is needed: the same `DX12_PT_LABPBR_DEBUG=alpha|metal|rgb` and
`DX12_PT_EMISSION_DEBUG=1` are reused. The only new log lines are the native emissive-atlas
upload/checked lines above.

## 5. Mechanism log lines (opt-in only)

On the first successful path-trace dispatch in an opt-in mode, `System.err` (which reaches
`latest.log`) emits one of:

```
[rt-path-trace] preview mode=FULL_PRIMARY env=DX12_PT_FULL_PRIMARY=1 exposure=<v> autoExposure=<on|off> autoKey=<v> tonemap=<aces|reinhard> denoise=<0..1> formula=diffuseAlbedo*(DirectDiffuse+IndirectDiffuse)+specularF0*(DirectSpecular+IndirectSpecular)+primaryEmission; sky=DirectDiffuse.rgb; emission=u10 linear-HDR added before transfer=<autoExposure*exposure|exposure>-><ACES|Reinhard>->sRGB; history=Stage-C
[rt-path-trace] preview mode=MATERIAL_DEBUG env=DX12_PT_MATERIAL_DEBUG value=<mosaic(albedo|f0|metal-likely)|albedo|f0|metal-likely> panels=[diffuseAlbedo|specularF0|metal-likely]; history=off
[rt-path-trace] preview mode=EMISSION_DEBUG env=DX12_PT_EMISSION_DEBUG value=<raw|brightness> source=t6(PrimaryEmission RGBA16F linear-HDR u10 copy); sentinel=uncovered(alpha<0.5) dark-blue-gray; copy=<available|unavailable(magenta)> view=<raw linear*0.25->sRGB|AcesFitted(linear*2)->sRGB>; history=off
[rt-path-trace] primary guide=dedicated RGBA8_UNORM <w>x<h> native=u6 copy=dx12RtPathTraceGuideCopy preview=t5 layout=rgb:diffuseAlbedo8,a:128|F0_7; sentinel=0 (RR-independent)
[rt-path-trace] primary guide=legacy in-band alphas (dedicated RGBA8 guide unavailable; RR alpha preservation not guaranteed)
[rt-path-trace] primary emission=RGBA16F <w>x<h> native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6 additive=linear-HDR; sky=0
[rt-path-trace] primary emission=unavailable (dx12RtPathTraceEmissionCopy failed; preview emission addition disabled for this frame)
[rt-path-trace] primary specular F0 guide=RGBA16F <w>x<h> native=u9 copy=dx12RtPathTraceSpecularGuideCopy preview=t8 layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated
[rt-path-trace] primary specular F0 guide=scalar fallback (dx12RtPathTraceSpecularGuideCopy failed; u6/legacy F0 replicated across RGB)
```

The Round 31 F0 lines are one-shot (`f0GuideFrames` / `f0GuideScalarFallbackFrames` count
frames); the full-primary and material-debug mode lines also include
`f0Guide=u9-rgb|u6-scalar-fallback` and the full-primary formula string reads
`specularF0RGB*(DirectSpecular+IndirectSpecular)`.

The guide line is printed once when the dedicated guide first succeeds and once if the legacy
fallback is ever taken; it is diagnostic for all modes (including GUIDED, where the guide now
drives broad coverage). The pre-existing `Stage-B guided preview first dispatch ok` line and
the preview-mode lines are unchanged.

## 6. Tests and verification performed

- New `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceDedicatedGuideTest.java` (5 tests,
  round 17): pins the RGBA8_UNORM guide target and t5/t6 binding order, the decode body parity
  and sentinel/coverage bit across all three shaders, the `PT_GUIDE_DEDICATED` switch and
  pipeline-cache key, the copy/fallback selection and mechanism logs, and the new native export
  + ABI manifest/signature/ABI.md entries.
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTracePreviewModesTest.java` (8 tests):
  pins the unchanged guided formula/gain/tint/ambient/specular tokens, unchanged default
  `TONEMAP_PS` (no exposure/ACES), full-primary diffuse/specular/sentinel formula and absence of
  carrier/gain/tint terms, identical `DecodePrimaryGuide` bodies across all three shaders,
  exposure -> ACES -> sRGB ordering and generated exposure substitution, exposure parser
  fallbacks, material-debug panel/view tokens and absence of RGB signal reads, exact env names,
  parser vocabularies, material-debug precedence, once-only static env reads, mode-keyed PSO
  cache keys, mode-tagged history invalidation, no-history debug gate and opt-in mechanism logs.
- Command run (from repo root):
  `java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.PathTracePreviewModesTest' --no-daemon`
  with `JAVA_HOME=C:\Users\ShibbityShwab\AppData\Roaming\PrismLauncher\java\temurin25\jdk-25.0.5.1+2-jre`,
  `GRADLE_USER_HOME=<repo>\.gradle`, `TEMP=TMP=<repo>\renderer\target\tmp-test`: exit 0.
- The same test class was re-run with `--rerun-tasks` and
  `DX12_PT_FULL_PRIMARY=1 DX12_PT_MATERIAL_DEBUG=1 DX12_PT_FULL_PRIMARY_EXPOSURE=0.75` set:
  exit 0 (generated `MATERIAL_DEBUG_PS` and `TONEMAP_FULL_PRIMARY_PS` follow the env values).
- Full `java-mod\gradlew.bat -p java-mod build --no-daemon` with the same Java/Gradle/temp
  environment: `BUILD SUCCESSFUL`, exit 0 (all Java tests plus jar assembly).
- HLSL syntax: the generated Java shader variants were extracted and compiled with Windows SDK
  DXC (`10.0.26100.0/x64/dxc.exe`) as `ps_6_2` with `-WX`. Round 17 re-checked **18** variants:
  guided, guided-history, full-primary, full-primary-history, material-debug views 1–4 each in
  the `PT_GUIDE_DEDICATED=1` and `=0` form, plus both tone-maps: all compiled, exit 0. This
  checks syntax/intrinsics only; no shader was dispatched on a GPU.
- Rust round 17: `cargo test -p redstone-rt --lib --offline` (209 passed), `redstone-shaders`
  (catalog build with DXC), `redstone-rt --test path_trace_gpu --no-run`, and
  `redstone-native --lib` (87 passed) all exit 0; `gen_abi.py --check` OK with 205 Java
  descriptors / 199 exports / 8 additions. No shader-pack, FFX/NRC internals, config, deploy or
  client changes were made.

### Round 18 verification (PT-08/P-020d)

- New `PathTracePrimaryEmissionTest` (4 tests): RGBA16F target/u10 copy/t6 binding and t7
  history, guided ACES addition ordering and full-primary pre-exposure addition, material-debug
  exclusion, emission-availability PSO/cache keying and defines, and the new export/ABI pins.
- Updated `PathTraceDedicatedGuideTest` and `PathTracePreviewModesTest` for the dense seven-input
  preview binding table (t0..t6, history t7). No test was removed or skipped.
- Rust tests added for the CPU emission formula (`saturate(albedo) * emissive * 4`, HDR clamp,
  sky/covered texel, full-primary and guided additive helpers), source/wiring pins, descriptor
  pins (UAV count 11, descriptors 25, u10) and native emission-copy validation (same-size
  RGBA16F). `redstone-rt` passed 213 tests (1 ignored), `redstone-native` passed 88 tests (22
  ignored, workspace TEMP/TMP), and `redstone-shaders` compiled the updated HLSL and passed 48
  tests/doctests. ABI regenerated: 206 Java descriptors, 199 frozen exports, 9 additions.
- Extracted Java preview shaders were compiled with DXC `ps_6_2 -WX` across the guide/emission
  availability combinations; see `PT-08-PRIMARY-EMISSION.md` for the exact matrix and commands.

### Round 21 verification (emission debug + alpha breadcrumbs)

- New `PathTraceEmissionDebugTest` (4 tests): `DX12_PT_EMISSION_DEBUG` parser/default-off and
  material-debug `emission` alias, precedence (emission debug > material debug > full-primary >
  guided), shader t6-only reads with sky/copy sentinels and raw/brightness formulas, the
  emission-debug mode branch + history exclusion + mechanism log tokens, and a synthetic RGBA
  PNG with `_s` alpha 100 decoded through the production `LabPbrAtlasLoader.decodePng` into a
  `LabPbrAtlas` (RGB + alpha preserved, `emissiveTexelCount()` == copied texels, alpha 255
  sentinel and alpha 0 neutral cases).
- `PathTracePreviewModesTest` updated only for the new `previewMode` arity and the emission-debug
  history guard; `PathTracePrimaryEmissionTest`, `PathTraceDedicatedGuideTest` and
  `LabPbrAtlasTest` unchanged and green. No test/assertion removed or skipped.
- Rust: `redstone-rt` 214 passed (1 ignored) with the new `labpbr_specular_alpha_counts` unit
  test; `redstone-shaders` 27+12+8+1; `redstone-native` 88 passed (22 ignored). Java full build
  green. No HLSL edit and no live/GPU verification in this round.

Expected runtime behavior (to be confirmed in a live A/B by the owner of the client window):

- Unset env: the same guided-raster formula, but **not** pixel-identical to round 16 when RR is
  active: the dedicated guide now covers every primary hit instead of only alpha-surviving
  pixels, so `diffuseGain`/tint/ambient/specular modulation is visible across terrain/entities
  and the synthetic-LabPBR metallic response should now appear. (Round-15's measured 0.196/255
  wall diff was the symptom of the guide loss.) The dedicated log line names the route; if the
  legacy fallback line appears the old sparse behaviour is expected.
- `DX12_PT_FULL_PRIMARY=1`: lit terrain should become path-primary only — smoother/block-average
  lighting, no raster textures or entity meshes, no raster shadow mask; metallic LabPBR blocks
  should lose diffuse and gain bright specular reflections; sky should be the physical
  `SkyRadiance()` rather than the raster sky. Radiance is no longer modulated by `diffuseGain`
  or tinted, so absolute brightness may differ from the guided preview; tune only with
  `DX12_PT_FULL_PRIMARY_EXPOSURE` (default 1.0).
- `DX12_PT_MATERIAL_DEBUG=1`: an always-on three-panel material view; no history, so screen
  boundaries stay crisp. With the round-15 synthetic LabPBR pack, fully metallic blocks should
  show black in the left panel and bright warm/green in the middle/right panels, while ordinary
  blocks show their albedo and stay dark in the F0/metal panels.

## 7. Residual risks / open items

1. **No live/GPU verification in this unit.** Shader compilation through DXC and Java tests are
   evidence of syntax/source contracts, not of a rendered image. The live client was deliberately
   not launched, stopped, deployed, or GPU-tested.
2. **Primary emission is now present** in guided and full-primary through the dedicated u10
   channel (round 18 / PT-08). Terrain block-average emission is still a scalar per block; only
   packs with `_s` sidecars have per-texel emissive colour, and translucent primaries carry no
   entry emission. The live appearance / HDR roll-off is not yet GPU-verified.
3. **RR receives path-owned guides u7..u9** since PT-01 (see `PT-01-RR-PATH-GUIDES.md`); the
   earlier note that RR still consumes raster normal/albedo guides is superseded. Depth and
   motion remain the shared G-buffer's. The legacy alpha-preservation fallback is known not to
   hold in-world (round 16); the dedicated route is now the primary.
4. **NRC path bridge must remain off** (`DX12_NRC_PATH_BRIDGE` default off): its additive
   display-space correction assumes the guided preview's units and would corrupt full-primary
   radiance / material-debug output if enabled. The existing bridge code was not changed.
5. **HDR paper-white** is delegated to the existing post-preview HDR blit; no nits calibration was
   measured. ACES is applied before that blit, as it is for the default preview's ACES-less SDR
   carrier only after the dedicated full-primary tone-map.
6. **Round-17 coverage is source/CPU-verified only.** The dedicated guide path (u6 write, native
   copy, Java t5 bind, decode) has not been run on a GPU or in the live client by this unit.
   `dx12RtPathTraceGuideCopy` also adds one render-resolution RGBA8 copy and one extra SRV per
   frame (unmeasured; expected < 1 ms at 1280x720). If RR's RGB output still looks wrong, the
   guide/coverage is no longer the suspect — read back the dedicated guide and material-debug
   view together.
7. **Material debug cannot show roughness or normal**, and `metal-likely` is a heuristic derived
   from the strongest F0 channel (see caveats in §4). Coloured metal F0 is carried since Round 31
   via the RGB `u9` guide copy (`t8`, `dx12RtPathTraceSpecularGuideCopy`); the scalar 7-bit `u6`
   F0 remains only as the fallback. Per-texel F0/roughness/normal maps are still not part of the
   decoded guide (only ~11-bit RGBA16F sqrt F0 + 8-bit diffuse albedo).
8. **Round 26 auto exposure and denoise are GPU-unverified here.** The 8x8 log-average grid,
   highlight cutoff 0.75, key 0.10 and gain clamp were chosen from the ACES transfer maths and
   an offline inversion of the round-19 vanilla capture (62/64 grid samples lit, geometric mean
   0.0250 -> 4.0x gain; see §3.3), not from an in-world luminance readback or a new capture.
   They are compile-time constants / env values (no new ABI or readback), so calibrating them
   further means changing the template constants or env, not adding a pass.
   The auto-exposure cost (64 loads + logs per tonemap pixel) and the denoise cost (up to 40
   extra loads per full-primary pixel) are unmeasured; both have opt-out env switches.
9. **Spatial denoise is a 3x3 single-frame guide filter, not a learned/AOD denoiser.** It
   reduces within-material noise after RR but cannot reconstruct detail, and it can soften
   shading edges that share a guide. Silhouette aliasing is bounded by the binary coverage
   sentinel (no cross-coverage blend), so 1-sample geometric edges are not made
   anti-aliased by the filter; Stage-C history still supplies temporal accumulation for a
   stationary camera. Ghosting on animated surfaces was not measured in this round.

---

## 8. Round 26 verification (full-primary quality slice, 2026-12-21)

No GPU, live client, deploy, instance config or GPU test was run by this unit; the lead owns
the rebuilt-DLL A/B captures.

### Environment commands for the lead's A/B

All are read once at JVM class initialization, so the client must be restarted between variants.
`DX12_PT_FULL_PRIMARY` stays opt-in; with it unset the guided/default preview is byte-for-byte
the old source (no `PT_FULL_*` define is prepended to any non-full-primary pipeline).

```powershell
# 1. New full-primary default: auto exposure ON (key 0.10), ACES, 3x3 denoise 1.0, history ON.
$env:DX12_PT_FULL_PRIMARY='1'

# 2. Old manual path exactly (no auto exposure, no denoise): exposure 1.0 unless overridden.
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE='0'
$env:DX12_PT_FULL_PRIMARY_DENOISE='0'

# 3. Fixed calibrated manual exposure (if auto is not wanted): e.g. 2.5x, denoise ON or OFF.
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE='0'
$env:DX12_PT_FULL_PRIMARY_EXPOSURE='2.5'

# 4. Auto exposure with a brighter/darker target key (0.10 default; 0.2 = brighter target).
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_AUTO_KEY='0.2'

# 5. Optional Reinhard transfer instead of ACES.
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_TONEMAP='reinhard'

# 6. Partial denoise / denoise off.
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_DENOISE='0.5'
#    or DX12_PT_FULL_PRIMARY_DENOISE='off'

# 7. Auto exposure with manual bias: auto gain is multiplied by 1.0 (or set e.g. 0.75/1.5).
$env:DX12_PT_FULL_PRIMARY='1'; $env:DX12_PT_FULL_PRIMARY_EXPOSURE='1.5'

# 8. Control: default guided preview (unset full-primary, material/emission debug).
Remove-Item Env:DX12_PT_FULL_PRIMARY -ErrorAction SilentlyContinue
```

Expected mechanism line on first full-primary dispatch (`System.err` -> `latest.log`):

```
[rt-path-trace] preview mode=FULL_PRIMARY env=DX12_PT_FULL_PRIMARY=1 exposure=1.0 autoExposure=on autoKey=0.1 tonemap=aces denoise=1.0 formula=diffuseAlbedo*(DirectDiffuse+IndirectDiffuse)+specularF0*(DirectSpecular+IndirectSpecular)+primaryEmission; sky=DirectDiffuse.rgb; emission=u10 linear-HDR added before transfer=autoExposure*exposure->ACES->sRGB; history=Stage-C
```

With `AUTO_EXPOSURE=0`, `TONEMAP=reinhard`, `DENOISE=0.5`, `AUTO_KEY=0.2`, the same line shows
`autoExposure=off autoKey=0.2 tonemap=reinhard denoise=0.5 ... transfer=exposure->Reinhard->sRGB`.
The GPU-computed auto gain itself is intentionally not logged (no readback was added); the
predicted gain from a readback of the linear buffer is
`autoExposureGain(avgLum, key)` in Java (`clamp(key / max(avgLum, 0.01), 0.05, 8.0)`), with the
shader's highlight-robust average described in §3.3.

### Tests and compile gates run in this round

- New `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceFullPrimaryQualityTest.java` (4
  tests): env names and parser defaults/fallbacks (auto default ON, explicit off vocabulary,
  key 0.10 fallback, ACES default/Reinhard opt-in, denoise strength/off/on/clamp), CPU mirror
  of the auto-exposure gain (`key/max(avg,0.01)` clamped to `[0.05, 8.0]`), the tone-map
  template's 8x8 grid / highlight cutoff / ordering (load -> auto gain -> Reinhard or
  ACES * PT_EXPOSURE -> sRGB), the guide-edge-aware 3x3 denoise contract and its position
  between base reconstruction and emission, and full-primary-only define prepending plus the
  once-only mechanism-log tokens. Existing preview/emission/guide/debug tests were left
  untouched and still pass (their pinned default guided text, full-primary base strings,
  history strings and tone-map substitution unchanged).
- Targeted Java:
  `java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.PathTracePreviewModesTest' --tests 'com.xgdt.dx12.dx12.PathTraceDedicatedGuideTest' --tests 'com.xgdt.dx12.dx12.PathTracePrimaryEmissionTest' --tests 'com.xgdt.dx12.dx12.PathTraceEmissionDebugTest' --tests 'com.xgdt.dx12.dx12.PathTraceFullPrimaryQualityTest' --no-daemon`
  with `JAVA_HOME=<temurin25>`, `GRADLE_USER_HOME=<repo>\.gradle`,
  `TEMP=TMP=<repo>\renderer\target\tmp-test` — exit 0; 24 tests, 0 failures/errors/skips
  (PathTracePreviewModesTest 8, DedicatedGuide 4, PrimaryEmission 4, EmissionDebug 4, new
  FullPrimaryQuality 4). Re-run with `--rerun-tasks` and
  `DX12_PT_FULL_PRIMARY=1 DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0 DX12_PT_FULL_PRIMARY_AUTO_KEY=0.2 DX12_PT_FULL_PRIMARY_TONEMAP=reinhard DX12_PT_FULL_PRIMARY_DENOISE=0.5 DX12_PT_FULL_PRIMARY_EXPOSURE=0.75`
  — exit 0 (generated sources/defines follow the env values).
- DXC: `renderer/target/tmp-test/extract_pt_shaders.py` mirrors the Java text blocks and
  replacements and compiles each generated source with Windows SDK
  `10.0.26100.0/x64/dxc.exe -T ps_6_2 -E main -WX`: **46 variants compiled, exit 0**
  (16 guided non-history/history for guide 0/1 × emission 0/1, 1 default tone-map,
  20 full-primary non-history incl. 4 option sets × guide/emission and template defaults,
  8 full-primary history × guide/emission × {default, mid Reinhard, template defaults},
  5 full-primary tone-maps {default, manual_old, mid_reinhard, reinhard_manual, template
  defaults}). The `manual_old` variants compile the auto-exposure-off + denoise-off code path;
  `mid_reinhard` compiles auto-exposure-on + Reinhard + denoise 0.5. Syntax/intrinsics only;
  no shader was dispatched on a GPU.
- Source scope: only `Dx12PathTracePass.java`, the new Java test and docs were edited.
  `Dx12RtShadowDriver.java`, `Dx12Native.java`, `rt_path_trace.hlsl`, `path_trace.rs`,
  `rtpso.rs` and `state.rs` were not changed: no new native export, descriptor, UAV, ABI or
  HLSL signal was needed. No FFX/NRC internals, LabPBR Java, config/UI, bench/scripts or
  `Cargo.lock` were touched.
- Full `java-mod\gradlew.bat -p java-mod build --no-daemon` with the same environment:
  **BUILD SUCCESSFUL**, exit 0, **25 suites / 156 tests, 0 failures, 0 errors, 0 skipped**
  (the full build also includes the other in-tree Java tests, e.g. LabPbrSidecarTest).
- Rust (no Rust/HLSL source changed this round): `cargo fmt --all -- --check` exit 0;
  `cargo test -p redstone-rt --lib --offline` **220 passed, 1 ignored**; `cargo test -p
  redstone-native --lib --offline` **88 passed, 22 ignored**; all exit 0 with `TEMP/TMP` in
  `renderer/target/tmp-test`.

### Expected runtime behavior (to confirm in the lead's captures)

- Vanilla with defaults: the same full-primary radiance reconstruction and Stage-C history, but
  the image should be brighter and the terrain no longer crushed toward black; the 3x3
  guide-weighted filter should visibly reduce speckle/ragged noise inside terrain, foliage and
  water while keeping sky/covered silhouettes crisp because coverage is never blended. Bright
  sky near white is expected because auto exposure targets the non-highlight samples. For the
  same round-19 vanilla pose the offline inversion predicts auto gain **4.0x** (key 0.10, 62/64
  lit grid samples, geometric mean 0.0250); display mean rises 0.203 -> 0.373, median
  0.0596 -> 0.223, p90 0.629 -> 0.900 and no per-channel clipping. The predicted
  exposure-only preview (no denoise, since denoise needs GPU frames) is saved at
  `renderer/target/tmp-test/predicted_auto_key010_gain4_preview.png` for comparison.
- `AUTO_EXPOSURE=0 DENOISE=0 EXPOSURE=1.0`: pixel-equivalent to the round-24/round-19 full-
  primary output (same reconstruction, history, ACES and transfer; only a new compile-time
  `#if` block is compiled out).
- `TONEMAP=reinhard`: lower-contrast highlights and less saturated bright areas than ACES;
  useful as an A/B against blown sky.
- Guided/default preview with `DX12_PT_FULL_PRIMARY` unset: unchanged shader text and
  pipeline sources; no `PT_FULL_*` define is prepended.

## 9. Round 31 verification (coloured-metal RGB F0 guide, 2026-12-21)

Full mechanism, format/ABI impact, commands and residuals: `PATH-TRACE-COLOURED-F0-2026-12-21.md`.
Summary:

- **Mechanism:** the four RR signals keep their exact albedo-free RGB values. `rt_path_trace.hlsl`
  adds `primarySpecularF0RGB` (`= f0` for opaque/proxy, `= float3(F,F,F)` for water/glass/ice) and
  writes it sqrt-encoded to `u9` (`OutRRGuideSpecular`). `u6` and the legacy alpha payload keep
  the scalar `f0.x`. The new additive native export `dx12RtPathTraceSpecularGuideCopy` copies
  `u9` (RGBA16F, `path_rr_specular_guide()`) into the pass's RGBA16F target at `t8`; the three
  preview shaders decode `sqrt` with `DecodeSpecularGuide` (`s = saturate(rgb); s*s`) and
  override the scalar fallback when the copy succeeds. Guided composite multiplies its specular
  bucket by the RGB F0, full-primary multiplies by RGB F0 and denoises with `dot(dF0,dF0)`, and
  material-debug shows true RGB F0 / max-channel metal-likely.
- **ABI / format:** one new additive ABI v2 native
  `dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle)` (208 Java descriptors,
  11 manifest additions, `gen_abi.py --check` OK, `doc=fresh`). `u9`'s register/format is
  unchanged; no new UAV/texture/root constant/descriptor count (`PATH_TRACE_UAV_COUNT=11`,
  `PATH_TRACE_DESCRIPTORS=26`). Java preview SRV table is now always nine entries `t0..t8`
  (history stays `t7`); pipeline cache keys include the F0-copy availability and the define
  `PT_F0_GUIDE_DEDICATED 1|0` gates the t8 read. Fallback = scalar u6/legacy F0 replicated.
- **Tests run here:** `cargo fmt --all`; `cargo test -p redstone-rt --lib --offline` 222 passed
  (2 new: coloured gold/copper guide round-trip + per-channel reapply, and cross-source/ABI pin);
  `cargo test -p redstone-shaders --offline` 8 passed + doctest (DXC compile); `cargo test -p
  redstone-ffx --lib --offline` 157 passed (test-only Java token update); `cargo test -p
  redstone-native --lib --offline` 88 passed, 22 ignored; `cargo test -p redstone-rt --test
  path_trace_gpu --no-run --offline` compiles; `gradlew.bat test --offline --no-daemon` BUILD
  SUCCESSFUL including new `PathTraceColouredF0Test` (5 tests) and the updated preview/guide/
  emission/quality tests; `gen_abi.py --check` OK. No GPU, client, deploy or instance config was
  touched.
- **Expected effect:** with the new DLL, gold/copper LabPBR metal highlights in
  `DX12_PT_FULL_PRIMARY=1` and the default guided preview should carry their warm tint instead
  of neutral grey; `DX12_PT_MATERIAL_DEBUG=f0` should show warm coloured metal patches. Non-metal
  dielectrics/water keep neutral F0 (same as scalar within RGBA16F precision). Mechanism logs:
  `primary specular F0 guide=RGBA16F ... native=u9 copy=dx12RtPathTraceSpecularGuideCopy
  preview=t8 layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated` (or the
  `scalar fallback` line). No image-difference numbers are claimed by this unit; the lead's
  rebuilt-DLL A/B is the runtime gate.

## 10. Round 27 verification (full-primary gain pass + history hooks, 2026-12-21)

Full mechanism, formulas, commands, expected A/B and residuals:
`FULL-PRIMARY-QUALITY-IMPROVEMENTS-2026-12-21.md`. Summary:

- **E1 (cost):** `FULL_PRIMARY_GAIN_PS` evaluates the identical 8x8 highlight-robust log-average
  once per frame into a 1x1 RGBA16F ping-pong target; the full-primary tone-map reads
  `AutoExposure.Load(int3(0,0,0)).r` at `t1` instead of running 64 loads + 64 logs per pixel.
  The target exposes `(finalGain, rawGain, avgLum)`. `DX12_PT_FULL_PRIMARY_GAIN_PASS=0` keeps
  the old per-pixel helper as an opt-out/A-B fallback. No new native export, descriptor, ABI or
  HLSL file was added.
- **E2 (exposure stability):** optional gain EMA (`DX12_PT_FULL_PRIMARY_EXPOSURE_EMA`, default
  0/off; `on` = 0.25) with a per-frame ratio clamp (default 2.0, env override), reseeded on the
  first frame, frame gap, resize, mode change or a single-frame camera translation > 16 blocks.
  `dx12RtRadianceStats` reads the previous 1x1 gain on a 30-frame diagnostics cadence and logs
  `[rt-path-trace] full-primary auto-exposure gain=<final> raw=<raw> avgLum=<avg> ...` (set
  `DX12_PT_FULL_PRIMARY_GAIN_LOG=0` for clean timing runs).
- **E3 (history validity):** when `DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE=1`, the linear buffer's
  unused alpha stores a coverage bit + 256-level guide-material hash (sky 0.0, covered
  0.5..1.0); the history shader rejects (`return current`) a sample whose tag differs or whose
  RGB is non-finite, preventing covered/sky edge history smear and black holes. Default off.
  Clamp factors/bias/weight are env sweep hooks with the old defaults 0.75/1.25/0.02/0.65.
- **Verification:** full offline Java build **29 suites / 180 tests, 0 failures/errors/skips**;
  env-override targeted run 34 tests exit 0; DXC compiled **116** extracted variants
  (`ps_6_2 -E main -WX`) with 0 failures, covering guided (unchanged), full-primary
  non-history/history, history validate on/off, sweep values, gain-pass/old-per-pixel tonemaps
  and the gain shader seed/EMA. No GPU, live client, deploy or instance config was touched.
- **Scope:** only `Dx12PathTracePass.java`, the associated Java tests and docs changed. Default
  guided, material/emission debug, NRC-only and all non-full-primary pipelines are unchanged.

## 中文摘要

### 背景
第 15 轮已加载并绑定合成 LabPBR 资源包（1322 个方块，金属 `_s` + 强 `_n`），但默认路径追踪预览
`COMPOSITE_PS` 是引导式栅格叠加：它只用 `diffuseGain`、`tint` 和少量高光/环境项调制栅格载体，
并不真正用四路 RR 信号重建主光线辐射亮度，所以画面看起来几乎不变。

### 第 17 轮更新（2026-12-21）：专用引导纹理
第 16 轮运行时材质调试视图几乎全是天空/未覆盖哨兵：RR 去噪器不保证把直接信号 alpha 中的引导
带过其处理流程（`ffx_denoiser.h` 输入 alpha 为 Undefined），编码/解码与通道本身无误。故第 17 轮
改为由路径 raygen 写入**专用全分辨率 RGBA8_UNORM 引导纹理**（原生 u6：`rgb`=线性漫反射反照率 8 位，
`a = 128 | F0_7`，全零=天空/未覆盖哨兵），经新导出 `dx12RtPathTraceGuideCopy` 复制到 Java 预览目标，
三种预览着色器在 `PT_GUIDE_DEDICATED=1` 分支以 `PrimaryGuide : register(t5)` 读取（第 18 轮后
历史固定为 t7，t6 让给主光线自发光通道）。旧的直接 alpha 打包仅在该复制不可用时作为
`PT_GUIDE_DEDICATED=0` 回退；管线缓存
同时按模式/格式与引导可用性键控。因此默认引导预览现在对所有覆盖像素生效（不再与第 16 轮逐字节
相同），但引导布局与精度（漫反射 8 位 + 标量 F0 7 位）不变。

### 新增预览模式
1. **`DX12_PT_FULL_PRIMARY=1`**：完全丢弃 `SceneColor` 载体，只读四路 RR 去噪信号和专用引导
   （不可用时回退到直接信号 alpha）中解码出的第一跳材质引导：
   - `diffuse = diffuseAlbedo * (NonNeg(DirectDiffuse.rgb) + NonNeg(IndirectDiffuse.rgb))`
   - `specular = specularF0 * (NonNeg(DirectSpecular.rgb) + NonNeg(IndirectSpecular.rgb))`
   - 有覆盖：`radiance = diffuse + specular`，第 18 轮起再加入 u10 主光线自发光；天空/未覆盖哨兵（payload == 0）：
     `radiance = NonNeg(DirectDiffuse.rgb)`，直接使用物理 `SkyRadiance()`，不乘引导。
   - 对不透明方块、扁平实体代理、水/玻璃主命中（`diffuseAlbedo=1-F, specularF0=F`）一体适用；
     不透明金属满足 `diffuseAlbedo=色* (1-metal)`、`F0=lerp(0.04,色,metal)`。
   - 专用色调映射：`曝光(默认1.0)` → Narkowicz ACES 拟合 → 一次 sRGB 编码，输出到原显示目标；
     1.0 即 SDR 白 / HDR paper white 锚点，后续 HDR blit 再乘 `paperWhiteNits`。默认模式不经过
     ACES/曝光。
   - Stage-C 历史（相机连续时的相对 HDR 钳制 + 0.65 混合）在 `FULL_PRIMARY_HISTORY_PS` 中保留；
     切换模式/相机跳变/尺寸变化/失败会自动使历史失效并重新播种。
2. **`DX12_PT_MATERIAL_DEBUG=1`**（或 `albedo`/`f0`/`metal`）：只显示解码后的材质引导，不读取
   任何辐射 RGB，不做光照，不使用历史：
   - `1`：左 1/3 = `diffuseAlbedo`；中 1/3 = 标量 `F0`（暖灰）；右 1/3 = 由 F0 推导的
     `smoothstep(0.08, 0.50, F0)`「高 F0 / 可能为金属」掩码（蓝→绿），天空哨兵为深蓝灰背景。
   - 金属 LabPBR 方块在左图变黑、中图变亮，金属特征一目了然；`metal-likely` 只是由标量 F0
     推导的指示，不是精确金属度（低反照率金属可能不饱和，掠射水面 F 也会偏高）。
   - 粗糙度与法线不在四路信号 alpha 里：路径追踪把法线/粗糙度写入 NRC 桥接引导纹理 u4/u5，
     本 pass 无这些绑定，且不新增 ABI，故不显示；每纹理的 LabPBR `_n`/`_s` 贴图也不在引导载荷中。
3. **`DX12_PT_FULL_PRIMARY_EXPOSURE`**：可选的正有限浮点曝光倍数，默认 1.0；非法值回退 1.0。

### 默认与安全
- 两个模式变量都未设置时仍使用 `COMPOSITE_PS` / `COMPOSITE_HISTORY_PS` / `TONEMAP_PS` 主体与
  引导式栅格公式、不打印模式日志；第 17 轮改为经专用引导驱动（覆盖全部主命中，故在 RR 激活时
  不再与第 16 轮逐字节相同；专用复制不可用时回到旧的稀疏行为并打印回退日志）。
- 环境变量在类初始化时一次性读入 `static final`（JVM 类初始化线程安全）；管线缓存按模式、格式
  及引导可用性键控，历史带模式/引导标记，杜绝跨模式/跨引导复用。修改模式需重启进程。
- 第 17 轮改动了 `rt_path_trace.hlsl`、`rtpso.rs`、`path_trace.rs`、`state.rs`/新 JNI 导出、
  `Dx12Native.java`、`Dx12PathTracePass.java` 与 ABI 清单/签名/ABI.md；未动 FFX/NRC 内部、配置、
  实例或部署脚本；未启动/停止/部署客户端。
- 第 17 轮新增 `PathTraceDedicatedGuideTest`（5 个测试）并新增 Rust CPU/源码约定测试；DXC 以
  `ps_6_2 -WX` 编译了 18 个预览着色器变体（`PT_GUIDE_DEDICATED=0/1` × guided/history/full/
  history/full+debug 1–4 + 两个 tone-map，仅语法/内建函数检查，无 GPU 调度）。

### 已知限制
- **第 18 轮 / PT-08 更新：** 主光线自发光已改为独立 RGBA16F 线性 HDR 通道（u10，上限 64），
  经 `dx12RtPathTraceEmissionCopy` 复制到 Java 的 t6 目标；全主辐射模式在曝光/ACES/sRGB 前
  叠加，引导模式在显示线性空间叠加经 ACES 压缩的贡献，材质调试忽略。四路 RR 信号仍不含自发光。
  详见 `PT-08-PRIMARY-EMISSION.md`；该通道的 GPU/实机画质仍未由本单元验证。
- PT-01 之后 RR 使用路径 raygen 写入的 u7..u9 引导（深度/运动仍来自共享 G-buffer）；第 17/18 轮
  的 u6/u10 写入→复制→t5/t6 读取及 GPU 实际画质本次未做硬件验证。
- NRC 路径桥接（`DX12_NRC_PATH_BRIDGE`）必须保持关闭；其显示空间加性修正假设默认引导预览。

### Round 22：LabPBR `_s` 原始采样探针（与 `DX12_PT_EMISSION_DEBUG` 配合）
- 新增 `DX12_PT_LABPBR_DEBUG=1|rgb|alpha|metal`（默认未设置/0/未知值 = 关闭，默认发光与预览
  逐字节不变）：`rgb` 将不透明主命中的 u10 发光 RGB 替换为着色时实际采样的原始 `_s` RGBA 的
  RGB；`alpha` 把采样 alpha（LabPBR 自发光）复制到 RGB；`metal` 把采样 G（F0/金属）复制到 RGB。
  用 `DX12_PT_EMISSION_DEBUG=1` 查看（raw*0.25 普通 sRGB）。
- 语义：探针只替换 RGB，u10 alpha 恒为 1（覆盖命中哨兵）。Java `EMISSION_DEBUG_PS` 将
  `raw.a < 0.5` 视为天空，若把 A=100/255=0.392 的原样 alpha 写入 u10 会误显示为天空；故
  alpha 通过 RGB 复制观察。代理立方体和未绑定 `_s` 时覆盖命中显示黑色。
- 实现：`state.rs` 读取环境变量并调用 `PathTracePipeline::set_labpbr_debug_mode`；模式打包在
  `LabPbrAtlasFlags.x` 第 8..15 位（无 ABI/根签名/配置改动）；着色器共用
  `LabPbrSampleSpecularSidecar`，与真实着色路径使用同一 `attributes.uv`/footprint LOD/过滤。

### Round 24：LabPBR 探针"全中性"的根因与修复（sidecar 图集未对齐 stitcher UV 内边距）

- 第 24 轮实测（lead 运行）：全方块合成包 `_s=(120,128,0,100)` 下，`DX12_PT_LABPBR_DEBUG=rgb`
  的地形墙面 meanRGB 为 `[52.28, 91.62, 0.52]`，等于中性填充 `(42,128,0,0)` 而非合成色
  `(120,128,0)`（预期 sRGB≈`[96,99,0]`）；`alpha` 探针也接近 0。即采样落在未绘制的图集区域。
- 根因（MC 26.4 字节码，详见 `renderer/docs/P-020c-LABPBR.md` §9）：烘焙 UV 是**归一化、图集全局**
  的 `sprite.getU/getV`（`BakedQuad.packedUV` → 调色板 corner+12 → hit attribute 原样传递），
  但 `TextureAtlasSprite` 的 UV 原点为 `(getX()+padding, getY()+padding)`，其中
  `Stitcher.padding = (1 << mipLevel) << clamp(maxAnisotropyBit-1, 0, 4)`（mipLevel=4、关闭各向异性
  时为 16 px）。`LabPbrAtlasLoader` 却按原始 `getX()/getY()` 绘制 sidecar，整体偏移 `padding`
  个纹素，16×16 方块恰好全部读到相邻单元的未绘制 padding（中性填充）。`t11` 基础反照率本来就
  正确（基础图集内容确实在 padding 后的位置）；着色器与 Rust 无需改动。
- 修复：`LabPbrAtlasLoader.uvBasisOrigin(u0, atlasSize)`（`round(u0*atlasSize)` 并钳制）配合
  `sprite.getU0()/getV0()` 作为 sidecar 绘制原点；padding 为 0 时与原 `getX()` 完全一致。
  `BuildResult` 与 Java 摘要行新增 `uvOriginPadded=<n> uvOriginPadMax=<n>px`（运行时日志
  `path-trace LabPBR sidecar atlases:` 末尾），非零值证明修复生效。
- 修复后探针预期：`rgb` 墙面 meanRGB ≈ `[96,99,0]`；`alpha` ≈ 88（A=100 → 0.392 → ×0.25 → sRGB，
  与 t14 复制通道一致）；A=0 全黑；`metal`（G=128）≈ 99 仍为正对照。默认（非调试）着色路径
  随之读到正确的逐纹素 `_s/_n`；无 sidecar 的普通包/原版回退不变。
- 验证：Java `LabPbrAtlasLoaderTest` 3 个测试（UV 基准原点公式；64² 图集/16 px padding 下按烘焙
  UV 采样得到合成 `_s/_n` 颜色，而旧原点复现中性填充失败；源码钉住新调用与摘要字段）；
  `gradlew build` 133 测试全绿；Rust/着色器测试与 DXC 编译通过（仅 Java 变更，着色器未改）。
  本单元未运行客户端/GPU，需 lead 重建 jar 后重跑 RGB/alpha 探针与 A/B。

### Round 26：全主辐射（full-primary）质量切片（2026-12-21）

- **自动曝光**：`TONEMAP_FULL_PRIMARY_TEMPLATE_PS` 内新增 shader 侧 8x8 分层网格对数平均曝光
  （每像素用同一组 `LinearColor.Load` 采样点，因此是全局一致的增益；无新 pass、纹理、回读或
  ABI）。亮度先截断到 `[0.01, 64]`，当 64 个样本中至少 8 个 `lum <= 0.75` 时仅用这些非高光样本
  求几何平均（避免明亮天空压暗地形），否则退回全帧平均；`autoGain = clamp(key / max(avgLum,
  0.01), 0.05, 8.0)`。默认 key 0.10（ACES 后约 0.39 sRGB 平均）；由既有 round-19 原版捕获离线反演
  标定：8x8 网格 62/64 样本低于 0.75 高光阈值，几何平均 0.0250，key 0.10 → 增益 4.0x，预测输出均值
  0.373（原 0.203）、中位 0.223（原 0.0596）、逐通道裁剪 0.00%。`DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE`
  默认对 full-primary **开启**，显式 `0/off/false/no` 关闭并恢复旧的仅手动路径；
  `DX12_PT_FULL_PRIMARY_AUTO_KEY` 调目标亮度；手动 `DX12_PT_FULL_PRIMARY_EXPOSURE`（默认 1.0）
  在自动增益之后作为微调倍率。
- **色调映射**：`DX12_PT_FULL_PRIMARY_TONEMAP=aces|reinhard`（默认 aces，未知值回退 aces）；
  Reinhard 为经典 `x/(1+x)`，在曝光之后、sRGB 编码之前。默认 guided 的 `TONEMAP_PS` 未改。
- **去噪**：`FULL_PRIMARY_PS` 在重建与自发光相加之间加入 `PT_FULL_DENOISE` 门控的 3x3 引导
  边缘感知空间滤波：邻域用同一套 guide 一次性重乘公式重建；覆盖哨兵不同（天空/表面轮廓）直接
  跳过；权重只看解码后的 `diffuseAlbedo`/`specularF0` 差
  `w = exp(-(|dAlbedo|^2 + 2*dF0^2)/(2*0.12^2))`，不依赖噪声辐射，因此同材质水面/高光噪声可
  平均，材质边界不被抹平。`DX12_PT_FULL_PRIMARY_DENOISE` 支持 `[0,1]` 强度或 on/off，默认
  1.0；关闭时编译掉整个分支，恢复旧重建文本。Stage-C 历史保持原样（相机连续时相对钳制 +
  0.65 混合；无运动矢量，不加大历史权重以免未测量的拖影）。
- **范围与验证**：仅 full-primary 管线前缀 `PT_FULL_*` 定义；guided/debug 源文本不变。新增
  `PathTraceFullPrimaryQualityTest`（4 测试，含自动曝光增益 CPU 镜像、模板/去噪/管线/日志
  约定）；原有 preview/guide/emission/debug 测试未改动且全绿（24 测试）。DXC `ps_6_2 -WX`
  编译 46 个提取变体全部通过（含 manual_old、auto+Reinhard、denoise 0.5 等组合）。本单元
  未运行客户端/GPU，具体增益与实际画质由 lead 重建后 A/B 确认；自动曝光 64 次采样与 3x3
  滤波的 GPU 开销未测量，均可用环境变量关闭。
