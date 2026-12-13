package com.xgdt.dx12.gui;

import com.mojang.serialization.Codec;
import com.xgdt.dx12.config.Dx12Config;
import com.xgdt.dx12.dx12.Dx12Backend;
import com.xgdt.dx12.dx12.Dx12Native;
import java.util.List;
import java.util.Locale;
import java.util.function.Consumer;
import java.util.function.IntConsumer;
import java.util.function.IntFunction;
import net.minecraft.client.OptionInstance;
import net.minecraft.client.Options;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.gui.screens.options.OptionsSubScreen;
import net.minecraft.network.chat.Component;

/**
 * Redstone Render 渲染器设置界面（游戏内）。
 *
 * <p>这个界面是 {@code config/redstonerender.properties} 的图形前端：每一个控件都直接
 * 读写 {@link Dx12Config}，而 {@link Dx12Config} 的 setter 会把值写回内存字段
 * <b>并立即落盘</b>，所以改动不需要“Apply”，也不会因为崩溃而丢失。
 *
 * <p>只有原版 {@link OptionsSubScreen} + {@code OptionsList} 的机制：滚动的行、
 * 分类标题、悬停提示、鼠标滚轮都由原版实现，没有自定义绘制路径。这里唯一需要
 * 小心的是每个选项“什么时候真正生效”，因此
 * <ul>
 *   <li>逐帧读取的设置（{@code render_scale}、{@code hud_native}、
 *       {@code rt_shadows}、{@code rt_shadow_strength}、{@code rt_denoise}、
 *       {@code rt_hand_denoise}、{@code rt_nrc}、{@code nrc_debug_view}）立即生效；</li>
 *   <li>在建 PSO / 建降噪器 / 建 FFX context / 建 swapchain 时只读一次的设置，
 *       提示文字里明确写“需重启”，而不是假装实时生效。</li>
 * </ul>
 *
 * <p>入口有两个（都能在游戏内到达）：视频设置界面左下角的
 * “Redstone Render 设置…” 按钮，以及按键绑定 {@code key.redstonerender.settings}（默认 F9）。
 */
public class Dx12SettingsScreen extends OptionsSubScreen {
    private static final Component TITLE = Component.translatable("options.redstonerender.title");

    /** 追加在“仅启动时生效”的选项提示后面。 */
    private static final Component RESTART_NOTE = Component.literal("\n")
        .append(Component.translatable("options.redstonerender.tip.restart"));

    /** NRC debug view 的 0..7 名称（0 = 合成结果，1..7 见 nrc_gi.hlsl）。 */
    private static final List<Integer> NRC_DEBUG_VIEWS = List.of(0, 1, 2, 3, 4, 5, 6, 7);

    public Dx12SettingsScreen(Screen lastScreen, Options options) {
        super(lastScreen, options, TITLE);
    }

    @Override
    protected void addOptions() {
        Dx12Config cfg = Dx12Config.getInstance();
        this.addRenderingOptions(cfg);
        this.addRayTracingOptions(cfg);
        this.addNrcOptions(cfg);
        this.addFrameGenOptions(cfg);
    }

    // ------------------------------------------------------------------
    // 分组
    // ------------------------------------------------------------------

    private void addRenderingOptions(Dx12Config cfg) {
        this.list.addHeader(Component.translatable("options.redstonerender.section.rendering"));
        this.list.addBig(slider("options.redstonerender.render_scale",
            tooltip("options.redstonerender.render_scale.tip", false),
            50, 100, cfg.getRenderScale(),
            v -> Component.literal(v + "%"), v -> {
                cfg.setRenderScale(v);
                Dx12Backend.pushFsr4Config();
            }));
        this.list.addBig(toggle("options.redstonerender.hud_native",
            tooltip("options.redstonerender.hud_native.tip", false),
            cfg.getHudNative() == 1, v -> cfg.setHudNative(v ? 1 : 0)));
    }

    private void addRayTracingOptions(Dx12Config cfg) {
        this.list.addHeader(Component.translatable("options.redstonerender.section.rt"));
        this.list.addBig(toggle("options.redstonerender.rt_shadows",
            tooltip("options.redstonerender.rt_shadows.tip", false),
            cfg.getRtShadows() == 1, v -> cfg.setRtShadows(v ? 1 : 0)));
        this.list.addBig(slider("options.redstonerender.rt_shadow_strength",
            tooltip("options.redstonerender.rt_shadow_strength.tip", false),
            0, 100, cfg.getRtShadowStrength(),
            v -> Component.literal(v + "%"), cfg::setRtShadowStrength));
        // rt_sun_angle / rt_samples 在 Java 侧是 sendSunConeConfig() 一次性推给原生，
        // 原生把它们当 RTPSO 的编译期宏（半影角常量 + 采样循环上界）。
        this.list.addBig(slider("options.redstonerender.rt_sun_angle",
            tooltip("options.redstonerender.rt_sun_angle.tip", true),
            1, 45000, Math.round(cfg.getRtSunAngle() * 1000.0f),
            v -> Component.literal(String.format(Locale.ROOT, "%.3f°", v / 1000.0)),
            v -> cfg.setRtSunAngle(v / 1000.0f)));
        this.list.addBig(slider("options.redstonerender.rt_samples",
            tooltip("options.redstonerender.rt_samples.tip", true),
            1, 8, cfg.getRtSamples(),
            v -> Component.literal(String.valueOf(v)), cfg::setRtSamples));
        this.list.addBig(toggle("options.redstonerender.rt_denoise",
            tooltip("options.redstonerender.rt_denoise.tip", false),
            cfg.getRtDenoise() == 1, v -> cfg.setRtDenoise(v ? 1 : 0)));
        // dx12RtDenoiseConfigure 只在降噪器第一次 dispatch 时调用一次。
        this.list.addBig(slider("options.redstonerender.rt_denoise_penumbra",
            tooltip("options.redstonerender.rt_denoise_penumbra.tip", true),
            0, 200, cfg.getRtDenoisePenumbra(),
            v -> Component.literal(String.format(Locale.ROOT, "%.1f px", v / 10.0)),
            cfg::setRtDenoisePenumbra));
        this.list.addBig(toggle("options.redstonerender.rt_hand_denoise",
            tooltip("options.redstonerender.rt_hand_denoise.tip", false),
            cfg.getRtHandDenoise() == 1, v -> cfg.setRtHandDenoise(v ? 1 : 0)));
        // dx12RtHandDenoiseConfigure 同样只在第一次 dispatch 时调用一次。
        this.list.addBig(slider("options.redstonerender.rt_hand_denoise_strength",
            tooltip("options.redstonerender.rt_hand_denoise_strength.tip", true),
            0, 100, cfg.getRtHandDenoiseStrength(),
            v -> Component.literal(v + "%"), cfg::setRtHandDenoiseStrength));
    }

    private void addNrcOptions(Dx12Config cfg) {
        this.list.addHeader(Component.translatable("options.redstonerender.section.nrc"));
        this.list.addBig(toggle("options.redstonerender.rt_nrc",
            tooltip("options.redstonerender.rt_nrc.tip", false),
            cfg.getRtNrc() == 1, v -> cfg.setRtNrc(v ? 1 : 0)));
        // res_div 是 ffx context 建的时候烘焙进去的容量，改不了。
        this.list.addBig(slider("options.redstonerender.nrc_res_div",
            tooltip("options.redstonerender.nrc_res_div.tip", true),
            1, 4, cfg.getNrcResDiv(),
            v -> Component.literal("1/" + v), cfg::setNrcResDiv));
        this.list.addBig(slider("options.redstonerender.nrc_train_every",
            tooltip("options.redstonerender.nrc_train_every.tip", true),
            1, 8, cfg.getNrcTrainEvery(),
            v -> Component.literal(v == 1 ? "every frame" : ("every " + v + " frames")),
            cfg::setNrcTrainEvery));
        this.list.addBig(slider("options.redstonerender.nrc_gain",
            tooltip("options.redstonerender.nrc_gain.tip", true),
            0, 200, Math.round(cfg.nrcGain01() * 100.0f),
            v -> Component.literal(v + "%"), cfg::setNrcGain));
        this.list.addBig(slider("options.redstonerender.nrc_gi_frac",
            tooltip("options.redstonerender.nrc_gi_frac.tip", true),
            0, 100, Math.round(cfg.nrcGiFrac01() * 100.0f),
            v -> Component.literal(v + "%"), cfg::setNrcGiFrac));
        this.list.addBig(slider("options.redstonerender.nrc_albedo_prior",
            tooltip("options.redstonerender.nrc_albedo_prior.tip", true),
            2, 100, Math.round(cfg.nrcAlbedoPrior01() * 100.0f),
            v -> Component.literal(v + "%"), cfg::setNrcAlbedoPrior));
        this.list.addBig(slider("options.redstonerender.nrc_mask_depth",
            tooltip("options.redstonerender.nrc_mask_depth.tip", true),
            0, 100, Math.round(cfg.nrcMaskDepth01() * 100.0f),
            v -> Component.literal(v + "%"), cfg::setNrcMaskDepth));
        this.list.addBig(slider("options.redstonerender.nrc_mask_normal",
            tooltip("options.redstonerender.nrc_mask_normal.tip", true),
            0, 100, Math.round(cfg.nrcMaskNormal01() * 100.0f),
            v -> Component.literal(v + "%"), cfg::setNrcMaskNormal));
        this.list.addBig(slider("options.redstonerender.nrc_display_gamma",
            tooltip("options.redstonerender.nrc_display_gamma.tip", true),
            100, 300, Math.round(cfg.nrcDisplayGamma() * 100.0f),
            v -> Component.literal(String.format(Locale.ROOT, "%.2f", v / 100.0)),
            cfg::setNrcDisplayGamma));
        this.list.addBig(slider("options.redstonerender.nrc_learning_rate",
            tooltip("options.redstonerender.nrc_learning_rate.tip", true),
            1, 100, Math.round(cfg.getNrcLearningRate() * 10000.0f),
            v -> Component.literal(String.format(Locale.ROOT, "%.4f", v / 10000.0)),
            v -> cfg.setNrcLearningRate(v / 10000.0f)));
        this.list.addBig(slider("options.redstonerender.nrc_bbox_snap",
            tooltip("options.redstonerender.nrc_bbox_snap.tip", true),
            0, 256, cfg.getNrcBboxSnap(),
            v -> Component.literal(v == 0 ? "off" : (v + " blocks")), cfg::setNrcBboxSnap));
        this.list.addBig(choice("options.redstonerender.nrc_debug_view",
            tooltip("options.redstonerender.nrc_debug_view.tip", false),
            NRC_DEBUG_VIEWS, cfg.getNrcDebugView(),
            v -> Component.literal(v + " · " + nrcDebugViewName(v)),
            cfg::setNrcDebugView));
    }

    private void addFrameGenOptions(Dx12Config cfg) {
        this.list.addHeader(Component.translatable("options.redstonerender.section.frame_gen"));
        // amd_fg 决定 surface 配置阶段是否换成 FFX 的插值 swapchain，必须在建 surface 前推送。
        this.list.addBig(toggle("options.redstonerender.amd_fg",
            tooltip("options.redstonerender.amd_fg.tip", true),
            cfg.getAmdFg() == 1, v -> cfg.setAmdFg(v ? 1 : 0)));
        // 原生侧 amdFgSetInterpGatePx 明确支持运行中修改，所以这一项实时推送。
        this.list.addBig(slider("options.redstonerender.fg_interp_gate_px",
            tooltip("options.redstonerender.fg_interp_gate_px.tip", false),
            0, 512, cfg.getFgInterpGatePx(),
            v -> Component.literal(v == 0 ? "off" : (v + " px")), px -> {
                cfg.setFgInterpGatePx(px);
                pushFgInterpGate(px);
            }));
    }

    // ------------------------------------------------------------------
    // 小工具：把每个配置开关包成原版 OptionInstance
    // ------------------------------------------------------------------

    private static OptionInstance<Integer> slider(String key, Component tooltip, int min, int max,
                                                  int initial, IntFunction<Component> format,
                                                  IntConsumer setter) {
        return new OptionInstance<>(key, OptionInstance.cachedConstantTooltip(tooltip),
            (caption, value) -> Options.genericValueLabel(caption, format.apply(value)),
            new OptionInstance.IntRange(min, max), initial, value -> setter.accept(value));
    }

    private static OptionInstance<Boolean> toggle(String key, Component tooltip, boolean initial,
                                                  Consumer<Boolean> setter) {
        return OptionInstance.createBoolean(key,
            OptionInstance.cachedConstantTooltip(tooltip), initial,
            value -> setter.accept(value));
    }

    private static OptionInstance<Integer> choice(String key, Component tooltip,
                                                  List<Integer> values, int initial,
                                                  IntFunction<Component> format,
                                                  IntConsumer setter) {
        return new OptionInstance<>(key, OptionInstance.cachedConstantTooltip(tooltip),
            (caption, value) -> Options.genericValueLabel(caption, format.apply(value)),
            new OptionInstance.Enum<>(values, Codec.INT), initial,
            value -> setter.accept(value));
    }

    /** {@code restart=true} 时在提示末尾追加“需重启”说明。 */
    private static Component tooltip(String key, boolean restart) {
        Component text = Component.translatable(key);
        return restart ? text.copy().append(RESTART_NOTE) : text;
    }

    /**
     * 把 {@code fg_interp_gate_px} 实时推到原生帧生成器。
     *
     * <p>原生侧 {@code amdFgSetInterpGatePx} 是原子写、可在运行中修改（注释与实现
     * 都这么写），所以这里直接推；DLL 不在（比如跑在别的后端）时静默忽略，
     * 设置值仍然已经落盘。
     */
    private static void pushFgInterpGate(int px) {
        try {
            if (Dx12Native.isLoaded()) {
                Dx12Native.dx12SetAmdFgInterpGatePx(px);
            }
        } catch (Throwable ignored) {
            // 设置已经写进 config/redstonerender.properties，下次启动仍然生效。
        }
    }

    private static String nrcDebugViewName(int view) {
        return switch (view) {
            case 0 -> Component.translatable("options.redstonerender.nrc_debug_view.composite").getString();
            case 1 -> Component.translatable("options.redstonerender.nrc_debug_view.prediction").getString();
            case 2 -> Component.translatable("options.redstonerender.nrc_debug_view.albedo").getString();
            case 3 -> Component.translatable("options.redstonerender.nrc_debug_view.mask").getString();
            case 4 -> Component.translatable("options.redstonerender.nrc_debug_view.raw").getString();
            case 5 -> Component.translatable("options.redstonerender.nrc_debug_view.giterm").getString();
            case 6 -> Component.translatable("options.redstonerender.nrc_debug_view.normal").getString();
            case 7 -> Component.translatable("options.redstonerender.nrc_debug_view.visibility").getString();
            default -> String.valueOf(view);
        };
    }
}
