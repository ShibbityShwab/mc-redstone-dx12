package com.xgdt.dx12.dx12;

import java.util.Locale;

/**
 * The RDNA4-only product gate for the Java adapter.
 *
 * <p>{@code docs/PRODUCT.md} §0.3 (owner decision 2026-12-13) makes this product line
 * <strong>AMD RDNA4 only</strong> with the AMD FidelityFX "Redstone" SDK: non-RDNA4 GPUs get a
 * clear unsupported message, not a fallback renderer. The renderer-side gate is the DXGI one in
 * Rust ({@code renderer/crates/gpu/src/adapter.rs}, vendor id {@code 0x1002} plus an RDNA4 board
 * name); this class is the Java half:
 *
 * <ul>
 *   <li>it classifies the active adapter <em>name</em> so the frozen C++ lane (which has no
 *       native gate) is also refused when the device is clearly not RDNA4, and</li>
 *   <li>it recognises the native refusal so {@link Dx12Backend} can turn the JNI
 *       {@link IllegalStateException} into one clear product message, and</li>
 *   <li>it owns the documented override used by the oracle/parity lane.</li>
 * </ul>
 *
 * <p><strong>There is no architecture id in DXGI or in the renderpearl {@code DeviceInfo},</strong>
 * so the name heuristic is necessarily advisory. The Rust gate sees the authoritative vendor id;
 * this class exists to refuse the obvious cases early and to keep the product copy honest. The
 * names matched here are duplicated in the Rust {@code adapter.rs} tests so the two lanes cannot
 * disagree about what "RDNA4-looking" means.
 */
public final class AdapterGate {

    /** PCI vendor id for AMD. */
    public static final int AMD_VENDOR_ID = 0x1002;

    /**
     * The product requirement, word-for-word identical to the Rust
     * {@code redstone_gpu::adapter::PRODUCT_REQUIREMENT}.
     *
     * <p>The native refusal carries this substring; {@link #isUnsupportedGpuFailure(Throwable)}
     * matches it. Changing it requires changing the Rust constant and its tests in the same
     * commit.
     */
    public static final String REQUIREMENT_TEXT = "AMD RDNA4 + AMD FidelityFX SDK 2.4 required";

    /**
     * The documented oracle/testing override, shared with
     * {@code redstone_gpu::adapter::ALLOW_UNSUPPORTED_ENV}.
     *
     * <p>{@code DX12_ALLOW_UNSUPPORTED_ADAPTER=1} relaxes both the native device gate and this
     * Java gate. It exists for the frozen-C++ oracle/parity lane and offscreen probes on
     * non-RDNA4 hosts; the shipped product never sets it.
     */
    public static final String ALLOW_UNSUPPORTED_ENV = "DX12_ALLOW_UNSUPPORTED_ADAPTER";

    /**
     * The system-property form of {@link #ALLOW_UNSUPPORTED_ENV}, for launchers that cannot set
     * a per-process environment variable.
     */
    public static final String ALLOW_UNSUPPORTED_PROPERTY = "redstonerender.allowUnsupportedAdapter";

    /** What the gate decides about one adapter. */
    public enum AdapterClass {
        /** AMD vendor id and a name that identifies a shipping RDNA4 board. */
        RDNA4,
        /** AMD vendor id but not a known RDNA4 board (RDNA1/2/3, APUs, future parts). */
        AMD_NON_RDNA4,
        /** A hardware adapter from another vendor (NVIDIA, Intel, Microsoft, virtual GPUs, …). */
        NON_AMD,
        /** A software adapter (WARP / Basic Render Driver). */
        SOFTWARE,
        /** A name this gate cannot place: treated as unsupported, never assumed to be RDNA4. */
        UNKNOWN;

        /** Whether the shipped product supports this adapter. */
        public boolean supported() {
            return this == RDNA4;
        }
    }

    private AdapterGate() {
    }

    /**
     * Classify an adapter from its {@code DXGI_ADAPTER_DESC1::Description} (or the renderpearl
     * {@code DeviceInfo.name()} of the active backend).
     *
     * @param adapterName adapter description; {@code null}/blank yields {@link AdapterClass#UNKNOWN}
     * @return the product-gate classification; only {@link AdapterClass#RDNA4} is supported
     */
    public static AdapterClass classify(String adapterName) {
        String name = adapterName == null ? "" : adapterName.trim();
        if (name.isEmpty()) {
            return AdapterClass.UNKNOWN;
        }
        String upper = name.toUpperCase(Locale.ROOT);
        if (isSoftwareName(upper)) {
            return AdapterClass.SOFTWARE;
        }
        if (!isAmdName(upper)) {
            return isKnownOtherVendorName(upper) ? AdapterClass.NON_AMD : AdapterClass.UNKNOWN;
        }
        return looksLikeRdna4(upper) ? AdapterClass.RDNA4 : AdapterClass.AMD_NON_RDNA4;
    }

    /**
     * Classify with a known PCI vendor id. The vendor id is authoritative when present (it is
     * what the Rust gate uses); the name only decides RDNA4-vs-other within AMD.
     *
     * @param vendorId {@code DXGI_ADAPTER_DESC1::VendorId}, or {@code 0} when unknown
     * @param adapterName adapter description
     * @return the product-gate classification
     */
    public static AdapterClass classify(int vendorId, String adapterName) {
        String name = adapterName == null ? "" : adapterName.trim();
        String upper = name.toUpperCase(Locale.ROOT);
        // WARP can borrow any vendor id, so software wins over vendor (same order as Rust).
        if (isSoftwareName(upper)) {
            return AdapterClass.SOFTWARE;
        }
        if (vendorId == 0) {
            return classify(name);
        }
        if (vendorId != AMD_VENDOR_ID) {
            return AdapterClass.NON_AMD;
        }
        return looksLikeRdna4(upper) ? AdapterClass.RDNA4 : AdapterClass.AMD_NON_RDNA4;
    }

    /**
     * Whether the selected adapter must be refused.
     *
     * <p>Every class except {@link AdapterClass#RDNA4} refuses: "refuse, do not degrade"
     * (porting-manifest tier R0). {@link AdapterClass#UNKNOWN} is refused too, because a
     * product that is defined as RDNA4-only must not silently accept hardware it cannot
     * identify.
     */
    public static boolean requiresRefusal(AdapterClass adapterClass) {
        return adapterClass != AdapterClass.RDNA4;
    }

    /**
     * The one-line user-facing refusal for an unsupported adapter.
     *
     * <p>Always contains {@link #REQUIREMENT_TEXT}, names the adapter and its classification,
     * states that there is no OpenGL/Vulkan fallback, and documents the override.
     *
     * @param adapterName adapter description as reported by the device
     * @param adapterClass classification from {@link #classify(String)}
     * @return the message shown in the startup error dialog and written to {@code latest.log}
     */
    public static String refusalMessage(String adapterName, AdapterClass adapterClass) {
        String name = adapterName == null || adapterName.isBlank() ? "unknown adapter" : adapterName;
        return "Unsupported GPU: \"" + name + "\" is " + describe(adapterClass) + ". " + REQUIREMENT_TEXT
            + ". Supported hardware: AMD Radeon RX 9000 series or Radeon AI PRO R9700. This product "
            + "line does not fall back to the OpenGL or Vulkan renderer. Set " + ALLOW_UNSUPPORTED_ENV
            + "=1 only for the frozen-oracle/parity lane or an offscreen probe.";
    }

    /** Human-readable classification for logs and messages. */
    public static String describe(AdapterClass adapterClass) {
        return switch (adapterClass) {
            case RDNA4 -> "an AMD RDNA4 board";
            case AMD_NON_RDNA4 -> "an AMD adapter that is not RDNA4";
            case NON_AMD -> "not an AMD adapter";
            case SOFTWARE -> "a software adapter";
            case UNKNOWN -> "not recognized as AMD RDNA4";
        };
    }

    /**
     * Whether the documented override is active.
     *
     * <p>Accepts {@code 1}/{@code true} in the {@value #ALLOW_UNSUPPORTED_ENV} environment
     * variable or the {@value #ALLOW_UNSUPPORTED_PROPERTY} system property. Never active in a
     * normal install.
     */
    public static boolean allowUnsupportedAdapter() {
        return flag(System.getProperty(ALLOW_UNSUPPORTED_PROPERTY)) || flag(System.getenv(ALLOW_UNSUPPORTED_ENV));
    }

    /**
     * Whether a failure is the product gate's refusal rather than an ordinary device failure.
     *
     * <p>The Rust gate's typed error text crosses JNI as an {@link IllegalStateException}
     * message; this walks the cause chain and matches {@link #REQUIREMENT_TEXT}.
     *
     * @param failure any throwable from device creation (may be {@code null})
     * @return {@code true} when the native gate refused the adapter
     */
    public static boolean isUnsupportedGpuFailure(Throwable failure) {
        for (Throwable current = failure; current != null; current = current.getCause()) {
            String message = current.getMessage();
            if (message != null && message.contains(REQUIREMENT_TEXT)) {
                return true;
            }
            if (current.getCause() == current) {
                break;
            }
        }
        return false;
    }

    private static boolean flag(String value) {
        return value != null && (value.startsWith("1") || value.equalsIgnoreCase("true"));
    }

    private static boolean isSoftwareName(String upper) {
        return upper.contains("WARP")
            || upper.contains("BASIC RENDER")
            || upper.contains("SOFTWARE ADAPTER");
    }

    private static boolean isAmdName(String upper) {
        return upper.contains("AMD")
            || upper.contains("RADEON")
            || upper.contains("ATI ")
            || upper.startsWith("ATI")
            || upper.contains("ADVANCED MICRO DEVICES");
    }

    private static boolean isKnownOtherVendorName(String upper) {
        return upper.contains("NVIDIA")
            || upper.contains("GEFORCE")
            || upper.contains("QUADRO")
            || upper.contains("TESLA")
            || upper.contains("INTEL")
            || upper.contains("ARC")
            || upper.contains("IRIS")
            || upper.contains("UHD GRAPHICS")
            || upper.contains("HD GRAPHICS")
            || upper.contains("MICROSOFT")
            || upper.contains("VIRTUAL");
    }

    /**
     * The advisory RDNA4 board-name heuristic, kept byte-identical to Rust
     * {@code AdapterInfo::looks_like_rdna4}.
     */
    private static boolean looksLikeRdna4(String upper) {
        return upper.contains("RX 9")
            || upper.contains("RDNA4")
            || upper.contains("RDNA 4")
            || upper.contains("R9700");
    }
}
