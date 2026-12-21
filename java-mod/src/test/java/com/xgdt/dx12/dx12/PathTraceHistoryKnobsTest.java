package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * Default-off contract for the opt-in full-primary history validity tag, history clamp/weight
 * sweep knobs and the additive primary-emission scale A/B knob. No GPU or native call is made:
 * these tests pin the env parsers, the pure tag/encoding helpers, and the generated shader source
 * (bit-for-bit unchanged when the env switches are unset).
 */
final class PathTraceHistoryKnobsTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path PASS = locate(PASS_RELATIVE);

    private static Path locate(String relative) {
        try {
            Path location = Path.of(PathTraceHistoryKnobsTest.class.getProtectionDomain()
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
    void envParsersAndStaticWiringAreDefaultOff() throws IOException {
        assertEquals("DX12_PT_FULL_HISTORY_VALIDATE",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_VALIDATE_ENV);
        assertEquals("DX12_PT_FULL_HISTORY_CLAMP",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_ENV);
        assertEquals("DX12_PT_FULL_HISTORY_WEIGHT",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_WEIGHT_ENV);
        assertEquals("DX12_PT_FULL_HISTORY_MISMATCH_WEIGHT",
            Dx12PathTracePass.FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT_ENV);
        assertEquals("DX12_PT_PRIMARY_EMISSION_SCALE",
            Dx12PathTracePass.PRIMARY_EMISSION_SCALE_ENV);
        assertEquals(0.25f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_DEFAULT, 0.0f);
        assertEquals(0.65f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_WEIGHT_DEFAULT, 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT_DEFAULT, 0.0f);
        assertEquals(0.02f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP_BIAS, 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.PRIMARY_EMISSION_SCALE_DEFAULT, 0.0f);
        assertEquals(4.0f, Dx12PathTracePass.PRIMARY_EMISSION_SCALE_MAX, 0.0f);

        // The validation switch uses the existing off-by-default flag vocabulary.
        for (String off : new String[] {null, "", "  ", "0", "false", "no", "off", "ONN"}) {
            assertFalse(Dx12PathTracePass.flag(off), "validate must default off: " + off);
        }
        for (String on : new String[] {"1", "on", "ON", "true", " yes "}) {
            assertTrue(Dx12PathTracePass.flag(on), "validate on: " + on);
        }

        // boundedFinite: blank/invalid/non-finite -> fallback; finite -> clamped to [min, max].
        for (String bad : new String[] {null, "", "  ", "bogus", "nan", "NaN", "Infinity",
                "-Infinity"}) {
            assertEquals(0.25f, Dx12PathTracePass.boundedFinite(bad, 0.25f, 0.0f, 2.0f),
                "history clamp fallback: " + bad);
            assertEquals(0.65f, Dx12PathTracePass.boundedFinite(bad, 0.65f, 0.0f, 1.0f),
                "history weight fallback: " + bad);
        }
        assertEquals(0.5f, Dx12PathTracePass.boundedFinite(" 0.5 ", 0.25f, 0.0f, 2.0f), 0.0f);
        assertEquals(2.0f, Dx12PathTracePass.boundedFinite("9", 0.25f, 0.0f, 2.0f), 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.boundedFinite("-3", 0.25f, 0.0f, 2.0f), 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.boundedFinite("2", 0.65f, 0.0f, 1.0f), 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.boundedFinite("-0.1", 0.65f, 0.0f, 1.0f), 0.0f);
        assertEquals(0.8f, Dx12PathTracePass.boundedFinite("0.8", 0.0f, 0.0f, 1.0f), 0.0f);

        // Primary-emission scale: default 1.0; explicit off/0 disables; numeric clamped [0, 4].
        for (String def : new String[] {null, "", "  ", "bogus", "nan", "NaN", "Infinity",
                "-Infinity"}) {
            assertEquals(1.0f, Dx12PathTracePass.emissionScale(def),
                "emission scale must default to 1.0: " + def);
        }
        for (String off : new String[] {"0", "0.0", "off", "OFF", "false", "no", "-1"}) {
            assertEquals(0.0f, Dx12PathTracePass.emissionScale(off), "emission off: " + off);
        }
        for (String on : new String[] {"1", "1.0", "on", "true", "yes"}) {
            assertEquals(1.0f, Dx12PathTracePass.emissionScale(on), "emission on: " + on);
        }
        assertEquals(0.5f, Dx12PathTracePass.emissionScale(" 0.5 "), 0.0f);
        assertEquals(2.5f, Dx12PathTracePass.emissionScale("2.5"), 0.0f);
        assertEquals(4.0f, Dx12PathTracePass.emissionScale("9"), 0.0f);

        String source = source();
        assertTrue(source.contains(
            "static final boolean FULL_PRIMARY_HISTORY_VALIDATE =\n"
                + "        flag(System.getenv(FULL_PRIMARY_HISTORY_VALIDATE_ENV));"));
        assertTrue(source.contains(
            "static final float FULL_PRIMARY_HISTORY_CLAMP = boundedFinite(\n"
                + "        System.getenv(FULL_PRIMARY_HISTORY_CLAMP_ENV), "
                + "FULL_PRIMARY_HISTORY_CLAMP_DEFAULT,\n"
                + "        0.0f, 2.0f);"));
        assertTrue(source.contains(
            "static final float FULL_PRIMARY_HISTORY_WEIGHT = boundedFinite(\n"
                + "        System.getenv(FULL_PRIMARY_HISTORY_WEIGHT_ENV), "
                + "FULL_PRIMARY_HISTORY_WEIGHT_DEFAULT,\n"
                + "        0.0f, 1.0f);"));
        assertTrue(source.contains(
            "static final float FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT = boundedFinite(\n"
                + "        System.getenv(FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT_ENV),\n"
                + "        FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT_DEFAULT, 0.0f, 1.0f);"));
        assertTrue(source.contains(
            "static final float PRIMARY_EMISSION_SCALE =\n"
                + "        emissionScale(System.getenv(PRIMARY_EMISSION_SCALE_ENV));"));

        // The test JVM runs with the switches unset: every knob is at its inactive default.
        assertFalse(Dx12PathTracePass.FULL_PRIMARY_HISTORY_VALIDATE);
        assertEquals(0.25f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_CLAMP, 0.0f);
        assertEquals(0.65f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_WEIGHT, 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.FULL_PRIMARY_HISTORY_MISMATCH_WEIGHT, 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.PRIMARY_EMISSION_SCALE, 0.0f);
    }

    @Test
    void defaultOffHistoryAndEmissionSourcesAreBitForBitUnchanged() throws IOException {
        String source = source();
        String oldBlock = "float4 current = float4(radiance, 1.0);\n"
            + "            float4 hist = History.Load(int3(p, 0));\n"
            + "            float3 lo = max(0.0, current.rgb * 0.75 - 0.02);\n"
            + "            float3 hi = current.rgb * 1.25 + 0.02;\n"
            + "            float3 ch = clamp(hist.rgb, lo, hi);\n"
            + "            current.rgb = lerp(current.rgb, ch, 0.65);\n"
            + "            return current;";
        assertEquals(oldBlock,
            Dx12PathTracePass.fullPrimaryHistoryBlock(false, 0.25f, 0.65f, 0.0f));
        // Mismatch weight is irrelevant without validation and must not alter the source.
        assertEquals(oldBlock,
            Dx12PathTracePass.fullPrimaryHistoryBlock(false, 0.25f, 0.65f, 0.75f));

        String expected = Dx12PathTracePass.fullPrimarySource()
            .replace("Texture2D<float4> IndirectSpecular : register(t4);",
                "Texture2D<float4> IndirectSpecular : register(t4);\n"
                    + "        Texture2D<float4> History : register(t7);")
            .replace("return float4(radiance, 1.0);", oldBlock);
        assertEquals(expected, Dx12PathTracePass.fullPrimaryHistorySource(),
            "unset history knobs must generate the previous full-primary history source exactly");
        assertFalse(Dx12PathTracePass.fullPrimaryHistorySource().contains("FullPrimaryHistoryTagCode"));
        assertFalse(Dx12PathTracePass.fullPrimaryHistorySource().contains("histWeight"));

        // The base templates still carry the literal, unscaled emission statements.
        String guided = shader(source, "COMPOSITE_PS");
        String full = shader(source, "FULL_PRIMARY_PS");
        assertTrue(guided.contains(Dx12PathTracePass.GUIDED_EMISSION_ADD));
        assertTrue(full.contains(Dx12PathTracePass.FULL_PRIMARY_EMISSION_ADD));
        assertFalse(guided.contains("PrimaryEmission.Load(int3(p, 0)).rgb *"));
        assertFalse(full.contains("PrimaryEmission.Load(int3(p, 0)).rgb *"));
        assertFalse(full.contains("FullPrimaryHistoryTagCode"));
        // At the default scale the guided source equals its text block with only the existing
        // compile-time specular-scale replacement: the emission-scale replace is an exact no-op.
        String guidedOpener = "private static final String COMPOSITE_PS = \"\"\"";
        int guidedStart = source.indexOf(guidedOpener) + guidedOpener.length();
        int guidedEnd = source.indexOf(
            "\"\"\".replace(\"static const float PT_SPECULAR_SCALE = 0.20;\"", guidedStart);
        assertTrue(guidedStart > 0 && guidedEnd > guidedStart);
        String guidedExpected = source.substring(guidedStart, guidedEnd).replace(
            "static const float PT_SPECULAR_SCALE = 0.20;",
            "static const float PT_SPECULAR_SCALE = " + Dx12PathTracePass
                .guidedSpecularLiteral(Dx12PathTracePass.GUIDED_SPECULAR_SCALE) + ";");
        assertEquals(norm(guidedExpected), norm(Dx12PathTracePass.compositeSource()),
            "unset emission scale must generate the previous guided composite source exactly");
        assertTrue(Dx12PathTracePass.compositeSource().contains(Dx12PathTracePass.GUIDED_EMISSION_ADD));
        assertTrue(Dx12PathTracePass.compositeSource().contains(
            "static const float PT_SPECULAR_SCALE = " + Dx12PathTracePass
                .guidedSpecularLiteral(Dx12PathTracePass.GUIDED_SPECULAR_SCALE) + ";"));
        assertTrue(Dx12PathTracePass.fullPrimarySource().contains(
            Dx12PathTracePass.FULL_PRIMARY_EMISSION_ADD));
        assertEquals(norm(full), norm(Dx12PathTracePass.fullPrimarySource()),
            "full-primary base template is byte-for-byte the text block");
        assertEquals("", Dx12PathTracePass.fullPrimaryHistoryHelpers());
        assertEquals("", Dx12PathTracePass.fullPrimaryHistoryHelpers());
        assertFalse(Dx12PathTracePass.fullPrimarySource().contains("FullPrimaryHistoryTagCode"));
        // FULL_PRIMARY_HISTORY_PS is still built from FULL_PRIMARY_PS by the two replacements.
        assertTrue(source.contains("FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS"));
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertTrue(source.contains("current.rgb = lerp(current.rgb, ch, 0.65);"));
    }

    @Test
    void emissionScaleHelpersKeepOneExactlyOriginalAndScaleOtherwise() {
        assertEquals(Dx12PathTracePass.GUIDED_EMISSION_ADD,
            Dx12PathTracePass.guidedEmissionAdd(1.0f));
        assertEquals(Dx12PathTracePass.FULL_PRIMARY_EMISSION_ADD,
            Dx12PathTracePass.fullPrimaryEmissionAdd(1.0f));
        assertEquals("outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb) * 0.500000);",
            Dx12PathTracePass.guidedEmissionAdd(0.5f));
        assertEquals("outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb) * 0.000000);",
            Dx12PathTracePass.guidedEmissionAdd(0.0f));
        assertEquals("radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb) * 0.000000;",
            Dx12PathTracePass.fullPrimaryEmissionAdd(0.0f));
        assertEquals("radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb) * 2.500000;",
            Dx12PathTracePass.fullPrimaryEmissionAdd(2.5f));
        assertEquals("0.250000", Dx12PathTracePass.hlsf(0.25f));
    }

    @Test
    void tunedHistoryBlockChangesWindowAndWeightAndTagGateOnlyWhenRequested() {
        String tuned = Dx12PathTracePass.fullPrimaryHistoryBlock(false, 0.5f, 0.8f, 0.0f);
        assertTrue(tuned.contains("current.rgb * 0.500000 - 0.020000"));
        assertTrue(tuned.contains("current.rgb * 1.500000 + 0.020000"));
        assertTrue(tuned.contains("current.rgb = lerp(current.rgb, ch, 0.800000);"));
        assertFalse(tuned.contains("tagCode"));
        assertFalse(tuned.contains("histWeight"));

        String tagged = Dx12PathTracePass.fullPrimaryHistoryBlock(true, 0.25f, 0.65f, 0.0f);
        assertTrue(tagged.contains("current.rgb * 0.750000 - 0.020000"));
        assertTrue(tagged.contains("current.rgb * 1.250000 + 0.020000"));
        assertTrue(tagged.contains(
            "uint tagCode = FullPrimaryHistoryTagCode(covered, diffuseAlbedo, specularF0);"));
        assertTrue(tagged.contains("float histWeight = 0.650000;"));
        assertTrue(tagged.contains(
            "if (hist.a != 1.0 && (hist.a < 0.0 || hist.a > 2.0 ||"
                + " FullPrimaryHistoryStoredCode(hist.a) != tagCode))"));
        assertTrue(tagged.contains("histWeight = 0.000000;"));
        assertTrue(tagged.contains("current.rgb = lerp(current.rgb, ch, histWeight);"));
        assertTrue(tagged.contains("current.a = FullPrimaryHistoryTagAlpha(tagCode);"));
        assertTrue(tagged.contains("return current;"));

        String mixed = Dx12PathTracePass.fullPrimaryHistoryBlock(true, 0.4f, 0.8f, 0.3f);
        assertTrue(mixed.contains("current.rgb * 0.600000 - 0.020000"));
        assertTrue(mixed.contains("current.rgb * 1.400000 + 0.020000"));
        assertTrue(mixed.contains("float histWeight = 0.800000;"));
        assertTrue(mixed.contains("histWeight = 0.300000;"));

        // Clamp window is clamped at zero on the low side; the bias stays fixed at 0.02.
        String wide = Dx12PathTracePass.fullPrimaryHistoryBlock(false, 2.0f, 0.65f, 0.0f);
        assertTrue(wide.contains("current.rgb * 0.000000 - 0.020000"));
        assertTrue(wide.contains("current.rgb * 3.000000 + 0.020000"));

        String helpers = Dx12PathTracePass.fullPrimaryHistoryHelpersSource();
        for (String token : List.of(
                "uint FullPrimaryHistoryTagCode(bool covered, float3 diffuseAlbedo,",
                "if (!covered) return 1u;",
                "uint r = (uint)round(saturate(diffuseAlbedo.r) * 255.0);",
                "uint fg = (uint)round(saturate(specularF0.g) * 127.0);",
                "uint h = (r * 73856093u) ^ (g * 19349663u) ^ (b * 83492791u)",
                "^ (fr * 2654435761u) ^ (fg * 40503u) ^ (fb * 977u);",
                "return 1025u + (h & 1023u);",
                "float FullPrimaryHistoryTagAlpha(uint code)",
                "return (float)code * (1.0 / 1024.0);",
                "uint FullPrimaryHistoryStoredCode(float alpha)",
                "return (uint)round(clamp(alpha, 0.0, 2.0) * 1024.0);")) {
            assertTrue(helpers.contains(token), "history helper token missing: " + token);
        }
        assertTrue(Dx12PathTracePass.fullPrimaryHistoryHelpers().isEmpty(),
            "validation is default off, so no helper text may be inserted into the default source");
    }

    @Test
    void historyTagEncodingMirrorsTheShaderAndHonoursTheSeedSentinel() {
        // Pinned CPU mirror values of the shader hash (uint32 arithmetic, low 10 bits).
        assertEquals(898, Dx12PathTracePass.historyGuideHash(255, 128, 64, 127, 100, 50));
        assertEquals(1923,
            Dx12PathTracePass.historyTagCode(true, 255, 128, 64, 127, 100, 50));
        assertEquals(1, Dx12PathTracePass.historyTagCode(false, 255, 128, 64, 127, 100, 50));
        assertEquals(1, Dx12PathTracePass.historyTagCode(false, 0, 0, 0, 0, 0, 0));
        assertEquals(1405, Dx12PathTracePass.historyTagCode(true, 12, 34, 56, 7, 8, 9));
        assertEquals(1699,
            Dx12PathTracePass.historyTagCode(true, 255, 255, 255, 127, 127, 127));
        assertEquals(1025, Dx12PathTracePass.historyTagCode(true, 0, 0, 0, 0, 0, 0));
        // Guide components are clamped to their decoded ranges before hashing.
        assertEquals(Dx12PathTracePass.historyGuideHash(0, 0, 0, 0, 0, 0),
            Dx12PathTracePass.historyGuideHash(-5, 0, 0, 0, 0, 0));
        assertEquals(Dx12PathTracePass.historyGuideHash(255, 255, 255, 127, 127, 127),
            Dx12PathTracePass.historyGuideHash(999, 999, 999, 999, 999, 999));

        // Every valid code round-trips exactly through the FP16-representable code/1024 alpha.
        for (int code = 1; code <= 2048; code++) {
            float alpha = Dx12PathTracePass.historyTagAlpha(code);
            assertEquals(code / 1024.0f, alpha, 0.0f);
            assertEquals(code, Dx12PathTracePass.historyTagCodeFromAlpha(alpha),
                "code round-trip for " + code);
        }
        assertEquals(2.0f, Dx12PathTracePass.historyTagAlpha(2048), 0.0f);
        assertNotEquals(1.0f, Dx12PathTracePass.historyTagAlpha(1025), 0.0f);
        assertNotEquals(1.0f, Dx12PathTracePass.historyTagAlpha(2048), 0.0f);
        // Alpha exactly 1.0 decodes to code 1024, which no valid covered/uncovered tag emits.
        assertEquals(1024, Dx12PathTracePass.historyTagCodeFromAlpha(1.0f));

        // The untagged seed alpha 1.0 is accepted once (wildcard); tagged history must match.
        assertTrue(Dx12PathTracePass.historyTagAccepted(1.0f, 1923));
        assertTrue(Dx12PathTracePass.historyTagAccepted(1.0f, 1025));
        assertTrue(Dx12PathTracePass.historyTagAccepted(
            Dx12PathTracePass.historyTagAlpha(1923), 1923));
        assertFalse(Dx12PathTracePass.historyTagAccepted(
            Dx12PathTracePass.historyTagAlpha(1923), 1924));
        assertFalse(Dx12PathTracePass.historyTagAccepted(
            Dx12PathTracePass.historyTagAlpha(1), 1025));
        // Negative/oversized stored alpha never matches a valid code, except exact 1.0.
        assertFalse(Dx12PathTracePass.historyTagAccepted(-0.5f, 1));
        assertFalse(Dx12PathTracePass.historyTagAccepted(2.5f, 2048));
    }

    @Test
    void sourceWiringKeepsHistoryReseedPathsAndLogsTheScaleOnlyWhenNonDefault()
        throws IOException {
        String source = source();
        // History continuity/reseed safety is unchanged: frame sequence, exact camera pose,
        // preview-mode, size and target format gates remain in place.
        for (String token : List.of(
                "|| historyPreviewMode != PREVIEW_MODE",
                "if (historyWidth != f.width || historyHeight != f.height",
                "|| historyTargetFormat != GpuFormat.RGBA16_FLOAT.ordinal()",
                "|| f.frameIndex != lastHistoryFrame + 1",
                "f.cameraX == lastCamX && f.cameraY == lastCamY && f.cameraZ == lastCamZ",
                "f.tanHalfX == lastTanX && f.tanHalfY == lastTanY",
                "historyTargetFormat = -1;",
                "historyPreviewMode = -1;",
                "historyValid = false;",
                "linearWriteIndex = 0;\n        linearHistoryIndex = 1;")) {
            assertTrue(source.contains(token), "history reseed contract missing: " + token);
        }
        // The opt-in tag source is inserted only through the helper/block hooks.
        assertTrue(source.contains("+ fullPrimaryHistoryHelpers()"));
        assertTrue(source.contains("fullPrimaryHistoryBlock())"));
        assertTrue(source.contains(".replace(GUIDED_EMISSION_ADD, guidedEmissionAdd("
            + "PRIMARY_EMISSION_SCALE));"));
        assertTrue(source.contains(".replace(FULL_PRIMARY_EMISSION_ADD,\n"
            + "            fullPrimaryEmissionAdd(PRIMARY_EMISSION_SCALE));"));
        // The scale mechanism line is emitted once and only when scale != 1.0 (default silent).
        assertTrue(source.contains("private boolean emissionScaleLogged;"));
        assertTrue(source.contains(
            "if (PRIMARY_EMISSION_SCALE != 1.0f && !emissionScaleLogged) {"));
        assertTrue(source.contains("emissionScaleLogged = true;"));
        assertTrue(source.contains("emissionScaleLogged = false;"));
        assertTrue(source.contains("\"[rt-path-trace] primary emission scale=\""));
        assertTrue(source.contains(
            "+ \" (default 1.0; linear-HDR emission scaled before the ACES fit/add;\""));
        // The existing unconditional emission log is untouched (default logs unchanged).
        assertTrue(source.contains(
            "+ \" additive=linear-HDR; sky=0\");"));
        assertEquals(1.0f, Dx12PathTracePass.PRIMARY_EMISSION_SCALE, 0.0f);
        // Sanity: the warmed default source has no tag text and the default block is unchanged.
        assertFalse(Dx12PathTracePass.fullPrimaryHistorySource().contains("FullPrimaryHistoryTagCode"));
        assertEquals(false, Dx12PathTracePass.FULL_PRIMARY_HISTORY_VALIDATE);
        assertTrue(norm(source).contains(
            "FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS .replace("
                + "\"Texture2D<float4> IndirectSpecular : register(t4);\","));
    }
}
