package com.xgdt.dx12.mixin;

import com.mojang.blaze3d.pipeline.PipelineBuilder;
import com.mojang.blaze3d.pipeline.RenderPipeline;
import com.mojang.blaze3d.pipeline.ShaderSource;
import com.mojang.renderpearl.api.pipeline.CompiledRenderPipeline;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import com.xgdt.dx12.dx12.Dx12PipelineSources;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/**
 * 26.4 把后端管线编译改成只传 {@code CompiledRenderPipeline.CreateInfo}：vanilla 先在
 * {@code PipelineBuilder.generateBackendCreateInfo(RenderPipeline, Subpass, ShaderSource)} 里
 * 把 GLSL 编译成 SPIR-V，再调 {@code GpuDevice.compilePipeline(CreateInfo)}。
 *
 * <p>DirectXmod 需要原始 {@code RenderPipeline} + {@code ShaderSource}（它走自己的
 * GLSL -&gt; SPIR-V -&gt; HLSL -&gt; DXBC 链，且原生描述符来自 RenderPipeline），所以在
 * 这个方法入口把三元组按管线名记录下来交给 {@link Dx12PipelineSources}。
 * 注入点是纯记录，不改变 vanilla 行为。
 */
@Mixin(PipelineBuilder.class)
public class PipelineBuilderCaptureMixin {
    @Inject(method = "generateBackendCreateInfo", at = @At("HEAD"), remap = false)
    private void dx12_capturePipelineSources(RenderPipeline pipeline,
        RenderPassLayout.Subpass subpass, ShaderSource shaderSource,
        CallbackInfoReturnable<CompiledRenderPipeline.CreateInfo> cir) {
        Dx12PipelineSources.put(pipeline, subpass, shaderSource);
    }

    /**
     * Exact capture at RETURN.
     *
     * <p>26.4 can build two different {@link RenderPipeline} objects for the same location (e.g.
     * {@code terrain_translucent_improved_fog} with and without {@code CHECK_WATER_MASK}), and the
     * HEAD injection above keeps only the last one under the name. The CreateInfo returned here is
     * the object the frontend passes straight to {@code GpuDevice.compilePipeline}, so recording it
     * by identity lets the backend compile the shaders of the variant that is actually being drawn —
     * which is what makes the uniform table and the shader's declared samplers agree.
     */
    @Inject(method = "generateBackendCreateInfo", at = @At("RETURN"), remap = false)
    private void dx12_captureCreateInfo(RenderPipeline pipeline,
        RenderPassLayout.Subpass subpass, ShaderSource shaderSource,
        CallbackInfoReturnable<CompiledRenderPipeline.CreateInfo> cir) {
        CompiledRenderPipeline.CreateInfo info = cir.getReturnValue();
        if (info != null) {
            Dx12PipelineSources.put(info, pipeline, shaderSource);
        }
    }
}
