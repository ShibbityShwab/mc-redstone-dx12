package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * Shader-contract test for the RT composite
 * ({@code docs/PRIOR-ART-RT-2026-12-14.md} §9.2).
 *
 * <p>The visibility, denoised and reflection buffers are render-resolution, and the composite
 * target is 1:1, so a filtered {@code Sample} can blend across a foliage/water/cloud silhouette.
 * The composite must fetch those inputs with {@code Load(int3((int2)position.xy, 0))} — the exact
 * pixel — while {@code SceneColor} may keep its sampler read (it is sampled at the same pixel
 * centre and is not the mask that the bleed term comes from). The NRC composite already used the
 * {@code Load} pattern for {@code GiTex}; its visibility/denoised/reflection reads follow it now.
 *
 * <p>This reads the Java source rather than the compiled text-block fields so the contract is
 * checked on every shader variant (the driver keeps six text blocks and one string builder) and
 * does not need a D3D12 device, a class initializer, or the native DLL.
 */
final class RtCompositeShaderContractTest {

    private static final String DRIVER_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java";
    private static final Path DRIVER = locateDriver();

    private static Path locateDriver() {
        List<Path> candidates = List.of(
            Path.of(DRIVER_RELATIVE),
            Path.of("java-mod", DRIVER_RELATIVE));
        for (Path candidate : candidates) {
            if (Files.isRegularFile(candidate)) {
                return candidate;
            }
        }
        // Gradle's default test working directory is the project directory; resolve from the
        // compiled test classes too, so an IDE run cannot silently skip this contract.
        try {
            Path location = Path.of(RtCompositeShaderContractTest.class.getProtectionDomain()
                .getCodeSource().getLocation().toURI());
            for (Path directory = location; directory != null; directory = directory.getParent()) {
                Path direct = directory.resolve(DRIVER_RELATIVE);
                if (Files.isRegularFile(direct)) {
                    return direct;
                }
                Path nested = directory.resolve("java-mod").resolve(DRIVER_RELATIVE);
                if (Files.isRegularFile(nested)) {
                    return nested;
                }
            }
        } catch (Exception ignored) {
            // Fall through to the assertion below with a useful message.
        }
        throw new IllegalStateException("cannot locate " + DRIVER_RELATIVE);
    }

    private static String source() throws IOException {
        return Files.readString(DRIVER);
    }

    /** Body of a {@code private static final String NAME = """ ... """;} text block. */
    private static String shader(String source, String name) {
        String opener = "private static final String " + name + " = \"\"\";";
        int start = source.indexOf(opener);
        assertTrue(start >= 0, "missing shader text block " + name);
        int bodyStart = start + opener.length();
        int end = source.indexOf("\"\"\";", bodyStart);
        assertTrue(end > bodyStart, "unterminated shader text block " + name);
        return source.substring(bodyStart, end);
    }

    private static void assertLoadNotSample(String body, String texture) {
        assertTrue(body.contains(texture + ".Load(int3((int2)position.xy, 0))"),
            texture + " must be fetched at the exact pixel with Load(position.xy)");
        assertFalse(body.contains(texture + ".Sample("),
            texture + " is 1:1 and must not be sampled with the filtered sampler");
    }

    @Test
    void everyCompositeVariantLoadsItsOneToOneInputs() throws IOException {
        String source = source();

        assertLoadNotSample(shader(source, "COMPOSITE_PS"), "Visibility");
        assertLoadNotSample(shader(source, "COMPOSITE_REFLECTIONS_PS"), "Visibility");
        assertLoadNotSample(shader(source, "COMPOSITE_REFLECTIONS_PS"), "Reflections");
        assertLoadNotSample(shader(source, "COMPOSITE_DENOISED_PS"), "Denoised");
        assertLoadNotSample(shader(source, "COMPOSITE_REFLECTIONS_DENOISED_PS"), "Denoised");
        assertLoadNotSample(shader(source, "COMPOSITE_REFLECTIONS_DENOISED_PS"), "Reflections");
        assertLoadNotSample(shader(source, "COMPOSITE_RADIANCE_PS"), "Denoised");
        assertLoadNotSample(shader(source, "COMPOSITE_RADIANCE_REFLECTIONS_PS"), "Denoised");
        assertLoadNotSample(shader(source, "COMPOSITE_RADIANCE_REFLECTIONS_PS"), "Reflections");
    }

    @Test
    void theNrcCompositeLoadsItsOneToOneInputsAndKeepsGiTexLoad() throws IOException {
        String source = source();
        int start = source.indexOf("private static String nrcCompositeShader(");
        int end = source.indexOf("private static final int USAGE_UAV", start);
        assertTrue(start >= 0 && end > start, "nrcCompositeShader method not found");
        String body = source.substring(start, end);

        assertLoadNotSample(body, "Visibility");
        assertLoadNotSample(body, "Denoised");
        assertLoadNotSample(body, "Reflections");
        // The GI term already used the exact-pixel read; keep it that way.
        assertTrue(body.contains("GiTex.Load(int3((int2)position.xy, 0))"));
        assertTrue(body.contains("float4 gi = GiTex.Load("));
    }

    @Test
    void theCompositeGuardsThatEveryLoadInputIsTheTargetSize() throws IOException {
        String source = source();
        // Load is only valid at 1:1; the runtime guard is the precondition the shaders assume.
        assertTrue(source.contains("private static boolean compositeInputIsOneToOne("));
        assertTrue(source.contains("compositeInputIsOneToOne(sceneTex, colorWidth, colorHeight)"));
        assertTrue(source.contains("compositeInputIsOneToOne(shadowTex, colorWidth, colorHeight)"));
        assertTrue(source.contains("compositeInputIsOneToOne(this.reflectionTex, colorWidth, colorHeight)"));
        assertTrue(source.contains("texture.getWidth(0) == width && texture.getHeight(0) == height"));
    }
}
