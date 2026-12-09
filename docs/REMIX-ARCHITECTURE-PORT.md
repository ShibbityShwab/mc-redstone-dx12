# Porting RTX Remix's architecture to Direct3D 12 + AMD FSR

**Scope:** engineering design, read-only investigation. Nothing in this document was executed
against the running client; all claims are traced to files in this workspace, with paths and line
numbers. Where something could not be verified locally it is marked **[NOT VERIFIED LOCALLY]**.

Last written: 2026-12-09.

---

## 0. The one-paragraph answer

You cannot "copy" Remix, because **the part you would copy is not in the copyable layer.** Remix
exposes exactly 20 functions — create mesh / material / texture / light / instance, set camera,
`Submit()`, `Present()` (`remix_c.h:1108-1157`) — and behind `Submit()` sits a binary
(`remix-sdk/d3d9.dll`, 309 MB) whose hard components are five closed NVIDIA DLLs totalling
**~476 MiB** (`nvngx_dlssnr`, `nvngx_dlss`, `nvngx_dlssd`, `NRD`, `NRC_Vulkan`) plus an NVRTC-based
CUDA JIT. The scene-capture Java in the fork is Apache-2.0 and genuinely reusable *as a design*, but
it is a **scene-description** layer, not a renderer: it tells you that Remix wants meshes,
materials, lights, instances and a camera, and it tells you nothing about how the path tracer
spends them. Meanwhile our renderer is not a path tracer at all — it is vanilla's forward-shaded
image multiplied by an RT sun-visibility mask (`Dx12RtShadowDriver.java:152-164`:
`color *= 1 - (1-vis)*strength`). The gap is therefore not a missing feature; it is a missing
**renderer**. The concrete missing substrate is one thing: a **linear, material-resolved G-buffer**.
Every other deficiency in this document — Ray Regeneration's guides, Radiance Caching's training
inputs, path tracing's hit shading, materials, per-object motion vectors — is downstream of it.

**Verdict in one word:** *different project* (§5). Realistic ceiling: "a coherent, physically
reasonable RT layer clearly above vanilla and roughly at Remix's *Medium* tier in lighting
structure, but never at Remix's image quality" — because the quality in Remix's image is
disproportionately carried by DLSS Ray Reconstruction and the NVIDIA radiance caches, which on AMD
you replace with strictly weaker models.

---

## 1. What Remix actually is, decomposed

### 1.1 The boundary is the whole story

The entire Remix surface the Minecraft mod is allowed to touch is `remixapi_Interface`
(`rtxremix-java/native/include/remix_c.h:1108-1157`), version **0.16.0** (`remix_c.h:71-73`):

| Group | Functions | What it does *not* do |
|---|---|---|
| Scene | `CreateMesh`, `DestroyMesh`, `DrawInstance`, `SceneInstanceAdd/Update/Remove` | — |
| Material | `CreateMaterial`, `DestroyMaterial`, `UpdateMaterial` | — |
| Texture | `CreateTextureFromMemory/File`, `UpdateTextureFromMemory`, `DestroyTexture` | — |
| Light | `CreateLight`, `DestroyLight`, `DrawLightInstance` | — |
| Frame | `SetupCamera`, **`Submit`**, **`Present`**, `Shutdown`, `Startup` | no render graph, no pass control |
| Config | `SetConfigVariable`, `GetConfigVariableResolved`, config *layers* | knobs are **strings**, semantics runtime-owned |
| Interop | `dxvk_GetInteropInfo`, `dxvk_CopyRenderingOutput`, `dxvk_GetExternalSwapchain`, `dxvk_GetVkImage` | — |
| Picking | `pick_RequestObjectPicking`, `pick_HighlightObjects` | — |

Three consequences that decide this whole design:

1. **There is no ray-tracing API.** No ray budget, no spp, no bounce count, no pass hook. The one
   quality ladder exposed to the mod is a single opaque enum: `rtx.graphicsPreset` =
   LOW(3)/MEDIUM(2)/HIGH(1)/ULTRA(0) (`QualityPreset.java:26-49`). Everything else is `rtx.*`
   config strings resolved *inside* the runtime.
2. **There is no G-buffer API.** `dxvk_CopyRenderingOutput` exposes exactly five outputs — final
   colour, depth, normals, object-picking, GUI (`remix_c.h:1035-1041`). **No albedo, no roughness,
   no motion vectors.** Remix does not hand out the buffers that would let you reimplement its
   denoising.
3. **Motion vectors are the runtime's job, not the app's.** `remixapi_InstanceInfo`
   (`remix_c.h:690-697`) carries `transform` and nothing else — no previous transform. Because
   Remix *owns the frame and retains instances* (`SceneInstanceAdd`), it can derive per-object MVs
   itself from last frame's transform. This is precisely the capability our renderer lacks and
   cannot buy: we are downstream of a game that has already thrown its transforms away.

### 1.2 Open / closed / replaceable

| Component | Status | Evidence |
|---|---|---|
| Java facade + JNI bridge (`RemixAPI.java` 39 KB, `remixbridge.cpp` 85 KB) | **Open, Apache-2.0** | `rtxremix-java/src/com/nvidia/rtxremix/`, `rtxremix-java/native/remixbridge.cpp`; `LICENSE` (Apache 2.0) |
| C API header `remix_c.h` (61 KB) | **Open, MIT** — vendored from dxvk-remix | `tools/tests/benchmark/test_license_compliance.py:60` (*"remix_c.h is vendored from dxvk-remix and remains MIT"*); `amd-patch/.../THIRD_PARTY_LICENSES/NVIDIA-remix-c-api-MIT.txt` |
| Mod scene capture (terrain, entities, particles, sky, lights, materials) | **Open, Apache-2.0** | 415 `.java` files under `src/main/java/com/nvidia/rtxremix/minecraft/` |
| Runtime additions in dxvk-remix | **Source public, MIT** — but **not in this workspace**; consumed as a *binary* | `THIRD_PARTY_NOTICES.md:62-65` (MIT for RTX Remix additions, zlib for DXVK); version pinned as a package, `packman/remix-sdk.packman.xml:1-8` (`rtx_remix_runtime` `minecraft-rtx2-71a581da-win64-release`); **[NOT VERIFIED LOCALLY]** — no dxvk-remix checkout exists here (only a sibling path `../dxvk-remix/_output` in tooling) |
| **The shipped renderer** `remix-sdk/d3d9.dll` | **Closed binary** in practice (309,009,920 B) | `remixfeas/fork-26.3/.../remix-runtime/win64/` |
| **DLSS Ray Reconstruction** `nvngx_dlssd.dll`, `nvngx_dlssnr.dll` | **Closed, NVIDIA-proprietary** (48.3 MB + 266.4 MB) | same dir; `THIRD_PARTY_NOTICES.md:29-30` |
| **DLSS SR** `nvngx_dlss.dll` (59 MB), **DLSS FG** `nvngx_dlssg.dll` (7.5 MB) | **Closed, NVIDIA** | `THIRD_PARTY_NOTICES.md:29-30` |
| **NVIDIA NRD** `NRD.dll` (18.1 MB) | Closed *distribution*; NVIDIA NRD is separately published open source, but this payload is a binary | `THIRD_PARTY_NOTICES.md:31` |
| **NVIDIA NRC** `NRC_Vulkan.dll` (5.8 MB) — embeds tiny-cuda-nn + CUTLASS, JIT-compiled via NVRTC | **Closed**, ships no notice file of its own | `THIRD_PARTY_NOTICES.md:32`, `:112-117` |
| **NVIDIA SHaRC** 1.8.3 — *shader headers compiled into `d3d9.dll`* | **Closed**, statically linked | `THIRD_PARTY_NOTICES.md:33`, `:104-107` |
| **Reflex** `NvLowLatencyVk.dll`, **RTX IO** `rtxio.dll`, **Aftermath**, **CUDA/NVRTC** (101 MB) | Closed, NVIDIA | `THIRD_PARTY_NOTICES.md:34-37` |
| Intel XeSS `libxess.dll` (77.8 MB) | Closed, Intel | `THIRD_PARTY_NOTICES.md:28` |
| OpenUSD `usd_*.dll`, oneTBB | Open, redistributed | `THIRD_PARTY_NOTICES.md:25-26` |
| Dear ImGui, xxHash, zlib, Tracy, Slang, glslang, ACES tonemapper, Omni-core-materials | Open, compiled into `d3d9.dll` | `THIRD_PARTY_NOTICES.md:110-125` |

**The load-bearing fact:** *the NVIDIA-specific half of Remix is not a plugin you can swap out, it is
the quality.* Removing `nvngx_dlssd`/`nvngx_dlssnr` and `NRD`/`NRC_Vulkan`/SHaRC leaves a Vulkan
path tracer with a noise problem. That is exactly what the AMD compatibility patch discovered
empirically: it must spoof the vendor ID and NVX extensions to even get Remix to *offer* Ray
Reconstruction (`amd-patch/README.md:117-124`, quoting `rtx_context.cpp`'s
`m_dlssSupported = nvxBinaryImport && nvxImageViewHandle && khrPushDescriptor`), then hand the
denoising to a third-party reimplementation (OpenRR-ASI) because the NVIDIA one cannot run.

### 1.3 What the fork's bridge reveals about internals — and what it hides

The fork is a *driver*, and its file names are an unexpected architecture document. What it tells us
Remix has:

| Revealed by | Inference |
|---|---|
| `remixapi_InstanceCategoryBit`, 27 flags (`remix_c.h:583-612`) — `SKY`, `WORLD_MATTE`, `DECAL_*`, `TERRAIN`, `ANIMATED_WATER`, `HAIR_CARDS`, `VIEW_MODEL`, `IGNORE_*` | The renderer has per-instance special-case paths: decal ordering, sky mattes, terrain fast paths, anti-culling, motion-blur opt-outs. This is a *mature* renderer, not a generic one. |
| 7 light types incl. `DomeEXT` and `DistantEXT` (`remix_c.h:726-805`) | Sky is a *light*, not a background. Confirmed by the fork: `SkyRenderer` computes Rayleigh/aerosol/ozone in `sky_atmosphere.comp` and publishes it as a dome light (AGENTS.md "Sky"). |
| `MaterialInfoOpaqueEXT` with `alphaTestType` + `alphaReferenceValue` (`remix_c.h:277-278`), `thinFilmThickness`, `displaceIn/Out` | Alpha-tested foliage and parallax are first-class material features, resolved in the hit shader. |
| `alphaIsThinFilmThickness`, `spriteSheetRow/Col/Fps` (`remix_c.h:269`, `:333-335`) | Animated atlas sprites (lava, water, fire) are handled by the *material*, not by re-uploading meshes. |
| `rtx.spatiallyHashedRadianceCache.resetHistory` (`LightManager.java:1162`) | Remix runs SHaRC as the live GI cache, with a history reset on time-of-day jumps. |
| Conf keys used by the AMD patch: `rtx.raytraceModePreset`, `rtx.renderPassGBufferRaytraceMode`, `rtx.renderPassIntegrateDirectRaytraceMode`, `rtx.renderPassIntegrateIndirectRaytraceMode` (`amd-patch/README.md:78-85`) | **The pipeline decomposition**: a **G-buffer** pass, an **integrate-direct** pass, an **integrate-indirect** pass — each independently switchable between ray-traced and raster/at distance. This is the single most useful piece of architecture we can copy, and it cost one README line. |
| `enableSparseRendering` + `compact_active_pixels.comp.slang` requires Wave32 (`amd-patch/README.md:126-129`) | Remix *compacts active pixels* and traces only the pixels that need it (~10-30%). This is where 2.5x of its performance comes from. |
| `rtx.denoiser` 0/1/2 = none / NRD / RR (`remix-report.md:95`) | Denoising is a *mode*, and RR is the top tier — i.e. the renderer is designed around ~1 spp + a neural denoiser. |

What it **hides**: everything about sampling, bounce counts, ray budgets, reservoir/ReSTIR state,
the SHaRC hash parameters, DLSS RR's guide packing, and the actual NRD/NRC invocation. None of that
is in `remix_c.h`, and none of it is in the fork.

**Honest statement:** I could not read dxvk-remix source (not in this workspace). Everything above
about Remix internals comes from (a) the MIT C API header, (b) the Apache-2.0 mod's call sites, (c)
the AMD patch's black-box observations, (d) `THIRD_PARTY_NOTICES.md`. I have not invented any
shader-level detail.

---

## 2. What we already have — stage by stage

Legend: **✔** exists and works · **◐** exists but degenerate · **✘** absent

| Stage | Remix | Ours | Evidence | Distance to Remix quality |
|---|---|---|---|---|
| **Acceleration structure** | per-mesh BLAS, retained instance TLAS, full transforms | **✔** per-(section, layer) BLAS + per-frame TLAS, *translation only* | `dx12_rt_scene.h:1-12`; `dx12_rt_scene.cpp:1082-1092` | Small. But no entity/particle/held-item geometry, and instances are translations: `STATUS-26.3-d3d12.md:928-930` |
| **Primary visibility** | ray-traced G-buffer at ~1 spp | **✘** vanilla raster, forward-shaded, no G-buffer | `Dx12RtShadowDriver.java:152-164` | **This is the whole gap.** |
| **Shadow rays** | sun disc NEE inside a path tracer | **◐** 2 spp, 1.5° cone, fractional visibility | `rt_sun_cone_shadow.hlsl:34-40`, `:238-287` | Physically *correct in shape* (penumbra scales with distance — `STATUS:723-732`), **5.6x too soft** (see §4.1), and it only *multiplies* existing shading |
| **Indirect / GI** | SHaRC + NRC + path tracing | **◐** NRC trained from a depth-derived G-buffer, 2-bounce inline-RayQuery targets, predicted radiance composited on top of tonemapped colour | `nrc_gi.h:7-21`; `nrc_gi_hlsl.h:240-289` | **Architecturally wrong, not tuned wrong.** Its own code says so: `nrc_gi_hlsl.h:276` *"This is NOT a path tracer"*; `STATUS:831-839` |
| **Reflections** | path-traced specular | **✘** none | — | Not started |
| **Denoiser** | DLSS RR (3D-guided neural, guides generated internally) | **◐** FSR Ray Regeneration 1.2.1 in **dominant-light-visibility** mode; normals *synthesised from depth*, roughness **constant 0.7**, material type **constant 0**, albedo **constant grey**, **no radiance input** | `fsr_ray_regeneration.h:12-25`, `:65-76`; `.cpp:47-49`, `:705`, `:731-732` | Feeding a *visibility* contract, not a *radiance* contract. Structurally incapable of the job it will be asked to do in §3 |
| **Hand denoiser** | (NRD does this role) | **✔** cross-bilateral + temporal, guide-weighted | `rt_hand_denoise.h:8-62` | Genuinely good; honest about its limits (`:53-62`) |
| **Upscaler** | DLSS SR → FSR 4 (via OptiScaler) | **✔** FSR 4.1.2, real colour + real depth + **real camera MVs** + jitter | `STATUS:281-333` | At parity for upscaling. 119.4 fps at native 1440p (`STATUS:582-592`) |
| **Frame generation** | DLSS FG | **✔** FSR FG 4.0.2 with an interp gate | `AMD-FG-INTEGRATION.md`; `STATUS:753-793` | Parity, minus object MVs — ghosting is *solved by disengaging*, `STATUS:772-789` |
| **Materials** | full PBR: albedo/normal/roughness/metallic/emissive/SSS/height/thin-film, LabPBR ingestion | **✘** none. Block textures are sampled by the forward shader and never reach an RT path | `LabPBRConverter.java:22-110` shows what a material system looks like; we have zero of it | Large |
| **Motion vectors** | derived by the runtime from retained instance transforms | **◐** **camera-only**, synthesised in a compute shader; entities/particles/hand have zero MVs | `ngx_dlss_render.h:17`, `:187-191`; `STATUS:765-770` | Per-object MVs are a hard prerequisite for both RR and FG quality |
| **Sky** | module computes atmosphere → publishes as dome light | **◐** `SkyColor`/`SunsetColor` sit unused-ish in the uniform header; NRC uses a 2-term analytic gradient | `rt_sun_cone_shadow.hlsl:56-58`; `nrc_gi_hlsl.h:286-289` | Cheap to improve; see Phase 5 |
| **Sparse/compaction** | active-pixel compaction, ~10-30% traced | **✘** every pixel traced every frame | — | Performance only; matters at 1440p+ |
| **Own the frame** | yes — replaces the game's present entirely | **✘** hosted inside vanilla's pass, post-processes its output | `STATUS:137-158` (the FSR present-path saga is this exact constraint biting) | **Structural.** See §5 |

**Summary of the gap:** we have the *acceleration structure, one ray type, one denoiser, one
upscaler and one frame generator*, all wired correctly, and **no shading of any kind**. Remix is a
renderer that produces light; ours is a filter that removes light.

---

## 3. The missing middle, specified

### 3.1 The G-buffer

#### 3.1.1 What we need, and what each channel costs here

| Channel | Format | Where it comes from in *this* engine | Cost |
|---|---|---|---|
| **Normal** | RG octahedral, 16-bit | **Best:** patch the terrain fragment shader to write `worldNormal`. **Cheapest:** keep the existing depth-derived central-difference normal (`fsr_ray_regeneration.cpp:684-705`) — but it is wrong at silhouettes, under-samples, and cannot represent a normal different from the geometric one (i.e. no normal maps, ever) | Best: 3-5 d (SPIRV-Cross patch + MRT plumb); cheap: **already done** |
| **Albedo** | RGB, sqrt-encoded (§3.4) | **Two options.** (a) *Screen-space*: sample the block atlas by the terrain UV — requires the UV to survive to a full-screen pass, which vanilla does not provide, so it must be written as an MRT channel. (b) *RT-side*: sample the atlas inside the hit shader from barycentrics + vertex UV0 — requires the vertex buffer as an SRV in the RTPSO root signature (see §3.2). **(b) is the right answer** because it also gives per-hit materials for path tracing | 4-6 d |
| **Roughness / metallic** | B / (packed) | No source. Must be **authored or defaulted**: a per-block table (stone 0.85, metal 0.35, glass 0.05, water 0.02, leaves 0.7) keyed off the block state, uploaded as a small structured buffer indexed by a per-vertex material ID | 2-3 d for the table; 3-5 d to get a material ID into the vertex stream |
| **Per-object motion vectors** | RG16F | **Hard.** Requires per-draw identity across frames. Vanilla draws with no stable object ID; the honest path is to track `(mesh handle, transform)` per draw call, store last frame's model matrix in a GPU buffer indexed by a per-draw slot, and compute `prevClip - curClip` per vertex. This is exactly what Remix gets for free (`remix_c.h:690-697` has no prev transform — the *runtime* retains it) | 8-12 d, and it only helps *retained* draws. Terrain is static → zero MV, correct. Entities need entity identity, which the fork solves in `RemixEntitySubmitter` |
| **Material ID** | A8 or R8 | Per-vertex byte, or per-instance ID via `InstanceID()` | 1 d |

#### 3.1.2 How a G-buffer is actually built here — the two viable routes

**Route A — MRT on the existing terrain pass.** `dx12_device.cpp:3260-3265` already builds the PSO
from `desc.colorCount`/`colorTargets[i]`, so the **PSO layer supports N render targets today**. What
is missing is (i) the Java/renderpearl side declaring a second colour target on the terrain
pipelines, and (ii) the fragment shaders writing it. Since we already rewrite every shader
(SPIRV-Cross, with a custom `#include` resolver — `STATUS:42-50`), appending a second `SV_TARGET`
and a normal/albedo computation to the terrain PS is a *shader-text transform we already have the
machinery for*. This is the clean route, but it touches every terrain pipeline variant
(`solid/cutout/translucent_terrain_multidraw`) and the deferred/indirect variant is currently
disabled (`maxDrawIndirectDrawCount = 0`, `STATUS:384-400`).

**Route B — a thin screen-space material pass after the world.** Cheaper, worse: depth → position →
normal (already implemented), and albedo reconstructed from the *rendered colour* by dividing out an
estimated illuminant. **This is what NRC already does** (`nrc_gi_hlsl.h:852-870`,
`NrcAlbedoEstimate`) and it is why NRC's training target is polluted. Use Route B only as a
stop-gap for the denoiser, never for path tracing.

**Recommendation:** Route A, done once, for SOLID + CUTOUT only. That is 12 bytes/pixel at render
resolution (RGBA16F normal-rough, RGBA8 albedo-material) ≈ 8 MB at 1080p. Trivial.

---

### 3.2 Path tracing: extending the existing TLAS and raygen plumbing

We are closer than "path tracing ✘" suggests — `nrc_gi_hlsl.h` already contains a working
cosine-weighted, sun-NEE, sky-lit, 2-bounce estimator against the same TLAS. The work is turning
that kernel from a *quarter-res training sampler* into the *primary renderer*.

#### 3.2.1 Concrete D3D12 changes

| # | Change | Where | Detail |
|---|---|---|---|
| 1 | **Root signature**: add vertex/index SRVs, a material structured buffer, an atlas texture + sampler | `dx12_rt_scene.cpp:507-548` currently has exactly `b0` CBV, `t0` depth, `t1` TLAS, `u0` UAV | Add `t2` vertex SRV, `t3` index SRV, `t4` material `StructuredBuffer`, `t5` atlas `Texture2D`, `s0` sampler |
| 2 | **Payload / attributes**: 4 B → ≥ 48 B | `dx12_rt_scene.cpp:623-625` (`MaxPayloadSizeInBytes = sizeof(float)`, `MaxAttributeSizeInBytes = 8`) | Payload: `float3 radiance, float t, uint matId, float3 n`. Attributes stay 8 B (barycentrics) — the hit shader fetches the rest from the SRVs using `PrimitiveIndex()` |
| 3 | **Recursion depth stays 1**; bounce as an explicit loop in the raygen | `dx12_rt_scene.cpp:628` (`MaxTraceRecursionDepth = 1`) | Correct choice already. Looping in the raygen keeps the SBT at 1 raygen / 1 hit / 1 miss and makes the ray budget a compile-time constant — the same structure NRC uses (`nrc_gi_hlsl.h:276-393`) |
| 4 | **Instance → material map** | `dx12_rt_scene.cpp:1082-1092` sets `InstanceContributionToHitGroupIndex = 0`, `InstanceMask = 0xFF` | Add a GPU buffer indexed by `InstanceID()` → `{sectionKey, layer, materialBase}`. This is the one genuinely new data structure the path tracer needs |
| 5 | **Alpha-tested CUTOUT** | `dx12_rt_scene.cpp:946` sets `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` for *all* geometry, including leaves and grass | Leaves currently cast **solid quad** shadows. Remix alpha-tests them via `MaterialInfoOpaqueEXT::alphaTestType/alphaReferenceValue` (`remix_c.h:277-278`). Ours needs an any-hit shader + atlas SRV + a per-instance alpha ref. **This is a visible quality bug today**, not just a path-tracing prerequisite |
| 6 | **Raygen output layout** | `u0` is a single R16F visibility | Needs: HDR radiance RGB (RGBA16F), depth, albedo, normal, roughness → the G-buffer of §3.1 arrives *as a side effect* of the primary pass |
| 7 | **Scene bounds** | `rtActiveTlas()` / `rtSceneBounds()` already exist (`dx12_rt_scene.h:81-82`) and are already the right accessors | Reuse verbatim |

#### 3.2.2 The estimator itself

Start from what already exists in `nrc_gi_hlsl.h` and promote it:

```
per pixel:
  primary hit (1 ray)                    -> P, N, albedo, roughness, materialId
  for bounce in 0..B-1:                  # B = 2 initially
      if diffuse:
          d = CosineHemisphere(N, u)     # nrc_gi_hlsl.h:243
          L += throughput * sunNEE(P, N, d) + throughput * sky(d)
          hit = TraceRay(P, d)
          throughput *= albedo; P,N = hit
      if specular && roughness < t:
          d = reflect(V, N) + roughness lobobe
          ... (same structure)
  Russian roulette after bounce 2: keep with p = max(throughput)
```

- **Sun NEE**: the cone already exists (`rt_sun_cone_shadow.hlsl:238-287`) — reuse its exact
  sample rotation and `angularRadius`, so shadows and NEE agree by construction.
- **Sky model**: `ShaderPackUniforms` already carries `Sky`, `SkyColor`, `SunsetColor`
  (`rt_sun_cone_shadow.hlsl:56-58`) and NRC already evaluates a 2-term analytic gradient
  (`nrc_gi_hlsl.h:286-289`). A Hillaire-style single-scattering fit is ~80 lines and reads these
  uniforms — **no new binding required**, which makes this the cheapest high-impact visual item
  in the whole plan.
- **Ray budget**: 1 primary + 2 diffuse + 1 specular + 1 NEE ≈ **5 rays/px**. At 1080p that is
  10 M rays/frame. Remix runs this same order of magnitude and then compacts to 10-30% of pixels
  (`amd-patch/README.md:126-129`); we would need equivalent compaction to hold 60 fps. Budget
  it in from day one as a config (`pt_bounces`, `pt_spp`), not bolted on later.
- **Where the denoised result lands**: replace the *direct+indirect* terms *before* tonemapping —
  which means the composite has to move, and that means the world pass must stop writing
  tonemapped colour to the final target. **This is the load-bearing architectural change**
  (see §5).

---

### 3.3 Materials without a material authoring system

Minecraft gives us three usable signals and no more:

| Signal | Availability | Use |
|---|---|---|
| **Albedo texture per block** (+ biome tint, + vertex colour) | The block atlas already exists and is already bound to the forward pass | `albedoTexture` for the hit shader; tint multiplies |
| **Emissivity** | Derivable from block state: lava, glowstone, sea lantern, campfire, torches, froglight… The fork's `BuiltinEmission.java` and `packaging/rtx.conf` light rules are a ready-made table | Emissive term + a light list for NEE |
| **Roughness/metallic/opacity** | **Nothing.** Vanilla has none. Derived from a *hardcoded per-block-class table* | Enough. Stone/concrete 0.85, wood 0.6, metal blocks 0.25/metal=1, glass 0.03, water 0.02, leaves 0.75, wool 0.9 |

Second-tier (worth doing, low effort): **read LabPBR `_s`/`_n`/`_sss` textures where a resource pack
supplies them.** The fork's `LabPBRConverter.java:22-110` is a complete, permissively licensed
reference for the channel semantics (smoothness→roughness `:(32-35)`, F0→metallic `:37`,
AO multiply `:66-76`, height `:79-81`, SSS `:106-110`). We do not need the atlas-baking part; we
need the same four conversions applied when we build our atlas SRV. **~3 days**, and it makes any
PBR pack light up.

What we will **not** have, and should say so: parallax/displacement, thin-film, subsurface
scattering, decal ordering, sprite-sheet animation in the hit shader, and USD asset replacement.
Remix has all of these (`remix_c.h:257-339`).

---

### 3.4 Denoising: AMD's contract vs what we feed it

This is the most precise gap in the whole document, because AMD documents the contract and we can
diff against it line by line.

#### 3.4.1 What FSR Ray Regeneration 1.2.1 actually requires

From `ffx_denoiser.h:167-320` (byte-identical between our vendored copy and `tools/fsr-sdk-2.4`;
verified by SHA-256 `64DEDDD5…48F3CA5`):

| Field | Required content | Our current feed |
|---|---|---|
| `linearDepth` | R = **signed linear depth** | ✅ real, from a depth copy (`fsr_ray_regeneration.cpp:676-682`) |
| `motionVectors` | RG = `PreviousUV - CurrentUV` **and B = `PreviousLinearDepth - CurrentLinearDepth`** | ✅ RG real (camera-only); ✅ B computed (`:709`). **But camera-only**, so every moving object is wrong |
| `normals` | RG = **octahedral normal**, B = **linear roughness**, A = **material type** | ⚠ RG *synthesised from depth* (`:684-705`); ⚠ B **constant 0.7** (`:47-49`); ⚠ A **constant 0** |
| `specularAlbedo`, `diffuseAlbedo` | RGB, **sqrt-encoded** unless `NON_ENCODED_ALBEDO` | ⚠ **constant grey** 0.25 / 0.04 (`:731-732`), and **written raw, not sqrt-encoded** |
| `motionVectorScale`, `jitterOffsets`, `cameraPositionDelta`, `view`, `projection`, `linearDepthBounds` | all required | ✅ supplied |
| **Signal** | one of 7 flags (`ffx_denoiser.h:597-611`): AO, DIRECT_DIFFUSE, DIRECT_SPECULAR, DOMINANT_LIGHT_VISIBILITY, INDIRECT_DIFFUSE, INDIRECT_SPECULAR, SPECULAR_OCCLUSION | ⚠ **DOMINANT_LIGHT_VISIBILITY only**, fed `visibility × 65504` (`:727`) — a *shadow-mask* encoding |

> **Note on the brief's premise.** The task framing describes this stage as "specular-occlusion
> mode". The code has since moved: `SpecularOcclusion` is still enum value 0
> (`fsr_ray_regeneration.h:46-51`) but is explicitly *not* the default any more, because it
> "was measured to be a pure passthrough for a deterministic binary mask"
> (`fsr_ray_regeneration.h:47-49`). The live default is **DominantLight**
> (`fsr_ray_regeneration.h:65`). Both are visibility contracts; the analysis below holds for
> either, and the conclusion — feed it radiance, not occlusion — is the same.

#### 3.4.2 The three real problems with the current feed

1. **Wrong signal class.** DV is a *visibility* denoiser. Everything the denoiser is good at —
   reconstructing a radiance field from 1 spp of noisy GI, preserving detail through specular
   highlights — is unavailable. We are using a path-tracing denoiser as a shadow-blur.
2. **Synthesised guides defeat the point.** Depth-derived normals are correct on flat faces and
   wrong on every edge, every leaf, every thin geometry — which is exactly where the fork's AMD
   report observed *"coloured smear on thin geometry (grass, leaves)"* (`remix-report.md:102`) for
   the same structural reason. Constant roughness (0.7) tells the denoiser to blur uniformly;
   constant albedo tells it every surface reflects the same amount.
3. **Penumbra is double-counted and mis-scaled** — see §4.1; this is the single sharpest,
   cheapest finding in this document.

#### 3.4.3 What changes once a real G-buffer exists

| Input | Today | With G-buffer |
|---|---|---|
| `normals` RG | depth-derived, per-frame | **real**, from the terrain PS or the RT primary hit |
| `normals` B | 0.7 constant | per-pixel roughness from the material table |
| `normals` A | 0 constant | material type from a small enum (0 default, 1 skin, 2 hair, 3 foliage…) |
| `diffuseAlbedo` | 0.25 grey | atlas albedo × vertex tint, sqrt-encoded |
| `specularAlbedo` | 0.04 grey | derived from metallic/roughness (F0) |
| Signal | DV visibility | **DIRECT_DIFFUSE + DIRECT_SPECULAR + AMBIENT_OCCLUSION** (a radiance contract), then **INDIRECT_DIFFUSE/SPECULAR** once §3.2 lands |
| Input texture | R16F mask | **RGBA16F HDR radiance**, linear, pre-tonemap |

The last row is the one that changes the product: FSR RR is *designed* to denoise HDR radiance at
low spp and output a clean image. Fed a pre-tonemapped 8-bit colour and a shadow mask, it is being
used entirely outside its contract.

---

## 4. Phased plan

Effort = focused engineer-days for one experienced graphics engineer, with this codebase.

### 4.1 The cheapest experiment that would most improve the image **today**

**Finding (config-level, evidence-backed).** The sun cone and the denoiser disagree by 5.6x on the
sun's angular size:

- Raygen integrates a cone of half-angle **1.5°** — `rt_sun_cone_shadow.hlsl:38-40`,
  shipped as `rtSunAngle = 1.5f` (`Dx12Config.java:310`).
- The denoiser is told the sun's angular radius is **0.00465 rad = 0.267°** —
  `fsr_ray_regeneration.h:66`, which is the *physically correct* solar radius.
- The DV contract says `angularRadius` **controls penumbra width** (`fsr_ray_regeneration.h:53-56`,
  quoting `ffx_denoiser.h:414-435`).

So the ray-traced mask already carries a penumbra **5.6x wider than the real sun**, and the
denoiser is simultaneously asked to *generate* a correctly-sized one from it. Both cannot be right.
Separately, with `rt_denoise_penumbra = 0` shipped (`Dx12Config.java:164`) the stochastic rotated
disk tap is disabled, so at **2 spp** the penumbra quantises to `{0, 0.5, 1}` — three levels — and
*no* edge-preserving denoiser can remove quantisation (it removes noise). The module's own comment
says this (`fsr_ray_regeneration.cpp:711-717`).

**The discriminating experiment** (~30 minutes, two relaunches, uses the existing harness
`rt-sun-cone-penumbra-test.py` plus crops):

| Run | `rt_sun_angle` | `rt_samples` | `rt_denoise` | `rt_denoise_penumbra` | What it isolates |
|---|---|---|---|---|---|
| A (baseline) | 1.5 | 2 | 1 | 0 | today |
| B | **0.27** | 2 | 0 | 0 | true sun, raw mask — *banding* is visible |
| C | **0.27** | **8** | 0 | 0 | true sun, 9-level quantisation |
| D | 0.27 | 2 | 1 | **2.5** | true sun, stochastic penumbra, denoiser on |

Read the result as: **B vs C** isolates *spp*; **C vs D** isolates *denoiser utility*; **A vs D**
isolates the *scale error*.

**My prediction, from the code:** A→D is the visible win, and the limiter today is **quantisation +
a 5.6x-too-wide cone**, *not* the missing G-buffer. The G-buffer's absence hurts *edge preservation
across materials* and blocks the radiance contract — a different defect from "my shadow edges are
mushy". Stating this plainly matters, because the instinct is to blame the G-buffer for everything
and spend two weeks before touching a knob that costs nothing.

**Second cheapest, larger payoff:** entities, mobs, dropped items and held items cast **no shadows
at all** because the TLAS only receives chunk geometry (`STATUS:928-930`). Adding entity renderers
to the TLAS is ~6-9 days and is a *bigger* perceptual change than any denoiser tuning, because
Minecraft without mob shadows reads as "flat" instantly.

---

### 4.2 Phase plan

| Phase | Work | Effort | Buy visually | Risk | Independent verification |
|---|---|---|---|---|---|
| **P0** | Reconcile sun cone ↔ `angularRadius`; pick spp; A/B per §4.1 | **0.5 d** | Correctly-sized, un-banded shadow edges | None — config + one rebuild (spp is a compile-time macro, `dx12_rt_scene.h:57-58`) | `rt-sun-cone-penumbra-test.py` must still show penumbra ∝ occluder distance, now at 0.27° (expect ~6x narrower) |
| **P1** | G-buffer via MRT: normal, albedo×tint, roughness, material type at render res | **6-8 d** | Denoiser gains real guides; unblocks everything below | Shader-text patching of every terrain variant; the indirect path is disabled (`STATUS:384-400`) so only the per-draw path needs patching | New debug view dump of the 4 channels; compare a known block face against the atlas texel |
| **P2** | Feed FSR RR the **full** contract: real albedo (sqrt-encoded), real roughness, material type, and switch the signal to DIRECT_DIFFUSE (+ AO) | **4-6 d** | Sharper shadows, less bleed across materials, less smear on foliage | The provider may not accept a 4-signal context on this driver; must fall back cleanly (the module's failure policy is already correct — `fsr_ray_regeneration.h:26-31`) | Same A/B as P0 but on foliage/grass edges; expect the smear reported at `remix-report.md:102` to reduce |
| **P3** | Alpha-tested CUTOUT geometry (any-hit + atlas SRV + alpha ref) and entity/particle/held-item TLAS coverage | **6-9 d** | Leaf and grass shadows stop being solid quads; mobs cast shadows | Any-hit shaders are slow without reordering; entity capture on the render thread (`AGENTS.md` invariant) | Shadow A/B on a leaf canopy and a mob; shadow must have the leaf's silhouette |
| **P4** | Per-object motion vectors: per-draw slot → prev model matrix → `prevClip - curClip` | **8-12 d** | FG stops ghosting on entities; RR stops smearing moving geometry | Needs stable draw identity; vanilla's per-draw path is the only one enabled, which helps | MV debug view on a walking mob must be non-zero; `fg_interp_gate_px` can be lowered without ghosting |
| **P5** | **Path tracer v1**: promote the NRC kernel to the primary pass — 1 primary, 2 diffuse bounces, sun disc NEE, analytic sky, RR after bounce 2 | **15-25 d** | Real GI: bounce light, colour bleeding, sky-lit interiors, contact darkening | The composite must move pre-tonemap → the world pass must stop writing final colour. **This is the architectural cliff** | Debug views: 1-bounce vs albedo-only must differ only by bounce light; a white room must show colour bleeding; energy check — mean radiance with 1/2/3 bounces must converge monotonically |
| **P6** | Material table + optional LabPBR ingestion (roughness/metallic/emissive/AO/height-free) | **8-12 d** | Metal blocks reflect, glass refracts, lava/glowstone emit, water ripples | Per-block table is hand-authored judgment; pack support needs its own atlas path | Same pack under vanilla-vs-ours; a PBR pack's `_s` roughness must visibly change specular tightness |
| **P7** | Restructure Radiance Caching **into** the chain: predict *indirect* radiance from the G-buffer and apply it **in place of** the ambient term, pre-tonemap | **5-8 d** | Possibly the first time NRC improves the image (today it provably doesn't — `STATUS:803-843`) | AMD's NRC is a black box with weak community evidence; it may simply be too weak. Keep `rt_nrc=0` default until it measurably wins | The existing held-out relL1 harness plus a *same-frame* A/B with the GI term applied pre-tonemap; clipped-pixel delta must be ≤ 0 |
| **P8** | Performance: active-pixel compaction, ray budget scaling, quality presets | **10-15 d** | Holds 60+ fps at 1440p (today we are vsync-capped at 119 with almost no RT work — `STATUS:582-592`) | Sparse/compaction is where Remix gets 2.5x (`amd-patch/README.md:126-129`); without it P5 cannot ship | Frame-time breakdown with compaction off/on; must not change the image beyond noise level |

**Totals:** P0-P7 ≈ **53-73 engineer-days**; with P8 ≈ **63-88 d** ≈ **3-4.5 months** for one
engineer. The dominant term is P5, and it is the one with an architectural cliff in it.

**Ordering rationale:** every phase is independently shippable and independently falsifiable. P0
costs half a day and is measurable today. P1/P2 do not require the path tracer but make the existing
shadow denoiser materially better — that is the "close the visual quality gap without the path
tracer" path. P5 is the point of no return for the frame architecture, which is why it comes after
the cheap wins have been banked.

---

## 5. Verdict: achievable, partially achievable, or a different project?

### 5.1 The blunt version

**"Copy Remix for DX12 + AMD" is a different project, not a port.** Three independent reasons, each
sufficient:

1. **The copyable layer contains no rendering.** The API is a *scene submission* interface
   (`remix_c.h:1108-1157`). Behind it: a 309 MB binary built on DXVK/Vulkan, plus ~476 MiB of
   NVIDIA-only closed DLLs that *are* the perceived quality (§1.2). Reading dxvk-remix's source
   would teach us the architecture — and it is public, MIT/zlib per `THIRD_PARTY_NOTICES.md:62-65`
   — but it would not be *portable*: it is a Vulkan renderer with a Vulkan ray-tracing pipeline, and
   porting it to D3D12 is a rewrite of the renderer, not a copy of it. **[NOT VERIFIED LOCALLY]**
   because no dxvk-remix checkout exists in this workspace — I am inferring only from the API
   header, the notice file, and the AMD patch's observations.
2. **The AMD replacement is strictly weaker at exactly the stage that carries the quality.** Remix's
   image at 1-2 spp is held together by DLSS Ray Reconstruction (a trained 3D-guided model) plus
   SHaRC and NVIDIA's NRC. Our replacements are FSR Ray Regeneration (a different, lighter model),
   AMD Radiance Caching (which we measured as converging but *not improving the image* —
   `STATUS:803-843`), and nothing at all for SHaRC. Even a perfect D3D12 port of Remix's renderer
   would land visibly below Remix on NVIDIA, because the denoiser is doing more of the work than the
   tracer is.
3. **Our architecture is the inverse of Remix's, and the difference is not incremental.** Remix
   *owns the frame*: the game submits a scene, Remix renders and presents it. We are **hosted inside
   vanilla's forward pass** and post-process its output — the model is `color *= 1 - shadow`
   (`Dx12RtShadowDriver.java:152-164`). You cannot grow a post-process into a renderer by adding
   stages; at some point you must delete the forward world pass and take over presentation. That is
   the single largest piece of work in §4 (P5 + the composite move), and it is a rewrite of the
   renderer's frame structure — the same job Remix did to DXVK.

### 5.2 What *is* achievable, and what it looks like

Everything up to and including **P4** is a genuine, low-risk improvement to the current image, and
none of it requires taking over the frame:

- shadow edges of the right physical width, un-banded, denoised by a denoiser that finally receives
  real guides (P0-P2);
- foliage that alpha-tests instead of casting solid quads, and mobs that cast shadows at all (P3);
- frame generation that stops ghosting entities because they finally have motion vectors (P4).

That is a well-spent ~4-5 weeks and it is the right thing to do **regardless** of whether P5 ever
happens. It also happens to be the exact prerequisite set for P5 — so it is not a detour.

**Realistic ceiling if everything in §4 ships:** a 1-2 spp path tracer at 1080p internal with FSR 4
to 1440p/4K, 2 diffuse bounces + 1 specular, sun disc NEE, analytic sky, per-block materials with
optional LabPBR, denoised by FSR RR in its proper radiance contract, plus RC if it ever measures
well. **That is Remix's *lighting structure* at roughly Remix's Medium tier, with a noisier,
softer image than Remix on NVIDIA.** Frame generation and upscaling would be at parity (they already
are).

### 5.3 What we can never match — stated plainly

Even after all of §4, these are unreachable, and they are not "polish":

1. **DLSS Ray Reconstruction's detail retention at 1 spp.** This is the gap the eye notices first.
   NVIDIA's 3D-guided model reconstructs near-clean geometry, text, and thin structures from a
   handful of samples; FSR RR is a lighter model and will be visibly softer at equal spp. No amount
   of our engineering closes this — it is a model-quality difference.
2. **SHaRC-scale dynamic GI.** NVIDIA's spatial-hash radiance cache is compiled *into* the runtime
   (`THIRD_PARTY_NOTICES.md:33`, `:104-107`). AMD has no equivalent we can consume, and our
   measurement of AMD's RC is that it does not improve the image (`STATUS:843`). Dynamic GI in a
   changing Minecraft world is therefore the hardest thing on this list.
3. **Per-object motion vectors for arbitrary drawn geometry.** P4 gets us *retained* draws. Vanilla
   draws particles, the held hand, and arbitrary entity models with no stable identity — Remix gets
   these because it owns the draw and retains the instance (`remix_c.h:690-697`). We will keep
   synthesising zeros for a subset, forever. (Our own code already says so:
   `rt_hand_denoise.h:53-62`.)
4. **Materials as authored assets.** No parallax, no displacement, no thin-film, no subsurface, no
   USD replacement, no decal ordering. A per-block table is a *good* approximation and it is not a
   material system.
5. **Remix's decal/ordering/anti-culling special cases.** 27 `InstanceCategoryBit` flags
   (`remix_c.h:583-612`) exist because a generic path tracer looks wrong on a game that draws
   coplanar decals, skies and view models. We will rediscover a handful of these the hard way.
6. **The sparse-rendering performance envelope.** Remix traces 10-30% of pixels
   (`amd-patch/README.md:126-129`). We have no compaction, and Minecraft's per-draw terrain path
   (indirect disabled, `STATUS:384-400`) is already CPU-heavy — so our path tracer will be
   *harder* to make fast than Remix's, not easier.

---

## Appendix A — evidence index

### Our renderer

| File | Lines | Establishes |
|---|---|---|
| `dx12native/native/src/dx12_rt_scene.h` | 1-12, 54-60, 67-69, 81-82 | per-section BLAS + TLAS, stride-40 vertex, sun-cone params are compile-time, `rtActiveTlas` |
| `dx12native/native/src/dx12_rt_scene.cpp` | 507-554 | root signature = b0 + t0 depth + t1 TLAS + u0 UAV only |
| | 600-651 | RTPSO: payload 4 B, attrib 8 B, recursion 1, 1 hit group |
| | 944-946 | geometry flag `OPAQUE` for all layers (incl. CUTOUT) |
| | 1082-1092 | instance desc: contribution index 0, mask 0xFF, translation only |
| `dx12native/native/shaders/rt_sun_cone_shadow.hlsl` | 34-40 | `RT_SUN_CONE_SAMPLES 2`, `RT_SUN_ANGLE_DEG 1.5` |
| | 88-107, 151-291 | depth→world reconstruction, central-difference normal, cone trace, fractional visibility |
| `dx12native/native/src/fsr_ray_regeneration.h` | 12-25 | **guide provenance table**: albedo ABSENT, normals/roughness/material SYNTH |
| | 53-56, 65-76 | DV mode, `angularRadius 0.00465`, constant albedo 0.25/0.04, penumbra 2.5 |
| `dx12native/native/src/fsr_ray_regeneration.cpp` | 47-49 | `kSynthRoughness = 0.7`, material type 0 |
| | 684-705 | octahedral normals synthesised from depth |
| | 709 | MV = `prevLinZ - linZ` in Z |
| | 711-727 | stochastic penumbra tap; `visibility × 65504` |
| | 731-732 | constant albedo |
| `dx12native/native/src/ngx_dlss_render.h` | 17, 187-191 | camera-only MVs, depth-only capture |
| `dx12native/native/src/nrc_gi.h` | 7-21, 43-44 | 2-bounce inline-RayQuery stages; constant albedo/roughness |
| `dx12native/native/src/nrc_gi_hlsl.h` | 240-289, 335-393 | cosine hemisphere, sun NEE, analytic sky, *"This is NOT a path tracer"* |
| `dx12native/native/src/rt_hand_denoise.h` | 8-16, 53-62 | canonical FSR chain; honest limits |
| `dx12native/native/src/dx12_device.cpp` | 3260-3265 | PSO supports N render targets |
| `dx12port-loom/.../Dx12RtScene.java` | 78-87, 113-119 | SOLID/CUTOUT only; real vertex stride; quad indices synthesised |
| `dx12port-loom/.../Dx12RtShadowDriver.java` | 152-164 | composite is `color *= 1 - occlusion` |
| `dx12port-loom/.../Dx12Config.java` | 310, 316, 164, 187, 208 | defaults: sun angle 1.5, samples 2, penumbra 0, hand denoise 0, NRC 0 |
| `STATUS-26.3-d3d12.md` | 703-745, 803-843, 753-770, 928-930, 582-592, 384-400 | sun-cone shader + penumbra test; NRC verdict; FG ghosting; missing entities; fps; indirect bypass |
| `remix-amd-26.3-report.md` | 96-102, 104-125 | guides unusable on AMD; scanline artifact inside interop |

### Remix

| File | Lines | Establishes |
|---|---|---|
| `remixfeas/fork-26.3/.../packman/remix-sdk.packman.xml` | 1-8 | runtime is a versioned **binary package** |
| `.../THIRD_PARTY_NOTICES.md` | 24-37, 62-65, 104-107, 112-117, 110-125 | DXVK/MIT/zlib licenses; DLSS+RR+FG, NRD, NRC, SHaRC, Reflex, RTX IO, Aftermath, CUDA/NVRTC; open-source code inside the payload |
| `.../remix-runtime/win64/` | — | `d3d9.dll` 309,009,920 B; `nvngx_dlssnr` 266,424,944; `nvrtc64_130_0` 101,385,328; `nvngx_dlss` 58,956,912; `nvngx_dlssd` 48,343,664; `NRD` 18,102,784; `NRC_Vulkan` 5,782,128; `libxess` 77,788,528 |
| `.../rtxremix-java/native/include/remix_c.h` | 71-73 | API 0.16.0 |
| | 216-339 | Transform; StartupInfo (hwnd, interopImage); material model incl. `alphaTestType` |
| | 583-612 | 27 instance category bits |
| | 690-697 | `InstanceInfo` — transform only, **no previous transform** |
| | 960-995 | SubmitInfo / PresentInfo |
| | 1035-1041 | CopyRenderingOutput: colour, depth, normals, picking, GUI — **no albedo/MV** |
| | 1052-1095 | GL↔VK interop flow |
| | 1108-1157 | the entire `remixapi_Interface` |
| `.../src/main/java/.../QualityPreset.java` | 26-49 | `rtx.graphicsPreset` = LOW/MEDIUM/HIGH/ULTRA, the only RT quality knob |
| `.../RemixRenderer.java` | 318-342 | Startup with `interopImage(true)`, `dxvkGetInteropInfo`, GlInterop |
| `.../texture/LabPBRConverter.java` | 22-110 | LabPBR → roughness/metallic/AO/height/SSS conversions |
| `.../light/LightManager.java` | 1162 | SHaRC history reset |
| `.../AGENTS.md` | "Architecture" | scene-capture model, sky-as-dome-light, retained instances, lens-after-composite |
| `remixfeas/amd-patch/.../README.md` | 17-18 | RDNA4: 59 fps @ 4K FSR-perf, ~9.5 ms path-tracing core |
| | 78-85 | **GBuffer / IntegrateDirect / IntegrateIndirect** pass keys |
| | 117-124 | `m_dlssSupported` NVX gate |
| | 126-129 | sparse rendering + Wave32, 2.5x |
| `tools/fsr-sdk-2.4/include/ffx_denoiser.h` | 167-320 | the full denoiser dispatch contract |
| | 597-611 | the 7 signal flags |

## Appendix B — what I could not verify

1. **dxvk-remix renderer source.** Not present in this workspace. All statements about Remix's
   internals come from the MIT header, the Apache-2.0 mod's call sites, the AMD patch's
   observations, and `THIRD_PARTY_NOTICES.md`. Pass decomposition is taken from the AMD patch's
   conf keys, not from source.
2. **Whether AMD's Ray Regeneration accepts a 4-signal context on this driver.** Our code creates a
   single-signal context (`fsr_ray_regeneration.cpp:433`). The SDK documents the multi-signal
   contract; the provider's actual acceptance on Adrenalin 26.11.2 is untested.
3. **Actual performance of the P5 path tracer.** No measurement was possible; all figures are ray
   counts and reasoning by analogy to Remix's published compaction numbers.
4. **Whether NRC improves the image when fed the correct G-buffer.** This document argues it should
   (§4 P7) on the grounds that its failure mode today is architectural, not model quality — but
   that is a hypothesis, and `STATUS:827-843` is the evidence that the current integration does not
   work.
5. **Nothing was launched, run, or modified.** The only file written is this document.
