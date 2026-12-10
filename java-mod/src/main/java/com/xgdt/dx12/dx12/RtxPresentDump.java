package com.xgdt.dx12.dx12;

/**
 * Diagnostic presented-frame dumper for Frame Generation (2026-12-10).
 *
 * <p>The owner-reported FG windowed rectangle could not be reproduced with OS window capture
 * (PrintWindow), so this dumps the actual swapchain back buffer - under {@code amd_fg=1} the FFX
 * FrameInterpolationSwapchain output, i.e. what was really presented - to PPM files on demand.
 *
 * <p>Activated only by environment variables so it is inert in normal play:
 * <pre>
 *   DX12_FG_DUMP_DIR   directory to write fgp-NNNN.ppm into (creating it is the caller's job)
 *   DX12_FG_DUMP_MAX   number of frames to dump (default 200)
 *   DX12_FG_DUMP_EVERY dump every Nth frame (default 2)
 * </pre>
 * Dumps happen at the top of the next frame, after the GPU has finished the previous present, so the
 * file is the previously presented buffer (exactly what we want to inspect: generated or rendered).
 */
public final class RtxPresentDump {
    private static Boolean active;
    private static String dir;
    private static int maxFrames = 200;
    private static int every = 2;
    private static int frameCounter;
    private static int written;
    private static int failures;

    private RtxPresentDump() {
    }

    /** Called once per rendered frame from {@link Dx12RtShadowDriver#renderFrame()}. */
    public static void tick() {
        if (active == null) {
            init();
        }
        if (!active) {
            return;
        }
        if (written >= maxFrames) {
            return;
        }
        if ((frameCounter++ % every) != 0) {
            return;
        }
        try {
            long surface = Dx12Native.dx12GetActiveSurfaceHandle();
            if (surface == 0L) {
                return;
            }
            String path = dir + "/fgp-" + String.format("%04d", written) + ".ppm";
            if (Dx12Native.dx12DumpSurfaceToPpm(surface, path)) {
                written++;
                if (written == 1 || written == maxFrames) {
                    System.err.println("[dx12-fgdump] presented-frame dump: " + written
                        + "/" + maxFrames + " -> " + path);
                }
            } else if (++failures <= 3) {
                System.err.println("[dx12-fgdump] dump failed for " + path);
            }
        } catch (Throwable t) {
            if (++failures <= 3) {
                System.err.println("[dx12-fgdump] dump error: " + t);
            }
        }
    }

    private static void init() {
        dir = System.getenv("DX12_FG_DUMP_DIR");
        active = dir != null && !dir.isBlank();
        if (!active) {
            return;
        }
        try {
            String m = System.getenv("DX12_FG_DUMP_MAX");
            if (m != null && !m.isBlank()) {
                maxFrames = Math.max(1, Math.min(2000, Integer.parseInt(m.trim())));
            }
        } catch (NumberFormatException ignored) {
            // keep default
        }
        try {
            String e = System.getenv("DX12_FG_DUMP_EVERY");
            if (e != null && !e.isBlank()) {
                every = Math.max(1, Math.min(60, Integer.parseInt(e.trim())));
            }
        } catch (NumberFormatException ignored) {
            // keep default
        }
        System.err.println("[dx12-fgdump] enabled: dir=" + dir + " max=" + maxFrames + " every=" + every);
    }
}
