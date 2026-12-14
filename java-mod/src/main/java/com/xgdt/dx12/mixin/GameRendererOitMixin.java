package com.xgdt.dx12.mixin;

import com.xgdt.dx12.dx12.Dx12OitSupport;
import net.minecraft.client.renderer.GameRenderer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/**
 * Forces {@code GameRenderer.useImprovedTransparency()} to {@code false} while the D3D12 backend is
 * active.
 *
 * <p>26.4's OIT path is a five-subpass {@code RenderPassLayout} whose shaders read Vulkan input
 * attachments ({@code subpassInput}/{@code subpassLoad}). The D3D12 adapter can emulate subpass
 * transitions but cannot bind input attachments: the translated HLSL references an SRV register
 * the Java binding table does not declare, so the native pipeline builder applies its SKIP-POLICY.
 * Running the vanilla pass would render the OIT stages into subpass-0 attachments (the bug this
 * change fixes). {@link Dx12OitSupport} explains the decision and the
 * {@code DX12_ALLOW_OIT=1} diagnosis override; this mixin is the enforcement point that makes the
 * client take the classic sorted-translucency path instead.
 *
 * <p>Target verified with {@code javap -p -s net.minecraft.client.renderer.GameRenderer}:
 * {@code public boolean useImprovedTransparency()} descriptor {@code ()Z}. {@code LevelRenderer}
 * calls it before choosing {@code executeOit} and before disabling translucent sorting, so
 * returning false reverts all of OIT's call sites, not just one draw.
 */
@Mixin(GameRenderer.class)
public class GameRendererOitMixin {

    @Inject(method = "useImprovedTransparency", at = @At("RETURN"), cancellable = true, remap = false)
    private void redstonerender$refuseUnsupportedOit(CallbackInfoReturnable<Boolean> cir) {
        // Only refuse when the option would otherwise select the OIT path: the default option is
        // false, and a HEAD cancel would log a refusal (and touch the decision) on every frame of
        // the normal classic-translucency path.
        if (cir.getReturnValueZ() && Dx12OitSupport.refuseImprovedTransparency()) {
            cir.setReturnValue(false);
        }
    }
}
