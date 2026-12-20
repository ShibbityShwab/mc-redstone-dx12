package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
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
