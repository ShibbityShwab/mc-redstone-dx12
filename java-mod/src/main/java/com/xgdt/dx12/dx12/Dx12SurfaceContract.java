package com.xgdt.dx12.dx12;

/**
 * Pure mapping for the Minecraft 26.4 {@code GpuSurface} contract.
 *
 * <p>This class deliberately depends on no Minecraft type so the mapping can be unit-tested
 * without the client jar. Every fact below is pinned to the 26.4 client jar by
 * {@code scripts/verify-surface-26.4.ps1}:
 *
 * <ul>
 *   <li>{@code GpuSurface.PresentMode} ordinals are {@code IMMEDIATE=0}, {@code MAILBOX=1},
 *       {@code FIFO=2}, {@code FIFO_RELAXED=3}.</li>
 *   <li>{@code GpuDevice#createSurface(long, BooleanSupplier, boolean)} is called by
 *       {@code Minecraft} with {@code options.preferDXGIPresent().get() &&
 *       deviceInfo.features().dxgiSurface()}. The boolean is <b>not</b> vsync.</li>
 *   <li>{@code D3D12GpuSurface#supportedPresentModes()} advertises
 *       {@code {IMMEDIATE, MAILBOX, FIFO}} when the swapchain was created with
 *       {@code DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING}, and {@code {MAILBOX, FIFO}} otherwise.
 *       {@code FIFO_RELAXED} is never advertised because DXGI's flip model has no relaxed-vsync
 *       equivalent.</li>
 *   <li>{@code D3D12GpuSurface#present()} maps {@code IMMEDIATE -> Present(0,
 *       DXGI_PRESENT_ALLOW_TEARING)}, {@code MAILBOX -> Present(1,
 *       DXGI_PRESENT_DO_NOT_WAIT)}, {@code FIFO -> Present(1, 0)} and throws for
 *       {@code FIFO_RELAXED}.</li>
 *   <li>{@code GpuSurface#isDXGI()} is {@code true} for a DXGI-backed surface; on Windows
 *       {@code Minecraft} uses it to disable borderless-fullscreen padding.</li>
 * </ul>
 *
 * <p>The native D3D12 backend has exactly one present path: an {@code IDXGISwapChain3} owned by
 * our command queue. It cannot hand the game a non-DXGI surface, so the {@code preferDXGI}
 * preference always resolves to DXGI here. The preference is reported and logged, never
 * interpreted as vsync; vsync is selected separately by {@link com.mojang.renderpearl.api.device.GpuSurface.PresentMode}.
 */
final class Dx12SurfaceContract {

    /** {@code GpuSurface.PresentMode.IMMEDIATE.ordinal()}. */
    static final int IMMEDIATE = 0;
    /** {@code GpuSurface.PresentMode.MAILBOX.ordinal()}. */
    static final int MAILBOX = 1;
    /** {@code GpuSurface.PresentMode.FIFO.ordinal()}. */
    static final int FIFO = 2;
    /** {@code GpuSurface.PresentMode.FIFO_RELAXED.ordinal()}; never part of the DXGI contract. */
    static final int FIFO_RELAXED = 3;

    /**
     * The value of {@code DeviceFeatures.dxgiSurface}: this backend can create DXGI-backed
     * surfaces. It is a capability, not the user's {@code preferDXGIPresent} preference.
     */
    static final boolean DXGI_SURFACE_FEATURE = true;

    private Dx12SurfaceContract() {
    }

    /**
     * Translates the native present-mode ordinals into the modes this DXGI surface can honour.
     *
     * <p>Only {@code IMMEDIATE}, {@code MAILBOX} and {@code FIFO} survive. {@code FIFO_RELAXED}
     * is dropped because presenting it as FIFO would silently advertise a mode the 26.4 DXGI
     * contract rejects (Mojang's {@code D3D12GpuSurface.present()} throws for it), and an
     * out-of-range ordinal is a native bug rather than a mode. {@code FIFO} is always kept
     * because {@code PresentMode.getSupportedVsyncMode(modes, true)} requires it to launch with
     * vsync enabled.
     *
     * @param nativeOrdinals the ordinals reported by {@code dx12SurfacePresentModes()}; may be
     *     {@code null} or contain duplicates
     * @return a canonical, duplicate-free list in 26.4 ordinal order, never empty
     */
    static int[] advertisedModes(int[] nativeOrdinals) {
        boolean immediate = false;
        boolean mailbox = false;
        boolean fifo = false;
        if (nativeOrdinals != null) {
            for (int ordinal : nativeOrdinals) {
                switch (ordinal) {
                    case IMMEDIATE -> immediate = true;
                    case MAILBOX -> mailbox = true;
                    case FIFO -> fifo = true;
                    default -> {
                        // FIFO_RELAXED and out-of-range values are not DXGI surface modes.
                    }
                }
            }
        }
        // FIFO is the universal fallback: a vsync-enabled 26.4 client asks for it by name.
        if (!fifo) {
            fifo = true;
        }
        int count = (immediate ? 1 : 0) + (mailbox ? 1 : 0) + (fifo ? 1 : 0);
        int[] modes = new int[count];
        int index = 0;
        if (immediate) {
            modes[index++] = IMMEDIATE;
        }
        if (mailbox) {
            modes[index++] = MAILBOX;
        }
        if (fifo) {
            modes[index++] = FIFO;
        }
        return modes;
    }

    /**
     * Whether the surface the adapter created is DXGI-backed.
     *
     * <p>A native D3D12 backend always answers {@code true}, for both values of the preference:
     * there is no Vulkan WSI or Metal layer to choose instead. Reporting the actual surface
     * (rather than echoing the preference) is what makes {@code Minecraft}'s
     * borderless-fullscreen-padding branch correct.
     */
    static boolean actualIsDXGI(boolean preferDXGI) {
        return true;
    }

    /** The one-line diagnostic explaining what the preference did (or did not) change. */
    static String describePreference(boolean preferDXGI) {
        return "preferDXGI=" + preferDXGI
            + " -> DXGI flip-model swapchain (D3D12 backend has no non-DXGI present path;"
            + " actual isDXGI=true); vsync is selected separately via PresentMode";
    }
}
