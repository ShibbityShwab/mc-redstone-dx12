package com.xgdt.dx12.lod;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/**
 * Contract for the LOD missing-chunk retry schedule. These pin the properties
 * that stop the rebuild queue from thrashing: one state per key, rate-limited
 * release batches, exponential per-key backoff, and a bounded remembered set.
 */
final class LodRetryTrackerTest {

    @Test
    void releaseIsRateLimitedAndDuplicateMissesRescheduleOneKey() {
        LodRetryTracker<Integer> tracker = new LodRetryTracker<>(100, 100L, 1_000L);
        tracker.block(1, 0L);
        tracker.block(2, 0L);
        tracker.block(3, 0L);
        assertEquals(3, tracker.blockedCount());

        // A duplicate miss for an already blocked key must not create a second
        // queue row: it only advances that key's deadline (attempts 1 -> 2).
        tracker.block(1, 0L);
        assertEquals(3, tracker.blockedCount());
        assertEquals(0, tracker.releaseDue(99L, 10));

        // At t=100 keys 2 and 3 are due, but the batch limit releases only two.
        assertEquals(2, tracker.releaseDue(100L, 2));
        assertEquals(1, tracker.blockedCount());
        assertTrue(tracker.isBlocked(1));
        assertFalse(tracker.isBlocked(2));
        // Released keys are not released again without another miss.
        assertEquals(0, tracker.releaseDue(100L, 10));

        // Key 1 was rescheduled to t=200.
        assertEquals(0, tracker.releaseDue(199L, 10));
        assertEquals(1, tracker.releaseDue(200L, 10));
        assertEquals(0, tracker.blockedCount());
    }

    @Test
    void failedRetryDoublesDelayUpToTheCap() {
        LodRetryTracker<Integer> tracker = new LodRetryTracker<>(8, 10L, 40L);
        // First miss: retry after 10.
        tracker.block(7, 0L);
        assertEquals(0, tracker.releaseDue(9L, 10));
        assertEquals(1, tracker.releaseDue(10L, 10));
        // Second miss at t=10: retry after 20 (due t=30).
        tracker.block(7, 10L);
        assertEquals(0, tracker.releaseDue(29L, 10));
        assertEquals(1, tracker.releaseDue(30L, 10));
        // Third miss at t=30: raw delay 40, capped at 40 (due t=70).
        tracker.block(7, 30L);
        assertEquals(0, tracker.releaseDue(69L, 10));
        assertEquals(1, tracker.releaseDue(70L, 10));
        // Fourth miss at t=70: would be 80, capped at 40 (due t=110).
        tracker.block(7, 70L);
        assertEquals(0, tracker.releaseDue(109L, 10));
        assertEquals(1, tracker.releaseDue(110L, 10));
    }

    @Test
    void successfulReadForgetsBackoffAndResetsDelay() {
        LodRetryTracker<Integer> tracker = new LodRetryTracker<>(8, 10L, 40L);
        tracker.block(4, 0L);
        assertEquals(1, tracker.releaseDue(10L, 10));
        tracker.block(4, 10L); // attempts=2, due t=30
        tracker.forget(4);
        assertFalse(tracker.isBlocked(4));
        assertEquals(0, tracker.blockedCount());
        assertEquals(0, tracker.releaseDue(1_000L, 10));

        // A later miss starts from the base delay again.
        tracker.block(4, 2_000L);
        assertEquals(0, tracker.releaseDue(2_009L, 10));
        assertEquals(1, tracker.releaseDue(2_010L, 10));
    }

    @Test
    void rememberedSetEvictsOldestAndStaysBounded() {
        LodRetryTracker<Integer> tracker = new LodRetryTracker<>(2, 10L, 40L);
        tracker.block(1, 0L);
        tracker.block(2, 0L);
        tracker.block(3, 0L);
        assertEquals(2, tracker.size());
        assertEquals(2, tracker.blockedCount());
        assertFalse(tracker.isBlocked(1));
        assertTrue(tracker.isBlocked(2));
        assertTrue(tracker.isBlocked(3));
        assertEquals(2, tracker.releaseDue(10L, 10));
        assertEquals(0, tracker.blockedCount());
    }

    @Test
    void clearDropsAllPendingRetries() {
        LodRetryTracker<Integer> tracker = new LodRetryTracker<>(8, 10L, 40L);
        tracker.block(1, 0L);
        tracker.block(2, 0L);
        tracker.clear();
        assertEquals(0, tracker.size());
        assertEquals(0, tracker.blockedCount());
        assertEquals(0, tracker.releaseDue(1_000_000L, 10));
    }
}
