# DirectXmod 26.3 → 26.4 Java port

Status: **compiling, packaging, and verified in-world on Minecraft 26.4 with the D3D12 backend**.
`DX12-26.4` is a new Prism instance; `DX12-26.3` was never modified and remains the fallback.

## Version tuple

| Component | 26.3 (fallback) | 26.4 |
|---|---|---|
| Minecraft | 26.3 | **26.4** |
| Fabric Loader | 0.20.1 | **0.20.1** (still newest stable for 26.4) |
| Fabric API | 0.169.0+26.3 | **0.169.2+26.4** (newest published for 26.4) |
| Loom | 1.18.4 | **1.19.7** (1.18.4 cannot parse the 26.4 manifest: `NumberFormatException: "3-mojang"`) |
| Gradle wrapper | 9.7.1 | **9.9.3** (Loom 1.19.7 requires ≥ 9.8) |
| Mappings | none (non-obfuscated) | **none** — Loom rejects mappings here |

`clientOnlyMinecraftJar()` is kept. The 26.3 project is untouched.

## 26.4 API changes fixed (old → new)

### Package moves (mechanical, whole-file)
| 26.3 | 26.4 |
|---|---|
| `com.mojang.renderpearl.api.pipeline.RenderPipeline` | `com.mojang.blaze3d.pipeline.RenderPipeline` |
| `com.mojang.renderpearl.api.pipeline.ShaderSource` | `com.mojang.blaze3d.pipeline.ShaderSource` |
| `com.mojang.renderpearl.api.vertex.VertexFormat{Element}` | `com.mojang.blaze3d.vertex.VertexFormat{Element}` |
| `net.minecraft.client.renderer.RenderPipelines` | `net.minecraft.client.renderer.pipeline.RenderPipelines` |

### The one structural adaptation: the pipeline-compile contract
26.4 removed `FrontendGpuDevice.compilePipeline(RenderPipeline, ShaderSource, Executor)`. The
frontend now builds `CompiledRenderPipeline.CreateInfo` (pre-compiled SPIR-V + explicit vertex
layout) in `PipelineBuilder.generateBackendCreateInfo(RenderPipeline, Subpass, ShaderSource)` and
calls `GpuDeviceBackend.compilePipeline(CreateInfo) → BackendRenderPipeline.Pending`.

DirectXmod keeps its own GLSL → SPIR-V → HLSL → DXBC chain, so:
* new mixin `PipelineBuilderCaptureMixin` records `(RenderPipeline, Subpass, ShaderSource)` by
  `pipeline.getLocation().toString()` (== `CreateInfo.name()`) in `Dx12PipelineSources`;
* `Dx12Device.compilePipeline(CreateInfo)` looks the triple up and runs the 26.3 compile path;
* `Dx12FrontendDevice` was deleted — `Dx12Backend.createDevice` now returns the vanilla
  `FrontendGpuDevice(backend, debugOptions)`;
* `setUniform(int, Object)` receives the **SPIR-V binding number** (`Uniform.binding()`), not a
  list index; `Dx12CompiledRenderPipeline` stores a binding-indexed name table built from
  `CreateInfo.uniforms()`;
* `ColorTargetState` lost `format()`; per-slot attachment formats now come from
  `CreateInfo.subpass()` → `colorAttachments()` → `layout.attachmentFormats()`.

### Record / interface drift
* `GpuBackend.createDevice(GpuDebugOptions)` → `(String name, int dataVersion, GpuDebugOptions)`.
* `GpuDevice.createSurface(long, BooleanSupplier)` → `(long, BooleanSupplier, boolean preferDXGI)`.
  The boolean is `options.preferDXGIPresent().get() && DeviceFeatures.dxgiSurface()`, **not**
  vsync; vsync is selected separately from `Configuration.presentMode()`. Because this backend's
  only present path is DXGI, both values create the same surface and `isDXGI()` reports `true`.
* `GpuDeviceBackend.compilePipeline(CreateInfo)` returns `BackendRenderPipeline.Pending` (not
  `CompiledRenderPipeline.Pending`); `FrontendGpuDevice` constructor takes `(backend, debugOptions)`.
* `GpuSurfaceBackend` (and `GpuSurface`) gained `isDXGI()`. On Windows the game uses it to skip
  borderless-fullscreen padding for a DXGI surface.
* `DeviceFeatures` gained a leading `dxgiSurface` capability (now 9 booleans). It gates whether
  `Minecraft` may pass `preferDXGIPresent` through; it is true for this backend and is not a copy
  of the option (whose default is false).
* `DeviceLimits`: `maxColorAttachments` replaced by `maxTexelBufferElements` (last component) and
  `maxDrawIndirectDrawCount` moved to position 6. **The unchanged 26.3 argument list put 0 into
  `maxTexelBufferElements`, which made `SectionRenderDispatcher` build a 0-byte staging buffer
  ("Cannot fit allocation of size 192 into staging buffer of size 0")**. New value:
  `(16, 256, 16384, Long.MAX_VALUE, 4096, 0, 134217728)` — `maxDrawIndirectDrawCount = 0` keeps
  the 26.3 per-draw terrain fix.
* `RenderPassDescriptor` exposes only `attachments()` + `layout()` (the `colorAttachments()` /
  `depthAttachment()` convenience accessors are gone); `Attachment` is no longer generic and its
  `clearValue()` is a nullable `ClearValue` (`color()`, `depth()`).
* `CommandEncoderBackend` gained `clearStencilTexture(GpuTexture, byte)` (no native stencil clear
  exists; warning once, no-op) and `copyTextureToBuffer` lost its `Runnable` callback (mod keeps
  callback overloads as non-`@Override` helpers).
* `RenderPassBackend` gained `setViewport(int,int,int,int)` (no-op: D3D12 pass viewport comes from
  the render area) and `nextSubpass()` (warning once, single-subpass backend).
* `RenderPass.Draw` no longer carries `indexBuffer()/indexType()/vertexBuffer()/slot()`. The
  parallel bundle-recording fast path could not be expressed against this contract and was
  removed; 26.4's frontend replays batches itself anyway.
* `RenderPipeline.getVertexShader()/getFragmentShader()` gone → `getShaders()` (unchanged use).
* `Mth.clamp(...)` removed → `Math.clamp(...)` (Java 21+), in LOD renderer and both custom screens.
* `TextureAtlas.getTextureView()` removed; `getTexture()` now returns `TextureResources` →
  `atlas.getTexture().textureView()` / `.texture()`.
* `Screen.extractRenderState/extractBackground` no longer receive mouse/partial-tick arguments;
  use `GuiGraphicsExtractor.mouseX()/mouseY()/partialTicks()`.
* `AbstractWidget.extractRenderState(GuiGraphicsExtractor)` only (OptionsList row/header mixins).
* `SimpleSoundInstance.forUI(Holder<SoundEvent>, float)` → `forUI(holder, volume, pitch)`.
* `OptionInstance.SliderableOrCyclableValueSet` split into `CycleableValueSet` /
  `SliderableValueSet`.
* `LevelRenderer.render` lost two trailing booleans and `Vector4f`:
  `(GraphicsResourceAllocator, boolean, CameraRenderState, GpuBufferSlice, boolean)`.
* `ChunkSectionLayer.vertexFormat()` removed → `vertexBufferFaceSize()` is the per-vertex stride.
* Parallel pipeline compilation in 26.4: pipeline/shader caches are now synchronized
  (`ConcurrentModificationException` was killing the resource reload).

## Mixins

33 files (32 ported + `PipelineBuilderCaptureMixin`). All were audited against the 26.4 client jar
with `javap`: target class, target method, field names, descriptor and handler arity. Fixes:

| Mixin | Change |
|---|---|
| `ChunkSectionsToRenderProfMixin` | `renderGroup` gained `ImprovedFogTextures` + a second boolean |
| `CloudRendererShaderPackMixin` | `render(CloudStatus, RenderPass)` handler args |
| `MinecraftDoWorldLoadDebugMixin` | `doWorldLoad` now takes 5 params |
| `PreparedFrameProfMixin` | `executeSolid(RenderPass)` |
| `OptionsListRowMixin` / `OptionsListHeaderMixin` | `extractContent(GuiGraphicsExtractor, boolean)`; widget `extractRenderState` takes only the extractor |
| `GuiRendererScissorClampMixin` | target method `enableScissor` → `tryEnableScissor` |
| `GameRendererShaderPackMixin` | `LevelRenderer.render` redirect descriptor updated |
| `PipelineBuilderCaptureMixin` | new (see above) |

Nothing was deleted. `KonkreteRenderUtilsMixin` remains `@Pseudo` (target absent without
FancyMenu/Konkrete). `SectionRenderDispatcherRtGeometryMixin` was re-verified: `sectionNode`
(`volatile long`) and `addSectionBuffersToUberBuffer(ChunkSectionLayer, CompiledSectionMesh,
ByteBuffer, ByteBuffer)Z` both still exist with matching descriptors.

## Native DLL

No C++ source change was needed. Clean rebuild with vcvarsall x64 + CMake 4.5.1/Ninja:
36/36 steps, linked `dx12_mc.dll`. `dumpbin /exports` reports 183 names, **identical** to the
verified 26.3 backup (`dx12_mc.dll.verified-5044F1F7`, kept untouched). `javap` shows 173 `native`
methods in `Dx12Native`; all 173 are exported. The verified backup was never overwritten.

## Verification (staged)

See `docs/archive/STATUS-26.4-2026-12-09.md` for the log lines.
