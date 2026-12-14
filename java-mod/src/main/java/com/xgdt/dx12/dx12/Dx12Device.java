package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.pipeline.BlendFunction;
import com.mojang.renderpearl.api.pipeline.ColorTargetState;
import com.mojang.renderpearl.api.pipeline.CompiledRenderPipeline;
import com.mojang.renderpearl.api.pipeline.DepthStencilState;
import com.mojang.blaze3d.pipeline.RenderPipeline;
import com.mojang.renderpearl.api.pipeline.CompareOp;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import com.mojang.renderpearl.backend.api.BackendRenderPipeline;
import com.mojang.blaze3d.pipeline.ShaderSource;
import com.mojang.renderpearl.api.pipeline.ShaderType;
import com.mojang.renderpearl.backend.api.CommandEncoderBackend;
import com.mojang.renderpearl.api.device.DeviceFeatures;
import com.mojang.renderpearl.api.device.DeviceInfo;
import com.mojang.renderpearl.api.device.DeviceLimits;
import com.mojang.renderpearl.api.device.DeviceType;
import com.mojang.renderpearl.backend.api.GpuDeviceBackend;
import com.mojang.renderpearl.api.commands.GpuQueryPool;
import com.mojang.renderpearl.backend.api.GpuSurfaceBackend;
import com.mojang.renderpearl.api.device.HintsAndWorkarounds;
import com.mojang.renderpearl.api.textures.AddressMode;
import com.mojang.renderpearl.api.textures.FilterMode;
import com.mojang.renderpearl.api.textures.GpuSampler;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import com.mojang.blaze3d.vertex.VertexFormat;
import com.mojang.blaze3d.vertex.VertexFormatElement;
import com.mojang.renderpearl.util.ShaderCompileException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.OptionalDouble;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.function.BooleanSupplier;
import java.util.function.Supplier;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.minecraft.client.renderer.ShaderDefines;
import net.minecraft.resources.Identifier;
import org.jspecify.annotations.Nullable;
import org.lwjgl.sdl.SDLProperties;
import org.lwjgl.sdl.SDLVideo;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * D3D12 implementation of the vanilla {@link GpuDeviceBackend} factory.
 *
 * P2 scope: every resource-creating method (texture / buffer / sampler /
 * texture view) creates real D3D12 resources through dx12_mc.dll. The render
 * pipeline methods (surface / command encoder / pipeline / query pool) are
 * stubbed and arrive in P3+.
 */
@Environment(EnvType.CLIENT)
public class Dx12Device implements GpuDeviceBackend {
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    /** P15 诊断：标记 DX12 后端是否已成功初始化。 */
    private static volatile boolean initialized = false;
    public static boolean isInitialized() { return initialized; }

    /** P38 诊断：捕获 "Lightmap" 标签的 16×16 纹理（世界 + UI 光照贴图），供 submit() 后读回验证内容与朝向。 */
    private static volatile long debugLightmapHandle = 0L;
    public static long getDebugLightmapHandle() { return debugLightmapHandle; }

    /** P38 诊断：lightmap dump 帧计数器和状态。 */
    private static int dx12DebugLightmapTick = 0;
    private static int dx12DebugLightmapDumps = 0;
    private static final int MAX_LIGHTMAP_DUMPS = 5;
    private static final int LIGHTMAP_DUMP_INTERVAL = 120;

    /** P38 诊断：每帧 submit 后读回 lightmap 纹理并 dump 到文件。 */
    public static void dumpDebugLightmap() {
        long h = debugLightmapHandle;
        if (h == 0L) return;
        dx12DebugLightmapTick++;
        if (dx12DebugLightmapTick % LIGHTMAP_DUMP_INTERVAL == 0
            && dx12DebugLightmapDumps < MAX_LIGHTMAP_DUMPS) {
            dx12DebugLightmapDumps++;
            System.err.println("[dx12-java] P38 dump lightmap at tick="
                + dx12DebugLightmapTick + " handle=0x"
                + Long.toHexString(h));
            System.err.flush();
            Dx12Native.dx12DumpTextureToFile(h, "lightmap_tick" + dx12DebugLightmapTick);
        }
    }
    private final DeviceInfo deviceInfo;
    private long timestampCtx;

    // 官方 VulkanDevice 构造时创建一次共享 CommandEncoder，createCommandEncoder()
    // 每次返回同一实例（blit 与 submit 用同一 encoder，整帧命令一次提交）。
    // 之前每次 new 一个独立 CommandContext：绘制指令记在 A、帧末 submit 却提交
    // 新建的空 ctx B → GPU 每帧执行空命令列表 → backbuffer 呈现未初始化垃圾
    // （疯狂闪烁）。改为懒加载共享单例复现官方语义。
    private @Nullable Dx12CommandEncoderBackend sharedCommandEncoder;

    /**
     * 当前设备的共享编码器静态引用：供光影包渲染器等旁路录制方在
     * {@code RenderSystem.getDevice().createCommandEncoder()} 只暴露包装类时取到
     * 真正的 backend（原生 ctx 句柄）。
     */
    private static volatile @Nullable Dx12CommandEncoderBackend sharedEncoder;

    public static @Nullable Dx12CommandEncoderBackend sharedEncoder() {
        return sharedEncoder;
    }

    // P4: pipeline + shader caches（镜像官方 VulkanDevice）
    // 26.4 compiles pipelines in parallel (PipelineBuilder uses CompletableFuture on the reload
    // executor), so these caches are written from more than one thread:
    //   * pipelineCache / pipelineCacheFlipY  — Collections.synchronizedMap (below);
    //   * shaderCache                          — ConcurrentHashMap;
    //   * glslCompiler                         — volatile, lazily created inside the synchronized
    //     getOrCreateCompiler(); compilePipeline() is synchronized too, so the create is unique.
    // This comment previously said "must be thread-safe" over a plain HashMap (DX12-JAVA-AUDIT
    // §2.7); the code now matches the statement instead of the statement being aspirational.
    private final Map<RenderPipeline, Dx12CompiledRenderPipeline> pipelineCache =
        java.util.Collections.synchronizedMap(new IdentityHashMap<>());
    /**
     * P31：flipY 变体管线缓存（GUI 离屏 pass 专用，避免与主世界实体管线共享）。
     * 注意：键是值语义的 {@link FlipYKey}（每次调用都会新建实例），必须用 HashMap
     * 按 equals/hashCode 查找；若误用 IdentityHashMap 则按 `==` 比较，永远 miss
     * → flipY 管线每帧重编译（spvc + HLSL dump + D3DCompile），是低帧率主因。
     */
    private final Map<FlipYKey, Dx12CompiledRenderPipeline> pipelineCacheFlipY =
        java.util.Collections.synchronizedMap(new HashMap<>());
    private final Map<ShaderCompilationKey, Dx12IntermediaryShaderModule> shaderCache =
        new java.util.concurrent.ConcurrentHashMap<>();
    @Nullable
    private volatile Dx12ShaderCompiler glslCompiler;
    /** 默认 ShaderSource（createDevice 传入的官方 shader 管理器）；precompile/getOrCompilePipeline 用。 */
    @Nullable
    private ShaderSource defaultShaderSource;
    /**
     * Diagnostics: pipeline names whose binding-indexed uniform table has already been logged.
     * One line per pipeline per session, so the water path's name resolution is provable from
     * latest.log without drowning the file.
     */
    private static final java.util.Set<String> sUniformTableLogged =
        java.util.concurrent.ConcurrentHashMap.newKeySet();

    public Dx12Device(@Nullable ShaderSource defaultShaderSource) {
        this.defaultShaderSource = defaultShaderSource;
        String probe = Dx12Native.dx12CreateDevice();
        LOGGER.info("[dx12] Device probe + resource self-test: {}", probe);
        // ABI negotiation: the Rust DLL appends "abi=2" to the probe string. The frozen C++
        // oracle does not, so the same jar keeps the v1 serial path on parity runs. Never infer
        // this from a symbol resolution (that throws at the first draw, mid-frame).
        int abiLevel = Dx12Native.parseAbiLevel(probe);
        Dx12Native.setAbiLevel(abiLevel);
        LOGGER.info("[dx12] ABI level {} (indexed batch {}, direct-MDI flag {})",
            abiLevel, abiLevel >= 2 ? "available" : "serial fallback",
            abiLevel >= 2 ? "true" : "false");
        LOGGER.info("[dx12] Capabilities: {}", Dx12Native.dx12GetCapabilities());
        // P67：DXR 冒烟测试——验证 BLAS/TLAS/RTPSO/DispatchRays/readback 全链路。
        LOGGER.info("[dx12] {}", Dx12Native.dx12RunDxrSmokeTest());
        long frequency = Dx12Native.dx12GetTimestampFrequency();
        if (frequency == 0) {
            LOGGER.warn("[dx12] GetTimestampFrequency returned 0; timestampPeriod=1.0");
        }
        this.deviceInfo = buildDeviceInfo(parseAdapterName(probe), frequency);
        // P33：启动独立渲染线程（异步流水线：渲染线程负责 acquire/present/fence-wait，
        // 主线程负责命令录制）。在 createCommandEncoder 之前初始化，确保渲染线程已就绪。
        Dx12Native.dx12InitAsyncRenderer(1);
        initialized = true;
    }

    // -----------------------------------------------------------------------
    // P2: real D3D12 resources
    // -----------------------------------------------------------------------

    @Override
    public GpuSampler createSampler(AddressMode addressModeU, AddressMode addressModeV,
        FilterMode minFilter, FilterMode magFilter, int maxAnisotropy, OptionalDouble maxLod) {
        return new Dx12GpuSampler(addressModeU, addressModeV, minFilter, magFilter, maxAnisotropy, maxLod);
    }

    /** Convenience overload: 26.3 keeps this only on the frontend GpuDevice. */
    public GpuTexture createTexture(@Nullable Supplier<String> label, @GpuTexture.Usage int usage,
        GpuFormat format, int width, int height, int depthOrLayers, int mipLevels) {
        String name = label == null ? "" : label.get();
        return captureDebugLightmap(new Dx12GpuTexture(usage, name, format, width, height,
            depthOrLayers, mipLevels), name, width, height);
    }

    @Override
    public GpuTexture createTexture(@Nullable String label, @GpuTexture.Usage int usage,
        GpuFormat format, int width, int height, int depthOrLayers, int mipLevels) {
        String name = label == null ? "" : label;
        return captureDebugLightmap(new Dx12GpuTexture(usage, name, format, width, height,
            depthOrLayers, mipLevels), name, width, height);
    }

    /** P38 诊断：Lightmap 类创建的两张 16×16 光照纹理（世界 + UI）都打 "Lightmap" 标签；捕获第一张。 */
    private static GpuTexture captureDebugLightmap(Dx12GpuTexture tex, String name,
        int width, int height) {
        if (debugLightmapHandle == 0L && "Lightmap".equals(name)
            && width == 16 && height == 16) {
            debugLightmapHandle = tex.handle();
            System.err.println("[dx12-java] P38 capture Lightmap texture handle=0x"
                + Long.toHexString(debugLightmapHandle) + " usage=" + tex.usage());
            System.err.flush();
        }
        return tex;
    }

    /** Convenience overload: 26.3 keeps this only on the frontend GpuDevice. */
    public GpuTextureView createTextureView(GpuTexture texture) {
        return this.createTextureView(texture, 0, texture.getMipLevels());
    }

    @Override
    public GpuTextureView createTextureView(GpuTexture texture, int baseMipLevel, int mipLevels) {
        return new Dx12GpuTextureView(texture, baseMipLevel, mipLevels);
    }

    @Override
    public GpuBuffer createBuffer(@Nullable Supplier<String> label, @GpuBuffer.Usage int usage, long size) {
        return new Dx12GpuBuffer(usage, size);
    }

    @Override
    public GpuBuffer createBuffer(@Nullable Supplier<String> label, @GpuBuffer.Usage int usage,
        ByteBuffer data) {
        // Mirror of the official VulkanDevice.createBuffer(data): allocate a buffer
        // with COPY_DST and upload the data through the command encoder.
        GpuBuffer buffer = this.createBuffer(label, usage | GpuBuffer.USAGE_COPY_DST, data.remaining());
        Dx12CommandEncoderBackend encoder = new Dx12CommandEncoderBackend();
        try {
            encoder.writeToBuffer(buffer.slice(), data);
            encoder.submit();
        } finally {
            encoder.close();
        }
        return buffer;
    }

    // -----------------------------------------------------------------------
    // P3+: stubbed until the render layer lands
    // -----------------------------------------------------------------------

    @Override
    public GpuSurfaceBackend createSurface(long windowHandle, BooleanSupplier windowValid,
        boolean preferDXGI) {
        long hwnd = win32Hwnd(windowHandle);
        if (hwnd == 0) {
            throw new IllegalStateException("could not resolve a Win32 HWND for window " + windowHandle);
        }
        // 26.4: the third argument is Minecraft's
        // `options.preferDXGIPresent().get() && deviceInfo.features().dxgiSurface()`, not vsync.
        // A native D3D12 backend's only surface kind is a DXGI flip-model swapchain, so both
        // values resolve to the same implementation; the surface records the requested value
        // and reports the actual kind from isDXGI(). vsync travels in Configuration.presentMode().
        return new Dx12GpuSurface(hwnd, preferDXGI);
    }

    /**
     * 26.3 replaced GLFW with SDL3, so the HWND can no longer come from
     * {@code glfwGetWin32Window}. SDL exposes it as a window property instead
     * ({@code SDL_PROP_WINDOW_WIN32_HWND_STRING}). Older call sites that already pass a
     * raw HWND are accepted as a fallback.
     */
    private static long win32Hwnd(long sdlWindow) {
        if (sdlWindow == 0L) {
            return 0L;
        }
        try {
            int properties = SDLVideo.SDL_GetWindowProperties(sdlWindow);
            if (properties != 0) {
                long hwnd = SDLProperties.SDL_GetPointerProperty(properties,
                    "SDL.window.win32.hwnd", 0L);
                if (hwnd != 0L) {
                    return hwnd;
                }
            }
        } catch (Throwable t) {
            LOGGER.warn("[dx12] SDL property lookup for the Win32 HWND failed", t);
        }
        LOGGER.warn("[dx12] SDL window 0x{} has no SDL.window.win32.hwnd property; "
            + "treating the handle as a raw HWND", Long.toHexString(sdlWindow));
        return sdlWindow;
    }

    @Override
    public CommandEncoderBackend createCommandEncoder() {
        // 共享单例：全帧 blit/绘制/submit 落同一 CommandContext（官方语义）。
        Dx12CommandEncoderBackend encoder = this.sharedCommandEncoder;
        if (encoder == null) {
            encoder = new Dx12CommandEncoderBackend(this);
            this.sharedCommandEncoder = encoder;
            sharedEncoder = encoder;
        }
        return encoder;
    }

    /** P31：管线+flipY 的组合缓存键。 */
    private record FlipYKey(RenderPipeline pipeline, boolean flipY) {
        @Override public int hashCode() { return java.util.Objects.hash(pipeline, flipY); }
        @Override public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof FlipYKey that)) return false;
            return pipeline == that.pipeline && flipY == that.flipY;
        }
    }

    /**
     * 26.4: one compiled pipeline per (RenderPipeline, binding-indexed uniform table).
     *
     * <p>Two distinct RenderPipeline objects can share a location (terrain translucent with and
     * without {@code CHECK_WATER_MASK}), and their CreateInfos have different uniform sets. Keying
     * only by the pipeline collapsed them: one native PSO built from one variant's shaders was
     * reused for the other variant's uniforms, so the frontend could hand the backend a binding
     * index the compiled pipeline's table did not contain (the {@code WaterMaskSampler} drop that
     * painted the block atlas into the water mask), and the shader's declared sampler set could
     * disagree with the pass. The table is part of the key because it is exactly what distinguishes
     * those variants here.
     */
    private record PipelineVariantKey(RenderPipeline pipeline, List<String> uniformNames) {
        @Override public int hashCode() {
            return System.identityHashCode(this.pipeline) * 31 + this.uniformNames.hashCode();
        }
        @Override public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof PipelineVariantKey that)) return false;
            return this.pipeline == that.pipeline && this.uniformNames.equals(that.uniformNames);
        }
    }

    private final Map<PipelineVariantKey, Dx12CompiledRenderPipeline> pipelineVariantCache =
        java.util.Collections.synchronizedMap(new HashMap<>());

    public Dx12CompiledRenderPipeline getOrCompilePipeline(RenderPipeline pipeline, boolean flipY) {
        return this.getOrCompilePipeline(pipeline, flipY, null);
    }

    /**
     * @param uniformNames binding-indexed name table to use for the flipY variant, or null to
     *                     reuse the base pipeline's table (26.4's frontend addresses uniforms by
     *                     binding index, so a positional list would be wrong).
     */
    public Dx12CompiledRenderPipeline getOrCompilePipeline(RenderPipeline pipeline, boolean flipY,
        @Nullable List<String> uniformNames) {
        // 26.4: pipelines normally arrive through compilePipeline(CreateInfo), which knows the
        // attachment formats. The flipY variant reuses the formats of the base pipeline; the
        // fallback list only matters for mod-internal pipelines compiled before any CreateInfo.
        Dx12CompiledRenderPipeline base = this.pipelineCache.get(pipeline);
        List<GpuFormat> formats = base != null ? base.colorFormats() : DEFAULT_COLOR_FORMATS;
        // 26.4: prefer the ShaderSource vanilla used for this exact pipeline (captured from
        // PipelineBuilder); fall back to the last one seen for mod-internal pipelines.
        Dx12PipelineSources.Sources captured =
            Dx12PipelineSources.get(pipeline.getLocation().toString());
        ShaderSource source = captured != null ? captured.shaderSource()
            : (this.defaultShaderSource != null ? this.defaultShaderSource
                : Dx12PipelineSources.lastShaderSource());
        List<String> table = uniformNames != null ? uniformNames
            : (base == null ? null : base.uniformNamesByBinding());
        if (!flipY) {
            return this.pipelineCache.computeIfAbsent(pipeline,
                ignored -> this.compilePipeline(pipeline, source, false, formats, table));
        }
        return this.pipelineCacheFlipY.computeIfAbsent(new FlipYKey(pipeline, true),
            ignored -> this.compilePipeline(pipeline, source, true, formats, table));
    }

    public CompiledRenderPipeline precompilePipeline(RenderPipeline pipeline,
        @Nullable ShaderSource shaderSource) {
        if (shaderSource != null && this.defaultShaderSource == null) {
            // 26.4 no longer hands a ShaderSource to GpuBackend.createDevice, so remember the
            // first one a caller supplies; getOrCompilePipeline() still needs a default.
            this.defaultShaderSource = shaderSource;
        }
        ShaderSource source = shaderSource == null ? this.defaultShaderSource : shaderSource;
        return this.pipelineCache.computeIfAbsent(pipeline,
            ignored -> this.compilePipeline(pipeline, source, false, DEFAULT_COLOR_FORMATS,
                    null));
    }

    /** Fallback attachment format for mod-internal pipelines with no CreateInfo. */
    private static final List<GpuFormat> DEFAULT_COLOR_FORMATS = List.of(GpuFormat.RGBA8_UNORM);

    public synchronized void clearPipelineCache() {
        synchronized (this.pipelineCache) {
            this.pipelineCache.values().forEach(Dx12CompiledRenderPipeline::close);
            this.pipelineCache.clear();
        }
        synchronized (this.pipelineVariantCache) {
            // The same object can be referenced from pipelineCache (flipY base), so close by
            // identity once.
            java.util.Set<Dx12CompiledRenderPipeline> seen =
                java.util.Collections.newSetFromMap(new java.util.IdentityHashMap<>());
            for (Dx12CompiledRenderPipeline p : this.pipelineVariantCache.values()) {
                if (seen.add(p)) {
                    p.close();
                }
            }
            this.pipelineVariantCache.clear();
        }
        synchronized (this.pipelineCacheFlipY) {
            this.pipelineCacheFlipY.values().forEach(Dx12CompiledRenderPipeline::close);
            this.pipelineCacheFlipY.clear();
        }
        this.shaderCache.values().forEach(Dx12IntermediaryShaderModule::close);
        this.shaderCache.clear();
    }

    @Override
    public GpuQueryPool createTimestampQueryPool(int size) {
        return new Dx12GpuQueryPool(size);
    }

    public long getTimestampNow() {
        // The native call needs a command context; keep one lazily for timestamps.
        if (this.timestampCtx == 0) {
            this.timestampCtx = Dx12Native.dx12CreateCommandEncoder();
            if (this.timestampCtx == 0) {
                throw new IllegalStateException("dx12CreateCommandEncoder returned a null handle");
            }
        }
        return Dx12Native.dx12GetTimestampNow(this.timestampCtx);
    }

    /**
     * 26.3 replaced {@code GpuDeviceBackend.getTimestampNow()} with a calibration delta: the
     * distance between the CPU nanosecond clock and the GPU timestamp clock. Mirrors
     * {@code GlDevice.getTimestampCalibrationOffset()} (System.nanoTime() - GPU time).
     * {@code timestampPeriod} is seconds per GPU tick (see {@link #buildDeviceInfo}).
     */
    /**
     * 26.4 backend pipeline entry point: vanilla hands over pre-compiled SPIR-V plus an explicit
     * vertex layout, and no longer calls a {@code RenderPipeline}/{@code ShaderSource} hook on
     * the frontend device.
     *
     * <p>DirectXmod keeps its own GLSL -&gt; SPIR-V -&gt; HLSL -&gt; DXBC chain, so it recovers the
     * {@code (RenderPipeline, ShaderSource)} pair that {@code PipelineBuilderCaptureMixin}
     * recorded in {@link Dx12PipelineSources} and compiles exactly like the 26.3 path. The
     * subpass supplies the per-colour-target formats that {@code ColorTargetState} no longer
     * carries in 26.4.
     */
    @Override
    public BackendRenderPipeline.Pending compilePipeline(CompiledRenderPipeline.CreateInfo info) {
        // Exact capture first: two RenderPipeline objects can share a location (terrain translucent
        // with/without CHECK_WATER_MASK), and the by-name map keeps only the last one. Using the
        // wrong variant compiles the wrong shader defines, which is how the water mask ended up
        // declared by the pipeline but never bound.
        Dx12PipelineSources.Sources sources = Dx12PipelineSources.get(info);
        if (sources == null) {
            sources = Dx12PipelineSources.get(info.name());
        }
        if (sources == null) {
            // PipelineBuilder is the only producer of CreateInfo, so this means a hook regression.
            LOGGER.error("[dx12-java] {} COMPILE FAILED: no captured RenderPipeline/ShaderSource "
                + "for this CreateInfo (PipelineBuilderCaptureMixin did not see it)", info.name());
            return BackendRenderPipeline.Pending.NULL;
        }
        // The frontend's name->index map is built from CreateInfo.uniforms() order, so hand that
        // order to the compiled pipeline instead of re-deriving it from BindGroupLayout.
        // FrontendGpuDevice builds uniformIndices as name -> Uniform.binding(), and
        // FrontendRenderPass passes that binding number to backend.setUniform(int). Build a
        // binding-indexed name table, not a positional list of CreateInfo.uniforms().
        int maxBinding = info.uniforms().stream()
            .mapToInt(CompiledRenderPipeline.CreateInfo.Uniform::binding).max().orElse(-1);
        java.util.List<String> namesByBinding = new java.util.ArrayList<>(
            java.util.Collections.nCopies(Math.max(0, maxBinding + 1), (String) null));
        for (CompiledRenderPipeline.CreateInfo.Uniform uniform : info.uniforms()) {
            if (uniform.binding() >= 0 && uniform.binding() < namesByBinding.size()) {
                namesByBinding.set(uniform.binding(), uniform.name());
            }
        }
        List<String> uniformNames = namesByBinding;
        List<GpuFormat> formats = colorFormats(info);
        // One compiled pipeline per (RenderPipeline, binding table). Two CreateInfos of the same
        // variant share the cache entry; two genuinely different variants get their own native PSO
        // (and therefore their own shaders, which is the point).
        final Dx12PipelineSources.Sources captured = sources;
        PipelineVariantKey key = new PipelineVariantKey(captured.pipeline(), uniformNames);
        Dx12CompiledRenderPipeline compiled = this.pipelineVariantCache.computeIfAbsent(key,
            ignored -> this.compilePipeline(captured.pipeline(), captured.shaderSource(), false,
                formats, uniformNames));
        // Keep the plain per-pipeline map populated: the flipY path uses it as its base for colour
        // formats (first variant wins, which is fine — a GUI pipeline has exactly one variant).
        this.pipelineCache.putIfAbsent(sources.pipeline(), compiled);
        if (compiled != null) {
            // Defensive: if the same CreateInfo later grows (should not happen — the table is part
            // of the cache key), widen this object's table instead of dropping the extra binding.
            compiled.mergeUniformNames(uniformNames);
            if (sUniformTableLogged.add(info.name() + "#" + uniformNames.size())) {
                LOGGER.info("[dx12-java] uniform table {} ({} entries, CreateInfo binding max {}): {}",
                    info.name(), compiled.uniformNamesByBinding().size(), maxBinding,
                    compiled.uniformNamesByBinding());
            }
        }
        return () -> compiled;
    }

    /**
     * Per-colour-slot formats: CreateInfo slot -&gt; {@code subpass.colorAttachments()[slot]} -&gt;
     * {@code layout.attachmentFormats()[index]}. {@code ATTACHMENT_UNUSED} yields {@code null}
     * (DXGI_FORMAT_UNKNOWN in the native desc).
     */
    private static List<GpuFormat> colorFormats(CompiledRenderPipeline.CreateInfo info) {
        List<GpuFormat> formats = new ArrayList<>();
        RenderPassLayout.Subpass subpass = info.subpass();
        if (subpass == null) {
            return formats;
        }
        RenderPassLayout layout = subpass.renderPassLayout();
        var attachments = subpass.colorAttachments();
        for (int i = 0; i < attachments.size(); i++) {
            int index = attachments.getByte(i);
            if (index >= 0 && index < layout.attachmentFormats().size()) {
                formats.add(layout.attachmentFormats().get(index));
            } else {
                formats.add(null);
            }
        }
        return formats;
    }

    @Override
    public long getTimestampCalibrationOffset() {
        long gpuTicks = this.getTimestampNow();
        long gpuNanos = (long) (gpuTicks * (double) this.deviceInfo.timestampPeriod() * 1.0e9);
        return System.nanoTime() - gpuNanos;
    }

    @Override
    public List<String> getLastDebugMessages() {
        return List.of();
    }

    @Override
    public boolean isDebuggingEnabled() {
        return false;
    }

    @Override
    public DeviceInfo getDeviceInfo() {
        return this.deviceInfo;
    }

    @Override
    public void close() {
        // P12b 诊断：看门狗线程——若 close() 5 秒未完成，dump 全部线程栈到
        // %TEMP%\dx12-java.log（System.err 在 Worker shutdown 后不再写入
        // debug.log，卡死时只有独立文件能看到渲染线程卡在哪一行）。
        Thread watchdog = new Thread(() -> {
            try {
                Thread.sleep(5000);
            } catch (InterruptedException e) {
                return;
            }
            StringBuilder sb = new StringBuilder("[dx12-java] WATCHDOG: device.close() hung >5s\n");
            for (Map.Entry<Thread, StackTraceElement[]> en : Thread.getAllStackTraces().entrySet()) {
                Thread t = en.getKey();
                sb.append("Thread ").append(t.getName()).append(" [").append(t.getState()).append("]\n");
                for (StackTraceElement el : en.getValue()) {
                    sb.append("    at ").append(el).append('\n');
                }
            }
            appendJavaLog(sb.toString());
        }, "dx12-close-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();

        appendJavaLog("device.close: begin");
        // 镜像官方 VulkanDevice.close()：先销毁共享 encoder 再清管线缓存。
        // 注意：encoder.close() 对共享 encoder 不调用 dx12DestroyCommandEncoder
        // （避免 CubeMap.render() 内部 close 时意外销毁 ctx），此处显式销毁。
        Dx12CommandEncoderBackend encoder = this.sharedCommandEncoder;
        if (encoder != null) {
            encoder.close();
            Dx12Native.dx12DestroyCommandEncoder(encoder.nativeHandle());
            this.sharedCommandEncoder = null;
            sharedEncoder = null;
        }
        appendJavaLog("device.close: after sharedEncoder.close");
        this.clearPipelineCache();
        appendJavaLog("device.close: after clearPipelineCache");
        Dx12ShaderCompiler compiler = this.glslCompiler;
        if (compiler != null) {
            compiler.close();
            this.glslCompiler = null;
        }
        // P33：先销毁独立渲染线程（bundle/描述符/executor 子系统已于 2026-12-14 删除）。
        Dx12Native.dx12DestroyAsyncRenderer();
        appendJavaLog("device.close: done");
        watchdog.interrupt();
    }

    /** P12b：关闭流程日志双写（System.err -> debug.log + 文件 %TEMP%\dx12-java.log）。 */
    private static void appendJavaLog(String msg) {
        System.err.println("[dx12-java] " + msg);
        System.err.flush();
        try {
            String path = System.getProperty("java.io.tmpdir");
            if (path == null) path = ".";
            java.io.FileWriter fw = new java.io.FileWriter(path + "\\dx12-java.log", true);
            fw.write("[dx12-java] " + msg + "\n");
            fw.close();
        } catch (Exception ignored) {
        }
    }

    // -----------------------------------------------------------------------
    // P4: pipeline + shader compilation（镜像官方 VulkanDevice）
    // -----------------------------------------------------------------------

    /**
     * 编译一条管线：取顶点/片元 shader（缓存）-> GLSL 编译 -> HLSL -> 打包
     * desc -> 原生层 D3DCompile + root signature + 双 PSO。任何失败都返回
     * handle=0 的无效管线（isValid()==false），镜像官方 compilePipeline。
     *
     * @param flipY P31：true 时注入 shader Y-flip + 关闭背面剔除（GUI 离屏 pass 专用）。
     */
    private synchronized Dx12CompiledRenderPipeline compilePipeline(RenderPipeline pipeline,
        @Nullable ShaderSource shaderSource, boolean flipY, List<GpuFormat> colorFormats,
        @Nullable List<String> uniformNames) {
        List<String> resolvedUniformNames = uniformNames != null ? uniformNames
            : com.mojang.renderpearl.api.pipeline.BindGroupLayout
                .flattenUniforms(pipeline.getBindGroupLayouts()).stream()
                .map(com.mojang.renderpearl.api.pipeline.BindGroupLayout.UniformDescription::name)
                .toList();
        String pipeName = pipeline.getLocation().toString();
        Dx12IntermediaryShaderModule vertexShader = this.getOrCompileShader(
            pipeline.getShaders().get(ShaderType.VERTEX), ShaderType.VERTEX,
            pipeline.getShaderDefines(), shaderSource);
        Dx12IntermediaryShaderModule fragmentShader = this.getOrCompileShader(
            pipeline.getShaders().get(ShaderType.FRAGMENT), ShaderType.FRAGMENT,
            pipeline.getShaderDefines(), shaderSource);
        if (vertexShader == Dx12IntermediaryShaderModule.INVALID) {
            LOGGER.error("[dx12-java] {} COMPILE FAILED (vertex): shader {} invalid",
                pipeName, pipeline.getShaders().get(ShaderType.VERTEX));
            return new Dx12CompiledRenderPipeline(pipeline, 0L, vertexShader, fragmentShader,
                "", "", colorFormats, flipY, resolvedUniformNames);
        }
        if (fragmentShader == Dx12IntermediaryShaderModule.INVALID) {
            LOGGER.error("[dx12-java] {} COMPILE FAILED (fragment): shader {} invalid",
                pipeName, pipeline.getShaders().get(ShaderType.FRAGMENT));
            return new Dx12CompiledRenderPipeline(pipeline, 0L, vertexShader, fragmentShader,
                "", "", colorFormats, flipY, resolvedUniformNames);
        }
        try {
            Dx12CompiledShader compiled = this.getOrCreateCompiler()
                .compile(pipeline, vertexShader, fragmentShader, flipY);
            ByteBuffer desc = buildNativeDesc(compiled, pipeline, flipY, colorFormats);
            long handle = Dx12Native.dx12CreateGraphicsPipeline(desc);
            if (handle == 0) {
                // Optional pipelines (26.4's depth-bounds blit and the OIT chain) cannot be
                // expressed on this backend: no depth-bounds test exists in D3D12, and their
                // attachment combos are rejected by CreateGraphicsPipelineState. They are not
                // fatal — the frontend skips a pipeline whose handle is 0 — so report ONE line
                // that says the pass is skipped, with the PSO inputs that made it fail.
                // The invalid object stays cached, so this is logged once per session per
                // pipeline rather than once per creation attempt.
                LOGGER.warn("[dx12-java] {} COMPILE FAILED (native) — skipped for the rest of this "
                    + "session (non-fatal): {}", pipeName, describePipeline(pipeline, colorFormats, flipY));
                return new Dx12CompiledRenderPipeline(pipeline, 0L, vertexShader, fragmentShader,
                    "", "", colorFormats, flipY, resolvedUniformNames);
            }
            LOGGER.info("[dx12-java] {} COMPILE OK (handle={})", pipeName, handle);
            return new Dx12CompiledRenderPipeline(pipeline, handle,
                vertexShader, fragmentShader, compiled.vertexHlsl(), compiled.fragmentHlsl(),
                colorFormats, flipY, resolvedUniformNames);
        } catch (ShaderCompileException e) {
            LOGGER.error("[dx12-java] {} COMPILE FAILED (compile): {}", pipeName, e.getMessage());
            return new Dx12CompiledRenderPipeline(pipeline, 0L, vertexShader, fragmentShader,
                "", "", colorFormats, flipY, resolvedUniformNames);
        }
    }

    /**
     * One-line description of the PSO inputs of a pipeline whose native creation failed, so a
     * single log line is enough to tell which attachment/depth combination is unsupported.
     */
    private static String describePipeline(RenderPipeline pipeline, List<GpuFormat> colorFormats,
        boolean flipY) {
        StringBuilder sb = new StringBuilder(160);
        sb.append("topology=").append(pipeline.getPrimitiveTopology()).append(" colors=[");
        List<ColorTargetState> targets = pipeline.getColorTargetStates();
        int count = targets == null ? 0 : targets.size();
        for (int i = 0; i < count; i++) {
            if (i > 0) {
                sb.append(' ');
            }
            ColorTargetState target = targets.get(i);
            GpuFormat format = i < colorFormats.size() ? colorFormats.get(i) : null;
            sb.append(format == null ? "UNUSED" : format.name());
            if (target != null) {
                sb.append("/mask=").append(target.writeMask())
                    .append(target.blendFunction().isPresent() ? "/blend" : "/opaque");
            }
        }
        sb.append("] depth=");
        DepthStencilState dss = pipeline.getDepthStencilState();
        if (dss == null) {
            sb.append("none");
        } else {
            sb.append(dss.depthTest()).append("/write=").append(dss.writeDepth());
        }
        sb.append(" cull=").append(pipeline.isCull()).append(" flipY=").append(flipY);
        return sb.toString();
    }

    private Dx12IntermediaryShaderModule getOrCompileShader(Identifier id, ShaderType type,
        ShaderDefines defines, @Nullable ShaderSource shaderSource) {
        ShaderCompilationKey key = new ShaderCompilationKey(id, type, defines);
        return this.shaderCache.computeIfAbsent(key, ignored -> this.compileShader(key, shaderSource));
    }

    private Dx12IntermediaryShaderModule compileShader(ShaderCompilationKey key,
        @Nullable ShaderSource shaderSource) {
        if (shaderSource == null) {
            LOGGER.error("Couldn't find source for {} shader ({})", key.type(), key.id());
            return Dx12IntermediaryShaderModule.INVALID;
        }
        String source = shaderSource.getShader(key.id(), key.type());
        if (source == null) {
            LOGGER.error("Couldn't find source for {} shader ({})", key.type(), key.id());
            return Dx12IntermediaryShaderModule.INVALID;
        }
        String sourceWithDefines = Dx12ShaderCompiler.injectDefines(Dx12ShaderCompiler.resolveImports(source), key.defines());
        try {
            return this.getOrCreateCompiler().createIntermediary(
                key.id().toDebugFileName(), sourceWithDefines, key.type());
        } catch (ShaderCompileException e) {
            LOGGER.error("Couldn't compile {} shader {}: {}", key.type(), key.id(), e.getMessage());
            return Dx12IntermediaryShaderModule.INVALID;
        }
    }

    private synchronized Dx12ShaderCompiler getOrCreateCompiler() {
        Dx12ShaderCompiler compiler = this.glslCompiler;
        if (compiler == null) {
            compiler = new Dx12ShaderCompiler();
            this.glslCompiler = compiler;
        }
        return compiler;
    }

    /**
     * 生成 D3D12 输入布局元素：仅包含顶点着色器实际声明的输入（与
     * {@link Dx12IntermediaryShaderModule#rebind} 的 attribLocation 分配
     * 完全一致），每元素 {location, binding, formatOrdinal, offset, stride, stepRate}。
     */
    private static List<int[]> buildVertexInputElements(RenderPipeline pipeline,
        List<String> vertexShaderInputs) {
        List<int[]> elements = new ArrayList<>();
        int attribLocation = 0;
        List<VertexFormat> bindingList = pipeline.getVertexFormatBindings();
        VertexFormat[] bindings = bindingList == null
            ? new VertexFormat[0] : bindingList.toArray(new VertexFormat[0]);
        if (bindings == null || bindings.length == 0) {
            LOGGER.warn("[dx12-java] {}: formatBindings={} inputs={}",
                pipeline.getLocation(), bindings == null ? "null" : bindings.length, vertexShaderInputs);
            if (bindings != null) {
                for (int i = 0; i < bindings.length; i++) {
                    VertexFormat fmt = bindings[i];
                    if (fmt == null) continue;
                    StringBuilder sb = new StringBuilder();
                    for (VertexFormatElement e : fmt.getElements()) {
                        if (sb.length() > 0) sb.append(',');
                        sb.append(e.name()).append('(').append(e.format()).append(')');
                    }
                    LOGGER.warn("[dx12-java]   slot[{}] stride={} elements=[{}]", i,
                        fmt.getVertexSize(), sb);
                }
            }
        }
        for (int i = 0; i < bindings.length; i++) {
            VertexFormat format = bindings[i];
            if (format == null) continue;
            int stride = format.getVertexSize();
            int stepRate = format.getStepRate();
            for (VertexFormatElement element : format.getElements()) {
                if (!vertexShaderInputs.contains(element.name())) continue;
                int fmtOrd = element.format().ordinal();
                System.err.printf("[dx12-java] [DIAG] %s slot[%d] elem: name=%s format=%s ord=%d offset=%d stride=%d%n",
                    pipeline.getLocation(), i, element.name(), element.format(), fmtOrd, element.offset(), stride);
                elements.add(new int[] {
                    attribLocation, i, fmtOrd,
                    element.offset(), stride, stepRate
                });
                attribLocation++;
            }
        }
        return elements;
    }

    /**
     * 打包原生层 {@code dx12CreateGraphicsPipeline} 的 desc（little-endian）。
     * 布局见 {@link Dx12Native#dx12CreateGraphicsPipeline} Javadoc。
     */
    private static ByteBuffer buildNativeDesc(Dx12CompiledShader compiled,
        RenderPipeline pipeline, boolean flipY, List<GpuFormat> colorFormats) {
        byte[] vsBytes = compiled.vertexHlsl().getBytes(java.nio.charset.StandardCharsets.UTF_8);
        byte[] psBytes = compiled.fragmentHlsl().getBytes(java.nio.charset.StandardCharsets.UTF_8);
        List<ColorTargetState> colorTargetList = pipeline.getColorTargetStates();
        ColorTargetState[] colorTargets = colorTargetList == null
            ? new ColorTargetState[0] : colorTargetList.toArray(new ColorTargetState[0]);
        int colorCount = colorTargets == null ? 0 : colorTargets.length;
        boolean hasDepth = pipeline.getDepthStencilState() != null;
        List<int[]> inputElements = buildVertexInputElements(pipeline, compiled.vertexShaderInputs());
        List<String> semanticNames = compiled.semanticNames();
        // 补齐：semanticNames 数量可能少于 inputElements（如 gui 管线 HLSL 只有 1 个输入，
        // 但顶点格式有 2 个元素）。多余的元素自动生成 TEXCOORDn 语义。
        while (semanticNames.size() < inputElements.size()) {
            semanticNames.add("TEXCOORD" + semanticNames.size());
        }
        // P21 diagnóstico: validar que semanticNames e inputElements estão alinhados após BUG-01 fix.
        System.err.println("[dx12-java] [DIAG] " + pipeline.getLocation()
            + " inputElems=" + inputElements.size()
            + " sems=" + java.util.Arrays.toString(semanticNames.toArray()));
        List<Dx12BindGroupEntry> entries = compiled.entries();

        // 计算 semantic names 总字节数
        int semanticCount = semanticNames.size();
        int semanticTotalBytes = 0;
        for (String sn : semanticNames) {
            semanticTotalBytes += sn.getBytes(java.nio.charset.StandardCharsets.UTF_8).length;
        }

        int size = 4 + vsBytes.length + 4 + psBytes.length;   // vsLen+vs + psLen+ps
        size += 4 + colorCount * 12;                          // colorCount + per color (int + 8 bytes)
        size += 1 + (hasDepth ? (4 + 2) : 0);                 // hasDepth + depth state
        size += 4 + 1 + 4;                                    // topology + cullEnabled + polygonMode
        size += 4 + inputElements.size() * (4 * 6);           // inputElementCount + per element
        size += 4 + semanticCount * 4 + semanticTotalBytes;   // semanticCount + per name (len+bytes)
        size += 4 + entries.size() * 2;                       // entryCount + per entry (type, register)

        ByteBuffer desc = ByteBuffer.allocateDirect(size).order(ByteOrder.LITTLE_ENDIAN);
        desc.putInt(vsBytes.length);
        desc.put(vsBytes);
        desc.putInt(psBytes.length);
        desc.put(psBytes);

        desc.putInt(colorCount);
        for (int i = 0; i < colorCount; i++) {
            // 26.4: ColorTargetState no longer carries the attachment format; it comes from the
            // render pass layout captured alongside the pipeline (CompiledRenderPipeline.CreateInfo).
            GpuFormat format = i < colorFormats.size() ? colorFormats.get(i) : null;
            writeColorTarget(desc, colorTargets[i], format);
        }

        desc.put((byte) (hasDepth ? 1 : 0));
        String loc = pipeline.getLocation().toString();
        if (hasDepth) {
            // P31：item_cutout 继承自 ITEM_SNIPPET 的 DepthStencilState.DEFAULT（depthTest=NEVER_PASS），
            // 在有深度缓冲的 GUI atlas pass（flipY=true）中使用时，depthFunc=NEVER 导致所有 fragment
            // 深度测试失败 → 物品全黑消失。覆盖为 GREATER_EQUAL。
            DepthStencilState dss = pipeline.getDepthStencilState();
            if (flipY && (loc.contains("/item_cutout") || loc.contains("/item_translucent"))
                    && dss.depthTest() == CompareOp.NEVER_PASS) {
                dss = new DepthStencilState(CompareOp.GREATER_THAN_OR_EQUAL, dss.writeDepth());
                System.err.println("[dx12-java] [P31] " + loc + " depthTest: NEVER_PASS→GREATER_EQUAL (flipY)");
                System.err.flush();
            }
            writeDepthState(desc, dss);
        }

        // P31/P31c：shader Y-flip 会反转三角形绕序（CCW→CW），若仍按 CullMode=BACK 剔除，所有三角形被判为背面。
        // flipY pass 内所有管线都注入了 Y 翻转（见 Dx12ShaderCompiler），因此必须统一关闭剔除；
        // 仅按管线名匹配会漏掉 entity_solid / entity_translucent / entity_cutout_dissolve 等，
        // 表现为玩家预览人物整体消失或内外翻转。
        boolean cull = pipeline.isCull();
        boolean needsCullDisable = loc.contains("animate_sprite") || flipY;
        if (needsCullDisable) {
            cull = false;
            System.err.println("[dx12-java] [P31] cull=false for " + loc + " (flipY=" + flipY + ")");
            System.err.flush();
        }
        desc.putInt(pipeline.getPrimitiveTopology().ordinal());
        desc.put((byte) (cull ? 1 : 0));
        desc.putInt(pipeline.getPolygonMode().ordinal());

        desc.putInt(inputElements.size());
        for (int[] element : inputElements) {
            desc.putInt(element[0]);  // location
            desc.putInt(element[1]);  // binding
            desc.putInt(element[2]);  // format ordinal
            desc.putInt(element[3]);  // offset
            desc.putInt(element[4]);  // stride
            desc.putInt(element[5]);  // stepRate
        }

        desc.putInt(semanticCount);
        for (String sn : semanticNames) {
            byte[] snBytes = sn.getBytes(java.nio.charset.StandardCharsets.UTF_8);
            desc.putInt(snBytes.length);
            desc.put(snBytes);
        }

        desc.putInt(entries.size());
        for (int i = 0; i < entries.size(); i++) {
            Dx12BindGroupEntry entry = entries.get(i);
            byte type;
            switch (entry.type()) {
                case UNIFORM_BUFFER: type = 0; break;   // CBV
                case SAMPLED_IMAGE:  type = 1; break;   // SRV + sampler
                case TEXEL_BUFFER:   type = 2; break;   // SRV (texel buffer)
                default:             type = 0; break;
            }
            desc.put(type);
            desc.put((byte) i);   // reg = 条目序号（与 HLSL shader register 一一对应）
        }
        desc.flip();
        return desc;
    }

    /**
     * 写入一个颜色目标（12 字节）。{@code null}（withUnusedColorTargetState）
     * 表示该槽位未使用：format=-1（DXGI_FORMAT_UNKNOWN）、无混合、无写入。
     * 布局：format(4) + writeMask(1) + blendEnabled(1) + blend[6]。
     */
    private static void writeColorTarget(ByteBuffer desc, @Nullable ColorTargetState state,
        @Nullable GpuFormat format) {
        if (state == null || format == null) {
            desc.putInt(-1);
            desc.put((byte) 0);  // writeMask
            desc.put((byte) 0);  // blendEnabled
            desc.put((byte) 0);  // srcColor
            desc.put((byte) 0);  // dstColor
            desc.put((byte) 0);  // colorOp
            desc.put((byte) 0);  // srcAlpha
            desc.put((byte) 0);  // dstAlpha
            desc.put((byte) 0);  // alphaOp
            return;
        }
        desc.putInt(format.ordinal());
        desc.put((byte) state.writeMask());
        desc.put((byte) (state.blendFunction().isPresent() ? 1 : 0));
        if (state.blendFunction().isPresent()) {
            BlendFunction blend = state.blendFunction().get();
            desc.put((byte) blend.color().sourceFactor().ordinal());
            desc.put((byte) blend.color().destFactor().ordinal());
            desc.put((byte) blend.color().op().ordinal());
            desc.put((byte) blend.alpha().sourceFactor().ordinal());
            desc.put((byte) blend.alpha().destFactor().ordinal());
            desc.put((byte) blend.alpha().op().ordinal());
        } else {
            desc.put((byte) 0);
            desc.put((byte) 0);
            desc.put((byte) 0);
            desc.put((byte) 0);
            desc.put((byte) 0);
            desc.put((byte) 0);
        }
    }

    /** 写入深度模板状态：depthFormat + depthWrite + depthCompareOp（深度格式固定 D32_FLOAT）。 */
    private static void writeDepthState(ByteBuffer desc, DepthStencilState state) {
        desc.putInt(GpuFormat.D32_FLOAT.ordinal());
        desc.put((byte) (state.writeDepth() ? 1 : 0));
        desc.put((byte) state.depthTest().ordinal());
    }

    /** 着色器编译缓存键：id + 阶段 + defines（镜像官方 VulkanDevice.ShaderCompilationKey）。 */
    private record ShaderCompilationKey(Identifier id, ShaderType type, ShaderDefines defines) {
        @Override
        public String toString() {
            String s = this.id + " (" + this.type + ")";
            return this.defines.isEmpty() ? s : s + " with " + this.defines;
        }
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    private static String parseAdapterName(String probe) {
        if (probe == null || probe.isBlank()) {
            return "D3D12 adapter";
        }
        int sep = probe.indexOf(" (");
        return sep < 0 ? probe : probe.substring(0, sep);
    }

    private static DeviceInfo buildDeviceInfo(String adapterName, long timestampFrequency) {
        float timestampPeriod = timestampFrequency > 0 ? 1.0f / (float) timestampFrequency : 1.0f;
        return new DeviceInfo(
            adapterName,  // name
            "D3D12",      // vendorName
            "D3D12 driver",  // driverInfo
            true,         // isZZeroToOne: D3D12 NDC depth is 0..1
            "DX12",       // backendName
            timestampPeriod,
            // 26.4 replaced maxColorAttachments with maxTexelBufferElements (last component) and
            // expects maxDrawIndirectDrawCount in position 6. It stays 0 deliberately: the
            // GPU-culling DrawIndirect terrain path produced the 26.3 missing-chunk signature and
            // was reverted (docs/STATUS.md, 3e46922). The 1188-draw DrawSeparate path is batched
            // natively instead (dx12DrawIndexedBatch), which preserves the per-chunk root CBV.
            // maxTexelBufferElements = 2^27 (D3D12 tier-1 limit) gives the 64 MiB staging buffer
            // SectionRenderDispatcher derives from it (0 here meant "staging buffer of size 0").
            new DeviceLimits(16, 256, 16384, Long.MAX_VALUE, 4096, 0, 134217728),
            // 26.4 added a leading `dxgiSurface` component. This is the device capability that
            // gates Minecraft's createSurface preference (it passes
            // preferDXGIPresent && features().dxgiSurface()); it is true because every surface
            // this backend creates is an IDXGISwapChain3. It is not a copy of the user's
            // preferDXGIPresent option (whose default is false).
            // multiDrawDirectInterleaved is true because Dx12RenderPassBackend now implements the
            // 26.4 interleaved overload as a single native batch (ABI v2); the separate form stays
            // false (D3D12 has no separate first-index-array binding).
            new DeviceFeatures(Dx12SurfaceContract.DXGI_SURFACE_FEATURE,
                true, true, true, false, true, true, true, true),
            Set.of(),
            new HintsAndWorkarounds(false, false, true, false),
            DeviceType.DISCRETE  // heuristic; refine via DXGI adapter info
        );
    }
}
