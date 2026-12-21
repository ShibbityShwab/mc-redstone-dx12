package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.textures.GpuTexture;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.List;
import java.util.Locale;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Opt-in DXR path-tracing prototype driver ({@code rt_path_trace=1}).
 *
 * <p>This class owns the four linear RGBA16F path-trace signals, the 224-byte
 * {@code PathTraceConstants} ring and the partial preview composite. It is only invoked by
 * {@link Dx12RtShadowDriver} while {@code rt_path_trace=1}; the shipped default never allocates
 * these targets or calls the ABI-v2 {@code dx12RtDispatchPathTrace} export.
 *
 * <p><b>Readiness: opt-in four-signal RR preview (still partial).</b> The pass runs on the real
 * main/water TLASes and writes four linear signals. Native code consumes those four signals
 * through a dedicated AMD Ray Regeneration 1.2.1 path-trace context (direct/indirect diffuse and
 * direct/indirect specular) and writes the denoised signals back over the same textures. The
 * signals are <b>first-bounce-albedo-free</b> (denoising.md 5.1.1): the path shader removes the
 * first-bounce diffuse albedo and scalar specular F0 from the four RGB signals. The guide is
 * written by the path raygen to a dedicated full-resolution RGBA8_UNORM texture (u6) that RR never
 * reads or writes; the native {@code dx12RtPathTraceGuideCopy} export copies it into this pass's
 * own preview target and the composite/preview shaders read it from there (see
 * {@code DecodeDedicatedGuide}). Round 16 showed the RR provider does not carry the legacy
 * in-band direct-signal alpha packing through its passes, so that packing is kept only as the
 * per-frame fallback when the dedicated guide is unavailable (see {@code DecodePrimaryGuide}).
 * The scalar F0 in u6/legacy alphas is the fallback: a second optional guide copies the path
 * shader's full-RGB specular guide (u9, RGBA16F, {@code rgb = sqrt(saturate(F0.rgb))}) via
 * {@code dx12RtPathTraceSpecularGuideCopy} into this pass's RGBA16F target sampled at t8, so
 * coloured LabPBR metal F0 (gold/copper) is re-applied per channel. When that copy is
 * unavailable the scalar F0 is replicated across RGB (the pre-colour behaviour).
 * Primary emission is likewise outside the four albedo-free RR signals: the raygen writes a
 * dedicated RGBA16F linear-HDR channel (u10) and {@code dx12RtPathTraceEmissionCopy} copies it
 * into this pass's own target, which the preview adds before its display transfer.
 * The composite re-applies the guide once after RR, before summing or tinting. The default
 * keeps the existing world-colour copy as the texture/geometry/entity carrier and uses the
 * re-modulated path-traced diffuse, indirect/local-light and specular energy to drive an
 * exposure-calibrated gain, coloured GI tint, ambient fill and specular highlights. Materials are
 * still per-block averages rather than per-hit texture/normal maps; entities are primary AABB
 * proxies. On path-trace failure the caller falls through to the untouched hybrid chain.
 *
 * <p><b>Opt-in preview modes</b> (environment read once at class initialization; the default
 * guided-raster preview is byte-for-byte unchanged when both are unset):
 * <ul>
 *   <li>{@code DX12_PT_FULL_PRIMARY=1} — replace the guided-raster carrier with the full
 *       primary radiance reconstruction from the four RR-denoised signals and the decoded guide:
 *       {@code diffuseAlbedo*(DirectDiffuse + IndirectDiffuse) + specularF0.rgb*(DirectSpecular +
 *       IndirectSpecular)}, with the sky/uncovered sentinel taken from {@code DirectDiffuse.rgb}
 *       directly. A dedicated tone-map applies the exposure scale, the ACES fit and the sRGB
 *       encode once, in that order. For full-primary only, auto exposure (8x8 log-average,
 *       on by default; {@code DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE}, key
 *       {@code DX12_PT_FULL_PRIMARY_AUTO_KEY}) is evaluated by a tiny 1x1 gain pass once per
 *       frame (opt-out {@code DX12_PT_FULL_PRIMARY_GAIN_PASS=0}; optional gain EMA
 *       {@code DX12_PT_FULL_PRIMARY_EXPOSURE_EMA}) and consumed at {@code t1} of the tone-map;
 *       a guide-edge-aware 3x3 spatial denoise
 *       ({@code DX12_PT_FULL_PRIMARY_DENOISE}) and an optional Reinhard transfer
 *       ({@code DX12_PT_FULL_PRIMARY_TONEMAP}), plus opt-in coverage/guide history validity
 *       and clamp/weight sweep hooks ({@code DX12_PT_FULL_PRIMARY_HISTORY_*}), are prepended
 *       as compile-time defines; see
 *       {@code docs/PATH-TRACE-PREVIEW-MODES.md} §3.3/§3.4.</li>
 *   <li>{@code DX12_PT_MATERIAL_DEBUG=1} (or {@code albedo}/{@code f0}/{@code metal}) — replace
 *       the preview with the decoded first-bounce material guide: by default a three-panel view
 *       (diffuseAlbedo | scalar specularF0 | derived high-F0/metal-likely mask). This mode takes
 *       precedence over full-primary and never uses the Stage-C history.</li>
 *   <li>{@code DX12_PT_EMISSION_DEBUG=1} (or {@code brightness}) — replace the preview with a
 *       diagnostic view of the copied primary-emission channel ({@code t6}): raw linear values
 *       scaled by 0.25, or the ACES-fitted {@code x2} brightness roll-off. Uncovered/sky
 *       texels ({@code alpha < 0.5}) get a dark blue-gray sentinel; a magenta frame means the
 *       emission copy was unavailable, so {@code t6} was not read. This view takes precedence
 *       over the other preview modes and never uses Stage-C history. The same view is reachable
 *       through {@code DX12_PT_MATERIAL_DEBUG=emission} (raw).</li>
 * </ul>
 * See {@code docs/PATH-TRACE-PREVIEW-MODES.md} for the exact formulas, encodings and limits.
 */
final class Dx12PathTracePass {
    private static final int USAGE_UAV = 32;
    private static final int CONST_BYTES = 288;
    // D3D12 root CBV addresses are 256-byte aligned; 288 bytes needs a 512-byte ring slot.
    private static final int CONST_SLOT = 512;
    private static final int CONST_RING = 3;

    /** Opt-in full primary radiance reconstruction (default off). */
    static final String FULL_PRIMARY_ENV = "DX12_PT_FULL_PRIMARY";
    /** Opt-in decoded-material debug view; see {@link #materialDebugMode(String)}. */
    static final String MATERIAL_DEBUG_ENV = "DX12_PT_MATERIAL_DEBUG";
    /** Opt-in primary-emission channel debug view; see {@link #emissionDebugMode(String)}. */
    static final String EMISSION_DEBUG_ENV = "DX12_PT_EMISSION_DEBUG";
    /** Optional exposure multiplier for the full-primary tone-map (default 1.0). */
    static final String FULL_PRIMARY_EXPOSURE_ENV = "DX12_PT_FULL_PRIMARY_EXPOSURE";
    /**
     * Full-primary luminance auto-exposure switch. Unset/blank means ON for the opt-in
     * full-primary preview; explicit off values disable it and leave only the manual multiplier.
     */
    static final String FULL_PRIMARY_AUTO_EXPOSURE_ENV = "DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE";
    /** Scene-linear luminance target for the full-primary auto-exposure (default 0.10). */
    static final String FULL_PRIMARY_AUTO_KEY_ENV = "DX12_PT_FULL_PRIMARY_AUTO_KEY";
    /** Full-primary display transfer: {@code aces} (default) or {@code reinhard}. */
    static final String FULL_PRIMARY_TONEMAP_ENV = "DX12_PT_FULL_PRIMARY_TONEMAP";
    /** Full-primary 3x3 guide-edge-aware denoise strength in [0, 1] (default 1.0 = on). */
    static final String FULL_PRIMARY_DENOISE_ENV = "DX12_PT_FULL_PRIMARY_DENOISE";
    /**
     * Full-primary once-per-frame 1x1 auto-exposure gain pass. Default ON for the opt-in
     * full-primary preview with auto exposure; only explicit off values restore the old
     * per-tone-map-pixel 8x8 grid evaluation.
     */
    static final String FULL_PRIMARY_GAIN_PASS_ENV = "DX12_PT_FULL_PRIMARY_GAIN_PASS";
    /**
     * Optional full-primary auto-exposure gain EMA: smoothing factor in (0, 1] applied to the
     * previous frame's gain ({@code gain = lerp(prevGain, rawGain, alpha)}). Default 0 = no
     * temporal smoothing (the old per-frame gain); on/true/yes selects the documented 0.25.
     */
    static final String FULL_PRIMARY_EXPOSURE_EMA_ENV = "DX12_PT_FULL_PRIMARY_EXPOSURE_EMA";
    /**
     * Maximum per-frame auto-exposure gain ratio when the EMA is on (default 2.0 = the gain
     * may at most double or halve per frame). 0/off disables the ratio clamp.
     */
    static final String FULL_PRIMARY_EXPOSURE_EMA_STEP_ENV =
        "DX12_PT_FULL_PRIMARY_EXPOSURE_EMA_STEP";
    /** Log the 1x1 gain readback on a diagnostics cadence (default on; explicit off disables). */
    static final String FULL_PRIMARY_GAIN_LOG_ENV = "DX12_PT_FULL_PRIMARY_GAIN_LOG";
    /** Frames between gain-log readbacks (default 30, clamped to [1, 600]). */
    static final String FULL_PRIMARY_GAIN_LOG_INTERVAL_ENV =
        "DX12_PT_FULL_PRIMARY_GAIN_LOG_INTERVAL";
    /**
     * Opt-in history coverage/guide validity gate for the full-primary Stage-C history. Default
     * OFF (the pre-existing clamp/mix stays byte-identical); when 1, history is rejected when
     * the current pixel's coverage bit or guide-material tag differs from the stored alpha tag.
     */
    static final String FULL_PRIMARY_HISTORY_VALIDATE_ENV =
        "DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE";
    /** History clamp lower factor (default 0.75 = current - 25%). */
    static final String FULL_PRIMARY_HISTORY_CLAMP_LO_ENV =
        "DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_LO";
    /** History clamp upper factor (default 1.25 = current + 25%). */
    static final String FULL_PRIMARY_HISTORY_CLAMP_HI_ENV =
        "DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_HI";
    /** History clamp additive bias on both sides (default 0.02). */
    static final String FULL_PRIMARY_HISTORY_BIAS_ENV = "DX12_PT_FULL_PRIMARY_HISTORY_BIAS";
    /** History mix weight in [0, 1] (default 0.65). */
    static final String FULL_PRIMARY_HISTORY_WEIGHT_ENV =
        "DX12_PT_FULL_PRIMARY_HISTORY_WEIGHT";
    /**
     * Guided-preview additive specular weight (default 0.0 = off). The RR-denoised path
     * specular bucket was added on top of the raster carrier at 0.20; on flat walls/tents the
     * RR history reprojected that additive environment layer into large lagging ghost masks
     * (flat-colour lab 2026-12-21). Default-off keeps the guided diffuse tint / ambient fill
     * and leaves real specular to the opt-in full-primary preview; set to e.g. 0.20 to opt in.
     */
    static final String GUIDED_SPECULAR_ENV = "DX12_PT_GUIDED_SPECULAR";
    /**
     * Guided-preview modulation switch (default 0 = off). With modulation off the guided
     * composite returns the raster carrier unchanged (plus optional additive emission); the
     * path tracer, RR denoise and NRC bridge still run, and full-primary remains opt-in via
     * {@code DX12_PT_FULL_PRIMARY=1}. Set to 1 to restore the experimental diffuse tint /
     * ambient fill / specular composite.
     */
    static final String GUIDED_MODULATION_ENV = "DX12_PT_GUIDED_MODULATION";
    /**
     * Guided-modulation RR opt-in: by default {@code DX12_PT_GUIDED_MODULATION=1} runs the guided
     * preview on the RAW path signals (the native path-trace four-signal RR dispatch is skipped;
     * the flatbox A/B was clean with RR off and ghosted with RR-denoised buckets). Set
     * {@code DX12_PT_RR_ALLOW=1} to include the RR-denoised buckets in the guided preview again.
     */
    static final String RR_ALLOW_ENV = "DX12_PT_RR_ALLOW";
    /** Force the raw-signal path-trace RR bypass for any preview mode (native diagnostic). */
    static final String RR_BYPASS_ENV = "DX12_PT_RR_BYPASS";
    /**
     * Path-trace signal work mode. {@code auto} (unset/blank) and {@code nrc} select the
     * NRC-only fast path only when guided modulation, full-primary, debug views, the LabPBR raw
     * probe and {@code DX12_PT_RR_ALLOW} are all off; {@code full}/{@code all} (and off-like or
     * unknown values) keep the previous four-signal work. Native evaluates the same environment
     * once and writes the authoritative mode to the file sink.
     */
    static final String SIGNAL_MODE_ENV = "DX12_PT_SIGNAL_MODE";
    /** Raw LabPBR sidecar sample probe; disabled for NRC-only so diagnostic output stays exact. */
    static final String LABPBR_DEBUG_ENV = "DX12_PT_LABPBR_DEBUG";

    static final float FULL_PRIMARY_AUTO_KEY_DEFAULT = 0.10f;
    static final float FULL_PRIMARY_DENOISE_DEFAULT = 1.0f;
    static final float FULL_PRIMARY_HISTORY_CLAMP_LO_DEFAULT = 0.75f;
    static final float FULL_PRIMARY_HISTORY_CLAMP_HI_DEFAULT = 1.25f;
    static final float FULL_PRIMARY_HISTORY_BIAS_DEFAULT = 0.02f;
    static final float FULL_PRIMARY_HISTORY_WEIGHT_DEFAULT = 0.65f;
    static final float FULL_PRIMARY_EXPOSURE_EMA_DEFAULT = 0.0f;
    static final float FULL_PRIMARY_EXPOSURE_EMA_ON = 0.25f;
    static final float FULL_PRIMARY_EXPOSURE_EMA_STEP_DEFAULT = 2.0f;
    /** Sentinel written for an explicitly disabled per-frame EMA ratio clamp. */
    static final float FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED = 1000000.0f;
    static final int FULL_PRIMARY_GAIN_LOG_INTERVAL_DEFAULT = 30;
    /**
     * A single-frame camera translation larger than this many blocks resets the exposure EMA
     * (teleport/cut guard). Rotation, panning and normal walking keep the history.
     */
    static final float FULL_PRIMARY_EXPOSURE_TELEPORT_DISTANCE = 16.0f;
    static final float AUTO_EXPOSURE_MIN_GAIN = 0.05f;
    static final float AUTO_EXPOSURE_MAX_GAIN = 8.0f;

    static final int TONEMAP_ACES = 0;
    static final int TONEMAP_REINHARD = 1;

    static final int MODE_GUIDED = 0;
    static final int MODE_FULL_PRIMARY = 1;
    static final int MODE_MATERIAL_DEBUG = 2;
    static final int MODE_EMISSION_DEBUG = 3;

    static final int DEBUG_OFF = 0;
    static final int DEBUG_MOSAIC = 1;
    static final int DEBUG_ALBEDO = 2;
    static final int DEBUG_F0 = 3;
    static final int DEBUG_METAL = 4;
    /** Material-debug selector alias that enters the dedicated emission debug view (raw). */
    static final int DEBUG_EMISSION = 5;

    static final int EMISSION_DEBUG_OFF = 0;
    static final int EMISSION_DEBUG_RAW = 1;
    static final int EMISSION_DEBUG_BRIGHTNESS = 2;

    static final int SIGNAL_MODE_AUTO = 0;
    static final int SIGNAL_MODE_NRC = 1;
    static final int SIGNAL_MODE_FULL = 2;

    /** Environment switches, read once at class initialization (JVM class-init is thread-safe). */
    static final boolean FULL_PRIMARY = flag(System.getenv(FULL_PRIMARY_ENV));
    static final int MATERIAL_DEBUG_MODE = materialDebugMode(System.getenv(MATERIAL_DEBUG_ENV));
    static final int EMISSION_DEBUG_MODE = emissionDebugMode(System.getenv(EMISSION_DEBUG_ENV));
    /** Effective emission debug view: the env switch wins, else material-debug "emission" = raw. */
    static final int EMISSION_DEBUG_VIEW = EMISSION_DEBUG_MODE != EMISSION_DEBUG_OFF
        ? EMISSION_DEBUG_MODE
        : (MATERIAL_DEBUG_MODE == DEBUG_EMISSION ? EMISSION_DEBUG_RAW : EMISSION_DEBUG_OFF);
    static final int PREVIEW_MODE =
        previewMode(FULL_PRIMARY, MATERIAL_DEBUG_MODE, EMISSION_DEBUG_MODE);
    static final float FULL_PRIMARY_EXPOSURE =
        exposure(System.getenv(FULL_PRIMARY_EXPOSURE_ENV));
    static final boolean FULL_PRIMARY_AUTO_EXPOSURE_ENABLED =
        autoExposureOn(System.getenv(FULL_PRIMARY_AUTO_EXPOSURE_ENV));
    static final float FULL_PRIMARY_AUTO_KEY =
        positiveFinite(System.getenv(FULL_PRIMARY_AUTO_KEY_ENV), FULL_PRIMARY_AUTO_KEY_DEFAULT);
    static final int FULL_PRIMARY_TONEMAP_MODE =
        tonemapMode(System.getenv(FULL_PRIMARY_TONEMAP_ENV));
    static final float FULL_PRIMARY_DENOISE_STRENGTH =
        denoiseStrength(System.getenv(FULL_PRIMARY_DENOISE_ENV));
    static final boolean FULL_PRIMARY_GAIN_PASS_ENABLED =
        autoExposureOn(System.getenv(FULL_PRIMARY_GAIN_PASS_ENV));
    static final boolean FULL_PRIMARY_GAIN_PASS_ACTIVE =
        FULL_PRIMARY_AUTO_EXPOSURE_ENABLED && FULL_PRIMARY_GAIN_PASS_ENABLED;
    static final float FULL_PRIMARY_EXPOSURE_EMA =
        exposureEmaAlpha(System.getenv(FULL_PRIMARY_EXPOSURE_EMA_ENV));
    static final float FULL_PRIMARY_EXPOSURE_EMA_STEP =
        exposureEmaStep(System.getenv(FULL_PRIMARY_EXPOSURE_EMA_STEP_ENV));
    static final boolean FULL_PRIMARY_GAIN_LOG_ENABLED =
        autoExposureOn(System.getenv(FULL_PRIMARY_GAIN_LOG_ENV));
    static final int FULL_PRIMARY_GAIN_LOG_INTERVAL =
        gainLogInterval(System.getenv(FULL_PRIMARY_GAIN_LOG_INTERVAL_ENV));
    static final boolean FULL_PRIMARY_HISTORY_VALIDATE =
        flag(System.getenv(FULL_PRIMARY_HISTORY_VALIDATE_ENV));
    static final float FULL_PRIMARY_HISTORY_CLAMP_LO =
        historyFactor(System.getenv(FULL_PRIMARY_HISTORY_CLAMP_LO_ENV),
            FULL_PRIMARY_HISTORY_CLAMP_LO_DEFAULT, 0.0f, 1.0f);
    static final float FULL_PRIMARY_HISTORY_CLAMP_HI =
        historyFactor(System.getenv(FULL_PRIMARY_HISTORY_CLAMP_HI_ENV),
            FULL_PRIMARY_HISTORY_CLAMP_HI_DEFAULT, 1.0f, 10.0f);
    static final float FULL_PRIMARY_HISTORY_BIAS =
        historyFactor(System.getenv(FULL_PRIMARY_HISTORY_BIAS_ENV),
            FULL_PRIMARY_HISTORY_BIAS_DEFAULT, 0.0f, 1.0f);
    static final float FULL_PRIMARY_HISTORY_WEIGHT =
        historyFactor(System.getenv(FULL_PRIMARY_HISTORY_WEIGHT_ENV),
            FULL_PRIMARY_HISTORY_WEIGHT_DEFAULT, 0.0f, 1.0f);
    static final float GUIDED_SPECULAR_SCALE = guidedSpecularScale(
        System.getenv(GUIDED_SPECULAR_ENV));
    static final boolean GUIDED_MODULATION = flag(System.getenv(GUIDED_MODULATION_ENV));
    static final boolean RR_ALLOW = flag(System.getenv(RR_ALLOW_ENV));
    static final boolean RR_BYPASS_FORCED = flag(System.getenv(RR_BYPASS_ENV));
    static final int SIGNAL_MODE_REQUEST = signalModeRequest(System.getenv(SIGNAL_MODE_ENV));
    static final boolean DEBUG_VIEW_REQUESTED =
        debugEnvRequested(System.getenv(MATERIAL_DEBUG_ENV))
            || debugEnvRequested(System.getenv(EMISSION_DEBUG_ENV));
    static final boolean LABPBR_DEBUG_REQUESTED =
        debugEnvRequested(System.getenv(LABPBR_DEBUG_ENV));
    static final boolean SIGNAL_MODE_NRC_ONLY = signalModeNrcOnly(SIGNAL_MODE_REQUEST,
        GUIDED_MODULATION, FULL_PRIMARY, RR_ALLOW, DEBUG_VIEW_REQUESTED,
        LABPBR_DEBUG_REQUESTED);
    /** Mirrors native `path_trace_rr_bypass_decision`: whether RR is expected to be skipped. */
    static final boolean GUIDED_RR_BYPASS = guidedRrBypass(GUIDED_MODULATION, FULL_PRIMARY,
        RR_ALLOW, RR_BYPASS_FORCED);

    private static final String COMPOSITE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> DirectDiffuse : register(t1);
        Texture2D<float4> IndirectDiffuse : register(t2);
        Texture2D<float4> DirectSpecular : register(t3);
        Texture2D<float4> IndirectSpecular : register(t4);
#if PT_GUIDE_DEDICATED
        // Dedicated full-resolution first-bounce guide (native u6 copied into this pass's own
        // RGBA8_UNORM target): rgb = linear diffuse albedo, a = (128 | F0_7) / 255 on a covered
        // primary hit, all-zero = sky/uncovered. This is the primary guide the composite uses;
        // the RR-denoised direct alphas below are only the fallback.
        Texture2D<float4> PrimaryGuide : register(t5);
#endif
#if PT_EMISSION_AVAILABLE
        // Dedicated full-resolution additive primary emission (native u10 copied into this
        // pass's own RGBA16F target): rgb = linear-HDR primary emission, zero on sky/dielectric.
        // Never touched by RR; at t6, with History at t7.
        Texture2D<float4> PrimaryEmission : register(t6);
#endif
#if PT_F0_GUIDE_DEDICATED
        // Optional full-RGB specular F0 guide (native u9 copied into this pass's own RGBA16F
        // target): rgb = sqrt(saturate(F0.rgb)) full coloured metal F0, alpha 1. RR only reads
        // u9 as its specularAlbedo guide; it is sampled at t8 after History at t7.
        Texture2D<float4> PrimarySpecularGuide : register(t8);
#endif

        static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
        float Luma(float3 c) { return dot(c, LUMA); }
        float3 NonNeg(float3 c) { return max(c, 0.0); }
        static const float PT_AMBIENT_BASE = 0.018;
        static const float PT_AMBIENT_INDIRECT = 0.045;
        static const float PT_SPECULAR_SCALE = 0.20;

        float3 SrgbToLinear(float3 c)
        {
            float3 lo = c / 12.92;
            float3 hi = pow(max((c + 0.055) / 1.055, 0.0), 2.4);
            return lerp(hi, lo, step(c, float3(0.04045, 0.04045, 0.04045)));
        }

        float3 LinearToSrgb(float3 c)
        {
            c = saturate(c);
            float3 lo = 12.92 * c;
            float3 hi = 1.055 * pow(max(c, 0.0), 1.0 / 2.4) - 0.055;
            return lerp(hi, lo, step(c, float3(0.0031308, 0.0031308, 0.0031308)));
        }

        float3 AcesFitted(float3 x)
        {
            x = max(x, 0.0);
            return saturate((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14));
        }

        // AMD RR 1.2.1 albedo-free contract (path-trace route): the first-bounce guide is
        // carried through the preserved direct-signal alpha channels while RR denoises the RGB
        // signals. DirectDiffuse.a = low half word, DirectSpecular.a = high half word of a
        // 31-bit payload (diffuse R8 | G8<<8 | B8<<16 | scalar F0 7 bits << 24); payload 0
        // (both direct alphas 0) = primary sky/uncovered. Half codes use the zero word or
        // exponent 1..30 only. Mirror of the encoder in rt_path_trace.hlsl and of the CPU
        // helpers in path_trace.rs.
        static const uint GUIDE_CODE_COUNT = 61440u;
        static const uint GUIDE_HALF_CODES = 30720u;

        uint GuideCodeFromWord(uint word)
        {
            if (word == 0u) return 0u;
            uint sign = word & 0x8000u;
            uint exponent = (word >> 10u) & 31u;
            uint mantissa = word & 1023u;
            return 1u + ((sign != 0u) ? GUIDE_HALF_CODES : 0u)
                + ((exponent - 1u) << 10u) + mantissa;
        }

        uint GuideCodeFromValue(float v)
        {
            return GuideCodeFromWord(f32tof16(v) & 0xFFFFu);
        }

        // Decodes the packed first-bounce guide. Returns false for the sky sentinel; on a
        // covered pixel diffuseAlbedo = BaseColor * (1 - metalness) and specularF0 is the
        // scalar reflectance the path shader removed from direct/indirect specular.
        bool DecodePrimaryGuide(float lowValue, float highValue,
                                out float3 diffuseAlbedo, out float specularF0)
        {
            uint payload = GuideCodeFromValue(highValue) * GUIDE_CODE_COUNT
                + GuideCodeFromValue(lowValue);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if (payload == 0u) return false;
            diffuseAlbedo = float3(payload & 255u, (payload >> 8u) & 255u,
                                   (payload >> 16u) & 255u) / 255.0;
            specularF0 = ((payload >> 24u) & 127u) / 127.0;
            return true;
        }

        // Dedicated RGBA8_UNORM guide decoder (mirror of rt_path_trace.hlsl PrimaryGuideDedicated
        // and path_trace.rs primary_guide_texel). Bit 7 of the alpha byte is the coverage flag, so
        // covered (a >= 128) and the all-zero sky sentinel are always distinguishable.
        bool DecodeDedicatedGuide(float4 guide, out float3 diffuseAlbedo, out float specularF0)
        {
            uint a = (uint)round(saturate(guide.a) * 255.0);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if ((a & 128u) == 0u) return false;
            diffuseAlbedo = saturate(guide.rgb);
            specularF0 = float(a & 127u) / 127.0;
            return true;
        }

        // Optional full-RGB specular F0 guide (u9 copy): RGBA16F rgb = sqrt(saturate(F0.rgb)),
        // alpha 1. Squaring recovers the coloured metal F0 (e.g. gold 1.0/0.77/0.34, copper
        // 0.95/0.64/0.54); neutral dielectrics and water/glass keep their scalar F0.
        float3 DecodeSpecularGuide(float4 guide)
        {
            float3 s = saturate(guide.rgb);
            return s * s;
        }

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
            float4 sceneRaw = SceneColor.Load(int3(p, 0));
            float3 scene = saturate(sceneRaw.rgb);
            float3 sceneLinear = SrgbToLinear(scene);
            float4 dd = DirectDiffuse.Load(int3(p, 0));
            float4 id = IndirectDiffuse.Load(int3(p, 0));
            float4 ds = DirectSpecular.Load(int3(p, 0));
            float4 is = IndirectSpecular.Load(int3(p, 0));
            float3 diffuseAlbedo;
            float specularF0Scalar;
#if PT_GUIDE_DEDICATED
            bool covered = DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), diffuseAlbedo, specularF0Scalar);
#else
            bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);
#endif
            float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);
#if PT_F0_GUIDE_DEDICATED
            specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));
#endif
            float coverage = covered ? 1.0 : 0.0;

            // Stage-B guided preview: the hybrid world colour carries raster textures, entities,
            // water colour and sky. Path-traced signals supply calibrated lighting/reflection
            // evidence instead of replacing those pixels with neutral-proxy path radiance.
            // Re-apply the first-bounce guide AFTER RR (denoising.md 5.1.1): the signals are
            // albedo-free, so multiply each bucket by its decoded first-bounce reflectance
            // before summing. This also reconstructs the raw (non-RR) signal when RR did not run.
            float3 diffuse = NonNeg(dd.rgb + id.rgb) * diffuseAlbedo;
            float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;
            float diffuseLum = Luma(diffuse);
            float specLum = Luma(specular);
            float indirectLum = Luma(NonNeg(id.rgb));

            // Exposure anchor: a lit neutral proxy (albedo .8, sun strength 4) gives diffuse
            // radiance near 0.5-0.9. This maps that range to a modest above-1 display gain, while
            // a near-zero diffuse signal (for example water, whose albedo is 0) leaves the hybrid
            // base unchanged instead of darkening it.
            const float GAIN_ANCHOR = 0.95;
#if PT_GUIDED_MODULATION
            float diffuseGain = clamp(0.66 + GAIN_ANCHOR * diffuseLum, 0.78, 1.55);
            float diffuseConfidence = smoothstep(0.004, 0.06, diffuseLum);
            diffuseGain = lerp(1.0, diffuseGain, diffuseConfidence);

            // Use the path-traced diffuse colour for coloured-GI tint (red/blue wall bleed)
            // without discarding the hybrid texture detail. Keep the tint bounded so a biased
            // single sample cannot recolour the frame.
            float3 tint = clamp(diffuse / max(diffuseLum, 0.01), 0.55, 1.55);
            tint = lerp(float3(1.0, 1.0, 1.0), tint, 0.30);

            float3 outColor = sceneLinear * diffuseGain * tint;

            // Low-level sky fill from the indirect-diffuse signal lifts path-traced shadow pits
            // without flattening direct light variation. Local-light energy is already part of
            // dd/id at the primary and bounce vertices (rtx_lights=1 feeds the existing grid).
            outColor += float3(0.55, 0.68, 0.90)
                * (PT_AMBIENT_BASE + PT_AMBIENT_INDIRECT * saturate(indirectLum));

            // Specular: use the path-traced reflection colour/luminance as highlight evidence,
            // tonemapped separately so water/glossy reflections remain visible over the hybrid
            // base rather than replacing it with black.
            float specTone = specLum / (1.0 + specLum);
            float3 specColor = specular / max(specLum, 0.01);
            outColor += clamp(specColor, 0.0, 2.0) * (specTone * PT_SPECULAR_SCALE);
#else
            // Guided modulation is experimental and off by default: RR-denoised path signals
            // produced a lagging additive environment/ghost mask over flat walls and tents.
            // Keep the raster carrier untouched; emission below and NRC/full-primary still run.
            float3 outColor = sceneLinear;
#endif

#if PT_EMISSION_AVAILABLE
            // Additive primary emission is scene-linear HDR, while outColor is the display-linear
            // guided radiance. ACES-fit the emission on its own before adding it, so emissive
            // blocks visibly glow and roll off instead of hard-clipping; zero-emission pixels
            // gain exactly zero and keep the existing guided formula unchanged.
            outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb));
#endif

            // Linear-HDR guided radiance: the carrier is sRGB-decoded and modulated in linear
            // light. This RGBA16F target is accumulated/reprojected in linear HDR before the
            // separate TONEMAP_PS applies exposure + ACES fit + sRGB encode.
            return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);
        }
        """.replace("static const float PT_SPECULAR_SCALE = 0.20;",
            "static const float PT_SPECULAR_SCALE = "
                + guidedSpecularLiteral(GUIDED_SPECULAR_SCALE) + ";");

    /**
     * Stage-C history variant: blends the previous stabilized preview with the current one using
     * a bounded neighbourhood clamp. Only bound when the camera/size/frame sequence is continuous;
     * camera cuts/discontinuities use {@link #COMPOSITE_PS} and re-seed the history.
     */
    private static final String COMPOSITE_HISTORY_PS = COMPOSITE_PS
        .replace("Texture2D<float4> IndirectSpecular : register(t4);",
            "Texture2D<float4> IndirectSpecular : register(t4);\n"
                + "        Texture2D<float4> History : register(t7);")
        .replace(
            "return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);",
            "float4 current = float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);\n"
                + "            float4 hist = History.Load(int3(p, 0));\n"
                + "            float3 lo = max(0.0, current.rgb * 0.75 - 0.02);\n"
                + "            float3 hi = current.rgb * 1.25 + 0.02;\n"
                + "            float3 ch = clamp(hist.rgb, lo, hi);\n"
                + "            current.rgb = lerp(current.rgb, ch, 0.65);\n"
                + "            return current;");

    /**
     * Final display encode. The guided composite's carrier is the already display-referred
     * RGBA8 world target decoded to linear, so applying ACES/exposure here a second time
     * washed sky pixels and double-tone-mapped terrain. Coverage-zero sky must round-trip
     * exactly; covered pixels are linear-light modulated and encoded once.
     */
    private static final String TONEMAP_PS = """
        Texture2D<float4> LinearColor : register(t0);
        float3 LinearToSrgb(float3 c)
        {
            c = saturate(c);
            float3 lo = 12.92 * c;
            float3 hi = 1.055 * pow(max(c, 0.0), 1.0 / 2.4) - 0.055;
            return lerp(hi, lo, step(c, float3(0.0031308, 0.0031308, 0.0031308)));
        }
        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
            float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);
            return float4(LinearToSrgb(c), 1.0);
        }
        """;

    /**
     * Full primary radiance reconstruction (opt-in {@code DX12_PT_FULL_PRIMARY=1}). Unlike the
     * default guided-raster preview this does not read the hybrid SceneColor carrier at all. It
     * re-applies the decoded first-bounce guide exactly once to each albedo-free RR bucket:
     * <pre>
     *   diffuse  = diffuseAlbedo * (NonNeg(DirectDiffuse.rgb) + NonNeg(IndirectDiffuse.rgb))
     *   specular = specularF0.rgb * (NonNeg(DirectSpecular.rgb) + NonNeg(IndirectSpecular.rgb))
     *   covered  = diffuse + specular
     *   sky      = NonNeg(DirectDiffuse.rgb)   // payload 0 sentinel, never guide-modulated
     * </pre>
     * Works unchanged for opaque surfaces (diffuseAlbedo = albedo*(1-metal), specularF0.rgb = full
     * resolved RGB F0: dielectric 0.04/0.055/0.07 or the LabPBR albedo-tinted metal F0), flat
     * proxy cubes (the path shader's proxy material resolution), and water/glass primary hits
     * (diffuseAlbedo = 1-F, specularF0.rgb = F replicated, matching the shader's Fresnel-
     * demodulated transmitted/reflected signals). When the optional full-RGB F0 guide copy is
     * unavailable, specularF0.rgb falls back to the scalar 7-bit u6/legacy F0 replicated across
     * RGB. No additional scaling constants exist in the contract; the only later scale is the
     * dedicated exposure/ACES/sRGB tone-map.
     */
    private static final String FULL_PRIMARY_PS = """
        Texture2D<float4> DirectDiffuse : register(t1);
        Texture2D<float4> IndirectDiffuse : register(t2);
        Texture2D<float4> DirectSpecular : register(t3);
        Texture2D<float4> IndirectSpecular : register(t4);
#if PT_GUIDE_DEDICATED
        // Dedicated full-resolution first-bounce guide (native u6 copied into this pass's own
        // RGBA8_UNORM target): rgb = linear diffuse albedo, a = (128 | F0_7) / 255 on a covered
        // primary hit, all-zero = sky/uncovered. RR never touches this texture.
        Texture2D<float4> PrimaryGuide : register(t5);
#endif
#if PT_EMISSION_AVAILABLE
        // Dedicated full-resolution linear-HDR primary emission (native u10 copied into this
        // pass's own RGBA16F target): additive radiance, zero on sky/dielectric. Never in RR.
        Texture2D<float4> PrimaryEmission : register(t6);
#endif
#if PT_F0_GUIDE_DEDICATED
        // Optional full-RGB specular F0 guide (native u9 copied into this pass's own RGBA16F
        // target): rgb = sqrt(saturate(F0.rgb)) full coloured metal F0, alpha 1. Sampled at t8
        // after History at t7; RR only reads u9, so this is the raygen's unfiltered F0.
        Texture2D<float4> PrimarySpecularGuide : register(t8);
#endif

#ifndef PT_FULL_DENOISE
#define PT_FULL_DENOISE 1
#endif
#ifndef PT_FULL_DENOISE_STRENGTH
#define PT_FULL_DENOISE_STRENGTH 1.0
#endif
#ifndef PT_FULL_HISTORY_VALIDATE
#define PT_FULL_HISTORY_VALIDATE 0
#endif
#ifndef PT_FULL_HISTORY_CLAMP_LO
#define PT_FULL_HISTORY_CLAMP_LO 0.75
#endif
#ifndef PT_FULL_HISTORY_CLAMP_HI
#define PT_FULL_HISTORY_CLAMP_HI 1.25
#endif
#ifndef PT_FULL_HISTORY_BIAS
#define PT_FULL_HISTORY_BIAS 0.02
#endif
#ifndef PT_FULL_HISTORY_WEIGHT
#define PT_FULL_HISTORY_WEIGHT 0.65
#endif

        float3 NonNeg(float3 c) { return max(c, 0.0); }

        // AMD RR 1.2.1 albedo-free guide contract; must stay in step with COMPOSITE_PS and
        // rt_path_trace.hlsl EncodePrimaryGuide / PrimaryGuidePayload.
        static const uint GUIDE_CODE_COUNT = 61440u;
        static const uint GUIDE_HALF_CODES = 30720u;

        uint GuideCodeFromWord(uint word)
        {
            if (word == 0u) return 0u;
            uint sign = word & 0x8000u;
            uint exponent = (word >> 10u) & 31u;
            uint mantissa = word & 1023u;
            return 1u + ((sign != 0u) ? GUIDE_HALF_CODES : 0u)
                + ((exponent - 1u) << 10u) + mantissa;
        }

        uint GuideCodeFromValue(float v)
        {
            return GuideCodeFromWord(f32tof16(v) & 0xFFFFu);
        }

        bool DecodePrimaryGuide(float lowValue, float highValue,
                                out float3 diffuseAlbedo, out float specularF0)
        {
            uint payload = GuideCodeFromValue(highValue) * GUIDE_CODE_COUNT
                + GuideCodeFromValue(lowValue);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if (payload == 0u) return false;
            diffuseAlbedo = float3(payload & 255u, (payload >> 8u) & 255u,
                                   (payload >> 16u) & 255u) / 255.0;
            specularF0 = ((payload >> 24u) & 127u) / 127.0;
            return true;
        }

        // Dedicated RGBA8_UNORM guide decoder; identical to COMPOSITE_PS / MATERIAL_DEBUG.
        bool DecodeDedicatedGuide(float4 guide, out float3 diffuseAlbedo, out float specularF0)
        {
            uint a = (uint)round(saturate(guide.a) * 255.0);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if ((a & 128u) == 0u) return false;
            diffuseAlbedo = saturate(guide.rgb);
            specularF0 = float(a & 127u) / 127.0;
            return true;
        }

        // Optional full-RGB specular F0 guide (u9 copy): RGBA16F rgb = sqrt(saturate(F0.rgb)),
        // alpha 1. Squaring recovers the coloured metal F0; identical to COMPOSITE_PS.
        float3 DecodeSpecularGuide(float4 guide)
        {
            float3 s = saturate(guide.rgb);
            return s * s;
        }

#if PT_FULL_HISTORY_VALIDATE
        // Per-pixel history validity signature stored in the linear-HDR buffer's unused alpha
        // channel. Sky/uncovered is 0.0; a covered primary hit is 0.5..1.0 with 256 hash levels
        // derived from the quantized decoded guide (8-bit diffuseAlbedo, 7-bit RGB F0). The
        // hash is deterministic for a material, so a history sample whose alpha differs was
        // written for a different coverage bit or guide material (jittered silhouette, changed
        // albedo/F0) and must not be blended into this pixel.
        float FullPrimaryHistoryTag(bool covered, float3 diffuseAlbedo, float3 specularF0)
        {
            if (!covered) return 0.0;
            uint3 a = (uint3)round(saturate(diffuseAlbedo) * 255.0);
            uint3 f = (uint3)round(saturate(specularF0) * 127.0);
            uint h = (a.x * 73856093u) ^ (a.y * 19349663u) ^ (a.z * 83492791u)
                ^ (f.x * 2971215073u) ^ (f.y * 3892314119u) ^ (f.z * 1000003u);
            h = (h ^ (h >> 13u)) * 1274126177u;
            h = h ^ (h >> 16u);
            return 0.5 + 0.5 * (float)(h & 255u) / 255.0;
        }
#endif

        // Neighbour reconstruction for the full-primary spatial denoise: the identical
        // reapply-once contract as main() (guide multiplied once, sky sentinel unmodulated).
        float3 FullPrimaryNeighbour(uint2 q, out bool nCovered, out float3 nDiffuseAlbedo,
                                    out float3 nSpecularF0)
        {
            float4 ndd = DirectDiffuse.Load(int3(q, 0));
            float4 nid = IndirectDiffuse.Load(int3(q, 0));
            float4 nds = DirectSpecular.Load(int3(q, 0));
            float4 nis = IndirectSpecular.Load(int3(q, 0));
            float nSpecularF0Scalar;
#if PT_GUIDE_DEDICATED
            nCovered = DecodeDedicatedGuide(PrimaryGuide.Load(int3(q, 0)), nDiffuseAlbedo,
                nSpecularF0Scalar);
#else
            nCovered = DecodePrimaryGuide(ndd.a, nds.a, nDiffuseAlbedo, nSpecularF0Scalar);
#endif
            nSpecularF0 = float3(nSpecularF0Scalar, nSpecularF0Scalar, nSpecularF0Scalar);
#if PT_F0_GUIDE_DEDICATED
            nSpecularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(q, 0)));
#endif
            float3 nDiffuse = nDiffuseAlbedo * (NonNeg(ndd.rgb) + NonNeg(nid.rgb));
            float3 nSpecular = nSpecularF0 * (NonNeg(nds.rgb) + NonNeg(nis.rgb));
            return nCovered ? (nDiffuse + nSpecular) : NonNeg(ndd.rgb);
        }

#if PT_FULL_DENOISE
        // 3x3 spatial reconstruction filter (default on for full-primary; disabled by
        // DX12_PT_FULL_PRIMARY_DENOISE=0). A neighbour contributes only when it has the same
        // coverage sentinel and a similar decoded first-bounce guide (diffuseAlbedo + RGB F0),
        // so noise in the RR-denoised signals is averaged inside a material and inside sky
        // without smearing across material/silhouette edges. Weights depend on the guide only,
        // never on the noisy radiance, so noisy water/specular neighbours still average.
        float3 DenoiseFullPrimary(uint2 p, float3 center, bool covered, float3 diffuseAlbedo,
                                  float3 specularF0)
        {
            uint extentW, extentH, extentLevels;
            DirectDiffuse.GetDimensions(0, extentW, extentH, extentLevels);
            int2 maxQ = int2(max(extentW, 1u) - 1u, max(extentH, 1u) - 1u);
            float3 sum = center;
            float weightSum = 1.0;
            [unroll] for (int dy = -1; dy <= 1; ++dy)
            {
                [unroll] for (int dx = -1; dx <= 1; ++dx)
                {
                    if (dx == 0 && dy == 0) continue;
                    int2 q = clamp(int2(p) + int2(dx, dy), int2(0, 0), maxQ);
                    bool nCovered;
                    float3 nDiffuseAlbedo;
                    float3 nSpecularF0;
                    float3 nRadiance = FullPrimaryNeighbour((uint2)q, nCovered, nDiffuseAlbedo,
                        nSpecularF0);
                    if (nCovered != covered) continue;
                    float3 dAlbedo = nDiffuseAlbedo - diffuseAlbedo;
                    float3 dF0 = nSpecularF0 - specularF0;
                    float guideDist2 = dot(dAlbedo, dAlbedo) + 2.0 * dot(dF0, dF0);
                    float w = exp(-guideDist2 / (2.0 * 0.12 * 0.12));
                    sum += nRadiance * w;
                    weightSum += w;
                }
            }
            return sum / max(weightSum, 1.0e-5);
        }
#endif

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
            float4 dd = DirectDiffuse.Load(int3(p, 0));
            float4 id = IndirectDiffuse.Load(int3(p, 0));
            float4 ds = DirectSpecular.Load(int3(p, 0));
            float4 is = IndirectSpecular.Load(int3(p, 0));
            float3 diffuseAlbedo;
            float specularF0Scalar;
#if PT_GUIDE_DEDICATED
            bool covered = DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), diffuseAlbedo, specularF0Scalar);
#else
            bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);
#endif
            float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);
#if PT_F0_GUIDE_DEDICATED
            specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));
#endif

            // RR can ring negative; clamp each denoised bucket before it is weighted by the
            // non-negative guide. The guide is re-applied once, after RR, exactly as contracted.
            float3 diffuse = diffuseAlbedo * (NonNeg(dd.rgb) + NonNeg(id.rgb));
            float3 specular = specularF0 * (NonNeg(ds.rgb) + NonNeg(is.rgb));
            // Payload 0 is the primary-sky / uncovered sentinel: DirectDiffuse.rgb already holds
            // the physical SkyRadiance() and is never re-modulated. All other buckets are zero.
            float3 radiance = covered ? (diffuse + specular) : NonNeg(dd.rgb);
#if PT_FULL_DENOISE
            // Spatial denoise of the re-applied reconstruction before the additive emission.
            float3 denoised = DenoiseFullPrimary(p, radiance, covered, diffuseAlbedo, specularF0);
            radiance = lerp(radiance, denoised, PT_FULL_DENOISE_STRENGTH);
#endif
#if PT_EMISSION_AVAILABLE
            // Additive primary emission is already linear scene radiance and is added BEFORE
            // exposure -> ACES -> sRGB. Sky writes zero, so its sentinel path is unchanged.
            radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb);
#endif
            // Linear HDR radiance; exposure + ACES + sRGB happen once in TONEMAP_FULL_PRIMARY_PS.
            // Alpha is the history coverage/guide tag when validation is compiled in, otherwise
            // the historical constant 1.0 (RGB is identical either way; the tone-map reads rgb).
#if PT_FULL_HISTORY_VALIDATE
            float historyTag = FullPrimaryHistoryTag(covered, diffuseAlbedo, specularF0);
#else
            float historyTag = 1.0;
#endif
            return float4(radiance, historyTag);
        }
        """;

    /**
     * Stage-C history variant of the full-primary reconstruction. Same camera-continuity gate,
     * relative linear-HDR clamp and 0.65 history mix as {@link #COMPOSITE_HISTORY_PS}; never
     * selected for the material-debug view.
     */
    private static final String FULL_PRIMARY_HISTORY_PS = FULL_PRIMARY_PS
        .replace("Texture2D<float4> IndirectSpecular : register(t4);",
            "Texture2D<float4> IndirectSpecular : register(t4);\n"
                + "        Texture2D<float4> History : register(t7);")
        .replace(
            "return float4(radiance, historyTag);",
            "float4 current = float4(radiance, historyTag);\n"
                + "            float4 hist = History.Load(int3(p, 0));\n"
                + "            float3 lo = max(0.0, current.rgb * PT_FULL_HISTORY_CLAMP_LO"
                + " - PT_FULL_HISTORY_BIAS);\n"
                + "            float3 hi = current.rgb * PT_FULL_HISTORY_CLAMP_HI"
                + " + PT_FULL_HISTORY_BIAS;\n"
                + "            float3 ch = clamp(hist.rgb, lo, hi);\n"
                + "#if PT_FULL_HISTORY_VALIDATE\n"
                + "            bool curCovered = current.a >= 0.5;\n"
                + "            bool histCovered = hist.a >= 0.5;\n"
                + "            bool validTag = curCovered == histCovered\n"
                + "                && abs(current.a - hist.a) <= 0.0015;\n"
                + "            if (!validTag || any(isnan(hist.rgb)) || any(isinf(hist.rgb)))\n"
                + "            {\n"
                + "                return current;\n"
                + "            }\n"
                + "#endif\n"
                + "            current.rgb = lerp(current.rgb, ch, PT_FULL_HISTORY_WEIGHT);\n"
                + "            return current;");

    /**
     * Once-per-frame 1x1 auto-exposure gain pass for the opt-in full-primary preview. It
     * evaluates the identical 8x8 stratified highlight-robust log-average that every tone-map
     * pixel used to recompute (FullPrimaryAutoExposure in TONEMAP_FULL_PRIMARY_TEMPLATE_PS),
     * writes {@code (finalGain, rawGain, avgLum, 1)} into a 1x1 RGBA16F target, and the tone-map
     * consumes {@code r} from {@code t1}. With {@code PT_GAIN_HISTORY 1} the gain is smoothed
     * against the previous frame's 1x1 target: {@code lerp(prev, raw, alpha)} followed by a
     * per-frame ratio clamp. The Java side selects the no-history pipeline on the first frame,
     * after a camera cut/teleport, mode/size change or frame gap, so the EMA always reseeds
     * from the raw gain. Default alpha is 0 (EMA off) and the default compile uses 1.0; the
     * seed pipeline can always run unchanged.
     */
    private static final String FULL_PRIMARY_GAIN_PS = """
        Texture2D<float4> LinearColor : register(t0);
        Texture2D<float4> PreviousGain : register(t1);
#ifndef PT_FULL_AUTO_KEY
#define PT_FULL_AUTO_KEY 0.10
#endif
#ifndef PT_FULL_EXPOSURE_EMA_ALPHA
#define PT_FULL_EXPOSURE_EMA_ALPHA 0.25
#endif
#ifndef PT_FULL_EXPOSURE_EMA_STEP
#define PT_FULL_EXPOSURE_EMA_STEP 2.0
#endif
#ifndef PT_GAIN_HISTORY
#define PT_GAIN_HISTORY 0
#endif

        static const float PT_AUTO_LUM_FLOOR = 0.01;
        static const float PT_AUTO_HIGHLIGHT = 0.75;
        static const float PT_AUTO_MIN_GAIN = 0.05;
        static const float PT_AUTO_MAX_GAIN = 8.0;
        static const float3 PT_LUMA = float3(0.2126, 0.7152, 0.0722);

        // Same samples, highlight cutoff, luminance floor/cap and gain clamp as
        // FullPrimaryAutoExposure() in TONEMAP_FULL_PRIMARY_TEMPLATE_PS. Keep the two bodies
        // in step: PathTraceFullPrimaryQualityTest compares their normalized text.
        float FullPrimaryRawGain(out float avgLum)
        {
            uint w, h, levels;
            LinearColor.GetDimensions(0, w, h, levels);
            uint maxX = max(w, 1u) - 1u;
            uint maxY = max(h, 1u) - 1u;
            float logAll = 0.0;
            float logLit = 0.0;
            uint litCount = 0u;
            [unroll] for (int gy = 0; gy < 8; ++gy)
            {
                [unroll] for (int gx = 0; gx < 8; ++gx)
                {
                    uint sx = min((uint)((gx + 0.5) * 0.125 * (float)w), maxX);
                    uint sy = min((uint)((gy + 0.5) * 0.125 * (float)h), maxY);
                    float3 s = max(LinearColor.Load(int3(sx, sy, 0)).rgb, 0.0);
                    float lum = clamp(dot(s, PT_LUMA), PT_AUTO_LUM_FLOOR, 64.0);
                    float lg = log(lum);
                    logAll += lg;
                    if (lum <= PT_AUTO_HIGHLIGHT)
                    {
                        logLit += lg;
                        litCount++;
                    }
                }
            }
            float logSum = logAll;
            float count = 64.0;
            if (litCount >= 8u)
            {
                logSum = logLit;
                count = (float)litCount;
            }
            avgLum = exp(logSum / count);
            return clamp(PT_FULL_AUTO_KEY / max(avgLum, PT_AUTO_LUM_FLOOR),
                PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);
        }

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float avgLum;
            float raw = FullPrimaryRawGain(avgLum);
            float gain = raw;
#if PT_GAIN_HISTORY
            float prev = PreviousGain.Load(int3(0, 0, 0)).r;
            if (isfinite(prev) && prev > 0.0)
            {
                float mixed = lerp(prev, raw, PT_FULL_EXPOSURE_EMA_ALPHA);
                float step = max(PT_FULL_EXPOSURE_EMA_STEP, 1.0);
                mixed = clamp(mixed, prev / step, prev * step);
                gain = clamp(mixed, PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);
            }
#endif
            // r = final/smoothed auto gain (multiplied by the tone-map), g = raw per-frame gain,
            // b = highlight-robust average luminance, a = 1. A 1x1 RGBA16F target is readable by
            // dx12RtRadianceStats for the periodic gain log (r/g/b become the band RGB means).
            return float4(gain, raw, avgLum, 1.0);
        }
        """;

    /**
     * Dedicated full-primary display transfer. The reconstructed RGBA16F buffer is true linear
     * scene radiance (physical sun/sky scale; sun strength 4.0, firefly clamp 64), not the
     * display-referred carrier the default guided preview works on. Apply exposure once, then the
     * Narkowicz ACES fit (same constants as the guided shader's AcesFitted helper), then one sRGB
     * OETF encode into the display colour target. Output 1.0 is SDR white / HDR paper white: the
     * later HDR blit multiplies that linear display value by paperWhiteNits as it does for every
     * other world pixel, so no nits value is baked into this pass.
     */
    private static final String TONEMAP_FULL_PRIMARY_TEMPLATE_PS = """
        Texture2D<float4> LinearColor : register(t0);
#if PT_FULL_GAIN_PASS
        // 1x1 RGBA16F auto-exposure gain target from FULL_PRIMARY_GAIN_PS: r = final (EMA)
        // gain, g = raw per-frame gain, b = highlight-robust average luminance.
        Texture2D<float4> AutoExposure : register(t1);
#endif
        static const float PT_EXPOSURE = __PT_FULL_EXPOSURE__;
#ifndef PT_FULL_AUTO_EXPOSURE
#define PT_FULL_AUTO_EXPOSURE 1
#endif
#ifndef PT_FULL_GAIN_PASS
#define PT_FULL_GAIN_PASS 0
#endif
#ifndef PT_FULL_AUTO_KEY
#define PT_FULL_AUTO_KEY 0.10
#endif
#ifndef PT_FULL_TONEMAP_REINHARD
#define PT_FULL_TONEMAP_REINHARD 0
#endif

        float3 LinearToSrgb(float3 c)
        {
            c = saturate(c);
            float3 lo = 12.92 * c;
            float3 hi = 1.055 * pow(max(c, 0.0), 1.0 / 2.4) - 0.055;
            return lerp(hi, lo, step(c, float3(0.0031308, 0.0031308, 0.0031308)));
        }

        float3 AcesFitted(float3 x)
        {
            x = max(x, 0.0);
            return saturate((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14));
        }

#if PT_FULL_AUTO_EXPOSURE
        // Screen-space log-average auto-exposure for the opt-in full-primary preview.
        // Every pixel evaluates the same 8x8 stratified grid of Load points from the linear-HDR
        // buffer, so the scale is global and spatially uniform. The statistic is a
        // highlight-robust geometric mean of luminance: samples above 0.75 scene-linear (sky,
        // haze, emissive highlights) are excluded when at least 8 of the 64 samples remain; if
        // fewer remain, the full-frame mean is used. Luminance is floored at 0.01 and capped at
        // 64 (the path shader's firefly clamp) before the log average. The gain targets
        // PT_FULL_AUTO_KEY (default 0.10 scene-linear -> about 0.39 sRGB average after the ACES
        // fit; measured on the round-19 capture: 4.0x gain, 0% clipped) and is clamped to
        // [0.05, 8.0] so a nearly black or nearly white frame cannot
        // produce an unbounded scale.
        static const float PT_AUTO_LUM_FLOOR = 0.01;
        static const float PT_AUTO_HIGHLIGHT = 0.75;
        static const float PT_AUTO_MIN_GAIN = 0.05;
        static const float PT_AUTO_MAX_GAIN = 8.0;
        static const float3 PT_LUMA = float3(0.2126, 0.7152, 0.0722);

        float FullPrimaryAutoExposure()
        {
            uint w, h, levels;
            LinearColor.GetDimensions(0, w, h, levels);
            uint maxX = max(w, 1u) - 1u;
            uint maxY = max(h, 1u) - 1u;
            float logAll = 0.0;
            float logLit = 0.0;
            uint litCount = 0u;
            [unroll] for (int gy = 0; gy < 8; ++gy)
            {
                [unroll] for (int gx = 0; gx < 8; ++gx)
                {
                    uint sx = min((uint)((gx + 0.5) * 0.125 * (float)w), maxX);
                    uint sy = min((uint)((gy + 0.5) * 0.125 * (float)h), maxY);
                    float3 s = max(LinearColor.Load(int3(sx, sy, 0)).rgb, 0.0);
                    float lum = clamp(dot(s, PT_LUMA), PT_AUTO_LUM_FLOOR, 64.0);
                    float lg = log(lum);
                    logAll += lg;
                    if (lum <= PT_AUTO_HIGHLIGHT)
                    {
                        logLit += lg;
                        litCount++;
                    }
                }
            }
            float logSum = logAll;
            float count = 64.0;
            if (litCount >= 8u)
            {
                logSum = logLit;
                count = (float)litCount;
            }
            float avgLum = exp(logSum / count);
            return clamp(PT_FULL_AUTO_KEY / max(avgLum, PT_AUTO_LUM_FLOOR),
                PT_AUTO_MIN_GAIN, PT_AUTO_MAX_GAIN);
        }
#endif

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
            float3 c = max(LinearColor.Load(int3(p, 0)).rgb, 0.0);
#if PT_FULL_AUTO_EXPOSURE
#if PT_FULL_GAIN_PASS
            // Once-per-frame 1x1 gain pass (default): one constant Load, no per-pixel grid.
            c *= AutoExposure.Load(int3(0, 0, 0)).r;
#else
            // Fallback (DX12_PT_FULL_PRIMARY_GAIN_PASS=0): the original per-pixel evaluation of
            // the same 8x8 grid. Kept for pixel-exact A/B and as a safe opt-out.
            c *= FullPrimaryAutoExposure();
#endif
#endif
#if PT_FULL_TONEMAP_REINHARD
            // Optional classic Reinhard fit (DX12_PT_FULL_PRIMARY_TONEMAP=reinhard); no ACES.
            float3 x = c * PT_EXPOSURE;
            c = x / (1.0 + x);
#else
            c = AcesFitted(c * PT_EXPOSURE);
#endif
            return float4(LinearToSrgb(c), 1.0);
        }
        """;

    /**
     * Material-debug shader body; the active view is prepended as {@code #define PT_DEBUG_VIEW N}
     * from {@link #MATERIAL_DEBUG_MODE}. Only the decoded first-bounce guide is shown — the four
     * RR RGB buckets are ignored, so the view isolates exactly what the path shader packed:
     * <ul>
     *   <li>view 1 (mosaic): left third diffuseAlbedo, middle third scalar specularF0 (warm
     *       gray), right third derived high-F0 / metal-likely mask;</li>
     *   <li>view 2 (albedo): diffuseAlbedo;</li>
     *   <li>view 3 (f0): specularF0 as warm gray;</li>
     *   <li>view 4 (metal): smoothstep(0.08, 0.50, specularF0) as green (low) to yellow (high)
     *       on a dark blue background.</li>
     * </ul>
     * Linear values are encoded to sRGB by the existing TONEMAP_PS (no ACES, no exposure, no
     * history). Only diffuseAlbedo (linear RGB8) and scalar specularF0 (7-bit) exist in the
     * preserved signal alphas; roughness and the shading normal are written by the path shader to
     * the NRC bridge guide textures u4/u5, which this pass does not bind, so they are not shown.
     */
    private static final String MATERIAL_DEBUG_BASE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> DirectDiffuse : register(t1);
        Texture2D<float4> IndirectDiffuse : register(t2);
        Texture2D<float4> DirectSpecular : register(t3);
        Texture2D<float4> IndirectSpecular : register(t4);

#if PT_GUIDE_DEDICATED
        // Dedicated full-resolution first-bounce guide (native u6 copied into this pass's own
        // RGBA8_UNORM target): rgb = linear diffuse albedo, a = (128 | F0_7) / 255 on a covered
        // primary hit, all-zero = sky/uncovered.
        Texture2D<float4> PrimaryGuide : register(t5);
#endif
#if PT_F0_GUIDE_DEDICATED
        // Optional full-RGB specular F0 guide (native u9 copied into this pass's own RGBA16F
        // target): rgb = sqrt(saturate(F0.rgb)) full coloured metal F0, alpha 1, at t8.
        Texture2D<float4> PrimarySpecularGuide : register(t8);
#endif

        static const uint GUIDE_CODE_COUNT = 61440u;
        static const uint GUIDE_HALF_CODES = 30720u;

        uint GuideCodeFromWord(uint word)
        {
            if (word == 0u) return 0u;
            uint sign = word & 0x8000u;
            uint exponent = (word >> 10u) & 31u;
            uint mantissa = word & 1023u;
            return 1u + ((sign != 0u) ? GUIDE_HALF_CODES : 0u)
                + ((exponent - 1u) << 10u) + mantissa;
        }

        uint GuideCodeFromValue(float v)
        {
            return GuideCodeFromWord(f32tof16(v) & 0xFFFFu);
        }

        bool DecodePrimaryGuide(float lowValue, float highValue,
                                out float3 diffuseAlbedo, out float specularF0)
        {
            uint payload = GuideCodeFromValue(highValue) * GUIDE_CODE_COUNT
                + GuideCodeFromValue(lowValue);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if (payload == 0u) return false;
            diffuseAlbedo = float3(payload & 255u, (payload >> 8u) & 255u,
                                   (payload >> 16u) & 255u) / 255.0;
            specularF0 = ((payload >> 24u) & 127u) / 127.0;
            return true;
        }

        // Dedicated RGBA8_UNORM guide decoder; identical to COMPOSITE_PS / FULL_PRIMARY.
        bool DecodeDedicatedGuide(float4 guide, out float3 diffuseAlbedo, out float specularF0)
        {
            uint a = (uint)round(saturate(guide.a) * 255.0);
            diffuseAlbedo = float3(0.0, 0.0, 0.0);
            specularF0 = 0.0;
            if ((a & 128u) == 0u) return false;
            diffuseAlbedo = saturate(guide.rgb);
            specularF0 = float(a & 127u) / 127.0;
            return true;
        }

        // Optional full-RGB specular F0 guide (u9 copy): RGBA16F rgb = sqrt(saturate(F0.rgb)),
        // alpha 1. Squaring recovers the coloured metal F0; identical to COMPOSITE_PS.
        float3 DecodeSpecularGuide(float4 guide)
        {
            float3 s = saturate(guide.rgb);
            return s * s;
        }

        float3 F0View(float3 specularF0)
        {
            // True colour of the F0 guide: neutral dielectrics stay gray, gold/copper metals
            // show their warm LabPBR albedo-tinted F0 directly.
            return specularF0;
        }

        float3 MetalLikely(float3 specularF0)
        {
            // Dielectric F0 is <= 0.07 in this path (0.04 default, 0.055/0.07 specular/glass);
            // LabPBR metalness lerps F0 toward the block albedo. 0.08..0.50 on the strongest
            // channel therefore marks "above dielectric ceiling", not an exact metalness.
            float m = smoothstep(0.08, 0.50, max(specularF0.r, max(specularF0.g, specularF0.b)));
            return lerp(float3(0.02, 0.06, 0.16), float3(0.08, 0.95, 0.35), m);
        }

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
            float4 dd = DirectDiffuse.Load(int3(p, 0));
            float4 ds = DirectSpecular.Load(int3(p, 0));
            float3 diffuseAlbedo;
            float specularF0Scalar;
#if PT_GUIDE_DEDICATED
            bool covered = DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), diffuseAlbedo, specularF0Scalar);
#else
            bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);
#endif
            float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);
#if PT_F0_GUIDE_DEDICATED
            specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));
#endif
            // Dark blue-gray backdrop makes uncovered sky and a black metallic diffuse panel
            // distinguishable. Visibility is zero for the sentinel, so no guide value leaks.
            if (!covered) return float4(0.012, 0.016, 0.024, 1.0);
            if (PT_DEBUG_VIEW == 2) return float4(diffuseAlbedo, 1.0);
            if (PT_DEBUG_VIEW == 3) return float4(F0View(specularF0), 1.0);
            if (PT_DEBUG_VIEW == 4) return float4(MetalLikely(specularF0), 1.0);
            float panel = saturate(uv.x) * 3.0;
            if (panel < 1.0) return float4(diffuseAlbedo, 1.0);
            if (panel < 2.0) return float4(F0View(specularF0), 1.0);
            return float4(MetalLikely(specularF0), 1.0);
        }
        """;

    static final String MATERIAL_DEBUG_PS =
        "#define PT_DEBUG_VIEW " + MATERIAL_DEBUG_MODE + "\n" + MATERIAL_DEBUG_BASE_PS;

    /**
     * Primary-emission channel debug view (opt-in {@code DX12_PT_EMISSION_DEBUG} or
     * {@code DX12_PT_MATERIAL_DEBUG=emission}). Reads only the copied {@code t6} emission
     * texture; it never touches the four RR signals, the guide or the raster carrier, so it
     * isolates exactly what the path raygen wrote to native {@code u10}. The view is compiled
     * with {@code PT_EMISSION_DEBUG_VIEW 1} (raw) or {@code 2} (brightness) and still carries
     * the dense preview binding table (the emission SRV is t6).
     * <ul>
     *   <li>raw: {@code saturate(rgb * 0.25)} display-linear, encoded once by {@code TONEMAP_PS}:
     *       linear 0.25 -> 0.5 sRGB-ish, linear 4.0 -> white;</li>
     *   <li>brightness: {@code AcesFitted(rgb * 2.0)}, the same Narkowicz fit the guided preview
     *       applies to the emission (with a 2x exposure so small values are visible);</li>
     *   <li>uncovered/sky ({@code alpha < 0.5}): constant dark blue-gray
     *       {@code (0.012, 0.016, 0.024)} so sky is distinguishable from a covered, truly
     *       black (zero-emission) hit;</li>
     *   <li>emission copy unavailable ({@code PT_EMISSION_AVAILABLE 0}): solid magenta
     *       {@code (1, 0, 1)}: t6 was not written this frame, so nothing is read.</li>
     * </ul>
     */
    private static final String EMISSION_DEBUG_BASE_PS = """
        // Dense preview table: t0..t5 are bound but unused; the emission copy is t6.
        Texture2D<float4> PrimaryEmission : register(t6);

        float3 AcesFitted(float3 x)
        {
            x = max(x, 0.0);
            return saturate((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14));
        }

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            uint2 p = (uint2)max(position.xy, float2(0.0, 0.0));
#if PT_EMISSION_AVAILABLE
            float4 raw = PrimaryEmission.Load(int3(p, 0));
            // u10 alpha is the covered-hit flag (1 covered, 0 sky); rgb is already zero on sky
            // and on primary dielectric entries. Sky gets its own sentinel so a covered
            // zero-emission hit (black) cannot be confused with uncovered pixels.
            if (raw.a < 0.5) return float4(0.012, 0.016, 0.024, 1.0);
            float3 rgb = max(raw.rgb, 0.0);
#if PT_EMISSION_DEBUG_VIEW == 1
            // Raw linear channel, quarter scale: linear 1.0 -> 0.25, linear 4.0 -> 1.0 before
            // the plain sRGB encode of TONEMAP_PS.
            return float4(saturate(rgb * 0.25), 1.0);
#else
            // ACES-fitted brightness (x2 exposure) for small emission values; display-linear,
            // then the plain sRGB encode of TONEMAP_PS.
            return float4(AcesFitted(rgb * 2.0), 1.0);
#endif
#else
            // dx12RtPathTraceEmissionCopy returned false this frame: t6 holds no fresh data.
            return float4(1.0, 0.0, 1.0, 1.0);
#endif
        }
        """;

    static final String EMISSION_DEBUG_PS =
        "#define PT_EMISSION_DEBUG_VIEW " + EMISSION_DEBUG_VIEW + "\n" + EMISSION_DEBUG_BASE_PS;

    static final String TONEMAP_FULL_PRIMARY_PS = TONEMAP_FULL_PRIMARY_TEMPLATE_PS.replace(
        "__PT_FULL_EXPOSURE__", Float.toString(FULL_PRIMARY_EXPOSURE));

    /** Same on/off vocabulary as {@link RtOptions#flag(String)}; default off. */
    static boolean flag(String value) {
        if (value == null) {
            return false;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "1":
            case "on":
            case "true":
            case "yes":
                return true;
            default:
                return false;
        }
    }

    /**
     * Whether the native path-trace four-signal RR dispatch is expected to be bypassed for this
     * process. Mirror of {@code redstone_ffx::rayregen::path_trace_rr_bypass_decision}: the
     * default guided-modulation-off passthrough and the guided-modulation opt-in both run on the
     * raw path signals unless {@code DX12_PT_RR_ALLOW=1}, the full-primary preview keeps RR, and
     * {@code DX12_PT_RR_BYPASS=1} forces raw for any mode. Display aid only: the native
     * `[rt-denoise] path-trace 4-signal RR bypassed` evidence line is authoritative for whether RR
     * actually ran.
     */
    static boolean guidedRrBypass(boolean guidedModulation, boolean fullPrimary,
                                  boolean rrAllow, boolean forceBypass) {
        return forceBypass || (!fullPrimary && !rrAllow);
    }

    /**
     * Parse {@code DX12_PT_SIGNAL_MODE}. Unset/blank/auto and nrc/nrc-only/fast request the
     * NRC-only fast path when eligible; full/all/off/0/false/no and unknown values keep the
     * previous four-signal work (fail closed). Native mirrors this parser in
     * {@code redstone_rt::path_trace::path_trace_signal_mode_from_env}.
     */
    static int signalModeRequest(String value) {
        if (value == null) {
            return SIGNAL_MODE_AUTO;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "":
            case "auto":
                return SIGNAL_MODE_AUTO;
            case "nrc":
            case "nrc-only":
            case "nrc_only":
            case "fast":
                return SIGNAL_MODE_NRC;
            case "full":
            case "all":
            case "off":
            case "0":
            case "false":
            case "no":
                return SIGNAL_MODE_FULL;
            default:
                return SIGNAL_MODE_FULL;
        }
    }

    /** Stable short label for the path signal mode evidence line and tests. */
    static String signalModeName(int request) {
        switch (request) {
            case SIGNAL_MODE_AUTO:
                return "auto";
            case SIGNAL_MODE_NRC:
                return "nrc";
            case SIGNAL_MODE_FULL:
                return "full";
            default:
                return "full";
        }
    }

    /**
     * Conservative debug-env check shared with the native gate: unset/blank/off-like values are
     * off, any other value disables NRC-only so a diagnostic request never loses its inputs.
     */
    static boolean debugEnvRequested(String value) {
        if (value == null) {
            return false;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "":
            case "0":
            case "off":
            case "false":
            case "no":
                return false;
            default:
                return true;
        }
    }

    /**
     * Effective NRC-only gate. {@code auto}/{@code nrc} enable it only for the default guided
     * passthrough with no debug probe and no RR-denoised guided-bucket request; {@code full} and
     * every non-eligible consumer keep the previous four-signal shader work.
     */
    static boolean signalModeNrcOnly(int request, boolean guidedModulation,
                                     boolean fullPrimary, boolean rrAllow,
                                     boolean debugView, boolean labpbrDebug) {
        if (request != SIGNAL_MODE_AUTO && request != SIGNAL_MODE_NRC) {
            return false;
        }
        return !guidedModulation && !fullPrimary && !rrAllow && !debugView && !labpbrDebug;
    }

    /**
     * Parse {@code DX12_PT_MATERIAL_DEBUG}. Off: null/blank, 0, off, false, no. Mosaic: 1, on,
     * true, yes, mosaic, material, all. Single views: albedo/diffuse (2), f0/specular (3),
     * metal/metallic (4); emission (5) selects the dedicated raw emission debug view instead of
     * a guide panel. Unknown values are off (the default preview), never a silent remap.
     */
    static int materialDebugMode(String value) {
        if (value == null) {
            return DEBUG_OFF;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "":
            case "0":
            case "off":
            case "false":
            case "no":
                return DEBUG_OFF;
            case "1":
            case "on":
            case "true":
            case "yes":
            case "mosaic":
            case "material":
            case "all":
                return DEBUG_MOSAIC;
            case "2":
            case "albedo":
            case "diffuse":
                return DEBUG_ALBEDO;
            case "3":
            case "f0":
            case "specular":
                return DEBUG_F0;
            case "4":
            case "metal":
            case "metallic":
                return DEBUG_METAL;
            case "emission":
            case "emissive":
                return DEBUG_EMISSION;
            default:
                return DEBUG_OFF;
        }
    }

    /**
     * Parse {@code DX12_PT_EMISSION_DEBUG}. Off: null/blank, 0, off, false, no. Raw:
     * 1/on/true/yes/raw/linear. Brightness: 2/brightness/aces/tonemap. Unknown values are off,
     * never a silent remap.
     */
    static int emissionDebugMode(String value) {
        if (value == null) {
            return EMISSION_DEBUG_OFF;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "":
            case "0":
            case "off":
            case "false":
            case "no":
                return EMISSION_DEBUG_OFF;
            case "1":
            case "on":
            case "true":
            case "yes":
            case "raw":
            case "linear":
                return EMISSION_DEBUG_RAW;
            case "2":
            case "brightness":
            case "bright":
            case "aces":
            case "tonemap":
                return EMISSION_DEBUG_BRIGHTNESS;
            default:
                return EMISSION_DEBUG_OFF;
        }
    }

    /**
     * Emission debug (env switch or material-debug {@code emission}) wins over material debug,
     * which wins over full-primary.
     */
    static int previewMode(boolean fullPrimary, int materialDebugMode, int emissionDebugMode) {
        if (emissionDebugMode != EMISSION_DEBUG_OFF || materialDebugMode == DEBUG_EMISSION) {
            return MODE_EMISSION_DEBUG;
        }
        if (materialDebugMode != DEBUG_OFF) {
            return MODE_MATERIAL_DEBUG;
        }
        return fullPrimary ? MODE_FULL_PRIMARY : MODE_GUIDED;
    }

    static String previewModeName(int mode) {
        switch (mode) {
            case MODE_FULL_PRIMARY:
                return "FULL_PRIMARY";
            case MODE_MATERIAL_DEBUG:
                return "MATERIAL_DEBUG";
            case MODE_EMISSION_DEBUG:
                return "EMISSION_DEBUG";
            default:
                return "GUIDED";
        }
    }

    static String materialDebugViewName(int view) {
        switch (view) {
            case DEBUG_MOSAIC:
                return "mosaic(albedo|f0|metal-likely)";
            case DEBUG_ALBEDO:
                return "albedo";
            case DEBUG_F0:
                return "f0";
            case DEBUG_METAL:
                return "metal-likely";
            case DEBUG_EMISSION:
                return "emission";
            default:
                return "off";
        }
    }

    static String emissionDebugViewName(int view) {
        switch (view) {
            case EMISSION_DEBUG_RAW:
                return "raw";
            case EMISSION_DEBUG_BRIGHTNESS:
                return "brightness";
            default:
                return "off";
        }
    }

    /** Positive finite exposure multiplier; anything else falls back to 1.0. */
    static float exposure(String value) {
        return positiveFinite(value, 1.0f);
    }

    /** Positive finite float parser with a caller-supplied fallback (invalid input -> fallback). */
    static float positiveFinite(String value, float fallback) {
        if (value == null || value.isBlank()) {
            return fallback;
        }
        try {
            float parsed = Float.parseFloat(value.trim());
            return Float.isFinite(parsed) && parsed > 0.0f ? parsed : fallback;
        } catch (NumberFormatException ignored) {
            return fallback;
        }
    }

    /** Guided-preview additive specular weight: 0 (default) .. 2; invalid/negative -> 0. */
    static float guidedSpecularScale(String value) {
        if (value == null || value.isBlank()) {
            return 0.0f;
        }
        try {
            float parsed = Float.parseFloat(value.trim());
            return Float.isFinite(parsed) && parsed >= 0.0f ? Math.min(parsed, 2.0f) : 0.0f;
        } catch (NumberFormatException ignored) {
            return 0.0f;
        }
    }

    /** HLSL float literal for the compile-time guided specular constant. */
    static String guidedSpecularLiteral(float scale) {
        return String.format(Locale.ROOT, "%.6ff", scale);
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE}: default ON for the opt-in full-primary preview.
     * Only explicit off values disable it; unset/blank and on values (or an unrecognised value)
     * leave the default auto exposure enabled.
     */
    static boolean autoExposureOn(String value) {
        if (value == null) {
            return true;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "0":
            case "off":
            case "false":
            case "no":
                return false;
            default:
                return true;
        }
    }

    /** {@code DX12_PT_FULL_PRIMARY_AUTO_KEY}: positive finite target, default 0.10. */
    static float autoKey(String value) {
        return positiveFinite(value, FULL_PRIMARY_AUTO_KEY_DEFAULT);
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_TONEMAP}: {@code aces} (default/blank/0/filmic) or
     * {@code reinhard} (1). Anything else falls back to ACES, never a silent Reinhard remap.
     */
    static int tonemapMode(String value) {
        if (value == null) {
            return TONEMAP_ACES;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "reinhard":
            case "1":
                return TONEMAP_REINHARD;
            default:
                return TONEMAP_ACES;
        }
    }

    static String tonemapName(int mode) {
        return mode == TONEMAP_REINHARD ? "reinhard" : "aces";
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_DENOISE}: strength in [0, 1], default 1.0 (on). Explicit off
     * values and numeric zero disable it; on values mean 1.0; numeric values are clamped to
     * [0, 1]; blank/unparsable/non-finite values fall back to the default 1.0.
     */
    static float denoiseStrength(String value) {
        if (value == null || value.isBlank()) {
            return FULL_PRIMARY_DENOISE_DEFAULT;
        }
        String v = value.trim().toLowerCase(Locale.ROOT);
        switch (v) {
            case "off":
            case "false":
            case "no":
                return 0.0f;
            case "on":
            case "true":
            case "yes":
                return 1.0f;
            default:
                break;
        }
        try {
            float parsed = Float.parseFloat(v);
            if (!Float.isFinite(parsed)) {
                return FULL_PRIMARY_DENOISE_DEFAULT;
            }
            return Math.max(0.0f, Math.min(1.0f, parsed));
        } catch (NumberFormatException ignored) {
            return FULL_PRIMARY_DENOISE_DEFAULT;
        }
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_EXPOSURE_EMA}: smoothing alpha in [0, 1]. Blank/off/zero =
     * 0 (no EMA, per-frame gain); on/true/yes = {@value #FULL_PRIMARY_EXPOSURE_EMA_ON}; a
     * numeric value is clamped to [0, 1]; invalid/non-finite falls back to 0 (off).
     */
    static float exposureEmaAlpha(String value) {
        if (value == null || value.isBlank()) {
            return FULL_PRIMARY_EXPOSURE_EMA_DEFAULT;
        }
        String v = value.trim().toLowerCase(Locale.ROOT);
        switch (v) {
            case "off":
            case "false":
            case "no":
            case "0":
            case "0.0":
                return 0.0f;
            case "on":
            case "true":
            case "yes":
                return FULL_PRIMARY_EXPOSURE_EMA_ON;
            default:
                break;
        }
        try {
            float parsed = Float.parseFloat(v);
            if (!Float.isFinite(parsed)) {
                return FULL_PRIMARY_EXPOSURE_EMA_DEFAULT;
            }
            return Math.max(0.0f, Math.min(1.0f, parsed));
        } catch (NumberFormatException ignored) {
            return FULL_PRIMARY_EXPOSURE_EMA_DEFAULT;
        }
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_EXPOSURE_EMA_STEP}: maximum per-frame gain ratio in
     * [1, 16], default 2.0. Explicit 0/off/false/no disables the ratio clamp (sentinel
     * {@value #FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED}); invalid/non-finite falls back to
     * the default 2.0. Values below 1 clamp to 1 (frozen gain), never an unguarded jump.
     */
    static float exposureEmaStep(String value) {
        if (value == null || value.isBlank()) {
            return FULL_PRIMARY_EXPOSURE_EMA_STEP_DEFAULT;
        }
        String v = value.trim().toLowerCase(Locale.ROOT);
        switch (v) {
            case "off":
            case "false":
            case "no":
            case "0":
            case "0.0":
                return FULL_PRIMARY_EXPOSURE_EMA_STEP_DISABLED;
            default:
                break;
        }
        try {
            float parsed = Float.parseFloat(v);
            if (!Float.isFinite(parsed)) {
                return FULL_PRIMARY_EXPOSURE_EMA_STEP_DEFAULT;
            }
            return Math.max(1.0f, Math.min(16.0f, parsed));
        } catch (NumberFormatException ignored) {
            return FULL_PRIMARY_EXPOSURE_EMA_STEP_DEFAULT;
        }
    }

    /**
     * {@code DX12_PT_FULL_PRIMARY_GAIN_LOG_INTERVAL}: diagnostic gain readback cadence in
     * frames, default 30, clamped to [1, 600]; invalid/blank falls back to 30.
     */
    static int gainLogInterval(String value) {
        if (value == null || value.isBlank()) {
            return FULL_PRIMARY_GAIN_LOG_INTERVAL_DEFAULT;
        }
        try {
            int parsed = Integer.parseInt(value.trim());
            return Math.max(1, Math.min(600, parsed));
        } catch (NumberFormatException ignored) {
            return FULL_PRIMARY_GAIN_LOG_INTERVAL_DEFAULT;
        }
    }

    /** Positive-finite history knob clamped to [min, max]; invalid/blank -> default. */
    static float historyFactor(String value, float fallback, float min, float max) {
        if (value == null || value.isBlank()) {
            return fallback;
        }
        try {
            float parsed = Float.parseFloat(value.trim());
            if (!Float.isFinite(parsed)) {
                return fallback;
            }
            return Math.max(min, Math.min(max, parsed));
        } catch (NumberFormatException ignored) {
            return fallback;
        }
    }

    /**
     * CPU mirror of the tone-map auto-exposure gain:
     * {@code clamp(key / max(avgLuminance, 0.01), 0.05, 8.0)}. The shader computes the same
     * value from its 8x8 geometric-mean luminance; this mirror is used by the CPU contract tests.
     */
    static float autoExposureGain(float averageSceneLuminance, float key) {
        float avg = Math.max(averageSceneLuminance, 0.01f);
        return Math.max(AUTO_EXPOSURE_MIN_GAIN, Math.min(AUTO_EXPOSURE_MAX_GAIN, key / avg));
    }

    /**
     * CPU mirror of the optional gain EMA: {@code lerp(prev, raw, alpha)}, clamped so the
     * per-frame ratio stays within {@code step} (a step <= 1 freezes the gain), then clamped
     * to the auto-exposure bounds. Used by the CPU contract tests; the shader applies the same
     * sequence in FULL_PRIMARY_GAIN_PS when {@code PT_GAIN_HISTORY 1}.
     */
    static float exposureEmaGain(float previousGain, float rawGain, float alpha, float step) {
        if (!(previousGain > 0.0f) || !Float.isFinite(previousGain)) {
            return Math.max(AUTO_EXPOSURE_MIN_GAIN, Math.min(AUTO_EXPOSURE_MAX_GAIN, rawGain));
        }
        float mixed = previousGain + (rawGain - previousGain) * Math.max(0.0f, Math.min(1.0f, alpha));
        float effectiveStep = Math.max(1.0f, step);
        mixed = Math.max(previousGain / effectiveStep,
            Math.min(previousGain * effectiveStep, mixed));
        return Math.max(AUTO_EXPOSURE_MIN_GAIN, Math.min(AUTO_EXPOSURE_MAX_GAIN, mixed));
    }

    /** First band of dx12RtRadianceStats' summary: {@code y0:<luma>/<red>/<green>/<blue> ...}. */
    private static final Pattern GAIN_BAND_PATTERN = Pattern.compile(
        "(?:^|\\s)y0:([0-9.]+)/([0-9.]+)/([0-9.]+)/([0-9.]+)");

    /**
     * Parse the red/green/blue means of the 1x1 gain texture from the dx12RtRadianceStats
     * summary ({@code r=finalGain, g=rawGain, b=avgLum}). Returns null when the summary is
     * missing or does not contain the expected first band.
     */
    static float[] parseGainBandStats(String summary) {
        if (summary == null) {
            return null;
        }
        Matcher matcher = GAIN_BAND_PATTERN.matcher(summary);
        if (!matcher.find()) {
            return null;
        }
        try {
            return new float[] {
                Float.parseFloat(matcher.group(2)),
                Float.parseFloat(matcher.group(3)),
                Float.parseFloat(matcher.group(4))
            };
        } catch (NumberFormatException ignored) {
            return null;
        }
    }

    /** One-line gain log body shared by the runtime readback and CPU contract tests. */
    static String formatGainLog(float gain, float rawGain, float avgLum, float key, float ema,
                                float step, int frame) {
        return String.format(Locale.ROOT,
            "[rt-path-trace] full-primary auto-exposure gain=%.4f raw=%.4f avgLum=%.4f"
                + " key=%.3f ema=%.3f stepClamp=%.1f frame=%d"
                + " (1x1 RGBA16F readback: r=finalGain,g=rawGain,b=avgLum)",
            gain, rawGain, avgLum, key, ema, step, frame);
    }

    /**
     * Per-run compile-time configuration for the full-primary-only shader options: denoise
     * strength, auto exposure/key and the display transfer. The defaults are written into the
     * text blocks with {@code #ifndef}, so the unprefixed {@link #TONEMAP_FULL_PRIMARY_PS} is the
     * default auto-ACES configuration. These defines are prepended only to the full-primary
     * pipelines; guided/default shader sources never see them.
     */
    static String fullPrimaryDefine(boolean denoiseOn, float denoiseStrength, boolean autoExposure,
                                    float autoKey, int tonemap) {
        return "#define PT_FULL_DENOISE " + (denoiseOn ? "1" : "0") + "\n"
            + "#define PT_FULL_DENOISE_STRENGTH " + Float.toString(denoiseStrength) + "\n"
            + "#define PT_FULL_AUTO_EXPOSURE " + (autoExposure ? "1" : "0") + "\n"
            + "#define PT_FULL_AUTO_KEY " + Float.toString(autoKey) + "\n"
            + "#define PT_FULL_TONEMAP_REINHARD "
            + (tonemap == TONEMAP_REINHARD ? "1" : "0") + "\n";
    }

    static String fullPrimaryDefine() {
        return fullPrimaryDefine(FULL_PRIMARY_DENOISE_STRENGTH > 0.0f,
            FULL_PRIMARY_DENOISE_STRENGTH, FULL_PRIMARY_AUTO_EXPOSURE_ENABLED,
            FULL_PRIMARY_AUTO_KEY, FULL_PRIMARY_TONEMAP_MODE);
    }

    /**
     * Extra full-primary-only compile-time configuration for the 1x1 auto-exposure gain pass
     * and the optional gain EMA. Prepended to the gain and tone-map full-primary pipelines
     * only; never to guided/debug shaders or the composite/history reconstruction.
     */
    static String fullPrimaryGainDefine(boolean gainPass, float emaAlpha, float emaStep) {
        return "#define PT_FULL_GAIN_PASS " + (gainPass ? "1" : "0") + "\n"
            + "#define PT_FULL_EXPOSURE_EMA_ALPHA " + Float.toString(emaAlpha) + "\n"
            + "#define PT_FULL_EXPOSURE_EMA_STEP " + Float.toString(emaStep) + "\n";
    }

    static String fullPrimaryGainDefine() {
        return fullPrimaryGainDefine(FULL_PRIMARY_GAIN_PASS_ACTIVE, FULL_PRIMARY_EXPOSURE_EMA,
            FULL_PRIMARY_EXPOSURE_EMA_STEP);
    }

    /** Compile-time selector for the gain pass's previous-frame EMA input ({@code t1}). */
    static String gainHistoryDefine(boolean withHistory) {
        return "#define PT_GAIN_HISTORY " + (withHistory ? "1" : "0") + "\n";
    }

    /** Compile-time history validity gate and clamp/weight sweep hooks (full-primary only). */
    static String fullPrimaryHistoryDefine(boolean validate, float clampLo, float clampHi,
                                           float bias, float weight) {
        return "#define PT_FULL_HISTORY_VALIDATE " + (validate ? "1" : "0") + "\n"
            + "#define PT_FULL_HISTORY_CLAMP_LO " + Float.toString(clampLo) + "\n"
            + "#define PT_FULL_HISTORY_CLAMP_HI " + Float.toString(clampHi) + "\n"
            + "#define PT_FULL_HISTORY_BIAS " + Float.toString(bias) + "\n"
            + "#define PT_FULL_HISTORY_WEIGHT " + Float.toString(weight) + "\n";
    }

    static String fullPrimaryHistoryDefine() {
        return fullPrimaryHistoryDefine(FULL_PRIMARY_HISTORY_VALIDATE,
            FULL_PRIMARY_HISTORY_CLAMP_LO, FULL_PRIMARY_HISTORY_CLAMP_HI,
            FULL_PRIMARY_HISTORY_BIAS, FULL_PRIMARY_HISTORY_WEIGHT);
    }

    /** Per-frame values copied from Dx12RtShadowDriver's already-computed camera/sun state. */
    static final class Frame {
        int width;
        int height;
        int frameIndex;
        float cameraX, cameraY, cameraZ;
        float rightX, rightY, rightZ;
        float upX, upY, upZ;
        float forwardX, forwardY, forwardZ;
        float tanHalfX, tanHalfY;
        float sunX, sunY, sunZ, sunStrength;
        float sunR, sunG, sunB, cosCone;
        float skyR, skyG, skyB, skyStrength;
        int lightCount;
        int colorFormatOrdinal;
        long sceneColorCopyView;
        long uniformBuffer;
        int uniformSlot;
        /** Column-major inverse(jittered projection * viewRotation * translate(-cam)). */
        final float[] invViewProj = new float[16];
    }

    private Dx12GpuTexture[] targets = new Dx12GpuTexture[4];
    private Dx12GpuTextureView[] views = new Dx12GpuTextureView[4];
    /**
     * Dedicated full-resolution first-bounce guide target (RGBA8_UNORM): rgb = linear diffuse
     * albedo, a = (128 | F0_7) / 255 on a covered primary hit, 0 = sky/uncovered. Native owns the
     * persistent u6 guide texture; {@code dx12RtPathTraceGuideCopy} copies it here after the path
     * trace/RR dispatch so the preview never depends on RR preserving the in-band guide alphas.
     */
    private Dx12GpuTexture guideTexture;
    private Dx12GpuTextureView guideView;
    /**
     * Dedicated full-resolution additive primary-emission target (RGBA16F): rgb = linear-HDR
     * emission from terrain LoadMaterial/LabPBR or proxy cubes, zero on sky/dielectric. Native
     * owns the persistent u10 channel; {@code dx12RtPathTraceEmissionCopy} copies it here after
     * the path-trace/RR dispatch so RR never modulates additive emission.
     */
    private Dx12GpuTexture emissionTexture;
    private Dx12GpuTextureView emissionView;
    /**
     * Dedicated full-resolution full-RGB specular F0 target (RGBA16F): rgb =
     * sqrt(saturate(F0.rgb)) full coloured metal F0, alpha 1. Native owns the persistent u9
     * path-primary RR specular-albedo guide (RR only reads it); {@code
     * dx12RtPathTraceSpecularGuideCopy} copies it here after the path-trace/RR dispatch so the
     * preview re-applies coloured F0 per channel. When the copy fails the preview keeps the
     * scalar u6/legacy F0 replicated across RGB.
     */
    private Dx12GpuTexture specularGuideTexture;
    private Dx12GpuTextureView specularGuideView;
    private final Dx12GpuTexture[] linearTextures = new Dx12GpuTexture[2];
    private final Dx12GpuTextureView[] linearViews = new Dx12GpuTextureView[2];
    /**
     * 1x1 RGBA16F auto-exposure gain ping-pong (full-primary gain pass only): rgb = (final
     * gain, raw gain, average luminance). The first buffer is next frame's write target; the
     * second holds the most recently completed gain and is read by the EMA history pipeline.
     */
    private final Dx12GpuTexture[] gainTextures = new Dx12GpuTexture[2];
    private final Dx12GpuTextureView[] gainViews = new Dx12GpuTextureView[2];
    /** Buffer the current frame composites into; never the history buffer it samples. */
    private int linearWriteIndex;
    /** Buffer holding the most recently completed frame, used as history when continuous. */
    private int linearHistoryIndex = 1;
    private int gainWriteIndex;
    private int gainHistoryIndex = 1;
    private int width;
    private int height;
    private Dx12GpuBuffer constantsBuffer;
    private GpuBufferSlice.MappedView constantsView;
    private ByteBuffer constantsMapped;
    private long compositePipeline;
    private int compositeFormat = -1;
    private int compositeMode = -1;
    private boolean compositeDedicated;
    private boolean compositeEmission;
    private boolean compositeF0Guide;
    private long historyPipeline;
    private int historyFormat = -1;
    private int historyPipelineMode = -1;
    private boolean historyDedicated;
    private boolean historyEmission;
    private boolean historyF0Guide;
    private long tonemapPipeline;
    private int tonemapFormat = -1;
    private int tonemapMode = -1;
    private boolean tonemapGainPass;
    private long gainPipeline;
    private long gainHistoryPipeline;
    private int gainPipelineMode = -1;
    private int gainHistoryPipelineMode = -1;
    private int historyWidth;
    private int historyHeight;
    private int historyTargetFormat = -1;
    private boolean historyValid;
    private int historyPreviewMode = -1;
    private boolean gainValid;
    private int lastGainFrame = Integer.MIN_VALUE;
    private float lastGainCamX, lastGainCamY, lastGainCamZ;
    private int lastGainWidth, lastGainHeight;
    private long gainLogCounter;
    private boolean gainPassLogged;
    private boolean historyLoggedFirstUse;
    private boolean previewModeLogged;
    private boolean guidedRrNoticeLogged;
    private boolean signalModeLogged;
    private boolean dedicatedGuideLogged;
    private boolean legacyGuideFallbackLogged;
    private boolean primaryEmissionLogged;
    private boolean primaryEmissionMissingLogged;
    private boolean f0GuideLogged;
    private boolean f0GuideFallbackLogged;
    long dedicatedGuideFrames;
    long legacyGuideFallbackFrames;
    long primaryEmissionFrames;
    long primaryEmissionSkippedFrames;
    long f0GuideFrames;
    long f0GuideScalarFallbackFrames;
    private int lastHistoryFrame = Integer.MIN_VALUE;
    private float lastCamX, lastCamY, lastCamZ;
    private float lastRightX, lastRightY, lastRightZ;
    private float lastUpX, lastUpY, lastUpZ;
    private float lastFwdX, lastFwdY, lastFwdZ;
    private float lastTanX, lastTanY;
    long dispatches;
    long failures;
    long composites;
    boolean firstOkLogged;
    boolean failLogged;

    private void ensureConstants() {
        if (constantsBuffer != null) {
            return;
        }
        int bytes = CONST_SLOT * CONST_RING;
        constantsBuffer = new Dx12GpuBuffer(GpuBuffer.USAGE_MAP_WRITE, bytes);
        constantsView = constantsBuffer.map(0L, bytes, false, true);
        constantsMapped = constantsView.data();
        constantsMapped.order(ByteOrder.LITTLE_ENDIAN);
    }

    private void ensureTargets(int w, int h) {
        if (width == w && height == h
            && targets[0] != null && targets[1] != null
            && targets[2] != null && targets[3] != null
            && views[0] != null && views[1] != null
            && views[2] != null && views[3] != null
            && guideTexture != null && guideView != null
            && emissionTexture != null && emissionView != null
            && specularGuideTexture != null && specularGuideView != null) {
            return;
        }
        closeTargets();
        closeHistory();
        width = w;
        height = h;
        String[] names = {
            "rt-path-trace direct diffuse",
            "rt-path-trace indirect diffuse",
            "rt-path-trace direct specular",
            "rt-path-trace indirect specular",
        };
        for (int i = 0; i < targets.length; i++) {
            targets[i] = new Dx12GpuTexture(
                GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, names[i],
                GpuFormat.RGBA16_FLOAT, w, h, 1, 1);
            views[i] = new Dx12GpuTextureView(targets[i], 0, 1);
        }
        guideTexture = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-path-trace primary guide",
            GpuFormat.RGBA8_UNORM, w, h, 1, 1);
        guideView = new Dx12GpuTextureView(guideTexture, 0, 1);
        emissionTexture = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-path-trace primary emission",
            GpuFormat.RGBA16_FLOAT, w, h, 1, 1);
        emissionView = new Dx12GpuTextureView(emissionTexture, 0, 1);
        specularGuideTexture = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-path-trace specular f0 guide",
            GpuFormat.RGBA16_FLOAT, w, h, 1, 1);
        specularGuideView = new Dx12GpuTextureView(specularGuideTexture, 0, 1);
        ensureHistory(w, h);
        System.err.println("[rt-path-trace] Stage-C linear-HDR preview targets created " + w + "x" + h
            + " signals=4 (RGBA16F) + dedicated RGBA8_UNORM primary guide + RGBA16F primary"
            + " emission + RGBA16F full-RGB specular F0 guide + linear RGBA16F ping-pong targets");
        System.err.flush();
    }

    private void closeHistory() {
        for (int i = 0; i < linearTextures.length; i++) {
            if (linearViews[i] != null) {
                linearViews[i].close();
                linearViews[i] = null;
            }
            if (linearTextures[i] != null) {
                linearTextures[i].close();
                linearTextures[i] = null;
            }
        }
        historyWidth = 0;
        historyHeight = 0;
        historyTargetFormat = -1;
        historyValid = false;
        historyPreviewMode = -1;
        linearWriteIndex = 0;
        linearHistoryIndex = 1;
    }

    private void ensureHistory(int w, int h) {
        int fmt = GpuFormat.RGBA16_FLOAT.ordinal();
        if (linearTextures[0] != null && linearTextures[1] != null
            && linearViews[0] != null && linearViews[1] != null
            && historyWidth == w && historyHeight == h && historyTargetFormat == fmt) {
            return;
        }
        closeHistory();
        for (int i = 0; i < linearTextures.length; i++) {
            linearTextures[i] = new Dx12GpuTexture(
                GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_RENDER_ATTACHMENT,
                "rt-path-trace linear hdr " + i, GpuFormat.RGBA16_FLOAT, w, h, 1, 1);
            linearViews[i] = new Dx12GpuTextureView(linearTextures[i], 0, 1);
        }
        historyWidth = w;
        historyHeight = h;
        historyTargetFormat = fmt;
        linearWriteIndex = 0;
        linearHistoryIndex = 1;
        historyValid = false;
        historyPreviewMode = -1;
    }

    private void closeGainTargets() {
        for (int i = 0; i < gainViews.length; i++) {
            if (gainViews[i] != null) {
                gainViews[i].close();
                gainViews[i] = null;
            }
            if (gainTextures[i] != null) {
                gainTextures[i].close();
                gainTextures[i] = null;
            }
        }
        gainWriteIndex = 0;
        gainHistoryIndex = 1;
        gainValid = false;
        lastGainFrame = Integer.MIN_VALUE;
        lastGainWidth = 0;
        lastGainHeight = 0;
        gainLogCounter = 0;
    }

    /**
     * Allocate the two 1x1 RGBA16F gain targets. RGBA16F (rather than 32F) keeps the gain
     * readable by the existing dx12RtRadianceStats diagnostics export, which expects RGBA16F.
     * The gain range [0.05, 8.0] and the average luminance [0.01, 64.0] are well inside half
     * precision; the half round-trip is far below one 8-bit display step.
     */
    private void ensureGainTargets() {
        if (gainTextures[0] != null && gainTextures[1] != null
            && gainViews[0] != null && gainViews[1] != null) {
            return;
        }
        closeGainTargets();
        for (int i = 0; i < gainTextures.length; i++) {
            gainTextures[i] = new Dx12GpuTexture(
                GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_RENDER_ATTACHMENT,
                "rt-path-trace auto exposure " + i, GpuFormat.RGBA16_FLOAT, 1, 1, 1, 1);
            gainViews[i] = new Dx12GpuTextureView(gainTextures[i], 0, 1);
        }
        gainWriteIndex = 0;
        gainHistoryIndex = 1;
        gainValid = false;
    }

    /**
     * Exposure EMA continuity: previous gain pass succeeded, same render size, consecutive
     * frame, and no single-frame camera translation beyond the teleport distance. Rotation and
     * normal movement keep the EMA; a cut/teleport/resize/mode change/frame gap reseeds it.
     */
    private boolean gainHistoryContinuous(Frame f) {
        if (!gainValid || gainTextures[0] == null || gainTextures[1] == null
            || gainViews[0] == null || gainViews[1] == null
            || gainWriteIndex == gainHistoryIndex) {
            return false;
        }
        if (lastGainWidth != f.width || lastGainHeight != f.height
            || f.frameIndex != lastGainFrame + 1) {
            return false;
        }
        float dx = f.cameraX - lastGainCamX;
        float dy = f.cameraY - lastGainCamY;
        float dz = f.cameraZ - lastGainCamZ;
        float limit = FULL_PRIMARY_EXPOSURE_TELEPORT_DISTANCE;
        return dx * dx + dy * dy + dz * dz <= limit * limit;
    }

    /**
     * Read back the previous frame's 1x1 auto-exposure gain target through the existing
     * dx12RtRadianceStats export (blocking, diagnostics cadence only) and log the exposed
     * gain/raw/avgLum. The target is RGBA16F so band_stats can decode it; its band RGB means
     * are (finalGain, rawGain, avgLum). If the native summary is unavailable, log that fact
     * once rather than losing the mechanism evidence.
     */
    private void logAutoExposureGain(long gainTextureHandle, int frameIndex) {
        String summary = null;
        try {
            summary = Dx12Native.dx12RtRadianceStats(gainTextureHandle,
                "full-primary-auto-exposure", "f" + frameIndex);
        } catch (Throwable t) {
            System.err.println("[rt-path-trace] full-primary auto-exposure gain readback failed: "
                + t);
            System.err.flush();
            return;
        }
        float[] band = parseGainBandStats(summary);
        if (band != null) {
            System.err.println(formatGainLog(band[0], band[1], band[2],
                FULL_PRIMARY_AUTO_KEY, FULL_PRIMARY_EXPOSURE_EMA,
                FULL_PRIMARY_EXPOSURE_EMA_STEP, frameIndex));
        } else {
            System.err.println("[rt-path-trace] full-primary auto-exposure gain readback"
                + " unavailable frame=" + frameIndex + " summary=" + summary);
        }
        System.err.flush();
    }

    private boolean historyContinuous(Frame f) {
        if (!historyValid
            || linearTextures[0] == null || linearTextures[1] == null
            || linearViews[0] == null || linearViews[1] == null
            || linearWriteIndex == linearHistoryIndex
            || historyPreviewMode != PREVIEW_MODE) {
            return false;
        }
        if (historyWidth != f.width || historyHeight != f.height
            || historyTargetFormat != GpuFormat.RGBA16_FLOAT.ordinal()
            || f.frameIndex != lastHistoryFrame + 1) {
            return false;
        }
        return f.cameraX == lastCamX && f.cameraY == lastCamY && f.cameraZ == lastCamZ
            && f.rightX == lastRightX && f.rightY == lastRightY && f.rightZ == lastRightZ
            && f.upX == lastUpX && f.upY == lastUpY && f.upZ == lastUpZ
            && f.forwardX == lastFwdX && f.forwardY == lastFwdY && f.forwardZ == lastFwdZ
            && f.tanHalfX == lastTanX && f.tanHalfY == lastTanY;
    }

    private void rememberPose(Frame f) {
        lastHistoryFrame = f.frameIndex;
        lastCamX = f.cameraX;
        lastCamY = f.cameraY;
        lastCamZ = f.cameraZ;
        lastRightX = f.rightX;
        lastRightY = f.rightY;
        lastRightZ = f.rightZ;
        lastUpX = f.upX;
        lastUpY = f.upY;
        lastUpZ = f.upZ;
        lastFwdX = f.forwardX;
        lastFwdY = f.forwardY;
        lastFwdZ = f.forwardZ;
        lastTanX = f.tanHalfX;
        lastTanY = f.tanHalfY;
    }

    private void writeConstants(Frame f) {
        ensureConstants();
        int slot = Math.floorMod(f.frameIndex, CONST_RING);
        int base = slot * CONST_SLOT;
        ByteBuffer b = constantsMapped;
        b.order(ByteOrder.LITTLE_ENDIAN);
        float w = Math.max(1, f.width);
        float h = Math.max(1, f.height);
        // 0 Viewport
        b.putFloat(base, w);
        b.putFloat(base + 4, h);
        b.putFloat(base + 8, 1.0f / w);
        b.putFloat(base + 12, 1.0f / h);
        // 1 CameraPos
        b.putFloat(base + 16, f.cameraX);
        b.putFloat(base + 20, f.cameraY);
        b.putFloat(base + 24, f.cameraZ);
        b.putFloat(base + 28, 1.0f);
        // 2 CameraRight + tanHalfX
        b.putFloat(base + 32, f.rightX);
        b.putFloat(base + 36, f.rightY);
        b.putFloat(base + 40, f.rightZ);
        b.putFloat(base + 44, f.tanHalfX);
        // 3 CameraUp + tanHalfY
        b.putFloat(base + 48, f.upX);
        b.putFloat(base + 52, f.upY);
        b.putFloat(base + 56, f.upZ);
        b.putFloat(base + 60, f.tanHalfY);
        // 4 CameraForward + frame index
        b.putFloat(base + 64, f.forwardX);
        b.putFloat(base + 68, f.forwardY);
        b.putFloat(base + 72, f.forwardZ);
        b.putFloat(base + 76, (float) f.frameIndex);
        // 5 SunDirection + strength
        b.putFloat(base + 80, f.sunX);
        b.putFloat(base + 84, f.sunY);
        b.putFloat(base + 88, f.sunZ);
        b.putFloat(base + 92, f.sunStrength);
        // 6 SunColor + cos(cone half-angle)
        b.putFloat(base + 96, f.sunR);
        b.putFloat(base + 100, f.sunG);
        b.putFloat(base + 104, f.sunB);
        b.putFloat(base + 108, f.cosCone);
        // 7 SkyZenith
        b.putFloat(base + 112, f.skyR);
        b.putFloat(base + 116, f.skyG);
        b.putFloat(base + 120, f.skyB);
        b.putFloat(base + 124, f.skyStrength);
        // 8 SkyHorizon (slightly brighter/warmer than zenith; same strength scale)
        b.putFloat(base + 128, Math.min(1.0f, f.skyR * 1.15f + 0.02f));
        b.putFloat(base + 132, Math.min(1.0f, f.skyG * 1.10f + 0.02f));
        b.putFloat(base + 136, Math.min(1.0f, f.skyB * 1.02f + 0.02f));
        b.putFloat(base + 140, f.skyStrength * 0.75f);
        // 9 PathParams: 2 continuations, 128 block max, firefly clamp 64, frame salt
        b.putFloat(base + 144, 2.0f);
        b.putFloat(base + 148, 128.0f);
        b.putFloat(base + 152, 64.0f);
        b.putFloat(base + 156, (float) (f.frameIndex & 0xFFF));
        // 10 SurfaceDefaults: neutral proxy albedo, roughness 0.70
        b.putFloat(base + 160, 0.80f);
        b.putFloat(base + 164, 0.80f);
        b.putFloat(base + 168, 0.80f);
        b.putFloat(base + 172, 0.70f);
        // 11 SurfaceParams: dielectric F0 0.04, min roughness 0.02, pSpec 0.05..0.95
        b.putFloat(base + 176, 0.04f);
        b.putFloat(base + 180, 0.02f);
        b.putFloat(base + 184, 0.05f);
        b.putFloat(base + 188, 0.95f);
        // 12 Counts: no proxy material rows (default material), block light count, reserved
        b.putFloat(base + 192, 0.0f);
        b.putFloat(base + 196, Math.max(0, f.lightCount));
        b.putFloat(base + 200, 0.0f);
        b.putFloat(base + 204, 0.0f);
        // 13 LightParams: 16^3 cells, 8-block cells, cap 24, index base 4096
        b.putFloat(base + 208, 16.0f);
        b.putFloat(base + 212, 8.0f);
        b.putFloat(base + 216, 24.0f);
        b.putFloat(base + 220, 4096.0f);
        // 14..17 CameraInvViewProj: exact raster projection (bob + dynamic FOV + FSR4 jitter)
        for (int i = 0; i < 16; i++) {
            b.putFloat(base + 224 + i * 4, f.invViewProj[i]);
        }
    }

    /**
     * Compile-time switch between the dedicated RGBA8 primary-guide SRV (t5) and the legacy
     * in-band alpha decoding. The define is prepended to the composite/preview shader so both
     * branches stay in one source and the descriptor count matches the pipeline's input types.
     */
    static String guideDefine(boolean dedicated) {
        return dedicated ? "#define PT_GUIDE_DEDICATED 1\n" : "#define PT_GUIDE_DEDICATED 0\n";
    }

    /**
     * Compile-time switch for the additive primary-emission contribution. The emission SRV is
     * always bound at t6 (with the guide at t5 and optional history at t7), but only a pipeline
     * built with {@code PT_EMISSION_AVAILABLE 1} reads it, so an unavailable copy leaves the
     * default non-emissive formula untouched.
     */
    static String emissionDefine(boolean available) {
        return available
            ? "#define PT_EMISSION_AVAILABLE 1\n"
            : "#define PT_EMISSION_AVAILABLE 0\n";
    }

    /**
     * Compile-time switch for the optional full-RGB specular F0 guide copy ({@code u9} copied
     * into the RGBA16F target at t8). {@code 0} leaves the scalar 7-bit F0 from u6 / the legacy
     * alphas replicated across RGB, so a failed copy is exactly the pre-colour behaviour.
     */
    static String specularGuideDefine(boolean available) {
        return available
            ? "#define PT_F0_GUIDE_DEDICATED 1\n"
            : "#define PT_F0_GUIDE_DEDICATED 0\n";
    }

    /** Compile-time switch for the experimental guided-preview modulation (default off). */
    static String guidedModulationDefine() {
        return GUIDED_MODULATION
            ? "#define PT_GUIDED_MODULATION 1\n"
            : "#define PT_GUIDED_MODULATION 0\n";
    }

    private long compositePipeline(int formatOrdinal, boolean withHistory, boolean dedicated,
                                   boolean emission, boolean f0Guide) {
        final int mode = PREVIEW_MODE;
        if (!withHistory) {
            if (compositePipeline != 0L && compositeFormat == formatOrdinal
                && compositeMode == mode && compositeDedicated == dedicated
                && compositeEmission == emission && compositeF0Guide == f0Guide) {
                return compositePipeline;
            }
            if (compositePipeline != 0L) {
                Dx12Native.dx12DestroyPipeline(compositePipeline);
                compositePipeline = 0L;
            }
            final String source;
            if (mode == MODE_FULL_PRIMARY) {
                source = FULL_PRIMARY_PS;
            } else if (mode == MODE_MATERIAL_DEBUG) {
                source = MATERIAL_DEBUG_PS;
            } else if (mode == MODE_EMISSION_DEBUG) {
                source = EMISSION_DEBUG_PS;
            } else {
                source = COMPOSITE_PS;
            }
            final String shader = guideDefine(dedicated) + emissionDefine(emission)
                + specularGuideDefine(f0Guide) + guidedModulationDefine() + source;
            // Full-primary quality options are compiled only into the full-primary pipeline;
            // guided/default and the debug views keep their exact source.
            final String pipelineShader = mode == MODE_FULL_PRIMARY
                ? fullPrimaryDefine() + fullPrimaryHistoryDefine() + shader : shader;
            // Dense SRV table t0..t8: signals, guide t5, emission t6, t7 filler (history is only
            // read when PT_GUIDE_DEDICATED is built with history), full-RGB F0 guide t8.
            long handle = Dx12ShaderPackRenderer.createPipeline(
                Dx12ShaderPackRenderer.FULLSCREEN_VS, pipelineShader, formatOrdinal,
                new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);
            compositePipeline = handle;
            compositeFormat = formatOrdinal;
            compositeMode = mode;
            compositeDedicated = dedicated;
            compositeEmission = emission;
            compositeF0Guide = f0Guide;
            return handle;
        }
        if (historyPipeline != 0L && historyFormat == formatOrdinal
            && historyPipelineMode == mode && historyDedicated == dedicated
            && historyEmission == emission && historyF0Guide == f0Guide) {
            return historyPipeline;
        }
        if (historyPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(historyPipeline);
            historyPipeline = 0L;
        }
        final String source = mode == MODE_FULL_PRIMARY
            ? FULL_PRIMARY_HISTORY_PS
            : COMPOSITE_HISTORY_PS;
        final String shader = guideDefine(dedicated) + emissionDefine(emission)
            + specularGuideDefine(f0Guide) + guidedModulationDefine() + source;
        final String pipelineShader = mode == MODE_FULL_PRIMARY
            ? fullPrimaryDefine() + fullPrimaryHistoryDefine() + shader : shader;
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, pipelineShader, formatOrdinal,
            new int[]{3, 3, 3, 3, 3, 3, 3, 3, 3}, 0, 0);
        historyPipeline = handle;
        historyFormat = formatOrdinal;
        historyPipelineMode = mode;
        historyDedicated = dedicated;
        historyEmission = emission;
        historyF0Guide = f0Guide;
        return handle;
    }

    private long tonemapPipeline(int outputFormatOrdinal) {
        final int mode = PREVIEW_MODE;
        final boolean gainPass = mode == MODE_FULL_PRIMARY && FULL_PRIMARY_GAIN_PASS_ACTIVE;
        if (tonemapPipeline != 0L && tonemapFormat == outputFormatOrdinal
            && tonemapMode == mode && tonemapGainPass == gainPass) {
            return tonemapPipeline;
        }
        if (tonemapPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(tonemapPipeline);
            tonemapPipeline = 0L;
        }
        final String source = mode == MODE_FULL_PRIMARY
            ? TONEMAP_FULL_PRIMARY_PS
            : TONEMAP_PS;
        // Full-primary-only quality options (auto exposure/key, tonemap). Guided and the debug
        // views use TONEMAP_PS unchanged.
        final String pipelineSource = mode == MODE_FULL_PRIMARY
            ? fullPrimaryDefine() + fullPrimaryGainDefine() + source : source;
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, pipelineSource, outputFormatOrdinal,
            gainPass ? new int[]{3, 3} : new int[]{3}, 0, 0);
        tonemapPipeline = handle;
        tonemapFormat = outputFormatOrdinal;
        tonemapMode = mode;
        tonemapGainPass = gainPass;
        return handle;
    }

    /**
     * Full-primary 1x1 auto-exposure gain pipeline. {@code withHistory} compiles the EMA read
     * of the previous 1x1 target at {@code t1}; the seed pipeline (used on the first frame and
     * after any exposure discontinuity) compiles it out and writes the raw per-frame gain.
     * Both pipelines still bind two SRVs so the descriptor table is stable. Built lazily and
     * only while the full-primary gain pass is active.
     */
    private long fullPrimaryGainPipeline(boolean withHistory) {
        final int mode = PREVIEW_MODE;
        if (mode != MODE_FULL_PRIMARY) {
            return 0L;
        }
        if (withHistory) {
            if (gainHistoryPipeline != 0L && gainHistoryPipelineMode == mode) {
                return gainHistoryPipeline;
            }
            if (gainHistoryPipeline != 0L) {
                Dx12Native.dx12DestroyPipeline(gainHistoryPipeline);
                gainHistoryPipeline = 0L;
            }
            final String source = fullPrimaryDefine() + fullPrimaryGainDefine()
                + gainHistoryDefine(true) + FULL_PRIMARY_GAIN_PS;
            long handle = Dx12ShaderPackRenderer.createPipeline(
                Dx12ShaderPackRenderer.FULLSCREEN_VS, source,
                GpuFormat.RGBA16_FLOAT.ordinal(), new int[]{3, 3}, 0, 0);
            gainHistoryPipeline = handle;
            gainHistoryPipelineMode = mode;
            return handle;
        }
        if (gainPipeline != 0L && gainPipelineMode == mode) {
            return gainPipeline;
        }
        if (gainPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(gainPipeline);
            gainPipeline = 0L;
        }
        final String source = fullPrimaryDefine() + fullPrimaryGainDefine()
            + gainHistoryDefine(false) + FULL_PRIMARY_GAIN_PS;
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, source,
            GpuFormat.RGBA16_FLOAT.ordinal(), new int[]{3, 3}, 0, 0);
        gainPipeline = handle;
        gainPipelineMode = mode;
        return handle;
    }

    /**
     * Record the path-trace dispatch and, if it succeeds, apply the partial preview composite.
     * Returns true only when both the native dispatch and the preview draw recorded.
     */
    boolean run(long ctx, Dx12GpuTexture color, Dx12GpuTexture sceneCopy,
                Dx12GpuTextureView sceneCopyView, Frame f) {
        if (color == null || sceneCopy == null || sceneCopyView == null) {
            return false;
        }
        ensureConstants();
        ensureTargets(f.width, f.height);
        ensureHistory(f.width, f.height);
        writeConstants(f);
        // Full-primary once-per-frame auto-exposure gain pass (enabled by default for
        // full-primary when auto exposure is on; DX12_PT_FULL_PRIMARY_GAIN_PASS=0 restores
        // the old per-tone-map-pixel grid). Set up the 1x1 targets before a failed dispatch
        // so an early return still clears the gain EMA continuity latch.
        final boolean fullPrimaryGain = PREVIEW_MODE == MODE_FULL_PRIMARY
            && FULL_PRIMARY_GAIN_PASS_ACTIVE;
        if (fullPrimaryGain) {
            ensureGainTargets();
        }
        // Exposure EMA history: only when enabled, the previous gain pass succeeded, the
        // frame/size are continuous and the camera did not teleport. Captured before gainValid
        // is cleared below. The previous gain target remains readable for the gain log.
        final boolean gainPreviousValid = fullPrimaryGain && gainValid;
        final boolean gainEmaHistory = fullPrimaryGain && FULL_PRIMARY_EXPOSURE_EMA > 0.0f
            && gainHistoryContinuous(f);
        // The material-debug and emission-debug views are crisp readouts: never blend them with
        // Stage-C history.
        boolean wantHistory = PREVIEW_MODE != MODE_MATERIAL_DEBUG
            && PREVIEW_MODE != MODE_EMISSION_DEBUG && historyContinuous(f);
        // A failed or discontinuous frame must not leave the prior buffer eligible as history.
        historyValid = false;
        gainValid = false;
        int offset = Math.floorMod(f.frameIndex, CONST_RING) * CONST_SLOT;
        boolean ok;
        try {
            ok = Dx12Native.dx12RtDispatchPathTrace(ctx,
                targets[0].handle(), targets[1].handle(), targets[2].handle(), targets[3].handle(),
                constantsBuffer.handle(), offset, f.width, f.height,
                f.cameraX, f.cameraY, f.cameraZ);
        } catch (Throwable t) {
            ok = false;
            if (!failLogged) {
                failLogged = true;
                System.err.println("[rt-path-trace] Stage-A dispatch failed (hybrid image kept): "
                    + t);
                System.err.flush();
            }
        }
        if (!ok) {
            failures++;
            return false;
        }
        dispatches++;
        // Dedicated full-resolution guide: copy the native pipeline-owned u6 guide (written by
        // the raygen, never read or modified by RR) into this pass's RGBA8_UNORM target. The
        // target is always bound at t5; only PT_GUIDE_DEDICATED=1 reads it. Otherwise the
        // preview keeps the legacy in-band alpha decoding (RR-denoised direct alphas).
        boolean dedicatedGuide = false;
        try {
            dedicatedGuide = guideTexture != null && guideView != null
                && f.width == width && f.height == height
                && Dx12Native.dx12RtPathTraceGuideCopy(ctx, guideTexture.handle());
        } catch (Throwable t) {
            dedicatedGuide = false;
        }
        if (dedicatedGuide) {
            dedicatedGuideFrames++;
            if (!dedicatedGuideLogged) {
                dedicatedGuideLogged = true;
                System.err.println("[rt-path-trace] primary guide=dedicated RGBA8_UNORM "
                    + f.width + "x" + f.height
                    + " native=u6 copy=dx12RtPathTraceGuideCopy preview=t5"
                    + " layout=rgb:diffuseAlbedo8,a:128|F0_7; sentinel=0 (RR-independent)");
                System.err.flush();
            }
        } else {
            legacyGuideFallbackFrames++;
            if (!legacyGuideFallbackLogged) {
                legacyGuideFallbackLogged = true;
                System.err.println("[rt-path-trace] primary guide=legacy in-band alphas "
                    + "(dedicated RGBA8 guide unavailable; RR alpha preservation not guaranteed)");
                System.err.flush();
            }
        }
        // Dedicated additive primary emission: copy the native RGBA16F u10 channel into this
        // pass's RGBA16F target. Only PT_EMISSION_AVAILABLE=1 reads PrimaryEmission at t6; a
        // missing/failed copy leaves the existing radiance reconstruction exact (no emission).
        boolean primaryEmission = false;
        try {
            primaryEmission = emissionTexture != null && emissionView != null
                && f.width == width && f.height == height
                && Dx12Native.dx12RtPathTraceEmissionCopy(ctx, emissionTexture.handle());
        } catch (Throwable t) {
            primaryEmission = false;
        }
        if (primaryEmission) {
            primaryEmissionFrames++;
            if (!primaryEmissionLogged) {
                primaryEmissionLogged = true;
                System.err.println("[rt-path-trace] primary emission=RGBA16F " + f.width + "x"
                    + f.height + " native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6"
                    + " additive=linear-HDR; sky=0");
                System.err.flush();
            }
        } else {
            primaryEmissionSkippedFrames++;
            if (!primaryEmissionMissingLogged) {
                primaryEmissionMissingLogged = true;
                System.err.println("[rt-path-trace] primary emission=unavailable "
                    + "(dx12RtPathTraceEmissionCopy failed; preview emission addition disabled "
                    + "for this frame)");
                System.err.flush();
            }
        }
        // Optional full-RGB specular F0 guide: copy the native pipeline-owned u9 path-primary RR
        // specular-albedo guide (rgb = sqrt(saturate(F0.rgb)), alpha 1; RR only reads it) into
        // this pass's RGBA16F target. Only PT_F0_GUIDE_DEDICATED=1 reads it at t8; a failed copy
        // leaves the scalar u6/legacy F0 replicated across RGB exactly as before.
        boolean f0Guide = false;
        try {
            f0Guide = specularGuideTexture != null && specularGuideView != null
                && f.width == width && f.height == height
                && Dx12Native.dx12RtPathTraceSpecularGuideCopy(ctx, specularGuideTexture.handle());
        } catch (Throwable t) {
            f0Guide = false;
        }
        if (f0Guide) {
            f0GuideFrames++;
            if (!f0GuideLogged) {
                f0GuideLogged = true;
                System.err.println("[rt-path-trace] primary specular F0 guide=RGBA16F " + f.width
                    + "x" + f.height
                    + " native=u9 copy=dx12RtPathTraceSpecularGuideCopy preview=t8"
                    + " layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated");
                System.err.flush();
            }
        } else {
            f0GuideScalarFallbackFrames++;
            if (!f0GuideFallbackLogged) {
                f0GuideFallbackLogged = true;
                System.err.println("[rt-path-trace] primary specular F0 guide=scalar fallback "
                    + "(dx12RtPathTraceSpecularGuideCopy failed; u6/legacy F0 replicated across RGB)");
                System.err.flush();
            }
        }
        if (!firstOkLogged) {
            firstOkLogged = true;
            System.err.println("[rt-path-trace] Stage-B guided preview first dispatch ok: "
                + f.width + "x" + f.height + " signals=4 lights=" + Math.max(0, f.lightCount)
                + " (four-signal path trace; denoised by native AMD RR when guides are ready)");
            System.err.flush();
        }
        if (!signalModeLogged) {
            signalModeLogged = true;
            System.err.println("[rt-path-trace] path signal mode="
                + (SIGNAL_MODE_NRC_ONLY ? "nrc-only" : "full")
                + " env=" + SIGNAL_MODE_ENV + " request="
                + signalModeName(SIGNAL_MODE_REQUEST)
                + (SIGNAL_MODE_NRC_ONLY
                    ? " (raw IndirectDiffuse + NRC guides u4/u5 + dedicated guide u6 + emission"
                        + " u10; direct NEE, first-lobe-specular/water-secondary rays,"
                        + " IndirectSpecular and RR-guide writes skipped)"
                    : " (previous four-signal path; explicit full or a consumer/eligibility"
                        + " guard)"));
            System.err.flush();
        }
        if (!previewModeLogged) {
            previewModeLogged = true;
            if (PREVIEW_MODE == MODE_FULL_PRIMARY) {
                System.err.println("[rt-path-trace] preview mode=FULL_PRIMARY env="
                    + FULL_PRIMARY_ENV + "=1 exposure=" + FULL_PRIMARY_EXPOSURE
                    + " autoExposure="
                    + (FULL_PRIMARY_AUTO_EXPOSURE_ENABLED ? "on" : "off")
                    + " autoKey=" + FULL_PRIMARY_AUTO_KEY
                    + " exposureEval="
                    + (FULL_PRIMARY_GAIN_PASS_ACTIVE ? "gain-pass-1x1" : "per-pixel-8x8")
                    + " emaAlpha=" + FULL_PRIMARY_EXPOSURE_EMA
                    + " emaStepClamp=" + FULL_PRIMARY_EXPOSURE_EMA_STEP
                    + " gainLog=" + (FULL_PRIMARY_GAIN_LOG_ENABLED
                        ? "every-" + FULL_PRIMARY_GAIN_LOG_INTERVAL + "-frames" : "off")
                    + " tonemap=" + tonemapName(FULL_PRIMARY_TONEMAP_MODE)
                    + " denoise=" + FULL_PRIMARY_DENOISE_STRENGTH
                    + " formula=diffuseAlbedo*(DirectDiffuse+IndirectDiffuse)+specularF0RGB*"
                    + "(DirectSpecular+IndirectSpecular)+primaryEmission; sky=DirectDiffuse.rgb; "
                    + "f0Guide=" + (f0Guide ? "u9-rgb" : "u6-scalar-fallback") + "; "
                    + "emission=u10 linear-HDR added before "
                    + "transfer="
                    + (FULL_PRIMARY_AUTO_EXPOSURE_ENABLED ? "autoExposure*exposure" : "exposure")
                    + "->"
                    + (FULL_PRIMARY_TONEMAP_MODE == TONEMAP_REINHARD ? "Reinhard" : "ACES")
                    + "->sRGB; history=Stage-C"
                    + " historyValidate=" + (FULL_PRIMARY_HISTORY_VALIDATE ? "on" : "off")
                    + " historyClamp=" + FULL_PRIMARY_HISTORY_CLAMP_LO + "/"
                    + FULL_PRIMARY_HISTORY_CLAMP_HI
                    + " historyBias=" + FULL_PRIMARY_HISTORY_BIAS
                    + " historyWeight=" + FULL_PRIMARY_HISTORY_WEIGHT);
                System.err.flush();
            } else if (PREVIEW_MODE == MODE_MATERIAL_DEBUG) {
                System.err.println("[rt-path-trace] preview mode=MATERIAL_DEBUG env="
                    + MATERIAL_DEBUG_ENV + " value="
                    + materialDebugViewName(MATERIAL_DEBUG_MODE)
                    + " panels=[diffuseAlbedo|specularF0RGB|metal-likely]; history=off"
                    + " f0Guide=" + (f0Guide ? "u9-rgb" : "u6-scalar-fallback"));
                System.err.flush();
            } else if (PREVIEW_MODE == MODE_EMISSION_DEBUG) {
                System.err.println("[rt-path-trace] preview mode=EMISSION_DEBUG env="
                    + EMISSION_DEBUG_ENV + " value="
                    + emissionDebugViewName(EMISSION_DEBUG_VIEW)
                    + " source=t6(PrimaryEmission RGBA16F linear-HDR u10 copy); sentinel="
                    + "uncovered(alpha<0.5) dark-blue-gray; copy="
                    + (primaryEmission ? "available" : "unavailable(magenta)")
                    + " view="
                    + (EMISSION_DEBUG_VIEW == EMISSION_DEBUG_BRIGHTNESS
                        ? "AcesFitted(linear*2)->sRGB" : "raw linear*0.25->sRGB")
                    + "; history=off");
                System.err.flush();
            }
        }
        if (GUIDED_MODULATION && !guidedRrNoticeLogged) {
            guidedRrNoticeLogged = true;
            System.err.println("[rt-path-trace] guided modulation opt-in: path signals="
                + (GUIDED_RR_BYPASS
                    ? "raw (path-trace RR bypassed; " + RR_ALLOW_ENV + "=1 re-enables RR)"
                    : "RR-denoised (DX12_PT_RR_ALLOW or DX12_PT_RR_BYPASS active)")
                + " | native [rt-denoise] path-trace 4-signal RR bypassed line is authoritative");
            System.err.flush();
        }
        int texfmt = GpuFormat.RGBA16_FLOAT.ordinal();
        long pipeline = compositePipeline(texfmt, wantHistory, dedicatedGuide, primaryEmission,
            f0Guide);
        if (pipeline == 0L && wantHistory) {
            wantHistory = false;
            pipeline = compositePipeline(texfmt, false, dedicatedGuide, primaryEmission, f0Guide);
        }
        if (pipeline == 0L) {
            failures++;
            if (!failLogged) {
                failLogged = true;
                System.err.println("[rt-path-trace] preview composite pipeline creation failed");
                System.err.flush();
            }
            return false;
        }
        long tonemap = tonemapPipeline(f.colorFormatOrdinal);
        if (tonemap == 0L) {
            failures++;
            if (!failLogged) {
                failLogged = true;
                System.err.println("[rt-path-trace] tone-map pipeline creation failed");
                System.err.flush();
            }
            return false;
        }
        final long gainPipelineHandle = fullPrimaryGain
            ? fullPrimaryGainPipeline(gainEmaHistory) : 0L;
        if (fullPrimaryGain && gainPipelineHandle == 0L) {
            failures++;
            if (!failLogged) {
                failLogged = true;
                System.err.println("[rt-path-trace] full-primary auto-exposure gain pipeline"
                    + " creation failed");
                System.err.flush();
            }
            return false;
        }
        int writeIndex = linearWriteIndex;
        int historyIndex = linearHistoryIndex;
        int gainWrite = gainWriteIndex;
        int gainHistory = gainHistoryIndex;
        // Pass 1: linear-light guided composite (+ optional linear-HDR history) -> RGBA16F.
        Dx12Native.dx12BeginRenderPass(ctx, new long[]{linearTextures[writeIndex].handle()},
            new int[]{0},
            new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, f.width, f.height);
        try {
            Dx12Native.dx12SetPipeline(ctx, pipeline, false);
            java.util.ArrayList<Dx12ShaderPackRenderer.Dx12TextureRef> refs =
                new java.util.ArrayList<>();
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(sceneCopy, sceneCopyView,
                f.colorFormatOrdinal, 3));
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(targets[0], views[0], texfmt, 3));
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(targets[1], views[1], texfmt, 3));
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(targets[2], views[2], texfmt, 3));
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(targets[3], views[3], texfmt, 3));
            // t5: dedicated RGBA8_UNORM primary guide (no RR involvement). Always bound so the
            // dense descriptor table is stable; only PT_GUIDE_DEDICATED=1 reads it.
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(
                guideTexture, guideView, GpuFormat.RGBA8_UNORM.ordinal(), 3));
            // t6: dedicated RGBA16F additive primary emission (never in RR). Only
            // PT_EMISSION_AVAILABLE=1 reads it; History stays at t7 in both cases.
            refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(emissionTexture, emissionView,
                texfmt, 3));
            // t8: optional full-RGB specular F0 guide (native u9 copy, RGBA16F). Always bound;
            // only PT_F0_GUIDE_DEDICATED=1 reads it. t7 is Stage-C history when active, otherwise
            // a duplicate of this guide keeps the dense descriptor table contiguous (the shader
            // never reads t7 without history).
            Dx12ShaderPackRenderer.Dx12TextureRef f0GuideRef =
                new Dx12ShaderPackRenderer.Dx12TextureRef(specularGuideTexture, specularGuideView,
                    texfmt, 3);
            if (wantHistory) {
                refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(
                    linearTextures[historyIndex], linearViews[historyIndex], texfmt, 3));
            } else {
                refs.add(f0GuideRef);
            }
            refs.add(f0GuideRef);
            Dx12ShaderPackRenderer.pushDescriptors(ctx, refs, f.uniformBuffer, f.uniformSlot);
            Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
        } finally {
            Dx12Native.dx12EndRenderPass(ctx);
        }
        if (fullPrimaryGain) {
            // Pass 1b: 1x1 auto-exposure gain (identical 64-sample grid once per frame, optional
            // EMA against the previous gain target) -> RGBA16F, exposed at t1 of the tone-map.
            Dx12Native.dx12BeginRenderPass(ctx,
                new long[]{gainTextures[gainWrite].handle()}, new int[]{0},
                new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, 1, 1);
            try {
                Dx12Native.dx12SetPipeline(ctx, gainPipelineHandle, false);
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(
                        linearTextures[writeIndex], linearViews[writeIndex], texfmt, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(
                        gainTextures[gainHistory], gainViews[gainHistory],
                        GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    f.uniformBuffer, f.uniformSlot);
                Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
            } finally {
                Dx12Native.dx12EndRenderPass(ctx);
            }
            if (!gainPassLogged) {
                gainPassLogged = true;
                System.err.println("[rt-path-trace] full-primary auto-exposure gain pass=1x1"
                    + " (once per frame) target=" + f.width + "x" + f.height
                    + "->1x1 RGBA16F channels=r:finalGain,g:rawGain,b:avgLum; ema="
                    + (FULL_PRIMARY_EXPOSURE_EMA > 0.0f ? "on" : "off")
                    + " alpha=" + FULL_PRIMARY_EXPOSURE_EMA
                    + " stepClamp=" + FULL_PRIMARY_EXPOSURE_EMA_STEP
                    + " history=" + (gainEmaHistory ? "previous-gain" : "seed/raw")
                    + "; log=" + (FULL_PRIMARY_GAIN_LOG_ENABLED
                        ? "every-" + FULL_PRIMARY_GAIN_LOG_INTERVAL + "-frames" : "off"));
                System.err.flush();
            }
            // Gain logging: blocking five-band readback of the *previous* frame's 1x1 target
            // (the target this frame read as EMA history). Runs on a diagnostics cadence only;
            // the just-recorded current gains are not submitted yet, so this logs the previous
            // completed value (r=finalGain, g=rawGain, b=avgLum).
            if (FULL_PRIMARY_GAIN_LOG_ENABLED && gainPreviousValid
                && ++gainLogCounter >= FULL_PRIMARY_GAIN_LOG_INTERVAL) {
                gainLogCounter = 0;
                logAutoExposureGain(gainTextures[gainHistory].handle(), f.frameIndex);
            }
        }
        // Pass 2: exposure + ACES fit + sRGB encode -> the caller's display colour target.
        Dx12Native.dx12BeginRenderPass(ctx, new long[]{color.handle()}, new int[]{0},
            new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, f.width, f.height);
        try {
            Dx12Native.dx12SetPipeline(ctx, tonemap, false);
            if (fullPrimaryGain) {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(
                        linearTextures[writeIndex], linearViews[writeIndex], texfmt, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(
                        gainTextures[gainWrite], gainViews[gainWrite],
                        GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    f.uniformBuffer, f.uniformSlot);
            } else {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(
                        linearTextures[writeIndex], linearViews[writeIndex], texfmt, 3)),
                    f.uniformBuffer, f.uniformSlot);
            }
            Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
        } finally {
            Dx12Native.dx12EndRenderPass(ctx);
        }
        // The rendered buffer becomes next frame's history; the old history becomes next
        // frame's write target. Remember the pose even on a history-less frame so a following
        // stationary frame can blend against the buffer rendered here.
        linearWriteIndex = historyIndex;
        linearHistoryIndex = writeIndex;
        historyValid = true;
        historyPreviewMode = PREVIEW_MODE;
        if (fullPrimaryGain) {
            gainWriteIndex = gainHistory;
            gainHistoryIndex = gainWrite;
            gainValid = true;
            lastGainFrame = f.frameIndex;
            lastGainCamX = f.cameraX;
            lastGainCamY = f.cameraY;
            lastGainCamZ = f.cameraZ;
            lastGainWidth = f.width;
            lastGainHeight = f.height;
        }
        rememberPose(f);
        if (wantHistory && !historyLoggedFirstUse) {
            historyLoggedFirstUse = true;
            System.err.println("[rt-path-trace] Stage-C linear-HDR preview history active: "
                + f.width + "x" + f.height
                + " (camera-continuous, relative HDR clamp, 0.65 history mix)");
            System.err.flush();
        }
        composites++;
        return true;
    }

    private void closeTargets() {
        closeHistory();
        closeGainTargets();
        for (int i = 0; i < views.length; i++) {
            if (views[i] != null) {
                views[i].close();
                views[i] = null;
            }
            if (targets[i] != null) {
                targets[i].close();
                targets[i] = null;
            }
        }
        if (guideView != null) {
            guideView.close();
            guideView = null;
        }
        if (guideTexture != null) {
            guideTexture.close();
            guideTexture = null;
        }
        if (emissionView != null) {
            emissionView.close();
            emissionView = null;
        }
        if (emissionTexture != null) {
            emissionTexture.close();
            emissionTexture = null;
        }
        if (specularGuideView != null) {
            specularGuideView.close();
            specularGuideView = null;
        }
        if (specularGuideTexture != null) {
            specularGuideTexture.close();
            specularGuideTexture = null;
        }
    }

    void close() {
        closeTargets();
        closeHistory();
        if (constantsView != null) {
            constantsView.close();
            constantsView = null;
        }
        if (constantsBuffer != null) {
            constantsBuffer.close();
            constantsBuffer = null;
        }
        constantsMapped = null;
        if (compositePipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(compositePipeline);
            compositePipeline = 0L;
        }
        if (historyPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(historyPipeline);
            historyPipeline = 0L;
        }
        if (tonemapPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(tonemapPipeline);
            tonemapPipeline = 0L;
        }
        if (gainPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(gainPipeline);
            gainPipeline = 0L;
        }
        if (gainHistoryPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(gainHistoryPipeline);
            gainHistoryPipeline = 0L;
        }
        compositeFormat = -1;
        compositeMode = -1;
        compositeDedicated = false;
        compositeEmission = false;
        compositeF0Guide = false;
        historyFormat = -1;
        historyPipelineMode = -1;
        historyDedicated = false;
        historyEmission = false;
        historyF0Guide = false;
        tonemapFormat = -1;
        tonemapMode = -1;
        tonemapGainPass = false;
        gainPipelineMode = -1;
        gainHistoryPipelineMode = -1;
        historyLoggedFirstUse = false;
        gainPassLogged = false;
        previewModeLogged = false;
        signalModeLogged = false;
        dedicatedGuideLogged = false;
        legacyGuideFallbackLogged = false;
        primaryEmissionLogged = false;
        primaryEmissionMissingLogged = false;
        f0GuideLogged = false;
        f0GuideFallbackLogged = false;
        dedicatedGuideFrames = 0;
        legacyGuideFallbackFrames = 0;
        primaryEmissionFrames = 0;
        primaryEmissionSkippedFrames = 0;
        f0GuideFrames = 0;
        f0GuideScalarFallbackFrames = 0;
        lastHistoryFrame = Integer.MIN_VALUE;
        width = 0;
        height = 0;
    }
}
