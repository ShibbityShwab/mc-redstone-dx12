package com.xgdt.dx12.mixin;

import com.mojang.blaze3d.pipeline.RenderTarget;
import com.xgdt.dx12.dx12.Dx12HudTarget;
import net.minecraft.client.gui.render.GuiRenderer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.ModifyVariable;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/**
 * HUD-after-upscale：把 GUI 的渲染目标换成窗口原生尺寸的独立目标。
 *
 * <p>{@code GuiRenderer.render()} 内部通过 {@code gameRenderer.mainRenderTarget()}
 * 取目标（渲染缩放后只有窗口的 render_scale%），再传给私有方法
 * {@code executeDrawRange(Supplier, RenderTarget, GpuBufferSlice, int, int)}。
 * 该方法被调用两次（blur 前后），两次都从同一个参数取目标，所以只需在参数入口
 * 替换一次，两段 GUI 绘制都会落在原生目标上。
 *
 * <p>GUI 的投影矩阵（{@code draw()} 里用 {@code WindowRenderState.width/height}
 * 与 guiScale 计算）和裁剪矩形本来就是窗口坐标，因此目标换成窗口尺寸后无需
 * 改投影；只有 {@link GuiRendererScissorClampMixin} 的缩放需要改为恒等
 * （见该 mixin）。
 *
 * <p>功能关闭或目标创建失败时 {@link Dx12HudTarget#activeTarget()} 返回 null，
 * 参数原样透传——行为与未安装本 mixin 时一致。
 */
@Mixin(GuiRenderer.class)
public class GuiRendererHudTargetMixin {

    @Inject(method = "render", at = @At("HEAD"), remap = false)
    private void dx12_beginHudFrame(CallbackInfo ci) {
        Dx12HudTarget.beginFrame();
    }

    @ModifyVariable(
        method = "executeDrawRange",
        at = @At("HEAD"),
        argsOnly = true,
        index = 2,
        remap = false
    )
    private RenderTarget dx12_substituteHudTarget(RenderTarget original) {
        RenderTarget hud = Dx12HudTarget.activeTarget();
        return hud != null ? hud : original;
    }
}
