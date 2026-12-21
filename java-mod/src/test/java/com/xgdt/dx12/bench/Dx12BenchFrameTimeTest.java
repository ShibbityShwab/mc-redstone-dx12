package com.xgdt.dx12.bench;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/** Pure contract tests for the additive END_MAIN frame-time and focus telemetry. */
final class Dx12BenchFrameTimeTest {
    private static long ms(long value) {
        return value * 1_000_000L;
    }

    @Test
    void recordsEvenSamplePercentilesAndMeanRenderedFps() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(200);
        recorder.observe(0L);
        recorder.beginWindow();
        long timestamp = 0L;
        for (int intervalMs = 1; intervalMs <= 100; intervalMs++) {
            timestamp += ms(intervalMs);
            recorder.observe(timestamp);
        }

        Dx12BenchEntrypoint.FrameTimeSummary summary = recorder.finish();
        assertEquals(100, summary.count());
        assertEquals(50.0, summary.p50Ms(), 1.0e-9);
        assertEquals(95.0, summary.p95Ms(), 1.0e-9);
        assertEquals(99.0, summary.p99Ms(), 1.0e-9);
        assertEquals(100.0, summary.maxMs(), 1.0e-9);
        // 100 intervals summing to 5050 ms => 100 / 5.05 s.
        assertEquals(100.0 / 5.05, summary.meanFps(), 1.0e-9);
    }

    @Test
    void oddSampleCountUsesNearestRankAndSortsBeforePercentiles() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(8);
        recorder.observe(0L);
        recorder.beginWindow();
        long timestamp = 0L;
        for (long intervalMs : new long[] {4, 1, 3, 2, 100}) {
            timestamp += ms(intervalMs);
            recorder.observe(timestamp);
        }

        Dx12BenchEntrypoint.FrameTimeSummary summary = recorder.finish();
        assertEquals(5, summary.count());
        assertEquals(3.0, summary.p50Ms(), 1.0e-9);
        assertEquals(100.0, summary.p95Ms(), 1.0e-9);
        assertEquals(100.0, summary.p99Ms(), 1.0e-9);
        assertEquals(100.0, summary.maxMs(), 1.0e-9);
        assertEquals(5.0 / 0.110, summary.meanFps(), 1.0e-9);
    }

    @Test
    void emptyAndZeroDurationWindowsNeverDivideByZero() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(8);
        recorder.beginWindow();
        Dx12BenchEntrypoint.FrameTimeSummary empty = recorder.finish();
        assertTrue(empty.isEmpty());
        assertEquals(0, empty.count());
        assertEquals(0.0, empty.p50Ms(), 0.0);
        assertEquals(0.0, empty.p95Ms(), 0.0);
        assertEquals(0.0, empty.p99Ms(), 0.0);
        assertEquals(0.0, empty.maxMs(), 0.0);
        assertEquals(0.0, empty.meanFps(), 0.0);

        recorder.reset();
        recorder.observe(ms(500));
        recorder.beginWindow();
        recorder.observe(ms(500));
        recorder.observe(ms(500));
        Dx12BenchEntrypoint.FrameTimeSummary zero = recorder.finish();
        assertEquals(2, zero.count());
        assertEquals(0.0, zero.p50Ms(), 0.0);
        assertEquals(0.0, zero.maxMs(), 0.0);
        assertEquals(0.0, zero.meanFps(), 0.0);
    }

    @Test
    void firstObservedFrameAfterBeginBecomesAnchorWithoutInterval() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(8);
        recorder.beginWindow();
        recorder.observe(ms(100));
        recorder.observe(ms(110));
        recorder.observe(ms(130));

        Dx12BenchEntrypoint.FrameTimeSummary summary = recorder.finish();
        assertEquals(2, summary.count());
        assertEquals(10.0, summary.p50Ms(), 1.0e-9);
        assertEquals(20.0, summary.p95Ms(), 1.0e-9);
        assertEquals(20.0, summary.maxMs(), 1.0e-9);
        assertEquals(2.0 / 0.030, summary.meanFps(), 1.0e-9);
    }

    @Test
    void fixedRingOverflowKeepsMostRecentIntervalsAndUpdatesTotals() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(3);
        recorder.observe(0L);
        recorder.beginWindow();
        long timestamp = 0L;
        for (long intervalMs : new long[] {1, 100, 2, 3, 4}) {
            timestamp += ms(intervalMs);
            recorder.observe(timestamp);
        }

        Dx12BenchEntrypoint.FrameTimeSummary summary = recorder.finish();
        assertEquals(3, summary.count());
        assertEquals(2, recorder.droppedIntervals());
        assertEquals(3.0, summary.p50Ms(), 1.0e-9);
        assertEquals(4.0, summary.p95Ms(), 1.0e-9);
        assertEquals(4.0, summary.p99Ms(), 1.0e-9);
        assertEquals(4.0, summary.maxMs(), 1.0e-9);
        // Retained intervals are 2, 3, 4 ms => 3 frames in 9 ms.
        assertEquals(3.0 / 0.009, summary.meanFps(), 1.0e-9);
    }

    @Test
    void nonMonotonicClockIsClampedToZero() {
        Dx12BenchEntrypoint.FrameTimeRecorder recorder =
            new Dx12BenchEntrypoint.FrameTimeRecorder(8);
        recorder.observe(ms(10));
        recorder.beginWindow();
        recorder.observe(ms(5));
        recorder.observe(ms(7));

        Dx12BenchEntrypoint.FrameTimeSummary summary = recorder.finish();
        assertEquals(2, summary.count());
        assertEquals(0.0, summary.p50Ms(), 1.0e-9);
        assertEquals(2.0, summary.maxMs(), 1.0e-9);
        assertEquals(1000.0, summary.meanFps(), 1.0e-9);
    }

    @Test
    void percentileFractionAndIndexAreClampedSafely() {
        long[] sorted = {ms(1), ms(2), ms(3)};
        assertEquals(1.0, Dx12BenchEntrypoint.FrameTimeRecorder.percentileMs(sorted, Double.NaN),
            1.0e-9);
        assertEquals(1.0, Dx12BenchEntrypoint.FrameTimeRecorder.percentileMs(sorted, -1.0),
            1.0e-9);
        assertEquals(3.0, Dx12BenchEntrypoint.FrameTimeRecorder.percentileMs(sorted, 2.0),
            1.0e-9);
        assertEquals(0.0, Dx12BenchEntrypoint.FrameTimeRecorder.percentileMs(new long[0], 0.5),
            0.0);
        assertEquals(0.0, Dx12BenchEntrypoint.FrameTimeRecorder.percentileMs(null, 0.5), 0.0);
    }

    @Test
    void focusSummaryRequiresAllSamplesFocusedAndNeverInventsUnknownTruth() {
        assertEquals(Boolean.TRUE,
            Dx12BenchEntrypoint.deriveWindowFocused(Boolean.TRUE, Boolean.TRUE, 90, 0, 0));
        assertEquals(Boolean.FALSE,
            Dx12BenchEntrypoint.deriveWindowFocused(Boolean.TRUE, Boolean.FALSE, 89, 1, 0));
        assertEquals(Boolean.FALSE,
            Dx12BenchEntrypoint.deriveWindowFocused(Boolean.TRUE, Boolean.TRUE, 89, 0, 1));
        assertNull(Dx12BenchEntrypoint.deriveWindowFocused(null, null, 0, 0, 0));
        assertNull(Dx12BenchEntrypoint.deriveWindowFocused(null, null, 0, 0, 90));
        assertEquals(Boolean.FALSE,
            Dx12BenchEntrypoint.deriveWindowFocused(Boolean.TRUE, null, 90, 0, 0));
    }

    @Test
    void fgCaveatNamesConfigMarkerAndRenderCadenceLimitation() {
        String on = Dx12BenchEntrypoint.fgCaptureCaveat(Boolean.TRUE);
        assertTrue(on.contains("amd_fg=1"));
        assertTrue(on.contains("rendered-frame cadence only"));
        assertTrue(Dx12BenchEntrypoint.fgCaptureCaveat(Boolean.FALSE).contains("amd_fg=0"));
        assertTrue(Dx12BenchEntrypoint.fgCaptureCaveat(null).contains("unavailable"));
        assertFalse(on.isBlank());
    }

    @Test
    void parallelCaptureWaitsForPresentedFrameSettleWindow() {
        assertEquals(45, Dx12BenchEntrypoint.PARALLEL_CAPTURE_SETTLE_FRAMES);
    }
}
