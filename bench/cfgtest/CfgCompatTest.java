import com.xgdt.dx12.config.Dx12Config;
import com.xgdt.dx12.shaderpack.ShaderPackManager;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;

/**
 * Config-compatibility gate across the identity migration and the removed
 * {@code gbuffer} switch, plus the removed NVIDIA NGX/DLSS and Intel XeSS keys.
 *
 * <p>Runs against a COPY of a pre-rebrand {@code config/gl4dx12.properties} (which
 * still contains {@code gbuffer=0} and the shipped profile). Proves five things:
 * <ol>
 *   <li>the mod creates {@code config/redstonerender.properties} from it;</li>
 *   <li>the tolerated legacy {@code gbuffer} key is dropped from the NEW file on the
 *       next save (one-release tolerance, then gone);</li>
 *   <li>the retired NVIDIA/XeSS keys are ignored (including a malformed value) and
 *       dropped from the NEW file on the next save; an old {@code dlss_sr=1} can no
 *       longer override {@code render_scale};</li>
 *   <li>the legacy file is left byte-identical: the migration is a copy, not a move;</li>
 *   <li>the shipped values load and survive the save round trip.</li>
 *   <li>the shaderpack configuration migrates the same way: a pre-rebrand
 *       {@code config/gl4dx12-shaderpacks.properties} is copied to
 *       {@code config/redstonerender-shaderpacks.properties} with its keys preserved and
 *       the legacy file left byte-identical, while writes go to the new file only.</li>
 * </ol>
 *
 * <p>Run with the JVM's working directory set to a scratch directory that contains
 * {@code config/gl4dx12.properties} and does NOT contain
 * {@code config/redstonerender.properties} (the gate refuses a dirty scratch dir). The
 * shaderpack part builds its own throw-away directory, so no second fixture is needed;
 * run it in a fresh JVM because {@link ShaderPackManager} is a singleton.
 * <pre>
 *   java -cp &lt;classes + slf4j&gt; CfgCompatTest
 * </pre>
 */
public final class CfgCompatTest {
    private static int failures = 0;

    private static void check(String name, boolean ok) {
        System.out.println((ok ? "PASS " : "FAIL ") + name);
        if (!ok) {
            failures++;
        }
    }

    public static void main(String[] args) throws Exception {
        Path legacy = Path.of("config", "gl4dx12.properties");
        Path migrated = Path.of("config", "redstonerender.properties");
        if (!Files.isRegularFile(legacy)) {
            System.out.println("CFG-COMPAT FAIL (missing " + legacy.toAbsolutePath() + ")");
            System.exit(1);
        }
        if (Files.exists(migrated)) {
            System.out.println("CFG-COMPAT FAIL (scratch dir already has "
                + migrated.toAbsolutePath() + "; migration would be masked)");
            System.exit(1);
        }

        byte[] legacyOriginal = Files.readAllBytes(legacy);
        String legacyTextBefore = new String(legacyOriginal, StandardCharsets.UTF_8);
        boolean legacyPresent = legacyTextBefore.contains("gbuffer=");
        boolean shippedInInput = legacyTextBefore.contains("rt_hand_denoise=1");
        System.out.println("legacy-key-present-before-save=" + legacyPresent);
        System.out.println("shipped-profile-present-before-save=" + shippedInInput);

        // The gate is documented to run on a throwaway COPY, so inject the retired
        // NVIDIA/XeSS keys here (including a non-numeric value). drop-on-load must not
        // parse them: old dlss_sr=1 must not override render_scale, junk must not crash.
        String retiredKeys = "\nngx_app_id=123456789\nngx_project_id=\n"
            + "dlss_sr=1\ndlss_quality=3\ndlss_preset=13\ndlss_fg=1\ndlss_fg_frames=2\n"
            + "xess_sr=1\nxess_quality=not-a-number\n";
        Files.writeString(legacy, legacyTextBefore + retiredKeys, StandardCharsets.UTF_8);
        byte[] legacyBefore = Files.readAllBytes(legacy);

        // First getInstance() triggers load(), which must migrate the legacy file.
        Dx12Config c = Dx12Config.getInstance();
        boolean newCreated = Files.exists(migrated);
        boolean legacyUntouchedAfterLoad = Arrays.equals(legacyBefore, Files.readAllBytes(legacy));
        int renderScale = c.getRenderScale();
        int effectiveRenderScale = c.getEffectiveRenderScale();
        int hudNative = c.getHudNative();
        int rtShadows = c.getRtShadows();
        int rtSamples = c.getRtSamples();
        float rtSunAngle = c.getRtSunAngle();
        int rtDenoise = c.getRtDenoise();
        int rtHandDenoise = c.getRtHandDenoise();
        int amdFg = c.getAmdFg();
        int rtNrc = c.getRtNrc();
        System.out.println("loaded render_scale=" + renderScale
            + " effective_render_scale=" + effectiveRenderScale
            + " hud_native=" + hudNative
            + " rt_shadows=" + rtShadows
            + " rt_samples=" + rtSamples
            + " rt_sun_angle=" + rtSunAngle
            + " rt_denoise=" + rtDenoise
            + " rt_hand_denoise=" + rtHandDenoise
            + " amd_fg=" + amdFg
            + " rt_nrc=" + rtNrc);

        check("new-file-created", newCreated);
        check("legacy-untouched-after-load", legacyUntouchedAfterLoad);
        check("removed-nvidia-keys-ignored",
            effectiveRenderScale == renderScale);
        check("shipped-values-load", shippedInInput
            && renderScale == 67
            && hudNative == 1
            && rtShadows == 1
            && rtSamples == 4
            && Math.abs(rtSunAngle - 0.267f) < 1.0e-4f
            && rtDenoise == 1
            && rtHandDenoise == 1
            && amdFg == 1
            && rtNrc == 1);

        // Any public setter persists the whole Properties object (save() is
        // private), which is exactly what a normal settings change does. The
        // tolerated legacy key must disappear from the new file, while the old
        // file stays byte-identical (a copy, not a move).
        c.setRenderScale(renderScale);
        String migratedAfter = Files.readString(migrated, StandardCharsets.UTF_8);
        boolean gbufferAfter = migratedAfter.contains("gbuffer=");
        String[] retired = {
            "ngx_app_id", "ngx_project_id", "dlss_sr", "dlss_quality", "dlss_preset",
            "dlss_fg", "dlss_fg_frames", "xess_sr", "xess_quality",
        };
        boolean nvidiaAfter = false;
        for (String key : retired) {
            if (migratedAfter.contains(key)) {
                nvidiaAfter = true;
                System.out.println("retired-key-after-save=" + key);
            }
        }
        boolean legacyUntouchedAfterSave = Arrays.equals(legacyBefore, Files.readAllBytes(legacy));
        System.out.println("legacy-key-after-save=" + gbufferAfter);
        System.out.println("after  render_scale=" + c.getRenderScale()
            + " rt_denoise=" + c.getRtDenoise()
            + " rt_hand_denoise=" + c.getRtHandDenoise());
        check("gbuffer-dropped-from-new-file", !gbufferAfter);
        check("nvidia-keys-dropped-from-new-file", !nvidiaAfter);
        check("legacy-untouched-after-save", legacyUntouchedAfterSave);

        // ------------------------------------------------------------------
        // Shaderpack config identity migration (new file added 2026-12-13).
        // Self-contained: a scratch game dir is created here, so the caller only
        // has to provide the main config/gl4dx12.properties fixture above.
        // ------------------------------------------------------------------
        Path shaderScratch = Files.createTempDirectory("rr-shaderpack-cfg");
        Path shaderConfigDir = Files.createDirectories(shaderScratch.resolve("config"));
        Path shaderLegacy = shaderConfigDir.resolve("gl4dx12-shaderpacks.properties");
        Path shaderMigrated = shaderConfigDir.resolve("redstonerender-shaderpacks.properties");
        Files.writeString(shaderLegacy,
            "enabled=false\nactive=\noption.example.ENABLED=1.0\n",
            StandardCharsets.UTF_8);
        byte[] shaderLegacyBefore = Files.readAllBytes(shaderLegacy);
        String previousUserDir = System.getProperty("user.dir");
        System.setProperty("user.dir", shaderScratch.toAbsolutePath().toString());
        try {
            ShaderPackManager shaderPacks = ShaderPackManager.getInstance();
            boolean shaderNewCreated = Files.exists(shaderMigrated);
            boolean shaderLegacyUntouchedAfterLoad =
                Arrays.equals(shaderLegacyBefore, Files.readAllBytes(shaderLegacy));
            float migratedValue = shaderPacks.getSetting("example", "ENABLED", -1.0f);
            shaderPacks.setSetting("example", "ENABLED", 2.0f);
            String shaderMigratedAfter = Files.readString(shaderMigrated, StandardCharsets.UTF_8);
            boolean shaderLegacyUntouchedAfterSave =
                Arrays.equals(shaderLegacyBefore, Files.readAllBytes(shaderLegacy));
            System.out.println("shaderpack  migrated=" + shaderNewCreated
                + " value=" + migratedValue
                + " saved=" + shaderMigratedAfter.contains("option.example.ENABLED=2.0"));
            check("shaderpack-new-file-created", shaderNewCreated);
            check("shaderpack-legacy-untouched-after-load", shaderLegacyUntouchedAfterLoad);
            check("shaderpack-keys-preserved", migratedValue == 1.0f);
            check("shaderpack-writes-new-file",
                shaderMigratedAfter.contains("option.example.ENABLED=2.0"));
            check("shaderpack-legacy-untouched-after-save", shaderLegacyUntouchedAfterSave);
        } finally {
            System.setProperty("user.dir", previousUserDir);
        }

        boolean pass = failures == 0;
        System.out.println(pass ? "CFG-COMPAT PASS" : "CFG-COMPAT FAIL");
        if (!pass) {
            System.exit(1);
        }
    }
}
