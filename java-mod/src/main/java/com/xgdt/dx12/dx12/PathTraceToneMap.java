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

    private static float clamp01(float value) {
        if (Float.isNaN(value)) {
            return 0.0f;
        }
        return Math.max(0.0f, Math.min(1.0f, value));
    }
}
