package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.awt.image.BufferedImage;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import javax.imageio.ImageIO;
import org.junit.jupiter.api.Test;

/**
 * Deterministic contract test for per-block LabPBR 1.3 {@code _s} decoding and flag packing.
 *
 * <p>The committed fixture is a 2x2 RGBA PNG with known texels: R=204 on every texel, G=255 on
 * three texels and 0 on the fourth, B=128 everywhere, A=255. Under LabPBR 1.3 that decodes to
 * roughness 0.04 ((1 - 204/255)^2), metalness 0.75 (fraction with G >= 230) and emissive 0
 * (A=255 is the ignore sentinel; B=128 is subsurface scattering, never emission). Alpha is
 * emissive, not opacity: the other tests cover A=100, A=254 and A=0.
 */
final class LabPbrSidecarTest {
    private static final int PIXEL_A = argb(100, 204, 255, 128);
    private static final int PIXEL_B = argb(100, 204, 0, 128);

    @Test
    void knownArgbTexelsDecodeLabPbr13RoughnessMetalnessAndEmissive() {
        int[] pixels = {PIXEL_A, PIXEL_A, PIXEL_A, PIXEL_B};
        float[] pbr = LabPbrSidecar.average(pixels, 2, 2);
        assertNotNull(pbr);
        assertEquals(0.04f, pbr[0], 1.0e-6f,
            "roughness = mean(clamp((1 - R/255)^2, 0.04, 1))");
        assertEquals(0.75f, pbr[1], 1.0e-6f,
            "metalness = fraction of texels with G in the LabPBR metal range 230..255");
        assertEquals(100.0f / 255.0f, pbr[2], 1.0e-6f,
            "emissive = mean(A/255) for A 1..254; B=128 is not emissive");
    }

    @Test
    void committedPngFixtureDecodesWithLabPbr13Semantics() throws Exception {
        try (InputStream in = getClass().getResourceAsStream(
                "/com/xgdt/dx12/dx12/fixtures/labpbr_s_known.png")) {
            assertNotNull(in, "missing labpbr_s_known.png fixture");
            BufferedImage img = ImageIO.read(in);
            assertNotNull(img, "fixture must be a readable PNG");
            assertEquals(2, img.getWidth());
            assertEquals(2, img.getHeight());
            int[] pixels = img.getRGB(0, 0, img.getWidth(), img.getHeight(), null, 0, img.getWidth());
            float[] pbr = LabPbrSidecar.average(pixels, img.getWidth(), img.getHeight());
            assertNotNull(pbr);
            assertEquals(0.04f, pbr[0], 1.0e-6f, "R=204 -> (1 - 204/255)^2 = 0.04");
            assertEquals(0.75f, pbr[1], 1.0e-6f, "3 of 4 texels have G=255 (metal)");
            assertEquals(0.0f, pbr[2], 1.0e-6f,
                "A=255 is the LabPBR ignore sentinel and B=128 is subsurface, not emission");
        }
    }

    @Test
    void alphaIsLinearEmissiveNotOpacityAnd255IsIgnored() {
        int[] alpha0 = fill(4, argb(0, 204, 128, 128));
        float[] pbr0 = LabPbrSidecar.average(alpha0, 2, 2);
        assertNotNull(pbr0, "alpha=0 is valid neutral data, not a transparent frame");
        assertEquals(0.04f, pbr0[0], 1.0e-6f);
        assertEquals(0.0f, pbr0[1], 1.0e-6f);
        assertEquals(0.0f, pbr0[2], 1.0e-6f);

        int[] alpha100 = fill(4, argb(100, 204, 128, 128));
        float[] pbr100 = LabPbrSidecar.average(alpha100, 2, 2);
        assertNotNull(pbr100);
        assertEquals(100.0f / 255.0f, pbr100[2], 1.0e-6f,
            "A=100 gives emissive 100/255, not an opacity weight");
        assertEquals(pbr0[0], pbr100[0], 0.0f, "alpha must not weight roughness");
        assertEquals(pbr0[1], pbr100[1], 0.0f, "alpha must not weight metalness");

        float[] pbr254 = LabPbrSidecar.average(fill(4, argb(254, 204, 128, 128)), 2, 2);
        assertNotNull(pbr254);
        assertEquals(254.0f / 255.0f, pbr254[2], 1.0e-6f);

        float[] pbr255 = LabPbrSidecar.average(fill(4, argb(255, 204, 128, 128)), 2, 2);
        assertNotNull(pbr255);
        assertEquals(0.0f, pbr255[2], 1.0e-6f,
            "A=255 is ignored/no emission, not full-white emission");
        assertEquals(pbr0[0], pbr255[0], 0.0f, "alpha sentinel must not weight roughness");
        assertEquals(pbr0[1], pbr255[1], 0.0f, "alpha sentinel must not weight metalness");

        float[] mixed = LabPbrSidecar.average(new int[] {
            argb(0, 204, 128, 128), argb(100, 204, 128, 128)
        }, 2, 1);
        assertNotNull(mixed);
        assertEquals(50.0f / 255.0f, mixed[2], 1.0e-6f,
            "emissive is the equal-weight mean of per-texel A/255");
    }

    @Test
    void blueIsPorosityOrSubsurfaceAndNeverTriggersEmission() {
        int[] blues = {
            argb(0, 42, 128, 64), argb(0, 42, 128, 128),
            argb(0, 42, 128, 255), argb(0, 42, 128, 0)
        };
        float[] pbr = LabPbrSidecar.average(blues, 2, 2);
        assertNotNull(pbr);
        assertEquals(0.0f, pbr[2], 1.0e-6f, "B is never read as emission");
        assertEquals(0.0f, pbr[1], 1.0e-6f, "G=128 is dielectric, not metal");
        assertEquals(LabPbrAtlas.decodeRoughness(42), pbr[0], 1.0e-6f);

        float[] withB255 = LabPbrSidecar.average(fill(4, argb(100, 42, 128, 255)), 2, 2);
        float[] withB0 = LabPbrSidecar.average(fill(4, argb(100, 42, 128, 0)), 2, 2);
        assertNotNull(withB255);
        assertNotNull(withB0);
        assertEquals(100.0f / 255.0f, withB255[2], 1.0e-6f,
            "emission comes from A=100 even when B=255 (subsurface)");
        assertEquals(withB0[0], withB255[0], 0.0f, "B must not change roughness");
        assertEquals(withB0[1], withB255[1], 0.0f, "B must not change metalness");
        assertEquals(withB0[2], withB255[2], 0.0f, "B must not change emissive");
    }

    @Test
    void greenThresholdAt230SelectsMetalAndAveragesTheMetalFraction() {
        float[] g229 = LabPbrSidecar.average(fill(4, argb(0, 42, 229, 0)), 2, 2);
        float[] g230 = LabPbrSidecar.average(fill(4, argb(0, 42, 230, 0)), 2, 2);
        float[] g255 = LabPbrSidecar.average(fill(4, argb(0, 42, 255, 0)), 2, 2);
        assertNotNull(g229);
        assertNotNull(g230);
        assertNotNull(g255);
        assertEquals(0.0f, g229[1], 1.0e-6f, "G=229 is still dielectric F0, not metal");
        assertEquals(1.0f, g230[1], 1.0e-6f, "G=230 is the first LabPBR predefined metal");
        assertEquals(1.0f, g255[1], 1.0e-6f, "G=255 is a custom metal");

        float[] mixed = LabPbrSidecar.average(new int[] {
            argb(0, 42, 229, 0), argb(0, 42, 230, 0),
            argb(0, 42, 254, 0), argb(0, 42, 255, 0)
        }, 2, 2);
        assertNotNull(mixed);
        assertEquals(0.75f, mixed[1], 1.0e-6f,
            "metalness is the fraction of texels with G >= 230, not mean(G/255)");
    }

    @Test
    void neutralSidecarMatchesPerTexelNeutralFillAndPacksToCode178() {
        float[] pbr = LabPbrSidecar.average(fill(4, LabPbrAtlas.NEUTRAL_SPECULAR), 2, 2);
        assertNotNull(pbr, "neutral fill (42,128,0,0) is valid data even though alpha=0");
        assertEquals(LabPbrAtlas.decodeRoughness(42), pbr[0], 1.0e-6f,
            "R=42 -> (1 - 42/255)^2 = 0.6977, matching the per-texel atlas");
        assertEquals(0.0f, pbr[1], 1.0e-6f, "G=128 is dielectric, not metal");
        assertEquals(0.0f, pbr[2], 1.0e-6f, "A=0 is no emission");
        assertTrue(pbr[0] >= 0.69f && pbr[0] <= 0.71f, "neutral roughness stays ~0.70");

        int flags = LabPbrSidecar.packFlags(0, pbr[0], pbr[1], pbr[2]);
        assertEquals(178, (flags >>> 8) & 0xFF, "0.6977 * 255 rounds to code 178");
        assertEquals(0, (flags >>> 16) & 0xF, "neutral non-metal");
        assertEquals(0, (flags >>> 20) & 0xFF, "neutral no emission");
        assertEquals(178 / 255.0f, LabPbrSidecar.decodeRoughness(flags), 1.0e-6f);
        assertEquals(LabPbrAtlas.decodeDielectricF0(128), 128.0f / 255.0f * 0.08f, 1.0e-7f,
            "per-texel neutral dielectric F0 is ~0.0402 (not stored by the block-average flags)");
    }

    @Test
    void packingRoundTripsWithinQuantisationBoundsAndPreservesLowFlags() {
        int low = 0x0F;
        int flags = LabPbrSidecar.packFlags(low, 0.20f, 0.75f, 128.0f / 255.0f);
        assertEquals(low, flags & 0xFF, "normal/specular/glass/foliage bits stay intact");
        assertEquals(51, (flags >>> 8) & 0xFF, "0.20 * 255 rounds to 51");
        assertEquals(11, (flags >>> 16) & 0xF, "0.75 * 15 rounds to 11");
        assertEquals(128, (flags >>> 20) & 0xFF);
        assertEquals(51 / 255.0f, LabPbrSidecar.decodeRoughness(flags), 1.0e-6f);
        assertEquals(11 / 15.0f, LabPbrSidecar.decodeMetalness(flags), 1.0e-6f);
        assertEquals(128 / 255.0f, LabPbrSidecar.decodeEmissive(flags), 1.0e-6f);
    }

    @Test
    void packingClampsOutOfRangeAndNaNInputsIntoTheEncodedFields() {
        int low = LabPbrSidecar.packFlags(0x1FF, -12.0f, 9.0f, 5.0f);
        assertEquals(0xFF, low & 0xFF);
        assertEquals(LabPbrSidecar.roughnessCode(LabPbrSidecar.MIN_ROUGHNESS),
            (low >>> 8) & 0xFF);
        assertEquals(15, (low >>> 16) & 0xF);
        assertEquals(255, (low >>> 20) & 0xFF);
        assertTrue(LabPbrSidecar.decodeRoughness(low) >= LabPbrSidecar.MIN_ROUGHNESS);
        assertTrue(LabPbrSidecar.decodeRoughness(low) <= 1.0f);
        assertTrue(LabPbrSidecar.decodeMetalness(low) <= 1.0f);
        assertTrue(LabPbrSidecar.decodeEmissive(low) <= 1.0f);

        int nan = LabPbrSidecar.packFlags(0, Float.NaN, Float.NaN, Float.NaN);
        assertEquals(LabPbrSidecar.roughnessCode(LabPbrSidecar.MIN_ROUGHNESS),
            (nan >>> 8) & 0xFF, "NaN roughness falls to the lower bound");
        assertEquals(0, (nan >>> 16) & 0xF);
        assertEquals(0, (nan >>> 20) & 0xFF);

        int high = LabPbrSidecar.packFlags(0, 99.0f, 99.0f, 99.0f);
        assertEquals(LabPbrSidecar.roughnessCode(LabPbrSidecar.MAX_ROUGHNESS),
            (high >>> 8) & 0xFF);
        assertEquals(15, (high >>> 16) & 0xF);
        assertEquals(255, (high >>> 20) & 0xFF);
    }

    @Test
    void zeroRoughnessCodeFallsBackToTheDefaultInTheDecoder() {
        assertEquals(LabPbrSidecar.DEFAULT_ROUGHNESS, LabPbrSidecar.decodeRoughness(0), 0.0f);
        assertEquals(0.0f, LabPbrSidecar.decodeMetalness(0), 0.0f);
        assertEquals(0.0f, LabPbrSidecar.decodeEmissive(0), 0.0f);
    }

    @Test
    void invalidInputsReturnNull() {
        assertNull(LabPbrSidecar.average(null, 2, 2));
        assertNull(LabPbrSidecar.average(new int[4], 0, 2));
        assertNull(LabPbrSidecar.average(new int[4], 2, 0));
        assertNull(LabPbrSidecar.average(new int[3], 2, 2));
    }

    @Test
    void allZeroAlphaFrameIsValidAndAlphaDoesNotChangeRoughnessOrMetalness() {
        float[] zero = LabPbrSidecar.average(fill(4, argb(0, 0, 0, 0)), 2, 2);
        assertNotNull(zero, "A=0 is 'no emission', not 'transparent'");
        assertEquals(LabPbrSidecar.MAX_ROUGHNESS, zero[0], 1.0e-6f,
            "R=0 -> roughness 1.0, clamped to the 8-bit field maximum 0.97");
        assertEquals(0.0f, zero[1], 1.0e-6f);
        assertEquals(0.0f, zero[2], 1.0e-6f);

        float[] sentinel = LabPbrSidecar.average(fill(4, argb(255, 0, 0, 0)), 2, 2);
        assertNotNull(sentinel);
        assertEquals(zero[0], sentinel[0], 0.0f);
        assertEquals(zero[1], sentinel[1], 0.0f);
        assertEquals(zero[2], sentinel[2], 0.0f);
    }

    @Test
    void averageUsesEqualTexelWeightsAndAnimatedStripsUseOnlyTheFirstFrame() {
        int smoothMetalEmissive = argb(254, 255, 230, 255);
        int roughDielectricDark = argb(0, 0, 229, 255);
        float[] mean = LabPbrSidecar.average(
            new int[] {smoothMetalEmissive, roughDielectricDark}, 2, 1);
        assertNotNull(mean);
        assertEquals((0.04f + 1.0f) / 2.0f, mean[0], 1.0e-6f,
            "roughness is the equal-weight mean of per-texel (1 - R/255)^2");
        assertEquals(0.5f, mean[1], 1.0e-6f, "one of two texels is metal");
        assertEquals((254.0f / 255.0f) / 2.0f, mean[2], 1.0e-6f,
            "alpha is emissive data, so both texels contribute equally");

        // 2x4 vertical strip: first 2x2 frame is smooth/non-metal/non-emissive (with B=255
        // subsurface, which must not trigger emission); the second frame is the opposite.
        int first = argb(0, 255, 0, 255);
        int second = argb(254, 0, 230, 255);
        int[] strip = {first, first, first, first, second, second, second, second};
        float[] pbr = LabPbrSidecar.average(strip, 2, 4);
        assertNotNull(pbr);
        assertEquals(0.04f, pbr[0], 1.0e-6f);
        assertEquals(0.0f, pbr[1], 1.0e-6f);
        assertEquals(0.0f, pbr[2], 1.0e-6f);
    }

    @Test
    void pngRoundTripWithAlpha100DecodesEmissiveWithoutOpacityWeighting() throws Exception {
        BufferedImage img = new BufferedImage(2, 2, BufferedImage.TYPE_INT_ARGB);
        final int pixel = argb(100, 204, 128, 128);
        for (int y = 0; y < 2; y++) {
            for (int x = 0; x < 2; x++) {
                img.setRGB(x, y, pixel);
            }
        }
        ByteArrayOutputStream encoded = new ByteArrayOutputStream();
        assertTrue(ImageIO.write(img, "png", encoded), "JDK PNG writer must be available");
        BufferedImage decoded;
        try (InputStream in = new ByteArrayInputStream(encoded.toByteArray())) {
            decoded = ImageIO.read(in);
        }
        assertNotNull(decoded, "synthetic PNG must decode");
        int[] pixels = decoded.getRGB(0, 0, 2, 2, null, 0, 2);
        float[] pbr = LabPbrSidecar.average(pixels, 2, 2);
        assertNotNull(pbr);
        assertEquals(0.04f, pbr[0], 1.0e-6f);
        assertEquals(0.0f, pbr[1], 1.0e-6f, "G=128 is dielectric");
        assertEquals(100.0f / 255.0f, pbr[2], 1.0e-6f,
            "A=100 survives the PNG round trip as LabPBR emission");
    }

    private static int[] fill(int count, int pixel) {
        int[] pixels = new int[count];
        java.util.Arrays.fill(pixels, pixel);
        return pixels;
    }

    private static int argb(int a, int r, int g, int b) {
        return (a << 24) | (r << 16) | (g << 8) | b;
    }
}
