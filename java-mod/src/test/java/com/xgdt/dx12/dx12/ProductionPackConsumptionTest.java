package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.HexFormat;
import java.util.List;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import org.junit.jupiter.api.Test;

/**
 * Consumes the committed production pack ({@code dist/RedstonePBR-1.1.0.zip}) through the exact
 * Java helpers the renderer calls on pack sidecars: {@link LabPbrAtlasLoader#decodePng},
 * {@link LabPbrAtlas#blitSpecular}/{@link LabPbrAtlas#blitNormal}, the LabPBR decode helpers and
 * {@link LabPbrSidecar#average}. Unlike the synthetic-fixture tests, nothing here is skipped when
 * the pack is absent: a missing production zip fails the test.
 *
 * <p>The expected RGBA bytes and averaged material values below were measured from the production
 * zip (8,202,794 bytes, SHA-256 {@code a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1}).
 * The Java helpers must reproduce those production values. Base textures stay under the vanilla
 * {@code textures/block/} tree; generated sidecars live in the relocated
 * {@code textures/labpbr/block/} tree that {@link LabPbrAtlasLoader} prefers.
 */
final class ProductionPackConsumptionTest {
    private static final String PACK_FILE_NAME = "RedstonePBR-1.1.0.zip";
    private static final long PRODUCTION_ZIP_BYTES = 8_202_794L;
    private static final String PRODUCTION_ZIP_SHA256 =
        "a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1";
    private static final String BASE_BLOCK = "assets/minecraft/textures/block/";
    private static final String SIDECAR_BLOCK = "assets/minecraft/textures/labpbr/block/";
    private static final int TILE = 16;
    private static final float AVERAGE_EPS = 1.0e-5f;

    /** Representative production maps, in the order used by the packed test-atlas layout. */
    private static final String[] MAPS = {
        "stone", "iron_block", "gold_block", "copper_block", "oxidized_copper",
        "glowstone", "lantern", "water_still", "oak_leaves"
    };

    /**
     * Measured {roughness, metalness, emissive} from production {@code _s} PNGs using the
     * LabPbrSidecar first-frame sampling rule: stone, iron_block, gold_block, copper_block,
     * oxidized_copper, glowstone, lantern, water_still, oak_leaves.
     */
    private static final float[][] EXPECTED_AVERAGES = {
        {0.81837304f, 0.0f, 0.0f},
        {0.27841167f, 1.0f, 0.0f},
        {0.21931102f, 1.0f, 0.0f},
        {0.31842224f, 1.0f, 0.0f},
        {0.83854347f, 0.0f, 0.0f},
        {0.60379049f, 0.0f, 0.56145833f},
        {0.38864685f, 0.0f, 0.06145833f},
        {0.042592993f, 0.0f, 0.0f},
        {0.578702f, 0.0f, 0.0f},
    };

    @Test
    void locatesTheDeclaredProductionZipByAscendingFromTheWorkingDirectory() throws Exception {
        Path pack = locateProductionPack();
        assertEquals(PACK_FILE_NAME, pack.getFileName().toString());
        assertTrue(Files.isRegularFile(pack), "production zip must exist: " + pack);
        assertEquals(PRODUCTION_ZIP_BYTES, Files.size(pack), "production zip byte size");
        assertEquals(PRODUCTION_ZIP_SHA256, sha256(pack), "production zip SHA-256");
        System.out.println("[pbr-production-test] pack=" + pack + " bytes=" + PRODUCTION_ZIP_BYTES
            + " sha256=" + PRODUCTION_ZIP_SHA256);
        try (ZipFile zip = new ZipFile(pack.toFile())) {
            for (String name : MAPS) {
                assertNotNull(zip.getEntry(BASE_BLOCK + name + ".png"), "base entry " + name);
                assertNotNull(zip.getEntry(SIDECAR_BLOCK + name + "_s.png"), "specular entry " + name);
                assertNotNull(zip.getEntry(SIDECAR_BLOCK + name + "_n.png"), "normal entry " + name);
            }
        }
    }

    @Test
    void decodePngReadsProductionSidecarsWithoutLosingDimensionsOrChannels() throws Exception {
        try (ZipFile zip = new ZipFile(locateProductionPack().toFile())) {
            for (String name : MAPS) {
                final LabPbrAtlasLoader.DecodedImage base = decode(zip, BASE_BLOCK + name + ".png");
                final LabPbrAtlasLoader.DecodedImage specular =
                    decode(zip, SIDECAR_BLOCK + name + "_s.png");
                final LabPbrAtlasLoader.DecodedImage normal = decode(zip, SIDECAR_BLOCK + name + "_n.png");
                assertEquals(base.width, specular.width, name + " _s width");
                assertEquals(base.height, specular.height, name + " _s height");
                assertEquals(base.width, normal.width, name + " _n width");
                assertEquals(base.height, normal.height, name + " _n height");
                assertEquals(base.width * base.height, specular.argb.length, name + " _s pixels");
                assertEquals(base.width * base.height, normal.argb.length, name + " _n pixels");
            }

            // Glowstone _s alpha is LabPBR emission (96..235), not opacity; every distinct value
            // must survive ImageIO/getRGB decoding rather than becoming 0 or 255.
            final LabPbrAtlasLoader.DecodedImage glowstone =
                decode(zip, SIDECAR_BLOCK + "glowstone_s.png");
            assertEquals(16, glowstone.width);
            assertEquals(16, glowstone.height);
            assertEquals(LabPbrAtlas.rgba(63, 128, 0, 206), glowstone.argb[0],
                "glowstone _s (0,0) RGBA from the production zip");
            assertEquals(LabPbrAtlas.rgba(53, 128, 0, 106), glowstone.argb[8 * 16 + 8],
                "glowstone _s (8,8) RGBA from the production zip");
            final boolean[] alphaSeen = new boolean[256];
            for (int pixel : glowstone.argb) {
                final int alpha = (pixel >>> 24) & 0xFF;
                assertTrue(alpha >= 96 && alpha <= 235,
                    "glowstone _s alpha must remain an emissive 96..235 value, got " + alpha);
                alphaSeen[alpha] = true;
            }
            int distinctAlpha = 0;
            for (boolean seen : alphaSeen) {
                if (seen) {
                    distinctAlpha++;
                }
            }
            assertEquals(8, distinctAlpha, "glowstone _s distinct emissive alpha values");

            // Normal-map height sits in alpha; it must also survive decode unchanged.
            final LabPbrAtlasLoader.DecodedImage stoneNormal =
                decode(zip, SIDECAR_BLOCK + "stone_n.png");
            assertEquals(LabPbrAtlas.rgba(82, 121, 255, 233), stoneNormal.argb[0],
                "stone _n (0,0) normal RG, AO=255, height alpha 233");
            assertEquals(LabPbrAtlas.rgba(131, 171, 238, 129), stoneNormal.argb[15 * 16 + 15],
                "stone _n (15,15) normal RG, AO=238, height alpha 129");

            // Animated strips must decode at full strip height; frame 1 differs from frame 0.
            final LabPbrAtlasLoader.DecodedImage water =
                decode(zip, SIDECAR_BLOCK + "water_still_s.png");
            assertEquals(16, water.width);
            assertEquals(512, water.height, "water_still _s keeps all 32 frames");
            assertEquals(LabPbrAtlas.rgba(204, 64, 103, 0), water.argb[0],
                "water_still _s frame 0 first texel");
            assertEquals(LabPbrAtlas.rgba(203, 64, 103, 0), water.argb[16 * 16],
                "water_still _s frame 1 first texel");
            final LabPbrAtlasLoader.DecodedImage lantern =
                decode(zip, SIDECAR_BLOCK + "lantern_s.png");
            assertEquals(16, lantern.width);
            assertEquals(48, lantern.height, "lantern _s keeps all 3 frames");
            assertEquals(LabPbrAtlas.rgba(65, 128, 0, 229), lantern.argb[5 * 16 + 2],
                "lantern _s emission peak (2,5) keeps alpha 229");
            assertEquals(0, (lantern.argb[0] >>> 24) & 0xFF,
                "lantern _s corner is non-emissive");

            final LabPbrAtlasLoader.DecodedImage leavesSpecular =
                decode(zip, SIDECAR_BLOCK + "oak_leaves_s.png");
            final LabPbrAtlasLoader.DecodedImage leavesNormal =
                decode(zip, SIDECAR_BLOCK + "oak_leaves_n.png");
            assertEquals(LabPbrAtlas.rgba(28, 128, 170, 0), leavesSpecular.argb[0],
                "oak_leaves opaque top-left _s texel carries SSS in B");
            assertEquals(LabPbrAtlas.rgba(128, 128, 0, 0), leavesSpecular.argb[8 * 16 + 8],
                "oak_leaves cutout _s texel is safe neutral");
            assertEquals(LabPbrAtlas.rgba(128, 128, 255, 0), leavesNormal.argb[8 * 16 + 8],
                "oak_leaves cutout _n texel is flat, AO=255, height=0");
        }
    }

    @Test
    void blitSpecularAndNormalCopyProductionSidecarsIntoTestAtlasWithEmissionPreserved()
        throws Exception {
        try (ZipFile zip = new ZipFile(locateProductionPack().toFile())) {
            final LabPbrAtlas atlas = new LabPbrAtlas(TILE * 4, TILE * 4);
            for (int i = 0; i < MAPS.length; i++) {
                final String name = MAPS[i];
                final LabPbrAtlasLoader.DecodedImage specular =
                    decode(zip, SIDECAR_BLOCK + name + "_s.png");
                final LabPbrAtlasLoader.DecodedImage normal =
                    decode(zip, SIDECAR_BLOCK + name + "_n.png");
                final int dx = (i % 4) * TILE;
                final int dy = (i / 4) * TILE;
                // Same argument pattern as LabPbrAtlasLoader.build: destination is the sprite's
                // 16x16 contents rect, source is the full decoded sidecar (possibly a strip).
                atlas.blitSpecular(dx, dy, TILE, TILE, specular.argb, specular.width,
                    specular.height);
                atlas.blitNormal(dx, dy, TILE, TILE, normal.argb, normal.width, normal.height);
                for (int y = 0; y < TILE; y++) {
                    for (int x = 0; x < TILE; x++) {
                        assertEquals(specular.argb[y * specular.width + x],
                            atlas.specularPixel(dx + x, dy + y),
                            name + " _s texel (" + x + "," + y + ") must be copied exactly");
                        assertEquals(normal.argb[y * normal.width + x],
                            atlas.normalPixel(dx + x, dy + y),
                            name + " _n texel (" + x + "," + y + ") must be copied exactly");
                    }
                }
            }
            assertEquals(LabPbrAtlas.FLAG_SPECULAR | LabPbrAtlas.FLAG_NORMAL, atlas.flags(),
                "both sidecar atlases are bound after production blits");
            assertTrue(atlas.hasSpecular());
            assertTrue(atlas.hasNormal());

            // Glowstone is tile index 5 -> origin (16,16); its production emission alpha must be
            // present in the atlas pixels, not flattened to opaque or zero.
            assertEquals(LabPbrAtlas.rgba(63, 128, 0, 206), atlas.specularPixel(16, 16),
                "glowstone _s alpha 206 survives decodePng + blitSpecular");
            assertEquals(LabPbrAtlas.rgba(53, 128, 0, 106), atlas.specularPixel(16 + 8, 16 + 8),
                "glowstone _s alpha 106 survives decodePng + blitSpecular");
            assertEquals(LabPbrAtlas.rgba(131, 171, 238, 129), atlas.normalPixel(15, 15),
                "stone _n height alpha 129 survives decodePng + blitNormal");

            // 256 glowstone texels + 20 emitting texels in the lantern's first frame = 276.
            assertEquals(276L, atlas.emissiveTexelCount(),
                "production first-frame emission texels survive into the atlas");
            assertEquals(0L, atlas.emissiveSentinelTexelCount(),
                "production pack caps emission at 254 and never uses the A=255 sentinel");

            // Only the nine 16x16 destination rects were painted; the bottom tile row stays neutral.
            for (int y = TILE * 3; y < TILE * 4; y++) {
                for (int x = 0; x < TILE * 4; x++) {
                    assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, atlas.specularPixel(x, y),
                        "unpainted specular fill at (" + x + "," + y + ")");
                    assertEquals(LabPbrAtlas.NEUTRAL_NORMAL, atlas.normalPixel(x, y),
                        "unpainted normal fill at (" + x + "," + y + ")");
                }
            }

            // Animated sidecars contribute only frame 0: water_still is tile index 7 at (48,16),
            // and a fresh 16x48 atlas with only the first frame blitted stays neutral below it.
            final LabPbrAtlasLoader.DecodedImage water =
                decode(zip, SIDECAR_BLOCK + "water_still_s.png");
            assertTrue(water.height == 512, "water_still sidecar is a 32-frame strip");
            assertTrue(water.argb[0] != water.argb[16 * 16],
                "water_still frame 1 differs from frame 0 in the production zip");
            assertEquals(water.argb[0], atlas.specularPixel(48, 16),
                "water_still tile shows its first-frame first texel");
            final LabPbrAtlas stripAtlas = new LabPbrAtlas(TILE, TILE * 3);
            stripAtlas.blitSpecular(0, 0, TILE, TILE, water.argb, water.width, water.height);
            for (int y = TILE; y < TILE * 3; y++) {
                for (int x = 0; x < TILE; x++) {
                    assertEquals(LabPbrAtlas.NEUTRAL_SPECULAR, stripAtlas.specularPixel(x, y),
                        "animated strip must not paint frames 1.. below the 16x16 tile");
                }
            }
        }
    }

    @Test
    void averageOnRepresentativeProductionSidecarsMatchesMeasuredMaterialValues()
        throws Exception {
        try (ZipFile zip = new ZipFile(locateProductionPack().toFile())) {
            for (int i = 0; i < MAPS.length; i++) {
                final float[] actual = averageOf(zip, MAPS[i]);
                final float[] expected = EXPECTED_AVERAGES[i];
                assertEquals(expected[0], actual[0], AVERAGE_EPS, MAPS[i] + " roughness average");
                assertEquals(expected[1], actual[1], AVERAGE_EPS, MAPS[i] + " metalness average");
                assertEquals(expected[2], actual[2], AVERAGE_EPS, MAPS[i] + " emissive average");
            }

            // Material properties required from the production profiles:
            final float[] stone = averageOf(zip, "stone");
            assertTrue(stone[0] > 0.75f, "stone is rough dielectric");
            assertEquals(0.0f, stone[1], 0.0f, "stone is non-metal");
            assertEquals(0.0f, stone[2], 0.0f, "stone does not emit");

            for (String metal : List.of("iron_block", "gold_block", "copper_block")) {
                final float[] avg = averageOf(zip, metal);
                assertEquals(1.0f, avg[1], 0.0f, metal + " is fully metallic");
                assertEquals(0.0f, avg[2], 0.0f, metal + " does not emit");
            }
            assertTrue(averageOf(zip, "iron_block")[0] < 0.35f,
                "iron_block is smoother than stone");
            assertTrue(averageOf(zip, "gold_block")[0] < 0.25f,
                "gold_block is smooth metal");
            assertTrue(averageOf(zip, "copper_block")[0] < 0.40f,
                "copper_block is metallic copper, not patina");

            final float[] patina = averageOf(zip, "oxidized_copper");
            assertEquals(0.0f, patina[1], 0.0f, "oxidized copper patina is dielectric");
            assertTrue(patina[0] > 0.80f, "oxidized copper patina is rough");
            assertTrue(patina[0] > averageOf(zip, "copper_block")[0] + 0.4f,
                "oxidized patina is much rougher than metallic copper_block");

            final float[] glowstone = averageOf(zip, "glowstone");
            assertTrue(glowstone[2] > 0.50f, "glowstone emits on more than half its surface");
            assertEquals(0.0f, glowstone[1], 0.0f, "glowstone is dielectric");

            final float[] lantern = averageOf(zip, "lantern");
            assertTrue(lantern[2] > 0.05f && lantern[2] < 0.07f,
                "lantern average emission is localized, not full-surface");
            assertTrue(lantern[2] < glowstone[2] / 5.0f,
                "lantern average emission is far below glowstone's");
            assertEquals(0.0f, lantern[1], 0.0f, "lantern is dielectric");

            final float[] water = averageOf(zip, "water_still");
            assertTrue(water[0] < 0.05f && water[0] >= 0.04f,
                "water_still average roughness is near the 0.04 floor");
            assertEquals(0.0f, water[1], 0.0f, "water is dielectric");
            assertEquals(0.0f, water[2], 0.0f, "water does not emit");

            final float[] leaves = averageOf(zip, "oak_leaves");
            assertTrue(leaves[0] > 0.50f, "oak_leaves roughness stays moderate/rough");
            assertEquals(0.0f, leaves[1], 0.0f, "oak_leaves is non-metal");
            assertEquals(0.0f, leaves[2], 0.0f, "oak_leaves does not emit");

            // The lantern is a 3-frame strip whose frames differ. average() must use frame 0 only;
            // an all-frames mean would differ from the returned emissive value by >5e-4.
            final LabPbrAtlasLoader.DecodedImage lanternImage =
                decode(zip, SIDECAR_BLOCK + "lantern_s.png");
            double allFramesEmissive = 0.0;
            for (int y = 0; y < lanternImage.height; y++) {
                for (int x = 0; x < lanternImage.width; x++) {
                    final int alpha = (lanternImage.argb[y * lanternImage.width + x] >>> 24) & 0xFF;
                    allFramesEmissive += LabPbrAtlas.decodeEmissive(alpha);
                }
            }
            allFramesEmissive /= lanternImage.width * lanternImage.height;
            assertTrue(Math.abs(allFramesEmissive - lantern[2]) > 5.0e-4,
                "lantern frames differ enough to distinguish first-frame averaging");
        }
    }

    @Test
    void labPbrDecodeHelpersExposeProductionMaterialProperties() throws Exception {
        try (ZipFile zip = new ZipFile(locateProductionPack().toFile())) {
            // Iron, gold and copper blocks use the LabPBR predefined metal ids on every texel.
            final LabPbrAtlasLoader.DecodedImage iron =
                decode(zip, SIDECAR_BLOCK + "iron_block_s.png");
            assertEquals(230, uniformGreen(iron), "iron_block _s G is the predefined iron id 230");
            assertTrue(LabPbrAtlas.isMetal(230));
            assertEquals(0.0f, LabPbrAtlas.decodeDielectricF0(230), 0.0f,
                "metal id decodes to zero dielectric F0");
            assertEquals(1.0f, LabPbrSidecar.average(iron.argb, iron.width, iron.height)[1], 0.0f,
                "iron_block average metalness is one");

            assertEquals(231, uniformGreen(decode(zip, SIDECAR_BLOCK + "gold_block_s.png")),
                "gold_block _s G is the predefined gold id 231");
            assertTrue(LabPbrAtlas.isMetal(231));
            assertEquals(234, uniformGreen(decode(zip, SIDECAR_BLOCK + "copper_block_s.png")),
                "copper_block _s G is the predefined copper id 234");
            assertTrue(LabPbrAtlas.isMetal(234));

            // Oxidized copper is rough dielectric patina, not metal: G=128 everywhere.
            final LabPbrAtlasLoader.DecodedImage patina =
                decode(zip, SIDECAR_BLOCK + "oxidized_copper_s.png");
            assertEquals(LabPbrAtlas.rgba(25, 128, 0, 0), patina.argb[0],
                "oxidized_copper _s (0,0) production bytes");
            for (int pixel : patina.argb) {
                final int g = (pixel >>> 8) & 0xFF;
                assertEquals(128, g, "oxidized copper patina G=128 (dielectric) on every texel");
                assertFalse(LabPbrAtlas.isMetal(g), "cutout/patina dielectric is not metal");
                assertEquals(128.0f / 255.0f * 0.08f,
                    LabPbrAtlas.decodeDielectricF0(g), 1.0e-7f,
                    "patina dielectric F0 = G/255*0.08");
                assertEquals(0, (pixel >>> 24) & 0xFF, "patina does not emit");
            }
            final float patinaExpectedRoughness = 1.0f - 25.0f / 255.0f;
            assertEquals(patinaExpectedRoughness * patinaExpectedRoughness,
                LabPbrAtlas.decodeRoughness(25), 1.0e-6f,
                "oxidized_copper R=25 decodes to high roughness (~0.8135)");
            assertTrue(LabPbrAtlas.decodeRoughness(25) > 0.80f,
                "oxidized copper patina roughness is high");

            // Glowstone emits across the whole surface: alpha 96..235 on all 256 texels.
            final LabPbrAtlasLoader.DecodedImage glowstone =
                decode(zip, SIDECAR_BLOCK + "glowstone_s.png");
            int glowMaxAlpha = 0;
            for (int pixel : glowstone.argb) {
                final int alpha = (pixel >>> 24) & 0xFF;
                assertTrue(alpha >= 1 && alpha <= 254,
                    "glowstone alpha must be emissive 1..254, got " + alpha);
                glowMaxAlpha = Math.max(glowMaxAlpha, alpha);
            }
            assertEquals(235, glowMaxAlpha, "glowstone peak emissive alpha in the production zip");
            assertEquals(206.0f / 255.0f, LabPbrAtlas.decodeEmissive(206), 1.0e-7f,
                "glowstone A=206 decodes to linear emission 206/255");
            assertEquals(235.0f / 255.0f, LabPbrAtlas.decodeEmissive(235), 1.0e-7f,
                "glowstone peak A=235 decodes to linear emission 235/255");
            assertEquals(0.0f, LabPbrAtlas.decodeEmissive(255), 0.0f,
                "A=255 is the ignore sentinel, never emission");
            assertTrue(LabPbrSidecar.average(glowstone.argb, glowstone.width, glowstone.height)[2]
                > 0.50f, "glowstone emissive average is substantial");

            // Lantern emission is localized in the first 16x16 frame: exactly 20 of 256 texels
            // have alpha 1..229, including the bright core at (2,5); 236 are alpha 0.
            final LabPbrAtlasLoader.DecodedImage lantern =
                decode(zip, SIDECAR_BLOCK + "lantern_s.png");
            int lanternEmitting = 0;
            int lanternDark = 0;
            for (int y = 0; y < TILE; y++) {
                for (int x = 0; x < TILE; x++) {
                    final int alpha =
                        (lantern.argb[y * lantern.width + x] >>> 24) & 0xFF;
                    assertTrue(alpha <= 229, "lantern alpha stays below the 255 sentinel");
                    if (alpha == 0) {
                        lanternDark++;
                    } else {
                        lanternEmitting++;
                    }
                }
            }
            assertEquals(20, lanternEmitting, "lantern first-frame emissive texel count");
            assertEquals(236, lanternDark, "lantern first-frame non-emissive texel count");
            assertEquals(0, (lantern.argb[0] >>> 24) & 0xFF,
                "lantern corner (0,0) has no emission");
            assertEquals(LabPbrAtlas.rgba(65, 128, 0, 229), lantern.argb[5 * TILE + 2],
                "lantern bright core (2,5) emission alpha 229");
            assertEquals(229.0f / 255.0f, LabPbrAtlas.decodeEmissive(229), 1.0e-7f,
                "lantern peak A=229 decodes to linear emission 229/255");
            assertEquals(0.0f, LabPbrAtlas.decodeEmissive(0), 0.0f,
                "lantern dark texels decode to zero emission");

            // Water is smooth dielectric with SSS in B across all 32 frames: R 199..204,
            // G 64, B 103, A 0 everywhere.
            final LabPbrAtlasLoader.DecodedImage water =
                decode(zip, SIDECAR_BLOCK + "water_still_s.png");
            for (int pixel : water.argb) {
                final int r = (pixel >>> 16) & 0xFF;
                final int g = (pixel >>> 8) & 0xFF;
                final int b = pixel & 0xFF;
                final int a = (pixel >>> 24) & 0xFF;
                assertTrue(r >= 199 && r <= 204, "water_still R in 199..204, got " + r);
                assertTrue(LabPbrAtlas.decodeRoughness(r) <= 0.049f,
                    "water R=199..204 decodes to low roughness <= 0.049");
                assertEquals(64, g, "water_still G=64 dielectric F0");
                assertEquals(103, b, "water_still B=103 subsurface scattering");
                assertEquals(0, a, "water_still does not emit");
            }
            assertEquals(0.048227605f, LabPbrAtlas.decodeRoughness(199), 1.0e-7f,
                "water full-strip minimum R=199 decodes to roughness ~0.04823");
            assertEquals(0.04f, LabPbrAtlas.decodeRoughness(204), 1.0e-7f,
                "water R=204 reaches the 0.04 roughness floor");
            final float waterR200 = 1.0f - 200.0f / 255.0f;
            assertEquals(waterR200 * waterR200, LabPbrAtlas.decodeRoughness(200), 1.0e-7f,
                "water R=200 decodes to (1 - 200/255)^2");
            assertEquals(64.0f / 255.0f * 0.08f, LabPbrAtlas.decodeDielectricF0(64), 1.0e-7f,
                "water G=64 is F0 ~0.0201");
            assertEquals(0.0f, LabPbrAtlas.decodePorosity(103), 0.0f,
                "water B=103 is above the 0..64 porosity range");
            assertEquals(0.2f, LabPbrAtlas.decodeSubsurfaceScattering(103), 1.0e-6f,
                "water B=103 decodes to SSS (103-65)/190 = 0.2");
            assertTrue(LabPbrSidecar.average(water.argb, water.width, water.height)[0] < 0.05f,
                "water average roughness is below 0.05");

            // Transparent oak_leaves cutout texels (84 where base alpha == 0) stay neutral:
            // _s (128,128,0,0) dielectric/no-metal/no-emission, _n (128,128,255,0) flat/AO=255/
            // height=0. The 172 opaque texels are dielectric/non-emissive with SSS B=170.
            final LabPbrAtlasLoader.DecodedImage leavesBase =
                decode(zip, BASE_BLOCK + "oak_leaves.png");
            final LabPbrAtlasLoader.DecodedImage leavesSpecular =
                decode(zip, SIDECAR_BLOCK + "oak_leaves_s.png");
            final LabPbrAtlasLoader.DecodedImage leavesNormal =
                decode(zip, SIDECAR_BLOCK + "oak_leaves_n.png");
            int cutoutTexels = 0;
            int opaqueTexels = 0;
            for (int i = 0; i < leavesBase.argb.length; i++) {
                final int baseAlpha = (leavesBase.argb[i] >>> 24) & 0xFF;
                final int s = leavesSpecular.argb[i];
                final int n = leavesNormal.argb[i];
                if (baseAlpha == 0) {
                    cutoutTexels++;
                    assertEquals(LabPbrAtlas.rgba(128, 128, 0, 0), s,
                        "oak_leaves cutout _s texel must be (128,128,0,0)");
                    assertEquals(LabPbrAtlas.rgba(128, 128, 255, 0), n,
                        "oak_leaves cutout _n texel must be (128,128,255,0)");
                    final int g = (s >>> 8) & 0xFF;
                    assertFalse(LabPbrAtlas.isMetal(g),
                        "cutout texel G=128 is dielectric, never metal");
                    assertEquals(128.0f / 255.0f * 0.08f,
                        LabPbrAtlas.decodeDielectricF0(g), 1.0e-7f,
                        "cutout texel keeps the neutral dielectric F0");
                    assertEquals(0.0f, LabPbrAtlas.decodeEmissive((s >>> 24) & 0xFF), 0.0f,
                        "cutout texel A=0 has no emission");
                    assertEquals(0.0f, LabPbrAtlas.decodePorosity(s & 0xFF), 0.0f,
                        "cutout texel B=0 has no porosity/SSS");
                    assertEquals(128, (n >>> 16) & 0xFF, "cutout _n R=128 flat normal X");
                    assertEquals(128, (n >>> 8) & 0xFF, "cutout _n G=128 flat normal Y");
                    assertEquals(255, n & 0xFF, "cutout _n B=255 full AO");
                    assertEquals(0, (n >>> 24) & 0xFF, "cutout _n A=0 height");
                } else {
                    opaqueTexels++;
                    final int g = (s >>> 8) & 0xFF;
                    assertFalse(LabPbrAtlas.isMetal(g),
                        "opaque oak_leaves texels are dielectric leaves");
                    assertEquals(0, (s >>> 24) & 0xFF,
                        "opaque oak_leaves texels do not emit");
                    assertEquals(170, s & 0xFF,
                        "opaque oak_leaves texels carry SSS in B=170");
                }
            }
            assertEquals(84, cutoutTexels, "oak_leaves base-alpha-zero cutout texel count");
            assertEquals(172, opaqueTexels, "oak_leaves opaque texel count");
            assertEquals(0.0f, LabPbrSidecar.average(leavesSpecular.argb,
                leavesSpecular.width, leavesSpecular.height)[1], 0.0f,
                "cutout neutrality keeps oak_leaves average metalness zero");
            assertEquals(0.0f, LabPbrSidecar.average(leavesSpecular.argb,
                leavesSpecular.width, leavesSpecular.height)[2], 0.0f,
                "cutout neutrality keeps oak_leaves average emissive zero");
        }
    }

    private static Path locateProductionPack() {
        final List<Path> starts = List.of(
            Path.of("").toAbsolutePath().normalize(),
            Path.of(System.getProperty("user.dir")).toAbsolutePath().normalize());
        for (Path start : starts) {
            for (Path dir = start; dir != null; dir = dir.getParent()) {
                final Path candidate = dir.resolve("dist").resolve(PACK_FILE_NAME);
                if (Files.isRegularFile(candidate)) {
                    return candidate.toAbsolutePath().normalize();
                }
            }
        }
        throw new AssertionError("dist/" + PACK_FILE_NAME
            + " was not found by ascending from the Gradle working directory " + starts);
    }

    private static String sha256(Path file) throws Exception {
        final MessageDigest digest = MessageDigest.getInstance("SHA-256");
        try (InputStream in = Files.newInputStream(file)) {
            final byte[] buffer = new byte[8192];
            int read;
            while ((read = in.read(buffer)) > 0) {
                digest.update(buffer, 0, read);
            }
        }
        return HexFormat.of().formatHex(digest.digest());
    }

    private static LabPbrAtlasLoader.DecodedImage decode(ZipFile zip, String entryName)
        throws Exception {
        final ZipEntry entry = zip.getEntry(entryName);
        assertNotNull(entry, "production zip is missing entry " + entryName);
        try (InputStream in = zip.getInputStream(entry)) {
            final LabPbrAtlasLoader.DecodedImage image = LabPbrAtlasLoader.decodePng(in);
            assertNotNull(image, "LabPbrAtlasLoader.decodePng returned null for " + entryName);
            assertTrue(image.width > 0 && image.height > 0, entryName + " positive dimensions");
            assertEquals(image.width * image.height, image.argb.length,
                entryName + " ARGB pixel count");
            return image;
        }
    }

    private static float[] averageOf(ZipFile zip, String name) throws Exception {
        final LabPbrAtlasLoader.DecodedImage specular =
            decode(zip, SIDECAR_BLOCK + name + "_s.png");
        final float[] average =
            LabPbrSidecar.average(specular.argb, specular.width, specular.height);
        assertNotNull(average, "LabPbrSidecar.average returned null for " + name);
        return average;
    }

    private static int uniformGreen(LabPbrAtlasLoader.DecodedImage image) {
        final int green = (image.argb[0] >>> 8) & 0xFF;
        for (int pixel : image.argb) {
            assertEquals(green, (pixel >>> 8) & 0xFF,
                "G channel must be uniform across this production sidecar");
        }
        return green;
    }
}
