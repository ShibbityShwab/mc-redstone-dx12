package com.xgdt.dx12.dx12;

import com.mojang.blaze3d.pipeline.RenderPipeline;
import com.mojang.blaze3d.pipeline.ShaderSource;
import com.mojang.renderpearl.api.pipeline.CompiledRenderPipeline;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;

/**
 * 26.4 的管线编译入口只给后端 {@code CompiledRenderPipeline.CreateInfo}（已编译好的 SPIR-V +
 * 显式顶点布局），不再像 26.3 那样把 {@code RenderPipeline} + {@code ShaderSource} 交给
 * {@code FrontendGpuDevice.compilePipeline(RenderPipeline, ShaderSource, Executor)}。
 *
 * <p>DirectXmod 的原生管线描述依赖 {@code RenderPipeline} 的绑定组布局/顶点格式/深度状态，
 * 并且要自己把 GLSL 编译成 HLSL（{@link Dx12ShaderCompiler}）。为了保持这条已经验证过的
 * 编译链不变，{@code PipelineBuilderCaptureMixin} 在 vanilla 生成 {@code CreateInfo} 的
 * {@code generateBackendCreateInfo(RenderPipeline, Subpass, ShaderSource)} 入口把三元组按
 * 管线名（{@code pipeline.getLocation().toString()}，即 {@code CreateInfo.name()}）记录下来，
 * 后端在 {@link Dx12Device#compilePipeline} 里按名字取回它。
 *
 * <p>映射只保存少量（~150 条）管线，且在资源重载时会被覆盖。
 */
@Environment(EnvType.CLIENT)
public final class Dx12PipelineSources {
    /** vanilla 生成 CreateInfo 时的三元组。 */
    public record Sources(RenderPipeline pipeline, RenderPassLayout.Subpass subpass,
        ShaderSource shaderSource) {
    }

    private static final ConcurrentHashMap<String, Sources> SOURCES = new ConcurrentHashMap<>();
    /**
     * Exact (CreateInfo identity -> what produced it) map.
     *
     * <p>Why it is needed: 26.4 can compile <b>two different RenderPipeline objects under the same
     * location</b> — {@code terrain_translucent_improved_fog} exists both with and without
     * {@code CHECK_WATER_MASK} (RenderPipelines.TerrainParameters.checkWaterMask). The by-name map
     * above keeps only the last one, so the other variant's {@code compilePipeline(CreateInfo)} call
     * used the wrong {@code RenderPipeline} (wrong shader defines) while the frontend held the other
     * variant's uniform table. That mismatch is what left {@code WaterMaskSampler} unbound.
     * {@code PipelineBuilder.generateBackendCreateInfo} is the only producer of a CreateInfo and the
     * object it returns is the exact one handed to {@code GpuDevice.compilePipeline}, so identity is
     * unambiguous.
     */
    private static final Map<CompiledRenderPipeline.CreateInfo, Sources> BY_CREATE_INFO =
        Collections.synchronizedMap(new IdentityHashMap<>());
    private static volatile ShaderSource lastShaderSource;

    private Dx12PipelineSources() {
    }

    public static void put(RenderPipeline pipeline, RenderPassLayout.Subpass subpass,
        ShaderSource shaderSource) {
        if (pipeline == null || pipeline.getLocation() == null || shaderSource == null) {
            return;
        }
        // 只在管线名冲突时覆盖；正常每帧不会走到这里（编译发生在资源重载）。
        SOURCES.put(pipeline.getLocation().toString(),
            new Sources(pipeline, subpass, shaderSource));
        lastShaderSource = shaderSource;
    }

    /** Exact capture for one {@code CreateInfo} (see {@link #BY_CREATE_INFO}). */
    public static void put(CompiledRenderPipeline.CreateInfo info, RenderPipeline pipeline,
        ShaderSource shaderSource) {
        if (info == null || pipeline == null || shaderSource == null) {
            return;
        }
        Sources sources = new Sources(pipeline, null, shaderSource);
        BY_CREATE_INFO.put(info, sources);
        if (pipeline.getLocation() != null) {
            SOURCES.put(pipeline.getLocation().toString(), sources);
        }
        lastShaderSource = shaderSource;
    }

    public static Sources get(String name) {
        return name == null ? null : SOURCES.get(name);
    }

    /** Exact lookup by the CreateInfo identity the frontend is compiling. */
    public static Sources get(CompiledRenderPipeline.CreateInfo info) {
        return info == null ? null : BY_CREATE_INFO.get(info);
    }

    /** 内部管线（自测/光影包）没有 CreateInfo 时使用的回退 ShaderSource。 */
    public static ShaderSource lastShaderSource() {
        return lastShaderSource;
    }

    public static void clear() {
        SOURCES.clear();
        BY_CREATE_INFO.clear();
        lastShaderSource = null;
    }
}
