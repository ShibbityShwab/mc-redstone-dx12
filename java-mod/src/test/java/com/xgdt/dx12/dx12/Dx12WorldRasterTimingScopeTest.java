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
        assertEquals(2, Dx12Native.GPU_TIMING_SCOPE_WORLD_SKY);
        assertEquals(3, Dx12Native.GPU_TIMING_SCOPE_WORLD_CLOUDS);
        assertEquals(4, Dx12Native.GPU_TIMING_SCOPE_WORLD_WATER_MASK);
        assertEquals(5, Dx12Native.GPU_TIMING_SCOPE_WORLD_OUTLINE);
        assertEquals(6, Dx12Native.GPU_TIMING_SCOPE_WORLD_SEE_THROUGH);
        assertEquals(7, Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP);
        assertEquals(8, Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH);
        String nativeSource = read(NATIVE_RELATIVE);
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_RASTER = 1;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_SKY = 2;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_CLOUDS = 3;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_WATER_MASK = 4;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_OUTLINE = 5;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_SEE_THROUGH = 6;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP = 7;"));
        assertTrue(nativeSource.contains(
            "public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH = 8;"));
        assertTrue(nativeSource.contains(
            "public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);"));
    }

    @Test
    void worldPassLabelsMapToContiguousSelectorsAndEverythingElseIsExcluded() {
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Main"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Solid"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_SKY,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Sky"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_CLOUDS,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Clouds"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_WATER_MASK,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Water mask"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_OUTLINE,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Outline"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_SEE_THROUGH,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("See through features"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Always on top features"));
        assertEquals(Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH,
            Dx12CommandEncoderBackend.timingScopeForPassLabel("Integrate always on top depth"));
        // Exact match only: no case/whitespace folding and no prefix matching.
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("sky"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("Clouds "));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel(" Water mask"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("See through"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel(""));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel(null));
        // Refused OIT, debug-group names and non-world renderers stay outside the bounded slice.
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("Terrain"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("Blit sky"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("Blit clouds"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("Entity Outline"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("GUI"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("HUD"));
        assertEquals(0, Dx12CommandEncoderBackend.timingScopeForPassLabel("LOD"));
    }

    @Test
    void renderPassScopeOpensAfterBeginRenderPassAndClosesBeforeEndRenderPass() throws IOException {
        String encoder = read(ENCODER_RELATIVE);

        int beginNative = requireIndex(encoder,
            "Dx12Native.dx12BeginRenderPass(this.ctx, colorTextures, colorMips,",
            "Dx12CommandEncoderBackend.beginSubpassNative");
        int openScope = requireIndex(encoder, "this.beginRenderPassTimingScope(plan);",
            "Dx12CommandEncoderBackend.beginSubpassNative");
        assertTrue(beginNative < openScope,
            "pass scope begin must be recorded after dx12BeginRenderPass (transitions/clears excluded)");

        int beginHelper = requireIndex(encoder,
            "void beginRenderPassTimingScope(Dx12RenderPassPlan plan)", "scope helper");
        int beginOffGate = requireIndex(encoder,
            "void beginRenderPassTimingScope(Dx12RenderPassPlan plan) {\n"
                + "        if (!GPU_TIMING_SCOPE_REQUESTED) {\n"
                + "            return;\n"
                + "        }\n"
                + "        int scope = timingScopeForPassLabel(plan.label());",
            "scope helper");
        int beginLookup = requireIndex(encoder,
            "int scope = timingScopeForPassLabel(plan.label());", "scope helper");
        int beginGate = requireIndex(encoder, "if (scope != 0) {", "scope helper");
        int beginCall = requireIndex(encoder,
            "Dx12Native.dx12GpuTimingScope(this.ctx, scope, true);",
            "scope helper");
        assertTrue(beginHelper <= beginOffGate && beginOffGate < beginLookup
            && beginLookup < beginGate && beginGate < beginCall,
            "the begin helper must gate off before evaluating the label supplier, then record the timestamp");

        int submit = requireIndex(encoder, "public void submitRenderPass()", "submitRenderPass");
        int scopeLookup = requireIndex(encoder, "int timingScope = pass.timingScope();",
            "submitRenderPass");
        int closesOnlyInstrumented = requireIndex(encoder,
            "if (timingScope != 0) {\n"
                + "                this.endRenderPassTimingScope(timingScope);",
            "submitRenderPass");
        int closeScope = requireIndex(encoder, "this.endRenderPassTimingScope(timingScope);",
            "submitRenderPass");
        int endNative = requireIndex(encoder, "Dx12Native.dx12EndRenderPass(this.ctx);", "submitRenderPass");
        assertTrue(submit < scopeLookup && scopeLookup < closesOnlyInstrumented
            && closesOnlyInstrumented < closeScope && closeScope < endNative,
            "pass scope end must be recorded immediately before dx12EndRenderPass and only for an instrumented pass");

        int endHelper = requireIndex(encoder, "void endRenderPassTimingScope(int scope)", "scope helper");
        int endGate = requireIndex(encoder,
            "void endRenderPassTimingScope(int scope) {\n"
                + "        if (GPU_TIMING_SCOPE_REQUESTED && scope != 0) {",
            "scope helper");
        int endCall = requireIndex(encoder,
            "Dx12Native.dx12GpuTimingScope(this.ctx, scope, false);",
            "scope helper");
        assertTrue(endHelper <= endGate && endGate < endCall,
            "the end helper must gate and then record the closing timestamp with the same selector");

        String backend = read(BACKEND_RELATIVE);
        assertTrue(backend.contains("int timingScope() {\n"
            + "        if (!Dx12CommandEncoderBackend.renderPassTimingScopeRequested() || this.refused) {\n"
            + "            return 0;\n"
            + "        }\n"
            + "        return Dx12CommandEncoderBackend.timingScopeForPassLabel(this.plan.label());\n"
            + "    }"));
        int nextSubpass = requireIndex(backend, "public void nextSubpass()", "nextSubpass");
        int endBefore = requireIndex(backend,
            "int timingScope = this.timingScope();\n"
                + "        if (timingScope != 0) {\n"
                + "            target.endRenderPassTimingScope(timingScope);\n"
                + "        }\n"
                + "        Dx12Native.dx12EndRenderPass(this.ctx);",
            "nextSubpass");
        assertTrue(nextSubpass < endBefore,
            "a subpass transition must close the pass scope before ending the native pass");
        int reopen = requireIndex(backend, "target.beginSubpassNative(this.plan);", "nextSubpass");
        assertTrue(endBefore < reopen,
            "a subpass transition must re-open the scope with the same selector after re-begin");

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
