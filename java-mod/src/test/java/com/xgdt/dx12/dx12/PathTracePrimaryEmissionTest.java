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
 * Source/runtime contract test for the PT-08/P-020d additive primary-emission channel.
 *
 * <p>The four RR signals stay first-bounce-albedo/F0-free and RR never sees emission. The path
 * raygen writes terrain LoadMaterial/LabPBR and proxy emission to a dedicated RGBA16F linear-HDR
 * channel (native u10), copied into this pass's own RGBA16F target by
 * {@code dx12RtPathTraceEmissionCopy} and sampled as {@code PrimaryEmission : register(t6)}.
 * Full-primary adds it before exposure -> ACES -> sRGB; guided adds an ACES-fitted contribution
 * in display-linear space; material debug ignores it. No GPU or native call is made here.
 */
final class PathTracePrimaryEmissionTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path REPO = locateRepoRoot();

    private static Path locateRepoRoot() {
        try {
            Path location = Path.of(PathTracePrimaryEmissionTest.class.getProtectionDomain()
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

    private static String slice(String source, String startMarker, String endMarker) {
        int start = source.indexOf(startMarker);
        assertTrue(start >= 0, "missing source marker " + startMarker);
        int end = source.indexOf(endMarker, start);
        assertTrue(end > start, "missing end marker " + endMarker);
        return source.substring(start, end);
    }

    @Test
    void dedicatedEmissionTargetIsRGBA16FBoundAtT6AndCopiedAfterTheGuide() throws IOException {
        String source = source();
        assertTrue(source.contains("private Dx12GpuTexture emissionTexture;"));
        assertTrue(source.contains("private Dx12GpuTextureView emissionView;"));
        assertTrue(source.contains("new Dx12GpuTexture(\n"
            + "            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, \"rt-path-trace primary emission\",\n"
            + "            GpuFormat.RGBA16_FLOAT, w, h, 1, 1);"));
        assertTrue(source.contains("emissionView = new Dx12GpuTextureView(emissionTexture, 0, 1);"));
        assertTrue(source.contains("&& emissionTexture != null && emissionView != null"));
        assertTrue(source.contains("emissionView.close();"));
        assertTrue(source.contains("emissionTexture.close();"));
        String run = slice(source, "boolean run(long ctx", "private void closeTargets()");
        assertTrue(run.contains("boolean primaryEmission = false;"));
        assertTrue(run.contains(
            "Dx12Native.dx12RtPathTraceEmissionCopy(ctx, emissionTexture.handle())"));
        assertTrue(run.contains("} catch (Throwable t) {\n            primaryEmission = false;\n        }"));
        int guideRef = run.indexOf("guideTexture, guideView, GpuFormat.RGBA8_UNORM.ordinal(), 3)");
        int emissionRef = run.indexOf("emissionTexture, emissionView");
        int historyRef = run.indexOf("if (wantHistory) {\n                refs.add(");
        assertTrue(guideRef > 0 && emissionRef > guideRef && historyRef > emissionRef,
            "dense t5 guide / t6 emission / t7 history order");
        assertTrue(source.contains("primary emission=RGBA16F "));
        assertTrue(source.contains("native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6"));
        assertTrue(source.contains("primary emission=unavailable "));
        // Shader SRV slots: emission at t6 in guided/full-primary, history always t7, no
        // emission in the debug view.
        for (String name : List.of("COMPOSITE_PS", "FULL_PRIMARY_PS")) {
            String body = shader(source, name);
            assertTrue(body.contains("Texture2D<float4> PrimaryEmission : register(t6);"),
                name + " must declare PrimaryEmission at t6");
            assertTrue(body.contains("#if PT_EMISSION_AVAILABLE"), name + " needs the gate");
        }
        assertFalse(shader(source, "MATERIAL_DEBUG_BASE_PS").contains("PrimaryEmission"));
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertFalse(source.contains("History : register(t6);"));
        assertFalse(source.contains("History : register(t5);"));
    }

    @Test
    void emissionIsAddedInLinearLightBeforeFullPrimaryToneMapAndAcesFittedForGuided()
        throws IOException {
        String source = source();
        String guided = norm(shader(source, "COMPOSITE_PS"));
        String guidedAdd =
            "outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb));";
        String guidedReturn =
            "return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);";
        assertTrue(guided.contains(guidedAdd), "guided must add ACES-fitted emission");
        assertTrue(guided.indexOf(guidedAdd) < guided.indexOf(guidedReturn),
            "guided emission must be added before the existing linear-light return/encode");
        assertTrue(guided.contains("#if PT_EMISSION_AVAILABLE"), "guided addition must be gated");

        String fullLiteral = shader(source, "FULL_PRIMARY_PS");
        String full = norm(fullLiteral);
        String base = "float3 radiance = covered ? (diffuse + specular) : NonNeg(dd.rgb);";
        String emissionAdd = "radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb);";
        String fullReturn = "return float4(radiance, historyTag);";
        assertTrue(full.contains(base));
        assertTrue(full.contains(emissionAdd), "full-primary must add emission to radiance");
        assertTrue(full.contains(fullReturn));
        assertTrue(full.indexOf(emissionAdd) > full.indexOf(base)
            && full.indexOf(emissionAdd) < full.indexOf(fullReturn),
            "full-primary emission must be added before the return into exposure/ACES/sRGB");
        assertTrue(full.contains("#if PT_EMISSION_AVAILABLE"));
        // The dedicated tone-map still applies exposure, ACES and one sRGB encode to the
        // combined linear buffer; no second tone-map was inserted in FULL_PRIMARY_PS.
        String tone = norm(shader(source, "TONEMAP_FULL_PRIMARY_TEMPLATE_PS"));
        assertTrue(tone.contains("c = AcesFitted(c * PT_EXPOSURE);"));
        assertTrue(tone.contains("return float4(LinearToSrgb(c), 1.0);"));
        assertFalse(fullLiteral.contains("AcesFitted"));
        assertFalse(fullLiteral.contains("LinearToSrgb"));
        // Emission is in neither guided history's carrier nor the non-emissive formula: exactly
        // zero emission adds zero, so old pixels are unchanged at the formula level.
        assertTrue(guided.contains("float3 outColor = sceneLinear * diffuseGain * tint;"));
        assertFalse(guided.contains("PrimaryEmission.Load(int3(p, 0)).rgb *"));
        String debug = shader(source, "MATERIAL_DEBUG_BASE_PS");
        assertFalse(debug.contains("PrimaryEmission"));
        assertFalse(debug.contains("AcesFitted"));
    }

    @Test
    void emissionAvailabilityIsKeyedIntoPreviewPipelinesAndDefines() throws IOException {
        String source = source();
        assertEquals("#define PT_EMISSION_AVAILABLE 1\n",
            Dx12PathTracePass.emissionDefine(true));
        assertEquals("#define PT_EMISSION_AVAILABLE 0\n",
            Dx12PathTracePass.emissionDefine(false));
        assertTrue(source.contains(
            "final String shader = guideDefine(dedicated) + emissionDefine(emission)\n"
                + "                + specularGuideDefine(f0Guide) + guidedModulationDefine() + source;"));
        assertTrue(source.contains("&& compositeEmission == emission"));
        assertTrue(source.contains("&& historyEmission == emission"));
        assertTrue(source.contains(
            "long pipeline = compositePipeline(texfmt, wantHistory, dedicatedGuide, primaryEmission,\n"
                + "            f0Guide);"));
        assertTrue(source.contains(
            "pipeline = compositePipeline(texfmt, false, dedicatedGuide, primaryEmission, f0Guide);"));
        // Always nine inputs t0..t8: signals, guide t5, emission t6, history/filler t7 and the
        // full-RGB F0 guide t8, so the dense binding table never shifts on a copy fallback.
        assertTrue(source.contains("new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);"));
        assertTrue(source.contains("compositeEmission = false;"));
        assertTrue(source.contains("historyEmission = false;"));
        assertTrue(source.contains("compositeEmission = emission;"));
        assertTrue(source.contains("historyEmission = emission;"));
    }

    @Test
    void nativeChannelExportAndAbiPinsCarryTheAdditiveEmissionEntry() throws IOException {
        String state = read("renderer/crates/native/src/state.rs");
        assertTrue(state.contains("fn rt_path_trace_copy_emission("));
        assertTrue(state.contains("pub(crate) fn rt_path_trace_copy_emission("));
        assertTrue(state.contains("path_trace_emission_copy_extent("));
        assertTrue(state.contains("const RGBA16F_ORDINAL: u32 = 43;"));
        assertTrue(state.contains("pipeline.primary_emission()"));
        assertTrue(state.contains("dx12RtPathTraceEmissionCopy"));
        String exports = read("renderer/crates/native/src/exports/w4.rs");
        assertTrue(exports.contains(
            "Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceEmissionCopy"));
        String javaNative = read("java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java");
        assertTrue(javaNative.contains(
            "public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle);"));
        String manifest = read("renderer/tools/abi/abi_manifest.json");
        assertTrue(manifest.contains("\"name\": \"dx12RtPathTraceEmissionCopy\""));
        String abi = read("renderer/docs/ABI.md");
        assertTrue(abi.contains("dx12RtPathTraceEmissionCopy"));
        String signatures = read("renderer/tools/abi/data/java-signatures.txt");
        assertTrue(signatures.contains(
            "public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle);"));
        String rtpso = read("renderer/crates/rt/src/rtpso.rs");
        assertTrue(rtpso.contains("pub const PATH_TRACE_PRIMARY_EMISSION_UAV: u32 = 10;"));
        assertTrue(rtpso.contains("pub const PATH_TRACE_UAV_COUNT: u32 = 11;"));
        assertTrue(rtpso.contains("pub const PATH_TRACE_DESCRIPTORS: u32 = PATH_TRACE_UAV_BASE + PATH_TRACE_UAV_COUNT;"));
        String shader = read("renderer/crates/shaders/hlsl/rt_path_trace.hlsl")
            .replace("\r\n", "\n");
        assertTrue(shader.contains("RWTexture2D<float4> OutPrimaryEmission : register(u10);"));
        assertTrue(shader.contains("#define RT_PATH_PRIMARY_EMISSION_MAX 64.0"));
        assertTrue(shader.contains("OutPrimaryEmission[pix] = zero;"));
        assertTrue(shader.contains("OutPrimaryEmission[pix] = float4(primaryEmission, 1.0);"));
        assertTrue(shader.contains("OutPrimaryEmission[pix] = float4(0.0, 0.0, 0.0, 1.0);"));
    }
}
