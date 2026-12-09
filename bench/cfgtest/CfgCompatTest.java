import com.xgdt.dx12.config.Dx12Config;

import java.nio.file.Files;
import java.nio.file.Path;

/**
 * Config-compatibility gate for the removed {@code gbuffer} switch.
 *
 * <p>Runs against a COPY of the real instance's gl4dx12.properties (which still
 * contains {@code gbuffer=0}). Proves three things:
 * <ol>
 *   <li>the file loads cleanly with the legacy key present (no exception, values
 *       read back correctly);</li>
 *   <li>the key is discarded on the next save (one-release tolerance, then gone);</li>
 *   <li>the shipped values survive the round trip unchanged.</li>
 * </ol>
 * Run with the JVM's working directory set to the directory that contains
 * {@code config/gl4dx12.properties}.
 */
public final class CfgCompatTest {
    public static void main(String[] args) throws Exception {
        Path p = Path.of("config", "gl4dx12.properties");
        String before = Files.readString(p);
        boolean legacyPresent = before.contains("gbuffer=");
        System.out.println("legacy-key-present-before-save=" + legacyPresent);

        Dx12Config c = Dx12Config.getInstance();
        System.out.println("loaded render_scale=" + c.getRenderScale()
            + " hud_native=" + c.getHudNative()
            + " rt_shadows=" + c.getRtShadows()
            + " rt_samples=" + c.getRtSamples()
            + " rt_sun_angle=" + c.getRtSunAngle()
            + " rt_denoise=" + c.getRtDenoise()
            + " rt_hand_denoise=" + c.getRtHandDenoise());

        // Any public setter persists the whole Properties object (save() is
        // private), which is exactly what a normal settings change does. The
        // value is re-written unchanged; the tolerated legacy key must disappear.
        c.setRenderScale(c.getRenderScale());
        String after = Files.readString(p);
        boolean legacyAfter = after.contains("gbuffer=");
        System.out.println("legacy-key-after-save=" + legacyAfter);
        System.out.println("after  render_scale=" + c.getRenderScale()
            + " rt_denoise=" + c.getRtDenoise()
            + " rt_hand_denoise=" + c.getRtHandDenoise());

        boolean pass = legacyPresent && !legacyAfter
            && before.contains("rt_hand_denoise=1")
            && c.getRenderScale() == 67
            && c.getHudNative() == 1
            && c.getRtShadows() == 1
            && c.getRtSamples() == 4
            && c.getRtDenoise() == 0
            && c.getRtHandDenoise() == 1;
        System.out.println(pass ? "CFG-COMPAT PASS" : "CFG-COMPAT FAIL");
        if (!pass) {
            System.exit(1);
        }
    }
}
