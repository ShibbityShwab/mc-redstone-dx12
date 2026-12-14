# DXR path tracing for Redstone Renderer — research, offscreen prototype, and full-scene plan

Status: **offscreen prototype + design, not a client feature**. Branch `swarm/res-pathtrace`,
tree `tree-dd69678f12c76f9b`, task `pathtrace`, 2026-12-14. No client/GPU lease was held in the
authoring worktree; the lead ran the leased GPU probe separately on the RX 9070 XT (see §5.6).
Defaults are untouched; the prototype is not called by `redstone-native`, the Java config, or any
shipped pass. No 1440p performance number in this document is measured.

## 1. Bottom line

1. **Build the primary path tracer on the existing DXR 1.0/1.1 scene.** The RX 9070 XT host exposes
   FL 12_2, DXR 1.1, SM 6.8, mesh tier 1, VRS tier 2 and Work Graphs 1.0; the renderer already has a working main TLAS,
   water TLAS, G-buffer, AMD Ray Regeneration 1.2.1 and NRC 0.9.0 integration. A real path tracer
   can trace multi-bounce diffuse/specular paths through those TLASes and feed the four RR
   diffuse/specular signals. Full DXR path tracing is available on RDNA4; it is not an RTX-only
   capability.
2. **Brixelizer GI is a fallback/alternative, not the best primary route here.** Brixelizer GI
   1.0.1 is compute GI (CS_6.6, SDF cascade resource arrays, screen probes + radiance cache) from
   **FidelityFX SDK v1.1.4**, MIT. It is **not in FidelityFX SDK 2.4.0**, which is the Redstone
   release this tree integrates (RR 1.2.1 / FG 4.0.2 / upscaling 4.1.2). Integrating it would add
   a second FidelityFX host/runtime and SDF builder alongside the existing signed SDK 2.4 DLLs,
   and it would still need terrain/entity/material/guide work. Its distance-field material model
   is a poorer fit for glossy specular and textured block looks than the DXR path we already own.
   Keep it as a possible low-end/IGPU/no-RT fallback behind a later flag.
3. **The prototype is real but deliberately small:** a build-time DXC-compiled
   `rt_path_trace.hlsl` library, `PathTracePipeline` in `redstone-rt`, a 4-signal DXR dispatch,
   CPU constants/budget/BRDF tests, and one ignored GPU probe. It traces primary rays against the
   existing main and water TLASes, uses NEE for the sun and existing block-light grid, GGX
   indirect bounces, a block-grid normal and a per-instance proxy material. It does **not** yet
   have real terrain UVs/atlas textures, entity geometry, water refraction, clouds, LabPBR
   normal/roughness maps, temporal accumulation, or RR/NRC client wiring. Those gaps and their
   order are specified in §7.
4. **1440p60 all-on is a budget, not a result.** The CPU budget for 2560×1440 at the shipped
   `render_scale=67` internal size is 1,653,260 px and 51.25 M worst-case rays/frame at 1 spp,
   2 continuations and the prototype's cap of 8 local lights. A proposal to reduce the light cap
   to 4 yields 31.41 M rays/frame and a 6 ms path-trace allocation; see §8 for the complete
   16.67 ms split and levers. It has to be validated with timestamps and the exact A/B commands in
   §9. Do not call the target met until the lead runs a client build that actually dispatches the
   path tracer.

## 2. Prior art and source verification

All links below were fetched/checked on 2026-12-14. Versions and repo paths are from the upstream
tree or release API, not from memory.

| Item | Verified fact | How it affects this design | Source |
|---|---|---|---|
| FidelityFX Brixelizer GI | GPUOpen lists Brixelizer GI 1.0.1 in FidelityFX SDK v1.1.4, "compute-based real-time dynamic global illumination", built on sparse distance fields, **MIT**. | A legitimate fallback, but its home is SDK v1, not Redstone 2.4. | [Brixelizer page](https://gpuopen.com/fidelityfx-brixelizer/), [v1.1.4 GI docs](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/techniques/brixelizer-gi.md) |
| Brixelizer GI integration contract | Requires `HLSL CS_6_6`; takes current/previous view-projection, camera, cascade range, diffusion/specular push-off + epsilon + tMin/tMax, environment map, previous lit output, depth/normal/roughness/motion history, noise, and Brixelizer SDF atlas/brick AABBs/24 cascade trees/maps; outputs RGBA16F diffuse GI and specular GI. | Confirms a real integration needs SDF-builder ownership + G-buffer + previous lighting, not a drop-in DLL. | [v1.1.4 technique doc](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/techniques/brixelizer-gi.md) |
| Brixelizer GI algorithm | Screen probes (8×8 octahedral), world-space SH irradiance cache at bricks, radiance cache populated from previous lit output (direct-only = 1 bounce, composited previous output = multi-bounce effectively), quarter-res specular pre-trace then full-res brick ray-march, temporal/spatial upsampling. No material information in the SDF. | Good diffuse GI / broad specular approximation; less accurate than a path tracer for sharp dielectrics, emissive textures and material detail. | [v1.1.4 technique doc](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/techniques/brixelizer-gi.md), [GDC 2024 slides](https://gpuopen.com/gdc-presentations/2024/GDC2024_GI_with_AMD_FidelityFX_Brixelizer.pdf) |
| FidelityFX SDK 2.4.0 (Redstone) | Released 2026-10-28; **RR 1.2.1** adds standalone AO/specular-occlusion denoising, **FG 4.0.2**, **Upscaling 4.1.2**; `v2.4.0` tree contains `Kits/FidelityFX/radiancecache` (NRC) and `denoisers`, and **no brixelizer/hybrid samples**. | Current `redstone-ffx` integrates 2.4; Brixelizer addition is a separate provider/runtime decision. NRC stays technical preview. | [release v2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases/tag/v2.4.0), [v2.4.0 Kits](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits), [v2.4.0 radiance cache](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/radiancecache) |
| AMD Hybrid Stochastic Reflections | Combines SSSR with ray tracing; uses FidelityFX Classifier (reflection tiles), SPD depth hierarchy and reflection denoiser; requirements Windows + DX12/Vulkan. Present in v1.1.4 docs/tree; not in v2.4.0 tree. | Useful algorithm reference for screen-space fallback on rough/missing reflections and tile classification. No maintained 2.4 `ffx-api` context to drop in. | [GPUOpen sample](https://gpuopen.com/fidelityfx-hybrid-reflections/), [v1.1.4 sample doc](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-reflections.md) |
| AMD Hybrid Shadows | Combines raster shadow maps with ray-traced shadow tiles; Classifier + Denoiser + ray interval reduction. Explicitly a 1-spp hybrid-shadow design. Present in v1.1.4; absent from v2.4.0 tree. | Reference only for future shadow-sampling reductions; the DXR path tracer already uses real shadow rays. Old SDK v1 interface is not the 2.4 `ffx-api`. | [GPUOpen sample](https://gpuopen.com/fidelityfx-hybrid-shadows/), [v1.1.4 sample doc](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-shadows.md) |
| Microsoft DXR samples | DirectX-Graphics-Samples keeps D3D12 DXR samples including `D3D12RaytracingMiniEngineSample` (`RayGenerationShaderLib.hlsl`, `DiffuseHitShaderLib.hlsl`, `RayTracingHlslCompat.h`) and starter samples. | Reference for DXR service patterns and path functions (MIT). Nothing is copied into this prototype; our code uses this repo's `rtpso.rs`/SBT conventions. | [D3D12 Raytracing samples](https://github.com/microsoft/DirectX-Graphics-Samples/tree/master/Samples/Desktop/D3D12Raytracing), [MiniEngine ray-tracing sample](https://github.com/microsoft/DirectX-Graphics-Samples/tree/master/Samples/Desktop/D3D12Raytracing/src/D3D12RaytracingMiniEngineSample) |
| RTX Remix for Minecraft (reference look) | NVIDIA's beta targets **Minecraft Java 1.21.1** with Fabric, Forge or NeoForge; installer provides the runtime, Java 21, loader; requires GeForce RTX 30-series or newer and NVIDIA driver 616.92+. Official README describes full path tracing of blocks/mobs/items, glass transmission, torch light, LabPBR materials, clouds/sky and a showcase world. | This is the look/feature yardstick, **not an AMD performance baseline**: it does not run on the RX 9070 XT. Compare feature coverage and in-engine high-spp reference images, not cross-vendor FPS or identical-version pixel PSNR. | [repo README](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft), [release v0.1.0](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft/releases/tag/v0.1.0) |
| Existing unsupported AMD/Remix experiment | Repository doc records a 26.3 fork + AMD compatibility patch starting on a 9070 XT at 2560×1440, but with residual grain/smear (guides) and scanlines (present); no valid FPS measurement. | Confirms RDNA4 can execute Remix's path-traced workload, not that it is a stable reference. Do not use it as a performance baseline. | [docs/remix-amd-26.3-report.md](remix-amd-26.3-report.md) |

**Version distinction to keep straight:** "FidelityFX SDK 2.4 Redstone" and "FidelityFX SDK
v1.1.4 (Brixelizer GI/Hybrid samples)" are different releases with different host APIs and
artifacts. SDK 2.4.0's `amd_fidelityfx_denoiser_dx12.dll` is the RR 1.2.1 provider used here.
SDK 1.1.4 ships its own monolithic `amd_fidelityfx_dx12.dll` and the open-source Brixelizer host;
adding it is not a header bump.

## 3. What the current Rust renderer already gives us

Read from this worktree at `a954704`:

| Area | Current evidence | Path-tracer consequence |
|---|---|---|
| Scene/BLAS/TLAS | `renderer/crates/rt/src/scene.rs`, `accel.rs`: per-`(section, layer)` BLAS built from decoded packed 26.4 face records; main TLAS excludes layer 2, water TLAS contains layer 2; 4 TLAS slots, fence/retire tracking, 24 BLAS builds/frame. | Reuse untouched as primary and secondary ray source. Translation is per section, triangle culling disabled. Entity/particle geometry is absent from both TLASes. |
| BLAS vertex data | `accel.rs` uploads positions only (`BLAS_VERTEX_STRIDE = 12`); `CpuGeometry { positions, indices }`. `packed_vertex.rs` deliberately ignores palette UVs, colour, light UV. | Prototype cannot recover a true triangle normal or texture UV in CHS. It infers block-grid normals. Real hit shading needs added per-triangle attributes / UVs / normals. |
| RT libraries/PSOs | `rtpso.rs`: separate `MaskPipeline`, `RadiancePipeline`, `ReflectionPipeline`, `SurfaceClassPipeline`; shared `build_parts` with 64-byte-aligned SBT starts; `resolve()` prefers build-time DXIL then runtime DXC. `rt_lighting.hlsl` direct radiance; `rt_reflections.hlsl` water TLAS primary + scene-colour probe. | New `PathTracePipeline` follows the same pattern with its own 3-set heap; the prototype does not alter any existing PSO or latch. |
| Ray payloads in existing passes | Sun/radiance payload is one visibility float. Reflections return hit/t and sample `SceneColor` from screen space (display-encoded colour). | Existing reflections are a screen-space approximation. The prototype's RGBA16F linear signals are a different contract and require a new composite. |
| G-buffer guides | `gbuffer.rs`/`rt_gbuffer.hlsl`: real depth from the classifier, normals derived from depth, albedo estimated from colour and replaced by LabPBR table RGB when available; roughness is **constant 0.70** (water 0.05); material type 0/2; real motion only when capture exists. | RR can consume direct-diffuse radiance today, but true path-traced normals/roughness/albedo/motion need a real hit G-buffer before RR is accurate. Roughness is not yet a LabPBR input. |
| LabPBR materials | `materials.rs`: table is `(blockId, linear RGB)` + flags; flags carry normal/specular-sidecar/glass bits. No per-block roughness/metal/emissive/opacity fields; no texture sampling by RT hits. | Prototype uses one proxy `float4(albedo, roughness)` per TLAS instance. Full-scene integration must extend material data and bind the atlas. |
| Water and translucency | `rt_reflections.hlsl` identifies water through layer-2 TLAS; assumes flat `+Y`, Fresnel Schlick and displays `SceneColor` at a reprojected hit. `GameRendererOitMixin`/`Dx12OitSupport.java` force 26.4 improved transparency/OIT off; classic sorted translucency is used. `Dx12CommandEncoderBackend.refusalReason` cannot bind GLSL `subpassInput` attachments. | There is no global ocean mask; layer-2 water TLAS is only a terrain slice and can include glass-like blocks. True glass/water needs material classes, refraction/transmission, thickness/tint and a plan for a raster OIT path that is currently refused. |
| RenderPearl 26.4 limits | `RenderPassLayout` has up to 4 colour/4 input attachments per subpass; the backend supports only the single-subpass path (OIT = five subpasses: Depth Bounds, Depth Bounds Cull, Transmittance, Accumulate, Composite). `DX12_ALLOW_OIT=1` is diagnostic only and makes the pass render zero draws rather than wrong attachments. | Do not build the path tracer around vanilla OIT input attachments. Either add a separate path-traced translucent transport/composite or later implement real input-attachment emulation. |
| Entities/items/particles | `Dx12RtScene.java` and `dx12RtUpdateSection` only submit chunk-section layers. Views/models/held items use vanilla forward draws. | Full-scene path tracing must capture these draws as TLAS instances (with transforms and skinning/motion) or keep raster primary visibility for them. The current TLAS-only path tracer would miss them in primary and secondary rays. |
| AMD RR 1.2.1 | `redstone-ffx/src/api.rs` defines dispatch desc types and signals for direct/indirect diffuse/specular; `rayregen.rs` currently creates/dispatches only the shipped **DIRECT_DIFFUSE** route (plus legacy dominant-light). `FFX_RB` prepare shaders feed G-buffer guides. | The four output targets in the prototype match RR's signal vocabulary; client wiring requires extending the RR context and dispatch chain to all four signals. No FFX call is made by this prototype. |
| AMD NRC 0.9.0 | `redstone-ffx/src/radiance_cache.rs` + `nrc_gi.hlsl` (cs_6_5, seven kernels, 44/12/4 record contract, worker-thread context prewarm). Still preview; current training inputs are hand-built from the G-buffer and light data, composite is separate. | Keep NRC as the planned acceleration for deeper indirect bounces, but train it from path-traced prediction/training samples rather than the old approximate diffuse model. Do not stack the old additive composite over path-traced linear radiance. |
| FSR 4 / FG / HDR | Already integrated: FSR4 upscaling, FG 4.0.2 present path, HDR10 auto; current shipped default has `rt_denoise=1, amd_fg=1, rt_nrc=1`; `rt_lighting`/`rtx_reflections` default 0. | Path-trace integration must insert before RR/FSR in linear HDR and leave the existing present/FG/HDR tail intact. Keep the current hybrid as fallback. |

The current C++-era research docs (`docs/REMIX-ARCHITECTURE-PORT.md`) already identified the
main architectural gap: forward-shaded display colour is not a radiance signal. The prototype
does not try to morph the old mask ratio; it emits linear, split radiance.

## 4. RDNA4 / host DX12 Ultimate feature audit

The authoring worktree did not create a device. The capability record below comes from the
lead's live RX 9070 XT run and the merged `docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md` §0.1; the
lead's 2026-12-14 update reports **`workGraphs=1.0` and `enhancedBarriers=yes(runtime)`**, with an
**Agility 1.615.1 factory smoke working** through the D3D12 Independent Devices API. This
supersedes the older fake/initial `vrs=1`, `enhancedBarriers=no(no-agility)` and
"work graphs preview-only" lines.

```text
[dx12-caps] fl=12_2 sm=6.8 dxr=1.1 mesh=1 vrs=2 samplerFeedback=1.0
            shaderCache=0x7F(single-pso,library,auto-inproc,auto-disk,driver-managed,
                              control-clear,session-delete)
            cachePlan=library options12=yes enhancedBarriers=yes(runtime)
            relaxedFormatCasting=yes waveOps=yes wave=32..64 totalLanes=4096
            uma=no cacheCoherentUma=no tileBased=no isolatedMmu=yes
            workGraphs=1.0 execIndirect=1.1
            agility=off preview=off gate=ok notes=none
            adapter="AMD Radeon RX 9070 XT"
```

`agility=off` is the product-use policy flag (the renderer does not yet use the Agility path),
not a statement that the runtime lacks enhanced barriers. The OS inbox runtime reports OPTIONS12/
enhanced barriers; `renderer/crates/gpu/src/caps.rs` now probes `OPTIONS21`, and
`renderer/crates/gpu/src/agility.rs` is an opt-in, non-product Independent Devices probe. The
product hard gates remain FL 12_1, DXR 1.0 and SM 6.5.

| Feature | Host support / access here | Verdict for path tracing |
|---|---|---|
| DXR 1.0/1.1 RTPSO, BLAS/TLAS, SBT, DispatchRays | Reported `dxr=1.1`; already in production use (`dxr/gpu.rs`, `rtpso.rs`). | **Use now.** The prototype's 224 B constants, 9 descriptors and iterative ray-gen loop compile as `lib_6_3`; no DXR 1.2 feature is needed for multi-bounce paths. Keep it DXR 1.1-compatible. |
| DXR 1.1 inline ray tracing (`RayQuery` in compute) | Supported by DXR 1.1 + host SM 6.8. Already used inside NRC compute; not used by the prototype RTPSO. | **Promising later optimisation**, not required for v1. A compute megakernel can hold the path stack in registers/waves, avoid SBT/CHS dispatch per bounce, and share wave intrinsics across coherent rays. Needs a compute target and a separate hand-written traversal/material fetch. Measure against RTPSO before replacing it. |
| DXR 1.2 / SER / OMM / Clustered Geometry / Partitioned TLAS | Inbox runtime is still `dxr=1.1`, `sm=6.8`; DXR 1.2 requires Agility 1.619+ / SM 6.9. The lead reports the **Independent Devices factory works with Agility 1.615.1**, so newer in-process runtimes are plausible; 1.615 predates DXR 1.2. Microsoft's SM 6.9 hardware table says OMM is unsupported on AMD and SER is accepted but does not reorder on RX 9000 ([Microsoft SM 6.9/OMM](https://devblogs.microsoft.com/directx/shader-model-6-9-retail-and-more/), [D3D12 OMM](https://devblogs.microsoft.com/directx/d3d12-opacity-micromaps/)). Clustered Geometry/Partitioned TLAS are 1.722-preview with developer-mode/driver prerequisites. | **Do not depend on it for the DXR 1.1 prototype.** Use any-hit alpha tests or inline loops for cutout foliage; do not expect OMM/SER speedups on RDNA4. Revisit only after a newer runtime + measured A/B. |
| Mesh shader tier 1 | Reported `mesh=1`. Current raster path uses draw calls + compute. | Available but not on the path-tracing critical path. Useful later for trimming entity/terrain terrainlets or post-primary G-buffer passes, not for ray-scene intersection. |
| VRS | Latest caps line reports `vrs=2` (2×2/4×4 raster shading-rate patterns). | **No effect on DispatchRays/compute path tracing.** Could cheaply reduce shading cost in the raster G-buffer/composite at screen edges, or shade coarse tiles in a hybrid raster primary; not a substitute for reducing ray work. |
| Work graphs / ExecuteIndirect | **Measured `workGraphs=1.0`, `execIndirect=1.1`** on the host; retail since Agility 1.613.3 / SM 6.8 and enabled on RX 9000. `OPTIONS21` probe is now in `caps.rs`; no work-graph consumer exists yet. | **Available, not used by this prototype.** Keep CPU/command-list scheduling and DXR 1.1 `DispatchRays` for now. Work graphs are a credible later optimisation for GPU-driven light sampling, ray-batch/compaction or BLAS refit/culling, but must show a measured win over compute/ExecuteIndirect. |
| Enhanced barriers / relaxed format casting / async lists | **Measured `options12=yes enhancedBarriers=yes(runtime)`, `relaxedFormatCasting=yes`**; the renderer still records legacy barriers. Agility 1.615.1 factory works in the lead's smoke; Agility 1.620+ extras (fence barriers, batched async, cache sessions) need a newer runtime and are not used. | **Available now; no dependency for Stage A.** The prototype deliberately keeps `CommandContext` legacy transitions and `ForeignDispatch` so it stays DXR 1.1/legacy compatible. Enhanced-barrier migration is a P1 performance/tooling item after a barrier-cost measurement. |
| SM 6.8, wave32/64, shader cache libraries, sampler feedback | Report `sm=6.8`, wave lanes 32..64 total lanes 4096, shader-cache flags 0x7F, sampler feedback 1.0. | Available. Shader cache libraries can hold the path-trace/RR pipeline artifacts; wave32/64 matters when tuning inline compute. Sampler feedback can guide texture residency, not required for correctness. |

**Takeaway:** the host has more than DXR 1.1 (Work Graphs 1.0, enhanced barriers, a working
Agility 1.615.1 factory path), but the path-tracing prototype needs none of those extras and must
stay compatible with DXR 1.1 / `lib_6_3` / legacy barriers. Work Graphs and Agility are optional
later lanes, not prerequisites; DXR 1.2 OMM/SER is not a compelling RDNA4 path-tracing win.

## 5. Delivered offscreen prototype

### 5.1 Files

| File | Role |
|---|---|
| `renderer/crates/shaders/hlsl/rt_path_trace.hlsl` | Authored HLSL: `PathTraceRayGen`, `ClosestHit`, `Miss`; PCG RNG, block-face normals, proxy material load, sky gradient, GGX BRDF/sampling, sun-cone NEE, existing block-light grid NEE, iterative bounces, four RGBA16F outputs. |
| `renderer/crates/shaders/src/catalog.rs` (+ `build.rs`, tests) | Adds `ShaderId::RtPathTrace` (`rt_path_trace`), `PathTraceRayGen` entry contract, build-time `lib_6_3` artifact, and updates pinned authored count 23→24. |
| `renderer/crates/rt/src/rtpso.rs` | `PATH_TRACE_*` constants, root signature (`b0`, SRV table `t0..t4`, UAV table `u0..u3`), `PathTracePipeline` with per-ring-set material/light/light-grid buffers and upload methods. |
| `renderer/crates/rt/src/path_trace.rs` | `PathTraceConstants` (14 float4 = 224 B), `PathTraceTargets`, `dispatch()`, CPU mirrors for Fresnel/GGX/PCG/block-normal, `PathTraceBudget`, and unit tests. |
| `renderer/crates/rt/src/lib.rs` | Exposes `pub mod path_trace`; no other crate imports it. |
| `renderer/crates/rt/tests/path_trace_gpu.rs` | `#[ignore]` GPU probe against the existing synthetic SOLID+water TLASes, plus a non-ignored CPU analytic scene test (`analytic_cpu_model_pins_synthetic_primary_counts`). The lead ran the GPU probe on the RX 9070 XT — see §5.6. |

No Java file, native state, config, default profile, shipped RT shader, RR provider setup, or
existing pipeline was modified. The unit test
`path_trace::tests::the_prototype_stays_offscreen_and_explicit` asserts that
`native/src/state.rs` does not mention `PathTracePipeline` or `rt_path_trace`.

### 5.2 Shader data contract

`PathTraceConstants` is 14 `float4` = 56 DWORDs / 224 B, matching the cbuffer field-for-field:

| Row | Field | Meaning |
|---|---|---|
| 0 | `viewport` | `(w, h, 1/w, 1/h)` |
| 1 | `camera_pos` | world camera xyz, w=1 |
| 2 | `camera_right` | normalised right xyz, w=tanHalfX |
| 3 | `camera_up` | normalised up xyz, w=tanHalfY |
| 4 | `camera_forward` | normalised forward xyz, w=frame index |
| 5 | `sun_direction` | direction toward sun xyz, w=sun strength |
| 6 | `sun_color` | RGB sun radiance, w=cos(cone half-angle) |
| 7 | `sky_zenith` | RGB zenith, w=strength |
| 8 | `sky_horizon` | RGB horizon, w=strength |
| 9 | `path_params` | x=max continuations, y=tMax, z=firefly clamp, w=seed salt |
| 10 | `surface_defaults` | RGB fallback albedo, w=fallback roughness |
| 11 | `surface_params` | x=dielectric F0, y=min roughness, z/w=pSpec clamp |
| 12 | `counts` | x=material rows, y=light count |
| 13 | `light_params` | x=gridCells, y=cellSize, z=cellCap, w=indexBase |

Root signature:
`b0` root CBV, one SRV descriptor table (`t0` main TLAS, `t1` water TLAS, `t2` materials
`StructuredBuffer<float4>`, `t3` LightData `StructuredBuffer<float4>`, `t4` LightGrid
`StructuredBuffer<uint>`), one UAV table (`u0` DirectDiffuse, `u1` IndirectDiffuse, `u2`
DirectSpecular, `u3` IndirectSpecular). Nine descriptors per set × three ring sets; payload
`PathPayload { uint instance; float t; }` = 8 B; full 64-byte SBT. Build-time artifact is
`rt_path_trace.dxil` (`lib_6_3`, built with Windows Kits DXC 1.9.2602.17; runtime fallback
exists as for the other libraries).

### 5.3 What the kernel actually computes

1. **Primary visibility.** Two ray traces per pixel, one against the main TLAS and one against
   the water TLAS; nearest hit wins. Sky writes `(0,0,0,0)` to all four outputs. A hit writes
   alpha=1 on all four. This directly exercises the existing main/water TLAS split and does not
   rely on the old depth epsilon.
2. **Surface.** Opaque hits use a per-instance proxy `float4(albedo, roughness)` from the
   materials buffer, falling back to `PathTraceConstants::surface_defaults`; `f0=0.04` dielectric.
   Geometric normals come from the dominant integer block boundary around the hit point and are
   flipped toward the incoming ray. Water uses `+Y` normal, albedo 0, roughness 0.05, F0 0.02.
3. **Direct lighting (NEE).** One stochastic ray within the sun cone computes soft visibility;
   the diffuse term is `albedo/π · Lsun · N·L · visibility` and the specular term is GGX
   `D·F·G/(4 N·V N·L) · Lsun · N·L · visibility`. Diffuse-only block lights use the existing
   two-float4 light layout and 16³ camera-centred grid (`4096` index base, `24` cell cap,
   `RT_PATH_LIGHT_MAX=8` candidates per vertex). A shadow ray is one `TraceRay` with
   `RAY_FLAG_SKIP_CLOSEST_HIT_SHADER`; miss sets `t=0` (visible), blocked leaves the initial
   `t=-1` (occluded), so the same 8-byte payload works for surfaces and shadows.
4. **Indirect paths.** Up to `path_params.x` continuations (default 2; CPU clamps 0..4). At each
   vertex a lobe is picked (specular probability from Fresnel, clamped 0.05..0.95; forced to
   specular for water/zero-albedo). Diffuse uses cosine sampling with throughput
   `albedo/(1-pSpec)`. Specular uses NDF-sampled GGX with throughput
   `F·G2·V·H/((N·V)(N·H)·pSpec)`. Environment misses add `throughput · sky(direction)` and
   terminate. All continuation rays trace the main TLAS only (water is opaque-only primary in
   this slice). The first lobe determines whether the whole rest of the path goes to the
   indirect-diffuse or indirect-specular signal.
5. **Outputs.** Four RGBA16F render-resolution textures, firefly-clamped per channel:
   `u0` direct diffuse, `u1` indirect diffuse, `u2` direct specular, `u3` indirect specular.
   Alpha is primary-hit coverage/1.0. The signals are linear radiance and are meant for RR, not
   the legacy display-space visibility mask ratio.

### 5.4 Prototype limitations (explicit)

- **Materials are proxies, not Minecraft materials.** One `float4` per TLAS instance, no
  textures/UVs, no roughness/metal/emissive/opacity, no glass/water distinction.
- **Normals are inferred from block-grid faces.** Correct for an axis-aligned block face; wrong
  for entities, non-axis-aligned meshes, slabs/stairs where face orientation differs from the
  nearest integer boundary, and normal-mapped surfaces. There is no true triangle normal in the
  existing 12-byte BLAS.
- **Water is reflection-only and primary-only.** No transmission/refraction, absorption, waves,
  glass, or secondary water; the water TLAS is still required for dispatch even for dry scenes.
- **No emissive blocks/entities, particles, clouds, sky texture, weather, or underwater model.**
  Sky is a two-colour gradient; the sun is direct NEE only (no sun disc in environment).
- **No temporal accumulation, no motion vectors, no RR dispatch, no NRC, no FSR/FG/HDR client
  integration.** One path per pixel with PCG seed decorrelated by frame; the frame salt is in
  constants, so a future temporal pass can vary it.
- **No NEE/MIS for multiple local lights beyond direct diffuse, no multiple-scattering GGX
  compensation, no spectral/glass branches, no opacity alpha test.** Indirect specular from
  local lights is omitted.
- **The lead's first GPU run succeeded mechanically; no image dump or golden image exists yet.**
  The probe has since been tightened to exact analytic primary counts (see §5.6). Direct-specular
  and indirect-energy checks remain coverage sanity floors, not per-pixel radiometric goldens.
  The authoring worktree did not itself run the GPU probe.

### 5.5 CPU tests and commands that actually ran

Executed in the worktree on 2026-12-14 (no GPU lease):

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace\renderer
cargo test -p redstone-shaders -p redstone-rt --lib --tests --offline
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline
```

Result after the threshold fix (current main `4a252b7` + this probe fix): `redstone-rt` lib
**125 passed, 0 failed, 1 ignored** (pre-existing runtime-DXC smoke ignore); shader catalog/parity
**47 passed, 0 failed** across the
three shader test binaries; `path_trace_gpu` **1 passed, 0 failed, 1 ignored** (the non-ignored
analytic CPU test passes; the GPU test stays ignored without a lease);
all other RT integration binaries compiled and their GPU tests stayed ignored. Build.rs found the
Windows Kits DXC 1.9.2602.17 and compiled the new `rt_path_trace.dxil`, so
`redstone_shaders::find_artifact(RtPathTrace, None)` was present during the artifact tests.
`path_trace_gpu` compiled to an executable with `--no-run`.

New CPU tests in `redstone-rt::path_trace::tests`:

| Test | What it proves |
|---|---|
| `constants_block_is_fourteen_float4s_and_encodes_little_endian` | Exact 224 B size, field order, float offsets, little-endian encoding. |
| `constants_field_names_match_the_hlsl_contract` | Cbuffer fields, all nine bindings, raygen export, payload marker (`InstanceID()+1`), shadow sentinel (`t=-1`), and bounce loop guard are in the actual shader source. |
| `the_prototype_stays_offscreen_and_explicit` | `PathTracePipeline` exists only in `rt`; `native/src/state.rs` has no call/mention. |
| `fresnel_schlick_has_the_expected_endpoints_and_is_monotonic` | Schlick endpoints and monotonicity. |
| `ggx_direct_lobe_is_nonnegative_reciprocal_and_zero_below_the_horizon` | GGX lobe reciprocity, below-horizon zero, PDF ordering. |
| `ggx_samples_stay_above_the_surface_and_conserve_energy_at_normal_incidence` | 8192 RNG samples × roughness {0.05,0.2,0.5,0.9}: L stays above N, weights finite/non-negative and white-furnace mean bounded (`<=1`, `>0.15`). |
| `pcg_is_deterministic_and_roughly_uniform` | Shader-mirrored PCG determinism, range, mean and split. |
| `block_face_normal_faces_the_incoming_ray_on_every_axis` | CPU mirror of the face-normal inference on ±X/Y/Z block faces. |
| `path_trace_budget_is_the_documented_worst_case` | Exact arithmetic for 720p, 1440p, shipped-67% internal, and no-light cases. |

Additional non-ignored CPU test in `renderer/crates/rt/tests/path_trace_gpu.rs`:
`analytic_cpu_model_pins_synthetic_primary_counts` ray-casts the exact 64×64 camera/box/water
model and pins **2324 hits / 1772 sky / 452 box-front / 48 box-top / 1824 water / 48 direct-diffuse**
pixels. This is the baseline that showed the original `>=2.5%` direct-diffuse assertion was wrong.

`redstone-shaders/tests/catalog.rs` and `parity.rs` now pin 24 authored shaders and include
`rt_path_trace`; `catalog.rs`'s internal expected-entry table pins its `lib_6_3` library entry.
No existing shader source hash or C++ provenance pin was changed.

### 5.6 First GPU probe run on the RX 9070 XT (lead) and threshold correction

After `e0302e2` was integrated on main, the lead ran the leased GPU probe on the RX 9070 XT.
The mechanism was live and the GPU outputs matched the analytic primary visibility exactly:

```text
[rt-path-trace] RTPSO ready: shader=authored-hlsl DXIL=20096B payload=8B
  rootSig=b0/t0..t4/u0..u3 note=build-time dxc dxcompiler.dll: 1.10(5607-b6a4228f)
  (1.10.2611.19) ... sha256:581d247a6dd823c5 heap=27 materialCapacity=4096 materialSets=3
[rt-path-trace] dispatch ok: 64x64 tlasSlot=0 waterSlot=0 outputs=4
path_trace: pixels=4096 hits=2324 sky=1772 directDiffuse=48 directSpecular=1051
             indirect=1794 clamp=64 DXIL=20096B
```

The first run then failed the old assertion
`nonzero_dd * 40 >= hits` ("expected >=2.5% of hits with direct diffuse, got 48/2324").
`48 / 2324 = 2.065%`, short of the arbitrary 2.5% (which required 59 pixels). This was a **test
threshold bug, not a shader bug**: the CPU analytic model in the same file now ray-casts the
exact scene/camera and returns:

```text
hits=2324 sky=1772 boxFront=452 boxTop=48 water=1824 directDiffuse=48
```

Why only 48: the box's visible `-Z` front face (452 pixels) faces away from the sun
(`N·S < 0`); the visible water quad (1824 pixels) has `albedo=0` by the prototype's
water contract; the visible `+Y` box top is exactly 48 pixels (`x=23..40, y=13..15`), sun-facing
and unoccluded. It is the **only** surface that can produce direct diffuse. The GPU measured
exactly those 48 pixels, and exact hit/sky counts (2324/1772), so the direct-diffuse path is
working as designed. `directSpecular=1051` and `indirect=1794` are coverage counts over GGX
tails/terminated paths and are not expected to equal simple surface counts; they remain sanity
floors (`>=2%` and `>=10%` of hits).

The fix replaces `nonzero_dd * 40 >= hits` with exact equality to
`analytic_primary_counts(...).direct_diffuse` (48), exact equality for `hits` and `sky`, and
`hits + sky == total`. The CPU analytic test passes in this worktree; the GPU probe was not
re-run here (no GPU lease), so the lead should re-run §9.2 to record the green GPU result.
No shader arithmetic changed for this failure.

## 6. Route choice: DXR path tracer vs Brixelizer GI

| Criterion | DXR 1.1 path tracer (recommended) | Brixelizer GI 1.0.1 fallback |
|---|---|---|
| Hardware fit | 9070 XT reports DXR 1.1; current RTPSOs already run. | Designed to need no hardware RT; would also run on weaker devices. |
| Runtime/package fit | Uses existing `rtpso.rs`/`redstone-rt` + already-distributed SDK 2.4 RR/NRC. | v1.1.4 host + monolithic DLL + SDF builder + compute shader artifacts, separate from 2.4; likely needs a host/C++ or large Rust port and a second runtime provenance/licensing entry. |
| Visual coverage | True diffuse + glossy specular, arbitrary secondary geometry (once entities/materials are in TLAS), emissive/transmission extensible, linear HDR. | Good diffuse GI and broad specular via radiance cache; distance field has no material info, less sharp/textured; specular pre-trace at quarter res. |
| Reuse of current work | Directly reuses TLASes, SBT conventions, RR signal vocabulary, DXC/build pipeline. | Needs GBuffer/direct-lit input already compatible plus SDF builder and cascades; current G-buffer guides are not yet physically complete. |
| Main cost | Geometry/material/guide completeness and ray budget (§7/§8). | Integration of a second FidelityFX v1 runtime, SDF building for terrain/entities, cascades, cache tuning, plus most of the same material/guide work. |
| Verdict | **Primary route**, incrementally from the delivered prototype. | **Later optional fallback** for no-RT/low-end; do not derail the 9070 XT showroom target. |

Hybrid Stochastic Reflections/Shadows are worth borrowing as **techniques** later (tile
classification, screen-space reflection fallback, shadow interval reduction), but neither has a
SDK 2.4 `ffx-api` context; treat them as references, not installable dependencies. Microsoft's
DXR samples are reference implementations only.

## 7. Full-scene integration design (next work)

The target is not "a noisy demo behind a flag"; it is a path-traced renderer that can become the
showroom default after measured acceptance. Keep the existing hybrid (direct-diffuse RR + NRC +
legacy reflections) as fallback and gate every new stage so regressions are bisectable.

### 7.1 Frame graph and data contract

Target linear-HDR frame:

```text
scene capture / TLAS update
  ├─ opaque terrain TLAS (existing) + entity/item/particle instances (new)
  ├─ translucent/water instances (existing layer-2 TLAS + new classes)
  └─ per-instance and per-triangle hit data (new)
        ↓
PathTrace 1 spp (internal render scale, default 67%)
  ├─ u0 DirectDiffuse   u1 IndirectDiffuse
  ├─ u2 DirectSpecular  u3 IndirectSpecular
  ├─ primary G-buffer: world normal, linear depth, albedo, roughness/metal,
  │  emissive, material id, motion vectors (for RR/FG)
  └─ optional path history / NRC radiance sample hooks
        ↓
RR 1.2.1 multi-signal denoise (direct/indirect diffuse/specular)
  + NRC 0.9.0 cache prediction for indirect diffuse (and later indirect specular)
        ↓
linear combine: denoised signals + sky/clouds + translucency/composite
        ↓
existing FSR4 upscale → FG 4.0.2 → HDR10 present / HUD
```

The prototype's four signals are the seam. Do not sum them into the old display-space mask path;
the RR/resolve/composite stages must move before tone-mapping/display encoding. The legacy
`rt_lighting` radiance/composite path remains the fallback until the new composite is verified.

### 7.2 Stage A — client opt-in vertical slice (smallest useful showroom demo)

1. Add an opt-in config key, proposed name **`rt_path_trace`** (default **0**; update
   `docs/HARNESS.md`, `javap`-verified config plumbing, native latch, bench scenario key). It is
   explicitly *not* added in this commit. Keep the fallback unchanged when 0.
2. On first enabled frame, create `PathTracePipeline`, four internal RGBA16F outputs at
   render-resolution (not display-resolution), constants buffer in the existing uniform ring,
   proxy material uploads, and reuse `LightStore`'s payload for the grid. Bind the existing main
   and water TLASes. Log a mechanism line with dimensions, ray loop count, material count, and
   build-time DXIL source hash. If anything fails, disable the path trace for that session and
   fall back to hybrid with one warning, never black-screen.
3. Extend RR dispatch beyond the current `DIRECT_DIFFUSE`-only path. Use the 2.4 API constants
   already present in `redstone-ffx/src/api.rs` for direct/indirect diffuse/specular signals;
   validate the context signal mask and each dispatch descriptor against the 2.4 header before
   wiring. Feed proper guide textures (world normals now, not depth-derived after the guide
   upgrade). If 4-signal RR cannot be made stable in the first slice, ship the vertical slice
   with direct-diffuse RR + hybrid fallback for the other signals, clearly logged; do not claim
   all-on RR.
4. Composite in linear light: `direct_diffuse + indirect_diffuse + direct_specular +
   indirect_specular` after RR/NRC, then sky, then existing tonemap/FSR/FG/HDR. Ensure exposure
   and brightness are calibrated against current baseline for sun strength and sky radiance; do
   not carry over display-space sun constants blindly.
5. Keep NRC off or in a separately gated comparison until its training contract is fed from
   path-tracer samples. The old NRC path learns from the approximate G-buffer/light model and its
   additive composite is not a valid delta on linear path-traced radiance.

Acceptance for Stage A: fixed-pose noon/dusk/night A/B, RR off/on, path trace off/on, no crash,
no device removal, validation clean, image deltas inspected, fps rendered and presented logged.

### 7.3 Stage B — material and geometry completeness

**Terrain hit attributes.** The current decoder is intentionally positions-only. Extend the
upload path (not the packed-face rejection rules) with per-face/vertex data:

- face normal (geometric now, per-corner normals from LabPBR later);
- atlas UV per corner (the palette corner already contains two UV floats at +12; the C++
  decoder ignored them; verify their exact semantics against captures before using);
- block id / material row; tint/colour; light words for emissive candidates;
- alpha/vegetation flag and texture coordinates for alpha test.

Store a GPU-visible global hit-attribute buffer alongside the existing position/index buffers
and add its SRV to the path-trace root signature. A `StructuredBuffer` indexed by `(instance id,
primitive index)` is the least invasive first version; a compact per-instance table avoids
re-indexing all instances when one BLAS rebuilds. For alpha-tested leaves/grass/vines use an
AnyHit shader that alpha-tests the atlas, or an inline `RayQuery` + manual candidate loop. OMM is
unsupported on RDNA4 (per Microsoft's SM 6.9 hardware table), so budget for those invocations or
reduce cutout geometry into opaque cards.

**Entities, block entities, particles, held items.** Current `AccelScene` only hears
`dx12RtUpdateSection`. Capture the actual rendered meshes/instances from the RenderPearl draw
stream (or model-layer hooks) into dynamic TLAS instances with full world transforms, not just
translations. Priorities:
1. static block entities (chests, signs, banners) and item frames—mostly rigid transforms;
2. mobs/players—dynamic pose/skinning, rebuild small BLASes at a bounded rate; upload per-draw
   previous transform for motion vectors;
3. particles/held items/first-person—separate view-model class so they do not pollute world GI;
4. name/rendered layers, transparent material classes.
Budget dynamic BLAS rebuilds per frame and keep a fallback to raster primary coverage for
classes not yet captured. Full-scene primary visibility can start as raster-depth-guided hybrid
(trace secondary rays from raster surface attributes) while entity TLAS completeness catches up;
the final path tracer owns primary rays when coverage matches the raster scene.

**Water, glass and translucency.** Current layer-2 TLAS + flat-normal Fresnel shader is not
enough for Remix-class looks. Add a material/transport model:
- optical classes: opaque diffuse, conductor/metal (F0 from albedo), smooth dielectric (F0
  0.02–0.04), rough dielectric, thin colored glass, water/thick dielectric, emissive, alpha cutout;
- stochastic mirror/transmission choice at dielectric hits (Fresnel + roughness), refraction
  with IOR 1.33/1.5, Beer–Lambert absorption/tint, thickness fallback where no exit hit, and
  reflection/transmission rays through both TLASes;
- water surface normal from waves/normal map; split water body, shoreline, underwater fog;
- since 26.4 OIT is refused on D3D12, do not depend on it. A path-traced translucency layer can
  replace only world translucent terrain; particles/UI still composite afterwards. Full order
  independence would require either a dedicated OIT integration or accepting the path tracer's
  stochastic transparency for world materials.

**Sky, clouds, atmosphere.** Replace the two-colour sky with a shared sky radiance function
used by both background shading and escaped secondary rays: sun disc + atmosphere + time/weather
tint, cloud layer (slab with noise/opacity, sun-transmittance approximation), and maybe stars at
night. Until a volumetric cloud tracer exists, clouds can be an occluder/matte for direct sky
and a sampled radiance term for reflections; document the approximation. Keep the existing
raster cloud pass as fallback/comparison.

**Materials and BRDF.** Extend LabPBR ingestion beyond the current RGB + flags:
- base color texture sample via atlas UV, roughness/metal maps, normal map tangent frame (triplanar
  fallback only where UVs are unavailable), emissive maps and strength, opacity/alpha-test;
- LabPBR standard conventions (dielectric F0/specular, metal, emissive, SSS) followed once the
  loader supports them; do not invent a second texture lookup in HLSL before the atlas is bound;
- diffuse Lambert + GGX dielectric/conductor, multiple-scattering energy compensation for rough
  conductors (later), thin-film optional; sample local light list with importance/MIS for sun and
  emitters;
- emissive blocks and entities can become sampled lights (area or representative point) and
  emit along camera/secondary rays; avoid double counting NEE + BSDF emission.

**Lights.** Keep the existing block-light grid for v1; add:
- actual light colour/intensity/range from the Java light scan (currently block material colour
  estimate in `lights.rs` is reused); tune units against scene radiance;
- sun disc/angle per dimension/time and moon lighting;
- emissive block list + entity-held lights projected into the same grid;
- optional ReSTIR-like reservoir reuse or hybrid shadow-tile scheme only after measuring; DXR
  1.1/SM 6.8 has no SER to reorder incoherent shadow rays.

### 7.4 Stage C — RR guides, temporal accumulation, NRC, FSR/FG/HDR

**Real guides.** RR quality is dominated by guide validity. Replace depth-derived guides with
primary-hit outputs from the same path-trace G-buffer: world normals, linear depth, motion
vectors from mesh/instance transforms, albedo (base colour × texture), roughness/metal and
material type. The current G-buffer's roughness constant 0.7 and estimated albedo are
insufficient for an all-on path-traced image. Keep the existing depth/surface classifier guides
as fallback and A/B them.

**RR multi-signal.** Use `direct_diffuse`, `indirect_diffuse`, `direct_specular`,
`indirect_specular` with the RR 1.2.1 signal flags. Confirm provider support/limits in the
actual 2.4 header and test each individually and together with validation; sum only after
denoising, with per-signal weights in linear HDR. Keep the current direct-diffuse-only route
intact as fallback.

**Temporal accumulation.** First showroom slice can rely on RR's temporal history with 1 spp;
add an optional path-history accumulation only if RR alone is too noisy:
- reproject last frame using real motion vectors; reject disocclusions via depth/normal
  similarity; clamp history to current neighbourhood; reset on camera cut/teleport;
- do not double-denoise with the existing hand denoiser; disable hand denoiser under path trace;
- use a deterministic per-frame RNG salt so accumulation is testable (pixel/frame/seed hash).
The prototype already salts RNG by frame through `camera_forward.w` and `path_params.w`.

**NRC 0.9.0.** NRC is a radiance cache, not a denoiser. For path tracing:
- feed its prediction inputs at secondary hits and train on path-traced indirect diffuse
  prediction/training samples in linear radiance; replace the old G-buffer-illuminant training
  target, which bakes in the forward model;
- use prediction radiance as the continuation after the first bounce (or to reduce bounce 2+);
  do not add the old additive display-space `giFraction`;
- keep it behind its own flag while preview; benchmark NRC on vs off at fixed seeds and inspect
  fireflies, coloured bleeding, sky darkening and convergence. If NRC cannot meet budget, ship
  RR+path trace with NRC explicitly off or in fallback; owner approval is required to claim
  all-on.

**FSR4/FG/HDR.** Insert after the linear path-trace/RR composite. Preserve existing FSR4 input
depth/MV expectations (upgrade them to path-trace-produced guides); FG4 requires real motion
vectors/depth and should not interpolate across unresolved RR noise. HDR10 output stays the
existing tail. Capture both FG-off rendered fps and FG-on presented fps; never report only
presented FG fps as path-tracing performance.

### 7.5 Stage D — debug/validation tooling

- Add debug views (direct/indirect diffuse/specular, albedo, roughness, normal, depth, hit ID,
  bounce depth, RR output) behind a debug-only key; readback of small probe tiles for CPU
  assertions.
- Add a high-quality reference mode: RR/NRC off, fixed seed/camera, accumulate N samples (e.g.
  64–256) in a float texture; compare 1 spp + RR/NRC against it with PSNR/SSIM and firefly
  metrics. A negative or flat result is evidence.
- Add GPU timestamp queries per pass (path trace, RR, NRC, FSR, FG, composite) to the bench
  evidence, not just wall FPS.
- Validation: build a dedicated offscreen scene with known analytically solvable cases:
  white-furnace diffuse/GGX energy, coloured-wall colour bleeding, mirror reflection, dielectric
  refraction, emissive quad, alpha-test leaf cutout, water/glass slab. Each is a unit test or
  probe with expected bounds.

## 8. Performance budget for 1440p60 all-on (RX 9070 XT)

**These are target ceilings and arithmetic from the prototype, not measured timings.** No GPU
lease was held. The purpose is to make the performance conversation concrete and give the lead
hard numbers to verify or falsify.

### 8.1 Worst-case work

`PathTraceBudget` counts:

- 2 primary TLAS intersections (opaque + water);
- `B` continuation rays (the shader runs `B = path_params.x` indirect segments; default 2);
- at each of the `B+1` visited vertices: 1 sun-cone ray + `min(light_count, 8)` local shadow rays;
- one RGBA16F output per signal ×4 (8 B/texel each); no RR/NRC/history or guide textures counted.

| Internal resolution | Pixels | 4 outputs RGBA16F | Rays/frame at 1 spp, B=2, light cap 8 (`31 rays/px`) | At 60 fps |
|---|---:|---:|---:|---:|
| 1280×720 (50 % of 1440p) | 921,600 | 29.49 MB | 28,569,600 | 1.714 G rays/s |
| 1715×964 (`render_scale=67` at 1440p, integer-truncated by `GameRendererRenderScaleMixin`) | 1,653,260 | 52.90 MB | 51,251,060 | 3.075 G rays/s |
| 2560×1440 (native) | 3,686,400 | 117.96 MB | 114,278,400 | 6.857 G rays/s |

Real rays are lower than this upper bound because sky/early-out paths terminate, lights per
cell are capped at 24 before the shader cap, and `max(0)` branches skip. The budget must be
checked with actual counters/timings because RDNA4 RT throughput varies strongly with bounce
coherence and local-light shadow loops.

### 8.2 Proposed 16.67 ms frame split at 2560×1440

At `render_scale=67`, 1 spp, B≤2 and a **proposed light-cap reduction from 8 to 4** (compile
`RT_PATH_LIGHT_MAX=4` or trim candidate lists; the prototype currently compiles 8):
`2 + 2 + 3×(1+4) = 19 rays/px` → 31.41 M worst-case rays/frame. This is the budget to implement
if the full 8-light variant misses 60 fps.

| Stage (all-on path-traced) | Proposed ceiling | Notes |
|---|---:|---|
| PathTrace 1 spp, 67 % internal, 2 continuations, ≤4 local lights | **6.0 ms** | 31.41 M worst-case rays/frame → ≥5.24 G rays/s effective including shadow loops. With cap 8: 51.25 M rays → ≥8.54 G rays/s for the same 6 ms; likely requires 50 % internal or fewer bounces first. |
| RR 1.2.1, four diffuse/specular signals + guides | **4.5 ms** | Target to measure; current integration only dispatches one signal, no four-signal timing exists. |
| NRC 0.9.0 preview update/prediction | **2.0 ms** | Keep behind own flag while preview; must be measured vs path history/reduced bounces. |
| FSR4 upscale + FG 4.0.2 present | **1.5 ms** | Existing integrated tail; exact cost depends on mode/HDR. |
| Raster base/G-buffer/composite/blit/HUD and remaining legacy work | **2.67 ms** | Includes guides/composite; does not assume legacy hand denoise is still running. |
| **Total** | **16.67 ms (60 fps)** | Acceptance target, not a measurement. |

This split is intentionally tight and assumes the path tracer replaces, not runs alongside, the
expensive legacy RT direct/reflection stages. If the existing all-on raster/FSR/FG base already
uses more than 2.67 ms, or RR four-signal does not fit 4.5 ms, the target must be re-baselined.
The repo's current `docs/STATUS.md` records 118.49 fps at 2560×1440 for the **existing hybrid
all-on build**, not for path tracing; that number is not evidence that the new work fits.

Levers, in order of preference if over budget:
1. set `render_scale=50` (1280×720 internal): 28.57 M worst-case rays at cap 8, or 19.49 M at cap
   4 and B=2; FSR4 still presents at 2560×1440;
2. drop `B` to 1 (21 rays/px at cap 8; 13 at cap 4) and let NRC/prediction cover deeper bounce
   energy; this is a visual trade to A/B, not silently enabled;
3. reduce local-light cap per vertex to 2–4 and rely on existing candidate grid / lights for
   primary only; preserve one sun ray for penumbra;
4. use smoke/checkerboard or quarter-res indirect signals only if RR accepts them cleanly; do not
   blur primary specular below display quality without evidence;
5. keep NRC off until its training/budget is proven, then judge whether owner's all-on claim can
   include it;
6. use DXR 1.1 inline compute megakernel if RTPSO per-bounce overhead dominates (needs separate
   implementation and comparison).

### 8.3 What a measured acceptance must report

- `render_scale=67` and `render_scale=100` at 2560×1440, FG off (rendered fps) and FG on
  (presented fps), both with the full requested stack: path trace + RR + NRC (if claimed all-on)
  + FSR4 + HDR10; 1 % low and mean; GPU timestamp per pass if available.
- Quiet-client startup/teleports/BIOS/loading screens: no TDR/device removal; invalid TLAS slots
  during world load must fall back cleanly or skip.
- A/B same DLL: `rt_path_trace=0` fallback vs `1`; `rt_nrc=0/1`; `rt_denoise=0/1`; FG off/on.
- Mechanism log lines (`[rt-path-trace] RTPSO ready`, `[rt-path-trace] dispatch ok`, RR/NRC
  signal lines) and pixel metrics/temporal noise vs high-spp reference.

No claim of "1440p60 all-on on 9070 XT" is made here.

## 9. Exact commands for the lead

All commands assume the swarm worktree root:
`C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace`
(or the lead's integration worktree containing this commit). The authoring worktree ran only the
CPU tests listed in §5.5; the lead's leased GPU run is recorded in §5.6. No client command was
run in this task.

### 9.1 CPU/offscreen verification (safe, no lease)

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace\renderer
cargo test -p redstone-shaders -p redstone-rt --lib --tests --offline
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline
```

### 9.2 Leased GPU probe of the new offscreen pipeline (no client)

The GPU probe is `#[ignore]`; the lead's first run is recorded in §5.6. It builds the synthetic
64×64 SOLID+water scene through `AccelScene` and runs the prototype dispatch.

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace
python factory/cli.py lease acquire --kind gpu --owner res-pathtrace --ttl 1500 --json
# record the returned lease id as <leaseId>
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DRED = "1"
$env:DX12_WORKSPACE = (Resolve-Path .).Path
cd renderer
cargo test -p redstone-rt --test path_trace_gpu -- --ignored --nocapture
cd ..
python factory/cli.py lease release --kind gpu --id <leaseId>
```

Expected evidence from that run: `[rt-path-trace] RTPSO ready: shader=authored-hlsl ...` in the
diag sink, a stdout line `path_trace: pixels=4096 hits=2324 sky=1772 directDiffuse=48 ...` plus
`analytic: hits=2324 sky=1772 boxFront=452 boxTop=48 water=1824 directDiffuse=48`, no validation
errors, no device removal. If the probe fails, capture the first failing assertion/validation
line; do not convert it into a performance or quality claim.

### 9.3 Client A/B that is runnable now (hybrid fallback only)

This commit adds **no** `rt_path_trace` config key or native wiring. The following compares the
existing hybrid fallback with its existing experimental radiance/reflection opt-ins at 1440p
window size. Use the client lease and the lead's normal deploy/build flow; do not run while any
other client is open.

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace
python factory/cli.py lease acquire --kind client --owner lead-pt --ttl 1800 --json

# A: shipped hybrid fallback (RR direct-diffuse + NRC + FG + HDR; radiance/reflections opt-ins off)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Instances 1 `
  -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -Tag pt-hybrid-fallback `
  -Overrides "amd_fg=1;hdr=1;render_scale=67;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1;rtx_lights=0;rt_lighting=0;rtx_reflections=0"

# B: existing experimental radiance + reflections hybrid (still not a path tracer)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Instances 1 `
  -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -Tag pt-hybrid-experimental `
  -Overrides "amd_fg=1;hdr=1;render_scale=67;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1;rtx_lights=1;rt_lighting=1;rtx_reflections=1"

python factory/cli.py lease release --kind client --id <leaseId>
```

Notes: `bench.ps1` itself sets the shipped profile keys and rejects unknown `-Overrides` keys
(`$profileKeys` in `scripts/bench.ps1`); it does not know `rt_path_trace` yet. `-WinWidth 2560
-WinHeight 1440` is a 1440p window; if the showroom must be exclusive fullscreen, use the lead's
normal fullscreen/keep-client launch path and keep the same override values, recording the
effective resolution and fullscreen state from the evidence. Existing docs use 2560×1440 and a
120 fps cap for some comparisons; `-MaxFps 240` here is chosen so FG 2× at 60 rendered fps is not
squashed by the cap. Keep the client running in-world only according to the lead's showroom
protocol.

### 9.4 Client A/B after Stage A wiring (planned; not runnable at this commit)

After `rt_path_trace` is implemented in native/Java and added to `$profileKeys`:

```powershell
# control = hybrid fallback; candidate = path trace enabled. Same DLL, same pose/time; repeat A-B-A.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Instances 1 `
  -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -Tag pt-candidate-a `
  -Overrides "rt_path_trace=1;rt_denoise=1;rt_nrc=1;amd_fg=0;hdr=1;render_scale=67;rt_shadows=1"

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Instances 1 `
  -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -Tag pt-fallback-control `
  -Overrides "rt_path_trace=0;rt_denoise=1;rt_nrc=1;amd_fg=0;hdr=1;render_scale=67;rt_shadows=1"
```

Then repeat FG on (`amd_fg=1`) for presented-fps measurement, and `rt_nrc=0`, `rt_denoise=0`
controls. `amd_fg=0` for rendered-fps measurements; do not compare a FG-on candidate against a
FG-off control. Replace scenario ids with the showroom fixed-pose matrix as the lead prefers,
but keep identical pose/time/config between A/B.

### 9.5 RTX Remix reference comparison (not a cross-vendor FPS test)

Use RTX Remix for Minecraft 0.1.0 (Minecraft Java 1.21.1 + Fabric, GeForce RTX 30+, driver 616.92+)
on an NVIDIA reference machine per its release instructions. Do not try to install it on the AMD
host. Compare:

1. **Feature matrix** (one line per scene feature): diffuse GI/colour bleeding, rough and mirror
   reflections, emissive lamps, glass/water transmission, alpha-tested foliage, entities/items,
   clouds/weather, HDR/exposure; rate seen/partial/absent with timestamps.
2. **Fixed in-engine quality reference**: same scene, camera, time, and resolution; a high-spp
   accumulation mode (RR/NRC disabled, static camera) as the reference; compute PSNR/SSIM and
   firefly/temporal-noise metrics for 1 spp + RR/NRC candidate. Remix screenshots are a visual
   target only; real Minecraft asset/world parity isn't achievable across Java 1.21.1 and 26.4.
3. **Performance on the AMD host only**: rendered fps (FG off) and presented fps (FG on) for the
   full requested stack; Remix has no AMD baseline.

## 10. Risks, open questions, and next checkpoints

| Risk / open question | Why it matters | What settles it |
|---|---|---|
| Unknown RX 9070 XT path-trace throughput | No measured timings yet; 31–51 M rays/frame worst-case is only arithmetic. | Run `path_trace_gpu` under lease, then Stage A timestamps at 50/67/100 % internal; profile with RGP/PIX. |
| Existing TLAS has no UV/normal/attributes | True path-traced materials/foliage/entities need geometry upload changes; current shader's block normal is approximate. | Extend decode/upload data and add hit-attribute tests + a textured albedo/normal probe. |
| No entity/item/particle geometry in TLAS | Primary and reflection rays miss everything not terrain; world look still diverges from Remix. | Capture/render-stream hook + dynamic BLAS budget; first A/B on a fixed mob/chest scene. |
| Glass/water/OIT | OIT refused; water TLAS contains only layer-2 terrain and is reflection-only in prototype. | Material classes + stochastic dielectric transport; OIT strategy decision; glass/water reference scenes. |
| RR guides and multi-signal support | Current roughness constant/RR direct-only route will not denoise a path tracer well. | Real G-buffer (normal/roughness/albedo/MV) + 2.4 provider multi-signal probe; noise/image A/B. |
| NRC preview/training mismatch | Old model trains on the wrong signal; preview and additive composite risks remain. | Feed from path-traced samples, A/B vs path history/bounce reduction, keep flag-gated until stable. |
| Runtime extras beyond DXR 1.1 (Work Graphs 1.0, enhanced barriers, Agility 1.615.1 factory) | Available (lead-measured `workGraphs=1.0`, `enhancedBarriers=yes(runtime)`, factory smoke); unused by the prototype, which stays DXR 1.1 / legacy barriers. DXR 1.2 OMM/SER is not a meaningful RDNA4 win (OMM unsupported, SER no reorder). | Evaluate Work Graphs/enhanced barriers only as measured P1 optimisations; keep Stage A DXR 1.1-compatible. Re-audit an Agility 1.619+ runtime only if a concrete feature needs it. |
| Shader-model runtime mismatch | Shader catalog targets `lib_6_3` and `cs_6_5`; host reports SM 6.8. Brixelizer would need CS 6.6 if ever integrated. | Build artifact and caps tests; include new target in catalog only when a consumer exists. |
| First GPU run failed only the old arbitrary 2.5 % threshold | GPU measured `directDiffuse=48/2324`; CPU analytic model proves 48 is exact and 2.5 % was wrong. | Exact-count assertions are in place and the CPU analytic test passes; re-run leased GPU probe in §9.2 to record green. |
| Fixed template / client default | This branch intentionally has no config/Java/native wiring, so `rt_path_trace` isn't a live switch yet. | Lead integration task for Stage A; owner gate before default change. |

Next checkpoints for the lead:
1. **Now:** run the CPU verification from §9.1 and re-run the leased `path_trace_gpu` probe from
   §9.2 to confirm the exact-count threshold fix (first run in §5.6 matched 2324/1772/48).
2. **Stage A:** wire `rt_path_trace` opt-in + linear composite + RR direct-diffuse (then
   multi-signal) and capture fixed-pose 1440p A/B. Do not flip default until owner reviews.
3. **Stage B:** terrain hit attributes/materials, then entities, then water/glass and sky/clouds;
   each has a scene probe and visual A/B.
4. **Performance gate:** measured rendered fps with FG off and presented fps with FG on at
   2560×1440, all-on; accept only with per-pass timings and no regression in fallback.

## 11. Provenance / license notes

- Brixelizer, Hybrid Stochastic Reflections, Hybrid Shadows, FidelityFX samples and Brixelizer GI
  host/shaders are MIT-licensed in the upstream FidelityFX SDK trees; only the license/technical
  facts are used here, no code was copied into this branch.
- Microsoft DirectX-Graphics-Samples is MIT; used as reference only, no code copied.
- RTX Remix for Minecraft is Apache-2.0 for the mod with NVIDIA components under their own
  licenses; used as a look/feature reference only.
- New code in this branch is authored for this repository; DXC-built artifact provenance is
  recorded by the shader catalog (`source_sha256`, build-time `dxc` version, DXIL byte count).

## 12. Changed-file manifest for this task

```text
docs/PATH-TRACING-PROTOTYPE-2026-12-14.md
renderer/crates/shaders/build.rs
renderer/crates/shaders/hlsl/rt_path_trace.hlsl
renderer/crates/shaders/src/catalog.rs
renderer/crates/shaders/tests/catalog.rs
renderer/crates/shaders/tests/parity.rs
renderer/crates/rt/src/lib.rs
renderer/crates/rt/src/path_trace.rs
renderer/crates/rt/src/rtpso.rs
renderer/crates/rt/tests/path_trace_gpu.rs
```

No `java-mod/**`, `renderer/crates/native/**`, `renderer/crates/ffx/**`, default config, or
existing shader source/test pin was changed.
