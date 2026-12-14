package com.xgdt.dx12.dx12;

import com.mojang.blaze3d.pipeline.RenderTarget;
import com.mojang.renderpearl.backend.api.CommandEncoderBackend;
import com.mojang.renderpearl.api.device.GpuSurface;
import com.mojang.renderpearl.backend.api.GpuSurfaceBackend;
import com.mojang.renderpearl.api.device.SurfaceException;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.minecraft.client.Minecraft;

/**
 * D3D12-backed {@link GpuSurfaceBackend} (DXGI flip-model swapchain).
 *
 * <p>This is the native-D3D12 analogue of Mojang's
 * {@code com.mojang.renderpearl.backend.vulkan.D3D12GpuSurface}. That class is a Vulkan↔D3D12
 * interop surface (imported images/memories, a shared fence and an imported semaphore); this one
 * is simpler on purpose: the swapchain is created from the window HWND for our own command
 * queue, resized in {@link #configure}, blitted from the intermediate render target via the
 * current command encoder, and presented on that same queue.
 *
 * <p>26.4 semantics mapped here (pinned by {@code scripts/verify-surface-26.4.ps1}):
 * <ul>
 *   <li>{@code createSurface(..., boolean)}'s boolean is {@code preferDXGI}, not vsync. A native
 *       D3D12 backend only has DXGI-backed surfaces, so both values produce the same surface;
 *       the constructor records which preference was requested.</li>
 *   <li>{@link #isDXGI()} reports the actual surface ({@code true}), not the preference.</li>
 *   <li>vsync is selected independently through {@link GpuSurface.Configuration#presentMode()}.
 *       Present-mode ordinals are filtered to the 26.4 DXGI contract by
 *       {@link Dx12SurfaceContract#advertisedModes(int[])}.</li>
 * </ul>
 */
@Environment(EnvType.CLIENT)
public class Dx12GpuSurface implements GpuSurfaceBackend {
    private final long handle;
    /** 26.4's {@code createSurface} hint. Recorded for diagnostics only; see {@link #isDXGI()}. */
    private final boolean preferDXGI;
    private final List<GpuSurface.PresentMode> presentModes = new ArrayList<>();
    private boolean closed;
    /** P6 诊断：每 ~60 帧读回一次 back buffer 采样像素（确认画面实际内容）。 */
    private int debugReadbackCounter;
    /** P6 诊断：缓存最近一次 blit 的 color texture handle，用于直接读回验证。 */
    private long lastColorTextureHandle = 0L;
    /**
     * P48（多帧飞行）：{@link #acquireNextTexture()} 不再立即 acquire back buffer，而是把
     * 真实 acquire 推迟到 blit 之前（{@link #ensureAcquired()}）。
     * MC 每帧顺序为 acquire → 整帧录制（~4-5ms）→ blit → submit → present，原实现在帧首
     * （acquire）就阻塞等待上一帧 Present 完成（实测 0.13-1.7ms）；推迟后该等待与本帧录制
     * 重叠，通常为 0ms。GpuSurface 包装层的 hasImageAcquired 不受影响（isAcquired 仍为 true）。
     */
    private boolean acquireDeferred = false;
    /** 推迟的 acquire 已失败：下一帧 acquireNextTexture 抛 SurfaceException 触发 MC 重建 surface。 */
    private boolean acquireDeferredFailed = false;

    public Dx12GpuSurface(long hwnd, boolean preferDXGI) {
        this.preferDXGI = preferDXGI;
        this.handle = Dx12Native.dx12CreateSurface(hwnd);
        if (this.handle == 0) {
            throw new IllegalStateException("dx12CreateSurface returned a null handle");
        }
        int[] modes = Dx12SurfaceContract.advertisedModes(Dx12Native.dx12SurfacePresentModes());
        GpuSurface.PresentMode[] all = GpuSurface.PresentMode.values();
        for (int mode : modes) {
            if (mode >= 0 && mode < all.length) {
                this.presentModes.add(all[mode]);
            }
        }
        System.err.println("[dx12-java] surface: "
            + Dx12SurfaceContract.describePreference(preferDXGI)
            + " modes=" + this.presentModes);
    }

    /**
     * 26.4: whether this surface is DXGI-backed (as opposed to a Vulkan/wayland-style surface).
     *
     * <p>True for every surface this backend creates, including the DirectComposition fallback:
     * both are {@code IDXGISwapChain3} objects. Do not return {@link #preferDXGI} here — the
     * game uses this answer to decide whether borderless-fullscreen padding is needed, and
     * echoing the hint would produce the wrong window geometry when the user turns
     * {@code preferDXGIPresent} off.
     */
    @Override
    public boolean isDXGI() {
        return Dx12SurfaceContract.actualIsDXGI(this.preferDXGI);
    }

    @Override
    public void configure(GpuSurface.Configuration config) throws SurfaceException {
        // Mirror FrontendGpuSurface's containment check. The self-test calls the backend
        // directly, so without this a stale native mode list could configure a mode the game
        // would never have selected.
        if (!this.presentModes.contains(config.presentMode())) {
            throw new SurfaceException("Present mode " + config.presentMode()
                + " is not advertised by this DXGI surface " + this.presentModes);
        }
        // P48：reconfigure 会 ResizeBuffers，作废任何未完成的推迟 acquire。
        this.acquireDeferred = false;
        this.acquireDeferredFailed = false;
        boolean ok = Dx12Native.dx12ConfigureSurface(this.handle, config.width(), config.height(),
            config.presentMode().ordinal());
        System.err.println("[dx12-java] configureSurface: " + config.width() + "x" + config.height()
                + " mode=" + config.presentMode() + " ordinal=" + config.presentMode().ordinal()
                + " vsync=" + (config.presentMode() != GpuSurface.PresentMode.IMMEDIATE)
                + " preferDXGI=" + this.preferDXGI + " ok=" + ok);
        if (!ok) {
            throw new SurfaceException("Failed to configure DX12 surface to "
                + config.width() + "x" + config.height());
        }
    }

    @Override
    public boolean isSuboptimal() {
        return Dx12Native.dx12IsSurfaceSuboptimal(this.handle);
    }

    @Override
    public void acquireNextTexture() throws SurfaceException {
        // P48：上一帧推迟的 acquire 失败过 → 现在补报，让 MC 走 surfaceIsInvalid →
        // reconfigure 路径（在 blit 处抛异常会直接崩游戏）。
        if (this.acquireDeferredFailed) {
            this.acquireDeferredFailed = false;
            throw new SurfaceException("Failed to acquire DX12 back buffer (deferred)");
        }
        // P48（多帧飞行）：不在此处立即 acquire，推迟到 blit 之前——见 ensureAcquired()。
        this.acquireDeferred = true;
    }

    /**
     * P48（多帧飞行）：在真正需要 back buffer 之前（blit 时）才执行 acquire。
     * 此时本帧录制已完成，上一帧 Present 通常早已结束 → acquire 内部的等待为 0ms。
     * 返回 false 表示 acquire 失败，本帧跳过 blit（画面停留上一帧，不崩游戏）。
     */
    private boolean ensureAcquired() {
        if (!this.acquireDeferred) {
            return true;
        }
        this.acquireDeferred = false;
        if (Dx12Native.dx12AcquireSurface(this.handle)) {
            return true;
        }
        System.err.println("[dx12-java] [P48] deferred acquire failed — skipping blit this frame");
        System.err.flush();
        this.acquireDeferredFailed = true;
        return false;
    }

    private static boolean sLogBlitOnce = false;
    private static long sBlitCount = 0L;
    private static boolean sLogPresentOnce = false;
    /**
     * True when {@link #blitFromTexture} ran in the current frame. 26.4 calls the blit every
     * frame; the present-path FSR hook is a fallback for a mode where it is not called
     * (DX12-JAVA-AUDIT §2.8). Reset at the frame boundary in {@link #present()}.
     */
    private boolean blitRanThisFrame = false;

    @Override
    public void blitFromTexture(CommandEncoderBackend commandEncoder, GpuTextureView textureView) {
        if (!sLogBlitOnce) {
            sLogBlitOnce = true;
            System.err.println("[dx12-diag] surface.blitFromTexture called (present path via blit)");
        }        // original body continues below
        if ((++sBlitCount % 600) == 0) {
            System.err.println("[dx12-diag] blitFromTexture #" + sBlitCount
                + " tex=0x" + Long.toHexString(((Dx12GpuTexture) ((Dx12GpuTextureView) textureView).texture()).handle()));
        }
        Dx12RenderProf.begin(Dx12RenderProf.BLIT);
        // P48：真实 acquire 推迟到这里（本帧录制已完成 → 上一帧 Present 早已结束）。
        if (!ensureAcquired()) {
            Dx12RenderProf.end(Dx12RenderProf.BLIT);
            return;
        }
        Dx12CommandEncoderBackend encoder = (Dx12CommandEncoderBackend) commandEncoder;
        // 传 texture.handle()（底层纹理对象），而非 view.handle()（SRV view 对象）。
        // view 是 texture 的视图包装，CopyTextureRegion 需要的是纹理资源本身。
        Dx12GpuTexture tex = (Dx12GpuTexture) ((Dx12GpuTextureView) textureView).texture();
        this.lastColorTextureHandle = tex.handle();
        // FSR 4：把主渲染目标的深度句柄 + 渲染分辨率推给原生侧。
        // 原生 blit 钩子在 endRenderPass 之后运行，届时 ctx->activeDepthTarget 已被
        // 清空，只有 Java 侧还持有这个句柄。只在变化时推送（见 pushFsr4Inputs）。
        this.pushFsr4Inputs();
        // HUD-after-upscale：把 GUI 目标的原生句柄推给原生层。仅在功能开启且本帧
        // GUI 已渲染到独立目标时有效；关闭时该调用是纯 Java 判空（不跨 JNI）。
        Dx12HudTarget.pushOverlay();
        Dx12Native.dx12BlitSurface(encoder.nativeHandle(), this.handle, tex.handle());
        // The blit hook is the FSR path in 26.4 (it dispatches FSR4 for the render→window
        // upscale and increments the native gFsrBlitPathSuccesses). Record that this frame's
        // upscale was owned by blit so present() does not also try the fallback path (§2.8).
        this.blitRanThisFrame = true;
        Dx12RenderProf.end(Dx12RenderProf.BLIT);
        // P6 诊断：blit 后从颜色纹理读回 3x3 像素（waitIdle 保证 GPU 已完成）。
        // 直接读 lastColorTextureHandle（shader 输出目标），而非 surface back buffer（被 blit 覆盖前可能含旧数据）。
        // P29：读回内部 deviceWaitIdle（每 30 帧同步气泡），仅 DX12_LOG_VERBOSE=1 时启用。
        if (Dx12Native.LOG_VERBOSE && this.lastColorTextureHandle != 0L && ++debugReadbackCounter % 30 == 0) {
            int[] rb = Dx12Native.dx12ReadbackTexturePixels(this.lastColorTextureHandle);
            if (rb == null) {
                System.err.println("[dx12-java] [DIAG] colorTex rb NULL handle=0x"
                    + Long.toHexString(this.lastColorTextureHandle & 0xFFFFFFFFL));
            } else {
                int len = rb.length;
                System.err.printf("[dx12-java] [DIAG] colorTex rb ARRAY_LEN=%d handle=0x%08X%n",
                    len, (int)(this.lastColorTextureHandle & 0xFFFFFFFFL));
                if (len >= 4)
                    System.err.printf("  TL(%d,%d,%d,%d) TM(%d,%d,%d,%d) TR(%d,%d,%d,%d)%n",
                        rb[0], rb[1], rb[2], rb[3],
                        rb[4], rb[5], rb[6], rb[7],
                        rb[8], rb[9], rb[10], rb[11]);
                if (len >= 12)
                    System.err.printf("  ML(%d,%d,%d,%d) MC(%d,%d,%d,%d) MR(%d,%d,%d,%d)%n",
                        rb[12], rb[13], rb[14], rb[15],
                        rb[16], rb[17], rb[18], rb[19],
                        rb[20], rb[21], rb[22], rb[23]);
                if (len >= 24)
                    System.err.printf("  BL(%d,%d,%d,%d) BM(%d,%d,%d,%d) BR(%d,%d,%d,%d)%n",
                        rb[24], rb[25], rb[26], rb[27],
                        rb[28], rb[29], rb[30], rb[31],
                        rb[32], rb[33], rb[34], rb[35]);
            }
            // P6 诊断：额外读回 back buffer，确认 blit 是否将绿色写入 swapchain。
            // 用 dx12GetActiveSurfaceHandle() 读游戏实际 surface（而非 this.handle，
            // 后者在 resize 后可能指向已失效的旧 self-test surface）。
            long gameSurface = Dx12Native.dx12GetActiveSurfaceHandle();
            int[] bb = Dx12Native.dx12ReadbackSurfacePixels(gameSurface != 0 ? gameSurface : this.handle);
            if (bb != null && bb.length >= 12) {
                System.err.printf("[dx12-java] [DIAG] backbuf rb ARRAY_LEN=%d surface=0x%08X%n",
                    bb.length, (int)((gameSurface != 0 ? gameSurface : this.handle) & 0xFFFFFFFFL));
                System.err.printf("  TL(%d,%d,%d,%d) TM(%d,%d,%d,%d) TR(%d,%d,%d,%d)%n",
                    bb[0], bb[1], bb[2], bb[3],
                    bb[4], bb[5], bb[6], bb[7],
                    bb[8], bb[9], bb[10], bb[11]);
                System.err.printf("  ML(%d,%d,%d,%d) MC(%d,%d,%d,%d) MR(%d,%d,%d,%d)%n",
                    bb[12], bb[13], bb[14], bb[15],
                    bb[16], bb[17], bb[18], bb[19],
                    bb[20], bb[21], bb[22], bb[23]);
                System.err.printf("  BL(%d,%d,%d,%d) BM(%d,%d,%d,%d) BR(%d,%d,%d,%d)%n",
                    bb[24], bb[25], bb[26], bb[27],
                    bb[28], bb[29], bb[30], bb[31],
                    bb[32], bb[33], bb[34], bb[35]);
            }
        }
    }

    /**
     * 清空当前 back buffer（不依赖源纹理，用于渲染循环自检）。
     * 原生 {@code blitSurface} 的 null-source 分支是纯黑 clear（见 dx12_surface.cpp）。
     * 需要调用方先 acquireNextTexture()，本方法记录命令后返回。
     */
    public void clearBackBuffer(Dx12CommandEncoderBackend encoder) {
        // P48：real acquire 推迟到此处（与 blitFromTexture 一致）。
        if (!ensureAcquired()) {
            return;
        }
        Dx12Native.dx12BlitSurface(encoder.nativeHandle(), this.handle, 0L);
    }

    /** 上一次推送给原生的 FSR 输入（用于"只在变化时推送"）。 */
    private long fsr4LastDepthHandle = Long.MIN_VALUE;
    private int fsr4LastRenderW = -1;
    private int fsr4LastRenderH = -1;

    /**
     * 把主渲染目标的深度句柄与渲染分辨率推给原生侧，供 blit 钩子里的 FSR 使用。
     *
     * <p>每帧调用，但只有句柄/尺寸变化时才真正跨 JNI（渲染目标 resize 会换句柄）。
     * 取不到主目标时推 0，原生侧会退回合成的常量深度并记录原因。
     */
    private void pushFsr4Inputs() {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        long depthHandle = 0L;
        int renderW = 0;
        int renderH = 0;
        Minecraft minecraft = Minecraft.getInstance();
        if (minecraft != null && minecraft.gameRenderer != null) {
            RenderTarget target = minecraft.gameRenderer.mainRenderTarget();
            if (target != null) {
                renderW = target.width;
                renderH = target.height;
                GpuTexture depthTexture = target.getDepthTexture();
                if (depthTexture instanceof Dx12GpuTexture depth) {
                    depthHandle = depth.handle();
                }
            }
        }
        if (depthHandle == this.fsr4LastDepthHandle && renderW == this.fsr4LastRenderW
            && renderH == this.fsr4LastRenderH) {
            return;
        }
        this.fsr4LastDepthHandle = depthHandle;
        this.fsr4LastRenderW = renderW;
        this.fsr4LastRenderH = renderH;
        Dx12Native.dx12Fsr4SetPresentInputs(depthHandle, 0L, renderW, renderH);
        System.err.println("[dx12-java] FSR4 inputs pushed: depth=0x"
            + Long.toHexString(depthHandle) + " render=" + renderW + "x" + renderH);
    }

    @Override
    public void present() {
        Dx12RenderProf.begin(Dx12RenderProf.PRESENT);
        // FSR 4：present 之前先把主渲染目标超分进背缓冲。
        // 原生的 FSR 超分挂在 blitSurface 上，而 26.3 直接渲染进
        // swapchain 纹理，blit 不再是每帧必经之路 → 超分永远拿不到执行机会。
        // 这里改挂 present，失败时静默回落到原有时序。
        //
        // 26.4: the blit hook IS on the path every frame and owns the FSR4 dispatch, so the
        // present hook is a fallback only. Calling it after blit already upscaled this frame
        // could never succeed (native fsr4PresentToBackbuffer returns "already upscaled by blit
        // path this process" once gFsrBlitPathSuccesses > 0, and the async presenter bails before
        // recording) — it paid a JNI call every frame and, in a sync-present mode, recorded into
        // the shared command context from the main thread (DX12-JAVA-AUDIT §2.8). Skip it only
        // when blit ran AND FSR4 is active; a no-blit frame still runs the fallback.
        boolean blitOwnsUpscale = false;
        if (this.blitRanThisFrame) {
            try {
                blitOwnsUpscale = Dx12Native.dx12Fsr4IsActive();
            } catch (Throwable ignored) {
                // Never let the FSR probe stop Present; fall through to the normal fallback path.
            }
        }
        this.blitRanThisFrame = false;   // frame boundary: blitFromTexture sets it again
        if (blitOwnsUpscale) {
            ++sFsr4PresentSkipped;
            if (sFsr4PresentSkipped == 1 || (sFsr4PresentSkipped % 600) == 0) {
                System.err.println("[dx12-java] FSR4 present-path skipped (blit-path FSR already"
                    + " dispatched this frame) count=" + sFsr4PresentSkipped
                    + " attempts=0 — fallback stays armed for a frame without blitFromTexture");
            }
        } else {
            try {
                this.fsr4PresentUpscale();
            } catch (Throwable t) {
                if (!sFsr4PresentErrorLogged) {
                    sFsr4PresentErrorLogged = true;
                    System.err.println("[dx12-java] FSR4 present hook failed (ignored): " + t);
                    t.printStackTrace();
                }
            }
        }
        Dx12Native.dx12PresentSurface(handle);
        Dx12RenderProf.end(Dx12RenderProf.PRESENT);
    }

    /** Count of frames where the present-path FSR fallback was skipped because blit owned it. */
    private static long sFsr4PresentSkipped = 0L;

    /** FSR 4 present 钩子的诊断状态。 */
    private static boolean sFsr4PresentErrorLogged = false;
    private static long sFsr4PresentAttempts = 0L;
    private static long sFsr4PresentOk = 0L;
    private static long sFsr4PresentNoTargetLogged = 0L;

    /**
     * present 之前的 FSR 4 超分。
     *
     * <p>数据流：MainRenderTarget.color（渲染分辨率）→ 原生 FSR 4 →
     * 全分辨率输出 → 画进当前背缓冲。深度取主渲染目标的真实深度；运动矢量
     * 优先复用 {@code DlssFrameCapture} 的每帧捕获，没有捕获时由原生侧合成
     * 零矢量（日志里标注 real / synthesised）。
     *
     * <p>只有真正拿到句柄才会调用 native；任何异常都在 {@link #present()} 里被
     * 吞掉，绝不会阻止正常的 Present。
     */
    private void fsr4PresentUpscale() {
        if (!Dx12Native.isLoaded() || !Dx12Device.isInitialized()) {
            return;
        }
        Minecraft minecraft = Minecraft.getInstance();
        if (minecraft == null || minecraft.gameRenderer == null) {
            return;
        }
        RenderTarget target = minecraft.gameRenderer.mainRenderTarget();
        if (target == null || target.width <= 0 || target.height <= 0) {
            return;
        }
        GpuTexture colorTexture = target.getColorTexture();
        if (!(colorTexture instanceof Dx12GpuTexture color)) {
            return;
        }
        GpuTexture depthTexture = target.getDepthTexture();
        long depthHandle = depthTexture instanceof Dx12GpuTexture depth ? depth.handle() : 0L;

        long ctx = 0L;
        Dx12CommandEncoderBackend encoder = Dx12Device.sharedEncoder();
        if (encoder != null) {
            ctx = encoder.nativeHandle();
        }

        sFsr4PresentAttempts++;
        boolean ok = Dx12Native.dx12Fsr4Present(ctx, this.handle, color.handle(),
            depthHandle, 0L, target.width, target.height);
        if (!ok) {
            if (sFsr4PresentAttempts <= 3) {
                System.err.println("[dx12-java] FSR4 present-path fallback (attempt "
                    + sFsr4PresentAttempts + "): render=" + target.width + "x" + target.height
                    + " out=" + target.width + "x" + target.height
                    + " colorTex=0x" + Long.toHexString(color.handle()));
            }
            return;
        }
        sFsr4PresentOk++;
        if (sFsr4PresentOk <= 3 || (sFsr4PresentOk % 600) == 0) {
            System.err.println("[dx12-java] FSR4 present-path ok #" + sFsr4PresentOk
                + " render=" + target.width + "x" + target.height);
        }
    }

    /** P6 诊断：供 Dx12Backend.selfTestSurface 在 fence 完成后读取 color texture。
     * 优先使用 dx12GetBackBufferHandle 获取当前 acquire 的 back buffer，
     * 避免使用缓存的 lastColorTextureHandle（可能是旧渲染 pass 的残留）。 */
    public long getColorTextureHandle() {
        // P48：诊断路径也需保证推后的 acquire 已执行，否则读回的是上一帧的 back buffer。
        ensureAcquired();
        long bb = Dx12Native.dx12GetBackBufferHandle(handle);
        return bb != 0 ? bb : lastColorTextureHandle;
    }

    /** P6 诊断：供 Dx12Backend.selfTestSurface 在 fence 完成后读取 back buffer。 */
    public long getHandle() {
        return handle;
    }

    @Override
    public Collection<GpuSurface.PresentMode> supportedPresentModes() {
        return this.presentModes;
    }

    @Override
    public void close() {
        if (this.closed) {
            return;
        }
        this.closed = true;
        Dx12Native.dx12DestroySurface(this.handle);
    }
}
