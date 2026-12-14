package com.xgdt.dx12.mixin;

import com.xgdt.dx12.dx12.AdapterGate;
import com.xgdt.dx12.dx12.Dx12Backend;
import com.xgdt.dx12.dx12.ProductBackends;
import com.mojang.renderpearl.backend.opengl.GlBackend;
import com.mojang.renderpearl.api.device.GpuBackend;
import com.mojang.renderpearl.backend.vulkan.VulkanBackend;
import java.util.List;
import net.minecraft.client.PreferredGraphicsApi;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/**
 * Injects the DX12 backend into the vanilla backend-selection loop.
 *
 * Instead of adding a new enum constant (brittle — enum fields are ordered and
 * the constant pool layout must match the runtime), this only rewrites the
 * array returned by {@code getBackendsToTry()}, so Minecraft's existing
 * try-each-backend loop picks DX12 up automatically:
 *
 * <pre>
 *   for (GpuBackend backend : preferredGraphicsBackend.getBackendsToTry()) {
 *       try { ... createDevice ... break; }
 *       catch (BackendCreationException) { try the next backend }
 *   }
 * </pre>
 *
 * <p><strong>RDNA4-only product rule ({@code docs/PRODUCT.md} §0.3, porting-manifest tier R0
 * "refuse, do not degrade"):</strong> in a normal install the array is exactly
 * {@code {dx12}}. If the GPU is unsupported (or D3D12 init fails) vanilla's startup loop shows
 * its "No supported graphics backend was found" message box with our clear refusal and stops —
 * the OpenGL or Vulkan renderer can no longer silently replace the product. The only way to get
 * the old fallback order back is the documented oracle/parity override
 * {@code DX12_ALLOW_UNSUPPORTED_ADAPTER=1} ({@link AdapterGate#ALLOW_UNSUPPORTED_ENV}); the
 * decision itself lives in {@link ProductBackends#plan} so it is unit-tested without Minecraft.
 */
@Mixin(PreferredGraphicsApi.class)
public abstract class PreferredGraphicsApiMixin {
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    @Inject(method = "getBackendsToTry", at = @At("RETURN"), cancellable = true)
    private void redstonerender$injectDx12Backend(CallbackInfoReturnable<GpuBackend[]> cir) {
        PreferredGraphicsApi preference = (PreferredGraphicsApi) (Object) this;
        boolean explicitVulkan = preference == PreferredGraphicsApi.VULKAN;
        boolean allowUnsupportedAdapter = AdapterGate.allowUnsupportedAdapter();
        String notice = ProductBackends.preferenceIgnoredNotice(explicitVulkan, allowUnsupportedAdapter);
        if (notice != null) {
            LOGGER.warn(notice);
        }
        cir.setReturnValue(toBackends(ProductBackends.plan(explicitVulkan, allowUnsupportedAdapter)));
    }

    private static GpuBackend[] toBackends(List<ProductBackends.Backend> plan) {
        GpuBackend[] backends = new GpuBackend[plan.size()];
        for (int i = 0; i < backends.length; i++) {
            backends[i] = switch (plan.get(i)) {
                case DX12 -> new Dx12Backend();
                case OPENGL -> new GlBackend();
                case VULKAN -> new VulkanBackend();
            };
        }
        return backends;
    }
}
