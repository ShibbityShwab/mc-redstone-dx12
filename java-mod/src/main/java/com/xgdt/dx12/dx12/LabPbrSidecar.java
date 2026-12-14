package com.xgdt.dx12.dx12;

/**
 * Pure, deterministic decode/pack contract for the per-block LabPBR {@code _s} averages.
 *
 * <p>Kept free of Minecraft/AWT types so it can be unit-tested from synthetic pixels or a tiny
 * fixture PNG. {@link BlockMaterialLibrary} feeds it the first frame's ARGB pixels and packs the
 * result into the existing material flags word:
 * bits 8..15 roughness, 16..19 metalness, 20..27 emissive. Zero roughness code means "not
 * captured" (the ray shader keeps the default); valid roughness codes are 10..247 because the
 * decoded value is clamped to [0.04, 0.97].
 */
public final class LabPbrSidecar {
    /** Default roughness for rows without a captured LabPBR _s sidecar. */
    public static final float DEFAULT_ROUGHNESS = 0.70f;
    /** Lower/upper bounds for the captured roughness average. */
    public static final float MIN_ROUGHNESS = 0.04f;
    public static final float MAX_ROUGHNESS = 0.97f;
    /** Shader-side emission multiplier (kept here for the contract test). */
    public static final float EMISSIVE_RADIANCE_SCALE = 4.0f;

    private static final float[] NO_PBR = {DEFAULT_ROUGHNESS, 0.0f, 0.0f};

    private LabPbrSidecar() {
    }

    /**
     * Average a LabPBR _s first frame into {roughness, metalness, emissive}.
     *
     * <p>R = perceptual smoothness (roughness = 1 - R/255), G = metalness/F0 mask, B = emissive
     * mask. Alpha weights each texel and fully transparent texels are ignored. Animated vertical
     * strips use the first width x width frame, matching the base-texture decode. Returns null for
     * invalid input or a fully transparent frame.
     */
    public static float[] average(int[] argb, int width, int height) {
        if (argb == null || width <= 0 || height <= 0 || argb.length < width * height) {
            return null;
        }
        final int frameH = (height > width * 3 / 2 && height % width == 0) ? width : height;
        final int step = Math.max(1, Math.max(width, frameH) / 64);
        double smooth = 0.0;
        double metal = 0.0;
        double emissive = 0.0;
        double weight = 0.0;
        for (int y = 0; y < frameH; y += step) {
            for (int x = 0; x < width; x += step) {
                int pixel = argb[y * width + x];
                int a = (pixel >>> 24) & 0xFF;
                if (a < 8) {
                    continue;
                }
                double wgt = a / 255.0;
                smooth += (((pixel >>> 16) & 0xFF) / 255.0) * wgt;
                metal += (((pixel >>> 8) & 0xFF) / 255.0) * wgt;
                emissive += ((pixel & 0xFF) / 255.0) * wgt;
                weight += wgt;
            }
        }
        if (!(weight > 1e-9)) {
            return null;
        }
        return new float[] {
            clamp(1.0f - (float) (smooth / weight), MIN_ROUGHNESS, MAX_ROUGHNESS),
            clamp((float) (metal / weight), 0.0f, 1.0f),
            clamp((float) (emissive / weight), 0.0f, 1.0f)
        };
    }

    /** Pack a decoded PBR triple plus existing low-bit sidecar flags into one int. */
    public static int packFlags(int lowBits, float roughness, float metalness, float emissive) {
        return (lowBits & 0xFF)
            | (roughnessCode(roughness) << 8)
            | (metalnessCode(metalness) << 16)
            | (emissiveCode(emissive) << 20);
    }

    public static int roughnessCode(float roughness) {
        return Math.round(clamp(roughness, MIN_ROUGHNESS, MAX_ROUGHNESS) * 255.0f) & 0xFF;
    }

    public static int metalnessCode(float metalness) {
        return Math.round(clamp(metalness, 0.0f, 1.0f) * 15.0f) & 0xF;
    }

    public static int emissiveCode(float emissive) {
        return Math.round(clamp(emissive, 0.0f, 1.0f) * 255.0f) & 0xFF;
    }

    /** Shader-equivalent decoders (zero roughness code falls back to the default). */
    public static float decodeRoughness(int flags) {
        int code = (flags >>> 8) & 0xFF;
        return code == 0 ? DEFAULT_ROUGHNESS : clamp(code / 255.0f, MIN_ROUGHNESS, 1.0f);
    }

    public static float decodeMetalness(int flags) {
        return ((flags >>> 16) & 0xF) / 15.0f;
    }

    public static float decodeEmissive(int flags) {
        return ((flags >>> 20) & 0xFF) / 255.0f;
    }

    /** Default triple used when a row has no readable _s sidecar. */
    public static float[] defaults() {
        return NO_PBR.clone();
    }

    private static float clamp(float value, float lo, float hi) {
        if (Float.isNaN(value)) {
            return lo;
        }
        return Math.max(lo, Math.min(hi, value));
    }
}
