package com.xgdt.dx12.mixin;

import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.FocusableTextWidget;
import net.minecraft.client.gui.layouts.LayoutElement;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/**
 * 与 {@link OptionsListRowMixin} 同理，把分类标题也改为跟随列表行边界，
 * 否则左半屏 / 窄列表里的“显示 / 品质与性能 / 偏好”标题仍会停在整屏中心。
 *
 * <p><b>26.4 修复（崩溃）：</b>26.3 时代这里 {@code @Shadow} 的是 {@code StringWidget}，
 * 而 26.4 的 {@code OptionsList$HeaderEntry.widget} 字段类型是
 * {@code FocusableTextWidget}（{@code javap -p} 实测：
 * {@code private final net.minecraft.client.gui.components.FocusableTextWidget widget;}）。
 * 两者都是 {@code AbstractStringWidget} 的子类但互不相容，Mixin 按描述符精确匹配
 * {@code @Shadow}，因此任何带分类标题的原版选项列表（视频/声音/控制/辅助功能/聊天/在线）
 * 第一次加载 {@code HeaderEntry} 时都会抛
 * {@code InvalidMixinException: Shadow field widget ... has a different type}，
 * 而 {@code redstonerender.mixins.json} 是 {@code "required": true} → 客户端直接崩。
 *
 * <p>布局与原版 {@code HeaderEntry.extractContent} 完全等价：原版是
 * {@code screen.width/2 - widget.getWidth()/2}，对整宽列表（行宽 310）而言
 * 等于“在行内容框内水平居中”（{@code getContentX() = getX() + 2}，
 * {@code getContentWidth() = getWidth() - 4}）。
 */
@Mixin(targets = "net.minecraft.client.gui.components.OptionsList$HeaderEntry")
public abstract class OptionsListHeaderMixin {
    /** {@code AbstractSelectionList.Entry.CONTENT_PADDING}（26.4 实测为 2）。 */
    private static final int CONTENT_PADDING = 2;

    @Shadow
    @Final
    private int paddingTop;

    @Shadow
    @Final
    private FocusableTextWidget widget;

    @Inject(method = "extractContent", at = @At("HEAD"), cancellable = true)
    private void redstonerender$layoutHeader(GuiGraphicsExtractor graphics, boolean hovered, CallbackInfo ci) {
        LayoutElement self = (LayoutElement) (Object) this;
        int contentX = self.getX() + CONTENT_PADDING;
        int contentWidth = Math.max(0, self.getWidth() - CONTENT_PADDING * 2);
        int contentY = self.getY() + CONTENT_PADDING;
        this.widget.setPosition(contentX + (contentWidth - this.widget.getWidth()) / 2,
            contentY + this.paddingTop);
        // 26.4: extractRenderState(GuiGraphicsExtractor) only; hover coords live on the extractor.
        this.widget.extractRenderState(graphics);
        ci.cancel();
    }
}
