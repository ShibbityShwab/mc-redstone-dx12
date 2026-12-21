package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import net.minecraft.resources.Identifier;
import org.junit.jupiter.api.Test;

/**
 * CPU contract for the LabPBR sidecar atlas placement relative to Minecraft 26.4's baked terrain
 * UV basis (round 24): {@code BakedQuad.packedUV} stores {@code sprite.getU/getV}, whose origin is
 * {@code (getX() + padding, getY() + padding)}. The sidecar atlas must be painted at that same
 * UV-basis origin, not at the raw stitch {@code getX()/getY()} (which is inset by the stitcher's
 * mip/anisotropy padding).
 */
final class LabPbrAtlasLoaderTest {
    @Test
    void uvBasisOriginIsThePaddedSpriteOriginNotTheRawStitchOrigin() {
        // 16 px sprite stitched at (100, 200) in a 4096^2 atlas, mip padding 16 px:
        // u0 = (x + padding) / width = 116 / 4096, u1 = (116 + 16) / 4096.
        final int atlas = 4096;
        final float u0 = (100 + 16) / (float) atlas;
        final float v0 = (200 + 16) / (float) atlas;
        final int ox = LabPbrAtlasLoader.uvBasisOrigin(u0, atlas);
        final int oy = LabPbrAtlasLoader.uvBasisOrigin(v0, atlas);
        assertEquals(116, ox);
        assertEquals(216, oy);
        assertNotEquals(100, ox, "getX() is the raw stitch origin, not the baked-UV origin");
        // Zero padding (u0 = x / width) reproduces getX() exactly.
        assertEquals(100, LabPbrAtlasLoader.uvBasisOrigin(100 / (float) atlas, atlas));
        // Degenerate inputs never produce a negative origin or throw.
        assertEquals(0, LabPbrAtlasLoader.uvBasisOrigin(0.0f, atlas));
        assertEquals(0, LabPbrAtlasLoader.uvBasisOrigin(-0.25f, atlas));
        assertEquals(0, LabPbrAtlasLoader.uvBasisOrigin(Float.NaN, atlas));
        assertEquals(0, LabPbrAtlasLoader.uvBasisOrigin(0.5f, 0));
        assertEquals(atlas - 1, LabPbrAtlasLoader.uvBasisOrigin(1.0f, atlas));
    }

    @Test
    void bakedUvBasisSamplesTheSidecarPaintedAtThePaddedOrigin() {
        // 64x64 atlas, 16x16 sprite stitched at raw (0, 0) with 16 px padding:
        // UV basis is [16/64, 32/64) x [16/64, 32/64) = [0.25, 0.5)^2.
        final int w = 64;
        final int h = 64;
        final int dw = 16;
        final int dh = 16;
        final float u0 = (0 + 16) / (float) w;
        final float u1 = (16 + 16) / (float) w;
        final float v0 = (0 + 16) / (float) h;
        final float v1 = (16 + 16) / (float) h;
        final int ox = LabPbrAtlasLoader.uvBasisOrigin(u0, w);
        final int oy = LabPbrAtlasLoader.uvBasisOrigin(v0, h);
        assertEquals(16, ox);
        assertEquals(16, oy);

        final int specular = LabPbrAtlas.rgba(120, 128, 0, 100);
        final int normal = LabPbrAtlas.rgba(200, 100, 50, 255);
        final int[] specularPixels = new int[dw * dh];
        final int[] normalPixels = new int[dw * dh];
        java.util.Arrays.fill(specularPixels, specular);
        java.util.Arrays.fill(normalPixels, normal);

        final LabPbrAtlas fixed = new LabPbrAtlas(w, h);
        fixed.blitSpecular(ox, oy, dw, dh, specularPixels, dw, dh);
        fixed.blitNormal(ox, oy, dw, dh, normalPixels, dw, dh);

        // Old placement: raw stitch origin getX()/getY() = (0, 0).
        final LabPbrAtlas old = new LabPbrAtlas(w, h);
        old.blitSpecular(0, 0, dw, dh, specularPixels, dw, dh);
        old.blitNormal(0, 0, dw, dh, normalPixels, dw, dh);

        // Sample at every sprite texel centre with the shader's mapping:
        // texel = floor(clamp(uv, 0, 1) * atlasSize) for uv inside the UV-basis rect.
        for (int k = 0; k < dw; k++) {
            final float u = u0 + ((k + 0.5f) / dw) * (u1 - u0);
            final int tx = Math.min(w - 1, (int) Math.floor(u * w));
            for (int j = 0; j < dh; j++) {
                final float v = v0 + ((j + 0.5f) / dh) * (v1 - v0);
                final int ty = Math.min(h - 1, (int) Math.floor(v * h));
                assertEquals(tx, ox + k, "UV basis texel centre must land on the painted column");
                assertEquals(ty, oy + j, "UV basis texel centre must land on the painted row");
                assertEquals(specular, fixed.specularPixel(tx, ty),
                    "fixed atlas: _s texel at (" + tx + "," + ty + ") is the synthetic paint");
                assertEquals(normal, fixed.normalPixel(tx, ty),
                    "fixed atlas: _n texel at (" + tx + "," + ty + ") is the synthetic paint");
                // Regression witness: the raw-origin atlas reads only unpainted neutral fill at
                // the real terrain UVs, which is exactly the round-24 all-neutral probe result.
                assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, old.specularPixel(tx, ty),
                    "raw-origin atlas must reproduce the neutral-fill failure");
                assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, old.normalPixel(tx, ty),
                    "raw-origin atlas must reproduce the neutral-fill failure");
            }
        }
        assertEquals(dw * dh, fixed.emissiveTexelCount());
        // The old atlas is still marked bound (it copied somewhere) and has the same texel count;
        // only the UV-addressed region is wrong, so the flags/counters never exposed the bug.
        assertEquals(dw * dh, old.emissiveTexelCount());
    }

    @Test
    void loaderBlitsAtTheUvBasisOriginAndReportsPaddingInItsSummary() throws Exception {
        final String relative = "src/main/java/com/xgdt/dx12/dx12/LabPbrAtlasLoader.java";
        Path source = Path.of("java-mod", relative);
        if (!Files.isRegularFile(source)) {
            source = Path.of(relative); // Gradle's working directory may already be java-mod/.
        }
        final String loader = Files.readString(source);
        assertTrue(loader.contains("uvBasisOrigin(sprite.getU0(), width)"),
            "sidecar origin X must come from sprite.getU0(), the baked-UV basis");
        assertTrue(loader.contains("uvBasisOrigin(sprite.getV0(), height)"),
            "sidecar origin Y must come from sprite.getV0(), the baked-UV basis");
        assertTrue(loader.contains("+ \" uvOriginPadded=\" + paddedOriginSprites"));
        assertTrue(loader.contains("+ \" uvOriginPadMax=\" + maxOriginPadding + \"px\""));
    }

    @Test
    void uvPaddingIsTheUvBasisOriginMinusRawStitchOriginForEachSpriteAndMip() {
        final int atlas = 4096;
        // A 16 px sprite at raw stitch (100, 200) with mip padding P: u0 = (100 + P) / atlas.
        for (int padding : new int[] {16, 8, 4, 2, 1}) {
            final int ox = LabPbrAtlasLoader.uvBasisOrigin((100 + padding) / (float) atlas, atlas);
            final int oy = LabPbrAtlasLoader.uvBasisOrigin((200 + padding) / (float) atlas, atlas);
            assertEquals(100 + padding, ox);
            assertEquals(200 + padding, oy);
            assertEquals(padding, LabPbrAtlasLoader.uvPadding(ox, 100));
            assertEquals(padding, LabPbrAtlasLoader.uvPadding(oy, 200));
        }
        // Another sprite in the same atlas gets its own origin; zero padding stays zero.
        final int ox = LabPbrAtlasLoader.uvBasisOrigin((1536 + 16) / (float) atlas, atlas);
        assertEquals(16, LabPbrAtlasLoader.uvPadding(ox, 1536));
        assertEquals(0, LabPbrAtlasLoader.uvPadding(100, 100));
    }

    @Test
    void loaderDefersClampedEdgeExtrusionUntilAfterAllContentBlitsAndReportsItsCount() throws Exception {
        final String relative = "src/main/java/com/xgdt/dx12/dx12/LabPbrAtlasLoader.java";
        Path source = Path.of("java-mod", relative);
        if (!Files.isRegularFile(source)) {
            source = Path.of(relative); // Gradle's working directory may already be java-mod/.
        }
        final String loader = Files.readString(source);
        assertTrue(loader.contains("final List<ExtrudeRect> specularExtrusions = new ArrayList<>();"));
        assertTrue(loader.contains("final List<ExtrudeRect> normalExtrusions = new ArrayList<>();"));
        assertTrue(loader.contains("uvPadding(ox, sprite.getX())"));
        assertTrue(loader.contains("uvPadding(oy, sprite.getY())"));
        final String addSpecular =
            "specularExtrusions.add(new ExtrudeRect(ox, oy, dw, dh, padX, padY));";
        final String addNormal =
            "normalExtrusions.add(new ExtrudeRect(ox, oy, dw, dh, padX, padY));";
        final String blitSpecular =
            "out.blitSpecular(ox, oy, dw, dh, image.argb, image.width, image.height);";
        final String blitNormal =
            "out.blitNormal(ox, oy, dw, dh, image.argb, image.width, image.height);";
        final String extrudeSpecular =
            "uvPadExtrudedTexels += out.extrudeSpecular(r.x, r.y, r.w, r.h, r.padX, r.padY);";
        final String extrudeNormal =
            "uvPadExtrudedTexels += out.extrudeNormal(r.x, r.y, r.w, r.h, r.padX, r.padY);";
        final String result = "return new BuildResult(out, spriteCount, specularCount, normalCount";
        for (String token : new String[] {addSpecular, addNormal, blitSpecular, blitNormal,
            extrudeSpecular, extrudeNormal, result,
            "+ \" uvPadExtruded=\" + uvPadExtrudedTexels"}) {
            assertTrue(loader.contains(token), "missing loader wiring: " + token);
        }
        final int blitSpecularAt = loader.indexOf(blitSpecular);
        final int blitNormalAt = loader.indexOf(blitNormal);
        final int extrudeSpecularAt = loader.indexOf(extrudeSpecular);
        final int extrudeNormalAt = loader.indexOf(extrudeNormal);
        assertTrue(extrudeSpecularAt > blitSpecularAt && extrudeSpecularAt > blitNormalAt,
            "both sidecar content blits must precede any _s extrusion");
        assertTrue(extrudeNormalAt > blitSpecularAt && extrudeNormalAt > blitNormalAt,
            "both sidecar content blits must precede any _n extrusion");
        assertTrue(extrudeSpecularAt < loader.indexOf(result)
            && extrudeNormalAt < loader.indexOf(result),
            "extrusion counts must be computed before the BuildResult is returned");
    }

    @Test
    void relocatedSidecarTreeIsPreferredAndLegacyPathStillFallsBack() {
        final Map<Identifier, String> sidecars = new HashMap<>();
        final Identifier legacyId = Identifier.fromNamespaceAndPath(
            "minecraft", "textures/block/dark_prismarine_s.png");
        final Identifier relocatedId = Identifier.fromNamespaceAndPath(
            "minecraft", "textures/labpbr/block/dark_prismarine_s.png");
        sidecars.put(legacyId, "legacy");
        assertSame("legacy", LabPbrAtlasLoader.sidecarResource(
            sidecars, "minecraft", "block/dark_prismarine", "_s.png"));
        sidecars.put(relocatedId, "relocated");
        assertSame("relocated", LabPbrAtlasLoader.sidecarResource(
            sidecars, "minecraft", "block/dark_prismarine", "_s.png"),
            "relocated sidecars must win so packs can keep them out of the block atlas");
        assertNull(LabPbrAtlasLoader.sidecarResource(
            sidecars, "minecraft", "block/dark_prismarine", "_n.png"));
    }
}
