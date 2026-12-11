package com.xgdt.dx12.dx12;

import com.xgdt.dx12.config.Dx12Config;
import net.minecraft.client.Minecraft;
import net.minecraft.core.BlockPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

/**
 * RTX-Remix-style local block lights - collector (Remix port phase 1).
 *
 * <p>Runs only when the {@code rtx_lights} config key is 1 (shipped default 0). Every
 * {@value #SCAN_INTERVAL_FRAMES} frames it samples a coarse lattice around the player with
 * {@link Level#getBlockState(BlockPos)}, converts each light-emitting block into a packed light
 * record (world position, linear colour, intensity, range) and pushes the list to the native side
 * via {@link Dx12Native#dx12RtxLightsSet(int, float[])}, where it is stored in
 * {@code native/src/rtx_lights.h} for the NRC GI / RT shadow consumers.
 *
 * <p>The colour is a per-block-family approximation (torches warm, soul fire cyan, lava orange,
 * sea lantern cyan, glowstone amber) - the production version will sample the block texture's
 * emissive average instead. The lattice is coarse (step {@value #STEP}); the production collector
 * switches to per-section scans with a dirty-chunk cache.
 */
public final class RtxLightCollector {
    /** Frames between scans (~0.5 s at 60 fps, ~0.25 s at 120 fps). */
    private static final int SCAN_INTERVAL_FRAMES = 30;
    /** Lattice step in blocks (coarse scaffold; production uses per-section scans). */
    private static final int STEP = 2;
    /** Horizontal scan radius in blocks. */
    private static final int RADIUS_XZ = 16;
    /** Vertical scan radius in blocks. */
    private static final int RADIUS_Y = 12;
    /** Keep in sync with native/src/rtx_lights.h (kRtxMaxLights). */
    private static final int MAX_LIGHTS = 256;
    /** Minimum block light emission to count as a light source (torches=14, lanterns/glowstone=15). */
    private static final int MIN_EMISSION = 7;
    /** Floats per packed light: x,y,z, r,g,b, intensity, range. */
    private static final int FLOATS_PER_LIGHT = 8;

    // Block-family colours (linear-ish, tuned by eye against the vanilla look).
    private static final float[] C_TORCH = { 1.00f, 0.72f, 0.38f };
    private static final float[] C_SOUL = { 0.35f, 0.75f, 1.00f };
    private static final float[] C_LAVA = { 1.00f, 0.42f, 0.12f };
    private static final float[] C_SEA = { 0.45f, 0.90f, 1.00f };
    private static final float[] C_GLOW = { 1.00f, 0.84f, 0.52f };
    private static final float[] C_FIRE = { 1.00f, 0.55f, 0.22f };

    private static final float[] PACKED = new float[MAX_LIGHTS * FLOATS_PER_LIGHT];

    private static int frames;
    private static int lastLoggedCount = -1;
    /** Last native enable latch pushed (-1 = never); keeps bench toggles live. */
    private static int lastNativeEnabled = -1;

    private RtxLightCollector() {
    }

    /** True when the owner enabled the feature. */
    public static boolean enabled() {
        return Dx12Config.getInstance().getRtxLights() == 1;
    }

    /** Called once per rendered frame from {@link Dx12RtShadowDriver#renderFrame()}. */
    public static void tick() {
        final boolean on = enabled();
        if (on != (lastNativeEnabled == 1)) {
            lastNativeEnabled = on ? 1 : 0;
            try {
                // The backend pushes this at init; re-pushing here makes a live
                // rtx_lights toggle (bench A/B) take effect without a relaunch.
                Dx12Native.dx12RtxLightsConfigure(on, MAX_LIGHTS);
            } catch (Throwable ignored) {
                // Older DLL without the symbol: leaves the feature off.
            }
        }
        if (!on) {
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
        String firstName = null;
        int firstEmission = 0;
        BlockPos.MutableBlockPos cursor = new BlockPos.MutableBlockPos();
        for (int dx = -RADIUS_XZ; dx <= RADIUS_XZ; dx += STEP) {
            for (int dy = -RADIUS_Y; dy <= RADIUS_Y; dy += STEP) {
                for (int dz = -RADIUS_XZ; dz <= RADIUS_XZ; dz += STEP) {
                    cursor.set(origin.getX() + dx, origin.getY() + dy, origin.getZ() + dz);
                    if (!level.isLoaded(cursor)) {
                        continue;
                    }
                    scanned++;
                    BlockState state = level.getBlockState(cursor);
                    int emission = state.getLightEmission();
                    if (emission < MIN_EMISSION) {
                        continue;
                    }
                    if (firstName == null) {
                        firstName = state.getBlock().getName().getString();
                        firstEmission = emission;
                    }
                    if (found >= MAX_LIGHTS) {
                        break;
                    }
                    int o = found * FLOATS_PER_LIGHT;
                    PACKED[o] = cursor.getX() + 0.5f;
                    PACKED[o + 1] = cursor.getY() + 0.5f;
                    PACKED[o + 2] = cursor.getZ() + 0.5f;
                    float[] c = lightColor(state);
                    PACKED[o + 3] = c[0];
                    PACKED[o + 4] = c[1];
                    PACKED[o + 5] = c[2];
                    PACKED[o + 6] = emission / 15.0f;
                    PACKED[o + 7] = 4.0f + emission * 0.55f;
                    found++;
                }
            }
        }
        push(found);
        if (found != lastLoggedCount) {
            lastLoggedCount = found;
            String first = (firstName == null) ? ""
                : " first=" + firstName + " firstEmission=" + firstEmission;
            System.err.println("[dx12-rtx] lights: active=" + found + " scanned=" + scanned
                + " radius=" + RADIUS_XZ + " step=" + STEP + first + debugFirst(found));
        }
    }

    private static void push(int count) {
        try {
            Dx12Native.dx12RtxLightsSet(count, PACKED);
        } catch (Throwable t) {
            // Older DLL without the symbol, or device gone: never break rendering for this.
        }
    }

    /** Diagnostics: describe the strongest packed light (block id + emission) once. */
    private static String debugFirst(int count) {
        if (count <= 0) {
            return "";
        }
        int best = 0;
        for (int i = 1; i < count; i++) {
            if (PACKED[i * FLOATS_PER_LIGHT + 6] > PACKED[best * FLOATS_PER_LIGHT + 6]) {
                best = i;
            }
        }
        int o = best * FLOATS_PER_LIGHT;
        return " brightest=(" + PACKED[o] + "," + PACKED[o + 1] + "," + PACKED[o + 2]
            + ") intensity=" + PACKED[o + 6] + " range=" + PACKED[o + 7];
    }

    /** Approximate linear colour of the emitting block family. */
    private static float[] colorFor(BlockState state) {
        Block b = state.getBlock();
        if (b == Blocks.SOUL_TORCH || b == Blocks.SOUL_WALL_TORCH || b == Blocks.SOUL_LANTERN
            || b == Blocks.SOUL_CAMPFIRE) {
            return C_SOUL;
        }
        if (b == Blocks.LAVA) {
            return C_LAVA;
        }
        if (b == Blocks.SEA_LANTERN) {
            return C_SEA;
        }
        if (b == Blocks.GLOWSTONE || b == Blocks.SHROOMLIGHT) {
            return C_GLOW;
        }
        if (b == Blocks.CAMPFIRE) {
            return C_FIRE;
        }
        return C_TORCH;
    }

    /**
     * Colour the light actually emits, from the active resource pack's own block
     * texture (LabPBR material library), falling back to the family table when the
     * texture cannot be resolved. The library returns linear RGB normalised to
     * max=1, so the light's energy still comes from the emission term above; only
     * its HUE now follows the texture the player sees (and any pack override).
     */
    private static float[] lightColor(BlockState state) {
        BlockMaterialLibrary.Material m = BlockMaterialLibrary.material(state);
        if (m != null) {
            if (!materialSummaryLogged) {
                materialSummaryLogged = true;
                BlockMaterialLibrary.logSummaryOnce();
            }
            return new float[]{m.r(), m.g(), m.b()};
        }
        return colorFor(state);
    }

    /** One-shot latch for the material-library scan summary. */
    private static boolean materialSummaryLogged;
}
