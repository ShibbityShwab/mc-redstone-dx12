# Porting manifest — ray tracing (`redstone-rt`, W4)
Status: W0 deliverable for the Rust big-bang rewrite (PRODUCT.md §7, §9.6). Oracle: the C++ tree frozen at tag
`cpp-reference-2026-12-13`, branch `redstone-render`. Read with `renderer/README.md` (crate map) and the sibling
`PORTING-MANIFEST-core.md` (device/heaps/PSO/fence contract). **Nothing here authorises edits to `native/` or `java-mod/`**; it authorises
`renderer/crates/rt` (W4), the `redstone-shaders` build entries (§6) and the `redstone-abi` wrappers (§7). All counts
are total file lines; the brief's 3,504 "LOC" for `dx12_rt_scene.cpp` is its non-blank count (3,774 lines, 270 blank).

## 0. Invariants every unit inherits
- **I1 ABI is opaque `jlong`.** Handles are `reinterpret_cast<Dx12Object*>` (`rt_gbuffer.cpp:884`); the Rust cdylib keeps the handle semantics and export names (`Dx12Native.java:130-378,1037-1089`).
- **I2 One device/queue, engine frame ring.** `ctx->currentListSlot % 3` selects the G-buffer/hand-denoiser slot (`rt_gbuffer.cpp:900`, `rt_hand_denoise.cpp:681`), so `redstone-gpu` must expose the same slot id; TLAS/instance rotation is separate (**4** slots, `dx12_rt_scene.cpp:61`).
- **I3 No AS build inside a render pass** (`dx12_rt_scene.h:41`; Java records it first, `Dx12RtShadowDriver.java:891`).
- **I4 Rebind discipline.** `dx12_rt_scene.cpp` has **0** `rebindOwnDrawState` calls while every FFX provider dispatch ends with one (`fsr_ray_regeneration.cpp:2125,2241`): mask/radiance/reflection leave their heap, compute root signature and `SetPipelineState1` bound. W4 adds `gpu::rebind_own_draw_state(ctx)` after each, debug-layer gated.
- **I5 One sky sentinel, not five magic numbers.** Reversed-Z; sky is `depth <= eps`. The mask/G-buffer use `1e-6` (`rt_sun_cone_shadow.hlsl:177`, `rt_gbuffer.cpp:269`) but RTGI/NRC use `3e-4` (`rt_lighting.hlsl:60-61`, `dx12_rt_scene.cpp:2487`), because 26.4 far-plane sky sits at ~1.44e-4 (AGENTS §7.3). Port type: `gpu::SkyDepth { sentinel=0, eps=3e-4 }`, everywhere.
- **I6 Logs are the oracle.** Every counter below is proven by a `dll-diag.log` line the harness greps, so the Rust port keeps the exact strings; `dbgLog`/`fprintf(stderr)` never reach `latest.log` (AGENTS §2.4).

## 1. Unit map
| C++ unit | Lines | Role | Rust target | Wave |
|---|---|---|---|---|
| `native/src/dx12_rt_scene.cpp` | 3,774 | decode, BLAS/TLAS, 3 RTPSOs, mask/radiance/reflection dispatch, glass | `redstone-rt::{scene,accel,rtpso,sun_mask,radiance,reflections,glass}` | W4.0–4.6 |
| `native/src/dx12_rt_scene.h` | 152 | public contract (25-150) | same modules | W4 |
| `native/src/rt_gbuffer.cpp/.h` | 1,441/188 | one canonical guide set for every denoiser | `redstone-rt::gbuffer` | W4.7 |
| `native/src/rt_hand_denoise.cpp/.h` | 1,001/160 | classical spatial+temporal pre-filter | `redstone-rt::hand_denoise` | W4.8 |
| `native/src/rt_hand_denoise_detail.h` | 31 | internal raw-dispatch contract + NOMINMAX trap | `hand_denoise::detail` | W4.8 |
| `native/src/rt_hand_denoise_measure.cpp` | 984 | offscreen real-GPU measurement harness | `dx12host` | W4.9 (needs W5 RR) |
| `native/src/rt_motion_policy.cpp/.h` | 376/169 | pure-C++17 motion metric + reset policy | `redstone-rt::motion` | W1→W4 |
| `native/src/rtx_lights.h` | 117 | packed block-light store + 16³ cell grid | `redstone-rt::lights` | W4.10 |
| `native/src/rtx_materials_gpu.h` | 26 | GPU view of the LabPBR table/grids/hashes | `redstone-passes::materials` | W3 |
| `native/src/rtx_material_probe.h` | 20 | glass classification (`jni_bridge_p5.cpp:1441-1520`) | `redstone-passes::materials::probe` | W3 |
| `native/shaders/rt_*.hlsl` → `*_hlsl.h` | 349/276/144 src | the three RT libraries | `redstone-shaders` | W0/W1 |
| `native/src/rt_shadow_bytes.h` | 1,165 | embedded hard-shadow DXIL fallback | **drop** (§5) | — |
| `native/src/nrc_gi_hlsl.h` | 1,320 | NRC GI library (read-only here) | `redstone-ffx` | W5 |

## 2. `dx12_rt_scene.cpp` — five modules
### 2A `scene` (46-320, 855-1382) → `redstone-rt::scene`
- **Surface.** `rtUpdateSection(key,layer,cx,cy,cz,verts,vertexBytes,vertexStride,vertexCount,idx,idxBytes,idxCount,index32)` (:1039),
  `rtRemoveSection` (:1287), `rtResetScene` (:1312), `rtGetStats` (:1366), `rtActiveTlas` (:1335), `rtSceneBounds` (:1341).
  Worker-thread safe behind `gSceneMutex` (:175); key `RtKey{node,layer}` (:145) — one BLAS per (section, render layer), node = `SectionPos.asLong`.
- **26.4 extraction.** The bytes are **not** a vertex stream: `32 B` face record = 8×u32 (`w0` posPacked `x|y<<8|z<<16`, byte→`(b-7)/15`; `w1` colour; `w2` brightness; `w3/w4` light; `w5` at `+20` = bakedQuadIndex — :869-897), then a **palette** of `128 B` unit quads (4 corners × 32 B float3); `position = base + palette[idx]`, two tris per face (:996-1025).
  Face count is recovered by scanning until a record sets bits 24-31 or carries `bakedIndex >= faceCap` (:941-952); the palette comes from the *trailing* bytes, never from `faces` (:958-976).
  `inRange >= 0.99` is the sanity gate (:1034) and a missing palette is a **rejection**, not a fallback (:969-974); no LOD/occlusion logic exists (zero `lod` hits in the RT TUs), so the scene consumes the layers the frontend compiled.
- **Water/translucency.** `layer == 2` gets its own TLAS and is excluded from the main one so water never occludes
  sun/radiance (:1631-1633). TRANSLUCENT carries faces only, so the SOLID palette is cached in `gSectionPalette`
  (:1107-1115) and spliced in before decode (:1081-1100). Glass: the block-material grid classifies translucent
  triangles into world-space `gGlassTriangles` (:1118-1146).
- **Hazards.** `kRtVertexStride = 40` (:50) and `dx12_rt_scene.h:10` are **stale** — the live BLAS stride is 12
  (:1252); delete both, encode the packed layout as a decoder type. Never free `vb/ib/blas` on replace without the
  retire queue (:1263-1270).
- **Tests.** Replay the dumped first section (`rt-section-raw.bin`, :1204); proptest 0 faces, 31 B, no palette,
  `bakedIndex == bakedQuads`, all-`0xFFFFFFFF`; assert `RtStats` equals the C++ on a fixed fixture.
### 2B `accel` (129-272, 1390-1910) → `redstone-rt::accel`
- **Lifetime/sync.** ≤**24** BLAS per frame (:55,:1805); each BLAS scratch must outlive the recorded build and is queued (:1429-1450). Geometry/BLAS frees use `PendingFree` (:165-208) and release only when **all three** hold: `framesLeft == 0` (8, :58), the queue fence passed the *current* submitted value, and `gTlasBuildSerial` advanced past the enqueue serial (:1815-1846).
  TLAS + instance buffers rotate over 4 slots (:1659-1681); replaced instance buffers are retired, never reset in place (:1673-1678).
- **Water TLAS.** A second 4-slot family (:262-272, :1470-1618). Both are `PREFER_FAST_TRACE`; instances are pure
  translation with `TRIANGLE_CULL_DISABLE` (MC winding vs DXR, :1707).
- **Hazards.** `createRtBuffer` always sets `Height = 1` (:99 — the `ffxApiGetResourceDX12` stride trap); scratch
  initial state is `COMMON` for plain buffers (:1433, WARNING 1328); a UAV barrier follows every build (:1452,:1757); a
  failed TLAS rebuild keeps the stale slot **and** `gTlasDirty`, counts `gTlasBuildFailures`, returns false (:1864-1880).
- **Tests.** `tlasFail=0`; `rt-shadow BLAS/TLAS built: sections=N built=N tris=1,481,544` (:1897) and
  `rt-shadow scene: … tlasFail=0` (:1901); soak `sections=2664 built=2664`, 0 DEVICE_REMOVED.
### 2C `rtpso` (302-853, 2402-2751, 3201-3460) → `redstone-rt::rtpso`
- **Three independent state objects**, deliberately separate so `rt_lighting=0`/`rtx_reflections=0` keep the legacy
  command stream byte-identical (:2397-2401, :3196-3199).

| pipeline | root signature | slots | exports | payload |
|---|---|---|---|---|
| mask `gPipeline` | b0 CBV + t0,t1 + u0 (:620-688) | 3 × 4 (:800) | RayGen/ClosestHit/Miss/HitGroup (:722) | 4 B (:737) |
| radiance `gRadiance` | b0 + t0,t1 + u0,u1 + t2,t3 (:2553) | 6 × 4 (:2708) | RadianceRayGen/ClosestHit/Miss (:2649) | 4 B (:2661) |
| reflections `gReflPipeline` | b0 + t0,t1 + t2,t3 + u0 (:3298) | 5 × 4 (:3418) | ReflectionRayGen/ClosestHit/Miss (:3360) | 8 B (:3372) |
- **SBT.** Three records at **64-byte stride** (`kSbtRecordStride`, :71) so raygen/miss/hit-group all start 64-aligned;
  the 32-B shader id sits at the head of each padded record (:808-838; :2716, :3426). Hazard 1161 — keep 64.
- **Compile path.** DXC `lib_6_3 -O3 -HV 2018` at runtime from embedded C strings: sun cone (:519-606, defines `RT_SUN_CONE_SAMPLES`/`RT_SUN_ANGLE_DEG`/pattern), radiance (:2457-2540, adds `RT_LIGHT_MAX=8`, `RT_SKY_DEPTH_EPS=3e-4`), reflections (:3231-3288).
  `dxcompiler.dll` comes from a 4-step runtime search (:334-338, `ensureDxc` :456); **only the mask has an embedded-DXIL fallback** (:713-720, :772-784) that degrades to hard point-sun shadows; radiance/reflections just stay off (:2453-2456).
- **Tests.** `rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg … rootSig=b0/t0/t1/u0`;
  `[rt-lighting] radiance RTPSO ready: … rootSig=b0/t0/t1/u0,u1/t2,t3`; `[rt-reflection] RTPSO ready`.
### 2D dispatch + stats (1973-2394, 2865-3023, 3027-3185, 3483-3630) → `sun_mask`/`radiance`/`reflections`
- **Inner order.** per-slot descriptors (mask :2010-2035, radiance :2941-2959, reflection :3551-3582) → depth to `NON_PIXEL_SHADER_RESOURCE`, outputs to `UAV` → `SetDescriptorHeaps`, root signature, CBV, tables, `SetPipelineState1` → `DispatchRays` → outputs back to `PIXEL_SHADER_RESOURCE`.
  Depth is **left** in `NON_PIXEL_SHADER_RESOURCE` on purpose (NRC samples it later, `Dx12RtShadowDriver.java:1053`).
- **Preconditions are skip-logged, not fatal:** no RTPSO / no TLAS / (reflections) no water TLAS (:1988,:2889,:3506);
  each logs `#1` then every 600 (:235,:3223).
- **Formats.** Mask RGBA16F (`.r` visibility, `.g` miss probe, `.b` N.L — `rt_sun_cone_shadow.hlsl:80-85`); radiance +
  reference RGBA16F linear; reflection RGBA16F (rgb, Fresnel a); hand output R16F. **Stats are blocking**
  (`deviceWaitIdle`, diagnostics only): `rtMaskStats` full-frame readback + PGM (:2134,:2308), `rtRadianceStats` 5-band.
- **Tests.** `rt-shadow ok #N: 857x482 … built=1856 tris=1481544 shader=authored spp=4 sunAngle=0.27deg`; raw mask mean **0.696** at `t-09000`, `penumbra=0.2%`, `edge(>0.25)=10.3%`, `missProbe≈100%`; radiance `meanRaw=0.699/0.716 coverage=50.6%/52.2%`; sky guard `mean|diff| < 1e-4`.
### 2E `glass` (1118-1146, 3679-3771) → `redstone-rt::glass`
CPU coverage raster of collected world-space glass triangles: trivial clip only, **no depth test**, column-vector
`viewProj` (:3694-3698; the comment at :3676 says row-major, the code wins). Returns covered pixels, `0` = no glass, `-1`
= bad input. Diagnostic-only (`dx12RtGlassMask`, `jni_bridge_p68.cpp:218`): port last or defer, keep semantics.

## 3. `rt_gbuffer` (1,441 + 188) → `redstone-rt::gbuffer` (W4.7)
- **Surface.** `gbufSetConfig/GetConfig/IsEnabled/IsReady`, `gbufSetWaterMask(handle)`, `gbufFrame(ctx, colour,
  visibility, cam, w, h)`, five accessors + `gbufCurrentSlot/Width/Height`, `gbufProvenanceLine`, `gbufStatusText`,
  `gbufGuideStatsIfDue` (one-shot blocking readback), `gbufShutdown`.
- **Output contract.** 3-slot ring: `normals` RGBA16F (octa RG | roughness | material type), `diffuseAlbedo` and
  `specularAlbedo` RGBA16F **sqrt-encoded**, `linearDepth` R32F (**0 = no surface**), `motion` RGBA16F
  (prevUV−curUV, prevZ−curZ) — `rt_gbuffer.h:26-35`. All left in `NON_PIXEL_SHADER_RESOURCE`; one frame, one slot.
- **Binding.** One descriptor table: **10 SRVs** (t0 depth, t1 mv, t2 visibility, t3 colour, t4 water, t5-t9 LabPBR
  table/tableHash/grids/sectionHash/flags) + **6 UAVs based at offset 5** (`kUavBase = kSrvCount`, `rt_gbuffer.cpp:89-92`;
  writes :723-746). Root signature: 32-bit constants `sizeof(GbufConstants)/4` = 48 DWORDs + one table (:492-536);
  `D3DCompile … cs_5_1` at runtime from an embedded string (:556).
- **Hazards.** (a) the P2 bug class — the UAV range starts at table offset 5; writing at 0/1 clobbered t0/t1 and left u0/u1 uninitialised (AGENTS §7.8): build ranges from named slot constants. (b) sky test `1e-6` vs 3e-4 (I5). (c) the water mask is a **`Dx12Object*` handle** that must validate as a live R32F Texture2D (:877-891).
  (d) the one RT pass that already calls `rebindOwnDrawState` (:1018). (e) the hit-counter readback every 300 frames does `deviceWaitIdle` (:1020-1045) — keep it diagnostic-cadenced.
- **Tests.** `gbuffer: first frame built … normal=DERIVED(depth,silhouette-guarded) albedo=ESTIMATED …`; direct-diffuse
  resolved **0.647 vs raw 0.693 (93.1-93.3%)**; sky patch `~100%`; scenarios `s3-p2.json`, `sky-guard.json`.

## 4. `rt_hand_denoise` (1,001 + 160 + 31) → `redstone-rt::hand_denoise` (W4.8)
- **Surface.** `rtHandDenoiseSetConfig/GetConfig/IsActive/Reset/Shutdown/StatusText/LastInfo`,
  `rtHandDenoiseDispatch(ctx, visibility, outHand, cam, w, h)`; `detail::handDenoiseDispatchRaw` for the harness.
- **Two compute passes, one list.** A spatial cross-bilateral (7-descriptor table: slots 0-4 SRV, 5-6 UAV — `rt_hand_denoise.cpp:52-56`)
  → UAV barrier (:742) → B temporal reprojection + TAA neighbourhood clamp (2 history textures, parity flip :683-685)
  → UAV barrier. 48 DWORD root constants (:739,:771); `D3DCompile cs_5_1` (:500). History drops on first frame/resize/
  manual reset/motion-policy reset (:672-678).
- **Guides.** t4 = G-buffer normals when available, else raw depth with `filter.w = 0` (:698-702,:727-729) — a
  documented degradation. It must not read last frame's guides: Java disables the G-buffer when the consumer disappears
  (`Dx12RtShadowDriver.java:1004-1017`).
- **Hazards.** `rt_hand_denoise_detail.h:8-12` (NOMINMAX before `d3d12.h`) becomes "no windows macro leakage into math".
  Reset is a shader flag, not a UAV clear, so a dropped frame still dispatches or history goes stale.
- **Tests.** `rt-hand: ok … depth=REAL mv=REAL`; harness metrics (penumbra stdev drop, crawl at rest, 96 px jump
  converged ≤1 frame, stale MV rejected ≤1 frame, lit/shadow contrast retained — `rt_hand_denoise.h:145-157`,
  `rt_hand_denoise_measure.cpp:1-26`); fallback = raw-mask composite, no crash.

## 5. `rt_motion_policy` (376 + 169) → `redstone-rt::motion`; leaves
- **Motion.** Pure functions over `curVP/prevVP/invVP` + render size: `rtMotionEstimateFromCamera` (:134),
  `rtMotionPolicyUpdate` (:277), `rtMotionFormatLine` (:362). Lattice `13×7` px × `33` z-steps × depths `{4,8,16}`
  (:105-109); defaults `resetPx 160 / softPx 64 / cooldown 6 / exit 0.75`, scaled by `renderH/720`
  (`rt_motion_policy.h:102-130`). Per-stage state lives in the frame-capture module, one instance each for
  upscaler/FG/hand-denoise/NRC (`ngx_dlss_render.h:126-138`). **Port first (pure Rust, W1)**: zero D3D12, off-box
  harness (`tools/rt-motion-harness`, `rt_motion_policy.h:45-48` — **absent in this checkout**; recreate it or drop the
  claim). Hazard: the matrices are row-vector storage of JOML column-major values; a "fix" changes every temporal stage.
- **`rtx_lights.h` (117).** Inline-variable store: 256 lights × 8 floats, camera-centred 16³ cells of 8 blocks, cap 24
  candidates/cell (`rtx_lights.h:20-116`). `redstone-rt::lights`: plain data + `build_grid(cam)`, consumed by radiance
  descriptors t2/t3 and by NRC. C++ inline globals become an owned struct (no statics).
- **`rtx_materials_gpu.h`/`rtx_material_probe.h` → `redstone-passes` W3, not `redstone-rt`.** The store
  (table/tableHash/grids/sectionHash/flags) is uploaded by `jni_bridge_p5.cpp:1273-1440` (section hash = 4096-slot
  open-addressed table, :1121,:1245-1260), the glass probe is `:1441-1520`. `redstone-rt` takes a plain `MaterialsView`
  value from the driver, so `rt` never depends on `passes`.
- **`rt_shadow_bytes.h` (1,165) — drop.** A hand-captured 10 KB DXIL blob plus an `#if 0` asm dump of the old hard-shadow
  library, with no committed generator; build-time HLSL compilation (§6) removes blob and fallback.

## 6. Shaders → `redstone-shaders` (W0/W1)
- Sources: `native/shaders/rt_sun_cone_shadow.hlsl` (sha256 `bf0ea4ec…d58d`), `rt_lighting.hlsl` (`93a61e95…7385`),
  `rt_reflections.hlsl` (`a97c1105…5496`), embedded by `embed-hlsl.ps1`, which also emits the SHA-256 constant the
  pipeline logs at init. `nrc_gi.hlsl` (`embed-nrc.ps1`) is **W5 / read-only here**.
- **Port decision: compile at build time** (`build.rs` → `dxc.exe -T lib_6_3 -O3 -HV 2018`, one artifact per define set)
  instead of a runtime `dxcompiler.dll` search. The define set is the artifact key: `RT_SUN_CONE_SAMPLES`,
  `RT_SUN_ANGLE_DEG`, `RT_SUN_{STATIC,DYNAMIC}_PATTERN`, `RT_LIGHT_MAX`, `RT_SKY_DEPTH_EPS`; keep the source SHA-256.
- **cbuffer contract.** `b0 = ShaderPackUniforms`; mask/legacy prefix is 336 B (`Options[4]`,
  `rt_sun_cone_shadow.hlsl:51-63`), radiance/reflections extend it with `Options[6] + ViewProj + PrevViewProj +
  PrevCameraPosition` (`rt_lighting.hlsl:71-85`, `rt_reflections.hlsl:20-34`). Java writes the layout from
  `Dx12ShaderPackRenderer.UNIFORM_HEADER` + the 86-float camera block — a shared `redstone-gpu::FrameUniforms` with
  size/offset tests, never duplicated per pass.
- **Hazards.** Mask sky test `1e-6` vs radiance `3e-4` (I5); the mask writes `RT_SHADOW_MASK_SKY() = float4(1,1,-1,1)`
  while radiance writes 0 to both targets and relies on the composite sky guard (`rt_lighting.hlsl:23-26,206-210`).
  Descriptor names drift from comments: `dx12_rt_scene.cpp:3210` calls t2 "water mask" but the HLSL declares
  `WaterScene` (a **TLAS**) at t2 and `SceneColor` at t3 — port from the HLSL.

## 7. Java drivers (context only — do not port, do not edit)
- `Dx12RtScene.java` (415): the upload contract above; `vertexBufferFaceSize()` is **bytes per face record**, not a
  per-vertex stride (:214-234,:255); the index buffer is a shared 6-byte placeholder native never reads (:313-331);
  `uploadSection` runs on chunk-worker threads (:286); water sections only when `rtx_reflections=1` (:90-164);
  `uploadMaterialGrid` (16³ ids) when `rt_lighting=1` or `rtx_lights=1` (:363-414).
- `Dx12RtShadowDriver.java` (3,520): the **frame order the Rust modules must preserve** — `dx12RtBuildScene` →
  targets/uniforms → `dx12RtDispatch` → colour copy → reflections → rtx_sky → G-buffer → radiance → hand denoise →
  Ray Regeneration → NRC → composite (:891-1064). It owns the composite PS variants (:81-460) and the 5-second status
  line (:852-870) that is the harness's counter oracle. Switches: `rt_shadows`, `rt_samples`, `rt_sun_angle`,
  `rt_denoise`, `rt_hand_denoise`, `rt_lighting`, `rtx_reflections`, `rtx_lights`, `rtx_sky`.
- `Dx12HudTarget.java` (215): **not RT** — window-native GUI target + overlay handle (`redstone-passes` W3). Keep
  `dx12SetHudOverlay(handle,w,h)` out of `redstone-rt`; only the shared swapchain pass overlaps.
- **JNI exports `redstone-abi` must reproduce verbatim (RT subset):** `dx12RtUpdateSection`, `dx12RtRemoveSection`,
  `dx12RtClearScene`, `dx12RtBuildScene`, `dx12RtDispatch`, `dx12RtStats`, `dx12RtSetBuiltinMode`,
  `dx12RtEnsurePipeline`, `dx12RtSetSunCone`, `dx12RtMaskStats`, `dx12RtDispatchRadiance`, `dx12RtRadianceStats`,
  `dx12RtDispatchReflections`, `dx12RtReflectionStats`, `dx12RtGbufferConfigure/Frame/Status`,
  `dx12RtHandDenoiseConfigure/Dispatch/Status/Measure`, `dx12RtGlassMask`, `dx12RtSectionMaterials`,
  `dx12RtMaterialSections`, `dx12RtMaterialAt`, `dx12RtxMaterialAlbedoAt`, `dx12RtxLightsConfigure/Set/Count`,
  `dx12RtxMaterialsSet/Count`, `dx12RtxLightingConfigure`.

## 8. Acceptance gates (repeatable; one pose/time unless noted)
| Gate | Evidence |
|---|---|
| TLAS healthy | `tlasFail=0`; `rt-shadow scene: sections=1856 built=1856 tris=1481544`; soak `sections=2664 built=2664` |
| Mask real | raw mean **0.696** at `t-09000` (pose `20.17,68.62,-381.82,45.0`, `sun-times.json`), penumbra 0.2%, edge 10.3% |
| SBT valid | ERROR 1161 ≤ **1** (startup); 690 = 0; 538 = 0; no `ClearRTV/ClearDSV` flood |
| Shader provenance | `rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg … rootSig=b0/t0/t1/u0` |
| Denoise | G-buffer `meanRaw 0.699/0.716 coverage 50.6%/52.2%`; resolved `0.647` vs raw `0.693` (93%) |
| Sky | `sky-guard.json`: deep-sky mean abs diff < 1e-4, `skyGuard=linearDepth0->v=1` |
| Dispatch liveness | `rt-shadow ok #N`, `[rt-lighting] radiance ok #N`, `[rt-reflection] ok #N`, each at 857x482 |
| Stability | 10-min soak, 0 DEVICE_REMOVED/HUNG/crash, fps within 0.3% of the reference matrix |
| Perf | 119.2-119.9 fps in-world all-off; ~74 all-on (RR+FG+NRC) — the port lands in the same band |
Every W4 PR states: unit, wave, files, the exact log line that proves the code ran, and the harness JSON delta (or a
clean negative with numbers). "Verified" without a mechanism line is rejected (AGENTS §9).

## 9. Dependency-ordered port sequence
1. **W0/W1** `redstone-shaders`: build-time DXC, artifact hashes, `FrameUniforms` layout tests (gpu).
2. **W1** `redstone-rt::motion` + `lights` + the packed-vertex decoder as pure crates: replay `rt-section-raw.bin`,
   proptest the face/palette scan.
3. **W2** (external) device/queue/descriptor-range builders/fence tickets/`rebind_own_draw_state` in `redstone-gpu`.
4. **W4.1** `accel` → **W4.2** `rtpso` (three signatures + SBT) → **W4.3** `sun_mask` → **W4.6** `glass`; gate after each
   (`tlasFail=0`, `tris`, `ok #N`, 1161 ≤1).
5. **W4.7** `gbuffer` → **W4.8** `hand_denoise` → **W4.4** `radiance` → **W4.5** `reflections`.
6. **W4.9** `dx12host` measure harness (needs W5 Ray Regeneration for the hand+RR leg).
7. **W4.11** `redstone-abi` wrappers + `catch_unwind`, then A/B against the C++ oracle on the same pose/time. Hard
   dependency direction: `rt → {gpu, shaders, diag}` only; `abi → rt`; nothing in `rt` imports `passes`/`ffx` (the
   driver supplies `MaterialsView` and reads the output textures). `cargo check -p redstone-rt` before handoff,
   `cargo clippy -p redstone-rt -- -D warnings` for a finished module, no `todo!()` in a dispatched path.

## 10. Risks
1. **Runtime DXC disappears silently.** A missing `dxcompiler.dll` quietly degrades to hard shadows (mask) or disables
   radiance/reflections, with one log line. Build-time compilation removes the failure mode but makes every define change
   a rebuild; the artifact key must include all five defines.
2. **Two sky epsilons** (I5) are load-bearing: 26.4 far-plane sky sits at ~1.44e-4, so `> 1e-6` is not a sky test. A
   "consistent" refactor that picks the wrong epsilon darkens the image.
3. **Descriptor-table arithmetic duplicated 4×** (3/6/5/10 slots). The P2 bug was exactly this; build ranges once with
   named constants and assert them against the HLSL register list.
4. **Retire-queue semantics.** Rust makes eager `drop` easy; the C++ needs 8 frames + current fence + a newer TLAS serial
   (CASE-0003 DRED fault). Encode all three in a ticket that cannot be consumed early.
5. **SBT padding.** A `#[repr(C)]` record with `[u8;32]` is 32 B; the *start* alignment is what DXR checks. Assert
   `addr % 64 == 0` for all three tables at dispatch. Same class: the 64-DWORD root-constant budget (G-buffer 48, hand
   denoiser 48) — emit a compile-time DWORD assert.
6. **Frame-ring coupling.** `currentListSlot % 3` ties `rt` to `gpu`; a mismatch shows as one-frame-stale guides (mild) or
   wrong history (ghosting), never as an error.
7. **Handle validation.** `rt_gbuffer.cpp:884` reinterpret_casts a `jlong`; keep an object table or the same layout, or
   water-mask/material handles become wild pointers.
8. **`rebind_own_draw_state` missing in the oracle RT module** (I4): adding it changes the command list, so it needs its
   own image + validation A/B, not a drive-by.
9. **NRC coupling.** `rtActiveTlas`/`rtSceneBounds` exist only for `nrc_gi`; keep them a narrow borrowed view
   (`TlasRef`, `SceneBounds`) so W5 cannot reach into scene internals.

## 11. Defer / keep out
- **`nrc_gi.*` + `nrc_gi_hlsl.h`** — W5 (`redstone-ffx`); only the two accessors are in scope here.
- **rtx_sky / physical atmosphere** — a separate pass, only called from `Dx12RtShadowDriver.java:972-992`. Defer.
- **Shader-pack `type: "raytrace"` passes** — `Dx12ShaderPackRenderer`; the built-in driver stands down when a pack is
  active (`Dx12RtShadowDriver.java:790-803`). Keep out.
- **Composite PS strings in the Java driver** — a consumer contract, not an RT unit; port after `redstone-shaders` owns
  the shader-pack bridge (W3) and keep the R16F/RGBA16F formats stable until then.
- **LOD/far-chunk meshing, entity/particle/held-item RT, per-object motion vectors** — out of scope by PRODUCT §5.
- **`rt_shadow_bytes.h`**, the `.asm/.dxil` scratch files under `native/shaders/`, and `rt_hand_denoise_measure`'s old
  FFX symbol dependency — replace with build-time artifacts and the `redstone-ffx` API.
- **`rtGlassMaskRaster`** — diagnostic-only, CPU O(tris), no depth: port last or leave unported until a consumer exists;
  do not wire it into the shipped path.
