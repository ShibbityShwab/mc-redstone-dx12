package com.xgdt.dx12.dx12;

import com.mojang.blaze3d.pipeline.RenderTarget;
import com.mojang.blaze3d.pipeline.TextureTarget;
import com.mojang.blaze3d.systems.RenderSystem;
import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.xgdt.dx12.config.Dx12Config;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.minecraft.client.Minecraft;
import net.minecraft.client.renderer.GameRenderer;
import net.minecraft.client.renderer.state.GameRenderState;
import net.minecraft.client.renderer.state.WindowRenderState;
import org.joml.Vector4f;

/**
 * HUD-after-upscale：窗口原生分辨率的 GUI 渲染目标。
 *
 * <p>渲染缩放 &lt; 100% 时，{@code GameRenderer.mainRenderTarget} 只有
 * {@code window * render_scale} 大小，世界和 GUI 一起被 FSR 放大，导致文字/图标
 * 被时间超分抹糊。开启 {@code hud_native=1} 后：
 *
 * <ol>
 *   <li>{@link #beginFrame()} 在 {@code GuiRenderer.render()} 入口创建/复用一块
 *       {@code windowWidth x windowHeight} 的 {@link TextureTarget}，并清成透明黑
 *       （RGBA 0，深度 0）；</li>
 *   <li>mixin 把 {@code GuiRenderer.executeDrawRange} 的 {@link RenderTarget}
 *       参数换成该目标，于是 GUI 在原生分辨率下绘制；</li>
 *   <li>blit 之前 {@link #pushOverlay()} 把颜色纹理句柄推给原生层，原生层在 FSR
 *       把世界放大并写入 swapchain 之后，用预乘 alpha 把 GUI 覆盖上去。</li>
 * </ol>
 *
 * <p>任何失败（创建纹理抛异常等）都会永久回退到旧路径并只记一次错误日志：
 * GUI 继续画进主渲染目标，和未开启该功能时完全一致。
 */
@Environment(EnvType.CLIENT)
public final class Dx12HudTarget {
    private static final String TAG = "[dx12-hud]";
    /** GUI 目标的透明清屏色（未绘制区域不得遮挡世界）。 */
    private static final Vector4f CLEAR_COLOR = new Vector4f(0.0f, 0.0f, 0.0f, 0.0f);

    private static RenderTarget target;
    private static int targetWidth;
    private static int targetHeight;
    /** 创建/清屏失败后本会话不再尝试，GUI 回退到主目标。 */
    private static boolean failed;
    private static boolean failureLogged;
    /** 本帧 beginFrame 是否成功接管 GUI。 */
    private static boolean activeThisFrame;
    /** 最近一次推给原生的句柄（用于关闭时清一次状态）。 */
    private static long pushedTexture;
    private static int pushedWidth;
    private static int pushedHeight;
    private static long frames;
    private static long lastSizeLogFrame;

    private Dx12HudTarget() {
    }

    /** 配置开关（默认 0 = 关闭）。 */
    public static boolean isEnabled() {
        return Dx12Config.getInstance().isHudNativeActive();
    }

    /**
     * 每帧 GUI 渲染入口调用：确保原生尺寸目标存在、清屏，并标记本帧启用。
     *
     * @return 本帧应替代主目标的 GUI 目标；null 表示回退（调用方保持原目标）
     */
    public static RenderTarget beginFrame() {
        if (!isEnabled()) {
            activeThisFrame = false;
            releasePushedOverlay();
            return null;
        }
        if (failed) {
            return null;
        }
        try {
            Minecraft minecraft = Minecraft.getInstance();
            if (minecraft == null || minecraft.gameRenderer == null) {
                return null;
            }
            GameRenderer gameRenderer = minecraft.gameRenderer;
            GameRenderState state = gameRenderer.gameRenderState();
            if (state == null || state.windowRenderState == null) {
                return null;
            }
            WindowRenderState window = state.windowRenderState;
            int width = window.width;
            int height = window.height;
            if (width <= 0 || height <= 0) {
                return null;
            }
            RenderTarget main = gameRenderer.mainRenderTarget();
            if (main == null || main.width <= 0 || main.height <= 0) {
                return null;
            }
            RenderTarget hud = ensureTarget(main, width, height);
            // 清成透明黑 + 深度 0（与 MC 主目标 GUI 前清深度的约定一致：
            // reverse-Z 下 0 = 远平面）。未绘制区域 alpha=0，合成时不遮挡世界。
            RenderSystem.getDevice().createCommandEncoder()
                .clearColorAndDepthTextures(hud.getColorTexture(), CLEAR_COLOR,
                    hud.getDepthTexture(), 0.0);
            activeThisFrame = true;
            ++frames;
            if (frames <= 2 || frames - lastSizeLogFrame >= 600) {
                lastSizeLogFrame = frames;
                System.err.println(TAG + " gui-target=" + hud.width + "x" + hud.height
                    + " main-target=" + main.width + "x" + main.height
                    + " window=" + width + "x" + height
                    + " frames=" + frames);
                System.err.flush();
            }
            return hud;
        } catch (Throwable t) {
            fail(t);
            return null;
        }
    }

    /** 本帧应使用的 GUI 目标（未启用/失败时为 null）。 */
    public static RenderTarget activeTarget() {
        return activeThisFrame ? target : null;
    }

    /** 与 {@link #activeTarget()} 一致；供 scissor 修正判断是否需要缩放。 */
    public static boolean isActiveThisFrame() {
        return activeThisFrame && target != null;
    }

    /**
     * blit 之前把 GUI 颜色纹理句柄推给原生层。使用当前编码器/命令列表录制，
     * 原生层在 FSR 放大世界之后把 GUI 覆盖到 backbuffer。
     *
     * <p>关闭时只清一次原生状态（句柄 0），之后不再跨 JNI。
     */
    public static void pushOverlay() {
        if (!isEnabled() || failed || !activeThisFrame || target == null) {
            releasePushedOverlay();
            return;
        }
        GpuTexture color = target.getColorTexture();
        if (!(color instanceof Dx12GpuTexture dx12Color)) {
            return;
        }
        long handle = dx12Color.handle();
        if (handle == 0L) {
            return;
        }
        if (!Dx12Native.isLoaded()) {
            return;
        }
        pushedTexture = handle;
        pushedWidth = target.width;
        pushedHeight = target.height;
        // 每帧推送：句柄只在 resize 时变化，但原生侧状态也可能因设备重建清空，
        // 这里保持“每帧一次、只做赋值/比较”的语义。
        Dx12Native.dx12SetHudOverlay(handle, target.width, target.height);
    }

    private static void releasePushedOverlay() {
        if (pushedTexture == 0L) {
            return;
        }
        pushedTexture = 0L;
        pushedWidth = 0;
        pushedHeight = 0;
        if (Dx12Native.isLoaded()) {
            Dx12Native.dx12SetHudOverlay(0L, 0, 0);
        }
    }

    private static RenderTarget ensureTarget(RenderTarget main, int width, int height) {
        if (target != null && targetWidth == width && targetHeight == height) {
            return target;
        }
        GpuTexture mainColor = main.getColorTexture();
        GpuTexture mainDepth = main.getDepthTexture();
        if (mainColor == null) {
            throw new IllegalStateException("main render target has no color texture");
        }
        // 与主目标同格式：GUI 管线/混合状态完全沿用，无需格式转换。
        GpuFormat colorFormat = mainColor.getFormat();
        GpuFormat depthFormat = mainDepth != null ? mainDepth.getFormat() : null;
        TextureTarget created = new TextureTarget("dx12-hud-native", width, height,
            colorFormat, depthFormat);
        RenderTarget previous = target;
        target = created;
        targetWidth = width;
        targetHeight = height;
        if (previous != null) {
            previous.destroyBuffers();
        }
        System.err.println(TAG + " native GUI target created " + width + "x" + height
            + " color=" + colorFormat + " depth=" + depthFormat
            + " (world target " + main.width + "x" + main.height + ")");
        System.err.flush();
        return created;
    }

    private static void fail(Throwable t) {
        failed = true;
        activeThisFrame = false;
        releasePushedOverlay();
        if (!failureLogged) {
            failureLogged = true;
            System.err.println(TAG + " native GUI target disabled after failure; "
                + "falling back to main render target (GUI will be upscaled)");
            t.printStackTrace();
            System.err.flush();
        }
    }
}
