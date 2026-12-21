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
 * Source/runtime contract test for the coloured-metal specular F0 slice of the opt-in path tracer.
 *
 * <p>The primary BRDF signals stay albedo-free (the GGX lobe without F0), but the first-bounce
 * specular guide is now full RGB: the path raygen writes {@code rgb = sqrt(saturate(F0.rgb))} to
 * its RR specular-albedo guide {@code u9}. RR reads it as its {@code specularAlbedo} guide, and
 * {@code dx12RtPathTraceSpecularGuideCopy} copies the same unfiltered texture into this pass's
 * RGBA16F target sampled at {@code t8}. Full-primary, the guided composite and the material-debug
 * view then re-apply the coloured F0 per channel, so LabPBR metal (gold/copper, where the shader's
 * LoadMaterial/ApplyLabPbrTextures build {@code F0 = albedo} tint) keeps its colour instead of
 * collapsing to the scalar {@code f0.x} from {@code u6}. A failed copy leaves the scalar F0
 * replicated across RGB exactly as before.
 *
 * <p>No GPU or native call is made here: the contract is pinned at the source and arithmetic level.
 */
final class PathTraceColouredF0Test {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path REPO = locateRepoRoot();

    private static Path locateRepoRoot() {
        try {
            Path location = Path.of(PathTraceColouredF0Test.class.getProtectionDomain()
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

    /** CPU mirror of the shader's sqrt-encoded RGB F0 guide texel. */
    private static double[] encodeF0(double[] f0) {
        double[] out = new double[3];
        for (int i = 0; i < 3; i++) {
            out[i] = Math.sqrt(Math.max(0.0, Math.min(1.0, f0[i])));
        }
        return out;
    }

    /** CPU mirror of the Java HLSL {@code DecodeSpecularGuide}: {@code s = saturate(rgb); s*s}. */
    private static double[] decodeF0(double[] guideRgb) {
        double[] out = new double[3];
        for (int i = 0; i < 3; i++) {
            double s = Math.max(0.0, Math.min(1.0, guideRgb[i]));
            out[i] = s * s;
        }
        return out;
    }

    @Test
    void specularGuideDefineGatesTheFullRgbF0Guide() {
        assertEquals("#define PT_F0_GUIDE_DEDICATED 1\n",
            Dx12PathTracePass.specularGuideDefine(true));
        assertEquals("#define PT_F0_GUIDE_DEDICATED 0\n",
            Dx12PathTracePass.specularGuideDefine(false));
    }

    @Test
    void fullRgbF0GuideIsSampledAtT8AndReappliedPerChannelInAllPreviewShaders() throws IOException {
        String source = source();
        for (String name : List.of("COMPOSITE_PS", "FULL_PRIMARY_PS", "MATERIAL_DEBUG_BASE_PS")) {
            String body = shader(source, name);
            assertTrue(body.contains("#if PT_F0_GUIDE_DEDICATED"),
                name + " needs the optional RGB F0 guide gate");
            assertTrue(body.contains("Texture2D<float4> PrimarySpecularGuide : register(t8);"),
                name + " must declare the RGB F0 guide at t8 (history stays at t7)");
            assertTrue(body.contains("float3 DecodeSpecularGuide(float4 guide)"),
                name + " must decode the sqrt-encoded guide");
            assertTrue(body.contains("float3 s = saturate(guide.rgb);"),
                name + " must clamp the guide channels");
            assertTrue(body.contains("return s * s;"),
                name + " must square the sqrt-encoded guide");
            assertTrue(body.contains(
                "specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));"),
                name + " must override the scalar fallback when the RGB guide copy exists");
            assertTrue(body.contains(
                "float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);"),
                name + " must keep the scalar u6/legacy F0 as the RGB-replicated fallback");
        }
        // Guided composite: the existing formula text now multiplies a float3 F0.
        String guided = norm(shader(source, "COMPOSITE_PS"));
        assertTrue(guided.contains("float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;"));
        // Full primary: the reconstruction multiplies by the float3 F0.
        String full = norm(shader(source, "FULL_PRIMARY_PS"));
        assertTrue(full.contains("float3 specular = specularF0 * (NonNeg(ds.rgb) + NonNeg(is.rgb));"));
        assertTrue(full.contains("float3 nSpecular = nSpecularF0 * (NonNeg(nds.rgb) + NonNeg(nis.rgb));"));
        assertTrue(full.contains("float3 dF0 = nSpecularF0 - specularF0;"));
        assertTrue(full.contains("float guideDist2 = dot(dAlbedo, dAlbedo) + 2.0 * dot(dF0, dF0);"));
        assertTrue(full.contains("float3 DenoiseFullPrimary(uint2 p, float3 center, bool covered, float3 diffuseAlbedo, float3 specularF0)"));
        // Material debug: true RGB F0 colour; metal-likely uses the strongest channel.
        String debug = norm(shader(source, "MATERIAL_DEBUG_BASE_PS"));
        assertTrue(debug.contains("float3 F0View(float3 specularF0)"));
        assertTrue(debug.contains("return specularF0;"));
        assertTrue(debug.contains("float3 MetalLikely(float3 specularF0)"));
        assertTrue(debug.contains(
            "float m = smoothstep(0.08, 0.50, max(specularF0.r, max(specularF0.g, specularF0.b)));"));
        // The emission-debug shader is untouched: it never reads a guide or signal.
        String emission = shader(source, "EMISSION_DEBUG_BASE_PS");
        assertFalse(emission.contains("PrimarySpecularGuide"));
        assertFalse(emission.contains("DecodeSpecularGuide"));
    }

    @Test
    void guideCopyIsWiredIntoPipelinesWithAScalarFallback() throws IOException {
        String source = source();
        String run = source.substring(source.indexOf("boolean run(long ctx"),
            source.indexOf("private void closeTargets()"));
        assertTrue(run.contains("boolean f0Guide = false;"));
        assertTrue(run.contains(
            "Dx12Native.dx12RtPathTraceSpecularGuideCopy(ctx, specularGuideTexture.handle())"));
        assertTrue(run.contains("f0Guide = false;"), "a throwing native copy must fall back");
        assertTrue(run.contains("long pipeline = compositePipeline(texfmt, wantHistory, dedicatedGuide, primaryEmission,"));
        assertTrue(run.contains("pipeline = compositePipeline(texfmt, false, dedicatedGuide, primaryEmission, f0Guide);"));
        // The RGB guide texture is allocated at the render size, RGBA16F, closed with the signals.
        assertTrue(source.contains("private Dx12GpuTexture specularGuideTexture;"));
        assertTrue(source.contains("private Dx12GpuTextureView specularGuideView;"));
        assertTrue(source.contains("\"rt-path-trace specular f0 guide\""));
        assertTrue(source.contains("&& specularGuideTexture != null && specularGuideView != null"));
        assertTrue(source.contains("specularGuideView.close();"));
        assertTrue(source.contains("specularGuideTexture.close();"));
        // Dense 9-entry SRV table t0..t8 in both pipeline variants; cache keys include f0Guide.
        assertTrue(source.contains("new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);"));
        assertTrue(source.contains("&& compositeEmission == emission && compositeF0Guide == f0Guide"));
        assertTrue(source.contains("&& historyEmission == emission && historyF0Guide == f0Guide"));
        assertTrue(source.contains("compositeF0Guide = f0Guide;"));
        assertTrue(source.contains("historyF0Guide = f0Guide;"));
        // Mechanism + fallback evidence logs and frame counters.
        assertTrue(source.contains("primary specular F0 guide=RGBA16F "));
        assertTrue(source.contains("native=u9 copy=dx12RtPathTraceSpecularGuideCopy preview=t8"));
        assertTrue(source.contains("layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated"));
        assertTrue(source.contains("primary specular F0 guide=scalar fallback "));
        assertTrue(source.contains("long f0GuideFrames;"));
        assertTrue(source.contains("long f0GuideScalarFallbackFrames;"));
    }

    @Test
    void nativeExportAndAbiManifestCarryTheSpecularF0GuideCopyEntry() throws IOException {
        String state = read("renderer/crates/native/src/state.rs");
        assertTrue(state.contains("fn rt_path_trace_copy_specular_guide("));
        assertTrue(state.contains(
            "pub(crate) fn rt_path_trace_copy_specular_guide(\n    ctx: u64,\n    specular_texture: u64,\n)"));
        assertTrue(state.contains("pipeline.path_rr_specular_guide()"));
        assertTrue(state.contains("fn path_trace_specular_guide_copy_extent("));
        assertTrue(state.contains("rt.path_trace.specular_guide_copy"));
        assertTrue(state.contains("dx12RtPathTraceSpecularGuideCopy"));
        String exports = read("renderer/crates/native/src/exports/w4.rs");
        assertTrue(exports.contains(
            "Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceSpecularGuideCopy"));
        String nativeJava = read("java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java");
        assertTrue(nativeJava.contains(
            "public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle);"));
        String manifest = read("renderer/tools/abi/abi_manifest.json");
        assertTrue(manifest.contains("\"name\": \"dx12RtPathTraceSpecularGuideCopy\""));
        String abi = read("renderer/docs/ABI.md");
        assertTrue(abi.contains("dx12RtPathTraceSpecularGuideCopy"));
        String signatures = read("renderer/tools/abi/data/java-signatures.txt");
        assertTrue(signatures.contains(
            "public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle);"));
        assertTrue(signatures.contains("descriptor: (JJ)Z"));
        // The u9 guide layout is unchanged in width/register: RR guide layout, not a new UAV.
        String shader = read("renderer/crates/shaders/hlsl/rt_path_trace.hlsl");
        assertTrue(shader.contains("RWTexture2D<float4> OutRRGuideSpecular : register(u9);"));
        assertTrue(shader.contains("OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);"));
        String rtpso = read("renderer/crates/rt/src/rtpso.rs");
        assertTrue(rtpso.contains("pub const PATH_TRACE_RR_GUIDE_SPECULAR_UAV: u32 = 9;"));
        assertTrue(rtpso.contains("pub const PATH_TRACE_UAV_COUNT: u32 = 11;"));
        assertTrue(rtpso.contains("pub fn path_rr_specular_guide(&self) -> Option<&Texture>"));
    }

    @Test
    void colouredMetalF0RoundTripsThroughSqrtGuideAndReappliesPerChannel() {
        double[][] metals = {
            {1.0, 0.77, 0.34},   // gold
            {0.95, 0.64, 0.54},  // copper
            {0.04, 0.04, 0.04},  // neutral dielectric
        };
        for (double[] f0 : metals) {
            double[] texel = encodeF0(f0);
            double[] decoded = decodeF0(texel);
            for (int channel = 0; channel < 3; channel++) {
                assertEquals(f0[channel], decoded[channel], 1e-9, "sqrt guide round-trip");
                assertEquals(f0[channel], texel[channel] * texel[channel], 1e-9);
            }
        }
        // The raw direct specular lobe is independent of F0 (albedo-free); re-applying the RGB
        // guide reproduces F0.rgb * lobe per channel. The scalar f0.x fallback would flatten the
        // coloured metal to grey, which is exactly what u9 removes from the preview.
        double lobe = 0.25;
        double[] gold = {1.0, 0.77, 0.34};
        double[] guide = decodeF0(encodeF0(gold));
        for (int channel = 0; channel < 3; channel++) {
            assertEquals(gold[channel] * lobe, lobe * guide[channel], 1e-9);
        }
        assertTrue(gold[0] - gold[2] > 0.5, "gold is strongly coloured");
        assertTrue(lobe * gold[0] - lobe * gold[2] > 0.1,
            "the scalar f0.x fallback would lose the red/blue gold contrast");
        // LabPBR metal path: LoadMaterial/ApplyLabPbrTextures lerp F0 toward the albedo tint and
        // remove the diffuse albedo; the RGB guide then reconstructs coloured metal specular.
        double[] albedo = {0.9, 0.55, 0.25};
        double dielectric = 0.04;
        double metalness = 1.0;
        double[] metalF0 = new double[3];
        double[] diffuseAlbedo = new double[3];
        for (int channel = 0; channel < 3; channel++) {
            metalF0[channel] = dielectric * (1.0 - metalness) + albedo[channel] * metalness;
            diffuseAlbedo[channel] = albedo[channel] * (1.0 - metalness);
            assertEquals(0.0, diffuseAlbedo[channel], 0.0, "full metal has no diffuse albedo");
            assertEquals(albedo[channel],
                decodeF0(encodeF0(metalF0))[channel], 1e-9, "metal F0 keeps the tint");
        }
    }
}
