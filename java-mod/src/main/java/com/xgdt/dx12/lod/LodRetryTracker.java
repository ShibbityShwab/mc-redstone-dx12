package com.xgdt.dx12.lod;

import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.PriorityQueue;

/**
 * Bounded per-key retry schedule for LOD disk lookups that found no data.
 *
 * <p>The old code kept a plain "missing" set and periodically cleared the whole
 * set. A single clear requeued thousands of never-generated chunks at once,
 * saturated every LOD worker and made the renderer rebuild its vertex buffers
 * for data that had not changed. This tracker replaces that pattern with:
 *
 * <ul>
 *   <li>per-key exponential backoff (base delay, then 2x, 4x, ... capped), so a
 *       chunk that really has no region data stops being re-read every minute;</li>
 *   <li>a bounded {@link #releaseDue(long, int)} batch, so retries trickle back
 *       into the work queue instead of arriving as one multi-thousand burst;</li>
 *   <li>one state per key: blocking an already blocked key only advances its
 *       retry deadline and never creates a duplicate queue entry.</li>
 * </ul>
 *
 * <p>Pure Java and independent of Minecraft so the retry cadence is covered by
 * unit tests.
 */
final class LodRetryTracker<K> {

    private static final class Entry<K> {
        final K key;
        int attempts;
        long nextAtNanos;
        boolean blocked;

        Entry(K key, int attempts, long nextAtNanos) {
            this.key = key;
            this.attempts = attempts;
            this.nextAtNanos = nextAtNanos;
        }
    }

    private final int maxEntries;
    private final long baseDelayNanos;
    private final long maxDelayNanos;
    /** Insertion-ordered so the oldest entry is evicted when the cap is reached. */
    private final LinkedHashMap<K, Entry<K>> entries = new LinkedHashMap<>();
    /** May contain stale rows (replaced or forgotten entries); releaseDue skips them. */
    private final PriorityQueue<Entry<K>> schedule =
        new PriorityQueue<>((a, b) -> Long.compare(a.nextAtNanos, b.nextAtNanos));
    private int blockedCount;

    /**
     * @param maxEntries      upper bound on remembered keys
     * @param baseDelayNanos  delay before the first retry after a miss
     * @param maxDelayNanos   cap for the exponential backoff
     */
    LodRetryTracker(int maxEntries, long baseDelayNanos, long maxDelayNanos) {
        if (maxEntries < 1) {
            throw new IllegalArgumentException("maxEntries must be positive");
        }
        if (baseDelayNanos <= 0L || maxDelayNanos < baseDelayNanos) {
            throw new IllegalArgumentException("invalid retry delays");
        }
        this.maxEntries = maxEntries;
        this.baseDelayNanos = baseDelayNanos;
        this.maxDelayNanos = maxDelayNanos;
    }

    /** Whether {@code key} is currently remembered as missing (not yet due). */
    synchronized boolean isBlocked(K key) {
        Entry<K> entry = this.entries.get(key);
        return entry != null && entry.blocked;
    }

    /**
     * Record another miss for {@code key}. The retry deadline grows
     * exponentially with consecutive misses; blocking an already blocked key
     * only reschedules that single entry.
     */
    synchronized void block(K key, long nowNanos) {
        Entry<K> previous = this.entries.get(key);
        int attempts = previous == null ? 1
            : (previous.attempts >= 30 ? previous.attempts : previous.attempts + 1);
        long delay = this.baseDelayNanos;
        for (int i = 1; i < attempts && delay < this.maxDelayNanos; i++) {
            delay = delay > this.maxDelayNanos / 2 ? this.maxDelayNanos : delay * 2;
        }
        long nextAt = nowNanos > Long.MAX_VALUE - delay ? Long.MAX_VALUE : nowNanos + delay;
        Entry<K> entry = new Entry<>(key, attempts, nextAt);
        entry.blocked = true;
        this.entries.put(key, entry);
        this.schedule.add(entry);
        if (previous == null || !previous.blocked) {
            this.blockedCount++;
        }
        // Evict the oldest remembered key if the cap is exceeded. The evicted
        // key becomes eligible for a fresh request on its next lookup.
        while (this.entries.size() > this.maxEntries) {
            Iterator<Map.Entry<K, Entry<K>>> it = this.entries.entrySet().iterator();
            Map.Entry<K, Entry<K>> eldest = it.next();
            if (eldest.getValue().blocked) {
                this.blockedCount--;
            }
            it.remove();
        }
    }

    /** Forget all retry state for {@code key} (its data is now cached). */
    synchronized void forget(K key) {
        Entry<K> removed = this.entries.remove(key);
        if (removed != null && removed.blocked) {
            this.blockedCount--;
        }
    }

    /**
     * Unblock at most {@code limit} keys whose retry deadline has passed.
     *
     * @return number of keys released for a fresh request this call
     */
    synchronized int releaseDue(long nowNanos, int limit) {
        if (limit <= 0) {
            return 0;
        }
        int released = 0;
        while (released < limit) {
            Entry<K> head = this.schedule.peek();
            if (head == null || head.nextAtNanos > nowNanos) {
                break;
            }
            this.schedule.poll();
            // Skip stale rows left behind by rescheduling, forgetting or eviction.
            if (this.entries.get(head.key) != head || !head.blocked) {
                continue;
            }
            head.blocked = false;
            this.blockedCount--;
            released++;
        }
        return released;
    }

    /** Number of remembered keys (blocked or awaiting a fresh request after release). */
    synchronized int size() {
        return this.entries.size();
    }

    /** Number of keys that would currently answer {@code isBlocked == true}. */
    synchronized int blockedCount() {
        return this.blockedCount;
    }

    /** Forget every key. */
    synchronized void clear() {
        this.entries.clear();
        this.schedule.clear();
        this.blockedCount = 0;
    }
}
