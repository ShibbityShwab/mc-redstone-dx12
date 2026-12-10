
# RTGI RADIANCE PASS - implementation spec (for the next session; nothing here is code yet)

Goal: replace the sun-cone visibility MASK path with a linear RADIANCE path for ALL lights, toggleable via
`rt_lighting` (0 = legacy mask default, 1 = radiance mode; the key + Java push + JNI latch already exist and
log `[dx12-lighting] mode=N`).

## Data (all in native/src/rt_scene or a new native/src/rt_lighting.{h,cpp})

1. Light list (already exists for the GI path): `native/src/rtx_lights.h`
   `gRtxLightData[256*8]` = pos xyz, rgb, intensity 0..1, range; `gRtxLightCount`; `gRtxLightsNativeEnabled`.
   Add a CPU-side light list for the shadow pass: sun (distant, cone angle from rt_sun_angle) + sky dome
   (ambient constant) + the N nearest block lights (the same 8 the NRC cbuffer already receives).
2. New render target: `radianceTex` RGBA16F at render resolution (same size as the shadow mask texture),
   cleared to 0, bound as a UAV on the RTPSO's existing u0... this requires changing the RT shadow shader's
   output layout, so prefer a NEW RTPSO entry point rather than editing the shipped mask shader:
   - new HLSL file `native/shaders/rt_lighting.hlsl`, compiled at runtime by DXC with the same defines
     (RT_SUN_CONE_SAMPLES / RT_SUN_ANGLE_DEG) plus a new `RT_LIGHT_COUNT` define for the block-light loop;
   - ray-generation shader `RadianceRayGen`: reconstruct P/N exactly like rt_sun_cone_shadow.hlsl
     (same reversed-Z/sky rules: sky -> output sky radiance, geometry -> N from central differences);
     accumulate:
       radiance = SunColor * NdotL * coneVisibility               (existing cone sampling loop)
                + SkyDomeColor * (0.5 + 0.5*N.y)                  (cheap dome ambient, no rays)
                + sum over N block lights: LightColor*intensity*NdotL*(saturate(1-d^2/r^2)^2/(1+d^2))
                  with one TLAS shadow ray per light (reuse `LocalLights` from nrc_gi.hlsl)
     write linear radiance to `radianceTex` (no gamma, no albedo - albedo is applied by the composite).
   - ABI: same RTPSO global root signature as the mask shader (b0 uniforms, t0 depth, t1 TLAS, u0 output);
     reuse `dx12_rt_scene.cpp`'s pipeline object pattern, adding a second PSO + shader table entry.
3. Uniforms to add: SunColor (already), SkyDomeColor (constant, e.g. 0.35,0.45,0.6 * skyStrength),
   block-light array (8 x float4 posRange + 8 x float4 colorInt) - either extend the existing cbuffer or
   bind a small SRV; extending the cbuffer is simplest (same pattern as NrcGpuParams, keep 16-byte align).

## Denoise (FSR Ray Regeneration radiance mode)

`fsr_ray_regeneration.cpp` already has a radiance signal mode (prepare writes radiance, denoiser filters it,
resolve inverts). For the radiance pass we do NOT want the visibility inversion: denoise `radianceTex`
directly and keep the radiance output for the composite. Plan:
* add a `radiance` variant of prepare: input = radianceTex (RGBA16F), guides = depth/motion as today;
* signal type FFX_DENOISER_SIGNAL_RADIANCE (or the closest contract), output stays radiance;
* when `rt_denoise=1 && rt_lighting=1`, skip the visibility resolve and expose denoised radiance.

## Composite (linear)

The Java composite currently multiplies scene colour by the mask. For radiance mode:
* expose `radianceTex` to the Java composite pass as a texture uniform (the same way the mask is exposed);
* new composite branch: `out = sceneDisplayColor - oldDirectEstimate + denoisedRadiance` is NOT valid in
  display space, so the composite must be done in linear: convert scene colour to linear (undo the gamma
  used by the game's shaders), subtract the old masked direct contribution (or simply replace the direct
  term by using the radiance as the direct light), add denoised radiance, convert back.
  Simpler and safer first version: `linearOut = linearScene / max(sunMask, eps) * ...` is fragile; instead
  add a new shader pack path `rt_lighting=radiance` that computes `out = albedo * (denoisedRadiance +
  ambientIrr)` rather than modulating the scene - this needs the albedo guide (already estimated by
  NrcGiModulate / RR prepare), so reuse it.
* Keep the legacy mask composite as the default and behind `rt_lighting=0`.

## Acceptance criteria (must all hold before flipping the default)

1. Mechanism: dll-diag lines `[dx12-lighting] mode=1`, `[rt-lighting] radiance pass N lights, sunAngle=..`,
   `[rt-lighting] denoise signal=radiance`, and the existing mask stats line still present for the fallback.
2. Effect: night/dusk pose A/B/A (rt_lighting 0 vs 1) with its own noise floor; screenshots showing local
   light pools + no camera-locked streaks; image mean within a few % of the legacy path at noon.
3. No regression: gate PASS after baseline re-record (median-of-3 script), dx12-fg stats unchanged
   (uplift 2.00x, prepareFail=0, copies==hudDraws==presents fails=0), masks/images within 10%.
4. Rollback: `rt_lighting=0` restores the exact legacy path (shipped default), no profile changes needed.

## Order of work (each step committable)

1. rt_lighting.hlsl + PSO + uniform lighting data, still writing to the mask slot (visual no-op, verify
   shader compiles + radiance values via a debug readback: add a 5-pixel band readback like rtMaskStats).
2. radianceTex + denoise wiring + linear composite behind `rt_lighting=1`; verify night A/B and fps.
3. Feed the same light list to NRC indirect (replace the current cbuffer fill with the shared list) so
   direct and indirect agree; re-measure.
4. Only then consider enabling anything by default (owner decision; keep 0 until the streaks are gone).
# Horizon (Rust MC client) as a design reference for our RTGI radiance pass

Researched the Horizon project (horizon-rust/horizon, Minecraft: Java Edition 26.3 rewritten in Rust; Windows
graphics via wgpu Vulkan/DirectX 12; its own `.hshader` shader-pack API with real ray tracing) as an
architectural reference. Useful take-aways for our radiance pass, mapped to our files:

1. Ray-query scene layers: Horizon keeps solid terrain (`RAY_SOLID`) and translucent terrain (`RAY_TRANSLUCENT`)
   separate, plus an optional entity layer (`RAY_ENTITY`), and lets a pack choose layers per ray. For us the
   analogue is the existing chunk TLAS (all opaque today), plus a future translucent/water layer for
   reflections. Do not build one-layer-only assumptions into the radiance API: pass a layer mask through
   `rt_lighting` from the start.
2. Light-source candidate grid: Horizon rebuilds a light list on a CPU worker (up to 1024 nearest emitting
   blocks, grid of 8-block cells 128 blocks across, each cell listing <=24 strongest sources), so a shader
   aims shadow rays at the few sources its cell lists instead of every light. Our `rtx_lights` list is
   currently 256 nearest lights (camera-sorted) with an 8-light cap into the NRC cbuffer; for the radiance
   pass put the same grid idea CPU-side (cell -> indices) and let the shader gather per cell, raising the
   usable light count without raising per-pixel ray cost.
3. PBR access at RT hit: Horizon gives traced hits LabPBR normal/specular maps + tint/shade/ao/emission, so
   reflections are shaded correctly. Our analogue is the G-buffer guide (estimated albedo/roughness) - the
   radiance pass should read the same guides NrcGiModulate/RR already build, and only later add
   texture-based material sampling (Remix phase 2).
4. Division of labour: Horizon's engine provides rays and the scene; the shader pack supplies the look AND its
   own denoising ("Horizon adds no shadows, bounce light or denoising of its own"). That validates our split:
   the renderer owns the radiance buffer + FSR RR denoise + composite; only the look/thresholds stay tunable.
5. Cost budget evidence: Horizon's RT scene = terrain within 8 chunks only, ~450 MB extra VRAM (vertex store +
   AS; ~190 MB AS on DX12). Ours can keep the whole loaded chunk TLAS (already built for sun shadows), so our
   radiance pass should reuse the existing TLAS and only add a radiance texture + light grid.
6. Windows/DX12 practical notes: on DirectX 12 Horizon must compile with DXC for ray queries (FXC has none);
   a discrete GPU started without ray queries needs a restart or `WGPU_DX12_COMPILER=dxc`. For us: our RT
   pipeline is already DXR-native, no equivalent gate needed - but do keep a `rt_lighting=0` fallback path.

Consequence for our plan: implement the radiance pass with (a) a layer mask parameter, (b) a CPU light grid
rather than a flat list, (c) reuse of the existing TLAS and G-buffer guides, (d) renderer-owned denoise and
composite. No Horizon code or assets are copied (LGPL/Mojang assets aside, it is a different codebase); this is
design reference only.

## RTGI step: Horizon-style light candidate grid (2026-12-10, round 65)

Added a camera-centred light-source candidate grid to `native/src/rtx_lights.h`, following the Horizon design
reference folded into the RTGI spec: 16x16x16 cells of 8 blocks (128 blocks across), each cell listing up to
24 block lights that reach it (assign a light to every cell its range overlaps). `rtxLightsBuildGrid(camX,
camY, camZ)` rebuilds the tables on the CPU when the light list changes; the radiance pass can then gather a
few candidate lights per cell instead of testing every light per pixel. Header-only, no behaviour change
until a consumer calls it (native build passes).

## Light grid wired into the NRC fill (2026-12-10, round 67)

`nrc_gi.cpp` now calls `rtxLightsBuildGrid(cameraPos)` each frame while `rtx_lights=1` is enabled, so the
Horizon-style candidate grid is rebuilt from the live light list (cameras step, lights appear/disappear) and
ready for consumers. Native build passes (DLL rebuilt). Behaviour unchanged while `rtx_lights=0` (shipped
default); deploy/probe/gate queued for the next round.

## rt_lighting.hlsl compiles with DXC (2026-12-10, round 73)

First offline DXC compile check of the radiance-pass draft (`native/shaders/rt_lighting.hlsl`):
`dxc -T lib_6_3 -HV 2018 -O3 -DRT_SUN_CONE_SAMPLES=2 -DRT_SUN_ANGLE_DEG=1.5` -> **exit 0, 11,564-byte
DXIL**. One real bug found and fixed: `WorldFromDepth` built a `float2` from `(px + 0.5)` where `px` is
`int2` (so the expression was already float2 -> "too many elements in vector initialization"); changed to
`float(px.x)`/`float(px.y)`. DXC lives in the Windows SDK on this machine
(`C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe`), so future shader edits can be
compile-checked without launching the game. The shader is still NOT wired into dx12_rt_scene.cpp; the
shipped path stays the sun-cone mask (`rt_lighting=0`).
