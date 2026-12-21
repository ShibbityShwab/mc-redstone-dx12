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
 * Source/runtime contract test for the opt-in path-trace preview modes:
 * {@code DX12_PT_FULL_PRIMARY=1} and {@code DX12_PT_MATERIAL_DEBUG=1|albedo|f0|metal}.
 *
 * <p>The default guided-raster preview must keep its exact shader text and formula. The
 * full-primary path reconstructs radiance from the four albedo-free RR signals and the decoded
 * guide once (sky sentinel excepted), then applies exposure -> ACES -> sRGB. The material-debug
 * path shows only the decoded guide (diffuseAlbedo, scalar specularF0, derived metal-likely mask)
 * and never uses Stage-C history. No shader source is compiled by this JVM test; the pipeline
 * selection and HLSL tokens are pinned at the source level.
 */
final class PathTracePreviewModesTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path PASS = locate(PASS_RELATIVE);

    private static Path locate(String relative) {
        try {
            Path location = Path.of(PathTracePreviewModesTest.class.getProtectionDomain()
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
            // Fall through to the candidates below.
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
        assertTrue(start >= 0, "missing shader text block " + name + " in " + PASS);
        int bodyStart = start + opener.length();
        int end = source.indexOf("\"\"\";", bodyStart);
        assertTrue(end > bodyStart, "unterminated shader text block " + name);
        return source.substring(bodyStart, end);
    }

    private static String norm(String text) {
        return text.replaceAll("\\s+", " ").trim();
    }

    /** Extracts one HLSL function body by brace matching, for cross-shader decoder parity. */
    private static String function(String shader, String signature) {
        int start = shader.indexOf(signature);
        assertTrue(start >= 0, "missing function " + signature);
        int open = shader.indexOf('{', start);
        assertTrue(open > start, "missing function body for " + signature);
        int depth = 0;
        for (int i = open; i < shader.length(); i++) {
            char c = shader.charAt(i);
            if (c == '{') {
                depth++;
            } else if (c == '}') {
                depth--;
                if (depth == 0) {
                    return norm(shader.substring(open, i + 1));
                }
            }
        }
        throw new AssertionError("unterminated function " + signature);
    }

    @Test
    void defaultGuidedPreviewShaderTextAndFormulaAreUnchanged() throws IOException {
        String source = source();
        String guided = shader(source, "COMPOSITE_PS");
        String guidedNorm = norm(guided);
        // The shipped guided-raster formula: carrier modulation, never a radiance replacement.
        assertTrue(guidedNorm.contains(
            "float3 diffuse = NonNeg(dd.rgb + id.rgb) * diffuseAlbedo;"));
        assertTrue(guidedNorm.contains(
            "float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;"));
        assertTrue(guidedNorm.contains(
            "float diffuseGain = clamp(0.66 + GAIN_ANCHOR * diffuseLum, 0.78, 1.55);"));
        assertTrue(guidedNorm.contains("float diffuseConfidence = smoothstep(0.004, 0.06, diffuseLum);"));
        assertTrue(guidedNorm.contains("diffuseGain = lerp(1.0, diffuseGain, diffuseConfidence);"));
        assertTrue(guidedNorm.contains("float3 tint = clamp(diffuse / max(diffuseLum, 0.01), 0.55, 1.55);"));
        assertTrue(guidedNorm.contains("tint = lerp(float3(1.0, 1.0, 1.0), tint, 0.30);"));
        assertTrue(guidedNorm.contains("float3 outColor = sceneLinear * diffuseGain * tint;"));
        assertTrue(guidedNorm.contains("PT_SPECULAR_SCALE = 0.20;"));
        assertTrue(guidedNorm.contains(
            "return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);"));
        assertTrue(guidedNorm.contains("float3 sceneLinear = SrgbToLinear(scene);"));
        assertFalse(guided.contains("PT_DEBUG_VIEW"));
        assertFalse(guided.contains("FULL_PRIMARY"));
        // Stage-C guided history remains the relative clamp + 0.65 mix. It is built from
        // COMPOSITE_PS by string replacement, so inspect its declaration slice.
        int historyStart = source.indexOf(
            "private static final String COMPOSITE_HISTORY_PS = COMPOSITE_PS");
        int historyEnd = source.indexOf("private static final String TONEMAP_PS", historyStart);
        assertTrue(historyStart >= 0 && historyEnd > historyStart,
            "COMPOSITE_HISTORY_PS declaration not found");
        String history = source.substring(historyStart, historyEnd);
        assertTrue(history.contains("current.rgb = lerp(current.rgb, ch, 0.65);"));
        assertTrue(history.contains("current.rgb * 0.75 - 0.02"));
        assertTrue(history.contains("current.rgb * 1.25 + 0.02"));
        // The default tone-map stays a single sRGB encode with no exposure or ACES.
        String tone = norm(shader(source, "TONEMAP_PS"));
        assertTrue(tone.contains("float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);"));
        assertTrue(tone.contains("return float4(LinearToSrgb(c), 1.0);"));
        assertFalse(shader(source, "TONEMAP_PS").contains("AcesFitted"));
        assertFalse(shader(source, "TONEMAP_PS").contains("PT_EXPOSURE"));
    }

    @Test
    void fullPrimaryReappliesGuideOnceAndKeepsSkySentinel() throws IOException {
        String source = source();
        String full = norm(shader(source, "FULL_PRIMARY_PS"));
        assertTrue(full.contains(
            "float3 diffuse = diffuseAlbedo * (NonNeg(dd.rgb) + NonNeg(id.rgb));"));
        assertTrue(full.contains(
            "float3 specular = specularF0 * (NonNeg(ds.rgb) + NonNeg(is.rgb));"));
        assertTrue(full.contains(
            "float3 radiance = covered ? (diffuse + specular) : NonNeg(dd.rgb);"));
        // Alpha carries the opt-in history coverage/guide tag (historyTag is 1.0 when the
        // validation compile switch is off, so the default path is unchanged).
        assertTrue(full.contains("float historyTag = 1.0;"));
        assertTrue(full.contains("return float4(radiance, historyTag);"));
        // No carrier, gain, tint, ambient fill or specular evidence in the full reconstruction.
        String literal = shader(source, "FULL_PRIMARY_PS");
        for (String forbidden : List.of("SceneColor", "sceneLinear", "diffuseGain", "tint",
                "PT_AMBIENT_BASE", "PT_SPECULAR_SCALE", "SrgbToLinear")) {
            assertFalse(literal.contains(forbidden), "full-primary must not use " + forbidden);
        }
        // Guide-zero sentinel: Decode returns false on payload 0; sky is used directly.
        assertTrue(full.contains("if (payload == 0u) return false;"));
        assertTrue(full.contains("static const uint GUIDE_CODE_COUNT = 61440u;"));
        assertTrue(full.contains("specularF0 = ((payload >> 24u) & 127u) / 127.0;"));
        // Stage-C history variant is the full-primary source plus the same clamp/mix, now
        // expressed through the full-primary-only sweep defines.
        assertTrue(source.contains("FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS"));
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertTrue(source.contains("current.rgb = lerp(current.rgb, ch, PT_FULL_HISTORY_WEIGHT);"));
        assertTrue(source.contains("return float4(radiance, historyTag);"));
    }

    @Test
    void theThreeGuideDecodersAreIdentical() throws IOException {
        String source = source();
        String signature = "bool DecodePrimaryGuide(float lowValue, float highValue,";
        String guided = function(shader(source, "COMPOSITE_PS"), signature);
        String full = function(shader(source, "FULL_PRIMARY_PS"), signature);
        String debug = function(shader(source, "MATERIAL_DEBUG_BASE_PS"), signature);
        assertEquals(guided, full, "full-primary guide decoder drifted from COMPOSITE_PS");
        assertEquals(guided, debug, "material-debug guide decoder drifted from COMPOSITE_PS");
        // The optional full-RGB specular F0 decoder is shared verbatim by the same shaders.
        String f0Signature = "float3 DecodeSpecularGuide(float4 guide)";
        String guidedF0 = function(shader(source, "COMPOSITE_PS"), f0Signature);
        String fullF0 = function(shader(source, "FULL_PRIMARY_PS"), f0Signature);
        String debugF0 = function(shader(source, "MATERIAL_DEBUG_BASE_PS"), f0Signature);
        assertEquals(guidedF0, fullF0, "full-primary RGB F0 decoder drifted from COMPOSITE_PS");
        assertEquals(guidedF0, debugF0, "material-debug RGB F0 decoder drifted from COMPOSITE_PS");
        assertTrue(guidedF0.contains("float3 s = saturate(guide.rgb); return s * s;"));
    }

    @Test
    void fullPrimaryTonemapAppliesExposureThenAcesThenSrgb() throws IOException {
        String source = source();
        String template = shader(source, "TONEMAP_FULL_PRIMARY_TEMPLATE_PS");
        String tone = norm(template);
        assertTrue(tone.contains("static const float PT_EXPOSURE = __PT_FULL_EXPOSURE__;"));
        assertTrue(tone.contains("c = AcesFitted(c * PT_EXPOSURE);"));
        assertTrue(tone.contains("return float4(LinearToSrgb(c), 1.0);"));
        assertTrue(tone.contains("(x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)"));
        assertTrue(tone.contains("float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);"));
        // The generated source substitutes the parsed positive-finite exposure, default 1.0.
        String generated = Dx12PathTracePass.TONEMAP_FULL_PRIMARY_PS;
        assertFalse(generated.contains("__PT_FULL_EXPOSURE__"));
        assertTrue(generated.contains("static const float PT_EXPOSURE = "
            + Float.toString(Dx12PathTracePass.FULL_PRIMARY_EXPOSURE) + ";"));
        assertEquals(norm(template.replace("__PT_FULL_EXPOSURE__",
            Float.toString(Dx12PathTracePass.FULL_PRIMARY_EXPOSURE))), norm(generated));
    }

    @Test
    void exposureParserAcceptsOnlyPositiveFiniteValuesAndDefaultsToOne() {
        for (String off : new String[] {null, "", "  ", "0", "-1", "nan", "NaN", "Infinity",
                "-Infinity", "abc", "1e999"}) {
            assertEquals(1.0f, Dx12PathTracePass.exposure(off), "must default to 1.0: " + off);
        }
        assertEquals(1.0f, Dx12PathTracePass.exposure("1"), 0.0f);
        assertEquals(2.5f, Dx12PathTracePass.exposure(" 2.5 "), 0.0f);
        assertEquals(0.5f, Dx12PathTracePass.exposure("0.5"), 0.0f);
        assertEquals("DX12_PT_FULL_PRIMARY_EXPOSURE", Dx12PathTracePass.FULL_PRIMARY_EXPOSURE_ENV);
    }

    @Test
    void materialDebugShaderShowsOnlyTheDecodedGuide() throws IOException {
        String base = shader(source(), "MATERIAL_DEBUG_BASE_PS");
        String normBase = norm(base);
        assertTrue(normBase.contains(
            "if (!covered) return float4(0.012, 0.016, 0.024, 1.0);"));
        assertTrue(normBase.contains("if (PT_DEBUG_VIEW == 2) return float4(diffuseAlbedo, 1.0);"));
        assertTrue(normBase.contains("if (PT_DEBUG_VIEW == 3) return float4(F0View(specularF0), 1.0);"));
        assertTrue(normBase.contains("if (PT_DEBUG_VIEW == 4) return float4(MetalLikely(specularF0), 1.0);"));
        assertTrue(normBase.contains("float panel = saturate(uv.x) * 3.0;"));
        assertTrue(normBase.contains("if (panel < 1.0) return float4(diffuseAlbedo, 1.0);"));
        assertTrue(normBase.contains("if (panel < 2.0) return float4(F0View(specularF0), 1.0);"));
        assertTrue(normBase.contains(
            "float m = smoothstep(0.08, 0.50, max(specularF0.r, max(specularF0.g, specularF0.b)));"));
        assertTrue(normBase.contains(
            "return lerp(float3(0.02, 0.06, 0.16), float3(0.08, 0.95, 0.35), m);"));
        // F0 panel is now the true RGB F0 colour (warm gold/copper for metals, gray dielectrics)
        // instead of the old fixed warm monochrome tint.
        assertTrue(normBase.contains("float3 F0View(float3 specularF0) { "));
        assertTrue(normBase.contains("return specularF0; } float3 MetalLikely(float3 specularF0)"));
        // The debug view never reads a radiance RGB bucket; only the guide alphas (dd.a, ds.a).
        assertFalse(base.contains("dd.rgb"));
        assertFalse(base.contains("id.rgb"));
        assertFalse(base.contains("ds.rgb"));
        assertFalse(base.contains("is.rgb"));
        assertFalse(base.contains("DirectDiffuse.Load(int3(p, 0)).rgb"));
        // The generated shader embeds the selected view as a compile-time define.
        assertTrue(source().contains("static final String MATERIAL_DEBUG_PS ="));
        assertTrue(source().contains("\"#define PT_DEBUG_VIEW \" + MATERIAL_DEBUG_MODE"));
        assertTrue(Dx12PathTracePass.MATERIAL_DEBUG_PS.startsWith(
            "#define PT_DEBUG_VIEW " + Dx12PathTracePass.MATERIAL_DEBUG_MODE + "\n"));
    }

    @Test
    void envParsersAndModePrecedenceAreDefaultOff() throws IOException {
        assertEquals("DX12_PT_FULL_PRIMARY", Dx12PathTracePass.FULL_PRIMARY_ENV);
        assertEquals("DX12_PT_MATERIAL_DEBUG", Dx12PathTracePass.MATERIAL_DEBUG_ENV);
        for (String off : new String[] {null, "", "0", "false", "no", "off", "2", "enabled"}) {
            assertFalse(Dx12PathTracePass.flag(off), "must be off: " + off);
        }
        for (String on : new String[] {"1", "on", "ON", " true ", "Yes", "TRUE"}) {
            assertTrue(Dx12PathTracePass.flag(on), "must be on: " + on);
        }
        for (String off : new String[] {null, "", "  ", "0", "off", "false", "no", "unknown"}) {
            assertEquals(Dx12PathTracePass.DEBUG_OFF,
                Dx12PathTracePass.materialDebugMode(off), "debug must be off: " + off);
        }
        for (String on : new String[] {"1", "on", "true", "yes", "mosaic", "material", "all"}) {
            assertEquals(Dx12PathTracePass.DEBUG_MOSAIC,
                Dx12PathTracePass.materialDebugMode(on), "mosaic: " + on);
        }
        for (String albedo : new String[] {"2", "albedo", "ALBEDO", "diffuse"}) {
            assertEquals(Dx12PathTracePass.DEBUG_ALBEDO,
                Dx12PathTracePass.materialDebugMode(albedo), "albedo: " + albedo);
        }
        for (String f0 : new String[] {"3", "f0", "F0", "specular"}) {
            assertEquals(Dx12PathTracePass.DEBUG_F0,
                Dx12PathTracePass.materialDebugMode(f0), "f0: " + f0);
        }
        for (String metal : new String[] {"4", "metal", "METAL", "metallic"}) {
            assertEquals(Dx12PathTracePass.DEBUG_METAL,
                Dx12PathTracePass.materialDebugMode(metal), "metal: " + metal);
        }
        assertEquals(Dx12PathTracePass.MODE_GUIDED, Dx12PathTracePass.previewMode(
            false, Dx12PathTracePass.DEBUG_OFF, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_FULL_PRIMARY, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_OFF, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_MATERIAL_DEBUG, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_ALBEDO, Dx12PathTracePass.EMISSION_DEBUG_OFF),
            "material debug takes precedence");
        assertEquals(Dx12PathTracePass.MODE_MATERIAL_DEBUG, Dx12PathTracePass.previewMode(
            false, Dx12PathTracePass.DEBUG_MOSAIC, Dx12PathTracePass.EMISSION_DEBUG_OFF));
        assertEquals(Dx12PathTracePass.MODE_EMISSION_DEBUG, Dx12PathTracePass.previewMode(
            true, Dx12PathTracePass.DEBUG_MOSAIC, Dx12PathTracePass.EMISSION_DEBUG_RAW),
            "emission debug takes precedence");
        assertEquals(Dx12PathTracePass.MODE_EMISSION_DEBUG, Dx12PathTracePass.previewMode(
            false, Dx12PathTracePass.DEBUG_EMISSION, Dx12PathTracePass.EMISSION_DEBUG_OFF),
            "material-debug 'emission' alias enters the emission debug view");
        // Environment is read exactly once into static final fields (class-init thread safety).
        String source = source();
        assertTrue(source.contains(
            "static final boolean FULL_PRIMARY = flag(System.getenv(FULL_PRIMARY_ENV));"));
        assertTrue(source.contains(
            "static final int MATERIAL_DEBUG_MODE = materialDebugMode(System.getenv(MATERIAL_DEBUG_ENV));"));
        assertTrue(source.contains(
            "static final int EMISSION_DEBUG_MODE = emissionDebugMode(System.getenv(EMISSION_DEBUG_ENV));"));
        assertTrue(source.contains(
            "previewMode(FULL_PRIMARY, MATERIAL_DEBUG_MODE, EMISSION_DEBUG_MODE);"));
        assertTrue(norm(source).contains(
            "static final float FULL_PRIMARY_EXPOSURE = exposure(System.getenv(FULL_PRIMARY_EXPOSURE_ENV));"));
    }

    @Test
    void pipelineSelectionIsModeGatedAndHistoryResetsAcrossModes() throws IOException {
        String source = source();
        assertTrue(source.contains("if (mode == MODE_FULL_PRIMARY) {"));
        assertTrue(source.contains("source = FULL_PRIMARY_PS;"));
        assertTrue(source.contains("} else if (mode == MODE_MATERIAL_DEBUG) {"));
        assertTrue(source.contains("source = MATERIAL_DEBUG_PS;"));
        assertTrue(source.contains("source = COMPOSITE_PS;"));
        assertTrue(source.contains(
            "final String source = mode == MODE_FULL_PRIMARY\n            ? FULL_PRIMARY_HISTORY_PS\n            : COMPOSITE_HISTORY_PS;"));
        assertTrue(source.contains(
            "final String source = mode == MODE_FULL_PRIMARY\n            ? TONEMAP_FULL_PRIMARY_PS\n            : TONEMAP_PS;"));
        // Cache keys include the mode so a mode change can never reuse a foreign PSO.
        assertTrue(source.contains("&& compositeMode == mode"));
        assertTrue(source.contains("&& historyPipelineMode == mode"));
        assertTrue(source.contains("&& tonemapMode == mode"));
        // History is invalid whenever the mode differs, and the debug view never blends history.
        assertTrue(source.contains("|| historyPreviewMode != PREVIEW_MODE"));
        assertTrue(source.contains(
            "boolean wantHistory = PREVIEW_MODE != MODE_MATERIAL_DEBUG\n"
                + "            && PREVIEW_MODE != MODE_EMISSION_DEBUG && historyContinuous(f);"));
        assertTrue(source.contains("historyPreviewMode = PREVIEW_MODE;"));
        assertTrue(source.contains("historyPreviewMode = -1;"));
        // Mechanism log only emitted for opt-in modes; default dispatch log stays unchanged.
        assertTrue(source.contains("preview mode=FULL_PRIMARY env="));
        assertTrue(source.contains("preview mode=MATERIAL_DEBUG env="));
        assertTrue(source.contains("[rt-path-trace] Stage-B guided preview first dispatch ok: "));
    }

    @Test
    void guidedModulationAndAdditiveSpecularAreOptInAfterFlatboxGhosting() throws IOException {
        // Flat-colour lab: RR-denoised path signals added as guided diffuse/ambient/specular
        // modulation ghosted over flat walls/tents. Default is now a passthrough composite;
        // the experimental modulation is restored only with DX12_PT_GUIDED_MODULATION=1.
        assertFalse(Dx12PathTracePass.GUIDED_MODULATION);
        assertEquals("#define PT_GUIDED_MODULATION 0\n",
            Dx12PathTracePass.guidedModulationDefine());
        assertEquals(0.0f, Dx12PathTracePass.GUIDED_SPECULAR_SCALE, 0.0f);
        assertEquals(0.20f, Dx12PathTracePass.guidedSpecularScale("0.20"), 1e-6f);
        assertEquals(2.0f, Dx12PathTracePass.guidedSpecularScale("99"), 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.guidedSpecularScale("-1"), 0.0f);
        assertEquals(0.0f, Dx12PathTracePass.guidedSpecularScale("not-a-number"), 0.0f);
        String source = norm(shader(source(), "COMPOSITE_PS"));
        int modulation = source.indexOf("#if PT_GUIDED_MODULATION");
        assertTrue(modulation >= 0);
        int elseAt = source.indexOf("#else", modulation);
        int endIf = source.indexOf("#endif", elseAt);
        assertTrue(elseAt > modulation && endIf > elseAt);
        int passthrough = source.indexOf("float3 outColor = sceneLinear;");
        assertTrue(passthrough > elseAt && passthrough < endIf);
        // The emission add stays outside the switch, so emissive surfaces still show by default.
        int specularAdd = source.indexOf("outColor += clamp(specColor, 0.0, 2.0) * (specTone * PT_SPECULAR_SCALE);");
        int emissionAdd = source.indexOf("outColor += AcesFitted(");
        assertTrue(specularAdd >= 0 && specularAdd < endIf);
        assertTrue(emissionAdd > endIf, "emission add must stay outside the guided switch");
    }

    @Test
    void guidedModulationRunsOnRawSignalsAndRrAllowRestoresTheDenoisedBuckets() throws IOException {
        // Native mirror (redstone_ffx::rayregen::path_trace_rr_bypass_decision): the default
        // process state has modulation off and both RR switches off, so the unused 4-signal RR
        // dispatch is bypassed and the guided passthrough reads raw signals.
        assertFalse(Dx12PathTracePass.RR_ALLOW);
        assertFalse(Dx12PathTracePass.RR_BYPASS_FORCED);
        assertTrue(Dx12PathTracePass.GUIDED_RR_BYPASS);
        assertEquals("DX12_PT_RR_ALLOW", Dx12PathTracePass.RR_ALLOW_ENV);
        assertEquals("DX12_PT_RR_BYPASS", Dx12PathTracePass.RR_BYPASS_ENV);
        // Default passthrough and guided-modulation opt-in both skip RR unless RR_ALLOW is set.
        assertTrue(Dx12PathTracePass.guidedRrBypass(false, false, false, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(false, false, true, false));
        assertTrue(Dx12PathTracePass.guidedRrBypass(true, false, false, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(true, false, true, false));
        // Full-primary is the radiance preview and keeps RR; the diagnostic bypass wins over all.
        assertFalse(Dx12PathTracePass.guidedRrBypass(false, true, false, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(true, true, false, false));
        assertTrue(Dx12PathTracePass.guidedRrBypass(false, true, false, true));
        assertTrue(Dx12PathTracePass.guidedRrBypass(true, false, true, true));
        String src = source();
        assertTrue(src.contains(
            "guidedRrBypass(GUIDED_MODULATION, FULL_PRIMARY,\n        RR_ALLOW, RR_BYPASS_FORCED)"));
        assertTrue(src.contains("[rt-path-trace] guided modulation opt-in: path signals="));
        assertTrue(src.contains("path-trace RR bypassed; "));
        // The modulation switch itself stays default-off; the bypass never enables it.
        assertFalse(Dx12PathTracePass.GUIDED_MODULATION);
    }
}
