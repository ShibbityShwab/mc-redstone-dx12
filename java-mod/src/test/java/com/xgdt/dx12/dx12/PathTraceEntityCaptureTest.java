package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.util.ArrayDeque;
import java.util.Queue;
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
    void allThirtyTwoSlotsArePackedContiguouslyWithinCapacity() {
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
        assertEquals(512, dst.length);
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
}
