package com.xgdt.dx12.lod;

/**
 * Pure coordinate helper for the voxel LOD vertex anchor.
 *
 * <p>Voxel vertices are stored relative to an anchor snapped to a {@link #SNAP}-block
 * grid so float32 positions stay precise far from spawn. The anchor is only allowed to
 * change when the camera is farther than {@link #SLACK} blocks from it; a change clears
 * the whole voxel mesh cache.
 *
 * <p>The old code snapped to the <em>lower</em> grid line
 * ({@code floorDiv(camera, SNAP) * SNAP}) but kept a half-cell slack (8192). For every
 * camera in the outer half of a grid cell — for example the forest pose at z = -484,
 * whose lower grid line is -16384 — the camera was always more than 8192 blocks from
 * the snapped anchor, so {@code ensureAnchor} re-selected the same anchor and cleared
 * the cache on every frame. {@link #nearest(int)} rounds to the nearest grid line
 * instead, which makes every coordinate at most {@link #SLACK} from its anchor and
 * therefore permanently stable until the camera actually crosses into the next cell.
 */
final class LodAnchorGrid {

    /** Anchor grid spacing in blocks. */
    static final int SNAP = 16384;
    /** Maximum blocks between camera and anchor before the cache is re-anchored. */
    static final int SLACK = 8192;

    private LodAnchorGrid() {
    }

    /** Nearest anchor grid line to {@code blockCoord}; always within {@link #SLACK}. */
    static int nearest(int blockCoord) {
        long shifted = (long) blockCoord + SNAP / 2L;
        long snapped = Math.floorDiv(shifted, (long) SNAP) * (long) SNAP;
        if (snapped > Integer.MAX_VALUE) {
            return Integer.MAX_VALUE;
        }
        if (snapped < Integer.MIN_VALUE) {
            return Integer.MIN_VALUE;
        }
        return (int) snapped;
    }

    /** Whether {@code anchor} is a valid initialized anchor close enough to keep. */
    static boolean isStable(int cameraBlock, int anchor) {
        return anchor != Integer.MIN_VALUE
            && Math.abs((long) cameraBlock - (long) anchor) <= (long) SLACK;
    }
}
