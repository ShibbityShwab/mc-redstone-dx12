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
 * Contract test for the default-safe NRC-only path-trace signal work mode
 * ({@code DX12_PT_SIGNAL_MODE}). The actual ray work is native HLSL; this test pins the Java/Native
 * mode gate, parser and evidence tokens at source level.
 */
final class PathTraceSignalModeTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path PASS = locate(PASS_RELATIVE);

    private static Path locate(String relative) {
        try {
            Path location = Path.of(PathTraceSignalModeTest.class.getProtectionDomain()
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

    @Test
    void defaultPassthroughEnablesNrcOnlyWhileExplicitFullIsOptOut() {
        // Default process state: guided modulation/full-primary/RR_ALLOW/debug probe all off.
        assertFalse(Dx12PathTracePass.GUIDED_MODULATION);
        assertFalse(Dx12PathTracePass.FULL_PRIMARY);
        assertFalse(Dx12PathTracePass.RR_ALLOW);
        assertFalse(Dx12PathTracePass.DEBUG_VIEW_REQUESTED);
        assertFalse(Dx12PathTracePass.LABPBR_DEBUG_REQUESTED);
        assertTrue(Dx12PathTracePass.SIGNAL_MODE_NRC_ONLY);
        assertEquals("DX12_PT_SIGNAL_MODE", Dx12PathTracePass.SIGNAL_MODE_ENV);
        assertEquals("DX12_PT_LABPBR_DEBUG", Dx12PathTracePass.LABPBR_DEBUG_ENV);

        for (String auto : List.of("", "auto", " AUTO ")) {
            assertEquals(Dx12PathTracePass.SIGNAL_MODE_AUTO,
                Dx12PathTracePass.signalModeRequest(auto), "auto request: " + auto);
            assertTrue(Dx12PathTracePass.signalModeNrcOnly(
                Dx12PathTracePass.SIGNAL_MODE_AUTO, false, false, false, false, false));
        }
        for (String nrc : List.of("nrc", "nrc-only", " NRC_ONLY ", "fast")) {
            assertEquals(Dx12PathTracePass.SIGNAL_MODE_NRC,
                Dx12PathTracePass.signalModeRequest(nrc), "nrc request: " + nrc);
            assertTrue(Dx12PathTracePass.signalModeNrcOnly(
                Dx12PathTracePass.SIGNAL_MODE_NRC, false, false, false, false, false));
        }
        for (String full : List.of("full", "all", " ALL ", "off", "0", "false", "no",
                "unexpected")) {
            assertEquals(Dx12PathTracePass.SIGNAL_MODE_FULL,
                Dx12PathTracePass.signalModeRequest(full), "full/off request: " + full);
            assertFalse(Dx12PathTracePass.signalModeNrcOnly(
                Dx12PathTracePass.signalModeRequest(full), false, false, false, false, false));
        }
        assertEquals("auto", Dx12PathTracePass.signalModeName(Dx12PathTracePass.SIGNAL_MODE_AUTO));
        assertEquals("nrc", Dx12PathTracePass.signalModeName(Dx12PathTracePass.SIGNAL_MODE_NRC));
        assertEquals("full", Dx12PathTracePass.signalModeName(Dx12PathTracePass.SIGNAL_MODE_FULL));
    }

    @Test
    void everyDisplayedOrDiagnosticConsumerFallsBackToFullWork() {
        // Explicit nrc/auto cannot skip work for a consumer that reads more signals.
        assertFalse(Dx12PathTracePass.signalModeNrcOnly(
            Dx12PathTracePass.SIGNAL_MODE_AUTO, true, false, false, false, false),
            "guided modulation reads the four buckets");
        assertFalse(Dx12PathTracePass.signalModeNrcOnly(
            Dx12PathTracePass.SIGNAL_MODE_AUTO, false, true, false, false, false),
            "full-primary reads all four denoised buckets");
        assertFalse(Dx12PathTracePass.signalModeNrcOnly(
            Dx12PathTracePass.SIGNAL_MODE_AUTO, false, false, true, false, false),
            "DX12_PT_RR_ALLOW explicitly asks for RR-denoised buckets");
        assertFalse(Dx12PathTracePass.signalModeNrcOnly(
            Dx12PathTracePass.SIGNAL_MODE_AUTO, false, false, false, true, false),
            "material/emission debug views need direct signals");
        assertFalse(Dx12PathTracePass.signalModeNrcOnly(
            Dx12PathTracePass.SIGNAL_MODE_AUTO, false, false, false, false, true),
            "LabPBR probe keeps the previous emission/debug path");

        assertTrue(Dx12PathTracePass.debugEnvRequested("1"));
        assertTrue(Dx12PathTracePass.debugEnvRequested(" albedo "));
        for (String off : List.of("", "0", "off", "false", "no", " OFF ")) {
            assertFalse(Dx12PathTracePass.debugEnvRequested(off), "debug off: " + off);
        }
        assertFalse(Dx12PathTracePass.debugEnvRequested(null));
    }

    @Test
    void javaMirrorMatchesDefaultRawSignalRrBypass() {
        // Keep this display-aid mirror in step with path_trace_rr_bypass_decision: the default
        // guided passthrough and the guided opt-in both use raw signals; full-primary/RR_ALLOW
        // keep RR, and the explicit bypass diagnostic wins over all.
        assertTrue(Dx12PathTracePass.guidedRrBypass(false, false, false, false));
        assertTrue(Dx12PathTracePass.guidedRrBypass(true, false, false, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(false, false, true, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(true, false, true, false));
        assertFalse(Dx12PathTracePass.guidedRrBypass(false, true, false, false));
        assertTrue(Dx12PathTracePass.guidedRrBypass(false, true, false, true));
    }

    @Test
    void sourcePinsSignalModeParserGateAndEvidence() throws IOException {
        String source = source();
        for (String token : List.of(
                "static final String SIGNAL_MODE_ENV = \"DX12_PT_SIGNAL_MODE\";",
                "static final String LABPBR_DEBUG_ENV = \"DX12_PT_LABPBR_DEBUG\";",
                "static final int SIGNAL_MODE_REQUEST = signalModeRequest(System.getenv(SIGNAL_MODE_ENV));",
                "static final boolean SIGNAL_MODE_NRC_ONLY = signalModeNrcOnly(SIGNAL_MODE_REQUEST,",
                "static int signalModeRequest(String value)",
                "static boolean signalModeNrcOnly(int request, boolean guidedModulation,",
                "return !guidedModulation && !fullPrimary && !rrAllow && !debugView && !labpbrDebug;",
                "[rt-path-trace] path signal mode=",
                "(SIGNAL_MODE_NRC_ONLY ? \"nrc-only\" : \"full\")",
                "request=\"",
                "raw IndirectDiffuse + NRC guides u4/u5 + dedicated guide u6 + emission",
                "return forceBypass || (!fullPrimary && !rrAllow);")) {
            assertTrue(source.contains(token), "missing signal-mode token: " + token);
        }
    }
}
