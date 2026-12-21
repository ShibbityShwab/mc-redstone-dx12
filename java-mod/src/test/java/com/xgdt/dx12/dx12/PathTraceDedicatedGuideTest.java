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
 * Source/runtime contract test for the R-002/F-011-A round-17 dedicated primary-guide hand-off.
 *
 * <p>Round 16 showed the RR provider does not carry the first-bounce guide packed in the
 * direct-signal alphas through its passes (the material-debug view was almost entirely the
 * sky/uncovered sentinel). The guide is now written by the path raygen to a dedicated
 * full-resolution RGBA8_UNORM texture (native u6), copied into this pass's own RGBA8_UNORM target
 * by {@code dx12RtPathTraceGuideCopy}, and sampled as an extra SRV {@code PrimaryGuide : register(t5)}
 * by COMPOSITE_PS, FULL_PRIMARY_PS and MATERIAL_DEBUG. The legacy in-band alpha decoding remains
 * only as the {@code PT_GUIDE_DEDICATED=0} fallback when the dedicated guide is unavailable.
 *
 * <p>No GPU or native call is made here: the contract is pinned at the source level.
 */
final class PathTraceDedicatedGuideTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path REPO = locateRepoRoot();

    private static Path locateRepoRoot() {
        try {
            Path location = Path.of(PathTraceDedicatedGuideTest.class.getProtectionDomain()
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

    private static String slice(String source, String startMarker, String endMarker) {
        int start = source.indexOf(startMarker);
        assertTrue(start >= 0, "missing source marker " + startMarker);
        int end = source.indexOf(endMarker, start);
        assertTrue(end > start, "missing end marker " + endMarker);
        return source.substring(start, end);
    }

    @Test
    void dedicatedGuideIsAnRGBA8TargetBoundAtT5AfterTheSignals() throws IOException {
        String source = source();
        // The preview target is a dedicated RGBA8_UNORM texture at the render size, created with
        // the four RGBA16F signals and closed with them.
        assertTrue(source.contains("private Dx12GpuTexture guideTexture;"));
        assertTrue(source.contains("private Dx12GpuTextureView guideView;"));
        assertTrue(source.contains("new Dx12GpuTexture(\n"
            + "            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, \"rt-path-trace primary guide\",\n"
            + "            GpuFormat.RGBA8_UNORM, w, h, 1, 1);"));
        assertTrue(source.contains("guideView = new Dx12GpuTextureView(guideTexture, 0, 1);"));
        assertTrue(source.contains("&& guideTexture != null && guideView != null"));
        assertTrue(source.contains("guideView.close();"));
        assertTrue(source.contains("guideTexture.close();"));
        // The three preview shaders declare the dedicated guide SRV at t5; history is always at
        // t7 after the t6 primary-emission slot.
        for (String name : List.of("COMPOSITE_PS", "FULL_PRIMARY_PS", "MATERIAL_DEBUG_BASE_PS")) {
            String body = shader(source, name);
            assertTrue(body.contains("#if PT_GUIDE_DEDICATED"), name + " needs the dedicated branch");
            assertTrue(body.contains("Texture2D<float4> PrimaryGuide : register(t5);"),
                name + " must declare PrimaryGuide at t5");
            assertTrue(body.contains("DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), "
                + "diffuseAlbedo, specularF0Scalar);"), name + " must sample the dedicated guide");
            assertTrue(body.contains("DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);"),
                name + " must keep the legacy alpha fallback");
        }
        assertTrue(source.contains("Texture2D<float4> History : register(t7);"));
        assertFalse(source.contains("Texture2D<float4> History : register(t6);"));
        assertFalse(source.contains("Texture2D<float4> History : register(t5);"));
        // The guide is always pushed after t0..t4 (t5), emission follows (t6), then history (t7).
        String run = slice(source, "boolean run(long ctx", "private void closeTargets()");
        int guideRef = run.indexOf(
            "guideTexture, guideView, GpuFormat.RGBA8_UNORM.ordinal(), 3");
        int emissionRef = run.indexOf("emissionTexture, emissionView");
        int historyRef = run.indexOf("if (wantHistory) {\n                refs.add(");
        assertTrue(guideRef > 0 && emissionRef > guideRef && historyRef > emissionRef,
            "dedicated guide (t5), emission (t6) and history (t7) must keep dense slot order");
        assertTrue(run.contains("// t5: dedicated"));
    }

    @Test
    void dedicatedGuideDecodeMatchesTheU6PackingInAllThreeShaders() throws IOException {
        String source = source();
        String signature = "bool DecodeDedicatedGuide(float4 guide, out float3 diffuseAlbedo, "
            + "out float specularF0)";
        String guided = function(shader(source, "COMPOSITE_PS"), signature);
        String full = function(shader(source, "FULL_PRIMARY_PS"), signature);
        String debug = function(shader(source, "MATERIAL_DEBUG_BASE_PS"), signature);
        assertEquals(guided, full, "full-primary dedicated decoder drifted from COMPOSITE_PS");
        assertEquals(guided, debug, "material-debug dedicated decoder drifted from COMPOSITE_PS");
        // Layout: rgb = linear diffuse albedo (RGBA8 normalized), alpha byte bit 7 = covered,
        // bits 0..6 = scalar F0 (7 bits); all-zero alpha = sky/uncovered sentinel.
        assertTrue(guided.contains("uint a = (uint)round(saturate(guide.a) * 255.0);"));
        assertTrue(guided.contains("if ((a & 128u) == 0u) return false;"));
        assertTrue(guided.contains("diffuseAlbedo = saturate(guide.rgb);"));
        assertTrue(guided.contains("specularF0 = float(a & 127u) / 127.0;"));
        assertTrue(guided.contains("return true;"));
        // Each shader's main picks dedicated first and falls back to the legacy decoder in #else.
        for (String name : List.of("COMPOSITE_PS", "FULL_PRIMARY_PS", "MATERIAL_DEBUG_BASE_PS")) {
            String body = norm(shader(source, name));
            assertTrue(body.contains("#if PT_GUIDE_DEDICATED bool covered = "
                + "DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), diffuseAlbedo, specularF0Scalar); "
                + "#else bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar); "
                + "#endif"), name + " must prefer dedicated then fall back to legacy");
        }
        // The compile-time switch prefixes the define; dedicated and legacy pipelines cannot share
        // a cached PSO.
        assertTrue(source.contains(
            "return dedicated ? \"#define PT_GUIDE_DEDICATED 1\\n\" : \"#define PT_GUIDE_DEDICATED 0\\n\";"));
        assertTrue(source.contains("&& compositeMode == mode && compositeDedicated == dedicated"));
        assertTrue(source.contains("&& historyPipelineMode == mode && historyDedicated == dedicated"));
        // Dense t0..t8 table (signals, guide t5, emission t6, history/filler t7, RGB F0 guide t8).
        assertTrue(source.contains("new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);"));
        assertTrue(source.contains(
            "final String shader = guideDefine(dedicated) + emissionDefine(emission)\n"
                + "                + specularGuideDefine(f0Guide) + guidedModulationDefine() + source;"));
    }

    @Test
    void guideCopyControlsPipelineSelectionAndFallsBackToLegacyAlphas() throws IOException {
        String source = source();
        String run = slice(source, "boolean run(long ctx", "private void closeTargets()");
        assertTrue(run.contains("boolean dedicatedGuide = false;"));
        assertTrue(run.contains("Dx12Native.dx12RtPathTraceGuideCopy(ctx, guideTexture.handle())"));
        assertTrue(run.contains("} catch (Throwable t) {\n            dedicatedGuide = false;\n        }"));
        assertTrue(run.contains(
            "long pipeline = compositePipeline(texfmt, wantHistory, dedicatedGuide, primaryEmission,\n"
                + "            f0Guide);"));
        assertTrue(run.contains(
            "pipeline = compositePipeline(texfmt, false, dedicatedGuide, primaryEmission, f0Guide);"));
        assertFalse(run.contains("compositePipeline(texfmt, wantHistory)"),
            "the preview pipeline must be keyed by guide availability");
        // Mechanism evidence for both the dedicated route and the legacy fallback.
        assertTrue(source.contains("primary guide=dedicated RGBA8_UNORM "));
        assertTrue(source.contains("layout=rgb:diffuseAlbedo8,a:128|F0_7; sentinel=0 (RR-independent)"));
        assertTrue(source.contains("primary guide=legacy in-band alphas "));
        // The native declaration is a boolean JNI returning false when the guide/copy is absent.
        String nativeJava = read("java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java");
        assertTrue(nativeJava.contains(
            "public static native boolean dx12RtPathTraceGuideCopy(long ctx, long guideTexHandle);"));
    }

    @Test
    void nativeExportAndAbiManifestCarryTheNewEntry() throws IOException {
        String state = read("renderer/crates/native/src/state.rs");
        assertTrue(state.contains("fn rt_path_trace_copy_guide("));
        assertTrue(state.contains("pub(crate) fn rt_path_trace_copy_guide(ctx: u64, guide_texture: u64)"));
        assertTrue(state.contains("pipeline.primary_guide()"));
        assertTrue(state.contains("copy_texture_to_texture("));
        String exports = read("renderer/crates/native/src/exports/w4.rs");
        assertTrue(exports.contains(
            "Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceGuideCopy"));
        String manifest = read("renderer/tools/abi/abi_manifest.json");
        assertTrue(manifest.contains("\"name\": \"dx12RtPathTraceGuideCopy\""));
        String abi = read("renderer/docs/ABI.md");
        assertTrue(abi.contains("dx12RtPathTraceGuideCopy"));
        String signatures = read("renderer/tools/abi/data/java-signatures.txt");
        assertTrue(signatures.contains(
            "public static native boolean dx12RtPathTraceGuideCopy(long ctx, long guideTexHandle);"));
        assertTrue(signatures.contains("descriptor: (JJ)Z"));
    }
}
