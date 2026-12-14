package com.xgdt.dx12.dx12;

import java.util.concurrent.atomic.AtomicBoolean;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * Explicit refusal of Minecraft 26.4's improved transparency (Wavelet OIT) on the D3D12 backend.
 *
 * <p>26.4 models OIT as a five-subpass {@code RenderPassLayout} ({@code RenderPassLayouts.OIT}:
 * Depth Bounds → Depth Bounds Cull → Transmittance → Accumulate → Composite) whose shaders declare
 * Vulkan <b>input attachments</b>:
 *
 * <pre>
 * layout (input_attachment_index = 0) uniform subpassInput DepthBoundsSampler;
 * vec4 depthBounds = subpassLoad(DepthBoundsSampler);
 * </pre>
 *
 * <p>D3D12 has neither subpasses nor {@code subpassLoad}. This adapter emulates subpass transitions
 * by ending and re-beginning the native pass (see {@link Dx12RenderPassPlan}), but it has no
 * binding path for the input-attachment storage class. A local translation probe shows SPIRV-Cross
 * does emit an HLSL {@code Texture2D} for {@code subpassLoad}, yet the attachment is absent from
 * the Java {@code Dx12BindGroupEntry} table, so the native pipeline reflection sees an undeclared
 * SRV register and applies its SKIP-POLICY ({@code renderer/crates/native/src/state.rs},
 * {@code create_graphics_pipeline}). Rendering the stages anyway would write
 * transmittance/accumulate output into subpass-0 attachments — the current bug. The honest
 * contract is therefore to disable the option (classic sorted translucency, which this backend
 * renders correctly) and keep a loud log line. {@link com.xgdt.dx12.mixin.GameRendererOitMixin}
 * makes {@code GameRenderer.useImprovedTransparency()} return {@code false} while the DX12 backend
 * is active; the user's persisted option is left untouched.
 *
 * <p>{@code DX12_ALLOW_OIT=1} (or {@code -Ddx12.allowOit=true}) is a diagnosis escape hatch: it
 * leaves the vanilla OIT pass enabled, and {@code Dx12CommandEncoderBackend} then refuses the pass
 * (zero draws recorded) with a second log line instead of rendering into the wrong attachments.
 */
@Environment(EnvType.CLIENT)
public final class Dx12OitSupport {
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    /** Env var / system property that keeps vanilla OIT enabled for diagnosis. */
    public static final String ALLOW_OIT_ENV = "DX12_ALLOW_OIT";
    public static final String ALLOW_OIT_PROPERTY = "dx12.allowOit";

    private static final AtomicBoolean backendActive = new AtomicBoolean(false);
    private static final AtomicBoolean refusalLogged = new AtomicBoolean(false);
    private static final AtomicBoolean overrideLogged = new AtomicBoolean(false);
    /** Cached env/property lookup: refuseImprovedTransparency() sits on a per-frame path. */
    private static volatile Boolean allowOverrideCache;

    private Dx12OitSupport() {
    }

    /** Called once by {@code Dx12Backend.createDevice} after the device and self-tests succeed. */
    public static void noteBackendActive() {
        backendActive.set(true);
    }

    /** True after a DX12 device has been created successfully. */
    public static boolean isBackendActive() {
        return backendActive.get();
    }

    /** Test/escape-hatch visibility: was the permissive override requested? */
    static boolean allowOitOverride() {
        Boolean cached = allowOverrideCache;
        if (cached != null) {
            return cached;
        }
        boolean allow;
        String property = System.getProperty(ALLOW_OIT_PROPERTY);
        if (property != null && !property.isBlank()) {
            allow = isTruthy(property.trim());
        } else {
            String env = System.getenv(ALLOW_OIT_ENV);
            allow = env != null && isTruthy(env.trim());
        }
        allowOverrideCache = allow;
        return allow;
    }

    private static boolean isTruthy(String value) {
        return "1".equals(value) || Boolean.parseBoolean(value);
    }

    /**
     * Backend hook used by the mixin: {@code true} means {@code useImprovedTransparency()} must be
     * forced to {@code false}. Everything is a no-op on a non-DX12 backend, so a Vulkan/OpenGL
     * run (override lane) keeps vanilla OIT.
     */
    public static boolean refuseImprovedTransparency() {
        if (!isBackendActive()) {
            return false;
        }
        if (allowOitOverride()) {
            if (overrideLogged.compareAndSet(false, true)) {
                LOGGER.warn("[dx12-java] {}={} keeps the vanilla improved-transparency (OIT) pass "
                    + "enabled for diagnosis. The D3D12 backend cannot bind its subpassInput "
                    + "attachments, so the OIT render pass is refused at createRenderPass "
                    + "(draws=0) and translucent geometry will be missing while this override is "
                    + "active.", ALLOW_OIT_ENV, "1");
            }
            return false;
        }
        if (refusalLogged.compareAndSet(false, true)) {
            LOGGER.warn("[dx12-java] improved transparency (OIT) is disabled: Minecraft 26.4's OIT "
                + "layout needs Vulkan input attachments (subpassInput/subpassLoad), which this "
                + "D3D12 backend cannot bind, so rendering it would write the OIT stages into the "
                + "wrong subpass-0 attachments. Using the classic sorted-translucency path "
                + "instead; the option is ignored on this backend. Set {}={} only for diagnosis.",
                ALLOW_OIT_ENV, "1");
            System.err.println("[dx12-java] improved transparency (OIT) disabled explicitly: "
                + "26.4 OIT needs subpassInput input attachments; classic translucency is used. "
                + "(RenderPassLayouts.OIT has 5 subpasses; see docs/SUBPASS-VIEWPORT-26.4.md)");
            System.err.flush();
        }
        return true;
    }

    /** Test hook: behaves like a fresh process without touching the real static latch. */
    static void resetForTest() {
        backendActive.set(false);
        refusalLogged.set(false);
        overrideLogged.set(false);
        allowOverrideCache = null;
    }
}
