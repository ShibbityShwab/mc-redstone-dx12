package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.awt.image.BufferedImage;
import java.io.InputStream;
import javax.imageio.ImageIO;
import org.junit.jupiter.api.Test;

/**
 * Deterministic contract test for per-block LabPBR _s decoding and flag packing.
 *
 * <p>The committed fixture is a 2x2 RGBA PNG with known texels: R=204 on every texel, G=255 on
 * three texels and 0 on the fourth, B=128 everywhere, A=255. The installed game pack in the
 * current showroom world has no _s sidecars, so this test is the evidence that the decode path
 * itself is exercised for nonzero R, G and B values.
 */
final class LabPbrSidecarTest {
    private static final int PIXEL_A = argb(255, 204, 255, 128);
    private static final int PIXEL_B = argb(255, 204, 0, 128);

    @Test
    void knownArgbTexelsDecodeRoughnessMetalnessAndEmissive() {
        int[] pixels = {PIXEL_A, PIXEL_A, PIXEL_A, PIXEL_B};
        float[] pbr = LabPbrSidecar.average(pixels, 2, 2);
        assertNotNull(pbr);
        assertEquals(0.20f, pbr[0], 1.0e-6f, "roughness = 1 - mean(R/255)");
        assertEquals(0.75f, pbr[1], 1.0e-6f, "metalness = mean(G/255)");
        assertEquals(128.0f / 255.0f, pbr[2], 1.0e-6f, "emissive = mean(B/255)");
    }

    @Test
    void committedPngFixtureDecodesThroughTheSamePathAsResourceSidecars() throws Exception {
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
            assertEquals(0.20f, pbr[0], 1.0e-6f);
            assertEquals(0.75f, pbr[1], 1.0e-6f);
            assertEquals(128.0f / 255.0f, pbr[2], 1.0e-6f);
        }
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
    void invalidInputsAndFullyTransparentFramesReturnNull() {
        assertNull(LabPbrSidecar.average(null, 2, 2));
        assertNull(LabPbrSidecar.average(new int[4], 0, 2));
        assertNull(LabPbrSidecar.average(new int[4], 2, 0));
        assertNull(LabPbrSidecar.average(new int[3], 2, 2));
        assertNull(LabPbrSidecar.average(new int[] {argb(0, 204, 255, 128)}, 1, 1));
    }

    @Test
    void alphaWeightsTexelsAndAnimatedStripsUseOnlyTheFirstFrame() {
        int halfAlpha = argb(128, 0, 0, 255);
        int opaque = argb(255, 255, 0, 0);
        float[] weighted = LabPbrSidecar.average(new int[] {opaque, halfAlpha}, 2, 1);
        assertNotNull(weighted);
        final double halfWeight = 128.0 / 255.0;
        final double totalWeight = 1.0 + halfWeight;
        assertEquals((float) (1.0 - 1.0 / totalWeight), weighted[0], 1.0e-5f);
        assertEquals(0.0f, weighted[1], 1.0e-6f);
        assertEquals((float) (halfWeight / totalWeight), weighted[2], 1.0e-5f);

        // 2x4 vertical strip: first 2x2 frame is all smooth/non-metal/non-emissive; the second
        // frame is the opposite. The decode must read only rows 0..1.
        int first = argb(255, 255, 0, 0);
        int second = argb(255, 0, 255, 255);
        int[] strip = {first, first, first, first, second, second, second, second};
        float[] pbr = LabPbrSidecar.average(strip, 2, 4);
        assertNotNull(pbr);
        assertEquals(LabPbrSidecar.MIN_ROUGHNESS, pbr[0], 1.0e-6f);
        assertEquals(0.0f, pbr[1], 1.0e-6f);
        assertEquals(0.0f, pbr[2], 1.0e-6f);
    }

    private static int argb(int a, int r, int g, int b) {
        return (a << 24) | (r << 16) | (g << 8) | b;
    }
}
