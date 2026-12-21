package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.pipeline.IndexType;
import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.blaze3d.pipeline.RenderPipeline;
import com.mojang.renderpearl.api.commands.GpuQueryPool;
import com.mojang.renderpearl.api.commands.RenderPass;
import com.mojang.renderpearl.api.commands.RenderPass.RenderArea;
import com.mojang.renderpearl.backend.api.BackendRenderPipeline;
import com.mojang.renderpearl.backend.api.RenderPassBackend;
import com.mojang.renderpearl.api.textures.GpuSampler;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import com.mojang.renderpearl.util.TextureViewAndSampler;
import java.nio.ByteBuffer;
import java.nio.IntBuffer;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.BiConsumer;
import java.util.function.Supplier;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import org.jspecify.annotations.Nullable;
import org.lwjgl.PointerBuffer;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * D3D12 render pass backend（P6 draw 全链路）。
 *
 * 镜像官方 {@code VulkanRenderPass}：uniform/texture 暂存在本类 map 中，draw
 * 前按需 push 到原生瞬时描述符堆（{@link #pushDescriptors()}）；setPipeline
 * 绑定 withDepth/withoutDepth PSO；顶点/索引缓冲与 draw 命令直接下发 native。
 */
@Environment(EnvType.CLIENT)
public class Dx12RenderPassBackend implements RenderPassBackend {
    private static final java.util.concurrent.atomic.AtomicBoolean PUSH_CONSTANTS_UNSUPPORTED =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean UNIFORM_WITHOUT_PIPELINE =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender");

    private static final int USAGE_VERTEX = 0x20;
    private static final int USAGE_INDEX = 0x40;
    private static final int USAGE_UNIFORM = 0x80;
    private static final int USAGE_UNIFORM_TEXEL_BUFFER = 0x100;

    /** DEBUG: true 时强制所有 pass 使用 withoutDepth PSO（禁用深度测试/写入），用于排查黑屏是否由深度问题导致。 */
    private static final boolean DEBUG_DISABLE_DEPTH_TEST = false;

    /**
     * Env-gated diagnostics. Hoisted to class init: {@code System.getenv} on a per-pipeline /
     * per-indirect-draw path is a validated map lookup + String hashing that the JIT cannot fold
     * (DX12-JAVA-AUDIT §2.22).
     */
    private static final boolean DIAG_NODEPTH = "1".equals(System.getenv("DX12_DIAG_NODEPTH"));
    private static final boolean DIAG_ARGS = "1".equals(System.getenv("DX12_DIAG_ARGS"));

    private final @Nullable Dx12Device device;
    private final long ctx;
    /** The encoder owns the native command list and records the per-subpass native begins. */
    private final @Nullable Dx12CommandEncoderBackend encoder;
    /** Pure policy for this descriptor's attachment/subpass mapping and clear-on-first-use. */
    private final Dx12RenderPassPlan plan;
    private final @Nullable RenderArea renderArea;
    private final int outputWidth;
    private final int outputHeight;
    /** Depth attachment of the ACTIVE subpass; may change on {@link #nextSubpass()}. */
    private boolean hasDepth;
    /** P27：本 pass 的 color[0] 纹理 native handle（用于图集合成后 dump 验证）。 */
    private final long colorTargetHandle;
    /** P31：是否使用 shader Y-flip 变体管线（GUI 离屏 pass，由 CommandEncoder 根据 texture usage 判断）。 */
    private final boolean flipY;
    /**
     * True when {@link Dx12CommandEncoderBackend} refused this layout (input attachments,
     * same-subpass feedback, or an unused colour hole). Every binding/draw is a no-op and no native
     * pass is open, so subpass-0 attachments can never receive the wrong stage's draws.
     */
    private final boolean refused;
    private int scissorX;
    private int scissorY;
    private int scissorWidth;
    private int scissorHeight;
    private int pushedDebugGroups = 0;

    private @Nullable Dx12CompiledRenderPipeline pipeline;
    private boolean anyDescriptorDirty = false;
    private final Map<String, GpuBufferSlice> uniforms = new HashMap<>();
    /**
     * Sampler bindings. The value is the frontend's OWN
     * {@code com.mojang.renderpearl.util.TextureViewAndSampler} record, not a copy: the frontend
     * allocates that record once per sampled-texture bind (it has to pass the value through
     * {@code setUniform(int, Object)}), so re-wrapping it here allocated a second record on every
     * texture bind of every draw. We cannot remove the frontend's allocation, only ours.
     */
    private final Map<String, TextureViewAndSampler> textures =
        new HashMap<>();
    /** P22：帧计数，用于每帧打印一次 DynamicTransforms offset 诊断（确认 ring buffer rotate 生效）。 */
    private int frameCount = 0;

    // -----------------------------------------------------------------------
    // Indexed batch (ABI v2 `dx12DrawIndexedBatch`)
    //
    // The 26.4 terrain stream (ChunkSectionsToRender$DrawSeparate.render -> frontend replay)
    // issues one drawIndexed per section and changes exactly one root CBV ("ChunkSection")
    // before each. A single ExecuteIndirect cannot vary a root CBV between records, so the
    // batch is a *native* loop: the caller pushes the non-varying state once and the native
    // side sets the per-draw CBV + records DrawIndexedInstanced for each entry. That removes
    // the per-draw JNI pair without changing the GPU draw count or dropping the per-chunk
    // transform that the 26.3 indirect path lost.
    // -----------------------------------------------------------------------
    private static final int BATCH_CAPACITY = Dx12MultiDrawIndexedArgs.MAX_BATCH_DRAWS;
    /** `DX12_TERRAIN_BATCH=0` disables the indexed batch (serial v1 path). */
    private static final boolean TERRAIN_BATCH_ENABLED =
        !"0".equals(System.getenv("DX12_TERRAIN_BATCH"));
    /** Set once when the DLL has no ABI v2 symbol or the native batch rejects a call. */
    private static final java.util.concurrent.atomic.AtomicBoolean sBatchUnavailable =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean sBatchFallbackLogged =
        new java.util.concurrent.atomic.AtomicBoolean();
    private int batchCount = 0;
    private @Nullable Dx12CompiledRenderPipeline batchPipeline;
    private int batchCbvIndex = Dx12MultiDrawIndexedArgs.NO_CBV;
    /** Pipeline whose {@code ChunkSection} index {@link #cachedCbvIndex} was computed for. */
    private @Nullable Dx12CompiledRenderPipeline cachedCbvPipeline;
    private int cachedCbvIndex = Dx12MultiDrawIndexedArgs.NO_CBV;
    private final long[] batchCbvBuffers = new long[BATCH_CAPACITY];
    private final long[] batchCbvOffsets = new long[BATCH_CAPACITY];
    private final int[] batchIndexCounts = new int[BATCH_CAPACITY];
    private final int[] batchFirstIndices = new int[BATCH_CAPACITY];
    private final int[] batchBaseVertices = new int[BATCH_CAPACITY];
    private final GpuBufferSlice[] batchCbvSlices = new GpuBufferSlice[BATCH_CAPACITY];
    /** Empty arrays for `multiDrawIndexed` batches (no per-draw CBV). */
    private static final long[] NO_LONGS = new long[0];

    /**
     * Reusable scratch arrays for {@link #pushDescriptors()} (DX12-JAVA-AUDIT §2.1).
     * They are grown, never reallocated per draw: the previous code allocated six arrays on
     * every draw (~7k draws/frame in-world → 42k arrays/frame of young-gen garbage). A render
     * pass backend is created per render pass and is not used from two threads at once, so
     * sharing them across the draws of one pass is safe.
     */
    private int[] pushTypes = new int[8];
    private long[] pushBuffers = new long[8];
    private long[] pushOffsets = new long[8];
    private long[] pushLengths = new long[8];
    private int[] pushTexelFormats = new int[8];
    private long[] pushViews = new long[8];

    /**
     * Adapter from {@link RenderPass.UniformUploader} to this backend's uniform setters. Built
     * once per pass, not once per draw: {@code drawMultipleIndexed()} used to allocate a fresh
     * anonymous instance for every draw in the batch.
     */
    private final RenderPass.UniformUploader uniformUploader = new RenderPass.UniformUploader() {
        @Override
        public void setUniform(String name, GpuBufferSlice value) {
            Dx12RenderPassBackend.this.setUniform(name, value);
        }

        @Override
        public void pushConstants(ByteBuffer data) {
            Dx12RenderPassBackend.this.pushConstants(data);
        }
    };

    Dx12RenderPassBackend(@Nullable Dx12Device device, long ctx,
        @Nullable Dx12CommandEncoderBackend encoder, Dx12RenderPassPlan plan,
        @Nullable RenderArea renderArea, int outputWidth, int outputHeight,
        boolean hasDepth, long colorTargetHandle, boolean flipY, boolean refused) {
        this.device = device;
        this.ctx = ctx;
        this.encoder = encoder;
        this.plan = plan;
        this.renderArea = renderArea;
        this.outputWidth = outputWidth;
        this.outputHeight = outputHeight;
        this.hasDepth = hasDepth;
        this.colorTargetHandle = colorTargetHandle;
        this.flipY = flipY;
        this.refused = refused;
        // dx12BeginRenderPass leaves the scissor at the render area (raw top-left coordinates); a
        // subpass transition re-begins the pass, so remember exactly what was last applied.
        this.scissorX = renderArea == null ? 0 : renderArea.x();
        this.scissorY = renderArea == null ? 0 : renderArea.y();
        this.scissorWidth = renderArea == null ? outputWidth : renderArea.width();
        this.scissorHeight = renderArea == null ? outputHeight : renderArea.height();
    }

    /** P27：当前管线的 location 字符串（如 minecraft:pipeline/animate_sprite_blit）。 */
    @Nullable
    public String pipelineLocation() {
        Dx12CompiledRenderPipeline p = this.pipeline;
        if (p == null || p.info() == null || p.info().getLocation() == null) {
            return null;
        }
        return p.info().getLocation().toString();
    }

    /**
     * The additive {@code dx12GpuTimingScope} selector for this backend pass, or {@code 0} when
     * timing is off, the layout was refused, or the descriptor label is outside the bounded
     * world-raster set. The selector is computed from the pass label, so a subpass re-begin
     * closes and re-opens exactly the same scope.
     *
     * <p>Covered labels: the 26.4 main world pass ({@code Main}/{@code Solid}) and the separate
     * world frame-graph passes {@code Sky}, {@code Clouds}, {@code Water mask}, {@code Outline},
     * {@code See through features}, {@code Always on top features} and
     * {@code Integrate always on top depth}. Shader-pack, RT, GUI, HUD, LOD and the refused OIT
     * scene-format pass stay at {@code 0}.
     */
    int timingScope() {
        if (!Dx12CommandEncoderBackend.renderPassTimingScopeRequested() || this.refused) {
            return 0;
        }
        return Dx12CommandEncoderBackend.timingScopeForPassLabel(this.plan.label());
    }

    /** P27：本 pass 的 color[0] 纹理 native handle。 */
    public long colorTargetHandle() {
        return this.colorTargetHandle;
    }

    /** P27：本 pass 的渲染输出尺寸（用于 dump tag 区分不同图集）。 */
    public int outputWidth() {
        return this.outputWidth;
    }

    public int outputHeight() {
        return this.outputHeight;
    }

    /** P27：本 pass 的 renderArea 目标区域（图集 blit 时为 sprite 在图集中的位置）。 */
    public int areaX() {
        return this.renderArea != null ? this.renderArea.x() : 0;
    }

    public int areaY() {
        return this.renderArea != null ? this.renderArea.y() : 0;
    }

    public int areaWidth() {
        return this.renderArea != null ? this.renderArea.width() : this.outputWidth;
    }

    public int areaHeight() {
        return this.renderArea != null ? this.renderArea.height() : this.outputHeight;
    }

    @Override
    public void pushDebugGroup(Supplier<String> label) {
        this.pushedDebugGroups++;
    }

    @Override
    public void popDebugGroup() {
        this.pushedDebugGroups--;
    }

    /** Warn-once latches for {@link #setViewport} / {@link #nextSubpass} misuse. */
    private static final java.util.concurrent.atomic.AtomicBoolean sViewportInvalidWarned =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean sViewportSubRectWarned =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean sSubpassOverrunWarned =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean sScissorReapplyWarned =
        new java.util.concurrent.atomic.AtomicBoolean();
    /** Requested viewport values (kept for diagnostics; the raster viewport is the attachment). */
    static long gViewportRequests = 0L;
    static long gViewportRefusals = 0L;

    /**
     * 26.4 added {@code RenderPassBackend#setViewport}. A real sub-rectangle raster viewport needs
     * {@code RSSetViewports} on the command list; ABI v1 exposes no viewport setter (only
     * {@code dx12BeginRenderPass}, whose contract is viewport = full attachment, and
     * {@code dx12SetScissor}). Adding {@code dx12SetViewport} would be an additive ABI v2 export,
     * which this change deliberately does not take.
     *
     * <p>Vanilla 26.4 has <b>zero</b> {@code setViewport} call sites (verified by scanning the
     * client jar for the name: only {@code RenderPass}/{@code FrontendRenderPass}/the GL+Vulkan
     * backends reference it), so the shipped path is unaffected. A mod that requests the full
     * attachment (already the default) is accepted silently; any other rect is counted and reported
     * once rather than silently producing the wrong raster scale.
     */
    @Override
    public void setViewport(int x, int y, int width, int height) {
        this.flushIndexedBatch();
        ++gViewportRequests;
        if (width <= 0 || height <= 0) {
            if (sViewportInvalidWarned.compareAndSet(false, true)) {
                System.err.println("[dx12-java] setViewport(" + x + "," + y + " " + width + "x"
                    + height + ") rejected: width/height must be positive; viewport stays 0,0 "
                    + this.outputWidth + "x" + this.outputHeight);
                System.err.flush();
            }
            return;
        }
        if (x == 0 && y == 0 && width == this.outputWidth && height == this.outputHeight) {
            // This is already the raster viewport dx12BeginRenderPass sets.
            return;
        }
        ++gViewportRefusals;
        if (sViewportSubRectWarned.compareAndSet(false, true)) {
            System.err.println("[dx12-java] setViewport(" + x + "," + y + " " + width + "x" + height
                + ") cannot be applied: the D3D12 backend has no viewport setter in ABI v1 and "
                + "dx12BeginRenderPass defines viewport = the full attachment ("
                + this.outputWidth + "x" + this.outputHeight + "). Raster stays full-attachment; "
                + "a sub-rectangle caller would get the wrong scale. This needs an additive "
                + "dx12SetViewport export (ABI v2, owner decision). 26.4 vanilla never calls "
                + "this method (0 call sites in the client jar).");
            System.err.flush();
        }
    }

    /**
     * 26.4 added {@code nextSubpass()}. D3D12 has no subpass concept, so the emulation ends the
     * current native pass and re-begins it with the next subpass's attachment set; render-target
     * contents survive that pair and the end/begin barriers order the writes. The plan owns which
     * attachment is colour/depth for each subpass and applies each clear value exactly once, at its
     * attachment's first colour/depth use.
     */
    @Override
    public void nextSubpass() {
        this.flushIndexedBatch();
        if (this.refused) {
            // No native pass was opened for a refused layout; keep the plan's index in sync with
            // the frontend's expectation but record nothing.
            this.plan.advance();
            return;
        }
        Dx12CommandEncoderBackend target = this.encoder;
        if (target == null) {
            if (sSubpassOverrunWarned.compareAndSet(false, true)) {
                LOGGER.warn("nextSubpass() on a pass without an owning encoder; the native pass "
                    + "cannot be re-begun and later draws would use the previous subpass targets");
            }
            return;
        }
        if (!this.plan.advance()) {
            if (sSubpassOverrunWarned.compareAndSet(false, true)) {
                LOGGER.warn("nextSubpass() past the last subpass of '{}'; ignoring (the frontend's "
                    + "close() only advances to the last subpass)", this.plan.layout().name());
            }
            return;
        }
        // The frontend clears boundPipeline before calling us; mirror that so a pipeline compiled
        // for the previous subpass cannot be reused, and drop the descriptor state that belonged
        // to it. The frontend re-applies every uniform it holds after the next setPipeline.
        this.pipeline = null;
        this.anyDescriptorDirty = true;
        this.uniforms.clear();
        this.textures.clear();
        this.hasDepth = this.plan.hasDepthAt(this.plan.currentSubpassIndex());
        int timingScope = this.timingScope();
        if (timingScope != 0) {
            target.endRenderPassTimingScope(timingScope);
        }
        Dx12Native.dx12EndRenderPass(this.ctx);
        target.beginSubpassNative(this.plan);
        this.applyCurrentScissor();
        final long transitions = Dx12CommandEncoderBackend.gSubpassTransitions++;
        if (Dx12Native.LOG_VERBOSE || transitions < 8) {
            System.err.println("[dx12-java] nextSubpass -> " + this.plan.describeSubpass()
                + " (native pass ended and re-begun; D3D12 has no subpasses)");
            System.err.flush();
        }
    }

    /** Re-apply the last scissor after a subpass re-begin (the pass begin resets it to the area). */
    private void applyCurrentScissor() {
        if (!Dx12Native.dx12SetScissor(this.ctx, this.scissorX, this.scissorY,
                this.scissorWidth, this.scissorHeight)
            && sScissorReapplyWarned.compareAndSet(false, true)) {
            LOGGER.warn("dx12SetScissor({} {} {} {}) was rejected after a subpass transition; the "
                + "new subpass uses the render area as its scissor",
                this.scissorX, this.scissorY, this.scissorWidth, this.scissorHeight);
        }
    }

    @Override
    public void writeTimestamp(GpuQueryPool pool, int index) {
        this.flushIndexedBatch();
        Dx12Native.dx12WriteTimestamp(this.ctx,
            ((Dx12GpuQueryPool) pool).nativeHandle(), index);
    }

    // -----------------------------------------------------------------------
    // Pipeline + descriptors
    // -----------------------------------------------------------------------

    /**
     * 26.3 backend entry point: the frontend hands over an already compiled pipeline.
     * {@link Dx12CompiledRenderPipeline} implements both {@code CompiledRenderPipeline} and
     * {@code BackendRenderPipeline}, so this is a straight cast.
     */
    @Override
    public void setPipeline(BackendRenderPipeline backendPipeline) {
        if (!(backendPipeline instanceof Dx12CompiledRenderPipeline compiled)) {
            throw new IllegalArgumentException("Dx12RenderPassBackend requires a "
                + "Dx12CompiledRenderPipeline, got " + backendPipeline);
        }
        this.applyPipeline(compiled);
    }

    /** DirectXmod-internal entry point (shader pack renderer): resolve then apply. */
    public void setPipeline(RenderPipeline pipeline) {
        Dx12Device device = this.device;
        if (device == null) {
            throw new IllegalStateException("No D3D12 device bound to this render pass");
        }
        this.applyPipeline(device.getOrCompilePipeline(pipeline, this.flipY));
    }

    private void applyPipeline(Dx12CompiledRenderPipeline compiled) {
        this.flushIndexedBatch();
        if (this.refused) {
            // The encoder refused this layout (see Dx12CommandEncoderBackend.refusalReason). Every
            // draw is a no-op; do not let the frontend's pipeline handle leak into native state.
            this.pipeline = null;
            return;
        }
        // 26.4 hands us the already-compiled pipeline for the normal variant. Offscreen GUI
        // atlas/PIP passes need the Y-flip variant (26.3 resolved this inside setPipeline via
        // getOrCompilePipeline(pipeline, flipY)); rebuild it on demand from the same info so the
        // shader Y-flip + cull-disable injection keeps working.
        if (this.flipY && compiled != null && !compiled.isFlipY() && this.device != null) {
            // Pass the exact binding-indexed table along: the flipY variant's uniforms are
            // addressed by the same indices as its base, and a positional fallback table would
            // resolve them to the wrong names.
            Dx12CompiledRenderPipeline flipped = this.device.getOrCompilePipeline(compiled.info(),
                true, compiled.uniformNamesByBinding());
            if (flipped != null && flipped.isValid()) {
                compiled = flipped;
            }
        }
        if (compiled == null || !compiled.isValid()) {
            // The null check must come first: `compiled.info()` on a null pipeline was a latent
            // NPE one line above the guard that was supposed to catch it (DX12-JAVA-AUDIT §2.22).
            System.err.println("[dx12-java] pipeline "
                    + (compiled == null ? "<null>" : compiled.info().getLocation())
                    + " is not valid (shader compilation failed); skipping this pass");
            this.pipeline = null;
            return;
        }
        RenderPipeline pipeline = compiled.info();
        this.pipeline = compiled;
        this.anyDescriptorDirty = true;
        // P22：desc.hasDepth 来自渲染 pass（是否有 depth attachment），但 PSO 变体选择
        // 应基于管线本身是否有 DepthStencilState。GUI 管线没有 depthStencilState，
        // 即使 pass 有 depth attachment 也不该启用深度测试（否则 withDepth PSO 的
        // GREATER_EQUAL 测试会丢弃所有 fragment → 黑屏）。
        boolean pipelineHasDepth = compiled.info().getDepthStencilState() != null;
        boolean useDepth = this.hasDepth && pipelineHasDepth;
        // Temporary diagnostic: DX12_DIAG_NODEPTH=1 forces the depthless PSO variant so a
        // depth-state bug surfaces as otherwise-missing terrain becoming visible.
        if (DIAG_NODEPTH) {
            useDepth = false;
        }
        boolean ok = Dx12Native.dx12SetPipeline(this.ctx, compiled.handle(), useDepth);
        // P29：诊断打印仅在 DX12_LOG_VERBOSE=1 时输出，避免每帧同步 I/O。
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] setPipeline: " + pipeline.getLocation()
                    + " pso=" + Long.toHexString(compiled.handle())
                    + " passHasDepth=" + this.hasDepth + " pipelineHasDepth=" + pipelineHasDepth
                    + " useDepth=" + useDepth + " ok=" + ok);
        }
        if (!ok && this.hasDepth) {
            // A pass whose depth attachment disagrees with the pipeline's depth state lands here
            // (texture-atlas animation is one). Try the other PSO variant before giving up.
            boolean alternate = !useDepth;
            ok = Dx12Native.dx12SetPipeline(this.ctx, compiled.handle(), alternate);
            if (ok && Dx12Native.LOG_VERBOSE) {
                System.err.println("[dx12-java] setPipeline: " + pipeline.getLocation()
                        + " recovered with useDepth=" + alternate);
            }
        }
        if (!ok) {
            // Never let a single unsupported pass kill the client: skip its draws instead.
            System.err.println("[dx12-java] setPipeline failed for " + pipeline.getLocation()
                    + " (passHasDepth=" + this.hasDepth + ", pipelineHasDepth=" + pipelineHasDepth
                    + "); skipping this pass");
            this.pipeline = null;
            return;
        }
    }

    public void bindTexture(String name, @Nullable GpuTextureView textureView,
        @Nullable GpuSampler sampler) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        if (textureView == null || sampler == null) {
            if (textureView != null || sampler != null) {
                throw new IllegalArgumentException("Both texture and sampler must be null or non-null");
            }
            this.textures.remove(name);
            return;
        }
        // External callers pay one record here; the hot path (the frontend's
        // setUniform(int, Object)) reuses the record the frontend already built.
        this.textures.put(name, new TextureViewAndSampler(
            textureView, sampler));
        ++sTextureBinds;
        ++sTexturePairAllocations;
        this.anyDescriptorDirty = true;
        // 26.4 binds the water mask through THIS name-based overload
        // (LevelRenderer: renderPass.setUniform("WaterMaskSampler", waterMask
        // colour view, sampler)), not through setUniform(int, Object). Without
        // this hook the RT driver never learns the mask texture, so both the
        // G-buffer water material and rtx_reflections saw "water=absent" at every
        // pose (measured 2026-12-11).
        noteWaterMaskIfBound(name, textureView);
    }

    /**
     * Hand the frontend water mask to the RT driver (G-buffer material 2 +
     * rtx_reflections), whichever binding path delivered it, and print the
     * one-shot proof line with the mask's real format/size.
     */
    private static void noteWaterMaskIfBound(String name, GpuTextureView view) {
        if (!"WaterMaskSampler".equals(name)) {
            return;
        }
        if (view instanceof Dx12GpuTextureView wmView
            && wmView.texture() instanceof Dx12GpuTexture wmTex) {
            Dx12RtShadowDriver.noteWaterMask(wmTex);
        }
        if (sWaterMaskBindLogged.compareAndSet(false, true)) {
            Dx12GpuTextureView dx = view instanceof Dx12GpuTextureView v ? v : null;
            GpuTexture tex = dx == null ? null : dx.texture();
            System.err.println("[dx12-java] WaterMaskSampler RESOLVED (name-based bind)"
                + " -> view=0x" + (dx == null ? "?" : Long.toHexString(dx.handle()))
                + (tex == null ? "" : " fmt=" + tex.getFormat() + " "
                    + tex.getWidth(0) + "x" + tex.getHeight(0))
                + " (water mask from LevelTargetBundle.waterMask)");
            System.err.flush();
        }
    }

    /** Store the frontend's own pair: no per-bind allocation on the hot path. */
    private void putTexture(String name,
        TextureViewAndSampler pair) {
        TextureViewAndSampler previous = this.textures.put(name, pair);
        ++sTextureBinds;
        // Re-binding the exact same view+sampler pair does not change any descriptor: skip the
        // dirty flag so an unchanged state does not force another dx12PushDescriptors call.
        if (!pair.equals(previous)) {
            this.anyDescriptorDirty = true;
        }
    }

    public void setUniform(String name, GpuBuffer value) {
        if (this.refused) {
            return;
        }
        if (!"ChunkSection".equals(name)) {
            this.flushIndexedBatch();
        }
        // Avoid GpuBuffer.slice()'s per-bind record when the same buffer is already bound in
        // full under this name. The descriptor would point at the identical buffer/offset/length.
        GpuBufferSlice previous = this.uniforms.get(name);
        if (previous != null && previous.buffer() == value
            && previous.offset() == 0L && previous.length() == value.size()) {
            return;
        }
        this.uniforms.put(name, value.slice());
        this.anyDescriptorDirty = true;
    }

    /** The pass-level adapter, built once in the field initializer (no per-draw allocation). */
    private RenderPass.UniformUploader uniformUploader() {
        return this.uniformUploader;
    }

    /**
     * 26.3 added push constants to RenderPassBackend. The DirectXmod native pipeline desc has
     * no root-32bit-constants slot, so there is nothing to forward this to yet; report it once
     * instead of silently dropping the data.
     */
    @Override
    public void pushConstants(ByteBuffer data) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        if (PUSH_CONSTANTS_UNSUPPORTED.compareAndSet(false, true)) {
            System.err.println("[dx12-java] pushConstants() is not supported by the D3D12 native "
                + "layer; dropping " + (data == null ? 0 : data.remaining())
                + " bytes (further occurrences are silent)");
            System.err.flush();
        }
    }

    /**
     * 26.3 backend surface: uniforms arrive by index, with the texture+sampler pair boxed as
     * {@code TextureViewAndSampler}. Indices follow
     * {@code BindGroupLayout.flattenUniforms}, which is the order the frontend assigns them in.
     */
    @Override
    public void setUniform(int index, Object value) {
        if (this.refused) {
            return;
        }
        Dx12CompiledRenderPipeline compiled = this.pipeline;
        if (compiled == null) {
            // 26.4's FrontendRenderPass.setPipeline() applies pending uniforms after calling
            // backend.setPipeline(), but a pipeline that failed to compile leaves this.pipeline
            // null and the pass is skipped anyway. Dropping the uniform must not crash the client.
            if (UNIFORM_WITHOUT_PIPELINE.getAndSet(true) == false) {
                System.err.println("[dx12-java] setUniform(" + index + ") ignored: the active "
                    + "pipeline failed to compile (further occurrences are silent)");
                System.err.flush();
            }
            return;
        }
        // 26.4: use the CreateInfo-derived order the frontend indexed these uniforms with.
        List<String> uniforms = compiled.uniformNamesByBinding();
        if (index < 0 || index >= uniforms.size() || uniforms.get(index) == null) {
            // A binding the frontend can address but our table cannot name. Dropping it silently
            // was the water bug: the sampler never reached `textures`, so pushDescriptors()
            // substituted an unrelated texture and the pass sampled the block atlas. Log once per
            // (pipeline, index) and print what IS known so the mismatch is diagnosable.
            String key = compiled.info().getLocation() + "#" + index;
            if (sWarnedUnresolved.add(key)) {
                System.err.println("[dx12-java] setUniform(" + index + ") unresolvable for "
                    + compiled.info().getLocation() + " (table=" + uniforms.size()
                    + " entries, value=" + (value == null ? "null"
                        : value.getClass().getSimpleName()) + "); this binding is DROPPED."
                    + " Known names: " + uniforms);
                System.err.flush();
            }
            return;
        }
        String name = uniforms.get(index);
        // The only per-draw state on the terrain stream is the ChunkSection root CBV; every
        // other binding change ends the batch (the native batch replays the pushed state, so
        // changing a descriptor it already consumed would silently retarget queued draws).
        boolean chunkSection = "ChunkSection".equals(name)
            && (value instanceof GpuBufferSlice || value instanceof GpuBuffer);
        if (!chunkSection) {
            this.flushIndexedBatch();
        }
        if (value instanceof TextureViewAndSampler pair) {
            this.putTexture(name, pair);
            if ("WaterMaskSampler".equals(name)) {
                // P1: the ONE real per-pixel material signal this client has.
                // Hand the mask texture to the G-buffer so water becomes
                // material class 2 with its own roughness instead of being
                // lumped in with every opaque block.
                if (pair.view() instanceof Dx12GpuTextureView wmView
                    && wmView.texture() instanceof Dx12GpuTexture wmTex) {
                    Dx12RtShadowDriver.noteWaterMask(wmTex);
                }
            }
            if ("WaterMaskSampler".equals(name) && sWaterMaskBindLogged.compareAndSet(false, true)) {
                // Deliverable proof line: the mask really is bound, and to which view.
                Dx12GpuTextureView view = pair.view() instanceof Dx12GpuTextureView v ? v : null;
                GpuTexture tex = view == null ? null : view.texture();
                System.err.println("[dx12-java] WaterMaskSampler RESOLVED index=" + index
                    + " pipeline=" + compiled.info().getLocation()
                    + " -> bound view=0x" + (view == null ? "?" : Long.toHexString(view.handle()))
                    + (tex == null ? "" : " fmt=" + tex.getFormat() + " "
                        + tex.getWidth(0) + "x" + tex.getHeight(0))
                    + " (water mask from LevelTargetBundle.waterMask)");
                System.err.flush();
            }
        } else if (value instanceof GpuBufferSlice slice) {
            this.setUniform(name, slice);
        } else if (value instanceof GpuBuffer buffer) {
            this.setUniform(name, buffer);
        } else {
            throw new IllegalArgumentException("Unsupported uniform value for '" + name + "': " + value);
        }
    }

    public void setUniform(String name, GpuBufferSlice value) {
        if (this.refused) {
            return;
        }
        if (!"ChunkSection".equals(name)) {
            this.flushIndexedBatch();
        }
        // P22 诊断：检查 uniform 数据是否含 NaN/Inf（投影矩阵等异常值会污染着色器）。
        // P29：每帧多次 GPU buffer map + 扫描开销大，仅在 DX12_LOG_VERBOSE=1 时执行。
        if (Dx12Native.LOG_VERBOSE && value != null && value.length() >= 4) {
            try (GpuBufferSlice.MappedView mv = value.buffer().map(value.offset(),
                    Math.min(value.length(), 64L), true, false)) {
                java.nio.FloatBuffer fb = mv.data().order(java.nio.ByteOrder.LITTLE_ENDIAN).asFloatBuffer();
                int limit = (int) Math.min(fb.remaining(), 16);
                for (int i = 0; i < limit; i++) {
                    if (fb.hasRemaining()) {
                        float fv = fb.get();
                        if (Float.isNaN(fv) || Float.isInfinite(fv)) {
                            long bufId = (value.buffer() instanceof Dx12GpuBuffer b)
                                ? b.handle() : 0L;
                            System.err.printf(
                                "[dx12-java] NaN uniform '%s' buf=%x idx=%d val=%s%n",
                                name, bufId, i,
                                Float.isNaN(fv) ? "NaN" : "Inf");
                            System.err.flush();
                        }
                    }
                }
            } catch (Exception e) {
                // map 失败（如 READONLY buffer）时忽略
            }
        }
        GpuBufferSlice previous = this.uniforms.put(name, value);
        if (!value.equals(previous)) {
            this.anyDescriptorDirty = true;
        }
    }

    /** 镜像官方 pushDescriptors：把当前 uniform/texture 写入原生瞬时描述符堆并绑定 root table。
     *
     * @return false when the draw must be skipped (a required binding is missing); the caller then
     *         does not record the native draw at all.
     */
    private boolean pushDescriptors() {
        if (this.refused) {
            return false;
        }
        final long profPush0 = PROF_DRAW ? System.nanoTime() : 0L;
        if (!this.anyDescriptorDirty) {
            return true;
        }
        // P22：每进入一次 pushDescriptors 视为一帧的新绘制批次
        this.frameCount++;
        Dx12CompiledRenderPipeline pipeline = this.pipeline;
        if (pipeline == null || !pipeline.isValid()) {
            LOGGER.warn("pushDescriptors: SKIP (pipeline null or invalid)");
            return false;
        }
        List<Dx12BindGroupEntry> bindings = pipeline.buildBindings();
        int count = bindings.size();
        if (count == 0) {
            LOGGER.warn("pushDescriptors: SKIP (0 bindings)");
            return false;
        }
        // P16 诊断：首帧打印 binding 名称列表（P29：仅 verbose 模式输出）
        if (Dx12Native.LOG_VERBOSE && System.err instanceof java.io.PrintStream) {
            StringBuilder sb = new StringBuilder("[dx12-java] pushDesc pipeline=")
                .append(pipeline.info().getLocation()).append(" count=").append(count);
            for (int i = 0; i < count && i < 8; i++) {
                sb.append(" [").append(i).append("=").append(bindings.get(i).type())
                    .append(":").append(bindings.get(i).name()).append("]");
            }
            System.err.println(sb);
            System.err.flush();
        }
        int[] types = this.pushTypes;
        long[] buffers = this.pushBuffers;
        long[] offsets = this.pushOffsets;
        long[] lengths = this.pushLengths;
        int[] texelFormats = this.pushTexelFormats;
        long[] views = this.pushViews;
        if (types.length < count) {
            // Grow once per pipeline; steady state allocates nothing. Six fresh arrays per draw
            // used to cost ~42k arrays/frame in-world (see DX12-JAVA-AUDIT §2.1).
            int n = Math.max(count, types.length * 2);
            types = this.pushTypes = new int[n];
            buffers = this.pushBuffers = new long[n];
            offsets = this.pushOffsets = new long[n];
            lengths = this.pushLengths = new long[n];
            texelFormats = this.pushTexelFormats = new int[n];
            views = this.pushViews = new long[n];
        }
        for (int i = 0; i < count; i++) {
            Dx12BindGroupEntry entry = bindings.get(i);
            switch (entry.type()) {
                case UNIFORM_BUFFER -> {
                    GpuBufferSlice value = requireUniform(entry.name());
                    GpuBuffer buffer = value.buffer();
                    types[i] = 0;
                    buffers[i] = ((Dx12GpuBuffer) buffer).handle();
                    offsets[i] = value.offset();
                    lengths[i] = value.length();
                    // P20：诊断 binding 的 buffer 句柄、offset 和长度（P29：仅 verbose）
                    // P22：打印 DynamicTransforms 的 offset，验证 ring buffer rotate 是否生效
                    if (Dx12Native.LOG_VERBOSE && System.err instanceof java.io.PrintStream) {
                        System.err.printf("[dx12-java] pushDesc binding[%d]: name=%s type=UNIFORM buf=%x off=%d len=%d heapType=?%n",
                            i, entry.name(), buffers[i], (int)offsets[i], (int)lengths[i]);
                        if ("DynamicTransforms".equals(entry.name())) {
                            System.err.printf("[dx12-java] pushDesc DynamicTransforms: frame=%d off=%d buf=%x%n",
                                frameCount, (int)offsets[i], buffers[i]);
                        }
                        System.err.flush();
                    }
                }
                case SAMPLED_IMAGE -> {
                    TextureViewAndSampler texture = this.textures.get(entry.name());
                    if (texture == null || texture.view().isClosed()) {
                        if (!OPTIONAL_SAMPLERS.contains(entry.name())) {
                            // A required sampler was never bound. Substituting an unrelated
                            // texture is what made water sample the block atlas, so refuse: skip
                            // the draw and say once which pipeline lost it and what IS bound.
                            String key = pipeline.info().getLocation() + "|" + entry.name();
                            if (sWarnedRequiredMissing.add(key)) {
                                LOGGER.error("[dx12-java] REQUIRED sampler '{}' is not bound for "
                                        + "pipeline {}; SKIPPING its draws (no atlas substitution)."
                                        + " Bound samplers: {}", entry.name(),
                                    pipeline.info().getLocation(), this.textures.keySet());
                            }
                            return false;
                        }
                        // 26.4 declares optional samplers that vanilla does not bind for every
                        // layer (depth-bounds / OIT). Those effects are skipped on this backend
                        // anyway, so a neutral placeholder is correct.
                        TextureViewAndSampler fb = this.textures.get("Sampler0");
                        if (fb == null || fb.view().isClosed()) {
                            fb = null;
                            for (TextureViewAndSampler candidate : this.textures.values()) {
                                if (candidate != null && !candidate.view().isClosed()) {
                                    fb = candidate;
                                    break;
                                }
                            }
                        }
                        texture = fb;
                        if (fb != null && sWarnedFallbacks.add(entry.name())) {
                            LOGGER.warn("[dx12-java] optional sampler '{}' declared by the pipeline "
                                + "but not bound by vanilla; using a neutral placeholder", entry.name());
                        }
                        if (texture == null) {
                            throw new IllegalStateException("Texture '" + entry.name()
                                + "' was not bound before draw and no fallback is available");
                        }
                    }
                    types[i] = 1;
                    // The backend only ever receives its own Dx12GpuTextureView: the frontend
                    // passes back whatever view the device created, and this device creates
                    // Dx12GpuTextureView. A foreign view would mean another backend is bound.
                    views[i] = ((Dx12GpuTextureView) texture.view()).handle();
                    // P22：打印 Sampler0 view handle，验证纹理视图是否正常传递（P29：仅 verbose）
                    if (Dx12Native.LOG_VERBOSE && "Sampler0".equals(entry.name())
                        && System.err instanceof java.io.PrintStream) {
                        GpuTexture tex = texture.view().texture();
                        System.err.printf("[dx12-java] pushDesc Sampler0: frame=%d view=%x closed=%b fmt=%s w=%d h=%d%n",
                            frameCount, views[i], texture.view().isClosed(),
                            tex.getFormat(), tex.getWidth(0), tex.getHeight(0));
                        System.err.flush();
                    }
                }
                case TEXEL_BUFFER -> {
                    GpuBufferSlice value = requireUniform(entry.name());
                    GpuBuffer buffer = value.buffer();
                    types[i] = 2;
                    buffers[i] = ((Dx12GpuBuffer) buffer).handle();
                    offsets[i] = value.offset();
                    lengths[i] = value.length();
                    texelFormats[i] = entry.texelBufferFormat().ordinal();
                }
            }
        }
        final long profPushJni0 = PROF_DRAW ? System.nanoTime() : 0L;
        if (!Dx12Native.dx12PushDescriptors(this.ctx, count, types, buffers, offsets, lengths,
                texelFormats, views)) {
            throw new IllegalStateException("dx12PushDescriptors failed");
        }
        // Clear the dirty flag only after a successful push. Any early return / exception above
        // leaves it set, so the next draw retries instead of treating un-pushed state as current
        // (the setters now skip re-dirtying identical rebinds).
        this.anyDescriptorDirty = false;
        if (profPushJni0 != 0L) {
            long now = System.nanoTime();
            gProfPushes++;
            gProfPushJniNs += now - profPushJni0;
            gProfPushJavaNs += profPushJni0 - profPush0;
        }
        return true;
    }

    private GpuBufferSlice requireUniform(String name) {
        GpuBufferSlice value = this.uniforms.get(name);
        if (value == null) {
            throw new IllegalStateException("Uniform '" + name + "' was not set before draw");
        }
        GpuBuffer buffer = value.buffer();
        if (buffer.isClosed()) {
            throw new IllegalStateException("Uniform '" + name + "' buffer is closed");
        }
        return value;
    }

    // -----------------------------------------------------------------------
    // Scissor
    // -----------------------------------------------------------------------

    @Override
    public void enableScissor(int x, int y, int width, int height) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        // RenderPass.enableScissor 沿用经典 OpenGL 约定：原点在左下角、Y 轴向上。
        // 调用方（GuiRenderer / GuiItemAtlas / RenderType 的 scissorState）传入的 y 已按
        // 该约定做过「GUI 自顶向下 → 自底向上」转换（如 window.height - bottom）。
        //
        // 而 D3D12 的 RSSetScissorRects 使用左上角原点、Y 轴向下，两者恰好互为垂直镜像，
        // 故此处必须再翻转一次（outputHeight - y - height）才能落到 D3D12 坐标系。
        // 若原样直通，裁剪区会沿屏幕中线镜像：列表项被上移裁剪（选中框缺上边框、首行文字
        // 被切），表现为「标签整体上移」。
        //
        // P31b：离屏图集 pass（flipY=true）例外——该 pass 的顶点已在 shader 里做过
        // gl_Position.y 取反，内容本身就被绘制到「垂直镜像」的位置，因此 scissor 必须
        // 与原样 GL 坐标保持一致，不能再翻转一次。GuiItemAtlas 的逐槽位 scissor 就是
        // 这种情况：若此处再翻转，16×16 的槽位裁剪区会与镜像后的绘制内容错开
        // （实测物品图集整张为空 → 创造模式物品栏所有格子无图标）。
        // 同理，GuiItemAtlas 的槽位 clear 区域在 native 侧也是原样直通，与此一致。
        int scissorY = this.flipY ? y : this.outputHeight - y - height;
        if (!Dx12Native.dx12SetScissor(this.ctx, x, scissorY, width, height)) {
            LOGGER.error("dx12SetScissor failed ({} {} {} {})", x, scissorY, width, height);
        } else {
            this.scissorX = x;
            this.scissorY = scissorY;
            this.scissorWidth = width;
            this.scissorHeight = height;
        }
    }

    @Override
    public void disableScissor() {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        RenderArea area = this.renderArea;
        if (area != null) {
            this.enableScissor(area.x(), area.y(), area.width(), area.height());
        } else {
            this.enableScissor(0, 0, this.outputWidth, this.outputHeight);
        }
    }

    // -----------------------------------------------------------------------
    // Vertex / index buffers + draws
    // -----------------------------------------------------------------------

    @Override
    public void setVertexBuffer(int slot, @Nullable GpuBufferSlice vertexBuffer) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        if (vertexBuffer == null) {
            return;  // 与 Vulkan 语义一致：null 绑定不操作
        }
        GpuBuffer buffer = vertexBuffer.buffer();
        if (buffer.isClosed()) {
            throw new IllegalStateException("Vertex buffer at slot " + slot + " has been closed!");
        }
        if ((buffer.usage() & USAGE_VERTEX) == 0) {
            throw new IllegalStateException("Vertex buffer at slot " + slot + " doesn't have GpuBuffer.USAGE_VERTEX flag!");
        }
        Dx12CompiledRenderPipeline pipeline = this.pipeline;
        int stride = 0;
        if (pipeline != null) {
            RenderPipeline info = pipeline.info();
            var bindings = info.getVertexFormatBindings();
            if (bindings != null && slot < bindings.size() && bindings.get(slot) != null) {
                stride = bindings.get(slot).getVertexSize();
            }
        }
        if (stride == 0) {
            throw new IllegalStateException(
                "setVertexBuffer: cannot derive stride for slot " + slot
                + " (pipeline=" + (pipeline != null ? pipeline.info().getLocation() : "null")
                + "), vertexFormatBindings is empty or slot out of range");
        }
        // P22 诊断：记录顶点缓冲大小，用于排查 SizeInBytes 不足问题（P29：仅 verbose）
        if (Dx12Native.LOG_VERBOSE) {
            long bufSize = buffer.size();
            long vbOffset = vertexBuffer.offset();
            long vbRemaining = bufSize - vbOffset;
            System.err.printf("[dx12-java] setVB slot=%d stride=%d bufSize=%d offset=%d remaining=%d pipeline=%s%n",
                slot, stride, (int)bufSize, (int)vbOffset, (int)vbRemaining,
                pipeline != null ? pipeline.info().getLocation() : "null");
            System.err.flush();
        }
        if (!Dx12Native.dx12SetVertexBuffer(this.ctx, slot,
            ((Dx12GpuBuffer) buffer).handle(), vertexBuffer.offset(), stride)) {
            throw new IllegalStateException("dx12SetVertexBuffer failed");
        }
    }

    @Override
    public void setIndexBuffer(GpuBuffer indexBuffer, IndexType indexType) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        if (indexBuffer.isClosed()) {
            throw new IllegalStateException("Index buffer has been closed!");
        }
        if ((indexBuffer.usage() & USAGE_INDEX) == 0) {
            throw new IllegalStateException("Index buffer doesn't have GpuBuffer.USAGE_INDEX flag!");
        }
        if (!Dx12Native.dx12SetIndexBuffer(this.ctx, ((Dx12GpuBuffer) indexBuffer).handle(),
            indexType == IndexType.INT ? 1 : 0)) {
            throw new IllegalStateException("dx12SetIndexBuffer failed");
        }
    }

    // ---- P3 插桩：绘制热路径的调用次数与主线程墙钟耗时（DX12_PROF=1 时由
    // Dx12CommandEncoderBackend 每 300 帧汇总打印并清零）。用于判断帧时间到底
    // 花在「mod 的绘制/提交路径」还是「MC 自身逻辑」上。
    public static long gProfMultiBatches = 0;      // drawMultipleIndexed 批次数
    public static long gProfMultiDraws = 0;        // 批次内 draw 总数
    public static long gProfMultiPathNs = 0;       // 批量入口主线程墙钟耗时
    public static long gProfDrawIndexedCalls = 0;  // drawIndexed 调用次数
    public static long gProfDrawIndexedNs = 0;     // drawIndexed（pushDescriptors + JNI）耗时
    // DX12_PROF_DRAW=1：把 drawIndexed 的内部拆成「Java 描述符表遍历」/「push JNI」/「draw JNI」
    // 三段。默认关闭：打开后每次 draw 会多读 3 次 nanoTime，测得的 drawIndexed 会被抬高约 0.1ms/帧，
    // 因此它是独立的 env 开关，而不是挂在 DX12_PROF 上——基线数字必须可以在不插桩时复现。
    static final boolean PROF_DRAW = "1".equals(System.getenv("DX12_PROF_DRAW"));
    public static long gProfPushes = 0;           // 真正调用 dx12PushDescriptors 的次数
    public static long gProfPushJavaNs = 0;       // 描述符表遍历 + 并行数组填充
    public static long gProfPushJniNs = 0;        // dx12PushDescriptors（JNI + 原生写入）
    public static long gProfDrawJniNs = 0;        // dx12DrawIndexed（JNI + 原生录制）
    // P3b：把并行批量路径拆成四段，定位主线程串行开销（8 worker 相对 4 worker 无收益，
    // 说明瓶颈在主线程串行段而非 worker 并行度）。
    public static long gProfBuildNs = 0;      // materialize + 逐 draw 参数/描述符取值
    public static long gProfPrepareNs = 0;    // dx12AsyncPrepare{CBV,Index,Texture} 三连 JNI
    public static long gProfWorkersNs = 0;    // dispatch 8 worker + CountDownLatch.await
    public static long gProfExecuteNs = 0;    // ExecuteBundle 回放
    public static long gProfFallbacks = 0;    // 并行录制失败回退串行次数
    // P62 诊断：统计区块批量内各 draw 是否共享顶点/索引缓冲。若共享，则可用
    // ExecuteIndirect（单次 indirect 覆盖整批，配合统一 VB/IB 绑定）替代逐 draw
    // 录制，直接消掉 workers（bundle 内 1086 次 DrawIndexed）那 0.24ms。
    public static long gProfSharedBatchDraws = 0; // 参与统计的 draw 总数
    public static long gProfSameVbBuf = 0;        // vbBuf[d]==vbBuf[0] 的 draw 数
    public static long gProfSameVbOff = 0;        // 且 vbOff[d]==vbOff[0]
    public static long gProfSameIbBuf = 0;        // idxBuf[d]==idxBuf[0]
    public static long gProfSameIdxType = 0;      // 且 idxType 一致
    public static long gProfBatches = 0;          // 走批量路径的批次数
    public static long gProfSharedDescBatches = 0; // 其中 blockUniform=true（P59 共享描述符）
    public static long gProfSingleBundles = 0;    // 其中单分区内联录制数
    public static long gProfSlotsTotal = 0;       // 累计描述符槽位需求
    // P62b：逐 binding 变异性 —— 决定描述符写入能否从 n*bc 降到 n*变动数。
    public static long gProfBcTotal = 0;          // Σ bc
    public static long gProfCbvVary = 0;          // 逐 draw 变化的 CBV 数
    public static long gProfCbvSame = 0;          // 逐 draw 不变的 CBV 数
    public static long gProfSrvVary = 0;          // 逐 draw 变化的 SRV 数
    public static long gProfSrvSame = 0;          // 逐 draw 不变的 SRV 数
    public static long gProfVbSlotSame = 0;       // vbSlot 全批一致的 draw 数
    // B（拆根签名）：SRV 汇入单个 descriptor table 后整段只写一份，要求整批 SRV
    // 绑定完全一致；不一致的批回退串行。此计数器统计回退批次数。
    public static long gProfSrvVaryFallbacks = 0;
    // ABI v2 indexed batch: native calls, draws replayed, serial fallbacks and native time.
    public static long gProfBatchFlushes = 0;
    public static long gProfBatchDraws = 0;
    public static long gProfBatchFallbacks = 0;
    public static long gProfBatchNativeNs = 0;

    /** Temporary terrain diagnostic: counts submitted draws so a stationary frame can be compared. */
    public static long gDiagDrawCount = 0;

    /** Warn-once set: 26.4 declares optional samplers that vanilla does not bind. */
    private static final java.util.Set<String> sWarnedFallbacks =
        java.util.concurrent.ConcurrentHashMap.newKeySet();
    /** Warn-once set: a sampler the pipeline requires was never bound (never substituted). */
    private static final java.util.Set<String> sWarnedRequiredMissing =
        java.util.concurrent.ConcurrentHashMap.newKeySet();
    /** Warn-once set: a binding index the frontend addressed that our name table cannot resolve. */
    private static final java.util.Set<String> sWarnedUnresolved =
        java.util.concurrent.ConcurrentHashMap.newKeySet();
    /** One-shot latch for the "WaterMaskSampler resolved + bound" proof line. */
    private static final java.util.concurrent.atomic.AtomicBoolean sWaterMaskBindLogged =
        new java.util.concurrent.atomic.AtomicBoolean();

    /**
     * Samplers a pipeline may legitimately leave unbound, for which ANY live view is an acceptable
     * neutral placeholder because the effect that reads them is disabled on this backend anyway
     * (26.4's depth-bounds / OIT chain is skipped: docs/archive/STATUS-26.4-2026-12-09.md §3).
     *
     * <p>{@code WaterMaskSampler} is deliberately NOT here. It is a real input (a depth mask), and
     * substituting the block atlas painted atlas texels into the water discard test — that was the
     * "water is broken" artefact. A required sampler that is genuinely missing now skips the draw
     * with an ERROR instead of silently sampling the wrong texture.
     */
    private static final java.util.Set<String> OPTIONAL_SAMPLERS = java.util.Set.of(
        "DepthBoundsSampler",
        "OitCoeffsDepthBoundsSampler",
        "AccumulateOitCoeffsDepthBoundsSampler");
    public static long gDiagDrawIndexedCount = 0;
    public static long gDiagIndirectCount = 0;

    // Diagnostic logging used to fire every 1000 draws; in 26.4 in-world that is ~128k draws/s
    // (latest.log measured: 639k draws per 5 s), so the counters stay live but the wall-clock
    // comparison runs at most once per 256 diagnostic calls. The clock read itself was the last
    // per-draw cost left here: `System.currentTimeMillis()` on EVERY draw is not JIT-foldable
    // (DX12-JAVA-AUDIT §2.19). With the mask a 5 s line costs ~1/256 of the previous clock reads.
    private static long sDiagLastMs = 0L;
    private static int sDiagTicks = 0;
    private static long sDiagCalls = 0L;
    private static long sDiagClockReads = 0L;
    /**
     * Sampler-bind churn: binds on the hot path vs records this class had to allocate for them.
     * Before the pair-reuse fix every bind also allocated a second TextureViewAndSampler, so
     * this counter pair is the measured before/after (hot binds should now report 1:0).
     */
    private static long sTextureBinds = 0L;
    private static long sTexturePairAllocations = 0L;

    private static boolean dx12DiagDue() {
        ++sDiagCalls;
        if ((++sDiagTicks & 0xFF) != 0) {
            return false;   // at most one wall-clock read per 256 draws
        }
        ++sDiagClockReads;
        long now = System.currentTimeMillis();
        if (now - sDiagLastMs < 5000L) {
            return false;
        }
        sDiagLastMs = now;
        return true;
    }

    @Override
    public void drawIndexed(int indexCount, int instanceCount, int firstIndex,
            int vertexOffset, int firstInstance) {
        if (this.refused) {
            return;
        }
        final long profT0 = Dx12Native.PROF ? System.nanoTime() : 0L;
        gDiagDrawIndexedCount++;
        gDiagDrawCount++;
        if (dx12DiagDue()) {
            String name = (this.pipeline == null || !this.pipeline.isValid())
                ? "none" : this.pipeline.info().getLocation().toString();
            System.err.println("[dx12-diag] draws=" + gDiagDrawCount
                + " indexed=" + gDiagDrawIndexedCount
                + " diagCalls=" + sDiagCalls
                + " clockReads=" + sDiagClockReads + " (1 per 256 calls)"
                + " texBinds=" + sTextureBinds
                + " texPairAllocs=" + sTexturePairAllocations
                + " batchFlushes=" + gProfBatchFlushes
                + " batchDraws=" + gProfBatchDraws
                + " batchFallbacks=" + gProfBatchFallbacks
                + " pipeline=" + name
                + " idx=" + indexCount + " inst=" + instanceCount);
        }
        // P17 诊断：记录每次 drawIndexed 调用（P29：仅 verbose）
        if (Dx12Native.LOG_VERBOSE && System.err instanceof java.io.PrintStream) {
            // 尝试获取当前绑定的顶点缓冲信息
            int neededVerts = indexCount; // 最坏情况：每个 index 引用一个独立顶点
            System.err.println("[dx12-java] drawIndexed pipeline=" + pipeline.info().getLocation()
                + " count=" + indexCount + " inst=" + instanceCount
                + " first=" + firstIndex + " base=" + vertexOffset
                + " neededVerts~=" + neededVerts
                + (indexCount == 0 ? " [ZERO-COUNT!]" : ""));
            System.err.flush();
        }
        // 26.4 terrain: every draw changes one root CBV, so a single ExecuteIndirect cannot
        // carry the batch. Queue the per-draw CBV + arguments and let the native batch replay
        // them against the state pushed once at flush (PSO/VB/IB/descriptor table preserved).
        if (this.queueIndexedBatchDraw(indexCount, instanceCount, firstIndex, vertexOffset,
                firstInstance)) {
            if (profT0 != 0L) {
                gProfDrawIndexedCalls++;
                gProfDrawIndexedNs += System.nanoTime() - profT0;
            }
            return;
        }
        if (!this.flushIndexedBatch()) {
            return;   // the pending batch could not push its required bindings; skip this draw
        }
        if (!this.pushDescriptors()) {
            return;   // required binding missing: no atlas/garbage substitution, skip this draw
        }
        final long profDrawJni0 = PROF_DRAW ? System.nanoTime() : 0L;
        if (!Dx12Native.dx12DrawIndexed(this.ctx, indexCount, instanceCount,
            firstIndex, vertexOffset, firstInstance)) {
            throw new IllegalStateException("dx12DrawIndexed failed");
        }
        if (profDrawJni0 != 0L) {
            gProfDrawJniNs += System.nanoTime() - profDrawJni0;
        }
        if (profT0 != 0L) {
            gProfDrawIndexedCalls++;
            gProfDrawIndexedNs += System.nanoTime() - profT0;
        }
    }

    /**
     * Queue one indexed draw into the native batch when it is a terrain-shaped draw: the
     * pipeline declares a {@code ChunkSection} uniform buffer, and the draw has the fixed
     * instance shape the batch replay supports. Everything else ends the batch first.
     *
     * <p>Returns {@code false} without changing state when the draw must go through the serial
     * path. The caller then flushes the pending batch before recording it, preserving order.
     */
    private boolean queueIndexedBatchDraw(int indexCount, int instanceCount, int firstIndex,
            int vertexOffset, int firstInstance) {
        if (!TERRAIN_BATCH_ENABLED || sBatchUnavailable.get() || !Dx12Native.hasAbiV2()) {
            return false;
        }
        Dx12CompiledRenderPipeline pipeline = this.pipeline;
        if (pipeline == null || !pipeline.isValid()) {
            return false;
        }
        // The 26.4 terrain replay always draws one instance from instance 0. A different
        // shape is a different workload (LOD, shader packs); keep it on the proven path.
        if (instanceCount != 1 || firstInstance != 0) {
            return false;
        }
        int cbvIndex = this.chunkSectionCbvIndex(pipeline);
        if (cbvIndex < 0) {
            return false;
        }
        GpuBufferSlice section = this.uniforms.get("ChunkSection");
        if (section == null || !(section.buffer() instanceof Dx12GpuBuffer)) {
            return false;
        }
        if (section.buffer().isClosed()) {
            // The serial path's requireUniform() produces the caller-facing error for this.
            return false;
        }
        if (this.batchCount > 0
            && (pipeline != this.batchPipeline || cbvIndex != this.batchCbvIndex)) {
            if (!this.flushIndexedBatch()) {
                return false;
            }
        }
        if (this.batchCount >= BATCH_CAPACITY) {
            if (!this.flushIndexedBatch()) {
                return false;
            }
        }
        if (this.batchCount == 0) {
            this.batchPipeline = pipeline;
            this.batchCbvIndex = cbvIndex;
        }
        int index = this.batchCount++;
        this.batchCbvBuffers[index] = ((Dx12GpuBuffer) section.buffer()).handle();
        this.batchCbvOffsets[index] = section.offset();
        this.batchIndexCounts[index] = indexCount;
        this.batchFirstIndices[index] = firstIndex;
        this.batchBaseVertices[index] = vertexOffset;
        this.batchCbvSlices[index] = section;
        return true;
    }

    /**
     * Dense root-CBV index of the {@code ChunkSection} binding for the active pipeline, cached
     * per pipeline object. Returns {@link Dx12MultiDrawIndexedArgs#NO_CBV} when absent.
     */
    private int chunkSectionCbvIndex(Dx12CompiledRenderPipeline pipeline) {
        if (pipeline == null) {
            this.cachedCbvPipeline = null;
            this.cachedCbvIndex = Dx12MultiDrawIndexedArgs.NO_CBV;
            return this.cachedCbvIndex;
        }
        if (pipeline != this.cachedCbvPipeline) {
            this.cachedCbvPipeline = pipeline;
            this.cachedCbvIndex = Dx12MultiDrawIndexedArgs.chunkSectionCbvIndex(
                pipeline.buildBindings());
        }
        return this.cachedCbvIndex;
    }

    /**
     * Replay the queued indexed draws. The non-varying pipeline/vertex/index/descriptor state
     * is pushed once (the last queued {@code ChunkSection} value is what {@code pushDescriptors}
     * writes; the native batch then overwrites that one root CBV before every draw), and the
     * per-draw arguments are replayed in arrival order.
     *
     * <p>Returns {@code false} only when the serial path would also have skipped every queued
     * draw (a required binding was missing). A native rejection falls back to the serial
     * {@code dx12PushDescriptors + dx12DrawIndexed} replay, preserving the 26.3 correctness fix.
     */
    boolean flushIndexedBatch() {
        int count = this.batchCount;
        if (count == 0) {
            return true;
        }
        this.batchCount = 0;
        // The frontend may have set the NEXT draw's ChunkSection before this flush (a state
        // change can separate setUniform from the draw). pushDescriptors() writes that pending
        // value, but the native batch then overwrites the root CBV with the LAST queued record's
        // value. Mark the descriptor set dirty so the next serial draw re-pushes the pending
        // value instead of silently using the queued record's transform. One extra push per
        // flush at worst; the terrain path's next draw is batched and re-pushes at its own flush.
        Dx12CompiledRenderPipeline pipeline = this.pipeline;
        if (pipeline == null || !pipeline.isValid() || pipeline != this.batchPipeline) {
            ++gProfBatchFallbacks;
            this.logBatchFallbackOnce("pipeline changed before the batch flushed");
            return false;
        }
        if (!this.pushDescriptors()) {
            ++gProfBatchFallbacks;
            return false;
        }
        if (!TERRAIN_BATCH_ENABLED || sBatchUnavailable.get() || !Dx12Native.hasAbiV2()) {
            ++gProfBatchFallbacks;
            return this.replayIndexedBatchSerial(count);
        }
        final long nativeStart = Dx12Native.PROF ? System.nanoTime() : 0L;
        boolean ok;
        try {
            ok = Dx12Native.dx12DrawIndexedBatch(this.ctx, count, this.batchCbvIndex,
                this.batchCbvBuffers, this.batchCbvOffsets, this.batchIndexCounts,
                this.batchFirstIndices, this.batchBaseVertices, 1, 0);
        } catch (UnsatisfiedLinkError error) {
            sBatchUnavailable.set(true);
            ok = false;
        }
        if (nativeStart != 0L) {
            gProfBatchNativeNs += System.nanoTime() - nativeStart;
        }
        if (ok) {
            ++gProfBatchFlushes;
            gProfBatchDraws += count;
            this.anyDescriptorDirty = true;
            if (Dx12Native.LOG_VERBOSE) {
                System.err.println("[dx12-java] indexed batch: draws=" + count
                    + " chunkCbv=" + this.batchCbvIndex
                    + " batchFlushes=" + gProfBatchFlushes);
                System.err.flush();
            }
            return true;
        }
        ++gProfBatchFallbacks;
        this.logBatchFallbackOnce("native dx12DrawIndexedBatch returned false");
        return this.replayIndexedBatchSerial(count);
    }

    /**
     * Serial fallback for one queued batch: exactly the calls the old per-draw path made
     * ({@code dx12PushDescriptors} + {@code dx12DrawIndexed}) with each record's own
     * {@code ChunkSection} slice. Used when the DLL predates the batch symbol or the native
     * batch rejects the call, so a capability mismatch can never drop terrain.
     */
    private boolean replayIndexedBatchSerial(int count) {
        GpuBufferSlice pendingChunkSection = this.uniforms.get("ChunkSection");
        for (int i = 0; i < count; i++) {
            GpuBufferSlice section = this.batchCbvSlices[i];
            if (section != null) {
                this.uniforms.put("ChunkSection", section);
                this.anyDescriptorDirty = true;
            }
            if (!this.pushDescriptors()) {
                continue;   // the serial path skipped this draw too
            }
            if (!Dx12Native.dx12DrawIndexed(this.ctx, this.batchIndexCounts[i], 1,
                    this.batchFirstIndices[i], this.batchBaseVertices[i], 0)) {
                throw new IllegalStateException("dx12DrawIndexed failed (batch fallback)");
            }
        }
        // The serial replay left the last queued record's CBV bound. Restore the pending value
        // (if the frontend set one for the next draw) and force the next push to apply it.
        if (pendingChunkSection != null) {
            this.uniforms.put("ChunkSection", pendingChunkSection);
        }
        this.anyDescriptorDirty = true;
        return true;
    }

    private void logBatchFallbackOnce(String reason) {
        if (sBatchFallbackLogged.compareAndSet(false, true)) {
            System.err.println("[dx12-java] indexed batch fallback to serial ("
                + reason + "); terrain correctness preserved");
            System.err.flush();
        }
    }

    @Override
    public void multiDrawIndexed(IntBuffer drawParameters, int instanceCount,
        int firstInstance, int drawCount) {
        if (this.refused) {
            return;
        }
        if (drawCount <= 0) {
            return;
        }
        Dx12MultiDrawIndexedArgs.Plan plan =
            Dx12MultiDrawIndexedArgs.plan(drawParameters, drawCount);
        if (!this.flushIndexedBatch()) {
            return;
        }
        if (!this.pushDescriptors()) {
            return;
        }
        // One JNI transition for the whole interleaved batch. The native side reorders the
        // 26.4 (firstIndex, indexCount, baseVertex) triples into DrawIndexedInstanced calls.
        if (TERRAIN_BATCH_ENABLED && !sBatchUnavailable.get() && Dx12Native.hasAbiV2()
            && plan.count() <= BATCH_CAPACITY
            && Dx12MultiDrawIndexedArgs.validateCommon(plan, instanceCount, firstInstance) == null) {
            final long nativeStart = Dx12Native.PROF ? System.nanoTime() : 0L;
            boolean ok;
            try {
                ok = Dx12Native.dx12DrawIndexedBatch(this.ctx, plan.count(),
                    Dx12MultiDrawIndexedArgs.NO_CBV, NO_LONGS, NO_LONGS,
                    plan.indexCounts(), plan.firstIndices(), plan.baseVertices(),
                    instanceCount, firstInstance);
            } catch (UnsatisfiedLinkError error) {
                sBatchUnavailable.set(true);
                ok = false;
            }
            if (nativeStart != 0L) {
                gProfBatchNativeNs += System.nanoTime() - nativeStart;
            }
            if (ok) {
                ++gProfBatchFlushes;
                gProfBatchDraws += plan.count();
                if (Dx12Native.LOG_VERBOSE) {
                    System.err.println("[dx12-java] multiDrawIndexed batch: "
                        + Dx12MultiDrawIndexedArgs.summary(plan)
                        + " instanceCount=" + instanceCount + " firstInstance=" + firstInstance);
                    System.err.flush();
                }
                return;
            }
            this.logBatchFallbackOnce("native dx12DrawIndexedBatch returned false");
        }
        // v1 DLL / oversized / invalid common fields: the documented serial fallback.
        final int count = plan.count();
        for (int i = 0; i < count; i++) {
            if (!Dx12Native.dx12DrawIndexed(this.ctx, plan.indexCounts()[i], instanceCount,
                    plan.firstIndices()[i], plan.baseVertices()[i], firstInstance)) {
                throw new IllegalStateException("dx12DrawIndexed failed (multiDrawIndexed fallback)");
            }
        }
    }

    @Override
    public void multiDrawIndexed(PointerBuffer firstIndexOffsets, IntBuffer indexCounts,
        IntBuffer vertexOffsets, int drawCount) {
        if (this.refused) {
            return;
        }
        // D3D12 has no separate first-index-array binding; this is the GL-only
        // multiDrawDirectSeparate shape. DeviceFeatures advertises it false, so the frontend
        // rejects the call before it reaches the backend. Keep the throw (never silently loop
        // over values whose semantics — client pointers vs offsets — we cannot verify).
        throw new UnsupportedOperationException(
            "multiDrawDirectSeparate is not supported by the D3D12 backend "
                + "(DeviceFeatures.multiDrawDirectSeparate=false)");
    }

    @Override
    public void drawIndexedIndirect(GpuBufferSlice commands, int drawCount) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        gDiagIndirectCount++;
        if (dx12DiagDue()) {
            String diagName = (this.pipeline == null || !this.pipeline.isValid())
                ? "none" : this.pipeline.info().getLocation().toString();
            System.err.println("[dx12-diag] indirect=" + gDiagIndirectCount
                + " pipeline=" + diagName + " drawCount=" + drawCount);
        }
        if (DIAG_ARGS && (gDiagIndirectCount % 600L) == 0L) {
            try (GpuBufferSlice.MappedView view =
                     commands.buffer().map(commands.offset(), (long) drawCount * 20L, true, false)) {
                java.nio.ByteBuffer args = view.data();
                long sumIndex = 0L;
                int zeroEntries = 0;
                StringBuilder head = new StringBuilder();
                for (int i = 0; i < drawCount; i++) {
                    int idxCount = args.getInt(i * 20);
                    sumIndex += idxCount;
                    if (idxCount == 0) { zeroEntries++; }
                    if (i < 4) {
                        head.append(" [").append(idxCount)
                            .append(",i").append(args.getInt(i * 20 + 4))
                            .append(",f").append(args.getInt(i * 20 + 8))
                            .append(",v").append(args.getInt(i * 20 + 12)).append("]");
                    }
                }
                System.err.println("[dx12-diag] args n=" + drawCount
                    + " sumIndex=" + sumIndex + " zeroEntries=" + zeroEntries + " head=" + head);
            } catch (Throwable t) {
                System.err.println("[dx12-diag] args readback failed: " + t);
            }
        }
        if (!this.pushDescriptors()) {
            return;
        }
        if (!Dx12Native.dx12DrawIndexedIndirect(this.ctx,
            ((Dx12GpuBuffer) commands.buffer()).handle(), commands.offset(), drawCount)) {
            throw new IllegalStateException("dx12DrawIndexedIndirect failed");
        }
    }

    // -----------------------------------------------------------------------
    // P33：并行 bundle 录制（worker pool）
    // -----------------------------------------------------------------------

    /** 低于此批量时并行调度开销高于收益，直接走串行路径。 */
    private static final int PARALLEL_MIN_DRAWS = 24;

    /**
     * P58：并行调度的固定开销（8 线程唤醒 + CountDownLatch）约 0.2ms/帧，且与 worker
     * 数无关（实测 4 worker 相对 8 worker 无收益）。因此当一批 draw 的 native 录制量
     * 不足以摊薄该开销时，改为「在调用线程内联录一个 bundle」——同样只走一次
     * {@code dx12AsyncBundleRecordPartition} JNI，但省去线程池往返。
     */
    private static final int SERIAL_BUNDLE_MAX_DRAWS = 512;

    /** DX12_BUNDLE_MODE=serial/parallel 可强制单分区或并行分区；缺省按批量自适应。 */
    private static final int BUNDLE_MODE = parseBundleMode();

    private static int parseBundleMode() {
        String raw = System.getenv("DX12_BUNDLE_MODE");
        if (raw == null || raw.isBlank()) {
            raw = System.getProperty("dx12.bundleMode");
        }
        if (raw == null) {
            return 0;
        }
        raw = raw.trim().toLowerCase(java.util.Locale.ROOT);
        if (raw.equals("serial") || raw.equals("1")) {
            return 1;
        }
        if (raw.equals("parallel") || raw.equals("0")) {
            return -1;
        }
        return 0;
    }

    @SuppressWarnings("unchecked")
    private static <T> List<RenderPass.Draw<T>> materialize(Collection<RenderPass.Draw<T>> draws) {
        if (draws instanceof List<?>) {
            return (List<RenderPass.Draw<T>>) draws;
        }
        return new ArrayList<>(draws);
    }

    /** 从当前 pipeline 的 vertexFormatBindings 推导 slot 的顶点步长；无法推导返回 0。 */
    private int vertexStrideFor(int slot) {
        Dx12CompiledRenderPipeline p = this.pipeline;
        if (p == null) {
            return 0;
        }
        var bindings = p.info().getVertexFormatBindings();
        if (bindings != null && slot < bindings.size() && bindings.get(slot) != null) {
            return bindings.get(slot).getVertexSize();
        }
        return 0;
    }

    private static long[] toLongArray(java.util.Set<Long> values) {
        long[] out = new long[values.size()];
        int i = 0;
        for (Long v : values) {
            out[i++] = v;
        }
        return out;
    }

    /**
     * 26.3 moved {@code drawMultipleIndexed} from the backend to {@code FrontendRenderPass},
     * which replays the batch through the per-draw backend primitives. The mod's parallel
     * bundle-recording fast path therefore no longer runs on the vanilla path; it is kept for
     * DirectXmod's own shader pack renderer, which calls it directly.
     */
    public <T> void drawMultipleIndexed(Collection<RenderPass.Draw<T>> draws,
        @Nullable GpuBuffer defaultIndexBuffer, @Nullable IndexType defaultIndexType,
        Collection<String> dynamicUniforms, T uniformArgument) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        List<RenderPass.Draw<T>> batch = materialize(draws);
        // 26.4: RenderPass.Draw no longer carries per-draw vertex/index buffers (the render pass
        // binds them once), so the parallel bundle-recording fast path cannot be expressed against
        // this contract. Replay serially with the currently bound buffers; vanilla no longer calls
        // this method (the frontend replays batches itself), so this is a compatibility shim.
        for (RenderPass.Draw<T> draw : batch) {
            BiConsumer<T, RenderPass.UniformUploader> uploader = draw.uniformUploaderConsumer();
            if (uploader != null) {
                uploader.accept(uniformArgument, this.uniformUploader());
            }
            if (!this.pushDescriptors()) {
                continue;
            }
            this.drawIndexed(draw.indexCount(), 1, draw.firstIndex(), draw.baseVertex(), 0);
        }
    }

    @Override
    public void draw(int vertexCount, int instanceCount, int firstVertex, int firstInstance) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        // P22 诊断：记录非索引 draw（DrawInstanced 路径，P29：仅 verbose）
        if (Dx12Native.LOG_VERBOSE && System.err instanceof java.io.PrintStream) {
            System.err.println("[dx12-java] draw (non-indexed) pipeline=" + pipeline.info().getLocation()
                + " vertCount=" + vertexCount + " inst=" + instanceCount
                + " first=" + firstVertex);
            System.err.flush();
        }
        if (!this.pushDescriptors()) {
            return;
        }
        if (!Dx12Native.dx12Draw(this.ctx, vertexCount, instanceCount, firstVertex, firstInstance)) {
            throw new IllegalStateException("dx12Draw failed");
        }
    }

    @Override
    public void multiDraw(IntBuffer drawParameters, int instanceCount, int firstInstance,
        int drawCount) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        for (int i = 0; i < drawCount; i++) {
            int firstVertex = drawParameters.get();
            int vertexCount = drawParameters.get();
            this.draw(vertexCount, instanceCount, firstVertex, firstInstance);
        }
    }

    @Override
    public void multiDraw(IntBuffer firstVertices, IntBuffer vertexCounts, int drawCount) {
        if (this.refused) {
            return;
        }
        throw new UnsupportedOperationException(
            "multiDrawDirectSeparate is not supported by the D3D12 backend");
    }

    @Override
    public void drawIndirect(GpuBufferSlice commands, int drawCount) {
        this.flushIndexedBatch();
        if (this.refused) {
            return;
        }
        gDiagIndirectCount++;
        if (dx12DiagDue()) {
            String diagName = (this.pipeline == null || !this.pipeline.isValid())
                ? "none" : this.pipeline.info().getLocation().toString();
            System.err.println("[dx12-diag] indirect=" + gDiagIndirectCount
                + " pipeline=" + diagName + " drawCount=" + drawCount);
        }
        if (!this.pushDescriptors()) {
            return;
        }
        if (!Dx12Native.dx12DrawIndirect(this.ctx,
            ((Dx12GpuBuffer) commands.buffer()).handle(), commands.offset(), drawCount)) {
            throw new IllegalStateException("dx12DrawIndirect failed");
        }
    }
}
