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
        assertEquals("DX12_PT_FULL_PRIMARY_GAIN_PASS",
            Dx12PathTracePass.FULL_PRIMARY_GAIN_PASS_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_EXPOSURE_EMA",
            Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_EXPOSURE_EMA_STEP",
            Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_STEP_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_GAIN_LOG",
            Dx12PathTracePass.FULL_PRIMARY_GAIN_LOG_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_GAIN_LOG_INTERVAL",
            Dx12PathTracePass.FULL_PRIMARY_GAIN_LOG_INTERVAL_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_VALIDATE_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_LO",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_LO_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_HI",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_HI_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_HISTORY_BIAS",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_BIAS_ENV);
        assertEquals("DX12_PT_FULL_PRIMARY_HISTORY_WEIGHT",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_WEIGHT_ENV);
        assertEquals(0.10f, Dx12PathTracePass.FULL_PRIMARY_AUTO_KEY_DEFAULT, 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.FULL_PRIMARY_DENOISE_DEFAULT, 0.0f);
        assertEquals(0.75f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_LO_DEFAULT, 0.0f);
        assertEquals(1.25f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_HI_DEFAULT, 0.0f);
        assertEquals(0.02f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_BIAS_DEFAULT, 0.0f);
        assertEquals(0.65f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_WEIGHT_DEFAULT, 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_DEFAULT, 0.0f);
        assertEquals(0.25f, Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_ON, 0.0f);
        assertEquals(2.0f, Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_STEP_DEFAULT, 0.0f);
        assertEquals(30, Dx12PathTracePass.FULL_PRIMARY_GAIN_LOG_INTERVAL_DEFAULT);
        assertEquals(0.05f, Dx12PathTracePass.AUTO_EXPOSURE_MIN_GAIN, 0.0f);
        assertEquals(8.0f, Dx12PathTracePass.AUTO_EXPOSURE_MAX_GAIN, 0.0f);

        // Auto exposure: default ON for full-primary; only explicit off values disable it.
        for (String on : new String[] {null, "", "  ", "1", "on", "ON", "true", "yes", "auto"}) {
            assertTrue(Dx12PathTracePass.autoExposureOn(on), "auto exposure must default on: " + on);
        }
        for (String off : new String[] {"0", "off", "OFF", "false", "no", " No "}) {
            assertFalse(Dx12PathTracePass.autoExposureOn(off), "explicit off: " + off);
        }
        // The gain pass and gain log use the same default-on/off vocabulary.
        assertTrue(Dx12PathTracePass.autoExposureOn(null));
        assertFalse(Dx12PathTracePass.autoExposureOn("off"));
        // EMA alpha: default off, on = 0.25, numeric clamped [0,1], invalid -> off.
        for (String off : new String[] {null, "", "  ", "0", "0.0", "off", "false", "no",
                "nan", "Infinity", "-1", "abc"}) {
            assertEquals(0.0f, Dx12PathTracePass.exposureEmaAlpha(off), "ema off: " + off);
        }
        assertEquals(0.25f, Dx12PathTracePass.exposureEmaAlpha("on"), 0.0f);
        assertEquals(0.25f, Dx12PathTracePass.exposureEmaAlpha("TRUE"), 0.0f);
        assertEquals(0.4f, Dx12PathTracePass.exposureEmaAlpha(" 0.4 "), 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.exposureEmaAlpha("9"), 0.0f);
        // EMA per-frame ratio clamp: default 2.0; explicit off disables via large sentinel.
        for (String def : new String[] {null, "", "  ", "nan", "Infinity", "abc"}) {
            assertEquals(2.0f, Dx12PathTracePass.exposureEmaStep(def), "step default: " + def);
        }
        for (String off : new String[] {"0", "0.0", "off", "false", "no"}) {
            assertEquals(Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED,
                Dx12PathTracePass.exposureEmaStep(off), "step disabled: " + off);
        }
        assertEquals(1.0f, Dx12PathTracePass.exposureEmaStep("0.25"), 0.0f);
        assertEquals(4.0f, Dx12PathTracePass.exposureEmaStep(" 4 "), 0.0f);
        assertEquals(16.0f, Dx12PathTracePass.exposureEmaStep("99"), 0.0f);
        // Gain log cadence: default 30, clamped [1, 600], invalid -> 30.
        for (String def : new String[] {null, "", "  ", "abc", "1.5"}) {
            assertEquals(30, Dx12PathTracePass.gainLogInterval(def), "interval: " + def);
        }
        assertEquals(1, Dx12PathTracePass.gainLogInterval("0"));
        assertEquals(600, Dx12PathTracePass.gainLogInterval("9999"));
        assertEquals(45, Dx12PathTracePass.gainLogInterval(" 45 "));
        // History sweep hooks: positive finite clamped to their documented ranges.
        assertEquals(0.75f, Dx12PathTracePass.historyFactor(null, 0.75f, 0f, 1f), 0.0f);
        assertEquals(0.5f, Dx12PathTracePass.historyFactor("0.5", 0.75f, 0f, 1f), 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.historyFactor("9", 0.75f, 0f, 1f), 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.historyFactor("-2", 0.75f, 0f, 1f), 0.0f);
        assertEquals(1.25f, Dx12PathTracePass.historyFactor("bogus", 1.25f, 1f, 10f), 0.0f);
        assertEquals(10.0f, Dx12PathTracePass.historyFactor("50", 1.25f, 1f, 10f), 0.0f);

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
        // EMA CPU mirror: no previous gain seeds from raw; otherwise lerp + ratio clamp + bounds.
        assertEquals(4.0f, Dx12PathTracePass.exposureEmaGain(0.0f, 4.0f, 0.25f, 2.0f), 1.0e-6f);
        assertEquals(3.5f, Dx12PathTracePass.exposureEmaGain(4.0f, 2.0f, 0.25f, 2.0f), 1.0e-6f);
        assertEquals(2.0f, Dx12PathTracePass.exposureEmaGain(4.0f, 0.5f, 1.0f, 2.0f), 1.0e-6f);
        assertEquals(8.0f, Dx12PathTracePass.exposureEmaGain(4.0f, 8.0f, 1.0f, 2.0f), 1.0e-6f);
        assertEquals(0.5f, Dx12PathTracePass.exposureEmaGain(4.0f, 0.5f, 1.0f,
            Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED), 1.0e-6f);
        assertEquals(0.05f, Dx12PathTracePass.exposureEmaGain(0.05f, 0.0001f, 1.0f, 16.0f),
            1.0e-6f);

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
        // Default path consumes the 1x1 gain target (t1); the else branch is the old per-pixel
        // formula, retained for DX12_PT_FULL_PRIMARY_GAIN_PASS=0 A/B.
        int load = tone.indexOf("float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);");
        int autoGain = tone.indexOf("#if PT_FULL_AUTO_EXPOSURE #if PT_FULL_GAIN_PASS");
        int gainLoad = tone.indexOf("c *= AutoExposure.Load(int3(0, 0, 0)).r;");
        int fallback = tone.indexOf("c *= FullPrimaryAutoExposure();");
        int autoEnd = tone.indexOf("#endif #endif", fallback);
        int reinhardBranch = tone.indexOf("#if PT_FULL_TONEMAP_REINHARD");
        int aces = tone.indexOf("c = AcesFitted(c * PT_EXPOSURE);");
        int reinhardFormula = tone.indexOf("float3 x = c * PT_EXPOSURE; c = x / (1.0 + x);");
        int srgb = tone.indexOf("return float4(LinearToSrgb(c), 1.0);");
        assertTrue(load >= 0 && autoGain > load && gainLoad > autoGain && fallback > gainLoad
            && autoEnd > fallback && reinhardBranch > autoEnd
            && reinhardFormula > reinhardBranch && aces > reinhardFormula && srgb > aces,
            "tone-map order must be load -> auto gain -> (Reinhard | ACES * PT_EXPOSURE) -> sRGB");
        assertTrue(tone.contains("Texture2D<float4> AutoExposure : register(t1);"));
        assertTrue(tone.contains("#if PT_FULL_GAIN_PASS"));
        assertTrue(tone.contains("#ifndef PT_FULL_GAIN_PASS #define PT_FULL_GAIN_PASS 0 #endif"));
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

        // Once-per-frame 1x1 gain shader: identical grid statistic, EMA history at t1, and the
        // exposed (finalGain, rawGain, avgLum) channels the tone-map/log consume.
        String gain = norm(shader(source(), "FULL_PRIMARY_GAIN_PS"));
        for (String token : List.of(
                "Texture2D<float4> LinearColor : register(t0);",
                "Texture2D<float4> PreviousGain : register(t1);",
                "LinearColor.GetDimensions(0, w, h, levels);",
                "for (int gy = 0; gy < 8; ++gy)",
                "for (int gx = 0; gx < 8; ++gx)",
                "uint sx = min((uint)((gx + 0.5) * 0.125 * (float)w), maxX);",
                "uint sy = min((uint)((gy + 0.5) * 0.125 * (float)h), maxY);",
                "float3 s = max(LinearColor.Load(int3(sx, sy, 0)).rgb, 0.0);",
                "float lum = clamp(dot(s, PT_LUMA), PT_AUTO_LUM_FLOOR, 64.0);",
                "if (lum <= PT_AUTO_HIGHLIGHT)",
                "if (litCount >= 8u)",
                "avgLum = exp(logSum / count);",
                "return clamp(PT_FULL_AUTO_KEY / max(avgLum, PT_AUTO_LUM_FLOOR), PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);",
                "#if PT_GAIN_HISTORY",
                "float prev = PreviousGain.Load(int3(0, 0, 0)).r;",
                "float mixed = lerp(prev, raw, PT_FULL_EXPOSURE_EMA_ALPHA);",
                "float step = max(PT_FULL_EXPOSURE_EMA_STEP, 1.0);",
                "mixed = clamp(mixed, prev / step, prev * step);",
                "return float4(gain, raw, avgLum, 1.0);")) {
            assertTrue(gain.contains(token), "gain shader token missing: " + token);
        }
        // The two copies of the grid statistic must not drift: every sampled formula token is
        // present in both shaders (the function names/return differ by design).
        for (String shared : List.of(
                "uint maxX = max(w, 1u) - 1u;",
                "uint maxY = max(h, 1u) - 1u;",
                "uint sx = min((uint)((gx + 0.5) * 0.125 * (float)w), maxX);",
                "uint sy = min((uint)((gy + 0.5) * 0.125 * (float)h), maxY);",
                "float3 s = max(LinearColor.Load(int3(sx, sy, 0)).rgb, 0.0);",
                "float lum = clamp(dot(s, PT_LUMA), PT_AUTO_LUM_FLOOR, 64.0);",
                "float lg = log(lum);",
                "if (lum <= PT_AUTO_HIGHLIGHT)",
                "if (litCount >= 8u)",
                "return clamp(PT_FULL_AUTO_KEY / max(avgLum, PT_AUTO_LUM_FLOOR), PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);")) {
            assertTrue(tone.contains(shared), "tone-map grid token drifted: " + shared);
            assertTrue(gain.contains(shared), "gain-pass grid token drifted: " + shared);
        }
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
        String fullReturn = "return float4(radiance, historyTag);";
        for (String token : List.of(base, denoise, strength, emissionAdd, fullReturn)) {
            assertTrue(full.contains(token), "missing full-primary token: " + token);
        }
        assertTrue(full.indexOf(base) < full.indexOf(denoise)
            && full.indexOf(denoise) < full.indexOf(strength)
            && full.indexOf(strength) < full.indexOf(emissionAdd)
            && full.indexOf(emissionAdd) < full.indexOf(fullReturn),
            "denoise must sit between reconstruction and additive emission");
        // History variant is still FULL_PRIMARY_PS + the Stage-C clamp/mix, now parameterized
        // by the sweep defines (defaults 0.75 / 1.25 / 0.02 / 0.65 reproduce the old values).
        assertTrue(source.contains("FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS"));
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertTrue(source.contains("current.rgb = lerp(current.rgb, ch, PT_FULL_HISTORY_WEIGHT);"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_CLAMP_LO #define PT_FULL_HISTORY_CLAMP_LO 0.75 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_CLAMP_HI #define PT_FULL_HISTORY_CLAMP_HI 1.25 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_BIAS #define PT_FULL_HISTORY_BIAS 0.02 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_WEIGHT #define PT_FULL_HISTORY_WEIGHT 0.65 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_VALIDATE #define PT_FULL_HISTORY_VALIDATE 0 #endif"));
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
                + "                ? fullPrimaryDefine() + fullPrimaryHistoryDefine() + shader : shader;"));
        assertTrue(source.contains(
            "final String pipelineShader = mode == MODE_FULL_PRIMARY\n"
                + "            ? fullPrimaryDefine() + fullPrimaryHistoryDefine() + shader : shader;"));
        assertTrue(source.contains(
            "final String pipelineSource = mode == MODE_FULL_PRIMARY\n"
                + "            ? fullPrimaryDefine() + fullPrimaryGainDefine() + source : source;"));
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
                "\"autoExposure*exposure\"", "\"exposure\"", "? \"Reinhard\" : \"ACES\"",
                "+ \" exposureEval=\"", "+ \" emaAlpha=\" + FULL_PRIMARY_EXPOSURE_EMA",
                "+ \" emaStepClamp=\" + FULL_PRIMARY_EXPOSURE_EMA_STEP",
                "+ \" historyValidate=\"", "+ \" historyClamp=\"",
                "+ \" historyWeight=\" + FULL_PRIMARY_HISTORY_WEIGHT")) {
            assertTrue(source.contains(token), "mechanism log token missing: " + token);
        }

        // New gain/EMA and history sweep define builders emit exact HLSL literals.
        assertEquals("#define PT_FULL_GAIN_PASS 1\n"
            + "#define PT_FULL_EXPOSURE_EMA_ALPHA 0.25\n"
            + "#define PT_FULL_EXPOSURE_EMA_STEP 2.0\n",
            Dx12PathTracePass.fullPrimaryGainDefine(true, 0.25f, 2.0f));
        assertEquals("#define PT_FULL_GAIN_PASS 0\n"
            + "#define PT_FULL_EXPOSURE_EMA_ALPHA 0.0\n"
            + "#define PT_FULL_EXPOSURE_EMA_STEP 1000000.0\n",
            Dx12PathTracePass.fullPrimaryGainDefine(false, 0.0f,
                Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED));
        assertEquals("#define PT_GAIN_HISTORY 1\n",
            Dx12PathTracePass.gainHistoryDefine(true));
        assertEquals("#define PT_GAIN_HISTORY 0\n",
            Dx12PathTracePass.gainHistoryDefine(false));
        assertEquals("#define PT_FULL_HISTORY_VALIDATE 1\n"
            + "#define PT_FULL_HISTORY_CLAMP_LO 0.5\n"
            + "#define PT_FULL_HISTORY_CLAMP_HI 1.5\n"
            + "#define PT_FULL_HISTORY_BIAS 0.01\n"
            + "#define PT_FULL_HISTORY_WEIGHT 0.8\n",
            Dx12PathTracePass.fullPrimaryHistoryDefine(true, 0.5f, 1.5f, 0.01f, 0.8f));
        assertTrue(Dx12PathTracePass.fullPrimaryGainDefine().contains("#define PT_FULL_GAIN_PASS "
            + (Dx12PathTracePass.FULL_PRIMARY_GAIN_PASS_ACTIVE ? "1" : "0") + "\n"));
        assertTrue(Dx12PathTracePass.fullPrimaryHistoryDefine().startsWith(
            "#define PT_FULL_HISTORY_VALIDATE "
                + (Dx12PathTracePass.FULL_PRIMARY_HISTORY_VALIDATE ? "1" : "0") + "\n"));
    }

    @Test
    void gainPassResourcesPipelinesAndTonemapBindingAreFullPrimaryOnly() throws IOException {
        String source = source();
        String run = source.substring(source.indexOf("boolean run(long ctx"),
            source.indexOf("private void closeTargets()"));
        // Two 1x1 RGBA16F targets are allocated and closed with the full-primary targets.
        assertTrue(source.contains("new Dx12GpuTexture(\n"
            + "                GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_RENDER_ATTACHMENT,\n"
            + "                \"rt-path-trace auto exposure \" + i, GpuFormat.RGBA16_FLOAT, 1, 1, 1, 1);"));
        assertTrue(source.contains("private final Dx12GpuTexture[] gainTextures = new Dx12GpuTexture[2];"));
        assertTrue(source.contains("private final Dx12GpuTextureView[] gainViews = new Dx12GpuTextureView[2];"));
        assertTrue(source.contains("closeGainTargets();"));
        assertTrue(source.contains("ensureGainTargets();"));
        assertTrue(source.contains("if (fullPrimaryGain) {\n            ensureGainTargets();\n        }"));
        // Gain pipelines: 2-SRV 1x1 draw, history define and a seed path.
        assertTrue(source.contains("final long gainPipelineHandle = fullPrimaryGain\n"
            + "            ? fullPrimaryGainPipeline(gainEmaHistory) : 0L;"));
        assertTrue(source.contains("fullPrimaryDefine() + fullPrimaryGainDefine()\n"
            + "                + gainHistoryDefine(true) + FULL_PRIMARY_GAIN_PS"));
        assertTrue(source.contains("fullPrimaryDefine() + fullPrimaryGainDefine()\n"
            + "            + gainHistoryDefine(false) + FULL_PRIMARY_GAIN_PS"));
        assertTrue(source.contains("Dx12Native.dx12BeginRenderPass(ctx,\n"
            + "                new long[]{gainTextures[gainWrite].handle()}, new int[]{0},\n"
            + "                new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, 1, 1);"));
        // Auto exposure is on only for full-primary; guided/default keeps the single-SRV
        // TONEMAP_PS and never receives the PT_FULL_* gain/history defines.
        assertTrue(source.contains("final boolean gainPass = mode == MODE_FULL_PRIMARY"
            + " && FULL_PRIMARY_GAIN_PASS_ACTIVE;"));
        assertTrue(source.contains("gainPass ? new int[]{3, 3} : new int[]{3}, 0, 0);"));
        assertTrue(source.contains("&& tonemapGainPass == gainPass"));
        assertTrue(run.contains("if (fullPrimaryGain) {\n                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of("));
        assertTrue(run.contains("gainTextures[gainWrite], gainViews[gainWrite],\n"
            + "                        GpuFormat.RGBA16_FLOAT.ordinal(), 3)),"));
        String guidedTone = shader(source, "TONEMAP_PS");
        for (String forbidden : List.of("PT_FULL_", "PT_GAIN_HISTORY", "AutoExposure", "AcesFitted")) {
            assertFalse(guidedTone.contains(forbidden),
                "guided tone-map must not receive full-primary gain code: " + forbidden);
        }
    }

    @Test
    void historyCoverageAndGuideTagGateIsOptInWithSweepDefaults() throws IOException {
        String source = source();
        String full = norm(shader(source, "FULL_PRIMARY_PS"));
        // The tag is written only when validation is compiled in; default compile keeps the
        // historical alpha 1.0 path so RGB/alpha are byte-identical for the default.
        assertTrue(full.contains("#if PT_FULL_HISTORY_VALIDATE float historyTag = FullPrimaryHistoryTag(covered, diffuseAlbedo, specularF0); #else float historyTag = 1.0; #endif"));
        assertTrue(full.contains("if (!covered) return 0.0;"));
        assertTrue(full.contains("uint3 a = (uint3)round(saturate(diffuseAlbedo) * 255.0);"));
        assertTrue(full.contains("uint3 f = (uint3)round(saturate(specularF0) * 127.0);"));
        assertTrue(full.contains("return 0.5 + 0.5 * (float)(h & 255u) / 255.0;"));
        // History uses the sweep defines; defaults reproduce the old 0.75/1.25/0.02/0.65.
        // (FULL_PRIMARY_HISTORY_PS is assembled by string replacement, so these fragments are
        // asserted on the Java source of that replacement.)
        for (String token : List.of(
                "float3 lo = max(0.0, current.rgb * PT_FULL_HISTORY_CLAMP_LO",
                "- PT_FULL_HISTORY_BIAS);",
                "float3 hi = current.rgb * PT_FULL_HISTORY_CLAMP_HI",
                "+ PT_FULL_HISTORY_BIAS;",
                "float3 ch = clamp(hist.rgb, lo, hi);",
                "#if PT_FULL_HISTORY_VALIDATE",
                "bool curCovered = current.a >= 0.5;",
                "bool histCovered = hist.a >= 0.5;",
                "bool validTag = curCovered == histCovered",
                "&& abs(current.a - hist.a) <= 0.0015;",
                "if (!validTag || any(isnan(hist.rgb)) || any(isinf(hist.rgb)))",
                "return current;",
                "current.rgb = lerp(current.rgb, ch, PT_FULL_HISTORY_WEIGHT);")) {
            assertTrue(source.contains(token), "history gate token missing: " + token);
        }
        // Default validate is compiled off; defaults for the sweep constants stay unchanged.
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_VALIDATE #define PT_FULL_HISTORY_VALIDATE 0 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_CLAMP_LO #define PT_FULL_HISTORY_CLAMP_LO 0.75 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_CLAMP_HI #define PT_FULL_HISTORY_CLAMP_HI 1.25 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_BIAS #define PT_FULL_HISTORY_BIAS 0.02 #endif"));
        assertTrue(full.contains("#ifndef PT_FULL_HISTORY_WEIGHT #define PT_FULL_HISTORY_WEIGHT 0.65 #endif"));
        // The gate is full-primary only: guided history keeps its literal clamp/mix.
        int guidedStart = source.indexOf("private static final String COMPOSITE_HISTORY_PS = COMPOSITE_PS");
        int guidedEnd = source.indexOf("private static final String TONEMAP_PS", guidedStart);
        String guidedHistory = source.substring(guidedStart, guidedEnd);
        assertFalse(guidedHistory.contains("PT_FULL_HISTORY"));
        assertTrue(guidedHistory.contains("current.rgb = lerp(current.rgb, ch, 0.65);"));
        assertTrue(guidedHistory.contains("current.rgb * 0.75 - 0.02"));
        assertTrue(guidedHistory.contains("current.rgb * 1.25 + 0.02"));
    }

    @Test
    void exposureEmaReadbackLogAndContinuityAreCpuTestable() throws IOException {
        String source = source();
        // Native dx12RtRadianceStats summary format -> (finalGain, rawGain, avgLum).
        String summary = "full-primary-auto-exposure 1x1 5-band luminance/rgb/lit "
            + "(rows sampled down the frame) | y0:1.234/4.000/3.500/0.025 lit100% | "
            + " maxLum=1.234 -> radiance present";
        float[] parsed = Dx12PathTracePass.parseGainBandStats(summary);
        assertEquals(3, parsed.length);
        assertEquals(4.0f, parsed[0], 1.0e-4f);
        assertEquals(3.5f, parsed[1], 1.0e-4f);
        assertEquals(0.025f, parsed[2], 1.0e-4f);
        assertEquals(null, Dx12PathTracePass.parseGainBandStats(null));
        assertEquals(null, Dx12PathTracePass.parseGainBandStats("no band"));
        String line = Dx12PathTracePass.formatGainLog(4.0f, 3.5f, 0.025f, 0.10f, 0.25f, 2.0f, 120);
        for (String token : List.of("full-primary auto-exposure", "gain=4.0000", "raw=3.5000",
                "avgLum=0.0250", "key=0.100", "ema=0.250", "stepClamp=2.0", "frame=120",
                "1x1 RGBA16F readback")) {
            assertTrue(line.contains(token), "gain log token missing: " + token);
        }
        // Runtime wiring: readback uses the existing diagnostics export on the previous target;
        // continuity resets on frame gap/size/teleport and uses a separate valid latch.
        assertTrue(source.contains("Dx12Native.dx12RtRadianceStats(gainTextureHandle,"));
        assertTrue(source.contains("private boolean gainHistoryContinuous(Frame f)"));
        assertTrue(source.contains("f.frameIndex != lastGainFrame + 1"));
        assertTrue(source.contains("lastGainWidth != f.width || lastGainHeight != f.height"));
        assertTrue(source.contains("float limit = FULL_PRIMARY_EXPOSURE_TELEPORT_DISTANCE;"));
        assertTrue(source.contains("dx * dx + dy * dy + dz * dz <= limit * limit;"));
        assertTrue(source.contains("final boolean gainPreviousValid = fullPrimaryGain && gainValid;"));
        assertTrue(source.contains("gainValid = false;"));
        assertTrue(source.contains("gainValid = true;"));
        // EMA history is compiled in only when alpha > 0 and the continuity gate passes.
        assertTrue(source.contains("FULL_PRIMARY_EXPOSURE_EMA > 0.0f\n"
            + "            && gainHistoryContinuous(f);"));
        assertTrue(source.contains("? fullPrimaryGainPipeline(gainEmaHistory) : 0L;"));
        assertTrue(source.contains("if (FULL_PRIMARY_GAIN_LOG_ENABLED && gainPreviousValid\n"
            + "                && ++gainLogCounter >= FULL_PRIMARY_GAIN_LOG_INTERVAL) {"));
    }
}
