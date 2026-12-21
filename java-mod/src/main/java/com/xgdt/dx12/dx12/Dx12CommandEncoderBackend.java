package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.commands.GpuFence;
import com.mojang.renderpearl.backend.api.CommandEncoderBackend;
import com.mojang.renderpearl.api.commands.GpuQueryPool;
import com.mojang.renderpearl.api.commands.RenderPass;
import com.mojang.renderpearl.backend.api.RenderPassBackend;
import com.mojang.renderpearl.api.commands.RenderPassDescriptor;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import com.mojang.renderpearl.api.buffers.TransientMemory;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.OptionalDouble;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import org.joml.Vector4fc;
import org.jspecify.annotations.Nullable;

/**
 * D3D12 {@link CommandEncoderBackend}, mirroring the official
 * {@code VulkanCommandEncoder}.
 *
 * The native context owns two command allocators + a fence. {@link #submit()}
 * executes the recorded command list, signals the fence, and waits for the
 * value-2 completion (vanilla double-buffered submit).
 *
 * P3 scope: submit / copy / clear / render-pass lifecycle / timestamp queries.
 * Draw commands arrive with the P4 pipeline layer.
 */
@Environment(EnvType.CLIENT)
public class Dx12CommandEncoderBackend implements CommandEncoderBackend {
    private final long ctx;
    private final @Nullable Dx12Device device;
    private final Dx12TransientMemory transientMemory;
    private final List<Runnable> pendingCallbacks = new ArrayList<>();
    private @Nullable Dx12RenderPassBackend currentRenderPass;
    /**
     * Opt-in GPU timing scope gate for the Java-emitted main world render pass (X-033 follow-up).
     *
     * <p>Mirrors the native session and bench gate exactly: only {@code DX12_GPU_TIMING=1} emits
     * the {@code world_raster} timestamp pair. The default-off path performs no JNI call and
     * records nothing on the command list.
     */
    private static final boolean GPU_TIMING_SCOPE_REQUESTED =
        gpuTimingScopeRequested(System.getenv("DX12_GPU_TIMING"));
    /**
     * P42：标记当前 submit() 走的是 ASYNC 路径。
     * P33 fix：命令列表的 begin / allocator reset 现在由**主线程**在帧开始时负责
     * （{@link #ensureListOpen()} → dx12BeginCommandList，内部按 fenceValue-2 等待
     * allocator 不再被 GPU 占用）。渲染线程只做 Close + ExecuteCommandLists + Present，
     * 因此不会与主线程的录制竞争同一 allocator。
     */
    private boolean inAsyncSubmit = false;
    /**
     * P61（多帧飞行-延迟结算）：本帧提交已交给渲染线程、但尚未结算完成。
     *
     * <p>原实现在 submit() 末尾阻塞等待 dx12AsyncRenderWaitComplete（渲染线程
     * Close+Execute+Signal，实测 0.09-0.11ms/帧），该等待落在帧关键路径上。
     * 现在改为把结算推迟到下一帧真正开始录制时（{@link #ensureListOpen()}）——
     * 中间隔着 MC 的 extract（P50 实测 0.19-0.28ms），渲染线程早已完成提交，
     * 主线程基本不再阻塞。
     */
    private boolean pendingSubmit = false;
    /** P27：图集合成 pass 结束后 dump 图集纹理（定位按钮纹理错乱）。 */
    private static final int MAX_ATLAS_DUMPS = 14;
    private static final java.util.Set<Long> gDumpedAtlas = new java.util.HashSet<>();
    /**
     * P27: 按 ctx 记录待 submit 后 dump 的图集 pass。
     * 必须按 ctx 分组 + 只消费自己 ctx 的列表：atlas 上传（uploadInitialContents）在
     * 一次性 encoder 上连续创建多个 blit/interpolate pass，若用单一 pending 会被后续
     * pass 覆盖；若用全局 static 列表会被其它 encoder 的 submit() 抢消费（此时本 ctx
     * 命令尚未提交 GPU，读回全 0）。submit() 里 dx12Submit 提交 GPU 后执行 dump，
     * deviceWaitIdle 才能读到真实内容。
     */
    private static final java.util.Map<Long, java.util.List<Dx12RenderPassBackend>>
        gPendingAtlasByCtx = new java.util.HashMap<>();

    /** 26.4 的 clearStencilTexture 没有原生实现，只提示一次。 */
    private static final java.util.concurrent.atomic.AtomicBoolean STENCIL_UNSUPPORTED =
        new java.util.concurrent.atomic.AtomicBoolean();

    /**
     * Sub-rectangle render passes (render area != full attachment) are only produced by
     * {@code GuiItemAtlas.drawToSlot()} in the whole client. Log the first few so the atlas
     * geometry is readable in latest.log without DX12_LOG_VERBOSE=1's per-pass flood.
     */
    private static final java.util.concurrent.atomic.AtomicInteger sSubRectPassLogs =
        new java.util.concurrent.atomic.AtomicInteger();

    /**
     * Render-pass plan counters. 26.4 has exactly one multi-subpass layout in the client jar
     * ({@code RenderPassLayouts.OIT}, five subpasses); it is refused because its shaders need
     * input attachments this backend cannot bind (see {@link #refusalReason}). The counters make
     * the emulation and the refusal observable without a capture.
     */
    static long gMultiSubpassPasses = 0L;
    static long gSubpassTransitions = 0L;
    static long gRefusedRenderPasses = 0L;
    private static final java.util.concurrent.atomic.AtomicBoolean sMultiSubpassLogged =
        new java.util.concurrent.atomic.AtomicBoolean();
    private static final java.util.concurrent.atomic.AtomicBoolean sRefusalLogged =
        new java.util.concurrent.atomic.AtomicBoolean();

    /** P38 诊断：submit()（共享 encoder = 每帧）后读回 16×16 lightmap，验证内容与朝向。 */
    private static final int MAX_LIGHTMAP_DUMPS = 5;
    private static final int LIGHTMAP_DUMP_INTERVAL = 120;
    private static int dx12DebugLightmapTick = 0;
    private static int dx12DebugLightmapDumps = 0;

    // -----------------------------------------------------------------------
    // P3 帧时间插桩（仅 DX12_PROF=1 时启用，正常游玩零开销）
    // 目的：量化 submit() 内部各同步阶段（RECORDING_READY 握手 / 等提交完成）
    // 与帧间隔的耗时，用于判断多帧飞行 FrameManager 的实际可回收收益。
    // -----------------------------------------------------------------------
    private static final int PROF_INTERVAL = 300;
    private static long gProfAsyncFrames = 0;
    private static long gProfLastSubmitNs = 0;
    private static long gProfIntervalNs = 0;
    private static long gProfRecordingReadyNs = 0;
    private static long gProfWaitSubmitNs = 0;
    private static long gProfTotalNs = 0;

    public Dx12CommandEncoderBackend() {
        this(null);
    }

    public Dx12CommandEncoderBackend(@Nullable Dx12Device device) {
        this.device = device;
        this.ctx = Dx12Native.dx12CreateCommandEncoder();
        if (this.ctx == 0) {
            throw new IllegalStateException("dx12CreateCommandEncoder returned a null handle");
        }
        this.transientMemory = new Dx12TransientMemory(this.ctx, this::ensureListOpen);
        // P33 fix：在构造函数中打开命令列表。beginCommandList 现在是幂等的
        // （C++ 侧若 listOpen=1 则跳过 Reset），因此 submit() 可安全再次调用而
        // 不会触发 allocator Reset E_FAIL。这确保了 self-test 等一次性路径的
        // recording 方法（writeToBuffer 等）能在 listOpen=1 的状态下执行。
        Dx12Native.dx12BeginCommandList(this.ctx);
    }

    /** Native CommandContext* handle (used by surface blit + render pass). */
    long nativeHandle() {
        return this.ctx;
    }

    /**
     * P33：懒加载打开命令列表。dx12BeginCommandList 是幂等的（C++ 侧若 listOpen=1
     * 则跳过 Reset），因此重复调用安全；列表未打开时会执行 allocator reset（内部按
     * fenceValue-2 等待 GPU 释放该 allocator）并 Reset 命令列表，随后录制命令。
     */
    private void ensureListOpen() {
        // P61：结算上一帧挂起的提交。必须在读取 listOpen **之前**完成——渲染线程
        // 的 submitCommandList 会 Close 旧列表（listOpen 1→0），若先读 listOpen
        // 可能读到它尚未 Close 的中间态而跳过 begin，主线程随即写进一条正在被
        // 渲染线程关闭/提交的列表（数据竞争）。
        settlePendingSubmit();
        if (!Dx12Native.dx12IsListOpen(this.ctx)) {
            // P33 fix：ASYNC 路径下 begin/Reset 由主线程负责（渲染线程不再触碰
            // allocator/list），因此这里直接打开即可，不存在与渲染线程竞争的问题。
            Dx12Native.dx12BeginCommandList(this.ctx);
        }
    }

    /**
     * P61：结算上一帧挂起的异步提交（{@link #pendingSubmit}）。
     *
     * <p>调用点必须早于下一帧的 dx12BeginCommandList：beginCommandList 会读写
     * ctx 的 fenceValue / currentListSlot / commandList / resourceState，这些状态
     * 同时被渲染线程的 submitCommandList（Close + ExecuteCommandLists + Signal）
     * 修改，未结算就 Reset 会产生数据竞争。
     */
    private void settlePendingSubmit() {
        if (!this.pendingSubmit) {
            return;
        }
        this.pendingSubmit = false;
        final boolean prof = Dx12Native.PROF;
        long t0 = prof ? System.nanoTime() : 0L;
        boolean completed = Dx12Native.dx12AsyncRenderWaitComplete(this.ctx, 10_000L);
        if (prof) gProfWaitSubmitNs += System.nanoTime() - t0;
        if (!completed) {
            System.err.println("[dx12] [P33] asyncRenderWaitComplete timeout! ctx=0x"
                + Long.toHexString(this.ctx));
            System.err.flush();
        }
    }

    private static long textureHandle(GpuTexture texture) {
        return ((Dx12GpuTexture) texture).handle();
    }

    private static long bufferHandle(GpuBuffer buffer) {
        return ((Dx12GpuBuffer) buffer).handle();
    }

    /** P3 插桩：纳秒 -> 毫秒，保留两位小数。 */
    private static double profMs(double ns) {
        return Math.round(ns * 1e-6 * 100.0) / 100.0;
    }

    // -----------------------------------------------------------------------
    // Transient memory
    // -----------------------------------------------------------------------

    @Override
    public TransientMemory transientMemory() {
        return this.transientMemory;
    }

    // -----------------------------------------------------------------------
    // Render pass
    // -----------------------------------------------------------------------

    @Override
    public RenderPassBackend createRenderPass(RenderPassDescriptor descriptor) {
        // 26.4 puts the attachment list on the descriptor and the colour/depth/input split on the
        // layout's Subpass. The plan owns that mapping (and the clear-on-first-use policy) so the
        // emulation and its refusals can be unit-tested without a device.
        Dx12RenderPassPlan plan = Dx12RenderPassPlan.create(descriptor);
        String refusal = refusalReason(plan);
        RenderPass.RenderArea area = plan.renderArea();
        int x = area == null ? 0 : area.x();
        int y = area == null ? 0 : area.y();
        int w = area == null ? plan.width() : area.width();
        int h = area == null ? plan.height() : area.height();

        // 26.4 reference semantics for a render pass (GlCommandEncoder and the Vulkan backend both
        // do exactly this):
        //   viewport = the FULL attachment           -> glViewport(0,0,W,H) / setViewport(0,0,outW,outH)
        //   scissor  = descriptor.renderArea()       -> glScissor(area)     / setScissor(area)
        // The render area is a CLIP rectangle, never a viewport. dx12BeginRenderPass takes one rect
        // and applies it to BOTH, so hand it the attachment size here and re-apply the render area
        // as the scissor right afterwards (below).
        //
        // This matters for exactly one pass in the client: GuiItemAtlas.drawToSlot() sets the render
        // area to a single 16*guiScale slot of the UI item atlas (the only sub-rectangle render area
        // in the jar). Its projection spans the WHOLE atlas (textureSize x textureSize) and the pose
        // is translated to the slot in atlas pixels, so with the area used as the viewport the item
        // was rendered at slotSize/textureSize scale (64/512 = 1/8 at guiScale 4) and then stretched
        // by the hotbar blit -> item icons "super super small, you can barely see them".
        int fullWidth = plan.width();
        int fullHeight = plan.height();

        // P33：确保命令列表已打开
        this.ensureListOpen();
        if (refusal == null) {
            this.beginSubpassNative(plan);
            boolean subRectPass = x != 0 || y != 0 || w != fullWidth || h != fullHeight;
            if (subRectPass) {
                // dx12BeginRenderPass left the scissor at the render area; re-apply it explicitly so
                // a rejected rect is visible. Raw GL-style bounds are preserved for the flipY atlas
                // pipeline, exactly as before this change.
                boolean scissorOk = Dx12Native.dx12SetScissor(this.ctx, x, y, w, h);
                if (!scissorOk) {
                    System.err.println("[dx12-java] render-area scissor (" + x + "," + y + " "
                        + w + "x" + h + ") was rejected; this pass stays clipped to "
                        + fullWidth + "x" + fullHeight);
                    System.err.flush();
                }
                if (sSubRectPassLogs.getAndIncrement() < 4) {
                    System.err.println("[dx12-java] sub-rectangle render pass: attachment="
                        + fullWidth + "x" + fullHeight + " area=" + x + "," + y + " " + w + "x" + h
                        + " -> viewport=0,0 " + fullWidth + "x" + fullHeight
                        + " scissor=" + (scissorOk ? "area" : "REJECTED"));
                    System.err.flush();
                }
            }
            if (plan.isMultiSubpass()) {
                ++gMultiSubpassPasses;
                if (sMultiSubpassLogged.compareAndSet(false, true)) {
                    System.err.println("[dx12-java] multi-subpass render pass '"
                        + plan.layout().name() + "': " + plan.subpassCount() + " subpasses, "
                        + plan.attachments().size() + " attachments (dontLoad="
                        + plan.dontLoadCount() + " dontStore=" + plan.dontStoreCount()
                        + "); emulated as one native pass per subpass (D3D12 has no subpasses). "
                        + "Clears are applied once at each attachment's first colour/depth use; "
                        + "load/store hints are preserved across the end/begin barrier pair.");
                    System.err.flush();
                }
            }
        } else {
            // Refuse explicitly instead of recording draws into the current (wrong) attachment set.
            // This is the path OIT would take if DX12_ALLOW_OIT=1 bypasses the
            // GameRenderer.useImprovedTransparency() gate.
            ++gRefusedRenderPasses;
            if (sRefusalLogged.compareAndSet(false, true)) {
                System.err.println("[dx12-java] REFUSED render pass '" + plan.layout().name()
                    + "' (" + plan.subpassCount() + " subpasses, " + plan.attachments().size()
                    + " attachments): " + refusal + ". No draw is recorded and the native pass "
                    + "stays closed; rendering into subpass-0 attachments would be wrong. "
                    + "Improved transparency / OIT is disabled on this backend by "
                    + "Dx12OitSupport (see GameRendererOitMixin); DX12_ALLOW_OIT=1 only keeps the "
                    + "vanilla OIT pass for diagnosis.");
                System.err.flush();
            }
        }

        RenderPassDescriptor.Attachment firstColor = firstColorAttachment(plan, 0);
        boolean hasDepth = plan.hasDepthAt(0);
        long colorTargetHandle = firstColor == null ? 0L
            : textureHandle(firstColor.textureView().texture());
        // P28/P31：识别「离屏图集合成 pass」（GuiItemAtlas / PictureInPicture），其特征是
        // color[0] 的 usage == 13 = COPY_DST|TEXTURE_BINDING|RENDER_ATTACHMENT（GpuTexture 位常量
        // 1|4|8）且带 depth attachment（color depth usage==9，lightmap 则无 depth）。
        // 这类 pass 用 invertY=true 的正交投影渲染，其内容随后以 GL 自底向上的 UV 约定采样，
        // 在 D3D12（NDC Y 向上）下需要 flipY 变体管线（shader 注入 gl_Position.y 取反）修正。
        //
        // 注意：绝不能用 usage == 15（=COPY_DST|COPY_SRC|TEXTURE_BINDING|RENDER_ATTACHMENT，主窗口
        // MainTarget / TextureAtlas 的通用特征）。此前误用 15 导致每帧主窗口 pass 被判定为
        // 「离屏图集 pass」，对 item_cutout/entity_cutout 注入 Y 翻转并翻转 scissor，使 GUI 图标
        // 镜像/错位、按钮底图裁剪区错乱（实测日志中 854x480 主 pass 命中 4920 次）。
        boolean flipY = false;
        if (hasDepth && firstColor != null && firstColor.textureView() != null) {
            int usage = ((Dx12GpuTexture) firstColor.textureView().texture()).usage();
            if (usage == 13) {
                flipY = true;
                // 每个离屏 pass 都会命中（实测单次启动 6 万+ 次），必须走 verbose 门控。
                if (Dx12Native.LOG_VERBOSE) {
                    System.err.println("[dx12-java] [P28] flipY=true for offscreen GUI atlas/PIP pass ("
                        + fullWidth + "x" + fullHeight + ")");
                    System.err.flush();
                }
            }
        }
        // P6 诊断：打印 pass 尺寸 + Java 调用来源（P29：getStackTrace() 开销大，
        // 仅 DX12_LOG_VERBOSE=1 时输出，避免图集上传时每帧数百次堆栈遍历）。
        if (Dx12Native.LOG_VERBOSE) {
            StackTraceElement[] st = Thread.currentThread().getStackTrace();
            StringBuilder sb = new StringBuilder();
            sb.append("createRenderPass: ").append(w).append('x').append(h)
                .append(" area=").append(x).append(',').append(y)
                .append(hasDepth ? " depth=yes" : " depth=no").append(" from:");
            int shown = 0;
            for (int i = 3; i < st.length && shown < 6; ++i) {
                String cn = st[i].getClassName();
                int dot = cn.lastIndexOf('.');
                sb.append(' ').append(dot >= 0 ? cn.substring(dot + 1) : cn)
                    .append('.').append(st[i].getMethodName());
                shown++;
            }
            System.err.println("[dx12-java] " + sb);
            System.err.flush();
        }
        Dx12RenderPassBackend pass = new Dx12RenderPassBackend(this.device, this.ctx, this, plan,
            area, fullWidth, fullHeight, hasDepth, colorTargetHandle, flipY, refusal != null);
        this.currentRenderPass = pass;
        return pass;
    }

    /**
     * Why this layout cannot be executed by the current backend, or {@code null} when it can.
     *
     * <p>Input attachments are the hard limit. 26.4's OIT shaders declare
     * {@code layout(input_attachment_index=N) uniform subpassInput} and read it with
     * {@code subpassLoad}. SPIRV-Cross <em>does</em> emit an HLSL {@code Texture2D} for that load
     * (a local translation probe shows {@code DepthBoundsSampler : register(t1)}, for example),
     * but the input attachment never appears in the {@code Dx12BindGroupEntry} table
     * ({@code entries=[]} for the blit shader; only {@code Projection} for the cull shader), so the
     * native pipeline reflection sees an SRV register it cannot declare and applies its SKIP-POLICY
     * ({@code renderer/crates/native/src/state.rs: create_graphics_pipeline}). Even if the PSO were
     * built, there is no runtime path that binds a raw {@code GpuTextureView} for
     * {@code setUniform(String, view)}. Emulating the subpass structure without that binding would
     * render the stage outputs into the wrong attachments, so the pass is refused as a whole.
     */
    static @Nullable String refusalReason(Dx12RenderPassPlan plan) {
        if (!plan.allSubpassesRenderable()) {
            return "a subpass binds no colour or depth attachment";
        }
        if (plan.hasInputAttachments()) {
            return "it uses input attachments (GLSL subpassInput), which this backend cannot bind";
        }
        if (plan.hasFeedbackLoop()) {
            return "a subpass reads an attachment it also binds as colour/depth";
        }
        if (plan.hasUnusedColorSlot()) {
            return "it has an unused colour slot and dx12BeginRenderPass compacts zero handles "
                + "(the RTV would no longer match the pipeline's target slots)";
        }
        return null;
    }

    private static RenderPassDescriptor.@Nullable Attachment firstColorAttachment(
        Dx12RenderPassPlan plan, int subpassIndex) {
        for (int index : plan.colorAttachments(subpassIndex)) {
            if (index >= 0) {
                return plan.attachment(index);
            }
        }
        return null;
    }

    /**
     * Strict opt-in gate for the Java-emitted render-pass timing scopes: only the exact value
     * {@code "1"} enables them, matching the native session and bench gate. Unset, {@code 0},
     * {@code true}, whitespace and every other value keep the zero-JNI default path.
     */
    static boolean gpuTimingScopeRequested(@Nullable String value) {
        return "1".equals(value);
    }

    /** True when this process opted into the Java-emitted render-pass timing scopes. */
    static boolean renderPassTimingScopeRequested() {
        return GPU_TIMING_SCOPE_REQUESTED;
    }

    /**
     * True for the 26.4 vanilla main world render pass descriptor labels.
     *
     * <p>Verified against the deobfuscated 26.4 client ({@code LevelRenderer.addMainPass}): its
     * label supplier returns {@code "Solid"} on the improved-transparency path and {@code "Main"}
     * otherwise. No other pass in the frame graph / render-pass call sites uses these labels
     * (sky, clouds, outline, see-through, always-on-top, water mask and OIT have their own), so
     * matching exactly these two keeps the scope bounded to the main world raster pass.
     */
    static boolean isWorldRasterPassLabel(@Nullable String label) {
        return "Main".equals(label) || "Solid".equals(label);
    }

    /**
     * Map a 26.4 render-pass descriptor label to its additive {@code dx12GpuTimingScope}
     * selector, or {@code 0} for a pass that is not one of the bounded world-raster scopes.
     *
     * <p>{@code Main}/{@code Solid} keep selector {@code 1} ({@code world_raster}). The labels
     * below are the remaining world frame-graph labels from 26.4 {@code LevelRenderer}
     * ({@code addSkyPass}, {@code addCloudsPass}, {@code executeWaterMask}, {@code executeOutline},
     * {@code executeSeeThrough}, {@code executeAlwaysOnTop}); they are case- and
     * whitespace-exact. {@code Terrain} (the refused OIT layout), {@code Blit sky}/{@code Blit
     * clouds} (debug groups inside another pass), GUI/HUD/LOD labels and every unknown or null
     * label stay at {@code 0} and record nothing.
     */
    static int timingScopeForPassLabel(@Nullable String label) {
        if (label == null) {
            return 0;
        }
        if (isWorldRasterPassLabel(label)) {
            return Dx12Native.GPU_TIMING_SCOPE_WORLD_RASTER;
        }
        return switch (label) {
            case "Sky" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_SKY;
            case "Clouds" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_CLOUDS;
            case "Water mask" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_WATER_MASK;
            case "Outline" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_OUTLINE;
            case "See through features" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_SEE_THROUGH;
            case "Always on top features" -> Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP;
            case "Integrate always on top depth" ->
                Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH;
            default -> 0;
        };
    }

    /**
     * Open the opt-in GPU timestamp span for the 26.4 world render pass described by {@code plan}.
     *
     * <p>Called immediately after {@code dx12BeginRenderPass} (so the pass-attachment transitions
     * and clears are excluded) and only when the pass was not refused. Default off: one boolean
     * test, no JNI call, no command-list change.
     */
    void beginRenderPassTimingScope(Dx12RenderPassPlan plan) {
        if (!GPU_TIMING_SCOPE_REQUESTED) {
            return;
        }
        int scope = timingScopeForPassLabel(plan.label());
        if (scope != 0) {
            Dx12Native.dx12GpuTimingScope(this.ctx, scope, true);
        }
    }

    /**
     * Close the render-pass timing span opened by {@link #beginRenderPassTimingScope} immediately
     * before {@code dx12EndRenderPass} (so the end-of-pass attachment restore is excluded). The
     * caller passes the selector returned by the render-pass backend, so begin and end always
     * name the same scope; {@code 0} records nothing.
     */
    void endRenderPassTimingScope(int scope) {
        if (GPU_TIMING_SCOPE_REQUESTED && scope != 0) {
            Dx12Native.dx12GpuTimingScope(this.ctx, scope, false);
        }
    }

    /**
     * Record the native begin for the plan's active subpass.
     *
     * <p>Called once by {@link #createRenderPass} for subpass 0 and by
     * {@link Dx12RenderPassBackend#nextSubpass()} after it ends the previous native pass. The
     * attachment arrays are built from the flat attachment list through the subpass indices, so a
     * layout whose subpasses use different targets (OIT: 2, 3, 4/5, 6, 0) lands on the right RTVs.
     */
    void beginSubpassNative(Dx12RenderPassPlan plan) {
        RenderPassLayout.Subpass subpass = plan.subpass();
        int subpassIndex = plan.currentSubpassIndex();
        var colorIndices = subpass.colorAttachments();
        int colorCount = colorIndices.size();
        long[] colorTextures = new long[colorCount];
        int[] colorMips = new int[colorCount];
        byte[] colorClearFlags = new byte[colorCount];
        float[] clearColors = new float[colorCount * 4];
        int clearCount = 0;
        for (int i = 0; i < colorCount; ++i) {
            int index = colorIndices.getByte(i);
            if (index < 0) {
                continue;
            }
            RenderPassDescriptor.Attachment attachment = plan.attachment(index);
            GpuTextureView view = attachment.textureView();
            colorTextures[i] = ((Dx12GpuTexture) view.texture()).handle();
            // P3b：把 view 的 base mip 传给 native RTV（TextureAtlas 对 mipViews[level]
            // 逐级上传；此前 RTV 恒绑 mip0 → 图集 mip1+ 从未写入）。
            if (view instanceof Dx12GpuTextureView dx12View) {
                colorMips[i] = dx12View.baseMip();
            }
            var clear = attachment.clearValue();
            if (clear != null && clear.color() != null
                && plan.shouldClear(subpassIndex, index)) {
                Vector4fc color = clear.color();
                colorClearFlags[i] = 1;
                clearColors[i * 4] = color.x();
                clearColors[i * 4 + 1] = color.y();
                clearColors[i * 4 + 2] = color.z();
                clearColors[i * 4 + 3] = color.w();
                ++clearCount;
            }
        }

        long depthTexture = 0L;
        int depthMip = 0;
        byte depthClearFlag = 0;
        double depthClearValue = 0.0;
        int depthIndex = subpass.depthStencilAttachment();
        if (depthIndex >= 0) {
            RenderPassDescriptor.Attachment depthAttachment = plan.attachment(depthIndex);
            GpuTextureView depthView = depthAttachment.textureView();
            depthTexture = ((Dx12GpuTexture) depthView.texture()).handle();
            if (depthView instanceof Dx12GpuTextureView dx12View) {
                depthMip = dx12View.baseMip();
            }
            var clear = depthAttachment.clearValue();
            if (clear != null && plan.shouldClear(subpassIndex, depthIndex)) {
                depthClearFlag = 1;
                depthClearValue = clear.depth();
                ++clearCount;
            }
        }

        Dx12Native.dx12BeginRenderPass(this.ctx, colorTextures, colorMips,
            colorClearFlags, clearColors, depthTexture, depthMip,
            depthClearFlag, depthClearValue, 0, 0, plan.width(), plan.height());
        this.beginRenderPassTimingScope(plan);
        if (Dx12Native.LOG_VERBOSE || (plan.isMultiSubpass() && gSubpassTransitions < 8)) {
            System.err.println("[dx12-java] subpass-begin " + plan.describeSubpass()
                + " clears=" + clearCount + " viewport=0,0 " + plan.width() + "x" + plan.height());
            System.err.flush();
        }
    }

    @Override
    public void submitRenderPass() {
        Dx12RenderPassBackend pass = this.currentRenderPass;
        if (pass != null) {
            // The indexed batch records its native draws at flush time; it must run before the
            // pass closes, otherwise queued terrain draws would be silently dropped.
            pass.flushIndexedBatch();
            int timingScope = pass.timingScope();
            if (timingScope != 0) {
                this.endRenderPassTimingScope(timingScope);
            }
        }
        Dx12Native.dx12EndRenderPass(this.ctx);
        this.currentRenderPass = null;
        // P27 诊断：animate_sprite_blit / interpolate 图集合成 pass 结束 → 记录待 dump 的 pass。
        // 注意：dx12EndRenderPass 只在命令列表上记录 draw，GPU 要等 submit() 的
        // dx12Submit 才真正执行。因此 dump 必须推迟到 submit() 之后执行，否则
        // dbgReadbackTexturePixels 的 deviceWaitIdle 等待不到未提交的命令，读回全 0。
        // P29：dump 含 deviceWaitIdle，整条 P27 链路仅在 DX12_LOG_VERBOSE=1 时启用。
        if (Dx12Native.LOG_VERBOSE && pass != null && gDumpedAtlas.size() < MAX_ATLAS_DUMPS) {
            String loc = pass.pipelineLocation();
            if (loc != null && (loc.contains("animate") || loc.contains("sprite"))) {
                gPendingAtlasByCtx.computeIfAbsent(this.ctx, k -> new ArrayList<>()).add(pass);
                System.err.println("[dx12-java] P27 pending atlas dump ctx=0x"
                    + Long.toHexString(this.ctx)
                    + " pass=" + loc + " colorTex=0x" + Long.toHexString(pass.colorTargetHandle())
                    + " area=" + pass.areaX() + "," + pass.areaY()
                    + " " + pass.areaWidth() + "x" + pass.areaHeight());
                System.err.flush();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Clears
    // -----------------------------------------------------------------------

    @Override
    public void clearColorTexture(GpuTexture colorTexture, Vector4fc clearColor) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12ClearColorTexture(this.ctx, textureHandle(colorTexture),
            clearColor.x(), clearColor.y(), clearColor.z(), clearColor.w());
    }

    @Override
    public void clearColorAndDepthTextures(GpuTexture colorTexture, Vector4fc clearColor,
        GpuTexture depthTexture, double clearDepth) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12ClearColorTexture(this.ctx, textureHandle(colorTexture),
            clearColor.x(), clearColor.y(), clearColor.z(), clearColor.w());
        Dx12Native.dx12ClearDepthTexture(this.ctx, textureHandle(depthTexture), clearDepth);
    }

    /**
     * 26.3 added a leading {@code mipLevel} to this overload. The DirectXmod native helpers
     * ({@code dx12ClearColorTextureRegion} / {@code dx12ClearDepthTextureRegion}) only clear
     * subresource 0, so the level is validated but otherwise not forwarded.
     */
    /** 26.4 dropped this overload from {@link CommandEncoderBackend}; kept for mod callers. */
    public void clearColorAndDepthTextures(GpuTexture colorTexture, Vector4fc clearColor,
        GpuTexture depthTexture, double clearDepth, int mipLevel, int regionX, int regionY,
        int regionWidth, int regionHeight) {
        if (mipLevel != 0) {
            System.err.println("[dx12-java] clearColorAndDepthTextures: mipLevel " + mipLevel
                + " requested but the native region clear only targets mip 0; clearing mip 0");
        }
        // P33：确保命令列表已打开
        this.ensureListOpen();
        // P3b fix：GuiItemAtlas 槽位 STALE 重绘前只清该槽位矩形区域。原实现忽略
        // region 整图清空 → 滚动/翻页触发任意槽位重绘时把整张物品图集抹掉，其它
        // 已烘好的槽位图标（图集区域仍标记有效、不再触发重绘）随之消失。
        Dx12Native.dx12ClearColorTextureRegion(this.ctx, textureHandle(colorTexture),
            clearColor.x(), clearColor.y(), clearColor.z(), clearColor.w(),
            regionX, regionY, regionWidth, regionHeight);
        Dx12Native.dx12ClearDepthTextureRegion(this.ctx, textureHandle(depthTexture),
            clearDepth, regionX, regionY, regionWidth, regionHeight);
    }

    /**
     * 26.4 added clearStencilTexture(). The native backend has no stencil-only clear primitive
     * (vanilla does not use the stencil buffer for any render pass), so this records the request
     * once and is otherwise a no-op instead of clearing the depth plane unexpectedly.
     */
    @Override
    public void clearStencilTexture(GpuTexture stencilTexture, byte clearStencil) {
        if (!STENCIL_UNSUPPORTED.getAndSet(true)) {
            System.err.println("[dx12-java] clearStencilTexture() requested but the D3D12 backend "
                + "has no stencil-only clear; the stencil plane is left untouched");
            System.err.flush();
        }
    }

    @Override
    public void clearDepthTexture(GpuTexture depthTexture, double clearDepth) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12ClearDepthTexture(this.ctx, textureHandle(depthTexture), clearDepth);
    }

    // -----------------------------------------------------------------------
    // Copies
    // -----------------------------------------------------------------------

    @Override
    public void writeToBuffer(GpuBufferSlice destination, ByteBuffer data) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        // 与官方 VulkanCommandEncoder.writeToBuffer 对齐：直接上传，不做 NaN 检测/替换。
        // 若数据含 NaN（例如投影矩阵 near/far 异常），应在源头修复，而非在上传时暴力覆盖。
        // 暴力替换会把整块顶点数据也错误地覆写，导致黑屏（P7 根因定位）。
        GpuBufferSlice staging = this.transientMemory.uploadStaging(data, 1,
            GpuBuffer.USAGE_COPY_SRC);
        Dx12Native.dx12CopyBuffer(this.ctx, bufferHandle(staging.buffer()), staging.offset(),
            bufferHandle(destination.buffer()), destination.offset(), data.remaining());
    }

    @Override
    public void copyToBuffer(GpuBufferSlice source, GpuBufferSlice target) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        // P22 诊断：记录 copyToBuffer 参数，排查缓冲区大小不足（P29：仅 verbose）。
        // 注意：copyToBuffer 由图集/区块/实体的 StagingBuffer 上传路径每帧调用数十次，
        // 且 System.err.printf 会绕过 log4j 直写控制台，无条件打印会造成每帧同步 I/O
        // （P53 采样中表现为 writeBytes 热点）——必须门控。
        if (Dx12Native.LOG_VERBOSE) {
            System.err.printf("[dx12-java] copyToBuf srcBuf=%x srcOff=%d srcLen=%d dstBuf=%x dstOff=%d%n",
                bufferHandle(source.buffer()), (int)source.offset(), (int)source.length(),
                bufferHandle(target.buffer()), (int)target.offset());
            System.err.flush();
        }
        Dx12Native.dx12CopyBuffer(this.ctx, bufferHandle(source.buffer()), source.offset(),
            bufferHandle(target.buffer()), target.offset(), source.length());
    }

    @Override
    public void writeToTexture(GpuTexture destination, ByteBuffer source, int mipLevel,
        int depthOrLayer, int destX, int destY, int width, int height) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        GpuBufferSlice staging = this.transientMemory.uploadStaging(source, 1,
            GpuBuffer.USAGE_COPY_SRC);
        Dx12Native.dx12WriteToTexture(this.ctx, bufferHandle(staging.buffer()), staging.offset(),
            width, height, textureHandle(destination), mipLevel, depthOrLayer, destX, destY);
    }

    @Override
    public void copyBufferToTexture(GpuBufferSlice source, int sourceX, int sourceY,
        int sourceWidth, int sourceHeight, GpuTexture destination, int destinationX,
        int destinationY, int copyWidth, int copyHeight, int mipLevel, int arrayLayer) {
        // P54 fix：必须显式确保命令列表已打开。此前该路径依赖 uploadStaging 内部的
        // staging->DEFAULT 拷贝顺带调用 ensureListOpen；P54 将 uploadStaging 改为纯
        // CPU 侧的块内映射写入（不再录制任何 GPU 命令）后，这里就会在帧外资源重载
        // （SpriteContents mip 上传 / 图集动画）时抛
        // "dx12CopyBufferToTexture: no open command list" → 图集/字体纹理上传失败
        // → 白屏 + 五颜六色闪烁。
        this.ensureListOpen();
        int texelSize = destination.getFormat().blockSize();
        long skipTexels = (long) sourceX + (long) sourceY * sourceWidth;
        long skipBytes = skipTexels * texelSize;
        Dx12Native.dx12CopyBufferToTexture(this.ctx, bufferHandle(source.buffer()),
            source.offset() + skipBytes, sourceWidth, sourceHeight,
            textureHandle(destination), mipLevel, arrayLayer,
            destinationX, destinationY, copyWidth, copyHeight);
    }

    /**
     * 26.4 removed the {@code Runnable} callback parameter from the interface method.
     */
    @Override
    public void copyTextureToBuffer(GpuTexture source, GpuBuffer destination, long offset,
        int mipLevel, int x, int y, int width, int height) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12CopyTextureToBuffer(this.ctx, textureHandle(source), mipLevel, 0,
            x, y, width, height, bufferHandle(destination), offset);
    }

    /** Mod-internal helper: same as the interface method plus an after-submit callback. */
    public void copyTextureToBuffer(GpuTexture source, GpuBuffer destination, long offset,
        Runnable callback, int mipLevel) {
        this.copyTextureToBuffer(source, destination, offset, callback, mipLevel,
            0, 0, source.getWidth(mipLevel), source.getHeight(mipLevel));
    }

    /** Mod-internal helper: same as the interface method plus an after-submit callback. */
    public void copyTextureToBuffer(GpuTexture source, GpuBuffer destination, long offset,
        Runnable callback, int mipLevel, int x, int y, int width, int height) {
        this.copyTextureToBuffer(source, destination, offset, mipLevel, x, y, width, height);
        // Run the callback after the next submit (mirror of the destroyQueue rotate).
        if (callback != null) {
            this.pendingCallbacks.add(callback);
        }
    }

    /**
     * Drains the readback callbacks queued by {@link #copyTextureToBuffer(GpuTexture, GpuBuffer,
     * long, Runnable, int, int, int, int, int)}.
     *
     * <p>The queue must be <em>swapped</em> before iterating: the 26.3 port kept the field
     * {@code final} and wrote {@code List<Runnable> run = this.pendingCallbacks;
     * this.pendingCallbacks.clear();}, which empties the very list the loop then iterates, so
     * every callback was silently dropped. Vanilla's {@code Screenshot} passes the callback that
     * writes the PNG and frees the readback buffer, so F2 screenshots never completed and any
     * other readback consumer hung the same way.
     */
    private void runPendingCallbacks() {
        if (this.pendingCallbacks.isEmpty()) {
            return;
        }
        List<Runnable> run = new ArrayList<>(this.pendingCallbacks);
        this.pendingCallbacks.clear();
        for (Runnable callback : run) {
            try {
                callback.run();
            } catch (RuntimeException e) {
                // A failing readback (e.g. an unwritable screenshot path) must not kill the frame.
                System.err.println("[dx12-java] readback callback failed: " + e);
                e.printStackTrace();
            }
        }
    }

    @Override
    public void copyTextureToTexture(GpuTexture source, GpuTexture destination, int mipLevel,
        int destX, int destY, int sourceX, int sourceY, int width, int height) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12CopyTextureToTexture(this.ctx, textureHandle(source),
            textureHandle(destination), mipLevel, 0, sourceX, sourceY, destX, destY, width, height);
    }

    // -----------------------------------------------------------------------
    // Fences & timestamps
    // -----------------------------------------------------------------------

    @Override
    public GpuFence createFence() {
        // 官方 VulkanCommandEncoder.createFence()：捕获当前 submit index，fence
        // 在该 encoder 的下一次提交完成后完成。官方 createCommandEncoder() 返回
        // 共享 encoder，因此一次性 encoder 上创建的 fence token（queueFencedTask /
        // StagedVertexBuffer endFrame / MappableRingBuffer rotate）也随下一次提交
        // 完成。D3D12 侧用设备级队列 fence 复现该语义：目标 = 当前 queueFenceValue
        // + 1，任何 ctx 的下一次 submit 都会推进它（见 dx12WaitForFence）。
        long fenceValue = Dx12Native.dx12GetFenceValue(this.ctx);
        long target = fenceValue + 1;
        return new GpuFence() {
            private boolean completed;

            @Override
            public boolean awaitCompletion(long timeoutMs) {
                if (!this.completed) {
                    long timeoutNs = timeoutMs > Long.MAX_VALUE / 1_000_000L
                        ? Long.MAX_VALUE
                        : timeoutMs * 1_000_000L;
                    this.completed = Dx12Native.dx12WaitForFence(
                        Dx12CommandEncoderBackend.this.ctx, target, timeoutNs);
                }
                return this.completed;
            }

            @Override
            public void close() {
                this.completed = true;
            }
        };
    }

    @Override
    public void writeTimestamp(GpuQueryPool pool, int index) {
        // P33：确保命令列表已打开
        this.ensureListOpen();
        Dx12Native.dx12WriteTimestamp(this.ctx, ((Dx12GpuQueryPool) pool).nativeHandle(), index);
    }

    // -----------------------------------------------------------------------
    // Submit lifecycle
    // -----------------------------------------------------------------------

    @Override
    public void submit() {
        if (this.currentRenderPass != null) {
            // Safety net: a pass that was never explicitly submitted must still replay its
            // queued indexed draws before the list closes, never drop them.
            this.currentRenderPass.flushIndexedBatch();
        }
        // P33 async：独立渲染线程流水线
        //
        // 流程：
        //   1. 记录当前 queue fence 值（= 上一帧的 submitQueueFence）
        //   2. 请求渲染线程开始新帧（通知它主线程已录制完毕）
        //   3. 等待渲染线程发 RECORDING_READY
        //   4. 主线程继续录制命令（render pass / clear / copy / draw）
        //   5. 通知渲染线程命令已就绪（set gEvtCommandsReady）
        //   6. 等待渲染线程完成提交 + present（submits + signal fence + present）
        //   7. 执行 post-submit 清理（transientMemory rotate、callback 等）
        //
        // P33 fix（帧序倒置修复）：allocator Reset + command list begin 由**主线程**
        //       在帧开始时完成（ensureListOpen → dx12BeginCommandList）。渲染线程
        //       只负责 Close + ExecuteCommandLists + Present，绝不再 Reset 列表——
        //       否则会丢弃主线程已录制的整帧命令，back buffer 永远不被写入，
        //       Present 只能显示未初始化内容（窗口闪烁各种颜色的根因）。

        // P61：先结算上一帧挂起的提交。正常路径已由 ensureListOpen() 结算，此处
        // 兜底（上一帧若没有任何绘制命令就不会走到 ensureListOpen）。必须早于
        // dx12AsyncRenderBeginFrame：后者要求 gAsyncRenderCtx 已被 waitComplete 置空。
        settlePendingSubmit();

        // P15 诊断：记录提交前的 fence 值
        long fenceBefore = Dx12Native.dx12GetFenceValue(this.ctx);

        // 步骤 2：请求渲染线程开始新帧
        boolean asyncStarted = Dx12Native.dx12AsyncRenderBeginFrame(this.ctx);
        if (!asyncStarted) {
            if (Dx12Native.LOG_VERBOSE) {
                System.err.println("[dx12-java] submit: SYNC fallback (no active surface or previous frame pending) fence=" + fenceBefore);
                System.err.flush();
            }
            // 无 active surface（初始化阶段或窗口未创建），回退到同步路径
            // 同步路径：确保命令列表已打开（幂等：已打开则跳过 Reset），录制命令、提交
            Dx12Native.dx12BeginCommandList(this.ctx);
            Dx12Native.dx12Submit(this.ctx);
            this.transientMemory.rotate();
            Dx12Device.dumpDebugLightmap();
            this.runPendingCallbacks();
            return;
        }

        // 异步路径：命令已由上层框架在本次 submit() 之前录制完毕，
        // 渲染线程只负责 Close + Execute + Present。
        // 注意：不在此调用 dx12BeginCommandList（列表已由录制阶段打开）。
        this.inAsyncSubmit = true;
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] submit: ASYNC path fence=" + fenceBefore);
            System.err.flush();
        }

        // P3 插桩：记录本帧起点与相对上一帧的间隔（仅 DX12_PROF=1 生效）。
        final boolean prof = Dx12Native.PROF;
        final long profStart = System.nanoTime();
        if (prof) {
            // 累加而非覆盖：否则只统计到最后一个间隔。
            if (gProfLastSubmitNs != 0) gProfIntervalNs += profStart - gProfLastSubmitNs;
            gProfLastSubmitNs = profStart;
        }

        // 步骤 3：等待渲染线程到达 RECORDING_READY。
        // 用 native 阻塞等待（WaitForSingleObject）取代原 sleep(1) 轮询：后者每帧在
        // 帧关键路径上引入约 1ms 的调度器休眠开销；阻塞等待为微秒级。超时保护不变。
        long profT0 = prof ? System.nanoTime() : 0L;
        boolean recordingReady = Dx12Native.dx12AsyncRenderWaitRecordingReady(this.ctx, 5_000L);
        if (prof) gProfRecordingReadyNs += System.nanoTime() - profT0;
        if (!recordingReady) {
            // P41：渲染线程卡死，降级到 SYNC 模式避免整个游戏崩溃
            System.err.println("[dx12] [P41] asyncRenderWaitRecordingReady timeout after 5000ms — falling back to SYNC, ctx=0x"
                + Long.toHexString(this.ctx));
            System.err.flush();
            // 清除 gAsyncRenderCtx，防止下一个 asyncBeginFrame 被 "previous frame not complete" 拒绝
            Dx12Native.dx12ClearAsyncRenderCtx();
            Dx12Native.dx12BeginCommandList(this.ctx);
            Dx12Native.dx12Submit(this.ctx);
            this.transientMemory.rotate();
            this.runPendingCallbacks();
            return;
        }

        // 步骤 4：命令已由上层框架在此 submit() 之前录制完毕（render pass、clear、copy、draw）
        //         无需额外操作。

        // 步骤 5：通知渲染线程所有命令已入队
        Dx12Native.dx12AsyncSendCommandsReady(this.ctx);

        // 步骤 6（P61 多帧飞行-延迟结算）：本帧**不再**阻塞等待渲染线程完成提交。
        // 渲染线程此刻开始 Close+Execute+Signal+Present；主线程直接返回，把结算
        // 推迟到下一帧 ensureListOpen()/submit() 开头——中间隔着 MC 的 extract
        //（P50 实测 0.19-0.28ms），届时渲染线程早已完成，等待≈0。
        // 正确性：结算仍早于下一次 beginCommandList（见 settlePendingSubmit）。
        this.pendingSubmit = true;

        // 步骤 7：post-submit 清理（与旧同步 submit 保持一致）
        this.transientMemory.rotate();
        // P27: dx12Submit 已提交 GPU → 现在读回图集才是真实内容。
        if (Dx12Native.LOG_VERBOSE) {
            List<Dx12RenderPassBackend> atlasPasses = gPendingAtlasByCtx.remove(this.ctx);
            if (atlasPasses != null && !atlasPasses.isEmpty()) {
                for (Dx12RenderPassBackend dumpPass : atlasPasses) {
                    long h = dumpPass.colorTargetHandle();
                    if (!gDumpedAtlas.contains(h) && gDumpedAtlas.size() < MAX_ATLAS_DUMPS) {
                        gDumpedAtlas.add(h);
                        System.err.println("[dx12-java] P27 dump atlas (after submit) ctx=0x"
                            + Long.toHexString(this.ctx)
                            + " pass=" + dumpPass.pipelineLocation()
                            + " size=" + dumpPass.outputWidth() + "x" + dumpPass.outputHeight()
                            + " lastArea=" + dumpPass.areaX() + "," + dumpPass.areaY()
                            + " " + dumpPass.areaWidth() + "x" + dumpPass.areaHeight()
                            + " colorTex=0x" + Long.toHexString(h));
                        System.err.flush();
                        Dx12Native.dx12DumpTextureToFile(h,
                            "atlas_" + dumpPass.outputWidth() + "x" + dumpPass.outputHeight()
                            + "_" + Long.toHexString(h & 0xFFFF));
                    }
                }
            }
        }
        // P38 诊断：共享 encoder（device != null）的 submit 对应整帧提交；此时 lightmap 的
        // "Update light" pass 已执行，读回 16×16 光照纹理是真实内容。最多 dump MAX_LIGHTMAP_DUMPS 次、
        // 间隔 LIGHTMAP_DUMP_INTERVAL 帧，降低 waitIdle 同步气泡与日志量。
        if (this.device != null && Dx12Native.LOG_VERBOSE
            && dx12DebugLightmapDumps < MAX_LIGHTMAP_DUMPS) {
            long lmh = Dx12Device.getDebugLightmapHandle();
            if (lmh != 0L) {
                ++dx12DebugLightmapTick;
                // 整帧 submit 满 LIGHTMAP_DUMP_INTERVAL 次触发一次（近似每 ~120 帧）
                if (dx12DebugLightmapTick % LIGHTMAP_DUMP_INTERVAL == 0) {
                    ++dx12DebugLightmapDumps;
                    System.err.println("[dx12-java] P38 dump lightmap #" + dx12DebugLightmapDumps
                        + " tex=0x" + Long.toHexString(lmh) + " after submit");
                    System.err.flush();
                    Dx12Native.dx12DumpTextureToFile(lmh, "lightmap_" + dx12DebugLightmapDumps);
                }
            }
        }
        // Run callbacks queued by the previous frame's copyTextureToBuffer.
        this.runPendingCallbacks();
        // P15: 每 30 帧打印一次 submit 摘要
        if (Dx12Native.LOG_VERBOSE && (fenceBefore % 30L) == 0) {
            System.err.println("[dx12-java] submit(async): frame=" + fenceBefore
                + " ctx=" + Long.toHexString(this.ctx));
            System.err.flush();
        }
        // P3 插桩：每 PROF_INTERVAL 帧输出一次各阶段耗时均值（ms）。
        if (prof) {
            ++gProfAsyncFrames;
            gProfTotalNs += System.nanoTime() - profStart;
            if (gProfAsyncFrames % PROF_INTERVAL == 0) {
                double inv = 1.0 / PROF_INTERVAL;
                System.err.println("[dx12-java] P3 prof n=" + PROF_INTERVAL
                    + " frameInterval=" + profMs(gProfIntervalNs * inv)
                    + "ms recordingReady=" + profMs(gProfRecordingReadyNs * inv)
                    + "ms waitSubmit=" + profMs(gProfWaitSubmitNs * inv)
                    + "ms submitTotal=" + profMs(gProfTotalNs * inv) + "ms");
                // P3 绘制热路径：判断帧时间花在 mod 绘制路径还是 MC 自身逻辑。
                System.err.println("[dx12-java] P3 draw: batches/frame=" + (Dx12RenderPassBackend.gProfMultiBatches * inv)
                    + " draws/frame=" + (Dx12RenderPassBackend.gProfMultiDraws * inv)
                    + " batchPath=" + profMs(Dx12RenderPassBackend.gProfMultiPathNs * inv) + "ms"
                    + " drawIndexedCalls/frame=" + (Dx12RenderPassBackend.gProfDrawIndexedCalls * inv)
                    + " drawIndexed=" + profMs(Dx12RenderPassBackend.gProfDrawIndexedNs * inv) + "ms");
                // DX12_PROF_DRAW=1: the three phases inside drawIndexed (see the field comment;
                // the extra clock reads inflate drawIndexed by ~0.1 ms/frame, so this is opt-in).
                if (Dx12RenderPassBackend.PROF_DRAW) {
                    System.err.println("[dx12-java] P3 drawpath: pushes/frame="
                        + (Dx12RenderPassBackend.gProfPushes * inv)
                        + " pushJava=" + profMs(Dx12RenderPassBackend.gProfPushJavaNs * inv) + "ms"
                        + " pushJni=" + profMs(Dx12RenderPassBackend.gProfPushJniNs * inv) + "ms"
                        + " drawJni=" + profMs(Dx12RenderPassBackend.gProfDrawJniNs * inv) + "ms");
                }
                // ABI v2 indexed batch: the terrain 1188-draw path's JNI reduction. flush/frame is
                // the number of native batch calls; draws/flush its payload (should be ~the group
                // size, not 1). fallbacks>0 means the serial pair ran instead.
                long batchFlushes = Dx12RenderPassBackend.gProfBatchFlushes;
                System.err.println("[dx12-java] P3 mdi: flush/frame=" + (batchFlushes * inv)
                    + " draws/frame=" + (Dx12RenderPassBackend.gProfBatchDraws * inv)
                    + " draws/flush=" + (batchFlushes == 0 ? 0
                        : Dx12RenderPassBackend.gProfBatchDraws / batchFlushes)
                    + " native=" + profMs(Dx12RenderPassBackend.gProfBatchNativeNs * inv) + "ms"
                    + " fallbacks=" + (Dx12RenderPassBackend.gProfBatchFallbacks * inv));
                // P3b：并行批量路径四段拆分（主线程串行 vs worker 并行）。
                System.err.println("[dx12-java] P3 batch: build=" + profMs(Dx12RenderPassBackend.gProfBuildNs * inv)
                    + "ms prepare=" + profMs(Dx12RenderPassBackend.gProfPrepareNs * inv)
                    + "ms workers=" + profMs(Dx12RenderPassBackend.gProfWorkersNs * inv)
                    + "ms execute=" + profMs(Dx12RenderPassBackend.gProfExecuteNs * inv)
                    + "ms fallbacks=" + (Dx12RenderPassBackend.gProfFallbacks * inv)
                    + " | P62 batchDraws=" + Dx12RenderPassBackend.gProfSharedBatchDraws
                    + " vbSame=" + Dx12RenderPassBackend.gProfSameVbBuf
                    + " vbSameOff=" + Dx12RenderPassBackend.gProfSameVbOff
                    + " ibSame=" + Dx12RenderPassBackend.gProfSameIbBuf
                    + " ibSameType=" + Dx12RenderPassBackend.gProfSameIdxType
                    + " | batches=" + Dx12RenderPassBackend.gProfBatches
                    + " sharedDesc=" + Dx12RenderPassBackend.gProfSharedDescBatches
                    + " singleBundle=" + Dx12RenderPassBackend.gProfSingleBundles
                    + " srvVaryFallback=" + Dx12RenderPassBackend.gProfSrvVaryFallbacks
                    + " slots=" + Dx12RenderPassBackend.gProfSlotsTotal
                    + " | P62b bc=" + Dx12RenderPassBackend.gProfBcTotal
                    + " cbvVary=" + Dx12RenderPassBackend.gProfCbvVary
                    + " cbvSame=" + Dx12RenderPassBackend.gProfCbvSame
                    + " srvVary=" + Dx12RenderPassBackend.gProfSrvVary
                    + " srvSame=" + Dx12RenderPassBackend.gProfSrvSame
                    + " vbSlotSame=" + Dx12RenderPassBackend.gProfVbSlotSame);
                System.err.flush();
                Dx12RenderPassBackend.gProfMultiBatches = 0;
                Dx12RenderPassBackend.gProfMultiDraws = 0;
                Dx12RenderPassBackend.gProfMultiPathNs = 0;
                Dx12RenderPassBackend.gProfDrawIndexedCalls = 0;
                Dx12RenderPassBackend.gProfDrawIndexedNs = 0;
                Dx12RenderPassBackend.gProfPushes = 0;
                Dx12RenderPassBackend.gProfPushJavaNs = 0;
                Dx12RenderPassBackend.gProfPushJniNs = 0;
                Dx12RenderPassBackend.gProfDrawJniNs = 0;
                Dx12RenderPassBackend.gProfBatchFlushes = 0;
                Dx12RenderPassBackend.gProfBatchDraws = 0;
                Dx12RenderPassBackend.gProfBatchFallbacks = 0;
                Dx12RenderPassBackend.gProfBatchNativeNs = 0;
                Dx12RenderPassBackend.gProfBuildNs = 0;
                Dx12RenderPassBackend.gProfPrepareNs = 0;
                Dx12RenderPassBackend.gProfWorkersNs = 0;
                Dx12RenderPassBackend.gProfExecuteNs = 0;
                Dx12RenderPassBackend.gProfFallbacks = 0;
                Dx12RenderPassBackend.gProfSharedBatchDraws = 0;
                Dx12RenderPassBackend.gProfSameVbBuf = 0;
                Dx12RenderPassBackend.gProfSameVbOff = 0;
                Dx12RenderPassBackend.gProfSameIbBuf = 0;
                Dx12RenderPassBackend.gProfSameIdxType = 0;
                Dx12RenderPassBackend.gProfBatches = 0;
                Dx12RenderPassBackend.gProfSharedDescBatches = 0;
                Dx12RenderPassBackend.gProfSingleBundles = 0;
                Dx12RenderPassBackend.gProfSrvVaryFallbacks = 0;
                Dx12RenderPassBackend.gProfSlotsTotal = 0;
                Dx12RenderPassBackend.gProfBcTotal = 0;
                Dx12RenderPassBackend.gProfCbvVary = 0;
                Dx12RenderPassBackend.gProfCbvSame = 0;
                Dx12RenderPassBackend.gProfSrvVary = 0;
                Dx12RenderPassBackend.gProfSrvSame = 0;
                Dx12RenderPassBackend.gProfVbSlotSame = 0;
                gProfIntervalNs = 0; gProfRecordingReadyNs = 0;
                gProfWaitSubmitNs = 0; gProfTotalNs = 0;
            }
        }
        this.inAsyncSubmit = false;
    }

    public void close() {
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] close: begin");
            System.err.flush();
        }
        // P61：close 前必须结算挂起的异步提交。两条路径都危险：
        //   1. 临时 encoder（device == null）：close() 末尾立即 dx12DestroyCommandEncoder，
        //      若渲染线程仍在 Close+Execute+Signal 该 ctx，销毁会与其竞争 → 悬空/崩溃。
        //   2. 共享 encoder：Dx12Device.close() 在 encoder.close() 之后同样立即
        //      dx12DestroyCommandEncoder。
        // 结算后 gAsyncRenderCtx 已置空，渲染线程不再触碰本 ctx，EndRenderPass/
        // EndCommandList/Destroy 才是安全的。
        settlePendingSubmit();
        if (this.currentRenderPass != null) {
            this.currentRenderPass.flushIndexedBatch();
            Dx12Native.dx12EndRenderPass(this.ctx);
            this.currentRenderPass = null;
        }
        Dx12Native.dx12EndCommandList(this.ctx);
        // 共享 encoder（device != null）由 Dx12Device.close() 负责销毁 CommandContext，
        // 此处不调用 dx12DestroyCommandEncoder，避免 CubeMap.render() 等内部调用
        // close() 时意外销毁共享 ctx 导致后续渲染使用悬空指针。
        // 临时/一次性 encoder（device == null，如 createBuffer(data)）仍调用
        // dx12DestroyCommandEncoder，保证资源在 fence 等待后安全释放。
        if (this.device == null) {
            Dx12Native.dx12DestroyCommandEncoder(this.ctx);
            if (Dx12Native.LOG_VERBOSE) {
                System.err.println("[dx12-java] close: after destroyCommandEncoder");
                System.err.flush();
            }
        }
        this.transientMemory.close();
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] close: after transientMemory.close");
            System.err.flush();
        }
    }
}
