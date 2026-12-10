package com.xgdt.dx12.dx12;

import com.xgdt.dx12.config.Dx12Config;
import net.minecraft.client.Minecraft;
import net.minecraft.core.BlockPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.state.BlockState;

/**
 * RTX-Remix-style local block lights - collector scaffold (Remix port phase 1).
 *
 * <p>Runs only when the {@code rtx_lights} config key is 1 (shipped default 0). Every
 * {@value #SCAN_INTERVAL_FRAMES} frames it samples a coarse lattice around the player with
 * {@link Level#getBlockState(BlockPos)} and counts blocks whose light emission is nonzero.
 * The count is logged to {@code System.err} (which reaches {@code latest.log}) only when it
 * changes, so the mechanism is observable without spamming.
 *
 * <p>This is intentionally cheap and incremental: it proves Minecraft-side light discovery
 * before the packed light buffer (world position + colour + intensity) is added to the native
 * NRC GI / RT shadow path. The lattice is coarse (step {@value #STEP}) so a full scan is a few
 * thousand block lookups on the render thread every ~0.5 s at 120 fps; the production collector
 * will switch to per-section scans with a dirty-chunk cache.
 */
public final class RtxLightCollector {
    /** Frames between scans (~0.5 s at 60 fps, ~0.25 s at 120 fps). */
    private static final int SCAN_INTERVAL_FRAMES = 30;
    /** Lattice step in blocks (a coarse scaffold; production uses per-section scans). */
    private static final int STEP = 2;
    /** Horizontal scan radius in blocks. */
    private static final int RADIUS_XZ = 16;
    /** Vertical scan radius in blocks. */
    private static final int RADIUS_Y = 12;

    private static int frames;
    private static int lastLoggedCount = -1;

    private RtxLightCollector() {
    }

    /** True when the owner enabled the feature. */
    public static boolean enabled() {
        return Dx12Config.getInstance().getRtxLights() == 1;
    }

    /** Called once per rendered frame from {@link Dx12RtShadowDriver#renderFrame()}. */
    public static void tick() {
        if (!enabled()) {
            return;
        }
        if ((++frames % SCAN_INTERVAL_FRAMES) != 0) {
            return;
        }
        Minecraft mc = Minecraft.getInstance();
        Level level = mc.level;
        if (level == null || mc.player == null) {
            return;
        }
        BlockPos origin = mc.player.blockPosition();
        int found = 0;
        int scanned = 0;
        BlockPos.MutableBlockPos cursor = new BlockPos.MutableBlockPos();
        for (int dx = -RADIUS_XZ; dx <= RADIUS_XZ; dx += STEP) {
            for (int dy = -RADIUS_Y; dy <= RADIUS_Y; dy += STEP) {
                for (int dz = -RADIUS_XZ; dz <= RADIUS_XZ; dz += STEP) {
                    cursor.set(origin.getX() + dx, origin.getY() + dy, origin.getZ() + dz);
                    if (!level.isLoaded(cursor)) {
                        continue;
                    }
                    BlockState state = level.getBlockState(cursor);
                    scanned++;
                    if (state.getLightEmission() > 0) {
                        found++;
                    }
                }
            }
        }
        if (found != lastLoggedCount) {
            lastLoggedCount = found;
            System.err.println("[dx12-rtx] lights: active=" + found + " scanned=" + scanned
                + " radius=" + RADIUS_XZ + " step=" + STEP);
        }
    }
}
