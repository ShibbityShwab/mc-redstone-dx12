package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.pipeline.BindGroupLayout;
import com.mojang.renderpearl.api.pipeline.CompiledRenderPipeline;
import com.mojang.blaze3d.pipeline.RenderPipeline;
import com.mojang.renderpearl.api.pipeline.UniformType;
import com.mojang.renderpearl.backend.api.BackendRenderPipeline;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * DX12 编译后的渲染管线：持有一条 {@link RenderPipeline} 对应的原生
 * {@code Dx12Pipeline*}（已含 D3DCompile 字节码 + root signature + PSO）。
 * 由 {@link Dx12Device#precompilePipeline} 创建，{@link Dx12Device#clearPipelineCache}
 * 统一销毁。
 *
 * bindings 不再在编译期固化，而是由 {@link #buildBindings()} 从
 * {@link RenderPipeline#getBindGroupLayouts()} + shader modules 动态推导，
 * 与官方 Blaze3D 的 BindGroupLayout 体系保持一致。
 */
@Environment(EnvType.CLIENT)
public final class Dx12CompiledRenderPipeline implements CompiledRenderPipeline, BackendRenderPipeline {
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");
    private final RenderPipeline info;
    private long handle;                       // native Dx12Pipeline*; zeroed by close()
    private final Dx12IntermediaryShaderModule vertexShader;  // 用于 buildBindings() 推导
    private final Dx12IntermediaryShaderModule fragmentShader; // 用于 buildBindings() 推导
    private final String vertexHlsl;
    private final String fragmentHlsl;
    /** 26.4: attachment formats per colour slot, captured from the render pass layout. */
    private final List<com.mojang.renderpearl.api.GpuFormat> colorFormats;
    /** True for the offscreen-GUI Y-flip variant (see Dx12ShaderCompiler.injectVertexYFlip). */
    private final boolean flipY;
    /**
     * 26.4: uniform names in the exact index order {@code FrontendRenderPass} uses. The frontend
     * builds its name-to-index map from {@code CompiledRenderPipeline.CreateInfo.uniforms()}, which
     * is not guaranteed to match {@code BindGroupLayout.flattenUniforms()} order.
     *
     * <p>This is per-CreateInfo data, but one compiled pipeline object is cached per
     * {@link RenderPipeline}, and a name can be compiled more than once with different uniform
     * sets (26.4 builds {@code terrain_translucent_improved_fog} both with and without
     * {@code CHECK_WATER_MASK}, for instance). The table is therefore the UNION of every CreateInfo
     * seen for this object: see {@link #mergeUniformNames(List)}. Holding only the first table was
     * the water bug — {@code setUniform(9)} for {@code WaterMaskSampler} hit a 9-entry table and
     * was dropped, so the sampler fell back to the block atlas.
     */
    private volatile List<String> uniformNames;
    /** P59：bindings 在管线生命周期内恒定，缓存以避免每帧重复构建（含 stream/集合分配）。 */
    private volatile List<Dx12BindGroupEntry> cachedBindings;

    public Dx12CompiledRenderPipeline(RenderPipeline info, long handle,
        Dx12IntermediaryShaderModule vertexShader,
        Dx12IntermediaryShaderModule fragmentShader,
        String vertexHlsl, String fragmentHlsl,
        List<com.mojang.renderpearl.api.GpuFormat> colorFormats, boolean flipY,
        List<String> uniformNames) {
        this.info = info;
        this.handle = handle;
        this.vertexShader = vertexShader;
        this.fragmentShader = fragmentShader;
        this.vertexHlsl = vertexHlsl;
        this.fragmentHlsl = fragmentHlsl;
        this.colorFormats = colorFormats == null ? List.of() : List.copyOf(colorFormats);
        this.flipY = flipY;
        // NOTE: List.copyOf() rejects nulls; a binding-indexed table may legitimately have holes
        // (an index the frontend never assigned), so copy with nulls preserved.
        this.uniformNames = uniformNames == null ? List.of()
            : Collections.unmodifiableList(new ArrayList<>(uniformNames));
    }

    /** 26.4: uniform names indexed exactly like {@code FrontendRenderPass.setUniform(int, ...)}. */
    public List<String> uniformNamesByBinding() {
        return this.uniformNames;
    }

    /**
     * Widen the binding-indexed name table with another {@code CreateInfo}'s table for the same
     * pipeline location. Bindings are assigned by the frontend in first-seen descriptor order, so a
     * variant that declares one extra sampler (26.4's {@code WaterMaskSampler}) simply appends to
     * the table; the overlap must agree.
     *
     * @return true when the table actually grew
     */
    public synchronized boolean mergeUniformNames(List<String> incoming) {
        if (incoming == null || incoming.isEmpty()) {
            return false;
        }
        List<String> current = this.uniformNames;
        int size = Math.max(current.size(), incoming.size());
        List<String> merged = new ArrayList<>(size);
        boolean grew = false;
        boolean conflict = false;
        for (int i = 0; i < size; i++) {
            String a = i < current.size() ? current.get(i) : null;
            String b = i < incoming.size() ? incoming.get(i) : null;
            String pick;
            if (a != null && b != null && !a.equals(b)) {
                // The frontend would then be able to hand index i two different names, which the
                // backend cannot resolve. Take the newer table (it is the one in use) but say so
                // once, because it means the binding scheme itself is unstable.
                conflict = true;
                pick = b;
            } else {
                pick = b != null ? b : a;
            }
            merged.add(pick);
            if (i >= current.size() || (current.get(i) == null && pick != null)) {
                grew |= pick != null;
            }
        }
        if (!grew) {
            return false;
        }
        this.uniformNames = Collections.unmodifiableList(merged);
        if (conflict) {
            LOGGER.error("[dx12-java] uniform binding table for {} has CONFLICTING names at the "
                + "same binding index; the newest table wins. Old={} New={}",
                this.info.getLocation(), current, incoming);
        }
        LOGGER.info("[dx12-java] uniform table for {} widened to {} entries: {}",
            this.info.getLocation(), merged.size(), merged);
        return true;
    }

    /** 26.4: whether this is the offscreen-GUI Y-flip variant of the pipeline. */
    public boolean isFlipY() {
        return this.flipY;
    }

    /** 26.4: per-colour-slot attachment formats used to build the native PSO. */
    public List<com.mojang.renderpearl.api.GpuFormat> colorFormats() {
        return this.colorFormats;
    }

    public RenderPipeline info() {
        return this.info;
    }

    public long handle() {
        return this.handle;
    }

    /**
     * 从 pipeline info 的 BindGroupLayout + shader modules 动态推导绑定条目列表，
     * 逻辑镜像 {@link Dx12ShaderCompiler#addToBindGroup}。
     */
    public List<Dx12BindGroupEntry> buildBindings() {
        List<Dx12BindGroupEntry> cached = this.cachedBindings;
        if (cached != null) {
            return cached;
        }
        List<BindGroupLayout.UniformDescription> allUniforms =
            BindGroupLayout.flattenUniforms(this.info.getBindGroupLayouts());
        List<String> allSamplers = flattenSamplers(this.info.getBindGroupLayouts());
        Set<String> allNames = new HashSet<>();
        allUniforms.forEach(u -> allNames.add(u.name()));
        allNames.addAll(allSamplers);

        List<Dx12BindGroupEntry> entries = new ArrayList<>();
        Set<String> seen = new HashSet<>();
        for (Dx12IntermediaryShaderModule shader : List.of(vertexShader, fragmentShader)) {
            for (Dx12IntermediaryShaderModule.SpvUniformBuffer buf : shader.uniformBuffers()) {
                String name = buf.name();
                if (!allNames.contains(name) || !seen.add(name)) continue;
                entries.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER, name, null));
            }
            for (Dx12IntermediaryShaderModule.SpvSampler sampler : shader.samplers()) {
                String name = sampler.name();
                if (!allNames.contains(name) || !seen.add(name)) continue;
                BindGroupLayout.UniformDescription utbDesc = allUniforms.stream()
                    .filter(d -> d.name().equals(name)).findFirst().orElse(null);
                if (utbDesc != null && utbDesc.type() == UniformType.TEXEL_BUFFER) {
                    entries.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.TEXEL_BUFFER, name,
                        utbDesc.gpuFormat()));
                } else {
                    entries.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.SAMPLED_IMAGE, name, null));
                }
            }
        }
        List<Dx12BindGroupEntry> result = List.copyOf(entries);
        this.cachedBindings = result;
        return result;
    }

    /**
     * 26.3 removed BindGroupLayout.flattenSamplers; sampled textures are simply
     * the COMBINED_IMAGE_SAMPLER uniforms of the flattened layouts.
     */
    public static List<String> flattenSamplers(List<BindGroupLayout> layouts) {
        List<String> names = new ArrayList<>();
        for (BindGroupLayout.UniformDescription description : BindGroupLayout.flattenUniforms(layouts)) {
            if (description.type() == UniformType.COMBINED_IMAGE_SAMPLER) {
                names.add(description.name());
            }
        }
        return names;
    }

    /** Not part of the 26.3 CompiledRenderPipeline contract any more; kept for callers. */
    public boolean isValid() {
        return this.handle != 0;
    }

    @Override
    public boolean isClosed() {
        return this.handle == 0;
    }

    @Override
    public void close() {
        // Zero the handle BEFORE destroying the native object: `isClosed()` is `handle == 0`, so
        // without this a second close() double-freed the native pipeline (DX12-JAVA-AUDIT §2.22).
        long h = this.handle;
        if (h != 0) {
            this.handle = 0;
            Dx12Native.dx12DestroyPipeline(h);
        }
    }
}
