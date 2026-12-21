# Atrium exposure / washout root-cause audit (2026-12-21)

Status: **read-only evidence audit + exact A/B proposal. No client, GPU, deploy, or benchmark was
run by this unit; no shipped default changed.** Worktree `fp-history` on `swarm/fp-history`, based
on `main` `2836777` (showcase baseline commit). Code scope for the companion slice is
`Dx12PathTracePass.java` + Java tests; this document is the only deliverable of the exposure
slice.

## 0. Bottom line

The measured Atrium "washout" is a **broad, high-luma, low-contrast carrier image**, not a
white-clipped one. In the hero capture only **0.007 %** of pixels have any channel at 255 and only
**0.004 %** have all three channels >= 250; **0.009 %** have luma >= 250. The mean luma is high
because **17.9 %** of the frame sits at luma >= 200 and **11.2 %** at >= 220, yet only **0.1 %**
reaches >= 240. A hard-clipping additive term (ACES-fitted emission summed over the carrier)
cannot be the main author of that shape; the raster carrier's own bright materials dominate it.

What the code proves:

- With guided modulation off (the baseline state), the default preview output for every pixel is
  `sRGB( SceneColorLinear + AcesFitted(PrimaryEmission) )`, with sky/uncovered pixels exactly the
  carrier (`coverage == 0`), and `sRGB()` saturates only at the final 8-bit encode. No exposure
  scale, tone-map, or colour management is applied to the carrier by this pass.
- Additive primary emission is real and can only **raise** covered pixels; it is zero on
  non-emissive blocks and on sky. It cannot lift plain quartz/gold/wall pixels that receive zero
  emission.
- The NRC path-trace bridge correction *is* composited over the preview, but it is hard-bounded to
  +/-4 % of the pixel's own display-linear value and multiplied by the observed `bridgeGate`, which
  was **0.0407–0.0941** at the five Atrium captures. Its maximum possible effect there is about
  **0.16–0.38 %** of display-linear per pixel, far too small to explain a frame-wide washout.
- The baseline is SDR (`hdr=auto` detected Windows HDR off; surface `fmt=28 hdr=0`, present
  `hdr=0`). The guided pass writes an 8-bit sRGB target with saturation *before* presentation, so
  HDR/SDR presentation cannot change the histogram that was captured.

What remains unproven without a paired run: the exact split of the high-luma band between the
carrier's lighting/material brightness and the localized additive emission contribution. That is
exactly what the paired A/B in section 5 measures; a default-off `DX12_PT_PRIMARY_EMISSION_SCALE`
knob (default 1.0) is implemented so it can run on the same jar.

## 1. Inputs and reproduction

Read-only inputs (all under the main checkout; none modified):

- `bench/matrix-showcase-perf-atrium*.jsonl` (5 rows) and the five matching
  `bench/matrix-showcase-perf-atrium-*.png` captures; identical copies of the JSONL and the hero
  PNG live in `docs/evidence/showcase-baseline-20261221/`.
- `docs/PARITY-GAP-MATRIX-2026-12-21.md`, `docs/BENCHMARK-SHOWCASE-2026-12-21.md`,
  `docs/FINAL-HANDOFF-2026-12-21.md`, `docs/FULL-PRIMARY-AND-TIMING-AUDIT-2026-12-21.md`,
  `docs/FP-GAIN-PASS-DIAGNOSIS-2026-12-21.md`, `docs/NRC-ONLY-PATH-SIGNAL-MODE-2026-12-21.md`.
- Main `dll-diag.log` (native sink, 1,027,177 lines at read time; shared-read because the live
  writer keeps it open): Atrium baseline launch block at lines ~1001598–1003591.
- Factory instance logs under
  `%APPDATA%\PrismLauncher\instances\DX12-26.4-factory\.minecraft\logs\` (read-only). The
  baseline launch's Java stderr block has rotated out (earliest surviving archive is 20:49); later
  runs on the same default configuration at 21:05–21:08 contain the emission/guide mechanism lines
  quoted below.
- Source: `git show 2836777:java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`,
  `Dx12RtShadowDriver.java`, `renderer/crates/ffx/src/radiance_cache.rs` and
  `renderer/crates/shaders/hlsl/nrc_gi.hlsl` (baseline commit; line numbers below are pinned to
  that snapshot when they refer to `Dx12PathTracePass.java`).

Image statistics were recomputed from the committed PNGs with Pillow/numpy. `luma` is Rec.709 on
the sRGB bytes (0.2126 R + 0.7152 G + 0.0722 B). "mean RGB" below is the exact uint8 channel
mean; the parity matrix's slightly lower hero numbers ([136.43, 141.90, 138.34] vs the exact uint8
[137.67, 142.63, 138.55], ember [143.56, 138.92, 127.34] vs [145.91, 139.45, 127.44]) are
reproduced by averaging normalized floats and multiplying by 255 ([136.45, 141.75, 138.21] and
[143.37, 138.72, 127.26]) up to float accumulation rounding; the p99 and clip percentages match
exactly. Both readings support the same conclusion; this document uses the exact uint8 means.

## 2. Measured statistics (committed baseline, 2560x1440)

### 2.1 Atrium, all five baseline shots

| shot | mean RGB (uint8) | p50 luma | p90 | p99 | any ch >=250 | R>=250 | G>=250 | B>=250 | all ch >=250 | any ch ==255 | luma >=250 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| atrium-hero-colonnade | 137.67, 142.63, 138.55 | 154.8 | 224.9 | **234.14** | 0.963 % | 0.96 % | 0.04 % | 0.01 % | 0.004 % | 0.007 % | 0.009 % |
| atrium-reflection-closeup | 125.55, 117.62, 96.95 | 81.4 | 230.1 | 234.56 | **7.611 %** | 7.61 % | 0.61 % | 0.00 % | 0.004 % | 1.398 % | 0.041 % |
| atrium-pan-flythrough | 130.67, 132.66, 121.43 | 150.1 | 198.2 | 233.49 | 2.111 % | 2.05 % | 0.13 % | 0.08 % | 0.023 % | 0.028 % | 0.028 % |
| atrium-glass-vault | 117.07, 114.81, 109.86 | 121.6 | 178.4 | 201.29 | 0.043 % | 0.01 % | 0.00 % | 0.04 % | 0.002 % | 0.007 % | 0.002 % |
| atrium-ember-apse | 145.91, 139.45, 127.44 | 145.7 | 230.5 | 234.49 | 0.898 % | 0.78 % | 0.25 % | 0.14 % | 0.066 % | 0.126 % | 0.164 % |

Luma-threshold fractions (same PNGs):

| shot | luma >=180 | >=200 | >=220 | >=230 | >=240 | >=250 |
|---|---:|---:|---:|---:|---:|---:|
| hero | 33.1 % | 17.9 % | 11.2 % | 5.0 % | 0.1 % | 0.009 % |
| reflection-closeup | 31.7 % | 27.3 % | 18.5 % | 10.2 % | 0.7 % | 0.041 % |
| pan-flythrough | 17.1 % | 9.6 % | 6.1 % | 2.4 % | 0.2 % | 0.028 % |
| glass-vault | 9.5 % | 1.2 % | 0.1 % | 0.0 % | 0.0 % | 0.002 % |
| ember-apse | 31.7 % | 24.4 % | 20.7 % | 11.0 % | 0.4 % | 0.164 % |

The headline `7.611 % any channel >=250` on the reflection closeup is **red-channel**
clipping: R>=250 on 7.61 % of pixels, G>=250 on 0.61 %, B>=250 on 0.00 %, all three >=250 on
0.004 %, luma>=250 on 0.041 %, and R&G>=250 with B<250 on 0.597 %. The frame shows large bright
gold/yellow floor blocks (gold is not an emissive material): this is saturated warm carrier
texture, not white emission blowout. The same signature appears in the other scenes: 49.13 % of
the Horde hero, 51.32 % of Foundry and 48.04 % of Vista have "any channel >=250", but the channel
is **B only** (B>=250 in 49.13/51.32/48.04 %, R and G at 0 %), i.e. the blue sky carrier; their
luma>=250 is 0.000 %. Cavern has 0.21 % B-only sky pixels and Forge has 0.001 % any-channel. So
the "any channel >=250" statistic in this evidence set mostly measures **carrier sky / bright
emissive-looking textures**, not additive emission.

### 2.2 Baseline runtime configuration actually observed

- `bench/matrix-showcase-perf-atrium.jsonl` rows: `rt_path_trace=1`, `rt_nrc=1`, `rt_denoise=1`,
  `rt_shadows=1`, `rt_hand_denoise=1`, `rtx_lights=1`, `rtx_reflections=1`, `rtx_sky=1`,
  `render_scale=100`, `hdr=1`, `hdr_paper_white_nits=203`, `amd_fg=1`, `rt_samples=8`,
  `warmupFrames` 120/180, `sunDeg=0`; `rt` geometry `sections=202..638 built=421..1362
  tris=321732..996508 tlas=yes`; `warnings=[]` and `capture.ok=true` on all five rows.
  Build: DLL `8522e5373d84ccbe…`, jar `redstonerender-1.6-ourDLL.jar`
  `25d9c6c0dcb78cf0…`.
- `dll-diag.log` baseline launch block:
  - line 1001640 `[dx12-hdr] hdr=auto: output colourSpace=0 (...SDR) is SDR (Windows HDR off);
    staying SDR. peak=217 nits ...`
  - line 1001643 `[dx12-hdr] surface created: fmt=28 hdr=0 (SDR R8G8B8A8); ... staying SDR`
  - line 1001691 `[dx12-blit] present mode: hdr=0 paperWhite=203 nits ... (SDR copy fast path
    eligible)`
  - line 1001832 `[rt-path-trace] path signal mode=nrc-only ... (raw IndirectDiffuse + NRC
    guides u4/u5 + dedicated guide u6 + emission u10; direct NEE, ... skipped)`
  - line 1001897 `[rt-denoise] path-trace 4-signal RR bypassed: guided modulation is off
    (default passthrough): the 4-signal RR-denoised buckets have no displayed consumer; skipping
    the path-trace RR dispatch ... raw path signals kept for this frame's preview`
  - lines 1001910/1001913: `path-trace bridge armed: NRC receives the path-traced indirect
    diffuse signal (training targets + additive correction)`; `path-trace bridge ON: ...
    Stage D2 = additive correction (prediction - path signal); forcing cache reset`
- Java stderr mechanism lines (factory logs, same default configuration, 21:05–21:08 archives):
  `[rt-path-trace] primary emission=RGBA16F 2560x1440 native=u10 copy=dx12RtPathTraceEmissionCopy
  preview=t6 additive=linear-HDR; sky=0`; `primary guide=dedicated RGBA8_UNORM ...`;
  `path signal mode=nrc-only ... request=auto`; `NRC path-trace bridge active: ... bounded
  correction was composited additively over the path preview`. These lines are emitted to
  Minecraft's `latest.log`, not `dll-diag.log`; the baseline launch's own stderr block has been
  rotated out, so emission-active for the baseline is established by the baseline native signal
  mode line naming `emission u10` plus the default `PT_EMISSION_AVAILABLE` path (the
  `DX12_PT_PRIMARY_EMISSION_SCALE` knob did not exist at baseline and emission copy failure
  would log `primary emission=unavailable`; none is recorded). The `guided modulation is off`
  line and `nrc-only` signal mode together also prove `DX12_PT_FULL_PRIMARY` was off for this
  process (full-primary is a consumer guard that forces signal mode `full`).
- There is no `[rt-path-trace] preview mode=FULL_PRIMARY` line and no `DX12_PT_FULL_PRIMARY=1`
  in the baseline rows' effective config; the observed preview is the default guided route.

## 3. Exact code path to the displayed pixel (baseline `2836777`)

`Dx12PathTracePass.COMPOSITE_PS` (`Dx12PathTracePass.java:323-407` baseline):

```hlsl
#if PT_GUIDED_MODULATION
  ... diffuseGain / tint / ambient fill / specular highlight evidence ...
  float3 outColor = sceneLinear * diffuseGain * tint;
#else
  float3 outColor = sceneLinear;            // modulation OFF (baseline)
#endif
#if PT_EMISSION_AVAILABLE
  outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb));
#endif
return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);
```

`TONEMAP_PS` (`:437-452`): loads that linear buffer, `LinearToSrgb(c)` (which calls `saturate(c)`),
and writes the RGBA8 scene colour. `PT_GUIDED_MODULATION` is 0 unless
`DX12_PT_GUIDED_MODULATION=1` (`:188`, `:363`); emission is compiled in when the dedicated
RGBA16F u10 copy succeeds (`emissionDefine(primaryEmission)` at `:1775`, copy at `:1922-1949`).
Consequences:

1. **Covered pixels:** output is the sRGB-decoded carrier plus `AcesFitted(E)` in display-linear
   space. `AcesFitted` maps `[0, inf)` to `[0, 1)` with slope 0.03/0.14 ~= 0.214 at small `E`,
   reaching 0.5 around `E ~= 0.36`, 0.8 around `E ~= 0.98`, 0.9 around `E ~= 1.77` and saturating
   toward 1.0 at large `E`. A bright carrier (`sceneLinear` ~0.6–0.9) therefore needs only a small
   emission term to reach a fully white sRGB sum; an emission term is **additive on top of an
   already display-referred carrier with no headroom management or exposure compensation**.
2. **Sky/uncovered pixels (`coverage == 0`):** `lerp(sceneLinear, outColor, 0)` returns exactly
   `sceneLinear`; emission is not added at all. High sky brightness is 100 % carrier.
3. **Non-emissive covered pixels (`E == 0`):** `AcesFitted(0) == 0`, so the output is the carrier
   through an sRGB decode/encode round trip. Additive primary emission cannot brighten quartz,
   gold, concrete, banners, the beige hand, or any other non-emissive surface. Every such pixel's
   brightness, contrast and clipping is the carrier's own.
4. **No exposure stage exists in the guided path.** The carrier is display-referred RGBA8 from the
   raster chain; `TONEMAP_PS` only encodes. Unlike full-primary (`TONEMAP_FULL_PRIMARY_PS`, which
   multiplies by auto/manual exposure and ACES tone-maps linear HDR radiance), the guided default
   cannot pull down an over-bright carrier.
5. **The emission term is itself bounded to <1.0 before addition** (`AcesFitted` returns
   `saturate(...)`), so additive emission alone cannot produce a sum much beyond `1 + carrier`;
   clipping is a union effect: bright carrier + any useful emission in the same channel.
6. **The NRC bridge is an additional add-on over this preview**, not into the four signals:
   `Dx12RtShadowDriver` calls `applyNrcPathCorrection` after `pathTrace.run` (`:1141-1161`), and
   `NRC_PATH_ADD_PS` (`:445-460`) computes `baseLin = pow(scene.rgb, gamma)` and adds
   `gi.rgb * saturate(gi.a)`, then re-encodes. In the path bridge, Stage D2 writes
   `delta = displayLin * clamp(relErr * 0.5, -0.04, +0.04) * agree * gain * mask * ramp`
   (`renderer/crates/shaders/hlsl/nrc_gi.hlsl:1617-1656`, `PATH_BRIDGE_REL_EPS 0.05`,
   `PATH_BRIDGE_RESPONSE 0.5`, `PATH_BRIDGE_MAX_REL 0.04` at `:728-730`). `ramp` is `Misc5.z`,
   the host's `bridge_gate_value` = smoothstep training-coverage ramp x measured confidence
   (`radiance_cache.rs:3860-3877`).

## 4. Attribution: supported vs unproven

### 4.1 Supported by the committed evidence

| Candidate | Verdict from evidence | Numbers |
|---|---|---|
| **Additive primary emission** (`u10`, `AcesFitted` added to carrier) | **A real contributor only where emission is non-zero** (emissive blocks, LabPBR emissive texels, fire/lava proxy emission). It cannot explain the broad high-luma band over non-emissive quartz/gold/quartz-ceiling: `E == 0` gives exactly the carrier. It raises clipping risk where a bright carrier and emission overlap, especially because there is no exposure/headroom compensation. Overall share is **not quantified** from the static captures; the paired A/B in §5 measures it exactly. | Emission is zero on sky (coverage 0) and non-emissive hits. Hero: luma>=200 on 17.9 % but luma>=250 only 0.009 %, all channels>=250 only 0.004 %. A frame dominated by additive clipping would show a much heavier white tail than that; instead the frame is bright and compressed below white. |
| **NRC** (path-trace bridge correction) | **Bounded to at most ~0.38 % of display-linear per pixel at the five Atrium captures; not a credible cause of the frame-wide washout.** Its correction is signed and hard-capped at ±4 % of the pixel's own display-linear value, then multiplied by `agree` (<=1), `bridgeGate`. It can only make small local changes. A `rt_nrc=0` A/B should confirm near-identical frames. | Observed `bridgeGate` at/just before the captures: hero 0.0495 (frame 840), reflection 0.0941 (frame 1200), pan 0.0586 (frame 1500), glass 0.0490 (frame 1800), ember 0.0407 (frame 2100). Max effective relative modulation <= 0.04 x 0.0941 = **0.00376** (0.38 %). `nrc-only` mode also skips primary NEE etc.; nothing else in NRC touches the displayed preview except this correction and the duplicated emission term. |
| **HDR/SDR presentation** | **Not the cause of the captured washout; SDR is confirmed.** The baseline surface is 8-bit SDR `fmt=28 hdr=0`, present `hdr=0`; the guided pass saturates in its 8-bit `TONEMAP_PS` output before the blit. Switching to HDR10 would change presentation paper-white mapping, not recover the saturated/high values already encoded; enabling HDR is untested here and would need an HDR-capable display state. | `dll-diag.log:1001640`, `:1001643`, `:1001691`; `TONEMAP_PS` `LinearToSrgb` calls `saturate`. |
| **Raster carrier brightness** | **The dominant, evidence-supported source of the broad high-luma look.** With modulation off and emission zero on non-emissive pixels, output equals the carrier round-trip. The bright area in the hero/ember/reflection captures is visually the large white quartz ceiling/floor, white concrete, pale stained glass and yellow/gold blocks; the "clipping" in reflection is red/gold texture saturation (R-only), not white emission. The scene is lit at `sunDeg=0` with full-bright interior materials; no exposure stage pulls the display-referred carrier down. | Hero: 17.9 % luma>=200, 11.2 % >=220, 5.0 % >=230, 0.1 % >=240; glass-vault (fewer bright surfaces) mean 114.9 and only 1.2 % >=200. Reflection closeup R>=250 7.61 %, G 0.61 %, B 0.00 %, all>=250 0.004 %. Outdoors, "any>=250" is 100 % B-channel sky (Horde 49.13 %, Foundry 51.32 %, Vista 48.04 %; luma>=250 0 %). |
| **Full-primary / auto exposure** | Not active in the baseline. It is an opt-in separate preview with its own auto exposure and ACES tone-map; nothing from it influences the captured guided frames. | `nrc-only` signal mode requires `FULL_PRIMARY == false`; no full-primary log line; `DX12_PT_FULL_PRIMARY` absent. |

### 4.2 What remains unproven (requires the paired run)

1. **The absolute emission contribution per shot** (mean/p99/histogram delta of switching it off at
   the same pose and geometry). Static captures cannot separate it from the carrier. The A0−A1
   difference image gives this exactly when only `DX12_PT_PRIMARY_EMISSION_SCALE` changes.
2. **The carrier-only reference histogram** at the same lights/config (does the raster alone
   already show the pastel band?). A4 (rt_path_trace=0) and A3 (path trace on, emission 0, NRC 0)
   bracket this; if A3 ~= A4 the guided preview is a pure carrier round trip.
3. **Any HDR-on presentation effect** (needs Windows HDR enabled; not testable on this SDR
   session).
4. **Causal attribution of the exact perceptual "washed-out" judgement** to one numeric threshold;
   the audit gives objective statistics and difference images, and the owner should review crops
   at the same pose side by side.

## 5. Exact paired A/B protocol (owner/lead GPU window; not run here)

One jar (this branch's build, or any build containing `DX12_PT_PRIMARY_EMISSION_SCALE`), one DLL,
same world template (`FrozenAB2`) and Atrium scenario (`eval/scenarios/showcase/01_lumen_atrium.json`,
all five shots). All env vars are read once at class init, so **restart the client per arm**.
Use `amd_fg=0` for captures (removes FG interpolation as a variable), same `hdr=1`,
`render_scale=100`, `rt_path_trace=1` except A4, LOD/config otherwise identical to the baseline.
Run A0/A1/A2/A3 interleaved or repeated at least twice (A0, A1, A0, A1 ...), one quiet GPU window.

| arm | env overrides | isolates |
|---|---|---|
| **A0 control** | none (`DX12_PT_PRIMARY_EMISSION_SCALE` unset = 1.0; `rt_nrc=1`; `rt_path_trace=1`) | baseline all-on guided route |
| **A1 emission off** | `DX12_PT_PRIMARY_EMISSION_SCALE=0` | A0 − A1 = exact additive emission contribution (display-linear sum lifted before saturation); everything else identical in the same jar |
| **A2 NRC off** | `rt_nrc=0` (emission default 1.0) | A0 − A2 = NRC bridge correction magnitude (expected bounded, tiny) |
| **A3 both off** | `DX12_PT_PRIMARY_EMISSION_SCALE=0`, `rt_nrc=0` | path preview with only the carrier round-trip; compare with A4 |
| **A4 carrier-only** | `rt_path_trace=0`, `rt_nrc=0` | raster/hybrid chain without the path preview; reference for "carrier brightness alone" |
| **A5 optional half emission** | `DX12_PT_PRIMARY_EMISSION_SCALE=0.5` | calibration candidate if A1 shows emission matters |
| **A6 optional emission view** | default plus `DX12_PT_EMISSION_DEBUG=1` | existing emission-only diagnostic (does not measure the sum, shows where E is non-zero) |

Per arm per shot, from the JSONL + PNG, record and compare:

- `rt` geometry (`sections`, `built`, `tris`, `tlas`) and `scene.captureDelta` sections/built/tris;
  **reject/re-run rows whose geometry differs from A0 by >1 % or whose captureDelta tris is
  non-zero** (baseline hero/glass are 0; pan/ember have small negative captureDelta tris, so for
  quantitative claims either extend settle until it is zero or report the matched pairs only).
  Baseline per-shot geometry from the JSONL: hero `sections=202 built=421 tris=321732`,
  reflection `604/1275/934898`, pan `616/1314/967004`, glass `616/1314/966994`, ember
  `638/1362/996508`; use these exact per-row `rt` strings, not a single global number.
- image: exact uint8 mean RGB, p50/p90/p95/p99/p99.9 luma, fraction any channel >=250 / >=255,
  per-channel >=250, all channels >=250, luma >=180/200/220/230/240/250; plus the difference image
  A0−A1 (and A0−A2) mean/percentiles and fraction of pixels changing >2/255.
- Mechanism logs to quote: A1 must print the new once-only line
  `[rt-path-trace] primary emission scale=0.0 env=DX12_PT_PRIMARY_EMISSION_SCALE ...` only when
  non-default; A2/A3 must show `rt_nrc=0`/no bridge correction; A4 must show no path-trace
  preview. A0/A1 must both show the same `path signal mode=nrc-only` and guided-modulation-off
  line.

Decision rules (pre-registered, so the result cannot be read backwards):

1. If **A0 -> A1 mean luma drop < ~5/255** and A1 still has >15 % of pixels luma>=200 with p99 >230,
   the broad washout is **carrier brightness**, not additive emission. (Expected from the
   histograms above; A1 should also still show R-channel gold clipping in reflection closeup.)
2. If A0−A1 is large and concentrated where the emission view A6 is non-zero (emissive blocks),
   emission is a **local** contributor; only an emission delta that shifts the global mean/p99
   enough to matter would justify a default look change.
3. If **A2 ≈ A0** (mean/percentile difference within noise) and the difference image is tiny,
   NRC is confirmed negligible. The bound predicts at most ~0.38 % of display-linear, so any large
   A0−A2 would indicate a contract violation in the NRC bridge and should be investigated there,
   not in emission.
4. If **A3 ≈ A4**, the guided preview with emission and NRC off is exactly the raster carrier;
   A4's histogram then is the carrier baseline to fix (if the owner wants a darker/more contrasty
   default, the change belongs in carrier lighting/exposure, not in this pass's emission add).
5. Any default change requires owner visual review and a repeated geometry-matched A/B; this slice
   changes no default.

### Default-safe calibration candidate

`DX12_PT_PRIMARY_EMISSION_SCALE` (this branch, default **1.0** = byte-for-byte previous source
and behaviour; unset adds no log and no shader text change). Values `0.0 / 0.25 / 0.5 / 1.0` are
safe sweep points; in the guided composite the linear-HDR emission is multiplied before
`AcesFitted`, in full-primary before the exposure/ACES tone-map. If A5 shows that halving
emission removes clipping on emissive walls without darkening non-emissive surfaces, the candidate
is a **non-default env value** to be considered by the owner; no shipped default is changed here.
The scale can be logged once when non-default (`primary emission scale=...`) for the A/B record.
The history knobs (`DX12_PT_FULL_HISTORY_*`, see the companion doc) are irrelevant to the default
Atrium route (full-primary only, default off).

## 6. Limits / residual risk

- No client/GPU run was made here; the A/B above is a proposal, not an executed measurement.
- The baseline launch's Java stderr lines (emission copy/guide lines) were rotated out of factory
  logs; emission activity is inferred from the baseline native signal-mode line naming `u10`
  emission, the code default and later same-default archived runs. The new scale knob gives a
  direct mechanism log in future A/B runs.
- The mean-RGB difference between the parity matrix's quoted values and the exact uint8 means is
  a float-normalization artifact (~0.1–2.5 units per channel); p99 and all clip percentages agree.
- Image statistics are whole-frame; region masks (sky vs quartz vs gold vs emissive) would require
  segmentation or the difference images from §5.
- `bridgeGate` values are from the 60-frame periodic evidence lines; the capture can sit up to 59
  frames after the listed gate. The gate is smooth and slow relative to that window; the quoted
  capture gates are the nearest preceding logs and the bound is robust to the sampling slack.
- The baseline JSONL `sunDeg=0` and scene brightness are fixed by the showcase scenario; no
  lighting change was made or proposed here.

## 7. Files/scope for this slice

- `docs/EXPOSURE-ATRIUM-ROOTCAUSE-2026-12-21.md` (this document).
- Companion code slice in the same worktree: `Dx12PathTracePass.java` (env-gated
  `DX12_PT_PRIMARY_EMISSION_SCALE`, default 1.0; plus off-by-default full-primary history
  validity/clamp/weight knobs) and `PathTraceHistoryKnobsTest.java`; see
  `docs/FULL-PRIMARY-HISTORY-KNOBS-2026-12-21.md`.
- Main checkout, DLL/Rust/native, ABI pins, shipped defaults, and the client were not touched;
  no push or merge.

## Lead addendum — paired A/B executed (2026-12-21)

The proposed isolation was executed on the factory-owned serial matrix lane after this audit.
Full evidence and the contact sheet are in `docs/ATRIUM-EXPOSURE-AB-20261221.md` and
`docs/evidence/atrium-exposure-ab-20261221/`. Five geometry-settled hero arms:

- control 59.68 fps / 16.51 ms GPU frame, luma mean 140.11, p99 234.14;
- `rt_path_trace=0` 52.35 fps, luma 114.16, MAE 27.53 — visibly darker/bluish legacy hybrid
  route with large shading artifacts;
- `rt_nrc=0` 75.35 fps / 9.68 ms, luma 140.02, p99 234.14, MAE 1.19 vs control;
- `rtx_lights=0` 58.22 fps, luma 140.08, p99 234.21, MAE 1.02;
- `DX12_PT_PRIMARY_EMISSION_SCALE=0` (mechanism log present) 59.16 fps, luma 140.06,
  p99 234.14, MAE 0.89.

This confirms the audit's prediction: the washout is the **raw raster carrier shown through the
path-trace passthrough early-return route**, not additive emission, NRC or `rtx_lights`.
The NRC-off arm is a large measured cost win on this pose with no global luma change, but no
default was changed. See the A/B document for exact pairwise metrics and limits.
