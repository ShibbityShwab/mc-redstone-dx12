package com.xgdt.dx12.bench;

import com.xgdt.dx12.config.Dx12Config;
import java.nio.file.Files;
import java.nio.file.Path;
import net.fabricmc.api.ClientModInitializer;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents;
import net.minecraft.client.Minecraft;

/**
 * Unattended test entrypoint: loads the benchmark world from inside the game.
 *
 * <p>Why this exists: driving the client from outside (Prism quickplay, menu
 * clicks, chat commands) was unreliable - Prism's {@code JoinWorldOnLaunch}
 * works only intermittently and the menu automation races the UI. This
 * entrypoint opens the world through {@code WorldOpenFlows.openWorld(levelId)}
 * on the render thread, so a benchmark pass needs no launcher feature, no mouse
 * and no keyboard input at all.
 *
 * <p>Activation: {@code dx12_bench=1} in {@code gl4dx12.properties}. The world
 * folder is {@code bench_world} (default {@code FrozenAB2}); the rest of the
 * scenario (time/weather/gamemode, steady-state mask series, fps measurement,
 * screenshot, JSON) is handled by {@code Dx12RtShadowDriver.benchTick} once the
 * world is up. With the flag off this class only reads one file and registers an
 * empty tick callback.
 */
@Environment(EnvType.CLIENT)
public final class Dx12BenchEntrypoint implements ClientModInitializer {
    private static final String TAG = "[rt-shadow]";

    private int ticks;
    private boolean tried;
    private boolean enabled;
    private String world = "FrozenAB2";
    private int retries;

    @Override
    public void onInitializeClient() {
        ClientTickEvents.END_CLIENT_TICK.register(this::onEndTick);
    }

    private void onEndTick(Minecraft client) {
        if (this.tried) {
            return;
        }
        this.ticks++;
        if (!this.enabled) {
            if (this.ticks < 20) {
                return;
            }
            // Read the flag once the config object exists (a few ticks in).
            if (!readFlag()) {
                this.tried = true;
                return;
            }
            this.enabled = true;
            System.err.println(TAG + " BENCH world-open enabled (dx12_bench=1, world='"
                + this.world + "')");
            System.err.flush();
        }
        if (client.level != null) {
            this.tried = true;
            return;
        }
        // No public screen accessor in 26.4, so gate on time instead: the client
        // tick loop starts before resource loading finishes. Start early (tick
        // 100) and retry every 100 ticks; a too-early attempt throws and is
        // absorbed by the retry, so the world opens as soon as it is possible.
        if (this.ticks < 100) {
            return;
        }
        if (this.retries > 0 && (this.ticks % 100) != 0) {
            return;
        }
        if (this.retries > 8) {
            this.tried = true;
            System.err.println(TAG + " BENCH openWorld gave up after retries");
            System.err.flush();
            return;
        }
        this.retries++;
        try {
            System.err.println(TAG + " BENCH openWorld('" + this.world + "') attempt "
                + this.retries + " at tick " + this.ticks);
            System.err.flush();
            client.createWorldOpenFlows().openWorld(this.world, () -> {
                System.err.println(TAG + " BENCH openWorld FAILED for '" + this.world + "'");
                System.err.flush();
            });
            this.tried = true;
        } catch (Throwable t) {
            this.tried = false;
            System.err.println(TAG + " BENCH openWorld threw (will retry): " + t);
            System.err.flush();
        }
    }

    private boolean readFlag() {
        try {
            Path path = Dx12Config.getInstance().configPathForDiagnostics();
            if (path == null || !Files.isRegularFile(path)) {
                return false;
            }
            String text = Files.readString(path);
            if (readInt(text, "dx12_bench", 0) != 1) {
                return false;
            }
            String w = readString(text, "bench_world");
            if (w != null && !w.isEmpty()) {
                this.world = w;
            }
            return true;
        } catch (Throwable t) {
            return false;
        }
    }

    private static int readInt(String text, String key, int fallback) {
        java.util.regex.Matcher m = java.util.regex.Pattern
            .compile("(?m)^\\s*" + java.util.regex.Pattern.quote(key)
                + "\\s*[=:]\\s*(-?\\d+)")
            .matcher(text);
        if (m.find()) {
            try {
                return Integer.parseInt(m.group(1));
            } catch (NumberFormatException ignored) {
                return fallback;
            }
        }
        return fallback;
    }

    private static String readString(String text, String key) {
        java.util.regex.Matcher m = java.util.regex.Pattern
            .compile("(?m)^\\s*" + java.util.regex.Pattern.quote(key) + "\\s*[=:]\\s*(\\S+)")
            .matcher(text);
        return m.find() ? m.group(1).trim() : null;
    }
}

