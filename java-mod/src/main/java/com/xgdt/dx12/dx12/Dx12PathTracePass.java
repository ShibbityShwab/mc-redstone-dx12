package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.textures.GpuTexture;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.List;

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
 * first-bounce diffuse albedo and scalar specular F0 from the four RGB signals and carries that
 * guide in the preserved direct-signal alpha channels (packed; see {@code DecodePrimaryGuide}).
 * The composite re-applies the guide once after RR, before summing or tinting. The composite
 * keeps the existing world-colour copy as the texture/geometry/entity carrier and uses the
 * re-modulated path-traced diffuse, indirect/local-light and specular energy to drive an
 * exposure-calibrated gain, coloured GI tint, ambient fill and specular highlights. Materials are
 * still per-block averages rather than per-hit texture/normal maps; entities are primary AABB
 * proxies. On path-trace failure the caller falls through to the untouched hybrid chain.
 */
final class Dx12PathTracePass {
    private static final int USAGE_UAV = 32;
    private static final int CONST_BYTES = 288;
    // D3D12 root CBV addresses are 256-byte aligned; 288 bytes needs a 512-byte ring slot.
    private static final int CONST_SLOT = 512;
    private static final int CONST_RING = 3;

    private static final String COMPOSITE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> DirectDiffuse : register(t1);
        Texture2D<float4> IndirectDiffuse : register(t2);
        Texture2D<float4> DirectSpecular : register(t3);
        Texture2D<float4> IndirectSpecular : register(t4);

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
            float specularF0;
            bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0);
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

            // Linear-HDR guided radiance: the carrier is sRGB-decoded and modulated in linear
            // light. This RGBA16F target is accumulated/reprojected in linear HDR before the
            // separate TONEMAP_PS applies exposure + ACES fit + sRGB encode.
            return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);
        }
        """;

    /**
     * Stage-C history variant: blends the previous stabilized preview with the current one using
     * a bounded neighbourhood clamp. Only bound when the camera/size/frame sequence is continuous;
     * camera cuts/discontinuities use {@link #COMPOSITE_PS} and re-seed the history.
     */
    private static final String COMPOSITE_HISTORY_PS = COMPOSITE_PS
        .replace("Texture2D<float4> IndirectSpecular : register(t4);",
            "Texture2D<float4> IndirectSpecular : register(t4);\n"
                + "        Texture2D<float4> History : register(t5);")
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
    private final Dx12GpuTexture[] linearTextures = new Dx12GpuTexture[2];
    private final Dx12GpuTextureView[] linearViews = new Dx12GpuTextureView[2];
    /** Buffer the current frame composites into; never the history buffer it samples. */
    private int linearWriteIndex;
    /** Buffer holding the most recently completed frame, used as history when continuous. */
    private int linearHistoryIndex = 1;
    private int width;
    private int height;
    private Dx12GpuBuffer constantsBuffer;
    private GpuBufferSlice.MappedView constantsView;
    private ByteBuffer constantsMapped;
    private long compositePipeline;
    private int compositeFormat = -1;
    private long historyPipeline;
    private int historyFormat = -1;
    private long tonemapPipeline;
    private int tonemapFormat = -1;
    private int historyWidth;
    private int historyHeight;
    private int historyTargetFormat = -1;
    private boolean historyValid;
    private boolean historyLoggedFirstUse;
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
            && views[2] != null && views[3] != null) {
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
        ensureHistory(w, h);
        System.err.println("[rt-path-trace] Stage-C linear-HDR preview targets created " + w + "x" + h
            + " signals=4 (RGBA16F) + linear RGBA16F ping-pong targets");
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
    }

    private boolean historyContinuous(Frame f) {
        if (!historyValid
            || linearTextures[0] == null || linearTextures[1] == null
            || linearViews[0] == null || linearViews[1] == null
            || linearWriteIndex == linearHistoryIndex) {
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

    private long compositePipeline(int formatOrdinal, boolean withHistory) {
        if (!withHistory) {
            if (compositePipeline != 0L && compositeFormat == formatOrdinal) {
                return compositePipeline;
            }
            if (compositePipeline != 0L) {
                Dx12Native.dx12DestroyPipeline(compositePipeline);
                compositePipeline = 0L;
            }
            long handle = Dx12ShaderPackRenderer.createPipeline(
                Dx12ShaderPackRenderer.FULLSCREEN_VS, COMPOSITE_PS, formatOrdinal,
                new int[]{3, 3, 3, 3, 3}, 0, 0);
            compositePipeline = handle;
            compositeFormat = formatOrdinal;
            return handle;
        }
        if (historyPipeline != 0L && historyFormat == formatOrdinal) {
            return historyPipeline;
        }
        if (historyPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(historyPipeline);
            historyPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, COMPOSITE_HISTORY_PS, formatOrdinal,
            new int[]{3, 3, 3, 3, 3, 3}, 0, 0);
        historyPipeline = handle;
        historyFormat = formatOrdinal;
        return handle;
    }

    private long tonemapPipeline(int outputFormatOrdinal) {
        if (tonemapPipeline != 0L && tonemapFormat == outputFormatOrdinal) {
            return tonemapPipeline;
        }
        if (tonemapPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(tonemapPipeline);
            tonemapPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, TONEMAP_PS, outputFormatOrdinal,
            new int[]{3}, 0, 0);
        tonemapPipeline = handle;
        tonemapFormat = outputFormatOrdinal;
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
        boolean wantHistory = historyContinuous(f);
        // A failed or discontinuous frame must not leave the prior buffer eligible as history.
        historyValid = false;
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
        if (!firstOkLogged) {
            firstOkLogged = true;
            System.err.println("[rt-path-trace] Stage-B guided preview first dispatch ok: "
                + f.width + "x" + f.height + " signals=4 lights=" + Math.max(0, f.lightCount)
                + " (four-signal path trace; denoised by native AMD RR when guides are ready)");
            System.err.flush();
        }
        int texfmt = GpuFormat.RGBA16_FLOAT.ordinal();
        long pipeline = compositePipeline(texfmt, wantHistory);
        if (pipeline == 0L && wantHistory) {
            wantHistory = false;
            pipeline = compositePipeline(texfmt, false);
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
        int writeIndex = linearWriteIndex;
        int historyIndex = linearHistoryIndex;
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
            if (wantHistory) {
                refs.add(new Dx12ShaderPackRenderer.Dx12TextureRef(
                    linearTextures[historyIndex], linearViews[historyIndex], texfmt, 3));
            }
            Dx12ShaderPackRenderer.pushDescriptors(ctx, refs, f.uniformBuffer, f.uniformSlot);
            Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
        } finally {
            Dx12Native.dx12EndRenderPass(ctx);
        }
        // Pass 2: exposure + ACES fit + sRGB encode -> the caller's display colour target.
        Dx12Native.dx12BeginRenderPass(ctx, new long[]{color.handle()}, new int[]{0},
            new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, f.width, f.height);
        try {
            Dx12Native.dx12SetPipeline(ctx, tonemap, false);
            Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                new Dx12ShaderPackRenderer.Dx12TextureRef(
                    linearTextures[writeIndex], linearViews[writeIndex], texfmt, 3)),
                f.uniformBuffer, f.uniformSlot);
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
        compositeFormat = -1;
        historyFormat = -1;
        tonemapFormat = -1;
        historyLoggedFirstUse = false;
        lastHistoryFrame = Integer.MIN_VALUE;
        width = 0;
        height = 0;
    }
}
