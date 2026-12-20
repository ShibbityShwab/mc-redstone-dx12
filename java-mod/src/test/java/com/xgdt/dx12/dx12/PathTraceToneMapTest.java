package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/** Deterministic contract test for the final linear-light ACES/sRGB tone-map helper. */
final class PathTraceToneMapTest {
    @Test
    void srgbDecodeEncodeRoundTripsAndPinsEndpoints() {
        for (float value : new float[] {0.0f, 0.02f, 0.05f, 0.2f, 0.5f, 0.8f, 1.0f}) {
            float roundTrip = PathTraceToneMap.linearToSrgb(
                PathTraceToneMap.srgbToLinear(value));
            assertEquals(value, roundTrip, 2.0e-5f, "sRGB round-trip for " + value);
        }
        assertEquals(0.0f, PathTraceToneMap.linearToSrgb(0.0f), 0.0f);
        assertEquals(1.0f, PathTraceToneMap.linearToSrgb(1.0f), 0.0f);
        assertEquals(0.21404f, PathTraceToneMap.srgbToLinear(0.5f), 2.0e-4f);
    }

    @Test
    void acesFitIsMonotonicBoundedAndPinsReferenceValues() {
        assertEquals(0.0f, PathTraceToneMap.acesFitted(0.0f), 0.0f);
        assertEquals(0.0f, PathTraceToneMap.acesFitted(-1.0f), 0.0f);
        assertTrue(PathTraceToneMap.acesFitted(Float.NaN) == 0.0f);
        float previous = 0.0f;
        for (float x : new float[] {0.01f, 0.05f, 0.18f, 0.5f, 1.0f, 4.0f, 64.0f}) {
            float mapped = PathTraceToneMap.acesFitted(x);
            assertTrue(mapped >= previous, "ACES must be monotonic");
            assertTrue(mapped >= 0.0f && mapped <= 1.0f, "ACES must stay bounded");
            previous = mapped;
        }
        assertEquals(0.26693f, PathTraceToneMap.acesFitted(0.18f), 2.0e-4f);
        assertTrue(PathTraceToneMap.acesFitted(4.0f) < 1.0f);
    }

    @Test
    void finishEncodesLinearOnceWithoutDoubleToneMapping() {
        float[] mid = PathTraceToneMap.finish(0.18f, 0.18f, 0.18f);
        for (float channel : mid) {
            assertTrue(Float.isFinite(channel));
            assertTrue(channel >= 0.0f && channel <= 1.0f);
        }
        assertEquals(mid[0], mid[1], 1.0e-6f);
        assertEquals(mid[1], mid[2], 1.0e-6f);
        float[] black = PathTraceToneMap.finish(-1.0f, Float.NaN, 0.0f);
        assertEquals(0.0f, black[0], 0.0f);
        assertEquals(0.0f, black[1], 0.0f);
        assertEquals(0.0f, black[2], 0.0f);
        float[] bright = PathTraceToneMap.finish(10.0f, 10.0f, 10.0f);
        assertTrue(bright[0] > mid[0] && bright[0] <= 1.0f);
        // The RGBA8 sky carrier [181,209,255] must round-trip once decoded/encoded; the old
        // second ACES*0.65 pass mapped it to [177,197,217].
        float[] sky = PathTraceToneMap.finish(
            PathTraceToneMap.srgbToLinear(181.0f / 255.0f),
            PathTraceToneMap.srgbToLinear(209.0f / 255.0f),
            PathTraceToneMap.srgbToLinear(255.0f / 255.0f));
        assertEquals(181.0f / 255.0f, sky[0], 2.0e-4f);
        assertEquals(209.0f / 255.0f, sky[1], 2.0e-4f);
        assertEquals(1.0f, sky[2], 2.0e-4f);
    }

    @Test
    void linearHistoryClampWindowAndMixMatchTheC11ShaderContract() {
        // Within the relative HDR window: plain 0.65 history mix.
        assertEquals(1.065f, PathTraceToneMap.accumulateHistoryLinear(1.0f, 1.10f), 1.0e-6f);
        // Above hi = current*1.25+0.02: history clamps to 1.27 before mixing.
        assertEquals(1.1755f, PathTraceToneMap.accumulateHistoryLinear(1.0f, 9.0f), 1.0e-6f);
        // Below lo = current*0.75-0.02: history clamps to 0.73 before mixing.
        assertEquals(0.8245f, PathTraceToneMap.accumulateHistoryLinear(1.0f, 0.0f), 1.0e-6f);
        // Low current clamps lo to zero, hi = 0.0325, then 0.65 mix.
        assertEquals(0.024625f, PathTraceToneMap.accumulateHistoryLinear(0.01f, 1.0f), 1.0e-6f);
        // NaN current becomes zero; history clamps to hi=0.02 then mixes 0.65 -> 0.013.
        assertEquals(0.013f, PathTraceToneMap.accumulateHistoryLinear(Float.NaN, 1.0f), 1.0e-6f);
        assertEquals(0.0f, PathTraceToneMap.accumulateHistoryLinear(-2.0f, Float.NaN), 0.0f);
        assertEquals(PathTraceToneMap.HISTORY_MIX, 0.65f, 0.0f);
    }
}
