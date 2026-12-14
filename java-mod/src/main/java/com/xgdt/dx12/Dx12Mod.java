package com.xgdt.dx12;

import com.mojang.blaze3d.platform.InputConstants;
import com.xgdt.dx12.dx12.OfflineRender;
import com.xgdt.dx12.gui.Dx12SettingsScreen;
import net.fabricmc.api.ClientModInitializer;
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents;
import net.fabricmc.fabric.api.client.keymapping.v1.KeyMappingHelper;
import net.minecraft.client.KeyMapping;
import net.minecraft.resources.Identifier;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * Redstone Renderer - Fabric client entry point.
 *
 * The wgpu-based overlay renderer (Plan C) has been archived and removed.
 * The current architecture hooks into the vanilla GPU backend loop instead:
 *
 *   PreferredGraphicsApiMixin  →  getBackendsToTry() includes Dx12Backend
 *   Dx12Backend (GpuBackend)   →  vanilla calls createDevice(window, ...)
 *   Dx12Native (JNI)           →  talks to the dx12-mc Rust D3D12 layer
 *
 * All renderer work happens inside the vanilla backend lifecycle, so this
 * class only needs to exist as the Fabric entry point.
 */
public class Dx12Mod implements ClientModInitializer {
    public static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    /** F10：ITRP 风格离线渲染（冻结时间 + 亚像素抖动 + 时间累积，自动保存截图）。 */
    private static KeyMapping offlineRenderKey;

    /** F9：打开 Redstone Render 渲染器设置界面（与视频设置里的按钮同一个界面）。 */
    private static KeyMapping settingsKey;

    @Override
    public void onInitializeClient() {
        LOGGER.info("Redstone Renderer initializing");
        LOGGER.info("DX12 backend is registered via PreferredGraphicsApiMixin; "
            + "creation is driven by the vanilla backend-selection loop");
        // Category.register() 每个 Identifier 只应调用一次，两个按键共用同一个分类。
        // The namespace follows the product identity: it forms the translation key
        // key.category.redstonerender.main.
        KeyMapping.Category category = KeyMapping.Category.register(
            Identifier.fromNamespaceAndPath("redstonerender", "main"));
        offlineRenderKey = KeyMappingHelper.registerKeyMapping(new KeyMapping(
            "key.redstonerender.offline_render", InputConstants.Type.KEYBOARD, InputConstants.KEY_F10,
            category));
        settingsKey = KeyMappingHelper.registerKeyMapping(new KeyMapping(
            "key.redstonerender.settings", InputConstants.Type.KEYBOARD, InputConstants.KEY_F9,
            category));
        ClientTickEvents.END_CLIENT_TICK.register(client -> {
            while (offlineRenderKey.consumeClick()) {
                OfflineRender.toggle(client);
            }
            while (settingsKey.consumeClick()) {
                client.setScreenAndShow(new Dx12SettingsScreen(client.gui.screen(),
                    client.options));
            }
        });
        startExitWatchdog();
    }

    /**
     * P12b：全局退出看门狗。Minecraft 关闭时若渲染线程（= main 线程）已结束
     * 但进程仍未退出（例如某个非 daemon Worker 线程卡在阻塞调用/我们后端的
     * fence 等待中），JVM 会一直挂着 → PCL 启动器作为父进程无限等待 → "启动器
     * 彻底卡死"。此 daemon 线程检测到渲染线程消失后宽限 20 秒，若 JVM 仍存活
     * 则把全部线程栈 dump 到 %TEMP%\dx12-java.log 并强制 System.exit(1)——
     * 保底让启动器恢复正常，同时留下卡死证据。
     */
    private static void startExitWatchdog() {
        Thread watchdog = new Thread(() -> {
            try {
                Thread renderThread = null;
                int enumerations = 0;
                while (true) {
                    Thread.sleep(5000);
                    if (renderThread == null) {
                        // Cache the render thread once. ThreadGroup.enumerate() is a plain
                        // thread-list walk (no stack capture, no safepoint), unlike the
                        // Thread.getAllStackTraces() this loop used to call every 5 s:
                        // that is a full JVM thread dump whose periodic stall showed up as a
                        // frame-time spike that no Java profiler could attribute
                        // (DX12-JAVA-AUDIT §2.18).
                        renderThread = findThreadByName(RENDER_THREAD_NAME);
                        ++enumerations;
                        if (renderThread != null) {
                            System.err.println("[dx12-java] watchdog: cached render thread"
                                + " name='" + RENDER_THREAD_NAME + "' after " + enumerations
                                + " thread-list walks; polling isAlive() from here"
                                + " (no per-tick stack capture)");
                            System.err.flush();
                        }
                        continue;
                    }
                    if (renderThread.isAlive()) {
                        continue;
                    }
                    // 渲染线程已消失：正常关闭时 JVM 会很快退出；再宽限 15 秒。
                    Thread.sleep(15000);
                    if (renderThread.isAlive()) {
                        // Render thread restarted (not expected in vanilla); re-resolve.
                        renderThread = null;
                        continue;
                    }
                    // Only pay for a full stack walk now that something is already wrong.
                    StringBuilder sb = new StringBuilder("[dx12-java] WATCHDOG: Render thread gone but JVM alive >20s, forcing exit\n");
                    for (java.util.Map.Entry<Thread, StackTraceElement[]> en
                        : Thread.getAllStackTraces().entrySet()) {
                        Thread t = en.getKey();
                        sb.append("Thread ").append(t.getName())
                            .append(" [").append(t.getState()).append("] daemon=")
                            .append(t.isDaemon()).append('\n');
                        for (StackTraceElement el : en.getValue()) {
                            sb.append("    at ").append(el).append('\n');
                        }
                    }
                    String msg = sb.toString();
                    System.err.println(msg);
                    System.err.flush();
                    try {
                        String path = System.getProperty("java.io.tmpdir");
                        if (path == null) path = ".";
                        java.io.FileWriter fw = new java.io.FileWriter(path + "\\dx12-java.log", true);
                        fw.write(msg + "\n");
                        fw.close();
                    } catch (Exception ignored) {
                    }
                    System.err.println("[dx12-java] WATCHDOG: System.exit(1)");
                    System.exit(1);
                }
            } catch (InterruptedException e) {
                // daemon 线程，忽略
            }
        }, "dx12-exit-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();
    }

    /** Vanilla names its render thread this; the previous watchdog matched it by name too. */
    private static final String RENDER_THREAD_NAME = "Render thread";

    /**
     * Find a live thread by name with {@link ThreadGroup#enumerate(Thread[], boolean)}: it walks
     * the thread list only (no stack capture, no safepoint), so it is cheap enough to use as the
     * one-time lookup that replaces {@code Thread.getAllStackTraces()} in the watchdog.
     */
    private static Thread findThreadByName(String name) {
        ThreadGroup group = Thread.currentThread().getThreadGroup();
        while (group != null && group.getParent() != null) {
            group = group.getParent();
        }
        if (group == null) {
            return null;
        }
        Thread[] threads = new Thread[group.activeCount() + 16];
        int count;
        while (true) {
            count = group.enumerate(threads, true);
            if (count < threads.length) {
                break;
            }
            threads = new Thread[threads.length * 2];
        }
        for (int i = 0; i < count; i++) {
            Thread thread = threads[i];
            if (thread != null && name.equals(thread.getName())) {
                return thread;
            }
        }
        return null;
    }
}
