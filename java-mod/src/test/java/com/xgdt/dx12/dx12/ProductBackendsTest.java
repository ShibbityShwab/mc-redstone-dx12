package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * The backend-fallback policy for the RDNA4-only product (porting-manifest tier R0: "refuse, do
 * not degrade … no GL fallback renderer").
 *
 * <p>The normal install must offer vanilla exactly one backend, so the OpenGL or Vulkan renderer
 * can never silently replace the product; the documented oracle/parity override restores the
 * pre-gate order.
 */
final class ProductBackendsTest {

    @Test
    void aNormalInstallOffersOnlyDirect3D12() {
        assertEquals(List.of(ProductBackends.Backend.DX12),
            ProductBackends.plan(false, false));
        assertEquals(List.of(ProductBackends.Backend.DX12),
            ProductBackends.plan(true, false),
            "an explicit Vulkan preference cannot replace the product either");
    }

    @Test
    void theDocumentedOverrideRestoresThePreGateFallbackOrder() {
        assertEquals(List.of(ProductBackends.Backend.DX12, ProductBackends.Backend.OPENGL,
                ProductBackends.Backend.VULKAN),
            ProductBackends.plan(false, true));
        assertEquals(List.of(ProductBackends.Backend.VULKAN, ProductBackends.Backend.DX12,
                ProductBackends.Backend.OPENGL),
            ProductBackends.plan(true, true));
    }

    @Test
    void ignoringTheVulkanPreferenceIsLogged() {
        String notice = ProductBackends.preferenceIgnoredNotice(true, false);
        assertTrue(notice.startsWith("[dx12-gate]"), notice);
        assertTrue(notice.contains(AdapterGate.REQUIREMENT_TEXT), notice);
        assertTrue(notice.contains(AdapterGate.ALLOW_UNSUPPORTED_ENV), notice);
        assertNull(ProductBackends.preferenceIgnoredNotice(false, false),
            "the default preference is not ignored, it simply resolves to DX12 only");
        assertNull(ProductBackends.preferenceIgnoredNotice(true, true));
    }
}
