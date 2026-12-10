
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