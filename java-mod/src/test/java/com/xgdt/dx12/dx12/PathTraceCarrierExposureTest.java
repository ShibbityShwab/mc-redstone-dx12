package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/**
 * Default-off contract for {@code DX12_PT_GUIDED_CARRIER_EXPOSURE}, the guided-raster carrier
 * look/exposure stage. No GPU or native call is made: these tests pin the env parser, the pure
 * source helper, and the generated shader source (exactly the previous source when unset/1.0).
 */
final class PathTraceCarrierExposureTest {
    private static final String PASS_RELATIVE =
        "src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java";
    private static final Path PASS = locate(PASS_RELATIVE);

    private static Path locate(String relative) {
        try {
            Path location = Path.of(PathTraceCarrierExposureTest.class.getProtectionDomain()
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

    /** Exact body of a {@code private static final String NAME = """ ... """;} text block. */
    private static String shader(String source, String name) {
        String opener = "private static final String " + name + " = \"\"\"";
        int start = source.indexOf(opener);
        assertTrue(start >= 0, "missing shader text block " + name);
        int bodyStart = start + opener.length();
        int end = source.indexOf("\"\"\"", bodyStart);
        assertTrue(end > bodyStart, "unterminated shader text block " + name);
        return source.substring(bodyStart, end);
    }

    /** Runtime value of a {@code """ ... """} text block (drops the opening newline/indent). */
    private static String textBlock(String source, String name) {
        String body = shader(source, name);
        assertTrue(body.startsWith("\n"), "text block " + name + " must open with a newline");
        return body.substring(1).stripIndent();
    }

    @Test
    void envNameDefaultsBoundsAndStaticWiringAreDefaultOne() throws IOException {
        assertEquals("DX12_PT_GUIDED_CARRIER_EXPOSURE",
            Dx12PathTracePass.GUIDED_CARRIER_EXPOSURE_ENV);
        assertEquals(1.0f, Dx12PathTracePass.GUIDED_CARRIER_EXPOSURE_DEFAULT, 0.0f);
        assertEquals(0.1f, Dx12PathTracePass.GUIDED_CARRIER_EXPOSURE_MIN, 0.0f);
        assertEquals(4.0f, Dx12PathTracePass.GUIDED_CARRIER_EXPOSURE_MAX, 0.0f);
        // The test JVM runs with the switch unset: the knob is at its inactive default.
        assertEquals(1.0f, Dx12PathTracePass.GUIDED_CARRIER_EXPOSURE, 0.0f);

        String source = source();
        assertTrue(source.contains(
            "static final float GUIDED_CARRIER_EXPOSURE =\n"
                + "        guidedCarrierExposure(System.getenv(GUIDED_CARRIER_EXPOSURE_ENV));"));
        assertTrue(source.contains(
            "static float guidedCarrierExposure(String value) {\n"
                + "        return boundedFinite(value, GUIDED_CARRIER_EXPOSURE_DEFAULT,\n"
                + "            GUIDED_CARRIER_EXPOSURE_MIN, GUIDED_CARRIER_EXPOSURE_MAX);\n"
                + "    }"));
    }

    @Test
    void parserDefaultsInvalidValuesAndClampsFiniteRange() {
        for (String def : new String[] {null, "", "  ", "bogus", "nan", "NaN", "Infinity",
                "-Infinity", "1.0x"}) {
            assertEquals(1.0f, Dx12PathTracePass.guidedCarrierExposure(def),
                "carrier exposure must fall back to 1.0: " + def);
        }
        assertEquals(1.0f, Dx12PathTracePass.guidedCarrierExposure("1"), 0.0f);
        assertEquals(1.0f, Dx12PathTracePass.guidedCarrierExposure(" 1.0 "), 0.0f);
        assertEquals(0.8f, Dx12PathTracePass.guidedCarrierExposure("0.8"), 0.0f);
        assertEquals(0.65f, Dx12PathTracePass.guidedCarrierExposure(" 0.65 "), 0.0f);
        assertEquals(1.25f, Dx12PathTracePass.guidedCarrierExposure("1.25"), 0.0f);
        assertEquals(2.5f, Dx12PathTracePass.guidedCarrierExposure("2.5"), 0.0f);
        // Finite values outside the look-dev range clamp to the bounds.
        assertEquals(0.1f, Dx12PathTracePass.guidedCarrierExposure("0.1"), 0.0f);
        assertEquals(4.0f, Dx12PathTracePass.guidedCarrierExposure("4.0"), 0.0f);
        for (String low : new String[] {"0", "-0.0", "-1", "0.01"}) {
            assertEquals(0.1f, Dx12PathTracePass.guidedCarrierExposure(low), 0.0f,
                "low clamp: " + low);
        }
        for (String high : new String[] {"4.0001", "9", "1e9", "100"}) {
            assertEquals(4.0f, Dx12PathTracePass.guidedCarrierExposure(high), 0.0f,
                "high clamp: " + high);
        }
    }

    @Test
    void carrierDecodeHelperIsExactAtOneAndMultiplicativeOtherwise() {
        assertEquals("float3 sceneLinear = SrgbToLinear(scene);",
            Dx12PathTracePass.GUIDED_CARRIER_DECODE);
        assertEquals(Dx12PathTracePass.GUIDED_CARRIER_DECODE,
            Dx12PathTracePass.guidedCarrierDecode(1.0f));
        assertEquals("float3 sceneLinear = SrgbToLinear(scene) * 0.800000;",
            Dx12PathTracePass.guidedCarrierDecode(0.8f));
        assertEquals("float3 sceneLinear = SrgbToLinear(scene) * 0.650000;",
            Dx12PathTracePass.guidedCarrierDecode(0.65f));
        assertEquals("float3 sceneLinear = SrgbToLinear(scene) * 0.100000;",
            Dx12PathTracePass.guidedCarrierDecode(0.1f));
        assertEquals("float3 sceneLinear = SrgbToLinear(scene) * 4.000000;",
            Dx12PathTracePass.guidedCarrierDecode(4.0f));
    }

    @Test
    void defaultGeneratedSourcesAreExactlyThePreviousSources() throws IOException {
        String source = source();
        String guidedBlock = textBlock(source, "COMPOSITE_PS");
        String expectedGuided = guidedBlock.replace(
            "static const float PT_SPECULAR_SCALE = 0.20;",
            "static const float PT_SPECULAR_SCALE = " + Dx12PathTracePass
                .guidedSpecularLiteral(Dx12PathTracePass.GUIDED_SPECULAR_SCALE) + ";");
        assertEquals(expectedGuided, Dx12PathTracePass.compositeSource(), () ->
            "unset/1.0 carrier exposure must leave the guided source byte-for-byte unchanged: "
                + mismatch(expectedGuided, Dx12PathTracePass.compositeSource()));
        // The only occurrence of the decode anchor is the original unscaled statement.
        assertEquals(1, occurrences(Dx12PathTracePass.compositeSource(),
            Dx12PathTracePass.GUIDED_CARRIER_DECODE));
        assertFalse(Dx12PathTracePass.compositeSource().contains("SrgbToLinear(scene) *"));
        assertTrue(Dx12PathTracePass.compositeSource().contains(
            Dx12PathTracePass.GUIDED_EMISSION_ADD));

        String fullBlock = textBlock(source, "FULL_PRIMARY_PS");
        assertEquals(fullBlock, Dx12PathTracePass.fullPrimarySource(), () ->
            "full-primary base template is the text block, with no carrier exposure stage: "
                + mismatch(fullBlock, Dx12PathTracePass.fullPrimarySource()));
        assertFalse(fullBlock.contains("SrgbToLinear"));
        assertFalse(fullBlock.contains("sceneLinear"));
        assertFalse(fullBlock.contains("GUIDED_CARRIER_EXPOSURE"));
    }

    @Test
    void wiringChainsTheCarrierReplacementBeforeTheUnchangedEmissionReplacement()
        throws IOException {
        String source = source();
        int start = source.indexOf("private static final String COMPOSITE_PS = \"\"\"");
        int end = source.indexOf("private static final String COMPOSITE_HISTORY_PS", start);
        assertTrue(start >= 0 && end > start, "COMPOSITE_PS declaration slice not found");
        String guidedDeclaration = source.substring(start, end);
        int emission = guidedDeclaration.indexOf(
            ".replace(GUIDED_EMISSION_ADD, guidedEmissionAdd(PRIMARY_EMISSION_SCALE))");
        int carrier = guidedDeclaration.indexOf(
            ".replace(GUIDED_CARRIER_DECODE, guidedCarrierDecode(GUIDED_CARRIER_EXPOSURE))");
        int specular = guidedDeclaration.indexOf(
            ".replace(\"static const float PT_SPECULAR_SCALE = 0.20;\"");
        assertTrue(specular >= 0 && carrier > specular && emission > carrier,
            "carrier exposure replace must be chained into the guided source, before the"
                + " unchanged emission replacement");
        // COMPOSITE_HISTORY_PS is derived from COMPOSITE_PS, so it inherits the same carrier
        // stage; FULL_PRIMARY_PS / FULL_PRIMARY_HISTORY_PS never receive the carrier replace.
        assertTrue(source.contains("private static final String COMPOSITE_HISTORY_PS = COMPOSITE_PS"));
        String fullDeclaration = source.substring(
            source.indexOf("private static final String FULL_PRIMARY_PS = \"\"\""),
            source.indexOf("private static final String FULL_PRIMARY_HISTORY_PS"));
        assertFalse(fullDeclaration.contains("GUIDED_CARRIER_EXPOSURE"));
        assertFalse(fullDeclaration.contains("GUIDED_CARRIER_DECODE"));
        assertFalse(source.contains(
            "FULL_PRIMARY_PS.replace(GUIDED_CARRIER_DECODE"));
        assertFalse(source.contains(
            "FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS\n"
                + "        .replace(GUIDED_CARRIER_DECODE"));
    }

    @Test
    void nonDefaultSourceScalesCarrierBeforeModulationAndKeepsEmissionIndependent()
        throws IOException {
        String scaled = Dx12PathTracePass.compositeSource().replace(
            Dx12PathTracePass.GUIDED_CARRIER_DECODE, Dx12PathTracePass.guidedCarrierDecode(0.65f));
        String scaledDecode = "float3 sceneLinear = SrgbToLinear(scene) * 0.650000;";
        assertTrue(scaled.contains(scaledDecode), "non-default source must scale the linear carrier");
        assertFalse(scaled.contains(Dx12PathTracePass.GUIDED_CARRIER_DECODE),
            "the unscaled decode statement must be replaced, not duplicated");
        assertEquals(1, occurrences(scaled, scaledDecode));

        // Ordering inside the guided composite: decode -> guided modulation branch -> emission add
        // -> coverage return. The carrier is scaled before either additive/modulated term sees it.
        int decode = scaled.indexOf(scaledDecode);
        int modulation = scaled.indexOf("#if PT_GUIDED_MODULATION");
        int offBranch = scaled.indexOf("float3 outColor = sceneLinear;");
        int emission = scaled.indexOf(Dx12PathTracePass.GUIDED_EMISSION_ADD);
        int ret = scaled.indexOf(
            "return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);");
        assertTrue(decode >= 0 && modulation > decode && offBranch > modulation
            && emission > offBranch && ret > emission,
            "carrier exposure must precede guided modulation/emission, emission before return");
        // Emission is independent of carrier exposure: its statement is untouched and reads only
        // the raw primary-emission channel, so lowering exposure does not dim emission.
        assertEquals(1, occurrences(scaled, Dx12PathTracePass.GUIDED_EMISSION_ADD));
        assertFalse(scaled.contains("PrimaryEmission.Load(int3(p, 0)).rgb * 0.650000"));
        assertFalse(scaled.contains("AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb) *"));
        // The same exposure never alters full-primary (which has its own exposure path).
        String full = Dx12PathTracePass.fullPrimarySource();
        assertEquals(full, full.replace(Dx12PathTracePass.GUIDED_CARRIER_DECODE,
            Dx12PathTracePass.guidedCarrierDecode(0.65f)),
            "full-primary source has no guided carrier decode statement to replace");
        assertFalse(full.contains("0.650000"));

        assertTrue(source().contains(
            ".replace(GUIDED_CARRIER_DECODE, guidedCarrierDecode(GUIDED_CARRIER_EXPOSURE))\n"
                + "            .replace(GUIDED_EMISSION_ADD, guidedEmissionAdd("
                + "PRIMARY_EMISSION_SCALE));"));
    }

    @Test
    void nonDefaultLogIsOncePerSessionOnlyForTheGuidedPreview() throws IOException {
        String source = source();
        assertTrue(source.contains("private boolean guidedCarrierExposureLogged;"));
        assertTrue(source.contains(
            "if (PREVIEW_MODE == MODE_GUIDED && GUIDED_CARRIER_EXPOSURE != 1.0f\n"
                + "            && !guidedCarrierExposureLogged) {"));
        assertTrue(source.contains("guidedCarrierExposureLogged = true;"));
        assertTrue(source.contains("guidedCarrierExposureLogged = false;"));
        assertEquals(1, occurrences(source, "guidedCarrierExposureLogged = false;"),
            "the log flag must be reset in exactly one per-session place");
        int closeStart = source.indexOf("    void close() {");
        assertTrue(closeStart > 0);
        assertTrue(source.indexOf("guidedCarrierExposureLogged = false;", closeStart) > closeStart,
            "the log flag reset must live in close() with the other per-session flags");
        assertTrue(source.contains("\"[rt-path-trace] guided carrier exposure=\""));
        assertTrue(source.contains(
            "+ \" (default 1.0; applied to sRGB-decoded raster carrier before guided\""));
        assertTrue(source.contains(
            "+ \" modulation/emission; \" + PRIMARY_EMISSION_SCALE_ENV"));
        assertTrue(source.contains("+ \" remains independent)\");"));
        // Default remains silent: the log lives after the first-dispatch notice and is behind the
        // non-default and guided-mode gates.
        int firstOk = source.indexOf("if (!firstOkLogged) {");
        int carrierLog = source.indexOf("if (PREVIEW_MODE == MODE_GUIDED && GUIDED_CARRIER_EXPOSURE");
        int signalMode = source.indexOf("if (!signalModeLogged) {", firstOk);
        assertTrue(firstOk > 0 && carrierLog > firstOk && signalMode > carrierLog,
            "carrier exposure log sits with the other once-per-session notices");
        assertEquals(1, occurrences(source, "[rt-path-trace] guided carrier exposure="),
            "the carrier exposure log format must be emitted from exactly one site");
    }

    @Test
    void freshJvmWithEnvSetGeneratesScaledGuidedSourceAndUntouchedFullPrimary()
        throws Exception {
        String output = runProbe();
        String composite = between(output, "<<<COMPOSITE>>>", "<<<FULL>>>");
        String full = between(output, "<<<FULL>>>", "<<<END>>>");
        String expectedComposite = Dx12PathTracePass.compositeSource().replace(
            Dx12PathTracePass.GUIDED_CARRIER_DECODE, Dx12PathTracePass.guidedCarrierDecode(0.65f));
        assertEquals(expectedComposite, composite,
            "fresh JVM with DX12_PT_GUIDED_CARRIER_EXPOSURE=0.65 must generate the scaled guided source");
        assertTrue(composite.contains("float3 sceneLinear = SrgbToLinear(scene) * 0.650000;"));
        assertFalse(composite.contains("float3 sceneLinear = SrgbToLinear(scene);"));
        assertTrue(composite.contains(Dx12PathTracePass.GUIDED_EMISSION_ADD));
        assertEquals(Dx12PathTracePass.fullPrimarySource(), full,
            "full-primary source must be untouched by the carrier exposure env");
        assertFalse(full.contains("SrgbToLinear(scene) *"));
        assertFalse(full.contains("0.650000"));
    }

    private static String runProbe() throws Exception {
        String java = Path.of(System.getProperty("java.home"), "bin", "java").toString();
        // Gradle's test classpath is longer than the Windows command line allows, so pass it in
        // a Java @argfile. Forward slashes avoid argfile backslash escaping on Windows.
        Path argfile = Files.createTempFile("carrier-exposure-probe-", ".args");
        Path outFile = Files.createTempFile("carrier-exposure-probe-", ".out");
        try {
            String classpath = System.getProperty("java.class.path").replace('\\', '/');
            Files.writeString(argfile,
                "-cp \"" + classpath + "\"\n"
                    + PathTraceCarrierExposureProbe.class.getName() + "\n",
                StandardCharsets.UTF_8);
            ProcessBuilder builder = new ProcessBuilder(java,
                "@" + argfile.toAbsolutePath().toString());
            builder.environment().put("DX12_PT_GUIDED_CARRIER_EXPOSURE", "0.65");
            builder.redirectErrorStream(true);
            builder.redirectOutput(outFile.toFile());
            Process process = builder.start();
            boolean exited = process.waitFor(60, TimeUnit.SECONDS);
            if (!exited) {
                process.destroyForcibly();
            }
            String output = Files.readString(outFile, StandardCharsets.UTF_8);
            assertTrue(exited, "probe JVM did not exit within 60 s; output: " + output);
            assertEquals(0, process.exitValue(), "probe JVM failed; output: " + output);
            return output;
        } finally {
            Files.deleteIfExists(argfile);
            Files.deleteIfExists(outFile);
        }
    }

    private static String mismatch(String expected, String actual) {
        int limit = Math.min(expected.length(), actual.length());
        int at = 0;
        while (at < limit && expected.charAt(at) == actual.charAt(at)) {
            at++;
        }
        return "length expected=" + expected.length() + " actual=" + actual.length()
            + ", first difference at " + at
            + ", expected context=" + context(expected, at)
            + ", actual context=" + context(actual, at);
    }

    private static String context(String text, int at) {
        int from = Math.max(0, at - 30);
        int to = Math.min(text.length(), at + 30);
        return "[" + text.substring(from, to).replace("\n", "\\n") + "]";
    }

    private static String between(String text, String startMarker, String endMarker) {
        int start = text.indexOf(startMarker);
        assertTrue(start >= 0, "missing marker " + startMarker + " in probe output");
        int bodyStart = start + startMarker.length();
        int end = text.indexOf(endMarker, bodyStart);
        assertTrue(end >= bodyStart, "missing marker " + endMarker + " in probe output");
        return text.substring(bodyStart, end);
    }

    private static int occurrences(String text, String needle) {
        int count = 0;
        for (int at = text.indexOf(needle); at >= 0; at = text.indexOf(needle, at + 1)) {
            count++;
        }
        return count;
    }
}
