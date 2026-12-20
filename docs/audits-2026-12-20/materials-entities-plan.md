# Materials, entities, and translucency full-path-tracing data-gap audit

Date: 2026-12-20
Scope: read-only static audit at HEAD `8c31d025be67da8769006d5a7955a08e1f5c911b`. No client/GPU runs, no leases, no processes touched. Findings use the repository plus the actual deobfuscated Minecraft 26.4 client jar bytecode and `assets/minecraft/shaders/core/terrain.vsh`. This report is the only file written by this audit.

## Summary

Minecraft 26.4 already puts four-corner atlas UVs, per-face tint/RGB, four per-corner brightness values, four lightmap values, and a baked-quad index in each packed terrain stream. It does **not** put normals, sprite identity, tint index, light emission, or alpha there. The Rust path currently discards everything except positions and indices, then infers normals and looks up block-average materials.

Entities, block entities, particles, and first-person items are not in any TLAS. Only up to 32 primary-ray AABB proxies exist, and normal particle capture is statically broken by an inherited-field reflection lookup. Layer 2 means all TRANSLUCENT geometry, not water: glass is a `blockKey.contains("glass")` flag and is currently unavailable when `rt_path_trace=1` runs without `rt_lighting`/`rtx_lights`, so all translucent hits fall into the water branch. Transport is primary-only, uses a hardcoded +Y normal for water, and cannot see translucency in secondary rays.

The concrete route is:

1. Correct and harden the pure packed-face decode.
2. Carry a parallel per-instance/per-face attribute SRV into an expanded closest-hit payload. DXR supplies only barycentrics, not arbitrary vertex attributes.
3. Bind the real block atlas and LabPBR sidecars.
4. Repair the current proxy slice while adding real dynamic geometry instances via 26.4's submit-node/feature-renderer APIs.
5. Give every translucent face an explicit optical class and real geometric normal before extending dielectric transport into secondary paths.

## Methodology

- Inspected repository sources and docs with read-only tools.
- Decompiled the official deobfuscated Minecraft 26.4 jar (`javap -p -c`), including `com.mojang.blaze3d.vertex.SectionBufferBuilder`, `ChunkSectionLayer`, `TerrainRenderPipelineVariant`, `SectionCompiler`, `SectionCompiler$Results`, `SubmitNodeStorage`, `OrderedSubmitNodeCollector`, entity/block-entity/particle/hand renderers, and model/quad records.
- Read `assets/minecraft/shaders/core/terrain.vsh` and `terrain.fsh` directly from the jar.
- Decoded the embedded 1696 B fixture in `packed_vertex.rs` independently to recover exact RGB, brightness, lightmap, and UV values.
- No GPU/client execution or runtime measurement was performed.

## Findings

### F1. Verified fact — exact Minecraft 26.4 packed terrain layout

In the [minecraft-client-deobf-26.4.jar](../../.gradle/caches/fabric-loom/minecraftMaven/net/minecraft/minecraft-client-deobf/26.4/minecraft-client-deobf-26.4.jar), `assets/minecraft/shaders/core/terrain.vsh` lines 47-82 decodes one 32-byte face as two `uvec4` texels. `SectionBufferBuilder.addQuad` (bytecode offsets 56-139) writes:

- word 0 at +0: `posPacked`;
- color `ARGB.toABGR(color)` at the unaligned offset **+5** (bytes +5..+8), with the 4-byte `brightnessPacked` at +8 overwriting the high byte;
- 64-bit light words at +12;
- `bakedQuadIndex` at +20.

Byte +4 and bytes +24..31 are never written. `terrain.vsh:53-80` therefore reads word 1 as `[ignored byte, R, G, B]` and uses `unpackUnorm(word1).yzw` (bytes +5..+7) multiplied by per-corner brightness. Word 2 bytes are brightness for corners 0..3. The low/high 16-bit halves of word 3 are lightmap coordinates for corners 0/1, and word 4 holds corners 2/3.

`ChunkSectionLayer`/`TerrainRenderPipelineVariant` confirm 32 B face and 128 B baked quad for SOLID, CUTOUT, and TRANSLUCENT. CUTOUT alpha threshold is 0.5; TRANSLUCENT is 0.1.

`SectionBufferBuilder.writeBakedQuad` writes **20 bytes per 32-byte corner**:

- float3 offset at +0;
- `BakedQuad.packedUV(corner)` copied verbatim as a long at +12 (low dword = float `u`, high dword = float `v`).

`build()` appends the de-duplicated baked-quad palette after all face records. Bytes +20..31 of each palette corner are untouched padding, not a semantic marker.

### F2. Verified fact — the Rust decoder is positions-only and its docs under-specify attributes

[packed_vertex.rs:72-110](../../renderer/crates/rt/src/packed_vertex.rs#L72-L110) defines the layout, but `PackedFace::colour/brightness/light` expose only raw words ([packed_vertex.rs:161-234](../../renderer/crates/rt/src/packed_vertex.rs#L161-L234)). `Face` and `BakedQuad` retain no UV/color/light ([packed_vertex.rs:142-151](../../renderer/crates/rt/src/packed_vertex.rs#L142-L151), [279-284](../../renderer/crates/rt/src/packed_vertex.rs#L279-L284)).

[VERTEX-DECODE.md:46-59](../../renderer/docs/VERTEX-DECODE.md#L46-L59) calls +20 a marker and +12 "observed as u,v"; the jar proves +12..19 are the real UV bits and +20 is unwritten padding.

Decoding the embedded 1696 B fixture with the actual layout gives:

- face 0 RGB `(0x77, 0xab, 0x2f)`;
- brightness `[0x33, 0x66, 0x66, 0x33]`;
- lightmap halves `[0xe47c, 0xec70, 0xec60, 0xe45c]`;
- quad 0 UVs exactly `(61/64, 17/64)`, `(61/64, 35/128)`, `(123/128, 35/128)`, `(123/128, 17/64)`.

The current root `rt-section-raw.bin` is a different 1280 B artifact (SHA-256 `90A563FC...`) from the 1696 B fixture (`2dfe3112...`). New tests must pin an explicit fixture rather than assume the root file is that capture.

### F3. Hypothesis/risk with static support — the face/palette scan depends on uninitialized heap bytes

`ByteBufferBuilder.reserve` does not zero memory, and `writeBakedQuad` never writes bytes +20..31. For a palette record whose first float is 0.0 (the fixture has such offsets), `posPacked >> 24 == 0`; `scan_face_count` then treats it as a face only if the garbage word at +20 is below `face_capacity`. The fixture happens to have `0xFFFFFFFF`, but zero-filled or reused memory would make the decoder over-count palette records and reject the section. This was not observed in a live session; it follows directly from the bytecode.

A hardening test should overwrite +4, +24..31 of faces and +20..31 of palette corners with 0x00/0xAA and require identical decode, preferably using an explicit face count from a compile sidecar instead of the sentinel scan.

### F4. Verified fact — terrain BLAS/TLAS/hit payload currently carry positions only

`CpuGeometry` is `positions: Vec<[f32; 3]>` + `indices: Vec<u32>` ([scene.rs:116-123](../../renderer/crates/rt/src/scene.rs#L116-L123)). `RtSection` stores decoded geometry and only mirrors `glass_source` for layer 2 ([scene.rs:125-146](../../renderer/crates/rt/src/scene.rs#L125-L146)).

[accel.rs:1162-1186](../../renderer/crates/rt/src/accel.rs#L1162-L1186) builds one triangle geometry per `(section, layer)` with `DXGI_FORMAT_R32G32B32_FLOAT`, stride 12, and `GEOMETRY_FLAG_OPAQUE`. [accel.rs:1135-1160](../../renderer/crates/rt/src/accel.rs#L1135-L1160) writes identity-rotation + translation-only instance descriptors, `InstanceID = sorted index`, mask 0xFF, hit-group contribution 0.

[rtpso.rs:78-81](../../renderer/crates/rt/src/rtpso.rs#L78-L81) pins an 8-byte payload. `ClosestHit` records only `InstanceID()+1` and `RayTCurrent()` and ignores `BuiltInTriangleIntersectionAttributes` ([rt_path_trace.hlsl:882-887](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L882-L887)). Shading starts from `BlockFaceNormal(P, D)` ([rt_path_trace.hlsl:118-136](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L118-L136)).

### F5. Verified fact — material data is block-average RGB plus coarse flags, not maps

[materials.rs:48-57](../../renderer/crates/rt/src/materials.rs#L48-L57) defines only `(block_id, rgb, flags)` per block and 16³ block-id grids ([materials.rs:160-216](../../renderer/crates/rt/src/materials.rs#L160-L216)).

[BlockMaterialLibrary.java:287-335](../../java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java#L287-L335) loads one default-state block texture by filename prefix, averages it, and normalizes RGB to max=1, so it is chroma, not physical albedo. It ignores block-state variants, tints, and alpha; only scans the `minecraft` namespace ([lines 244-278](../../java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java#L244-L278)). `_s` is averaged only. `_n` is merely a boolean: no normal map is read or sampled.

Flags carry low bits normal/specular/glass/foliage and quantized high bits roughness/metal/emissive ([LabPbrSidecar.java:69-101](../../java-mod/src/main/java/com/xgdt/dx12/dx12/LabPbrSidecar.java#L69-L101)).

The G-buffer uses block RGB, constant roughness 0.70/0.05, and depth-derived normals ([rt_gbuffer.hlsl:253-295](../../renderer/crates/shaders/hlsl/rt_gbuffer.hlsl#L253-L295), [378-383](../../renderer/crates/shaders/hlsl/rt_gbuffer.hlsl#L378-L383)). Path trace consumes the high-bit averages as scalar roughness/metal/emissive heuristics but never samples a texture or applies `FLAG_NORMAL` ([rt_path_trace.hlsl:216-273](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L216-L273)).

### F6. Verified fact — enabling only `rt_path_trace=1` does not populate the LabPBR table or grids

`Dx12Config` defaults `rtxLights=0`, `rtLighting=0`, `rtPathTrace=0` ([Dx12Config.java:230-238](../../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L230-L238)). The driver starts `BlockMaterialLibrary.pushToNative()` only when `rtLighting==1 || rtxLights==1` ([Dx12RtShadowDriver.java:905-914](../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java#L905-L914)), and `Dx12RtScene.uploadMaterialGrid` has the same gate ([Dx12RtScene.java:362-371](../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtScene.java#L362-L371)).

Therefore a path-trace-only session has zero rows/grids: `LookupLabPbrAlbedo` returns false, default material is used, and the glass test at `rt_path_trace.hlsl:633-639` is always false (all layer-2 hits take the water branch).

### F7. Design answer — how UV/normal/material can reach hit shading

DXR triangle hit shaders receive only `BuiltInTriangleIntersectionAttributes` (`float2 barycentrics`); BLAS vertex data cannot carry arbitrary UV/normal/material channels to the shader.

Keep the 12-byte position BLAS and add a parallel `StructuredBuffer`/`ByteAddressBuffer` SRV holding decoded per-face attributes:

- 4 x UV float2;
- per-corner color/brightness/light or compact packed form;
- geometric normal/face direction;
- material/sprite/optical-class IDs.

Add a per-instance table indexed by explicit `InstanceID()`. Expand `PathPayload` (currently 8 B) to carry `instance_plus_one`, `PrimitiveIndex()`, `attr.barycentrics`, and `RayTCurrent()` (fits the 32 B DXR payload budget; e.g. 24 B).

Because indices are synthesized `[0, 1, 2, 2, 3, 0]` per face, primitive `p` maps to face `p >> 1`; even triangle weights map to corners 0,1,2, and odd triangle weights map to corners 2,3,0. Interpolate UV/color in the shading path.

For per-instance hit groups (e.g. alpha-test or material classes), set `InstanceContributionToHitGroupIndex` and extend the single-record SBT. Currently `SbtPlan::build` hardcodes one raygen/miss/hit record ([dxr/rtpso.rs:156-177](../../renderer/crates/rt/src/dxr/rtpso.rs#L156-L177)). An inline `RayQuery` path is the alternative that can read committed barycentrics/instance/primitive directly without enlarging the payload.

### F8. Verified fact — dynamic geometry today is only primary-ray AABB proxies, and two requested filenames do not exist

There is no `Dx12PathTraceEntityCapture.java` and no `PathTraceEntityBoxes` class/symbol in the tracked tree or working tree. The real implementation is:

- [PathTraceEntityCapture.java:27-247](../../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java#L27-L247);
- native `path_trace_entity_boxes` / `PathTracePipeline::entity_boxes` ([rtpso.rs:1164-1187](../../renderer/crates/rt/src/rtpso.rs#L1164-L1187), [state.rs:3718-3724](../../renderer/crates/native/src/state.rs#L3718-L3724));
- HLSL `EntityBoxes : register(t6)`.

It uploads at most 32 boxes (24 entities, remainder particles), every second rendered frame, and skips the camera entity and boxes containing the camera ([PathTraceEntityCapture.java:28-35](../../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java#L28-L35), [62-125](../../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java#L62-L125)). `ItemEntity` only gets a larger AABB; block entities and first-person held items/hand are absent.

HLSL intersects these boxes **only for the primary ray** ([rt_path_trace.hlsl:331-373](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L331-L373)), called at [597-602](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L597-L602). Reflection, refraction, and bounce loops trace only `Scene`, and proxies have no motion or stable ID. `kind` is uploaded but never read by the shader.

### F9. Static defect — particle proxy enumeration cannot work for normal particle groups

[PathTraceEntityCapture.java:152-156](../../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java#L152-L156) calls `value.getClass().getDeclaredField("particles")`.

Actual 26.4 concrete groups (`QuadParticleGroup`, `ItemPickupParticleGroup`, `ElderGuardianParticleGroup`, `NoRenderParticleGroup`) inherit `protected final Queue particles` from `ParticleGroup`; `javap` shows none declares it itself. `Class.getDeclaredField` does not search superclasses, so the first non-null group throws `NoSuchFieldException`. The outer catch sets `particlesDisabled=true` ([lines 190-197](../../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java#L190-L197)), disabling all particle proxies. This is static bytecode evidence, not a live log capture.

Also, `CompiledSectionMesh.getRenderableBlockEntities()` is never consumed by `Dx12RtScene.uploadSection` ([Dx12RtScene.java:235-310](../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtScene.java#L235-L310)). The only geometry mixin is [SectionRenderDispatcherRtGeometryMixin.java:29-49](../../java-mod/src/main/java/com/xgdt/dx12/mixin/SectionRenderDispatcherRtGeometryMixin.java#L29-L49), which only forwards section layer buffers.

### F10. Verified API — real 26.4 capture hooks exist at the submit/render-state boundary

- `BlockEntityRenderDispatcher.submit(S, PoseStack, SubmitNodeCollector, CameraRenderState)` delegates to `BlockEntityRenderer.submit`; `BlockEntityRenderState.blockPos` and `blockEntityType` are public.
- `EntityRenderDispatcher.submit(S, CameraRenderState, double,double,double, PoseStack, SubmitNodeCollector)` receives the entity render state and final pose.
- `SubmitNodeStorage` implements:
  - `submitModel(Model, state, PoseStack, RenderType, light, overlay, color, UvMapping, outlineColor)`;
  - `submitBlockModel(PoseStack, RenderType, List<BlockStateModelPart>, int[], ...)`;
  - `submitItem(PoseStack, ItemDisplayContext, ..., ItemQuads, FoilType)`;
  - `submitQuadParticleGroup(QuadParticleRenderState)`;
  - `submitCustomGeometry`.
- `ModelFeatureRenderer.Submit` stores pose/model/state/renderType/tint; its `prepareModel` calls `model.setupAnim(state)` then `model.renderToBuffer(...)`.
- `ModelPart.visit` exposes `Cube.polygons[]`; each `Polygon` exposes `Vertex[]` with local xyz/uv and a normal.
- `ItemFeatureRenderer.Submit` stores final pose, display context, tint layers, and `List<BakedQuad>`; `ItemFeatureRenderer.prepareMainSubmit` emits them via `putBakedQuad`.
- First-person is `FirstPersonHandsAndItemsRenderer.submitHandsWithItems(float, PoseStack, SubmitNodeCollector, PlayerRenderState, FirstPersonHandsAndItemsRenderState)` plus `ItemDisplayContext.firstPerson()`. It must be tagged/excluded from world TLAS instances.
- Particles expose `QuadParticleRenderState` with `SingleQuadParticle.Layer` carrying atlas location/translucency and `buildLayer(Layer, VertexConsumer)`, or a `ParticleEngine.extract` hook. This is safer than reflective field access.

### F11. Verified fact — translucency classification is a layer/name heuristic, not water/glass truth

`ChunkSectionLayer.byTransparency` maps any `hasTranslucent` block model to TRANSLUCENT, any `hasTransparent` to CUTOUT, else SOLID (`ChunkSectionLayer` bytecode). The layer mixes water, glass, ice, portals, and other translucent blocks.

`scene.rs::collect_glass` misuses the material grid only to collect a CPU glass mask ([scene.rs:468-520](../../renderer/crates/rt/src/scene.rs#L468-L520)). It is a no-depth-test raster mask for legacy `dx12RtGlassMask` ([glass.rs:84-154](../../renderer/crates/rt/src/glass.rs#L84-L154)), not consumed by path trace.

`BlockMaterialLibrary` sets `FLAG_GLASS` solely from `blockKey.contains("glass")` ([BlockMaterialLibrary.java:136-168](../../java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java#L136-L168)); ice and any other non-"glass" translucent block/tint/state become water. `rt_path_trace.hlsl:633-640` uses that flag only after a world-position grid lookup, so absent grid = water for everything.

### F12. Verified fact — dielectric transport is primary-only with geometric approximations

In [rt_path_trace.hlsl:626-759](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L626-L759):

- water uses a hardcoded `(0,1,0)` normal regardless of which face was hit (flowing/side/underwater faces wrong);
- glass uses the block-grid heuristic normal;
- reflection traces only opaque `Scene`;
- transmission traces `WaterScene` for an exit (up to two TIR iterations), then only opaque `Scene`;
- the exit hit is not checked to be the same medium or front face;
- radiance behind glass/water receives only `AddDirect`, with no indirect continuation;
- emitted indirect signals are zero and the function returns.

Opaque bounce loops ([rt_path_trace.hlsl:789-869](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L789-L869)) trace only `Scene`, so secondary GI/reflections cannot see water/glass.

There is no alpha-cutout test anywhere: BLAS geometry is flagged OPAQUE and surface/shadow rays use `RAY_FLAG_FORCE_OPAQUE` ([accel.rs:1168-1171](../../renderer/crates/rt/src/accel.rs#L1168-L1171), [rt_path_trace.hlsl:449-451](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L449-L451), [586-593](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L586-L593), [846-847](../../renderer/crates/shaders/hlsl/rt_path_trace.hlsl#L846-L847)).

### F13. Verified fact — a dry scene cannot dispatch the path tracer

`AccelScene::rebuild_water_tlas` sets `water_tlas_active=None` when no layer-2 sections exist ([accel.rs:852-855](../../renderer/crates/rt/src/accel.rs#L852-L855)), while `path_trace::dispatch` returns `Err(DxrError::NoWaterTlas)` whenever `active_water_tlas()` is None ([path_trace.rs:246-251](../../renderer/crates/rt/src/path_trace.rs#L246-L251)). A scene containing no TRANSLUCENT terrain therefore falls back to hybrid rather than path tracing.

The only supported display output is also still the hybrid-carrier-guided preview: [Dx12PathTracePass.java:23-27](../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java#L23-L27) and [83-125](../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java#L83-L125) multiply the raster scene colour by bounded path-trace gain/tint. This can mask missing path-traced textures, entities, and translucency in visual A/B tests.

### F14. Verified fact — documentation and evidence scope lag the code

[PATH-TRACE-STAGE-C-2026-12-14.md:38-45](../PATH-TRACE-STAGE-C-2026-12-14.md#L38-L45) still says roughness remains 0.70/f0 0.04 and no water/glass transport, while later sections add captures and transport. Sections 12-13 explicitly characterize proxies as not TLAS and zero-entity showroom. [PATH-TRACING-PROTOTYPE-2026-12-14.md:70-78](../PATH-TRACING-PROTOTYPE-2026-12-14.md#L70-L78) accurately describes the initial gaps, but its earlier status paragraphs are historical.

Existing `path_trace_gpu.rs` counts (e.g. 370 proxy pixels) are coverage/sentinel checks, not radiometric/material or populated-entity evidence. No live GPU/client evidence was gathered in this audit.

## Work items

### P-020a — Finish and harden the 26.4 packed-face decoder with full per-face data (P1)

**Files:** `renderer/crates/rt/src/packed_vertex.rs`, `renderer/crates/rt/src/scene.rs`, `renderer/docs/VERTEX-DECODE.md`.

**Change:** Add typed accessors for RGB (word1 bytes 5..7), per-corner brightness bytes, four 16-bit lightmap values, per-corner palette UVs (f32 pair at +12/+16), and computed face normal from the four decoded positions. Carry these on Face/BakedQuad/DecodedSection without reading byte +4 or padding +21..31/+20..31. Stop relying on the palette padding sentinel: accept an explicit face count from compile metadata where available, or harden the scan with validation. Preserve existing positions/index reject rules and water palette splice.

**Acceptance:** Add golden tests against the 1696 B embedded fixture: face0 RGB (0x77,0xab,0x2f), brightness [0x33,0x66,0x66,0x33], lights [0xe47c,0xec70,0xec60,0xe45c], baked=0; quad0 UVs (61/64,17/64), (61/64,35/128), (123/128,35/128), (123/128,17/64). Add a padding-mutation test filling +4/+24..31 and palette +20..31 with 0x00 and 0xAA and requiring identical decode. Run `cargo test -p redstone-rt --lib packed_vertex --manifest-path renderer/Cargo.toml --offline` (and scene/water tests) with exit 0.

**Risk:** The sentinel scan may reject or accept differently once padding is arbitrary; UV orientation/tint space must be pinned against `terrain.vsh`; changes must not alter existing world-space position decode.

### P-020b — Carry terrain hit attributes in a parallel SRV and expanded closest-hit payload (P1)

**Files:** `renderer/crates/rt/src/scene.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/path_trace.rs`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`, `renderer/crates/rt/tests/path_trace_gpu.rs`.

**Change:** Retain decoded per-face attributes per section, upload them to a native-owned SRV alongside each BLAS/instance table, and retire them with the same TLAS generation gate. Bind the attribute buffer in `PathTracePipeline`; expand `PathPayload` from 8 B to include instance, `PrimitiveIndex`, barycentrics, and t. In the path-trace shader interpolate UV/color with the correct even/odd triangle corner mapping, derive/carry face normals, and index material/optical data by face/instance. Keep block-average lookup only as documented fallback when attributes are absent.

**Acceptance:** CPU tests pin payload byte layout and barycentric corner mapping for both triangles. Extend the offscreen GPU probe with a known quad/triangle carrying four distinct UVs/colors: read back a debug UV/normal/material target (or exact diffuse radiance) at pixel centers and assert UV to <=1e-4, geometric normal matches the face including a non-axis-aligned synthetic triangle, and primitive/instance IDs match CPU oracle. Shader catalog test confirms payload fields/attribute SRV; run `cargo test -p redstone-rt --test path_trace_gpu --manifest-path renderer/Cargo.toml --offline` on a leased GPU and require zero validation/DRED errors plus existing primary-count regressions unchanged.

**Risk:** Attribute SRV/instance-table lifetime must not outlive TLAS slots; per-face memory cost; payload must stay within DXR limits; fallback behavior must remain explicit.

### P-020c — Capture BakedQuad sidecar metadata and bind the real block atlas and LabPBR maps (P1)

**Files:** new `SectionBufferBuilder`/`CompiledSectionMesh` mixin, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtScene.java`, `BlockMaterialLibrary.java`, `LabPbrSidecar.java`, `renderer/crates/rt/src/materials.rs`, `renderer/crates/rt/src/gbuffer.rs`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`.

**Change:** Bracket `SectionCompiler.compile` with a thread-local section context and intercept `SectionBufferBuilder.addQuad/addFluidQuad` to record actual layer, face count, and `BakedQuad.materialInfo()` data (sprite/atlas/name, tint index, flags, light emission, direction) aligned with face order/palette indices. Attach the sidecar to `CompiledSectionMesh` and pass it with `Dx12RtScene` uploads. Bind a native-readable copy of the stitched block atlas (and corresponding `_n`/`_s` maps or sprite-indexed arrays) with resource-reload invalidation. Sample base RGB x tint, LabPBR roughness/metal/emissive, normal-map perturbation, and alpha in the path tracer instead of per-block averages. Keep averages only as explicit fallback.

**Acceptance:** Create a hermetic 2x2/known-texel test atlas plus `_s`/`_n` fixture. GPU readback at four hit pixels inside one block must show four different base colors/roughness/metal/emissive values and a shifted reflection from the normal map, proving per-pixel sampling. Assert tint/light emission/sprite ID survive the compile sidecar, block-state variants do not collapse to one average, palette/face counts match, and reload invalidates both CPU metadata and GPU atlas. Add Java sidecar unit tests and Rust/shader contracts; validation clean on GPU probe.

**Risk:** Texture-resource sharing between RenderPearl/Java and native D3D12 is nontrivial; sRGB vs linear, mip/animation state, atlas resizing, and modded namespaces are traps; current scanner only sees `minecraft` textures and ignores block states.

### P-020d — Implement true alpha-cutout hits for CUTOUT terrain and leaves (P1)

**Files:** `renderer/crates/rt/src/accel.rs`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`, `renderer/crates/rt/src/dxr/rtpso.rs`, `renderer/crates/rt/src/rtpso.rs`, terrain capture sidecar/mixin.

**Change:** Do not mark alpha-tested CUTOUT geometry as opaque and do not trace it with `RAY_FLAG_FORCE_OPAQUE`. Bind atlas alpha in an AnyHit shader (cutoff 0.5 per 26.4 CUTOUT variant; translucent uses 0.1) or split opaque/cutout geometry into separate hit groups/instances via `InstanceContributionToHitGroupIndex` and an expanded SBT. Keep shadow and secondary rays alpha-tested.

**Acceptance:** Leaf-card offscreen GPU probe: rays through transparent atlas texels reach the background/object behind (0 hit on card), rays through opaque texels hit and cast a sun/local shadow. Assert alpha cutoff boundary at 0.5, existing opaque geometry counts unchanged, cutout shadow counter >0, validation/DRED clean. Add SBT layout/payload tests if extra hit records are used; preserve 64-byte-aligned table starts.

**Risk:** AnyHit cost on RDNA4; SBT expansion risks breaking existing single-hit-group pipelines; texture sampling/mip alpha and cutout vs translucent classification must match Minecraft.

### P-021a — Repair the existing proxy slice and unblock path-trace-only/dry scenes (P1)

**Files:** `PathTraceEntityCapture.java`, `Dx12RtShadowDriver.java`, `Dx12RtScene.java`, `renderer/crates/rt/src/path_trace.rs`, `renderer/crates/rt/src/accel.rs`.

**Change:** Fix particle enumeration by using `ParticleGroup.class.getDeclaredField("particles")` short-term or removing reflection for an official extraction hook. Include a per-frame/stable-id motion record and refresh on camera/entity motion. Include `rtPathTrace` in material-table push and per-section material-grid gates (and upload grids for already-loaded sections when the flag turns on). Allow dispatch with a valid empty water TLAS (or shader guard) rather than erroring on dry scenes. Add observable counters for entities/particles/boxes uploaded and material lookup success/glass classification. Correct/complement docs claiming 32 boxes always works.

**Acceptance:** Static/unit test for particle snapshot helper and 16-float record packing; controlled GPU probe with opaque only (no layer-2) must log `dispatch ok` instead of `NoWaterTlas`; a populated entity/particle test must log nonzero `entities/particles/boxes` and move-hit pixels by the expected projection delta. Path-trace-only run must log nonzero material rows and grid sections before lookup. Run all existing path-trace CPU tests and ignored GPU probe under lease with zero validation errors.

**Risk:** Reflective access is fragile across MC versions; table/grid push is async and must not race section updates; an empty TLAS must still be a valid bound descriptor; re-enabling config flags after sections compiled needs a grid rescan.

### P-021b — Add real dynamic TLAS instances and capture entities/block entities/held items through 26.4 submit hooks (P1)

**Files:** `renderer/crates/rt/src/scene.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/rt/src/rtpso.rs`, `renderer/crates/rt/src/path_trace.rs`, `Dx12RtScene.java` (or new dynamic capture class), new mixins for `BlockEntityRenderDispatcher`/`EntityRenderDispatcher`/`SubmitNodeStorage`/`FirstPersonHandsAndItemsRenderer`.

**Change:** Extend the scene/accel data model beyond `(section,layer)`/16-block-origin translation to dynamic mesh instances with explicit 3x4 transforms, previous transform for motion, class/instance masks, and unique IDs. Capture typed submissions via `BlockEntityRenderDispatcher.submit`, `EntityRenderDispatcher.submit`, and `SubmitNodeStorage.submitModel/submitBlockModel/submitItem`; build CPU geometry from `ModelPart` polygons/vertices or `BakedQuad` lists with the stored `PoseStack::Pose` and tint/light data. Scope capture with thread-local context around `LevelRenderer`/block-entity dispatcher; tag first-person via `FirstPersonHandsAndItemsRenderer.submitHandsWithItems` or `ItemDisplayContext.firstPerson()` and keep it out of world GI. Budget/cache static BLASes per model and rebuild dynamic pose BLASes at a bounded rate.

**Acceptance:** Offscreen GPU probe with one chest/block-entity model, one mob-like `Model` instance, and one dropped `ItemEntity`: TLAS instance count includes them; primary ray hit IDs classify correctly; a secondary/shadow ray from ground is blocked/reflected by them; translating the instance by known T shifts the hit pixel exactly; previous-vs-current transform produces exact motion; first-person submission produces zero world-TLAS instances. Add Rust CPU tests for dynamic transform descriptors/retire gating and DRED validation on GPU; assert no growth/leak across 120 frames.

**Risk:** Dynamic BLAS rebuild cost and retirement with 4-slot TLAS ring; animated/skinned model topology changes; submit records may duplicate outline/glint layers; collecting first-person arms/items into world GI would be wrong; render-state data is valid only in render thread.

### P-021c — Capture real particle quads via 26.4 particle render state (P2)

**Files:** new mixin for `ParticleEngine.extract` or `QuadParticleRenderState`/`QuadParticleFeatureRenderer`, `PathTraceEntityCapture.java`, `renderer/crates/rt/src/scene.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`.

**Change:** Replace reflective particle group access with capture of `QuadParticleRenderState`/`SingleQuadParticle.Layer` data (or an extracted snapshot hook). Build camera-facing billboard quads from `buildLayer`/`QuadParticleFeatureRenderer.Submit` with atlas location, UV rect/color/alpha, and translucent flag; emit dynamic quad instances or a small dynamic triangle BLAS. Handle opaque/translucent groups; explicitly leave NoRender/ElderGuardian/ItemPickup groups on raster fallback until classified.

**Acceptance:** Deterministic particle-group probe with known texture layer, positions, sizes, colors: captured quad count/UV/color equals source snapshot; primary hit covers expected pixels, a secondary shadow ray is blocked, translucent particle is not classified as water/glass, and particle capture warning counter is zero. Verify no reflective `getDeclaredField` call remains and particle count >0 on a live non-empty particle frame; run GPU probe with validation clean.

**Risk:** `QuadParticleRenderState` fields are private; camera-facing orientation must match vanilla; spawning/despawning and animation can churn dynamic BLASes; 3D particle groups need separate handling.

### P-022a — Add explicit optical-class sidecar, real face normals, and repair primary dielectric transport (P1)

**Files:** `BlockMaterialLibrary.java` / new block-visual capture mixin, `renderer/crates/rt/src/scene.rs`, `renderer/crates/rt/src/materials.rs`, `renderer/crates/rt/src/accel.rs`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`.

**Change:** Capture per-block/per-face optical class from BlockState/fluid/transparency data at mesh compile time (water/fluid, glass/stained glass, ice, other translucent, cutout, opaque) instead of `blockKey.contains("glass")`. Store it with face hit attributes and upload even when `rt_lighting`/`rtx_lights` are off. Use the decoded geometric face normal for every translucent face (remove hardcoded +Y for water; model waves later). Validate exit face belongs to the intended medium/front face, bound TIR/exit iterations, and emit explicit class/lookup counters. Keep current transport fallback gated and documented.

**Acceptance:** Pure classifier tests cover water, flowing water, glass, stained glass, ice, leaves, torch, stone, and assert the class matrix. GPU probe with separate water slab and glass slab (known IOR/Fresnel/absorption) checks primary reflection vs refraction/transmission direction, Fresnel/absorption energy against CPU oracle, and a water side-face normal test; dry scene dispatch succeeds. Client logs show nonzero water and glass counts from `rt_path_trace=1` alone, and a debug raw path output without surface carrier confirms visible refraction/absorption.

**Risk:** Block state/fluid classification needs data available at section compile; transparency by tint/animation; changing normals for all translucent faces can expose mis-oriented winding; finite thickness/edge cases remain.

### P-022b — Extend translucency into secondary paths with bounded medium tracking (P2)

**Files:** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`, `renderer/crates/rt/src/path_trace.rs`, `renderer/crates/rt/tests/path_trace_gpu.rs`.

**Change:** Trace both opaque and translucent TLASes in reflection, refraction, and continuation rays; carry a bounded medium stack (air/water/glass) with IOR/absorption per segment, stochastic Fresnel reflect/transmit selection or deterministic split, proper TIR loops and exit checks, and no double counting. Make indirect bounces continue through transmitted interfaces instead of returning zero indirect signals. Keep caustics/dispersion/embedded emitters as explicit later limits.

**Acceptance:** CPU mirror tests: parallel-slab straight-through direction, Snell/Fresnel values, TIR above/below critical angle, two adjacent media, max-depth termination, and energy conservation bounds. Offscreen GPU reference cases: mirror sees a glass slab and water surface; opaque object behind glass is visible in primary and mirrored secondary; transmission disappears/altered when slab removed; pure path-trace frame (carrier disabled) passes finite/non-negative/energy assertions and reference comparison. Validation/DRED clean; existing dry-scene/opaque probes unchanged.

**Risk:** Medium-state tracking is complex and can explode rays; noise/MIS spikes; identifying the correct exit surface in overlapping panes is ambiguous without per-object IDs; cost may exceed budget until traversal optimization or cap tuning.

## Quick wins

1. Fix particle proxy enumeration by replacing `value.getClass().getDeclaredField("particles")` with `ParticleGroup.class.getDeclaredField("particles")` (or immediately move to `QuadParticleRenderState` capture), and add a required nonzero particle-count check to the next populated probe.
2. Gate `BlockMaterialLibrary.pushToNative()` and `Dx12RtScene.uploadMaterialGrid()` on `rt_path_trace` as well as `rt_lighting`/`rtx_lights`; trigger an existing-section grid rescan on enable. Without this, path-trace-only sessions silently lose all material/glass classification.
3. Remove the hard `NoWaterTlas` dispatch failure: keep a valid zero-instance water TLAS (or guard `TraceRay` in the shader) so dry scenes can path trace.
4. Before rewriting transport, use the decoded face normal for all translucent faces and add per-hit counters for material lookup success, water vs glass classification, and missing attributes. This makes the current fallback/misclassification measurable.
5. Correct the packed-vertex contract/tests and make the decoder independent of uninitialized padding: add exact RGB/brightness/light/UV goldens from the 1696 B fixture and a padding 0x00/0xAA mutation test.
6. Add a pure Java snapshot/record-builder helper for dynamic boxes/meshes (including previous transform) so capture logic is unit-testable without Minecraft and first-person exclusion is explicit.
