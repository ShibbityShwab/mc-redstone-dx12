package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.util.ArrayDeque;
import java.util.Queue;
import net.minecraft.world.phys.AABB;
import org.junit.jupiter.api.Test;

/** Pure contract tests for the path-trace proxy box packing, motion history and reflection fix. */
final class PathTraceEntityCaptureTest {
    @Test
    void writeBoxPacksTheNativeSixteenFloatLayoutIncludingPreviousCentre() {
        float[] dst = new float[PathTraceEntityCapture.FLOATS_PER_BOX];
        boolean ok = PathTraceEntityCapture.writeBox(dst, 0,
            1.0, 2.0, 3.0, 4.0, 6.0, 8.0,
            1, 0.80f, 0.72f, 0.46f, 0.25f,
            true, 2.5f, 4.0f, 5.5f);
        assertTrue(ok);
        // word0: min xyz + kind
        assertEquals(1.0f, dst[0], 0.0f);
        assertEquals(2.0f, dst[1], 0.0f);
        assertEquals(3.0f, dst[2], 0.0f);
        assertEquals(1.0f, dst[3], 0.0f);
        // word1: max xyz + reserved zero
        assertEquals(4.0f, dst[4], 0.0f);
        assertEquals(6.0f, dst[5], 0.0f);
        assertEquals(8.0f, dst[6], 0.0f);
        assertEquals(0.0f, dst[7], 0.0f);
        // word2: rgb + emission
        assertEquals(0.80f, dst[8], 0.0f);
        assertEquals(0.72f, dst[9], 0.0f);
        assertEquals(0.46f, dst[10], 0.0f);
        assertEquals(0.25f, dst[11], 0.0f);
        // word3: previous AABB centre + valid flag
        assertEquals(2.5f, dst[12], 0.0f);
        assertEquals(4.0f, dst[13], 0.0f);
        assertEquals(5.5f, dst[14], 0.0f);
        assertEquals(1.0f, dst[15], 0.0f);
    }

    @Test
    void writeBoxClearsWord3WhenThereIsNoValidPreviousSample() {
        float[] dst = new float[PathTraceEntityCapture.FLOATS_PER_BOX];
        assertTrue(PathTraceEntityCapture.writeBox(dst, 0,
            -1.0, -2.0, -3.0, 1.0, 2.0, 3.0,
            0, 0.72f, 0.68f, 0.62f, 0.0f,
            false, 9.0f, 9.0f, 9.0f));
        for (int i = 12; i < 16; i++) {
            assertEquals(0.0f, dst[i], 0.0f, "word3 slot " + i + " must be zero without history");
        }
        // A non-finite previous centre must be dropped rather than uploaded as NaN.
        assertTrue(PathTraceEntityCapture.writeBox(dst, 0,
            -1.0, -2.0, -3.0, 1.0, 2.0, 3.0,
            0, 0.72f, 0.68f, 0.62f, 0.0f,
            true, Float.NaN, 1.0f, 1.0f));
        for (int i = 12; i < 16; i++) {
            assertEquals(0.0f, dst[i], 0.0f, "word3 slot " + i + " must be zero for NaN history");
        }
    }

    @Test
    void writeBoxRejectsInvalidBoundsIndicesAndBuffers() {
        float[] dst = new float[PathTraceEntityCapture.MAX_BOXES
            * PathTraceEntityCapture.FLOATS_PER_BOX];
        assertFalse(PathTraceEntityCapture.writeBox(null, 0,
            0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0));
        assertFalse(PathTraceEntityCapture.writeBox(dst, -1,
            0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0));
        assertFalse(PathTraceEntityCapture.writeBox(dst, PathTraceEntityCapture.MAX_BOXES,
            0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0));
        assertFalse(PathTraceEntityCapture.writeBox(new float[15], 0,
            0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0));
        // Non-finite bound.
        assertFalse(PathTraceEntityCapture.writeBox(dst, 0,
            0, 0, 0, Double.POSITIVE_INFINITY, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0));
        // Degenerate box on any axis.
        assertFalse(PathTraceEntityCapture.writeBox(dst, 0,
            0, 0, 0, 1, 1, 1.0e-5, 0, 1, 1, 1, 0, false, 0, 0, 0));
    }

    @Test
    void allSixtyFourSlotsArePackedContiguouslyWithinCapacity() {
        float[] dst = new float[PathTraceEntityCapture.MAX_BOXES
            * PathTraceEntityCapture.FLOATS_PER_BOX];
        for (int i = 0; i < PathTraceEntityCapture.MAX_BOXES; i++) {
            assertTrue(PathTraceEntityCapture.writeBox(dst, i,
                i, i, i, i + 1, i + 1, i + 1,
                0, 0.5f, 0.5f, 0.5f, 0.0f, false, 0, 0, 0));
        }
        for (int i = 0; i < PathTraceEntityCapture.MAX_BOXES; i++) {
            int o = i * PathTraceEntityCapture.FLOATS_PER_BOX;
            assertEquals((float) i, dst[o], 0.0f, "slot " + i + " minX");
            assertEquals((float) (i + 1), dst[o + 4], 0.0f, "slot " + i + " maxX");
        }
        assertEquals(1024, dst.length);
    }

    @Test
    void capacityConstantsKeepEveryProxyKindInsideSixtyFourSlots() {
        assertEquals(64, PathTraceEntityCapture.MAX_BOXES);
        assertEquals(0, PathTraceEntityCapture.KIND_ENTITY);
        assertEquals(1, PathTraceEntityCapture.KIND_ITEM);
        assertEquals(2, PathTraceEntityCapture.KIND_PARTICLE);
        assertEquals(3, PathTraceEntityCapture.KIND_BLOCK_ENTITY);
        assertEquals(4, PathTraceEntityCapture.KIND_HELD_ITEM);
        // The three priority buckets plus the held-item reservation leave at least six slots for
        // particles even in the worst case.
        int reserved = PathTraceEntityCapture.MAX_ENTITIES
            + PathTraceEntityCapture.MAX_BLOCK_ENTITIES + PathTraceEntityCapture.MAX_HELD_ITEMS;
        assertTrue(reserved <= PathTraceEntityCapture.MAX_BOXES,
            "entity/block-entity/held-item budgets must fit the shared capacity");
        assertTrue(PathTraceEntityCapture.MAX_BOXES - reserved >= 6,
            "particles keep a guaranteed minimum of six slots");

        // Every one of the 64 slots packs a block-entity/held-item kind and the 65th is rejected.
        float[] dst = new float[PathTraceEntityCapture.MAX_BOXES
            * PathTraceEntityCapture.FLOATS_PER_BOX];
        for (int i = 0; i < PathTraceEntityCapture.MAX_BOXES; i++) {
            int kind = (i & 1) == 0
                ? PathTraceEntityCapture.KIND_BLOCK_ENTITY
                : PathTraceEntityCapture.KIND_HELD_ITEM;
            assertTrue(PathTraceEntityCapture.writeBox(dst, i,
                i, 0.0, 0.0, i + 1.0, 1.0, 1.0, kind,
                0.5f, 0.5f, 0.5f, 0.2f, false, 0.0f, 0.0f, 0.0f));
            assertEquals((float) kind, dst[i * PathTraceEntityCapture.FLOATS_PER_BOX + 3], 0.0f);
            assertEquals(0.2f, dst[i * PathTraceEntityCapture.FLOATS_PER_BOX + 11], 0.0f);
        }
        assertFalse(PathTraceEntityCapture.writeBox(dst, PathTraceEntityCapture.MAX_BOXES,
            0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 0, false, 0, 0, 0),
            "index 64 is outside the raised capacity");
        assertEquals(64 * 16, dst.length);
    }

    @Test
    void blockEntityBoundsAreInflatedBlockCellsAndUseTheEntityRadiusFilter() {
        AABB box = PathTraceEntityCapture.blockEntityBounds(10, 64, -3);
        double eps = PathTraceEntityCapture.BLOCK_ENTITY_INFLATE;
        assertEquals(0.002, eps, 0.0);
        assertEquals(10.0 - eps, box.minX, 0.0);
        assertEquals(64.0 - eps, box.minY, 0.0);
        assertEquals(-3.0 - eps, box.minZ, 0.0);
        assertEquals(11.0 + eps, box.maxX, 0.0);
        assertEquals(65.0 + eps, box.maxY, 0.0);
        assertEquals(-2.0 + eps, box.maxZ, 0.0);
        assertEquals(1.0 + 2.0 * eps, box.getXsize(), 1.0e-12);

        // Inside the XZ/Y radius around the camera.
        assertTrue(PathTraceEntityCapture.boxWithinArea(box, 10.5, 64.5, -2.5, 48.0, 32.0));
        // Exactly on the inclusive boundary is still inside.
        assertTrue(PathTraceEntityCapture.boxWithinArea(box, 12.0 + 10.0 - 0.001, 64.5, -2.5,
            48.0, 32.0));
        // Beyond the horizontal radius: camera.minX = camX - 48 must not exceed box.maxX.
        assertFalse(PathTraceEntityCapture.boxWithinArea(box, 60.0, 64.5, -2.5, 48.0, 32.0));
        // Beyond the vertical radius.
        assertFalse(PathTraceEntityCapture.boxWithinArea(box, 10.5, 98.0, -2.5, 48.0, 32.0));
        assertFalse(PathTraceEntityCapture.boxWithinArea(null, 10.5, 64.5, -2.5, 48.0, 32.0));
    }

    @Test
    void blockEntityTintAndEmissionAreBoundedApproximations() {
        float[] tint = new float[3];
        PathTraceEntityCapture.blockEntityTint(0x8F6B3A, tint);
        assertEquals(0.8f * (0x8F / 255.0f), tint[0], 1.0e-6f);
        assertEquals(0.8f * (0x6B / 255.0f), tint[1], 1.0e-6f);
        assertEquals(0.8f * (0x3A / 255.0f), tint[2], 1.0e-6f);
        assertTrue(tint[0] >= 0.0f && tint[0] <= 0.8f);

        // NONE (0) falls back to the neutral entity-proxy tint instead of black.
        PathTraceEntityCapture.blockEntityTint(0, tint);
        assertEquals(0.72f, tint[0], 0.0f);
        assertEquals(0.68f, tint[1], 0.0f);
        assertEquals(0.62f, tint[2], 0.0f);
        // A bad tint destination is ignored rather than throwing.
        PathTraceEntityCapture.blockEntityTint(0xFFFFFF, new float[2]);
        PathTraceEntityCapture.blockEntityTint(0xFFFFFF, null);

        // Emission is block light / 15, clamped to [0, 1]; the shader applies the existing x4.
        assertEquals(0.0f, PathTraceEntityCapture.blockEntityEmission(0), 0.0f);
        assertEquals(0.0f, PathTraceEntityCapture.blockEntityEmission(-3), 0.0f);
        assertEquals(7.0f / 15.0f, PathTraceEntityCapture.blockEntityEmission(7), 1.0e-6f);
        assertEquals(1.0f, PathTraceEntityCapture.blockEntityEmission(15), 0.0f);
        assertEquals(1.0f, PathTraceEntityCapture.blockEntityEmission(99), 0.0f);
    }

    @Test
    void heldItemBoundsAreInFrontOfTheCameraAndNeverContainIt() {
        double[][] bases = {
            // right, up, forward (all orthonormal)
            {1, 0, 0, 0, 1, 0, 0, 0, -1},
            {-1, 0, 0, 0, 1, 0, 0, 0, 1},
            {0, 0, 1, 0, 1, 0, 1, 0, 0},
            {1, 0, 0, 0, 0, 1, 0, 1, 0},
            {1, 0, 0, 0, 0, -1, 0, -1, 0},
        };
        double camX = 10.0, camY = 70.0, camZ = 5.0;
        for (double[] b : bases) {
            AABB main = PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], false);
            AABB off = PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], true);
            assertNotNull(main);
            assertNotNull(off);
            assertFalse(main.contains(camX, camY, camZ), "main hand must not contain the camera");
            assertFalse(off.contains(camX, camY, camZ), "off hand must not contain the camera");
            assertEquals(0.28, main.getXsize(), 1.0e-9);
            assertEquals(0.36, main.getYsize(), 1.0e-9);
            assertEquals(0.28, main.getZsize(), 1.0e-9);
            double mainCx = (main.minX + main.maxX) * 0.5;
            double mainCy = (main.minY + main.maxY) * 0.5;
            double mainCz = (main.minZ + main.maxZ) * 0.5;
            double offCx = (off.minX + off.maxX) * 0.5;
            double offCy = (off.minY + off.maxY) * 0.5;
            double offCz = (off.minZ + off.maxZ) * 0.5;
            double forwardDot = (mainCx - camX) * b[6] + (mainCy - camY) * b[7]
                + (mainCz - camZ) * b[8];
            assertTrue(forwardDot > 0.4, "held item sits in front of the camera");
            double sideDot = (offCx - mainCx) * b[0] + (offCy - mainCy) * b[1]
                + (offCz - mainCz) * b[2];
            assertEquals(-0.64, sideDot, 1.0e-9, "off-hand mirrors the main hand across the view");
        }
        // Defensive normalisation: scaling the basis must not move the box.
        AABB unit = PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
            1, 0, 0, 0, 1, 0, 0, 0, -1, false);
        AABB scaled = PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
            3, 0, 0, 0, 0.5, 0, 0, 0, -2, false);
        assertNotNull(unit);
        assertNotNull(scaled);
        assertEquals(unit.minX, scaled.minX, 1.0e-9);
        assertEquals(unit.maxY, scaled.maxY, 1.0e-9);
        assertEquals(unit.minZ, scaled.minZ, 1.0e-9);

        // Degenerate/non-finite bases skip the proxy rather than producing a bogus box.
        assertNull(PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
            0, 0, 0, 0, 1, 0, 0, 0, -1, false));
        assertNull(PathTraceEntityCapture.heldItemBounds(camX, camY, camZ,
            1, 0, 0, 0, 1, 0, Double.NaN, 0, -1, false));
        assertNull(PathTraceEntityCapture.heldItemBounds(Double.POSITIVE_INFINITY, camY, camZ,
            1, 0, 0, 0, 1, 0, 0, 0, -1, false));
    }

    @Test
    void motionHistoryReportsPreviousCentreOnlyForTheSameObject() {
        PathTraceEntityCapture.MotionHistory history = new PathTraceEntityCapture.MotionHistory();
        Object entity = new Object();
        Object particle = new Object();
        float[] out = new float[3];

        history.beginFrame();
        assertFalse(history.lookupPrevious(entity, out), "first frame has no previous sample");
        history.record(entity, 1.0f, 2.0f, 3.0f);
        history.record(particle, 10.0f, 20.0f, 30.0f);
        history.endFrame();
        assertEquals(2, history.trackedCount());

        history.beginFrame();
        assertTrue(history.lookupPrevious(entity, out));
        assertEquals(1.0f, out[0], 0.0f);
        assertEquals(2.0f, out[1], 0.0f);
        assertEquals(3.0f, out[2], 0.0f);
        assertTrue(history.lookupPrevious(particle, out));
        assertEquals(10.0f, out[0], 0.0f);
        // entity moved; particle is no longer present this frame and must be pruned.
        history.record(entity, 1.5f, 2.5f, 3.5f);
        history.endFrame();
        assertEquals(1, history.trackedCount());

        history.beginFrame();
        assertTrue(history.lookupPrevious(entity, out));
        assertEquals(1.5f, out[0], 0.0f);
        assertEquals(2.5f, out[1], 0.0f);
        assertEquals(3.5f, out[2], 0.0f);
        assertFalse(history.lookupPrevious(particle, out), "removed object must not match later");
        assertFalse(history.lookupPrevious(new Object(), out), "different object is not a match");
        history.record(entity, 1.5f, 2.5f, 3.5f);
        history.endFrame();

        history.clear();
        assertEquals(0, history.trackedCount());
        history.beginFrame();
        assertFalse(history.lookupPrevious(entity, out));
    }

    private static class BaseGroup {
        @SuppressWarnings("unused")
        private final Queue<Object> particles = new ArrayDeque<>();

        Queue<Object> particlesQueue() {
            return particles;
        }
    }

    private static final class ConcreteGroup extends BaseGroup {
    }

    @Test
    void findDeclaredFieldWalksToTheSuperclassThatDeclaresParticles() throws Exception {
        // 26.4 concrete groups inherit `particles` from ParticleGroup; getDeclaredField on the
        // concrete class throws. The helper must find the inherited declaration.
        ConcreteGroup group = new ConcreteGroup();
        Field field = PathTraceEntityCapture.findDeclaredField(ConcreteGroup.class, "particles");
        assertNotNull(field);
        field.setAccessible(true);
        Object value = field.get(group);
        assertSame(group.particlesQueue(), value);
        // The bug reproduction: getDeclaredField on the subclass alone must not find it.
        boolean declaredOnSubclass = true;
        try {
            ConcreteGroup.class.getDeclaredField("particles");
        } catch (NoSuchFieldException expected) {
            declaredOnSubclass = false;
        }
        assertFalse(declaredOnSubclass, "fixture must inherit the field from its superclass");
    }

    @Test
    void blockEntityProxiesAreOptInToAvoidBannerSelfShadowing() {
        boolean optIn = "1".equals(System.getenv("DX12_PT_BLOCK_ENTITY_PROXIES"));
        assertEquals(optIn, PathTraceEntityCapture.blockEntityProxiesEnabled(),
            "block-entity proxy AABBs self-shadow banners; default off, env opt-in for diagnostics");
    }
}
