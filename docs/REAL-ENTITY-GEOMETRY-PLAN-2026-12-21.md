# Real entity / block-entity geometry for the path-trace TLAS

**Date:** 2026-12-21  
**Scope:** read-only audit and implementation plan. This document is the only file written by this
audit. No Java, Rust, shader, ABI, instance or configuration file was changed, and no client, GPU
probe, build, deployment or benchmark was run.

**Audit base:** `main` at `913f5ebc2fe5042f3ab6a2839a0da830e2f7e995`. Other work was in flight in
`java-mod/.../Dx12PathTracePass.java` and `renderer/crates/ffx/src/radiance_cache.rs`; neither file
is part of the design below. The lead reported the live capture as `blockEntities=3` and
`heldItems=1`; that is an observation supplied with the assignment, not a log re-read by this
audit. All conclusions about Minecraft 26.4 below were checked against the same deobfuscated client
jar the build uses:
`C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\minecraftMaven\net\minecraft\minecraft-client-deobf\26.4\minecraft-client-deobf-26.4.jar`.

## 1. Decision summary

The current dynamic scene is **not missing one JNI field**; it is missing a geometry pipeline. A
captured object is one world-axis AABB, one instance of one shared 12-triangle cube BLAS, and six
flat-colour hit-attribute records. That shape is already in the main TLAS and is visible to
primary, shadow, GI, reflection and transmission rays. Replacing it requires:

1. capturing **posed world-space triangles** from Minecraft's 26.4 submit/model layer;
2. carrying per-triangle attributes in the existing hit-attribute sidecar;
3. building and retiring real triangle BLAS geometry beside the terrain and cube proxy paths; and
4. suppressing the old box for an object only when a real mesh for that object was accepted.

**Recommended next slice: P-021d, rigid block-entity geometry only, behind an opt-in bring-up
switch.** Capture the final posed cuboids of a small vanilla allowlist (`ChestRenderer`,
`BellRenderer`, `EnchantTableRenderer`), pack them as a bounded world-space triangle snapshot,
build one merged rigid-mesh BLAS and one opaque main-TLAS instance, and shade it with the existing
flat proxy material using the real geometric normal. Do not attempt entity skinning, item textures
or a first-person view model in this slice. The live pose already has three block entities to test,
the models are low-poly and rigid, and a block-entity owner context is unambiguous.

The slice order recommended after that is:

| Order | Slice | Geometry | Why this position |
|---|---|---|---|
| 1 | **P-021d — rigid block-entity geometry** | Final `ModelPart` cuboid polygons, world-space triangle soup | Smallest new pipeline that produces visible silhouette/shadow/reflection changes; no skinning, animation-driven vertex deformation only from the model pose, no first-person semantics. |
| 2 | **P-021e — object albedo atlas and cutout** | Same mesh path, sampled textures | Required before mobs/items look correct instead of flat-tinted; adds one descriptor and an alpha-test contract. |
| 3 | **P-021f — skinned world entities** | Final posed `ModelPart` cuboids from living/humanoid/quadruped models, layers within a per-entity budget | Highest visual coverage, but needs capture budgets, animation churn control and texture/cutout from step 2. |
| 4 | **P-021g — dropped items and third-person held items** | `ItemFeatureRenderer` `BakedQuad` lists under an entity owner | Reuses the rigid BakedQuad extractor; needs the object atlas and multi-item/tint/foil handling. |
| 5 | **P-021h — first-person held item view model** | Final first-person item quads, arms excluded | Must not enter the world TLAS; defer until there is a separate primary/view-model trace path. |
| 6 | **P-021i — real particle quads** | `QuadParticleRenderState` / quad layers, not reflection | Mostly translucent/alpha content; retain the bounded box fallback until cutout/translucent transport is ready. |

The common native path for slices 1–4 is the same: posed CPU triangles -> bounded snapshot ->
dynamic BLAS -> main TLAS instance -> per-triangle hit records. Each slice can therefore fall back
to the existing box without changing transport or descriptor layout again.

## 2. Current state, traced end to end

| Stage | Current implementation | Consequence |
|---|---|---|
| Java capture | `PathTraceEntityCapture.update` (`144–278`) runs from `Dx12RtShadowDriver.tryPathTrace` (`1701–1708`) only while `rt_path_trace=1`. It enumerates entities, loaded block entities, first-person held stacks and particle groups every second rendered frame and packs up to 64 16-float boxes (`85–118`, `639–695`). | Geometry is lost before it leaves Java. Entity bounds are `getBoundingBox()`, block entities are a 1×1×1 cell plus 0.002, particles are their bounding boxes, held items are a camera-basis box. |
| Upload | `upload` (`697–712`) calls `Dx12Native.dx12RtPathTraceSetEntityBoxes`. Native `state.rs::rt_path_trace_set_entity_boxes` (`4169–4202`) caps at `64 * 16` floats and calls `AccelScene::set_entity_proxies`. | The call is made after `dx12RtBuildScene` has already recorded the frame's TLAS, so a new snapshot reaches the TLAS on the **next** build. The box data is also mirrored to `t6` as a diagnostic buffer. |
| Native geometry | `accel.rs::EntityProxy` (`205–280`), `AccelScene::set_entity_proxies` (`736–759`), `rebuild_tlas` (`1187–1351`), `build_cube_blas` (`1383–1481`). One reusable cube BLAS has 24 vertices, 36 indices and 12 triangles; each box is one opaque instance with `cube_instance_transform`. | All dynamic objects are the same shape. Rotations/skinning/actual silhouettes cannot be represented. Every real box change rebuilds the whole main TLAS. |
| Hit attributes | `hit_attributes.rs::ProxyFaceRecord` (`570–607`) and `build_proxy_attribute_payload` (`2040–2068`). Each proxy gets one `PRXY` instance-table entry and six 112 B face records. | The sidecar is already a per-instance, per-primitive attribute channel. It can carry per-triangle data without a new root constant or descriptor. |
| Shader | `rt_path_trace.hlsl::SampleHitAttributes` (`562–637`) maps `PrimitiveIndex() >> 1` to six cube faces, takes its normal from `rec.normal`, and marks `attributes.proxy`. `ResolveProxySurface` (`1309–1328`) uses flat colour, kind-based roughness and emission. `ResolveHitSurface` (`1333–1345`) chooses that branch before block materials. | The shader has no real triangle normals or UV/light interpolation for dynamic content. A mesh record needs a different tag and a direct per-triangle index path. |
| Path-trace bindings | `PathTracePipeline` reserves `t0..t14` and `u0..u10` (`rtpso.rs:70–139`); proxies reuse `t7/t8`; `t6` is not read (`rt_path_trace.hlsl:298–304`). | Real geometry does not need a new descriptor. Textures later do. |

The existing docs are accurate about the limitation: `renderer/docs/P-021b-TLAS-PROXIES.md` and
`renderer/docs/P-021c-BLOCK-ENTITY-HELD-ITEM-PROXIES.md` state that the proxies are still AABBs,
that no skinning/model/quad/texture capture exists, and that a box change rebuilds the main TLAS.
The ABI manifest still carries older "analytic / 32" wording for `dx12RtPathTraceSetEntityBoxes`;
that is already stale before this plan and should not be copied into the new ABI entry.

## 3. What Minecraft 26.4 actually gives us

These are the APIs available in the exact client jar, checked with `javap -p`/`javap -c`. They make
real geometry feasible without reading GPU buffers or hooking the low-level renderer backend.

### 3.1 Submission and coordinate space

* `LevelRenderer.submitEntities` and `submitBlockEntities` pass **camera-relative** coordinates.
  The entity path passes `state.x - camera.x`, `state.y - camera.y`, `state.z - camera.z` to
  `EntityRenderDispatcher.submit`; the block-entity path translates by `blockPos - cameraPos` before
  calling `BlockEntityRenderDispatcher.submit`.
* `EntityRenderDispatcher.submit(S, CameraRenderState, double x, double y, double z, PoseStack,
  SubmitNodeCollector)` adds `getRenderOffset(state)` and translates the stack. Therefore the final
  `PoseStack.Pose`/`Submit.pose()` is already camera-relative but includes the entity interpolation
  and render offset.
* `BlockEntityRenderDispatcher.submit(BlockEntityRenderState, PoseStack, SubmitNodeCollector,
  CameraRenderState)` is the owner boundary for block entities. `BlockEntityRenderState.blockPos`
  and `blockEntityType` are public.

When packing world-space vertices for the native TLAS, add the camera world position from the same
`CameraRenderState.pos` used for the submissions. Do not add the previous frame's uniform camera or
a separately interpolated camera value. This conversion is a correctness requirement, not an
optimisation.

### 3.2 The 26.4 feature records are usable geometry sources

`SubmitNodeStorage` implements the canonical collector methods:

* `submitModel(Model<? super S>, S state, PoseStack, RenderType, light, overlay, tintedColor, UvMapping, outlineColor)`
* `submitBlockModel(PoseStack, RenderType, List<BlockStateModelPart>, int[] tintLayers, light, overlay, tintColor)`
* `submitItem(PoseStack, ItemDisplayContext, light, overlay, outlineColor, int[] tintLayers, ItemQuads, FoilType)`

The convenience overloads used by renderers (including the `SpriteId`/`SpriteGetter` `submitModel`
used by all three proposed allowlist renderers, and the `submitModelPart` overloads) funnel into
these canonical methods. Their back-end records contain exactly what a capture needs:

* `ModelFeatureRenderer.Submit<S>` holds `renderType`, final `pose`, `model`, `state`, light/overlay,
  tinted colour and UV mapping. `ModelFeatureRenderer.prepareModel` is the important point: it copies
  `Submit.pose` into its scratch pose stack, calls `model.setupAnim(state)`, and then calls
  `model.renderToBuffer(...)`. Sampling the model at the `TAIL` of `prepareModel` gets the final
  animated bone transforms without invoking or duplicating `setupAnim` ourselves.
* `BlockModelFeatureRenderer.Submit` holds final `pose`, `modelParts`, `tintLayers`, light/overlay and
  tint colour. Each `BlockStateModelPart` exposes `getQuads(Direction)` (including `null` for
  direction-less quads), whose `BakedQuad`s expose `position0..3`, `packedUV0..3`, `direction()` and
  `materialInfo()`.
* `ItemFeatureRenderer.Submit` holds final `pose`, `ItemDisplayContext`, `quads`
  (`List<BakedQuad>`), `tintLayers`, light/overlay, outline and foil type. The same `BakedQuad`
  accessors apply.
* `FirstPersonHandsAndItemsRenderer.submitHandsWithItems(...)` is the boundary that identifies
  first-person arms/held items; `ItemDisplayContext.firstPerson()` distinguishes first-person item
  quads from world item submissions. This is deliberately **not** part of the first slice.

### 3.3 Model-part geometry

`ModelPart` exposes public `Cube[]`/`Polygon[]` vertex data indirectly through `Cube.polygons`:

* `ModelPart.Cube` has public `minX..maxZ` and `polygons`; each `Polygon` has four
  `ModelPart.Vertex` records and a local normal.
* `ModelPart.Vertex` exposes `x/y/z/u/v`, plus `worldX/worldY/worldZ` (the same coordinates divided by
  16). Use those block-unit values, not raw model pixels.
* `ModelPart.translateAndRotate(PoseStack)` is public and applies part translation, ZYX rotation and
  scale. `ModelPart.visible`, `skipDraw`, `x/y/z`, rotations and scales are public.
* `ModelPart.visit(PoseStack, Visitor)` does **not** check `visible` or `skipDraw`, and its visitor
  does not receive those flags. A correct capture must either filter the visited path and its
  ancestors or, preferably, traverse the tree with the private `cubes`/`children` fields exposed by
  an accessor mixin and mirror `render()`'s visibility/skipDraw checks. Using `visit()` blindly would
  include hidden overlay/baby/adult layers and produce wrong silhouettes.
* `BakedQuad` positions are `Vector3fc`; `packedUV` stores the two float bits in its low/high dword.
  `BakedQuad.MaterialInfo` exposes `sprite`, `layer`, item render types, `tintIndex` and light
  emission. `TextureAtlasSprite.contents().name()` identifies the source texture for the later atlas
  slice.
* A `RenderType` does not expose its texture location publicly; its private `RenderSetup.textures`
  does. Resolve that through a small verified accessor when the texture slice starts, never by
  parsing `RenderType.toString()`.

### 3.4 What is not available or must not be assumed

* There is no generic `EntityRenderer` "give me triangles" callback, no skinned vertex buffer
  returned by `Model`, and no `BlockEntity.getRenderBoundingBox()` in 26.4.
* `ModelFeatureRenderer.prepareModel` is private. `RenderType`'s setup, `ModelPart`'s children/cubes
  and the `ModelFeatureRenderer.Submit` record fields are internals that must be re-verified with
  `javap` on every Minecraft bump.
* A block-entity renderer can submit models, block models, item quads, custom geometry, outlines and
  crumbling overlays. A generic implementation must explicitly select the primary submissions and
  skip overlays/outlines. The recommended first slice uses an allowlist rather than assuming every
  `submit*` call is a complete object.
* Not every renderer uses `ModelFeatureRenderer`: banners/signs/particles/custom geometry require
  separate feature or particle handling. An unsupported renderer must keep its box fallback, not
  disappear.
* The current renderer has only the block atlas and LabPBR sidecar textures. Entity/item/chest
  textures are separate textures and cannot be sampled from `t11` without a new atlas upload.

## 4. Next slice in detail — P-021d: rigid block-entity meshes

### 4.1 Scope and acceptance boundary

**In scope**

* Vanilla block entities rendered through `ModelFeatureRenderer` with a single primary model submit,
  initially allowlisted to the chest family (`ChestRenderer`), bells (`BellRenderer`) and enchanting
  tables (`EnchantTableRenderer`). The allowlist is checked at the owner boundary, before any model
  is accepted; confirm the exact `BlockEntityType` keys against the jar during implementation.
* Final posed model-part cuboids, split into two triangles per polygon, in world space.
* Actual world-space geometric normals, captured UVs, per-triangle tint/emission/light values, kind
  `3` (block entity), and an object ordinal. The first version **does not sample textures or alpha**;
  it continues to shade with the existing flat block-entity proxy material (map-colour tint,
  block-light/15 emission) so the change isolates geometry.
* One merged dynamic BLAS for the accepted rigid snapshot and one world-TLAS instance, visible to
  every existing trace family.
* For every accepted block-entity `BlockPos`, omit its kind-3 box. Unsupported model, budget overflow
  or invalid capture leaves that position's existing box in place.

**Out of scope**

* Entities, skinned/animated mobs, armor/eyes layers, dropped items, third-person or first-person
  held items, particles, signs/banners/custom geometry, textures, cutouts, translucent content,
  per-object BLAS caches and motion vectors. They remain on the current box path.
* No new config key or UI. Use an environment bring-up switch, as the existing `DX12_PT_PROXIES=0`
  control does. Proposed controls: `DX12_PT_RIGID_MESHES=1` opts into the new path,
  `DX12_PT_RIGID_MESHES=0` keeps the exact box path, and `DX12_PT_PROXIES=0` remains the master
  dynamic-geometry off switch. Default the new switch off until the runtime A/B in §4.8 passes;
  after acceptance, enable it only when `rt_path_trace=1`, leaving the shipped profile unchanged.

### 4.2 Java capture path

Add a dedicated render-thread collector, proposed `PathTraceRigidMeshCapture`, with pure geometry
helpers in `PathTraceMeshGeometry`. The hook flow is:

1. **Owner context.** A new `BlockEntitySubmitCaptureMixin` wraps
   `BlockEntityRenderDispatcher.submit(BlockEntityRenderState, PoseStack, SubmitNodeCollector,
   CameraRenderState)` with a try/finally owner stack. Only while `rt_path_trace=1` and
   `DX12_PT_RIGID_MESHES=1`, push a capture owner containing the packed `BlockPos`, the block-entity
   type and camera position. The stack (not a single field) is important if a block-entity renderer
   nests another submission.
2. **Collect submission descriptors.** A new `SubmitNodeStorageCaptureMixin` injects into the
   canonical `submitModel`, `submitBlockModel` and `submitItem` methods. In slice 1 only
   `submitModel` is consumed. At submit time the owner stack is valid; record a pending descriptor
   containing the owner, model identity, model state identity, a `copy()` of `poseStack.last()`,
   `RenderType`, light/overlay and tint. Do **not** call `model.setupAnim` here and do not retain the
   `PoseStack` or model state past the frame.
3. **Capture after the real animation preparation.** A new `ModelFeatureRendererCaptureMixin`
   injects at `TAIL` of the private `prepareModel(Submit<S>)`. At that point `setupAnim` and
   `renderToBuffer` have run and the model is in the exact pose that produced the raster submission.
   Match the `Submit` back to its pending owner descriptor using the fields the record actually
   stores: `model`, `state`, `renderType`, `lightCoords`, `overlayCoords`, `tintedColor`, and equality
   of the copied `pose` matrix. **Do not key only by `state` identity**: chest submission passes a
   boxed `Float`/similar model state that can be shared through Java's boxing cache between distinct
   block entities. The pose/render-type tuple distinguishes them. Consume the pending descriptor once;
   unmatched descriptors are dropped at frame end (culled or overlay-only submissions never reach
   this hook).
4. **Traverse and tessellate.** Traverse the model's visible tree using the accessor mixin. For each
   visible, non-`skipDraw` part: push the submitted pose, call `part.translateAndRotate(poseStack)`,
   and for each cube polygon transform the four `Vertex.worldX/Y/Z` positions by
   `poseStack.last().pose()` into world space. Emit triangles `(0,1,2)` and `(0,2,3)`, with UVs from
   `Vertex.u/v`. Compute the world normal from the transformed triangle cross product and orient it
   using the transformed polygon normal; degenerate triangles are rejected. A polygon winding does
   not need to be globally flipped because the TLAS already disables culling, but the recorded
   normal must stay consistent so `ResolveHitNormal` can face it against the ray.
5. **Commit and pack.** At `PathTraceEntityCapture.update` (after its existing two-frame cadence
   gate), before collecting boxes, call `PathTraceRigidMeshCapture.commitAndUpload(...)`. Group the
   frame's triangles by owner, convert camera-relative vertices to world space with the exact camera
   position, canonicalise to a fixed 1/4096-block grid, sort owners nearest-first using the existing
   `distanceSquared`/BlockPos tie-break, and accept whole owners until either the 32-object or
   4096-triangle cap is reached. Never truncate an object's triangles mid-model: a partly accepted
   object would have a false silhouette. The commit returns the set of accepted packed `BlockPos`.
   Pass that set into `captureBlockEntities` and skip those positions. Rejected/unsupported owners
   remain box proxies.
6. **Upload.** `commitAndUpload` packs one reusable scratch `float[]` and calls the new JNI export;
   it must not allocate a `ByteBuffer` or model object per frame. Both the rigid snapshot and the
   updated boxes are sent from the same `PathTraceEntityCapture.update` call after the frame's TLAS
   build, so they take effect coherently on the next build. Keep the existing one-rendered-frame
   capture lag; moving the whole update before `dx12RtBuildScene` would also require computing the
   camera basis before `writeUniforms`, which is a separate change and not needed for this slice.

All capture code must sit inside a `try/catch(Throwable)` at the mixin boundary, log once and return
to the existing box path. A capture bug must not be able to break `LevelRenderer.render`.

### 4.3 Wire format

New native export, deliberately separate from `dx12RtPathTraceSetEntityBoxes` so old semantics are
not overloaded:

```java
public static native void dx12RtPathTraceSetRigidMeshes(float[] triangles, int count);
```

`count` is the number of triangles, and each triangle is a fixed **24-float / 96-byte record**.
Vertices are world-space, already posed; no index buffer or per-object transform crosses JNI.

| Float offset | Meaning |
|---:|---|
| 0..2 | world `p0.xyz` |
| 3..5 | world `p1.xyz` |
| 6..8 | world `p2.xyz` |
| 9..10 | `uv0.xy` (captured; not sampled in this slice) |
| 11..12 | `uv1.xy` |
| 13..14 | `uv2.xy` |
| 15..17 | linear tint RGB, clamped `[0,1]` |
| 18 | proxy emission (`lightEmission / 15`, clamped `[0,64]` as today) |
| 19 | normalised block light `[0,1]` |
| 20 | normalised sky light `[0,1]` |
| 21 | kind (`3` for block entity in this slice) |
| 22 | object ordinal (diagnostic; integer stored as float, bounded to 2^24) |
| 23 | flags bitset: bit 0 opaque, bit 1 alpha-cutout (reserved for P-021e) |

Native parsing rejects short buffers, non-finite coordinates/UVs, triangles whose world-space area
is below a small epsilon, and non-finite/clamped attribute values. It caps at the shared constants
`RIGID_MESH_TRIANGLE_CAPACITY = 4096`, `RIGID_MESH_TRIANGLE_FLOATS = 24`. The sanitized records are
the geometry source; the parser computes the face normal from `(p1-p0) x (p2-p0)` and drops
degenerate triangles. Java's canonical grid is compared bit-for-bit in native so an unchanged
closed chest does not rebuild every frame.

This is intentionally a triangle soup at the ABI boundary. Native expands it to three unique BLAS
vertices per triangle and sequential `u32` indices `[3t, 3t+1, 3t+2]`. It avoids index topology
sharing, reduces Java complexity, and makes the hit-attribute index exactly `PrimitiveIndex()`.

### 4.4 Native geometry, hit payload and shader

**Native snapshot and BLAS**

* Add `RigidMeshTriangle` / `RigidMeshSnapshot` and `GpuRigidMesh` values in `accel.rs`. Keep a
  `rigid_mesh: Vec<RigidMeshTriangle>` snapshot, upload revision, applied revision, keep-alive age
  and dirty generation on `AccelScene`, parallel to the existing entity-proxy fields.
* `AccelScene::set_rigid_meshes(&mut self, triangles: &[f32], revision: u64) -> bool` mirrors
  `set_entity_proxies`: reset keep-alive on every call, skip unchanged revision, parse and compare
  canonical data, and only on a real change bump the generation and set `tlas_dirty`.
* `AccelScene::build` ages the snapshot like proxies (e.g. `RIGID_MESH_STALE_BUILDS = 90`). When a
  non-empty snapshot needs a new GPU generation, ensure the merged BLAS while the command list is
  open, then build it with the same `CpuGeometry` path as terrain: `R32G32B32_FLOAT` positions,
  stride 12, `R32_UINT` indices, `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` for slice 1,
  `PREFER_FAST_TRACE`, and scratch retired through the existing pending-free gate.
* Reuse the existing `self.retire(...)` gate for the previous `GpuRigidMesh`'s vertex/index/BLAS
  buffers after the new TLAS generation is active. Do not free an old BLAS when a TLAS slot can
  still reference it. `reset()` clears the snapshot, upload revision/generation and forces the next
  capture to reapply.
* `rebuild_tlas` instance order: sorted terrain instances, then proxy instances, then **one**
  rigid-mesh instance when the snapshot has triangles. The rigid instance has identity transform
  (vertices are already world space), the rigid BLAS address, opaque hit group and culling disabled.
  `InstanceID = terrain_count + proxy_count`. Keep it opaque so the existing cutout AnyHit group is
  not reached before alpha is implemented. This single merged BLAS is an explicit first-slice
  simplification: it avoids N per-object BLAS allocations/retirement and N TLAS transform updates.
* Log one milestone line with object count, triangle count, vertex count and queried BLAS size, plus
  a periodic or transition TLAS line:
  `[rt-path-trace] rigid mesh BLAS built: objects=N triangles=T verts=3T blasBytes=...` and
  `TLAS rigid mesh instance: instanceId=... triangles=T ...`.

**Hit-attribute sidecar**

Keep the existing 112 B record and 16 B instance entry. Add
`HIT_ATTRIBUTE_MESH_INSTANCE_TAG = 0x4853454D`, the little-endian ASCII value for `MESH`
(`4D 45 53 48` bytes), mirrored by `RT_PATH_MESH_INSTANCE_TAG` in HLSL and pinned by a CPU/shader
test. Do not reuse `PRXY`.

For a mesh instance the table entry is `first_face = terrain_faces + proxy_face_records`,
`face_count = triangle_count`, `reserved0 = MESH tag`, `reserved1 = 0` (or snapshot generation).
Mesh records follow the proxy records in the same slot's snapshot. `build_proxy_attribute_payload`
becomes a general dynamic-payload builder (or gains a sibling) that appends mesh records in
triangle order. The mesh record uses the same 112 B stride:

| Row | Mesh triangle meaning |
|---|---|
| `uv01` | `uv0.xy, uv1.xy` |
| `uv23` | `uv2.xy, 0, 0` |
| `lightmap01` | `lm0=(block/15, sky/15), lm1` |
| `lightmap23` | `lm2, 0` |
| `brightness` | per-corner brightness `b0,b1,b2,1` (for this slice all 1 except captured values if available) |
| `rgb` | linear tint RGB, `w = emission` |
| `normal` | world triangle normal, `w = kind` |

**Shader**

Extend `HitAttributesSample` with a `bool mesh` (or a small enum) and make
`SampleHitAttributes` branch on `inst.reserved0`:

* terrain: keep `face = PrimitiveIndex() >> 1` and the current four-corner even/odd weighting;
* `PRXY`: keep the current six-face cube branch unchanged;
* `MESH`: use `recordIndex = first_face + PrimitiveIndex()` (no shift), check
  `PrimitiveIndex() < face_count`, use DXR barycentric weights
  `w = (1-b1-b2, b1, b2)` against UVs/light/brightness corners `0,1,2`, copy the per-triangle normal,
  and set `result.mesh = true`.

`ResolveHitSurface` and `PrimaryRRMaterialType` must treat `attributes.mesh` like the flat proxy
branch in this slice (or via a renamed shared `ResolveDynamicSurface` helper) and never look up
block materials or sample `t11` for a mesh. All existing `SampleHitAttributes` call sites already
serve primary, shadow-hit/NEE reflection/transmission and GI bounce vertices; once the tag branch
is in the common sampler, the real mesh is visible to all of them without adding a second trace
call. Verify every site in `rt_path_trace.hlsl` (search results currently include lines 855, 2067,
2092, 2157, 2331, 2395, 2451, 2508, 2572 and 2753). A mesh hit in `AnyHit` is not reachable while
the BLAS is opaque; leave alpha handling to P-021e.

### 4.5 Exact implementation map

**Java**

| File | Work |
|---|---|
| `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceRigidMeshCapture.java` (new) | Thread-local owner stack; pending model-submit table with structural matching; per-frame owner buckets; nearest-first whole-object selection; world-space packing; fixed-grid canonicalisation; upload; accepted `BlockPos` set; one-shot diagnostics and drop counters. |
| `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceMeshGeometry.java` (new) | Pure helpers: visible `ModelPart` traversal via accessor interface; transform/tessellate `Cube` polygons; append a 24-float triangle; decode light coords; validate/clamp; normal construction. This is the unit-testable core. |
| `java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java` | Call `PathTraceRigidMeshCapture.commitAndUpload` under the existing cadence gate; pass accepted `BlockPos` to `captureBlockEntities` (`286–379`) so accepted block entities are not also submitted as boxes; extend the periodic `System.err` line with rigid counts/fallbacks. Keep the box record format and old box path untouched when the switch is off. |
| `java-mod/src/main/java/com/xgdt/dx12/mixin/BlockEntitySubmitCaptureMixin.java` (new) | Push/pop owner around `BlockEntityRenderDispatcher.submit`, gated by `rt_path_trace=1` + new env switch, with `try/finally`. Register in `java-mod/src/main/resources/redstonerender.mixins.json`. |
| `java-mod/src/main/java/com/xgdt/dx12/mixin/SubmitNodeStorageCaptureMixin.java` (new) | Record pending canonical `submitModel` descriptors only while an accepted block-entity owner is active. Do not capture outlines/crumbling overlays/name tags. |
| `java-mod/src/main/java/com/xgdt/dx12/mixin/ModelFeatureRendererCaptureMixin.java` (new) | `@Inject` at `TAIL` of private `prepareModel(ModelFeatureRenderer.Submit<S>)`; match the pending descriptor, capture the final posed model, remove the pending entry. |
| `java-mod/src/main/java/com/xgdt/dx12/mixin/ModelPartAccessorMixin.java` (new) | Accessor for private `ModelPart.children` / `ModelPart.cubes`; public `visible`, `skipDraw`, `translateAndRotate`, `Cube.polygons` and `Vertex.u/v` already exist. |
| `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java` | Declare `dx12RtPathTraceSetRigidMeshes(float[] triangles, int count)` with the 24-float contract in Javadoc. |
| `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceMeshGeometryTest.java` (new) | Pure geometry/transform/visibility/triangle-layout tests; see §4.6. |
| `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceRigidMeshCaptureTest.java` (new) | Packing budget/selection/fallback/owner-matching tests and old `PathTraceEntityCapture` compatibility. |

**Rust / HLSL / ABI**

| File | Work |
|---|---|
| `renderer/crates/rt/src/rtpso.rs` | Add pinned constants `RIGID_MESH_TRIANGLE_FLOATS`, `RIGID_MESH_TRIANGLE_CAPACITY`, equality tests against `accel.rs`. No descriptor/pipeline allocation change in slice 1. |
| `renderer/crates/rt/src/accel.rs` | Snapshot/parse/equality/dirty/expiry; `GpuRigidMesh`; merged BLAS build + retire; TLAS descriptor and instance count; dynamic hit-attribute payload including mesh records; stats/logging; pinning tests. |
| `renderer/crates/rt/src/hit_attributes.rs` | `HIT_ATTRIBUTE_MESH_INSTANCE_TAG`, `HitAttributeInstance::mesh`, `MeshTriangleRecord` encoder and byte-layout tests; update the stale kind list comment while here. |
| `renderer/crates/native/src/state.rs` | Session fields for sanitized rigid floats/revision; `rt_path_trace_set_rigid_meshes`; hand to `AccelScene::set_rigid_meshes` on every call (keep-alive) and clear on session reset as the box path does. |
| `renderer/crates/native/src/bridge.rs`, `renderer/crates/native/src/exports/w4.rs` | JNI float-array read/cap and `Java_..._dx12RtPathTraceSetRigidMeshes` export; no GPU work in the setter. |
| `renderer/crates/shaders/hlsl/rt_path_trace.hlsl` | New tag define and mesh branch in `SampleHitAttributes`; mesh result flag; flat dynamic resolver; ensure primary/NEE/reflection/transmission/bounce paths use the common sampler. |
| `renderer/crates/rt/src/path_trace.rs` | Shader-token tests for `MESH`, direct triangle indexing, three-corner weights and all resolver call sites; existing proxy/terrain contracts retained. |
| `renderer/docs/ABI.md`, `renderer/tools/abi/abi_manifest.json`, `renderer/tools/abi/data/java-signatures.txt` | Add the new export as a reviewed ABI v2 addition with `implemented` status and accurate semantics; regenerate with `python renderer/tools/abi/gen_abi.py`, do not hand-edit the generated doc. Correct the old `dx12RtPathTraceSetEntityBoxes` description if it is still stale in the same ABI change. |

### 4.6 Tests and gates for P-021d

**Java pure/unit tests (no client, no GPU)**

1. `PathTraceMeshGeometryTest`:
   * a known translated/rotated/scaled `ModelPart.Cube` fixture transforms its four local vertices
     to the expected world positions and emits two triangles with the expected winding and
     cross-product normal;
   * `Vertex.worldX/Y/Z` scaling is `/16`, not raw pixel coordinates;
   * an invisible parent, invisible child, `skipDraw` part and degenerate polygon emit no triangles;
   * hidden layers do not leak into the snapshot, and the visible flag is checked at the right part;
   * the 24-float triangle writer puts every channel at the exact offsets in §4.3 and rejects NaN,
     Infinity, negative UV/light cases according to the agreed clamp policy, and zero-area triangles;
   * world conversion adds exactly the camera position once (a camera-relative pose with a non-zero
     camera matches a hand-built world triangle), and fixed-grid canonicalisation makes a closed
     static model stable across repeated capture.
2. `PathTraceRigidMeshCaptureTest`:
   * >32 captured owners or >4096 triangles select nearest-first deterministically and drop whole
     owners; the dropped owner's position is still returned for its box fallback;
   * a >512-triangle owner is rejected whole, not partially packed;
   * accepted positions are excluded from `captureBlockEntities`, while unsupported types remain;
   * two owners with the same cached model-state object but different final poses get separate
     pending descriptors and separate captures;
   * outer owner is restored after a nested submission/exception, and non-block-entity owners never
     enter the snapshot;
   * native scratch is packed contiguously (`count * 24` floats) and an upload with zero accepted
     objects sends the clear path when the previous count was non-zero;
   * switch off (`DX12_PT_RIGID_MESHES=0`) makes every public entry point a no-op and keeps the
     existing 10 `PathTraceEntityCaptureTest` contracts green.

**Rust CPU tests (no GPU)**

1. Parser tests in `accel.rs`: reject short/invalid/NaN/degenerate records, clamp tint/emission and
   light, preserve order; pin the 4096/24 constants against `rtpso.rs` and Java's wire contract in
   the shader-token test.
2. Snapshot tests: identical canonical data does not bump generation or set `tlas_dirty`; bounds,
   tint, emission, kind or object changes do; keep-alive resets expiry; 90 builds without upload
   clears the snapshot and arms one rebuild; `reset()` forces reapply.
3. GPU-layout tests: with a synthetic 2-triangle snapshot, positions are 6 vertices / 18 indices
   (triangles `[0,1,2,3,4,5]`), normals are computed in triangle order, and the TLAS descriptor has
   one rigid instance after terrain+proxies with identity transform, opaque contribution and
   cull-disable. Test proxy-only, terrain+proxy+rigid, rigid-only and empty combinations.
4. Hit-attribute tests: instance table length is terrain + proxies + 1; the mesh entry's
   `first_face`, `face_count` and `MESH` tag bytes are exact; each 112 B record encodes three UV
   pairs, light/brightness, tint/emission, normal/kind at the documented offsets; zero-triangle
   snapshots append nothing.
5. Shader contract tests: `RT_PATH_MESH_INSTANCE_TAG == 0x4853454D`, direct `PrimitiveIndex()`
   indexing for meshes, three-corner barycentric weights, no `>> 1` on the mesh path, no block
   atlas/LabPBR call for `attributes.mesh`, and the common sampler remains used by all trace
   families. Keep the existing `PRXY` cube tests unchanged.

**Synthetic GPU probe (requires a GPU lease; not part of this read-only audit)**

Add an ignored `path_trace_gpu.rs` case that builds a fresh `AccelScene` with one synthetic rigid
snapshot (an asymmetric, non-axis-aligned two-triangle quad or small box at known world
coordinates) and dispatches the existing path-trace pipeline:

* assert `stats().rigid_mesh_triangles == 2`, the rigid instance count and TLAS active-slot instance
  count;
* count primary pixels/paths against a CPU triangle-intersection oracle, including an off-centre
  silhouette that is not the unit-cube projection;
* cast a secondary ray from a known ground point through the mesh and assert a change in the
  reflected/indirect signal or a shadow count (use the existing probe readback patterns);
* verify the per-triangle normal and UV guide at a sampled hit, and that a `PRXY` scene still hits
  exactly its existing 370 pixels;
* run with validation/DRED enabled and assert no new validation errors or leaked retired buffers
  across a sequence of snapshot changes. This probe is not a substitute for the live A/B.

**Commands for the implementation lane (CPU-only first)**

Run from the repo root with the existing toolchain environment:

```powershell
.\scripts\test-renderer.ps1
cargo test -p redstone-shaders --offline --manifest-path renderer/Cargo.toml
python renderer/tools/abi/gen_abi.py --check
```

For the focused Java test (using the same JDK/Gradle environment as the repository's normal
`java-mod\gradlew.bat` invocation):

```powershell
.\java-mod\gradlew.bat -p java-mod test --offline --no-daemon --tests "com.xgdt.dx12.dx12.PathTraceMeshGeometryTest" --tests "com.xgdt.dx12.dx12.PathTraceRigidMeshCaptureTest"
```

Additionally compile the ignored GPU probe with `cargo test -p redstone-rt --test path_trace_gpu
--no-run --offline`, and run it only under the normal factory/GPU lease. Do not run a new client
or deploy from the implementation lane without the owner's window.

### 4.7 Budgets, memory and cadence

First-slice caps, chosen to cover all live block entities with a large safety margin while keeping
the update bounded:

| Constant | Value | Rationale |
|---|---:|---|
| `MAX_RIGID_OBJECTS` / native object capacity | 32 | Same order as the existing block-entity bucket, but a real model is not one box; whole owners are dropped nearest-last. |
| `MAX_RIGID_TRIANGLES_PER_OBJECT` | 512 | A chest/book/bell model is tens to low hundreds of cuboid triangles; oversized/modded models fall back to boxes. |
| `MAX_RIGID_TRIANGLES` | 4096 | A few dozen ordinary block entities fit; protects TLAS rebuild and attribute memory. |
| wire floats/triangle | 24 (96 B) | One unbranched float-array upload; no per-frame object allocation. |

At the full 4096-triangle cap the fixed active inputs are 4096 × 3 × 12 = **147,456 B** of
positions, 4096 × 3 × 4 = **49,152 B** of indices, and **458,752 B** of 112 B hit records per TLAS
slot. With the 4-slot TLAS ring the extra hit-attribute data capacity can reach roughly 1.8 MiB
once per-slot buffers grow (plus one current and one retired mesh buffer). The real BLAS size is
whatever `GetRaytracingAccelerationStructurePrebuildInfo` reports; log it instead of assuming the
cube BLAS's 5,820 B scale. The native snapshot itself is at most 393,216 B of floats. All counts
must be asserted/pinned in tests, and `dx12RtStats` should expose rigid object/triangle/instance
counts (or a dedicated diagnostics line) so a live session can prove they stay bounded.

Cadence:

* Capture is render-thread only. `setupAnim`/`translateAndRotate`/`renderToBuffer` mutate shared
  model objects and must never run on a worker. Any later "async capture" should mean copying an
  immutable primitive snapshot to a worker for packing/upload, not accessing render states off
  thread.
* Native setter is plain CPU storage under the bridge mutex; D3D12 BLAS/TLAS work remains in
  `dx12RtBuildScene` on the render thread.
* The existing two-frame update cadence is acceptable for P-021d. A static closed chest will not
  dirty the BLAS; an animated/open chest can dirty it up to ~30 Hz. Measure both. If animated
  block entities become common, the follow-up is per-object BLAS caching/refit, not a larger
  merged rebuild every frame.

### 4.8 Runtime A/B and acceptance (owner-run, not run in this audit)

The live client and client lease remain owned by the lead. No worker should launch, stop, deploy or
GPU-test from this plan. Once the implementation is landed on a candidate branch and the owner has
a client window, run a fixed-pose, paired A/B:

1. Use a fixed world/time/weather and a fixed camera looking at a chest (or bell/enchanting table)
   at ~2–4 blocks, with the block entity visible and a ground shadow and a reflective/water surface
   in frame if available. Keep the same resource pack and resolution. `rt_path_trace=1`; preserve
   the shipped profile for everything else.
2. Arm A (control): `DX12_PT_RIGID_MESHES=0` (exact current 64-box path). Capture the normal
   path-trace preview and, if the current preview is carrier-modulated by the in-flight
   `Dx12PathTracePass`, also capture a carrier-independent debug/full-primary signal so the
   silhouette is not judged through the raster entity carrier. Coordinate the chosen signal with
   the `Dx12PathTracePass` owner.
3. Arm B: `DX12_PT_RIGID_MESHES=1`. Logs must show the Java rigid count and accepted triangle count,
   the native rigid BLAS build line with `verts=3T`, and a TLAS line with one rigid instance plus
   the terrain/proxy counts. Arm A must show zero rigid instances and unchanged box counts.
4. Record: (a) primary silhouette difference in the chest-instance pixels against the box and
   against a CPU projection of the captured world triangles; (b) a shadow silhouette / secondary
   ray change behind or reflected from the model; (c) image-mean/region pixel deltas, not a verbal
   "looks right"; (d) `dx12RtStats` / frame-time for a closed static chest and for an open/animating
   chest over enough steady-state samples to cover rebuilds; (e) old box-proxy, cutout, water and
   terrain checks from the repository protocol. The existing "no regression" lines in
   `AGENTS.md` apply verbatim; the new mechanism is not accepted if it only appears in a synthetic
   probe.
5. Pre-register the performance gate before the run. A reasonable first gate is no steady-state
   mean GPU frame-time regression above 0.5 ms (or 1.5%, whichever the harness can resolve) on the
   closed-chest pose, and no unbounded growth in rigid counters or pending frees over a 600-build
   run. If the open-chest case exceeds the gate, keep the switch off and add per-object
   caching/throttling before enabling it.
6. Toggle the switch off with a chest in view and confirm the old box returns within the existing
   keep-alive window (or immediately on the next clear upload), with no duplicate geometry and no
   stale BLAS reference. Repeat with an unsupported block entity (sign/banner) to prove its box
   fallback remains.

**Acceptance criteria for the slice**

* Mechanism: Java `rigidMeshes=... rigidTriangles=... rigidDropped=...`; native BLAS/TLAS lines;
  one rigid instance, correct triangle count, no capture-failure warnings.
* Effect: an asymmetric mesh silhouette/shadow/reflection differs from the unit cube at the fixed
  pose in a direction matching the CPU-projected captured mesh; the old box for the same object is
  absent. A zero- or tiny-delta result is a failed visual acceptance even if tests pass.
* No regression: flag-off path is unchanged; all existing proxy/terrain/water/cutout tests remain
  green; validation/DRED clean; static-chest steady-state performance within the pre-registered
  budget; client stays in-world and config restored by the owner.

## 5. Later slices — what changes next

### 5.1 P-021e: real object textures and alpha cutout

Geometry-only flat tint is an intermediate step. The next slice should add a dedicated object
albedo atlas, independent of the block atlas:

* Java builds a small tightly packed RGBA8 atlas from the captured source textures. Resolve a
  `BakedQuad`'s texture with `materialInfo().sprite().contents().name()`; for `ModelPart` renders
  resolve the texture behind `RenderType` through a verified `RenderSetup.textures` accessor. Use
  the resource manager/NativeImage path already used by `LabPbrAtlasLoader`, rebuild on
  atlas/resource-manager identity changes, and upload once per generation.
* Keep original local UVs normalized, then remap each captured UV into its new atlas region. For
  `BakedQuad`s whose packed UVs already include a stitched-sprite rectangle, rebase through
  `TextureAtlasSprite.getU0/U1/V0/V1` before packing; never assume the item/block atlas UV is a
  direct texture coordinate.
* Add a pipeline-owned `t15` object albedo texture and a bound-bit in an existing root-constant
  flags word (a new bit in `LabPbrAtlasFlags` is enough; no new cbuffer needed). This shifts the UAV
  descriptor base from 15 to 16: update `rtpso.rs::PATH_TRACE_SRV_COUNT`,
  `PATH_TRACE_UAV_BASE`, `PATH_TRACE_DESCRIPTORS`, descriptor tests, `path_trace.rs` binding and
  the RTPSO-ready log. Add `Texture2D<float4> ObjectAlbedoAtlas : register(t15)` with the same
  explicit-load/no-sampler convention and reuse `AtlasSrgbToLinear`/manual filtering. Handle
  resource reload/generation with the same invalidate-on-change logic as LabPBR.
* Existing OBJ texture UV orientation is top-left/+v down like Minecraft; pin the UV rebase with a
  known 2×2 colored atlas fixture. Do not assume 16 texels per block for entity textures; the
  footprint-to-mip estimate needs a per-material density/flags field or mip 0/nearest until tuned.
* Alpha: add cutout handling only after the atlas works. Either build cutout meshes as a separate
  non-opaque BLAS using the existing cutout hit group, or give the mesh BLAS an AnyHit and return
  true for opaque records. Extend `CutoutAlphaPasses` to select the object atlas for `MESH` records
  and use Minecraft's cutoff (0.5 for cutout; translucent is a separate transport problem). Add an
  alpha card GPU probe, and keep cutout content on the box fallback until that probe passes.
* Until then, do not enable textured or alpha-dependent models (banners, armor, leaves-containing
  mobs, translucent held items); the current flat-tinted box is less wrong than an opaque solid
  silhouette.

### 5.2 P-021f: skinned world entities

The feasibility answer is **yes, without GPU skinning**: 26.4 already poses its CPU `ModelPart`
tree before `renderToBuffer`; capturing after `model.setupAnim(state)` at
`ModelFeatureRenderer.prepareModel` gives final animated bone transforms. For each entity owner
(starting with humanoid/quadruped living renderers), traverse visible parts exactly as in §3.3,
transform each cuboid corner by the part's world pose, and append triangles to that entity's
bucket. The native path does not need weights, joints or a new vertex shader.

Required additions beyond P-021d:

* Wrap `EntityRenderDispatcher.submit(EntityRenderState, CameraRenderState, x,y,z, PoseStack,
  SubmitNodeCollector)` with an owner stack keyed by the render-state identity and entity type;
  exclude the camera entity, invisible/spectator entities, and anything outside the existing
  nearest-first entity radius. World entities are submitted camera-relative exactly like block
  entities, so reuse the same camera-to-world conversion.
* Layer submissions (armor, held items, eyes, cape, equipment) occur under the same entity owner;
  either capture the primary body model only in the first entity pass or give each layer a stable
  layer tag and a per-entity triangle cap. Do not include name tags, outlines, fire overlays or
  crumbling overlays. Check `ModelPart.visible/skipDraw` and part visibility along the ancestor
  chain; children of a hidden parent must not leak.
* Use per-entity nearest-first budgets, e.g. 16–24 entities, 512–768 triangles per entity and a
  total of 8192 triangles, with whole-entity dropping. Capture cadence should be tick/pose driven
  rather than blindly every rendered frame; cap dynamic rebuild/update rate (e.g. 30 Hz) when an
  entity is moving. A static entity's canonical snapshot must not dirty the TLAS.
* Entity textures/cutout from P-021e are a prerequisite for enabling this by default; without them
  a mob is a flat-tinted real silhouette, useful as a debug oracle but not a visual replacement.
  Custom CPU/GPU vertex consumers (dragon, cape, special renderers) are outside the first entity
  allowlist and keep their box.
* Consider per-object BLAS caching and previous transforms only after measured merged-BLAS rebuild
  cost; the existing snapshot design can carry per-triangle object ordinals for that follow-up.

### 5.3 P-021g/P-021h: dropped items and held items

* **World dropped items:** `ItemEntityRenderer` submits `ItemFeatureRenderer` records via
  `submitMultipleFromCount`. Capture its `BakedQuad` lists after the owner context is active, with
  the final pose, display context, tint layers and light. The packed UVs are item-atlas sprite
  coordinates, so use the `TextureAtlasSprite.getU0/U1/V0/V1` rebase in P-021e. Multi-item clusters
  create several submissions; enforce the same whole-object/per-entity triangle budget. Glint,
  enchantment overlays and foil are not opaque base geometry and must not be captured as duplicate
  solids.
* **Third-person held items:** same `ItemFeatureRenderer` path under an entity owner, with
  `displayContext` not first-person; they belong in the world mesh snapshot because they are part
  of the visible entity. First-person is the only exception below.
* **First-person held item/view model:** capture only `ItemFeatureRenderer.Submit` records made
  inside `FirstPersonHandsAndItemsRenderer.submitHandsWithItems(...)` with
  `displayContext.firstPerson()`; exclude arm models, maps, glint and the map-hand path. Do **not**
  add these to the world main TLAS as it exists today. A world TLAS instance would cast a near-field
  sun shadow, be seen by GI/reflection rays and potentially self-occlude the camera—already a
  known limitation of the current camera-basis box. The correct follow-up is either (a) leave the
  first-person item/arm entirely to the raster carrier, or (b) add a separate view-model TLAS/
  primary trace pass with no sun NEE, GI continuation or world reflection and a near-clip guard.
  Until that exists, keep held items as the existing box only if the owner accepts its known
  approximation, or disable that box behind the dynamic master switch for a cleaner view model.

### 5.4 P-021i: particles

Do not extend the current reflective `ParticleGroup` queue into a mesh path. Use the 26.4
`QuadParticleRenderState` / `QuadParticleFeatureRenderer.Submit` data or a dedicated extraction
hook to obtain camera-facing quads, layer atlas/texture identity, UV rect, colour and alpha. Emit
CPU quads with the same triangle wire format, but treat translucent quads as a separate alpha/
transport class; opaque particle sprites can use P-021e cutout. Keep the current bounded box
particles (`kind 2`) until alpha-blended/quads transport is designed. Do not let reflective
enumeration become the source of truth for geometry.

## 6. Risks and mitigations

| Risk | Why it matters here | Mitigation / test |
|---|---|---|
| **Box and mesh double representation** | A successful mesh plus the old kind-3 box gives two overlapping occluders, extra shadows/reflections and biased emission. | Return accepted `BlockPos` from the same committed snapshot that is uploaded and skip those boxes in `captureBlockEntities`; test accepted vs unsupported/overflow; assert TLAS counts and images. |
| **Wrong coordinate space** | 26.4 submissions are camera-relative. Adding no camera, adding the wrong camera, or mixing frames shifts every mesh relative to terrain. | Use the same `CameraRenderState.pos` as the submission; unit-test camera-relative -> world; fixed-pose projection validation against CPU oracle. |
| **Private 26.4 internals** | `prepareModel`, `ModelPart.children/cubes`, `RenderSetup.textures` and record fields can change on a Minecraft bump. A failed mixin could break rendering. | `javap` verification for every target; accessor mixins isolated; `try/catch` around capture; register only in client mixin list; capture failure logs once and leaves boxes intact. |
| **Hidden/duplicate feature submissions** | `ModelPart.visit` ignores `visible`/`skipDraw`; outlines, crumbling overlays, glint and multiple layers could duplicate/expand geometry. | Traverse with visibility checks; only primary canonical `submitModel` in the allowlist; explicitly skip overlay/outline methods; object-level triangle caps; fixture tests. |
| **Pending owner mismatch** | `setupAnim` happens later in the feature phase; boxed/shared model states can collide across objects. | Preserve owner at `SubmitNodeStorage.submitModel` time and match the pending descriptor to `prepareModel` using model/state/renderType/light/tint plus copied pose matrix; remove at `TAIL`; test two same-state/different-pose owners. |
| **Merged-BLAS rebuild churn** | Every moving/animated accepted object changes the one snapshot, forcing BLAS rebuild + main TLAS rebuild. | First allowlist is static/small; unchanged canonical snapshot skips rebuild; measure closed vs open chest; cap objects/triangles; later per-object BLAS cache/refit and throttling. |
| **Budget overflow / modded models** | Huge or malformed models could exhaust BLAS memory, JNI buffer or frame time. Whole-object selection avoids partial silhouettes. | 32 objects, 512 tris/object, 4096 tris total; reject non-finite/degenerate; log drops; dropped positions retain boxes; fuzz parser tests. |
| **Lifetime / retirement** | A rebuilt BLAS/VB/IB may still be referenced by an in-flight TLAS generation; freeing early is a GPU use-after-free. | Reuse `AccelScene::retire`/pending-free gate tied to TLAS serial and frames; reset clears CPU snapshot only then next build removes instance; test snapshot replacement/reset; validation/DRED run. |
| **Textures/alpha not ready** | Flat tinted meshes do not match the raster carrier; opaque BLAS silhouettes for cutout skins/banners look solid and cast wrong holes-free shadows. | Keep P-021d geometry-only with explicit switch; do not enable cutout-dependent content; add P-021e atlas and alpha probe before entity allowlist; fallback boxes. |
| **Entity-specific animation/skinning cost** | Many mobs, armor layers and 20+ Hz animations multiply captures, memory and rebuilds. | Separate P-021f slice, nearest-first entity caps, visible-layer policy, tick/cadence throttling, per-entity whole-object budget; first measure P-021d rebuild cost. |
| **First-person held item in world TLAS** | Near-camera geometry in the world scene produces bogus shadows/GI/reflections and can occlude its own view. | Exclude first-person submissions from world snapshots; require separate primary/view-model trace or leave raster; test first-person capture produces zero world instances. |
| **Float precision / world coordinates** | Vertices are packed as f32 after adding camera position; far-from-origin worlds lose sub-block precision and canonicalisation may not stabilise. | Canonical 1/4096-block grid; use camera-relative + one well-defined world origin conversion; test large camera offsets; document that existing terrain also uses f32 origins. |
| **ABI and documentation drift** | Adding a JNI export changes the frozen count; the existing entity-box docs already say stale things. | Treat as reviewed ABI v2 addition, regenerate manifest/doc/signature snapshot, keep old export signature intact, update stale box semantics in the same change, run `gen_abi.py --check`. |
| **Budget/perf claim without measurement** | BLAS rebuilds are CPU-recorded and GPU-executed; a probe's pixel count does not prove steady-state cost. | Require owner live A/B at steady state, counter/no-growth soak, validation/DRED and pre-registered frame-time gate; keep switch off if the gate fails. |

## 7. Deliberate non-goals for the first pass

* No change to `PathTraceEntityCapture`'s 64-box capacity or 16-float record layout.
* No change to the block atlas/LabPBR descriptors, water TLAS, path-trace payload or SBT layout in
  P-021d.
* No GPU readback of Minecraft's vertex buffers and no dependency on RenderPearl/`Dx12CommandEncoder`
  draw-call interception for the first slice; model/feature records are the stable CPU source.
* No per-object batching/refit, motion vectors, transparency, alpha-to-coverage, skin shading or
  entity physics in P-021d.
* No new user setting or UI. The bring-up environment switch must be removed from the decision
  path (or made a documented internal control) before claiming this is a shipped path feature.

The shortest credible path to a visible result is therefore: implement P-021d with the box fallback
kept intact, prove the real triangle instance and attributes in Rust/HLSL/Java CPU tests, then let
the owner run a fixed-pose chest/bell A/B and decide whether the flat-tint geometry is worth
advancing to the atlas and skinned-entity slices.
