package com.xgdt.dx12.dx12;

import java.util.List;

/**
 * Which graphics backends the client is allowed to try, for an RDNA4-only product.
 *
 * <p>{@code docs/PRODUCT.md} §0.3 and the native porting contract's tier R0
 * ({@code renderer/docs/PORTING-MANIFEST-ffx.md}: "not RDNA4, no D3D12, or no FSR SDK DLLs →
 * Refuse, do not degrade … No DLSS/XeSS/FSR3/GL fallback renderer") make the DirectX 12 backend
 * the product. Vanilla 26.4's own startup loop already tries every entry and, when none
 * succeeds, shows a message box with each backend's failure and throws
 * {@code Window.WindowInitFailed} ({@code net.minecraft.client.Minecraft} bytecode: "No supported
 * graphics backend was found." + "- Tried <name>: <message>"). So the correct product behaviour
 * is to hand that loop exactly one backend: if D3D12 cannot start, the client stops with our
 * clear unsupported-GPU message instead of silently replacing the renderer with OpenGL or
 * Vulkan.
 *
 * <p>This class is pure (no Minecraft types) so the decision is unit-tested; the mixin maps the
 * returned names onto the real backend instances.
 */
public final class ProductBackends {

    /** Backend names the mixin knows how to instantiate. */
    public enum Backend {
        DX12,
        OPENGL,
        VULKAN,
    }

    private ProductBackends() {
    }

    /**
     * The ordered backend list to hand to vanilla's startup loop.
     *
     * @param explicitVulkan the user selected the Vulkan preference in vanilla options
     * @param allowUnsupportedAdapter the documented {@link AdapterGate#ALLOW_UNSUPPORTED_ENV}
     *        override is active (frozen-oracle/parity lane only)
     * @return {@code [DX12]} in a normal install — no OpenGL/Vulkan fallback can replace the
     *         product; the pre-gate fallback order only when the override is active
     */
    public static List<Backend> plan(boolean explicitVulkan, boolean allowUnsupportedAdapter) {
        if (!allowUnsupportedAdapter) {
            // R0 "refuse, do not degrade": never offer a second renderer.
            return List.of(Backend.DX12);
        }
        // The override restores the pre-gate behaviour for the frozen oracle/parity lane.
        return explicitVulkan
            ? List.of(Backend.VULKAN, Backend.DX12, Backend.OPENGL)
            : List.of(Backend.DX12, Backend.OPENGL, Backend.VULKAN);
    }

    /**
     * The one-line warning the mixin logs when the user's vanilla preference cannot be honoured.
     *
     * @param explicitVulkan the user selected the Vulkan preference
     * @param allowUnsupportedAdapter the documented override is active
     * @return a log line, or {@code null} when nothing was ignored
     */
    public static String preferenceIgnoredNotice(boolean explicitVulkan, boolean allowUnsupportedAdapter) {
        if (!explicitVulkan || allowUnsupportedAdapter) {
            return null;
        }
        return "[dx12-gate] vanilla graphics preference VULKAN ignored: this product runs only on the "
            + "DirectX 12 backend (" + AdapterGate.REQUIREMENT_TEXT + "). "
            + AdapterGate.ALLOW_UNSUPPORTED_ENV
            + "=1 restores the pre-gate fallback order for oracle/parity runs only.";
    }
}
