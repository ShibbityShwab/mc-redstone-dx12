package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * Source/CPU contract for the opt-in full-primary quality slice: shader-side auto exposure,
 * optional Reinhard transfer, and the guide-edge-aware 3x3 spatial denoise. The default guided
 * preview never receives any of these defines and keeps its exact shader sources. No GPU or
 * native call is made here; numeric auto-exposure expectations use the CPU mirror.
 */
final class PathTraceFullPrimaryQualityTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path PASS = locate(PASS_RELATIVE);

    private static Path locate(String relative) {
        try {
            Path location = Path.of(PathTraceFullPrimaryQualityTest.class.getProtectionDomain()
                .getCodeSource().getLocation().toURI());
            for (Path directory = location; directory != null; directory = directory.getParent()) {
                Path direct = directory.resolve(relative);
                if (Files.isRegularFile(direct)) {
                    return direct;
                }
                Path nested = directory.resolve("java-mod").resolve(relative);
                if (Files.isRegularFile(nested)) {
                    return nested;
                }
            }
        } catch (Exception ignored) {
            // Fall through to the relative candidates below.
        }
        for (Path candidate : List.of(Path.of(relative), Path.of("java-mod", relative))) {
            if (Files.isRegularFile(candidate)) {
                return candidate;
            }
        }
        throw new IllegalStateException("cannot locate " + relative);
    }

    private static String source() throws IOException {
        return Files.readString(PASS).replace("\r\n", "\n");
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
    void envNamesAndParsersHaveDocumentedDefaultsAndFallbacks() throws IOException {
        assertEquals("DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE",
            Dx12PathTracePass.FULL_PRIMARY_AUTO_EXPOSURE_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_AUTO_KEY",
            Dx12PathTracePass.FULL_PRIMARY_AUTO_KEY_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_TONEMAP",
            Dx12PathTracePass.FULL_PRIMARY_TONEMAP_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_DENOISE",
            Dx12PathTracePass.FULL_PRIMARY_DENOISE_ENV);
        assertEquals(0.10f, Dx12PathTracePass.FULL_PRIMARY_AUTO_KEY_DEFAULT, 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.FULL_PRIMARY_DENOISE_DEFAULT, 0.0f);
        assertEquals(0.05f, Dx12PathTracePass.AUTO_EXPOSURE_MIN_GAIN, 0.0f);
        assertEquals(8.0f, Dx12PathTracePass.AUTO_EXPOSURE_MAX_GAIN, 0.0f);

        // Auto exposure: default ON for full-primary; only explicit off values disable it.
        for (String on : new String[] {null, "", "  ", "1", "on", "ON", "true", "yes", "auto"}) {
            assertTrue(Dx12PathTracePass.autoExposureOn(on), "auto exposure must default on: " + on);
        }
        for (String off : new String[] {"0", "off", "OFF", "false", "no", " No "}) {
            assertFalse(Dx12PathTracePass.autoExposureOn(off), "explicit off: " + off);
        }

        // Auto key: positive finite float, default 0.10 for blank/invalid.
        for (String bad : new String[] {null, "", "  ", "0", "-0.5", "nan", "NaN", "Infinity",
                "-Infinity", "abc", "1e999"}) {
            assertEquals(0.10f, Dx12PathTracePass.autoKey(bad), "auto key fallback: " + bad);
        }
        assertEquals(0.2f, Dx12PathTracePass.autoKey(" 0.2 "), 0.0f);
        assertEquals(2.5f, Dx12PathTracePass.autoKey("2.5"), 0.0f);

        // Tone-map: ACES is the default for blank/unrecognised values; explicit Reinhard only.
        for (String aces : new String[] {null, "", "aces", "ACES", "0", "filmic", "unknown"}) {
            assertEquals(Dx12PathTracePass.TONEMAP_ACES, Dx12PathTracePass.tonemapMode(aces),
                "tone-map must default to ACES: " + aces);
        }
        for (String reinhard : new String[] {"reinhard", "REINHARD", "  Reinhard ", "1"}) {
            assertEquals(Dx12PathTracePass.TONEMAP_REINHARD,
                Dx12PathTracePass.tonemapMode(reinhard), "reinhard: " + reinhard);
        }
        assertEquals("aces", Dx12PathTracePass.tonemapName(Dx12PathTracePass.TONEMAP_ACES));
        assertEquals("reinhard", Dx12PathTracePass.tonemapName(Dx12PathTracePass.TONEMAP_REINHARD));

        // Denoise strength: unset/blank/invalid -> default 1.0; off/0 -> 0; numeric clamped.
        for (String def : new String[] {null, "", "  ", "bogus", "nan", "Infinity", "-Infinity"}) {
            assertEquals(1.0f, Dx12PathTracePass.denoiseStrength(def), "denoise default: " + def);
        }
        for (String off : new String[] {"0", "0.0", "-1", "off", "false", "no"}) {
            assertEquals(0.0f, Dx12PathTracePass.denoiseStrength(off), "denoise off: " + off);
        }
        for (String on : new String[] {"1", "1.0", "on", "true", "yes", "5"}) {
            assertEquals(1.0f, Dx12PathTracePass.denoiseStrength(on), "denoise on: " + on);
        }
        assertEquals(0.35f, Dx12PathTracePass.denoiseStrength(" 0.35 "), 0.0f);

        String source = source();
        assertTrue(source.contains(
            "static final boolean FULL_PRIMARY_AUTO_EXPOSURE_ENABLED =\n"
                + "        autoExposureOn(System.getenv(FULL_PRIMARY_AUTO_EXPOSURE_ENV));"));
        assertTrue(source.contains(
            "static final float FULL_PRIMARY_AUTO_KEY =\n"
                + "        positiveFinite(System.getenv(FULL_PRIMARY_AUTO_KEY_ENV), "
                + "FULL_PRIMARY_AUTO_KEY_DEFAULT);"));
        assertTrue(source.contains(
            "static final int FULL_PRIMARY_TONEMAP_MODE =\n"
                + "        tonemapMode(System.getenv(FULL_PRIMARY_TONEMAP_ENV));"));
        assertTrue(source.contains(
            "static final float FULL_PRIMARY_DENOISE_STRENGTH =\n"
                + "        denoiseStrength(System.getenv(FULL_PRIMARY_DENOISE_ENV));"));
    }

    @Test
    void autoExposureCpuMirrorAndToneMapShaderContract() throws IOException {
        assertEquals(1.0f, Dx12PathTracePass.autoExposureGain(0.10f, 0.10f), 1.0e-6f);
        assertEquals(2.0f, Dx12PathTracePass.autoExposureGain(0.05f, 0.10f), 1.0e-6f);
        // A near-black frame cannot demand more than 8x; a very bright frame cannot go below 0.05.
        assertEquals(8.0f, Dx12PathTracePass.autoExposureGain(0.0f, 0.10f), 1.0e-6f);
        assertEquals(8.0f, Dx12PathTracePass.autoExposureGain(0.001f, 0.10f), 1.0e-6f);
        assertEquals(0.05f, Dx12PathTracePass.autoExposureGain(5.0f, 0.10f), 1.0e-6f);
        assertEquals(0.5f, Dx12PathTracePass.autoExposureGain(0.4f, 0.2f), 1.0e-6f);

        String template = shader(source(), "TONEMAP_FULL_PRIMARY_TEMPLATE_PS");
        String tone = norm(template);
        // Defaults baked into the unprefixed template equal the full-primary defaults.
        assertTrue(tone.contains("#ifndef PT_FULL_AUTO_EXPOSURE #define PT_FULL_AUTO_EXPOSURE 1 #endif"));
        assertTrue(tone.contains("#ifndef PT_FULL_AUTO_KEY #define PT_FULL_AUTO_KEY 0.10 #endif"));
        assertTrue(tone.contains("#ifndef PT_FULL_TONEMAP_REINHARD #define PT_FULL_TONEMAP_REINHARD 0 #endif"));
        // 8x8 stratified grid, deterministic Load points for every pixel, robust log average.
        assertTrue(tone.contains("LinearColor.GetDimensions(0, w, h, levels);"));
        assertTrue(tone.contains("for (int gy = 0; gy < 8; ++gy)"));
        assertTrue(tone.contains("for (int gx = 0; gx < 8; ++gx)"));
        assertTrue(tone.contains("uint sx = min((uint)((gx + 0.5) * 0.125 * (float)w), maxX);"));
        assertTrue(tone.contains("uint sy = min((uint)((gy + 0.5) * 0.125 * (float)h), maxY);"));
        assertTrue(tone.contains("float3 s = max(LinearColor.Load(int3(sx, sy, 0)).rgb, 0.0);"));
        assertTrue(tone.contains("float lum = clamp(dot(s, PT_LUMA), PT_AUTO_LUM_FLOOR, 64.0);"));
        assertTrue(tone.contains("if (lum <= PT_AUTO_HIGHLIGHT)"));
        assertTrue(tone.contains("if (litCount >= 8u)"));
        assertTrue(tone.contains("float avgLum = exp(logSum / count);"));
        assertTrue(tone.contains("return clamp(PT_FULL_AUTO_KEY / max(avgLum, PT_AUTO_LUM_FLOOR), PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);"));
        for (String constant : List.of("PT_AUTO_LUM_FLOOR = 0.01;", "PT_AUTO_HIGHLIGHT = 0.75;",
                "PT_AUTO_MIN_GAIN = 0.05;", "PT_AUTO_MAX_GAIN = 8.0;")) {
            assertTrue(tone.contains(constant), "auto exposure constant missing: " + constant);
        }
        // main(): auto gain before the manual multiplier, ACES default branch and Reinhard opt-in.
        int load = tone.indexOf("float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);");
        int autoGain = tone.indexOf("#if PT_FULL_AUTO_EXPOSURE c *= FullPrimaryAutoExposure(); #endif");
        int reinhardBranch = tone.indexOf("#if PT_FULL_TONEMAP_REINHARD");
        int aces = tone.indexOf("c = AcesFitted(c * PT_EXPOSURE);");
        int reinhardFormula = tone.indexOf("float3 x = c * PT_EXPOSURE; c = x / (1.0 + x);");
        int srgb = tone.indexOf("return float4(LinearToSrgb(c), 1.0);");
        assertTrue(load >= 0 && autoGain > load && reinhardBranch > autoGain
            && reinhardFormula > reinhardBranch && aces > reinhardFormula && srgb > aces,
            "tone-map order must be load -> auto gain -> (Reinhard | ACES * PT_EXPOSURE) -> sRGB");
        assertTrue(tone.contains("#if PT_FULL_AUTO_EXPOSURE c *= FullPrimaryAutoExposure(); #endif"));
        // The default (unprefixed) generated source still contains the parsed manual exposure.
        String generated = Dx12PathTracePass.TONEMAP_FULL_PRIMARY_PS;
        assertTrue(generated.contains("static const float PT_EXPOSURE = "
            + Float.toString(Dx12PathTracePass.FULL_PRIMARY_EXPOSURE) + ";"));
        assertEquals(norm(template.replace("__PT_FULL_EXPOSURE__",
            Float.toString(Dx12PathTracePass.FULL_PRIMARY_EXPOSURE))), norm(generated));
        // PT_FULL_* names never appear in the default guided tone-map.
        assertFalse(shader(source(), "TONEMAP_PS").contains("PT_FULL_"));
        assertFalse(shader(source(), "TONEMAP_PS").contains("AutoExposure"));
        assertFalse(shader(source(), "TONEMAP_PS").contains("Reinhard"));
    }

    @Test
    void fullPrimaryDenoiseIsGuideEdgeAware3x3AndRunsBeforeEmission() throws IOException {
        String source = source();
        String literal = shader(source, "FULL_PRIMARY_PS");
        String full = norm(literal);
        assertTrue(full.contains("#ifndef PT_FULL_DENOISE #define PT_FULL_DENOISE 1 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_DENOISE_STRENGTH #define PT_FULL_DENOISE_STRENGTH 1.0 #endif"));
        // Neighbour reconstruction reuses the reapply-once contract and the same decoders.
        assertTrue(full.contains("float3 FullPrimaryNeighbour(uint2 q, out bool nCovered, out float3 nDiffuseAlbedo, out float3 nSpecularF0)"));
        assertTrue(full.contains("nDiffuse = nDiffuseAlbedo * (NonNeg(ndd.rgb) + NonNeg(nid.rgb));"));
        assertTrue(full.contains("nSpecular = nSpecularF0 * (NonNeg(nds.rgb) + NonNeg(nis.rgb));"));
        assertTrue(full.contains("return nCovered ? (nDiffuse + nSpecular) : NonNeg(ndd.rgb);"));
        assertTrue(full.contains("float3 DenoiseFullPrimary(uint2 p, float3 center, bool covered, float3 diffuseAlbedo, float3 specularF0)"));
        // 3x3 neighbourhood, coverage sentinel mismatch rejected, guide-only weight.
        assertTrue(full.contains("for (int dy = -1; dy <= 1; ++dy)"));
        assertTrue(full.contains("for (int dx = -1; dx <= 1; ++dx)"));
        assertTrue(full.contains("if (nCovered != covered) continue;"));
        assertTrue(full.contains("float3 dF0 = nSpecularF0 - specularF0;"));
        assertTrue(full.contains("float guideDist2 = dot(dAlbedo, dAlbedo) + 2.0 * dot(dF0, dF0);"));
        assertTrue(full.contains("float w = exp(-guideDist2 / (2.0 * 0.12 * 0.12));"));
        assertTrue(full.contains("return sum / max(weightSum, 1.0e-5);"));
        // main(): base radiance -> opt-out spatial denoise -> additive emission -> return.
        String base = "float3 radiance = covered ? (diffuse + specular) : NonNeg(dd.rgb);";
        String denoise = "float3 denoised = DenoiseFullPrimary(p, radiance, covered, diffuseAlbedo, specularF0);";
        String strength = "radiance = lerp(radiance, denoised, PT_FULL_DENOISE_STRENGTH);";
        String emissionAdd = "radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb);";
        String fullReturn = "return float4(radiance, 1.0);";
        for (String token : List.of(base, denoise, strength, emissionAdd, fullReturn)) {
            assertTrue(full.contains(token), "missing full-primary token: " + token);
        }
        assertTrue(full.indexOf(base) < full.indexOf(denoise)
            && full.indexOf(denoise) < full.indexOf(strength)
            && full.indexOf(strength) < full.indexOf(emissionAdd)
            && full.indexOf(emissionAdd) < full.indexOf(fullReturn),
            "denoise must sit between reconstruction and additive emission");
        // History variant is still FULL_PRIMARY_PS + the unchanged Stage-C clamp/mix.
        assertTrue(source.contains("FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS"));
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertTrue(source.contains("current.rgb = lerp(current.rgb, ch, 0.65);"));
        // Default guided composite never gets full-primary quality switches or denoise helpers.
        String guided = shader(source, "COMPOSITE_PS");
        assertFalse(guided.contains("PT_FULL_"));
        assertFalse(guided.contains("DenoiseFullPrimary"));
        assertFalse(guided.contains("FullPrimaryNeighbour"));
        assertTrue(guided.contains("Texture2D<float4> SceneColor : register(t0);"));
    }

    @Test
    void optionDefinesArePrependedOnlyForFullPrimaryPipelinesAndLogged() throws IOException {
        String source = source();
        String defs = Dx12PathTracePass.fullPrimaryDefine(false, 0.0f, false, 0.2f,
            Dx12PathTracePass.TONEMAP_REINHARD);
        assertEquals("#define PT_FULL_DENOISE 0\n"
            + "#define PT_FULL_DENOISE_STRENGTH 0.0\n"
            + "#define PT_FULL_AUTO_EXPOSURE 0\n"
            + "#define PT_FULL_AUTO_KEY 0.2\n"
            + "#define PT_FULL_TONEMAP_REINHARD 1\n", defs);
        String onDefs = Dx12PathTracePass.fullPrimaryDefine(true, 1.0f, true, 0.25f,
            Dx12PathTracePass.TONEMAP_ACES);
        assertEquals("#define PT_FULL_DENOISE 1\n"
            + "#define PT_FULL_DENOISE_STRENGTH 1.0\n"
            + "#define PT_FULL_AUTO_EXPOSURE 1\n"
            + "#define PT_FULL_AUTO_KEY 0.25\n"
            + "#define PT_FULL_TONEMAP_REINHARD 0\n", onDefs);
        // The runtime define builder mirrors the static env fields.
        String active = Dx12PathTracePass.fullPrimaryDefine();
        assertTrue(active.contains("#define PT_FULL_AUTO_EXPOSURE "
            + (Dx12PathTracePass.FULL_PRIMARY_AUTO_EXPOSURE_ENABLED ? "1" : "0") + "\n"));
        assertTrue(active.contains("#define PT_FULL_AUTO_KEY "
            + Float.toString(Dx12PathTracePass.FULL_PRIMARY_AUTO_KEY) + "\n"));
        assertTrue(active.contains("#define PT_FULL_TONEMAP_REINHARD "
            + (Dx12PathTracePass.FULL_PRIMARY_TONEMAP_MODE == Dx12PathTracePass.TONEMAP_REINHARD
                ? "1" : "0") + "\n"));
        assertTrue(active.contains("#define PT_FULL_DENOISE "
            + (Dx12PathTracePass.FULL_PRIMARY_DENOISE_STRENGTH > 0.0f ? "1" : "0") + "\n"));

        // Both full-primary pipelines prepend the option defines; guided/debug paths keep source.
        assertTrue(source.contains(
            "final String pipelineShader = mode == MODE_FULL_PRIMARY\n"
                + "                ? fullPrimaryDefine() + shader : shader;"));
        assertTrue(source.contains(
            "final String pipelineShader = mode == MODE_FULL_PRIMARY\n"
                + "            ? fullPrimaryDefine() + shader : shader;"));
        assertTrue(source.contains(
            "final String pipelineSource = mode == MODE_FULL_PRIMARY\n"
                + "            ? fullPrimaryDefine() + source : source;"));
        assertTrue(source.contains("Dx12ShaderPackRenderer.FULLSCREEN_VS, pipelineShader, formatOrdinal,"));
        assertTrue(source.contains("Dx12ShaderPackRenderer.FULLSCREEN_VS, pipelineSource, outputFormatOrdinal,"));
        // Modes stay keyed into the PSO caches; the env values are static final class-init reads.
        assertTrue(source.contains("&& compositeMode == mode"));
        assertTrue(source.contains("&& historyPipelineMode == mode"));
        assertTrue(source.contains("&& tonemapMode == mode"));
        // The once-only mechanism log reports the selected quality options.
        for (String token : List.of("+ \" autoExposure=\"", "+ \" autoKey=\" + FULL_PRIMARY_AUTO_KEY",
                "+ \" tonemap=\" + tonemapName(FULL_PRIMARY_TONEMAP_MODE)",
                "+ \" denoise=\" + FULL_PRIMARY_DENOISE_STRENGTH",
                "\"autoExposure*exposure\"", "\"exposure\"", "? \"Reinhard\" : \"ACES\"")) {
            assertTrue(source.contains(token), "mechanism log token missing: " + token);
        }
    }
}
