package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.commands.GpuFence;
import com.mojang.renderpearl.api.pipeline.CompiledRenderPipeline;
import com.mojang.renderpearl.api.device.GpuDebugOptions;
import com.mojang.blaze3d.pipeline.ShaderSource;
import com.mojang.renderpearl.api.pipeline.ShaderType;
import com.mojang.renderpearl.api.device.BackendCreationException;
import com.mojang.renderpearl.api.commands.CommandEncoder;
import com.mojang.renderpearl.api.device.GpuBackend;
import com.mojang.renderpearl.api.device.GpuDevice;
import com.mojang.renderpearl.api.device.GpuSurface;
import com.mojang.renderpearl.api.device.SurfaceException;
import com.mojang.renderpearl.api.textures.AddressMode;
import com.mojang.renderpearl.api.textures.FilterMode;
import com.mojang.renderpearl.api.textures.GpuSampler;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import com.xgdt.dx12.config.Dx12Config;
import java.nio.ByteBuffer;
import java.util.Locale;
import java.util.OptionalDouble;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.minecraft.client.renderer.pipeline.RenderPipelines;
import net.minecraft.resources.Identifier;
import org.lwjgl.sdl.SDLVideo;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * Direct3D 12 {@link GpuBackend} implementation.
 *
 * Mirrors {@code com.mojang.renderpearl.backend.vulkan.VulkanBackend}'s contract:
 * <ul>
 *   <li>{@link #setWindowHints()} runs inside GLFW's error scope before the
 *       window is created (no hints needed for DX12).</li>
 *   <li>{@link #handleWindowCreationErrors} is only called when
 *       {@code glfwCreateWindow} returns 0.</li>
 *   <li>{@link #createDevice} is called once the window exists; it runs the
 *       full D3D12 self-test chain and, when it passes, returns a live
 *       {@link Dx12Device} that drives the vanilla render flow (P6+).</li>
 * </ul>
 */
@Environment(EnvType.CLIENT)
public class Dx12Backend implements GpuBackend {
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    /** Window created by {@link #createWindow}: 26.3 hands window ownership to the backend. */
    private volatile long window;

    @Override
    public String getName() {
        return "DX12";
    }

    /**
     * 26.2 left {@code loadLibrary}/{@code unloadLibrary}/{@code createWindow} as defaults on
     * {@link GpuBackend}; 26.3 makes them abstract because the backend now owns window creation
     * (SDL3 replaced GLFW). DirectXmod only needs a plain window, since it drives its own DXGI
     * swapchain off the HWND, so no GL/Vulkan window flags are requested.
     */
    @Override
    public void loadLibrary() throws BackendCreationException {
        try {
            // Touching the class runs dx12_mc.dll extraction + System.load, and reports a
            // missing/incompatible native library at the same point GL/Vulkan do.
            if (!Dx12Native.isLoaded()) {
                throw new IllegalStateException("dx12_mc.dll was not loaded");
            }
        } catch (Throwable t) {
            throw new BackendCreationException("DX12 native library failed to load: " + t,
                BackendCreationException.Reason.PLATFORM_ERROR);
        }
    }

    @Override
    public void unloadLibrary() {
        // A JNI library cannot be unloaded safely; the GL/Vulkan backends unload a driver
        // instead. Nothing to release for D3D12.
    }

    @Override
    public long createWindow(String title, int width, int height, long monitor) {
        long handle = SDLVideo.SDL_CreateWindow(title, width, height, monitor);
        this.window = handle;
        if (handle == 0L) {
            LOGGER.error("[dx12] SDL_CreateWindow failed for '{}' ({}x{})", title, width, height);
        }
        return handle;
    }

    @Override
    public GpuDevice createDevice(String name, int dataVersion, GpuDebugOptions debugOptions)
        throws BackendCreationException {
        // P6: createDevice returns a real, live GpuDevice. The game then drives
        // the full vanilla render flow through our backend (RenderSystem
        // initRenderer, surface, per-frame render passes, present) with no
        // GL/Vulkan fallback. Self-tests run against the live device; only a
        // failure closes it and rethrows so the game can fall back.
        try {
            // HDR10 presentation config (hdr / hdr_paper_white_nits). Must reach the native
            // side before the first swapchain is created: the format (R10G10B10A2 + PQ/P2020
            // vs R8G8B8A8 SDR) is fixed at swapchain creation.
            pushHdrConfig();
            // 26.3 no longer passes the vanilla ShaderSource into createDevice; Dx12Device picks
            // it up from the first compilePipeline() call the frontend device receives.
            Dx12Device device = new Dx12Device((ShaderSource) null);
            // Product gate (PRODUCT §0.3, porting-manifest tier R0): refuse a GPU that is not AMD
            // RDNA4. The Rust device layer enforces the same rule with the authoritative DXGI
            // vendor id; this check also covers the frozen C++ lane and lands one clear message in
            // latest.log before the self-tests.
            try {
                enforceJavaProductGate(device);
            } catch (BackendCreationException refusal) {
                device.close();
                throw refusal;
            }
            // 26.4: FrontendCommandEncoder/Surface need the frontend device, so build it first and
            // return this exact instance to the game.
            com.mojang.renderpearl.frontend.FrontendGpuDevice frontend =
                new com.mojang.renderpearl.frontend.FrontendGpuDevice(device, debugOptions);
            try {
                selfTestJavaResources(device);
                selfTestCommandLayer(device);
                // The native pipeline path is exercised by the game's own resource reload instead:
                // 26.4 removed the static RenderPipelines.GUI constants this self-test needed.
                if (this.window != 0L) {
                    selfTestSurface(device, frontend, this.window);
                } else {
                    LOGGER.warn("[dx12] no backend-created window; skipping the surface self-test");
                }
            } catch (Throwable t) {
                device.close();
                throw t;
            }
            // P6 诊断：自测阶段用嵌入 GLSL 填充了 pipeline cache，且 DIAG 绿色覆盖已生效。
            // 必须在返回给游戏前清除，否则 getOrCompilePipeline 会命中自测缓存条目，
            // 导致真实游戏 shader 从未被编译，屏幕显示的是自测阶段的嵌入 shader 输出（紫色）。
            device.clearPipelineCache();
            // 设备就绪后把配置里的上采样参数推送到原生 blit 管线。
            pushUpscaleParams();
            // FSR 4 quality preset: must track render_scale or the NativeAA / Quality /
            // Performance selection disagrees with the actual render target ratio.
            pushFsr4Config();
            // Java-configurable FSR4 / Ray Regeneration provider tuning overrides (0 = provider
            // default, pushed as NaN so native makes no ffxConfigure call for that key).
            pushFfxProviderTuning();
            // 同上，把帧生成参数推送到原生渲染线程。
            pushFrameGenParams();
            // NVIDIA NGX/DLSS and Intel XeSS config pushes stay removed: the AMD-only
            // settings surface has no controls for them and Dx12Config no longer loads their
            // keys. Dx12Native keeps the native declarations only for ABI v1 parity.
            // AMD FSR Frame Generation（amd_fg，默认 0）：必须在任何 surface 创建
            // 之前推送——原生侧在 surface 配置阶段决定是否接管 swapchain。
            pushAmdFgConfig();
            // RTX-Remix-style local block lights (Remix port phase 1, rtx_lights, default 0):
            // scaffold push so the native side can log the configuration and own the light buffer.
            pushRtxLightsConfig();
            // RTGI lighting pipeline selector (rt_lighting, default 0 = legacy sun-cone mask).
            pushRtxLightingConfig();
            // 26.4: the frontend device no longer exposes a RenderPipeline/ShaderSource compile
            // hook; it validates the CreateInfo and forwards it to
            // Dx12Device.compilePipeline(CreateInfo). The vanilla frontend implementation is
            // therefore enough — no subclass is needed.
            // The backend is live: GameRendererOitMixin may now force improved transparency off
            // (26.4 OIT needs Vulkan input attachments this backend cannot bind).
            Dx12OitSupport.noteBackendActive();
            return frontend;
        } catch (BackendCreationException refusal) {
            // Already the product message; do not wrap it in "DX12 self-test failed".
            throw refusal;
        } catch (Throwable t) {
            if (AdapterGate.isUnsupportedGpuFailure(t)) {
                throw refusedByNativeGate(t);
            }
            LOGGER.error("[dx12] D3D12 self-test failed", t);
            throw new BackendCreationException(
                "DX12 self-test failed: " + t, BackendCreationException.Reason.OTHER);
        }
    }

    /**
     * The Java half of the RDNA4-only product gate.
     *
     * <p>Runs once, immediately after the native device exists and before any self-test or
     * resource creation. {@link AdapterGate#classify(String)} maps the active adapter name onto
     * the product classes; anything that is not RDNA4 is refused with a message that states the
     * requirement, the missing hardware and that there is no OpenGL/Vulkan fallback. The
     * documented oracle/parity override ({@code DX12_ALLOW_UNSUPPORTED_ADAPTER=1}) downgrades
     * the refusal to one {@code [dx12-gate] OVERRIDE} warning.
     *
     * @param device the freshly created device
     * @throws BackendCreationException when the adapter is unsupported and no override is active
     */
    private static void enforceJavaProductGate(Dx12Device device) throws BackendCreationException {
        String adapterName = device.getDeviceInfo().name();
        if (adapterName == null || adapterName.isBlank() || adapterName.startsWith("ERROR:")
            || "<unknown adapter>".equals(adapterName)) {
            // The frozen C++ lane returns "ERROR: …" from dx12CreateDevice instead of throwing;
            // that is a real device failure, already logged, and the self-tests will fail next.
            // Classifying the error text would mislabel it as an unsupported GPU.
            LOGGER.warn("[dx12-gate] adapter name \"{}\" cannot be classified; deferring to the "
                + "device self-tests", adapterName);
            return;
        }
        AdapterGate.AdapterClass adapterClass = AdapterGate.classify(adapterName);
        boolean override = AdapterGate.allowUnsupportedAdapter();
        LOGGER.info("[dx12-gate] adapter \"{}\" class={} supported={} override={}",
            adapterName, adapterClass, adapterClass.supported(), override);
        if (!AdapterGate.requiresRefusal(adapterClass)) {
            return;
        }
        String refusal = AdapterGate.refusalMessage(adapterName, adapterClass);
        if (override) {
            LOGGER.warn("[dx12-gate] OVERRIDE {}: {} - continuing for the oracle/parity lane only",
                AdapterGate.ALLOW_UNSUPPORTED_ENV, refusal);
            return;
        }
        LOGGER.error("[dx12-gate] REFUSED {}", refusal);
        throw new BackendCreationException(refusal, BackendCreationException.Reason.OTHER);
    }

    /**
     * Turn the native device gate's refusal into the product message.
     *
     * <p>The Rust gate returns {@code GpuError::UnsupportedAdapter}, which crosses JNI as an
     * {@link IllegalStateException} whose text carries {@link AdapterGate#REQUIREMENT_TEXT}. The
     * native text names the adapter and its vendor id, so it is appended as detail instead of
     * being discarded by the generic "self-test failed" wrapper.
     */
    private static BackendCreationException refusedByNativeGate(Throwable failure) {
        String detail = failure.getMessage() == null ? failure.toString() : failure.getMessage();
        LOGGER.error("[dx12-gate] REFUSED by the native adapter gate: {}", detail);
        String message = "Unsupported GPU: the D3D12 adapter gate refused this machine. Redstone "
            + "Render runs only on AMD RDNA4; the product requirement is \""
            + AdapterGate.REQUIREMENT_TEXT + "\" (AMD Radeon RX 9000 series or Radeon AI PRO R9700). "
            + "This product line does not fall back to the OpenGL or Vulkan renderer. Native detail: "
            + detail;
        return new BackendCreationException(message, BackendCreationException.Reason.OTHER);
    }

    /**
     * 把配置中的上采样参数推送到原生一侧。
     *
     * <p>{@code upscale_mode} 只决定 FSR 4 未接管输出时的回退 blit 滤镜（0 = 双线性，
     * 1 = CAS）。{@code upscale_sharpness}（0..100）除以 100 后作为同一份归一化锐化值推送：
     * FSR 4 生效时它写入 {@code ffxDispatchDescUpscale.enableSharpening/sharpness}（0 关闭，
     * 其余按 0..1 传给 FSR 4 的锐化通道，下一帧生效，不重建上下文）；FSR 4 未接管输出且
     * 回退滤镜为 CAS 时它仍是 CAS 的锐化强度。设备创建后调用一次；视频设置里改动时也可直接调用。
     */
    public static void pushUpscaleParams() {
        Dx12Config cfg = Dx12Config.getInstance();
        Dx12Native.dx12SetUpscaleParams(cfg.getUpscaleMode(), cfg.getUpscaleSharpness() / 100.0f);
    }

    /**
     * Push the HDR10 presentation config ({@code hdr}, {@code hdr_paper_white_nits}).
     *
     * <p>Must run before the first surface/swapchain is created: the native side picks the
     * swapchain format and DXGI colour space once, when the swapchain is created
     * ({@code R10G10B10A2_UNORM} + PQ/P2020 for HDR10 vs {@code R8G8B8A8_UNORM} + sRGB for SDR).
     * {@code hdr=0} (the shipped default) is a no-op that pushes the switch and leaves the
     * presentation path byte-identical to the pre-HDR build.
     *
     * <p>The actual on/off decision still depends on the display: {@code hdr=1} means "auto"
     * (only when the monitor's current DXGI colour space is PQ/scRGB, i.e. Windows HDR is on);
     * {@code hdr=2} forces the HDR10 swapchain and is meant for probes / HDR displays whose
     * Windows toggle is off.
     */
    public static void pushHdrConfig() {
        Dx12Config cfg = Dx12Config.getInstance();
        try {
            Dx12Native.dx12SetHdrConfig(cfg.getHdr(), cfg.getHdrPaperWhiteNits());
        } catch (Throwable t) {
            // An older DLL has no dx12SetHdrConfig symbol: never let that stop the backend.
            LOGGER.warn("[dx12] HDR config push failed: {}", t.toString());
            return;
        }
        LOGGER.info("[dx12] HDR config: hdr={} paper_white={} nits",
            cfg.getHdr(), cfg.getHdrPaperWhiteNits());
    }

    /** Native HDR status line (display colour space, peak luminance, active mode). */
    public static String getHdrStatus() {
        if (!Dx12Native.isLoaded()) {
            return "";
        }
        try {
            return Dx12Native.dx12GetHdrStatus();
        } catch (Throwable t) {
            return "";
        }
    }

    /**
     * Push the FSR 4 quality preset that matches {@code render_scale}, so the upscaler's
     * NativeAA / Quality / Balanced / Performance selection agrees with the real render
     * target size (100 % = NativeAA 1.0x, 67 % = Quality 1.5x, 50 % = Performance 2.0x).
     * Called at backend init and after an in-game render-scale change.
     */
    public static void pushFsr4Config() {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        Dx12Config cfg = Dx12Config.getInstance();
        int scale = cfg.getRenderScale();
        int quality = scale >= 80 ? 0 : scale >= 62 ? 1 : scale >= 54 ? 2 : scale >= 45 ? 3 : 4;
        try {
            Dx12Native.dx12Fsr4SetConfig(true, quality);
        } catch (Throwable t) {
            LOGGER.warn("[dx12] FSR4 config push failed: {}", t.toString());
        }
    }

    /**
     * Push the Java FFX provider tuning overrides to native.
     *
     * <p>Every key is sent, including the default sentinel: a slider at position 0
     * becomes {@code Float.NaN}, which native interprets as "clear this override and
     * keep the provider's own default". Native calls {@code ffxConfigure} only for
     * finite overrides, when the provider context is next created, so the default
     * configuration makes no provider call and preserves provider defaults.
     */
    public static void pushFfxProviderTuning() {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        Dx12Config cfg = Dx12Config.getInstance();
        try {
            for (int effect = 0; effect <= Dx12Config.FFX_TUNING_EFFECT_RR; effect++) {
                for (int key = 0; key < Dx12Config.ffxTuningKeyCount(effect); key++) {
                    Dx12Native.dx12FfxSetProviderTuning(effect, key,
                        cfg.getFfxTuningValue(effect, key));
                }
            }
        } catch (Throwable t) {
            // An older DLL without the additive symbol must not stop the backend; the
            // environment-only tuning remains in force for that DLL.
            LOGGER.warn("[dx12] FFX provider tuning push failed: {}", t.toString());
        }
    }

    /**
     * 把配置中的帧生成参数推送到原生渲染线程。
     * 设备创建后调用一次；视频设置里改动时也可直接调用。
     */
    public static void pushFrameGenParams() {
        Dx12Config cfg = Dx12Config.getInstance();
        // 内置插帧开关（frame_gen）：产品里唯一的帧生成开关。
        int mode = cfg.isCustomFrameGenActive() ? 1 : 0;
        Dx12Native.dx12SetFrameGenParams(mode, cfg.getFrameGenStrength() / 100.0f);
    }

    /**
     * 把 {@code amd_fg} 开关推送到原生侧。
     *
     * <p>必须在 surface 创建之前调用：原生 surface 配置阶段会据此决定是否把
     * swapchain 换成 FFX 的 FrameInterpolationSwapchain。amd_fg=0（默认）时这
     * 是一次空操作，呈现路径与未接入该特性时完全一致。
     */
    public static void pushAmdFgConfig() {
        Dx12Config cfg = Dx12Config.getInstance();
        try {
            Dx12Native.dx12SetAmdFgConfig(cfg.getAmdFg() == 1);
        } catch (Throwable t) {
            LOGGER.warn("[dx12] AMD FG config push failed: {}", t.toString());
            return;
        }
        // 运动闸门阈值（fg_interp_gate_px，默认 0 = 关闭）：>= 该值时帧生成暂停。
        // 单独 try：即使 DLL 还没有这个符号，也不能影响 amd_fg 的推送。
        try {
            Dx12Native.dx12SetAmdFgInterpGatePx(cfg.getFgInterpGatePx());
        } catch (Throwable t) {
            LOGGER.warn("[dx12] AMD FG interp-gate push failed: {}", t.toString());
        }
        LOGGER.info("[dx12] AMD FG config: amd_fg={} fg_interp_gate_px={}",
            cfg.getAmdFg(), cfg.getFgInterpGatePx());
    }

    /**
     * RTX-Remix-style local block lights (port phase 1, config key {@code rtx_lights}, default 0).
     * Pushes the feature switch and the light cap; the collector/light buffer lands on the native
     * side in the next phase. Kept separate from {@link #pushAmdFgConfig()} so a missing native
     * symbol (older DLL) cannot affect frame generation.
     */
    public static void pushRtxLightsConfig() {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        Dx12Config cfg = Dx12Config.getInstance();
        try {
            Dx12Native.dx12RtxLightsConfigure(cfg.getRtxLights() == 1, 256);
        } catch (Throwable t) {
            LOGGER.warn("[dx12] rtx_lights config push failed: {}", t.toString());
        }
    }

    /**
     * RTGI radiance-pipeline selector (config key {@code rt_lighting}, default 0 = legacy sun-cone mask).
     * Separate try/catch so a missing native symbol on an older DLL cannot affect the other pushes.
     */
    public static void pushRtxLightingConfig() {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        Dx12Config cfg = Dx12Config.getInstance();
        try {
            Dx12Native.dx12RtxLightingConfigure(cfg.getRtLighting());
        } catch (Throwable t) {
            LOGGER.warn("[dx12] rt_lighting config push failed: {}", t.toString());
        }
    }

    /** AMD FG 运行时状态（渲染帧/插值帧/frameID），供视频设置页/诊断显示。 */
    public static boolean isAmdFgActive() {
        try {
            return Dx12Native.dx12AmdFgIsActive();
        } catch (Throwable ignored) {
            return false;
        }
    }

    public static String getAmdFgStatus() {
        try {
            return Dx12Native.dx12GetAmdFgStatus();
        } catch (Throwable t) {
            return "AMD FG: n/a (" + t + ")";
        }
    }

    /**
     * Exercise every P2 resource method through the real JNI path so a broken
     * native binding fails loudly here instead of during vanilla initRenderer.
     */
    private static void selfTestJavaResources(Dx12Device device) {
        // texture: RGBA8_UNORM, 64x64, TEXTURE_BINDING|RENDER_ATTACHMENT
        GpuTexture texture = device.createTexture("dx12-selftest",
            GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_RENDER_ATTACHMENT,
            GpuFormat.RGBA8_UNORM, 64, 64, 1, 1);
        // sampler: REPEAT/REPEAT, NEAREST/NEAREST, aniso=1
        GpuSampler sampler = device.createSampler(AddressMode.REPEAT, AddressMode.REPEAT,
            FilterMode.NEAREST, FilterMode.NEAREST, 1, OptionalDouble.of(16.0));
        // buffer: MAP_WRITE, map -> write -> unmap
        GpuBuffer buffer = device.createBuffer(() -> "dx12-selftest",
            GpuBuffer.USAGE_MAP_WRITE | GpuBuffer.USAGE_COPY_DST, 1024);
        try (GpuBufferSlice.MappedView view = buffer.map(0, 1024, false, true)) {
            ByteBuffer data = view.data();
            data.put(0, (byte) 0x5A);
            data.put(1023, (byte) 0x5A);
            if ((data.get(0) & 0xFF) != 0x5A || (data.get(1023) & 0xFF) != 0x5A) {
                throw new IllegalStateException("buffer map write/read mismatch");
            }
        }
        // view over the texture
        device.createTextureView(texture, 0, texture.getMipLevels()).close();
        buffer.close();
        sampler.close();
        texture.close();
        LOGGER.info("[dx12] Java resource self-test OK (texture/buffer/sampler/view via JNI)");
    }

    /**
     * Exercise the P3 command layer through the real JNI path: record
     * uploads/copies into a command list, submit through the fence, and verify
     * both a buffer copy readback and a texture write/readback round-trip.
     */
    private static void selfTestCommandLayer(Dx12Device device) {
        int size = 256;
        GpuBuffer src = device.createBuffer(() -> "dx12-selftest-src",
            GpuBuffer.USAGE_COPY_DST | GpuBuffer.USAGE_COPY_SRC, size);
        GpuBuffer dst = device.createBuffer(() -> "dx12-selftest-dst",
            GpuBuffer.USAGE_MAP_READ, size);
        ByteBuffer data = ByteBuffer.allocate(size);
        for (int i = 0; i < size; ++i) {
            data.put(i, (byte) (i & 0xFF));
        }

        int texSize = 8;
        GpuTexture tex = device.createTexture("dx12-selftest-tex",
            GpuTexture.USAGE_TEXTURE_BINDING, GpuFormat.RGBA8_UNORM, texSize, texSize, 1, 1);
        GpuBuffer texDst = device.createBuffer(() -> "dx12-selftest-texdst",
            GpuBuffer.USAGE_MAP_READ, (long) texSize * texSize * 4);
        ByteBuffer texData = ByteBuffer.allocate(texSize * texSize * 4);
        for (int i = 0; i < texData.capacity(); ++i) {
            texData.put(i, (byte) (i & 0xFF));
        }

        Dx12CommandEncoderBackend encoder = new Dx12CommandEncoderBackend();
        try {
            GpuFence fence = encoder.createFence();
            encoder.writeToBuffer(src.slice(), data);
            encoder.copyToBuffer(src.slice(), dst.slice());
            encoder.writeToTexture(tex, texData, 0, 0, 0, 0, texSize, texSize);
            encoder.copyTextureToBuffer(tex, texDst, 0, () -> {}, 0);
            encoder.submit();
            if (!fence.awaitCompletion(5000L)) {
                throw new IllegalStateException("command submit timed out after 5s");
            }
            fence.close();

            // Buffer readback: every byte must survive the copy.
            try (GpuBufferSlice.MappedView view = dst.map(0, size, true, false)) {
                ByteBuffer read = view.data();
                // One complete line, not a chain of print/printf calls: Minecraft's stderr
                // capture has been observed to keep only the tail of a multi-call partial line,
                // which is how the 23:02/23:17/23:25 failures lost the mismatch neighbors.
                System.err.println("[dx12-java] self-test: reading dst readback, size=" + size
                    + " src.size=" + src.size() + " dst.size=" + dst.size()
                    + " src.handle=0x" + Long.toHexString(((Dx12GpuBuffer) src).handle())
                    + " dst.handle=0x" + Long.toHexString(((Dx12GpuBuffer) dst).handle())
                    + " dst.usage=" + Integer.toBinaryString(dst.usage()));
                System.err.flush();
                for (int i = 0; i < size; ++i) {
                    int actual = read.get(i) & 0xFF;
                    int expected = i & 0xFF;
                    if (actual != expected) {
                        int start = Math.max(0, i - 8);
                        int end = Math.min(size, i + 8);
                        System.err.println(String.format(Locale.ROOT,
                            "[dx12-java] buffer copy readback mismatch at %d: expected=0x%02X "
                                + "actual=0x%02X actual[%d..%d]=[%s] expected[%d..%d]=[%s] "
                                + "dstOffset=0 copyBytes=%d dst.size=%d dst.handle=0x%X",
                            i, expected, actual, start, end, hexDump(read, start, end),
                            start, end, expectedRange(start, end), size, dst.size(),
                            ((Dx12GpuBuffer) dst).handle()));
                        System.err.flush();
                        throw new IllegalStateException("buffer copy readback mismatch at " + i);
                    }
                }
            }

            // Texture readback: native writes tightly-packed rows (rowBytes per
            // row), matching what the caller allocated.
            int rowPitch = texSize * 4;
            try (GpuBufferSlice.MappedView view = texDst.map(0, texDst.size(), true, false)) {
                ByteBuffer read = view.data();
                for (int row = 0; row < texSize; ++row) {
                    for (int col = 0; col < texSize; ++col) {
                        int expected = (row * texSize + col) * 4 & 0xFF;  // texData first channel
                        if ((read.get(row * rowPitch + col * 4) & 0xFF) != expected) {
                            System.err.println("[dx12-java] texture readback mismatch at (" + col
                                + "," + row + "): expected=0x" + Integer.toHexString(expected)
                                + " actual=0x"
                                + Integer.toHexString(read.get(row * rowPitch + col * 4) & 0xFF)
                                + " tex=" + texSize + "x" + texSize + " rowPitch=" + rowPitch
                                + " texDst.size=" + texDst.size()
                                + " texDst.handle=0x" + Long.toHexString(((Dx12GpuBuffer) texDst).handle()));
                            System.err.flush();
                            throw new IllegalStateException(
                                "texture readback mismatch at (" + col + "," + row + ")");
                        }
                    }
                }
            }
        } finally {
            encoder.close();
            texDst.close();
            tex.close();
            dst.close();
            src.close();
        }
        LOGGER.info("[dx12] Command layer self-test OK (submit/fence/copy/readback via JNI)");
    }

    private static String hexDump(ByteBuffer data, int start, int end) {
        StringBuilder out = new StringBuilder((end - start) * 5);
        for (int i = start; i < end; ++i) {
            if (i > start) {
                out.append(',');
            }
            out.append(String.format(Locale.ROOT, "0x%02X", data.get(i) & 0xFF));
        }
        return out.toString();
    }

    private static String expectedRange(int start, int end) {
        StringBuilder out = new StringBuilder((end - start) * 5);
        for (int i = start; i < end; ++i) {
            if (i > start) {
                out.append(',');
            }
            out.append(String.format(Locale.ROOT, "0x%02X", i & 0xFF));
        }
        return out.toString();
    }

    /**
     * P5：创建 DXGI swapchain（绑定真实窗口 HWND）→ 配置 → acquire →
     * 用纯黑色清空 Backbuffer（原生 null-source clear）→ submit → present。
     * 首帧会向 MC 真实窗口 present 一次黑色，用于验证渲染链路是否打通。
     * 随后回退不影响游戏（游戏有自己的 surface/lifecycle）。
     *
     * <p>26.4 surface semantics are asserted here, not assumed: the constructor passes
     * {@code preferDXGI=true} (the value {@code Minecraft} passes when the option is on), the
     * surface must report {@code isDXGI()==true}, and the advertised present modes must be the
     * DXGI subset ({@code FIFO} always present, {@code FIFO_RELAXED} never present).
     *
     * 注意：使用 Dx12GpuSurface 而非 GpuSurface 包装类，因为 clearBackBuffer 走
     * 非 blit 路径（null srcTex = ClearRenderTargetView），绕过了 hasBlittedTexture
     * 标志，GpuSurface.present() 会因此抛出 IllegalStateException。
     */
    private static void selfTestSurface(Dx12Device device,
        com.mojang.renderpearl.frontend.FrontendGpuDevice frontend, long window)
        throws SurfaceException {
        Dx12CommandEncoderBackend encoderBackend = new Dx12CommandEncoderBackend();
        // 26.4: FrontendCommandEncoder takes the frontend device (not the backend device).
        // The profiler argument was null in 26.2 as well (diagnostics only).
        CommandEncoder encoder = new com.mojang.renderpearl.frontend.FrontendCommandEncoder(
            null, frontend, encoderBackend);
        Dx12GpuSurface dxSurface = null;
        try {
            // The game's real value when preferDXGIPresent is enabled. Passing false here was
            // the old bug: it treated the 26.4 preference as if it were vsync.
            dxSurface = (Dx12GpuSurface) device.createSurface(window, () -> true, true);
            if (!frontend.getDeviceInfo().features().dxgiSurface()) {
                throw new IllegalStateException(
                    "DeviceFeatures.dxgiSurface is false for a DXGI-only backend");
            }
            if (!dxSurface.isDXGI()) {
                throw new IllegalStateException(
                    "D3D12 surface reported isDXGI=false");
            }
            if (!dxSurface.supportedPresentModes().contains(GpuSurface.PresentMode.FIFO)) {
                throw new IllegalStateException(
                    "DXGI surface does not advertise FIFO: " + dxSurface.supportedPresentModes());
            }
            if (dxSurface.supportedPresentModes().contains(GpuSurface.PresentMode.FIFO_RELAXED)) {
                throw new IllegalStateException(
                    "DXGI surface advertises FIFO_RELAXED, which the 26.4 DXGI contract rejects");
            }
            GpuSurface.PresentMode mode = GpuSurface.PresentMode.getSupportedVsyncMode(
                dxSurface.supportedPresentModes(), false);
            System.err.println("[dx12-java] selfTestSurface: preferDXGI=true actual isDXGI=true"
                + " dxgiSurface=true modes=" + dxSurface.supportedPresentModes()
                + " selected=" + mode);
            dxSurface.configure(new GpuSurface.Configuration(640, 480, mode));
            dxSurface.acquireNextTexture();

            // 纯黑色清空 Backbuffer（null texture = 不做 copy，只做 ClearRenderTargetView）
            dxSurface.clearBackBuffer(encoderBackend);

            GpuFence fence = encoder.createFence();
            encoder.submit();
            // 必须等 GPU 完成 clear 后再销毁 swapchain，否则 backbuffer 在被使用时释放。
            if (!fence.awaitCompletion(5000L)) {
                throw new IllegalStateException("surface self-test submit timed out");
            }
            fence.close();
            dxSurface.present();
            System.err.println("[dx12-java] selfTestSurface: presented BLACK to real window — "
                + "a black frame proves the DXGI present path is alive");
        } finally {
            if (dxSurface != null) {
                dxSurface.close();
            }
            encoderBackend.close();
        }
        LOGGER.info("[dx12] Surface self-test OK (black null-source clear + present via JNI on real window)");
    }
}
