package com.xgdt.dx12.bench;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.blaze3d.pipeline.RenderTarget;
import com.xgdt.dx12.config.Dx12Config;
import com.xgdt.dx12.gui.Dx12SettingsScreen;
import com.xgdt.dx12.dx12.Dx12Native;
import com.xgdt.dx12.dx12.Dx12RtScene;
import com.xgdt.dx12.dx12.Dx12RtShadowDriver;
import java.nio.charset.StandardCharsets;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.security.MessageDigest;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import net.fabricmc.api.ClientModInitializer;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents;
import net.fabricmc.fabric.api.client.rendering.v1.level.LevelRenderEvents;
import net.minecraft.client.Minecraft;
import net.minecraft.client.Screenshot;
import net.minecraft.client.gui.components.OptionsList;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.gui.screens.options.OptionsSubScreen;
import net.minecraft.client.gui.screens.options.VideoSettingsScreen;
import net.minecraft.client.renderer.state.GameRenderState;
import net.minecraft.client.renderer.state.level.CameraRenderState;
import net.minecraft.client.renderer.state.level.LevelRenderState;
import net.minecraft.client.renderer.state.level.SkyRenderState;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.permissions.PermissionSet;

/**
 * Unattended test entrypoint: canonical scenario matrix + parallel instances.
 *
 * <p>Why this exists: a single in-process pass used to cost ~40-55 s, of which
 * ~85 % was JVM start, world load and chunk settle. Relaunching per scenario is
 * therefore the dominant cost of an A/B sweep. With {@code bench_matrix=1} this
 * class opens the world once and then runs <b>N scenarios sequentially in the
 * same session</b>: apply config overrides, move the camera to a fixed pose,
 * set the sun (world time), wait for the TLAS to settle, sample the same
 * 5-point steady-state mask series the single-pass harness uses, measure fps,
 * capture a PNG, and append one JSONL row per scenario.
 *
 * <p>What this class does <b>not</b> own: the renderer. Every value it reports
 * comes from the same native readbacks the single-pass harness used
 * ({@code dx12RtMaskStats}, {@code dx12RtDenoiseRadianceStats},
 * {@code dx12RtStats}); the only driver cooperation is three texture handles
 * and one G-buffer apply that mirrors the existing live poller, added as an
 * inert façade. Rendering is unchanged: with {@code bench_matrix} absent or 0
 * this class behaves exactly like the old entrypoint (and with
 * {@code dx12_bench=1} it only opens the world, as before).
 *
 * <p>Determinism contract: the world is frozen (advance_time/advance_weather
 * off, weather clear), the camera is re-locked to the scenario pose on every
 * tick, the TLAS must stop growing before sampling starts, and the mask series
 * starts only after a warm-up. The default settle only watches the native
 * {@code built} count; the opt-in {@code bench_settle=stable} mode instead waits
 * for every RT counter the bench can see (sections/built/tris/TLAS plus the
 * Java-side RT upload byte/counter totals) to stop moving for K checks, bounded
 * by frames and wall time, and records the start/end/delta of those counters
 * per row so a parity capture can prove the scene was quiescent. Two rows for
 * the same scenario id in one run,
 * or the same scenario id across two launches, must agree on the mask
 * statistics; the report script enforces that and fails loudly if they do not.
 *
 * <p>Optional camera motion: a per-scenario {@code "motion"} object
 * ({@code yawDegPerFrame}, {@code pitchDegPerFrame}, {@code dxPerFrame},
 * {@code dyPerFrame}, {@code dzPerFrame}, all defaulting to 0) advances the
 * locked camera once per rendered frame from the existing {@code END_MAIN}
 * hook, and only while the row is in its warm-up, sample or fps phase. The
 * settle phase and the capture itself never move the camera. This is what
 * lets a scenario exercise motion-dependent history (RR/FG/FSR ghosting)
 * with a deterministic pose path; the applied parameters and frame count are
 * recorded on the JSONL row under {@code "motion"}.
 */
@Environment(EnvType.CLIENT)
public final class Dx12BenchEntrypoint implements ClientModInitializer {
    private static final String TAG = "[bench]";
    private static final String SCHEMA = "harness/1";
    private static final String DEFAULT_OUT =
        "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\bench";

    /** Phases of the per-scenario state machine (tick driven, 20 Hz). */
    private static final int P_IDLE = 0;
    private static final int P_PREAMBLE = 1;
    private static final int P_CALIBRATE = 2;
    private static final int P_SETTLE = 3;
    private static final int P_WARMUP = 4;
    private static final int P_SAMPLE = 5;
    private static final int P_FPS = 6;
    private static final int P_CAPTURE = 7;
    private static final int P_NEXT = 8;
    private static final int P_DONE = 9;

    private int ticks;

    // ---- gate / mode ---------------------------------------------------
    private boolean gateRead;
    private volatile boolean enabled;
    private boolean matrix;
    private boolean legacy;
    private boolean parallel;
    private boolean done;
    private String tag = "matrix";
    private String world = "FrozenAB2";
    private String scenariosPath;
    private String adapterName = "unknown";
    private Path outDir = Path.of(DEFAULT_OUT);
    private int instance = 1;
    private int benchFrames = 90;
    private int warmupFrames = 100;
    private int sampleStride = 16;
    private int sampleCount = 5;
    private boolean captureEnabled = true;
    private int maxPhaseSeconds = 45;
    // ---- settle mode (opt-in stable settle) ---------------------------
    // Default "built" is the historic behaviour: the native `built` count must
    // repeat 3 checks in a row. "stable" additionally requires sections/tris and
    // the Java RT upload counters to hold still for `settleChecks` consecutive
    // checks, bounded by frames and wall time.
    private String settleMode = "built";
    private int settleChecks = 5;
    private int settleCheckFrames = 10;
    private int settleEpsilon;
    private int settleTimeoutFrames = 1800;
    private int settleWallSec = 30;

    // ---- plan ----------------------------------------------------------
    private List<Scenario> plan = new ArrayList<>();
    private int index = -1;
    private volatile int phase = P_IDLE;
    private long phaseStartNanos;
    private int rowCount;
    private String runTag = "";

    // ---- per-scenario state --------------------------------------------
    private long scenarioStartNanos;
    private int scenarioStartFrame;
    private int settleStartFrame;
    private int warmupStartFrame;
    private int nextSampleFrame;
    private int nextCheckFrame;
    private int samplesTaken;
    private int lastBuilt = -1;
    private int stableCount;
    private int fpsStartFrame = -1;
    private int fpsFrame0 = -1;
    private long fpsStartNanos;
    private double fps;
    private boolean fpsValid;
    // Additive per-frame telemetry. Kept separate from the legacy fps window
    // calculation so existing fps/fpsValid/seconds semantics stay unchanged.
    private final FrameTimeRecorder frameTimeRecorder =
        new FrameTimeRecorder(FrameTimeRecorder.DEFAULT_CAPACITY);
    private FrameTimeSummary frameTimeSummary = FrameTimeSummary.EMPTY;
    private Boolean focusAtStart;
    private Boolean focusAtEnd;
    private Boolean windowFocused;
    private int focusFramesFocused;
    private int focusFramesUnfocused;
    private int focusFramesUnknown;
    private int captureStartFrame = -1;
    /** Post-warm-up presented-frame settle frames used by parallel slots before capture. */
    static final int PARALLEL_CAPTURE_SETTLE_FRAMES = 45;
    private boolean captureStarted;
    private volatile boolean captureDone;
    private volatile boolean captureOk;
    // ---- opt-in async GPU pass timing (X-033 / INF-01, DX12_GPU_TIMING=1) ----
    private boolean gpuTimingRequested;
    private boolean gpuTimingPollWarned;
    private final GpuTimingAccumulator gpuTiming = new GpuTimingAccumulator();
    private boolean captureLockHeld;
    private boolean uiProbeOpened;
    private boolean uiProbeShotStarted;
    private String captureFile = "";
    private double sunRequested = Double.NaN;
    private Integer timeRequested;
    private double sunMeasured = Double.NaN;
    private String camPose = "n/a";
    private String poseRequested = "n/a";
    private int builtAtFinish;
    private SceneCounters settleStartCounters;
    private SceneCounters settleEndCounters;
    private SceneCounters settleAnchor;
    private SceneCounters lastCounters;
    private int settleAnchorFrame;
    private int settleFrames;
    private int settleChecksDone;
    private int settleStableWindowFrames;
    private long settleElapsedMs;
    private boolean settleStableReached;
    private boolean settleTimedOut;
    private SceneCounters sampleStartCounters;
    private SceneCounters sampleEndCounters;
    private SceneCounters captureCounters;
    private final StringBuilder rawSeries = new StringBuilder();
    private final StringBuilder handSeries = new StringBuilder();
    private final StringBuilder denSeries = new StringBuilder();
    private String radiance = "";
    private String rt = "";
    private final List<String> warnings = new ArrayList<>();

    // ---- session state -------------------------------------------------
    private int frames;
    private int sessionStartFrame;
    private int calibStep;
    private int calibFrame;
    private double calibA0;
    private double calibA1;
    private double sunSlope;
    private boolean sunCalibrated;
    private float lastConeDeg = Float.NaN;
    private int lastConeSpp = -1;
    private double fpsSeconds;
    private boolean sessionStarted;
    private LinkedHashMap<String, String> configSnapshot = new LinkedHashMap<>();
    private String dllSha = "missing";
    private String jarName = "missing";
    private String jarSha = "missing";
    private boolean overridesActive;

    // ---- pose lock -----------------------------------------------------
    // The render-thread motion hook and the tick-driven state machine both
    // mutate/read the locked pose, so every access goes through poseLock.
    private final Object poseLock = new Object();
    private boolean poseActive;
    private double poseX;
    private double poseY;
    private double poseZ;
    private float poseYaw;
    private float posePitch;
    private double origX;
    private double origY;
    private double origZ;
    private float origYaw;
    private float origPitch;
    private boolean origNoGravity;
    private boolean origSaved;

    // ---- per-scenario camera motion (opt-in) ---------------------------
    // Advanced once per rendered frame by the END_MAIN hook while the phase is
    // P_WARMUP/P_SAMPLE/P_FPS. Reset in startScenario().
    private long motionFramesApplied;
    private volatile boolean motionFaulted;
    private float motionStartYaw;
    private float motionStartPitch;

    private int retries;
    private boolean worldRequested;

    @Override
    public void onInitializeClient() {
        // Per-frame counter only: no native calls, no state changes. Cheap.
        // Wrapped so a Fabric API reorganisation can never stop the client from
        // starting for everyone else; without the counter the matrix runner
        // fails its phase timeouts and reports that instead of guessing.
        try {
            LevelRenderEvents.END_MAIN.register(ctx -> {
                if (this.enabled) {
                    this.frames++;
                    if (this.phase == P_FPS) {
                        this.observeFpsFrame();
                    }
                    this.advanceMotionPerFrame();
                }
            });
        } catch (Throwable t) {
            log("per-frame hook unavailable (" + t + "); bench_matrix would time out");
        }
        ClientTickEvents.END_CLIENT_TICK.register(this::onEndTick);
    }

    // ------------------------------------------------------------------
    // Gate + world open
    // ------------------------------------------------------------------

    private void onEndTick(Minecraft client) {
        if (this.done) {
            return;
        }
        this.ticks++;
        int tick = this.ticks;
        if (!this.gateRead) {
            if (tick < 20) {
                return;
            }
            this.gateRead = true;
            readGate();
            if (!this.enabled) {
                this.done = true;
                return;
            }
        }
        if (client.level == null) {
            openWorldTick(client);
            return;
        }
        if (!this.sessionStarted) {
            beginSession(client);
            return;
        }
        if (!this.matrix) {
            // Legacy single-pass mode: the driver owns everything from here.
            this.done = true;
            return;
        }
        try {
            tickStateMachine(client);
        } catch (Throwable t) {
            fail("state machine threw: " + t);
        }
    }

    private void readGate() {
        try {
            Path path = configPath();
            if (path == null || !Files.isRegularFile(path)) {
                this.enabled = false;
                return;
            }
            String text = Files.readString(path);
            this.matrix = readInt(text, "bench_matrix", 0) == 1;
            this.legacy = readInt(text, "dx12_bench", 0) == 1;
            if (!this.matrix && !this.legacy) {
                this.enabled = false;
                return;
            }
            this.enabled = true;
            String w = readString(text, "bench_world", null);
            if (w != null && !w.isEmpty()) {
                this.world = w;
            }
            if (!this.matrix) {
                log("BENCH world-open enabled (dx12_bench=1, world='" + this.world + "')");
                return;
            }
            this.tag = sanitize(readString(text, "bench_tag", "matrix"));
            this.scenariosPath = readString(text, "bench_scenarios", null);
            String out = readString(text, "bench_out", null);
            if (out != null && !out.isEmpty()) {
                this.outDir = Path.of(out);
            }
            this.parallel = readInt(text, "bench_parallel", 0) == 1;
            this.instance = clamp(readInt(text, "bench_instance", 1), 1, 9);
            this.benchFrames = clamp(readInt(text, "bench_frames", 90), 30, 900);
            this.warmupFrames = clamp(readInt(text, "bench_warmup", 100), 20, 900);
            this.sampleStride = clamp(readInt(text, "bench_sample_stride", 16), 4, 240);
            this.sampleCount = clamp(readInt(text, "bench_samples", 5), 1, 8);
            this.captureEnabled = readInt(text, "bench_capture", 1) == 1;
            this.maxPhaseSeconds = clamp(readInt(text, "bench_phase_timeout_sec", 45), 5, 300);
            // Opt-in GPU pass timing is an environment gate, the same one the native session
            // reads at creation time. Default off: the bench never calls the native poll export.
            this.gpuTimingRequested =
                gpuTimingRequestedValue(System.getenv("DX12_GPU_TIMING"));
            this.gpuTiming.setRequested(this.gpuTimingRequested);
            // Stable settle is opt-in: no key (or bench_settle=built) keeps the
            // historic 3-check `built` contract, byte for byte.
            String settle = readString(text, "bench_settle", "built");
            this.settleMode = settle != null && settle.trim().equalsIgnoreCase("stable")
                ? "stable" : "built";
            this.settleChecks = clamp(readInt(text, "bench_settle_k", 5), 2, 60);
            this.settleCheckFrames = clamp(readInt(text, "bench_settle_check", 10), 1, 60);
            this.settleEpsilon = clamp(readInt(text, "bench_settle_epsilon", 0), 0, 10_000_000);
            this.settleTimeoutFrames =
                clamp(readInt(text, "bench_settle_timeout", 1800), 40, 20_000);
            // Keep the bounded wall timeout strictly below the phase timeout so a
            // settle that never quiesces warns and proceeds instead of turning the
            // whole row into a FATAL row loss.
            this.settleWallSec = clamp(readInt(text, "bench_settle_wall_sec", 30), 1,
                Math.max(1, this.maxPhaseSeconds - 1));
            String ad = readString(text, "bench_adapter", null);
            if (ad != null && !ad.isEmpty()) {
                this.adapterName = ad;
            }
            if (this.legacy) {
                log("WARN both bench_matrix=1 and dx12_bench=1; matrix wins, driver pass suppressed");
            }
            log("matrix gate: tag=" + this.tag + " scenarios=" + this.scenariosPath
                + " instance=" + this.instance + " parallel=" + this.parallel
                + " out=" + this.outDir + " settleDefault=" + this.settleMode
                + " gpuTiming=" + (this.gpuTimingRequested ? "on(DX12_GPU_TIMING=1)" : "off")
                + ("stable".equals(this.settleMode)
                    ? "(k=" + this.settleChecks + " check=" + this.settleCheckFrames
                        + " eps=" + this.settleEpsilon + " timeout="
                        + this.settleTimeoutFrames + "f/" + this.settleWallSec + "s)"
                    : "(legacy)"));
        } catch (Throwable t) {
            this.enabled = false;
            log("gate read failed (ignored): " + t);
        }
    }

    private void openWorldTick(Minecraft client) {
        if (!this.matrix && !this.legacy) {
            return;
        }
        if (this.ticks < 100) {
            return;
        }
        if (this.retries > 0 && (this.ticks % 100) != 0) {
            return;
        }
        if (this.retries > 12) {
            fail("openWorld gave up after retries");
            return;
        }
        this.retries++;
        try {
            log("BENCH openWorld('" + this.world + "') attempt " + this.retries
                + " at tick " + this.ticks);
            client.createWorldOpenFlows().openWorld(this.world, () -> {
                log("BENCH openWorld FAILED for '" + this.world + "'");
            });
        } catch (Throwable t) {
            log("BENCH openWorld threw (will retry): " + t);
        }
    }

    // ------------------------------------------------------------------
    // Session start
    // ------------------------------------------------------------------

    private void beginSession(Minecraft client) {
        this.sessionStarted = true;
        this.sessionStartFrame = this.frames;
        try {
            if (!loadPlan()) {
                return;
            }
            snapshotConfig();
            hashBuild(client);
            captureOriginalPose(client);
            applyBaselineCommands(client);
            if (this.matrix) {
                // A fresh run must not append to a previous run's file.
                Files.deleteIfExists(jsonlPath());
                Files.deleteIfExists(donePath());
            }
            this.runTag = this.tag;
            this.phase = P_PREAMBLE;
            this.phaseStartNanos = System.nanoTime();
            log("session start: world='" + this.world + "' scenarios=" + this.plan.size()
                + " profileKeys=" + this.configSnapshot.size() + " dll=" + this.dllSha.substring(0, 12)
                + " jar=" + this.jarName);
        } catch (Throwable t) {
            fail("session start failed: " + t);
        }
    }

    private boolean loadPlan() {
        try {
            if (this.scenariosPath == null || this.scenariosPath.isEmpty()) {
                fail("bench_scenarios is not set");
                return false;
            }
            Path p = Path.of(this.scenariosPath);
            if (!Files.isRegularFile(p)) {
                fail("scenario file not found: " + p);
                return false;
            }
            JsonObject root = JsonParser.parseString(Files.readString(p)).getAsJsonObject();
            LinkedHashMap<String, String> baseProfile = new LinkedHashMap<>();
            if (root.has("profile")) {
                baseProfile.putAll(profileOf(root.getAsJsonObject("profile")));
            }
            // Top-level "settle" is the default settle mode for every row;
            // a row may override it with "settle"/"settleStable".
            String baseSettle = settleValue(root.get("settle"));
            double[] basePose = root.has("pose") ? poseOf(root.getAsJsonArray("pose")) : null;
            JsonArray arr = root.getAsJsonArray("scenarios");
            if (arr == null || arr.isEmpty()) {
                fail("scenario file has no scenarios[]");
                return false;
            }
            List<Scenario> list = new ArrayList<>();
            for (JsonElement el : arr) {
                JsonObject o = el.getAsJsonObject();
                Scenario s = new Scenario();
                s.id = o.has("id") ? o.get("id").getAsString() : ("s" + list.size());
                s.safeId = sanitize(s.id);
                s.pose = o.has("pose") ? poseOf(o.getAsJsonArray("pose")) : basePose;
                if (o.has("motion")) {
                    s.motion = MotionSpec.parse(o.get("motion"));
                }
                if (o.has("motionDuringCapture")) {
                    s.motionDuringCapture = o.get("motionDuringCapture").getAsBoolean();
                }
                if (o.has("uiProbe")) {
                    String probe = o.get("uiProbe").getAsString();
                    switch (probe) {
                        case "vanilla-video", "vanilla-video-end",
                            "redstone-settings", "redstone-settings-end" -> s.uiProbe = probe;
                        default -> {
                            fail("unknown uiProbe '" + probe + "'");
                            return false;
                        }
                    }
                }
                if (o.has("uiProbeKeep")) {
                    s.uiProbeKeep = o.get("uiProbeKeep").getAsBoolean();
                }
                if (o.has("sun")) {
                    s.sun = o.get("sun").getAsDouble();
                }
                if (o.has("time")) {
                    s.time = o.get("time").getAsInt();
                }
                if (o.has("samples")) {
                    s.samples = o.get("samples").getAsInt();
                }
                if (o.has("capture")) {
                    s.capture = o.get("capture").getAsBoolean();
                }
                if (o.has("warmup")) {
                    s.warmup = o.get("warmup").getAsInt();
                }
                s.settle = baseSettle;
                if (o.has("settle")) {
                    s.settle = settleValue(o.get("settle"));
                }
                if (o.has("settleStable")) {
                    s.settleStable = o.get("settleStable").getAsBoolean();
                }
                if (o.has("settleK")) {
                    s.settleK = o.get("settleK").getAsInt();
                }
                if (o.has("settleEpsilon")) {
                    s.settleEpsilon = o.get("settleEpsilon").getAsInt();
                }
                if (o.has("settleTimeoutFrames")) {
                    s.settleTimeoutFrames = o.get("settleTimeoutFrames").getAsInt();
                }
                if (o.has("settleWallSec")) {
                    s.settleWallSec = o.get("settleWallSec").getAsInt();
                }
                s.profile.putAll(baseProfile);
                if (o.has("profile")) {
                    s.profile.putAll(profileOf(o.getAsJsonObject("profile")));
                }
                if (o.has("commands")) {
                    for (JsonElement c : o.getAsJsonArray("commands")) {
                        s.commands.add(c.getAsString());
                    }
                }
                list.add(s);
            }
            this.plan = list;
            int stableRows = 0;
            for (Scenario s : list) {
                if (stableSettleFor(s)) {
                    stableRows++;
                }
            }
            log("loaded " + list.size() + " scenarios from " + p
                + (stableRows > 0 ? " (settle=stable rows: " + stableRows + ")" : ""));
            return true;
        } catch (Throwable t) {
            fail("scenario file parse failed: " + t);
            return false;
        }
    }

    private static Map<String, String> profileOf(JsonObject o) {
        LinkedHashMap<String, String> m = new LinkedHashMap<>();
        for (Map.Entry<String, JsonElement> e : o.entrySet()) {
            m.put(e.getKey(), e.getValue().getAsString());
        }
        return m;
    }

    /** "settle" accepts "stable"/"built" or the boolean shorthand. */
    private static String settleValue(JsonElement e) {
        if (e == null || e.isJsonNull()) {
            return null;
        }
        if (e.getAsJsonPrimitive().isBoolean()) {
            return e.getAsBoolean() ? "stable" : "built";
        }
        return e.getAsString();
    }

    private static double[] poseOf(JsonArray a) {
        double[] pose = new double[Math.min(5, a.size())];
        for (int i = 0; i < pose.length; i++) {
            pose[i] = a.get(i).getAsDouble();
        }
        return pose;
    }

    private void applyBaselineCommands(Minecraft client) {
        // Same frozen scenario the single-pass harness applies, but once per
        // session instead of once per launch. 26.4 gamerule names.
        cmd(client, "gamerule minecraft:advance_time false");
        cmd(client, "gamerule minecraft:advance_weather false");
        cmd(client, "gamerule minecraft:spawn_mobs false");
        cmd(client, "weather clear");
        cmd(client, "gamemode creative");
        cmd(client, "time set 6000");
        cmd(client, "save-all");
        log("baseline commands applied (frozen time/weather, creative)");
    }

    private void captureOriginalPose(Minecraft client) {
        if (client.player == null) {
            return;
        }
        this.origX = client.player.getX();
        this.origY = client.player.getY();
        this.origZ = client.player.getZ();
        this.origYaw = client.player.getYRot();
        this.origPitch = client.player.getXRot();
        this.origNoGravity = client.player.isNoGravity();
        this.origSaved = true;
        log(String.format(Locale.ROOT, "original pose %.2f,%.2f,%.2f yaw=%.1f pitch=%.1f",
            this.origX, this.origY, this.origZ, this.origYaw, this.origPitch));
    }

    // ------------------------------------------------------------------
    // State machine
    // ------------------------------------------------------------------

    private void tickStateMachine(Minecraft client) {
        // Automated/factory runs launch without user input, so Windows can leave the fresh
        // window unfocused and the renderer/DWM throttles it (the row honestly records
        // windowFocused=false). Request foreground through SDL at most twice a second while
        // unfocused; this only ever raises this process's own Minecraft window and never
        // steals focus once the window is already active.
        if (this.frames - this.lastWindowRaiseFrame >= 30 && !Boolean.TRUE.equals(readWindowFocus(client))) {
            tryRaiseOwnWindow(client);
        }
        switch (this.phase) {
            case P_PREAMBLE -> tickPreamble(client);
            case P_CALIBRATE -> tickCalibrate(client);
            case P_SETTLE -> tickSettle(client);
            case P_WARMUP -> tickWarmup(client);
            case P_SAMPLE -> tickSample(client);
            case P_FPS -> tickFps(client);
            case P_CAPTURE -> tickCapture(client);
            case P_NEXT -> startScenario(client, this.index + 1);
            case P_DONE -> finishAll(client);
            default -> {
                // nothing
            }
        }
    }

    private void tickPreamble(Minecraft client) {
        int since = this.frames - this.sessionStartFrame;
        if (since >= 60 && this.frames >= this.nextCheckFrame) {
            this.nextCheckFrame = this.frames + 10;
            int built = parseBuilt();
            if (built > 0 && built == this.lastBuilt) {
                this.stableCount++;
            } else {
                this.stableCount = 0;
                this.lastBuilt = built;
            }
        }
        // 380 frames: the driver's own session-start mask series samples at
        // frames 120/180/240/300/360 and does a blocking readback each time.
        // Starting scenario 1 inside that window would put five deviceWaitIdle
        // stalls inside its fps measurement, so the preamble waits it out.
        boolean settled = this.stableCount >= 3 && since >= 380;
        if (!settled) {
            if (since > 1800) {
                warn("preamble settle timeout; starting anyway");
            } else {
                return;
            }
        }
        if (!this.sunCalibrated) {
            this.phase = P_CALIBRATE;
            this.phaseStartNanos = System.nanoTime();
            this.calibStep = 0;
            this.calibFrame = this.frames;
            cmd(client, "time set 6000");
            return;
        }
        startScenario(client, 0);
    }

    private void tickCalibrate(Minecraft client) {
        int since = this.frames - this.calibFrame;
        if (since < 8) {
            return;
        }
        if (this.calibStep == 0) {
            this.calibA0 = readSunDeg();
            cmd(client, "time set 6100");
            this.calibStep = 1;
            this.calibFrame = this.frames;
            return;
        }
        this.calibA1 = readSunDeg();
        double d = wrapDelta(this.calibA1 - this.calibA0) / 100.0;
        this.sunSlope = Math.abs(d) < 1e-5 ? 0.0 : d;
        this.sunCalibrated = true;
        if (this.sunSlope == 0.0) {
            warn("sun calibration failed (sunAngle did not move with /time set);"
                + " scenarios with a sun angle will not control the sun");
        } else {
            log(String.format(Locale.ROOT,
                "sun calibrated: a(6000)=%.4fdeg a(6100)=%.4fdeg slope=%+.6f deg/tick",
                this.calibA0, this.calibA1, this.sunSlope));
        }
        startScenario(client, 0);
    }

    private void startScenario(Minecraft client, int i) {
        if (i >= this.plan.size()) {
            this.phase = P_DONE;
            return;
        }
        this.index = i;
        Scenario s = this.plan.get(i);
        this.phaseStartNanos = System.nanoTime();
        this.scenarioStartNanos = System.nanoTime();
        this.scenarioStartFrame = this.frames;
        this.settleStartFrame = this.frames;
        this.nextCheckFrame = this.frames;
        this.lastBuilt = -1;
        this.stableCount = 0;
        this.samplesTaken = 0;
        this.nextSampleFrame = Integer.MAX_VALUE;
        this.fpsStartFrame = -1;
        this.fpsFrame0 = -1;
        this.fpsStartNanos = 0L;
        this.fps = 0.0;
        this.fpsValid = false;
        this.frameTimeRecorder.reset();
        this.frameTimeSummary = FrameTimeSummary.EMPTY;
        this.focusAtStart = null;
        this.focusAtEnd = null;
        this.windowFocused = null;
        this.focusFramesFocused = 0;
        this.focusFramesUnfocused = 0;
        this.focusFramesUnknown = 0;
        this.captureStartFrame = -1;
        this.captureStarted = false;
        this.captureDone = false;
        this.captureOk = false;
        this.captureFile = "";
        this.captureLockHeld = false;
        this.uiProbeOpened = false;
        this.uiProbeShotStarted = false;
        this.motionFramesApplied = 0L;
        this.motionFaulted = false;
        this.rawSeries.setLength(0);
        this.handSeries.setLength(0);
        this.denSeries.setLength(0);
        this.radiance = "";
        this.rt = "";
        this.sunMeasured = Double.NaN;
        this.timeRequested = null;
        this.camPose = "n/a";
        this.builtAtFinish = 0;
        this.warnings.clear();
        this.overridesActive = false;
        this.settleStartCounters = SceneCounters.read();
        this.settleEndCounters = null;
        this.settleAnchor = null;
        this.lastCounters = null;
        this.settleAnchorFrame = this.frames;
        this.settleFrames = 0;
        this.settleChecksDone = 0;
        this.settleStableWindowFrames = 0;
        this.settleElapsedMs = 0L;
        this.settleStableReached = false;
        this.settleTimedOut = false;
        this.sampleStartCounters = null;
        this.sampleEndCounters = null;
        this.captureCounters = null;

        log("scenario[" + i + "] '" + s.id + "' apply");
        applyOverrides(client, s);
        applyPose(client, s);
        synchronized (this.poseLock) {
            this.motionStartYaw = this.poseYaw;
            this.motionStartPitch = this.posePitch;
        }
        if (s.motion.active()) {
            if (this.poseActive) {
                log(String.format(Locale.ROOT,
                    "scenario[%d] '%s' motion ACTIVE during warmup/sample/fps only"
                        + " (settle/capture static): yawDegPerFrame=%.6f"
                        + " pitchDegPerFrame=%.6f dxPerFrame=%.6f dyPerFrame=%.6f"
                        + " dzPerFrame=%.6f",
                    i, s.id, s.motion.yawDegPerFrame, s.motion.pitchDegPerFrame,
                    s.motion.dxPerFrame, s.motion.dyPerFrame, s.motion.dzPerFrame));
            } else {
                this.warnings.add("motion requested but no pose lock is active; motion ignored");
                log("scenario[" + i + "] WARN motion requested without a pose lock; ignored");
            }
        }
        applySun(client, s);
        // Row-level commands (e.g. summon a boat to make the vanilla water-mask
        // render type produce mask geometry). Executed after the pose so the
        // entity lands where the row looks.
        if (!s.commands.isEmpty()) {
            for (String command : s.commands) {
                cmd(client, command);
            }
            log("scenario[" + i + "] commands applied: " + s.commands);
        }
        this.phase = P_SETTLE;
    }

    private void applyOverrides(Minecraft client, Scenario s) {
        Dx12Config cfg = Dx12Config.getInstance();
        for (Map.Entry<String, String> e : s.profile.entrySet()) {
            String key = e.getKey();
            String val = e.getValue();
            try {
                switch (key) {
                    case "render_scale" -> cfg.setRenderScale(Integer.parseInt(val));
                    case "hud_native" -> cfg.setHudNative(Integer.parseInt(val));
                    case "rt_shadows" -> cfg.setRtShadows(Integer.parseInt(val));
                    case "rt_samples" -> cfg.setRtSamples(Integer.parseInt(val));
                    case "rt_sun_angle" -> cfg.setRtSunAngle(Float.parseFloat(val));
                    case "rt_denoise" -> cfg.setRtDenoise(Integer.parseInt(val));
                    case "rt_hand_denoise" -> cfg.setRtHandDenoise(Integer.parseInt(val));
                    case "rt_shadow_strength" -> cfg.setRtShadowStrength(Integer.parseInt(val));
                    case "gbuffer" -> {
                        // Removed user switch: the shared G-buffer is automatic for
                        // rt_denoise=1. Tolerated so existing scenario files still run;
                        // the value is deliberately ignored (no warning, no effect).
                    }
                    case "amd_fg" -> cfg.setAmdFg(Integer.parseInt(val));
                    case "fg_interp_gate_px" -> {
                        cfg.setFgInterpGatePx(Integer.parseInt(val));
                        // setter persists only; the native FG gate is an atomic live value, so
                        // push it now just like the settings screen does.
                        if (Dx12Native.isLoaded()) {
                            Dx12Native.dx12SetAmdFgInterpGatePx(cfg.getFgInterpGatePx());
                        }
                    }
                    case "upscale_mode" -> cfg.setUpscaleMode(Integer.parseInt(val));
                    case "upscale_sharpness" -> cfg.setUpscaleSharpness(Integer.parseInt(val));
                    case "rt_nrc" -> cfg.setRtNrc(Integer.parseInt(val));
                    case "nrc_res_div" -> cfg.setNrcResDiv(Integer.parseInt(val));
                    case "nrc_gain" -> cfg.setNrcGain(Integer.parseInt(val));
                    case "rt_hand_denoise_strength" ->
                        cfg.setRtHandDenoiseStrength(Integer.parseInt(val));
                    case "lod_enabled" -> cfg.setLodEnabled(Integer.parseInt(val));
                    case "lod_distance" -> cfg.setLodDistance(Integer.parseInt(val));
                    case "lod_quality" -> cfg.setLodQuality(Integer.parseInt(val));
                    // RTGI radiance A/B (2026-12-10): rt_lighting selects the
                    // multi-light radiance pass; rtx_lights feeds it the block
                    // lights. Both are read live by the RT driver every frame.
                    case "rt_lighting" -> cfg.setRtLighting(Integer.parseInt(val));
                    case "rtx_lights" -> cfg.setRtxLights(Integer.parseInt(val));
                    case "rtx_sky" -> cfg.setRtxSky(Integer.parseInt(val));
                    case "rtx_reflections" -> cfg.setRtxReflections(Integer.parseInt(val));
                    case "rt_path_trace" -> cfg.setRtPathTrace(Integer.parseInt(val));
                    default -> {
                        this.warnings.add("unknown profile key '" + key + "' ignored");
                        log("WARN unknown profile key '" + key + "'");
                    }
                }
                this.overridesActive = true;
            } catch (Throwable t) {
                this.warnings.add("profile key '" + key + "=" + val + "' failed: " + t);
            }
        }
        // Sun cone (penumbra half-angle) is a compile-time-ish native push; do it
        // once per scenario after all overrides so rt_samples is final. Only when
        // it actually moved: the native side rebuilds the RTPSO on every push and
        // that one-frame hitch would land inside a steady-state window.
        try {
            float deg = cfg.getRtSunAngle();
            int spp = cfg.getRtSamples();
            if (deg != this.lastConeDeg || spp != this.lastConeSpp) {
                Dx12Native.dx12RtSetSunCone(deg, spp);
                this.lastConeDeg = deg;
                this.lastConeSpp = spp;
            }
        } catch (Throwable t) {
            this.warnings.add("dx12RtSetSunCone failed: " + t);
        }
        // The G-buffer toggle no longer exists: it is automatic for rt_denoise=1,
        // so switching rt_denoise in a scenario is enough to exercise both paths.
        // (The old 'gbuffer' profile key is ignored by the switch above.)
    }

    private void applyPose(Minecraft client, Scenario s) {
        if (s.pose == null || s.pose.length < 3) {
            this.poseRequested = this.poseActive ? "inherited" : "unchanged";
            return;
        }
        this.poseX = s.pose[0];
        this.poseY = s.pose[1];
        this.poseZ = s.pose[2];
        this.poseYaw = s.pose.length > 3 ? (float) s.pose[3] : 0.0f;
        this.posePitch = s.pose.length > 4 ? (float) s.pose[4] : 0.0f;
        this.poseActive = true;
        this.poseRequested = String.format(Locale.ROOT, "%.2f,%.2f,%.2f", this.poseX,
            this.poseY, this.poseZ);
        if (client.player != null) {
            // A leftover vehicle (e.g. the water-mask boat summoned by an older
            // scenario) repositions the player every tick and silently invalidates
            // the requested pose: captures then show a drifting camera. Dismount
            // before the teleport so lockPose() actually owns the position.
            if (client.player.getVehicle() != null) {
                client.player.stopRiding();
            }
            String name = client.player.getName().getString();
            cmd(client, String.format(Locale.ROOT, "tp %s %.3f %.3f %.3f %.1f %.1f",
                name, this.poseX, this.poseY, this.poseZ, this.poseYaw, this.posePitch));
            client.player.setNoGravity(true);
            lockPose(client);
        }
    }

    private void applySun(Minecraft client, Scenario s) {
        if (s.time != null) {
            // Exact world time: the only way to hit a precise sky state, because
            // sunAngle is not linear in ticks (measured: 0.0096 deg/tick near
            // noon, ~0.016 deg/tick in the afternoon), so an angle->time inverse
            // from a short calibration is not accurate.
            this.timeRequested = s.time;
            cmd(client, "time set " + Math.floorMod(s.time, 24000));
            if (s.sun != null) {
                this.warnings.add("both time and sun requested; time wins");
            }
            this.sunRequested = Double.NaN;
            return;
        }
        this.timeRequested = null;
        if (s.sun == null) {
            this.sunRequested = Double.NaN;
            return;
        }
        this.sunRequested = s.sun;
        if (!this.sunCalibrated || this.sunSlope == 0.0) {
            this.warnings.add("sun requested but calibration is unavailable");
            return;
        }
        double ticksOff = wrapDelta(s.sun - this.calibA0) / this.sunSlope;
        int t = (int) Math.round(6000.0 + ticksOff);
        int wrapped = Math.floorMod(t, 24000);
        cmd(client, "time set " + wrapped);
        this.warnings.add("sun-by-angle is approximate (non-linear mapping);"
            + " prefer \"time\" for exact sky states");
    }

    private void lockPose(Minecraft client) {
        synchronized (this.poseLock) {
            if (!this.poseActive || client == null || client.player == null) {
                return;
            }
            lockPoseLocked(client);
        }
    }

    /** Caller holds {@link #poseLock}. */
    private void lockPoseLocked(Minecraft client) {
        if (client.player.getVehicle() != null) {
            client.player.stopRiding();
        }
        client.player.setPos(this.poseX, this.poseY, this.poseZ);
        client.player.setDeltaMovement(0.0, 0.0, 0.0);
        client.player.setYRot(this.poseYaw);
        client.player.setXRot(this.posePitch);
        client.player.setNoGravity(true);
        // Keep the previous-tick interpolation fields equal to the locked pose.
        // Without this the camera would render at lerp(oldTickPose, currentPose,
        // partialTick), so a per-frame step would be smeared over the 20 Hz tick
        // instead of landing exactly once per rendered frame.
        client.player.xo = this.poseX;
        client.player.yo = this.poseY;
        client.player.zo = this.poseZ;
        client.player.yRotO = this.poseYaw;
        client.player.xRotO = this.posePitch;
    }

    /**
     * Advance the locked camera by the scenario's per-frame deltas. Called
     * once per rendered frame from the END_MAIN hook: the pose is changed and
     * pushed into the player immediately (same lock as lockPose) so the next
     * frame's camera extraction sees exactly one more step. Settle and capture
     * phases never advance, so a row is stationary until warm-up begins and
     * stationary again from the first capture tick.
     */
    private void advanceMotionPerFrame() {
        int p = this.phase;
        boolean captureMoving = p == P_CAPTURE && this.index >= 0 && this.index < this.plan.size()
            && this.plan.get(this.index).motionDuringCapture;
        if (p != P_WARMUP && p != P_SAMPLE && p != P_FPS && !captureMoving) {
            return;
        }
        if (this.motionFaulted || !this.poseActive || this.index < 0
            || this.index >= this.plan.size()) {
            return;
        }
        try {
            Minecraft client = Minecraft.getInstance();
            if (client == null) {
                return;
            }
            synchronized (this.poseLock) {
                int now = this.phase;
                int idx = this.index;
                if (idx < 0 || idx >= this.plan.size()) {
                    return;
                }
                Scenario s = this.plan.get(idx);
                boolean nowCaptureMoving = now == P_CAPTURE && s.motionDuringCapture;
                if ((now != P_WARMUP && now != P_SAMPLE && now != P_FPS && !nowCaptureMoving)
                    || !this.poseActive || client.player == null) {
                    return;
                }
                if (!s.motion.active() || this.motionFaulted) {
                    return;
                }
                this.poseYaw = (float) wrapDelta(this.poseYaw + s.motion.yawDegPerFrame);
                this.posePitch = clampPitch(this.posePitch + s.motion.pitchDegPerFrame);
                this.poseX += s.motion.dxPerFrame;
                this.poseY += s.motion.dyPerFrame;
                this.poseZ += s.motion.dzPerFrame;
                lockPoseLocked(client);
                this.motionFramesApplied++;
            }
        } catch (Throwable t) {
            // Never let a motion failure take down the render loop; the row
            // records the fault and how many frames were actually advanced.
            this.motionFaulted = true;
            log("motion frame advance failed (motion stopped): " + t);
        }
    }

    private static float clampPitch(double pitch) {
        return (float) Math.max(-90.0, Math.min(90.0, pitch));
    }

    private void tickSettle(Minecraft client) {
        lockPose(client);
        Scenario s = this.plan.get(this.index);
        boolean stable = stableSettleFor(s);
        int since = this.frames - this.scenarioStartFrame;
        int checkFrames = stable ? settleCheckFramesFor(s) : 10;
        if (since >= 40 && this.frames >= this.nextCheckFrame) {
            this.nextCheckFrame = this.frames + checkFrames;
            if (stable) {
                // Every counter the bench can see must hold still against the
                // anchor snapshot (first check of the current candidate window).
                SceneCounters c = SceneCounters.read();
                this.lastCounters = c;
                if (this.settleAnchor == null
                    || !c.within(this.settleAnchor, settleEpsilonFor(s))) {
                    this.settleAnchor = c;
                    this.settleAnchorFrame = this.frames;
                    this.stableCount = 1;
                } else {
                    this.stableCount++;
                }
                boolean rtReady = !rtSceneExpected() || (c.built > 0 && c.tlas);
                if (this.stableCount >= settleChecksFor(s) && rtReady) {
                    finishSettle(since, true, "stable");
                    return;
                }
            } else {
                int built = parseBuilt();
                if (built > 0 && built == this.lastBuilt) {
                    this.stableCount++;
                } else {
                    this.stableCount = 0;
                    this.lastBuilt = built;
                }
                if (this.stableCount >= 3) {
                    finishSettle(since, false, "built=" + built);
                    return;
                }
            }
        }
        if (stable) {
            boolean timedOut = since > settleTimeoutFramesFor(s)
                || (System.nanoTime() - this.scenarioStartNanos)
                    > settleWallSecFor(s) * 1_000_000_000L;
            if (timedOut) {
                finishSettle(since, true, "timeout");
            } else if (phaseTimedOut()) {
                fail("settle phase timed out");
            }
        } else if (since > 600) {
            finishSettle(since, false, "timeout");
        } else if (phaseTimedOut()) {
            fail("settle phase timed out");
        }
    }

    /**
     * Leave the settle phase. Success logs the stability proof; a bounded
     * timeout warns and proceeds (the historic behaviour), because a partial
     * row with an explicit warning is more useful than losing the row.
     */
    private void finishSettle(int since, boolean stable, String detail) {
        Scenario s = this.plan.get(this.index);
        this.warmupStartFrame = this.frames;
        this.settleFrames = since;
        this.settleChecksDone = this.stableCount;
        this.settleElapsedMs = Math.round(
            (System.nanoTime() - this.scenarioStartNanos) / 1.0e6);
        this.settleEndCounters = SceneCounters.read();
        this.builtAtFinish = (int) Math.min(Integer.MAX_VALUE, this.settleEndCounters.built);
        this.phase = P_WARMUP;
        if (!stable) {
            if ("timeout".equals(detail)) {
                this.settleTimedOut = true;
                warn("settle timeout (TLAS never stopped growing)");
            } else {
                log("scenario[" + this.index + "] settled " + detail
                    + " after " + since + " frames");
            }
            return;
        }
        if ("timeout".equals(detail)) {
            this.settleTimedOut = true;
            warn(stableSettleTimeoutMessage(s, since));
        } else {
            this.settleStableReached = true;
            this.settleStableWindowFrames = this.frames - this.settleAnchorFrame;
            log("scenario[" + this.index + "] settled stable after " + since
                + " frames (checks=" + settleChecksFor(s) + " stableWindowFrames="
                + this.settleStableWindowFrames + " eps=" + settleEpsilonFor(s)
                + " built=" + this.builtAtFinish + "); movedSinceStart["
                + countersDeltaBrief(this.settleStartCounters, this.settleEndCounters)
                + "] lastWindow["
                + countersDeltaBrief(this.settleAnchor, this.lastCounters) + "]");
        }
    }

    private String stableSettleTimeoutMessage(Scenario s, int since) {
        SceneCounters last = this.lastCounters != null ? this.lastCounters
            : SceneCounters.read();
        long wallMs = Math.round((System.nanoTime() - this.scenarioStartNanos) / 1.0e6);
        return String.format(Locale.ROOT,
            "stable settle timeout after %d frames (%.1fs; limit %df/%ds): RT scene never"
                + " quiesced - lastWindow[%s] sinceStart[%s]; sampling starts on an"
                + " UNSTABLE scene state, so a parity capture is NOT proven",
            since, wallMs / 1000.0, settleTimeoutFramesFor(s), settleWallSecFor(s),
            countersDeltaBrief(this.settleAnchor, last),
            countersDeltaBrief(this.settleStartCounters, last));
    }

    private int warmupFor(Scenario s) {
        return s != null && s.warmup > 0 ? s.warmup : this.warmupFrames;
    }

    private int samplesFor(Scenario s) {
        return s != null && s.samples > 0 ? clamp(s.samples, 1, 8) : this.sampleCount;
    }

    /** Opt-in stable settle: per-row "settle"/"settleStable", else the gate default. */
    private boolean stableSettleFor(Scenario s) {
        if (s != null) {
            if (s.settleStable != null) {
                return s.settleStable;
            }
            if (s.settle != null && !s.settle.isBlank()) {
                return s.settle.trim().equalsIgnoreCase("stable");
            }
        }
        return "stable".equals(this.settleMode);
    }

    private int settleChecksFor(Scenario s) {
        return s != null && s.settleK > 0 ? clamp(s.settleK, 2, 60) : this.settleChecks;
    }

    private int settleCheckFramesFor(Scenario s) {
        return this.settleCheckFrames;
    }

    private int settleEpsilonFor(Scenario s) {
        return s != null && s.settleEpsilon >= 0 ? s.settleEpsilon : this.settleEpsilon;
    }

    private int settleTimeoutFramesFor(Scenario s) {
        return s != null && s.settleTimeoutFrames > 0
            ? clamp(s.settleTimeoutFrames, 40, 20_000) : this.settleTimeoutFrames;
    }

    private int settleWallSecFor(Scenario s) {
        int wall = s != null && s.settleWallSec > 0 ? s.settleWallSec : this.settleWallSec;
        // Strictly under the phase timeout: the stable timeout must be able to
        // warn + proceed before phaseTimedOut() turns the row into a FATAL.
        return Math.max(1, Math.min(wall, Math.max(1, this.maxPhaseSeconds - 1)));
    }

    /** Does this scenario expect an RT scene at all? (rt_shadows=0 has none.) */
    private static boolean rtSceneExpected() {
        try {
            return Dx12Config.getInstance().isRtShadowActive();
        } catch (Throwable t) {
            return true;
        }
    }

    private void tickWarmup(Minecraft client) {
        lockPose(client);
        Scenario s = this.plan.get(this.index);
        if (this.frames - this.warmupStartFrame >= warmupFor(s)) {
            this.sampleStartCounters = SceneCounters.read();
            if (stableSettleFor(s) && this.settleEndCounters != null
                && !this.sampleStartCounters.within(this.settleEndCounters,
                    settleEpsilonFor(s))) {
                warn("scene changed during warmup ("
                    + countersDeltaBrief(this.settleEndCounters, this.sampleStartCounters)
                    + "); the sample series does not start from the settled counters");
            }
            this.nextSampleFrame = this.frames;
            this.samplesTaken = 0;
            this.phase = P_SAMPLE;
        } else if (phaseTimedOut()) {
            fail("warmup phase timed out");
        }
    }

    private void tickSample(Minecraft client) {
        lockPose(client);
        Scenario s = this.plan.get(this.index);
        int want = samplesFor(s);
        if (this.samplesTaken < want && this.frames >= this.nextSampleFrame) {
            sampleOnce(this.samplesTaken);
            this.samplesTaken++;
            this.nextSampleFrame = this.frames + this.sampleStride;
        }
        if (this.samplesTaken >= want) {
            this.sampleEndCounters = SceneCounters.read();
            if (stableSettleFor(s) && this.sampleStartCounters != null
                && !this.sampleEndCounters.within(this.sampleStartCounters,
                    settleEpsilonFor(s))) {
                warn("scene changed during the sample series ("
                    + countersDeltaBrief(this.sampleStartCounters, this.sampleEndCounters)
                    + "); mask/image parity is NOT proven");
            }
            this.sunMeasured = readSunDeg();
            this.camPose = readCamPose();
            if (this.poseActive) {
                // A capture is only comparable if the camera is where the scenario
                // asked; a drifting vehicle/teleport race must be reported, not
                // silently saved as a "fixed pose" image.
                try {
                    String[] parts = this.camPose.split(",");
                    // readCamPose() returns the camera eye position: y = feet + 1.62.
                    // With translation motion active the rendered camera trails the
                    // just-advanced pose by a frame or two, so allow that many
                    // per-frame steps on top of the fixed 1.5-block tolerance.
                    double expectedX;
                    double expectedY;
                    double expectedZ;
                    double allowance;
                    synchronized (this.poseLock) {
                        expectedX = this.poseX;
                        expectedY = this.poseY;
                        expectedZ = this.poseZ;
                        allowance = 1.5
                            + 8.0 * this.plan.get(this.index).motion.translationPerFrame();
                    }
                    double dx = Double.parseDouble(parts[0].trim()) - expectedX;
                    double dy = Double.parseDouble(parts[1].trim()) - (expectedY + 1.62);
                    double dz = Double.parseDouble(parts[2].trim()) - expectedZ;
                    double drift = Math.sqrt(dx * dx + dy * dy + dz * dz);
                    if (drift > allowance) {
                        this.warnings.add(String.format(Locale.ROOT,
                            "pose drift: requested %.2f,%.2f,%.2f actual %s"
                                + " (%.2f blocks; allowance %.2f)",
                            expectedX, expectedY, expectedZ, this.camPose, drift, allowance));
                    }
                } catch (RuntimeException ignored) {
                    // camPose is diagnostic; never fail a row on its formatting.
                }
            }
            if (!Double.isNaN(this.sunRequested)) {
                double err = Math.abs(wrapDelta(this.sunMeasured - this.sunRequested));
                if (err > 0.15) {
                    this.warnings.add(String.format(Locale.ROOT,
                        "sun mismatch requested=%.3f measured=%.3f", this.sunRequested,
                        this.sunMeasured));
                }
            }
            if (this.parallel) {
                // Parallel slots skip the serial FPS phase. Give their presented swapchain the
                // same short settle window (texture/atlas uploads, RR/FG history) before the
                // present-dump capture; capturing on the very first post-warm-up frame produced
                // blurred/stale presented frames in two-client quality runs.
                this.captureStartFrame = this.frames + PARALLEL_CAPTURE_SETTLE_FRAMES;
                this.phase = P_CAPTURE;
            } else {
                this.fpsStartFrame = this.frames + 10;
                this.phase = P_FPS;
            }
        } else if (phaseTimedOut()) {
            fail("sample phase timed out");
        }
    }

    private void tickFps(Minecraft client) {
        lockPose(client);
        if (this.gpuTimingRequested && this.fpsFrame0 >= 0 && this.phase == P_FPS) {
            this.sampleGpuTiming();
        }
        if (this.frames < this.fpsStartFrame) {
            return;
        }
        if (this.fpsFrame0 < 0) {
            this.fpsFrame0 = this.frames;
            this.fpsStartNanos = System.nanoTime();
            this.beginFrameTimeWindow(client);
            return;
        }
        int measured = this.frames - this.fpsFrame0;
        if (measured >= this.benchFrames) {
            this.fpsSeconds = (System.nanoTime() - this.fpsStartNanos) / 1.0e9;
            this.fps = this.fpsSeconds > 0.0 ? measured / this.fpsSeconds : 0.0;
            this.fpsValid = true;
            this.finishFrameTimeWindow(client);
            this.captureStartFrame = -1;
            this.phase = P_CAPTURE;
            return;
        }
        if (System.nanoTime() - this.fpsStartNanos > 8_000_000_000L) {
            this.fpsValid = false;
            this.finishFrameTimeWindow(client);
            this.warn("fps window timed out after " + measured + " frames");
            this.captureStartFrame = -1;
            this.phase = P_CAPTURE;
        }
    }

    /**
     * Anchor the additive frame-time window on the latest rendered frame from
     * the END_MAIN hook. The hook has already run for {@code fpsFrame0}, so the
     * next rendered frame produces the first full hook-to-hook interval.
     */
    private void beginFrameTimeWindow(Minecraft client) {
        this.frameTimeRecorder.beginWindow();
        this.frameTimeSummary = FrameTimeSummary.EMPTY;
        this.focusAtStart = readWindowFocus(client);
        this.focusAtEnd = null;
        this.windowFocused = null;
        this.focusFramesFocused = 0;
        this.focusFramesUnfocused = 0;
        this.focusFramesUnknown = 0;
        this.gpuTiming.beginWindow();
        if (this.gpuTimingRequested) {
            // Discard captures that completed before the window opened (warm-up frames); the
            // header still tells us whether the native session actually has a timing ring.
            this.sampleGpuTiming();
            this.gpuTiming.clearSamples();
        }
    }

    /** One END_MAIN observation: timestamp every frame, count focus only in the window. */
    private void observeFpsFrame() {
        this.frameTimeRecorder.observe(System.nanoTime());
        if (this.fpsFrame0 < 0) {
            return;
        }
        Boolean focused = readWindowFocus(null);
        if (focused == null) {
            this.focusFramesUnknown++;
        } else if (focused) {
            this.focusFramesFocused++;
        } else {
            this.focusFramesUnfocused++;
        }
    }

    private void finishFrameTimeWindow(Minecraft client) {
        this.frameTimeSummary = this.frameTimeRecorder.finish();
        if (this.gpuTimingRequested) {
            // Final non-blocking drain so captures that completed during the last tick are counted.
            this.sampleGpuTiming();
        }
        this.gpuTiming.finishWindow();
        this.focusAtEnd = readWindowFocus(client);
        this.windowFocused = deriveWindowFocused(this.focusAtStart, this.focusAtEnd,
            this.focusFramesFocused, this.focusFramesUnfocused, this.focusFramesUnknown);
        if (this.frameTimeRecorder.droppedIntervals() > 0) {
            this.warn("frame-time ring overflowed; retained the latest "
                + this.frameTimeRecorder.count() + " intervals");
        }
    }

    /**
     * Minecraft 26.4 exposes {@code public boolean Minecraft.isWindowActive()},
     * verified with javap to delegate to {@code Window.isFocused()}. That is an
     * OS window-focus check, not an occlusion or foreground-Z guarantee.
     * Missing/failed checks are represented as null rather than a guess.
     */
    private static Boolean readWindowFocus(Minecraft client) {
        try {
            Minecraft mc = client != null ? client : Minecraft.getInstance();
            return mc == null ? null : mc.isWindowActive();
        } catch (Throwable t) {
            return null;
        }
    }

    private long lastWindowRaiseFrame = -1000L;
    private static boolean windowRaiseLogged;
    private static boolean windowRaiseWarned;

    /**
     * Ask SDL to show/raise our own window when an automated run starts unfocused.
     * Minecraft 26.4's Window stores its SDL_Window pointer in a private `handle` long;
     * SDL_RaiseWindow is the same call a user click on the taskbar results in. If the
     * desktop session still denies foreground, the run continues honestly with
     * windowFocused=false rather than claiming otherwise.
     */
    private void tryRaiseOwnWindow(Minecraft client) {
        this.lastWindowRaiseFrame = this.frames;
        try {
            Object window = client.getWindow();
            java.lang.reflect.Field handleField = window.getClass().getDeclaredField("handle");
            handleField.setAccessible(true);
            long handle = handleField.getLong(window);
            boolean shown = org.lwjgl.sdl.SDLVideo.SDL_ShowWindow(handle);
            boolean raised = org.lwjgl.sdl.SDLVideo.SDL_RaiseWindow(handle);
            if (!windowRaiseLogged) {
                windowRaiseLogged = true;
                log(String.format(Locale.ROOT,
                    "window raise requested handle=0x%x shown=%s raised=%s focusNow=%s",
                    handle, shown, raised, readWindowFocus(client)));
            }
        } catch (Throwable t) {
            if (!windowRaiseWarned) {
                windowRaiseWarned = true;
                warn("window raise unavailable: " + t);
            }
        }
    }

    /**
     * True only when every sampled focus check in the window is true. Any
     * unfocused or unknown sample makes the result false; no known sample at
     * all (including a check that is unavailable) yields null.
     */
    static Boolean deriveWindowFocused(Boolean atStart, Boolean atEnd,
            int focusedFrames, int unfocusedFrames, int unknownFrames) {
        int knownFocused = Math.max(0, focusedFrames);
        int knownUnfocused = Math.max(0, unfocusedFrames);
        int knownUnknown = Math.max(0, unknownFrames);
        if (Boolean.FALSE.equals(atStart) || Boolean.FALSE.equals(atEnd)
            || knownUnfocused > 0) {
            return Boolean.FALSE;
        }
        boolean anyKnown = Boolean.TRUE.equals(atStart) || Boolean.TRUE.equals(atEnd)
            || knownFocused > 0 || knownUnfocused > 0;
        if (!anyKnown) {
            return null;
        }
        return Boolean.TRUE.equals(atStart) && Boolean.TRUE.equals(atEnd)
            && knownUnknown == 0 ? Boolean.TRUE : Boolean.FALSE;
    }

    /** Config-level AMD FG request only; intentionally does not query native runtime state. */
    private static Boolean readAmdFgEnabled() {
        try {
            return Dx12Config.getInstance().isAmdFgEnabled();
        } catch (Throwable t) {
            return null;
        }
    }

    /** Explicit capture caveat so rendered-frame cadence is never read as presented FPS. */
    static String fgCaptureCaveat(Boolean fgEnabled) {
        String config = fgEnabled == null ? "Dx12Config.isAmdFgEnabled() unavailable"
            : "Dx12Config.isAmdFgEnabled()=" + fgEnabled + " (amd_fg=" + (fgEnabled ? "1" : "0")
                + " requested)";
        return config + ": END_MAIN frame times measure Java rendered-frame cadence only;"
            + " AMD FG generated/presented frames are not counted and native FG activation"
            + " is not queried.";
    }

    private void tickCapture(Minecraft client) {
        Scenario probeScenario = this.plan.get(this.index);
        if (probeScenario.uiProbe != null && !this.uiProbeOpened) {
            this.uiProbeOpened = true;
            this.captureStartFrame = this.frames;
            this.captureCounters = SceneCounters.read();
            openUiProbe(client, probeScenario.uiProbe);
            return;
        }
        if (probeScenario.uiProbe != null && !this.uiProbeShotStarted) {
            // Let the screen lay out, render and settle for a few frames before sampling the
            // presented swapchain (the normal in-world path can capture immediately).
            if (this.frames - this.captureStartFrame < 15) {
                return;
            }
            this.uiProbeShotStarted = true;
            this.captureStarted = true;
            startCapture(client);
            return;
        }
        if (this.parallel && !this.captureStarted && this.frames < this.captureStartFrame) {
            return;
        }
        if (!this.captureStarted) {
            this.captureStarted = true;
            this.captureStartFrame = this.frames;
            this.captureCounters = SceneCounters.read();
            Scenario s = this.plan.get(this.index);
            if (stableSettleFor(s) && this.sampleEndCounters != null
                && !this.captureCounters.within(this.sampleEndCounters,
                    settleEpsilonFor(s))) {
                warn("scene changed between sampling and capture ("
                    + countersDeltaBrief(this.sampleEndCounters, this.captureCounters)
                    + "); the captured PNG is not provably the sampled scene state");
            }
            startCapture(client);
            return;
        }
        if (this.captureDone) {
            if (probeScenario.uiProbe != null && !probeScenario.uiProbeKeep) {
                client.setScreenAndShow(null);
            }
            finishScenario(client);
            return;
        }
        if (this.frames - this.captureStartFrame > 120) {
            this.warn("capture callback did not arrive within 120 frames");
            releaseCaptureLock();
            this.captureDone = true;
            if (probeScenario.uiProbe != null && !probeScenario.uiProbeKeep) {
                client.setScreenAndShow(null);
            }
            finishScenario(client);
        }
    }

    /**
     * Optional UI regression probe: open a real Minecraft screen during the capture phase so the
     * normal presented-swapchain PNG path records it. -end scrolls the screen's OptionsList to its
     * bottom, which is how the Redstone Renderer entry appended to vanilla Video Settings is seen.
     */
    private void openUiProbe(Minecraft client, String probe) {
        try {
            Screen screen;
            if (probe.startsWith("vanilla-video")) {
                screen = new VideoSettingsScreen(null, client, client.options);
            } else {
                screen = new Dx12SettingsScreen(null, client.options);
            }
            client.setScreenAndShow(screen);
            if (probe.endsWith("-end")) {
                java.lang.reflect.Field listField = OptionsSubScreen.class.getDeclaredField("list");
                listField.setAccessible(true);
                OptionsList list = (OptionsList) listField.get(screen);
                list.setScrollAmount(1.0e9);
            }
            log("UI probe opened: " + probe + " screen=" + screen.getClass().getName());
        } catch (Throwable t) {
            this.warn("uiProbe " + probe + " failed: " + t);
            log("UI probe FAILED: " + probe + " " + t);
        }
    }

    private void sampleOnce(int sampleIndex) {
        try {
            Dx12RtShadowDriver driver = Dx12RtShadowDriver.getInstance();
            Dx12Config cfg = Dx12Config.getInstance();
            // Gate every stage on the config that is active for THIS scenario: the
            // driver keeps the last allocated texture around after a path is turned
            // off, and reading it would report the previous scenario's denoise
            // output as if it belonged to this one.
            boolean rtOn = cfg.isRtShadowActive();
            boolean handOn = rtOn && cfg.isRtHandDenoiseActive();
            boolean denOn = rtOn && cfg.isRtDenoiseActive();
            String id = this.plan.get(this.index).safeId;
            String suffix = String.format(Locale.ROOT, "-f%04d", sampleIndex);
            long vis = rtOn ? driver.benchVisibilityHandle() : 0L;
            String raw = vis != 0L
                ? Dx12Native.dx12RtMaskStats(vis, "bench", id + "-raw" + suffix) : null;
            long hand = handOn ? driver.benchHandDenoisedHandle() : 0L;
            String handS = hand != 0L
                ? Dx12Native.dx12RtMaskStats(hand, "bench", id + "-hand" + suffix) : null;
            long den = denOn ? driver.benchDenoisedHandle() : 0L;
            String denS = den != 0L
                ? Dx12Native.dx12RtMaskStats(den, "bench", id + "-resolved" + suffix) : null;
            appendSeries(this.rawSeries, this.frames, raw);
            appendSeries(this.handSeries, this.frames, handS);
            appendSeries(this.denSeries, this.frames, denS);
            String r = Dx12Native.dx12RtDenoiseRadianceStats();
            if (r != null && !r.isEmpty()) {
                this.radiance = r;
            }
            this.rt = Dx12Native.dx12RtStats();
            if (raw == null && handS == null && denS == null) {
                this.warn("no mask texture available for sampling (rt_shadows off?)");
            }
        } catch (Throwable t) {
            this.warn("sample " + sampleIndex + " failed: " + t);
        }
    }

    private void startCapture(Minecraft client) {
        if (!this.captureEnabled || Boolean.FALSE.equals(this.plan.get(this.index).capture)) {
            this.captureDone = true;
            this.captureOk = false;
            return;
        }
        if (this.parallel && !acquireCaptureLock()) {
            this.warn("capture lock timeout - another instance held it for too long");
            this.captureDone = true;
            return;
        }
        try {
            this.captureFile = this.outDir.resolve("matrix-" + this.tag + "-"
                + this.plan.get(this.index).safeId + ".png").toString();
            // Prefer the presented swapchain buffer: the vanilla screenshot path can read a
            // pre-HUD world target at a different frame stage, which showed up inverted in some
            // rows (2026-12-11). The present dump is exactly what the display showed.
            // A UI probe needs the vanilla screenshot path (main render target with the screen
            // layer); the presented swapchain dump in bench mode contains the world only.
            if (this.plan.get(this.index).uiProbe == null
                && capturePresentFrame(this.captureFile)) {
                releaseCaptureLock();
                this.captureOk = true;
                this.captureDone = true;
                return;
            }
            RenderTarget target = client.gameRenderer.mainRenderTarget();
            final String dest = this.captureFile;
            Screenshot.takeScreenshot(target, image -> {
                try {
                    image.writeToFile(Path.of(dest));
                    this.captureOk = true;
                } catch (Throwable t) {
                    this.warn("png write failed: " + t);
                } finally {
                    releaseCaptureLock();
                    this.captureDone = true;
                }
            });
        } catch (Throwable t) {
            this.warn("screenshot failed: " + t);
            releaseCaptureLock();
            this.captureDone = true;
        }
    }

    /** Dump the presented swapchain buffer to PNG (correct orientation); false = fall back. */
    private boolean capturePresentFrame(String pngPath) {
        try {
            long surface = Dx12Native.dx12GetActiveSurfaceHandle();
            if (surface == 0L) {
                return false;
            }
            String ppm = pngPath + ".present.ppm";
            java.nio.file.Files.deleteIfExists(Path.of(ppm));
            if (!Dx12Native.dx12DumpSurfaceToPpm(surface, ppm)) {
                return false;
            }
            // The dump lands at the top of the next frame; wait for it.
            final Path ppmPath = Path.of(ppm);
            final long deadline = System.nanoTime() + 1_500_000_000L;
            while (System.nanoTime() < deadline && !java.nio.file.Files.exists(ppmPath)) {
                try {
                    Thread.sleep(10L);
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
            if (!java.nio.file.Files.exists(ppmPath)) {
                return false;
            }
            return convertPpmToPng(ppmPath, Path.of(pngPath));
        } catch (Throwable t) {
            return false;
        }
    }

    /** Minimal binary PPM (P6) -> PNG converter for the present dumps. */
    private static boolean convertPpmToPng(Path ppmPath, Path pngPath) {
        try {
            byte[] data = java.nio.file.Files.readAllBytes(ppmPath);
            int pos = 0;
            while (pos < data.length && data[pos] != '\n') {
                pos++;
            }
            pos++;
            java.util.List<Integer> nums = new java.util.ArrayList<>();
            while (pos < data.length && nums.size() < 3) {
                while (pos < data.length && (data[pos] == ' ' || data[pos] == '\n'
                        || data[pos] == '\r' || data[pos] == '\t')) {
                    pos++;
                }
                if (pos < data.length && data[pos] == '#') {
                    while (pos < data.length && data[pos] != '\n') {
                        pos++;
                    }
                    continue;
                }
                int v = 0;
                boolean any = false;
                while (pos < data.length && data[pos] >= '0' && data[pos] <= '9') {
                    v = v * 10 + (data[pos] - '0');
                    pos++;
                    any = true;
                }
                if (!any) {
                    break;
                }
                nums.add(v);
            }
            if (nums.size() < 3) {
                return false;
            }
            final int w = nums.get(0);
            final int h = nums.get(1);
            if (pos < data.length && (data[pos] == ' ' || data[pos] == '\n'
                    || data[pos] == '\r')) {
                pos++;
            }
            if (w <= 0 || h <= 0 || data.length - pos < w * h * 3) {
                return false;
            }
            java.awt.image.BufferedImage img = new java.awt.image.BufferedImage(
                w, h, java.awt.image.BufferedImage.TYPE_INT_RGB);
            for (int y = 0; y < h; y++) {
                for (int x = 0; x < w; x++) {
                    int i = pos + (y * w + x) * 3;
                    int r = data[i] & 0xFF;
                    int g = data[i + 1] & 0xFF;
                    int b = data[i + 2] & 0xFF;
                    img.setRGB(x, y, (r << 16) | (g << 8) | b);
                }
            }
            javax.imageio.ImageIO.write(img, "png", pngPath.toFile());
            java.nio.file.Files.deleteIfExists(ppmPath);
            return true;
        } catch (Throwable t) {
            return false;
        }
    }

    // ------------------------------------------------------------------
    // Parallel capture lock (cross-process, one capture at a time)
    // ------------------------------------------------------------------

    private boolean acquireCaptureLock() {
        Path lock = this.outDir.resolve(".capture.lock");
        long deadline = System.nanoTime() + 30_000_000_000L;
        while (System.nanoTime() < deadline) {
            try {
                Files.writeString(lock, "inst=" + this.instance + " pid="
                    + ProcessHandle.current().pid() + " at=" + Instant.now(),
                    StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE);
                this.captureLockHeld = true;
                return true;
            } catch (java.nio.file.FileAlreadyExistsException e) {
                try {
                    // A crashed instance must not wedge the others.
                    if (Files.getLastModifiedTime(lock).toMillis()
                        < System.currentTimeMillis() - 90_000L) {
                        Files.deleteIfExists(lock);
                        continue;
                    }
                } catch (Throwable ignored) {
                    // Another instance may have released it; retry.
                }
                try {
                    Thread.sleep(50L);
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                    return false;
                }
            } catch (Throwable t) {
                this.warn("capture lock failed: " + t);
                return false;
            }
        }
        return false;
    }

    private void releaseCaptureLock() {
        if (!this.captureLockHeld) {
            return;
        }
        this.captureLockHeld = false;
        try {
            Files.deleteIfExists(this.outDir.resolve(".capture.lock"));
        } catch (Throwable ignored) {
            // Best effort; the stale-lock timeout covers a failure here.
        }
    }

    // ------------------------------------------------------------------
    // Row emission
    // ------------------------------------------------------------------

    private void finishScenario(Minecraft client) {
        Scenario s = this.plan.get(this.index);
        double wall = (System.nanoTime() - this.scenarioStartNanos) / 1.0e9;
        float finalYaw;
        float finalPitch;
        LinkedHashMap<String, Object> motionRow;
        synchronized (this.poseLock) {
            finalYaw = this.poseYaw;
            finalPitch = this.posePitch;
            motionRow = motionJson(s);
        }
        if (this.motionFaulted) {
            this.warnings.add("camera motion aborted after an exception; framesApplied="
                + this.motionFramesApplied);
        }
        LinkedHashMap<String, Object> row = new LinkedHashMap<>();
        row.put("schema", SCHEMA);
        row.put("mode", this.parallel ? "parallel" : "matrix");
        row.put("runTag", this.runTag);
        row.put("instance", this.instance);
        row.put("index", this.index);
        row.put("id", s.id);
        row.put("timestamp", Instant.now().toString());
        row.put("wallSec", round6(wall));
        row.put("frames", this.frames - this.scenarioStartFrame);
        if (this.parallel) {
            row.put("fps", null);
            row.put("fpsValid", Boolean.FALSE);
            row.put("seconds", null);
        } else {
            row.put("fps", this.fpsValid ? round6(this.fps) : null);
            row.put("fpsValid", this.fpsValid);
            row.put("seconds", this.fpsValid ? round6(this.fpsSeconds) : null);
        }
        row.put("fpsRendered", this.frameTimeSummary.isEmpty() ? null
            : round6(this.frameTimeSummary.meanFps()));
        row.put("frameTimesMs", frameTimesJson());
        row.put("windowFocused", this.windowFocused);
        row.put("windowFocus", windowFocusJson());
        Boolean fgEnabled = readAmdFgEnabled();
        row.put("fgEnabled", fgEnabled);
        row.put("fgCaptureCaveat", fgCaptureCaveat(fgEnabled));
        row.putAll(gpuTimingRow(this.gpuTiming));
        row.put("poseRequested", this.poseRequested);
        row.put("camPose", this.camPose);
        // Automated scenes must never kill or nearly-kill the player (observed:
        // teleports into water/void with a leftover boat, falling to death). A row
        // that captured with a hurt/dead player is not a valid visual sample.
        if (client.player != null) {
            float health = client.player.getHealth();
            boolean dead = client.player.isDeadOrDying();
            row.put("playerHealth", round6(health));
            row.put("playerAlive", !dead);
            if (dead || health < 20.0f) {
                this.warnings.add(String.format(Locale.ROOT,
                    "player unsafe: health=%.1f dead=%s (scene setup must provide a safe platform)",
                    health, dead));
            }
        }
        row.put("yaw", round6(finalYaw));
        row.put("pitch", round6(finalPitch));
        row.put("motion", motionRow);
        row.put("uiProbe", s.uiProbe);
        row.put("sunRequested", Double.isNaN(this.sunRequested) ? null
            : round6(this.sunRequested));
        row.put("worldTime", this.timeRequested);
        row.put("sunDeg", Double.isNaN(this.sunMeasured) ? null : round6(this.sunMeasured));
        row.put("warmupFrames", warmupFor(s));
        row.put("sampleCount", samplesFor(s));
        row.put("sampleStride", this.sampleStride);
        row.put("settle", settleJson(s));
        row.put("scene", sceneJson());
        row.put("maskRaw", this.rawSeries.toString());
        row.put("maskHand", this.handSeries.toString());
        row.put("maskResolved", this.denSeries.toString());
        row.put("radiance", this.radiance);
        row.put("rt", this.rt);
        row.put("built", this.builtAtFinish);
        row.put("effectiveConfig", effectiveConfig());
        LinkedHashMap<String, Object> build = new LinkedHashMap<>();
        build.put("dllSha256", this.dllSha);
        build.put("jarName", this.jarName);
        build.put("jarSha256", this.jarSha);
        build.put("adapter", this.adapterName);
        build.put("java", System.getProperty("java.version", "?"));
        row.put("build", build);
        LinkedHashMap<String, Object> capture = new LinkedHashMap<>();
        capture.put("png", this.captureFile);
        capture.put("ok", this.captureOk);
        row.put("capture", capture);
        row.put("warnings", new ArrayList<>(this.warnings));

        String line = json(row);
        try {
            Files.createDirectories(this.outDir);
            Files.writeString(jsonlPath(), line + "\n", StandardCharsets.UTF_8,
                StandardOpenOption.CREATE, StandardOpenOption.APPEND);
            this.rowCount++;
        } catch (Throwable t) {
            log("FATAL jsonl write failed: " + t);
        }
        log(String.format(Locale.ROOT,
            "scenario '%s' done wall=%.2fs fps=%s cam=%s sun=%s raw=%s hand=%s resolved=%s",
            s.id, wall,
            this.parallel ? "n/a(parallel)" : (this.fpsValid
                ? String.format(Locale.ROOT, "%.1f", this.fps) : "invalid"),
            this.camPose, Double.isNaN(this.sunMeasured) ? "n/a"
                : String.format(Locale.ROOT, "%.3f", this.sunMeasured),
            briefSeries(this.rawSeries), briefSeries(this.handSeries),
            briefSeries(this.denSeries)));
        if (!this.frameTimeSummary.isEmpty()) {
            log(String.format(Locale.ROOT,
                "scenario '%s' frameTimesMs p50=%.3f p95=%.3f p99=%.3f max=%.3f"
                    + " count=%d fpsRendered=%.3f windowFocused=%s fgEnabled=%s",
                s.id, this.frameTimeSummary.p50Ms(), this.frameTimeSummary.p95Ms(),
                this.frameTimeSummary.p99Ms(), this.frameTimeSummary.maxMs(),
                this.frameTimeSummary.count(), this.frameTimeSummary.meanFps(),
                this.windowFocused, fgEnabled));
        }
        if (this.gpuTimingRequested) {
            log("scenario '" + s.id + "' " + this.gpuTiming.summaryLine());
        }
        if (stableSettleFor(s)) {
            log(String.format(Locale.ROOT,
                "scenario '%s' settle mode=stable settled=%s timedOut=%s frames=%d"
                    + " checks=%d sampleDelta[%s] captureDelta[%s]",
                s.id, this.settleStableReached, this.settleTimedOut, this.settleFrames,
                this.settleChecksDone,
                countersDeltaBrief(this.sampleStartCounters, this.sampleEndCounters),
                countersDeltaBrief(this.sampleEndCounters, this.captureCounters)));
        }
        if (s.motion.active()) {
            log(String.format(Locale.ROOT,
                "scenario '%s' motion applied frames=%d yawStart=%.3f yawEnd=%.3f"
                    + " pitchStart=%.3f pitchEnd=%.3f faulted=%s",
                s.id, this.motionFramesApplied, this.motionStartYaw, finalYaw,
                this.motionStartPitch, finalPitch, this.motionFaulted));
        }
        if (!this.warnings.isEmpty()) {
            log("scenario '" + s.id + "' warnings: " + this.warnings);
        }
        this.phase = P_NEXT;
    }

    private void finishAll(Minecraft client) {
        try {
            restoreConfig();
            if (this.origSaved && client.player != null) {
                cmd(client, String.format(Locale.ROOT, "tp %s %.3f %.3f %.3f %.1f %.1f",
                    client.player.getName().getString(), this.origX, this.origY, this.origZ,
                    this.origYaw, this.origPitch));
                client.player.setNoGravity(this.origNoGravity);
                this.poseActive = false;
            }
            cmd(client, "save-all");
            patchConfigFile("bench_matrix", "0");
            LinkedHashMap<String, Object> done = new LinkedHashMap<>();
            done.put("schema", SCHEMA);
            done.put("mode", this.parallel ? "parallel" : "matrix");
            done.put("runTag", this.runTag);
            done.put("instance", this.instance);
            done.put("rows", this.rowCount);
            done.put("scenarios", this.plan.size());
            done.put("jsonl", jsonlPath().toString());
            done.put("ok", this.rowCount == this.plan.size());
            done.put("timestamp", Instant.now().toString());
            Files.createDirectories(this.outDir);
            Files.writeString(donePath(), json(done) + "\n", StandardCharsets.UTF_8);
            log("DONE rows=" + this.rowCount + "/" + this.plan.size() + " jsonl="
                + jsonlPath());
        } catch (Throwable t) {
            log("finishAll failed: " + t);
        }
        this.done = true;
    }

    private void fail(String why) {
        log("FATAL " + why);
        try {
            Files.createDirectories(this.outDir);
            LinkedHashMap<String, Object> done = new LinkedHashMap<>();
            done.put("schema", SCHEMA);
            done.put("mode", this.parallel ? "parallel" : "matrix");
            done.put("runTag", this.runTag);
            done.put("instance", this.instance);
            done.put("rows", this.rowCount);
            done.put("scenarios", this.plan.size());
            done.put("jsonl", jsonlPath().toString());
            done.put("ok", Boolean.FALSE);
            done.put("error", why);
            done.put("timestamp", Instant.now().toString());
            Files.writeString(donePath(), json(done) + "\n", StandardCharsets.UTF_8);
        } catch (Throwable ignored) {
            // Nothing left to report to.
        }
        this.done = true;
    }

    // ------------------------------------------------------------------
    // Config snapshot / restore / provenance
    // ------------------------------------------------------------------

    private void snapshotConfig() throws java.io.IOException {
        Path p = configPath();
        LinkedHashMap<String, String> map = new LinkedHashMap<>();
        if (p != null && Files.isRegularFile(p)) {
            for (String line : Files.readAllLines(p)) {
                String t = line.trim();
                if (t.isEmpty() || t.startsWith("#")) {
                    continue;
                }
                int eq = t.indexOf('=');
                if (eq <= 0) {
                    eq = t.indexOf(':');
                }
                if (eq <= 0) {
                    continue;
                }
                map.put(t.substring(0, eq).trim(), t.substring(eq + 1).trim());
            }
        }
        this.configSnapshot = map;
    }

    /**
     * The config that was actually applied, read back from the properties file
     * after the setters ran - not the requested profile name. This is what a
     * later reader needs to answer "what was running when this number was
     * produced", after profile drift invalidated an earlier comparison.
     */
    private LinkedHashMap<String, Object> effectiveConfig() {
        LinkedHashMap<String, Object> out = new LinkedHashMap<>();
        try {
            Path p = configPath();
            if (p == null || !Files.isRegularFile(p)) {
                out.put("_error", "config file unreadable");
                return out;
            }
            for (String line : Files.readAllLines(p)) {
                String t = line.trim();
                if (t.isEmpty() || t.startsWith("#")) {
                    continue;
                }
                int eq = t.indexOf('=');
                if (eq <= 0) {
                    continue;
                }
                String k = t.substring(0, eq).trim();
                if (k.startsWith("bench_")) {
                    continue;   // harness knobs, not renderer state
                }
                out.put(k, t.substring(eq + 1).trim());
            }
        } catch (Throwable t) {
            out.put("_error", String.valueOf(t));
        }
        return out;
    }

    private void restoreConfig() {
        if (!this.overridesActive) {
            return;
        }
        log("restoring config snapshot (" + this.configSnapshot.size() + " keys)");
        for (Map.Entry<String, String> e : this.configSnapshot.entrySet()) {
            try {
                applyConfigRaw(e.getKey(), e.getValue());
            } catch (Throwable t) {
                log("restore key '" + e.getKey() + "' failed: " + t);
            }
        }
    }

    private void applyConfigRaw(String key, String val) {
        Dx12Config cfg = Dx12Config.getInstance();
        switch (key) {
            case "render_scale" -> cfg.setRenderScale(Integer.parseInt(val));
            case "hud_native" -> cfg.setHudNative(Integer.parseInt(val));
            case "rt_shadows" -> cfg.setRtShadows(Integer.parseInt(val));
            case "rt_samples" -> cfg.setRtSamples(Integer.parseInt(val));
            case "rt_sun_angle" -> cfg.setRtSunAngle(Float.parseFloat(val));
            case "rt_denoise" -> cfg.setRtDenoise(Integer.parseInt(val));
            case "rt_hand_denoise" -> cfg.setRtHandDenoise(Integer.parseInt(val));
            case "rt_shadow_strength" -> cfg.setRtShadowStrength(Integer.parseInt(val));
            case "gbuffer" -> {
                // Removed switch (tolerated in old config snapshots): ignored.
            }
            case "amd_fg" -> cfg.setAmdFg(Integer.parseInt(val));
            case "rt_nrc" -> cfg.setRtNrc(Integer.parseInt(val));
            case "rt_lighting" -> cfg.setRtLighting(Integer.parseInt(val));
            case "rtx_lights" -> cfg.setRtxLights(Integer.parseInt(val));
            case "rtx_sky" -> cfg.setRtxSky(Integer.parseInt(val));
            case "rtx_reflections" -> cfg.setRtxReflections(Integer.parseInt(val));
            case "rt_path_trace" -> cfg.setRtPathTrace(Integer.parseInt(val));
            default -> {
                // Unknown keys are left exactly as they are: we never changed them.
            }
        }
        try {
            Dx12Native.dx12RtSetSunCone(cfg.getRtSunAngle(), cfg.getRtSamples());
            this.lastConeDeg = cfg.getRtSunAngle();
            this.lastConeSpp = cfg.getRtSamples();
        } catch (Throwable ignored) {
            // Restoring the cone is best effort.
        }
    }

    private void hashBuild(Minecraft client) {
        try {
            Path gameDir = client.gameDirectory.toPath();
            this.dllSha = sha256(gameDir.resolve("dx12mod").resolve("dx12_mc.dll"));
            Path newest = null;
            long best = -1L;
            try (DirectoryStream<Path> ds = Files.newDirectoryStream(gameDir.resolve("mods"),
                "redstonerender*.jar")) {
                for (Path p : ds) {
                    long m = Files.getLastModifiedTime(p).toMillis();
                    if (m > best) {
                        best = m;
                        newest = p;
                    }
                }
            }
            if (newest != null) {
                this.jarName = newest.getFileName().toString();
                // Content id, not a file hash: the deploy script re-zips the jar
                // on every launch, so the same build produces a different file
                // hash every time and would falsely invalidate every baseline.
                this.jarSha = jarContentId(newest);
            }
        } catch (Throwable t) {
            log("build hash failed (ignored): " + t);
        }
    }

    /** Stable across re-zipping: SHA-256 over sorted name:crc:size of every entry. */
    private static String jarContentId(Path jar) {
        try (java.util.zip.ZipFile zf = new java.util.zip.ZipFile(jar.toFile())) {
            java.util.List<String> ids = new java.util.ArrayList<>();
            java.util.Enumeration<? extends java.util.zip.ZipEntry> en = zf.entries();
            while (en.hasMoreElements()) {
                java.util.zip.ZipEntry e = en.nextElement();
                ids.add(e.getName() + ":" + Long.toHexString(e.getCrc()) + ":" + e.getSize());
            }
            java.util.Collections.sort(ids);
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            for (String s : ids) {
                md.update((s + "\n").getBytes(StandardCharsets.UTF_8));
            }
            StringBuilder sb = new StringBuilder(64);
            for (byte b : md.digest()) {
                sb.append(String.format(Locale.ROOT, "%02x", b));
            }
            return sb.toString();
        } catch (Throwable t) {
            return "error:" + t.getClass().getSimpleName();
        }
    }

    private static String sha256(Path p) {
        try {
            if (!Files.isRegularFile(p)) {
                return "missing";
            }
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            try (var in = Files.newInputStream(p)) {
                byte[] buf = new byte[1 << 16];
                int n;
                while ((n = in.read(buf)) > 0) {
                    md.update(buf, 0, n);
                }
            }
            StringBuilder sb = new StringBuilder(64);
            for (byte b : md.digest()) {
                sb.append(String.format(Locale.ROOT, "%02x", b));
            }
            return sb.toString();
        } catch (Throwable t) {
            return "error:" + t.getClass().getSimpleName();
        }
    }

    // ------------------------------------------------------------------
    // Small helpers
    // ------------------------------------------------------------------

    private boolean phaseTimedOut() {
        return System.nanoTime() - this.phaseStartNanos > this.maxPhaseSeconds * 1_000_000_000L;
    }

    private void cmd(Minecraft client, String command) {
        try {
            MinecraftServer server = client.getSingleplayerServer();
            if (server == null) {
                this.warnings.add("command without server: " + command);
                return;
            }
            // The bench runs on the render thread; execute server commands on the integrated
            // server thread and wait for completion so row setup (fill/tp/time) is visible to the
            // very next frames. Direct cross-thread calls returned success but left world edits
            // invisible to the client in the flat-colour lab (capture stayed above the ocean).
            final java.util.concurrent.CountDownLatch done =
                new java.util.concurrent.CountDownLatch(1);
            final java.util.concurrent.atomic.AtomicReference<Throwable> failure =
                new java.util.concurrent.atomic.AtomicReference<>();
            server.execute(() -> {
                try {
                    server.getCommands().performPrefixedCommand(
                        server.createCommandSourceStack()
                            .withPermission(PermissionSet.ALL_PERMISSIONS)
                            .withSuppressedOutput(),
                        command);
                } catch (Throwable t) {
                    failure.set(t);
                } finally {
                    done.countDown();
                }
            });
            if (!done.await(10, java.util.concurrent.TimeUnit.SECONDS)) {
                this.warnings.add("command timed out on server thread: " + command);
            } else if (failure.get() != null) {
                this.warnings.add("command threw '" + command + "': " + failure.get());
            }
        } catch (Throwable t) {
            this.warnings.add("command failed '" + command + "': " + t);
        }
    }

    private static int parseBuilt() {
        try {
            Matcher m = Pattern.compile("built=(\\d+)").matcher(Dx12Native.dx12RtStats());
            return m.find() ? Integer.parseInt(m.group(1)) : 0;
        } catch (Throwable t) {
            return 0;
        }
    }

    /** Sky sun angle in degrees, same source the renderer uses. */
    private static double readSunDeg() {
        try {
            Minecraft mc = Minecraft.getInstance();
            GameRenderState rs = (mc == null || mc.gameRenderer == null)
                ? null : mc.gameRenderer.gameRenderState();
            LevelRenderState level = rs == null ? null : rs.levelRenderState;
            SkyRenderState sky = level == null ? null : level.skyRenderState;
            return sky == null ? Double.NaN : Math.toDegrees(sky.sunAngle);
        } catch (Throwable t) {
            return Double.NaN;
        }
    }

    private static String readCamPose() {
        try {
            Minecraft mc = Minecraft.getInstance();
            GameRenderState rs = (mc == null || mc.gameRenderer == null)
                ? null : mc.gameRenderer.gameRenderState();
            LevelRenderState level = rs == null ? null : rs.levelRenderState;
            CameraRenderState cam = level == null ? null : level.cameraRenderState;
            if (cam == null || cam.pos == null) {
                return "n/a";
            }
            return String.format(Locale.ROOT, "%.2f,%.2f,%.2f", cam.pos.x, cam.pos.y, cam.pos.z);
        } catch (Throwable t) {
            return "n/a";
        }
    }

    private static void appendSeries(StringBuilder sb, int frame, String summary) {
        if (summary == null) {
            return;
        }
        Matcher m = Pattern.compile("mean=([-+0-9.eE]+)").matcher(summary);
        if (m.find()) {
            if (sb.length() > 0) {
                sb.append(' ');
            }
            sb.append(frame).append('=').append(m.group(1));
        }
    }

    private static String briefSeries(StringBuilder sb) {
        return sb.length() == 0 ? "(none)" : sb.toString();
    }

    /** Compact human-readable movement between two counter snapshots. */
    private static String countersDeltaBrief(SceneCounters from, SceneCounters to) {
        if (from == null || to == null) {
            return "counters unavailable";
        }
        return "dSections=" + (to.sections - from.sections)
            + " dBuilt=" + (to.built - from.built)
            + " dTris=" + (to.tris - from.tris)
            + " tlasChanged=" + (to.tlas != from.tlas)
            + " dUploads(try=" + (to.uploadTry - from.uploadTry)
            + " ok=" + (to.uploadOk - from.uploadOk)
            + " reject=" + (to.uploadRejected - from.uploadRejected)
            + " bytes=" + (to.uploadBytes - from.uploadBytes) + ")"
            + " dRemoved=" + (to.removed - from.removed);
    }

    /** The settle phase as recorded on the row: mode, bounds, and the counters. */
    private LinkedHashMap<String, Object> settleJson(Scenario s) {
        LinkedHashMap<String, Object> o = new LinkedHashMap<>();
        boolean stable = stableSettleFor(s);
        o.put("mode", stable ? "stable" : "built");
        o.put("k", stable ? settleChecksFor(s) : 3);
        o.put("checkFrames", stable ? settleCheckFramesFor(s) : 10);
        o.put("epsilon", stable ? settleEpsilonFor(s) : 0);
        o.put("timeoutFrames", stable ? settleTimeoutFramesFor(s) : 600);
        // Legacy mode has a frame fallback only; 0 = no wall-clock bound.
        o.put("wallSec", stable ? settleWallSecFor(s) : 0);
        o.put("frames", this.settleFrames);
        o.put("elapsedMs", this.settleElapsedMs);
        o.put("checks", this.settleChecksDone);
        o.put("settled", stable ? this.settleStableReached : this.stableCount >= 3);
        o.put("timedOut", this.settleTimedOut);
        o.put("stableWindowFrames", this.settleStableWindowFrames);
        o.put("start", this.settleStartCounters == null ? null
            : this.settleStartCounters.json());
        o.put("end", this.settleEndCounters == null ? null
            : this.settleEndCounters.json());
        o.put("delta", this.settleStartCounters == null || this.settleEndCounters == null
            ? null : this.settleEndCounters.deltaJson(this.settleStartCounters));
        // The stability proof: the anchor snapshot and the last check of the
        // window must agree within epsilon for "settled" to be true.
        o.put("anchor", this.settleAnchor == null ? null : this.settleAnchor.json());
        o.put("lastCheck", this.lastCounters == null ? null : this.lastCounters.json());
        o.put("windowDelta", this.settleAnchor == null || this.lastCounters == null
            ? null : this.lastCounters.deltaJson(this.settleAnchor));
        return o;
    }

    /**
     * The applied motion parameters plus how far the camera actually went.
     * Zero motion is recorded too, so every row has the same shape.
     * Caller holds {@link #poseLock}.
     */
    private LinkedHashMap<String, Object> motionJson(Scenario s) {
        MotionSpec m = s.motion;
        LinkedHashMap<String, Object> o = new LinkedHashMap<>();
        o.put("yawDegPerFrame", m.yawDegPerFrame);
        o.put("pitchDegPerFrame", m.pitchDegPerFrame);
        o.put("dxPerFrame", m.dxPerFrame);
        o.put("dyPerFrame", m.dyPerFrame);
        o.put("dzPerFrame", m.dzPerFrame);
        o.put("active", m.active() && this.motionFramesApplied > 0L
            && !this.motionFaulted);
        o.put("framesApplied", this.motionFramesApplied);
        o.put("startYawDeg", round6(this.motionStartYaw));
        o.put("startPitchDeg", round6(this.motionStartPitch));
        o.put("endYawDeg", round6(this.poseYaw));
        o.put("endPitchDeg", round6(this.posePitch));
        o.put("yawAppliedDeg", round6(wrapDelta(this.poseYaw - this.motionStartYaw)));
        o.put("pitchAppliedDeg", round6(this.posePitch - this.motionStartPitch));
        return o;
    }

    private LinkedHashMap<String, Object> frameTimesJson() {
        if (this.frameTimeSummary.isEmpty()) {
            return null;
        }
        LinkedHashMap<String, Object> o = new LinkedHashMap<>();
        o.put("p50", round6(this.frameTimeSummary.p50Ms()));
        o.put("p95", round6(this.frameTimeSummary.p95Ms()));
        o.put("p99", round6(this.frameTimeSummary.p99Ms()));
        o.put("max", round6(this.frameTimeSummary.maxMs()));
        o.put("count", this.frameTimeSummary.count());
        return o;
    }

    private LinkedHashMap<String, Object> windowFocusJson() {
        if (this.windowFocused == null && this.focusAtStart == null && this.focusAtEnd == null
            && this.focusFramesFocused == 0 && this.focusFramesUnfocused == 0
            && this.focusFramesUnknown == 0) {
            return null;
        }
        LinkedHashMap<String, Object> o = new LinkedHashMap<>();
        o.put("method", "Minecraft.isWindowActive() (Window.isFocused())");
        o.put("atStart", this.focusAtStart);
        o.put("atEnd", this.focusAtEnd);
        o.put("allFrames", this.windowFocused);
        o.put("focusedFrames", this.focusFramesFocused);
        o.put("unfocusedFrames", this.focusFramesUnfocused);
        o.put("unknownFrames", this.focusFramesUnknown);
        return o;
    }

    /** Counter snapshots at the sampling/capture boundaries (parity evidence). */
    private LinkedHashMap<String, Object> sceneJson() {
        LinkedHashMap<String, Object> o = new LinkedHashMap<>();
        o.put("atFirstSample", this.sampleStartCounters == null ? null
            : this.sampleStartCounters.json());
        o.put("atLastSample", this.sampleEndCounters == null ? null
            : this.sampleEndCounters.json());
        o.put("atCapture", this.captureCounters == null ? null
            : this.captureCounters.json());
        o.put("sampleDelta", this.sampleStartCounters == null || this.sampleEndCounters == null
            ? null : this.sampleEndCounters.deltaJson(this.sampleStartCounters));
        o.put("captureDelta", this.sampleEndCounters == null || this.captureCounters == null
            ? null : this.captureCounters.deltaJson(this.sampleEndCounters));
        return o;
    }

    private Path configPath() {
        try {
            return Dx12Config.getInstance().configPathForDiagnostics();
        } catch (Throwable t) {
            return null;
        }
    }

    private Path jsonlPath() {
        return this.outDir.resolve("matrix-" + this.tag + ".jsonl");
    }

    private Path donePath() {
        return this.outDir.resolve("matrix-" + this.tag + ".done");
    }

    /** Direct text edit for keys Dx12Config does not own (bench_matrix itself). */
    private void patchConfigFile(String key, String value) {
        try {
            Path p = configPath();
            if (p == null || !Files.isRegularFile(p)) {
                return;
            }
            List<String> lines = new ArrayList<>(Files.readAllLines(p));
            boolean found = false;
            for (int i = 0; i < lines.size(); i++) {
                String t = lines.get(i).trim();
                if (t.startsWith(key + "=") || t.startsWith(key + ":")) {
                    lines.set(i, key + "=" + value);
                    found = true;
                }
            }
            if (!found) {
                lines.add(key + "=" + value);
            }
            Files.write(p, lines, StandardCharsets.UTF_8);
        } catch (Throwable ignored) {
            // The wrapper clears the flag too.
        }
    }

    private void log(String s) {
        System.err.println(TAG + " " + s);
        System.err.flush();
    }

    private void warn(String s) {
        this.warnings.add(s);
        log("WARN " + s);
    }

    private static double wrapDelta(double deg) {
        double r = deg % 360.0;
        if (r > 180.0) {
            r -= 360.0;
        }
        if (r < -180.0) {
            r += 360.0;
        }
        return r;
    }

    private static double round6(double v) {
        return Math.round(v * 1.0e6) / 1.0e6;
    }

    // ---- opt-in GPU pass timing (X-033 / INF-01) -------------------------

    /** Strict environment gate: only the exact value {@code "1"} requests GPU pass timing. */
    static boolean gpuTimingRequestedValue(String value) {
        return "1".equals(value);
    }

    /** Honest caveat carried in every row's {@code gpuTiming} block. */
    static String gpuTimingCaveat() {
        return "Native async timestamp ring (DX12_GPU_TIMING=1). gpuFrameMs is the first"
            + " instrumented timestamp to the frame-end timestamp recorded before ResolveQueryData"
            + " on the same app-queue command list (one submission), converted with the direct"
            + " queue timestamp frequency. Each pass is the GPU time between that pass's"
            + " begin/end EndQuery timestamps on that list. AMD Frame Generation generated and"
            + " presented frames execute off the app queue and are absent. A capture is reaped"
            + " only after its submission fence completes; a capture that found no free ring slot"
            + " or ran out of queries is dropped whole, never waited for. Passes not recorded on"
            + " a capture are absent, not zero.";
    }

    /** Non-blocking native poll, called only while the window is open and timing was requested. */
    private void sampleGpuTiming() {
        if (!this.gpuTimingRequested) {
            return;
        }
        try {
            this.gpuTiming.accept(Dx12Native.dx12GpuTimingPoll());
        } catch (Throwable t) {
            if (!this.gpuTimingPollWarned) {
                this.gpuTimingPollWarned = true;
                this.warn("gpu timing poll unavailable: " + t);
            }
        }
    }

    /**
     * Additive GPU timing row fields. Default-off rows carry only the honest disabled marker
     * ({@code gpuTimingEnabled=false}, null summaries, a meta block saying why).
     */
    static LinkedHashMap<String, Object> gpuTimingRow(GpuTimingAccumulator acc) {
        LinkedHashMap<String, Object> out = new LinkedHashMap<>();
        boolean enabled = acc.isEnabled();
        out.put("gpuTimingEnabled", enabled);
        out.put("gpuPassMs", enabled ? acc.passesJson() : null);
        out.put("gpuFrameMs", enabled ? acc.frameJson() : null);
        out.put("gpuTiming", acc.metaJson());
        return out;
    }

    private static String sanitize(String s) {
        return s == null || s.isEmpty() ? "s" : s.replaceAll("[^A-Za-z0-9._-]", "-");
    }

    private static int clamp(int v, int lo, int hi) {
        return Math.max(lo, Math.min(hi, v));
    }

    private static int readInt(String text, String key, int fallback) {
        Matcher m = Pattern.compile("(?m)^\\s*" + Pattern.quote(key)
            + "\\s*[=:]\\s*(-?\\d+)").matcher(text);
        if (m.find()) {
            try {
                return Integer.parseInt(m.group(1));
            } catch (NumberFormatException ignored) {
                return fallback;
            }
        }
        return fallback;
    }

    private static String readString(String text, String key, String fallback) {
        // Values may contain spaces (adapter names, paths). Capture to end of line.
        Matcher m = Pattern.compile("(?m)^[ \\t]*" + Pattern.quote(key)
            + "[ \\t]*[=:][ \\t]*(.*?)[ \\t]*$").matcher(text);
        return m.find() ? m.group(1).trim() : fallback;
    }

    // ---- minimal JSON writer (avoids a dependency on serializer settings) ----

    private static String json(Object o) {
        StringBuilder sb = new StringBuilder(2048);
        writeJson(sb, o);
        return sb.toString();
    }

    private static void writeJson(StringBuilder sb, Object o) {
        if (o == null) {
            sb.append("null");
        } else if (o instanceof String s) {
            quote(sb, s);
        } else if (o instanceof Boolean) {
            sb.append(o);
        } else if (o instanceof Double d) {
            // NaN/Infinity are not JSON; a row must never be unparseable.
            if (d.isNaN() || d.isInfinite()) {
                sb.append("null");
            } else {
                sb.append(d);
            }
        } else if (o instanceof Number) {
            sb.append(o);
        } else if (o instanceof Map<?, ?> m) {
            sb.append('{');
            boolean first = true;
            for (Map.Entry<?, ?> e : m.entrySet()) {
                if (!first) {
                    sb.append(',');
                }
                first = false;
                quote(sb, String.valueOf(e.getKey()));
                sb.append(':');
                writeJson(sb, e.getValue());
            }
            sb.append('}');
        } else if (o instanceof Collection<?> c) {
            sb.append('[');
            boolean first = true;
            for (Object v : c) {
                if (!first) {
                    sb.append(',');
                }
                first = false;
                writeJson(sb, v);
            }
            sb.append(']');
        } else {
            quote(sb, String.valueOf(o));
        }
    }

    private static void quote(StringBuilder sb, String s) {
        sb.append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"' -> sb.append("\\\"");
                case '\\' -> sb.append("\\\\");
                case '\n' -> sb.append("\\n");
                case '\r' -> sb.append("\\r");
                case '\t' -> sb.append("\\t");
                default -> {
                    if (c < 0x20) {
                        sb.append(String.format(Locale.ROOT, "\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                }
            }
        }
        sb.append('"');
    }

    /** One scenario from the matrix file. */
    private static final class Scenario {
        String id = "s";
        String safeId = "s";
        String uiProbe;
        boolean uiProbeKeep;
        boolean motionDuringCapture;
        double[] pose;
        MotionSpec motion = new MotionSpec();
        Double sun;
        Integer time;
        int samples = -1;
        int warmup = -1;
        String settle;
        Boolean settleStable;
        int settleK = -1;
        int settleEpsilon = -1;
        int settleTimeoutFrames = -1;
        int settleWallSec = -1;
        Boolean capture;
        final LinkedHashMap<String, String> profile = new LinkedHashMap<>();
        /** Optional server commands executed when the row is applied (e.g. summon). */
        final java.util.List<String> commands = new java.util.ArrayList<>();
    }

    /**
     * Optional per-scenario camera deltas, applied once per rendered frame
     * while the warm-up/sample/fps phases run. All fields default to 0.
     */
    private static final class MotionSpec {
        double yawDegPerFrame;
        double pitchDegPerFrame;
        double dxPerFrame;
        double dyPerFrame;
        double dzPerFrame;

        boolean active() {
            return yawDegPerFrame != 0.0 || pitchDegPerFrame != 0.0
                || dxPerFrame != 0.0 || dyPerFrame != 0.0 || dzPerFrame != 0.0;
        }

        double translationPerFrame() {
            return Math.sqrt(dxPerFrame * dxPerFrame + dyPerFrame * dyPerFrame
                + dzPerFrame * dzPerFrame);
        }

        static MotionSpec parse(JsonElement el) {
            MotionSpec m = new MotionSpec();
            if (el == null || el.isJsonNull()) {
                return m;
            }
            if (!el.isJsonObject()) {
                throw new IllegalArgumentException("motion must be a JSON object");
            }
            JsonObject o = el.getAsJsonObject();
            m.yawDegPerFrame = number(o, "yawDegPerFrame");
            m.pitchDegPerFrame = number(o, "pitchDegPerFrame");
            m.dxPerFrame = number(o, "dxPerFrame");
            m.dyPerFrame = number(o, "dyPerFrame");
            m.dzPerFrame = number(o, "dzPerFrame");
            return m;
        }

        private static double number(JsonObject o, String key) {
            if (!o.has(key) || o.get(key).isJsonNull()) {
                return 0.0;
            }
            JsonElement e = o.get(key);
            if (!e.isJsonPrimitive() || !e.getAsJsonPrimitive().isNumber()) {
                throw new IllegalArgumentException("motion." + key + " must be a number");
            }
            double v = e.getAsDouble();
            if (!Double.isFinite(v)) {
                throw new IllegalArgumentException("motion." + key + " must be finite");
            }
            return v;
        }
    }

    /**
     * Window accumulator for the opt-in asynchronous GPU pass timing ring
     * ({@code dx12GpuTimingPoll}, {@code DX12_GPU_TIMING=1}). Pure Java, package-private for
     * unit tests.
     *
     * <p>The native side returns a self-describing {@code gpuTiming v1} text snapshot: one header
     * line followed by zero or more {@code f seq=... full_us=... <pass>_us=...} lines for the
     * captures that completed since the previous call. Values are microseconds; this class keeps
     * milliseconds per pass label and for the whole capture span, bounded by {@link #MAX_SAMPLES}.
     * Header counters are session-cumulative and reflect the most recent header seen; the
     * per-pass samples and {@code windowFrames} describe only the current fps window.
     */
    static final class GpuTimingAccumulator {
        static final int MAX_SAMPLES = 4096;

        private boolean requested;
        private boolean nativeEnabled;
        private boolean nativeDisabledSeen;
        private long frequencyHz;
        private long headerFrames;
        private long droppedNoSlot;
        private long droppedOverflow;
        private long droppedAbandoned;
        private long droppedEmpty;
        private long pending;
        private long anomalies;
        private long reportDropped;
        private int acceptedFrames;
        private final SampleRing frame = new SampleRing(MAX_SAMPLES);
        private final LinkedHashMap<String, SampleRing> passes = new LinkedHashMap<>();

        void setRequested(boolean requested) {
            this.requested = requested;
        }

        boolean isRequested() {
            return this.requested;
        }

        /** True only when timing was requested AND the native header reported {@code enabled=1}. */
        boolean isEnabled() {
            return this.requested && this.nativeEnabled;
        }

        boolean nativeDisabledSeen() {
            return this.nativeDisabledSeen;
        }

        long frequencyHz() {
            return this.frequencyHz;
        }

        int windowFrames() {
            return this.acceptedFrames;
        }

        /** Start a new scenario window: forget header knowledge and samples. */
        void beginWindow() {
            this.nativeEnabled = false;
            this.nativeDisabledSeen = false;
            this.frequencyHz = 0L;
            this.headerFrames = 0L;
            this.droppedNoSlot = 0L;
            this.droppedOverflow = 0L;
            this.droppedAbandoned = 0L;
            this.droppedEmpty = 0L;
            this.pending = 0L;
            this.anomalies = 0L;
            this.reportDropped = 0L;
            clearSamples();
        }

        /**
         * Drop the samples counted so far but keep header facts (native enabled flag, frequency
         * and the last header's counters). Used to discard captures that completed before the
         * fps window opened.
         */
        void clearSamples() {
            this.acceptedFrames = 0;
            this.frame.clear();
            this.passes.clear();
        }

        void finishWindow() {
            // The samples stay readable for row assembly; nothing to flush (the native poll is
            // non-blocking and never waits for in-flight captures).
        }

        /**
         * Parse one {@code dx12GpuTimingPoll} snapshot. Malformed lines/tokens are ignored.
         *
         * @return number of {@code f} frame lines accepted by this call
         */
        int accept(String text) {
            if (text == null || text.isEmpty()) {
                return 0;
            }
            int added = 0;
            for (String raw : text.split("\n")) {
                String line = raw.trim();
                if (line.isEmpty()) {
                    continue;
                }
                String[] tok = line.split("\\s+");
                if (tok.length >= 2 && "gpuTiming".equals(tok[0]) && "v1".equals(tok[1])) {
                    for (int i = 2; i < tok.length; i++) {
                        int eq = tok[i].indexOf('=');
                        if (eq <= 0) {
                            continue;
                        }
                        String key = tok[i].substring(0, eq);
                        String value = tok[i].substring(eq + 1);
                        try {
                            switch (key) {
                                case "enabled" -> {
                                    this.nativeEnabled = "1".equals(value);
                                    this.nativeDisabledSeen = "0".equals(value);
                                }
                                case "freq" -> this.frequencyHz = Long.parseLong(value);
                                case "frames" -> this.headerFrames = Long.parseLong(value);
                                case "dropped_no_slot" ->
                                    this.droppedNoSlot = Long.parseLong(value);
                                case "dropped_overflow" ->
                                    this.droppedOverflow = Long.parseLong(value);
                                case "dropped_abandoned" ->
                                    this.droppedAbandoned = Long.parseLong(value);
                                case "dropped_empty" -> this.droppedEmpty = Long.parseLong(value);
                                case "pending" -> this.pending = Long.parseLong(value);
                                case "anomalies" -> this.anomalies = Long.parseLong(value);
                                case "report_dropped" ->
                                    this.reportDropped = Long.parseLong(value);
                                default -> {
                                    // Unknown header tokens are forward-compatible additions.
                                }
                            }
                        } catch (NumberFormatException ignored) {
                            // Keep the previous value; a broken token never fails the row.
                        }
                    }
                } else if (tok.length >= 2 && "f".equals(tok[0])) {
                    Double wholeUs = null;
                    LinkedHashMap<String, Double> perPass = new LinkedHashMap<>();
                    for (int i = 1; i < tok.length; i++) {
                        int eq = tok[i].indexOf('=');
                        if (eq <= 0) {
                            continue;
                        }
                        String key = tok[i].substring(0, eq);
                        if (!key.endsWith("_us")) {
                            continue; // seq=... and unknown future tokens
                        }
                        double us;
                        try {
                            us = Double.parseDouble(tok[i].substring(eq + 1));
                        } catch (NumberFormatException ignored) {
                            continue;
                        }
                        if (!Double.isFinite(us) || us < 0.0) {
                            continue;
                        }
                        String label = key.substring(0, key.length() - 3);
                        if ("full".equals(label)) {
                            wholeUs = us;
                        } else {
                            perPass.put(label, us);
                        }
                    }
                    if (wholeUs == null && perPass.isEmpty()) {
                        continue;
                    }
                    if (wholeUs != null) {
                        this.frame.add(wholeUs / 1000.0);
                    }
                    for (Map.Entry<String, Double> e : perPass.entrySet()) {
                        this.passes.computeIfAbsent(e.getKey(), key -> new SampleRing(MAX_SAMPLES))
                            .add(e.getValue() / 1000.0);
                    }
                    this.acceptedFrames++;
                    added++;
                }
            }
            return added;
        }

        /** Whole-capture-span summary in ms, or null when the window has no frame samples. */
        LinkedHashMap<String, Object> frameJson() {
            if (this.frame.count() <= 0) {
                return null;
            }
            return this.frame.json(Double.NaN);
        }

        /**
         * Per-pass summaries keyed by native pass label, or null when the window has no pass
         * samples. {@code share} is the pass mean divided by the whole-capture mean when both
         * exist; it is omitted otherwise.
         */
        LinkedHashMap<String, Object> passesJson() {
            if (this.passes.isEmpty()) {
                return null;
            }
            LinkedHashMap<String, Object> out = new LinkedHashMap<>();
            double frameMean = this.frame.mean();
            for (Map.Entry<String, SampleRing> e : this.passes.entrySet()) {
                double share = frameMean > 0.0 ? e.getValue().mean() / frameMean : Double.NaN;
                out.put(e.getKey(), e.getValue().json(share));
            }
            return out;
        }

        /** Metadata block always present on the row (honest disabled marker when off). */
        LinkedHashMap<String, Object> metaJson() {
            LinkedHashMap<String, Object> o = new LinkedHashMap<>();
            o.put("requested", this.requested);
            o.put("nativeEnabled", this.nativeEnabled);
            o.put("nativeDisabledSeen", this.nativeDisabledSeen);
            o.put("frequencyHz", this.frequencyHz);
            o.put("windowFrames", this.acceptedFrames);
            o.put("headerFrames", this.headerFrames);
            o.put("droppedNoSlot", this.droppedNoSlot);
            o.put("droppedOverflow", this.droppedOverflow);
            o.put("droppedAbandoned", this.droppedAbandoned);
            o.put("droppedEmpty", this.droppedEmpty);
            o.put("pending", this.pending);
            o.put("anomalies", this.anomalies);
            o.put("reportDropped", this.reportDropped);
            o.put("caveat", gpuTimingCaveat());
            return o;
        }

        /** One compact log line for the scenario finish (also concatenated onto the row). */
        String summaryLine() {
            if (!this.requested) {
                return "gpuTiming disabled (DX12_GPU_TIMING is not 1)";
            }
            if (!this.nativeEnabled) {
                return "gpuTiming requested but native ring disabled"
                    + (this.nativeDisabledSeen ? " (native reported enabled=0)" : "")
                    + "; no GPU pass samples";
            }
            StringBuilder sb = new StringBuilder();
            sb.append("gpuTiming frames=").append(this.acceptedFrames)
                .append(" freqHz=").append(this.frequencyHz);
            if (this.frame.count() > 0) {
                sb.append(String.format(Locale.ROOT,
                    " frameMs[count=%d mean=%.3f p50=%.3f p95=%.3f max=%.3f]",
                    this.frame.count(), this.frame.mean(), this.frame.percentile(0.50),
                    this.frame.percentile(0.95), this.frame.max()));
            } else {
                sb.append(" frameMs=none");
            }
            for (Map.Entry<String, SampleRing> e : this.passes.entrySet()) {
                SampleRing ring = e.getValue();
                sb.append(String.format(Locale.ROOT, " %s[count=%d mean=%.3f p50=%.3f p95=%.3f max=%.3f]",
                    e.getKey(), ring.count(), ring.mean(), ring.percentile(0.50),
                    ring.percentile(0.95), ring.max()));
            }
            sb.append(String.format(Locale.ROOT,
                " dropped(noSlot=%d overflow=%d abandoned=%d empty=%d) anomalies=%d pending=%d",
                this.droppedNoSlot, this.droppedOverflow, this.droppedAbandoned,
                this.droppedEmpty, this.anomalies, this.pending));
            return sb.toString();
        }
    }

    /**
     * Bounded ring of millisecond samples with nearest-rank percentile summaries (the same
     * percentile convention as {@link FrameTimeRecorder#percentileMs}). The oldest sample is
     * overwritten when full so memory stays fixed.
     */
    static final class SampleRing {
        private final double[] values;
        private int next;
        private int count;
        private double total;
        private int dropped;

        SampleRing(int capacity) {
            this.values = new double[Math.max(1, capacity)];
        }

        void clear() {
            this.next = 0;
            this.count = 0;
            this.total = 0.0;
            this.dropped = 0;
        }

        void add(double value) {
            if (!Double.isFinite(value) || value < 0.0) {
                return;
            }
            if (this.count < this.values.length) {
                this.values[this.next] = value;
                this.next = (this.next + 1) % this.values.length;
                this.count++;
                this.total += value;
                return;
            }
            this.total += value - this.values[this.next];
            this.values[this.next] = value;
            this.next = (this.next + 1) % this.values.length;
            this.dropped++;
        }

        int count() {
            return this.count;
        }

        int dropped() {
            return this.dropped;
        }

        double mean() {
            return this.count > 0 ? this.total / this.count : 0.0;
        }

        double percentile(double fraction) {
            if (this.count <= 0) {
                return 0.0;
            }
            double[] sorted = Arrays.copyOf(this.values, this.count);
            Arrays.sort(sorted);
            double q = Double.isFinite(fraction)
                ? Math.max(0.0, Math.min(1.0, fraction)) : 0.0;
            int rank = (int) Math.ceil(q * sorted.length);
            int index = Math.max(0, Math.min(sorted.length - 1, rank - 1));
            return sorted[index];
        }

        double max() {
            double max = 0.0;
            for (int i = 0; i < this.count; i++) {
                max = Math.max(max, this.values[i]);
            }
            return max;
        }

        LinkedHashMap<String, Object> json(double share) {
            LinkedHashMap<String, Object> o = new LinkedHashMap<>();
            o.put("count", this.count);
            o.put("mean", round6(this.mean()));
            o.put("p50", round6(this.percentile(0.50)));
            o.put("p95", round6(this.percentile(0.95)));
            o.put("max", round6(this.max()));
            if (Double.isFinite(share)) {
                o.put("share", round6(share));
            }
            return o;
        }
    }

    /**
     * Fixed-capacity, allocation-free per-frame interval recorder used by the
     * FPS window. Pure Java (no Minecraft types), package-private for unit tests.
     *
     * <p>Before {@link #beginWindow()} the END_MAIN hook feeds pre-roll frame
     * timestamps via {@link #observe(long)} so the first real interval can be
     * anchored at the last rendered frame without calling nanoTime elsewhere.
     * Once active, each observation adds the clamped non-negative interval since
     * the previous frame. If the ring fills, the oldest interval is overwritten
     * so memory stays bounded and the summary describes the most recent window.
     */
    static final class FrameTimeRecorder {
        static final int DEFAULT_CAPACITY = 2048;
        private static final int MAX_CAPACITY = 1_000_000;

        private final long[] intervalsNanos;
        private int nextIndex;
        private int count;
        private int dropped;
        private double totalNanos;
        private boolean active;
        private boolean hasPreRoll;
        private long preRollNanos;
        private boolean hasPrevious;
        private long previousNanos;

        FrameTimeRecorder(int capacity) {
            this.intervalsNanos = new long[Math.max(1, Math.min(capacity, MAX_CAPACITY))];
        }

        /** Clear all state, including any pre-roll anchor, before a new scenario. */
        void reset() {
            this.nextIndex = 0;
            this.count = 0;
            this.dropped = 0;
            this.totalNanos = 0.0;
            this.active = false;
            this.hasPreRoll = false;
            this.preRollNanos = 0L;
            this.hasPrevious = false;
            this.previousNanos = 0L;
        }

        /** Start recording from the most recent pre-roll timestamp, if one exists. */
        void beginWindow() {
            this.nextIndex = 0;
            this.count = 0;
            this.dropped = 0;
            this.totalNanos = 0.0;
            this.hasPrevious = this.hasPreRoll;
            this.previousNanos = this.preRollNanos;
            this.active = true;
        }

        void observe(long nowNanos) {
            if (!this.active) {
                this.preRollNanos = nowNanos;
                this.hasPreRoll = true;
                return;
            }
            if (this.hasPrevious) {
                long deltaNanos = nowNanos >= this.previousNanos
                    ? nowNanos - this.previousNanos : 0L;
                this.addInterval(deltaNanos);
            }
            this.previousNanos = nowNanos;
            this.hasPrevious = true;
        }

        private void addInterval(long deltaNanos) {
            long safeDelta = Math.max(0L, deltaNanos);
            if (this.count < this.intervalsNanos.length) {
                this.intervalsNanos[this.nextIndex] = safeDelta;
                this.nextIndex = (this.nextIndex + 1) % this.intervalsNanos.length;
                this.count++;
                this.totalNanos += safeDelta;
                return;
            }
            long replaced = this.intervalsNanos[this.nextIndex];
            this.intervalsNanos[this.nextIndex] = safeDelta;
            this.nextIndex = (this.nextIndex + 1) % this.intervalsNanos.length;
            this.totalNanos += safeDelta - replaced;
            this.dropped++;
        }

        FrameTimeSummary finish() {
            this.active = false;
            return this.summary();
        }

        FrameTimeSummary summary() {
            if (this.count <= 0) {
                return FrameTimeSummary.EMPTY;
            }
            long[] sorted = new long[this.count];
            System.arraycopy(this.intervalsNanos, 0, sorted, 0, this.count);
            Arrays.sort(sorted);
            double meanFps = this.totalNanos > 0.0
                ? (this.count * 1.0e9) / this.totalNanos : 0.0;
            return new FrameTimeSummary(
                this.count,
                percentileMs(sorted, 0.50),
                percentileMs(sorted, 0.95),
                percentileMs(sorted, 0.99),
                sorted[sorted.length - 1] / 1.0e6,
                meanFps);
        }

        int droppedIntervals() {
            return this.dropped;
        }

        int count() {
            return this.count;
        }

        /**
         * Nearest-rank percentile on ascending nanosecond intervals, returned
         * in milliseconds. The fraction is clamped to [0, 1] and the rank index
         * to a valid slot so empty, NaN or out-of-range inputs never throw.
         */
        static double percentileMs(long[] sortedNanos, double fraction) {
            if (sortedNanos == null || sortedNanos.length == 0) {
                return 0.0;
            }
            double q = Double.isFinite(fraction)
                ? Math.max(0.0, Math.min(1.0, fraction)) : 0.0;
            int rank = (int) Math.ceil(q * sortedNanos.length);
            int index = Math.max(0, Math.min(sortedNanos.length - 1, rank - 1));
            return sortedNanos[index] / 1.0e6;
        }
    }

    /** Immutable frame-time summary; EMPTY represents an unavailable window. */
    record FrameTimeSummary(int count, double p50Ms, double p95Ms, double p99Ms,
            double maxMs, double meanFps) {
        static final FrameTimeSummary EMPTY =
            new FrameTimeSummary(0, 0.0, 0.0, 0.0, 0.0, 0.0);

        boolean isEmpty() {
            return this.count <= 0;
        }
    }

    /**
     * Immutable snapshot of every RT scene counter the bench can read: the
     * native {@code dx12RtStats} line (sections/built/tris/TLAS) plus the Java
     * RT upload totals from {@link Dx12RtScene#debugSummary()}. Two snapshots
     * are stable when every numeric field differs by at most epsilon and the
     * TLAS-ready flag is unchanged.
     */
    private static final class SceneCounters {
        final long sections;
        final long built;
        final long tris;
        final boolean tlas;
        final long uploadTry;
        final long uploadOk;
        final long uploadRejected;
        final long uploadBytes;
        final long placeholderIdx;
        final long removed;
        final long skipLayer;
        final long skipMissing;
        final long skipSmall;

        private SceneCounters(long sections, long built, long tris, boolean tlas,
                long uploadTry, long uploadOk, long uploadRejected, long uploadBytes,
                long placeholderIdx, long removed, long skipLayer, long skipMissing,
                long skipSmall) {
            this.sections = sections;
            this.built = built;
            this.tris = tris;
            this.tlas = tlas;
            this.uploadTry = uploadTry;
            this.uploadOk = uploadOk;
            this.uploadRejected = uploadRejected;
            this.uploadBytes = uploadBytes;
            this.placeholderIdx = placeholderIdx;
            this.removed = removed;
            this.skipLayer = skipLayer;
            this.skipMissing = skipMissing;
            this.skipSmall = skipSmall;
        }

        /** Read both counter sources; an unavailable source contributes zeros. */
        static SceneCounters read() {
            String rt = null;
            try {
                rt = Dx12Native.dx12RtStats();
            } catch (Throwable ignored) {
                // Native not loaded yet: zeros are the honest snapshot.
            }
            String up = null;
            try {
                up = Dx12RtScene.debugSummary();
            } catch (Throwable ignored) {
                // Java counters unavailable; native counters still work.
            }
            return new SceneCounters(
                num(rt, "sections=(\\d+)"),
                num(rt, "built=(\\d+)"),
                num(rt, "tris=(\\d+)"),
                rt != null && rt.contains("tlas=yes"),
                num(up, "uploads\\[try=(\\d+)"),
                num(up, " ok=(\\d+)"),
                num(up, " nativeFalse=(\\d+)"),
                num(up, " bytes=(\\d+)"),
                num(up, " placeholderIdx=(\\d+)"),
                num(up, " removed=(\\d+)"),
                num(up, "layer=(\\d+)"),
                num(up, " miss=(\\d+)"),
                num(up, " small=(\\d+)"));
        }

        /** True when this snapshot is the same scene state as {@code o} within eps. */
        boolean within(SceneCounters o, int epsilon) {
            if (o == null) {
                return false;
            }
            return Math.abs(sections - o.sections) <= epsilon
                && Math.abs(built - o.built) <= epsilon
                && Math.abs(tris - o.tris) <= epsilon
                && this.tlas == o.tlas
                && Math.abs(uploadTry - o.uploadTry) <= epsilon
                && Math.abs(uploadOk - o.uploadOk) <= epsilon
                && Math.abs(uploadRejected - o.uploadRejected) <= epsilon
                && Math.abs(uploadBytes - o.uploadBytes) <= epsilon
                && Math.abs(placeholderIdx - o.placeholderIdx) <= epsilon
                && Math.abs(removed - o.removed) <= epsilon
                && Math.abs(skipLayer - o.skipLayer) <= epsilon
                && Math.abs(skipMissing - o.skipMissing) <= epsilon
                && Math.abs(skipSmall - o.skipSmall) <= epsilon;
        }

        LinkedHashMap<String, Object> json() {
            LinkedHashMap<String, Object> o = new LinkedHashMap<>();
            o.put("sections", this.sections);
            o.put("built", this.built);
            o.put("tris", this.tris);
            o.put("tlas", this.tlas);
            o.put("uploadTry", this.uploadTry);
            o.put("uploadOk", this.uploadOk);
            o.put("uploadRejected", this.uploadRejected);
            o.put("uploadBytes", this.uploadBytes);
            o.put("placeholderIdx", this.placeholderIdx);
            o.put("removed", this.removed);
            o.put("skipLayer", this.skipLayer);
            o.put("skipMissing", this.skipMissing);
            o.put("skipSmall", this.skipSmall);
            return o;
        }

        LinkedHashMap<String, Object> deltaJson(SceneCounters base) {
            LinkedHashMap<String, Object> o = new LinkedHashMap<>();
            if (base == null) {
                return o;
            }
            o.put("sections", this.sections - base.sections);
            o.put("built", this.built - base.built);
            o.put("tris", this.tris - base.tris);
            o.put("tlasChanged", this.tlas != base.tlas);
            o.put("uploadTry", this.uploadTry - base.uploadTry);
            o.put("uploadOk", this.uploadOk - base.uploadOk);
            o.put("uploadRejected", this.uploadRejected - base.uploadRejected);
            o.put("uploadBytes", this.uploadBytes - base.uploadBytes);
            o.put("placeholderIdx", this.placeholderIdx - base.placeholderIdx);
            o.put("removed", this.removed - base.removed);
            o.put("skipLayer", this.skipLayer - base.skipLayer);
            o.put("skipMissing", this.skipMissing - base.skipMissing);
            o.put("skipSmall", this.skipSmall - base.skipSmall);
            return o;
        }

        private static long num(String text, String pattern) {
            if (text == null) {
                return 0L;
            }
            Matcher m = Pattern.compile(pattern).matcher(text);
            if (!m.find()) {
                return 0L;
            }
            try {
                return Long.parseLong(m.group(1));
            } catch (NumberFormatException ignored) {
                return 0L;
            }
        }
    }
}
