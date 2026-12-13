# DirectXmod 26.2 → 26.3 Java port

Status: **compiling and packaging**. `gradlew build` produces `build/libs/redstonerender-<version>.jar`
(pre-rebrand: `DirectXmod-1.6.jar`, 1,415,077 bytes, 117 classes + resources + `dx12_mc.dll`).

## Build configuration

* Loom `1.18.4`, `clientOnlyMinecraftJar()` inside `loom { }` (Loom's merged-jar provider writes a
  22-byte `minecraft-merged.jar` in this environment).
* `com.mojang:minecraft:26.3`, no `mappings` (26.3 is non-obfuscated).
* `net.fabricmc:fabric-loader:0.20.1`, `net.fabricmc.fabric-api:0.169.0+26.3`.
* `gradlew.bat` + `gradle/wrapper/` copied from `remixfeas/fork-26.3/rtx-remix-minecraft-26-3-main`.

## Package migration (`com.mojang.blaze3d.*` → `com.mojang.renderpearl.*`)

All applied mechanically over whole-file text, so inline FQNs moved too:

| 26.2 | 26.3 |
| --- | --- |
| `blaze3d.textures.*` | `renderpearl.api.textures.*` |
| `blaze3d.buffers.GpuBuffer/GpuBufferSlice` | `renderpearl.api.buffers.*` |
| `blaze3d.buffers.GpuFence` | `renderpearl.api.commands.GpuFence` |
| `blaze3d.systems.CommandEncoder` | `renderpearl.api.commands.CommandEncoder` |
| `blaze3d.systems.GpuQueryPool` | `renderpearl.api.commands.GpuQueryPool` |
| `blaze3d.systems.RenderPass/RenderPassDescriptor` | `renderpearl.api.commands.*` |
| `blaze3d.system/*device` types | `renderpearl.api.device.*` |
| `blaze3d.pipeline.{BindGroupLayout,BlendFunction,ColorTargetState,CompiledRenderPipeline,DepthStencilState,RenderPipeline}` | `renderpearl.api.pipeline.*` |
| `blaze3d.platform.CompareOp` | `renderpearl.api.pipeline.CompareOp` |
| `blaze3d.{GpuFormat}` | `renderpearl.api.GpuFormat` |
| `blaze3d.IndexType` | `renderpearl.api.pipeline.IndexType` |
| `blaze3d.vertex.VertexFormat{,Element}` | `renderpearl.api.vertex.*` |
| `blaze3d.systems.{CommandEncoderBackend,GpuDeviceBackend,GpuSurfaceBackend}` | `renderpearl.backend.api.*` |
| `renderpearl.api.commands.RenderPassBackend` | `renderpearl.backend.api.RenderPassBackend` |
| `renderpearl.backend.vulkan.glsl.ShaderCompileException` | `renderpearl.util.ShaderCompileException` |
| `blaze3d.shaders.{ShaderSource,ShaderType,GpuDebugOptions}` | `renderpearl.api.pipeline.*` / `api.device.GpuDebugOptions` |

`RenderTarget`, `PoseStack`, `FrameGraphBuilder`, `InputConstants`, `Window`, `NativeImage`,
`GraphicsResourceAllocator` stayed in `com.mojang.blaze3d.*`.

## Real API changes handled

* `GpuTexture` / `GpuTextureView` / `GpuBuffer` / `GpuSampler` became interfaces → the Dx12
  implementations now extend the new `renderpearl.backend.common.Base*` state classes
  (`BaseGpuTexture`, `BaseGpuTextureView`, `BaseGpuBuffer`); `Dx12GpuSampler` implements the
  interface directly and gained `isClosed()`.
* `GpuBackend` grew three abstract methods: `loadLibrary()`, `unloadLibrary()`,
  `createWindow(String,int,int,long)`; `createDevice(long, ShaderSource, GpuDebugOptions, Runnable)`
  became `createDevice(GpuDebugOptions)`. GLFW window-hint/error hooks (`setWindowHints`,
  `handleWindowCreationErrors`, `GLFWErrorCapture`, `Reason.GLFW_ERROR`) are gone.
* GLFW was replaced by SDL3 in 26.3: `GLFWNativeWin32.glfwGetWin32Window` →
  `SDLVideo.SDL_GetWindowProperties` + `SDLProperties.SDL_GetPointerProperty(..., "SDL.window.win32.hwnd", ...)`.
  `GLFW.GLFW_KEY_F10` → `InputConstants.KEY_F10`, `InputConstants.Type.KEYSYM` → `KEYBOARD`.
* `GlslPreprocessor.injectDefines` was removed → `ShaderDefines.asSourceDirectives()` is the
  replacement; `Dx12ShaderCompiler.injectDefines` inserts it after the leading `#version`.
* `BindGroupLayout.flattenSamplers` was removed → `Dx12CompiledRenderPipeline.flattenSamplers`
  filters `UniformType.COMBINED_IMAGE_SAMPLER` out of `BindGroupLayout.flattenUniforms`.
* `RenderPipeline.getVertexShader()/getFragmentShader()` → `getShaders().get(ShaderType.X)`;
  `ShaderSource.get(...)` → `getShader(...)`; `getVertexFormatBindings()` /
  `getColorTargetStates()` now return `List`.
* Records gained components: `DeviceLimits` (+`maxDrawIndirectDrawCount`), `DeviceFeatures`
  (+`nonZeroFirstInstance`), `HintsAndWorkarounds` (+`isExplicitDepthRequired`,
  +`multiDrawIndirectHasKnownIssues`).
* `Util.getPlatform().openPath` → `com.mojang.blaze3d.Blaze3D.openPath`.
* `PoseStack.mulPose(Quaternionf)` → `PoseStack.rotate(Quaternionfc)`.
* `SkyRenderState.skyColor` / `sunriseAndSunsetColor` are `Vector3fc` / `Vector4fc` (were packed
  ARGB ints).
* `CommandEncoderBackend.clearColorAndDepthTextures` gained a leading `mipLevel`;
  `RenderPassDescriptor.renderArea` is only reachable through its accessor;
  `RenderPass.UniformUploader` gained `pushConstants(ByteBuffer)` (no longer a method-ref target).
* `GpuDeviceBackend.getTimestampNow()` became `getTimestampCalibrationOffset()`.
* `drawMultipleIndexed` moved from the backend to `FrontendRenderPass`.

## The one structural adaptation

26.3 hands the backend pre-compiled SPIR-V (`BackendRenderPipeline.CreateInfo` with `SpvModule`s)
instead of a `RenderPipeline` + `ShaderSource`. DirectXmod compiles GLSL itself (shaderc → spvc →
HLSL → D3DCompile), so `Dx12FrontendDevice` subclasses `FrontendGpuDevice` and overrides
`compilePipeline(RenderPipeline, ShaderSource, Executor)` to keep feeding the mod's existing path.
`Dx12Device.compilePipeline(CreateInfo)` throws `UnsupportedOperationException` naming the gap
rather than returning a broken pipeline; it is unreachable through the vanilla renderer.

## Known gaps / risks

* `com.xgdt.dx12.ModMenuIntegration` was in the released 26.2 jar but is **not** in the provided
  source set, so the jar has no such class while `fabric.mod.json` still declares the `modmenu`
  entrypoint. Reconstruct as
  `return Dx12SettingsScreen::new;` implementing `com.terraformersmc.modmenu.api.ModMenuApi`
  (`Dx12SettingsScreen(Screen)` already exists) if the entrypoint must resolve.
* `RenderPassBackend.pushConstants(ByteBuffer)` is accepted and dropped with a one-time error log:
  the DirectXmod native pipeline desc has no root-32bit-constants slot.
* The mod's parallel bundle-recording `drawMultipleIndexed` fast path no longer runs on the vanilla
  path (26.3's `FrontendRenderPass` replays the batch through per-draw backend calls).
* `clearColorAndDepthTextures(..., mipLevel, ...)` ignores the mip: the native region-clear helpers
  only target subresource 0.
* Self-test surface present now needs a backend-created window (`Dx12Backend.createWindow`); it is
  skipped when no window was created.
