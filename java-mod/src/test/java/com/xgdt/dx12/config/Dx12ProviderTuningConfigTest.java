package com.xgdt.dx12.config;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Properties;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * Persistence and range-mapping contract for the Java-configurable FidelityFX
 * provider tuning added by F-010/F-011/F-014.
 *
 * <p>Every key is a slider position 0..101 where 0 means "provider default" and
 * maps to {@code Float.NaN} on the JNI protocol (native clears the override and
 * makes no ffxConfigure call). Positions 1 and 101 map exactly to the wrapper's
 * lower/upper bounds; the mapping must match provider_tuning.rs.
 */
final class Dx12ProviderTuningConfigTest {

    private static final Path NEW_CONFIG = Path.of("config", "redstonerender.properties");
    private static final String[] ALL_TUNING_KEYS = {
        "fsr4_velocity_factor",
        "fsr4_reactiveness_scale",
        "fsr4_shading_change_scale",
        "fsr4_accumulation_added_per_frame",
        "fsr4_min_disocclusion_accumulation",
        "rr_cross_bilateral_normal_strength",
        "rr_stability_bias",
        "rr_max_radiance",
        "rr_radiance_clip_std_k",
        "rr_gaussian_kernel_relaxation",
        "rr_disocclusion_threshold",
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
    void freshInstallPersistsEveryTuningKeyAtProviderDefault() throws Exception {
        Dx12Config config = load();
        assertEquals(5, Dx12Config.ffxTuningKeyCount(Dx12Config.FFX_TUNING_EFFECT_FSR4));
        assertEquals(6, Dx12Config.ffxTuningKeyCount(Dx12Config.FFX_TUNING_EFFECT_RR));
        for (int effect = 0; effect <= 1; effect++) {
            for (int key = 0; key < Dx12Config.ffxTuningKeyCount(effect); key++) {
                assertEquals(0, config.getFfxTuningPosition(effect, key));
                assertTrue(Float.isNaN(config.getFfxTuningValue(effect, key)),
                    "provider default must push NaN (clear override), not a value");
            }
        }
        Properties written = read(gameDir.resolve(NEW_CONFIG));
        for (String key : ALL_TUNING_KEYS) {
            assertEquals("0", written.getProperty(key),
                "fresh install must write provider-default position for " + key);
        }
        assertFalse(written.containsKey("rr_debug_view_linear_depth_bounds"),
            "the two-float debug bounds key is intentionally not exposed");
    }

    @Test
    void explicitTuningPositionsLoadClampAndSurviveASave() throws Exception {
        Path file = gameDir.resolve(NEW_CONFIG);
        Files.createDirectories(file.getParent());
        Files.writeString(file, String.join("\n",
            "fsr4_velocity_factor=51",
            "fsr4_min_disocclusion_accumulation=101",
            "rr_stability_bias=26",
            "rr_max_radiance=999",
            "rr_radiance_clip_std_k=-7",
            ""), StandardCharsets.UTF_8);

        Dx12Config config = load();
        assertEquals(51, config.getFfxTuningPosition(0, 0));
        assertEquals(0.5f, config.getFfxTuningValue(0, 0), 1.0e-6f);
        assertEquals(101, config.getFfxTuningPosition(0, 4), "101 is the inclusive upper position");
        assertEquals(1.0f, config.getFfxTuningValue(0, 4), 1.0e-6f);
        assertEquals(26, config.getFfxTuningPosition(1, 1));
        assertEquals(0.25f, config.getFfxTuningValue(1, 1), 1.0e-6f);
        assertEquals(101, config.getFfxTuningPosition(1, 2), "values above 101 clamp to 101");
        assertEquals(1_000_000.0f, config.getFfxTuningValue(1, 2), 0.5f);
        assertEquals(0, config.getFfxTuningPosition(1, 3), "negative positions fall back to default");
        assertTrue(Float.isNaN(config.getFfxTuningValue(1, 3)));
        // Keys absent from the file default to provider default, not to zero-valued overrides.
        assertTrue(Float.isNaN(config.getFfxTuningValue(0, 1)));
        assertTrue(Float.isNaN(config.getFfxTuningValue(1, 0)));
    }

    @Test
    void setterClampsPersistsAndRoundTripsThroughASingletonReload() throws Exception {
        Dx12Config config = load();
        config.setFfxTuningPosition(0, 2, 51);      // shading-change-scale midpoint
        config.setFfxTuningPosition(1, 0, 101);     // cross-bilateral normal strength max
        config.setFfxTuningPosition(1, 4, -50);     // clamps to 0 = provider default
        config.setFfxTuningPosition(1, 5, 5000);    // clamps to 101

        Properties written = read(gameDir.resolve(NEW_CONFIG));
        assertEquals("51", written.getProperty("fsr4_shading_change_scale"));
        assertEquals("101", written.getProperty("rr_cross_bilateral_normal_strength"));
        assertEquals("0", written.getProperty("rr_gaussian_kernel_relaxation"));
        assertEquals("101", written.getProperty("rr_disocclusion_threshold"));
        assertEquals(500_000.0f, config.getFfxTuningValue(0, 2), 1.0f);
        assertEquals(1.0f, config.getFfxTuningValue(1, 0), 1.0e-6f);

        resetSingleton();
        Dx12Config reloaded = load();
        assertEquals(51, reloaded.getFfxTuningPosition(0, 2));
        assertEquals(101, reloaded.getFfxTuningPosition(1, 0));
        assertEquals(0, reloaded.getFfxTuningPosition(1, 4));
        assertEquals(101, reloaded.getFfxTuningPosition(1, 5));
    }

    @Test
    void positionMappingCoversTheWrapperRangesIncludingNegativeMinDisocclusion() {
        assertEquals(0.0f, Dx12Config.ffxTuningValueAt(0, 0, 1), 1.0e-6f);
        assertEquals(1.0f, Dx12Config.ffxTuningValueAt(0, 0, 101), 1.0e-6f);
        assertEquals(-1.0f, Dx12Config.ffxTuningValueAt(0, 4, 1), 1.0e-6f);
        assertEquals(0.0f, Dx12Config.ffxTuningValueAt(0, 4, 51), 1.0e-6f);
        assertEquals(1.0f, Dx12Config.ffxTuningValueAt(0, 4, 101), 1.0e-6f);
        assertEquals(50.0f, Dx12Config.ffxTuningValueAt(1, 3, 51), 1.0e-6f);
        assertEquals(1_000_000.0f, Dx12Config.ffxTuningValueAt(0, 1, 101), 0.5f);
        assertEquals(1_000_000.0f, Dx12Config.ffxTuningValueAt(1, 2, 101), 0.5f);
        assertTrue(Float.isNaN(Dx12Config.ffxTuningValueAt(0, 0, 0)));
        assertTrue(Float.isNaN(Dx12Config.ffxTuningValueAt(9, 9, 50)));
    }

    @Test
    void translationKeysAndInvalidAccessAreExplicit() {
        assertEquals("options.redstonerender.fsr4_velocity_factor",
            Dx12Config.ffxTuningTranslationKey(0, 0));
        assertEquals("options.redstonerender.rr_disocclusion_threshold",
            Dx12Config.ffxTuningTranslationKey(1, 5));
        assertThrows(IllegalArgumentException.class,
            () -> Dx12Config.ffxTuningTranslationKey(1, 6));
        assertEquals(0, Dx12Config.ffxTuningKeyCount(7));
        Dx12Config config = load();
        assertEquals(0, config.getFfxTuningPosition(-1, 0));
        assertThrows(IllegalArgumentException.class,
            () -> config.setFfxTuningPosition(0, 6, 20));
    }

    private Dx12Config load() {
        System.setProperty("user.dir", gameDir.toAbsolutePath().toString());
        return Dx12Config.getInstance();
    }

    private static void resetSingleton() throws Exception {
        Field instance = Dx12Config.class.getDeclaredField("instance");
        instance.setAccessible(true);
        instance.set(null, null);
    }

    private static Properties read(Path file) throws Exception {
        Properties props = new Properties();
        try (var in = Files.newInputStream(file)) {
            props.load(in);
        }
        return props;
    }
}
