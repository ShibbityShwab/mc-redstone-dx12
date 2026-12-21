package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/**
 * Deterministic CPU tests for the per-texel LabPBR sidecar atlas builder (P-020c): pixel
 * placement, neutral fill, nearest scaling, animated first-frame selection, flags and the
 * LabPBR 1.3 channel decode mirrored by native/HLSL.
 */
final class LabPbrAtlasTest {
    @Test
    void freshAtlasIsNeutralAndUnbound() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 4);
        assertEquals(0, atlas.flags());
        assertFalse(atlas.hasSpecular());
        assertFalse(atlas.hasNormal());
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 0));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(7, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(7, 3));
        assertEquals(8 * 4 * 4, atlas.specularBytes().length);
        // Neutral fill decodes to the default material the shader uses without sidecars.
        int r = 42;
        int g = 128;
        assertTrue(Math.abs(LabPbrAtlas.decodeRoughness(r) - 0.70f) < 0.01f);
        assertTrue(Math.abs(LabPbrAtlas.decodeDielectricF0(g) - 0.04f) < 0.001f);
        assertFalse(LabPbrAtlas.isMetal(g));
        assertEquals(0.0f, LabPbrAtlas.decodeEmissive(0));
    }

    @Test
    void specularBlitCopiesFirstFrameIntoTheSpriteRect() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        // 2x2 source, r=255 (rough 0), g=64 (F0), b=16 (porosity), a=128 (emissive).
        int p = LabPbrAtlas.rgba(255, 64, 16, 128);
        atlas.blitSpecular(2, 3, 2, 2, new int[] {p, p, p, p}, 2, 2);
        assertTrue(atlas.hasSpecular());
        assertEquals(LabPbrAtlas.FLAG_SPECULAR, atlas.flags());
        assertEquals(p, atlas.specularPixel(2, 3));
        assertEquals(p, atlas.specularPixel(3, 4));
        // Outside the sprite rect stays neutral.
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(1, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(4, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(2, 2));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(2, 5));
        // The _n atlas is untouched and still unbound.
        assertFalse(atlas.hasNormal());
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(2, 3));
    }

    @Test
    void normalBlitScalesNearestToTheSpriteFrameSize() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        int red = LabPbrAtlas.rgba(255, 128, 0, 255);
        int green = LabPbrAtlas.rgba(128, 255, 0, 255);
        // 2x2 source copied to a 4x4 rect: nearest scaling doubles each source texel.
        atlas.blitNormal(1, 1, 4, 4, new int[] {red, green, red, green}, 2, 2);
        assertTrue(atlas.hasNormal());
        assertEquals(LabPbrAtlas.FLAG_NORMAL, atlas.flags());
        assertEquals(red, atlas.normalPixel(1, 1));
        assertEquals(red, atlas.normalPixel(2, 1));
        assertEquals(green, atlas.normalPixel(3, 1));
        assertEquals(green, atlas.normalPixel(4, 1));
        assertEquals(red, atlas.normalPixel(1, 2));
        assertEquals(green, atlas.normalPixel(4, 4));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(0, 1));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(1, 5));
    }

    @Test
    void animatedVerticalStripUsesItsFirstFrame() {
        LabPbrAtlas atlas = new LabPbrAtlas(4, 4);
        int first = LabPbrAtlas.rgba(200, 128, 0, 0);
        int second = LabPbrAtlas.rgba(10, 128, 0, 0);
        // 2x4 strip (two 2x2 frames): only the first frame (rows 0..1) is copied.
        int[] strip = new int[] {
            first, first,
            first, first,
            second, second,
            second, second,
        };
        atlas.blitSpecular(0, 0, 2, 2, strip, 2, 4);
        assertEquals(first, atlas.specularPixel(0, 0));
        assertEquals(first, atlas.specularPixel(1, 1));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 2));
    }

    @Test
    void outOfBoundsRectsAreClippedAndDoNotMarkTheAtlasBound() {
        LabPbrAtlas atlas = new LabPbrAtlas(4, 4);
        int p = LabPbrAtlas.rgba(1, 2, 3, 4);
        atlas.blitSpecular(3, 3, 4, 4, new int[] {p, p, p, p}, 2, 2);
        assertTrue(atlas.hasSpecular());
        assertEquals(p, atlas.specularPixel(3, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 0));
        // Invalid source or empty destination: nothing is marked bound.
        LabPbrAtlas fresh = new LabPbrAtlas(4, 4);
        fresh.blitNormal(0, 0, 2, 2, null, 2, 2);
        fresh.blitNormal(0, 0, 0, 2, new int[] {p}, 1, 1);
        fresh.blitNormal(0, 0, 2, 2, new int[] {p}, 2, 2); // too short
        assertEquals(0, fresh.flags());
        assertThrows(IllegalArgumentException.class, () -> new LabPbrAtlas(0, 4));
        assertThrows(IllegalArgumentException.class, () -> new LabPbrAtlas(4, -1));
        assertThrows(IndexOutOfBoundsException.class, () -> fresh.specularPixel(4, 0));
    }

    @Test
    void specularEdgeExtrusionReplicatesRimTexelsAndLeavesContentAndNeutralFillIntact() {
        LabPbrAtlas atlas = new LabPbrAtlas(10, 10);
        final int w = 4;
        final int h = 4;
        final int[] src = new int[w * h];
        for (int y = 0; y < h; y++) {
            for (int x = 0; x < w; x++) {
                src[y * w + x] = LabPbrAtlas.rgba(10 + x * 30, 20 + y * 25, 50 + x + y,
                    100 + x + y * 4);
            }
        }
        atlas.blitSpecular(3, 3, w, h, src, w, h);
        assertEquals(48L, atlas.extrudeSpecular(3, 3, w, h, 2, 2));
        assertEquals(48L, atlas.specularExtrudedTexelCount());
        assertEquals(48L, atlas.extrudedTexelCount());
        assertEquals(0L, atlas.normalExtrudedTexelCount());
        // Content is untouched.
        for (int y = 0; y < h; y++) {
            for (int x = 0; x < w; x++) {
                assertEquals(src[y * w + x], atlas.specularPixel(3 + x, 3 + y));
            }
        }
        // Every texel in the padded [1..8]^2 rect outside content is the clamped nearest edge
        // texel, including the four corners.
        for (int ty = 1; ty <= 8; ty++) {
            for (int tx = 1; tx <= 8; tx++) {
                if (tx >= 3 && tx <= 6 && ty >= 3 && ty <= 6) {
                    continue;
                }
                final int sx = Math.max(0, Math.min(w - 1, tx - 3));
                final int sy = Math.max(0, Math.min(h - 1, ty - 3));
                assertEquals(src[sy * w + sx], atlas.specularPixel(tx, ty),
                    "extruded rim at (" + tx + "," + ty + ") must replicate the clamped edge");
            }
        }
        // Outside the padded rect the default neutral fill is unchanged, and _n is untouched.
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 5));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(9, 5));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(5, 0));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 0));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(9, 9));
        assertFalse(atlas.hasNormal());
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(1, 1));
    }

    @Test
    void normalEdgeExtrusionUsesPerAxisPaddingAndLeavesSpecularUnbound() {
        LabPbrAtlas atlas = new LabPbrAtlas(9, 9);
        final int w = 3;
        final int h = 2;
        final int[] src = new int[w * h];
        for (int y = 0; y < h; y++) {
            for (int x = 0; x < w; x++) {
                src[y * w + x] = LabPbrAtlas.rgba(40 + x * 30, 50 + y * 20, 200, 255);
            }
        }
        atlas.blitNormal(3, 3, w, h, src, w, h);
        // Padded rect x=[2..6], y=[1..6]: 5*6=30 texels minus 6 content texels = 24.
        assertEquals(24L, atlas.extrudeNormal(3, 3, w, h, 1, 2));
        assertEquals(0L, atlas.specularExtrudedTexelCount());
        assertEquals(24L, atlas.normalExtrudedTexelCount());
        for (int y = 0; y < h; y++) {
            for (int x = 0; x < w; x++) {
                assertEquals(src[y * w + x], atlas.normalPixel(3 + x, 3 + y));
            }
        }
        for (int ty = 1; ty <= 6; ty++) {
            for (int tx = 2; tx <= 6; tx++) {
                if (tx >= 3 && tx <= 5 && ty >= 3 && ty <= 4) {
                    continue;
                }
                final int sx = Math.max(0, Math.min(w - 1, tx - 3));
                final int sy = Math.max(0, Math.min(h - 1, ty - 3));
                assertEquals(src[sy * w + sx], atlas.normalPixel(tx, ty),
                    "normal rim at (" + tx + "," + ty + ") must replicate the clamped edge");
            }
        }
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(1, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(7, 3));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(4, 0));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(7, 7));
        assertFalse(atlas.hasSpecular());
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(3, 3));
    }

    @Test
    void zeroPaddingExtrusionIsANoOpForBothSidecars() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        final int p = LabPbrAtlas.rgba(210, 128, 0, 100);
        final int n = LabPbrAtlas.rgba(64, 192, 200, 255);
        final int[] pixels = new int[] {p, p, p, p};
        final int[] normals = new int[] {n, n, n, n};
        atlas.blitSpecular(2, 2, 2, 2, pixels, 2, 2);
        atlas.blitNormal(2, 2, 2, 2, normals, 2, 2);
        final byte[] beforeSpecular = atlas.specularBytes().clone();
        final byte[] beforeNormal = atlas.normalBytes().clone();
        assertEquals(0L, atlas.extrudeSpecular(2, 2, 2, 2, 0, 0));
        assertEquals(0L, atlas.extrudeNormal(2, 2, 2, 2, 0, 0));
        assertEquals(0L, atlas.extrudedTexelCount());
        assertArrayEquals(beforeSpecular, atlas.specularBytes());
        assertArrayEquals(beforeNormal, atlas.normalBytes());
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(1, 2));
        assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(2, 4));
        assertEquals(LabPbrAtlas.FLAG_SPECULAR | LabPbrAtlas.FLAG_NORMAL, atlas.flags());
    }

    @Test
    void extrusionPreservesNeighbourContentAndEarlierExtrudedRings() {
        LabPbrAtlas atlas = new LabPbrAtlas(16, 8);
        final int[] a = new int[16];
        final int[] b = new int[16];
        for (int y = 0; y < 4; y++) {
            for (int x = 0; x < 4; x++) {
                a[y * 4 + x] = LabPbrAtlas.rgba(200 + x * 5, 20 + y * 10, 10, 100 + x + y * 4);
                b[y * 4 + x] = LabPbrAtlas.rgba(20 + x * 5, 200 + y * 10, 10, 150 + x + y * 4);
            }
        }
        // Both sprites are blitted first; B's content sits inside A's padded ring to make the
        // ownership guard observable. A's padded rect is x=[0..10], y=[0..7]; B's is x=[4..15],
        // y=[0..7].
        atlas.blitSpecular(3, 2, 4, 4, a, 4, 4);
        atlas.blitSpecular(8, 2, 4, 4, b, 4, 4);
        // A's ring: 11*8 - 16 = 72 texels, 12 of them owned by B's content (x=8..10, y=2..5).
        assertEquals(60L, atlas.extrudeSpecular(3, 2, 4, 4, 4, 2));
        // B's ring: 12*8 - 16 = 80 texels; 44 are already owned by A's content/ring. B therefore
        // writes only its unblocked right/top/bottom extension (36 texels).
        assertEquals(36L, atlas.extrudeSpecular(8, 2, 4, 4, 4, 2));
        for (int y = 0; y < 4; y++) {
            for (int x = 0; x < 4; x++) {
                assertEquals(a[y * 4 + x], atlas.specularPixel(3 + x, 2 + y),
                    "sprite A content at local (" + x + "," + y + ") must be untouched");
                assertEquals(b[y * 4 + x], atlas.specularPixel(8 + x, 2 + y),
                    "sprite B content at local (" + x + "," + y + ") must be untouched");
            }
        }
        // A's unblocked right ring exists at x=7; B's earlier extrusions cannot replace it.
        assertEquals(a[0 * 4 + 3], atlas.specularPixel(7, 2));
        assertEquals(a[2 * 4 + 3], atlas.specularPixel(7, 4));
        assertEquals(a[3 * 4 + 3], atlas.specularPixel(7, 5));
        // B's unblocked right ring at x=12..15 replicates B's right edge, not A's or neutral.
        for (int x = 12; x <= 15; x++) {
            assertEquals(b[0 * 4 + 3], atlas.specularPixel(x, 2));
            assertEquals(b[3 * 4 + 3], atlas.specularPixel(x, 5));
        }
        // A's top ring at x=1 clamps to A's top-left corner before B's ring begins at x=4.
        assertEquals(a[0], atlas.specularPixel(1, 0));
        assertEquals(b[3 * 4 + 3], atlas.specularPixel(15, 7));
    }

    @Test
    void extrusionOnlyWritesRingTexelsThatAreStillNeutralAndUnpainted() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        final int edge = LabPbrAtlas.rgba(220, 128, 10, 100);
        final int[] pixels = new int[] {edge, edge, edge, edge};
        atlas.blitSpecular(3, 3, 2, 2, pixels, 2, 2);
        // A valid non-neutral texel already occupies one ring position without going through
        // blit(): extrusion must leave it alone because it is neither neutral nor unpainted.
        final int existing = LabPbrAtlas.rgba(7, 8, 9, 10);
        final byte[] bytes = atlas.specularBytes();
        final int offset = (3 * 8 + 2) * 4;
        bytes[offset] = 7;
        bytes[offset + 1] = 8;
        bytes[offset + 2] = 9;
        bytes[offset + 3] = 10;
        // 6x6 padded rect minus 2x2 content = 32 ring texels; the pre-existing texel is skipped.
        assertEquals(31L, atlas.extrudeSpecular(3, 3, 2, 2, 2, 2));
        assertEquals(existing, atlas.specularPixel(2, 3));
        assertEquals(edge, atlas.specularPixel(1, 3));
        assertEquals(edge, atlas.specularPixel(6, 6));
    }

    @Test
    void animatedStripExtrusionUsesOnlyTheFirstFrameEdge() {
        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        final int a = LabPbrAtlas.rgba(200, 128, 10, 100);
        final int b = LabPbrAtlas.rgba(210, 128, 10, 100);
        final int c = LabPbrAtlas.rgba(20, 128, 10, 100);
        final int d = LabPbrAtlas.rgba(30, 128, 10, 100);
        // 2x4 vertical strip: first frame rows [a,b],[a,b], second frame [c,d],[c,d].
        final int[] strip = new int[] {a, b, a, b, c, d, c, d};
        atlas.blitSpecular(3, 3, 2, 2, strip, 2, 4);
        assertEquals(32L, atlas.extrudeSpecular(3, 3, 2, 2, 2, 2));
        assertEquals(a, atlas.specularPixel(1, 3));
        assertEquals(b, atlas.specularPixel(6, 3));
        assertEquals(a, atlas.specularPixel(1, 4));
        assertEquals(b, atlas.specularPixel(6, 4));
        assertEquals(a, atlas.specularPixel(3, 1));
        assertEquals(b, atlas.specularPixel(4, 1));
        assertEquals(a, atlas.specularPixel(3, 6));
        assertEquals(b, atlas.specularPixel(4, 6));
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(0, 0));
    }

    @Test
    void extrusionWithoutABlittedContentRectIsANoOpAndDoesNotLeakOwnership() {
        LabPbrAtlas atlas = new LabPbrAtlas(6, 6);
        assertEquals(0L, atlas.extrudeSpecular(2, 2, 2, 2, 2, 2));
        assertEquals(0L, atlas.extrudeNormal(2, 2, 2, 2, 2, 2));
        assertEquals(0, atlas.flags());
        assertEquals(0L, atlas.extrudedTexelCount());
        assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(1, 1));
        // No ownership bits leaked: a later real blit at the same rect extrudes all 32 ring texels.
        final int p = LabPbrAtlas.rgba(190, 128, 0, 100);
        atlas.blitSpecular(2, 2, 2, 2, new int[] {p, p, p, p}, 2, 2);
        assertEquals(32L, atlas.extrudeSpecular(2, 2, 2, 2, 2, 2));
        assertEquals(LabPbrAtlas.FLAG_SPECULAR, atlas.flags());
    }

    @Test
    void labpbr13ChannelDecodeIsPinnedForJavaNativeAndHlsl() {
        // R: perceptual smoothness -> linear roughness = (1 - s)^2, clamped to [0.04, 1].
        assertEquals(1.0f, LabPbrAtlas.decodeRoughness(0), 1e-6f);
        float mid = LabPbrAtlas.decodeRoughness(128);
        float expected = (1.0f - 128.0f / 255.0f);
        expected *= expected;
        assertEquals(expected, mid, 1e-6f);
        assertEquals(0.04f, LabPbrAtlas.decodeRoughness(255), 1e-6f);
        assertEquals(0.04f, LabPbrAtlas.decodeRoughness(254), 1e-6f);
        // G: 0..229 dielectric F0 = G/255 * 0.08; 230..255 metals.
        assertEquals(0.0f, LabPbrAtlas.decodeDielectricF0(0), 1e-6f);
        assertEquals(229.0f / 255.0f * 0.08f, LabPbrAtlas.decodeDielectricF0(229), 1e-6f);
        assertFalse(LabPbrAtlas.isMetal(229));
        assertTrue(LabPbrAtlas.isMetal(230));
        assertTrue(LabPbrAtlas.isMetal(255));
        assertEquals(0.0f, LabPbrAtlas.decodeDielectricF0(255), 1e-6f);
        assertEquals(0.0f, LabPbrAtlas.decodeDielectricF0(230), 1e-6f);
        // A: 0..254 emissive linear; 255 = ignored.
        assertEquals(0.0f, LabPbrAtlas.decodeEmissive(0), 1e-6f);
        assertEquals(254.0f / 255.0f, LabPbrAtlas.decodeEmissive(254), 1e-6f);
        assertEquals(0.0f, LabPbrAtlas.decodeEmissive(255), 1e-6f);
        // B: 0..64 porosity, 65..255 subsurface scattering.
        assertEquals(0.0f, LabPbrAtlas.decodePorosity(0), 1e-6f);
        assertEquals(1.0f, LabPbrAtlas.decodePorosity(64), 1e-6f);
        assertEquals(0.0f, LabPbrAtlas.decodePorosity(65), 1e-6f);
        assertEquals(0.0f, LabPbrAtlas.decodeSubsurfaceScattering(64), 1e-6f);
        assertEquals(0.0f, LabPbrAtlas.decodeSubsurfaceScattering(65), 1e-6f);
        assertEquals(1.0f, LabPbrAtlas.decodeSubsurfaceScattering(255), 1e-6f);
        // Both sidecars present -> both bound flag bits.
        assertEquals(3, LabPbrAtlas.FLAG_SPECULAR | LabPbrAtlas.FLAG_NORMAL);
    }
}
