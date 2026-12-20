package com.xgdt.dx12.bench;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.LinkedHashMap;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** Pure contract tests for the opt-in async GPU pass timing row fields (X-033 / INF-01). */
final class Dx12BenchGpuTimingTest {
    private static final String HEADER_4_FRAMES =
        "gpuTiming v1 enabled=1 freq=10000000 slots=8 max_queries=64 frames=4 dropped_no_slot=1"
            + " dropped_overflow=0 dropped_abandoned=2 dropped_empty=0 pending=1 anomalies=3"
            + " report_dropped=0";
    private static final String FOUR_FRAMES = HEADER_4_FRAMES + "\n"
        + "f seq=1 full_us=2000.000 rt_shadow_us=250.000 path_trace_us=1500.000\n"
        + "f seq=2 full_us=3000.000 rt_shadow_us=300.000 path_trace_rr_us=500.000\n"
        + "f seq=3 full_us=4000.000 rt_shadow_us=1000.000 path_trace_us=1200.000"
        + " path_trace_rr_us=600.000\n"
        + "f seq=4 full_us=5000.000 rt_shadow_us=350.000\n";

    private static Dx12BenchEntrypoint.GpuTimingAccumulator enabledAccumulator() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc =
            new Dx12BenchEntrypoint.GpuTimingAccumulator();
        acc.setRequested(true);
        acc.beginWindow();
        return acc;
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> pass(Map<String, Object> passMs, String label) {
        return (Map<String, Object>) passMs.get(label);
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> obj(Object value) {
        return (Map<String, Object>) value;
    }

    private static double num(Map<String, Object> map, String key) {
        return ((Number) map.get(key)).doubleValue();
    }

    @Test
    void envGateIsStrictAndDefaultOff() {
        assertTrue(Dx12BenchEntrypoint.gpuTimingRequestedValue("1"));
        assertFalse(Dx12BenchEntrypoint.gpuTimingRequestedValue(null));
        assertFalse(Dx12BenchEntrypoint.gpuTimingRequestedValue("0"));
        assertFalse(Dx12BenchEntrypoint.gpuTimingRequestedValue("true"));
        assertFalse(Dx12BenchEntrypoint.gpuTimingRequestedValue(" 1"));
        assertFalse(Dx12BenchEntrypoint.gpuTimingRequestedValue(""));
    }

    @Test
    void defaultOffRowCarriesOnlyHonestDisabledMarkers() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc =
            new Dx12BenchEntrypoint.GpuTimingAccumulator();
        acc.beginWindow();
        LinkedHashMap<String, Object> row = Dx12BenchEntrypoint.gpuTimingRow(acc);
        assertEquals(Boolean.FALSE, row.get("gpuTimingEnabled"));
        assertTrue(row.containsKey("gpuPassMs"));
        assertNull(row.get("gpuPassMs"));
        assertTrue(row.containsKey("gpuFrameMs"));
        assertNull(row.get("gpuFrameMs"));
        Map<String, Object> meta = obj(row.get("gpuTiming"));
        assertEquals(Boolean.FALSE, meta.get("requested"));
        assertEquals(Boolean.FALSE, meta.get("nativeEnabled"));
        assertEquals(0L, meta.get("frequencyHz"));
        assertEquals(0, meta.get("windowFrames"));
        String caveat = String.valueOf(meta.get("caveat"));
        assertTrue(caveat.contains("off the app queue"));
        assertTrue(caveat.contains("Frame Generation"));
        assertTrue(acc.summaryLine().contains("disabled"));
        assertFalse(acc.isEnabled());
        assertNull(acc.passesJson());
        assertNull(acc.frameJson());
    }

    @Test
    void requestedButNativeDisabledIsNotReportedAsEnabled() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        assertEquals(0, acc.accept("gpuTiming v1 enabled=0\n"));
        LinkedHashMap<String, Object> row = Dx12BenchEntrypoint.gpuTimingRow(acc);
        assertEquals(Boolean.FALSE, row.get("gpuTimingEnabled"));
        assertNull(row.get("gpuPassMs"));
        assertNull(row.get("gpuFrameMs"));
        Map<String, Object> meta = obj(row.get("gpuTiming"));
        assertEquals(Boolean.TRUE, meta.get("requested"));
        assertEquals(Boolean.FALSE, meta.get("nativeEnabled"));
        assertEquals(Boolean.TRUE, meta.get("nativeDisabledSeen"));
        assertTrue(acc.nativeDisabledSeen());
        String line = acc.summaryLine();
        assertTrue(line.contains("requested"));
        assertTrue(line.contains("enabled=0"));
    }

    @Test
    void parsesCompletedFramesIntoPerPassAndWholeCaptureSummaries() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        assertEquals(4, acc.accept(FOUR_FRAMES));
        assertEquals(4, acc.windowFrames());
        assertTrue(acc.isEnabled());
        assertEquals(10_000_000L, acc.frequencyHz());

        LinkedHashMap<String, Object> row = Dx12BenchEntrypoint.gpuTimingRow(acc);
        assertEquals(Boolean.TRUE, row.get("gpuTimingEnabled"));

        // Whole-capture span samples: 2, 3, 4, 5 ms (5000 us max -> 5 ms).
        Map<String, Object> frame = obj(row.get("gpuFrameMs"));
        assertEquals(4, ((Number) frame.get("count")).intValue());
        assertEquals(3.5, num(frame, "mean"), 1.0e-9);
        assertEquals(3.0, num(frame, "p50"), 1.0e-9);
        assertEquals(5.0, num(frame, "p95"), 1.0e-9);
        assertEquals(5.0, num(frame, "max"), 1.0e-9);
        assertFalse(frame.containsKey("share"));

        Map<String, Object> passMs = obj(row.get("gpuPassMs"));
        // Only passes that were actually recorded appear; absent passes are not zero-filled.
        assertEquals(3, passMs.size());
        assertFalse(passMs.containsKey("rt_radiance"));
        assertFalse(passMs.containsKey("fsr_upscale"));

        // rt_shadow: 0.25, 0.30, 1.00, 0.35 ms.
        Map<String, Object> shadow = pass(passMs, "rt_shadow");
        assertEquals(4, ((Number) shadow.get("count")).intValue());
        assertEquals(0.475, num(shadow, "mean"), 1.0e-9);
        assertEquals(0.3, num(shadow, "p50"), 1.0e-9);
        assertEquals(1.0, num(shadow, "p95"), 1.0e-9);
        assertEquals(1.0, num(shadow, "max"), 1.0e-9);
        // share is rounded to six decimals like every other number in the row.
        assertEquals(0.475 / 3.5, num(shadow, "share"), 1.0e-6);

        // path_trace: 1.5 and 1.2 ms only (frame 2 had no path_trace token).
        Map<String, Object> trace = pass(passMs, "path_trace");
        assertEquals(2, ((Number) trace.get("count")).intValue());
        assertEquals(1.35, num(trace, "mean"), 1.0e-9);
        assertEquals(1.2, num(trace, "p50"), 1.0e-9);
        assertEquals(1.5, num(trace, "p95"), 1.0e-9);
        assertEquals(1.5, num(trace, "max"), 1.0e-9);

        // path_trace_rr: 0.5 and 0.6 ms.
        Map<String, Object> rr = pass(passMs, "path_trace_rr");
        assertEquals(2, ((Number) rr.get("count")).intValue());
        assertEquals(0.55, num(rr, "mean"), 1.0e-9);
        assertEquals(0.6, num(rr, "max"), 1.0e-9);

        Map<String, Object> meta = obj(row.get("gpuTiming"));
        assertEquals(Boolean.TRUE, meta.get("requested"));
        assertEquals(Boolean.TRUE, meta.get("nativeEnabled"));
        assertEquals(10_000_000L, meta.get("frequencyHz"));
        assertEquals(4, meta.get("windowFrames"));
        assertEquals(4L, meta.get("headerFrames"));
        assertEquals(1L, meta.get("droppedNoSlot"));
        assertEquals(2L, meta.get("droppedAbandoned"));
        assertEquals(1L, meta.get("pending"));
        assertEquals(3L, meta.get("anomalies"));
        assertNotNull(meta.get("caveat"));
        assertTrue(String.valueOf(meta.get("caveat")).contains("off the app queue"));
    }

    @Test
    void summaryLogLineNamesFrameSpanPassesAndDropCounters() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        acc.accept(FOUR_FRAMES);
        String line = acc.summaryLine();
        assertTrue(line.contains("gpuTiming frames=4"));
        assertTrue(line.contains("freqHz=10000000"));
        assertTrue(line.contains("frameMs[count=4 mean=3.500 p50=3.000 p95=5.000 max=5.000]"));
        assertTrue(line.contains("rt_shadow[count=4 mean=0.475 p50=0.300 p95=1.000 max=1.000]"));
        assertTrue(line.contains("path_trace[count=2 mean=1.350"));
        assertTrue(line.contains("path_trace_rr[count=2 mean=0.550"));
        assertTrue(line.contains("dropped(noSlot=1 overflow=0 abandoned=2 empty=0)"));
        assertTrue(line.contains("anomalies=3"));
        assertFalse(line.contains("rt_radiance"));
    }

    @Test
    void clearSamplesDropsWarmupCapturesButKeepsHeaderFacts() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        acc.accept(FOUR_FRAMES);
        acc.clearSamples();
        assertEquals(0, acc.windowFrames());
        assertTrue(acc.isEnabled(), "native enabled flag survives the warm-up drain");
        assertEquals(10_000_000L, acc.frequencyHz());
        assertNull(acc.frameJson());
        assertNull(acc.passesJson());
        assertTrue(acc.summaryLine().contains("frames=0"));
        assertTrue(acc.summaryLine().contains("frameMs=none"));
        // A later poll still accumulates into the now-empty window.
        assertEquals(1, acc.accept(HEADER_4_FRAMES.replace("frames=4", "frames=5")
            + "\nf seq=5 full_us=1000.000 fsr_upscale_us=400.000\n"));
        assertEquals(1, acc.windowFrames());
        assertEquals(1.0, num(obj(acc.frameJson()), "mean"), 1.0e-9);
        assertNotNull(pass(obj(acc.passesJson()), "fsr_upscale"));
    }

    @Test
    void newWindowResetsEverything() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        acc.accept(FOUR_FRAMES);
        acc.beginWindow();
        assertEquals(0, acc.windowFrames());
        assertFalse(acc.isEnabled());
        assertEquals(0L, acc.frequencyHz());
        assertNull(acc.frameJson());
        assertNull(acc.passesJson());
        // Without a new enabled header the requested flag alone never enables the row marker.
        LinkedHashMap<String, Object> row = Dx12BenchEntrypoint.gpuTimingRow(acc);
        assertEquals(Boolean.FALSE, row.get("gpuTimingEnabled"));
    }

    @Test
    void malformedLinesAndTokensAreIgnoredWithoutFailingTheRow() {
        Dx12BenchEntrypoint.GpuTimingAccumulator acc = enabledAccumulator();
        assertEquals(0, acc.accept("garbage\n\n   \nf seq=1 full_us=abc path_trace_us=-1\n"));
        assertNull(acc.frameJson());
        assertNull(acc.passesJson());
        assertEquals(0, acc.windowFrames());

        // A partially malformed frame still contributes the tokens that parse.
        assertEquals(1, acc.accept("gpuTiming v1 enabled=1 freq=10000000\n"
            + "f seq=9 full_us=1000.000 rt_shadow_us=oops future_us=50.000\n"));
        assertEquals(1, acc.windowFrames());
        assertEquals(1.0, num(obj(acc.frameJson()), "mean"), 1.0e-9);
        assertNotNull(pass(obj(acc.passesJson()), "future"));
        assertFalse(obj(acc.passesJson()).containsKey("rt_shadow"));
    }

    @Test
    void sampleRingIsBoundedAndUsesNearestRankPercentiles() {
        Dx12BenchEntrypoint.SampleRing ring = new Dx12BenchEntrypoint.SampleRing(3);
        for (double v : new double[] {1.0, 2.0, 3.0, 4.0, 5.0}) {
            ring.add(v);
        }
        assertEquals(3, ring.count());
        assertEquals(2, ring.dropped());
        assertEquals(4.0, ring.mean(), 1.0e-9);
        assertEquals(4.0, ring.percentile(0.50), 1.0e-9);
        assertEquals(5.0, ring.percentile(0.95), 1.0e-9);
        assertEquals(5.0, ring.max(), 1.0e-9);

        // Invalid samples are ignored; fractions are clamped like FrameTimeRecorder's.
        ring.add(Double.NaN);
        ring.add(-1.0);
        assertEquals(3, ring.count());
        assertEquals(3.0, ring.percentile(-1.0), 1.0e-9);
        assertEquals(5.0, ring.percentile(2.0), 1.0e-9);
        // A non-finite fraction clamps to q=0, i.e. the minimum (same rule as FrameTimeRecorder).
        assertEquals(3.0, ring.percentile(Double.NaN), 1.0e-9);
        ring.clear();
        assertEquals(0, ring.count());
        assertEquals(0.0, ring.percentile(0.5), 0.0);
        assertEquals(0.0, ring.max(), 0.0);
    }
}
