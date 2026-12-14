package com.xgdt.dx12.config;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Properties;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * Config defaults and migration contract for the owner-approved all-on profile
 * (D2, 2026-12-14).
 *
 * <p>Pins four things:
 * <ol>
 *   <li>a fresh install (no properties file) writes exactly the documented
 *       all-on key set, with {@code lod_enabled=0} held for the batching
 *       decision;</li>
 *   <li>the literal fallbacks in {@link Dx12Config#load()} mirror the field
 *       initialisers, so an existing file that omits a key gets the same value
 *       as a fresh install (an empty properties file exercises every fallback);</li>
 *   <li>an existing properties file is never rewritten by the loader and every
 *       explicit value it contains wins, including explicit {@code 0}s and a
 *       deliberate {@code lod_enabled=1}; a later save preserves them;</li>
 *   <li>the pre-rebrand {@code config/gl4dx12.properties} is copied once,
 *       byte-for-byte, left untouched, and its tolerated {@code gbuffer} key is
 *       dropped from the new file on the next save.</li>
 * </ol>
 *
 * <p>{@link Dx12Config} is a singleton that resolves {@code user.dir} in its
 * constructor, so each test points {@code user.dir} at its own {@link TempDir}
 * and resets the private singleton before and after. {@code save()} is invoked
 * reflectively because it is what every public setter calls; this avoids
 * initialising the GPU backend from a unit test.
 */
final class Dx12ConfigDefaultsTest {

    private static final Path NEW_CONFIG = Path.of("config", "redstonerender.properties");
    private static final Path LEGACY_CONFIG = Path.of("config", "gl4dx12.properties");

    /** The documented D2 all-on key set (the only keys this test asserts exactly). */
    private static final String[] ALL_ON_KEYS = {
        "render_scale",
        "hud_native",
        "rt_shadows",
        "rt_samples",
        "rt_sun_angle",
        "rt_denoise",
        "rt_hand_denoise",
        "rt_nrc",
        "amd_fg",
        "hdr",
        "hdr_paper_white_nits",
        "lod_enabled",
    };

    @TempDir
    Path gameDir;

    private String originalUserDir;

    @BeforeEach
    void resetBeforeTest() throws Exception {
        originalUserDir = System.getProperty("user.dir");
        resetSingleton();
    }

    @AfterEach
    void restoreAfterTest() throws Exception {
        System.setProperty("user.dir", originalUserDir);
        resetSingleton();
    }

    @Test
    void freshInstallWritesAllOnProfile() throws Exception {
        Dx12Config config = load(gameDir);

        assertAllOnDefaults(config);

        Path file = gameDir.resolve(NEW_CONFIG);
        assertTrue(Files.isRegularFile(file), "fresh install must create " + NEW_CONFIG);

        Properties written = read(file);
        assertEquals("67", written.getProperty("render_scale"));
        assertEquals("1", written.getProperty("hud_native"));
        assertEquals("1", written.getProperty("rt_shadows"));
        assertEquals("4", written.getProperty("rt_samples"));
        assertEquals("0.267", written.getProperty("rt_sun_angle"));
        assertEquals("1", written.getProperty("rt_denoise"));
        assertEquals("1", written.getProperty("rt_hand_denoise"));
        assertEquals("1", written.getProperty("rt_nrc"));
        assertEquals("1", written.getProperty("amd_fg"));
        assertEquals("1", written.getProperty("hdr"));
        assertEquals("203", written.getProperty("hdr_paper_white_nits"));
        assertEquals("0", written.getProperty("lod_enabled"),
            "all-on LOD is held until the batching/instrumentation decision");
        assertFalse(written.containsKey("gbuffer"), "the removed gbuffer key must not be written");
        for (String key : ALL_ON_KEYS) {
            assertTrue(written.containsKey(key), "fresh install is missing documented key " + key);
        }
    }

    @Test
    void emptyExistingFileTakesTheSameDefaultsAsFreshInstall() throws Exception {
        Path file = gameDir.resolve(NEW_CONFIG);
        Files.createDirectories(file.getParent());
        Files.writeString(file, "", StandardCharsets.UTF_8);

        Dx12Config config = load(gameDir);

        // Every load() fallback must equal the field initialiser: this is the
        // mirror check that catches a default updated in only one place.
        assertAllOnDefaults(config);
        assertEquals("", Files.readString(file, StandardCharsets.UTF_8),
            "loading an existing file must not rewrite it");
    }

    @Test
    void existingFileKeepsExplicitValuesThroughLoadAndSave() throws Exception {
        // What an older release wrote: the pre-D2 defaults (all optional
        // features off). None of these may be replaced by the new defaults.
        Path file = writeNewConfig(String.join("\n",
            "render_scale=100",
            "hud_native=0",
            "rt_shadows=0",
            "rt_samples=2",
            "rt_sun_angle=1.5",
            "rt_denoise=0",
            "rt_hand_denoise=0",
            "rt_nrc=0",
            "amd_fg=0",
            "hdr=0",
            "hdr_paper_white_nits=100",
            "lod_enabled=1",
            ""));
        byte[] before = Files.readAllBytes(file);

        Dx12Config config = load(gameDir);
        assertEquals(100, config.getRenderScale());
        assertEquals(0, config.getHudNative());
        assertEquals(0, config.getRtShadows());
        assertEquals(2, config.getRtSamples());
        assertEquals(1.5f, config.getRtSunAngle(), 1.0e-6f);
        assertEquals(0, config.getRtDenoise());
        assertEquals(0, config.getRtHandDenoise());
        assertEquals(0, config.getRtNrc());
        assertEquals(0, config.getAmdFg());
        assertEquals(0, config.getHdr());
        assertEquals(100, config.getHdrPaperWhiteNits());
        assertEquals(1, config.getLodEnabled(), "explicit lod_enabled=1 must not be reset by D2");

        assertArrayEquals(before, Files.readAllBytes(file),
            "load must not rewrite an existing properties file");

        savePrivately(config); // what any public setter does
        assertTrue(Files.exists(file));
        Properties after = read(file);
        assertEquals("100", after.getProperty("render_scale"));
        assertEquals("0", after.getProperty("rt_shadows"));
        assertEquals("0", after.getProperty("rt_denoise"));
        assertEquals("0", after.getProperty("rt_hand_denoise"));
        assertEquals("0", after.getProperty("rt_nrc"));
        assertEquals("0", after.getProperty("amd_fg"));
        assertEquals("1", after.getProperty("lod_enabled"));
        assertEquals("100", after.getProperty("hdr_paper_white_nits"));
    }

    @Test
    void partialFileMixesExplicitValuesWithAllOnDefaults() throws Exception {
        Path file = writeNewConfig("render_scale=100\nrt_shadows=0\n");
        byte[] before = Files.readAllBytes(file);

        Dx12Config config = load(gameDir);

        // Explicit keys win.
        assertEquals(100, config.getRenderScale());
        assertEquals(0, config.getRtShadows());
        // Absent keys take the shipped defaults.
        assertEquals(1, config.getHudNative());
        assertEquals(1, config.getRtDenoise());
        assertEquals(1, config.getRtHandDenoise());
        assertEquals(1, config.getRtNrc());
        assertEquals(1, config.getAmdFg());
        assertEquals(4, config.getRtSamples());
        assertEquals(1, config.getHdr());

        assertArrayEquals(before, Files.readAllBytes(file),
            "load must not fill missing keys into an existing file");
    }

    @Test
    void legacyConfigIsCopiedOnceAndDropsGbufferOnNextSave() throws Exception {
        String legacyText = String.join("\n",
            "render_scale=100",
            "rt_shadows=0",
            "rt_denoise=0",
            "gbuffer=0",
            "");
        Path legacy = gameDir.resolve(LEGACY_CONFIG);
        Files.createDirectories(legacy.getParent());
        Files.writeString(legacy, legacyText, StandardCharsets.UTF_8);
        byte[] legacyBefore = Files.readAllBytes(legacy);

        Dx12Config config = load(gameDir);

        Path migrated = gameDir.resolve(NEW_CONFIG);
        assertTrue(Files.isRegularFile(migrated), "legacy config must be migrated");
        assertArrayEquals(legacyBefore, Files.readAllBytes(migrated),
            "migration is a byte-for-byte copy, so comments/unknown keys survive");
        assertArrayEquals(legacyBefore, Files.readAllBytes(legacy),
            "the legacy file is left untouched by migration");
        assertEquals(100, config.getRenderScale());
        assertEquals(0, config.getRtShadows());
        assertEquals(0, config.getRtDenoise());

        savePrivately(config);
        assertArrayEquals(legacyBefore, Files.readAllBytes(legacy),
            "saving the new file must never touch the legacy file");
        Properties after = read(migrated);
        assertFalse(after.containsKey("gbuffer"),
            "tolerated one-release legacy key is dropped from the new file on next save");
        assertEquals("100", after.getProperty("render_scale"));
        assertEquals("0", after.getProperty("rt_shadows"));
    }

    private static void assertAllOnDefaults(Dx12Config config) {
        assertEquals(67, config.getRenderScale());
        assertEquals(67, config.getEffectiveRenderScale());
        assertEquals(1, config.getHudNative());
        assertTrue(config.isHudNativeActive());
        assertEquals(1, config.getRtShadows());
        assertTrue(config.isRtShadowActive());
        assertEquals(4, config.getRtSamples());
        assertEquals(0.267f, config.getRtSunAngle(), 1.0e-6f);
        assertEquals(1, config.getRtDenoise());
        assertTrue(config.isRtDenoiseActive());
        assertEquals(1, config.getRtHandDenoise());
        assertTrue(config.isRtHandDenoiseActive());
        assertEquals(1, config.getRtNrc());
        assertTrue(config.isRtNrcActive());
        assertEquals(1, config.getAmdFg());
        assertTrue(config.isAmdFgEnabled());
        assertEquals(1, config.getHdr(), "hdr=1 is auto (HDR only when Windows HDR is on)");
        assertEquals(203, config.getHdrPaperWhiteNits());
        assertEquals(0, config.getLodEnabled(), "LOD held off until the batching decision");
        assertFalse(config.isLodActive());
    }

    private static Dx12Config load(Path dir) {
        System.setProperty("user.dir", dir.toAbsolutePath().toString());
        return Dx12Config.getInstance();
    }

    private static void resetSingleton() throws Exception {
        Field instance = Dx12Config.class.getDeclaredField("instance");
        instance.setAccessible(true);
        instance.set(null, null);
    }

    private static void savePrivately(Dx12Config config) throws Exception {
        Method save = Dx12Config.class.getDeclaredMethod("save");
        save.setAccessible(true);
        save.invoke(config);
    }

    private Path writeNewConfig(String content) throws Exception {
        Path file = gameDir.resolve(NEW_CONFIG);
        Files.createDirectories(file.getParent());
        Files.writeString(file, content, StandardCharsets.UTF_8);
        return file;
    }

    private static Properties read(Path file) throws Exception {
        Properties props = new Properties();
        try (var in = Files.newInputStream(file)) {
            props.load(in);
        }
        return props;
    }
}
