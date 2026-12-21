package com.xgdt.dx12.dx12;

import com.mojang.blaze3d.pipeline.RenderTarget;
import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import com.xgdt.dx12.config.Dx12Config;
import com.xgdt.dx12.shaderpack.ShaderPackManager;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import net.minecraft.client.Minecraft;
import net.minecraft.client.Screenshot;
import net.minecraft.client.renderer.state.GameRenderState;
import net.minecraft.client.renderer.state.level.CameraRenderState;
import net.minecraft.client.renderer.state.level.LevelRenderState;
import net.minecraft.client.renderer.state.level.SkyRenderState;
import net.minecraft.client.renderer.texture.TextureAtlas;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.data.AtlasIds;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.permissions.PermissionSet;
import org.joml.Matrix4f;

/**
 * 内置光追太阳阴影（不依赖第三方 HLSL 光影包）。
 *
 * <p>原生侧的两块拼图早就齐了：{@code dx12_rt_scene.cpp} 里完整的 DXR 管线
 * （per-section BLAS / TLAS / 内嵌 DXIL 的 RTPSO / {@code rtDispatch}），以及
 * {@code Dx12ShaderPackRenderer} 里被验证过的 uniform 布局与调用顺序。缺的只是
 * 一个"自己就会跑"的驱动：以前只有光影包声明 {@code type: "raytrace"} 的 pass 时，
 * {@code updateRaytracing()} 才会打开 {@link Dx12RtScene#enabled}。
 *
 * <p>本类每帧（{@code LevelRenderer.render} 返回后、深度仍有效时）做四件事：
 * <ol>
 *   <li>{@code rt_shadows=1} 时打开 {@link Dx12RtScene#enabled}，让 Mixin 把区块
 *       网格的 CPU 顶点送进原生场景（flag=0 时<b>一行代码都不执行</b>：不开捕获、
 *       不建 BLAS/TLAS、不 dispatch、不分配任何 RT 纹理，命令流与未接入时一致）；</li>
 *   <li>{@code dx12RtBuildScene}：分帧构建 BLAS + 脏时重建 TLAS；</li>
 *   <li>{@code dx12RtDispatch}：深度重建世界位置 → 太阳 shadow ray → 可见性纹理
 *       （RGBA16_FLOAT + UAV，与光影包 {@code fx:N} 输出槽完全同规格）；</li>
 *   <li>合成：把可见性乘到世界颜色上（FSR 之前，见 {@link #COMPOSITE_PS} 注释）。</li>
 * </ol>
 *
 * <p><b>uniform 布局</b>：与 {@link Dx12ShaderPackRenderer#UNIFORM_HEADER} 完全一致
 * （raygen 只读 CameraPosition@32 / SunDirection@48 / PassParams@64 /
 * InvViewProj@144），这里不发明新布局，只是把自己那份 1024 字节槽位按同样偏移填好。
 * {@code PassParams} 的语义由这个 DXIL 决定：{@code y} = shadow ray 最大长度，
 * {@code z} = 沿法线的起点偏移；{@code x} 留给合成阶段的阴影强度。
 *
 * <p><b>任何失败都不影响客户端</b>：{@code dx12RtBuildScene} / {@code dx12RtDispatch}
 * 返回 false、管线创建失败、本类内部抛异常——一律记录一次并由调用方继续普通的
 * 世界渲染（世界颜色没有被触碰，因为合成步骤在 dispatch 成功之后才会录制）。
 */
@Environment(EnvType.CLIENT)
public final class Dx12RtShadowDriver {
    private static final String TAG = "[rt-shadow]";
    private static final Dx12RtShadowDriver INSTANCE = new Dx12RtShadowDriver();
    /**
     * F-013-A bridge: NRC trains on the filtered path-traced indirect-diffuse target and adds a
     * dimensionless, agreement-gated signed correction (at most 4% of local display-linear value;
     * ramp reaches 1 only after the training schedule has covered the whole grid). Default ON
     * after the clean max-quality A/Bs at full-res (1900-frame coverage) and res_div=2 (420-frame
     * near-full ramp). Set DX12_NRC_PATH_BRIDGE=0 to use the path preview without NRC.
     */
    private static final boolean NRC_PATH_BRIDGE = readEnvFlagDefaultOn("DX12_NRC_PATH_BRIDGE");

    private static boolean readEnvFlagDefaultOn(String name) {
        String value = System.getenv(name);
        if (value == null) {
            return true;
        }
        String v = value.trim().toLowerCase(java.util.Locale.ROOT);
        return !(v.equals("0") || v.equals("false") || v.equals("off") || v.equals("no"));
    }

    /**
     * Opt-in {@code DX12_RT_COMPOSITE=1}: fetch the composite's 1:1 visibility/denoised/
     * reflection inputs with {@code Load(position.xy)} instead of the filtered sampler.
     * Off (the default) returns the shipped shader text unchanged.
     */
    private static String withRtCompositeReads(String shader) {
        return RtOptions.RT_COMPOSITE ? RtOptions.compositeLoadReads(shader) : shader;
    }

    /** shadow ray 最大长度（方块）。超出后按"受光"处理——只影响近处阴影。 */
    private static final float MAX_RAY_DISTANCE = 256.0f;
    /** 沿几何法线的起点偏移（方块），避免自阴影（shadow acne）。 */
    private static final float NORMAL_OFFSET = 0.05f;

    /**
     * 合成 pass。在 FSR 之前把可见性乘进世界颜色。
     *
     * <p><b>它近似了什么</b>：没有 G-Buffer，因此无法把"太阳直射"从像素辐射里
     * 分离出来。这里假设太阳直射在像素亮度中占固定比例 {@code s}（{@code PassParams.x}，
     * 配置项 {@code rt_shadow_strength}/100）：被遮挡的像素整体乘
     * {@code 1 - s}，受光像素乘 1（即原样写回，画面不变）。等价于
     * {@code color *= 1 - s * (1 - visibility)}。
     *
     * <p>它不使用可见性做任何空间滤波，也不区分材质：阴影边缘是 1 个像素的硬边
     * （ray 只取一次命中，payload 为 0/1），水面/玻璃/植被这些不该投阴影的层
     * 没有参与 BLAS（只捕获 SOLID/CUTOUT），因此不会产生错误的阴影。
     */
    private static final String COMPOSITE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> Visibility : register(t1);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Visibility.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            return float4(scene.rgb * (1.0 - occlusion), scene.a);
        }
        """;

    /**
     * Mask-path composite with the RT water-reflection blend.
     *
     * <p>Same visibility multiplication as {@link #COMPOSITE_PS}, then applies the reflection
     * buffer: its rgb is the Fresnel-weighted reflected colour and its a is the Fresnel weight, so
     * the blend is {@code color*(1-F) + refl.rgb}. Only selected when {@code rtx_reflections=1};
     * the shipped composite pipeline stays untouched.
     */
    private static final String COMPOSITE_REFLECTIONS_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> Visibility : register(t1);
        Texture2D<float4> Reflections : register(t2);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Visibility.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            float3 color = scene.rgb * (1.0 - occlusion);
            float4 refl = Reflections.Sample(InSampler, uv);
            float fresnel = saturate(refl.a);
            color = color * (1.0 - fresnel) + refl.rgb;
            return float4(color, scene.a);
        }
        """;

    /**
     * Composite with the NRC GI term.
     *
     * <p>This is NOT "add the prediction on top of the tonemapped colour" (that
     * was the 2026-12-09 defect: it lifted every pixel, including blacks, by the
     * same amount and only showed red bilinear bleed at silhouettes).  Stage D2
     * in nrc_gi.hlsl already turned the quarter-res prediction into two
     * full-resolution terms from real depth:
     * <pre>
     *   GiTex.rgb = prediction * albedo * gain   (linear radiance to ADD)
     *   GiTex.a   = 1 - giFraction * gain * mask (attenuation of what was there)
     * </pre>
     * so the composite's job is only to evaluate, in LINEAR light:
     * <pre>
     *   out = scene * (1 - giFraction) + prediction * albedo
     * </pre>
     * The colour target is RGBA8_UNORM and the world shaders have already
     * gamma-encoded it, so this de-gammas, adds, and re-encodes.  That is the
     * "invert the tonemap for the addition" option: the preferred "add before
     * tonemapping" is unreachable because this pass runs after the whole world
     * render.  {@code Misc.x} carries the gamma (nrc_display_gamma).
     *
     * <p>Debug views need no separate shader: for those, Stage D2 writes the
     * display-ready value into rgb with a = 0, so the same body shows it alone.
     */
    /**
     * Radiance-mode composite (rt_lighting=1 + rt_denoise=1): the SAME
     * visibility multiplication as {@link #COMPOSITE_DENOISED_PS}, but performed
     * in LINEAR light. The legacy path multiplies the display-encoded colour,
     * which preserves the mask's structured frame-to-frame changes as
     * camera-locked streaks; the denoised radiance ratio is applied here after
     * de-gamma and re-encoded, which is the architectural fix for that artifact
     * (docs/RTGI-RADIANCE-SPEC.md). {@code Misc.x} carries the display gamma.
     */
    private static final String COMPOSITE_RADIANCE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float> Denoised : register(t1);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Denoised.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            float gamma = max(Misc.x, 1.0);
            float3 lin = pow(max(scene.rgb, 0.0), gamma);
            lin *= (1.0 - occlusion);
            return float4(pow(max(lin, 0.0), 1.0 / gamma), scene.a);
        }
        """;

    /**
     * Radiance-mode composite with the RT water-reflection blend (shipped only when {@code
     * rt_lighting=1} is combined with {@code rtx_reflections=1}). Same linear-light math as
     * {@link #COMPOSITE_RADIANCE_PS}, then the display-space reflection blend.
     */
    private static final String COMPOSITE_RADIANCE_REFLECTIONS_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float> Denoised : register(t1);
        Texture2D<float4> Reflections : register(t2);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Denoised.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            float gamma = max(Misc.x, 1.0);
            float3 lin = pow(max(scene.rgb, 0.0), gamma);
            lin *= (1.0 - occlusion);
            float3 outDisp = pow(max(lin, 0.0), 1.0 / gamma);
            float4 refl = Reflections.Sample(InSampler, uv);
            float fresnel = saturate(refl.a);
            return float4(outDisp * (1.0 - fresnel) + refl.rgb, scene.a);
        }
        """;

    /**
     * Physical sky / atmosphere replacement for {@code rtx_sky=1}.
     *
     * <p>Runs as one full-screen pass after the world render, reading the world
     * colour copy and the depth buffer and writing a second colour copy in which
     * every sky pixel is the single-scattering Rayleigh/Mie atmosphere instead of
     * vanilla's sky. The shadow/radiance composite then reads THIS copy, so the
     * whole existing composite chain (mask, radiance, NRC) is unchanged.
     *
     * <p>The model: exponential atmosphere (Rg=6360 km, Ra=6420 km, Hr=8 km,
     * Hm=1.2 km), 12 view samples x 4 sun samples, Rayleigh + Mie phase
     * functions, a multiple-scattering fill term (the single-scattering horizon
     * is otherwise too red), a sun disk and glow, a warm twilight band and a
     * star field below the horizon. The extinction is deliberately scaled down
     * from the physical values (0.12x Rayleigh, 0.35x Mie): the unscaled model
     * turns the whole daytime horizon orange because it lacks proper multiple
     * scattering, while this keeps the noon horizon pale and the sunset warm.
     * Constants are first-pass art direction, not radiometry.
     */
    private static final String SKY_REPLACE_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float> Depth : register(t1);
        Texture2D<float> WaterMask : register(t2);
        SamplerState InSampler : register(s0);

        static const float PI = 3.14159265;
        static const float RG = 6360000.0;
        static const float RA = 6420000.0;
        static const float HR = 8000.0;
        static const float HM = 1200.0;
        static const float3 BETA_R = float3(5.802e-6, 13.558e-6, 33.1e-6) * 0.06;
        static const float BETA_M = 21e-6 * 0.05;
        static const float SUN_E = 20.0;
        static const float MS = 0.06;

        float3 atmosphere(float3 o, float3 d, float3 s)
        {
            float b = dot(o, d);
            float c = dot(o, o) - RA * RA;
            float disc = b * b - c;
            if (disc <= 0.0) return float3(0.0, 0.0, 0.0);
            float tAtm = -b + sqrt(disc);
            float tMax = tAtm;
            float cg = dot(o, o) - RG * RG;
            float dg = b * b - cg;
            if (dg > 0.0)
            {
                float tg = -b - sqrt(dg);
                if (tg > 0.0) tMax = min(tMax, tg);
            }
            const int N = 12;
            const int NS = 4;
            float ds = tMax / (float)N;
            float3 L = float3(0.0, 0.0, 0.0);
            float tauR = 0.0;
            float tauM = 0.0;
            [loop] for (int i = 0; i < N; ++i)
            {
                float t = ((float)i + 0.5) * ds;
                float3 p = o + d * t;
                float h = max(p.y - RG, 0.0);
                float rhoR = exp(-h / HR);
                float rhoM = exp(-h / HM);
                tauR += rhoR * ds;
                tauM += rhoM * ds;
                float b2 = dot(p, s);
                float c2 = dot(p, p) - RA * RA;
                float disc2 = b2 * b2 - c2;
                if (disc2 <= 0.0) continue;
                float tExit = -b2 + sqrt(disc2);
                float c2g = dot(p, p) - RG * RG;
                float d2g = b2 * b2 - c2g;
                if (d2g > 0.0)
                {
                    float tg2 = -b2 - sqrt(d2g);
                    if (tg2 > 0.0 && tg2 < tExit) continue;   // sun below the horizon here
                }
                float dss = tExit / (float)NS;
                float sR = 0.0;
                float sM = 0.0;
                [loop] for (int j = 0; j < NS; ++j)
                {
                    float3 q = p + s * dss * ((float)j + 0.5);
                    float hh = max(q.y - RG, 0.0);
                    sR += exp(-hh / HR) * dss;
                    sM += exp(-hh / HM) * dss;
                }
                float3 Tsun = exp(-(BETA_R * sR + BETA_M * sM));
                float mu = dot(d, s);
                float phR = 3.0 / (16.0 * PI) * (1.0 + mu * mu);
                const float g = 0.76;
                float phM = 3.0 / (8.0 * PI) * ((1.0 - g * g) * (1.0 + mu * mu))
                    / pow(max(1.0 + g * g - 2.0 * g * mu, 1e-4), 1.5);
                L += (BETA_R * rhoR * (phR + MS) + BETA_M * rhoM * (phM + MS))
                    * Tsun * SUN_E * ds;
            }
            return L * exp(-(BETA_R * tauR + BETA_M * tauM));
        }

        float hash13(float3 p)
        {
            p = frac(p * 0.1031);
            p += dot(p, p.yzx + 33.33);
            return frac((p.x + p.y) * p.z);
        }

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            // 26.4 reversed-Z: sky keeps a far epsilon, not exactly 0.
            float depth = Depth.Load(int3((int2)position.xy, 0));
            if (depth > 3e-4) return scene;
            // Water is translucent and does not write depth, so water-over-void
            // pixels carry the SKY depth. The frontend's water mask identifies
            // them; replacing those with sky would erase the ocean surface.
            if (WaterMask.Load(int3((int2)position.xy, 0)) > 0.0) return scene;

            float2 ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
            float4 p = mul(float4(ndc, 1.0, 1.0), InvViewProj);
            float3 dir = normalize(p.xyz / p.w);
            float3 sun = normalize(SunDirection.xyz);
            float3 o = float3(0.0, RG + max(CameraPosition.y, 0.0), 0.0);
            float3 L = atmosphere(o, dir, sun);

            float sunY = sun.y;
            float mu = dot(dir, sun);
            // Sun disk (0.267 deg radius) + forward glow.
            float disc = smoothstep(cos(radians(0.34)), cos(radians(0.20)), mu);
            L += float3(1.0, 0.96, 0.88) * disc * 300.0 * saturate(sunY * 20.0 + 0.5);
            L += float3(1.0, 0.55, 0.25) * pow(saturate(mu), 400.0) * 0.8
                * saturate(sunY * 5.0 + 0.2);
            // Warm twilight band hugging the horizon on the sun's side.
            float3 flatDir = normalize(float3(dir.x, 0.0, dir.z) + 1e-5);
            float3 flatSun = normalize(float3(sun.x, 0.0, sun.z) + 1e-5);
            float towardSun = saturate(0.5 + 0.5 * dot(flatDir, flatSun));
            float twilight = saturate(1.0 - abs(sunY) * 6.0) * towardSun;
            L += float3(1.0, 0.35, 0.10) * twilight
                * exp(-max(dir.y, 0.0) * 6.0) * 0.30;

            // Night: fade to a dark blue sky with a sparse procedural star field.
            float night = saturate((-sunY - 0.06) / 0.10);
            float3 nightSky = float3(0.004, 0.008, 0.018)
                * (0.6 + 0.4 * saturate(dir.y));
            float h = hash13(floor(dir * 420.0));
            nightSky += pow(h, 90.0) * 1.2;
            L = lerp(L, nightSky, night);

            // Artistic blue base: the single-scattering model alone is too
            // achromatic away from the sun; this gradient carries the sky blue and
            // fades out when the sun is low (the twilight terms take over).
            L += float3(0.15, 0.38, 1.10) * (0.55 + 0.45 * dir.y * dir.y)
                * saturate(sunY * 3.0 + 0.20);

            // Exposure + sRGB encode, then a luma-preserving saturation lift.
            float3 disp = 1.0 - exp(-max(L, 0.0) * 1.2);
            disp = pow(max(disp, 0.0), 1.0 / 2.2);
            float lum = dot(disp, float3(0.2126, 0.7152, 0.0722));
            disp = saturate(lum + (disp - lum) * 1.3);

            // Clouds (and any other colour-only overlay) do not write depth, so
            // they would be erased by the sky replacement. Clouds are bright AND
            // near-neutral, while the sky behind them is saturated (blue by day,
            // orange at dusk), so keep a pixel that is both bright and desaturated.
            float sceneLum = dot(scene.rgb, float3(0.2126, 0.7152, 0.0722));
            float skyLum = dot(disp, float3(0.2126, 0.7152, 0.0722));
            float cmax = max(scene.r, max(scene.g, scene.b));
            float cmin = min(scene.r, min(scene.g, scene.b));
            float csat = cmax > 1e-4 ? (cmax - cmin) / cmax : 0.0;
            if (sceneLum > skyLum * 0.95 && csat < 0.22) return scene;
            return float4(disp, 1.0);
        }
        """;

    private static String nrcCompositeShader(boolean denoised, boolean linear, boolean reflections) {
        String shadowRead = denoised
            ? "float visible = saturate(Denoised.Sample(InSampler, uv).r);"
            : "float visible = saturate(Visibility.Sample(InSampler, uv).r);";
        String shadowDecl = denoised
            ? "Texture2D<float> Denoised : register(t1);"
            : "Texture2D<float4> Visibility : register(t1);";
        return "Texture2D<float4> SceneColor : register(t0);\n"
            + shadowDecl + "\n"
            + "Texture2D<float4> GiTex : register(t2);\n"
            + (reflections ? "Texture2D<float4> Reflections : register(t3);\n" : "")
            + "SamplerState InSampler : register(s0);\n"
            + "\n"
            + "float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET\n"
            + "{\n"
            + "    float4 scene = SceneColor.Sample(InSampler, uv);\n"
            + "    " + shadowRead + "\n"
            + "    float occlusion = (1.0 - visible) * saturate(PassParams.x);\n"
            + "    float gamma = max(Misc.x, 1.0);\n"
            + "    // Full-res, 1:1: Load() so no resampling can re-introduce bleeding.\n"
            + "    float4 gi = GiTex.Load(int3((int2)position.xy, 0));\n"
            // linear = radiance mode: attenuate in LINEAR light, then add the
            // linear GI term. Legacy = attenuate the display-encoded colour and
            // de-gamma only for the GI addition (the pre-2026-12-10 behaviour).
            + (linear
                ? "    float3 baseLin = pow(max(scene.rgb, 0.0), gamma) * (1.0 - occlusion);\n"
                : "    float3 baseLin = pow(max(scene.rgb * (1.0 - occlusion), 0.0), gamma);\n")
            + "    float3 outLin = baseLin * saturate(gi.a) + max(gi.rgb, 0.0);\n"
            + "    float3 outDisp = pow(max(outLin, 0.0), 1.0 / gamma);\n"
            + (reflections
                ? "    float4 reflR = Reflections.Sample(InSampler, uv);\n"
                  + "    float fresnel = saturate(reflR.a);\n"
                  + "    return float4(outDisp * (1.0 - fresnel) + reflR.rgb, scene.a);\n"
                : "    return float4(outDisp, scene.a);\n")
            + "}\n";
    }

    /**
     * Path-trace bridge additive correction (F-013-A). The path preview already contains the
     * noisy path-traced indirect-diffuse signal, so NRC must not add light on top: native Stage
     * D2 writes {@code GiTex.rgb = (prediction - path indirect diffuse) * gain * mask * ramp}
     * with {@code GiTex.a = 1}. This pass decodes the display-encoded path composite to linear
     * light, adds that bounded correction and re-encodes - no attenuation term, no double count.
     */
    private static final String NRC_PATH_ADD_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float4> GiTex : register(t1);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float gamma = max(Misc.x, 1.0);
            float4 gi = GiTex.Load(int3((int2)position.xy, 0));
            float3 baseLin = pow(max(scene.rgb, 0.0), gamma);
            // Signed, already bounded/masked/confidence-gated correction (NrcGiModulate).
            float3 outLin = baseLin + gi.rgb * saturate(gi.a);
            return float4(pow(max(outLin, 0.0), 1.0 / gamma), scene.a);
        }
        """;

    private static final int USAGE_UAV = Dx12ShaderPackRenderer.USAGE_UNORDERED_ACCESS;

    /**
     * 降噪路径的合成 pass（{@code rt_denoise=1} 时使用）。
     *
     * <p>数学与 {@link #COMPOSITE_PS} 完全相同（{@code color *= 1 - s*(1-vis)}，
     * {@code s = rt_shadow_strength/100}），只是被降噪的可见性替换了原始掩码。
     * 两条路径的差异仅在输入纹理：这里读 R16_FLOAT 的降噪结果。
     *
     * <p>单独成一个 shader 是刻意的：{@code rt_denoise=0} 时用的是未经改动的
     * {@link #COMPOSITE_PS}，所以关闭时的命令流与像素输出与加入降噪之前逐字节一致。
     */
    private static final String COMPOSITE_DENOISED_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float> Denoised : register(t1);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Denoised.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            return float4(scene.rgb * (1.0 - occlusion), scene.a);
        }
        """;

    /**
     * Denoised mask composite with the RT water-reflection blend (the shipped {@code rt_denoise=1}
     * path). Same math as {@link #COMPOSITE_DENOISED_PS} plus {@code color*(1-F) + refl.rgb}.
     */
    private static final String COMPOSITE_REFLECTIONS_DENOISED_PS = """
        Texture2D<float4> SceneColor : register(t0);
        Texture2D<float> Denoised : register(t1);
        Texture2D<float4> Reflections : register(t2);
        SamplerState InSampler : register(s0);

        float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
        {
            float4 scene = SceneColor.Sample(InSampler, uv);
            float visible = saturate(Denoised.Sample(InSampler, uv).r);
            float occlusion = (1.0 - visible) * saturate(PassParams.x);
            float3 color = scene.rgb * (1.0 - occlusion);
            float4 refl = Reflections.Sample(InSampler, uv);
            float fresnel = saturate(refl.a);
            color = color * (1.0 - fresnel) + refl.rgb;
            return float4(color, scene.a);
        }
        """;

    /**
     * 把 {@code rt_sun_angle} / {@code rt_samples} 推给原生侧（每会话一次）。
     *
     * <p>原生侧把这两个值当编译期宏（半影角是常量、采样数是循环上界），所以
     * 真正生效在建 RTPSO 时；这里必须早于任何 dispatch。JNI 失败/库未加载都
     * 只是让圆锥退回默认值，不影响画面（原生侧自己会夹紧并记日志）。
     */
    private void sendSunConeConfig() {
        if (this.sunConeSent || !Dx12Native.isLoaded()) {
            return;
        }
        this.sunConeSent = true;
        try {
            Dx12Config config = Dx12Config.getInstance();
            Dx12Native.dx12RtSetSunCone(config.getRtSunAngle(), config.getRtSamples());
            // P0 reconciliation (2026-12-09). The raygen integrates a cone of half-angle
            // rt_sun_angle; the FSR Ray Regeneration denoiser is told the sun's angular radius
            // (DENOISE_ANGULAR_RADIUS_RAD, 0.00465 rad, fsr_ray_regeneration.h:66) and its contract
            // says that value controls penumbra width. If the two disagree, one of them is lying
            // about the sun. They now agree by construction (0.267 deg == 0.00465 rad); this line
            // makes the agreement visible in latest.log every session.
            final float denoiserRad = 0.00465f;
            float denoiserDeg = (float) Math.toDegrees(denoiserRad);
            float coneDeg = config.getRtSunAngle();
            float ratio = denoiserDeg > 1e-6f ? coneDeg / denoiserDeg : Float.NaN;
            System.err.println(String.format(java.util.Locale.ROOT,
                TAG + " sun cone: rt_sun_angle=%.4fdeg rt_samples=%d | denoiser angularRadius="
                    + "%.4frad=%.4fdeg -> ratio=%s (must be ~1.0; it was 1.5/0.267=5.62 before"
                    + " the P0 fix)", coneDeg, config.getRtSamples(), denoiserRad, denoiserDeg,
                Float.isNaN(ratio) ? "n/a" : String.format(java.util.Locale.ROOT, "%.2f", ratio)));
            System.err.flush();
        } catch (Throwable t) {
            System.err.println(TAG + " sun-cone config push failed (ignored): " + t);
            System.err.flush();
        }
    }

    /** 内置阴影是否已接管 {@link Dx12RtScene#enabled}（避免与光影包互相开关）。 */
    private boolean ownsScene;
    /** rt_sun_angle / rt_samples 是否已推给原生侧（每会话一次）。 */
    private boolean sunConeSent;
    /** 世界尺寸 / 目标句柄变化时重建的 RT 资源。 */
    private Dx12GpuTexture visibility;
    private Dx12GpuTextureView visibilityView;
    private Dx12GpuTexture colorCopy;
    private Dx12GpuTextureView colorCopyView;
    private Dx12GpuTextureView depthView;
    private int width;
    private int height;
    private long colorHandle;
    private long depthHandle;
    private GpuFormat colorFormat;
    private int compositeFormat = -1;
    private long compositePipeline;
    /** Linear-light composite for the radiance path (rt_lighting=1). */
    private long compositeRadiancePipeline;
    private int compositeRadianceFormat = -1;
    /** Mask-path composite with the water-reflection blend (rtx_reflections=1). */
    private long compositeReflectionsPipeline;
    private int compositeReflectionsFormat = -1;
    /** Denoised composite with the water-reflection blend (rtx_reflections=1 + rt_denoise=1). */
    private long compositeReflectionsDenoisedPipeline;
    private int compositeReflectionsDenoisedFormat = -1;
    /** Radiance composite with the water-reflection blend (rt_lighting=1 + rtx_reflections=1). */
    private long compositeRadianceReflectionsPipeline;
    private int compositeRadianceReflectionsFormat = -1;
    // ---- rtx_sky: physical sky replacement ----------------------------------
    /** World-colour copy with the physical sky in place of vanilla's. */
    private Dx12GpuTexture skyCopy;
    private Dx12GpuTextureView skyCopyView;
    /** rtx_sky pipelines: [0] without the water mask, [1] with it. */
    private final long[] skyPipeline = new long[2];
    private final int[] skyFormat = { -1, -1 };
    /** Format of the sky colour copy (the pipeline cache is keyed separately). */
    private int skyCopyFormat = -1;
    private long skyOk;
    private long skyFail;
    private boolean skyFailLogged;
    /** The depth texture itself (the sky pass binds its SRV alongside depthView). */
    private Dx12GpuTexture depthTexture;
    // ---- rtx_reflections: RT water reflections (probe phase) ------------------
    /** RGBA16F trace output: rgb = reflected display colour, a = Fresnel weight. */
    private Dx12GpuTexture reflectionTex;
    private Dx12GpuTextureView reflectionView;
    private int reflectionWidth;
    private int reflectionHeight;
    private long reflectionOk;
    private long reflectionFail;
    private boolean reflectionFailLogged;
    private boolean reflectionPathTraceSkipLogged;
    private boolean nrcPathTraceNoticeLogged;
    /** Path-trace -> NRC bridge: additive correction pipeline and evidence counters. */
    private long nrcPathAddPipeline;
    private int nrcPathAddFormat = -1;
    private long pathNrcOk;
    private long pathNrcFail;
    private boolean nrcPathBridgeFirstOkLogged;
    private boolean nrcPathCorrectionFailLogged;
    private boolean skyPathTraceSkipLogged;
    private boolean reflectionStatsDumped;
    /** One-shot diagnostic: camera basis written for the reflection raygen. */
    private boolean basisLogged;
    /** ResourceManager identity used to invalidate/requeue the block material table on reload. */
    private Object materialsResourceManager;
    /** One-shot verification: read the section material grid under the camera. */
    private boolean materialProbe;
    private boolean fovLogged;
    private long reflectionStatsFrames = -1;

    // ---- NRC GI sampling loop (rt_nrc=1, requires rt_shadows=1) -------------
    /** Reduced-res predicted radiance, RGBA16_FLOAT + UAV. Allocated only when on. */
    private Dx12GpuTexture nrcPred;
    private Dx12GpuTextureView nrcPredView;
    /** Full-res composite terms (rgb = lin radiance, a = attenuation). */
    private Dx12GpuTexture nrcGi;
    private Dx12GpuTextureView nrcGiView;
    private int nrcGridW;
    private int nrcGridH;
    private boolean nrcConfigured;
    private boolean nrcReady;
    private boolean nrcFailed;
    private boolean nrcFailLogged;
    private long nrcOk;
    private long nrcFail;
    private boolean nrcFirstOkLogged;
    private long nrcLastDiagNanos;
    /**
     * Diagnostics only: when the env var DX12_NRC_LIVE=1 is present, rt_nrc and
     * nrc_debug_view are re-read from the properties file once a second so an
     * A/B can be captured inside ONE launch (the config singleton is otherwise
     * load-time only).  Without the env var nothing is polled and the flag is
     * exactly the config value.
     */
    private int nrcLiveRtNrc = -1;
    /** 0 = undecided, 1 = polling enabled, -1 = permanently off (key absent). */
    private int nrcLiveEnabled;
    private int nrcLiveDebugView = -1;
    private long nrcLivePollNanos;
    /**
     * Signature of the live-tunable rt_nrc knob values last pushed to native.
     * When any of them changes in the properties file the whole config is
     * re-pushed; changing a learning-rate value also resets the cache natively
     * (nrcGiConfigure), so each tuning phase is an independent run.
     *
     * <p>Capacity-defining knobs (nrc_res_div / nrc_train_samples / nrc_holdout)
     * are deliberately NOT in this set: the provider bakes its dispatch budgets
     * in at ffxCreateContext time, so changing them live could not work.
     */
    private String nrcLiveSig;

    /** Cache of the NRC composite pipelines keyed by (denoised, linear, debug). */
    private final long[] nrcCompositePipeline = new long[16];
    private final int[] nrcCompositeFormat = new int[16];

    private Dx12GpuBuffer uniformBuffer;
    private GpuBufferSlice.MappedView uniformView;
    private ByteBuffer uniformMapped;
    /** Camera position written into the current uniform slot (radiance grid origin). */
    private float uniformCameraX;
    private float uniformCameraY;
    private float uniformCameraZ;
    /** Camera basis/sun captured alongside the uniform slot for the opt-in path-trace preview. */
    private float uniformCamRightX = 1.0f, uniformCamRightY, uniformCamRightZ;
    private float uniformCamUpX, uniformCamUpY = 1.0f, uniformCamUpZ;
    private float uniformCamFwdX, uniformCamFwdY, uniformCamFwdZ = 1.0f;
    private float uniformTanHalfX = 1.0f;
    private float uniformTanHalfY = 1.0f;
    private float uniformSunX = 0.0f, uniformSunY = 1.0f, uniformSunZ = 0.0f;
    /** Stage-A opt-in path-tracing prototype (never allocated/called while rt_path_trace=0). */
    private final Dx12PathTracePass pathTrace = new Dx12PathTracePass();
    private long pathTraceOk;
    private long pathTraceFail;
    /** Last block-atlas view handle logged as bound to the path tracer (0 = none logged). */
    private long pathTraceAtlasLoggedHandle = -1L;
    private boolean pathTraceAtlasWarnLogged;
    /** P-020c per-texel LabPBR atlas cache: atlas identity + view handle + resource manager. */
    private TextureAtlas pathTraceLabPbrAtlas;
    private long pathTraceLabPbrViewHandle = -1L;
    private Object pathTraceLabPbrResourceManager;
    private boolean pathTraceLabPbrBuilt;
    private boolean pathTraceLabPbrWarnLogged;
    private static final byte[] EMPTY_LABPBR_BYTES = new byte[0];

    private long frameIndex;
    private long lastNanos;
    private float deltaSeconds;
    private long dispatchOk;
    private long dispatchFail;
    private long compositeOk;
    private long lastFrameLogNanos;
    private boolean firstDispatchLogged;
    private boolean pipelineProbeDone;
    private boolean pipelineProbeFailed;
    /** 光影包已激活时本驱动让位（包自己那条链负责 RT）。 */
    private boolean packNoticeLogged;

    // ---- FSR Ray Regeneration（rt_denoise=1）--------------------------------
    /** 降噪输出：R16_FLOAT + UAV，只在开关打开时分配。 */
    private Dx12GpuTexture denoised;
    private Dx12GpuTextureView denoisedView;
    private long compositeDenoisedPipeline;
    private int compositeDenoisedFormat = -1;
    /** 86 个 float 的相机块（布局与 Dx12Native.dx12RtDenoiseDispatch 一致）。 */
    private final float[] cameraBlock = new float[86];
    private long cameraBlockFrame = Long.MIN_VALUE;
    private final Matrix4f curViewProj = new Matrix4f();
    private final Matrix4f prevViewProj = new Matrix4f();
    private boolean havePrevViewProj;
    private boolean denoiseConfigured;
    private long denoiseOk;
    private long denoiseFail;
    private boolean denoiseFirstOkLogged;
    private boolean denoiseFailLogged;

    // ---- P1 shared G-buffer --------------------------------------------------
    private boolean gbufferConfigured;
    /** One-shot latch for the glass mask coverage log. */
    private boolean glassMaskLogged;
    private long gbufferOk;
    private long gbufferFail;
    private boolean gbufferFirstOkLogged;
    private boolean gbufferFailLogged;
    /** One-shot latch for the MASK GBUFFER guide-readback line. */
    private boolean gbufferStatsPrinted;

    // ---- mask evidence + live sun-cone A/B (2026-12-09) ----------------------
    /**
     * Steady-state mask sampling plan (rev 2, 2026-12-09).
     *
     * <p>The first version fired ONE dump 45 composites after (re)arm. That is inside the
     * denoiser's temporal warm-up, and whenever the sample also followed a fresh denoiser
     * context (session start, or a toggle that recreated it) the "denoised" stage was still
     * ramping up from zero: measured mean 0.000 at 17:30:03 and 0.055 at 17:33:43 in the same
     * session, while the denoiser had already converged to ~1.0x its input in the earlier P0
     * runs. Those warm-up numbers are what made the direct-diffuse path look like a brightness
     * bug; the descriptor bug behind it is documented in docs/G-BUFFER-2026-12-09.md.
     *
     * <p>The sampler now waits {@link #MASK_STATS_FIRST} composites and then reports a
     * <b>series</b> of {@link #MASK_STATS_SAMPLES} snapshots {@link #MASK_STATS_STRIDE}
     * composites apart (120/180/240/300/360 by default), so a trend is visible instead of one
     * number, and a verdict is taken only at steady state. Every stage of every sample is
     * written to its own {@code rt-shadow-mask-<tag>-f<frame>.pgm}, so the samples (and the two
     * legs of a live A/B) no longer overwrite each other.
     */
    private static final int MASK_STATS_FIRST = 120;
    private static final int MASK_STATS_STRIDE = 60;
    private static final int MASK_STATS_SAMPLES = 5;
    /** -1 = unarmed; otherwise the number of composites seen since the arm. */
    private int maskStatsFrames = -1;
    private int maskStatsTaken;
    private boolean maskStatsCompleted;
    /** Last value of the rt_mask_arm bench trigger (transition into 1 arms a series). */
    private int maskArmLive = -1;
    private final StringBuilder maskSeriesRaw = new StringBuilder();
    private final StringBuilder maskSeriesHand = new StringBuilder();
    private final StringBuilder maskSeriesDen = new StringBuilder();
    /**
     * Live {@code rt_sun_angle} polling (diagnostics only): enabled by
     * {@code rt_sun_cone_live=1} in redstonerender.properties. Lets a single launch A/B the
     * sun cone (1.5 deg vs 0.267 deg) at the *same pose and sun angle*, which is the P0 proof.
     * -1 = off/undecided, 0 = never enabled, 1 = polling.
     */
    private int sunConeLive = 0;
    private long sunConeLivePollNanos;
    private float sunConeLiveAngle = -1.0f;
    private int sunConeLiveSamples = -1;

    // ---- RTGI radiance pass (rt_lighting=1) ---------------------------------
    /**
     * Shadowed linear radiance (u0) and its unshadowed reference (u1), both
     * RGBA16_FLOAT + UAV at render resolution. Allocated only while rt_lighting=1;
     * the shaded mask path never allocates them. Their ratio is what the FSR Ray
     * Regeneration radiance mode denoises and the linear composite applies.
     */
    private Dx12GpuTexture radiance;
    private Dx12GpuTextureView radianceView;
    private Dx12GpuTexture radianceRef;
    private Dx12GpuTextureView radianceRefView;
    private long radianceOk;
    private long radianceFail;
    private boolean radianceFirstOkLogged;
    private boolean radianceFailLogged;
    /** Last rt_lighting value pushed to the native latch (-1 = never). */
    private int pushedLightingMode = -1;
    /** True when the last successful RR dispatch filtered the RTGI radiance pair. */
    private boolean lastDenoiseRadiance;
    /** One-shot 5-band radiance readback (diagnostics; blocking). */
    private int radianceStatsFrames = -1;
    private boolean radianceStatsCompleted;

    // ---- 手写降噪器（rt_hand_denoise=1）--------------------------------------
    /**
     * 手写滤波输出：R16_FLOAT + UAV，只在开关打开时分配。它同时是 AMD FSR Ray
     * Regeneration 的信号输入（先手写、后 ML，正是 FSR 链路规定的顺序），
     * {@code rt_denoise=0} 时则直接进合成，用来单独比较"只有手写滤波"与原始掩码。
     */
    private Dx12GpuTexture handDenoised;
    private Dx12GpuTextureView handDenoisedView;
    private boolean handConfigured;
    private boolean handDeferredLogged;
    private long handOk;
    private long handFail;
    private boolean handFirstOkLogged;
    private boolean handFailLogged;

    private Dx12RtShadowDriver() {
    }

    public static Dx12RtShadowDriver getInstance() {
        return INSTANCE;
    }

    /**
     * 每帧 {@code GameRenderer.render} 头部调用一次：只创建 RTPSO，不录任何命令。
     *
     * <p>主菜单没有区块几何 → 不会有 dispatch，但"光追管线能不能在这台机器上建起来"
     * 是可以立刻证明的（DXR 1.1 + 内嵌 DXIL）。旗标关闭时这里只是一次字段读取。
     */
    public void preparePipeline() {
        if (!Dx12Config.getInstance().isRtShadowActive()) {
            return;
        }
        sendSunConeConfig();
        if (this.pipelineProbeDone || this.pipelineProbeFailed) {
            return;
        }
        if (!Dx12Native.isLoaded() || !Dx12Device.isInitialized()) {
            return;
        }
        // 光影包自己会建 RTPSO（如果它声明了 raytrace pass），这里不跟它抢。
        if (ShaderPackManager.getInstance().activeIfEnabled() != null) {
            return;
        }
        this.pipelineProbeDone = true;
        try {
            boolean ok = Dx12Native.dx12RtEnsurePipeline();
            if (ok) {
                System.err.println(TAG + " RTPSO ready (built-in shadow mode, no shader pack)");
            } else {
                this.pipelineProbeFailed = true;
                System.err.println(TAG + " RTPSO creation failed — rt_shadows falls back to "
                    + "plain rendering (details in dll-diag.log)");
            }
            System.err.flush();
        } catch (Throwable t) {
            this.pipelineProbeFailed = true;
            System.err.println(TAG + " RTPSO probe failed (ignored): " + t);
            System.err.flush();
        }
    }

    /**
     * 每帧世界渲染完成后调用（{@code LevelRenderer.render} 返回、深度尚未被清零）。
     * 旗标为 0 时立即返回，且不改变任何状态。
     */
    public void renderFrame() {
        // RTX-Remix port phase 1 scaffold: no-op unless rtx_lights=1 (shipped default 0).
        RtxLightCollector.tick();
        // FG presented-frame diagnostic: no-op unless DX12_FG_DUMP_DIR is set.
        RtxPresentDump.tick();
        Dx12Config config = Dx12Config.getInstance();
        if (!config.isRtShadowActive()) {
            disableScene();
            return;
        }
        // 光影包激活时让位：包自己的 pass 链拥有场景与颜色，本驱动不参与，
        // 也不去改 Dx12RtScene.enabled（否则会把包的 raytrace pass 关掉）。
        if (ShaderPackManager.getInstance().activeIfEnabled() != null) {
            if (this.ownsScene) {
                // 只放弃所有权，不碰 enabled：由光影包的 updateRaytracing 决定。
                this.ownsScene = false;
            }
            if (!this.packNoticeLogged) {
                this.packNoticeLogged = true;
                System.err.println(TAG + " shader pack active — built-in RT shadows stand down");
                System.err.flush();
            }
            return;
        }
        this.packNoticeLogged = false;
        if (!Dx12Native.isLoaded() || !Dx12Device.isInitialized()) {
            return;
        }
        Minecraft minecraft = Minecraft.getInstance();
        if (minecraft == null || minecraft.gameRenderer == null) {
            return;
        }
        RenderTarget target = minecraft.gameRenderer.mainRenderTarget();
        if (target == null) {
            return;
        }
        if (!(target.getColorTexture() instanceof Dx12GpuTexture color)
            || !(target.getDepthTexture() instanceof Dx12GpuTexture depth)) {
            return;
        }
        Dx12CommandEncoderBackend encoder = Dx12Device.sharedEncoder();
        if (encoder == null) {
            return;
        }
        int colorWidth = color.getWidth(0);
        int colorHeight = color.getHeight(0);
        if (colorWidth <= 0 || colorHeight <= 0) {
            return;
        }

        enableScene(minecraft);
        sendSunConeConfig();
        pollSunConeLive();

        long now = System.nanoTime();
        if (this.lastNanos != 0L) {
            this.deltaSeconds = (now - this.lastNanos) / 1_000_000_000.0f;
        }
        this.lastNanos = now;
        this.frameIndex++;

        try {
            execute(encoder.nativeHandle(), minecraft, color, depth, colorWidth, colorHeight);
        } catch (Throwable t) {
            // 光追阴影失败绝不能打断客户端：本帧的合成尚未录制，画面就是普通渲染。
            noteFailure("frame failed: " + t);
        } finally {
            logPeriodic(colorWidth, colorHeight);
        }
    }

    /** 每 5 秒一条状态行（无论 dispatch 成功与否），用于确认"跑了/为什么没跑"。 */
    private void logPeriodic(int colorWidth, int colorHeight) {
        long now = System.nanoTime();
        if (now - this.lastFrameLogNanos < 5_000_000_000L) {
            return;
        }
        this.lastFrameLogNanos = now;
        System.err.println(TAG + " status: dispatches=" + this.dispatchOk
            + " failed=" + this.dispatchFail + " composites=" + this.compositeOk
            + " size=" + colorWidth + "x" + colorHeight
            + " guides=" + this.gbufferOk + "/" + (this.gbufferOk + this.gbufferFail)            + " denoise=" + this.denoiseOk + "/" + (this.denoiseOk + this.denoiseFail)
            + " hand=" + this.handOk + "/" + (this.handOk + this.handFail)
            + " radiance=" + this.radianceOk + "/" + (this.radianceOk + this.radianceFail)
            + " reflections=" + this.reflectionOk + "/"
            + (this.reflectionOk + this.reflectionFail)
            + " lighting=" + this.pushedLightingMode
            + " stats=" + Dx12Native.dx12RtStats()
            + " | " + Dx12RtScene.debugSummary());
        System.err.flush();
    }

    /**
     * Detect a ResourceManager identity change on the render thread, invalidate the material
     * caches and upload state together, then let the library schedule its daemon upload when a
     * consuming feature is enabled. The library owns the one-shot, cooldown and single-flight
     * state; this driver keeps no upload latch of its own.
     */
    private void syncMaterialTable(Minecraft minecraft, boolean wanted) {
        final Object resourceManager = minecraft == null ? null : minecraft.getResourceManager();
        if (BlockMaterialLibrary.resourceManagerChanged(this.materialsResourceManager,
                resourceManager)) {
            this.materialsResourceManager = resourceManager;
            BlockMaterialLibrary.invalidate();
        }
        if (wanted && resourceManager != null) {
            BlockMaterialLibrary.requestPush();
        }
    }

    private void execute(long ctx, Minecraft minecraft, Dx12GpuTexture color,
                         Dx12GpuTexture depth, int colorWidth, int colorHeight) {
        // rt_lighting is live-tunable (bench A/B rows and the properties poller);
        // push it before any dispatch so the native latch matches this frame.
        pushLightingMode();
        // rtx_reflections gates the water scene upload (TRANSLUCENT sections). Off = the section
        // hook skips translucent geometry exactly like before this feature existed.
        final boolean pathTraceOn = Dx12Config.getInstance().getRtPathTrace() == 1;
        // The path tracer needs the existing water TLAS (primary water + reflected rays), so
        // upload layer-2 sections when either rtx_reflections or rt_path_trace is enabled.
        Dx12RtScene.setWaterSceneEnabled(
            Dx12Config.getInstance().getRtxReflections() == 1 || pathTraceOn);
        // LabPBR phase 1b foundation: detect a resource reload and let the library schedule
        // its single-flight background upload (one-shot on success, cooldown on failure).
        syncMaterialTable(minecraft, BlockMaterialLibrary.materialsWanted(
            Dx12Config.getInstance().getRtxLights(),
            Dx12Config.getInstance().getRtLighting(),
            Dx12Config.getInstance().getRtPathTrace()));
        // 1) 本帧的 BLAS/TLAS（BuildRaytracingAccelerationStructure 不能录在 render pass 内）。
        if (!Dx12Native.dx12RtBuildScene(ctx)) {
            this.dispatchFail++;
            return;
        }
        // 2) 输出纹理 / 深度视图 / 颜色副本：尺寸或句柄变化时重建。
        ensureTargets(color, depth, colorWidth, colorHeight);
        // 3) 填 uniform（与光影包同一个布局）→ DispatchRays
        int slot = uniformSlot();
        writeUniforms(minecraft, colorWidth, colorHeight, slot);
        // LabPBR 1b verification: once the section grids exist, read the material under the camera.
        if (!this.materialProbe) {
            try {
                int sections = Dx12Native.dx12RtMaterialSections();
                if (sections > 0) {
                    this.materialProbe = true;
                    int px = (int) Math.floor(this.uniformCameraX);
                    int py = (int) Math.floor(this.uniformCameraY) - 1;
                    int pz = (int) Math.floor(this.uniformCameraZ);
                    // Walk down to the first non-air cell so the probe exercises the
                    // grid -> table -> albedo chain on a real material, not just air.
                    int foundY = Integer.MIN_VALUE;
                    int blockId = 0;
                    java.util.List<Float> albedo = null;
                    for (int dy = 0; dy < 12; ++dy) {
                        int yy = py - dy;
                        int id = Dx12Native.dx12RtMaterialAt(px, yy, pz);
                        if (id != 0) {
                            foundY = yy;
                            blockId = id;
                            float[] a = Dx12Native.dx12RtxMaterialAlbedoAt(px, yy, pz);
                            if (a != null) {
                                albedo = java.util.Arrays.asList(a[0], a[1], a[2], a[3]);
                            }
                            break;
                        }
                    }
                    System.err.println(TAG + " rt-materials probe: sections=" + sections
                        + " at(" + px + "," + foundY + "," + pz + ") id=" + blockId
                        + " albedo=" + albedo);
                    System.err.flush();
                }
            } catch (Throwable ignored) {
                this.materialProbe = true;
            }
        }
        // The legacy sun-cone visibility mask is the light source of the hybrid path only.
        // When the opt-in DXR path tracer owns lighting it is not dispatched at all: its
        // guides use depth/motion/colour plus the path-trace material data, and the path
        // tracer does its own next-event sun sampling. This removes the old cone pass
        // entirely from the path-traced frame instead of keeping it as a guide dependency.
        if (!pathTraceOn) {
            if (!recordLegacySunMask(ctx, slot, colorWidth, colorHeight)) {
                return;
            }
        }
        // 4) 合成：颜色读不出来（同一资源不能既当 RT 又当 SRV），先整幅拷一份。
        Dx12Native.dx12CopyTextureToTexture(ctx, color.handle(), this.colorCopy.handle(),
            0, 0, 0, 0, 0, 0, colorWidth, colorHeight);

        // 4a00) rtx_reflections: one reflection ray per water pixel against the
        //       live TLAS, shaded from the world-colour copy at the hit's screen
        //       position. Probe phase: dispatch + one-shot band readback only;
        //       the composite blend lands next. Off = zero work.
        // The legacy reflection probe expects the hybrid RGBA16F scene-colour copy and is not
        // composited on the path-trace-owned frame. Running it there made dx12RtDispatchReflections
        // reject every frame ("scene colour input is not RGBA16F"), spamming diag and burning a
        // JNI call per frame while adding nothing. Path tracing owns indirect specular / water
        // reflections through the four RR signals, so skip the redundant probe explicitly.
        final boolean reflectionsOn = Dx12Config.getInstance().getRtxReflections() == 1 && !pathTraceOn;
        if (Dx12Config.getInstance().getRtxReflections() == 1 && pathTraceOn
                && !this.reflectionPathTraceSkipLogged) {
            this.reflectionPathTraceSkipLogged = true;
            System.err.println(TAG + " rtx_reflections probe ignored while rt_path_trace=1: "
                + "path tracing owns indirect specular reflections");
            System.err.flush();
        }
        if (reflectionsOn) {
            try {
                tryReflections(ctx, colorWidth, colorHeight, slot);
            } catch (Throwable t) {
                this.reflectionFail++;
                if (!this.reflectionFailLogged) {
                    this.reflectionFailLogged = true;
                    System.err.println(TAG + " rtx_reflections pass failed: " + t);
                    System.err.flush();
                }
            }
        }

        // 4a0) rtx_sky: replace vanilla's sky with the physical atmosphere in a
        //      second colour copy. Every composite below then reads THIS copy, so
        //      the mask/radiance/NRC math is untouched and rtx_sky=0 does no extra
        //      work at all.
        Dx12GpuTexture sceneTex = this.colorCopy;
        Dx12GpuTextureView sceneView = this.colorCopyView;
        // The display-referred sky replacement is a hybrid-path feature: its cloud-preservation
        // matte is heuristic and its output is not the path tracer's linear sky radiance. Feeding
        // it into the path-trace carrier produced visible sky-region seams when looking upward.
        // Path tracing owns sky radiance (P-022); keep the faithful vanilla carrier for it.
        final boolean skyOn = Dx12Config.getInstance().getRtxSky() == 1 && !pathTraceOn;
        if (Dx12Config.getInstance().getRtxSky() == 1 && pathTraceOn
                && !this.skyPathTraceSkipLogged) {
            this.skyPathTraceSkipLogged = true;
            System.err.println(TAG + " rtx_sky replacement ignored while rt_path_trace=1: "
                + "hybrid-only display sky pass; path tracer keeps the vanilla carrier");
            System.err.flush();
        }
        if (skyOn) {
            try {
                if (trySkyReplace(ctx, color, colorWidth, colorHeight)) {
                    sceneTex = this.skyCopy;
                    sceneView = this.skyCopyView;
                }
            } catch (Throwable t) {
                this.skyFail++;
                if (!this.skyFailLogged) {
                    this.skyFailLogged = true;
                    System.err.println(TAG + " rtx_sky pass failed (vanilla sky kept): " + t);
                    System.err.flush();
                }
            }
        }

        // 4a) P1: the shared G-buffer. Built ONCE per frame, right after the
        //     colour copy, and consumed by both denoisers below. Every guide
        //     they read (normal / albedo / roughness / material) comes from this
        //     one set of textures instead of three separate reconstructions.
        //     rt_shadows=1 already gated; it is built only when the denoiser
        //     that needs it is active (rt_denoise=1), never for the shipped
        //     rt_denoise=0 profile.
        boolean gbufRan = false;
        if (guidesNeeded()) {
            gbufRan = tryGbuffer(ctx, minecraft, colorWidth, colorHeight, pathTraceOn);
        } else if (this.gbufferConfigured) {
            // The consumer went away (e.g. a scenario/row with rt_denoise=0 after
            // one with rt_denoise=1). Tell native to stop: without this the pass
            // stays "enabled" and the hand denoiser keeps reading the last
            // direct-diffuse frame's guides, i.e. the shipped profile would not be
            // byte-identical to the pre-G-buffer path.
            this.gbufferConfigured = false;
            this.gbufferStatsPrinted = false;
            try {
                Dx12Native.dx12RtGbufferConfigure(false);
            } catch (Throwable t) {
                noteFailure("shared G-buffer disable failed: " + t);
            }
        }

        // Path-trace-owned frame (rt_path_trace=1). The DXR path tracer is the complete
        // lighting route here: it emits the four signals AMD Ray Regeneration consumes,
        // and its own preview composite writes the final world colour. Do not also run the
        // legacy cone mask's hand denoiser, single-signal RR or hybrid composite - those
        // outputs were overwritten by the preview and only added GPU cost. Radiance Caching
        // is NOT skipped here: after a successful path dispatch, tryNrc is fed this frame's
        // path-traced indirect-diffuse signal and its bounded correction is composited
        // additively over the preview (F-013-A). The mask dispatch above stays because the
        // shared G-buffer still builds RR's guides from the depth/visibility pair. If the
        // path trace cannot dispatch, fall through to the unchanged hybrid chain as the
        // fail-open fallback.
        if (pathTraceOn) {
            if (tryPathTrace(ctx, color, colorWidth, colorHeight, slot, minecraft,
                    sceneTex, sceneView)) {
                // F-013-A path-trace -> Radiance Caching bridge. Only after the path trace
                // actually dispatched: NRC trains on this frame's path-traced indirect-diffuse
                // signal (native hand-off from dx12RtDispatchPathTrace to dx12NrcFrame) and the
                // bounded correction (prediction - path signal) is composited additively over
                // the path preview, so nothing is double counted. Any failure keeps the path
                // preview unchanged; the hybrid NRC route is untouched.
                if (nrcActive() && NRC_PATH_BRIDGE) {
                    pollNrcLive();
                    boolean nrcRan = tryNrc(ctx, minecraft, colorWidth, colorHeight);
                    if (nrcRan) {
                        if (applyNrcPathCorrection(ctx, color, colorWidth, colorHeight, slot)) {
                            this.pathNrcOk++;
                            if (!this.nrcPathBridgeFirstOkLogged) {
                                this.nrcPathBridgeFirstOkLogged = true;
                                System.err.println(TAG + " NRC path-trace bridge active: inference/"
                                    + "training ran on the path-traced frame and its bounded"
                                    + " correction was composited additively over the path preview"
                                    + " | " + Dx12Native.dx12NrcStatus());
                                System.err.flush();
                            }
                        } else {
                            this.pathNrcFail++;
                            if (!this.nrcPathCorrectionFailLogged) {
                                this.nrcPathCorrectionFailLogged = true;
                                System.err.println(TAG + " NRC path-trace bridge: correction"
                                    + " composite failed; path preview kept without NRC");
                                System.err.flush();
                            }
                        }
                    }
                } else if (Dx12Config.getInstance().getRtNrc() == 1
                        && !this.nrcPathTraceNoticeLogged) {
                    this.nrcPathTraceNoticeLogged = true;
                    System.err.println(TAG + " rt_nrc effective=off on path-traced frames:"
                        + " NRC inactive or disabled by DX12_NRC_PATH_BRIDGE=0"
                        + " (hybrid NRC is unaffected)");
                    System.err.flush();
                }
                bypassMaskStatsForPathTrace();
                maybeDumpGbufferStats();
                benchTick(minecraft);
                logFrameState(colorWidth, colorHeight);
                return;
            }
            // Fail-open: the path trace could not record/complete. Restore the legacy mask
            // and rebuild the G-buffer with real visibility before entering the hybrid chain.
            if (!recordLegacySunMask(ctx, slot, colorWidth, colorHeight)) {
                return;
            }
            if (guidesNeeded()) {
                gbufRan = tryGbuffer(ctx, minecraft, colorWidth, colorHeight, false);
            }
        }

        // 4a2) RTGI radiance pass (rt_lighting=1). Independent of the denoisers:
        //      it writes this frame's shadowed radiance and its unshadowed
        //      reference, which the radiance-mode denoise/composite consumes.
        //      A failure only disables radiance mode for the frame; the legacy
        //      mask dispatch above already produced the composite input.
        boolean radianceRan = false;
        if (this.pushedLightingMode == 1) {
            radianceRan = tryRadiancePass(ctx, colorWidth, colorHeight);
        }

        // 4b) 可选：先跑手写降噪器（rt_hand_denoise=1），再跑 AMD FSR Ray
        //     Regeneration（rt_denoise=1）。两者都是 compute，必须在 render pass
        //     之前录制。任何一步失败都返回 false，下面自动回退到原始掩码的合成
        //     路径 —— 只是没有半影，不报错、不崩溃。
        final boolean handActive = Dx12Config.getInstance().isRtHandDenoiseActive();
        final boolean rrActive = Dx12Config.getInstance().isRtDenoiseActive();
        // When the shared G-buffer is ready, Ray Regeneration consumes the RAW stochastic mask
        // (its radiance prepare owns the filtering contract); the hand-denoised texture is not
        // read by anything in that frame. Running the two full-resolution hand passes first was
        // therefore pure overhead on the shipped default path. Defer it until it can actually
        // be consumed: the guideless legacy chain or a Ray Regeneration failure fallback.
        final boolean rrUsesGbuffer = rrActive && gbufRan;
        boolean handRan = false;
        if (handActive && !rrUsesGbuffer) {
            handRan = tryHandDenoise(ctx, minecraft, colorWidth, colorHeight);
        } else if (handActive && gbufRan && !this.handDeferredLogged) {
            this.handDeferredLogged = true;
            System.err.println(TAG + " hand denoise deferred: shared G-buffer + Ray Regeneration"
                + " own the filter chain (two redundant full-resolution passes skipped)");
            System.err.flush();
        }
        boolean rrRan = false;
        if (rrActive) {
            // P2: with the G-buffer up the ML stage is fed a direct-diffuse
            // RADIANCE signal built from the shared guides, so it no longer
            // wants the pre-smoothed mask: the hand stage's output would destroy
            // exactly the 1-spp noise the radiance contract resolves into a
            // penumbra. The chain stays hand -> RR on the legacy path only.
            Dx12GpuTexture rrSource;
            if (gbufRan) {
                rrSource = this.visibility;
            } else {
                rrSource = handRan ? this.handDenoised : this.visibility;
            }
            rrRan = tryDenoise(ctx, minecraft, colorWidth, colorHeight, rrSource);
            if (!rrRan && handActive && !handRan) {
                // Deferred fallback: only pay for the hand chain when RR failed and the next
                // lower rung (the hand-denoised composite) will actually use it.
                handRan = tryHandDenoise(ctx, minecraft, colorWidth, colorHeight);
            }
        }

        // 4c) NRC GI sampling loop (rt_nrc=1). It consumes the depth buffer (which
        //     rtDispatch just left in NON_PIXEL_SHADER_RESOURCE) and the same TLAS,
        //     and writes the reduced-res predicted radiance that the composite
        //     below samples. Any failure latches NRC off for the session; the rest
        //     of the frame is unaffected.
        boolean nrcRan = false;
        Dx12Config nrcConfig = Dx12Config.getInstance();
        pollNrcLive();
        if (nrcActive()) {
            nrcRan = tryNrc(ctx, minecraft, colorWidth, colorHeight);
        }

        long pipeline;
        Dx12GpuTexture shadowTex;
        Dx12GpuTextureView shadowView;
        int shadowFormat;
        final boolean useDenoised = rrRan || handRan;
        // Linear-light composite only when the denoised signal really came from
        // the RTGI radiance pair; any fallback (guideless, failed dispatch) keeps
        // the legacy display-space path unchanged.
        final boolean linearRadiance = rrRan && this.lastDenoiseRadiance;
        boolean useReflectionsComposite = false;
        final boolean nrcReflections = nrcRan
            && Dx12Config.getInstance().getRtxReflections() == 1
            && this.reflectionTex != null;
        if (nrcRan) {
            // One shader for every rt_nrc debug view: Stage D2 decides what goes
            // into GiTex.rgb and whether GiTex.a attenuates (0) or not.
            pipeline = nrcCompositePipeline(useDenoised, color.getFormat().ordinal(),
                linearRadiance, nrcReflections);
        } else if (useDenoised) {
            // 两条降噪路径的输出都是 R16_FLOAT（ML 优先），共用同一条合成管线。
            final boolean wantReflections = Dx12Config.getInstance().getRtxReflections() == 1
                && this.reflectionTex != null;
            if (linearRadiance) {
                pipeline = wantReflections
                    ? compositeRadianceReflectionsPipeline(color.getFormat().ordinal())
                    : compositeRadiancePipeline(color.getFormat().ordinal());
            } else {
                pipeline = wantReflections
                    ? compositeReflectionsDenoisedPipeline(color.getFormat().ordinal())
                    : compositeDenoisedPipeline(color.getFormat().ordinal());
            }
            useReflectionsComposite = wantReflections;
        } else if (Dx12Config.getInstance().getRtxReflections() == 1
                && this.reflectionTex != null) {
            // Water reflections: same mask composite plus the reflection buffer blend.
            pipeline = compositeReflectionsPipeline(color.getFormat().ordinal());
            useReflectionsComposite = true;
        } else {
            pipeline = compositePipeline(color.getFormat().ordinal());
        }
        if (useDenoised) {
            shadowTex = rrRan ? this.denoised : this.handDenoised;
            shadowView = rrRan ? this.denoisedView : this.handDenoisedView;
            shadowFormat = GpuFormat.R16_FLOAT.ordinal();
        } else {
            shadowTex = this.visibility;
            shadowView = this.visibilityView;
            shadowFormat = GpuFormat.RGBA16_FLOAT.ordinal();
        }
        if (RtOptions.RT_COMPOSITE) {
            // `Load` is exact-texel with no clamp: every input must be the target size.
            // Off (the default) keeps the shipped command stream with no extra check.
            if (!compositeInputIsOneToOne(sceneTex, colorWidth, colorHeight)
                    || !compositeInputIsOneToOne(shadowTex, colorWidth, colorHeight)
                    || ((useReflectionsComposite || nrcReflections)
                        && !compositeInputIsOneToOne(this.reflectionTex, colorWidth, colorHeight))) {
                noteFailure("composite input size mismatch: Load requires 1:1 textures ("
                    + compositeInputSize(sceneTex) + " scene, "
                    + compositeInputSize(shadowTex) + " shadow vs "
                    + colorWidth + "x" + colorHeight + " target)");
                return;
            }
        }
        if (pipeline == 0L) {
            noteFailure("composite pipeline creation failed");
            return;
        }
        Dx12Native.dx12BeginRenderPass(ctx, new long[]{color.handle()}, new int[]{0},
            new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, colorWidth, colorHeight);
        try {
            Dx12Native.dx12SetPipeline(ctx, pipeline, false);
            if (nrcRan && nrcReflections) {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(sceneTex,
                        sceneView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(shadowTex, shadowView,
                        shadowFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.nrcGi,
                        this.nrcGiView, GpuFormat.RGBA16_FLOAT.ordinal(), 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.reflectionTex,
                        this.reflectionView, GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
            } else if (nrcRan) {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(sceneTex,
                        sceneView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(shadowTex, shadowView,
                        shadowFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.nrcGi,
                        this.nrcGiView, GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
            } else if (useReflectionsComposite) {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(sceneTex,
                        sceneView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(shadowTex, shadowView,
                        shadowFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.reflectionTex,
                        this.reflectionView, GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
            } else {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(sceneTex,
                        sceneView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(shadowTex, shadowView,
                        shadowFormat, 3)),
                    this.uniformBuffer.handle(), slot);
            }
            Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
        } finally {
            Dx12Native.dx12EndRenderPass(ctx);
        }
        this.compositeOk++;
        maybeDumpMaskStats();
        if (radianceRan) {
            maybeDumpRadianceStats();
        }
        maybeDumpGbufferStats();
        benchTick(minecraft);
        logFrameState(colorWidth, colorHeight);
    }

    /** Emit the periodic in-world shadow/RT status line (unchanged five-second cadence). */
    private void logFrameState(int colorWidth, int colorHeight) {
        long now = System.nanoTime();
        if (now - this.lastFrameLogNanos >= 5_000_000_000L) {
            this.lastFrameLogNanos = now;
            System.err.println(TAG + " ok dispatches=" + this.dispatchOk
                + " composites=" + this.compositeOk + " size=" + colorWidth + "x" + colorHeight
                + " strength=" + Dx12Config.getInstance().getRtShadowStrength() + "%"
                + " denoise=" + this.denoiseOk + "/" + (this.denoiseOk + this.denoiseFail)
                + " radiance=" + this.radianceOk + "/" + (this.radianceOk + this.radianceFail)
                + " reflections=" + this.reflectionOk + "/"
                + (this.reflectionOk + this.reflectionFail)
                + " pathTrace=" + this.pathTraceOk + "/"
                + (this.pathTraceOk + this.pathTraceFail)
                + " nrcPath=" + this.pathNrcOk + "/"
                + (this.pathNrcOk + this.pathNrcFail)
                + " lighting=" + this.pushedLightingMode
                + " stats="
                + Dx12Native.dx12RtStats() + " | " + Dx12RtScene.debugSummary());
            System.err.flush();
        }
    }

    /** Record the legacy sun-cone visibility mask (hybrid path or path-trace fail-open). */
    private boolean recordLegacySunMask(long ctx, int slot, int colorWidth, int colorHeight) {
        if (!Dx12Native.dx12RtDispatch(ctx, this.depthView.handle(), this.visibility.handle(),
                this.uniformBuffer.handle(), slot, colorWidth, colorHeight)) {
            this.dispatchFail++;
            return false;
        }
        this.dispatchOk++;
        if (!this.firstDispatchLogged) {
            this.firstDispatchLogged = true;
            System.err.println(TAG + " first dispatch ok: " + colorWidth + "x" + colorHeight
                + " depthView=0x" + Long.toHexString(this.depthView.handle())
                + " visibility=0x" + Long.toHexString(this.visibility.handle())
                + " strength=" + Dx12Config.getInstance().getRtShadowStrength() + "%");
            System.err.flush();
        }
        return true;
    }

    /**
     * The path-trace-owned frame has no legacy visibility mask, so the mask readback series
     * cannot run. Mark it bypassed so the in-process benchmark's series latch completes and
     * moves on to its steady-state fps window after the normal warm-up.
     */
    private void bypassMaskStatsForPathTrace() {
        this.maskStatsFrames = -1;
        this.maskStatsCompleted = true;
    }

    /** {@code Dx12ShaderPackRenderer} 用它判断世界几何捕获是否被内置阴影模式接管。 */
    boolean isSceneOwner() {
        return this.ownsScene;
    }

    /**
     * Records the water mask the frontend binds for {@code terrain_translucent}
     * so the G-buffer can mark water as material class 2 / roughness 0.05.
     *
     * <p>Called from {@code Dx12RenderPassBackend.pushDescriptors} at the one
     * place that already special-cases {@code WaterMaskSampler}, so it costs a
     * field write on a cold path and nothing per frame.
     */
    static void noteWaterMask(Dx12GpuTexture texture) {
        if (texture == null) {
            return;
        }
        synchronized (WATER_MASK_LOCK) {
            if (WATER_MASK_TEX == texture) {
                return;
            }
            WATER_MASK_TEX = texture;
        }
    }

    /**
     * The water mask handle to hand the G-buffer, or 0 when there is none that
     * is safe to read this frame.
     *
     * <p>The mask lives in the level target bundle, so it is closed when the
     * level unloads or the render target is recreated. The native side keeps a
     * raw handle, so it may only ever see a handle we have proved is still open
     * and is the format the G-buffer pass expects.
     */
    private static long safeWaterMaskHandle() {
        Dx12GpuTexture tex;
        synchronized (WATER_MASK_LOCK) {
            tex = WATER_MASK_TEX;
        }
        if (tex == null || tex.isClosed()) {
            return 0L;
        }
        return tex.getFormat() == GpuFormat.R32_FLOAT ? tex.handle() : 0L;
    }

    private static final Object WATER_MASK_LOCK = new Object();
    private static volatile Dx12GpuTexture WATER_MASK_TEX;

    /**
     * SRV views of water masks we have bound (keyed by texture identity). The
     * mask texture is recreated only when the level target is, so this map stays
     * tiny; views are never closed because an in-flight frame may still have the
     * descriptor recorded (same lifetime rule as the textures themselves).
     */
    private static final java.util.IdentityHashMap<Dx12GpuTexture, Dx12GpuTextureView>
        WATER_MASK_VIEWS = new java.util.IdentityHashMap<>();

    /** The current water mask view + texture, or nulls when unavailable. */
    private static Dx12GpuTextureView waterMaskView(Dx12GpuTexture[] outTex) {
        synchronized (WATER_MASK_LOCK) {
            Dx12GpuTexture tex = WATER_MASK_TEX;
            if (tex == null || tex.isClosed() || tex.getFormat() != GpuFormat.R32_FLOAT) {
                return null;
            }
            Dx12GpuTextureView view = WATER_MASK_VIEWS.get(tex);
            if (view == null) {
                view = new Dx12GpuTextureView(tex, 0, 1);
                WATER_MASK_VIEWS.put(tex, view);
            }
            if (outTex != null && outTex.length > 0) {
                outTex[0] = tex;
            }
            return view;
        }
    }

    // ------------------------------------------------------------------
    // FSR Ray Regeneration（AMD FSR SDK 2.4 denoiser，FSR 1.2.1）
    //
    // 引导输入的真实性（详见 native/src/fsr_ray_regeneration.cpp）：
    //   深度 / 运动矢量  真实 —— 与 FSR 4 用的是同一份逐帧捕获（native 捕获路径
    //                    的 MV compute 输出），没有第二条路径。
    //   线性深度 / 法线  由上面的真实深度在 compute shader 里推导（八面体编码 +
    //                    合成常数粗糙度与材质 0）。
    //   albedo          合成常数（本渲染器没有 G-buffer；仅 dominant-light 需要）。
    //   可见性           RT 掩码本身，按逐像素逐帧旋转的圆盘抖动采样，把确定性
    //                    硬边变成随机可见性 —— AMD 的降噪器是保边的，对确定性硬
    //                    边会原样透传（已实测），只有随机输入它才会真正积分出半影。
    // ------------------------------------------------------------------

    /**
     * 录制一帧降噪。返回 true 表示 {@link #denoised} 里有可用的降噪结果，
     * 调用方应使用降噪合成；false 表示回退到原始掩码。
     *
     * <p>绝不抛异常：所有失败都计数、记录一次，然后返回 false。
     */
    private boolean tryDenoise(long ctx, Minecraft minecraft, int width, int height,
                               Dx12GpuTexture source) {
        try {
            if (!ensureDenoiseTargets(width, height)) {
                return false;
            }
            Dx12Config config = Dx12Config.getInstance();
            if (!this.denoiseConfigured) {
                this.denoiseConfigured = true;
                // Signal 2 = FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY, the
                // legacy visibility contract, used only as the documented
                // fallback when the shared G-buffer is not ready. When the guides
                // exist (they are built automatically for this path) the native
                // side creates the context with FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
                // instead (see fsr_ray_regeneration.cpp). Penumbra dither stays
                // available for the legacy path only; the direct-diffuse signal
                // carries real cone noise, so dithering it would double-count.
                Dx12Native.dx12RtDenoiseConfigure(true, 2,
                    config.getRtDenoisePenumbra());
                System.err.println(TAG + " denoise enabled: FSR Ray Regeneration 1.2.1,"
                    + " signal=direct-diffuse (automatic shared G-buffer guides; legacy"
                    + " dominant-light-visibility only if the guides are unavailable)"
                    + ", penumbra=" + (config.getRtDenoisePenumbra() / 10.0f) + "px | "
                    + Dx12Native.dx12RtDenoiseStatus());
                System.err.flush();
            }
            buildCameraBlock(minecraft);
            // Radiance mode (rt_lighting=1 + rt_denoise=1): the denoiser's signal
            // is the RTGI radiance pass's linear radiance/reference pair instead of
            // the sun mask. The mask is still dispatched (the guide path and the
            // fallback need it), but it is no longer what the denoiser filters.
            final boolean radianceMode = this.pushedLightingMode == 1
                && this.radiance != null && this.radianceRef != null;
            boolean ok = radianceMode
                ? Dx12Native.dx12RtDenoiseRadianceDispatch(ctx, this.visibility.handle(),
                    this.radiance.handle(), this.radianceRef.handle(),
                    this.denoised.handle(), this.cameraBlock, width, height)
                : Dx12Native.dx12RtDenoiseDispatch(ctx, source.handle(),
                    this.denoised.handle(), this.cameraBlock, width, height);
            this.lastDenoiseRadiance = ok && radianceMode;
            if (!ok) {
                this.denoiseFail++;
                if (!this.denoiseFailLogged) {
                    this.denoiseFailLogged = true;
                    System.err.println(TAG + " denoise unavailable — falling back to the"
                        + " raw mask composite (details in dll-diag.log)");
                    System.err.flush();
                }
                return false;
            }
            this.denoiseOk++;
            if (!this.denoiseFirstOkLogged) {
                this.denoiseFirstOkLogged = true;
                // Say what the ML denoiser was actually fed: with the hand stage on
                // this is the R16_FLOAT hand-denoised signal, otherwise the raw
                // RGBA16_FLOAT RT mask (today's path).
                System.err.println(TAG + " first denoised dispatch ok: " + width + "x"
                    + height + " in="
                    + (this.lastDenoiseRadiance ? "RGBA16_FLOAT(RTGI radiance)+reference"
                        : source == this.handDenoised ? "R16_FLOAT(hand-denoised)"
                        : "RGBA16_FLOAT(raw mask)")
                    + " out=R16_FLOAT(visibility)");
                System.err.flush();
            }
            return true;
        } catch (Throwable t) {
            this.denoiseFail++;
            if (!this.denoiseFailLogged) {
                this.denoiseFailLogged = true;
                System.err.println(TAG + " denoise threw (ignored, raw composite): " + t);
                System.err.flush();
            }
            return false;
        }
    }

    /** 降噪输出纹理：R16_FLOAT + UAV，只在功能打开时分配。 */
    private boolean ensureDenoiseTargets(int width, int height) {
        if (this.denoised != null && this.width == width && this.height == height) {
            return true;
        }
        if (this.denoisedView != null) {
            this.denoisedView.close();
            this.denoisedView = null;
        }
        if (this.denoised != null) {
            this.denoised.close();
            this.denoised = null;
        }
        this.denoised = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-shadow denoised",
            GpuFormat.R16_FLOAT, width, height, 1, 1);
        this.denoisedView = new Dx12GpuTextureView(this.denoised, 0, 1);
        System.err.println(TAG + " denoised target created " + width + "x" + height
            + " fmt=R16_FLOAT(uav)");
        System.err.flush();
        return true;
    }

    /** 手写滤波输出纹理：R16_FLOAT + UAV，只在 rt_hand_denoise=1 时分配。 */
    private boolean ensureHandTargets(int width, int height) {
        if (this.handDenoised != null && this.width == width && this.height == height) {
            return true;
        }
        if (this.handDenoisedView != null) {
            this.handDenoisedView.close();
            this.handDenoisedView = null;
        }
        if (this.handDenoised != null) {
            this.handDenoised.close();
            this.handDenoised = null;
        }
        this.handDenoised = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-shadow hand denoised",
            GpuFormat.R16_FLOAT, width, height, 1, 1);
        this.handDenoisedView = new Dx12GpuTextureView(this.handDenoised, 0, 1);
        System.err.println(TAG + " hand-denoise target created " + width + "x" + height
            + " fmt=R16_FLOAT(uav)");
        System.err.flush();
        return true;
    }

    /**
     * 录制一帧手写降噪（{@code rt_hand_denoise=1}）。返回 true 表示
     * {@link #handDenoised} 里有可用的滤波结果。
     *
     * <p>顺序上它必须排在 {@link #tryDenoise} 之前：AMD FSR Ray Regeneration 的
     * 信号输入就是这里的结果（FSR 链路规定 hand denoiser 在 ML 降噪之前）。
     * 任何失败都只计数一次然后返回 false，调用方回退到原始掩码。
     */
    /**
     * True when Ray Regeneration needs this frame's shared G-buffer.
     *
     * <p>The G-buffer is not a user switch any more: it is built automatically
     * when its only consumer ({@code rt_denoise=1}) is active, and not at all
     * otherwise. That keeps the shipped profile ({@code rt_denoise=0})
     * byte-identical to the pre-G-buffer path — no pass, no resources, no
     * dispatch. {@code isRtDenoiseActive()} already requires
     * {@code rt_shadows=1}.
     */
    private boolean guidesNeeded() {
        return Dx12Config.getInstance().isRtDenoiseActive();
    }

    /**
     * Dispatch the opt-in four-signal DXR path tracer and its linear-HDR preview composite.
     * Returns true only when the pass ran and wrote the final world colour. On failure the
     * caller falls through to the untouched hybrid chain, so a bad path-trace frame degrades
     * to the old renderer instead of black-screening.
     *
     * <p>RR 1.2.1 albedo-free contract (PT-02): the path shader emits first-bounce-albedo-free
     * signals and writes its primary-hit diffuse/specular guide to a dedicated full-resolution
     * RGBA8_UNORM texture (native u6) that RR never touches; {@link Dx12PathTracePass} copies it
     * into its own preview target via {@code dx12RtPathTraceGuideCopy} and re-applies it after
     * the native four-signal RR dispatch. The legacy guide packed into the direct-signal alphas
     * is only a per-frame fallback when the dedicated guide is unavailable: round 16 showed the
     * RR provider does not carry that in-band payload through its passes. The path raygen also
     * writes the RR-owned guides (u7..u9), selected by {@code state.rs}/{@code rtpso.rs} in place
     * of the raster G-buffer guide views, and a dedicated linear-HDR primary-emission channel
     * (u10) copied via {@code dx12RtPathTraceEmissionCopy} for the additive preview term.
     * With guided modulation/full-primary/debug views/RR_ALLOW off, {@code DX12_PT_SIGNAL_MODE}
     * (auto/nrc) selects the default-safe NRC-only signal work mode in the native raygen: raw
     * IndirectDiffuse, NRC guides u4/u5, preview guide u6 and emission u10 are kept, while primary
     * NEE/direct buckets/first-lobe-specular and water-secondary rays, IndirectSpecular and RR
     * guide writes are skipped. {@code full}/{@code all} restores the previous four-signal work.
     */
    private boolean tryPathTrace(long ctx, Dx12GpuTexture color, int colorWidth, int colorHeight,
                                 int slot, Minecraft minecraft,
                                 Dx12GpuTexture sceneTex, Dx12GpuTextureView sceneView) {
        // Scoped dynamic proxies for the path tracer only: nearby world entities, block entities,
        // first-person held items and particles as bounded AABB proxies (primary visibility/direct
        // light), uploaded before dispatch. The path-trace camera basis places held-item proxies.
        PathTraceEntityCapture.update(this.uniformCameraX, this.uniformCameraY,
            this.uniformCameraZ,
            this.uniformCamRightX, this.uniformCamRightY, this.uniformCamRightZ,
            this.uniformCamUpX, this.uniformCamUpY, this.uniformCamUpZ,
            this.uniformCamFwdX, this.uniformCamFwdY, this.uniformCamFwdZ);
        try {
            Dx12PathTracePass.Frame pf = new Dx12PathTracePass.Frame();
            pf.width = colorWidth;
            pf.height = colorHeight;
            pf.frameIndex = (int) (this.frameIndex % 65536L);
            pf.cameraX = this.uniformCameraX;
            pf.cameraY = this.uniformCameraY;
            pf.cameraZ = this.uniformCameraZ;
            pf.rightX = this.uniformCamRightX;
            pf.rightY = this.uniformCamRightY;
            pf.rightZ = this.uniformCamRightZ;
            pf.upX = this.uniformCamUpX;
            pf.upY = this.uniformCamUpY;
            pf.upZ = this.uniformCamUpZ;
            pf.forwardX = this.uniformCamFwdX;
            pf.forwardY = this.uniformCamFwdY;
            pf.forwardZ = this.uniformCamFwdZ;
            pf.tanHalfX = this.uniformTanHalfX;
            pf.tanHalfY = this.uniformTanHalfY;
            pf.sunX = this.uniformSunX;
            pf.sunY = this.uniformSunY;
            pf.sunZ = this.uniformSunZ;
            if (!DlssFrameCapture.copyInvJitteredViewProj(pf.invViewProj)) {
                // Before the first capture matrix exists (e.g. headless probes), use the same
                // level projection * view without jitter.
                GameRenderState renderState = minecraft.gameRenderer == null ? null
                    : minecraft.gameRenderer.gameRenderState();
                CameraRenderState camera = renderState == null ? null
                    : renderState.levelRenderState.cameraRenderState;
                Matrix4f vp = new Matrix4f();
                if (camera != null) {
                    vp.set(Dx12ShaderPackRenderer.levelProjection(camera, renderState))
                        .mul(camera.viewRotationMatrix);
                }
                vp.invert().get(pf.invViewProj);
            }
            // Absolute irradiance units for the preview; the hybrid composite has its own
            // unrelated display-space scale. Recalibrate only with a fixed-pose image A/B.
            pf.sunStrength = 4.0f;
            pf.sunR = 1.0f;
            pf.sunG = 0.96f;
            pf.sunB = 0.92f;
            // The path tracer's sun is the same angular source the user configured for the
            // rest of the RT stack; its cone is an importance-sampling PDF, not a mask.
            final float sunAngleDeg = Dx12Config.getInstance().getRtSunAngle();
            pf.cosCone = (float) Math.cos(Math.toRadians(
                sunAngleDeg > 0.0f ? sunAngleDeg : 0.0f));
            pf.skyR = 0.45f;
            pf.skyG = 0.55f;
            pf.skyB = 0.72f;
            pf.skyStrength = 0.60f;
            int lightCount = 0;
            try {
                lightCount = Dx12Native.dx12RtxLightsCount();
            } catch (Throwable ignored) {
                // Older DLL/disabled store: path trace still uses the default fallback.
            }
            pf.lightCount = lightCount;
            pf.colorFormatOrdinal = color.getFormat().ordinal();
            // Feed the actual carrier selected above: when rtx_sky=1 and the atmosphere pass
            // succeeded this is skyCopy (with the replaced sky); otherwise it is colorCopy. The
            // previous code always handed the pass colorCopy and silently ignored rtx_sky on the
            // path-trace route.
            pf.sceneColorCopyView = sceneView.handle();
            pf.uniformBuffer = this.uniformBuffer.handle();
            pf.uniformSlot = slot;
            // P-020c: hand the stitched vanilla block atlas SRV to the native path tracer every
            // frame. 0 while the atlas is loading/unavailable keeps the block-average fallback.
            final long atlasView = ensurePathTraceAtlasView(minecraft);
            Dx12Native.dx12RtPathTraceSetAtlasSrv(atlasView);
            // P-020c: rebuild the per-texel LabPBR _s/_n sidecar atlases once per atlas/resource
            // reload (never per frame); vanilla packs have no sidecars and keep the fallback.
            syncPathTraceLabPbrAtlases(minecraft, atlasView);
            if (this.pathTrace.run(ctx, color, sceneTex, sceneView, pf)) {
                this.pathTraceOk++;
                return true;
            }
            this.pathTraceFail++;
            if (this.pathTraceFail == 1) {
                noteFailure("path-trace dispatch failed (hybrid fallback kept)");
            }
        } catch (Throwable t) {
            this.pathTraceFail++;
            if (this.pathTraceFail == 1) {
                noteFailure("path-trace dispatch threw (hybrid fallback kept): " + t);
            }
        }
        return false;
    }

    /**
     * Resolve the stitched {@code minecraft:blocks} atlas view for the path tracer (P-020c).
     *
     * <p>The atlas is looked up every frame on purpose: the first frames after world join race
     * the atlas upload (no view yet), and a resource reload replaces the view. The returned
     * value is {@link Dx12GpuTextureView#handle()} — the native {@code Object::TextureView}
     * registry handle, not a raw SRV descriptor pointer; the native bridge resolves it to the
     * view's persistent SRV and copies it into the path-trace set. {@code 0} means unavailable,
     * which keeps the exact block-average fallback.
     */
    private long ensurePathTraceAtlasView(Minecraft minecraft) {
        if (minecraft == null) {
            return 0L;
        }
        try {
            TextureAtlas atlas = minecraft.getAtlasManager().getAtlasOrThrow(AtlasIds.BLOCKS);
            GpuTextureView view = atlas.getTexture().textureView();
            if (!(view instanceof Dx12GpuTextureView dx12View)) {
                if (!this.pathTraceAtlasWarnLogged) {
                    this.pathTraceAtlasWarnLogged = true;
                    System.err.println(TAG + " path-trace block atlas view is not a Dx12 view ("
                        + (view == null ? "null" : view.getClass().getName())
                        + "); block-average material fallback kept");
                    System.err.flush();
                }
                return 0L;
            }
            if (dx12View.isClosed()) {
                return 0L;
            }
            final long handle = dx12View.handle();
            if (handle == 0L) {
                return 0L;
            }
            if (handle != this.pathTraceAtlasLoggedHandle) {
                this.pathTraceAtlasLoggedHandle = handle;
                GpuTexture texture = atlas.getTexture().texture();
                System.err.println(TAG + " path-trace block atlas SRV bound: "
                    + (texture == null ? -1 : texture.getWidth(0)) + "x"
                    + (texture == null ? -1 : texture.getHeight(0)) + " mips="
                    + (texture == null ? -1 : texture.getMipLevels()) + " format="
                    + (texture == null ? "?" : texture.getFormat()) + " handle=0x"
                    + Long.toHexString(handle));
                System.err.flush();
            }
            return handle;
        } catch (Throwable t) {
            if (!this.pathTraceAtlasWarnLogged) {
                this.pathTraceAtlasWarnLogged = true;
                System.err.println(TAG + " path-trace block atlas unavailable"
                    + " (block-average fallback kept): " + t);
                System.err.flush();
            }
            return 0L;
        }
    }

    /**
     * Build and hand the per-texel LabPBR {@code _s}/{@code _n} sidecar atlases (P-020c) to the
     * native path tracer. Builds only when the stitched atlas object, its Dx12 view handle or the
     * resource manager identity changes (i.e. once per atlas/resource reload on the render
     * thread); every other frame is a two-field comparison with zero copies. A pack without
     * sidecars sends two empty arrays so the native side clears the binding and the shader keeps
     * the exact block-average material fallback.
     */
    private void syncPathTraceLabPbrAtlases(Minecraft minecraft, long atlasViewHandle) {
        if (minecraft == null) {
            return;
        }
        try {
            TextureAtlas atlas = minecraft.getAtlasManager().getAtlasOrThrow(AtlasIds.BLOCKS);
            if (atlas == null) {
                return;
            }
            Object rm = minecraft.getResourceManager();
            if (this.pathTraceLabPbrBuilt && atlas == this.pathTraceLabPbrAtlas
                && atlasViewHandle == this.pathTraceLabPbrViewHandle
                && rm == this.pathTraceLabPbrResourceManager) {
                return;
            }
            if (atlasViewHandle == 0L) {
                if (this.pathTraceLabPbrBuilt) {
                    this.pathTraceLabPbrBuilt = false;
                    this.pathTraceLabPbrAtlas = null;
                    this.pathTraceLabPbrViewHandle = -1L;
                    this.pathTraceLabPbrResourceManager = null;
                    Dx12Native.dx12RtPathTraceSetLabPbrAtlases(0, 0, EMPTY_LABPBR_BYTES,
                        EMPTY_LABPBR_BYTES);
                }
                return;
            }
            final LabPbrAtlasLoader.BuildResult result = LabPbrAtlasLoader.build(minecraft, atlas);
            if (result.spriteCount == 0) {
                // Atlas sprites are not stitched yet (world join race); retry next frame.
                return;
            }
            this.pathTraceLabPbrBuilt = true;
            this.pathTraceLabPbrAtlas = atlas;
            this.pathTraceLabPbrViewHandle = atlasViewHandle;
            this.pathTraceLabPbrResourceManager = rm;
            final LabPbrAtlas out = result.atlas;
            final byte[] specular = out.hasSpecular() ? out.specularBytes() : EMPTY_LABPBR_BYTES;
            final byte[] normal = out.hasNormal() ? out.normalBytes() : EMPTY_LABPBR_BYTES;
            Dx12Native.dx12RtPathTraceSetLabPbrAtlases(out.width(), out.height(), specular, normal);
            System.err.println(TAG + " path-trace LabPBR sidecar atlases: " + result.summary());
            System.err.flush();
            this.pathTraceLabPbrWarnLogged = false;
        } catch (Throwable t) {
            if (!this.pathTraceLabPbrWarnLogged) {
                this.pathTraceLabPbrWarnLogged = true;
                System.err.println(TAG + " path-trace LabPBR sidecar atlas unavailable"
                    + " (block-average fallback kept): " + t);
                System.err.flush();
            }
        }
    }

    /**
     * Builds the shared G-buffer for this frame (P1). Returns true when the
     * guides are ready and both denoisers should read them.
     *
     * <p>Deliberately tiny on the Java side: the pass, its resources and the
     * guide provenance all live in {@code rt_gbuffer.cpp}, so there is exactly
     * one implementation of the guides and no chance of a consumer drifting
     * from it. Any failure logs once and returns false, which makes Ray
     * Regeneration fall back to its legacy visibility path.
     */
    private boolean tryGbuffer(long ctx, Minecraft minecraft, int width, int height,
                               boolean pathTraceOwnsLighting) {
        try {
            if (!this.gbufferConfigured) {
                this.gbufferConfigured = true;
                this.gbufferStatsPrinted = false;
                Dx12Native.dx12RtGbufferConfigure(true);
                System.err.println(TAG + " shared G-buffer enabled (automatic for Ray"
                    + " Regeneration): one guide set for every consumer | "
                    + Dx12Native.dx12RtGbufferStatus());
                System.err.flush();
            }
            buildCameraBlock(minecraft);
            if (com.xgdt.dx12.config.Dx12Config.getInstance().getRtxReflections() == 1) {
                final int glassPx = Dx12Native.dx12RtGlassMask(this.cameraBlock, width, height);
                if (glassPx > 0 && !this.glassMaskLogged) {
                    this.glassMaskLogged = true;
                    System.err.println(TAG + " glass mask covered=" + glassPx + " px ("
                        + width + "x" + height + ")");
                    System.err.flush();
                }
            }
            final long visibilityHandle = pathTraceOwnsLighting ? 0L : this.visibility.handle();
            boolean ok = Dx12Native.dx12RtGbufferFrame(ctx, this.colorCopy.handle(),
                visibilityHandle, safeWaterMaskHandle(), this.cameraBlock,
                width, height);
            if (!ok) {
                this.gbufferFail++;
                if (!this.gbufferFailLogged) {
                    this.gbufferFailLogged = true;
                    System.err.println(TAG + " shared G-buffer unavailable — denoiser"
                        + " falls back to its legacy synthesised guides (details in"
                        + " dll-diag.log)");
                    System.err.flush();
                }
                return false;
            }
            this.gbufferOk++;
            if (!this.gbufferFirstOkLogged) {
                this.gbufferFirstOkLogged = true;
                System.err.println(TAG + " first shared G-buffer frame ok: " + width + "x"
                    + height + " in=depth(REAL)+mv(REAL)+colour+"
                    + (pathTraceOwnsLighting ? "no-mask(path-trace guides)" : "visibility")
                    + " out=normals/"
                    + "albedo/roughness/material | " + Dx12Native.dx12RtGbufferStatus());
                System.err.flush();
            }
            return true;
        } catch (Throwable t) {
            this.gbufferFail++;
            if (!this.gbufferFailLogged) {
                this.gbufferFailLogged = true;
                System.err.println(TAG + " shared G-buffer threw (ignored, legacy"
                    + " guides): " + t);
                System.err.flush();
            }
            return false;
        }
    }

    private boolean tryHandDenoise(long ctx, Minecraft minecraft, int width, int height) {
        try {
            if (!ensureHandTargets(width, height)) {
                return false;
            }
            Dx12Config config = Dx12Config.getInstance();
            if (!this.handConfigured) {
                this.handConfigured = true;
                Dx12Native.dx12RtHandDenoiseConfigure(true,
                    config.getRtHandDenoiseStrength());
                System.err.println(TAG + " hand denoiser enabled: spatial(joint-bilateral"
                    + " depth+normal) + temporal(MV reprojection, 3x3 neighbourhood clamp),"
                    + " strength=" + config.getRtHandDenoiseStrength() + "% | "
                    + Dx12Native.dx12RtHandDenoiseStatus());
                System.err.flush();
            }
            buildCameraBlock(minecraft);
            boolean ok = Dx12Native.dx12RtHandDenoiseDispatch(ctx, this.visibility.handle(),
                this.handDenoised.handle(), this.cameraBlock, width, height);
            if (!ok) {
                this.handFail++;
                if (!this.handFailLogged) {
                    this.handFailLogged = true;
                    System.err.println(TAG + " hand denoiser unavailable — falling back to"
                        + " the raw mask (details in dll-diag.log)");
                    System.err.flush();
                }
                return false;
            }
            this.handOk++;
            if (!this.handFirstOkLogged) {
                this.handFirstOkLogged = true;
                System.err.println(TAG + " first hand-denoised dispatch ok: " + width + "x"
                    + height + " in=RGBA16_FLOAT out=R16_FLOAT");
                System.err.flush();
            }
            return true;
        } catch (Throwable t) {
            this.handFail++;
            if (!this.handFailLogged) {
                this.handFailLogged = true;
                System.err.println(TAG + " hand denoiser threw (ignored, raw composite): "
                    + t);
                System.err.flush();
            }
            return false;
        }
    }

    private long compositeDenoisedPipeline(int formatOrdinal) {        if (this.compositeDenoisedPipeline != 0L
            && this.compositeDenoisedFormat == formatOrdinal) {
            return this.compositeDenoisedPipeline;
        }
        if (this.compositeDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeDenoisedPipeline);
            this.compositeDenoisedPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, withRtCompositeReads(COMPOSITE_DENOISED_PS),
            formatOrdinal,
            new int[]{3, 3}, 0, 0);
        this.compositeDenoisedPipeline = handle;
        this.compositeDenoisedFormat = formatOrdinal;
        return handle;
    }

    /**
     * 填 86-float 相机块（布局与 {@code dx12RtDenoiseDispatch} 一致）。
     *
     * <p>矩阵用 JOML 的 {@code Matrix4f.get(float[])}（列主序）直接写入，正是
     * ffx-api DX12 后端要求的 "column-major with column vectors → 直接 memcpy"。
     * 光方向按 ffx 约定由光源指向目标，因此取太阳方向的负向。
     */
    private void buildCameraBlock(Minecraft minecraft) {
        // G-buffer, hand/RR and NRC all consume the same frame's block. Rebuilding per consumer
        // advanced prevViewProj twice in one frame (making prev == current for legacy RR) and
        // repeated PoseStack/Matrix4f work. One build per frameIndex is the contract.
        if (this.cameraBlockFrame == this.frameIndex) {
            return;
        }
        GameRenderState renderState = minecraft.gameRenderer == null ? null
            : minecraft.gameRenderer.gameRenderState();
        LevelRenderState levelState = renderState == null ? null : renderState.levelRenderState;
        CameraRenderState camera = levelState == null ? null : levelState.cameraRenderState;
        SkyRenderState sky = levelState == null ? null : levelState.skyRenderState;

        float camX = 0.0f, camY = 0.0f, camZ = 0.0f;
        if (camera != null && camera.pos != null) {
            camX = (float) camera.pos.x;
            camY = (float) camera.pos.y;
            camZ = (float) camera.pos.z;
        }

        Matrix4f projection = new Matrix4f();
        Matrix4f viewProj = new Matrix4f();
        if (camera != null) {
            projection.set(Dx12ShaderPackRenderer.levelProjection(camera, renderState));
            viewProj.set(projection).mul(camera.viewRotationMatrix);
        }
        if (!this.havePrevViewProj) {
            this.prevViewProj.set(viewProj);
            this.havePrevViewProj = true;
        }
        Matrix4f invViewProj = new Matrix4f(viewProj).invert();
        Matrix4f view = new Matrix4f();
        if (camera != null) {
            view.set(camera.viewRotationMatrix).translate(-camX, -camY, -camZ);
        }

        float[] m = this.cameraBlock;
        int o = 0;
        viewProj.get(m, o); o += 16;
        invViewProj.get(m, o); o += 16;
        this.prevViewProj.get(m, o); o += 16;
        view.get(m, o); o += 16;
        projection.get(m, o); o += 16;
        m[o++] = camX;
        m[o++] = camY;
        m[o++] = camZ;

        // 太阳方向：与原版 SkyRenderer 一致（Axis.YP(-90) 后绕 X 轴旋转 sunAngle）。
        float sunAngle = sky == null ? 0.0f : sky.sunAngle;
        float sx = -(float) Math.sin(sunAngle);
        float sy = (float) Math.cos(sunAngle);
        double len = Math.sqrt(sx * sx + sy * sy);
        if (len < 1e-6) {
            len = 1.0;
        }
        // 光源 -> 目标 = -(表面 -> 太阳)
        m[o++] = (float) (-sx / len);
        m[o++] = (float) (-sy / len);
        m[o] = 0.0f;

        this.prevViewProj.set(viewProj);
        this.cameraBlockFrame = this.frameIndex;
    }

    // ------------------------------------------------------------------
    // 场景开关（Dx12RtScene.enabled 的所有权只在本驱动与光影包之间交接）
    // ------------------------------------------------------------------

    private void enableScene(Minecraft minecraft) {
        if (Dx12RtScene.enabled) {
            return;
        }
        Dx12RtScene.clear();
        Dx12RtScene.enabled = true;
        this.ownsScene = true;
        Dx12Native.dx12RtSetBuiltinMode(true);
        System.err.println(TAG + " enabled (built-in mode, no shader pack) — capturing chunk geometry");
        System.err.flush();
        // 已经建好的区块不会重新上传：让原版丢弃并重编译全部 section（下一个 tick）。
        if (minecraft.level != null) {
            minecraft.execute(() -> {
                try {
                    if (Dx12RtScene.enabled && minecraft.level != null) {
                        minecraft.levelRenderer.invalidateCompiledGeometry(minecraft.level,
                            minecraft.options, minecraft.gameRenderer.mainCamera(),
                            minecraft.getBlockColors());
                        System.err.println(TAG + " invalidateCompiledGeometry scheduled "
                            + "(rebuilding all section meshes for RT capture)");
                        System.err.flush();
                    }
                } catch (Throwable t) {
                    // 重建失败只影响光追几何，不影响地形渲染。
                    System.err.println(TAG + " invalidateCompiledGeometry failed (ignored): " + t);
                    System.err.flush();
                }
            });
        }
    }

    /** 旗标关闭 / 光影包接管时释放场景（BLAS 全部回收，之后零 RT 开销）。 */
    private void disableScene() {
        if (!this.ownsScene) {
            return;
        }
        this.ownsScene = false;
        Dx12RtScene.enabled = false;
        Dx12RtScene.clear();
        Dx12Native.dx12RtSetBuiltinMode(false);
        // 释放本驱动持有的 RT 纹理 / uniform 缓冲 / 合成管线：关闭后零 RT 资源。
        // 只在原生库仍存活时销毁句柄（设备已销毁时资源本来就没了）。
        if (Dx12Native.isLoaded()) {
            invalidate();
        }
        System.err.println(TAG + " disabled (rt_shadows=0) — RT scene released, plain rendering");
        System.err.flush();
    }

    // ------------------------------------------------------------------
    // uniform（布局 = Dx12ShaderPackRenderer.UNIFORM_HEADER，见类注释）
    // ------------------------------------------------------------------

    private int uniformSlot() {
        return (int) (this.frameIndex % Dx12ShaderPackRenderer.UNIFORM_FRAMES)
            * Dx12ShaderPackRenderer.UNIFORM_SLOT;
    }

    private void ensureUniformBuffer() {
        if (this.uniformBuffer != null && !this.uniformBuffer.isClosed()) {
            return;
        }
        int bytes = Dx12ShaderPackRenderer.UNIFORM_SLOT * Dx12ShaderPackRenderer.UNIFORM_FRAMES;
        this.uniformBuffer = new Dx12GpuBuffer(GpuBuffer.USAGE_MAP_WRITE, bytes);
        this.uniformView = this.uniformBuffer.map(0L, bytes, false, true);
        this.uniformMapped = this.uniformView.data();
        this.uniformMapped.order(ByteOrder.LITTLE_ENDIAN);
    }

    /** 按 {@code UNIFORM_HEADER} 的偏移写入 raygen 需要的字段 + 合成强度。 */
    private void writeUniforms(Minecraft minecraft, int width, int height, int base) {
        ensureUniformBuffer();
        ByteBuffer buffer = this.uniformMapped;
        buffer.order(ByteOrder.LITTLE_ENDIAN);

        GameRenderState renderState = minecraft.gameRenderer == null ? null
            : minecraft.gameRenderer.gameRenderState();
        LevelRenderState levelState = renderState == null ? null : renderState.levelRenderState;
        CameraRenderState camera = levelState == null ? null : levelState.cameraRenderState;
        SkyRenderState sky = levelState == null ? null : levelState.skyRenderState;

        float cameraX = 0.0f, cameraY = 0.0f, cameraZ = 0.0f;
        if (camera != null && camera.pos != null) {
            cameraX = (float) camera.pos.x;
            cameraY = (float) camera.pos.y;
            cameraZ = (float) camera.pos.z;
        }
        // The radiance pass builds its light grid around this position; keep the
        // exact values of the slot that was just written so the dispatch uses the
        // SAME origin the shader looks up cells from.
        this.uniformCameraX = cameraX;
        this.uniformCameraY = cameraY;
        this.uniformCameraZ = cameraZ;

        // Viewport / Time（raygen 不读，但保持与光影包槽位一致，便于对比排查）
        buffer.putFloat(base, width);
        buffer.putFloat(base + 4, height);
        buffer.putFloat(base + 8, 1.0f / Math.max(1, width));
        buffer.putFloat(base + 12, 1.0f / Math.max(1, height));
        long gameTime = minecraft.level == null ? 0L : minecraft.level.getGameTime();
        buffer.putFloat(base + 16, gameTime / 20.0f);
        buffer.putFloat(base + 20, (float) this.frameIndex);
        buffer.putFloat(base + 24, this.deltaSeconds);
        buffer.putFloat(base + 28, gameTime / 20.0f);

        // CameraPosition（raygen 用它把相机相对坐标变回世界坐标）
        buffer.putFloat(base + 32, cameraX);
        buffer.putFloat(base + 36, cameraY);
        buffer.putFloat(base + 40, cameraZ);
        buffer.putFloat(base + 44, 1.0f);

        // SunDirection：与原版 SkyRenderer 一致（Axis.YP(-90) 后绕 X 轴旋转 sunAngle）。
        float sunAngle = sky == null ? 0.0f : sky.sunAngle;
        float sunX = -(float) Math.sin(sunAngle);
        float sunY = (float) Math.cos(sunAngle);
        this.uniformSunX = sunX;
        this.uniformSunY = sunY;
        this.uniformSunZ = 0.0f;
        buffer.putFloat(base + 48, sunX);
        buffer.putFloat(base + 52, sunY);
        buffer.putFloat(base + 56, 0.0f);
        buffer.putFloat(base + 60, sunY);

        // PassParams：x = 阴影强度（合成用），y = shadow ray 最大长度，z = 法线偏移。
        buffer.putFloat(base + 64, Dx12Config.getInstance().rtShadowStrength01());
        buffer.putFloat(base + 68, MAX_RAY_DISTANCE);
        buffer.putFloat(base + 72, NORMAL_OFFSET);
        // PassParams.w = NRC composite blend (0 = untouched image, 1 = full).
        // The NRC composite shader does not read it any more (the scene-unit
        // conversion is measured on the GPU), but keeping it filled makes the
        // uniform block self-describing in a capture.
        buffer.putFloat(base + 76, nrcActive() ? Dx12Native.dx12NrcIndirectGain()
            : 0.0f);

        // 其余字段 raygen 不读；清零避免上一帧残留（同一槽位 3 帧后才复用）。
        for (int offset = 80; offset < 144; offset += 4) {
            buffer.putFloat(base + offset, 0.0f);
        }
        // Misc.x (offset 128) is borrowed by the built-in NRC composite shader
        // for the display gamma: it is the only way that shader can de-gamma
        // before adding and re-encode after. No shader pack is active in this
        // path (the driver stands down when one is), so no pack reads Misc.
        // Misc.x is the display gamma for every composite that works in linear
        // light (NRC's GI add and the radiance-mode attenuation). The mask
        // composite never reads it, so it is safe to fill for both.
        buffer.putFloat(base + 128, Dx12Config.getInstance().nrcDisplayGamma());

        // ---- RTGI radiance pass uniforms (rt_lighting=1) --------------------
        // PassParams.w = block-light count (the shader's stale-index guard),
        // Misc.y/z = relative sky/sun strengths, SkyColor/SunsetColor = dome/sun
        // tints. The ABSOLUTE scale cancels in radiance/reference, so these are
        // relative constants, not photometry: the ratio is what the composite
        // consumes. Written only in radiance mode so the mask path's uniform
        // bytes stay exactly what they were.
        if (Dx12Config.getInstance().getRtLighting() == 1
                || Dx12Config.getInstance().getRtxReflections() == 1) {
            int lightCount = 0;
            try {
                lightCount = Dx12Native.dx12RtxLightsCount();
            } catch (Throwable ignored) {
                // Older DLL without the symbol: no block lights in the pass.
            }
            buffer.putFloat(base + 76, lightCount);   // PassParams.w
            buffer.putFloat(base + 96, 0.35f);        // SkyColor.r
            buffer.putFloat(base + 100, 0.45f);       // SkyColor.g
            buffer.putFloat(base + 104, 0.60f);       // SkyColor.b
            buffer.putFloat(base + 108, 0.0f);        // SkyColor.a
            buffer.putFloat(base + 112, 1.00f);       // SunsetColor.r (sun tint)
            buffer.putFloat(base + 116, 0.95f);       // SunsetColor.g
            buffer.putFloat(base + 120, 0.88f);       // SunsetColor.b
            buffer.putFloat(base + 124, 1.0f);        // SunsetColor.a
            buffer.putFloat(base + 132, 0.35f);       // Misc.y sky strength
            buffer.putFloat(base + 136, 3.0f);        // Misc.z sun strength
        }

        // InvViewProj（深度 → 世界）
        float[] matrix = new float[16];
        Matrix4f viewProj = new Matrix4f();
        if (camera != null) {
            viewProj.set(Dx12ShaderPackRenderer.levelProjection(camera, renderState))
                .mul(camera.viewRotationMatrix);
        }
        Matrix4f invViewProj = new Matrix4f(viewProj).invert();
        invViewProj.get(matrix);
        for (int i = 0; i < 16; i++) {
            buffer.putFloat(base + 144 + i * 4, matrix[i]);
        }
        // ViewRotation
        if (camera != null) {
            camera.viewRotationMatrix.get(matrix);
        } else {
            new Matrix4f().get(matrix);
        }
        for (int i = 0; i < 16; i++) {
            buffer.putFloat(base + 208 + i * 4, matrix[i]);
        }

        // Camera basis + half-FOV tangents (Options[0..3]) for analytic ray generation.
        // The reflection raygen builds its per-pixel direction from these instead of inverting
        // InvViewProj: the inverse basis proved unreliable at large pitches (readback probe:
        // camera pitched -80 produced primary.y +0.73..-0.11, 2026-12-11).
        org.joml.Vector3f camRight = new org.joml.Vector3f(1.0f, 0.0f, 0.0f);
        org.joml.Vector3f camUp = new org.joml.Vector3f(0.0f, 1.0f, 0.0f);
        org.joml.Vector3f camBack = new org.joml.Vector3f(0.0f, 0.0f, 1.0f);
        float tanHalfX = 1.0f;
        float tanHalfY = 1.0f;
        if (camera != null) {
            // The render-state projection is NOT reliable at the point the RT uniforms are
            // written: measured 2026-12-11 it was the identity (m00=m11=1), which yielded
            // tan=(1,1) and a 90-degree half-FOV. The world FOV comes from the option instead;
            // logging the projection values keeps the observation on record.
            Matrix4f projection = Dx12ShaderPackRenderer.levelProjection(camera, renderState);
            double fovDeg = minecraft.options.fov().get();
            tanHalfY = (float) Math.tan(Math.toRadians(fovDeg) * 0.5);
            tanHalfX = tanHalfY * ((float) width / Math.max(1, height));
            if (!this.fovLogged) {
                this.fovLogged = true;
                System.err.println(TAG + " camera fov: option=" + fovDeg + "deg projM00="
                    + projection.m00() + " projM11=" + projection.m11() + " tan=("
                    + tanHalfX + "," + tanHalfY + ") aspect=" + ((float) width / height));
                System.err.flush();
            }
            // viewRotationMatrix is world->view; transpose-transforming a view axis gives its
            // world direction (Matrix4f.transformTranspose takes a Vector4f).
            org.joml.Vector4f axis = new org.joml.Vector4f(1.0f, 0.0f, 0.0f, 0.0f);
            camera.viewRotationMatrix.transformTranspose(axis);
            camRight.set(axis.x, axis.y, axis.z);
            axis.set(0.0f, 1.0f, 0.0f, 0.0f);
            camera.viewRotationMatrix.transformTranspose(axis);
            camUp.set(axis.x, axis.y, axis.z);
            axis.set(0.0f, 0.0f, 1.0f, 0.0f);
            camera.viewRotationMatrix.transformTranspose(axis);
            camBack.set(axis.x, axis.y, axis.z);
        }
        // +X right, +Y up, -Z forward in view space (Minecraft convention).
        buffer.putFloat(base + 272, camRight.x);
        buffer.putFloat(base + 276, camRight.y);
        buffer.putFloat(base + 280, camRight.z);
        buffer.putFloat(base + 284, 0.0f);
        buffer.putFloat(base + 288, camUp.x);
        buffer.putFloat(base + 292, camUp.y);
        buffer.putFloat(base + 296, camUp.z);
        buffer.putFloat(base + 300, 0.0f);
        buffer.putFloat(base + 304, -camBack.x);
        buffer.putFloat(base + 308, -camBack.y);
        buffer.putFloat(base + 312, -camBack.z);
        buffer.putFloat(base + 316, 0.0f);
        buffer.putFloat(base + 320, tanHalfX);
        buffer.putFloat(base + 324, tanHalfY);
        buffer.putFloat(base + 328, 0.0f);
        buffer.putFloat(base + 332, 0.0f);
        this.uniformCamRightX = camRight.x;
        this.uniformCamRightY = camRight.y;
        this.uniformCamRightZ = camRight.z;
        this.uniformCamUpX = camUp.x;
        this.uniformCamUpY = camUp.y;
        this.uniformCamUpZ = camUp.z;
        this.uniformCamFwdX = -camBack.x;
        this.uniformCamFwdY = -camBack.y;
        this.uniformCamFwdZ = -camBack.z;
        this.uniformTanHalfX = tanHalfX;
        this.uniformTanHalfY = tanHalfY;
        if (!this.basisLogged) {
            this.basisLogged = true;
            String playerRot = minecraft.player == null ? "?"
                : (minecraft.player.getXRot() + "," + minecraft.player.getYRot());
            System.err.println(TAG + " camera basis: right=(" + camRight.x + ","
                + camRight.y + "," + camRight.z + ") up=(" + camUp.x + "," + camUp.y
                + "," + camUp.z + ") fwd=(" + (-camBack.x) + "," + (-camBack.y) + ","
                + (-camBack.z) + ") tan=(" + tanHalfX + "," + tanHalfY + ") playerRot="
                + playerRot);
            System.err.flush();
        }
    }

    // ------------------------------------------------------------------
    // GPU 资源
    // ------------------------------------------------------------------

    /** True when a composite input is exactly the render-target size ({@code Load} reads texels). */
    private static boolean compositeInputIsOneToOne(Dx12GpuTexture texture, int width,
                                                     int height) {
        return texture != null && texture.getWidth(0) == width && texture.getHeight(0) == height;
    }

    private static String compositeInputSize(Dx12GpuTexture texture) {
        return texture == null ? "null"
            : texture.getWidth(0) + "x" + texture.getHeight(0);
    }

    private void ensureTargets(Dx12GpuTexture color, Dx12GpuTexture depth,
                               int colorWidth, int colorHeight) {
        if (this.visibility != null && this.width == colorWidth && this.height == colorHeight
            && this.colorHandle == color.handle() && this.depthHandle == depth.handle()
            && this.colorFormat == color.getFormat()) {
            return;
        }
        closeTargets();
        GpuFormat format = color.getFormat();
        // 可见性纹理：UAV（自定义位 32）+ SRV，格式与光影包 fx:N 输出槽一致。
        this.visibility = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-shadow visibility",
            GpuFormat.RGBA16_FLOAT, colorWidth, colorHeight, 1, 1);
        this.visibilityView = new Dx12GpuTextureView(this.visibility, 0, 1);
        // 颜色副本：合成 pass 需要读原色（同一资源不能同时当 RT 和 SRV）。
        this.colorCopy = new Dx12GpuTexture(GpuTexture.USAGE_TEXTURE_BINDING,
            "rt-shadow color copy", format, colorWidth, colorHeight, 1, 1);
        this.colorCopyView = new Dx12GpuTextureView(this.colorCopy, 0, 1);
        this.depthView = new Dx12GpuTextureView(depth, 0, depth.getMipLevels());
        this.depthTexture = depth;
        this.width = colorWidth;
        this.height = colorHeight;
        this.colorHandle = color.handle();
        this.depthHandle = depth.handle();
        this.colorFormat = format;
        this.compositeFormat = format.ordinal();
        System.err.println(TAG + " targets created " + colorWidth + "x" + colorHeight
            + " colorFmt=" + format + " visibility=RGBA16_FLOAT(uav)"
            + " depth=0x" + Long.toHexString(depth.handle()));
        System.err.flush();
    }

    // ------------------------------------------------------------------
    // RTGI radiance pass (rt_lighting=1, docs/RTGI-RADIANCE-SPEC.md)
    //
    // Native writes two RGBA16F targets at render resolution:
    //   radiance  = sun cone * N.L * visibility + sky dome + grid block lights
    //   reference = the same model with visibility 1 (unshadowed)
    // The ratio is the scale-invariant light fraction the FSR Ray Regeneration
    // radiance mode denoises and the linear composite applies. Nothing here runs
    // while rt_lighting=0: that path keeps the exact legacy mask command stream.
    // ------------------------------------------------------------------

    /** Push the effective rt_lighting mode to the native latch when it changes. */
    private void pushLightingMode() {
        int mode = Dx12Config.getInstance().getRtLighting() == 1 ? 1 : 0;
        if (mode == this.pushedLightingMode) {
            return;
        }
        this.pushedLightingMode = mode;
        try {
            Dx12Native.dx12RtxLightingConfigure(mode);
            System.err.println(TAG + " rt_lighting=" + mode + (mode == 1
                ? " radiance mode requested (multi-light radiance pass + RGBA16F targets)"
                : " legacy sun-cone visibility mask"));
            System.err.flush();
        } catch (Throwable t) {
            noteFailure("rt_lighting push failed: " + t);
        }
        if (mode == 0) {
            closeRadianceTargets();
        }
    }

    /** Allocate the two RGBA16F radiance targets (lazy, radiance mode only). */
    private void ensureRadianceTargets(int width, int height) {
        if (this.radiance != null && this.radianceRef != null
            && this.radiance.getWidth(0) == width && this.radiance.getHeight(0) == height) {
            return;
        }
        closeRadianceTargets();
        this.radiance = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-lighting radiance",
            GpuFormat.RGBA16_FLOAT, width, height, 1, 1);
        this.radianceView = new Dx12GpuTextureView(this.radiance, 0, 1);
        this.radianceRef = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "rt-lighting reference",
            GpuFormat.RGBA16_FLOAT, width, height, 1, 1);
        this.radianceRefView = new Dx12GpuTextureView(this.radianceRef, 0, 1);
        System.err.println(TAG + " radiance targets created " + width + "x" + height
            + " (radiance+reference RGBA16_FLOAT uav, rt_lighting=1)");
        System.err.flush();
    }

    private void closeRadianceTargets() {
        if (this.radianceView != null) {
            this.radianceView.close();
            this.radianceView = null;
        }
        if (this.radianceRefView != null) {
            this.radianceRefView.close();
            this.radianceRefView = null;
        }
        if (this.radiance != null) {
            this.radiance.close();
            this.radiance = null;
        }
        if (this.radianceRef != null) {
            this.radianceRef.close();
            this.radianceRef = null;
        }
    }

    /** Record one DispatchRays for the radiance pass. False = caller keeps the mask. */
    private boolean tryRadiancePass(long ctx, int width, int height) {
        ensureRadianceTargets(width, height);
        if (this.radiance == null || this.radianceRef == null || this.depthView == null) {
            return false;
        }
        int slot = uniformSlot();
        boolean ok;
        try {
            ok = Dx12Native.dx12RtDispatchRadiance(ctx, this.depthView.handle(),
                this.radiance.handle(), this.radianceRef.handle(),
                this.uniformBuffer.handle(), slot, width, height,
                this.uniformCameraX, this.uniformCameraY, this.uniformCameraZ);
        } catch (Throwable t) {
            ok = false;
            if (!this.radianceFailLogged) {
                this.radianceFailLogged = true;
                System.err.println(TAG + " radiance dispatch failed (using the mask composite): "
                    + t);
                System.err.flush();
            }
        }
        if (!ok) {
            this.radianceFail++;
            return false;
        }
        this.radianceOk++;
        if (!this.radianceFirstOkLogged) {
            this.radianceFirstOkLogged = true;
            System.err.println(TAG + " radiance first dispatch ok: " + width + "x" + height
                + " radiance=0x" + Long.toHexString(this.radiance.handle())
                + " reference=0x" + Long.toHexString(this.radianceRef.handle())
                + " lights=" + Dx12Native.dx12RtxLightsCount());
            System.err.flush();
        }
        return true;
    }

    /**
     * One-shot 5-band readback of the radiance target. Blocking, diagnostics
     * cadence only. It fires {@value #RADIANCE_STATS_FIRST} composites after the
     * first radiance dispatch - inside the harness's 120-frame warm-up window, so
     * the deviceWaitIdle cannot land in a measured fps series. (The radiance
     * signal itself is not temporally accumulated, so there is no warm-up ramp to
     * wait for either.)
     */
    private static final int RADIANCE_STATS_FIRST = 30;

    private void maybeDumpRadianceStats() {
        if (this.radianceStatsCompleted) {
            return;   // one-shot: the point is a single steady-state sample
        }
        if (this.radianceStatsFrames < 0) {
            if (this.radianceOk <= 0) {
                return;
            }
            this.radianceStatsFrames = 0;
        }
        if (++this.radianceStatsFrames < RADIANCE_STATS_FIRST) {
            return;
        }
        this.radianceStatsCompleted = true;
        try {
            String summary = Dx12Native.dx12RtRadianceStats(this.radiance.handle(),
                "rt-lighting", "live-f" + this.radianceStatsFrames);
            if (summary != null) {
                System.err.println(TAG + " radiance band stats: " + summary);
            } else {
                System.err.println(TAG + " radiance band stats FAILED (see dll-diag.log)");
            }
            System.err.flush();
        } catch (Throwable t) {
            System.err.println(TAG + " radiance band stats failed (ignored): " + t);
            System.err.flush();
        }
    }

    // ------------------------------------------------------------------
    // NRC GI sampling loop (AMD FidelityFX Radiance Caching 0.9.0)
    //
    // Plumbed exactly like the denoisers above: one native call per frame,
    // recording into the same command list, and a flag-gendered fallback to the
    // plain composite on any failure.  The prediction is a QUARTER-RES
    // (1/nrc_res_div) RGBA16F texture; the composite samples it bilinearly, so
    // the upscaling is free.
    //
    // What is real vs approximated (see nrc_gi.h for the full statement):
    //   position  real  - reconstructed from the real depth buffer
    //   normal    synth - derived from depth derivatives; this client has no
    //                     normal G-buffer, so per-material normals are lost
    //   viewDir   real  - from the camera position
    //   albedo    const - nrc_albedo (default 0.6); using the rendered colour
    //                     would feed the cache its own output
    //   roughness const - nrc_roughness (default 0.9)
    //   radiance  approx- 2 diffuse bounces against the chunk TLAS, smooth sky
    //                     gradient + analytic sun NEE, clamped at 10
    // ------------------------------------------------------------------

    /** Effective rt_nrc (live override wins when DX12_NRC_LIVE=1). */
    private boolean nrcActive() {
        Dx12Config config = Dx12Config.getInstance();
        if (config.getRtShadows() != 1) {
            return false;
        }
        if (this.nrcLiveRtNrc >= 0) {
            return this.nrcLiveRtNrc == 1;
        }
        return config.getRtNrc() == 1;
    }

    /** Effective debug-view mode (0 = composite, 1..7 = see nrc_gi.hlsl). */
    private int nrcDebugView() {
        if (this.nrcLiveDebugView >= 0) {
            return this.nrcLiveDebugView;
        }
        return Dx12Config.getInstance().getNrcDebugView();
    }

    /**
     * Poll the properties file for rt_nrc / nrc_debug_view (DX12_NRC_LIVE=1 only).
     * Turning rt_nrc off releases every NRC resource immediately, so the A/B is
     * a true "zero NRC work" frame.
     */
    private void pollNrcLive() {
        if (this.nrcLiveEnabled < 0) {
            return;
        }
        long now = System.nanoTime();
        if (now - this.nrcLivePollNanos < 1_000_000_000L) {
            return;
        }
        this.nrcLivePollNanos = now;
        try {
            java.nio.file.Path path = Dx12Config.getInstance().configPathForDiagnostics();
            if (path == null || !java.nio.file.Files.isRegularFile(path)) {
                return;
            }
            String text = java.nio.file.Files.readString(path);
            if (this.nrcLiveEnabled == 0) {
                // Diagnostics-only switch, read from the config file (not the
                // environment, so it survives any launcher wrapper).  A shipped
                // config has no nrc_live key, so this costs ONE file read and
                // then turns itself off for the rest of the session.
                this.nrcLiveEnabled = readIntProperty(text, "nrc_live", 0) == 1 ? 1 : -1;
                if (this.nrcLiveEnabled < 0) {
                    return;
                }
                System.err.println(TAG + " NRC live A/B polling enabled (nrc_live=1)");
                System.err.flush();
            }
            int rt = readIntProperty(text, "rt_nrc", this.nrcLiveRtNrc >= 0
                ? this.nrcLiveRtNrc : Dx12Config.getInstance().getRtNrc());
            int dbg = readIntProperty(text, "nrc_debug_view",
                this.nrcLiveDebugView >= 0 ? this.nrcLiveDebugView
                    : Dx12Config.getInstance().getNrcDebugView());
            if (rt != this.nrcLiveRtNrc) {
                this.nrcLiveRtNrc = rt;
                System.err.println(TAG + " LIVE rt_nrc=" + rt
                    + " (config file changed)");
                System.err.flush();
                if (rt == 0) {
                    this.nrcReady = false;
                    this.nrcFailed = false;
                    releaseNrc();
                }
            }
            if (dbg != this.nrcLiveDebugView) {
                this.nrcLiveDebugView = dbg;
                System.err.println(TAG + " LIVE nrc_debug_view=" + dbg);
                System.err.flush();
            }

            // Live tuning knobs (2026-12-09).  Only knobs that cannot change the
            // ffx context's baked-in capacity are read here.  A learning-rate
            // change resets the cache on the native side, so a sequence of
            // phases in one session is a sequence of independent runs.
            final String[] liveKeys = { "nrc_learning_rate", "nrc_lr_halflife",
                "nrc_lr_floor", "nrc_gain", "nrc_train_every", "nrc_bbox_snap",
                "nrc_reset_bbox", "nrc_reset_camera", "nrc_reset_sun",
                "nrc_reset_cooldown",
                // GI composite knobs (2026-12-09): every one of them can be
                // swept live, which is what makes a gain/fraction sweep possible
                // inside a single launch.
                "nrc_gi_frac", "nrc_mask_depth", "nrc_mask_normal",
                "nrc_display_gamma", "nrc_albedo_prior" };
            StringBuilder sig = new StringBuilder();
            for (String key : liveKeys) {
                sig.append(key).append('=').append(readProperty(text, key)).append(';');
            }
            String signature = sig.toString();
            if (this.nrcConfigured && !signature.equals(this.nrcLiveSig)) {
                this.nrcLiveSig = signature;
                Dx12Config c = Dx12Config.getInstance();
                float lr = liveFloat(text, "nrc_learning_rate", c.getNrcLearningRate());
                int halfLife = liveInt(text, "nrc_lr_halflife", c.getNrcLrHalfLife());
                float floor = liveFloat(text, "nrc_lr_floor",
                    c.nrcLrFloor01() * 100.0f) / 100.0f;
                float gain01 = liveFloat(text, "nrc_gain", c.nrcGain01() * 100.0f)
                    / 100.0f;
                int trainEvery = liveInt(text, "nrc_train_every", c.getNrcTrainEvery());
                int snap = liveInt(text, "nrc_bbox_snap", c.getNrcBboxSnap());
                float rb = liveFloat(text, "nrc_reset_bbox", c.getNrcResetBbox());
                float rc = liveFloat(text, "nrc_reset_camera", c.getNrcResetCamera());
                float rs = liveFloat(text, "nrc_reset_sun", c.getNrcResetSun());
                int cd = liveInt(text, "nrc_reset_cooldown", c.getNrcResetCooldown());
                float giFrac = liveFloat(text, "nrc_gi_frac",
                    c.nrcGiFrac01() * 100.0f) / 100.0f;
                float maskD = liveFloat(text, "nrc_mask_depth",
                    c.nrcMaskDepth01() * 100.0f) / 100.0f;
                float maskN = liveFloat(text, "nrc_mask_normal",
                    c.nrcMaskNormal01() * 100.0f) / 100.0f;
                float gamma = liveFloat(text, "nrc_display_gamma",
                    c.nrcDisplayGamma() * 100.0f) / 100.0f;
                float prior = liveFloat(text, "nrc_albedo_prior",
                    c.nrcAlbedoPrior01() * 100.0f) / 100.0f;
                pushNrcConfig(Math.max(1, trainEvery), nrcDebugView(),
                    Math.max(0.0f, gain01), Math.max(0.0f, lr),
                    Math.max(0, halfLife), Math.min(Math.max(floor, 0.0f), 1.0f),
                    Math.max(0, snap), rb, rc, rs, Math.max(0, cd),
                    Math.min(Math.max(giFrac, 0.0f), 1.0f), maskD, maskN,
                    Math.max(1.0f, gamma), prior);
                System.err.println(TAG + " LIVE nrc knobs pushed: lr=" + lr
                    + " halfLife=" + halfLife + " floor=" + floor + " gain="
                    + gain01 + " trainEvery=" + trainEvery + " snap=" + snap
                    + " reset(bbox=" + rb + " cam=" + rc + " sun=" + rs
                    + " cooldown=" + cd + ") giFrac=" + giFrac + " maskD="
                    + maskD + " maskN=" + maskN + " gamma=" + gamma + " prior="
                    + prior + " mode=" + nrcDebugView()
                    + " (a learning-rate change resets the cache; details in"
                    + " dll-diag.log)");
                System.err.flush();
            }
        } catch (Throwable t) {
            // Diagnostics only: never let the poller break a frame.
        }
    }

    private static int readIntProperty(String text, String key, int fallback) {
        java.util.regex.Matcher m = java.util.regex.Pattern
            .compile("(?m)^\\s*" + java.util.regex.Pattern.quote(key)
                + "\\s*[=:]\\s*(\\d+)")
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

    /** Raw value of one property line (null when the key is absent). */
    private static String readProperty(String text, String key) {
        java.util.regex.Matcher m = java.util.regex.Pattern
            .compile("(?m)^\\s*" + java.util.regex.Pattern.quote(key)
                + "\\s*[=:]\\s*(\\S+)")
            .matcher(text);
        return m.find() ? m.group(1).trim() : null;
    }

    private static int liveInt(String text, String key, int fallback) {
        String v = readProperty(text, key);
        if (v == null) return fallback;
        try { return Integer.parseInt(v); } catch (NumberFormatException e) { return fallback; }
    }

    private static float liveFloat(String text, String key, float fallback) {
        String v = readProperty(text, key);
        if (v == null) return fallback;
        try { return Float.parseFloat(v); } catch (NumberFormatException e) { return fallback; }
    }

    // ------------------------------------------------------------------
    // Mask evidence (2026-12-09): prove the RT sun mask is non-trivial and
    // reaches the composite, and dump it for a pixel diff.
    // ------------------------------------------------------------------

    /** Sun angle (radians -> degrees) from the same render state the RT uniform uses. */
    private static float currentSunAngleDeg() {
        try {
            Minecraft minecraft = Minecraft.getInstance();
            GameRenderState renderState = (minecraft == null || minecraft.gameRenderer == null)
                ? null : minecraft.gameRenderer.gameRenderState();
            LevelRenderState levelState = renderState == null ? null : renderState.levelRenderState;
            SkyRenderState sky = levelState == null ? null : levelState.skyRenderState;
            return sky == null ? 0.0f : (float) Math.toDegrees(sky.sunAngle);
        } catch (Throwable t) {
            return 0.0f;
        }
    }

    /** Camera position, so an A/B leg can prove it was captured at the same pose. */
    private static String currentPose() {
        try {
            Minecraft minecraft = Minecraft.getInstance();
            GameRenderState renderState = (minecraft == null || minecraft.gameRenderer == null)
                ? null : minecraft.gameRenderer.gameRenderState();
            LevelRenderState levelState = renderState == null ? null : renderState.levelRenderState;
            CameraRenderState camera = levelState == null ? null : levelState.cameraRenderState;
            if (camera == null || camera.pos == null) {
                return "n/a";
            }
            return String.format(java.util.Locale.ROOT, "%.2f,%.2f,%.2f",
                camera.pos.x, camera.pos.y, camera.pos.z);
        } catch (Throwable t) {
            return "n/a";
        }
    }

    /**
     * One-shot {@code rt-shadow mask stats} readback.
     *
     * <p>The question this answers is "does the mask actually reach the composite with real
     * content": non-zero (near 1) on sun-lit ground, exactly 0 under an occluder, and a non-empty
     * penumbra band in between. The same call writes {@code rt-shadow-mask.pgm} plus a
     * label-specific {@code rt-shadow-mask-<tag>-f<frame>.pgm}, so two samples (or two A/B legs)
     * at the same pose can be diffed as images without clobbering each other.
     *
     * <p>Runs a <b>series</b> of samples starting {@link #MASK_STATS_FIRST} composites after
     * (re)arm (see the field block), because a single early readback sits inside the denoiser's
     * warm-up and is not steady state. Blocking readback (deviceWaitIdle) per sample.
     */
    private void maybeDumpMaskStats() {
        if (this.maskStatsFrames < 0) {
            if (this.maskStatsCompleted) {
                return;
            }
            // First successful composite of the session: arm the steady-state series.
            armMaskStats("session start");
            return;
        }
        final int frame = this.maskStatsFrames++;
        if (frame < MASK_STATS_FIRST) {
            return;
        }
        final int target = MASK_STATS_FIRST + this.maskStatsTaken * MASK_STATS_STRIDE;
        if (frame < target) {
            return;
        }
        if (this.maskStatsTaken >= MASK_STATS_SAMPLES) {
            finishMaskSeries();
            return;
        }
        final int sample = this.maskStatsTaken;
        this.maskStatsTaken++;
        final String suffix = String.format(java.util.Locale.ROOT, "-f%04d", frame);
        final boolean last = this.maskStatsTaken >= MASK_STATS_SAMPLES;
        try {
            // Same-pose / same-world-time evidence for the A/B: the sun angle and the camera
            // position of THIS sample, so two legs can be shown to share both.
            System.err.println(String.format(java.util.Locale.ROOT,
                TAG + " MASK SAMPLE frame=%d pose=%s sunDeg=%.3f",
                frame, currentPose(), currentSunAngleDeg()));
            // Three stages of the same frame: the raw RT mask, the hand-denoised signal and the
            // FSR Ray Regeneration output. If the raw mask has shadow but the final one does not,
            // the shadow is being lost in the denoiser chain, not in the raygen.
            final String raw = dumpMaskStage(this.visibility, "rt-mask", "raw" + suffix);
            final String hand = this.handDenoised != null
                ? dumpMaskStage(this.handDenoised, "rt-mask-hand", "hand" + suffix) : null;
            final String den = this.denoised != null
                ? dumpMaskStage(this.denoised, "rt-mask-denoised", "resolved" + suffix) : null;
            // NRC D2b composite terms (rgb = radiance to add, a = attenuation). Same
            // one-shot readback as the mask stages; the band-resolved r/a statistics in
            // the native summary put the no-material sky (top band) next to geometry
            // without relying on the NRC debug-view path (2026-12-09 late).
            if (this.nrcGi != null && Dx12Config.getInstance().isRtNrcActive()) {
                dumpMaskStage(this.nrcGi, "nrc-gi", "terms" + suffix);
            }
            appendSeries(this.maskSeriesRaw, frame, raw);
            appendSeries(this.maskSeriesHand, frame, hand);
            appendSeries(this.maskSeriesDen, frame, den);
            // Radiance-space transfer ratio: proves whether the denoiser preserves the scale the
            // resolve divides by (1.0 = correct) and shows the warm-up ramp directly.
            final String rad = Dx12Native.dx12RtDenoiseRadianceStats();
            if (rad != null) {
                System.err.println(TAG + " MASK RADIANCE " + rad);
            }
            // One-shot readback of the guides the G-buffer pass actually WROTE. The native side
            // attaches it once (>= 30 frames after enable), so this prints a single MASK GBUFFER
            // line per enable instead of on every sample. It answers "did the UAV write land, and
            // is the albedo the direct-diffuse prepare consumes actually non-zero".
            if (guidesNeeded()) {
                final String st = Dx12Native.dx12RtGbufferStatus();
                if (st != null) {
                    final int at = st.indexOf("gbuffer guides");
                    if (at >= 0) {
                        System.err.println(TAG + " MASK GBUFFER " + st.substring(at));
                    }
                }
            }
            System.err.flush();
        } catch (Throwable t) {
            System.err.println(TAG + " mask readback threw (ignored): " + t);
            System.err.flush();
        }
        if (last) {
            finishMaskSeries();
        }
    }

    /**
     * One-shot readback of the guides the G-buffer pass actually WROTE.
     *
     * <p>Why this is separate from {@link #maybeDumpMaskStats()}: the canonical bench
     * scenario runner never arms the mask-evidence series, so a probe that only
     * ran there would be invisible in every matrix row. This is called every
     * frame while the G-buffer is active; the native side performs the blocking
     * (deviceWaitIdle) readback ONCE, >= 30 frames after the feature was enabled,
     * so the cost lands during warm-up and never inside a sampled window.
     */
    private void maybeDumpGbufferStats() {
        if (this.gbufferStatsPrinted || !guidesNeeded()) {
            return;
        }
        if ((this.frameIndex & 7) != 0) {
            return;
        }
        try {
            final String st = Dx12Native.dx12RtGbufferStatus();
            if (st == null) {
                return;
            }
            final int at = st.indexOf("gbuffer guides");
            if (at >= 0) {
                this.gbufferStatsPrinted = true;
                System.err.println(TAG + " MASK GBUFFER " + st.substring(at));
                System.err.flush();
            }
        } catch (Throwable t) {
            this.gbufferStatsPrinted = true;
            System.err.println(TAG + " gbuffer guide readback failed (ignored): " + t);
            System.err.flush();
        }
    }

    /** Arms the steady-state sampling series. Called at session start and on every live change. */
    private void armMaskStats(String reason) {        this.maskStatsFrames = 0;
        this.maskStatsTaken = 0;
        this.maskStatsCompleted = false;
        this.maskSeriesRaw.setLength(0);
        this.maskSeriesHand.setLength(0);
        this.maskSeriesDen.setLength(0);
        System.err.println(TAG + " MASK SERIES armed (" + reason + "): " + MASK_STATS_SAMPLES
            + " samples at frames " + MASK_STATS_FIRST + ".."
            + (MASK_STATS_FIRST + MASK_STATS_STRIDE * (MASK_STATS_SAMPLES - 1))
            + " (+" + MASK_STATS_STRIDE + " each) - steady state, not warm-up");
        System.err.flush();
    }

    /** Logs the accumulated time series, one line per stage. */
    private void finishMaskSeries() {
        this.maskStatsFrames = -1;
        this.maskStatsCompleted = true;
        System.err.println(TAG + " MASK SERIES rt-mask          " + this.maskSeriesRaw);
        System.err.println(TAG + " MASK SERIES rt-mask-hand     " + this.maskSeriesHand);
        System.err.println(TAG + " MASK SERIES rt-mask-denoised " + this.maskSeriesDen);
        System.err.flush();
    }

    /** Appends "frame=mean" to a series builder; no-op when the stage was absent. */
    private static void appendSeries(StringBuilder sb, int frame, String summary) {
        if (summary == null) {
            return;
        }
        java.util.regex.Matcher m = java.util.regex.Pattern
            .compile("mean=([-+0-9.eE]+)").matcher(summary);
        if (m.find()) {
            if (sb.length() > 0) {
                sb.append(' ');
            }
            sb.append(frame).append('=').append(m.group(1));
        }
    }

    /** Returns the one-line summary (null on failure) after logging it. */
    private String dumpMaskStage(Dx12GpuTexture texture, String tag, String label) {
        try {
            String summary = Dx12Native.dx12RtMaskStats(texture.handle(), tag, label);
            if (summary != null) {
                System.err.println(TAG + " MASK EVIDENCE " + summary);
                return summary;
            }
            System.err.println(TAG + " mask readback unavailable for " + tag + " (ignored)");
            return null;
        } catch (Throwable t) {
            System.err.println(TAG + " mask readback threw for " + tag + " (ignored): " + t);
            return null;
        }
    }

    /**
     * Diagnostics-only live {@code rt_sun_angle} / {@code rt_samples} polling, enabled by
     * {@code rt_sun_cone_live=1} in redstonerender.properties.
     *
     * <p>Why it exists: the P0 acceptance test is an A/B of the sun cone at the <b>same pose and
     * sun angle</b>. Relaunching cannot guarantee that (the world ticks and the player moves), so a
     * live knob lets one session capture 1.5 deg and 0.267 deg seconds apart. The native side
     * rebuilds the RTPSO and retires the old state object for a few frames (see rtEnsurePipeline),
     * so this is safe but costs a one-frame hitch.
     */
    private void pollSunConeLive() {
        if (this.sunConeLive < 0) {
            return;
        }
        long now = System.nanoTime();
        if (now - this.sunConeLivePollNanos < 1_000_000_000L) {
            return;
        }
        this.sunConeLivePollNanos = now;
        try {
            java.nio.file.Path path = Dx12Config.getInstance().configPathForDiagnostics();
            if (path == null || !java.nio.file.Files.isRegularFile(path)) {
                return;
            }
            String text = java.nio.file.Files.readString(path);
            if (this.sunConeLive == 0) {
                this.sunConeLive = readIntProperty(text, "rt_sun_cone_live", 0) == 1 ? 1 : -1;
                if (this.sunConeLive < 0) {
                    return;
                }
                System.err.println(TAG + " live sun-cone polling enabled (rt_sun_cone_live=1):"
                    + " write rt_sun_angle / rt_samples to redstonerender.properties to A/B in one session");
                System.err.flush();
            }
            Dx12Config c = Dx12Config.getInstance();
            float angle = liveFloat(text, "rt_sun_angle", c.getRtSunAngle());
            int samples = liveInt(text, "rt_samples", c.getRtSamples());
            if (angle != this.sunConeLiveAngle) {
                boolean first = this.sunConeLiveAngle < 0.0f;
                this.sunConeLiveAngle = angle;
                if (!first) {
                    Dx12Native.dx12RtSetSunCone(angle, samples);
                    // Re-run the steady-state series at the new cone: a live cone change rebuilds
                    // the RTPSO but keeps the denoiser's temporal history, so this series is warm
                    // from its first sample.
                    armMaskStats("rt_sun_angle=" + angle + "deg");
                    System.err.println(TAG + " LIVE rt_sun_angle=" + angle + "deg rt_samples="
                        + samples + " (config file changed; RTPSO rebuilds on the next dispatch,"
                        + " mask snapshot re-armed)");
                    System.err.flush();
                }
            }
            if (samples != this.sunConeLiveSamples) {
                boolean first = this.sunConeLiveSamples < 0;
                this.sunConeLiveSamples = samples;
                if (!first) {
                    Dx12Native.dx12RtSetSunCone(angle, samples);
                    System.err.println(TAG + " LIVE rt_samples=" + samples
                        + " (config file changed; RTPSO rebuilds on the next dispatch)");
                    System.err.flush();
                }
            }
            // Benchmark trigger: rt_mask_arm=1 in redstonerender.properties re-arms the
            // steady-state mask series on demand, so a benchmark run gets a fresh
            // 5-sample series (and the radiance transfer readback) without
            // relaunching and without toggling a rendering path. Only a transition
            // into 1 arms, so writing 1 twice is harmless; the harness writes 1,
            // waits for the series, then writes 0.
            int arm = liveInt(text, "rt_mask_arm", 0);
            if (arm == 1 && this.maskArmLive != 1) {
                armMaskStats("bench rt_mask_arm");
            }
            this.maskArmLive = arm;
        } catch (Throwable t) {
            // Diagnostics only: never let the poller break a frame.
        }
    }

    // ------------------------------------------------------------------
    // In-process benchmark harness (dx12_bench=1)
    //
    // Why it exists: driving the client from outside (mouse clicks through the
    // menus, chat commands, PrintWindow screenshots) is slow and fragile. With
    // this switch the MOD runs the whole scenario itself: it applies the fixed
    // world state through the server command dispatcher (no chat input), arms
    // the steady-state mask series, measures the framerate from its own frame
    // counter, grabs the frame with vanilla's Screenshot API and writes a JSON
    // artifact. The outer script only launches the game and waits for the file,
    // so a benchmark pass needs no computer use at all.
    // ------------------------------------------------------------------
    /** -1 = undecided, 0 = off, 1 = running. */
    private int benchMode = -1;
    private int benchFrame;
    private int benchPhase;                 // 0 = settling, 1 = measuring
    private int benchBuilt;
    private int benchStable;
    private int benchSeriesEndFrame = -1;
    private int benchFpsStartFrame = -1;
    private long benchFpsStartNanos;
    private int benchFpsEndFrame = -1;
    private long benchFpsEndNanos;
    private boolean benchWrote;
    private String benchTag = "bench";
    private int benchWarmup = 400;
    private int benchMeasureFrames = 600;

    private static final String BENCH_DIR =
        "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\bench";

    /** Called once per successful in-world composite, after the mask sampler. */
    private void benchTick(Minecraft minecraft) {
        if (this.benchWrote) {
            return;
        }
        if (this.benchMode < 0) {
            benchInitIfNeeded(minecraft);
            return;
        }
        if (this.benchMode == 0) {
            return;
        }
        this.benchFrame++;
        if (this.benchPhase == 0) {
            // Settle: chunk sections stream into the TLAS for a few frames after
            // the world loads, and the RT mask (and therefore every measurement)
            // moves while that happens. Wait until the built-section count has
            // been unchanged for three consecutive checks 30 frames apart before
            // applying the scenario and arming the steady-state series.
            if (this.benchFrame >= 60 && (this.benchFrame % 30) == 0) {
                int built = parseBuiltSections();
                if (built > 0 && built == this.benchBuilt) {
                    this.benchStable++;
                } else {
                    this.benchStable = 0;
                    this.benchBuilt = built;
                }
                if (this.benchStable >= 3) {
                    benchApplyScenarioAndArm(minecraft);
                    this.benchPhase = 1;
                }
            }
            return;
        }
        if (this.benchSeriesEndFrame < 0 && this.maskStatsCompleted) {
            this.benchSeriesEndFrame = this.benchFrame;
            System.err.println(TAG + " BENCH mask series complete at frame " + this.benchFrame);
            System.err.flush();
        }
        if (this.benchSeriesEndFrame < 0) {
            // No denoiser series (e.g. rt_denoise=0 re-arms then completes too,
            // but be safe): fall back to a fixed warm-up from the bench start.
            if (this.benchFrame > 900) {
                this.benchSeriesEndFrame = 0;
            }
            return;
        }
        if (this.benchFpsStartFrame < 0) {
            if (this.benchFrame >= this.benchSeriesEndFrame + this.benchWarmup) {
                this.benchFpsStartFrame = this.benchFrame;
                this.benchFpsStartNanos = System.nanoTime();
            }
            return;
        }
        if (this.benchFpsEndFrame < 0
            && this.benchFrame >= this.benchFpsStartFrame + this.benchMeasureFrames) {
            this.benchFpsEndFrame = this.benchFrame;
            this.benchFpsEndNanos = System.nanoTime();
            benchFinish(minecraft);
        }
    }

    private void benchInitIfNeeded(Minecraft minecraft) {
        this.benchMode = 0;
        try {
            Path path = Dx12Config.getInstance().configPathForDiagnostics();
            if (path == null || !Files.isRegularFile(path)) {
                return;
            }
            String text = Files.readString(path);
            if (readIntProperty(text, "dx12_bench", 0) != 1) {
                return;
            }
            String tag = readProperty(text, "bench_tag");
            if (tag != null && !tag.isEmpty()) {
                this.benchTag = tag.replaceAll("[^A-Za-z0-9._-]", "-");
            }
            this.benchWarmup = Math.max(30, readIntProperty(text, "bench_warmup", 400));
            this.benchMeasureFrames = Math.max(120, readIntProperty(text, "bench_frames", 600));

            this.benchMode = 1;
            this.benchFrame = 0;
            this.benchPhase = 0;
            System.err.println(TAG + " BENCH enabled tag=" + this.benchTag + " warmup="
                + this.benchWarmup + " measure=" + this.benchMeasureFrames
                + " frames - settling the TLAS before arming");
            System.err.flush();
        } catch (Throwable t) {
            this.benchMode = 0;
            System.err.println(TAG + " BENCH init failed (ignored): " + t);
            System.err.flush();
        }
    }

    /** Built-section count from the native RT stats line, 0 if unavailable. */
    private static int parseBuiltSections() {
        try {
            String s = Dx12Native.dx12RtStats();
            java.util.regex.Matcher m = java.util.regex.Pattern
                .compile("built=(\\d+)").matcher(s);
            return m.find() ? Integer.parseInt(m.group(1)) : 0;
        } catch (Throwable t) {
            return 0;
        }
    }

    /**
     * Applies the fixed scenario and arms the steady-state series. Runs once the
     * TLAS has stopped growing, so every pass measures the same geometry.
     */
    private void benchApplyScenarioAndArm(Minecraft minecraft) {
        // Fixed scenario, applied IN PROCESS through the server command
        // dispatcher: no chat, no keystrokes, no timing races. 26.4 renamed
        // the gamerules (doDaylightCycle -> minecraft:advance_time, etc.).
        MinecraftServer server = minecraft.getSingleplayerServer();
        if (server != null) {
            CommandSourceStack src = server.createCommandSourceStack()
                .withPermission(PermissionSet.ALL_PERMISSIONS)
                .withSuppressedOutput();
            String[] cmds = {
                "gamerule minecraft:advance_time false",
                "gamerule minecraft:advance_weather false",
                "gamerule minecraft:spawn_mobs false",
                "weather clear",
                "gamemode creative",
                "time set 3000",
                "save-all"
            };
            for (String cmd : cmds) {
                try {
                    server.getCommands().performPrefixedCommand(src, cmd);
                } catch (Throwable ignored) {
                }
            }
            System.err.println(TAG + " BENCH scenario applied in-process (time 3000,"
                + " advance_time=false, weather clear, creative) at frame " + this.benchFrame);
        }
        armMaskStats("bench in-process");
        System.err.println(TAG + " BENCH armed after settle (built=" + this.benchBuilt
            + ") at frame " + this.benchFrame);
        System.err.flush();
    }

    private void benchFinish(Minecraft minecraft) {
        this.benchWrote = true;
        final double seconds = (this.benchFpsEndNanos - this.benchFpsStartNanos) / 1.0e9;
        final int frames = this.benchFpsEndFrame - this.benchFpsStartFrame;
        final double fps = seconds > 0.0 ? frames / seconds : 0.0;
        String radiance = "";
        try {
            String r = Dx12Native.dx12RtDenoiseRadianceStats();
            radiance = r == null ? "" : r;
        } catch (Throwable ignored) {
        }
        // Persist the world state so the next pass starts from the same fixture.
        try {
            MinecraftServer server = minecraft.getSingleplayerServer();
            if (server != null) {
                server.getCommands().performPrefixedCommand(server.createCommandSourceStack()
                    .withPermission(PermissionSet.ALL_PERMISSIONS).withSuppressedOutput(),
                    "save-all");
            }
        } catch (Throwable ignored) {
        }
        final String json = "{\n"
            + "  \"tag\": \"" + this.benchTag + "\",\n"
            + "  \"timestamp\": \"" + java.time.Instant.now() + "\",\n"
            + "  \"fps\": " + String.format(java.util.Locale.ROOT, "%.2f", fps) + ",\n"
            + "  \"frames\": " + frames + ",\n"
            + "  \"seconds\": " + String.format(java.util.Locale.ROOT, "%.3f", seconds) + ",\n"
            + "  \"pose\": \"" + currentPose() + "\",\n"
            + "  \"sunDeg\": " + String.format(java.util.Locale.ROOT, "%.3f", currentSunAngleDeg()) + ",\n"
            + "  \"maskRaw\": \"" + this.maskSeriesRaw + "\",\n"
            + "  \"maskHand\": \"" + this.maskSeriesHand + "\",\n"
            + "  \"maskResolved\": \"" + this.maskSeriesDen + "\",\n"
            + "  \"radiance\": \"" + radiance.replace("\\", "\\\\").replace("\"", "\\\"") + "\",\n"
            + "  \"rt\": \"" + Dx12Native.dx12RtStats().replace("\\", "\\\\").replace("\"", "\\\"") + "\"\n"
            + "}\n";
        try {
            Files.createDirectories(Path.of(BENCH_DIR));
            Files.writeString(Path.of(BENCH_DIR, "inproc-" + this.benchTag + ".json"), json);
            System.err.println(TAG + " BENCH wrote inproc-" + this.benchTag + ".json (fps="
                + String.format(java.util.Locale.ROOT, "%.2f", fps) + ")");
            System.err.flush();
        } catch (Throwable t) {
            System.err.println(TAG + " BENCH json write failed: " + t);
            System.err.flush();
        }
        // Frame capture through the engine's own screenshot path (no PrintWindow,
        // no window focus, no compositor): writes the shaded world as PNG.
        try {
            RenderTarget target = minecraft.gameRenderer.mainRenderTarget();
            final String tag = this.benchTag;
            Screenshot.takeScreenshot(target, image -> {
                try {
                    image.writeToFile(Path.of(BENCH_DIR, "inproc-" + tag + ".png"));
                    System.err.println(TAG + " BENCH wrote inproc-" + tag + ".png");
                } catch (Throwable t) {
                    System.err.println(TAG + " BENCH png write failed: " + t);
                }
            });
        } catch (Throwable t) {
            System.err.println(TAG + " BENCH screenshot failed: " + t);
        }
        System.err.flush();
    }

    // ------------------------------------------------------------------
    // bench scenario-matrix façade (inert unless bench_matrix=1)
    //
    // The scenario runner lives in com.xgdt.dx12.bench.Dx12BenchEntrypoint and
    // sequences many scenarios in one session. To sample the same steady-state
    // mask series the single-pass harness samples it needs the three mask
    // textures; to switch the shared G-buffer it must recreate the ffx denoiser
    // context exactly like the live poller does. These accessors only read
    // existing state, and the matrix runner is the only caller, so normal
    // rendering is untouched.
    // ------------------------------------------------------------------

    /** Visibility (raw sun-mask) handle, 0 before the RT pass allocated it. */
    public long benchVisibilityHandle() {
        return this.visibility == null ? 0L : this.visibility.handle();
    }

    /** Hand-denoised mask handle, 0 when rt_hand_denoise=0. */
    public long benchHandDenoisedHandle() {
        return this.handDenoised == null ? 0L : this.handDenoised.handle();
    }

    /** FSR denoised mask handle, 0 when rt_denoise=0 (the shipped default). */
    public long benchDenoisedHandle() {
        return this.denoised == null ? 0L : this.denoised.handle();
    }

    /** Push every rt_nrc knob to native (startup). */
    private void pushNrcConfig() {
        Dx12Config c = Dx12Config.getInstance();
        pushNrcConfig(c.getNrcTrainEvery(), nrcDebugView(), c.nrcGain01(),
            c.getNrcLearningRate(), c.getNrcLrHalfLife(), c.nrcLrFloor01(),
            c.getNrcBboxSnap(), c.getNrcResetBbox(), c.getNrcResetCamera(),
            c.getNrcResetSun(), c.getNrcResetCooldown(), c.nrcGiFrac01(),
            c.nrcMaskDepth01(), c.nrcMaskNormal01(), c.nrcDisplayGamma(),
            c.nrcAlbedoPrior01());
    }

    /**
     * Push the tunable rt_nrc knobs. Capacity-defining values (res_div,
     * train_samples, holdout) always come from the config object: the provider
     * bakes its dispatch budgets in at ffxCreateContext time, so changing them
     * mid-session could not take effect anyway.
     */
    private void pushNrcConfig(int trainEvery, int debugView, float gain01,
                               float learningRate, int lrHalfLife, float lrFloor,
                               int bboxSnap, float resetBbox, float resetCamera,
                               float resetSun, int cooldown, float giFrac,
                               float maskDepth, float maskNormal, float gamma,
                               float albedoPrior) {
        Dx12Config c = Dx12Config.getInstance();
        Dx12Native.dx12NrcConfigure(1, c.getNrcResDiv(), c.getNrcTrainSamples(),
            trainEvery, c.getNrcHoldout(), debugView, gain01, c.nrcAlbedo01(),
            c.nrcRoughness01(), learningRate, lrHalfLife, lrFloor, bboxSnap,
            resetBbox, resetCamera, resetSun, cooldown, giFrac, maskDepth,
            maskNormal, gamma, albedoPrior);
    }

    /** Returns true when the prediction texture holds this frame's result. */
    private boolean tryNrc(long ctx, Minecraft minecraft, int width, int height) {
        Dx12Config config = Dx12Config.getInstance();
        if (this.nrcFailed) {
            return false;
        }
        try {
            if (!this.nrcConfigured) {
                this.nrcConfigured = true;
                pushNrcConfig();
                Dx12Native.dx12NrcPrewarm(width, height);
                System.err.println(TAG + " NRC enabled: FidelityFX Radiance Caching"
                    + " 0.9.0, grid=1/" + config.getNrcResDiv()
                    + ", train=" + config.getNrcTrainSamples() + " samples every "
                    + config.getNrcTrainEvery() + " frame(s), holdout="
                    + config.getNrcHoldout() + ", netAlbedo=" + config.nrcAlbedo01()
                    + " (constant), roughness=" + config.nrcRoughness01()
                    + " (constant), debugView=" + config.getNrcDebugView()
                    + ", lr=" + config.getNrcLearningRate()
                    + (config.getNrcLrHalfLife() > 0
                        ? (" halving every " + config.getNrcLrHalfLife()
                            + " training frames, floor " + config.nrcLrFloor01())
                        : " (constant)")
                    + ", box snap=" + config.getNrcBboxSnap() + " blocks"
                    + ", resets: box>" + config.getNrcResetBbox()
                    + " cam>" + config.getNrcResetCamera() + "blk sun>"
                    + config.getNrcResetSun() + "deg cooldown="
                    + config.getNrcResetCooldown()
                    + " | GI composite: " + Math.round(config.nrcGiFrac01() * 100.0f)
                    + "% in place, gain="
                    + config.nrcGain01() + ", mask(depth=" + config.nrcMaskDepth01()
                    + " normal=" + config.nrcMaskNormal01() + "), gamma="
                    + config.nrcDisplayGamma() + ", albedoPerPixel=measured"
                    + " | the FIRST ffx context in a process compiles the"
                    + " provider kernels and takes ~20 s");
                System.err.flush();
            }
            if (!this.nrcReady) {
                if (!Dx12Native.dx12NrcEnsure(width, height)) {
                    // Usually "still compiling the context"; the native side logs
                    // the real reason once. Latch after a generous number of tries
                    // so a permanent failure cannot loop forever.
                    if (++this.nrcFail > 3000) {
                        noteNrcFailure("stage never became ready");
                    }
                    return false;
                }
                ensureNrcTargets(width, height);
                this.nrcReady = true;
                System.err.println(TAG + " NRC ready: grid " + this.nrcGridW + "x"
                    + this.nrcGridH + " (" + (this.nrcGridW * this.nrcGridH)
                    + " samples) | " + Dx12Native.dx12NrcStatus());
                System.err.flush();
            }
            // The camera block is needed for invViewProj + camera position. The
            // denoisers build it too; only build it when neither of them ran so
            // prevViewProj is not advanced twice in one frame.
            if (!config.isRtHandDenoiseActive() && !config.isRtDenoiseActive()) {
                buildCameraBlock(minecraft);
            }
            if (!Dx12Native.dx12NrcFrame(ctx, this.depthView.handle(),
                    this.nrcPred.handle(), this.nrcGi.handle(),
                    this.colorCopy.handle(), this.cameraBlock, width, height)) {
                noteNrcFailure("frame recording failed");
                return false;
            }
            this.nrcOk++;
            if (!this.nrcFirstOkLogged) {
                this.nrcFirstOkLogged = true;
                System.err.println(TAG + " first NRC frame ok: " + width + "x" + height
                    + " depth=0x" + Long.toHexString(this.depthView.handle())
                    + " pred=0x" + Long.toHexString(this.nrcPred.handle())
                    + " grid=" + this.nrcGridW + "x" + this.nrcGridH
                    + " -> " + Dx12Native.dx12NrcStatus());
                System.err.flush();
            }
            logNrcDiag();
            return true;
        } catch (Throwable t) {
            noteNrcFailure("threw: " + t);
            return false;
        }
    }

    /** Predicted-radiance texture at the reduced grid size, plus its view. */
    private void ensureNrcTargets(int width, int height) {
        int div = Math.max(1, Dx12Config.getInstance().getNrcResDiv());
        int gw = Math.max(1, (width + div - 1) / div);
        int gh = Math.max(1, (height + div - 1) / div);
        if (this.nrcPred != null && this.nrcGridW == gw && this.nrcGridH == gh
            && this.nrcGi != null && this.nrcGi.getWidth(0) == width) {
            return;
        }
        releaseNrcTargets();
        this.nrcPred = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "nrc predicted radiance",
            GpuFormat.RGBA16_FLOAT, gw, gh, 1, 1);
        this.nrcPredView = new Dx12GpuTextureView(this.nrcPred, 0, 1);
        // Full-resolution composite terms written by Stage D2: rgb = linear
        // radiance to add, a = attenuation. Full res on purpose: the bilateral
        // upsample is done natively against the depth buffer, and the composite
        // reads it 1:1, so nothing re-bilinearises the prediction.
        this.nrcGi = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV, "nrc gi composite terms",
            GpuFormat.RGBA16_FLOAT, width, height, 1, 1);
        this.nrcGiView = new Dx12GpuTextureView(this.nrcGi, 0, 1);
        this.nrcGridW = gw;
        this.nrcGridH = gh;
        System.err.println(TAG + " NRC prediction target " + gw + "x" + gh
            + " fmt=RGBA16_FLOAT(uav) for render " + width + "x" + height
            + " + composite terms " + width + "x" + height);
        System.err.flush();
    }

    private void releaseNrcTargets() {
        if (this.nrcPredView != null) {
            this.nrcPredView.close();
            this.nrcPredView = null;
        }
        if (this.nrcPred != null) {
            this.nrcPred.close();
            this.nrcPred = null;
        }
        if (this.nrcGiView != null) {
            this.nrcGiView.close();
            this.nrcGiView = null;
        }
        if (this.nrcGi != null) {
            this.nrcGi.close();
            this.nrcGi = null;
        }
        this.nrcGridW = 0;
        this.nrcGridH = 0;
    }

    /**
     * Releases everything the NRC stage owns. Called when rt_nrc turns off and
     * on device recreation, so "off" really is zero resources.
     */
    private void releaseNrc() {
        releaseNrcTargets();
        for (int i = 0; i < this.nrcCompositePipeline.length; i++) {
            if (this.nrcCompositePipeline[i] != 0L) {
                Dx12Native.dx12DestroyPipeline(this.nrcCompositePipeline[i]);
                this.nrcCompositePipeline[i] = 0L;
            }
            this.nrcCompositeFormat[i] = -1;
        }
        if (this.nrcPathAddPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.nrcPathAddPipeline);
            this.nrcPathAddPipeline = 0L;
        }
        this.nrcPathAddFormat = -1;
        if (this.nrcConfigured && Dx12Native.isLoaded()) {
            try {
                Dx12Native.dx12NrcShutdown();
            } catch (Throwable ignored) {
                // The device may already be gone.
            }
        }
        this.nrcConfigured = false;
        this.nrcReady = false;
        this.nrcFailed = false;
        this.nrcFailLogged = false;
        this.nrcFirstOkLogged = false;
        this.nrcOk = 0;
        this.nrcFail = 0;
        this.pathNrcOk = 0;
        this.pathNrcFail = 0;
        this.nrcPathBridgeFirstOkLogged = false;
        this.nrcPathCorrectionFailLogged = false;
    }

    /** Latch NRC off for the session after a real failure (logged once). */
    private void noteNrcFailure(String what) {
        this.nrcFail++;
        this.nrcFailed = true;
        this.nrcReady = false;
        if (!this.nrcFailLogged) {
            this.nrcFailLogged = true;
            System.err.println(TAG + " NRC DISABLED for this session: " + what
                + " — frames keep rendering without indirect light"
                + " (details in dll-diag.log)");
            System.err.flush();
        }
    }

    /** One diag line every 10 s: counters + measured held-out error. */
    private void logNrcDiag() {
        long now = System.nanoTime();
        if (now - this.nrcLastDiagNanos < 10_000_000_000L) {
            return;
        }
        float[] d = Dx12Native.dx12NrcDiag();
        if (d == null) {
            return;
        }
        this.nrcLastDiagNanos = now;
        // [0]=counterInference [1]=counterTraining [2]=gridSamples [3]=nHeldout
        // [4]=relL1 heldout [5]=absL1 [6]=meanTarget [7]=relL1 train
        // [8]=absL1 train [9]=meanTarget train [10]=nTrain [11]=canary
        // [12]=resets [13]=learningRate [14]=rolling relL1
        // [15]=target drift (MC noise floor) [16]=drift samples
        String extra = d.length > 16
            ? (" roll=" + String.format("%.4f", d[14]) + " lr="
                + String.format("%.6f", d[13]) + " resets=" + (int) d[12]
                + " drift=" + String.format("%.4f", d[15]) + " n=" + (int) d[16])
            : "";
        // GI composite accounting: measured conversion ratio, measured
        // illuminant, and the term/scene pairs per region.  This is the evidence
        // for "is the added light correlated with geometry".
        String gi = d.length > 31
            ? (" | GI ratio=" + String.format("%.4f", d[17])
                + " kAmb=" + String.format("%.4f", d[18])
                + " kSun=" + String.format("%.4f", d[19])
                + " flat=" + String.format("%.3f/%.3f", d[20], d[21])
                + " sh=" + String.format("%.3f/%.3f", d[22], d[23])
                + " side=" + String.format("%.3f/%.3f", d[24], d[25])
                + " cor=" + String.format("%.3f/%.3f", d[26], d[27])
                + " sceneLit/Sh=" + String.format("%.3f/%.3f", d[28], d[29])
                + " n=" + (int) d[30])
            : "";
        System.err.println(TAG + " nrc diag: counters=" + (int) d[0] + "/"
            + (int) d[1] + " canary=0x" + Integer.toHexString((int) d[11])
            + " | heldout relL1=" + String.format("%.4f", d[4]) + " absL1="
            + String.format("%.4f", d[5]) + " meanTarget="
            + String.format("%.4f", d[6]) + " n=" + (int) d[3]
            + " | train relL1=" + String.format("%.4f", d[7]) + " n=" + (int) d[10]
            + extra + gi + " | frames=" + this.nrcOk);
        System.err.flush();
    }

    /** NRC composite pipeline, keyed by (denoised shadow, linear light, format). */
    private long nrcCompositePipeline(boolean denoised, int formatOrdinal, boolean linear,
                                      boolean reflections) {
        int idx = (denoised ? 2 : 0) + (linear ? 4 : 0) + (reflections ? 8 : 0);
        if (this.nrcCompositePipeline[idx] != 0L
            && this.nrcCompositeFormat[idx] == formatOrdinal) {
            return this.nrcCompositePipeline[idx];
        }
        if (this.nrcCompositePipeline[idx] != 0L) {
            Dx12Native.dx12DestroyPipeline(this.nrcCompositePipeline[idx]);
            this.nrcCompositePipeline[idx] = 0L;
        }
        // THREE texture entries: t0 scene colour, t1 shadow signal, t2 the
        // Stage-D2 composite terms.  With {3,3} the pipeline's root signature
        // only covered t0/t1, so CreateGraphicsPipeline failed EVERY frame and
        // the NRC composite silently fell back to plain rendering — which is why
        // rt_nrc=1 never changed the image before 2026-12-09.
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS,
            withRtCompositeReads(nrcCompositeShader(denoised, linear, reflections)),
            formatOrdinal, reflections ? new int[]{3, 3, 3, 3} : new int[]{3, 3, 3}, 0, 0);
        this.nrcCompositePipeline[idx] = handle;
        this.nrcCompositeFormat[idx] = formatOrdinal;
        return handle;
    }

    /**
     * Record the additive NRC correction over the path-trace preview (F-013-A): copy the preview
     * colour into {@code colorCopy} (the target cannot be RT and SRV at once), then draw the
     * full-screen correction pass reading {@code colorCopy} + {@code nrcGi} back into
     * {@code color}. Returns false (path preview untouched) on any failure.
     */
    private boolean applyNrcPathCorrection(long ctx, Dx12GpuTexture color, int width, int height,
                                           int slot) {
        if (this.nrcGi == null || this.nrcGiView == null || this.colorCopy == null
                || this.colorCopyView == null) {
            return false;
        }
        try {
            long pipeline = nrcPathAddPipeline(color.getFormat().ordinal());
            if (pipeline == 0L) {
                return false;
            }
            // Dx12CopyTextureToTexture does the state transitions itself, exactly like the
            // path-trace history copy. A failed copy throws or leaves colorCopy stale; the
            // caller counts the frame as not corrected and the path preview stays on screen.
            Dx12Native.dx12CopyTextureToTexture(ctx, color.handle(), this.colorCopy.handle(),
                0, 0, 0, 0, 0, 0, width, height);
            Dx12Native.dx12BeginRenderPass(ctx, new long[]{color.handle()}, new int[]{0},
                new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, width, height);
            try {
                Dx12Native.dx12SetPipeline(ctx, pipeline, false);
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.colorCopy,
                        this.colorCopyView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.nrcGi,
                        this.nrcGiView, GpuFormat.RGBA16_FLOAT.ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
                Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
            } finally {
                Dx12Native.dx12EndRenderPass(ctx);
            }
            return true;
        } catch (Throwable t) {
            if (!this.nrcPathCorrectionFailLogged) {
                this.nrcPathCorrectionFailLogged = true;
                System.err.println(TAG + " NRC path-trace correction pass threw (path preview"
                    + " kept): " + t);
                System.err.flush();
            }
            return false;
        }
    }

    /** Additive path-preview + NRC-correction pipeline, keyed by the colour target format. */
    private long nrcPathAddPipeline(int formatOrdinal) {
        if (this.nrcPathAddPipeline != 0L && this.nrcPathAddFormat == formatOrdinal) {
            return this.nrcPathAddPipeline;
        }
        if (this.nrcPathAddPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.nrcPathAddPipeline);
            this.nrcPathAddPipeline = 0L;
            this.nrcPathAddFormat = -1;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, withRtCompositeReads(NRC_PATH_ADD_PS),
            formatOrdinal, new int[]{3, 3}, 0, 0);
        this.nrcPathAddPipeline = handle;
        this.nrcPathAddFormat = handle != 0L ? formatOrdinal : -1;
        return handle;
    }

    /** Linear-light composite for the radiance path (rt_lighting=1, no NRC). */
    private long compositeRadiancePipeline(int formatOrdinal) {
        if (this.compositeRadiancePipeline != 0L
            && this.compositeRadianceFormat == formatOrdinal) {
            return this.compositeRadiancePipeline;
        }
        if (this.compositeRadiancePipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeRadiancePipeline);
            this.compositeRadiancePipeline = 0L;
        }
        if (this.compositeReflectionsPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsPipeline);
            this.compositeReflectionsPipeline = 0L;
        }
        if (this.compositeReflectionsDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsDenoisedPipeline);
            this.compositeReflectionsDenoisedPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, withRtCompositeReads(COMPOSITE_RADIANCE_PS),
            formatOrdinal,
            new int[]{3, 3}, 0, 0);
        this.compositeRadiancePipeline = handle;
        this.compositeRadianceFormat = formatOrdinal;
        return handle;
    }

    private long compositePipeline(int formatOrdinal) {
        if (this.compositePipeline != 0L && this.compositeFormat == formatOrdinal) {
            return this.compositePipeline;
        }
        if (this.compositePipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositePipeline);
            this.compositePipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, withRtCompositeReads(COMPOSITE_PS),
            formatOrdinal,
            new int[]{3, 3}, 0, 0);
        this.compositePipeline = handle;
        this.compositeFormat = formatOrdinal;
        return handle;
    }

    /** Radiance composite pipeline that blends the RT water-reflection buffer. */
    private long compositeRadianceReflectionsPipeline(int formatOrdinal) {
        if (this.compositeRadianceReflectionsPipeline != 0L
                && this.compositeRadianceReflectionsFormat == formatOrdinal) {
            return this.compositeRadianceReflectionsPipeline;
        }
        if (this.compositeRadianceReflectionsPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeRadianceReflectionsPipeline);
            this.compositeRadianceReflectionsPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS,
            withRtCompositeReads(COMPOSITE_RADIANCE_REFLECTIONS_PS),
            formatOrdinal, new int[]{3, 3, 3}, 0, 0);
        this.compositeRadianceReflectionsPipeline = handle;
        this.compositeRadianceReflectionsFormat = formatOrdinal;
        return handle;
    }

    /** Denoised composite pipeline that blends the RT water-reflection buffer. */
    private long compositeReflectionsDenoisedPipeline(int formatOrdinal) {
        if (this.compositeReflectionsDenoisedPipeline != 0L
                && this.compositeReflectionsDenoisedFormat == formatOrdinal) {
            return this.compositeReflectionsDenoisedPipeline;
        }
        if (this.compositeReflectionsDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsDenoisedPipeline);
            this.compositeReflectionsDenoisedPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS,
            withRtCompositeReads(COMPOSITE_REFLECTIONS_DENOISED_PS),
            formatOrdinal, new int[]{3, 3, 3}, 0, 0);
        this.compositeReflectionsDenoisedPipeline = handle;
        this.compositeReflectionsDenoisedFormat = formatOrdinal;
        return handle;
    }

    /** Mask-path composite pipeline that blends the RT water-reflection buffer. */
    private long compositeReflectionsPipeline(int formatOrdinal) {
        if (this.compositeReflectionsPipeline != 0L
                && this.compositeReflectionsFormat == formatOrdinal) {
            return this.compositeReflectionsPipeline;
        }
        if (this.compositeReflectionsPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsPipeline);
            this.compositeReflectionsPipeline = 0L;
        }
        if (this.compositeReflectionsDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsDenoisedPipeline);
            this.compositeReflectionsDenoisedPipeline = 0L;
        }
        long handle = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, withRtCompositeReads(COMPOSITE_REFLECTIONS_PS),
            formatOrdinal,
            new int[]{3, 3, 3}, 0, 0);
        this.compositeReflectionsPipeline = handle;
        this.compositeReflectionsFormat = formatOrdinal;
        return handle;
    }

    // ------------------------------------------------------------------
    // rtx_sky: physical sky replacement
    //
    // One full-screen pass after the world render: read the colour copy + depth,
    // write a second colour copy whose sky pixels are the atmosphere. The
    // composite chain then reads that copy (see execute) so no other pass knows
    // this exists. A failure leaves the vanilla sky and logs once.
    // ------------------------------------------------------------------

    private void ensureSkyTargets(Dx12GpuTexture color, int width, int height) {
        int format = color.getFormat().ordinal();
        if (this.skyCopy != null && this.skyCopyFormat == format
            && this.skyCopy.getWidth(0) == width && this.skyCopy.getHeight(0) == height) {
            return;
        }
        closeSkyTargets();
        this.skyCopy = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_RENDER_ATTACHMENT,
            "rtx-sky colour", color.getFormat(), width, height, 1, 1);
        this.skyCopyView = new Dx12GpuTextureView(this.skyCopy, 0, 1);
        this.skyCopyFormat = format;
        System.err.println(TAG + " rtx_sky target created " + width + "x" + height
            + " fmt=" + color.getFormat());
        System.err.flush();
    }

    private void closeSkyTargets() {
        if (this.skyCopyView != null) {
            this.skyCopyView.close();
            this.skyCopyView = null;
        }
        if (this.skyCopy != null) {
            this.skyCopy.close();
            this.skyCopy = null;
        }
    }

    /** Sky shader with/without the water-mask exclusion (both variants cached). */
    private static String skyShader(boolean excludeWater) {
        String src = SKY_REPLACE_PS;
        if (!excludeWater) {
            src = src.replace("Texture2D<float> WaterMask : register(t2);", "");
            src = src.replace(
                "if (WaterMask.Load(int3((int2)position.xy, 0)) > 0.0) return scene;", "");
        }
        return src;
    }

    private long skyPipeline(int formatOrdinal, boolean excludeWater) {
        int idx = excludeWater ? 1 : 0;
        if (this.skyPipeline[idx] != 0L && this.skyFormat[idx] == formatOrdinal) {
            return this.skyPipeline[idx];
        }
        if (this.skyPipeline[idx] != 0L) {
            Dx12Native.dx12DestroyPipeline(this.skyPipeline[idx]);
            this.skyPipeline[idx] = 0L;
        }
        this.skyPipeline[idx] = Dx12ShaderPackRenderer.createPipeline(
            Dx12ShaderPackRenderer.FULLSCREEN_VS, skyShader(excludeWater), formatOrdinal,
            excludeWater ? new int[]{3, 3, 3} : new int[]{3, 3}, 0, 0);
        this.skyFormat[idx] = formatOrdinal;
        return this.skyPipeline[idx];
    }

    /** Record the sky pass. Returns false (vanilla sky kept) on any problem. */
    private boolean trySkyReplace(long ctx, Dx12GpuTexture color, int width, int height) {
        ensureSkyTargets(color, width, height);
        if (this.skyCopy == null || this.depthTexture == null || this.depthView == null) {
            return false;
        }
        // The frontend's water mask (when this frame binds one) keeps water
        // pixels — translucent, no depth write — from being treated as sky. It is
        // not available every frame, so both shader variants are precompiled and
        // the pass still runs without it.
        Dx12GpuTexture[] wmTex = new Dx12GpuTexture[1];
        Dx12GpuTextureView wmView = waterMaskView(wmTex);
        final boolean excludeWater = wmView != null && wmTex[0] != null;
        long pipeline = skyPipeline(color.getFormat().ordinal(), excludeWater);
        if (pipeline == 0L) {
            return false;
        }
        int slot = uniformSlot();   // writeUniforms already filled this slot this frame
        Dx12Native.dx12BeginRenderPass(ctx, new long[]{this.skyCopy.handle()}, new int[]{0},
            new byte[]{0}, null, 0L, 0, (byte) 0, 0.0, 0, 0, width, height);
        try {
            Dx12Native.dx12SetPipeline(ctx, pipeline, false);
            if (excludeWater) {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.colorCopy,
                        this.colorCopyView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.depthTexture,
                        this.depthView, this.depthTexture.getFormat().ordinal(), 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(wmTex[0], wmView,
                        GpuFormat.R32_FLOAT.ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
            } else {
                Dx12ShaderPackRenderer.pushDescriptors(ctx, List.of(
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.colorCopy,
                        this.colorCopyView, this.compositeFormat, 3),
                    new Dx12ShaderPackRenderer.Dx12TextureRef(this.depthTexture,
                        this.depthView, this.depthTexture.getFormat().ordinal(), 3)),
                    this.uniformBuffer.handle(), slot);
            }
            Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
        } finally {
            Dx12Native.dx12EndRenderPass(ctx);
        }
        this.skyOk++;
        if (this.skyOk == 1) {
            System.err.println(TAG + " rtx_sky first pass ok: " + width + "x" + height
                + " (single-scattering atmosphere, sun disk, stars; waterMask="
                + (excludeWater ? "yes" : "absent"));
            System.err.flush();
        }
        return true;
    }

    // ------------------------------------------------------------------
    // rtx_reflections: RT water reflections (probe phase)
    //
    // The trace pass runs after the colour copy (it samples that copy) and is
    // gated by rtx_reflections=1. This phase only dispatches and reads back the
    // 5-band statistics; the composite blend that consumes the RGBA16F output is
    // the next step, so the shipped image is unchanged even when it is on.
    // ------------------------------------------------------------------

    private void ensureReflectionTargets(int width, int height) {
        if (this.reflectionTex != null && this.reflectionWidth == width
            && this.reflectionHeight == height) {
            return;
        }
        closeReflectionTargets();
        this.reflectionTex = new Dx12GpuTexture(
            GpuTexture.USAGE_TEXTURE_BINDING | USAGE_UAV,
            "rt-reflection", GpuFormat.RGBA16_FLOAT, width, height, 1, 1);
        this.reflectionView = new Dx12GpuTextureView(this.reflectionTex, 0, 1);
        this.reflectionWidth = width;
        this.reflectionHeight = height;
        System.err.println(TAG + " rtx_reflections target created " + width + "x" + height
            + " fmt=RGBA16F_UAV");
        System.err.flush();
    }

    private void closeReflectionTargets() {
        if (this.reflectionView != null) {
            this.reflectionView.close();
            this.reflectionView = null;
        }
        if (this.reflectionTex != null) {
            this.reflectionTex.close();
            this.reflectionTex = null;
        }
        this.reflectionWidth = 0;
        this.reflectionHeight = 0;
        this.reflectionStatsDumped = false;
        this.reflectionStatsFrames = -1;
    }

    private void tryReflections(long ctx, int width, int height, int slot) {
        ensureReflectionTargets(width, height);
        // The water surface comes from our own water TLAS (TRANSLUCENT geometry), not the vanilla
        // water mask — 26.4 only feeds that mask from the boat/feature phase.
        if (!Dx12Native.dx12RtDispatchReflections(ctx, this.depthView.handle(),
                this.reflectionTex.handle(), this.colorCopyView.handle(),
                this.uniformBuffer.handle(), slot, width, height,
                this.uniformCameraX, this.uniformCameraY, this.uniformCameraZ)) {
            this.reflectionFail++;
            return;
        }
        this.reflectionOk++;
        if (this.reflectionOk == 1) {
            System.err.println(TAG + " rtx_reflections first dispatch ok: " + width + "x"
                + height + " (water TLAS primary ray, RGBA16F)");
            System.err.flush();
        }
        maybeDumpReflectionStats();
    }

    /** One-shot 5-band readback, 30 traced frames after the first (diagnostics only). */
    private void maybeDumpReflectionStats() {
        if (this.reflectionStatsDumped) {
            return;
        }
        if (this.reflectionStatsFrames < 0) {
            this.reflectionStatsFrames = this.frameIndex;
        }
        final long since = this.frameIndex - this.reflectionStatsFrames;
        if (since < 60 || (since % 120) != 0) {
            return;
        }
        this.reflectionStatsDumped = true;
        try {
            String summary = Dx12Native.dx12RtReflectionStats(this.reflectionTex.handle(),
                "rt-reflection", "water-pose");
            if (summary != null && !summary.isEmpty()) {
                System.err.println(TAG + " rtx_reflections band stats: " + summary
                    + " cam=(" + this.uniformCameraX + "," + this.uniformCameraY + ","
                    + this.uniformCameraZ + ")");
                System.err.flush();
            }
        } catch (Throwable t) {
            System.err.println(TAG + " rtx_reflections stats failed: " + t);
            System.err.flush();
        }
    }

    private void closeTargets() {
        closeRadianceTargets();
        closeSkyTargets();
        closeReflectionTargets();
        this.radianceStatsCompleted = false;
        this.radianceStatsFrames = -1;
        this.radianceFailLogged = false;
        if (this.denoisedView != null) {
            this.denoisedView.close();
            this.denoisedView = null;
        }
        if (this.denoised != null) {
            this.denoised.close();
            this.denoised = null;
        }
        if (this.visibilityView != null) {
            this.visibilityView.close();
            this.visibilityView = null;
        }
        if (this.visibility != null) {
            this.visibility.close();
            this.visibility = null;
        }
        if (this.colorCopyView != null) {
            this.colorCopyView.close();
            this.colorCopyView = null;
        }
        if (this.colorCopy != null) {
            this.colorCopy.close();
            this.colorCopy = null;
        }
        if (this.depthView != null) {
            this.depthView.close();
            this.depthView = null;
        }
        this.width = 0;
        this.height = 0;
        this.colorHandle = 0L;
        this.depthHandle = 0L;
        this.colorFormat = null;
    }

    /**
     * 释放全部本驱动持有的 GPU 资源。设备重建时用不到它（资源随设备一起销毁），
     * 但功能在运行中被关闭时由 {@link #disableScene()} 调用：关掉之后本驱动连
     * 可见性纹理、颜色副本、uniform 缓冲和合成管线都不留，回到零 RT 资源状态。
     */
    private void invalidate() {
        releaseNrc();
        closeTargets();
        try {
            this.pathTrace.close();
        } catch (Throwable ignored) {
            // Resources may already be gone with the device; close is best-effort.
        }
        if (this.compositePipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositePipeline);
            this.compositePipeline = 0L;
        }
        if (this.compositeDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeDenoisedPipeline);
            this.compositeDenoisedPipeline = 0L;
        }
        if (this.compositeRadiancePipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeRadiancePipeline);
            this.compositeRadiancePipeline = 0L;
        }
        if (this.compositeReflectionsPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsPipeline);
            this.compositeReflectionsPipeline = 0L;
        }
        if (this.compositeReflectionsDenoisedPipeline != 0L) {
            Dx12Native.dx12DestroyPipeline(this.compositeReflectionsDenoisedPipeline);
            this.compositeReflectionsDenoisedPipeline = 0L;
        }
        for (int i = 0; i < this.skyPipeline.length; ++i) {
            if (this.skyPipeline[i] != 0L) {
                Dx12Native.dx12DestroyPipeline(this.skyPipeline[i]);
                this.skyPipeline[i] = 0L;
            }
        }
        this.denoiseConfigured = false;
        this.denoiseFailLogged = false;
        this.denoiseFirstOkLogged = false;
        this.havePrevViewProj = false;
        this.sunConeSent = false;
        // Re-push rt_lighting after an invalidate so a re-enabled scene and the
        // native latch agree again (the latch itself survives until changed).
        this.pushedLightingMode = -1;
        if (this.uniformView != null) {
            try {
                this.uniformView.close();
            } catch (Throwable ignored) {
                // 资源可能已随设备销毁。
            }
            this.uniformView = null;
            this.uniformMapped = null;
        }
        if (this.uniformBuffer != null) {
            try {
                this.uniformBuffer.close();
            } catch (Throwable ignored) {
                // 同上。
            }
            this.uniformBuffer = null;
        }
        this.firstDispatchLogged = false;
    }

    private long failureCount;

    private void noteFailure(String what) {
        long n = ++this.failureCount;
        if (n == 1 || (n % 600) == 0) {
            System.err.println(TAG + " " + what + " (#" + n + ") — frame falls back to plain rendering");
            System.err.flush();
        }
    }
}
