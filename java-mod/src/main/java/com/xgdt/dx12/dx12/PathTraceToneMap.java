package com.xgdt.dx12.dx12;

/**
 * Pure final-display transfer contract for the opt-in path-trace preview composite.
 *
 * <p>The Stage-B/C display-space guided multiplier is replaced by: sRGB-decode the hybrid carrier
 * to linear light, apply the path-trace diffuse gain / coloured tint / linear ambient fill /
 * path specular evidence in linear, expose once, ACES-fit tone-map, then sRGB-encode. HLSL mirrors
 * these constants and formulas in {@code Dx12PathTracePass.COMPOSITE_PS}. The existing preview
 * history remains a post-tonemap display-space stabilizer; RR is still the per-signal linear
 * temporal filter (this helper does not add NRC retraining).
 */
public final class PathTraceToneMap {
    /** Linear exposure applied before the ACES fit (calibrated to preserve Stage-C midtone luma). */
    public static final float EXPOSURE = 0.65f;
    /** Linear sky fill base and indirect-diffuse-driven term. */
    public static final float AMBIENT_BASE = 0.018f;
    public static final float AMBIENT_INDIRECT = 0.045f;
    /** Linear specular highlight evidence scale. */
    public static final float SPECULAR_SCALE = 0.20f;
    /** Linear-HDR preview-history relative clamp/mix constants mirrored in COMPOSITE_HISTORY_PS. */
    public static final float HISTORY_MIX = 0.65f;
    public static final float HISTORY_LO_FACTOR = 0.75f;
    public static final float HISTORY_HI_FACTOR = 1.25f;
    public static final float HISTORY_WINDOW_BIAS = 0.02f;

    private PathTraceToneMap() {
    }

    public static float srgbToLinear(float c) {
        c = clamp01(c);
        return c <= 0.04045f ? c / 12.92f : (float) Math.pow((c + 0.055f) / 1.055f, 2.4);
    }

    public static float linearToSrgb(float c) {
        c = clamp01(c);
        return c <= 0.0031308f
            ? 12.92f * c
            : (float) (1.055 * Math.pow(c, 1.0 / 2.4) - 0.055);
    }

    /** Narkowicz ACES fitted curve (same constants as the HLSL mirror). */
    public static float acesFitted(float x) {
        if (!(x > 0.0f)) {
            return 0.0f;
        }
        float numerator = x * (2.51f * x + 0.03f);
        float denominator = x * (2.43f * x + 0.59f) + 0.14f;
        return clamp01(numerator / denominator);
    }

    /** Apply exposure, ACES fit and sRGB encode to a linear-light RGB triple. */
    public static float[] finish(float linearR, float linearG, float linearB) {
        return new float[] {
            linearToSrgb(acesFitted(Math.max(0.0f, linearR) * EXPOSURE)),
            linearToSrgb(acesFitted(Math.max(0.0f, linearG) * EXPOSURE)),
            linearToSrgb(acesFitted(Math.max(0.0f, linearB) * EXPOSURE))
        };
    }

    /**
     * One channel of the C11 linear-HDR preview-history clamp/mix over the post-RR guided
     * composite: {@code lerp(current, clamp(history, lo, hi), 0.65)} with
     * {@code lo = current*0.75 - 0.02}, {@code hi = current*1.25 + 0.02}, floored at zero.
     * This is a stabilizer over the guided composite, not a separate per-signal HDR accumulator.
     */
    public static float accumulateHistoryLinear(float current, float history) {
        float c = Math.max(0.0f, Float.isFinite(current) ? current : 0.0f);
        float h = Math.max(0.0f, Float.isFinite(history) ? history : 0.0f);
        float lo = Math.max(0.0f, c * HISTORY_LO_FACTOR - HISTORY_WINDOW_BIAS);
        float hi = c * HISTORY_HI_FACTOR + HISTORY_WINDOW_BIAS;
        float clamped = Math.max(lo, Math.min(hi, h));
        return c + (clamped - c) * HISTORY_MIX;
    }

    private static float clamp01(float value) {
        if (Float.isNaN(value)) {
            return 0.0f;
        }
        return Math.max(0.0f, Math.min(1.0f, value));
    }
}
