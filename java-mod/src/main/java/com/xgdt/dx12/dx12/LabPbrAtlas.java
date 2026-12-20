package com.xgdt.dx12.dx12;

/**
 * Pure, deterministic CPU contract for the per-texel LabPBR {@code _s}/{@code _n} sidecar
 * atlases (P-020c). Kept free of Minecraft/AWT types so it can be unit-tested from synthetic
 * pixels.
 *
 * <p>The atlas is a tightly packed RGBA8 row-major image matching the stitched block atlas
 * ({@code 2048x2048}); each sprite's pixels are copied into its atlas rectangle
 * ({@code TextureAtlasSprite.getX()/getY()}, {@code SpriteContents.width()/height()}) at the
 * same coordinates the base-colour atlas uses. Unfilled texels hold the neutral values below.
 *
 * <p>Channel decode follows the LabPBR 1.3 standard and is mirrored byte-for-byte by the HLSL
 * in {@code rt_path_trace.hlsl} and the CPU test mirrors in {@code path_trace.rs}:
 * <ul>
 *   <li>{@code _s} R = perceptual smoothness, {@code roughness = (1 - R/255)^2} (clamped to
 *       {@code [0.04, 1]});</li>
 *   <li>{@code _s} G &lt; 230 = linear dielectric F0 in the 0..8% range ({@code G/255 * 0.08});
 *       G &gt;= 230 = LabPBR predefined/custom metal (F0 = albedo, no diffuse);</li>
 *   <li>{@code _s} B 0..64 = porosity, 65..255 = subsurface scattering (carried, not shaded yet);</li>
 *   <li>{@code _s} A = emissive 0..254 linear, 255 = ignored / no emission;</li>
 *   <li>{@code _n} RG = tangent-space normal XY (DirectX Y-down, -1..1), Z reconstructed as
 *       {@code sqrt(1 - x^2 - y^2)} (B is material AO, A is height).</li>
 * </ul>
 *
 * <p>Neutral fill: {@code _s} = (42, 128, 0, 0) which decodes to roughness ~0.697, dielectric
 * F0 ~0.0402, no metal, no emission, no porosity; {@code _n} = (128, 128, 255, 255) which is
 * the flat tangent-space normal with full AO. The legacy per-block average flags in
 * {@link LabPbrSidecar} keep their historical channel packing for the block-average fallback;
 * this class is the authoritative per-texel LabPBR 1.3 contract.
 */
public final class LabPbrAtlas {
    /** Stitched block-atlas width (Minecraft 26.4 {@code minecraft:blocks}). */
    public static final int ATLAS_WIDTH = 2048;
    /** Stitched block-atlas height. */
    public static final int ATLAS_HEIGHT = 2048;
    /** {@code LabPbrAtlasFlags.x} bit 0: {@code t12} specular/roughness sidecar atlas bound. */
    public static final int FLAG_SPECULAR = 1;
    /** {@code LabPbrAtlasFlags.x} bit 1: {@code t13} normal sidecar atlas bound. */
    public static final int FLAG_NORMAL = 2;
    /** Neutral {@code _s} texel that decodes to roughness ~0.70 and F0 ~0.04. */
    public static final int NEUTRAL_SPECULAR = rgba(42, 128, 0, 0);
    /** Neutral {@code _n} texel: flat tangent-space normal, full AO. */
    public static final int NEUTRAL_NORMAL = rgba(128, 128, 255, 255);
    /** Shader-side emission multiplier (shared with {@link LabPbrSidecar}). */
    public static final float EMISSIVE_RADIANCE_SCALE = 4.0f;

    private final int width;
    private final int height;
    private final byte[] specular;
    private final byte[] normal;
    private boolean hasSpecular;
    private boolean hasNormal;

    public LabPbrAtlas(int width, int height) {
        if (width <= 0 || height <= 0) {
            throw new IllegalArgumentException("atlas size must be positive: " + width + "x" + height);
        }
        this.width = width;
        this.height = height;
        this.specular = new byte[width * height * 4];
        this.normal = new byte[width * height * 4];
        fill(specular, NEUTRAL_SPECULAR);
        fill(normal, NEUTRAL_NORMAL);
    }

    /** The standard 2048x2048 stitched-atlas pair. */
    public static LabPbrAtlas standard() {
        return new LabPbrAtlas(ATLAS_WIDTH, ATLAS_HEIGHT);
    }

    public int width() {
        return width;
    }

    public int height() {
        return height;
    }

    /** Raw RGBA8 rows, top-left origin, {@code width * height * 4} bytes. */
    public byte[] specularBytes() {
        return specular;
    }

    /** Raw RGBA8 rows for the {@code _n} atlas. */
    public byte[] normalBytes() {
        return normal;
    }

    /**
     * Number of specular-atlas texels whose alpha byte is in {@code 1..254}, i.e. texels that
     * encode a LabPBR emissive value (alpha 255 is the ignore sentinel from real packs; alpha 0
     * is the neutral fill). A synthetic pack that writes emissive alpha must produce a
     * non-zero count here; the loader prints this count in its runtime summary so an empty
     * emission channel can be attributed to the atlas build or to a later stage.
     */
    public long emissiveTexelCount() {
        return alphaByteCount(1, 254);
    }

    /** Number of specular-atlas texels whose alpha byte is the 255 ignore sentinel. */
    public long emissiveSentinelTexelCount() {
        return alphaByteCount(255, 255);
    }

    private long alphaByteCount(int lo, int hi) {
        long count = 0L;
        for (int i = 3; i < specular.length; i += 4) {
            final int a = specular[i] & 0xFF;
            if (a >= lo && a <= hi) {
                count++;
            }
        }
        return count;
    }

    public boolean hasSpecular() {
        return hasSpecular;
    }

    public boolean hasNormal() {
        return hasNormal;
    }

    /** Bound flags for {@code LabPbrAtlasFlags.x} (bit 0 = {@code _s}, bit 1 = {@code _n}). */
    public int flags() {
        return (hasSpecular ? FLAG_SPECULAR : 0) | (hasNormal ? FLAG_NORMAL : 0);
    }

    /** Copy an ARGB {@code _s} image into the atlas rect {@code (dx,dy,dw,dh)} (nearest scale). */
    public void blitSpecular(int dx, int dy, int dw, int dh, int[] argb, int srcW, int srcH) {
        if (blit(specular, dx, dy, dw, dh, argb, srcW, srcH)) {
            hasSpecular = true;
        }
    }

    /** Copy an ARGB {@code _n} image into the atlas rect {@code (dx,dy,dw,dh)} (nearest scale). */
    public void blitNormal(int dx, int dy, int dw, int dh, int[] argb, int srcW, int srcH) {
        if (blit(normal, dx, dy, dw, dh, argb, srcW, srcH)) {
            hasNormal = true;
        }
    }

    private boolean blit(byte[] dst, int dx, int dy, int dw, int dh, int[] argb, int srcW,
                         int srcH) {
        if (argb == null || dw <= 0 || dh <= 0 || srcW <= 0 || srcH <= 0
            || argb.length < srcW * srcH) {
            return false;
        }
        // Animated LabPBR sidecars are vertical strips: use the first width x width frame,
        // matching the base-texture decode in LabPbrSidecar.average.
        final int frameH = (srcH > srcW * 3 / 2 && srcH % srcW == 0) ? srcW : srcH;
        for (int y = 0; y < dh; y++) {
            final int ty = dy + y;
            if (ty < 0 || ty >= height) {
                continue;
            }
            final int sy = (int) (((long) y * frameH) / dh);
            for (int x = 0; x < dw; x++) {
                final int tx = dx + x;
                if (tx < 0 || tx >= width) {
                    continue;
                }
                final int sx = (int) (((long) x * srcW) / dw);
                final int pixel = argb[sy * srcW + sx];
                final int offset = (ty * width + tx) * 4;
                dst[offset] = (byte) ((pixel >>> 16) & 0xFF);
                dst[offset + 1] = (byte) ((pixel >>> 8) & 0xFF);
                dst[offset + 2] = (byte) (pixel & 0xFF);
                dst[offset + 3] = (byte) ((pixel >>> 24) & 0xFF);
            }
        }
        return true;
    }

    /** ARGB pixel at {@code (x,y)} of the {@code _s} atlas (for tests/diagnostics). */
    public int specularPixel(int x, int y) {
        return pixel(specular, x, y);
    }

    /** ARGB pixel at {@code (x,y)} of the {@code _n} atlas (for tests/diagnostics). */
    public int normalPixel(int x, int y) {
        return pixel(normal, x, y);
    }

    private int pixel(byte[] data, int x, int y) {
        if (x < 0 || y < 0 || x >= width || y >= height) {
            throw new IndexOutOfBoundsException(x + "," + y);
        }
        final int offset = (y * width + x) * 4;
        final int r = data[offset] & 0xFF;
        final int g = data[offset + 1] & 0xFF;
        final int b = data[offset + 2] & 0xFF;
        final int a = data[offset + 3] & 0xFF;
        return (a << 24) | (r << 16) | (g << 8) | b;
    }

    /** LabPBR 1.3 red-channel decode: perceptual smoothness byte -> linear roughness. */
    public static float decodeRoughness(int smoothnessByte) {
        final float s = clampByte(smoothnessByte) / 255.0f;
        return clamp((1.0f - s) * (1.0f - s), 0.04f, 1.0f);
    }

    /** LabPBR 1.3 green-channel decode: dielectric F0 (0 for the metal range 230..255). */
    public static float decodeDielectricF0(int greenByte) {
        return greenByte >= 230 ? 0.0f : (clampByte(greenByte) / 255.0f) * 0.08f;
    }

    /** LabPBR 1.3 green-channel metal test (230..255 predefined/custom metals). */
    public static boolean isMetal(int greenByte) {
        return greenByte >= 230;
    }

    /** LabPBR 1.3 alpha-channel decode: 0..254 linear emissive, 255 = ignored/no emission. */
    public static float decodeEmissive(int alphaByte) {
        return alphaByte >= 255 ? 0.0f : clampByte(alphaByte) / 255.0f;
    }

    /** LabPBR 1.3 blue-channel decode: 0..64 = porosity 0..1, otherwise 0. */
    public static float decodePorosity(int blueByte) {
        return blueByte <= 64 ? clampByte(blueByte) / 64.0f : 0.0f;
    }

    /** LabPBR 1.3 blue-channel decode: 65..255 = subsurface scattering 0..1, otherwise 0. */
    public static float decodeSubsurfaceScattering(int blueByte) {
        return blueByte <= 64 ? 0.0f : clampByte(blueByte - 65) / 190.0f;
    }

    /** Round-trip helper used by tests: ARGB int for RGBA bytes. */
    public static int rgba(int r, int g, int b, int a) {
        return ((a & 0xFF) << 24) | ((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (b & 0xFF);
    }

    private static void fill(byte[] data, int argb) {
        final byte r = (byte) ((argb >>> 16) & 0xFF);
        final byte g = (byte) ((argb >>> 8) & 0xFF);
        final byte b = (byte) (argb & 0xFF);
        final byte a = (byte) ((argb >>> 24) & 0xFF);
        for (int i = 0; i + 3 < data.length; i += 4) {
            data[i] = r;
            data[i + 1] = g;
            data[i + 2] = b;
            data[i + 3] = a;
        }
    }

    private static float clampByte(int value) {
        return Math.max(0, Math.min(255, value));
    }

    private static float clamp(float value, float lo, float hi) {
        if (Float.isNaN(value)) {
            return lo;
        }
        return Math.max(lo, Math.min(hi, value));
    }
}
