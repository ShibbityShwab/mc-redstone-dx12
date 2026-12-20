package com.xgdt.dx12.config;

import java.io.*;
import java.nio.file.*;
import java.util.Properties;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * Simple config manager for the Redstone Render mod using Java Properties.
 * Stores settings in {game_dir}/config/redstonerender.properties. A pre-rebrand
 * config/gl4dx12.properties is copied once to the new name (and left untouched).
 *
 * <p><b>Shipped default profile (owner decision D2, 2026-12-14): all AMD
 * Redstone features on.</b> A fresh install writes every setting; the all-on
 * profile key set is exactly:
 * <pre>
 *   render_scale=67          # FSR 4 Quality (1.5x)
 *   hud_native=1             # HUD composited after the upscale
 *   rt_shadows=1
 *   rt_samples=4
 *   rt_sun_angle=0.267       # degrees; matches the FSR Ray Regeneration denoiser
 *   rt_denoise=1
 *   rt_hand_denoise=1
 *   rt_nrc=1
 *   amd_fg=1
 *   hdr=1                    # auto: HDR10 iff Windows HDR is on, else SDR
 *   hdr_paper_white_nits=203
 *   lod_enabled=0            # held: all-on LOD follows the batching decision
 * </pre>
 *
 * <p>Known artifacts the owner accepted when choosing all-on: Ray Regeneration
 * pop-in is unresolved, and NRC's warm dynamic parity is 37.5 dB versus the
 * 51 dB static parity. {@code lod_enabled} stays 0 because the batching /
 * instrumentation LOD depends on has not landed; turning it on is a separate
 * decision once that work is measured (see docs/OWNER-DECISIONS.md).
 *
 * <p><b>Migration semantics:</b> the loader never rewrites an existing
 * properties file, so every key it already contains wins -- including explicit
 * {@code 0}s written by an older version. Keys absent from an existing file
 * take the defaults above, and {@link #load()} uses literal fallbacks that
 * mirror the field initialisers (the config test enforces the pair).
 */
public class Dx12Config {
    private static final Logger LOGGER = LoggerFactory.getLogger("Dx12Config");
    private static final String FILE_NAME = "config/redstonerender.properties";
    /** Pre-rebrand file: migrated once by {@link #migrateLegacyConfig()}, never modified. */
    private static final String LEGACY_FILE_NAME = "config/gl4dx12.properties";

    private static final String KEY_AA_MODE = "aa_mode";
    private static final String KEY_RENDER_SCALE = "render_scale";
    private static final String KEY_UPSCALE_MODE = "upscale_mode";
    private static final String KEY_UPSCALE_SHARPNESS = "upscale_sharpness";
    private static final String KEY_FRAME_GEN = "frame_gen";
    private static final String KEY_FRAME_GEN_STRENGTH = "frame_gen_strength";
    /**
     * Retired NVIDIA NGX/DLSS and Intel XeSS keys. The AMD-only product has no controls or
     * code paths for these features any more, so the keys are not parsed: they are removed
     * from the loaded properties (see {@link #dropLegacyNvidiaKeys()}) so an old
     * {@code gl4dx12.properties} or {@code redstonerender.properties} loads without changing
     * any setting, and the next save drops them from the file.
     */
    private static final String[] LEGACY_NVIDIA_KEYS = {
        "ngx_app_id", "ngx_project_id",
        "dlss_sr", "dlss_quality", "dlss_preset", "dlss_fg", "dlss_fg_frames",
        "xess_sr", "xess_quality",
    };
    private static final String KEY_LOD_ENABLED = "lod_enabled";
    private static final String KEY_LOD_DISTANCE = "lod_distance";
    private static final String KEY_LOD_QUALITY = "lod_quality";
    private static final String KEY_LOD_CACHE = "lod_cache";
    private static final String KEY_HUD_NATIVE = "hud_native";
    private static final String KEY_RT_SHADOWS = "rt_shadows";
    private static final String KEY_RT_SHADOW_STRENGTH = "rt_shadow_strength";
    private static final String KEY_RT_DENOISE = "rt_denoise";
    /** RTX-Remix-style local block lights: 0 = off (shipped), 1 = collect block lights (scaffold). */
    private static final String KEY_RTX_LIGHTS = "rtx_lights";
    /**
     * Lighting pipeline: 0 = legacy sun-cone visibility mask (shipped default),
     * 1 = RTGI radiance mode (multi-light ray-traced direct radiance, denoised in radiance space and
     * composed linearly). Scaffolding for the RTGI rewrite; the pass itself lands next.
     */
    private static final String KEY_RT_LIGHTING = "rt_lighting";
    /**
     * Physical sky/atmosphere: 0 = vanilla sky (shipped default), 1 = replace the
     * vanilla sky with a single-scattering Rayleigh/Mie atmosphere (sun disk,
     * twilight, procedural stars) in the post-world composite path.
     */
    private static final String KEY_RTX_SKY = "rtx_sky";
    /**
     * RT water reflections: 0 = off (shipped default), 1 = one reflection ray per
     * water pixel against the chunk TLAS, writing (reflected colour, Fresnel
     * weight) for the composite. Probe phase: the pass runs and is measured, the
     * composite blend lands next.
     */
    private static final String KEY_RTX_REFLECTIONS = "rtx_reflections";
    /**
     * Opt-in DXR path-tracing prototype (Stage A): 0 = off (shipped default), 1 = dispatch the
     * four-signal path-tracing pass and show its partial preview composite. The shipped hybrid
     * stack remains unchanged while this key is 0.
     */
    private static final String KEY_RT_PATH_TRACE = "rt_path_trace";
    private static final String KEY_RT_DENOISE_PENUMBRA = "rt_denoise_penumbra";
    /**
     * REMOVED user switch, tolerated on load for one release. The shared
     * G-buffer is now an automatic internal part of the {@code rt_denoise=1}
     * path (it has no shipped-profile consumer, so it is no longer a setting).
     * An existing gl4dx12.properties may still contain {@code gbuffer=0}; it is
     * read only to be discarded (and is therefore dropped on the next save).
     * Nothing treats it as a setting.
     */
    private static final String KEY_LEGACY_GBUFFER = "gbuffer";
    private static final String KEY_RT_HAND_DENOISE = "rt_hand_denoise";
    private static final String KEY_RT_HAND_DENOISE_STRENGTH = "rt_hand_denoise_strength";
    private static final String KEY_RT_SUN_ANGLE = "rt_sun_angle";
    private static final String KEY_RT_SAMPLES = "rt_samples";
    private static final String KEY_RT_NRC = "rt_nrc";
    private static final String KEY_NRC_RES_DIV = "nrc_res_div";
    private static final String KEY_NRC_TRAIN_SAMPLES = "nrc_train_samples";
    private static final String KEY_NRC_TRAIN_EVERY = "nrc_train_every";
    private static final String KEY_NRC_HOLDOUT = "nrc_holdout";
    private static final String KEY_NRC_DEBUG_VIEW = "nrc_debug_view";
    private static final String KEY_NRC_GAIN = "nrc_gain";
    private static final String KEY_NRC_ALBEDO = "nrc_albedo";
    private static final String KEY_NRC_ROUGHNESS = "nrc_roughness";
    // GI composite (2026-12-09): in-place substitution + bilateral mask +
    // measured albedo.  See Dx12RtShadowDriver / nrc_gi.hlsl NrcGiModulate.
    private static final String KEY_NRC_GI_FRAC = "nrc_gi_frac";
    private static final String KEY_NRC_MASK_DEPTH = "nrc_mask_depth";
    private static final String KEY_NRC_MASK_NORMAL = "nrc_mask_normal";
    private static final String KEY_NRC_DISPLAY_GAMMA = "nrc_display_gamma";
    private static final String KEY_NRC_ALBEDO_PRIOR = "nrc_albedo_prior";
    // Learning-rate schedule (nrc_learning_rate / nrc_lr_*) and the scene-change
    // reset heuristic (nrc_reset_*), added 2026-12-09 for the convergence work.
    private static final String KEY_NRC_LEARNING_RATE = "nrc_learning_rate";
    private static final String KEY_NRC_LR_HALFLIFE = "nrc_lr_halflife";
    private static final String KEY_NRC_LR_FLOOR = "nrc_lr_floor";
    private static final String KEY_NRC_BBOX_SNAP = "nrc_bbox_snap";
    private static final String KEY_NRC_RESET_BBOX = "nrc_reset_bbox";
    private static final String KEY_NRC_RESET_CAMERA = "nrc_reset_camera";
    private static final String KEY_NRC_RESET_SUN = "nrc_reset_sun";
    private static final String KEY_NRC_RESET_COOLDOWN = "nrc_reset_cooldown";
    private static final String KEY_AMD_FG = "amd_fg";
    private static final String KEY_FG_INTERP_GATE_PX = "fg_interp_gate_px";
    /**
     * HDR10 presentation ({@code hdr}): 0 = off (SDR R8G8B8A8 swapchain), 1 = auto
     * (shipped default: HDR10 iff the window's monitor currently reports a
     * PQ/scRGB colour space, i.e. Windows "Use HDR" is on), 2 = force (HDR10
     * even when the monitor reports SDR; for probes / HDR displays whose Windows
     * toggle is off). The swapchain format is fixed at creation, so a change
     * takes effect on the next surface configure/rebuild.
     */
    private static final String KEY_HDR = "hdr";
    /**
     * Absolute luminance of SDR white in the HDR10 signal, nits (default 203,
     * the reference white Windows uses for SDR content on an HDR desktop).
     * The world is still SDR-authored, so this is the only luminance anchor;
     * it does not create highlight headroom.
     */
    private static final String KEY_HDR_PAPER_WHITE = "hdr_paper_white_nits";

    // ---- FFX provider tuning (F-010/F-011/F-014) --------------------------------
    // Each value is a slider position: 0 keeps the provider's own default (no
    // ffxConfigure call); 1..FFX_TUNING_POSITION_MAX maps linearly over the
    // wrapper's documented range for that key. The effect/key ordinals are the
    // dx12FfxSetProviderTuning(effect, key, value) JNI protocol.
    /** dx12FfxSetProviderTuning effect selector: FSR 4 upscaler. */
    public static final int FFX_TUNING_EFFECT_FSR4 = 0;
    /** dx12FfxSetProviderTuning effect selector: Ray Regeneration denoiser. */
    public static final int FFX_TUNING_EFFECT_RR = 1;
    /** Highest slider position; maps exactly to the key's upper bound. */
    public static final int FFX_TUNING_POSITION_MAX = 101;
    private static final String[][] FFX_TUNING_KEYS = {
        {
            "fsr4_velocity_factor",
            "fsr4_reactiveness_scale",
            "fsr4_shading_change_scale",
            "fsr4_accumulation_added_per_frame",
            "fsr4_min_disocclusion_accumulation",
        },
        {
            "rr_cross_bilateral_normal_strength",
            "rr_stability_bias",
            "rr_max_radiance",
            "rr_radiance_clip_std_k",
            "rr_gaussian_kernel_relaxation",
            "rr_disocclusion_threshold",
        },
    };
    private static final float[][] FFX_TUNING_MIN = {
        {0.0f, 0.0f, 0.0f, 0.0f, -1.0f},
        {0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f},
    };
    private static final float[][] FFX_TUNING_MAX = {
        {1.0f, 1_000_000.0f, 1_000_000.0f, 1.0f, 1.0f},
        {1.0f, 1.0f, 1_000_000.0f, 100.0f, 1.0f, 1.0f},
    };

    /** LOD è·ç¦»æ»‘å—çš„ä¸‹é™ï¼ˆåŒºå—ï¼‰ã€‚ */
    public static final int LOD_DISTANCE_MIN = 32;
    /** LOD è·ç¦»æ»‘å—çš„ä¸Šé™ï¼ˆåŒºå—ï¼‰ï¼›å–è¯¥å€¼è¡¨ç¤ºã€Œä¸é™åˆ¶ã€ï¼Œå³æ¸²æŸ“åˆ°å‡ ä½•é¢„ç®—å…è®¸çš„æœ€è¿œå¤„ã€‚ */
    public static final int LOD_DISTANCE_MAX = 1024;

    private static Dx12Config instance;
    private final Properties props = new Properties();
    private final Path configPath;
    private final Path legacyConfigPath;
    
    private int aaMode = 1; // default: FXAA
    /** å†…éƒ¨æ¸²æŸ“åˆ†è¾¨çŽ‡ç™¾åˆ†æ¯”ï¼ˆ50..100ï¼‰ã€‚100 = åŽŸç”Ÿåˆ†è¾¨çŽ‡ã€‚ */
    // D2 all-on default: 67 = FSR 4 Quality (1.5x); 100 = native 1:1.
    private int renderScale = 67;
    /** ä¸Šé‡‡æ ·æ»¤é•œï¼š0 = åŒçº¿æ€§ï¼Œ1 = CAS é”åŒ–ã€‚ */
    private int upscaleMode = 0;
    /** CAS é”åŒ–å¼ºåº¦ï¼ˆ0..100ï¼‰ã€‚ */
    private int upscaleSharpness = 60;
    /** å¸§ç”Ÿæˆå¼€å…³ï¼š0 = å…³é—­ï¼Œ1 = å¼€å¯ï¼ˆæ¯ä¸ªçœŸå®žå¸§åŽå†æ˜¾ç¤ºä¸€å¸§æ’å€¼å¸§ï¼‰ã€‚ */
    private int frameGen = 0;
    /** æ’å€¼å¸§æƒé‡ï¼ˆ0..100ï¼‰ï¼šè¶Šå¤§è¶Šé è¿‘å½“å‰çœŸå®žå¸§ã€‚ */
    private int frameGenStrength = 50;
    /**
     * LOD distant-view switch: 0 = off, 1 = on. Held at 0 in the D2 all-on
     * profile: the batching/instrumentation LOD depends on has not landed, so
     * all-on LOD follows that batching decision instead of shipping early.
     */
    private int lodEnabled = 0;
    /** LOD æ¸²æŸ“è·ç¦»ï¼ˆåŒºå—ï¼Œ{@link #LOD_DISTANCE_MIN}..{@link #LOD_DISTANCE_MAX}ï¼‰ï¼›ä¸Šé™è¡¨ç¤ºä¸é™åˆ¶ã€‚ */
    private int lodDistance = 256;
    /** LOD ç½‘æ ¼ç²¾åº¦æ¡£ä½ï¼š0 = ä½Žï¼ˆæ¯ 4 åŒºå—åˆå¹¶ï¼‰ï¼Œ1 = ä¸­ï¼ˆæ¯ 2 åŒºå—ï¼‰ï¼Œ2 = é«˜ï¼ˆæ¯åŒºå—ï¼‰ã€‚ */
    private int lodQuality = 1;
    /** LOD è§£ç æ•°æ®æŒä¹…åŒ–ç¼“å­˜å¼€å…³ï¼š0 = å…³é—­ï¼Œ1 = å¼€å¯ï¼ˆå†™å…¥å­˜æ¡£ç›®å½•ä¸‹çš„ gl4dx12_lodï¼‰ã€‚ */
    private int lodCache = 1;
    /**
     * HUD-after-upscale switch: 0 = off, 1 = on (shipped default, D2 all-on).
     * 1 = å¼€å¯ï¼ˆGUI å…ˆç”»è¿›çª—å£åŽŸç”Ÿå°ºå¯¸çš„ç‹¬ç«‹ç›®æ ‡ï¼ŒFSR æ”¾å¤§ä¸–ç•ŒåŽå†è¦†ç›–åˆæˆï¼Œ
     * æ–‡å­—/å›¾æ ‡ä¿æŒåƒç´ çº§æ¸…æ™°ï¼Œä¸è¢«æ—¶é—´è¶…åˆ†æŠ¹ç³Šï¼‰ã€‚
     */
    private int hudNative = 1;
    /**
     * Built-in ray-traced sun shadow switch: 0 = off, 1 = on (shipped default).
     *
     * <p>å¼€å¯åŽç”± {@code Dx12RtShadowDriver} é©±åŠ¨åŽŸç”Ÿ DXR ç®¡çº¿ï¼ˆæ·±åº¦é‡å»ºä¸–ç•Œä½ç½® â†’
     * å¤ªé˜³ shadow ray â†’ å¯è§æ€§çº¹ç† â†’ åœ¨ FSR ä¹‹å‰è°ƒåˆ¶ä¸–ç•Œé¢œè‰²ï¼‰ï¼Œ**ä¸éœ€è¦å…‰å½±åŒ…**ã€‚
     * å…³é—­æ—¶ {@code Dx12RtScene.enabled} ä¿æŒ falseï¼šåŒºå—å‡ ä½•ä¸ä¸Šä¼ ã€ä¸å»º
     * BLAS/TLASã€ä¸ dispatchã€ä¸åˆ†é…ä»»ä½• RT çº¹ç†ï¼Œå‘½ä»¤æµä¸Žæœªå®žçŽ°è¯¥åŠŸèƒ½æ—¶å®Œå…¨ä¸€è‡´ã€‚
     */
    private int rtShadows = 1;
    /**
     * é˜´å½±å¼ºåº¦ï¼ˆ0..100ï¼‰ï¼šé˜´å½±å¤„æœ€å¤šæŠŠåƒç´ äº®åº¦åŽ‹åˆ° (100 - strength)%ã€‚
     * ç”±äºŽæ²¡æœ‰ G-Bufferï¼Œæ— æ³•æŠŠå¤ªé˜³ç›´å°„ä¸ŽçŽ¯å¢ƒå…‰åˆ†ç¦»ï¼Œè¿™é‡Œç”¨å›ºå®šæ¯”ä¾‹è¿‘ä¼¼
     * "å¤ªé˜³ç›´å°„å åƒç´ äº®åº¦çš„æ¯”ä¾‹"ã€‚0 = åªåšå¯è§æ€§è®¡ç®—ã€ç”»é¢ä¸å˜ï¼ˆè°ƒè¯•ç”¨ï¼‰ã€‚
     */
    private int rtShadowStrength = 55;
    /**
     * AMD FSR Ray Regeneration (FSR SDK 2.4 denoiser) toggle: 0 = off (opt-out),
     * 1 = run the raw DXR sun-visibility mask through the ML denoiser before the
     * composite (shipped default, D2 all-on).
     *
     * <p>Only meaningful together with {@code rt_shadows=1}: with
     * {@code rt_shadows=0} no RT work happens at all, including this pass.
     * When 0 the raw-mask composite is used and the command stream is
     * byte-identical to the pre-denoiser path.
     */
    private int rtDenoise = 1;
    /** RTX-Remix-style local block lights collector (0 = off). Scaffold for the Remix port phase 1. */
    private int rtxLights = 0;
    /** Lighting pipeline selector: 0 = legacy sun-cone mask (default), 1 = RTGI radiance mode. */
    private int rtLighting = 0;
    /** Physical sky/atmosphere replacement: 0 = vanilla sky (default), 1 = rtx_sky model. */
    private int rtxSky = 0;
    /** RT water reflections: 0 = off (default), 1 = trace reflection rays for water pixels. */
    private int rtxReflections = 0;
    /** Opt-in DXR path-tracing prototype: 0 = off (default), 1 = dispatch + partial preview. */
    private int rtPathTrace = 0;
    /**
     * Radius, in tenths of a render pixel, of the legacy dithered disk tap
     * applied to the sun-visibility mask before denoising.
     *
     * <p>The raygen now traces a real sun CONE, so the mask is already
     * stochastic and its penumbra is physically sized (distance * tan(sun
     * angle)); the fixed-pixel dither that used to fake that is redundant.
     * Default 0 = no dither, feed the RT noise to the denoiser as-is.
     * {@code >0} restores the legacy fixed-radius dither (used for A/B and as a
     * fallback when the authored shader could not be compiled).
     */
    private int rtDenoisePenumbra = 0;
    // (The former `gbuffer` user switch lived here. It is gone: the shared
    // G-buffer is built automatically when rt_denoise=1 needs it. See
    // KEY_LEGACY_GBUFFER for the one-release load compatibility shim.)
    /**
     * Classical ("hand") spatiotemporal denoiser for the RT shadow visibility
     * signal, running BEFORE AMD FSR Ray Regeneration: 0 = off (opt-out),
     * 1 = on (shipped default, D2 all-on).
     *
     * <p>The canonical FSR chain is {@code ray samples -> hand denoiser -> FSR
     * Radiance Caching -> FSR Ray Regeneration -> FSR Upscaling -> FSR Frame
     * Generation}. Every other stage was implemented; this one was missing, so
     * 2-spp ray noise went straight into AMD's ML denoiser.
     *
     * <p>It is a cross-bilateral spatial pass (weights from depth and the
     * depth-derived surface normal, never from the signal, so a penumbra on one
     * surface is averaged while edges between different surfaces are kept)
     * followed by a temporal pass that reprojects with the existing camera
     * motion vectors and rejects history through the standard TAA neighbourhood
     * clamp. Its output feeds Ray Regeneration's signal input when
     * {@code rt_denoise=1}, and is composited directly when {@code rt_denoise=0}
     * so the filter can be compared against raw on its own.
     *
     * <p>Only meaningful together with {@code rt_shadows=1}. When 0 the module
     * is never entered: no GPU resources, no dispatches, no log lines.
     */
    private int rtHandDenoise = 1;
    /**
     * Hand denoiser strength (0..100, default 60). Drives both the spatial tap
     * radius ({@code >=70} -> 5x5, else 3x3) and the maximum history weight
     * ({@code 0.50 + 0.45 * strength/100}, i.e. 0.77 at the default).
     *
     * <p>Measured at 1286x723, 2 spp, on a fixed pose: the penumbra signal
     * stdev drops from 0.3367 (raw) to 0.0757 with Ray Regeneration on top of
     * it reaching 0.0375, versus 0.1655 when the ML denoiser is fed the raw
     * mask. Higher values trade responsiveness for stability.
     */
    private int rtHandDenoiseStrength = 60;

    /**
     * AMD FidelityFX Radiance Caching (NRC 0.9.0) GI sampling loop.
     * 0 = off (opt-out: zero allocations, zero dispatches, zero new log lines),
     * 1 = on (shipped default, D2 all-on).
     *
     * <p>Depends on {@code rt_shadows=1}: the NRC radiance rays traverse the
     * existing chunk TLAS, and only the built-in shadow driver builds one.
     */
    private int rtNrc = 1;
    /** Sample grid: one sample per N x N render pixels (2 = quarter resolution). */
    private int nrcResDiv = 2;
    /** Training samples traced per training frame. */
    private int nrcTrainSamples = 2048;
    /** Frames between TRAINING dispatches (1 = every frame). */
    private int nrcTrainEvery = 1;
    /** Held-out samples: never trained on, used only to measure prediction error. */
    private int nrcHoldout = 256;
    /** Debug view: 0 = composite, 1..7 = prediction / albedo / mask / raw / term / normal / visibility. */
    private int nrcDebugView = 0;
    /**
     * Composite blend, percent (100 = the calibrated composite, 0 = the image
     * exactly as it would be without GI, 200 = twice the calibrated amount).
     *
     * <p>This is NOT the old "indirect gain multiplier". The prediction is
     * converted into scene units by a ratio MEASURED on the GPU every frame (see
     * {@code NrcGiCalib}), so at 100 the mean of the light the composite adds
     * equals the mean of the light it removes: the term changes where light
     * lands, not how bright the frame is. That is what makes a 0..200 sweep
     * meaningful instead of a brightness ramp.
     */
    private int nrcGain = 100;
    /**
     * Fraction of the image's energy the GI term replaces, percent.
     *
     * <p>The composite is {@code out = scene*(1-frac*gain*mask) + pred*albedo*gain*mask},
     * i.e. the prediction is applied IN PLACE OF a fraction of the existing
     * (mostly flat, baked) lighting instead of on top of it. 0 disables the
     * whole term. 35% is the starting point; the verdict run sweeps it.
     */
    private int nrcGiFrac = 35;
    /**
     * Bilateral-upsample relative depth tolerance, percent (6 = 6% of the view
     * distance). A quarter-res prediction footprint that straddles a larger
     * depth difference than this is dropped, which removes the bilinear bleed
     * across cloud / horizon / object silhouettes.
     */
    private int nrcMaskDepth = 6;
    /** Bilateral-upsample normal threshold, percent of dot(n_cell, n_pixel). */
    private int nrcMaskNormal = 75;
    /**
     * Gamma of the colour target, percent (220 = 2.2). The world colour is
     * RGBA8_UNORM and the game's own shaders encode it, so the composite inverts
     * this, adds the GI term in linear light and re-encodes. Set 100 to switch
     * the linearisation off (the addition then happens in display space, which
     * is the wrong thing -- kept only so the assumption can be tested).
     */
    private int nrcDisplayGamma = 220;
    /** Mean albedo the illuminant calibration targets, percent (45 = 0.45). */
    private int nrcAlbedoPrior = 45;
    /** Diffuse albedo handed to the network, percent (60 = 0.6 constant). */
    private int nrcAlbedo = 60;
    /** Perceptual roughness handed to the network, percent (90 = 0.9 constant). */
    private int nrcRoughness = 90;
    /**
     * Learning rate pushed with {@code FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE}.
     * {@code 0} keeps the provider's own rate (the do-nothing setting); any
     * positive value overrides it. AMD's reference RenderManager.cpp ships
     * {@code 0.002}, which is the default here.
     */
    private float nrcLearningRate = 0.002f;
    /**
     * Exponential decay of the learning rate with the number of TRAINING frames
     * since the last cache reset: after this many training frames the rate is
     * halved. {@code 0} = constant rate (AMD's reference behaviour).
     */
    private int nrcLrHalfLife = 0;
    /** Floor of the decay, percent of {@code nrc_learning_rate} (5 = 5%). */
    private int nrcLrFloor = 5;
    /**
     * Quantise the scene normalisation box OUTWARD to this many blocks. The
     * normalisation box is part of the network's input encoding, so a box that
     * follows the loaded set re-encodes the whole world whenever a chunk
     * arrives; quantised, a standing player's encoding is bit-identical from
     * frame to frame. {@code 0} = off (the previous behaviour).
     */
    private int nrcBboxSnap = 64;
    /**
     * Reset the cache when a scene change moves any position's normalised input
     * by more than this (0.05 = 5% of the box). Catches chunk streaming across
     * a quantisation boundary, a dimension change, and far teleports.
     */
    private float nrcResetBbox = 0.05f;
    /** Reset the cache when the camera translates more than this in one frame (blocks). */
    private float nrcResetCamera = 16.0f;
    /** Reset the cache when the sun direction jumps more than this in one frame (degrees). */
    private float nrcResetSun = 5.0f;
    /** Minimum number of frames between two resets. */
    private int nrcResetCooldown = 30;
    /**
     * Sun angular radius, in degrees, for the runtime-compiled ray-generation
     * library ({@code rt_sun_angle}).
     *
     * <p>The raygen samples N rays uniformly inside a cone of this half-angle
     * around the sun direction, so the penumbra half-width on a receiver is
     * {@code distance * tan(angle)}: it grows with occluder distance instead of
     * being a fixed pixel radius.
     *
     * <p><b>P0 reconciliation (2026-12-09):</b> this MUST equal the angular radius the
     * FSR Ray Regeneration denoiser is told ({@code fsr_ray_regeneration.h:66},
     * 0.00465 rad = <b>0.267 deg</b>, the physically correct solar radius). The two used to
     * disagree by 5.6x — the raygen integrated a 1.5 deg cone while the denoiser was asked to
     * generate a 0.267 deg penumbra from it, so the mask was 5.6x too soft and the denoiser
     * could only smear it further. 0.267 deg is the physical value; the default now matches it.
     * {@code 0} collapses the cone and restores a hard point-sun shadow.
     */
    private float rtSunAngle = 0.267f;
    /**
     * Rays per pixel for the sun-cone raygen ({@code rt_samples}, clamped
     * 1..8, default 4). Samples rotate per pixel (interleaved gradient noise)
     * and per frame (R2 sequence), so the denoiser integrates the rest.
     */
    private int rtSamples = 4;
    /**
     * AMD FSR Frame Generation 4.0.2 (ffx-api swapchain variant) switch:
     * 0 = off (opt-out): no FG DLL loaded, swapchain untouched, presentation
     * path unchanged;
     * 1 = å¼€å¯ï¼ˆåŽŸç”Ÿä¾§æŠŠ swapchain æ¢æˆ FFX FrameInterpolationSwapchainï¼Œ
     * æ¯å¸§å–‚æ·±åº¦/è¿åŠ¨çŸ¢é‡/ç›¸æœºï¼Œç”± FG ç”Ÿæˆæ’å€¼å¸§å¹¶åˆæˆ HUD uiResourceï¼‰ã€‚
     */
    private int amdFg = 1;

    /**
     * 运动闸门阈值（像素）：逐帧相机位移 >= 该值时**不生成插值帧**，只呈现真实帧。
     * 用来消除"移动很快时生成帧上的阴影/边缘鬼影"；0 = 关闭（默认，与既有行为一致）。
     */
    private int fgInterpGatePx = 0;

    /** HDR10 presentation mode: 1 = auto (shipped), 0 = off, 2 = force. See {@link #KEY_HDR}. */
    private int hdr = 1;
    /** SDR white in the HDR10 signal, nits (203 = Windows SDR reference white). */
    private int hdrPaperWhiteNits = 203;
    /** Slider positions for the FFX provider tuning keys; 0 = provider default. */
    private final int[][] ffxTuning = {
        new int[FFX_TUNING_KEYS[0].length],
        new int[FFX_TUNING_KEYS[1].length],
    };


    private Dx12Config() {
        Path gameDir = Path.of(System.getProperty("user.dir"));
        configPath = gameDir.resolve(FILE_NAME);
        legacyConfigPath = gameDir.resolve(LEGACY_FILE_NAME);
        load();
    }

    public static Dx12Config getInstance() {
        if (instance == null) {
            instance = new Dx12Config();
        }
        return instance;
    }

    public int getAaMode() { return aaMode; }
    
    public void setAaMode(int mode) {
        this.aaMode = mode;
        props.setProperty(KEY_AA_MODE, String.valueOf(mode));
        save();
    }

    public int getRenderScale() { return renderScale; }

    public void setRenderScale(int scale) {
        this.renderScale = Math.max(50, Math.min(100, scale));
        props.setProperty(KEY_RENDER_SCALE, String.valueOf(this.renderScale));
        save();
        // Keep the FSR 4 quality preset in sync with the real render ratio (bench entrypoint
        // and any other non-UI caller changes this directly).
        try {
            com.xgdt.dx12.dx12.Dx12Backend.pushFsr4Config();
        } catch (Throwable ignored) {
            // backend not initialised yet (config load); Dx12Backend.init pushes it later
        }
    }

    public int getUpscaleMode() { return upscaleMode; }

    public void setUpscaleMode(int mode) {
        this.upscaleMode = mode == 1 ? 1 : 0;
        props.setProperty(KEY_UPSCALE_MODE, String.valueOf(this.upscaleMode));
        save();
    }

    public int getUpscaleSharpness() { return upscaleSharpness; }

    public void setUpscaleSharpness(int sharpness) {
        this.upscaleSharpness = Math.max(0, Math.min(100, sharpness));
        props.setProperty(KEY_UPSCALE_SHARPNESS, String.valueOf(this.upscaleSharpness));
        save();
    }

    public int getFrameGen() { return frameGen; }

    public void setFrameGen(int enabled) {
        this.frameGen = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_FRAME_GEN, String.valueOf(this.frameGen));
        save();
    }

    public int getFrameGenStrength() { return frameGenStrength; }

    public void setFrameGenStrength(int strength) {
        this.frameGenStrength = Math.max(0, Math.min(100, strength));
        props.setProperty(KEY_FRAME_GEN_STRENGTH, String.valueOf(this.frameGenStrength));
        save();
    }

    public int getLodEnabled() { return lodEnabled; }

    public void setLodEnabled(int enabled) {
        this.lodEnabled = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_LOD_ENABLED, String.valueOf(this.lodEnabled));
        save();
    }

    public int getLodDistance() { return lodDistance; }

    public void setLodDistance(int distance) {
        this.lodDistance = Math.max(LOD_DISTANCE_MIN, Math.min(LOD_DISTANCE_MAX, distance));
        props.setProperty(KEY_LOD_DISTANCE, String.valueOf(this.lodDistance));
        save();
    }

    public int getLodQuality() { return lodQuality; }

    public void setLodQuality(int quality) {
        this.lodQuality = Math.max(0, Math.min(2, quality));
        props.setProperty(KEY_LOD_QUALITY, String.valueOf(this.lodQuality));
        save();
    }

    public int getLodCache() { return lodCache; }

    public void setLodCache(int enabled) {
        this.lodCache = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_LOD_CACHE, String.valueOf(this.lodCache));
        save();
    }

    /** HUD-after-upscale enabled (shipped default 1). */
    public int getHudNative() { return hudNative; }

    public void setHudNative(int enabled) {
        this.hudNative = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_HUD_NATIVE, String.valueOf(this.hudNative));
        save();
    }

    /** GUI æ˜¯å¦åº”æ¸²æŸ“åˆ°çª—å£åŽŸç”Ÿå°ºå¯¸çš„ç‹¬ç«‹ç›®æ ‡ï¼ˆHUD-after-upscale ç”Ÿæ•ˆï¼‰ã€‚ */
    public boolean isHudNativeActive() {
        return this.hudNative == 1;
    }

    /** Built-in RT sun shadows enabled (shipped default 1). */
    public int getRtShadows() { return rtShadows; }

    public void setRtShadows(int enabled) {
        this.rtShadows = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RT_SHADOWS, String.valueOf(this.rtShadows));
        save();
    }

    /** é˜´å½±å¼ºåº¦ç™¾åˆ†æ¯”ï¼ˆ0..100ï¼‰ï¼šé˜´å½±å¤„äº®åº¦ä¿ç•™ (100 - value)%ã€‚ */
    public int getRtShadowStrength() { return rtShadowStrength; }

    public void setRtShadowStrength(int strength) {
        this.rtShadowStrength = Math.max(0, Math.min(100, strength));
        props.setProperty(KEY_RT_SHADOW_STRENGTH, String.valueOf(this.rtShadowStrength));
        save();
    }

    /** æœ¬å¸§æ˜¯å¦åº”å½“æ‰§è¡Œå†…ç½®å…‰è¿½é˜´å½±ï¼ˆæ¯å¸§åªè¯»å­—æ®µï¼Œæ—  IOï¼‰ã€‚ */
    public boolean isRtShadowActive() {
        return this.rtShadows == 1;
    }

    /** é˜´å½±å¼ºåº¦å½’ä¸€åŒ–åˆ° 0..1ï¼ˆåˆæˆ pass çš„ PassParams.xï¼‰ã€‚ */
    public float rtShadowStrength01() {
        return this.rtShadowStrength / 100.0f;
    }

    /** AMD FSR Ray Regeneration enabled (shipped default 1). */
    public int getRtDenoise() { return rtDenoise; }

    public void setRtDenoise(int enabled) {
        this.rtDenoise = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RT_DENOISE, String.valueOf(this.rtDenoise));
        save();
    }

    /** RTX-Remix-style local block lights (0 = off). Phase 1 of the Remix port. */
    public int getRtxLights() { return rtxLights; }

    public void setRtxLights(int enabled) {
        this.rtxLights = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RTX_LIGHTS, String.valueOf(this.rtxLights));
        save();
    }

    /** Lighting pipeline: 0 = legacy sun-cone mask, 1 = RTGI radiance mode. */
    public int getRtLighting() { return rtLighting; }

    public void setRtLighting(int mode) {
        this.rtLighting = mode == 1 ? 1 : 0;
        props.setProperty(KEY_RT_LIGHTING, String.valueOf(this.rtLighting));
        save();
    }

    /** Physical sky/atmosphere replacement (0 = vanilla sky, 1 = rtx_sky model). */
    public int getRtxSky() { return rtxSky; }

    public void setRtxSky(int enabled) {
        this.rtxSky = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RTX_SKY, String.valueOf(this.rtxSky));
        save();
    }

    /** RT water reflections (0 = off, 1 = trace reflection rays for water pixels). */
    public int getRtxReflections() { return rtxReflections; }

    public void setRtxReflections(int enabled) {
        this.rtxReflections = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RTX_REFLECTIONS, String.valueOf(this.rtxReflections));
        save();
    }

    /** Opt-in DXR path-tracing prototype: 0 = off (default), 1 = dispatch + partial preview. */
    public int getRtPathTrace() { return rtPathTrace; }

    public void setRtPathTrace(int enabled) {
        this.rtPathTrace = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RT_PATH_TRACE, String.valueOf(this.rtPathTrace));
        save();
    }

    /** åŠå½±æŠ–åŠ¨åŠå¾„ï¼ˆå•ä½ï¼š0.1 æ¸²æŸ“åƒç´ ï¼›0 = å…³é—­æŠ–åŠ¨ï¼Œç›´æŽ¥ç”¨å…‰è¿½è‡ªèº«çš„å™ªå£°ï¼‰ã€‚ */
    public int getRtDenoisePenumbra() { return rtDenoisePenumbra; }

    /** å¤ªé˜³è§’åŠå¾„ï¼ˆåº¦ï¼‰ï¼šåœ†é”¥è½¯é˜´å½±çš„åŠå½±åŠå®½ = è·ç¦» * tan(è¯¥å€¼)ã€‚ */
    public float getRtSunAngle() { return rtSunAngle; }

    public void setRtSunAngle(float degrees) {
        float value = degrees;
        if (!(value >= 0.0f)) {
            value = 0.0f;   // NaN ä¹Ÿèµ°è¿™é‡Œ
        }
        this.rtSunAngle = Math.min(45.0f, value);
        props.setProperty(KEY_RT_SUN_ANGLE, String.valueOf(this.rtSunAngle));
        save();
    }

    /** æ¯åƒç´ å¤ªé˜³åœ†é”¥é‡‡æ ·æ•°ï¼ˆ1..8ï¼‰ã€‚ */
    public int getRtSamples() { return rtSamples; }

    public void setRtSamples(int samples) {
        this.rtSamples = Math.max(1, Math.min(8, samples));
        props.setProperty(KEY_RT_SAMPLES, String.valueOf(this.rtSamples));
        save();
    }

    /** AMD FSR Frame Generation enabled (shipped default 1). */
    public int getAmdFg() { return amdFg; }

    public void setAmdFg(int enabled) {
        this.amdFg = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_AMD_FG, String.valueOf(this.amdFg));
        save();
    }

    /** amd_fg=1 ä¸”è¿è¡Œæ—¶ç¡®å®žæŽ¥ç®¡æˆåŠŸæ—¶ï¼Œå¸§ç”Ÿæˆæ˜¯å¦ç”Ÿæ•ˆç”±åŽŸç”Ÿä¾§çŠ¶æ€å†³å®šã€‚ */
    public boolean isAmdFgEnabled() {
        return this.amdFg == 1;
    }

    /** 运动闸门阈值（像素，0..512，0 = 关闭）：>= 该值时不生成插值帧。 */
    public int getFgInterpGatePx() { return fgInterpGatePx; }
    public void setFgInterpGatePx(int px) {
        this.fgInterpGatePx = Math.max(0, Math.min(512, px));
        props.setProperty(KEY_FG_INTERP_GATE_PX, String.valueOf(this.fgInterpGatePx));
        save();
    }

    /**
     * HDR10 presentation mode: 0 = off (opt-out), 1 = auto (shipped default:
     * HDR10 only when Windows HDR is on for the window's monitor), 2 = force.
     */
    public int getHdr() { return hdr; }

    public void setHdr(int mode) {
        this.hdr = Math.max(0, Math.min(2, mode));
        props.setProperty(KEY_HDR, String.valueOf(this.hdr));
        save();
        // Push immediately: the native side re-decides the swapchain format on the
        // next configure/rebuild, and the settings screen re-opens the world.
        try {
            com.xgdt.dx12.dx12.Dx12Backend.pushHdrConfig();
        } catch (Throwable ignored) {
            // backend not initialised yet; Dx12Backend.createDevice pushes it later
        }
    }

    /** SDR white luminance for HDR10 output, nits (80..2000, default 203). */
    public int getHdrPaperWhiteNits() { return hdrPaperWhiteNits; }

    public void setHdrPaperWhiteNits(int nits) {
        this.hdrPaperWhiteNits = Math.max(80, Math.min(2000, nits));
        props.setProperty(KEY_HDR_PAPER_WHITE, String.valueOf(this.hdrPaperWhiteNits));
        save();
        try {
            com.xgdt.dx12.dx12.Dx12Backend.pushHdrConfig();
        } catch (Throwable ignored) {
        }
    }

    // ---- FFX provider tuning ----------------------------------------------------

    /** Number of single-float provider tuning keys for one effect selector. */
    public static int ffxTuningKeyCount(int effect) {
        if (effect < 0 || effect >= FFX_TUNING_KEYS.length) {
            return 0;
        }
        return FFX_TUNING_KEYS[effect].length;
    }

    /** Translation key stem ("options.redstonerender.<config_key>") for one tuning control. */
    public static String ffxTuningTranslationKey(int effect, int key) {
        if (effect < 0 || effect >= FFX_TUNING_KEYS.length
            || key < 0 || key >= FFX_TUNING_KEYS[effect].length) {
            throw new IllegalArgumentException("unknown FFX tuning key " + effect + "/" + key);
        }
        return "options.redstonerender." + FFX_TUNING_KEYS[effect][key];
    }

    /**
     * Slider position (0..101) to wrapper value. Position 0 has no value (the
     * provider default is kept); position 1 is the key's lower bound and
     * position 101 its upper bound. All ranges are the wrapper's documented
     * finite bounds, identical to provider_tuning.rs on the native side.
     */
    public static float ffxTuningValueAt(int effect, int key, int position) {
        if (effect < 0 || effect >= FFX_TUNING_KEYS.length
            || key < 0 || key >= FFX_TUNING_KEYS[effect].length) {
            return Float.NaN;
        }
        if (position <= 0) {
            return Float.NaN;
        }
        int p = Math.min(FFX_TUNING_POSITION_MAX, position);
        float low = FFX_TUNING_MIN[effect][key];
        float high = FFX_TUNING_MAX[effect][key];
        return low + (high - low) * ((p - 1) / (float) (FFX_TUNING_POSITION_MAX - 1));
    }

    /** Current slider position for one tuning key (0 = provider default). */
    public int getFfxTuningPosition(int effect, int key) {
        if (effect < 0 || effect >= ffxTuning.length
            || key < 0 || key >= ffxTuning[effect].length) {
            return 0;
        }
        return ffxTuning[effect][key];
    }

    /**
     * Current override value for one tuning key, or {@code Float.NaN} when the
     * slider is at "provider default" (the native side treats NaN as "clear
     * this override and make no ffxConfigure call").
     */
    public float getFfxTuningValue(int effect, int key) {
        return ffxTuningValueAt(effect, key, getFfxTuningPosition(effect, key));
    }

    /**
     * Set one tuning slider, clamp to 0..101, and persist. The settings screen
     * calls {@code Dx12Backend.pushFfxProviderTuning()} afterwards (and backend
     * init pushes the whole table), so a headless config edit does not load
     * native code as a side effect.
     */
    public void setFfxTuningPosition(int effect, int key, int position) {
        if (effect < 0 || effect >= ffxTuning.length
            || key < 0 || key >= ffxTuning[effect].length) {
            throw new IllegalArgumentException("unknown FFX tuning key " + effect + "/" + key);
        }
        int clamped = Math.max(0, Math.min(FFX_TUNING_POSITION_MAX, position));
        ffxTuning[effect][key] = clamped;
        props.setProperty(FFX_TUNING_KEYS[effect][key], String.valueOf(clamped));
        save();
    }

    public void setRtDenoisePenumbra(int tenths) {
        this.rtDenoisePenumbra = Math.max(0, Math.min(200, tenths));
        props.setProperty(KEY_RT_DENOISE_PENUMBRA,
            String.valueOf(this.rtDenoisePenumbra));
        save();
    }

    /** 手写降噪器开关（rt_hand_denoise，出厂默认 1 = 开启；0 = 关闭）。 */
    public int getRtHandDenoise() { return rtHandDenoise; }

    public void setRtHandDenoise(int enabled) {
        this.rtHandDenoise = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RT_HAND_DENOISE, String.valueOf(this.rtHandDenoise));
        save();
    }

    /** 手写降噪器强度（0..100，默认 60）：同时决定空间半径与最大历史权重。 */
    public int getRtHandDenoiseStrength() { return rtHandDenoiseStrength; }

    public void setRtHandDenoiseStrength(int strength) {
        this.rtHandDenoiseStrength = Math.max(0, Math.min(100, strength));
        props.setProperty(KEY_RT_HAND_DENOISE_STRENGTH,
            String.valueOf(this.rtHandDenoiseStrength));
        save();
    }

    /**
     * 手写降噪器是否实际生效：必须同时满足 {@code rt_shadows=1} 与
     * {@code rt_hand_denoise=1}。{@code rt_denoise} 不影响它 —— 关掉 ML 降噪时
     * 正好可以单独比较"只有手写滤波"与"原始掩码"。
     */
    public boolean isRtHandDenoiseActive() {
        return this.rtShadows == 1 && this.rtHandDenoise == 1;
    }

    /**
     * é™å™ªæ˜¯å¦å®žé™…ç”Ÿæ•ˆï¼šå¿…é¡»åŒæ—¶æ»¡è¶³ {@code rt_shadows=1} ä¸Ž {@code rt_denoise=1}ã€‚
     * {@code rt_shadows=0} æ—¶å®Œå…¨æ²¡æœ‰å…‰è¿½å·¥ä½œï¼ŒåŒ…æ‹¬æœ¬ passã€‚
     */
    public boolean isRtDenoiseActive() {
        return this.rtShadows == 1 && this.rtDenoise == 1;
    }

    // ------------------------------------------------------------------
    // NRC GI sampling loop (see nrc_gi.h / NRC-RESEARCH.md)
    // ------------------------------------------------------------------

    /** NRC is only effective with both {@code rt_shadows=1} and {@code rt_nrc=1}. */
    public boolean isRtNrcActive() {
        return this.rtShadows == 1 && this.rtNrc == 1;
    }

    public int getRtNrc() { return rtNrc; }

    public void setRtNrc(int enabled) {
        this.rtNrc = enabled == 1 ? 1 : 0;
        props.setProperty(KEY_RT_NRC, String.valueOf(this.rtNrc));
        save();
    }

    /** Diagnostics only: the properties file the DX12_NRC_LIVE poller reads. */
    public java.nio.file.Path configPathForDiagnostics() {
        return this.configPath;
    }

    public int getNrcResDiv() { return nrcResDiv; }
    public int getNrcTrainSamples() { return nrcTrainSamples; }
    public int getNrcTrainEvery() { return nrcTrainEvery; }
    public int getNrcHoldout() { return nrcHoldout; }
    public int getNrcDebugView() { return nrcDebugView; }

    /**
     * Debug view selector: 0 = composite, 1..7 = prediction / albedo / mask / raw /
     * term / normal / visibility.
     *
     * <p>This used to clamp with {@code on == 1 ? 1 : 0}, i.e. every view above 1
     * collapsed to 1 — the settings screen needs the full 0..7 range, and
     * {@link #load()} always accepted 0..7, so the setter now matches the loader.
     */
    public void setNrcDebugView(int view) {
        this.nrcDebugView = Math.max(0, Math.min(9, view));   // 8 = sky probe, 9 = local block lights
        props.setProperty(KEY_NRC_DEBUG_VIEW, String.valueOf(this.nrcDebugView));
        save();
    }

    /** Composite blend (0 = untouched image, 1 = calibrated composite). */
    public float nrcGain01() { return this.nrcGain / 100.0f; }

    /** Fraction of the image's energy the GI term replaces (0..1). */
    public float nrcGiFrac01() { return this.nrcGiFrac / 100.0f; }

    /** Bilateral-upsample relative depth tolerance (0..1). */
    public float nrcMaskDepth01() { return this.nrcMaskDepth / 100.0f; }

    /** Bilateral-upsample normal threshold as a dot product (0..1). */
    public float nrcMaskNormal01() { return this.nrcMaskNormal / 100.0f; }

    /** Gamma of the colour target (1 = no linearisation). */
    public float nrcDisplayGamma() { return Math.max(1.0f, this.nrcDisplayGamma / 100.0f); }

    /** Mean albedo the illuminant calibration targets (0..1). */
    public float nrcAlbedoPrior01() { return this.nrcAlbedoPrior / 100.0f; }

    /** Constant diffuse albedo handed to the network (0..1). */
    public float nrcAlbedo01() { return this.nrcAlbedo / 100.0f; }

    /** Constant perceptual roughness handed to the network (0..1). */
    public float nrcRoughness01() { return this.nrcRoughness / 100.0f; }

    // ---- learning-rate schedule + scene-change reset (2026-12-09) -------

    /** Base learning rate; 0 = keep the provider's own rate. */
    public float getNrcLearningRate() { return nrcLearningRate; }

    /** Training frames per halving of the rate; 0 = constant. */
    public int getNrcLrHalfLife() { return nrcLrHalfLife; }

    /** Lowest fraction of the base rate during the decay (0..1). */
    public float nrcLrFloor01() { return nrcLrFloor / 100.0f; }

    /** Normalisation-box quantisation in blocks; 0 = off. */
    public int getNrcBboxSnap() { return nrcBboxSnap; }

    /** Box-change threshold that resets the cache (normalised input units). */
    public float getNrcResetBbox() { return nrcResetBbox; }

    /** Camera translation threshold that resets the cache (blocks/frame). */
    public float getNrcResetCamera() { return nrcResetCamera; }

    /** One-frame sun-direction jump that resets the cache (degrees). */
    public float getNrcResetSun() { return nrcResetSun; }

    /** Minimum frames between two resets. */
    public int getNrcResetCooldown() { return nrcResetCooldown; }

    // ------------------------------------------------------------------
    // Setters used by the in-game Redstone Render settings screen. The NRC knobs
    // above only had getters, so the UI could not persist them back to
    // config/redstonerender.properties. Every setter mirrors the clamp load() applies,
    // so a value written here is read back identically on the next launch.
    // ------------------------------------------------------------------

    public void setNrcResDiv(int div) {
        this.nrcResDiv = Math.max(1, Math.min(32, div));
        props.setProperty(KEY_NRC_RES_DIV, String.valueOf(this.nrcResDiv));
        save();
    }

    public void setNrcTrainEvery(int every) {
        this.nrcTrainEvery = Math.max(1, Math.min(64, every));
        props.setProperty(KEY_NRC_TRAIN_EVERY, String.valueOf(this.nrcTrainEvery));
        save();
    }

    public void setNrcGain(int gain) {
        this.nrcGain = Math.max(0, Math.min(400, gain));
        props.setProperty(KEY_NRC_GAIN, String.valueOf(this.nrcGain));
        save();
    }

    public void setNrcGiFrac(int frac) {
        this.nrcGiFrac = Math.max(0, Math.min(100, frac));
        props.setProperty(KEY_NRC_GI_FRAC, String.valueOf(this.nrcGiFrac));
        save();
    }

    public void setNrcMaskDepth(int percent) {
        this.nrcMaskDepth = Math.max(0, Math.min(100, percent));
        props.setProperty(KEY_NRC_MASK_DEPTH, String.valueOf(this.nrcMaskDepth));
        save();
    }

    public void setNrcMaskNormal(int percent) {
        this.nrcMaskNormal = Math.max(0, Math.min(100, percent));
        props.setProperty(KEY_NRC_MASK_NORMAL, String.valueOf(this.nrcMaskNormal));
        save();
    }

    public void setNrcDisplayGamma(int percent) {
        this.nrcDisplayGamma = Math.max(100, Math.min(300, percent));
        props.setProperty(KEY_NRC_DISPLAY_GAMMA, String.valueOf(this.nrcDisplayGamma));
        save();
    }

    public void setNrcAlbedoPrior(int percent) {
        this.nrcAlbedoPrior = Math.max(2, Math.min(100, percent));
        props.setProperty(KEY_NRC_ALBEDO_PRIOR, String.valueOf(this.nrcAlbedoPrior));
        save();
    }

    public void setNrcLearningRate(float rate) {
        float value = rate;
        if (!(value >= 0.0f)) {
            value = 0.0f;   // NaN also lands here
        }
        this.nrcLearningRate = Math.min(1.0f, value);
        props.setProperty(KEY_NRC_LEARNING_RATE, String.valueOf(this.nrcLearningRate));
        save();
    }

    public void setNrcBboxSnap(int blocks) {
        this.nrcBboxSnap = Math.max(0, Math.min(4096, blocks));
        props.setProperty(KEY_NRC_BBOX_SNAP, String.valueOf(this.nrcBboxSnap));
        save();
    }

    /** LOD æ˜¯å¦åº”å½“ç”Ÿæ•ˆï¼ˆå¼€å…³æ‰“å¼€å³ç”Ÿæ•ˆï¼Œå®žé™…å¯è§æ€§ç”±è§†è·å·®å†³å®šï¼‰ã€‚ */
    public boolean isLodActive() {
        return this.lodEnabled == 1;
    }

    /**
     * Effective internal render scale, in percent. This is exactly {@code render_scale}; the
     * removed DLSS/XeSS quality presets no longer override it. An old properties file that
     * still stores {@code dlss_sr} / {@code xess_sr} is ignored (see
     * {@link #LEGACY_NVIDIA_KEYS}).
     */
    public int getEffectiveRenderScale() {
        return this.renderScale;
    }

    public boolean isCustomFrameGenActive() {
        // The built-in interpolator (frame_gen) is the product's only frame-generation switch.
        return this.frameGen == 1;
    }

    /**
     * One-time migration from the pre-rebrand properties file. The old file is
     * copied byte-for-byte so comments, ordering, value escapes and every unknown
     * key survive, and it is left untouched; only the new file is read and written
     * from then on. Returns true when a migration happened this session.
     */
    private boolean migrateLegacyConfig() {
        if (Files.exists(configPath) || !Files.exists(legacyConfigPath)) {
            return false;
        }
        try {
            Files.createDirectories(configPath.getParent());
            Files.copy(legacyConfigPath, configPath);
            return true;
        } catch (FileAlreadyExistsException alreadyThere) {
            // Another process created it between the check and the copy: already migrated.
            return true;
        } catch (IOException copyFailure) {
            // Permission/AV failure is unlikely; fall back to a Properties rewrite,
            // which keeps every key (comments are lost) so no setting is dropped.
            try {
                Files.deleteIfExists(configPath);
            } catch (IOException ignored) {
                // A partially written target is overwritten by the fallback below.
            }
            try (var is = Files.newInputStream(legacyConfigPath)) {
                Properties legacy = new Properties();
                legacy.load(is);
                Files.createDirectories(configPath.getParent());
                try (var os = Files.newOutputStream(configPath)) {
                    legacy.store(os, "Redstone Render configuration (migrated from "
                        + LEGACY_FILE_NAME + ")");
                }
                return true;
            } catch (IOException fallbackFailure) {
                LOGGER.warn("[dx12-wm] Config migration failed ({} -> {}): {}; "
                    + "loading the old file read-only this session",
                    LEGACY_FILE_NAME, FILE_NAME, fallbackFailure.getMessage());
                return false;
            }
        }
    }

    private void load() {
        try {
            boolean migrated = migrateLegacyConfig();
            Path source = Files.exists(configPath) ? configPath
                : (Files.exists(legacyConfigPath) ? legacyConfigPath : null);
            if (source != null) {
                try (var is = Files.newInputStream(source)) {
                    props.load(is);
                }
                if (migrated) {
                    LOGGER.info("[dx12-wm] Config migrated: {} -> {} (old file left in place)",
                        LEGACY_FILE_NAME, FILE_NAME);
                }
                aaMode = parseInt(props.getProperty(KEY_AA_MODE, "1"), 1);
                renderScale = parseInt(props.getProperty(KEY_RENDER_SCALE, "67"), 67);
                upscaleMode = parseInt(props.getProperty(KEY_UPSCALE_MODE, "0"), 0);
                upscaleSharpness = parseInt(props.getProperty(KEY_UPSCALE_SHARPNESS, "60"), 60);
                frameGen = parseInt(props.getProperty(KEY_FRAME_GEN, "0"), 0);
                frameGenStrength = parseInt(props.getProperty(KEY_FRAME_GEN_STRENGTH, "50"), 50);
                // NVIDIA NGX/DLSS and Intel XeSS are not part of the product. Ignore and
                // drop their old keys before parsing the rest, so a pre-cleanup properties
                // file (or a hand-edited junk value in one) cannot affect behaviour or
                // crash the load; the next save removes them from the file.
                String droppedNvidiaKeys = dropLegacyNvidiaKeys();
                if (!droppedNvidiaKeys.isEmpty()) {
                    LOGGER.info("[dx12-wm] Ignored removed NVIDIA/DLSS/XeSS config keys: {}",
                        droppedNvidiaKeys);
                }
                lodEnabled = parseInt(props.getProperty(KEY_LOD_ENABLED, "0"), 0) == 1 ? 1 : 0;
                lodDistance = Math.max(LOD_DISTANCE_MIN, Math.min(LOD_DISTANCE_MAX,
                    parseInt(props.getProperty(KEY_LOD_DISTANCE, "256"), 256)));
                lodQuality = Math.max(0, Math.min(2,
                    parseInt(props.getProperty(KEY_LOD_QUALITY, "1"), 1)));
                lodCache = parseInt(props.getProperty(KEY_LOD_CACHE, "1"), 1) == 1 ? 1 : 0;
                hudNative = parseInt(props.getProperty(KEY_HUD_NATIVE, "1"), 1) == 1 ? 1 : 0;
                rtShadows = parseInt(props.getProperty(KEY_RT_SHADOWS, "1"), 1) == 1 ? 1 : 0;
                rtShadowStrength = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_RT_SHADOW_STRENGTH, "55"), 55)));
                rtDenoise = parseInt(props.getProperty(KEY_RT_DENOISE, "1"), 1) == 1 ? 1 : 0;
                rtxLights = parseInt(props.getProperty(KEY_RTX_LIGHTS, "0"), 0) == 1 ? 1 : 0;
                rtLighting = parseInt(props.getProperty(KEY_RT_LIGHTING, "0"), 0) == 1 ? 1 : 0;
                rtxSky = parseInt(props.getProperty(KEY_RTX_SKY, "0"), 0) == 1 ? 1 : 0;
                rtxReflections = parseInt(props.getProperty(KEY_RTX_REFLECTIONS, "0"), 0) == 1
                    ? 1 : 0;
                rtPathTrace = parseInt(props.getProperty(KEY_RT_PATH_TRACE, "0"), 0) == 1
                    ? 1 : 0;
                rtDenoisePenumbra = Math.max(0, Math.min(200,
                    parseInt(props.getProperty(KEY_RT_DENOISE_PENUMBRA, "0"), 0)));
                // The former `gbuffer` switch is gone: the shared G-buffer is an
                // automatic internal part of rt_denoise=1. Tolerate (and drop) the
                // key so an old gl4dx12.properties loads cleanly; no warning, no
                // behaviour change, and it disappears from the file on next save.
                props.remove(KEY_LEGACY_GBUFFER);
                rtHandDenoise = parseInt(props.getProperty(KEY_RT_HAND_DENOISE, "1"), 1) == 1
                    ? 1 : 0;
                rtHandDenoiseStrength = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_RT_HAND_DENOISE_STRENGTH, "60"), 60)));
                rtNrc = parseInt(props.getProperty(KEY_RT_NRC, "1"), 1) == 1 ? 1 : 0;
                nrcResDiv = Math.max(1, Math.min(32,
                    parseInt(props.getProperty(KEY_NRC_RES_DIV, "2"), 2)));
                nrcTrainSamples = Math.max(0, Math.min(65536,
                    parseInt(props.getProperty(KEY_NRC_TRAIN_SAMPLES, "2048"), 2048)));
                nrcTrainEvery = Math.max(1, Math.min(64,
                    parseInt(props.getProperty(KEY_NRC_TRAIN_EVERY, "1"), 1)));
                nrcHoldout = Math.max(0, Math.min(4096,
                    parseInt(props.getProperty(KEY_NRC_HOLDOUT, "256"), 256)));
                nrcDebugView = Math.max(0, Math.min(9,
                    parseInt(props.getProperty(KEY_NRC_DEBUG_VIEW, "0"), 0)));
                nrcGain = Math.max(0, Math.min(400,
                    parseInt(props.getProperty(KEY_NRC_GAIN, "100"), 100)));
                nrcGiFrac = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_GI_FRAC, "35"), 35)));
                nrcMaskDepth = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_MASK_DEPTH, "6"), 6)));
                nrcMaskNormal = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_MASK_NORMAL, "75"), 75)));
                nrcDisplayGamma = Math.max(100, Math.min(300,
                    parseInt(props.getProperty(KEY_NRC_DISPLAY_GAMMA, "220"), 220)));
                nrcAlbedoPrior = Math.max(2, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_ALBEDO_PRIOR, "45"), 45)));
                nrcAlbedo = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_ALBEDO, "60"), 60)));
                nrcRoughness = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_ROUGHNESS, "90"), 90)));
                nrcLearningRate = Math.max(0.0f, Math.min(1.0f,
                    parseFloat(props.getProperty(KEY_NRC_LEARNING_RATE, "0.002"),
                        0.002f)));
                nrcLrHalfLife = Math.max(0, Math.min(1000000,
                    parseInt(props.getProperty(KEY_NRC_LR_HALFLIFE, "0"), 0)));
                nrcLrFloor = Math.max(0, Math.min(100,
                    parseInt(props.getProperty(KEY_NRC_LR_FLOOR, "5"), 5)));
                nrcBboxSnap = Math.max(0, Math.min(4096,
                    parseInt(props.getProperty(KEY_NRC_BBOX_SNAP, "64"), 64)));
                nrcResetBbox = Math.max(0.0f, Math.min(1.0f,
                    parseFloat(props.getProperty(KEY_NRC_RESET_BBOX, "0.05"),
                        0.05f)));
                nrcResetCamera = Math.max(0.0f, Math.min(1000000.0f,
                    parseFloat(props.getProperty(KEY_NRC_RESET_CAMERA, "16.0"),
                        16.0f)));
                nrcResetSun = Math.max(0.0f, Math.min(180.0f,
                    parseFloat(props.getProperty(KEY_NRC_RESET_SUN, "5.0"), 5.0f)));
                nrcResetCooldown = Math.max(0, Math.min(100000,
                    parseInt(props.getProperty(KEY_NRC_RESET_COOLDOWN, "30"), 30)));
                // P0: 0.267 deg = the physically correct solar angular radius, and the exact value
                // the FSR Ray Regeneration denoiser is told (0.00465 rad in fsr_ray_regeneration.h).
                rtSunAngle = Math.min(45.0f, Math.max(0.0f,
                    parseFloat(props.getProperty(KEY_RT_SUN_ANGLE, "0.267"), 0.267f)));
                rtSamples = Math.max(1, Math.min(8,
                    parseInt(props.getProperty(KEY_RT_SAMPLES, "4"), 4)));
                amdFg = parseInt(props.getProperty(KEY_AMD_FG, "1"), 1) == 1 ? 1 : 0;
                fgInterpGatePx = Math.max(0, Math.min(512,
                    parseInt(props.getProperty(KEY_FG_INTERP_GATE_PX, "0"), 0)));
                hdr = Math.max(0, Math.min(2,
                    parseInt(props.getProperty(KEY_HDR, "1"), 1)));
                hdrPaperWhiteNits = Math.max(80, Math.min(2000,
                    parseInt(props.getProperty(KEY_HDR_PAPER_WHITE, "203"), 203)));
                for (int effect = 0; effect < FFX_TUNING_KEYS.length; effect++) {
                    for (int key = 0; key < FFX_TUNING_KEYS[effect].length; key++) {
                        ffxTuning[effect][key] = Math.max(0, Math.min(
                            FFX_TUNING_POSITION_MAX,
                            parseInt(props.getProperty(
                                FFX_TUNING_KEYS[effect][key], "0"), 0)));
                    }
                }
                LOGGER.info("[dx12-wm] Config loaded: aa_mode={} render_scale={} upscale_mode={} frame_gen={} lod={} lod_distance={} lod_quality={} lod_cache={} hud_native={} rt_shadows={} rt_shadow_strength={} rt_denoise={} rt_denoise_penumbra={} rt_hand_denoise={} rt_hand_denoise_strength={} rt_sun_angle={} rt_samples={} rt_nrc={} nrc_res_div={} nrc_train_samples={} nrc_train_every={} nrc_holdout={} nrc_debug_view={} nrc_gain={} nrc_albedo={} nrc_roughness={} nrc_learning_rate={} nrc_lr_halflife={} nrc_bbox_snap={} nrc_reset_bbox={} amd_fg={} fg_interp_gate_px={}",
                    aaMode, renderScale, upscaleMode, frameGen,
                    lodEnabled, lodDistance, lodQuality, lodCache, hudNative,
                    rtShadows, rtShadowStrength, rtDenoise, rtDenoisePenumbra,
                    rtHandDenoise, rtHandDenoiseStrength,
                    rtSunAngle, rtSamples, rtNrc, nrcResDiv, nrcTrainSamples,
                    nrcTrainEvery, nrcHoldout, nrcDebugView, nrcGain, nrcAlbedo,
                    nrcRoughness, nrcLearningRate, nrcLrHalfLife, nrcBboxSnap,
                    nrcResetBbox, amdFg, fgInterpGatePx);
                LOGGER.info("[dx12-wm] NRC GI composite: nrc_debug_view={} "
                    + "nrc_gain={} nrc_gi_frac={} nrc_mask_depth={} "
                    + "nrc_mask_normal={} nrc_display_gamma={} nrc_albedo_prior={}",
                    nrcDebugView, nrcGain, nrcGiFrac, nrcMaskDepth, nrcMaskNormal,
                    nrcDisplayGamma, nrcAlbedoPrior);
                LOGGER.info("[dx12-wm] HDR10: hdr={} hdr_paper_white_nits={} "
                    + "(0=off, 1=auto, 2=force; paper white is SDR white in nits)",
                    hdr, hdrPaperWhiteNits);
            } else {
                LOGGER.info("[dx12-wm] No config file found, using defaults");
                props.setProperty(KEY_AA_MODE, String.valueOf(aaMode));
                props.setProperty(KEY_RENDER_SCALE, String.valueOf(renderScale));
                props.setProperty(KEY_UPSCALE_MODE, String.valueOf(upscaleMode));
                props.setProperty(KEY_UPSCALE_SHARPNESS, String.valueOf(upscaleSharpness));
                props.setProperty(KEY_FRAME_GEN, String.valueOf(frameGen));
                props.setProperty(KEY_FRAME_GEN_STRENGTH, String.valueOf(frameGenStrength));
                props.setProperty(KEY_LOD_ENABLED, String.valueOf(lodEnabled));
                props.setProperty(KEY_LOD_DISTANCE, String.valueOf(lodDistance));
                props.setProperty(KEY_LOD_QUALITY, String.valueOf(lodQuality));
                props.setProperty(KEY_LOD_CACHE, String.valueOf(lodCache));
                props.setProperty(KEY_HUD_NATIVE, String.valueOf(hudNative));
                props.setProperty(KEY_RT_SHADOWS, String.valueOf(rtShadows));
                props.setProperty(KEY_RT_SHADOW_STRENGTH, String.valueOf(rtShadowStrength));
        props.setProperty(KEY_RT_DENOISE, String.valueOf(rtDenoise));
        props.setProperty(KEY_RTX_LIGHTS, String.valueOf(rtxLights));
        props.setProperty(KEY_RT_LIGHTING, String.valueOf(rtLighting));
        props.setProperty(KEY_RTX_SKY, String.valueOf(rtxSky));
        props.setProperty(KEY_RTX_REFLECTIONS, String.valueOf(rtxReflections));
        props.setProperty(KEY_RT_PATH_TRACE, String.valueOf(rtPathTrace));
        props.setProperty(KEY_RT_DENOISE_PENUMBRA, String.valueOf(rtDenoisePenumbra));
                props.setProperty(KEY_RT_HAND_DENOISE, String.valueOf(rtHandDenoise));
                props.setProperty(KEY_RT_HAND_DENOISE_STRENGTH,
                    String.valueOf(rtHandDenoiseStrength));
                props.setProperty(KEY_RT_NRC, String.valueOf(rtNrc));
        props.setProperty(KEY_NRC_RES_DIV, String.valueOf(nrcResDiv));
        props.setProperty(KEY_NRC_TRAIN_SAMPLES, String.valueOf(nrcTrainSamples));
        props.setProperty(KEY_NRC_TRAIN_EVERY, String.valueOf(nrcTrainEvery));
        props.setProperty(KEY_NRC_HOLDOUT, String.valueOf(nrcHoldout));
        props.setProperty(KEY_NRC_DEBUG_VIEW, String.valueOf(nrcDebugView));
        props.setProperty(KEY_NRC_GAIN, String.valueOf(nrcGain));
        props.setProperty(KEY_NRC_GI_FRAC, String.valueOf(nrcGiFrac));
        props.setProperty(KEY_NRC_MASK_DEPTH, String.valueOf(nrcMaskDepth));
        props.setProperty(KEY_NRC_MASK_NORMAL, String.valueOf(nrcMaskNormal));
        props.setProperty(KEY_NRC_DISPLAY_GAMMA, String.valueOf(nrcDisplayGamma));
        props.setProperty(KEY_NRC_ALBEDO_PRIOR, String.valueOf(nrcAlbedoPrior));
        props.setProperty(KEY_NRC_ALBEDO, String.valueOf(nrcAlbedo));
        props.setProperty(KEY_NRC_ROUGHNESS, String.valueOf(nrcRoughness));
        props.setProperty(KEY_NRC_LEARNING_RATE, String.valueOf(nrcLearningRate));
        props.setProperty(KEY_NRC_LR_HALFLIFE, String.valueOf(nrcLrHalfLife));
        props.setProperty(KEY_NRC_LR_FLOOR, String.valueOf(nrcLrFloor));
        props.setProperty(KEY_NRC_BBOX_SNAP, String.valueOf(nrcBboxSnap));
        props.setProperty(KEY_NRC_RESET_BBOX, String.valueOf(nrcResetBbox));
        props.setProperty(KEY_NRC_RESET_CAMERA, String.valueOf(nrcResetCamera));
        props.setProperty(KEY_NRC_RESET_SUN, String.valueOf(nrcResetSun));
        props.setProperty(KEY_NRC_RESET_COOLDOWN, String.valueOf(nrcResetCooldown));
        props.setProperty(KEY_RT_SUN_ANGLE, String.valueOf(rtSunAngle));
                props.setProperty(KEY_RT_SAMPLES, String.valueOf(rtSamples));
                props.setProperty(KEY_AMD_FG, String.valueOf(amdFg));
                props.setProperty(KEY_FG_INTERP_GATE_PX, String.valueOf(fgInterpGatePx));
                props.setProperty(KEY_HDR, String.valueOf(hdr));
                props.setProperty(KEY_HDR_PAPER_WHITE, String.valueOf(hdrPaperWhiteNits));
                for (int effect = 0; effect < FFX_TUNING_KEYS.length; effect++) {
                    for (String tuningKey : FFX_TUNING_KEYS[effect]) {
                        props.setProperty(tuningKey, "0");
                    }
                }
                save(); // save defaults
            }
        } catch (Exception e) {
            LOGGER.warn("[dx12-wm] Failed to load config: {}", e.getMessage());
        }
    }

    private void save() {
        try {
            Files.createDirectories(configPath.getParent());
            try (var os = Files.newOutputStream(configPath)) {
                props.store(os, "Redstone Render configuration");
            }
        } catch (Exception e) {
            LOGGER.warn("[dx12-wm] Failed to save config: {}", e.getMessage());
        }
    }

    /**
     * Drops the retired NVIDIA/XeSS keys from the loaded properties. Returns the names that
     * were present, for one informational log line; an empty string means none. No value is
     * parsed, so even a malformed legacy value is harmless, and because the keys are gone
     * from {@code props} the next {@link #save()} drops them from the file.
     */
    private String dropLegacyNvidiaKeys() {
        StringBuilder dropped = new StringBuilder();
        for (String key : LEGACY_NVIDIA_KEYS) {
            if (props.remove(key) != null) {
                if (dropped.length() > 0) {
                    dropped.append(", ");
                }
                dropped.append(key);
            }
        }
        return dropped.toString();
    }

    private static int parseInt(String val, int def) {
        try { return Integer.parseInt(val); } catch (NumberFormatException e) { return def; }
    }

    private static float parseFloat(String val, float def) {
        try { return Float.parseFloat(val); }
        catch (NumberFormatException e) { return def; }
    }
}
