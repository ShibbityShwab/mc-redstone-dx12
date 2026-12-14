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
 * Source/runtime contract test for the opt-in RT composite ({@code DX12_RT_COMPOSITE=1}).
 *
 * <p>The default-off path must keep the shipped composite shader text (filtered {@code Sample}
 * reads, no size guard, no foliage flag). The opt-in path rewrites the 1:1 visibility, denoised
 * and reflection reads to exact-texel {@code Load(position.xy)}, keeps {@code SceneColor} on its
 * pixel-centre {@code Sample}, gates a 1:1 size guard, and sets the LabPBR leaves flag bit. All
 * of it is driven by the single {@link RtOptions#RT_COMPOSITE} switch.
 */
final class RtCompositeShaderContractTest {

    private static final String DRIVER_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java";
    private static final String MATERIALS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java";
    private static final Path DRIVER = locate(DRIVER_RELATIVE);
    private static final Path MATERIALS = locate(MATERIALS_RELATIVE);

    private static Path locate(String relative) {
        // Resolve from the compiled test classes first: the Gradle test JVM's working directory
        // is not guaranteed to be this worktree's project directory, and a sibling checkout
        // with the same relative path must not satisfy the contract by accident.
        try {
            Path location = Path.of(RtCompositeShaderContractTest.class.getProtectionDomain()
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
            // Fall through to the assertion below with a useful message.
        }
        List<Path> candidates = List.of(
            Path.of(relative),
            Path.of("java-mod", relative));
        for (Path candidate : candidates) {
            if (Files.isRegularFile(candidate)) {
                return candidate;
            }
        }
        throw new IllegalStateException("cannot locate " + relative);
    }

    private static String source(Path path) throws IOException {
        return Files.readString(path);
    }

    /** Body of a {@code private static final String NAME = """ ... """;} text block. */
    private static String shader(String source, String name) {
        // The opening text-block delimiter is followed by a newline; the semicolon only
        // follows the closing delimiter.
        String opener = "private static final String " + name + " = \"\"\"";
        int start = source.indexOf(opener);
        assertTrue(start >= 0, "missing shader text block " + name + " in " + DRIVER
            + " (" + source.length() + " chars)");
        int bodyStart = start + opener.length();
        int end = source.indexOf("\"\"\";", bodyStart);
        assertTrue(end > bodyStart, "unterminated shader text block " + name);
        return source.substring(bodyStart, end);
    }

    private static String nrcCompositeSource(String source) {
        int start = source.indexOf("private static String nrcCompositeShader(");
        int end = source.indexOf("private static final int USAGE_UAV", start);
        assertTrue(start >= 0 && end > start, "nrcCompositeShader method not found");
        return source.substring(start, end);
    }

    private static void assertLoadNotSample(String body, String texture) {
        assertTrue(body.contains(texture + ".Load(int3((int2)position.xy, 0))"),
            texture + " must be fetched at the exact pixel with Load(position.xy)");
        assertFalse(body.contains(texture + ".Sample("),
            texture + " is 1:1 and must not be sampled with the filtered sampler");
    }

    @Test
    void theDefaultShaderTextKeepsTheShippedSampledReads() throws IOException {
        String source = source(DRIVER);
        // Default-off must be the pre-opt-in text: no Load reads in the source blocks, so
        // with RtOptions.RT_COMPOSITE false `withRtCompositeReads` returns them byte-identically.
        assertTrue(shader(source, "COMPOSITE_PS").contains("Visibility.Sample(InSampler, uv).r"));
        assertTrue(shader(source, "COMPOSITE_REFLECTIONS_PS")
            .contains("Reflections.Sample(InSampler, uv)"));
        assertTrue(shader(source, "COMPOSITE_DENOISED_PS")
            .contains("Denoised.Sample(InSampler, uv).r"));
        assertTrue(shader(source, "COMPOSITE_REFLECTIONS_DENOISED_PS")
            .contains("Reflections.Sample(InSampler, uv)"));
        assertTrue(shader(source, "COMPOSITE_RADIANCE_PS")
            .contains("Denoised.Sample(InSampler, uv).r"));
        assertTrue(shader(source, "COMPOSITE_RADIANCE_REFLECTIONS_PS")
            .contains("Reflections.Sample(InSampler, uv)"));
        for (String name : List.of("COMPOSITE_PS", "COMPOSITE_REFLECTIONS_PS",
                "COMPOSITE_DENOISED_PS", "COMPOSITE_REFLECTIONS_DENOISED_PS",
                "COMPOSITE_RADIANCE_PS", "COMPOSITE_RADIANCE_REFLECTIONS_PS")) {
            assertFalse(shader(source, name).contains("Visibility.Load("), name);
            assertFalse(shader(source, name).contains("Denoised.Load("), name);
            assertFalse(shader(source, name).contains("Reflections.Load("), name);
            // SceneColor keeps its exact-centre sample in every variant.
            assertTrue(shader(source, name).contains("SceneColor.Sample(InSampler, uv)"), name);
        }
        String nrc = nrcCompositeSource(source);
        assertTrue(nrc.contains("Visibility.Sample(InSampler, uv).r"));
        assertTrue(nrc.contains("Denoised.Sample(InSampler, uv).r"));
        assertTrue(nrc.contains("Reflections.Sample(InSampler, uv)"));
    }

    @Test
    void theOptInRewriteLoadsEveryOneToOneInputAndKeepsSceneColorSampled() throws IOException {
        String source = source(DRIVER);
        for (String name : List.of("COMPOSITE_PS", "COMPOSITE_REFLECTIONS_PS",
                "COMPOSITE_DENOISED_PS", "COMPOSITE_REFLECTIONS_DENOISED_PS",
                "COMPOSITE_RADIANCE_PS", "COMPOSITE_RADIANCE_REFLECTIONS_PS")) {
            String rewritten = RtOptions.compositeLoadReads(shader(source, name));
            assertTrue(rewritten.contains("Visibility.Load(int3((int2)position.xy, 0)).r")
                    || rewritten.contains("Denoised.Load(int3((int2)position.xy, 0)).r"),
                name + " must read its shadow buffer with Load");
            assertFalse(rewritten.contains("Visibility.Sample("), name);
            assertFalse(rewritten.contains("Denoised.Sample("), name);
            assertFalse(rewritten.contains("Reflections.Sample("), name);
            assertTrue(rewritten.contains("SceneColor.Sample(InSampler, uv)"),
                name + " keeps its SceneColor Sample");
        }
        String rewritten = RtOptions.compositeLoadReads(nrcCompositeSource(source));
        assertFalse(rewritten.contains("Visibility.Sample("));
        assertFalse(rewritten.contains("Denoised.Sample("));
        assertFalse(rewritten.contains("Reflections.Sample("));
        assertTrue(rewritten.contains("Visibility.Load(int3((int2)position.xy, 0))"));
        assertTrue(rewritten.contains("Denoised.Load(int3((int2)position.xy, 0))"));
        assertTrue(rewritten.contains("Reflections.Load(int3((int2)position.xy, 0))"));
        // The GI term already used the exact-pixel read; keep it that way.
        assertTrue(rewritten.contains("GiTex.Load(int3((int2)position.xy, 0))"));
        assertTrue(rewritten.contains("float4 gi = GiTex.Load("));
    }

    @Test
    void everyCompositePipelineSiteUsesTheOptInRewrite() throws IOException {
        String source = source(DRIVER);
        for (String name : List.of("COMPOSITE_PS", "COMPOSITE_REFLECTIONS_PS",
                "COMPOSITE_DENOISED_PS", "COMPOSITE_REFLECTIONS_DENOISED_PS",
                "COMPOSITE_RADIANCE_PS", "COMPOSITE_RADIANCE_REFLECTIONS_PS")) {
            assertTrue(source.contains("withRtCompositeReads(" + name + ")"),
                "pipeline creation for " + name + " bypasses the opt-in rewrite");
        }
        assertTrue(source.contains("withRtCompositeReads(nrcCompositeShader("));
        assertTrue(source.contains("RtOptions.RT_COMPOSITE ? RtOptions.compositeLoadReads(shader) : shader"),
            "withRtCompositeReads must return the shipped shader unchanged when off");
    }

    @Test
    void theSizeGuardIsGatedAndChecksEveryLoadInput() throws IOException {
        String source = source(DRIVER);
        int gate = source.indexOf("if (RtOptions.RT_COMPOSITE) {");
        assertTrue(gate >= 0, "size guard must be gated behind the opt-in");
        String guard = source.substring(gate, Math.min(source.length(), gate + 1400));
        assertTrue(guard.contains("compositeInputIsOneToOne(sceneTex, colorWidth, colorHeight)"));
        assertTrue(guard.contains("compositeInputIsOneToOne(shadowTex, colorWidth, colorHeight)"));
        assertTrue(guard.contains("compositeInputIsOneToOne(this.reflectionTex, colorWidth, colorHeight)"));
        assertTrue(source.contains("private static boolean compositeInputIsOneToOne("));
        assertTrue(source.contains("texture.getWidth(0) == width && texture.getHeight(0) == height"));
    }

    @Test
    void theFlagParserIsDefaultOffAndAcceptsTheDocumentedValues() {
        assertEquals("DX12_RT_COMPOSITE", RtOptions.RT_COMPOSITE_ENV);
        for (String off : new String[] {null, "", "0", "false", "no", "off", "2"}) {
            assertFalse(RtOptions.flag(off), "must be off: " + off);
        }
        for (String on : new String[] {"1", "on", "ON", " true ", "Yes", "TRUE"}) {
            assertTrue(RtOptions.flag(on), "must be on: " + on);
        }
        assertEquals(RtOptions.flag(System.getenv(RtOptions.RT_COMPOSITE_ENV)),
            RtOptions.RT_COMPOSITE, "class init reads the environment once through the same parser");
    }

    @Test
    void theFoliageFlagIsBitThreeAndGatedBehindTheOptIn() throws IOException {
        String source = source(MATERIALS);
        assertTrue(source.contains("private static final int FLAG_FOLIAGE = 8;"));
        assertTrue(source.contains("private static final int FLAG_GLASS = 4;"));
        assertTrue(source.contains("blockKey.contains(\"leaves\")"));
        assertTrue(source.contains("RtOptions.RT_COMPOSITE"),
            "bit 3 must only be set with the opt-in");
        assertTrue(source.contains("(foliageLike ? FLAG_FOLIAGE : 0)"));
    }
}
