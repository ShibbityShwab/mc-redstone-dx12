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
 * Pure CPU contract tests for the opt-in {@code world_raster} GPU timing scope (X-033 follow-up).
 *
 * <p>No native library is loaded: the tests pin the strict env gate, the exact 26.4 main-world
 * pass labels, the Java/native scope selector id, and the begin/end placement around the native
 * render pass calls.
 */
final class Dx12WorldRasterTimingScopeTest {
    private static final String ENCODER_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java";
    private static final String BACKEND_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java";
    private static final String PLAN_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassPlan.java";
    private static final String NATIVE_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12Native.java";
    private static final Path REPO = locateRepoRoot();

    private static Path locateRepoRoot() {
        try {
            Path location = Path.of(Dx12WorldRasterTimingScopeTest.class.getProtectionDomain()
                .getCodeSource().getLocation().toURI());
            for (Path directory = location; directory != null; directory = directory.getParent()) {
                if (Files.isRegularFile(directory.resolve("java-mod").resolve(ENCODER_RELATIVE))) {
                    return directory;
                }
            }
        } catch (Exception ignored) {
            // Fall through to the relative candidates below.
        }
        for (Path candidate : List.of(Path.of(""), Path.of(".."), Path.of("java-mod", ".."))) {
            Path root = candidate.toAbsolutePath().normalize();
            if (Files.isRegularFile(root.resolve("java-mod").resolve(ENCODER_RELATIVE))) {
                return root;
            }
        }
        throw new IllegalStateException("cannot locate repository root for " + ENCODER_RELATIVE);
    }

    private static String read(String relative) throws IOException {
        return Files.readString(REPO.resolve("java-mod").resolve(relative))
            .replace("\r\n", "\n");
    }

    private static int requireIndex(String source, String needle, String context) {
        int index = source.indexOf(needle);
        assertTrue(index >= 0, context + " lost " + needle);
        return index;
    }

    @Test
    void scopeGateIsStrictlyOptInAndMatchesTheNativeEnvContract() throws IOException {
        assertTrue(Dx12CommandEncoderBackend.gpuTimingScopeRequested("1"));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested(null));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested("0"));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested("true"));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested(" 1"));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested("1 "));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested("1\n"));
        assertFalse(Dx12CommandEncoderBackend.gpuTimingScopeRequested(""));

        String encoder = read(ENCODER_RELATIVE);
        assertTrue(encoder.contains(
            "private static final boolean GPU_TIMING_SCOPE_REQUESTED =\n"
                + "        gpuTimingScopeRequested(System.getenv(\"DX12_GPU_TIMING\"));"),
            "the world scope gate must read DX12_GPU_TIMING once and use the strict helper");
    }

    @Test
    void worldRasterLabelsMatchOnlyThe264MainWorldPassLabels() {
        // LevelRenderer.addMainPass label supplier: "Solid" on the improved-transparency path,
        // "Main" otherwise (26.4 client bytecode, lambda$addMainPass$1).
        assertTrue(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Main"));
        assertTrue(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Solid"));
        // Other 26.4 frame-graph/render-pass labels are deliberately outside the scope.
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Sky"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Clouds"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Outline"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Water mask"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("See through features"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Always on top features"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("main"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("solid"));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel("Main "));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel(""));
        assertFalse(Dx12CommandEncoderBackend.isWorldRasterPassLabel(null));
    }

    @Test
    void scopeSelectorAndNativeDeclarationArePinned() throws IOException {
        assertEquals(1, Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER);
        String nativeSource = read(NATIVE_RELATIVE);
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_RASTER = 1;"));
        assertTrue(nativeSource.contains(
            "public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);"));
    }

    @Test
    void worldScopeOpensAfterBeginRenderPassAndClosesBeforeEndRenderPass() throws IOException {
        String encoder = read(ENCODER_RELATIVE);

        int beginNative = requireIndex(encoder,
            "Dx12Native.dx12BeginRenderPass(this.ctx, colorTextures, colorMips,",
            "Dx12CommandEncoderBackend.beginSubpassNative");
        int openScope = requireIndex(encoder, "this.beginWorldRasterTimingScope(plan);",
            "Dx12CommandEncoderBackend.beginSubpassNative");
        assertTrue(beginNative < openScope,
            "world_raster begin must be recorded after dx12BeginRenderPass (transitions/clears excluded)");

        int beginHelper = requireIndex(encoder,
            "void beginWorldRasterTimingScope(Dx12RenderPassPlan plan)", "scope helper");
        int beginGate = requireIndex(encoder,
            "GPU_TIMING_SCOPE_REQUESTED && isWorldRasterPassLabel(plan.label())", "scope helper");
        int beginCall = requireIndex(encoder,
            "Dx12Native.dx12GpuTimingScope(this.ctx,\n"
                + "                Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER, true);",
            "scope helper");
        assertTrue(beginHelper < beginGate && beginGate < beginCall);

        int submit = requireIndex(encoder, "public void submitRenderPass()", "submitRenderPass");
        int closesOnlyWorld = requireIndex(encoder,
            "if (pass.usesWorldRasterTimingScope()) {\n"
                + "                this.endWorldRasterTimingScope();",
            "submitRenderPass");
        int closeScope = requireIndex(encoder, "this.endWorldRasterTimingScope();", "submitRenderPass");
        int endNative = requireIndex(encoder, "Dx12Native.dx12EndRenderPass(this.ctx);", "submitRenderPass");
        assertTrue(submit < closesOnlyWorld && closesOnlyWorld < closeScope && closeScope < endNative,
            "world_raster end must be recorded immediately before dx12EndRenderPass and only for the world pass");

        int endHelper = requireIndex(encoder, "void endWorldRasterTimingScope()", "scope helper");
        int endCall = requireIndex(encoder,
            "Dx12Native.dx12GpuTimingScope(this.ctx,\n"
                + "                Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER, false);",
            "scope helper");
        assertTrue(endHelper < endCall, "the end helper must record the closing timestamp");

        String backend = read(BACKEND_RELATIVE);
        assertTrue(backend.contains("boolean usesWorldRasterTimingScope() {\n"
            + "        return Dx12CommandEncoderBackend.worldRasterTimingScopeRequested()\n"
            + "            && !this.refused\n"
            + "            && Dx12CommandEncoderBackend.isWorldRasterPassLabel(this.plan.label());"));
        int nextSubpass = requireIndex(backend, "public void nextSubpass()", "nextSubpass");
        int endBefore = requireIndex(backend,
            "if (this.usesWorldRasterTimingScope()) {\n"
                + "            target.endWorldRasterTimingScope();\n"
                + "        }\n"
                + "        Dx12Native.dx12EndRenderPass(this.ctx);",
            "nextSubpass");
        assertTrue(nextSubpass < endBefore,
            "a subpass transition must close the world scope before ending the native pass");

        String plan = read(PLAN_RELATIVE);
        assertTrue(plan.contains("descriptor.label()"), "the plan must capture the descriptor label");
        assertTrue(plan.contains("String label() {\n"
            + "        if (this.labelSupplier == null) {\n"
            + "            return \"\";\n"
            + "        }\n"
            + "        String label = this.labelSupplier.get();\n"
            + "        return label == null ? \"\" : label;\n"
            + "    }"));
    }
}
