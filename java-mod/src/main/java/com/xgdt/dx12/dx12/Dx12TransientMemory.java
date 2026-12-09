package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.mojang.renderpearl.api.buffers.GpuBufferSlice;
import com.mojang.renderpearl.api.buffers.TransientMemory;
import java.nio.ByteBuffer;
import java.nio.FloatBuffer;
import java.util.ArrayList;
import java.util.ArrayDeque;
import java.util.Deque;
import java.util.List;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;

/**
 * D3D12-backed {@link TransientMemory}, mirroring the official
 * {@code VulkanTransientMemory} lifecycle.
 *
 * <p>P54：staging 上传路径改用「块分配器」而非每次分配都新建 D3D12 committed buffer。
 * 此前 {@code uploadStaging} 每次调用都会 {@code new Dx12GpuBuffer} 两次（一个 UPLOAD
 * staging + 一个 DEFAULT 目标），而 {@code CommandEncoder.writeToBuffer} 每帧调用数十次
 * → 每帧上百次 {@code dx12CreateBuffer}（P53 采样中 {@code Dx12Native.dx12CreateBuffer}
 * 占渲染线程 ~16%）。官方 {@code VulkanTransientMemory} 用 512KB
 * {@code TransientBlockAllocator} 复用块，本类按同样的思路在**帧内 bump 分配**：
 * 一个 512KB 的 UPLOAD 块按偏移切分给多次上传，块随帧 {@link #rotate()} 在
 * {@link #FRAMES_IN_FLIGHT} 帧后释放。
 *
 * <p>Buffers allocated during one frame are retained for {@link #FRAMES_IN_FLIGHT}
 * frames (matching the native double-buffered submit) and released on
 * {@link #rotate()}, which the encoder calls on every {@code submit()}.
 *
 * <p>{@code allocateGpuMapped} is a frame-lifetime allocation. It used to mirror
 * {@code MappableRingBuffer} with a 3-way ring, but that ring wrapped inside a frame and could
 * reuse a slot the previous frame's GPU work was still reading (DX12-JAVA-AUDIT §2.11). It is
 * provably dead in 26.4 — a jar-wide scan of the 26.4 client finds no caller of
 * {@code TransientMemory.allocateGpuMapped} outside the interface and the other backends'
 * implementations — so the ring is gone; if a future caller appears it gets a correct
 * frame-lifetime buffer instead of a latent wrap hazard.
 */
@Environment(EnvType.CLIENT)
public class Dx12TransientMemory implements TransientMemory {
    static final int FRAMES_IN_FLIGHT = 2;

    /** P54：staging 块的基准大小（对齐官方 TransientBlockAllocator 的 512KB）。 */
    private static final long STAGING_BLOCK_SIZE = 512L * 1024L;
    /**
     * P54：块内子分配的最小对齐。上传块同时服务 buffer 拷贝（{@code writeToBuffer}）
     * 与纹理上传（{@code writeToTexture}/{@code copyBufferToTexture}）。后者在 native
     * 侧以 {@code D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT} 的 {@code Offset=srcOffset}
     * 直接做 {@code CopyTextureRegion}，而 D3D12 要求 Placement 偏移是
     * {@code D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT}（512）的倍数。改动前每个 staging
     * 缓冲都是新建的（偏移恒为 0），块分配后必须显式保证 512 对齐，否则纹理上传偏移
     * 只有 256 对齐会触发校验失败/内容错乱。浪费的填充极有限（512KB 块可容纳 1024 个
     * 小分配）。
     */
    private static final long MIN_BLOCK_ALIGNMENT = 512L;

    private final long ctx;
    private final Deque<List<Dx12GpuBuffer>> frames = new ArrayDeque<>();
    private List<Dx12GpuBuffer> frame = new ArrayList<>();
    private boolean closed;
    /**
     * 懒加载打开命令列表的回调（由 {@link Dx12CommandEncoderBackend#ensureListOpen} 提供）。
     * 上传（copyBufferToBuffer）属于命令录制操作，必须在 listOpen=1 时执行。
     * 资源重载（如 {@code CubeMapTexture.doLoad}）会在帧外调用 uploadStaging，
     * 此时上一帧已提交、命令列表已关闭，若不重新打开就会抛
     * "dx12CopyBuffer: copyBufferToBuffer: no open command list" → 资源包加载失败。
     */
    private final Runnable ensureListOpen;

    // NOTE: the allocateGpuMapped UBO ring lived here. It was dead code in 26.4 (no caller of
    // TransientMemory.allocateGpuMapped exists outside this class and the other backend
    // implementations) and unsafe if ever called (it wrapped inside a frame), so it is deleted;
    // see the class comment.

    // P54：staging 块（UPLOAD heap，主机可见）。
    //
    // HISTORY: this used to keep a 3-slot block pool, but the pool was unsafe — rotate() runs on
    // every submit(), not once per frame, so a block returned to the pool could be handed out
    // again while the GPU was still reading the copies that referenced it, which silently
    // destroyed terrain geometry. The pool was disabled (every block handed to the frame queue
    // instead) and its remaining machinery became dead code: `stagingPools` never received an
    // entry, so `acquireStagingBlock()` always allocated, and the 3-slot rotation, the per-pool
    // byte cap and the pool bookkeeping could never run (DX12-JAVA-AUDIT §2.12). It is now
    // deleted rather than left pretending: a block lives exactly as long as the frame queue that
    // owns it, and is closed after FRAMES_IN_FLIGHT submits — the same lifetime a safe pool
    // would have needed to guarantee. Measured churn (see the periodic log line below) is one
    // STAGING_BLOCK_SIZE committed buffer per submit, unchanged by the deletion.
    /** 本帧正在填充的 staging 块；为空表示本帧尚未分配。 */
    private Dx12GpuBuffer stagingBlock;
    private long stagingBlockUsed = 0L;

    // ---- 诊断：CreateCommittedResource churn（每个 submit 新建一块是设计，不是抱怨） ----
    private long stagingBlocksCreated = 0L;
    private long stagingBytesCreated = 0L;
    private long rotateCount = 0L;

    Dx12TransientMemory(long ctx, Runnable ensureListOpen) {
        this.ctx = ctx;
        this.ensureListOpen = ensureListOpen;
    }

    private void register(Dx12GpuBuffer buffer) {
        this.frame.add(buffer);
    }

    @Override
    public ByteBuffer allocateCpu(long size, long alignment, long minimumAllocation, long elementSize) {
        if (size > Integer.MAX_VALUE) {
            throw new IllegalArgumentException("allocateCpu larger than 2GB is not supported");
        }
        return ByteBuffer.allocateDirect((int) size);
    }

    @Override
    public GpuBufferSlice.MappedView allocateStaging(long size, long alignment,
        @GpuBuffer.Usage int usage, long minimumAllocation, long elementSize) {
        long offset = allocateInStagingBlock(size, alignment);
        return this.stagingBlock.map(offset, size, false, true);
    }

    @Override
    public GpuBufferSlice allocateGpu(long size, long alignment,
        @GpuBuffer.Usage int usage, long minimumAllocation, long elementSize) {
        Dx12GpuBuffer buffer = new Dx12GpuBuffer(usage | GpuBuffer.USAGE_COPY_DST, size);
        this.register(buffer);
        return buffer.slice();
    }

    @Override
    public GpuBufferSlice.MappedView allocateGpuMapped(long size, long alignment,
        @GpuBuffer.Usage int usage, long minimumAllocation, long elementSize) {
        // Frame-lifetime allocation (was a 3-way ring that wrapped inside a frame, §2.11). No
        // 26.4 caller exists; if one appears it gets a correct, non-wrapping buffer.
        Dx12GpuBuffer buffer = new Dx12GpuBuffer(
            usage | GpuBuffer.USAGE_MAP_WRITE | GpuBuffer.USAGE_COPY_SRC, size);
        this.register(buffer);
        return buffer.map(0L, size, false, true);
    }

    @Override
    public GpuBufferSlice uploadStaging(List<ByteBuffer> data, long alignment,
        @GpuBuffer.Usage int usage, long minimumAllocation, long elementSize) {
        // P54：不再为每次上传新建 DEFAULT 目标缓冲 + UPLOAD staging 缓冲，而是直接把
        // 数据写进本帧的 512KB UPLOAD 块，返回块内切片供调用方做一次 CopyBufferRegion。
        // 官方 VulkanCommandEncoder.writeToBuffer 同样只做「staging -> 目标」一次拷贝。
        long total = 0;
        for (ByteBuffer buffer : data) {
            total += buffer.remaining();
        }
        if (total == 0) {
            throw new IllegalArgumentException("Cannot upload zero bytes");
        }
        if (Dx12Native.LOG_VERBOSE) {
            checkForNanInfinity(data, "uploadStaging");
        }
        long offset = allocateInStagingBlock(total, alignment);
        try (GpuBufferSlice.MappedView view = this.stagingBlock.map(offset, total, false, true)) {
            ByteBuffer dst = view.data();
            for (ByteBuffer buffer : data) {
                dst.put(buffer.duplicate());
            }
        }
        return this.stagingBlock.slice(offset, total);
    }

    @Override
    public GpuBufferSlice uploadGpu(List<ByteBuffer> data, long alignment,
        @GpuBuffer.Usage int usage, long minimumAllocation, long elementSize) {
        long total = 0;
        for (ByteBuffer buffer : data) {
            total += buffer.remaining();
        }
        return this.upload(data, usage, total);
    }

    @Override
    public List<GpuBufferSlice> multiUploadStaging(List<ByteBuffer> data,
        long alignment, @GpuBuffer.Usage int usage) {
        if (data.isEmpty()) {
            return List.of();
        }
        if (Dx12Native.LOG_VERBOSE) {
            checkForNanInfinity(data, "multiUploadStaging");
        }
        // P54：每个输入在本帧 staging 块内独立占一段，全部返回块内切片。
        List<GpuBufferSlice> result = new ArrayList<>(data.size());
        for (ByteBuffer buffer : data) {
            int length = buffer.remaining();
            long offset = allocateInStagingBlock(length, alignment);
            if (length > 0) {
                try (GpuBufferSlice.MappedView view = this.stagingBlock.map(offset, length, false, true)) {
                    view.data().put(buffer.duplicate());
                }
            }
            result.add(this.stagingBlock.slice(offset, length));
        }
        return result;
    }

    @Override
    public List<GpuBufferSlice> multiUploadGpu(List<ByteBuffer> data,
        long alignment, @GpuBuffer.Usage int usage) {
        return this.multiUpload(data, usage);
    }

    /**
     * P54：在本帧 staging 块内按 {@code alignment}（至少
     * {@link #MIN_BLOCK_ALIGNMENT}）bump 分配 {@code size} 字节，返回块内偏移。
     * 当前块放不下时把旧块交给本帧的 frame 队列（随帧在 {@link #FRAMES_IN_FLIGHT}
     * 次 submit 后释放），再新建一块。
     */
    private long allocateInStagingBlock(long size, long alignment) {
        long align = Math.max(MIN_BLOCK_ALIGNMENT, alignment);
        if (this.stagingBlock == null) {
            this.stagingBlock = newStagingBlock(size, align);
        }
        long offset = roundUp(this.stagingBlockUsed, align);
        if (offset + size > this.stagingBlock.size()) {
            // 当前块写满：交给本帧 frame 队列（不能复用！见字段注释里的 HISTORY）。
            this.frame.add(this.stagingBlock);
            this.stagingBlock = newStagingBlock(size, align);
            offset = 0L;
        }
        this.stagingBlockUsed = offset + size;
        return offset;
    }

    /**
     * 新建一块 staging（UPLOAD heap）。所有权转移到调用方：块在写满时或 rotate() 时
     * 被交给本帧 frame 队列，每个块只入队一次。
     */
    private Dx12GpuBuffer newStagingBlock(long size, long align) {
        long blockSize = Math.max(STAGING_BLOCK_SIZE, roundUp(size, align));
        Dx12GpuBuffer block = new Dx12GpuBuffer(
            GpuBuffer.USAGE_MAP_WRITE | GpuBuffer.USAGE_COPY_SRC, blockSize);
        this.stagingBlocksCreated++;
        this.stagingBytesCreated += blockSize;
        return block;
    }

    private static long roundUp(long value, long alignment) {
        return (value + alignment - 1L) / alignment * alignment;
    }

    /**
     * Upload a set of CPU buffers into a single GPU-side (DEFAULT heap) buffer:
     * write them into one UPLOAD staging buffer, then one CopyBufferRegion.
     *
     * <p>P54：此路径仅供 {@code uploadGpu}/{@code multiUploadGpu} 使用（MC 未调用），
     * 仍保持每次新建缓冲的简单实现。
     */
    private GpuBufferSlice upload(List<ByteBuffer> data, int usage, long total) {
        if (total == 0) {
            throw new IllegalArgumentException("Cannot upload zero bytes");
        }
        if (Dx12Native.LOG_VERBOSE) {
            checkForNanInfinity(data, "upload");
        }
        Dx12GpuBuffer staging = new Dx12GpuBuffer(
            GpuBuffer.USAGE_MAP_WRITE | GpuBuffer.USAGE_COPY_SRC, total);
        this.register(staging);
        try (GpuBufferSlice.MappedView view = staging.map(0, total, false, true)) {
            ByteBuffer dst = view.data();
            for (ByteBuffer buffer : data) {
                dst.put(buffer.duplicate());
            }
        }
        Dx12GpuBuffer gpu = new Dx12GpuBuffer(usage | GpuBuffer.USAGE_COPY_DST, total);
        this.register(gpu);
        this.ensureListOpen.run();  // 帧外上传（资源重载）需先打开命令列表
        Dx12Native.dx12CopyBuffer(this.ctx, staging.handle(), 0, gpu.handle(), 0, total);
        return gpu.slice();
    }

    /** Shared-block variant of {@link #upload}: returns one slice per input buffer. */
    private List<GpuBufferSlice> multiUpload(List<ByteBuffer> data, int usage) {
        long total = 0;
        for (ByteBuffer buffer : data) {
            total += buffer.remaining();
        }
        if (total == 0) {
            return List.of();
        }
        if (Dx12Native.LOG_VERBOSE) {
            checkForNanInfinity(data, "multiUpload");
        }
        Dx12GpuBuffer staging = new Dx12GpuBuffer(
            GpuBuffer.USAGE_MAP_WRITE | GpuBuffer.USAGE_COPY_SRC, total);
        this.register(staging);
        try (GpuBufferSlice.MappedView view = staging.map(0, total, false, true)) {
            ByteBuffer dst = view.data();
            for (ByteBuffer buffer : data) {
                dst.put(buffer.duplicate());
            }
        }
        Dx12GpuBuffer gpu = new Dx12GpuBuffer(usage | GpuBuffer.USAGE_COPY_DST, total);
        this.register(gpu);
        this.ensureListOpen.run();  // 帧外上传（资源重载）需先打开命令列表
        Dx12Native.dx12CopyBuffer(this.ctx, staging.handle(), 0, gpu.handle(), 0, total);

        List<GpuBufferSlice> result = new ArrayList<>(data.size());
        long offset = 0;
        for (ByteBuffer buffer : data) {
            long length = buffer.remaining();
            result.add(gpu.slice(offset, length));
            offset += length;
        }
        return result;
    }

    /**
     * 检查所有 input buffers 的 float 值是否含 NaN 或 Infinity。
     * 在上传到 GPU 之前调用，定位污染源。
     *
     * <p>注意：某些合法数据（如 self-test 的 0xFC,0xFD,0xFE,0xFF 字节模式）按
     * float 读恰为 NaN，因此这里仅提示一次，避免逐帧刷屏，也不应阻断上传。
     *
     * <p>P54：该扫描会遍历全部待上传 float，属上传热路径上的纯诊断开销，
     * 现仅在 {@code DX12_LOG_VERBOSE=1} 时执行。
     */
    private static void checkForNanInfinity(List<ByteBuffer> data, String method) {
        if (nanWarned) return;
        for (int bi = 0; bi < data.size(); bi++) {
            ByteBuffer buf = data.get(bi);
            if (buf.remaining() < 4) continue;
            // 使用 FloatBuffer 视图逐 float 检测（不修改原始 buffer position）
            FloatBuffer fb = buf.duplicate().order(java.nio.ByteOrder.LITTLE_ENDIAN).asFloatBuffer();
            while (fb.hasRemaining()) {
                float v = fb.get();
                if (Float.isNaN(v) || Float.isInfinite(v)) {
                    System.err.printf("[dx12-java] NaN/Inf detected in %s: buffer[%d] floatIdx=%d value=%s (数据未修改；仅提示一次)%n",
                        method, bi, fb.position() - 1,
                        Float.isNaN(v) ? "NaN" : "Infinity");
                    System.err.flush();
                    nanWarned = true;
                    return; // 只报一次
                }
            }
        }
    }

    /** 进程内仅提示一次，避免合法字节模式（如 0xFC..0xFF）被反复误报刷屏。 */
    private static boolean nanWarned = false;

    /**
     * Called by the encoder on every {@code submit()}: retire this frame's
     * buffers (keep {@link #FRAMES_IN_FLIGHT} frames alive, matching the native
     * fence wait of value-2) and release the oldest frame.
     */
    void rotate() {
        if (this.closed) {
            return;
        }
        // P54: hand this submit's staging block to the frame queue. The queue closes its blocks
        // only after FRAMES_IN_FLIGHT further submits, so the GPU has finished the copies that
        // reference the block before it is destroyed. (A reusable pool would have to wait for
        // the same point; that is why the old pool was unsafe — see the field comment.)
        if (this.stagingBlock != null) {
            this.frame.add(this.stagingBlock);
            this.stagingBlock = null;
        }
        this.stagingBlockUsed = 0L;
        this.frames.addLast(this.frame);
        this.frame = new ArrayList<>();
        while (this.frames.size() > FRAMES_IN_FLIGHT) {
            for (Dx12GpuBuffer buffer : this.frames.removeFirst()) {
                buffer.close();
            }
        }
        // Diagnostic: CreateCommittedResource churn for the staging path. One STAGING_BLOCK_SIZE
        // buffer per submit is the design (frame-lifetime release); this line exists so the
        // number is measured, not assumed.
        this.rotateCount++;
        if (this.rotateCount % 600L == 0L) {
            System.err.println("[dx12-java] transient staging: submits=" + this.rotateCount
                + " blocksCreated=" + this.stagingBlocksCreated
                + " bytesCreated=" + this.stagingBytesCreated
                + " avgBlocksPerSubmit="
                + String.format(java.util.Locale.ROOT, "%.2f",
                    (double) this.stagingBlocksCreated / (double) this.rotateCount)
                + " queuedFrames=" + this.frames.size());
            System.err.flush();
        }
    }

    void close() {
        if (this.closed) {
            return;
        }
        this.closed = true;
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] transientMemory.close: current=" + this.frame.size()
                + " queuedFrames=" + this.frames.size());
        }
        for (Dx12GpuBuffer buffer : this.frame) {
            buffer.close();
        }
        this.frame = new ArrayList<>();
        for (List<Dx12GpuBuffer> old : this.frames) {
            for (Dx12GpuBuffer buffer : old) {
                buffer.close();
            }
        }
        this.frames.clear();
        // P54：当前块尚未交给 frame 队列（本帧没有 submit 过的 close 路径），需显式释放。
        if (this.stagingBlock != null) {
            this.stagingBlock.close();
            this.stagingBlock = null;
        }
        if (Dx12Native.LOG_VERBOSE) {
            System.err.println("[dx12-java] transientMemory.close: done");
        }
    }
}
