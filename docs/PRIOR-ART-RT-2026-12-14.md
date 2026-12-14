# PRIOR-ART-RT-2026-12-14 — RT scene, shadow/denoise, Ray Regeneration, Radiance Cache

Status: **read-only audit. No client, GPU, C++/Java/shader change; this document is the only
artifact.** Baseline: branch `swarm/prior-rt`, commit `69ab81b`, 2026-12-14. This is the
RT/denoise-specific companion to `docs/PRIOR-ART-2026-12-14.md` (the broad SDK/ecosystem survey,
branch `swarm/prior-illusion`, commit `3ef65ab`); it does not repeat that document's licence survey
except where an RT contract needs it.

Scope: the shipped RT path in the Rust renderer — `Dx12RtScene` upload, BLAS/TLAS, the sun-cone
mask, the shared G-buffer (`rt_gbuffer.hlsl`), the hand denoiser, FSR Ray Regeneration 1.2.1
(`rt_denoise`), FSR Radiance Caching 0.9.0 (`rt_nrc`), and the Java composite that consumes them.
The frozen C++ tree (`native/`, tag `cpp-reference-2026-12-13`) is **reference**, not a target.

Marks used below, after the broad audit:

| Mark | Meaning |
|---|---|
| **reuse** | consume the public artifact/contract unchanged (header, binary, pinned doc) |
| **adapt** | translate or re-implement a documented pattern, with attribution; our contract wins |
| **reference** | read for design/verification; no code, shader or asset copied |
| **bespoke** | no suitable public implementation for this exact Minecraft/ABI contract |

Every effect claim below is **pre-registered, not measured**: no client/GPU was used. Evidence
labels are `DOCUMENTED` (upstream text), `CODE` (read in this tree), `MEASURED` (a committed repo
probe/doc), and `INFERRED` (expected, needs the experiment in §10).

Method: the vendored headers and the exact upstream sample files at the pinned commits were read
(not remembered); every line number in §13 is from those files, not from a summary. The local code
paths were read end to end; the only external commands were read-only downloads/clones of the public
repositories (no build, no client, no GPU).

---

## 0. Verdict in brief

1. **The RT scene is not the remaining gap.** The packed-face decode, per-`(node,layer)` BLAS, the
   main/water TLAS split, the 4-slot TLAS ring, the retire tickets and the 64-byte SBT are sound and
   match the oracle/DXR contract. The one scene-level gap that reaches the image is **CUTOUT
   geometry being uploaded as opaque** (`Dx12RtScene.java:240-247`): leaf cards occlude as solid
   quads. The closest public references alpha-test in the ray path where their data allows it
   (RTX Remix materials; Horizon entity rays); our packed RT stream has no UVs, so the fix is not a
   one-liner (§7.2).
2. **The highest-priority RR defect is the `3e-4` depth band.** It is a *no-surface* sentinel, but
   in reversed-Z it is also a **166.7-block distance cutoff**: every fragment farther than
   `near/3e-4` gets `linearDepth = 0`, neutral guides and (through the resolve) `v = 1`, so RR
   removes the direct sun shadow there. The RT mask can still shadow the 166.7–256 block band
   (`MAX_RAY_DISTANCE = 256`), and the cloud probe cannot see the loss because it scores clouds.
   This is a Rust-only **code-level** regression introduced by the cloud fix (image effect
   pre-registered, §5.2); the C++ oracle still uses `1e-6`. The fix is a **surface-class mask**
   (sky/cloud/water), not a smaller epsilon (§5.2, §9.1).
3. **Jitter and motion-vector wiring are now correct** and were verified in code, not assumed:
   the frame's FSR4 Halton jitter reaches `ffxDispatchDescDenoiser.jitterOffsets`
   (`state.rs:2376-2397`, `rayregen.rs:2859-2867`), the capture's MV texture is the G-buffer motion
   guide (`state.rs:3862-3870`), and the guide writes `prevUV - curUV` plus
   `prevLinearDepth - currentLinearDepth` (`rt_gbuffer.hlsl:299-309`). The remaining MV gap is
   **animated clouds** (camera-only MVs, no cloud motion; §5.6), not the wiring.
4. **Three guide fields still violate documented contracts.** (a) DIRECT_DIFFUSE is fed
   `albedo * N·L * visibility * sun` and the resolve divides by the same model
   (`rr_gbuffer_prepare.hlsl:61-64`, `rr_gbuffer_resolve.hlsl:58`), while AMD requires the
   first-bounce albedo to be **absent** from the radiance and multiplied after denoising
   (`denoising.md` §5.1.1, `ffx_denoiser.h:200-247`). (b) `linearDepth` is `clip.w`, measured as
   `near · view-z` (`RR-CLOUD-DENOISE-2026-12-14.md:63-68`), not view-space z as the sample writes
   (`DenoisingPrepare.cs.hlsl:110-112`); with `linearDepthBounds {0.05, 2048}` a real surface closer
   than 1 block falls below the bound and is passed through undenoised. (c) the normals guide's
   alpha is the raw `2.0` water type (`rt_gbuffer.hlsl:220-221`), while the documented encoding is
   `materialType / 3.0` (`denoising.md` §5.4).
5. **The composite resamples 1:1 data with a linear sampler.** `COMPOSITE_PS`,
   `COMPOSITE_DENOISED_PS`, the radiance variants and the reflection variants all
   `Sample()` the render-resolution visibility/denoised texture (`Dx12RtShadowDriver.java:81-120,
   421-456`), which bleeds visibility across foliage/water/cloud silhouettes. Our own NRC
   composite already has the correct pattern: `GiTex.Load(int3(position.xy, 0))` "so no resampling
   can re-introduce bleeding" (`Dx12RtShadowDriver.java:391-392`). This is the cheapest image fix
   in the audit.
6. **NRC is a faithful port of the public 0.9.0 contract**, not a reverse-engineered one: 44/12/4-byte
   records, explicit strides, counters, `INFERENCE|TRAINING`, the sample's normalization functions,
   and the sample's `learning_rate 0.002`/`max_radiance 10.0` (the sample's 0.99 weight smoothing is
   the provider default we do not override)
   (`radiance_cache.rs:8-15, 121-149, 276-288, 392, 424-436`; `nrc_gi.hlsl:6-60`). Its `IsSkyDepth`
   is the same `3e-4` depth heuristic (`nrc_gi.hlsl:200-215`) and therefore shares the far-terrain
   cutoff; it should consume the same surface-class mask (§6).
7. **The hand denoiser is dead work in the shipped G-buffer RR chain.** When the shared G-buffer is
   ready and RR succeeds, Java deliberately feeds RR the **raw** mask
   (`Dx12RtShadowDriver.java:1039-1050`) and the composite reads the RR output (`:1105-1107`), so
   `rt_hand_denoise=1` still runs two compute passes whose output is not consumed. The documented
   `hand + RR` measurements (`RT-HAND-DENOISER.md:69-77`) predate the direct-diffuse G-buffer route
   and were produced on the legacy chain; they are not evidence for the shipped route. Either
   bypass the pass when RR+G-buffer is active, or re-wire it to a consumer (§4.3).
8. **AMD/public prior art is reference, not a drop-in.** The Denoiser sample's prepare/compose is
   the clearest statement of the RR contracts and is MIT (adapt with notice); Hybrid Shadows is an
   SDK-v1 Classifier+Denoiser sample and its classifier is a performance optimization for a pass
   that is not our bottleneck (reference, do not port); Cauldron owns the frame/swapchain model we
   must not import; Horizon/Illusion/Radiance are LGPL/GPL and reference-only; RTX Remix is MIT but
   a different engine and a different denoiser (reference). The licence boundaries are in §11.2.

---

## 1. Source register (pinned)

All external URLs were opened on 2026-12-14. The local AMD headers are the runtime contract; the
sample source is the integration reference.

| # | Source | Pin / path | What it gives | Mark |
|---|---|---|---|---|
| S1 | FidelityFX SDK 2.4.0 (FSR SDK 2.4.0, 2026-10-28) | tag `v2.4.0`, commit `7539ae8b6568ad29ed78a753404351daf3b5cca7` | provider DLLs, headers, technique docs | **reuse** (runtime/header) |
| S2 | RR 1.2.1 header, vendored | `native/third_party/fsr4/denoisers/include/ffx_denoiser.h` (SHA-256 `c604c139c99eddd796ec47ef97b9bc12f19961430b585fe6670e010edcc3956f`), version macros :57-65 | field-level dispatch contract | **reuse** |
| S3 | RR 1.2.1 integration doc | `Kits/FidelityFX/docs/techniques/denoising.md` @S1 | mandatory inputs, albedo, jitter, MV, normal/material encodings | **adapt** |
| S4 | Denoiser sample (DX12) | `Samples/Denoisers/FidelityFX_Denoiser/dx12/` @S1: `shaders/DenoisingPrepare.cs.hlsl`, `DenoisingCompose.cs.hlsl`, `PathTracing.cs.hlsl`, `denoiserrendermodule.cpp`, `shaders/Transformation.hlsli` | canonical prepare (`pView.z`), compose (`Square(albedo)`), dispatch params (`{0,1024}`, jitter, camera delta), material 0 | **adapt** (MIT + notice) |
| S5 | Radiance Cache 0.9.0 doc + sample | `Kits/FidelityFX/docs/techniques/radiance-cache.md` @S1; `Samples/RadianceCaches/FidelityFX_NRC/dx12/{RenderManager.cpp,RenderManager.h,shaders/common/RadianceCache.hlsl,shaders/scene/Renderer.hlsl,shaders/scene/Composite.hlsl,shaders/common/integrator/PT.hlsl}` | 44/12/4 contract, encodings, counter discipline, composite | **adapt** (contract already ported) |
| S6 | Hybrid Shadows sample + shadow denoiser | SDK `v1.1.0`, commit `1bbe66e7ea0d358e84af4471a90aa9c35b583de0`; `docs/samples/hybrid-shadows.md`; `docs/techniques/denoiser.md`; `Samples/hybridshadows/hybridshadowsrendermodule.cpp`, `shaders/traceshadows.hlsl` | 1-spp shadow-mask denoiser inputs (depth/velocity/normal/hit mask), classifier tile list, sun solid angle, normal unpack | **reference** |
| S7 | Cauldron framework | `GPUOpen-LibrariesAndSDKs/Cauldron` master `b92d559bd083f44df9f8f42a6ad149c1584ae94c`; `readme.md`, `license.txt` (MIT) | sample frame model, scoped transition barriers (`D3DBase.h:195-221`, cited by `NRC-RESEARCH.md`) | **reference** |
| S8 | Horizon (Rust Minecraft 26.3) | `horizon-rust/horizon` commit `95beb8fa88930d8bb354a1cedf383f929f9e0fcb`, LGPL-3.0: `crates/horizon-client-render/src/gfx/rt/scene.rs` (solid/translucent/entity layers), `rt/entity_tests.rs:184-204` (entity alpha test), `docs/shaders.md`, `crates/horizon-shader-api/packs/traced_lights/README.md` ("no bounce or denoising") | layer split, alpha-tested entity rays, pack-owned denoise | **reference** (no code) |
| S9 | Illusion / DXRMC (NeoForge 26.3, D3D12) | `DXEGP/Illusion` commit `3b7b3f6b28887e6dbd55da9a6562249073fa3fcf`, LGPL-2.1; `docs/overview.md:18-34` (export → G-buffer → BLAS/TLAS → SBT → DispatchRays → denoise/composite); README: FSR Redstone 2.3 + Streamline/DLSS | closest public D3D12 Minecraft stack; design reference | **reference** (no code) |
| S10 | Radiance (Vulkan Minecraft) | `Minecraft-Radiance/Radiance` commit `948b29a35328ee812b9aa566fc8de2789100291a`, GPL-3.0; README (Vulkan C++ renderer, hardware RT, 1.20.x-26.x port in progress); native renderer in a separate repo | public MC hardware-RT scene design | **reference** (no code) |
| S11 | RTX Remix runtime / Minecraft RTX Remix | `NVIDIAGameWorks/rtx-remix` commit `a63740a8d62485dea601f91108ce5d70d90eabab`, MIT (LICENSE.txt); runtime components `dxvk-remix`/`toolkit-remix`; NVIDIA's Minecraft Java 26.x RTX Remix beta | path-traced MC + DLSS RR guide set; a material model with alpha-tested materials | **reference** (different engine/API) |
| S12 | MinecraftRTXa | `trptrk/MinecraftRTXa` commit `0a9916b8c9f6bf0f261b1448302dc5a71e451e19`; **no licence file found** | hobby OpenGL+compute MC RT with a temporal/AI denoiser | **do not reuse**; unlicensed |
| S13 | This tree | `renderer/crates/{rt,ffx,native,shaders}/**`, `java-mod/.../Dx12RtShadowDriver.java`, `Dx12RtScene.java`, `native/shaders/rt_sun_cone_shadow.hlsl` | the implementation audited | — |

The broad audit's rule applies: **Do not reverse-engineer the signed DLLs.** The 44/12/4 NRC
contract and the RR dispatch fields are public in S3/S5; use those, never disassembly
(`docs/PRIOR-ART-2026-12-14.md` §0.5, §6.3).

Source base URLs (the file paths above are relative to these):

* SDK 2.4.0: `https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/`
* SDK 1.1.0: `https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v1.1.0/`
* Cauldron: `https://github.com/GPUOpen-LibrariesAndSDKs/Cauldron/tree/b92d559bd083f44df9f8f42a6ad149c1584ae94c/`
* Horizon: `https://github.com/horizon-rust/horizon/tree/95beb8fa88930d8bb354a1cedf383f929f9e0fcb/`
* Illusion: `https://github.com/DXEGP/Illusion/tree/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/`
* Radiance: `https://github.com/Minecraft-Radiance/Radiance/tree/948b29a35328ee812b9aa566fc8de2789100291a/`
* RTX Remix: `https://github.com/NVIDIAGameWorks/rtx-remix/tree/a63740a8d62485dea601f91108ce5d70d90eabab/`

---

## 2. Our path, in frame order

`Dx12RtShadowDriver.execute` (Java) is the single frame owner; Rust/C++ only record the stages it
calls. The order and the guide consumer matter:

```
Dx12RtScene.uploadSection (chunk workers)  ->  dx12RtBuildScene (BLAS/TLAS, main + water)
  -> dx12RtDispatch (sun-cone mask RGBA16F .r=visibility)
  -> tryGbuffer (when rt_denoise=1)         ->  guides: normals/albedo/linearDepth/motion
  -> [tryRadiancePass if rt_lighting=1]
  -> tryHandDenoise (rt_hand_denoise=1)      ->  output NOT consumed when G-buffer RR is active
  -> tryDenoise (rt_denoise=1)              ->  source = raw mask when G-buffer, else hand
  -> tryNrc (rt_nrc=1)                      ->  GiTex (full-res terms from quarter-res prediction)
  -> composite (one of 8 PS variants)       ->  color *= 1 - s*(1-v) (+ NRC/reflections)
  -> FSR4 upscale / FG / HUD present
```

Evidence: `Dx12RtShadowDriver.java:937-964` (mask), `:1001-1017` (G-buffer), `:1019-1027`
(radiance), `:1029-1051` (hand + RR source), `:1053-1063` (NRC), `:1065-1113` (composite
selection), `:1742-1787` (uniforms). The C++ and Rust DLLs share this Java driver; only the native
G-buffer/RR/NRC implementations differ. **A Rust-only guide defect can look like a cross-build
difference even when the Java composite is shared.**

---

## 3. RT scene: our design vs the samples

### 3.1 What is already right (do not "fix" it)

| Area | Ours | Contract / sample | Verdict |
|---|---|---|---|
| Upload/decode | 32 B face record (packed base + colour/brightness/light + bakedQuadIndex), trailing 128 B palette, two triangles per face; TRANSLUCENT splices the SOLID palette (`rt/src/scene`, `Dx12RtScene.java:235-311`) | Minecraft 26.4's format, not DXR's; `PORTING-MANIFEST-rt.md:38-40` | **bespoke, correct** |
| BLAS/TLAS | one BLAS per `(node,layer)`, ≤24 builds/frame, 4-slot TLAS rotation, `PREFER_FAST_TRACE`, `TRIANGLE_CULL_DISABLE`, identity+translation instances (`rt/src/accel.rs`) | DXR requires the same lifetime/barrier rules; the sample rebuilds a simple scene, not a streamed one | **bespoke, correct** |
| Water layer | separate 4-slot TLAS over layer 2, excluded from the main TLAS (`accel.rs:623, 798-904`) | Horizon independently keeps `RAY_SOLID`/`RAY_TRANSLUCENT` layers (`scene.rs:3-44, 468-479`); samples do not need it | **adapt**, validated by S8 |
| SBT | 64-byte starts, 32-byte records, 32-byte shader id (`rt/src/rtpso.rs`) | DXR hazard 1161; `AGENTS.md` §6 | **reuse/contract** |
| AS state | AS created in `RAYTRACING_ACCELERATION_STRUCTURE`, never transitioned into (`gpu/src/resource.rs`) | D3D12 creation-time-only state; `renderer/docs/RT.md` §4.1 | **reuse/contract** |
| Glass | CPU triangle coverage from the material grid (`rt/src/scene`, `reflections` glass set) | `rtx_material_probe.h`, `DX12-JAVA-AUDIT.md:817-818`; diagnostic only | **bespoke, keep diagnostic** |

### 3.2 The one scene-level image gap: CUTOUT is opaque

`Dx12RtScene.uploadSection` accepts `SOLID` and `CUTOUT` and sends both through the same packed-face
decoder (`Dx12RtScene.java:240-247`). There is no any-hit shader, alpha reference or atlas SRV in
the RTPSO (`rt/src/rtpso.rs`), so a leaf card is a **solid quad** to every shadow/radiance ray.

Consequences:

* canopy shadows are the union of full cards, not the leaf silhouette; a canopy is over-darkened
  relative to the forward pass;
* the G-buffer's albedo estimate divides the rendered leaf colour by `sun·N·L·visibility + 0.30`
  (`rt_gbuffer.hlsl:227-237`); with a solid-card `visibility` of 0 on a lit leaf, the estimate
  saturates and the RR signal (`albedo·N·L·visibility·sun`, `rr_gbuffer_prepare.hlsl:61-64`) goes
  to 0 where the forward image is bright. The measured foliage bright-half bias
  (`DYNAMIC-GAP-ANALYSIS-2026-12-14.md:347-359`) is consistent with this class of error, though the
  measurement does not by itself prove the mechanism.

Public prior art for the fix: RTX Remix's material model includes alpha-tested materials, and
Horizon keeps an entity-ray alpha test (`rt/entity_tests.rs:184-204, 476`). Our RT stream does
**not** carry sprite UVs (the face record has `bakedQuadIndex` and the palette only has positions),
so an any-hit test needs a new side channel (atlas SRV + per-face sprite UV/alpha reference) or a
CPU-side cutout hull. That is the 6-9 day P3 in `REMIX-ARCHITECTURE-PORT.md`, not a shader tweak.
**Mark: adapt (any-hit design from S11/S8); bespoke plumbing.**

Near-term, the honest fallback is a **cutout/foliage mask** from the forward pass (the same mask
that would classify material IDs) used to stop RR from mixing leaf and background; it does not fix
the solid-card shadow.

### 3.3 Water TLAS vs water classification

The water TLAS is correct for reflections and correctly excluded from sun/radiance. The remaining
issue is not the TLAS; it is that **the G-buffer's water class depends on an opportunistic frontend
mask** (`Dx12RtShadowDriver.java:1200-1230`): the mask is recorded only when the frontend binds
`WaterMaskSampler`, and `safeWaterMaskHandle()` returns 0 when the texture is closed or not R32F.
On a frame without the mask, water is an opaque surface with `roughness 0.70` and material 0
(`rt_gbuffer.hlsl:212-221`), so RR denoises the **seabed/sky depth** under it and the composite
multiplies the water colour by the seabed's sun visibility.

The water TLAS already knows where water is; a small GPU coverage pass (the `rtGlassMaskRaster`
pattern, but on the GPU) can produce the R32F mask every frame, removing the frontend dependency.
Until then, persisting the last valid mask is a safe mitigation, not a contract.

---

## 4. Shadow path and the two denoisers

### 4.1 Sun-cone parameters

| Parameter | Ours | Denoiser contract | Status |
|---|---|---|---|
| cone half-angle | `rt_sun_angle = 0.267°` shipped; artifact `(spp=4, 0.2670°, dynamic)` (`shaders/build.rs:98-106`) | `ffxDispatchDescDenoiserDominantLight.angularRadius` must match the sampling cone (`ffx_denoiser.h:433-435`); Java logs `ratio≈1.0` (`Dx12RtShadowDriver.java:473-487`) | **correct** |
| samples | `rt_samples=4` (baked) | 1 ray is the shadow denoiser's design point (S6); more samples only reduce RR's input noise | **correct, measured** |
| max ray | 256 blocks (`Dx12RtShadowDriver.java:64`, `rt_sun_cone_shadow.hlsl:244, 301`) | not an AMD field; our own far cutoff | **bespoke** |
| bias | normal offset 0.05 + grazing widen (`rt_sun_cone_shadow.hlsl:238-243`) | sample uses shadow-map/classifier bias; same intent | **bespoke, keep** |
| normals | depth-derived, silhouette-guarded (`rt_gbuffer.hlsl:155-210`) | sample's shadow denoiser expects real normals (S6); RR accepts oct-encoded normals | **adapt; see §4.3** |

### 4.2 The mask shader still uses `1e-6`

`native/shaders/rt_sun_cone_shadow.hlsl:176-196` treats `depth <= 1e-6` as sky and requires all four
neighbours to be geometry; the G-buffer now treats `depth <= 3e-4` as no-surface
(`rt_gbuffer.hlsl:72-80, 121`). The mask shader is the frozen C++ source **and** the source the Rust
catalog compiles (`renderer/crates/shaders/src/catalog.rs:491-493`), so the two stages disagree
about the 26.4 far-plane band (measured 1.44e-4 at `RR-CLOUD-DENOISE-2026-12-14.md:19-39`).

Effect: cloud/far texels get a reconstructed depth normal and a real visibility in the mask; the
G-buffer then declares the same texels no-surface. The RR resolve's sky guard overrides the final
visibility, so on the shipped RR-on path the mask work for those texels is discarded; it still feeds
the raw composite, the hand denoiser and mask stats, and the two-stage disagreement is a diagnostic
inconsistency. It becomes a real image problem if the mask is ever used directly (raw composite,
hand denoiser, mask stats). The Rust port should own a copy of the shader (the cloud fix already
copies `rt_gbuffer.hlsl`) and consume the shared surface class, writing `RT_SHADOW_MASK_SKY()` for
sky/cloud. **Mark: adapt/port.**

### 4.3 The hand denoiser is not in the shipped RR chain

The hand denoiser was built as `ray samples -> hand -> RR` (`RT-HAND-DENOISER.md:8-41`) and its
offscreen harness measured a large win (`0.1655 -> 0.0375` stdev) for **that** legacy chain. But the
shipped G-buffer path deliberately bypasses it: Java sets `rrSource = this.visibility` when the
G-buffer is ready (`Dx12RtShadowDriver.java:1039-1050`) because "the hand stage's output would
destroy exactly the 1-spp noise the radiance contract resolves". The composite then reads the RR
output, not the hand output (`:1105-1107`). With `rt_denoise=1` (shipped) and the G-buffer automatic,
`rt_hand_denoise=1` is two compute passes whose result is discarded.

Two honest options:

1. **Gate it off** when `rt_denoise=1` and the G-buffer is ready (skip the pass; keep it for the
   legacy fallback and for `rt_denoise=0`). This is a small Java/config change and a measurable
   frame-time win; it does not change the image.
2. **Re-wire it** to the G-buffer route as a guide-side improvement (e.g., feed its smoothed
   visibility into the **albedo estimate** only, not the radiance signal). This needs its own
   measurement; the 0.0375 number does not transfer.

Do not cite `RT-HAND-DENOISER.md`'s hand+RR numbers as evidence for the shipped G-buffer route.
**Mark: bespoke; the reference shadow denoiser (S6) is a different algorithm (17×17 separable
variance, adaptive grazing-angle disocclusion, 8×4 bitmask).**

### 4.4 Hybrid Shadows: reference, not a port

S6 is the SDK-v1 path: FidelityFX Classifier 1.3 + FidelityFX Denoiser 1.3, hard shadow maps + a
shadow-denoise pass, 1 jittered ray. Its useful lessons are parameter discipline (sun solid angle
slider 0-1°, normals unpacked `2x-1`, separate depth copy, velocity, frame index) and the classifier
tile/ray-interval reduction. It is **not** FSR RR, has no radiance/DIRECT_DIFFUSE contract, and its
classifier optimizes a pass that is not our bottleneck (the all-on profile is dominated by RR+FG+NRC,
not by the 4-spp mask). Do not port it; cite it for the hand denoiser/prefilter design and for the
"reject lit/shadowed pixels" idea if the mask ever becomes hot. **Mark: reference.**

---

## 5. Ray Regeneration guide audit

### 5.1 Field-by-field

Contract lines refer to the vendored `ffx_denoiser.h` (1.2.1) and `denoising.md` 1.2.1.

| Field | Documented requirement | Our feed (source) | Status | Mark/fix |
|---|---|---|---|---|
| `linearDepth` | signed linear depth of the current frame (`ffx_denoiser.h:179-183`); sample writes view-space `pView.z` (`DenoisingPrepare.cs.hlsl:110-112`); bounds are absolute | `clip.w` = `near · view-z` (measured; `RR-CLOUD…:63-68`), 0 for no-surface (`rt_gbuffer.hlsl:293-294, 308`) | **DIVERGES (units)** | **adapt**: use true view z; §9.4 |
| no-surface | passthrough when absolute depth is outside `[min,max]` (`ffx_denoiser.h:305-307`); sentinel is a no-surface value | `depth <= 3e-4` for sky **and every surface beyond 166.7 blocks** (`rt_gbuffer.hlsl:72-80, 121-135`; `rr_gbuffer_resolve.hlsl:80-82`) | **DEFECT (over-broad)** | **bespoke mask**: separate sky/cloud from far surface; §9.1 |
| `motionVectors` RG | `PreviousUV - CurrentUV` (`ffx_denoiser.h:185-190`); `motionVectorScale {+1,+1}` for UV | FSR4 capture MV `motionPx * Size.zw` (`rt_gbuffer.hlsl:299-302, 309`); capture is `prev - cur` pixels (`RT-MOTION-GHOSTING.md:37-66`) | **correct** | **reuse** |
| `motionVectors` B | `PreviousLinearDepth - CurrentLinearDepth` (`ffx_denoiser.h:189-190`); z scale `+1` | `prevLinearDepth - linearDepth` from `PrevW` (`rt_gbuffer.hlsl:295-298, 309`), but both are `near·z` | **correct form, wrong scale** | follows §9.4 |
| `normals` RG | octahedral normal, in [0,1] (`denoising.md` §5.3.1) | `OctEncode` with `SignNotZero` (`rt_gbuffer.hlsl:96-110, 304`); hand denoiser decodes the same (`rt_hand_denoise_spatial.hlsl:43-55`) | **correct** | **reuse** |
| `normals` B | linear/perceptual roughness (`ffx_denoiser.h:192-198`) | constant 0.70; water 0.05 (`rt_gbuffer.hlsl:83-85, 220`) | **approximation** | keep; later LabPBR flags |
| `normals` A | material type, normalized fraction `type/3` (`denoising.md` §5.4); 4 values (0-3) | raw `2.0` water, `0.0` default (`rt_gbuffer.hlsl:85, 221`); C++ oracle writes `gFlags.w` (`native/src/rt_gbuffer.cpp:351-369`) | **DIVERGES (encoding)** | **adapt**: `2/3`, add foliage `1/3`; §9.5 |
| `specularAlbedo` | RGB, sqrt-encoded by default; per-pixel F0/BRDF | `sqrt(F0)`, `F0 = 0.04(1-0.5·roughness)` (`rt_gbuffer.hlsl:306-307`) | **acceptable approximation** | **adapt** (sample uses BRDF LUT; §5.5) |
| `diffuseAlbedo` | RGB, sqrt-encoded; **first-bounce albedo must be absent from the radiance** (`denoising.md` §5.1.1) | `sqrt(albedo)` guide (`rt_gbuffer.hlsl:305`); radiance input = `albedo · L` (`rr_gbuffer_prepare.hlsl:61-64`) and resolve divides by `albedo·N·L` (`rr_gbuffer_resolve.hlsl:58`) | **DIVERGES (signal)** | **adapt**: unmodulated radiance; §9.3 |
| `motionVectorScale` | `{1,1,1}` for UV + signed z delta (`ffx_denoiser.h:249-257`) | `{1,1,1}` (`rayregen.rs:2854-2858`) | **correct** | **reuse** |
| `jitterOffsets` | subpixel camera-projection jitter, screen pixels (`ffx_denoiser.h:259-260`) | capture `camera.jitter` (`state.rs:2376-2397`) threaded into the desc (`rayregen.rs:2859-2867`) | **correct (fixed 2026-12-14)** | **reuse** |
| `cameraPositionDelta` | `PreviousPosition - CurrentPosition` (`ffx_denoiser.h:262-263`) | `previous - current` (`rayregen.rs:885-899`) | **correct** | **reuse** |
| `view` / `projection` | row-major/row-vector **or** column-major/column-vector direct copy (`ffx_denoiser.h:265-304`); projection **unjittered** | Java writes JOML column-major bytes (`Dx12RtShadowDriver.java:1579-1601`); `projection` is `camera.projectionMatrix` (unjittered; jitter is applied only to the render projection in `DlssFrameCapture`); Cauldron's comment says the byte copy is compatible (`denoiserrendermodule.cpp:1436-1442`) | **correct** | **reuse** |
| `linearDepthBounds` | absolute bounds; passthrough outside (`ffx_denoiser.h:305-307`) | `{0.05, 2048}` (`rayregen.rs:104`); sample uses `{0,1024}` (`denoiserrendermodule.cpp:1444`) | **correct only with the right units**; min 0 must not be copied (a 0 sentinel would be inside) | **adapt** (§9.4) |
| `frameIndex` | `previous + 1`; any jump means reset (`ffx_denoiser.h:312-317`) | incremented; reset sets 0 (`rayregen.rs:877-883`) | **correct** | **reuse** |
| signal | one of the 7 flags (`ffx_denoiser.h:595-612`); DIRECT_DIFFUSE is radiance, not visibility | G-buffer route creates DIRECT_DIFFUSE (`rayregen.rs:3267-3299`); legacy route DOMINANT_LIGHT; Java logs both (`Dx12RtShadowDriver.java:1290-1306`) | **correct route, wrong input modulation** | see §9.3 |
| composite | app multiplies denoised radiance by albedo after denoise (`denoising.md` §5.1.1) | composite multiplies display colour by `1 - s(1-v)` (`Dx12RtShadowDriver.java:81-93`) | **architecturally different** (visibility mask composite, not radiance) | keep for now; §9.2/§9.3 |

### 5.2 The `3e-4` rule is a 167-block distance cutoff, not a sky test

This is the audit's most important code-level finding. The arithmetic is exact for the measured
reversed-Z convention:

* `RR-CLOUD-DENOISE-2026-12-14.md:63-68` measured `guide = near · view-z` with `near = 0.05`, i.e.
  reversed-Z depth `d ≈ near / z` (cloud at 319 blocks -> `1.57e-4`).
* `d <= 3e-4` therefore means `z >= 0.05 / 3e-4 = 166.7 blocks`.
* The G-buffer writes `linearDepth = 0`, neutral guides and `motion = 0` for every such texel
  (`rt_gbuffer.hlsl:121-135`); the RR resolve's `isSky = abs(linZ) <= 1e-6` then writes `v = 1.0`
  (`rr_gbuffer_resolve.hlsl:80-82`); the composite's `1 - s(1-v)` term is exactly 1.
* The sun-cone mask can still be <1 in that band: its rays are traced up to 256 blocks
  (`Dx12RtShadowDriver.java:64`, `rt_sun_cone_shadow.hlsl:244, 301`). So the 166.7-256 block band
  loses the direct shadow that the mask computed.

The cloud fix needed to stop RR from treating a cloud as a diffuse surface. It chose a **depth**
proxy; that proxy cannot distinguish a cloud from far terrain, because both are at the same
reversed-Z depth. The RR-CLOUD doc's scope limits mention "clouds closer than ~167 blocks keep the
surface path" but not "all surfaces farther than 167 blocks become no-surface"
(`RR-CLOUD…:230-234`); the G-buffer provenance line does say `far` in the classifier
(`rt/src/gbuffer.rs:992-999`), so this is an intentional tradeoff, not a typo. The audit's claim is
that the tradeoff is **not acceptable for the direct sun visibility term** and was never measured
for it; the NRC `IsSkyDepth` has the same cutoff and the same limitation
(`nrc_gi.hlsl:200-215`), where it is an accepted approximation for an additive GI term.

**Evidence strength:** the code path is certain; the image impact is not measured (no client). It
is invisible to `tools/rr_cloud_probe.py` because that probe's footprint is clouds. The C++ oracle
uses `1e-6` (`native/src/rt_gbuffer.cpp:269`) and does not have this cutoff, so cross-build cloud
parity cannot gate it.

**Fix:** a **surface-class mask** (sky/cloud/water vs opaque) from the forward pass, not a depth
epsilon. The G-buffer/RR/NRC/mask shader consume it; real geometry keeps its real linear depth.
If a mask is not yet available, the *interim* is tighter: use `1e-6` for the G-buffer and a cloud
mask for the far band — do not ship the 3e-4 depth band as the no-surface rule for RR. The next
section's composite fix and this fix are independent.

### 5.3 The direct-diffuse signal includes the first-bounce albedo

`rr_gbuffer_prepare.hlsl:61-64` builds `L = ndl · vis · sun`, then writes
`uRad = albedo · L`. `rr_gbuffer_resolve.hlsl:58` rebuilds
`expected = (albedo.r+albedo.g+albedo.b) · ndl · sun`, and `v = denL / expected`
(`:70-71`). AMD's contract is the opposite: the radiance signal must **not** contain the
first-bounce albedo; the albedo is passed separately and multiplied after the denoise
(`denoising.md` §5.1.1, `ffx_denoiser.h:200-247`; the sample does exactly this in
`DenoisingCompose.cs.hlsl:291`).

Why it matters even though the division cancels in expectation: the denoiser is a nonlinear,
albedo-guided filter. It sees an albedo-modulated field, so its edge-stopping and its
spatial/temporal kernels operate on the wrong distribution; after denoising, dividing by the same
model amplifies the residual where `albedo·ndl·sun` is small (dark leaf faces, cloud edges) and
falls back to the raw mask (`expected <= 1e-4`, `rr_gbuffer_resolve.hlsl:70-71`). This is a
plausible mechanism for the measured foliage bright-half bias and the cloud residual; it is not
proven by the current captures.

**Fix sketch:** prepare writes `L = ndl · vis · sun` (and `tRadiance` unmodulated in radiance mode);
resolve computes `v = denL / (ndl · sun)` (legacy) or `v = denL / (refL.r+refL.g+refL.b)`
(radiance mode). The albedo guide stays. The denoiser sees its documented radiance contract, and
the composite's visibility output is unchanged. **Mark: adapt.**

### 5.4 Linear depth is `near · view-z`, not view-space z

`rt_gbuffer.hlsl:291-294` writes `clip.w`; `rr_gbuffer_resolve.hlsl:80-82` and `rr_prepare.hlsl:71-77`
use it as the denoiser's depth. The sample writes `pView.z` from `clipToView`
(`DenoisingPrepare.cs.hlsl:105-112`), and the docs' bounds are absolute linear depth
(`ffx_denoiser.h:179-183, 305-307`). Our measured ratio says the guide is scaled by `near`
(0.05): at 319 blocks the guide is ~15.9, not 319.

Two concrete consequences:

1. **Near surfaces pass through undenoised.** `{0.05, 2048}` in `near·z` units means
   `z ∈ [1, 40960]` blocks. A real surface at 0.5 block (held item, close foliage, a wall at the
   camera) has `guide = 0.025 < 0.05`, so the denoiser passes it through. With true view z the
   same surface is 0.5, inside the bounds.
2. **The motion-z guide is 20× too small** at that distance. The resolve's disocclusion and the
   denoiser's z-delta use the same scaled quantity, so they are self-consistent, but they are not
   the documented signed view-space delta; position reconstruction (if the provider uses
   `view`/`projection` and the depth guide together) is inconsistent.

**Fix sketch:** current `linearDepth = -mul(view, float4(P, 0)).z` (the upper 3×3 of `view` is the
view rotation; `P` is camera-relative). For the previous frame, add `prevView` to the 86-float
camera block (or derive a `clipWToViewZ` scalar on the CPU from the projection and store it in the
spare `materialPad` word), and write `prevLinearDepth` from that. Keep the sentinel 0 for
no-surface and keep `{0.05, 2048}` (do **not** copy the sample's min 0: a 0 sentinel would then be
inside the bounds). **Mark: adapt.**

### 5.5 Material type is raw 2.0, not 2/3

`rt_gbuffer.hlsl:85, 220-221` writes `GBUF_MATERIAL_WATER = 2.0` into `normals.a`; the C++ oracle
writes `gFlags.w` (`native/src/rt_gbuffer.cpp:351-369`). The documented encoding is a normalized
fraction relative to the maximum material count, `materialType / 3.0` (`denoising.md` §5.4;
`ffx_denoiser.h:192-198` says "see docs"). Raw 2.0 is outside [0,1]; the provider's exact handling
is not public, so this is a **documented-contract violation with an unobservable provider
behavior** until a client/probe reads the guide A channel. Fix: write `2.0/3.0` for water, `0` for
default, and reserve `1.0/3.0` for foliage/cutout once a class exists. **Mark: adapt.**

### 5.6 Cloud motion is the remaining MV contract gap

The cloud layer is an animated, translucent overlay drawn by `CloudRenderer` (vanilla
`render/pipeline/clouds`; Rust backend descriptor test `clouds_pipeline_is_the_264_translucent_quad_pass`).
It is **not in the TLAS**, and its motion is procedural (world-space cloud drift), but the only
motion vectors available are the camera-only FSR4 capture. AMD's best-practice is explicit: every
opaque, alpha-tested and alpha-blended object should write valid motion vectors, and procedural
vertex animation must be included (`denoising.md` §5.2.2). A temporal denoiser cannot reproject a
drifting cloud with camera-only MVs; it will blend the old cloud into the new one. That is the
mechanism behind the measured per-frame cloud noise (Rust 2.27× C++ temporal sd; horizontally
streaked, `CLOUD-PASS-DIFFERENCE-2026-12-14.md:107-120`) that the depth classification alone cannot
explain.

**Fix:** classify clouds as no-surface for RR/NRC (via the mask in §9.1), so they bypass temporal
history; do not try to invent cloud MVs. If clouds must be denoised later, the cloud pass must emit
a coverage + velocity signal; that is a separate feature.

### 5.7 What is already correct (do not re-fix)

* `jitterOffsets`: fixed 2026-12-14; the capture's Halton jitter reaches the desc, and the guide's
  camera matrices are the **unjittered** ones (Java `levelProjection`; the jitter is applied only to
  the render projection in `DlssFrameCapture`). The sample's pattern is identical (camera jitter
  separately from `view`/`projection`).
* `motionVectors` RG: capture MV is `prev - cur` pixels; guide converts to UV; `motionVectorScale
  = {1,1,1}`.
* `cameraPositionDelta`: `prev - cur`.
* `frameIndex`: increments; reset sets 0; a skipped frame is a jump -> implicit reset.
* `diffuseAlbedo`/`specularAlbedo`: sqrt-encoded, as documented (§5.1.1).
* `normals` octahedral encoding: the `SignNotZero` variant decodes to the same unit vectors as the
  doc's `sign` variant for axis-aligned Minecraft normals; it was added for a measured reason
  (`rt_gbuffer.hlsl:96-110`).
* `motionVectorScale`: do **not** set `{0.5,-0.5}`; that is for NDC-space MVs, ours are UV.

---

## 6. Radiance Caching (NRC) audit

### 6.1 Contract reuse is faithful

| Contract | Public source | Our implementation | Status |
|---|---|---|---|
| input record 44 B: `float3 position; float2 normal; float2 viewDir; float3 diffuseAlbedo; float roughness` | `radiance-cache.md` §Data Layout; `RadianceCache.hlsl:36-43` | `NrcInput` 44 B (`nrc_gi.hlsl:53-60`); CPU mirror (`radiance_cache.rs:1273-1285`) | **reuse** |
| output 12 B `float3 radiance` | same | `NrcOutput` 12 B (`nrc_gi.hlsl:62-65`) | **reuse** |
| counters = 2 × u32, valid records in `[0,counter)` | `radiance-cache.md:80`; `Renderer.hlsl:177-180, 273-289` | atomic indices, sky dropped before the atomic (`nrc_gi.hlsl:22-26, 566-575`) | **reuse** |
| explicit `description.stride` (the `ffxApiGetResourceDX12` default is 1) | `RenderManager.cpp:95-97` (with `FIXME`) | `BufferContract`/`ProviderBuffer` assert 44/12/4 and `Height == 1` (`radiance_cache.rs:392, 424-436`; `contract.rs`) | **reuse** |
| `CLEAR_ALL_COUNTERS` per frame | `RenderManager.cpp:416-427` | app-side `NrcClearCounters` before the provider; flags `INFERENCE` (+`TRAINING` on train frames) (`radiance_cache.rs:~1760`, `nrc_gi.hlsl:566`) | **adapt** (same observable; documented in code) |
| normalization functions (bbox position, polar normal/viewDir) | `RadianceCache.hlsl:72-94` | transcribed (`nrc_gi.hlsl:162-180`) | **reuse** |
| defaults `lr 0.002`, smoothing `0.99`, clamp 10 | `RenderManager.h:80-85`; `Renderer.hlsl:152-157` | `radiance_cache.rs:276-288` carries `learning_rate 0.002` / `max_radiance 10.0`; smoothing is left at the provider default (not overridden) | **reuse/adapt** |
| bbox `[-1,-.5,-.5]..[1,.5,.5]` is a **sample constant** | `RadianceCache.hlsl:28-29` | real scene bounds (`BoundsLower/Upper`, `nrc_gi.hlsl:79-80`) | **adapt** (correct) |
| composite = `pathTrace + prediction × throughput` | `radiance-cache.md:140`; `Composite.hlsl:49` | `out = scene·(1-giFraction) + prediction·albedo` (`nrc_gi.hlsl:44-50, 1241`) | **adapt** (world pass is already lit; documented) |

The `NRC-RESEARCH.md` §7 stride diagnosis is already fixed in the Rust path; the public contract
above replaces the binary-analysis citation. **No top-5 code change is warranted for NRC's record
layout.**

### 6.2 The shared `3e-4` sky rule

`nrc_gi.hlsl:200-215` (`IsSkyDepth`) uses the same 3e-4 rule; `NrcEmitGrid` drops sky pixels from
the grid (`:502, 611`), the composite writes zero for sky cells and never adds indirect light to
empty sky (`:838-860`). That is correct for sky; it is also the far-terrain cutoff in §5.2. Use the
same surface-class mask for NRC: sky/cloud -> `NRC_SKY_SLOT`; far terrain -> a real grid sample.
This is the NRC half of §9.1. It is a behavior change (more far-terrain samples, more cache work),
so measure it; it is not part of the cloud fix's minimum.

### 6.3 Two prior-art cautions

* **Do not feed NRC predictions through RR.** The Java order is RR -> NRC -> composite, and NRC
  consumes the scene colour/depth, not the RR output; keep it that way. AMD's best-practice warns
  that caching artifacts are amplified by a denoiser and recommends a disable switch
  (`denoising.md` §5.1.4); `rt_nrc=0` is that switch.
* **NRC is a neural cache, not a denoiser.** Its low-frequency/temporal artifacts are the reason
  the `OPT-BOUNDS-2026-12-13.md` gate uses `veil AC`/`coverage`, not just a mean. The cloud/sky
  mask also belongs in `NrcGiModulate` (the current quarter-res prediction is bilaterally upsampled
  and can bleed at cloud/sky edges); that is a follow-up to the mask, not a separate contract fix.

---

## 7. Cloud / foliage / water: mechanisms and fixes

### 7.1 Cloud

| Mechanism | Evidence | Contract | Fix | Mark/effort |
|---|---|---|---|---|
| far cloud treated as a diffuse surface | measured cloud RR-on/off 19.87 dB C++ / 25.46 dB Rust; 93.4% surface guides (`RR-CLOUD…:88-105`) | clouds are not in the TLAS; no albedo/normal contract | no-surface via **mask** (§9.1) | **bespoke**, S |
| depth band cuts far terrain | code: `rt_gbuffer.hlsl:121-135`, resolve `:80-82`; math 166.7 blocks; RT ray 256 | a far surface is a surface, not a sky | surface-class mask; keep real depth | **bespoke**, M |
| animated clouds have no MVs | `CLOUD-PASS…:107-120` (2.27× temporal sd, streaked); `denoising.md` §5.2.2 | every animated/alpha-blended object needs valid MVs | cloud mask/passthrough; do not invent MVs | **bespoke**, S-M |
| composite bilinear bleed at cloud edges | `COMPOSITE_*` uses `Sample`; NRC uses `Load` | 1:1 data should be `Load` | composite `Load` | **reference** (our own NRC), S |
| NRC quarter-res prediction at cloud/sky edges | `nrc_gi.hlsl:44-50, 1241`; `CLOUD-PASS…:146-152` | bilateral upsample must not cross a no-surface edge | pass the mask into `NrcGiModulate` | **bespoke**, M |

### 7.2 Foliage (CUTOUT / leaves)

| Mechanism | Evidence | Contract | Fix | Mark/effort |
|---|---|---|---|---|
| leaf cards are solid occluders | `Dx12RtScene.java:240-247`; no any-hit in RTPSO; `RT-MOTION-GHOSTING.md`/`REMIX…` P3 | alpha-tested cutout must be alpha-tested in the ray path | any-hit + atlas alpha (needs UV/alpha channel) | **adapt** (S8/S11), L (6-9 d) |
| depth-derived normal at leaf silhouettes | `rt_gbuffer.hlsl:155-210` (silhouette guard; fallback `-V`) | real normals preferred; RR accepts derived | material/foliage class + true normal later; do not over-tune | **bespoke**, M |
| albedo estimate depends on solid-card visibility | `rt_gbuffer.hlsl:227-237`; signal `rr_gbuffer_prepare.hlsl:61-64` | first-bounce albedo separate; signal unmodulated | §9.3 + material table | **adapt**, S |
| RR mixes leaf/background | material type 0 for both (`rt_gbuffer.hlsl:221`) | material IDs must match to mix (`denoising.md` §5.4) | foliage type `1/3`; composite `Load` | **adapt**, S |
| measured bright-half bias | `DYNAMIC-GAP…:347-359` (16.2× flat, +0.0057 C++ brighter) | — | verify with the guide readback before attributing | **reference** measurement |

### 7.3 Water / ice

| Mechanism | Evidence | Contract | Fix | Mark/effort |
|---|---|---|---|---|
| water mask is opportunistic | `Dx12RtShadowDriver.java:1200-1230`; `safeWaterMaskHandle()` returns 0 | water is translucent, not a diffuse opaque surface | GPU coverage mask from the water TLAS (or persist last valid) | **bespoke**, M |
| RR denoises seabed depth under water | `rt_gbuffer.hlsl:212-221` uses `water >= depth`; no mask -> default | depth guide must be the shaded surface | mask water as a distinct class (or no-surface for RR) | **bespoke**, M |
| composite applies seabed visibility to water colour | `COMPOSITE_*` visibility multiply | water's direct sun term is negligible; reflection pass owns the look | water bypass / water-specific term | **bespoke**, M |
| reflection blend is display-space, not denoised | `COMPOSITE_REFLECTIONS_*:103-120, 439-456` | reflection buffer is RGBA16F reflected colour sampled from the display-encoded scene copy; the blend is display-space | keep for now; its own pass/A-B | **reference** |
| measured water bias | `DYNAMIC-GAP…:361-368` (Rust +1.1%, 96% low-frequency) | — | verify with the water mask bound every row | **reference** measurement |

### 7.4 Cross-cutting

* The **surface class** should be one signal consumed by mask/G-buffer/RR/NRC/composite; five
  independent epsilons are how `1e-6`/`3e-4` drift happened. If a full class mask is too big for
  now, a 1-bit `no_surface` mask from the sky/cloud passes is enough for §9.1.
* The **composite `Load`** fix applies to both C++ and Rust (shared Java), so it is a clean A/B
  with no cross-build confound.
* The **guide unmodulation** and **view-z** fixes change the RR input distribution; run them as
  separate rows, not in one build, so attribution survives.

---

## 8. Reusable sample code / parameters

| Sample artifact | What to take | What not to take | Mark |
|---|---|---|---|
| `DenoisingPrepare.cs.hlsl:97-121` | minimal clear + `linearDepth = pView.z`; one dispatch per frame | the sample's fixed 64×64/one-scene setup | **adapt** |
| `DenoisingCompose.cs.hlsl:248-291` | `Square(albedo)` decode; `(direct+indirect)·diffuseAlbedo + (spec+spec)·specularAlbedo`; dominant-light combination | do not add prediction on top of a tonemapped image (we already avoid that in NRC) | **adapt** |
| `denoiserrendermodule.cpp:1420-1446` | `motionVectorScale {1,1,1}`, jitter from camera, `prev-cur` camera delta, unjittered `view`/`projection` memcpy, `frameIndex`, `linearDepthBounds` concept | `{0,1024}` min 0 (breaks our 0 sentinel); sample memory sizes | **adapt** |
| `ffx_denoiser.h:167-321` | all field contracts; the passthrough postcondition | the provider binary; no disassembly | **reuse** |
| `radiance-cache.md` + NRC sample | 44/12/4, counters, encodings, lr/smoothing/clamp, sample bbox constant to replace | the sample's path tracer/scene/skydome `.001` | **adapt** |
| Hybrid Shadows `hybridshadowsrendermodule.cpp:546-554, 654-679` | normals unpack `2x-1`, depth copy, velocity, frame index, sun solid angle | Classifier/Denoiser 1.3 as a replacement for FSR RR; full-screen classifier | **reference** |
| Shadow denoiser doc (S6) | 1-spp design point; 17×17 separable variance; adaptive grazing-angle disocclusion; 8×4 hit-mask bitmask | a port of the old denoiser (not in SDK 2.4) | **reference** |
| Cauldron `readme.md`; `D3DBase.h:195-221` | scoped transition lifetimes; sample/UI/test structure | its frame/swapchain/scene ownership | **reference** |
| Horizon `rt/scene.rs`, `rt/entity_tests.rs` | layer split; alpha-tested entity rays; pack-owned denoise | LGPL code (no copy); whole-client architecture | **reference** |
| RTX Remix `dxvk-remix` | alpha-tested cutout, full G-buffer/DLSS-RR guide set, path-traced MC look | its engine/API | **reference** |

Reusable **parameters** (already matched unless noted): sun angular radius 0.267°/0.00465 rad;
`rt_samples` 4; `motionVectorScale {1,1,1}`; `jitterOffsets` from camera; `cameraPositionDelta`
prev-cur; `linearDepthBounds {0.05,2048}` (with true view z; **not** the sample's min 0); NRC
`lr 0.002` and max radiance 10 (smoothing 0.99 is the sample/provider default, not overridden);
water roughness 0.05; default roughness 0.70 (consider LabPBR flags).

---

## 9. Top 5 changes (ranked by correctness, then cost)

Each item is a recommendation for the lead/next owners; none is implemented here. "Effort" is
focused engineer-days in this codebase. All effect claims are pre-registered.

| # | Change | Fixes | Effort | Gate |
|---|---|---|---|---|
| 1 | Surface-class mask; stop using depth as "no surface" | far-terrain shadow loss; animated clouds; NRC far cutoff | M | guide readback + far-band A/B |
| 2 | Composite `Load` instead of `Sample` for 1:1 inputs | 1-px silhouette bleed at foliage/water/cloud | S | 3+3 rows + edge crop |
| 3 | DIRECT_DIFFUSE unmodulated; resolve without albedo division | documented contract; small-denominator fallback | S | footprint PSNR + fallback count |
| 4 | True signed view-space z (guide + motion z) | near-surface passthrough; 20× z-delta | S-M | guide readback at 0.5/319 blocks |
| 5 | Material type `type/3`; water/foliage IDs | documented encoding; cross-material mixing | S | A-channel readback + edge crop |

### 9.1 Surface-class mask; stop using depth as "no surface" (correctness, M)

**Why:** §5.2. This is the only finding that can remove shadows from a large, silent part of the
frame; it is also the only way to fix animated clouds without inventing MVs (§5.6).

**Change:**
1. Add a 1-channel `surface_class`/`no_surface` mask from the sky + cloud passes (or a stencil bit).
   Minimal: `0 = surface`, `1 = sky`, `2 = cloud`, `3 = water` (water can stay in the existing mask
   initially).
2. Bind it to the G-buffer (new SRV `t10`, or reuse a free channel/word if the ABI cannot move) and
   use `isNoSurface = class != 0` instead of `depth <= 3e-4` for the sentinel/neutral-guide branch.
   **Every real surface keeps its real linear depth**, including far terrain.
3. RR resolve: sky/cloud -> `v = 1`; far terrain -> normal `v`. NRC: sky/cloud -> `NRC_SKY_SLOT`;
   far terrain -> a real grid sample. Mask shader: sky/cloud -> `RT_SHADOW_MASK_SKY()`.
4. Composite: no extra branch needed if RR/NRC already write neutral values; if NRC's GiTex is
   upsampled, pass the mask into `NrcGiModulate` and reject cross-class taps.

**Files:** `rt_gbuffer.hlsl`, `rt/src/gbuffer.rs` (constants/branch), `rr_gbuffer_resolve.hlsl`,
`nrc_gi.hlsl`/`radiance_cache.rs`, `native/shaders/rt_sun_cone_shadow.hlsl` (Rust-owned copy),
`Dx12RtShadowDriver.java`/`Dx12RtScene.java` (mask handle), `state.rs`/`bridge.rs` (bind).

**Acceptance (pre-registered):**
* Guide readback at a pose with terrain at 200 blocks: `linearDepth != 0` and `v` equals the raw
  mask's value there; cloud pixels still `linearDepth = 0`, `v = 1`.
* RR-on vs RR-off over the 167-256 block band returns to the same-build scene floor.
* `gbuffer` provenance still reports the cloud fraction; `rr_cloud_probe.py` cloud self-parity
  stays >= 40 dB.
* C++ oracle is unchanged (`1e-6`); cross-build cloud E4-B remains informational.

**Risk:** new ABI/handle; do not change the cloud PSO (the `CLOUD-PASS-DIFFERENCE` doc explicitly
excludes blend/alpha-to-coverage). If no mask can land now, the interim is `1e-6` + a cloud mask,
not the 3e-4 band.

### 9.2 Composite: `Load` 1:1 inputs instead of `Sample` (cheap, S)

**Why:** §5.5/§7.1. The visibility/denoised/reflection textures are render-resolution and the
composite target is 1:1; a linear sampler blends across silhouettes. This is a 1-px halo at every
leaf/water/cloud edge, and it is exactly the kind of "higher-frequency energy" the dynamic-gap
analysis measures (`DYNAMIC-GAP…:307-323`). Our own NRC composite already does it right.

**Change:** in `Dx12RtShadowDriver.java`, replace
`Visibility.Sample(InSampler, uv)` / `Denoised.Sample(...)` / `Reflections.Sample(...)` with
`Texture.Load(int3((int2)position.xy, 0))` in `COMPOSITE_PS`, `COMPOSITE_REFLECTIONS_PS`,
`COMPOSITE_DENOISED_PS`, `COMPOSITE_REFLECTIONS_DENOISED_PS`, `COMPOSITE_RADIANCE_PS`,
`COMPOSITE_RADIANCE_REFLECTIONS_PS`, and the `nrcCompositeShader` `SceneColor`/`Denoised`/`Reflections`
reads (keep `GiTex.Load`). Add a Java/string test that the composite body contains `Load` and not
`Sample` for those inputs.

**Acceptance:** 3+3 same-session rows, fixed pose; crop at a leaf/cloud edge (2× nearest); the
halo term drops; whole-frame PSNR within noise; no config change. This is shared by C++ and Rust,
so it is a clean A/B with no DLL confound.

**Risk:** if any input is not exactly the composite size, `Load` is out of bounds; assert sizes in
Java (they are already `colorWidth/Height`). Do not use `Load` for a deliberately upscaled/downscaled
input.

### 9.3 Feed DIRECT_DIFFUSE unmodulated radiance; resolve without the albedo division (contract, S)

**Why:** §5.3; documented contract (`denoising.md` §5.1.1). It removes the nonlinear albedo
modulation and the small-denominator fallback that are plausible causes of foliage/cloud residual.

**Change:**
* `rr_gbuffer_prepare.hlsl`: `L = ndl * vis * gSun.w;` and `uRad = float4(L, 1.0);` (radiance mode:
  `uRad = tRadiance` without `albedo *`).
* `rr_gbuffer_resolve.hlsl`: legacy `expected = ndl * gSun.w;` (no albedo sum); radiance mode
  `expected = refL.r + refL.g + refL.b;` (no albedo dot); `v = gain * denL / expected`.
* Keep the `diffuseAlbedo` guide and the sqrt encoding.

**Acceptance:** guide/signal readback shows the prepare output is the unmodulated radiance (the
albedo guide still matches `Square(diffuse)`); cloud/foliage/water footprint PSNR vs the same-build
floor; the `expected <= 1e-4` fallback fraction drops; `[rt-denoise]` route stays
`direct-diffuse(0x2)`.

**Risk:** the signal magnitude changes; the provider was tested with radiance in the sample, so
this is contract-correct, but the ML model is sensitive to input distribution. A/B one change at a
time; do not combine with §9.4 in the same row.

### 9.4 True signed view-space linear depth and z-delta (contract, S-M)

**Why:** §5.4; sample `pView.z`, documented signed depth. Fixes near-surface passthrough
(`z < 1` block) and the 20× z-delta scale.

**Change:**
* G-buffer: `viewZ = -mul(view, float4(P, 0.0)).z` (camera-relative `P`; `view`'s rotation part);
  write `LinearDepthOut = viewZ`.
* Previous: add `prevView` to the 86-float block (or derive `clipWToViewZ` from the projection on
  the CPU and use `dot(PrevW,P) * clipWToViewZ`); write `prevLinearDepth - viewZ` in motion.z.
* Keep `{0.05, 2048}` and the 0 sentinel; do not copy the sample's `{0,1024}` min 0.

**Acceptance:** guide readback at two poses (0.5 block and 319 blocks): `linearDepth ≈ 0.5` and
`≈ 319` (not 0.025 / 15.9); near-surface pixels are no longer outside the bounds; RR-on/off PSNR
and the cloud probe unchanged or better.

**Risk:** ABI block growth (`prevView`) or a projection-convention-coupled scalar; the matrices are
JOML column-major, so pin the convention with a unit test on the CPU (`CameraBlock`) and a guide
readback before any image A/B.

### 9.5 Material type normalized fraction; water/foliage IDs (contract, S)

**Why:** §5.5; documented `type/3`; `0` default, `1` foliage, `2` water. It lets the denoiser reject
cross-material mixing (leaves/background, water/terrain) and makes the guide A channel meaningful.

**Change:** `rt_gbuffer.hlsl`: `GBUF_MATERIAL_WATER = 2.0/3.0`, add `GBUF_MATERIAL_FOLIAGE =
1.0/3.0` once a cutout/foliage class exists; write `materialType` directly (already a fraction).
Update `gbuffer.rs` config/tests. Do **not** edit the frozen C++ oracle; cross-build parity is
already informational. Foliage classification needs a signal: the material table's block id (leaves
list) or a forward cutout mask; do not guess from depth.

**Acceptance:** guide A readback is `0`, `1/3`, `2/3`; a foliage/water A/B shows less cross-material
bleed; cloud footprint unaffected.

**Risk:** the provider's exact decode is not observable without a client; the contract is clear
but the image effect is unmeasured. Do not combine with §9.3; both change the guide distribution.

---

## 10. Pre-registered experiments (no client/GPU required for 1-2; client for 3-6)

| ID | Question | Minimal run | Gate |
|---|---|---|---|
| E1 | Does the 3e-4 band remove far shadows? | CPU: guide/probe maps at a pose with terrain at 200 blocks; read `linearDepth`/`v` for that band. Client: RR on/off at the pose. | far-band RR-on/off >= same-build floor; cloud still v=1 |
| E2 | Does `Load` remove silhouette bleed? | 3+3 same-session rows, fixed pose, composite `Sample` vs `Load` (Java-only build). | edge crop improves; whole-frame within noise |
| E3 | Does unmodulated DIRECT_DIFFUSE reduce foliage/cloud residual? | 3+3 rows, RR on, same-build A/A; cloud/foliage/water footprints. | footprint PSNR >= floor; fallback fraction drops |
| E4 | Is the guide `near·z`? | CPU: read the guide at 0.5/4/319 blocks; compare `guide` to `z` and `near·z`. | the ratio is `near`; then apply §9.4 |
| E5 | Is material type raw 2.0 rejected? | guide A readback + a water/foliage edge crop, before/after `/3`. | A = 0/1/3/2/3; no edge bleed increase |
| E6 | Does the hand pass cost anything in the G-buffer route? | frame-time rows with `rt_hand_denoise=0/1` at `rt_denoise=1`, same pose. | measurable delta + no image change; then gate it |

The harness must sample at steady state (`AGENTS.md` §2.7); the A/A floor for each footprint is the
gate, not a cross-build PSNR.

---

## 11. What not to do; licences

### 11.1 Do not

* **Do not lower the G-buffer back to `1e-6`** as the "cloud fix" — that reintroduces the measured
  cloud modulation (`RR-CLOUD…:88-105`). Separate no-surface from far-surface instead.
* **Do not use `linearDepthBounds` min 0** (the sample's `{0,1024}`) with a 0 sentinel; 0 would be
  inside the bounds and fail the passthrough.
* **Do not set `motionVectorScale` to `{0.5,-0.5}`**; our MVs are already UV-space.
* **Do not `Sample` render-resolution guide/visibility textures** in the 1:1 composite; use `Load`.
* **Do not port the Hybrid Shadows classifier** now: it is a perf optimization for a 4-spp pass
  that is not the frame-time limiter, and it adds a dependency.
* **Do not import Cauldron's frame/swapchain/scene ownership** into the RenderPearl frame.
* **Do not claim the hand+RR numbers for the shipped G-buffer route**; they are legacy-path
  measurements (§4.3).
* **Do not use `nrc_gi.hlsl`'s `IsSkyDepth` as the RR sky test** without the mask; the same
  depth band cuts far terrain (§5.2).

### 11.2 Licence boundaries for RT/denoise reuse

| Source | Licence | Allowed | Our mark |
|---|---|---|---|
| FidelityFX SDK source (headers, docs, samples, Cauldron) | MIT-style source licence (per-file headers); runtime DLLs are AMD binary-licence (no RE/disassembly) | adapt samples/docs with AMD notice; bundle DLLs only | **reuse/adapt** |
| Hybrid Shadows sample (SDK v1.1.0) | same SDK source licence | reference the algorithm/params; code adapt with notice if ever used | **reference** |
| Horizon | LGPL-3.0 | no code/shader copy into a statically linked DLL without an LGPL plan | **reference only** |
| Illusion / DXRMC | LGPL-2.1 | same | **reference only** |
| Radiance | GPL-3.0 | no code copy (copyleft) | **reference only** |
| RTX Remix | MIT | copy/modify with notice (but different engine/API) | **reference** |
| MinecraftRTXa | no licence file found | do not copy | **do not use** |

This is engineering provenance, not legal advice; the broad audit's §6 is authoritative for the
signed-DLL/legal rules.

---

## 12. Open / not verified

1. **The 3e-4 far-terrain shadow loss is code-certain but image-unmeasured.** E1 settles it. Until
   then, do not call the cloud fix "done"; it moves the artifact from clouds to distant terrain.
2. **The guide is `near·z` from one measured pose** (`RR-CLOUD…:63-68`), not a per-camera proof.
   E4 checks the ratio at 0.5/4/319 blocks; if the ratio is not `near` on every path, the CPU scalar
   in §9.4 must be derived from the projection, not hard-coded.
3. **The provider's material-type decode is not public.** The doc says `type/3`; the DLL's clamp is
   unobservable without a client. The contract is clear enough to fix, but the image effect is not
   guaranteed.
4. **Cloud-mask availability is not proven.** The cloud pass is vanilla's `render/pipeline/clouds`;
   a coverage UAV/stencil is the clean source, but it is a new pass/hook. The interim depth+colour
   heuristic (`SKY_REPLACE_PS:358-367`) is not a contract and must not be presented as one.
5. **Foliage any-hit needs a side channel** (atlas alpha/UVs) that the packed RT stream does not
   carry. The 6-9 day estimate is from `REMIX-ARCHITECTURE-PORT.md`; no code exists.
6. **Water mask availability varies by frame.** A GPU water-coverage pass from the water TLAS is the
   robust fix; persisting the last valid frontend mask is a mitigation only.
7. **`renderer/docs/FFX.md:57-59` still says the RR live route is deferred**, while the 2026-12-14
   cloud fix and the current `state.rs`/`rayregen.rs` live path say otherwise. Treat `FFX.md` as
   stale for RR wiring; the code and `RR-CLOUD-DENOISE-2026-12-14.md` are current.
8. **No client/GPU was used.** Every "effect" statement above is a prediction with a gate; the
   audit's value is the contract/code mismatch and the exact experiments, not a measured win.

---

## 13. Evidence index (exact lines)

Local:

* `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl:72-80` (3e-4), `:112-135` (sky branch), `:212-221`
  (water/material), `:227-237` (albedo), `:291-309` (depth/motion/outputs).
* `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl:43-64` (albedo + signal).
* `renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl:37-82` (expected/v/sky).
* `renderer/crates/shaders/hlsl/nrc_gi.hlsl:6-60` (records), `:200-215` (sky), `:44-50, 1241`
  (composite), `:566-575` (clear), `:285-310` (clamp).
* `renderer/crates/rt/src/gbuffer.rs:20-28, 63-69` (no-surface), `:328-349` (water), `:1713-1729`
  (tests).
* `renderer/crates/rt/src/accel.rs:623, 798-904` (main/water TLAS).
* `renderer/crates/ffx/src/rayregen.rs:104` (bounds), `:877-899` (frame/delta), `:2854-2867`
  (scale/jitter), `:3267-3299` (DIRECT_DIFFUSE).
* `renderer/crates/native/src/state.rs:2263-2269` (camera), `:2372-2397` (jitter), `:3862-3878`
  (MV guide).
* `renderer/crates/ffx/src/radiance_cache.rs:8-15, 121-149, 276-288, 392, 424-436`.
* `java-mod/.../Dx12RtShadowDriver.java:64` (256), `:81-120, 421-456` (composite `Sample`),
  `:391-392` (NRC `Load`), `:1001-1113` (order/source), `:1200-1230` (water mask), `:1742-1787`
  (uniforms).
* `java-mod/.../Dx12RtScene.java:90-123` (water upload), `:235-311` (CUTOUT/SOLID, material grid).
* `native/shaders/rt_sun_cone_shadow.hlsl:176-196, 238-243, 244, 301`.
* `docs/RR-CLOUD-DENOISE-2026-12-14.md:19-39, 63-68, 88-105, 230-234`.
* `docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md:260-278, 287-368, 383-394`.
* `docs/CLOUD-PASS-DIFFERENCE-2026-12-14.md:107-120, 138-152`.
* `docs/RT-MOTION-GHOSTING.md:1-17, 37-66, 94-117`.
* `docs/RT-HAND-DENOISER.md:8-41, 54-77, 162-173`.
* `renderer/docs/PORTING-MANIFEST-rt.md:13, 100-115`; `renderer/docs/RT.md:112-133`;
  `renderer/docs/FFX.md:57-66`.

Upstream:

* `ffx_denoiser.h` (SHA-256 above): `:179-190` depth/motion, `:192-198` normals, `:200-247` albedo,
  `:249-260` scale/jitter, `:262-263` camera delta, `:265-307` view/projection/bounds,
  `:305-307` passthrough, `:595-612` signals.
* `denoising.md` 1.2.1: §1.2, §5.1.1, §5.1.4, §5.2.1-5.2.2, §5.3.1, §5.4, §5.5.
* Denoiser sample @S1: `DenoisingPrepare.cs.hlsl:97-121`; `denoiserrendermodule.cpp:1420-1446`;
  `DenoisingCompose.cs.hlsl:248-291`; `PathTracing.cs.hlsl:423-447`.
* NRC sample @S1: `RenderManager.cpp:95-97, 193-198, 416-427`; `Renderer.hlsl:177-180, 273-289,
  297-310`; `Composite.hlsl:49`; `RadianceCache.hlsl:28-43`; `radiance-cache.md` §Data Layout.
* Hybrid Shadows @S6: `Samples/hybridshadows/hybridshadowsrendermodule.cpp:546-554, 654-679`;
  `docs/techniques/denoiser.md` (inputs, 17×17, adaptive disocclusion).
* Cauldron @S7: `readme.md`; `D3DBase.h:195-221` (via `docs/NRC-RESEARCH.md`).
* Horizon @S8: `crates/horizon-client-render/src/gfx/rt/scene.rs:3-44, 468-479`;
  `rt/entity_tests.rs:184-204, 476`; LGPL-3.0.
* Illusion @S9: `docs/overview.md:18-34`; LGPL-2.1. Radiance @S10: README; GPL-3.0.
* RTX Remix @S11: `README.md`; MIT.
