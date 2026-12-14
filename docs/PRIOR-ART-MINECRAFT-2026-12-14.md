# Prior art — Minecraft renderer / Java integration (Sodium, Iris, VulkanMod, Nvidium, LumenFX, MMetal, RenderPearl + NeoForge 26.4)

**Date:** 2026-12-14
**Branch:** `swarm/prior-mc` — read-only research; **no client, build, deploy or GPU run**.
**Target:** Minecraft Java 26.4, Fabric loader 0.20.1, Fabric API 0.169.2+26.4 (`java-mod/gradle.properties`).
**Question:** which renderer hookup, render-pass/draw abstraction, chunk-rendering, cloud/water/foliage and
swapchain/present patterns already exist in the ecosystem, which can be reused/adapted, which are
version/API-specific, and what should change in our Java `com.xgdt.dx12` adapter + `bench`.

**Evidence classes** (kept separate throughout):

| Class | Meaning | Where |
|---|---|---|
| **jar** | Verified against the exact 26.4 client jar the build compiles against, with `javap` | `C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\26.4\minecraft-CLIENT-only.jar` |
| **repo** | Verified against this worktree's sources (file:line) | `java-mod/...` |
| **upstream** | Read from the project's own repository/docs on 2026-12-14; URLs below | cited per item |
| **estimate** | Inherited estimate from a repo audit, not re-measured here | `docs/DX12-JAVA-AUDIT.md` |

No performance numbers in this document were measured by this task. The audit's ~7000-draws/frame
figure is quoted only as an **estimate** and is marked as such.

---

## 0. Bottom line — the five findings that matter

1. **Mojang's 26.4 client already ships a D3D12 present path and Java DXGI/D3D12 wrappers.**
   `com.mojang.renderpearl.backend.vulkan.D3D12GpuSurface` implements `GpuSurfaceBackend` and
   `com.mojang.renderpearl.util.dx.{dxgi,d3d12}` wraps `IDXGISwapchain3` / `ID3D12Device` /
   `ID3D12CommandQueue` / `ID3D12Fence` / `ID3D12Resource`. Its fields (`dxgiFactory`, `d3d12Device`,
   `commandQueue`, `fence`, `fenceSharedHandle`, `vkImportedSemaphore`, `dxgiSwapchainImages`,
   `d3dBlitTargets`, `vkImportedImages/Memories`) point at a Vulkan↔D3D12 image import path (imported
   images and memories, DXGI swapchain images, D3D blit targets) with a shared fence + imported semaphore
   ordering the D3D12 present. `available(...)` gates it on device import capabilities. **Consequence:** the 26.4 contract has a first-class DXGI surface
   concept (`GpuSurface#isDXGI`, `GpuDevice#createSurface(..., boolean preferDXGI)`,
   `DeviceFeatures#dxgiSurface`). Our adapter names that flag `vsync`, ignores it, and its self-test
   passes `false` while `isDXGI()` returns true — a semantic mismatch that should be made explicit, not
   a cosmetic one. Mojang's code is proprietary: study, do not copy.
   **Resolved 2026-12-14 (`swarm/mc-surface`):** the boolean is now named `preferDXGI`; the adapter
   records it but a native D3D12 backend always creates a DXGI surface and `isDXGI()` reports `true`
   (the game needs the actual kind for borderless-fullscreen padding). The self-test passes `true`.
   vsync stays in `Configuration.presentMode()`; the advertised modes are the DXGI subset, and the
   Rust product implements the 26.4 present table. See `docs/SURFACE-DXGI-26.4-2026-12-14.md`.

2. **26.4 turned the render pass into a layout with subpasses, load/store flags and an explicit
   viewport; our adapter stubs all three.** 26.4 added `RenderPassLayout` (+`Subpass`), moved
   attachments into `RenderPassDescriptor#attachments()`, added `RenderPassBackend#nextSubpass` and
   `#setViewport`, and added attachment load/store variants (`withAttachmentDontStore`,
   `withAttachmentDontLoadDontStore`). Our encoder reads only `layout.subpass(0)` and only the clear
   value (`Dx12CommandEncoderBackend.java:198-264`), `nextSubpass()` is a one-time warning
   (`Dx12RenderPassBackend.java:209-216`), and `setViewport()` is a one-time warning that leaves the
   viewport at the full attachment (`:196-207`). 26.4 models improved-transparency (Wavelet OIT) as
   three stages — `OitStage.DEPTH_BOUNDS` / `TRANSMITTANCE` / `ACCUMULATE`, each with a
   `RenderPassLayout$Subpass` accessor (`OitStage#subpass()` in the jar) — so **OIT currently renders its
   phases into subpass-0 attachments without a diagnostic**.

3. **The 26.4 draw abstraction exposes multi-draw in both forms, and we implement the weak one.**
   `RenderPassBackend` (jar) now has `multiDrawIndexed(IntBuffer,...)`,
   `multiDrawIndexed(PointerBuffer, IntBuffer, IntBuffer,...)`, `multiDraw(IntBuffer,...)` and
   `multiDraw(IntBuffer, IntBuffer,...)`, plus `drawIndexedIndirect`/`drawIndirect`; `RenderSystem`
   gained `isMultidrawIndirectAvailable`, and `LevelRenderState` gained
   `shouldUseMultiDrawIndirectForTerrain`. Our interleaved overload is a per-entry Java loop of
   `dx12DrawIndexed` JNI calls (`Dx12RenderPassBackend.java:921-929`), the separate form throws
   (`:932-936`), and `DeviceFeatures` advertises both direct-MDI flags `false`
   (`Dx12Device.java:995`). Sodium, VulkanMod and Nvidium all batch terrain at region granularity; our
   in-world path pays one JNI round-trip per draw instead.

4. **Sodium is the terrain architecture to study and the one codebase we must not copy.** Its license is
   **PolyForm Shield 1.0.0** (GitHub reports `NOASSERTION`; the repo's `LICENSE.md` is the Shield text,
   which forbids competing products). Its `DefaultTerrainRenderPasses` keys exactly three passes on
   vanilla `ChunkSectionLayer` (SOLID/CUTOUT/TRANSLUCENT), and the upstream Sodium/Vitrail docs describe
   24–40 B compact vertices, per-pass pipeline memoization, region buffers and async section uploads.
   VulkanMod (LGPL-3.0) supplies the acquire/present/upload state machine; Nvidium (LGPL-3.0) supplies
   region-level GPU culling and mesh-shader tile decode. Adopt the **shape**; reimplement, or comply with
   LGPL if a translation is ever taken.

5. **MMetal (MIT) is the closest sibling project and its invariants map 1:1 onto our open adapter bugs.**
   It replaces presentation from a Fabric mod on top of the same RenderPearl seam: one present per frame,
   render scale applied only to render-target-size reads (never `Window`/`WindowRenderState`), world depth
   captured *before* the first depth clear, `require = 0` / disable-for-the-session failure policy, and a
   temporal-history reset on every GUI-screen transition. All are MIT-licensed and directly actionable.
   Its present-interception (`GlSurface.present` HEAD, cancellable) is the fallback hook if a
   `GpuBackend` registration ever fails.

---

## 1. The 26.4 seam, exactly as the shipped jar defines it

### 1.1 Package split (26.3 migration, still true in 26.4)

NeoForge's 26.3 primer records the move out of Blaze3d into a separate project:

- `com.mojang.renderpearl.api.*` — what the game calls.
- `com.mojang.renderpearl.backend.*` — what a graphics API implements (GL and Vulkan ship).
- `com.mojang.renderpearl.frontend.*` — the validated implementation the game holds.

Upstream: [26.3 primer](https://github.com/neoforged/.github/blob/661686cd9d2fed1900368a9492ce81f11dca5664/primers/26.3/index.md)
(CC-BY-4.0). The same primer records the 26.2→26.3 backend-API churn we already absorbed:
`GpuBackend` moved, `setWindowHints`/`handleWindowCreationErrors` were removed, `createDevice` lost the
`ShaderSource` argument, `GpuDevice` became `FrontendGpuDevice`, `GpuDeviceBackend` moved to
`renderpearl.backend.api`, `STRICT_VALIDATION` and `multiDrawIndirectHasKnownIssues` appeared.

### 1.2 Backend interface surface (jar, `javap -p`)

| Interface | Methods (abridged) | Notes for us |
|---|---|---|
| `backend.api.GpuDeviceBackend` | `createSurface(long, BooleanSupplier, boolean)`, `createCommandEncoder`, `createSampler`, `createTexture/View`, `createBuffer` (size / ByteBuffer), `compilePipeline(CreateInfo) → BackendRenderPipeline.Pending`, `createTimestampQueryPool`, `getDeviceInfo`, `close` | We implement in `Dx12Device` |
| `backend.api.GpuSurfaceBackend` | `isDXGI`, `configure(Configuration)`, `isSuboptimal`, `acquireNextTexture`, `blitFromTexture(CommandEncoderBackend, GpuTextureView)`, `present`, `supportedPresentModes` | We implement in `Dx12GpuSurface` |
| `backend.api.CommandEncoderBackend` | `submit`, `transientMemory`, `createRenderPass(RenderPassDescriptor)`, `submitRenderPass`, clears (colour/depth/stencil), `writeToBuffer`, `copyToBuffer`, `writeToTexture`, `copyBufferToTexture`, `copyTextureToBuffer`, `copyTextureToTexture`, `createFence`, `writeTimestamp` | We implement in `Dx12CommandEncoderBackend` |
| `backend.api.RenderPassBackend` | `nextSubpass`, debug groups, `setPipeline`, `setUniform(int,Object)`, `pushConstants`, `setViewport`, `enableScissor/disableScissor`, `setVertexBuffer`, `setIndexBuffer`, `drawIndexed`, **`multiDrawIndexed` ×2**, `drawIndexedIndirect`, `draw`, **`multiDraw` ×2**, `drawIndirect`, `writeTimestamp` | We implement in `Dx12RenderPassBackend` |
| `backend.api.BackendRenderPipeline` | `isClosed`, `close` | `Dx12CompiledRenderPipeline` implements both pipeline interfaces |
| `api.device.GpuBackend` | `getName`, `loadLibrary`, `unloadLibrary`, `createWindow`, `createDevice(String name, int version, GpuDebugOptions)` | `Dx12Backend` |
| `frontend.FrontendGpuDevice` | wraps backend, adds `createSpvModule`, `strictValidation`, `compilePipeline` validation, profiler | returned to the game by `Dx12Backend#createDevice` |
| `frontend.FrontendGpuSurface` | wraps `GpuSurfaceBackend`; tracks `hasImageAcquired`, `hasBlittedTexture` | our `Dx12GpuSurface#isAcquired()` must stay truthful |

Two frontend details matter for adapter bugs:

- `FrontendGpuDevice` owns one `CommandEncoder` (`private final`) and hands it out from
  `createCommandEncoder()`; the 26.4 game frame calls `createCommandEncoder()` repeatedly
  (`Minecraft.renderFrame` bytecode), and `javap -c` confirms it returns the cached field
  (`getfield encoder; areturn`), so the same encoder/command list is re-entered within a frame.
- `FrontendGpuSurface` enforces `hasBlittedTexture` before `present()`; our surface self-test comment
  already documents the `GpuSurface` wrapper throwing when `clearToRed` bypasses the blit flag.

### 1.3 The 26.4 deltas that hit this adapter (jar + upstream changelog)

Source: [26.4 primer](https://github.com/neoforged/.github/blob/661686cd9d2fed1900368a9492ce81f11dca5664/primers/26.4/index.md)
and [26.4 changelog](https://github.com/neoforged/.github/blob/661686cd9d2fed1900368a9492ce81f11dca5664/primers/26.4/changelog.md)
(CC-BY-4.0), cross-checked by `javap`:

| Change | Evidence | Adapter impact |
|---|---|---|
| `RenderPassLayout` (attachments + subpasses, max 64 attachments / 4 colour / 4 input per subpass), `RenderPassDescriptor(attachments, renderArea)`, `nextSubpass`, `activeSubpass`, load/store attachment variants | jar: `RenderPassLayout`, `RenderPassDescriptor`; primer §Render Pass Layouts; changelog | §0.2: our single-subpass + clear-only path |
| `RenderPassBackend.setViewport` and `nextSubpass` added; `RenderPass#setViewport` | jar; changelog | our no-ops |
| `copyTextureToBuffer` no longer takes a `Runnable` (both API and backend); `clearColorAndDepthTextures` with render-area removed; `clearStencilTexture` added | changelog | our 26.3 callback overloads + callback drain are dead surface; stencil clear warns |
| `GpuDevice#createSurface` boolean = "use DXGI surface as intermediate library"; `GpuSurface#isDXGI`; `DeviceFeatures#dxgiSurface` | changelog; `Minecraft` bytecode passes `options.preferDXGIPresent()` | our `createSurface(..., boolean vsync)` names/ignores it; self-test passes `false` |
| `DeviceLimits#maxColorAttachments` removed; `maxTexelBufferElements` added; `RenderPassLayout#MAX_COLOR_ATTACHMENTS` | changelog; jar `DeviceLimits` | we already pass `maxTexelBufferElements = 2^27` (`Dx12Device.java:993`) |
| `GpuDebugOptions` gains `shaderDebug` and `strictValidation`; `compilePipeline` returns `CompiledRenderPipeline.Pending` | changelog | pass both flags through to native; no `CompletableFuture` at the seam |
| `RenderPipeline` moved to `blaze3d.pipeline`; dynamic pipeline construction (`RenderPipelines#dynamicPipeline`) and OIT pipeline providers | primer; changelog | name-keyed PSO caches are now actively wrong; key by `CreateInfo` |
| Terrain vertex format: position/colour/UV packed into a `usamplerBuffer` offset by `ivec2`; `ChunkSectionLayer#vertexBufferFaceSize` / `#vertexBufferBakedFaceSize`; `MeshData#decodeQuadCentroidsFromPerFaceData`; `PulledFormats` | changelog; jar | the 26.4 packed-face hazard: decode once, never treat as per-vertex float3 |
| Clouds: `clouds.fsh` split (non-OIT / `blit_clouds.fsh` for OIT); `FLAT_CLOUDS` → `clouds`; `OIT_CLOUDS*` removed | changelog; `RenderPipelines#clouds($CloudParameters)` | our cloud-pass audit's descriptor is version-pinned; re-verify on any MC bump |
| Water: `terrain.fsh` takes a `sampler2D` water mask when `CHECK_WATER_MASK`; `rendertype_water_mask.fsh` drops dyn-transforms; `OIT_WATER_MASK` removed | changelog | pipeline key must include the water-mask flag |
| OIT: `OitPipelineSet`/`OitRenderPassProvider` removed; pipelines now built by `RenderPipelines#dynamicPipeline`; `OitStage#subpass` | changelog | our `nextSubpass` no-op directly affects OIT |
| Texture system: `AbstractTexture`/`ReloadableTexture` replaced by `TextureProvider`/`TextureHandle`/`TextureResources` | primer | no adapter code today; relevant if we add texture hooks |
| `ChunkSectionsToRender#render`/`renderGroup`/`renderLayers` take flags (improved fog, clouds-with-improved-fog, wireframe, `OitStage`, water mask submitted) | changelog | our mixin target descriptors will need these flags at the next bump |

### 1.4 The 26.4 frame loop (jar, `Minecraft.renderFrame` bytecode)

Verified order; this is the contract our surface/encoder must satisfy:

1. `windowSurface = device.createSurface(hwnd, window::isValid, options.preferDXGIPresent().get())`
2. `windowSurface.configure(new Configuration(fbWidth, fbHeight, PresentMode.getSupportedVsyncMode(supportedPresentModes(), enableVsync)))`
3. `windowSurface.acquireNextTexture()`
4. `GameRenderer.render()` → world + GUI into the main target
5. `windowSurface.blitFromTexture(device.createCommandEncoder(), mainColorView)`
6. `device.createCommandEncoder().submit()`
7. `windowSurface.present()`

`isDXGI()` is consulted by the game (a branch after surface creation) and included in the
backend-report string (`DXGI, …`). The `preferDXGIPresent` option is the producer of the
`createSurface` boolean — **not** vsync, which is derived from `supportedPresentModes()`.

---

## 2. Project-by-project findings

### 2.1 Sodium — the terrain reference, not a backend

**License:** PolyForm Shield 1.0.0 (`LICENSE.md`) — **no code reuse** (noncompete). Study only.
**Relevant facts (upstream):**

- `DefaultTerrainRenderPasses` keys the three terrain passes on vanilla `ChunkSectionLayer`:
  `SOLID(SOLID,false,false)`, `CUTOUT(CUTOUT,false,true)`, `TRANSLUCENT(TRANSLUCENT,true,true)`
  ([source](https://github.com/CaffeineMC/sodium/blob/dev/common/src/main/java/net/caffeinemc/mods/sodium/client/render/chunk/terrain/DefaultTerrainRenderPasses.java)).
  The constructor is `(ChunkSectionLayer, boolean isTranslucent, boolean allowFragmentDiscard)`, and
  `TerrainRenderPass#getPipeline()` calls the 26.4 `renderType.pipeline(false,false,false,false,null,false)`
  — corroborating the 26.4 `ChunkSectionLayer#pipeline` signature. Our `Dx12RtScene` currently captures
  only SOLID/CUTOUT (audit §5), which is correct for occluders but leaves the translucent layer out of
  the BLAS.
- The compact chunk vertex is four elements (quantised position, colour, UV, one word carrying light +
  material + section index); a pack-visible vertex is 24–40 B, and the renderer's own four elements are
  re-declared at their original offsets when packs append data
  ([Vitrail terrain internals](https://github.com/avpbynf/vitrail-shaders/blob/7a3cdcbe1dfd7e04fb2b3021ee8352d341e7647e/docs/internals/terrain.md), docs reference only).
- The chunk renderer memoises a pipeline **per render pass** in a static map that is never emptied, and a
  pipeline declares the vertex format of the build that created it. Vitrail documents the resulting
  stretched-spike failure when the format changes; this is the exact class of bug our pipeline cache
  avoids only because it keys by `RenderPipeline`/`CreateInfo` identity.
- Sodium 0.9.2 added a shared geometry arena that bakes the compact stride at construction and refuses a
  different width (`Unsupported stride`) — a direct precedent for our "one vertex stride per section
  upload" assumption.
- Sodium's pipeline is not the game's: it is a rendering-engine replacement for terrain, not a
  `GpuBackend`. It cannot be installed behind RenderPearl.

**What to take:** pass key = `(ChunkSectionLayer, isTranslucent, allowFragmentDiscard)`; per-pass pipeline
cache with format in the key; region-sized buffers; async uploads. **What not to take:** any code, and any
assumption that the chunk renderer is ours (PRODUCT §4 already says Sodium owns meshing).

### 2.2 Iris — the shader-pack pass model

**License:** LGPL-3.0 (repo `LICENSE`). Reimplement; do not copy.
**Relevant facts (upstream):**

- Iris's model is program families (`gbuffers_terrain`, `gbuffers_water`, `gbuffers_clouds`, `deferred*`,
  `composite*`, shadow) over a fixed target set (`colortex0-15`, `depthtex0/1/2`, `shadowtex*`,
  `noisetex`), with `RENDERTARGETS`/`DRAWBUFFERS` selecting outputs and `depthtex0` including translucent
  geometry while `depthtex1` excludes it
  ([shaders.properties reference](https://shaders.properties/current/reference/programs/gbuffers/),
  [colortex reference](https://shaders.properties/current/reference/buffers/colortex/)).
- Translucent terrain (`gbuffers_water`) is drawn after the deferred stage and before the first
  `composite` (Iris references; exact placement is pack/stage dependent); pack
  directives (`separateAo`, `oldLighting`, `alphaTestRef`) change the vertex format and the alpha test, not
  just uniforms (Vitrail, [Horizon shader-packs doc](https://codeberg.org/Svartskogen/horizon/blame/commit/e423e570c9195cdb4b1b855b54f587194828d921/docs/shader-packs.md)).
- **Iris 1.12.3 (published 2026-12-05) is "a large rewrite … adding support for running shaders on
  Vulkan"** (Modrinth version changelog, via
  [project versions API](https://api.modrinth.com/v2/project/iris/version)). LumenFX's compatibility
  page independently notes Iris `1.11.x` is the OpenGL path and `1.12.3`'s rewritten Vulkan backend
  "requires separate integration".

**What to take for `Dx12ShaderPackRenderer`:** the program-family/target-set names, `RENDERTARGETS`
aliasing, the `gbuffers_water`-before-`composite` ordering, and the rule that a pack directive can change
the vertex format (so a pack swap must invalidate geometry, not just pipelines). **Version-specific:**
Iris's internals track MC/Sodium versions; its Vulkan rewrite changes the injection surface, so any
compat hook against Iris must be treated as a moving target.

### 2.3 VulkanMod — the swapchain/present reference

**License:** LGPL-3.0 (`xCollateral/VulkanMod`, fork `thr3343/VulkanMod` also LGPL-3.0).
**Read:** `Renderer.java` at commit `60118d30` and `AreaUploadManager.java` at the same commit.

Patterns worth adopting (reimplemented in Rust/native or Java, not copied):

- **N frames in flight:** one command buffer, one `imageAvailable` semaphore, one `renderFinished`
  semaphore and one in-flight fence per frame; `vkWaitForFences` at frame start; reset the fence before
  submit; advance `currentFrame` after successful present.
- **Present-result state machine:** `VK_SUBOPTIMAL_KHR` → schedule swapchain update; `OUT_OF_DATE` →
  recreate; `VK_SUCCESS` → present; present's `OUT_OF_DATE`/`SUBOPTIMAL` → schedule update. A zero-sized
  swapchain sets `skipRendering` and `Minecraft.noRender` instead of throwing.
- **Swapchain recreation:** `waitIdle` → reset command buffers → recreate swapchain → destroy and recreate
  sync objects (semaphores must be unsignaled) → resize per-frame resources → fire resize callbacks →
  reset frame index.
- **Pass abstraction:** `Renderer.beginRendering(RenderPass, Framebuffer)` ends the previous pass when the
  framebuffer changes, supports both a Vulkan render pass and `KHR_dynamic_rendering`.
- **Viewport/scissor convention:** viewport is `(x, height+y, width, -height)` and scissor is
  `(x, framebufferHeight-(y+height), width, height)` — a Vulkan Y-flip convention, but the same
  "viewport is not the scissor" separation our 26.3 workaround had to relearn.
- **Async terrain upload:** `AreaUploadManager` uses a dedicated transfer queue, two frames of recorded
  uploads, a shared staging buffer, a `VkMemoryBarrier` when the same destination buffer is rebound, and
  a fence wait before marking the upload segment ready. This is a cleaner shape than our per-frame
  512 KiB committed staging block churn (audit §2.12).

**Not applicable:** VulkanMod replaces the game renderer (its own chunk renderer, main pass and main
target handling); it is not a RenderPearl backend. Our product deliberately takes the backend seam
instead (`ProductBackends.plan` returns `[DX12]` only).

### 2.4 Nvidium — GPU-driven terrain, mesh-shader decode

**License:** LGPL-3.0.
**Relevant facts (upstream):**

- Nvidium is "an alternate rendering backing for Sodium" that uses NVIDIA mesh/task shaders to cull and
  rasterise huge terrain regions on the GPU; it requires Turing+ and Sodium.
- Its terrain mesh shader uses `layout(local_size_x = 16)`, `layout(triangles, max_vertices=64,
  max_primitives=32)`, `f16` interpolants, a per-vertex `uv_bias_cutoff/tint/addin` block, and
  `decodeVertexPosition(V)` from the packed vertex
  ([mesh.glsl](https://github.com/MCRcortex/nvidium/blob/f94bd41a6872c4abbd16aae1641a1bf58afa0eb8/src/main/resources/assets/nvidium/shaders/terrain/mesh.glsl)).
- The control flow is: region metadata → GPU culling → mesh/task invocation per 16-quad tile → packed
  vertex decode. The README and MC百科 description both frame it as "almost entirely GPU-driven terrain
  geometry culling".

**Relevance:** RDNA4 supports mesh shaders, but our shipped path is `ExecuteIndirect`; Nvidium validates
the **tile/region granularity + packed-vertex decode** design, not the NVIDIA-specific shader. The
`16` quads per invocation and `64/32` mesh limits are also a useful starting point for a future
mesh-shader path on RDNA4.

### 2.5 LumenFX — multi-backend product integration

**License:** MIT (`kltyton/LumenFX`).
**Relevant facts (upstream wiki, 2026-12-14):**

- One unified JAR per MC version + loader; at startup it chooses a backend: explicit user choice wins,
  otherwise an OpenGL-only mod (e.g. Iris) forces GL, otherwise Vulkan if the driver supports it, with
  automatic GL fallback on device-creation failure. On 26.2/26.3 it advertises "deep Renderpearl
  integration with Order-Independent Transparency (OIT) compositing" and "Post-Translucent-Entity
  Depth/Refraction Capture".
- Its scalability section describes a "Centralized VRAM / GPU Resource Pool" that pools transient vertex,
  index, uniform and storage buffers "to avoid per-frame allocations", plus `IrisCompositeStagePlanner`
  for composite-stage planning and HDR handoff.
  ([wiki](https://github.com/kltyton/LumenFX/wiki/Graphics-Backends-and-Compatibility)).

**What to take:** backend-selection policy is a product feature (ours is stricter by design), and the
transient-resource pool + stage planner are the same two gaps our audit already ranks high (§2.12, §2.2).
**Version-specific:** the wiki claims 26.2/26.3, not 26.4; do not assume 26.4 compatibility. Also note
the name collision: a separate Modrinth shader pack called "RenderPearl" is unrelated to Mojang's
RenderPearl API.

### 2.6 MMetal — the closest sibling (backend + upscale + RT on a foreign API)

**License:** MIT (`stoicswe/MMetal`, 2026).
**Read:** `docs/ARCHITECTURE.md` (upstream, 2026-12-14).

This is the most transferable project in the survey because its problem is ours: a Fabric mod drives the
26.3 RenderPearl frame (MMetal's documented target; the same seam survives into 26.4), owns presentation,
upscales, and adds RT on a non-native API.

Verified frame loop (their disassembly, matching our jar order):

```
Minecraft.renderFrame
  configure surface (REAL window size) → acquireNextTexture
  GameRenderer.render → world + GUI into main target
  windowSurface.blitFromTexture(encoder, colorView) → Metal
  windowSurface.present() → single SDL_GL_SwapWindow
```

Invariants they paid for (all directly applicable):

| Invariant | Why it matters to us |
|---|---|
| Render scale applies **only** to the render-target resize reads; `Window.getWidth/Height`, `getGuiScaled*`, `WindowRenderState` stay native | Our `GameRendererRenderScaleMixin` re-derives scale twice; any drift shifts GUI layout and mouse mapping |
| GUI scissor is computed in native pixels, then scaled | Our `GuiRendererScissorClampMixin` exists for the same reason; keep the clamp order |
| The whole frame (world + GUI) is upscaled as one image; a separate full-res GUI target displaced GUI background layers | Our `hud_native=1` path is the exception they abandoned — we need evidence it does not displace layers |
| `present()` must cancel vanilla's present **exactly once** | Our present-path FSR4 fallback can double-present; the audit §2.8 already flags two writers to one frame |
| Depth is cleared by `render3dHud`/`render`; capture world depth **before** the first clear | Our RT driver reads depth during passes, but `Dx12Device`'s debug lightmap path holds a handle across recreates (audit §2.17) |
| Failure policy: wrap every entry point; on fatal error disable for the session, log once, let vanilla present run; `require = 0` where Mojang could refactor | Our mixins are `required:true` + `defaultRequire:1`; one stale descriptor is a hard crash (audit §4) |
| Reset temporal upscaler/motion-blur history when a GUI screen appears/disappears | Our FSR4/AMD FG history is not reset on screen transitions; this is a ghosting bug class |
| Dynamic resolution is a frame-time feedback controller with coarse steps and back-off; size-bound resources are never freed on shrink | Mirrors our `render_scale` + FSR4 preset coupling; our resize path must not leak |

**What to take:** the invariants table, the single-present rule, the depth-capture ordering, the
`require=0` policy, and the present-interception fallback. MIT means the small D3D12-side patterns can be
adapted with attribution; their Metal/IOSurface bridge is Apple-specific and not applicable.

### 2.7 RenderPearl / NeoForge 26.4 — the seam itself

- **Mojang RenderPearl (26.4):** the API/backend/frontend split above; shipped GL and Vulkan backends; on
  Windows the Vulkan backend can present through `D3D12GpuSurface` when `preferDXGIPresent` is on. The
  `com.mojang.renderpearl.util.dx` package is a Java wrapper over DXGI/D3D12 (COM `IUnknown`, `IID`,
  `DXGIFactory5`, `DXGISwapchain3`, `D3D12Device`, `D3D12CommandQueue`, `D3D12Fence`, `D3D12Resource`,
  heap/resource descs). **This is the closest thing to a reference implementation of the DXGI present
  contract, and it is proprietary — use it as a behavioural oracle only.**
- **NeoForge 26.4:** NeoForged publishes the vanilla-class migration primers (26.3 and 26.4) under
  CC-BY-4.0. They are the authoritative *human* description of the RenderPearl deltas, but the jar is
  the machine authority (SPECS.md §authority order). NeoForge does not add a separate renderer backend
  API in these primers; loader ports of backend mods (e.g. VulkanMod NeoForge) fork the mod, not the
  seam.

### 2.8 Custom-backend Fabric mods

- **Fabric Rendering API v1 / Indigo (Apache-2.0):** a per-block-model geometry hook
  (`BlockRenderLayerMap`, `Renderer`, `MeshBuilder`), not a device backend. It is the "custom renderer"
  Fabric actually standardises; a full backend has to go through RenderPearl in 26.x
  ([Fabric rendering draft](https://wiki.fabricmc.net/drafts:rendering)).
- **Canvas:** a separate shader/pipeline mod (its own pack format), historically incompatible with
  OptiFine packs (Iris README). Not a RenderPearl backend.
- **strata (Kotlin, multiversion):** a compatibility layer that mixes an `@Accessor("backend")` into
  `FrontendGpuDevice` to borrow the `GpuDeviceBackend` for terminal Canvas retirement cleanup, with the
  explicit contract "the render-thread caller never retains or replaces the returned backend; ordinary
  frame capture and drawing use the public backend-neutral GPU API"
  ([accessor source](https://github.com/sya-ri/strata/blob/master/runtime/shared/minecraft-fabric/canvas/renderpearl/src/main/kotlin/dev/s7a/strata/runtime/minecraft/fabric/mixin/vulkan/FabricVulkanCanvasDeviceAccessor.kt)).
  This is the ecosystem's answer to "a mod needs the concrete backend for one cleanup call": a mixin
  accessor with a borrow-only contract, not a widening of the public API. If we ever need cross-mod
  backend access, copy that contract shape (license unverified — reference only).

---

## 3. Pattern catalogue — reuse / adapt / reference / avoid

Legend: **A** = adopt (pattern, reimplemented), **R** = reference only, **X** = avoid.

| # | Pattern | Best source | What it does | Verdict | Version-specific? |
|---|---|---|---|---|---|
| 1 | Backend hookup | RenderPearl `PreferredGraphicsApi` (jar) + our mixin | Rewrites the backend list so vanilla's try-loop picks the backend | **A** — ours is the intended seam; keep `[DX12]`-only product rule | 26.3 changed the interface; 26.4 `createDevice(name, version, debug)` |
| 2 | Present interception (fallback) | MMetal `GlSurfaceMixin` | Cancel `present()` HEAD, take over presentation | **R** — only if `GpuBackend` registration fails | Per-version target; `require=0` |
| 3 | Device/capability advertisement | RenderPearl `DeviceFeatures`/`DeviceLimits` (jar) + VulkanMod feature selection | Declare only what is implemented; frontend chooses paths | **A** — currently over/under-stated (MDI flags, `maxDrawIndirectDrawCount=0`) | 26.4 removed `maxColorAttachments` |
| 4 | Render pass abstraction | RenderPearl `RenderPassLayout` (jar) + VulkanMod `RenderPass`/`Framebuffer`/dynamic rendering | Attachments + subpasses + load/store; begin/end on target change | **A** — implement subpass emulation or refuse OIT | 26.4-only shape |
| 5 | Viewport vs scissor | VulkanMod `setViewport`/`setScissor` | Viewport may be a sub-rect; scissor is separate | **A** — our `setViewport` is ignored | Stable API concept; 26.4 added the backend method |
| 6 | Frame pacing / swapchain | VulkanMod `Renderer` | N frames in flight; fences/semaphores; SUBOPTIMAL/OUT_OF_DATE state machine | **A** — port semantics to DXGI (`Present` result, resize, occluded) | Vulkan-specific mechanics; DXGI analogue |
| 7 | Acquire deferral | our `Dx12GpuSurface` P48 | Defer real acquire to blit to overlap previous present wait | **Keep** — this is better than VulkanMod's frame-start acquire for our single-threaded frame | Our code |
| 8 | Async upload | VulkanMod `AreaUploadManager` | Transfer queue, 2 frames, staging buffer, barriers, fences | **A** — replaces per-frame staging churn | Generic; D3D12 copy queue analogue |
| 9 | Terrain passes | Sodium `DefaultTerrainRenderPasses` (PolyForm Shield) | 3 passes keyed on `ChunkSectionLayer`; translucency + fragment-discard flags separate | **R** — no code reuse | Sodium-version-specific |
| 10 | Terrain batching | Sodium regions, Embeddium compute plan, Nvidium tiles | Region buffers + indirect draws + GPU culling | **A** (shape) — MDI isn't optional at 26.4 | Version-specific to each mod |
| 11 | Packed terrain vertex | 26.4 `PulledFormats` + Nvidium `decodeVertexPosition` | 32 B/face packed positions; per-face base + corner offsets | **A** — decode once per section, feed raster + BLAS | 26.4-only layout |
| 12 | Shader-pack pass model | Iris program families/targets; LumenFX stage planner | Ordered passes over named targets; water before composite | **A** (semantics) — our `Dx12ShaderPackRenderer` | Iris 1.12 moved to Vulkan; internals churn |
| 13 | Shader compilation | our `Dx12ShaderCompiler`; Mojang `GlslCompiler` macros | shaderc → SPIR-V → spvc reflection/rebind → HLSL → D3DCompile | **Keep** — already the right shape; add 26.4 macros | Mojang macros are 26.3+ |
| 14 | Pipeline cache | our `CreateInfo`-keyed cache; Sodium's per-pass map | Cache key must include formats, bind table, pass type, pack directives | **A** — extend key for water mask/OIT/wireframe | 26.4 dynamic pipelines |
| 15 | Clouds | 26.4 `RenderPipelines#clouds` (jar) | No vertex layout, QUADS, `CloudFaces` texel buffer, translucent blend, depth write, cull flag | **Keep** — descriptor translation already oracle-conformant (`docs/CLOUD-PASS-DIFFERENCE-2026-12-14.md`) | 26.4 split `clouds`/`blit_clouds` |
| 16 | Water | 26.4 `terrain.fsh` water mask + `ChunkSectionLayer#pipeline` flags | Sampler flag changes the pipeline; OIT water mask removed | **A** — key pipeline on the water-mask flag | 26.4-only flag |
| 17 | Foliage/cutout | Sodium CUTOUT pass; Iris `alphaTestRef` | Cutout is a pass with its own alpha test, not a material sub-case | **A** — verify `CUTOUT` pipeline state per bump | Stable concept |
| 18 | Upscaling/frame gen | our FSR4/AMD FG; MMetal FSR/MetalFX; LumenFX stage planner | Present-path upscale, temporal history, reset on screen change | **Keep + A** — unique product value; add reset/single-present rules | Vendor SDK-specific |
| 19 | Bench/instrumentation | our `Dx12BenchEntrypoint`; VulkanMod `Profiler2` | In-process scenario matrix, steady-state masks, JSONL | **Keep** — add pass/MDI/subpass counters | Our harness |

---

## 4. Our adapter vs the field

Already right (do not regress):

- **Seam:** `Dx12Backend` + `FrontendGpuDevice` is exactly the 26.4 extension point; `ProductBackends.plan`
  + `PreferredGraphicsApiMixin` is the correct "no GL/Vulkan fallback" hookup.
- **Window:** HWND via `SDL_GetWindowProperties("SDL.window.win32.hwnd")`
  (`Dx12Device.java:262-278`) — the 26.3 SDL migration hazard is handled.
- **Present:** DXGI flip-model swapchain, `isDXGI()==true`, deferred acquire (P48), blit-path FSR4 with a
  `blitRanThisFrame` flag to suppress the fallback (the right shape for exactly-once present).
- **HDR:** format/colour-space decided before swapchain creation, pushed from `Dx12Backend.pushHdrConfig`.
- **Limits:** `maxTexelBufferElements = 2^27` and the 26.4 `DeviceLimits` order are already handled
  (`Dx12Device.java:988-995`), which is the `DeviceLimits` field-order hazard from AGENTS.md §6.
- **Bench:** in-process matrix + determinism + steady-state is ahead of anything in the ecosystem survey
  (MMetal has only a hand-driven dynamic-resolution controller).

Gaps, in the same order as §5:

| Capability | Ours | Field reference |
|---|---|---|
| Subpass transitions | no-op (`nextSubpass`) | 26.4 layout/subpass API; VulkanMod `nextSubpass`-equivalent via begin/end |
| Attachment load/store | ignored | 26.4 `withAttachmentDontStore` / `DontLoadDontStore` |
| Viewport | ignored, full attachment | 26.4 `setViewport`; VulkanMod `setViewport`/`setScissor` split |
| Multi-draw (interleaved) | Java loop of JNI `drawIndexed` | Sodium/Embeddium/Nvidium region batching; 26.4 `multiDrawIndexed` |
| Multi-draw (separate) | `UnsupportedOperationException` | 26.4 `multiDrawIndexed(PointerBuffer,...)` |
| Indirect terrain | supported (`drawIndexedIndirect`) but flags advertise direct-MDI false | 26.4 `shouldUseMultiDrawIndirectForTerrain`; `RenderSystem.isMultidrawIndirectAvailable` |
| Surface flag semantics | `createSurface(..., boolean vsync)` ignored; self-test passes `false` | 26.4 boolean is "prefer DXGI"; `Minecraft` passes `options.preferDXGIPresent()` |
| Stencil clear | warning-only | 26.4 `clearStencilTexture` |
| Screenshot callback | 26.3 `copyTextureToBuffer(..., Runnable, ...)` overloads retained | 26.4 removed the callback |
| Transient upload | 512 KiB committed staging block per frame (audit §2.12) | VulkanMod `AreaUploadManager` (2-frame, transfer queue, fence) |
| OIT | not represented | 26.4 stage model (`DEPTH_BOUNDS`/`TRANSMITTANCE`/`ACCUMULATE` → subpass); LumenFX claims OIT compositing |

---

## 5. Prioritized short list of changes to the Java adapter

### P0 — correctness at the 26.4 seam

1. **Implement `setViewport` (or pass the render area as the viewport when that is what vanilla means).**
   `Dx12RenderPassBackend.java:196-207` currently warns once and leaves the raster viewport at the full
   attachment. 26.4 added `RenderPassBackend#setViewport` and `RenderPass#setViewport`; a caller that asks
   for a sub-rect now gets the wrong raster scale. Acceptance: a GUI item-atlas pose renders at the same
   size with the explicit viewport as with the 26.3 render-area/scissor workaround; log line shows
   `viewport=x,y WxH` and the atlas pass still lands on the same rows.
2. **Implement subpass transitions and attachment load/store, or refuse OIT explicitly.**
   `Dx12CommandEncoderBackend.java:198-264` only reads `layout.subpass(0)` and only the clear value;
   `Dx12RenderPassBackend.java:209-216` ignores `nextSubpass`. 26.4's improved transparency is staged
   as `DEPTH_BOUNDS` / `TRANSMITTANCE` / `ACCUMULATE` with one `RenderPassLayout$Subpass` per stage.
   Minimum viable: emulate subpasses by
   ending the native pass and re-opening with the next subpass's attachments + load ops (D3D12 has no
   subpasses), and pass `Attachment.load()/dontStore()` into the native begin-pass flags. If that is too
   large for the current wave, log an explicit `[dx12-java] OIT unsupported` error and force the vanilla
   "improved transparency" option off; silent misrendering is the unacceptable outcome.
3. **Make multi-draw real.** (a) Implement
   `multiDrawIndexed(IntBuffer drawParameters,int instanceCount,int firstInstance,int drawCount)` by
   packing into a reusable `D3D12_DRAW_INDEXED_ARGUMENTS` buffer and issuing one `ExecuteIndirect`, not
   N JNI calls. (b) Implement the `PointerBuffer/IntBuffer/IntBuffer` overload the same way. (c) Advertise
   `multiDrawDirectInterleaved`/`multiDrawDirectSeparate` consistently with the frontend's contract once
   (a)/(b) exist, and set `maxMultiDrawDirectInterleavedDrawCount`/`maxDrawIndirectDrawCount` to real caps;
   use the shipped Vulkan backend's `getDeviceInfo` values as the oracle (open question 3) instead of
   guessing what the flags mean (`Dx12Device.java:993-995` currently say `4096` and `0`). Acceptance:
   in-world `gProfDrawIndexedCalls` drops by the batch factor while the mask series is byte-identical to
   the current per-draw path.

### P1 — 26.4 semantics that are cheap and prevent silent wrongness

4. **Fix `createSurface`/`isDXGI` semantics.** Rename `Dx12Device.createSurface`'s third parameter from
   `vsync` to `preferDXGI` (it is `options.preferDXGIPresent()` in `Minecraft` bytecode), document that a
   native D3D12 backend always uses DXGI and ignores the preference, and make the self-test pass `true`
   so it exercises the game's real value. Keep `isDXGI()==true`.
5. **Delete the 26.3-only surface:** `copyTextureToBuffer` `Runnable` overloads + callback drain
   (`Dx12CommandEncoderBackend.java:551-570`, `:798`) and the dead `clearColorAndDepthTextures` render-area
   overload. Replace the `clearStencilTexture` warning (`:466`) with a real clear (D3D12 has
   `ClearDepthStencilView` with stencil-only).
6. **Add the 26.4 pipeline key inputs.** `ChunkSectionLayer#pipeline` now takes improved-fog,
   clouds-with-improved-fog, wireframe, `OitStage` and "water mask submitted"; `terrain.fsh` branches on
   `CHECK_WATER_MASK`. Any name-keyed PSO cache (shader-pack paths, audit §2.22) must include these flags.
   Acceptance: water pose shows the `WaterMaskSampler` table and zero `setUniform … out of range`
   (already the AGENTS.md no-regression line).
7. **Reset temporal history on screen transitions.** Mirror MMetal: when
   `Minecraft.gui.screen()` appears/disappears, set the FSR4/AMD FG reset flag and skip the FG blend for
   one frame. This is a small, testable ghosting fix.

### P2 — performance/maintainability

8. **Replace per-frame staging churn with a two-frame upload manager** shaped like VulkanMod's
   `AreaUploadManager`: one staging block per frame, fence before rotate, barrier when reusing a
   destination buffer. Kills the 512 KiB `CreateCommittedResource`/destroy per frame (audit §2.12) and the
   unreachable pool code.
9. **Shader compiler:** add the 26.4 macros (`RENDERPEARL_DEPTH_IS_ZERO_TO_ONE`,
   `RENDERPEARL_EXPLICIT_DEPTH_INVARIANCE`, `RENDERPEARL_INSTANCE_INDEX_INCLUDES_BASE_INSTANCE`) and the
   26.3 `#include` rename to the GLSL glue; keep `SpvModule` reflection-driven binding (no name guessing).
10. **Bench:** add per-pass counters that make the above observable — subpass index, viewport rect,
    MDI batch count, water-mask flag, OIT stage, and `shouldUseMultiDrawIndirectForTerrain` — into the
    existing JSONL row. The harness already has the steady-state/determinism contract; these fields make
    26.4 regressions attributable without a capture.

---

## 6. What is genuinely unique to this project

1. **A native D3D12 `GpuBackend` behind RenderPearl.** No surveyed project ships one for MC; Mojang's
   `D3D12GpuSurface` is only a Vulkan-backend present interop, and VulkanMod/GL replacements bypass the
   seam entirely.
2. **Product-level single-backend refusal** (`ProductBackends.plan` = `[DX12]`, RDNA4 gate, no GL/Vulkan
   fallback). LumenFX does the opposite (opportunistic backend selection + fallback); our refusal is a
   deliberate product rule, not a limitation to "fix".
3. **In-process DXR path**: hardware RT shadows/GI/reflections, AMD Ray Regeneration, NRC radiance cache,
   hand denoise, all driven from the Java frame without a separate game. No surveyed mod does D3D12 RT.
4. **BLAS/TLAS from vanilla section geometry**, including the 26.4 packed-face decode and the
   `SectionRenderDispatcherRtGeometryMixin` capture path.
5. **FSR 4 + AMD Frame Generation + HDR10 in one swapchain**, including the blit-path FSR4 ownership flag
   and the FFX frame-interpolation swapchain replacement — a combination no upstream mod has.
6. **Vanilla shader-pack chain on D3D12** (`Dx12ShaderPackRenderer` + `Dx12IntermediaryShaderModule`
   GLSL→SPIR-V→HLSL), independent of Iris.
7. **The bench harness**: scenario matrix, deterministic world/time/pose, steady-state masks, JSONL and a
   1e-3 determinism bound, run in-process. MMetal's dynamic-resolution controller is the only comparable
   feedback loop found, and it is single-metric.
8. **The Rust-rewrite ABI contract** (197 natives / 199 exports, parity gates) with the C++ tree frozen as
   an oracle — an internal engineering asset with no external equivalent in the survey.

---

## 7. Licensing / provenance (keep this table with any code that cites the survey)

| Source | License | Reuse decision | Citation |
|---|---|---|---|
| Minecraft 26.4 client jar / RenderPearl | Mojang proprietary (EULA) | **No code copy**; API use + behavioural oracle only | `~/.gradle/caches/fabric-loom/26.4/minecraft-CLIENT-only.jar` |
| NeoForge 26.x primers | CC-BY-4.0 | Cite; quote short excerpts with attribution | [26.3](https://github.com/neoforged/.github/blob/661686cd9d2fed1900368a9492ce81f11dca5664/primers/26.3/index.md), [26.4](https://github.com/neoforged/.github/blob/661686cd9d2fed1900368a9492ce81f11dca5664/primers/26.4/index.md) |
| Sodium | PolyForm Shield 1.0.0 (noncompete) | **No reuse**; read-only ideas | [LICENSE.md](https://github.com/CaffeineMC/sodium/blob/dev/LICENSE.md) |
| Iris | LGPL-3.0 | Reimplement; if translated, LGPL obligations | [LICENSE](https://github.com/IrisShaders/Iris/blob/1.21.1/LICENSE) |
| VulkanMod | LGPL-3.0 | Reference; reimplement (native Rust) or comply | [xCollateral/VulkanMod](https://github.com/xCollateral/VulkanMod) |
| Nvidium | LGPL-3.0 | Reference; reimplement | [MCRcortex/nvidium](https://github.com/MCRcortex/nvidium) |
| LumenFX | MIT | Adaptable with notice | [LICENSE](https://github.com/kltyton/LumenFX/blob/main/LICENSE) |
| MMetal | MIT | Adaptable with notice | [LICENSE](https://github.com/stoicswe/MMetal/blob/main/LICENSE) |
| Fabric API / Indigo | Apache-2.0 | Adaptable with notice | [fabric](https://github.com/FabricMC/fabric) |
| Vitrail docs, Horizon docs, Embeddium plan, strata accessor | not verified in this pass | **Reference only**; do not copy until the license is checked | links in §2 |

Rule for this repo (AGENTS.md §2.9): every adopted pattern gets its URL/commit + license recorded next to
the code that uses it; translation from C++/Java to Rust is expected, but a copied file is not.

---

## 8. Open questions — and what would settle each

1. **Does default 26.4 gameplay (non-OIT) ever create a multi-subpass layout?** Instrument
   `Dx12CommandEncoderBackend.createRenderPass` to log `layout.subpasses().size()` and the attachment
   count for one in-world session. If `>1` appears without the improved-transparency option, P0-2 is
   urgent, not conditional.
2. **What exactly does `Minecraft` branch on after `surface.isDXGI()`?** **Resolved:** `javap -c`
   shows `window.setNeedsBorderlessFullscreenPadding(Util.getPlatform()==WINDOWS && !surface.isDXGI())`
   immediately after `createSurface`, and `isDXGI()` also feeds the F3 system report. It does not
   change acquire/blit. See `docs/SURFACE-DXGI-26.4-2026-12-14.md` §1.
3. **What does the shipped Vulkan backend advertise for `DeviceFeatures`/`DeviceLimits`?** Instantiate the
   GL/Vulkan backend path (or `javap -c` its `getDeviceInfo`) and compare `maxMultiDrawDirectInterleavedDrawCount`
   and `maxDrawIndirectDrawCount`. Gives the canonical values rather than our guessed `4096/0`.
4. **Is `preferDXGIPresent` honoured anywhere besides the surface choice?** **Resolved:** the only
   `Minecraft` reference is the `createSurface` argument, and it is gated by
   `DeviceFeatures.dxgiSurface()`. `enableVsync` is read separately in `renderFrame` for
   `PresentMode.getSupportedVsyncMode`; disabling the preference does not change acquire/present on
   this D3D12 path.
5. **Iris 1.12.3's Vulkan path:** does it build on RenderPearl or bypass it? Reading Iris's
   `IrisRenderingPipeline`/Vulkan mixins (LGPL, read-only) would tell us whether a future Iris-installed
   session can coexist with our backend.
6. **LumenFX 26.4 status:** its wiki documents 26.2/26.3; confirm whether its 26.4 build exists and which
   backend it selects on Windows. Settles whether its stage planner is usable as a compatibility reference.
7. **NeoForge loader differences:** the primers are vanilla-class only; if a NeoForge port ever matters,
   check whether NeoForge's `RenderFrameEvent`/pipeline registration adds a second seam. (Not needed for
   the current Fabric product.)

---

## Appendix A — commands used (reproducible)

```powershell
$jar='C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\26.4\minecraft-CLIENT-only.jar'
$javap='C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2\bin\javap.exe'
& $javap -cp $jar -p com.mojang.renderpearl.backend.api.RenderPassBackend
& $javap -cp $jar -p com.mojang.renderpearl.backend.vulkan.D3D12GpuSurface
& $javap -cp $jar -p com.mojang.renderpearl.api.device.DeviceFeatures
& $javap -cp $jar -p -c net.minecraft.client.Minecraft   # createSurface / isDXGI / present
```

## Appendix B — repo files referenced

| File | What it contributes |
|---|---|
| `java-mod/.../dx12/Dx12Backend.java` | backend hookup, self-tests, config pushes |
| `java-mod/.../dx12/Dx12Device.java` | `createSurface`, `DeviceFeatures/Limits`, pipeline compile |
| `java-mod/.../dx12/Dx12GpuSurface.java` | DXGI surface, deferred acquire, blit/FSR4, present |
| `java-mod/.../dx12/Dx12CommandEncoderBackend.java` | render-pass creation, copy callbacks, encoder lifetime |
| `java-mod/.../dx12/Dx12RenderPassBackend.java` | pass state, draws, MDI, viewport/subpass stubs |
| `java-mod/.../dx12/Dx12ShaderCompiler.java` | GLSL→SPIR-V→HLSL translation |
| `java-mod/.../dx12/ProductBackends.java` | single-backend product policy |
| `java-mod/.../mixin/PreferredGraphicsApiMixin.java` | backend-list rewrite |
| `java-mod/.../bench/Dx12BenchEntrypoint.java` | in-process scenario matrix / JSONL |
| `docs/DX12-JAVA-AUDIT.md` | 26.3 audit (allocations, callbacks, pipeline cache, mixins) |
| `docs/CLOUD-PASS-DIFFERENCE-2026-12-14.md` | 26.4 cloud descriptor → PSO oracle |
| `docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md` | foliage/water attribution method |
| `renderer/docs/ABI.md`, `PORTING-MANIFEST*.md` | Rust rewrite contract |
