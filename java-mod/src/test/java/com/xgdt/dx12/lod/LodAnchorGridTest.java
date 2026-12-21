package com.xgdt.dx12.lod;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/**
 * Contract for the voxel LOD vertex anchor. The anchor must be stable for a static
 * camera (otherwise ensureAnchor clears the mesh cache every frame) and every camera
 * coordinate must stay within the half-cell slack of its nearest snapped anchor.
 */
final class LodAnchorGridTest {

    @Test
    void forestPoseNowUsesAStableAnchor() {
        // Live regression pose: Pos 130.65, 66, -484.32. The old lower-line snap chose
        // z=-16384, 15900 blocks away, which exceeded the 8192-block slack every frame.
        int anchorX = LodAnchorGrid.nearest(130);
        int anchorZ = LodAnchorGrid.nearest(-484);
        assertEquals(0, anchorX);
        assertEquals(0, anchorZ);
        assertTrue(LodAnchorGrid.isStable(130, anchorX));
        assertTrue(LodAnchorGrid.isStable(-484, anchorZ));
        // The old anchor is still recognized as too far, so an existing cache anchored
        // there is migrated once instead of being kept with drifting precision.
        assertFalse(LodAnchorGrid.isStable(-484, -16384));
    }

    @Test
    void everyCoordinateStaysWithinSlackOfItsNearestAnchor() {
        int min = -3 * LodAnchorGrid.SNAP;
        int max = 3 * LodAnchorGrid.SNAP;
        for (int coord = min; coord <= max; coord++) {
            int anchor = LodAnchorGrid.nearest(coord);
            long distance = Math.abs((long) coord - anchor);
            assertTrue(distance <= LodAnchorGrid.SLACK,
                "coord=" + coord + " anchor=" + anchor + " distance=" + distance);
            assertTrue(LodAnchorGrid.isStable(coord, anchor),
                "coord=" + coord + " anchor=" + anchor);
            assertEquals(0, Math.floorMod(anchor, LodAnchorGrid.SNAP),
                "anchor must stay on the snap grid");
        }
    }

    @Test
    void crossingAHalfCellBoundaryReanchorsExactlyOnce() {
        // x=8192 is the midpoint and rounds up to 16384; after that the camera is
        // within slack until the next midpoint (24576).
        assertEquals(16384, LodAnchorGrid.nearest(8192));
        assertTrue(LodAnchorGrid.isStable(8192, 16384));
        assertTrue(LodAnchorGrid.isStable(24576, 16384));
        assertFalse(LodAnchorGrid.isStable(24577, 16384));
        assertEquals(32768, LodAnchorGrid.nearest(24577));
        assertTrue(LodAnchorGrid.isStable(24577, 32768));

        // The negative side behaves symmetrically; -8193 was the forest-pose failure band.
        assertEquals(0, LodAnchorGrid.nearest(-8192));
        assertTrue(LodAnchorGrid.isStable(-8192, 0));
        assertFalse(LodAnchorGrid.isStable(-8193, 0));
        assertEquals(-16384, LodAnchorGrid.nearest(-8193));
        assertTrue(LodAnchorGrid.isStable(-8193, -16384));
    }

    @Test
    void uninitializedAnchorIsNeverStable() {
        assertFalse(LodAnchorGrid.isStable(0, Integer.MIN_VALUE));
    }
}
