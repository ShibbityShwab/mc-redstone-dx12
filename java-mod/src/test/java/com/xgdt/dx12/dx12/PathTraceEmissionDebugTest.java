package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.awt.image.BufferedImage;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import javax.imageio.ImageIO;
import org.junit.jupiter.api.Test;

/**
 * Source/CPU contract test for the opt-in primary-emission debug view
 * ({@code DX12_PT_EMISSION_DEBUG=1|brightness}, also reachable as
 * {@code DX12_PT_MATERIAL_DEBUG=emission}) and for the LabPBR {@code _s} emissive-alpha
 * breadcrumbs that localize an empty emission channel to the atlas build versus a later stage.
 *
 * <p>No GPU or native call is made here.
 */
final class PathTraceEmissionDebugTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path REPO = locateRepoRoot();

    private static Path locateRepoRoot() {
        try {
            Path location = Path.of(PathTraceEmissionDebugTest.class.getProtectionDomain()
                .getCodeSource().getLocation().toURI());
            for (Path directory = location; directory != null; directory = directory.getParent()) {
                if (Files.isRegularFile(directory.resolve("java-mod").resolve(PASS_RELATIVE))) {
                    return directory;
                }
            }
        } catch (Exception ignored) {
            // Fall through to the relative candidates below.
        }
        for (Path candidate : List.of(Path.of(""), Path.of(".."), Path.of("java-mod", ".."))) {
            Path root = candidate.toAbsolutePath().normalize();
            if (Files.isRegularFile(root.resolve("java-mod").resolve(PASS_RELATIVE))) {
                return root;
            }
        }
        throw new IllegalStateException("cannot locate repository root for " + PASS_RELATIVE);
    }

    private static String read(String relative) throws IOException {
        return Files.readString(REPO.resolve(relative)).replace("\r\n", "\n");
    }

    private static String source() throws IOException {
        return read("java-mod/" + PASS_RELATIVE);
    }

    /** Body of a {@code private static final String NAME = """ ... """;} text block. */
    private static String shader(String source, String name) {
        String opener = "private static final String " + name + " = \"\"\"";
        int start = source.indexOf(opener);
        assertTrue(start >= 0, "missing shader text block " + name);
        int bodyStart = start + opener.length();
        int end = source.indexOf("\"\"\";", bodyStart);
        assertTrue(end > bodyStart, "unterminated shader text block " + name);
        return source.substring(bodyStart, end);
    }

    private static String norm(String text) {
        return text.replaceAll("\\s+", " ").trim();
    }

    @Test
    void emissionDebugEnvAndMaterialDebugAliasAreDefaultOffAndNeverSilentlyRemapped() {
        assertEquals("DX12_PT_EMISSION_DEBUG", Dx12PathTracePass.EMISSION_DEBUG_ENV);
        for (String off : new String[] {null, "", "  ", "0", "off", "false", "no", "unknown",
                "enabled", "3"}) {
            assertEquals(Dx12PathTracePass.EMISSION_DEBUG_OFF,
                Dx12PathTracePass.emissionDebugMode(off), "must be off: " + off);
        }
        for (String raw : new String[] {"1", "on", "ON", " true ", "Yes", "raw", "lineAR"}) {
            assertEquals(Dx12PathTracePass.EMISSION_DEBUG_RAW,
                Dx12PathTracePass.emissionDebugMode(raw), "raw: " + raw);
        }
        for (String bright : new String[] {"2", "brightness", "BRIGHT", "aces", "tonemap"}) {
            assertEquals(Dx12PathTracePass.EMISSION_DEBUG_BRIGHTNESS,
                Dx12PathTracePass.emissionDebugMode(bright), "brightness: " + bright);
        }
        assertEquals(Dx12PathTracePass.DEBUG_EMISSION,
            Dx12PathTracePass.materialDebugMode("emission"));
        assertEquals(Dx12PathTracePass.DEBUG_EMISSION,
            Dx12PathTracePass.materialDebugMode(" EMISSIVE "));
        assertEquals("emission", Dx12PathTracePass.materialDebugViewName(
            Dx12PathTracePass.DEBUG_EMISSION));
        assertEquals("raw", Dx12PathTracePass.emissionDebugViewName(
            Dx12PathTracePass.EMISSION_DEBUG_RAW));
        assertEquals("brightness", Dx12PathTracePass.emissionDebugViewName(
            Dx12PathTracePass.EMISSION_DEBUG_BRIGHTNESS));
        assertEquals("off", Dx12PathTracePass.emissionDebugViewName(
            Dx12PathTracePass.EMISSION_DEBUG_OFF));
        // Precedence: emission debug (env or material-debug alias) > material debug > full
        // primary > guided.
        assertEquals(Dx12PathTracePass.MODE_GUIDED, Dx12PathTracePass.previewMode(
            false, Dx12PathTracePass.DEBUG_OFF, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_FULL_PRIMARY, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_OFF, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_MATERIAL_DEBUG, Dx12PathTracePass.previewMode(
            false, Dx12PathTracePass.DEBUG_F0, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_EMISSION_DEBUG, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_MOSAIC, Dx12PathTracePass.EMISSION_DEBUG_BRIGHTNESS));
        assertEquals(Dx12PathTracePass.MODE_EMISSION_DEBUG, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_EMISSION, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals("EMISSION_DEBUG", Dx12PathTracePass.previewModeName(
            Dx12PathTracePass.MODE_EMISSION_DEBUG));
    }

    @Test
    void emissionDebugShaderReadsOnlyT6AndHasExplicitSentinelsForSkyAndMissingCopy()
        throws IOException {
        String source = source();
        String body = shader(source, "EMISSION_DEBUG_BASE_PS");
        String normBody = norm(body);
        assertTrue(body.contains("Texture2D<float4> PrimaryEmission : register(t6);"),
            "emission debug must read the emission copy at t6");
        assertTrue(normBody.contains("float4 raw = PrimaryEmission.Load(int3(p, 0));"));
        assertTrue(normBody.contains("if (raw.a < 0.5) return float4(0.012, 0.016, 0.024, 1.0);"),
            "uncovered/sky sentinel");
        assertTrue(normBody.contains("return float4(saturate(rgb * 0.25), 1.0);"),
            "raw linear view with quarter scale");
        assertTrue(normBody.contains("return float4(AcesFitted(rgb * 2.0), 1.0);"),
            "ACES-fitted brightness view");
        assertTrue(normBody.contains("return float4(1.0, 0.0, 1.0, 1.0);"),
            "missing-copy magenta sentinel");
        assertTrue(body.contains("#if PT_EMISSION_AVAILABLE"));
        assertTrue(body.contains("#if PT_EMISSION_DEBUG_VIEW == 1"));
        // Only the emission texture is declared/read: no RR signals, guide, carrier or history.
        for (String forbidden : new String[] {"SceneColor", "DirectDiffuse", "IndirectDiffuse",
                "DirectSpecular", "IndirectSpecular", "PrimaryGuide", "History", "AcesFitted("}) {
            if ("AcesFitted(".equals(forbidden)) {
                continue; // defined locally for the brightness branch
            }
            assertFalse(body.contains(forbidden), "emission debug must not read " + forbidden);
        }
        assertTrue(body.contains("AcesFitted("));
        // The view selector is embedded as a compile-time define; EMISSION_DEBUG_PS is the only
        // shader built with it.
        assertTrue(source.contains("static final String EMISSION_DEBUG_PS ="));
        assertTrue(source.contains(
            "\"#define PT_EMISSION_DEBUG_VIEW \" + EMISSION_DEBUG_VIEW + \"\\n\" + EMISSION_DEBUG_BASE_PS;"));
        assertTrue(Dx12PathTracePass.EMISSION_DEBUG_PS.startsWith(
            "#define PT_EMISSION_DEBUG_VIEW " + Dx12PathTracePass.EMISSION_DEBUG_VIEW + "\n"));
        assertFalse(shader(source, "MATERIAL_DEBUG_BASE_PS").contains("PrimaryEmission"));
    }

    @Test
    void emissionDebugIsModeGatedHistoryFreeAndLogsItsView() throws IOException {
        String source = source();
        String normSource = norm(source);
        assertTrue(source.contains("} else if (mode == MODE_EMISSION_DEBUG) {"));
        assertTrue(source.contains("source = EMISSION_DEBUG_PS;"));
        // Dense preview inputs stay t0..t8 (nine) without history; emission debug never uses the
        // history pipeline (its mode branch is guarded in run()).
        assertTrue(source.contains("new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);"));
        assertTrue(normSource.contains("boolean wantHistory = PREVIEW_MODE != MODE_MATERIAL_DEBUG "
            + "&& PREVIEW_MODE != MODE_EMISSION_DEBUG && historyContinuous(f);"));
        // The full-primary tone-map is not used: emission debug goes through plain sRGB encode.
        assertTrue(normSource.contains("final String source = mode == MODE_FULL_PRIMARY "
            + "? TONEMAP_FULL_PRIMARY_PS : TONEMAP_PS;"));
        assertTrue(source.contains("preview mode=EMISSION_DEBUG env="));
        assertTrue(source.contains("source=t6(PrimaryEmission RGBA16F linear-HDR u10 copy)"));
        assertTrue(source.contains("unavailable(magenta)"));
        assertTrue(source.contains("AcesFitted(linear*2)->sRGB"));
        assertTrue(source.contains("raw linear*0.25->sRGB"));
        // The emission copy still gates the shader read through the existing PT_EMISSION_
        // AVAILABLE define; the debug mode does not bypass it.
        assertTrue(source.contains(
            "final String shader = guideDefine(dedicated) + emissionDefine(emission)\n"
                + "                + specularGuideDefine(f0Guide) + guidedModulationDefine() + source;"));
    }

    @Test
    void labpbrEmissiveAlphaSurvivesPngDecodeAndIsCountedInTheAtlas() throws Exception {
        // Synthetic LabPBR 1.3 _s texel: smoothness 120, F0 128, B 0, emissive alpha 100.
        int pixel = LabPbrAtlas.rgba(120, 128, 0, 100);
        byte[] png = rgbaPng(4, 4, pixel);
        LabPbrAtlasLoader.DecodedImage decoded = LabPbrAtlasLoader.decodePng(
            new ByteArrayInputStream(png));
        assertNotNull(decoded, "ImageIO must decode the synthetic RGBA PNG");
        assertEquals(4, decoded.width);
        assertEquals(4, decoded.height);
        assertEquals(pixel, decoded.argb[0], "RGB and non-opaque emissive alpha must survive");
        assertEquals(100, (decoded.argb[0] >>> 24) & 0xFF);

        LabPbrAtlas atlas = new LabPbrAtlas(8, 8);
        atlas.blitSpecular(2, 1, 4, 4, decoded.argb, decoded.width, decoded.height);
        assertEquals(pixel, atlas.specularPixel(2, 1));
        assertEquals(100, (atlas.specularPixel(5, 4) >>> 24) & 0xFF);
        assertEquals(16L, atlas.emissiveTexelCount(), "all 16 copied texels are emissive");
        assertEquals(0L, atlas.emissiveSentinelTexelCount());
        // The untouched neutral fill (alpha 0) is not counted as emissive or sentinel.
        assertEquals(0, (atlas.specularPixel(0, 0) >>> 24) & 0xFF);
        // The opposite control: alpha 0 yields no emissive texels; alpha 255 is the sentinel.
        LabPbrAtlas zero = new LabPbrAtlas(4, 4);
        zero.blitSpecular(0, 0, 4, 4, new int[16], 4, 4);
        assertEquals(0L, zero.emissiveTexelCount());
        LabPbrAtlas sentinel = new LabPbrAtlas(4, 4);
        sentinel.blitSpecular(0, 0, 4, 4, rgbaFill(16, 255), 4, 4);
        assertEquals(0L, sentinel.emissiveTexelCount());
        assertEquals(16L, sentinel.emissiveSentinelTexelCount());
        // The runtime summary surfaces the atlas emissive count next to the sidecar counts.
        String loader = read("java-mod/src/main/java/com/xgdt/dx12/dx12/LabPbrAtlasLoader.java");
        assertTrue(loader.contains("+ \" _s.emissiveTexels=\" + emissiveTexels"));
        assertTrue(loader.contains("+ \" _s.alpha255=\" + emissiveSentinelTexels"));
    }

    private static int[] rgbaFill(int count, int alpha) {
        int p = LabPbrAtlas.rgba(120, 128, 0, alpha);
        int[] pixels = new int[count];
        java.util.Arrays.fill(pixels, p);
        return pixels;
    }

    private static byte[] rgbaPng(int w, int h, int argb) throws IOException {
        BufferedImage image = new BufferedImage(w, h, BufferedImage.TYPE_INT_ARGB);
        int[] row = new int[w];
        java.util.Arrays.fill(row, argb);
        for (int y = 0; y < h; y++) {
            image.setRGB(0, y, w, 1, row, 0, w);
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        assertTrue(ImageIO.write(image, "png", out), "PNG writer available");
        return out.toByteArray();
    }
}
