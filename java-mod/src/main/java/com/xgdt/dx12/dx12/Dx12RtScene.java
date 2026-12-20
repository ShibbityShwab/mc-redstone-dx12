package com.xgdt.dx12.dx12;

import net.minecraft.client.renderer.chunk.ChunkSectionLayer;
import net.minecraft.client.renderer.chunk.CompiledSectionMesh;
import net.minecraft.client.renderer.chunk.SectionMesh;
import net.minecraft.core.SectionPos;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.List;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * P68：世界几何光追场景的 Java 侧入口。
 *
 * <p>区块网格在 worker 线程上完成编译后，Mixin 把 CPU 侧顶点/索引直接交给
 * native（Uber 缓冲是 DEFAULT 堆，CPU 无法 Map，只能在这里截获原始 ByteBuffer）。
 * native 按 (section, 渲染层) 建独立 BLAS，渲染线程每帧合成 TLAS 后 DispatchRays。
 *
 * <p>只有当前光影包存在 {@code type: "raytrace"} 的 pass 时才开启（{@link #enabled}），
 * 否则不产生任何拷贝开销。
 */
public final class Dx12RtScene {

    private static final Logger LOGGER = LoggerFactory.getLogger("redstonerender-shaderpack");

    /**
     * 世界几何捕获开关。由两个驱动之一拥有：
     * <ul>
     *   <li>{@code Dx12ShaderPackRenderer}：光影包声明了 {@code type: "raytrace"} 的 pass；</li>
     *   <li>{@code Dx12RtShadowDriver}：内置光追太阳阴影（{@code rt_shadows=1}）。</li>
     * </ul>
     * 两者互斥：光影包激活时内置驱动让位，反之亦然（见各自 renderFrame）。
     * 关闭时 {@link #uploadSection} / {@link #removeSection} 立即返回，零拷贝零分配。
     */
    public static volatile boolean enabled = false;

    // ---- 诊断计数（区块 worker 线程并发自增，仅用于日志） ----
    /** 进入 native 调用的上传尝试次数。 */
    private static final AtomicLong uploadAttempts = new AtomicLong();
    /** native 返回 true（接受）的次数。 */
    private static final AtomicLong uploadAccepted = new AtomicLong();
    /** native 返回 false（静默拒绝，例如 DXR 不可用 / 显存不足）的次数。 */
    private static final AtomicLong uploadRejected = new AtomicLong();
    /** 使用共享占位索引缓冲（native 自解码真实索引）的接受上传次数。 */
    private static final AtomicLong placeholderIndexUploads = new AtomicLong();
    /** 送入 native 的 packed 字节总量（诊断：确认解耦后的字节范围没变）。 */
    private static final AtomicLong uploadBytes = new AtomicLong();
    /** 非 SOLID/CUTOUT 层被跳过的次数。 */
    private static final AtomicLong skipLayer = new AtomicLong();
    /** 缺绘制层 / 顶点缓冲 / 索引不匹配而跳过的次数。 */
    private static final AtomicLong skipMissing = new AtomicLong();
    /** packed 缓冲过小或 face-record 尺寸异常而跳过的次数。 */
    private static final AtomicLong skipSmall = new AtomicLong();
    /** 移除 section 几何的次数。 */
    private static final AtomicLong removedSections = new AtomicLong();
    private static final AtomicBoolean loggedFirstAttempt = new AtomicBoolean();
    private static final AtomicBoolean materialGridsLogged = new AtomicBoolean();
    private static final AtomicBoolean loggedFirstAccepted = new AtomicBoolean();
    private static final AtomicBoolean loggedFirstRejected = new AtomicBoolean();
    /** P80: one-shot probe of the TRANSLUCENT packed stream (water BLAS feasibility). */
    private static final AtomicBoolean loggedTranslucentProbe = new AtomicBoolean();
    /** P80: one-shot SOLID/SUTOUT reference probe for the same decode. */
    private static final AtomicBoolean loggedSolidProbe = new AtomicBoolean();

    /** Water scene (TRANSLUCENT geometry for rtx_reflections); set by the RT driver. */
    private static volatile boolean waterSceneEnabled;

    /**
     * Sections accepted by native and still loaded, plus the subset whose LabPBR material grid
     * has been uploaded. Tracking them lets a path-trace-only session (or a later flag toggle)
     * backfill grids for sections compiled while the material gate was off.
     */
    private static final Set<Long> materialGridsActive = ConcurrentHashMap.newKeySet();
    private static final Set<Long> materialGridsUploaded = ConcurrentHashMap.newKeySet();
    private static final Set<Long> materialGridsInFlight = ConcurrentHashMap.newKeySet();
    private static volatile boolean lastMaterialGridGate;

    public static void setWaterSceneEnabled(boolean enabled) {
        waterSceneEnabled = enabled;
        var config = com.xgdt.dx12.config.Dx12Config.getInstance();
        final boolean gridGate = materialGridWanted(config.getRtxLights(),
            config.getRtLighting(), config.getRtPathTrace());
        if (gridGate && !lastMaterialGridGate) {
            // The gate just turned on (e.g. rt_path_trace=1 without rt_lighting/rtx_lights):
            // sections uploaded earlier had no grid, so backfill them now. Called from the
            // driver's per-frame execute on the render thread, before the TLAS build.
            refreshPendingMaterialGrids();
        }
        lastMaterialGridGate = gridGate;
    }

    public static boolean isWaterSceneEnabled() {
        return waterSceneEnabled;
    }

    /**
     * True when the per-section LabPBR material grid is consumed by an enabled feature:
     * rt_lighting, rtx_lights, or the opt-in path tracer (which uses the grid for its
     * glass/water classification and material lookup).
     */
    public static boolean materialGridWanted(int rtxLights, int rtLighting, int rtPathTrace) {
        return rtLighting == 1 || rtxLights == 1 || rtPathTrace == 1;
    }

    /**
     * Upload grids for every tracked loaded section that does not have one yet. Safe to call
     * repeatedly; returns the number of newly uploaded grids. No-op while the gate is off.
     */
    public static int refreshPendingMaterialGrids() {
        var config = com.xgdt.dx12.config.Dx12Config.getInstance();
        if (!materialGridWanted(config.getRtxLights(), config.getRtLighting(),
            config.getRtPathTrace())) {
            return 0;
        }
        final int before = materialGridsUploaded.size();
        for (Long node : List.copyOf(materialGridsActive)) {
            if (!materialGridsUploaded.contains(node)) {
                uploadMaterialGrid(node);
            }
        }
        return materialGridsUploaded.size() - before;
    }

    /** One-shot latch for the first accepted water section. */
    private static final AtomicBoolean loggedWaterFirst = new AtomicBoolean();
    /** One-shot translucent-layer glass census. */
    private static final AtomicBoolean logWaterGlass = new AtomicBoolean();

    /**
     * Water scene upload (TRANSLUCENT). The native decoder appends the section's baked-quad
     * palette (captured from the SOLID layer) before decoding, because the translucent buffer
     * carries faces only. Only runs when rtx_reflections=1; the shipped path skips exactly as
     * before.
     */
    private static void uploadWaterSection(long node, ChunkSectionLayer layer,
            CompiledSectionMesh mesh, ByteBuffer vertexBuffer, ByteBuffer indexBuffer) {
        if (!waterSceneEnabled) {
            skipLayer.incrementAndGet();
            return;
        }
        SectionMesh.SectionDraw draw = mesh.getSectionDraw(layer);
        if (draw == null || vertexBuffer == null || indexBuffer == null) {
            skipLayer.incrementAndGet();
            return;
        }
        final int recordBytes = layer.vertexBufferFaceSize();
        final int vertexBytes = vertexBuffer.remaining();
        if (recordBytes <= 0 || vertexBytes < recordBytes * 3 || vertexBytes % recordBytes != 0) {
            skipLayer.incrementAndGet();
            return;
        }
        final boolean index32 = draw.indexType() == com.mojang.renderpearl.api.pipeline.IndexType.INT;
        final int indexStride = index32 ? 4 : 2;
        int indexCount = Math.min(draw.indexCount(), indexBuffer.remaining() / indexStride);
        indexCount -= indexCount % 3;
        if (indexCount < 3) {
            skipLayer.incrementAndGet();
            return;
        }
        try {
            final boolean ok = Dx12Native.dx12RtUpdateSection(node, layer.ordinal(),
                SectionPos.x(node), SectionPos.y(node), SectionPos.z(node),
                vertexBuffer, recordBytes, vertexBytes / recordBytes,
                indexBuffer, indexCount, index32);
            if (ok) {
                materialGridsActive.add(node);
                uploadMaterialGrid(node);
                uploadAttempts.incrementAndGet();
                if (logWaterGlass.compareAndSet(false, true)) {
                    // One-shot census: does the TRANSLUCENT (water-scene) layer contain glass?
                    // That decides whether the water pass can feed a glass mask.
                    final var lvl = net.minecraft.client.Minecraft.getInstance().level;
                    if (lvl != null) {
                        int glass = 0;
                        final int bx = SectionPos.x(node) << 4;
                        final int by = SectionPos.y(node) << 4;
                        final int bz = SectionPos.z(node) << 4;
                        for (int yy = 0; yy < 16; ++yy) {
                            for (int zz = 0; zz < 16; ++zz) {
                                for (int xx = 0; xx < 16; ++xx) {
                                    var st = lvl.getBlockState(new net.minecraft.core.BlockPos(
                                        bx + xx, by + yy, bz + zz));
                                    var k = net.minecraft.core.registries.BuiltInRegistries.BLOCK
                                        .getKey(st.getBlock());
                                    if (k != null && k.toString().contains("glass")) {
                                        ++glass;
                                    }
                                }
                            }
                        }
                        LOGGER.info("[shaderpack] water section census: node={} glassBlocks={}",
                            node, glass);
                    }
                }
                uploadAccepted.incrementAndGet();
                if (loggedWaterFirst.compareAndSet(false, true)) {
                    LOGGER.info("[shaderpack] RT water scene first section: node={} faces={}"
                        + " indices={}", node, vertexBytes / recordBytes, indexCount);
                }
            } else {
                uploadRejected.incrementAndGet();
            }
        } catch (Throwable t) {
            if (!reportedUploadError) {
                reportedUploadError = true;
                LOGGER.error("[shaderpack] RT water section upload failed", t);
            }
        }
    }

    /** Decode the packed position words exactly like native does ((byte-7)/15) and report the
     * bounding box, in-range count and the first indices. A sane section-local bbox (0..16)
     * proves the stream is positions we can build a BLAS from.
     */
    private static String probePackedStream(ByteBuffer vb, ByteBuffer ib) {
        if (vb == null || vb.remaining() < 32) {
            return "stream=empty";
        }
        java.nio.ByteBuffer b = vb.duplicate();
        b.order(java.nio.ByteOrder.LITTLE_ENDIAN);
        int records = b.remaining() / 32;
        int n = Math.min(records, 256);
        float loX = Float.MAX_VALUE, loY = Float.MAX_VALUE, loZ = Float.MAX_VALUE;
        float hiX = -Float.MAX_VALUE, hiY = -Float.MAX_VALUE, hiZ = -Float.MAX_VALUE;
        int inRange = 0;
        for (int i = 0; i < n; i++) {
            int packed = b.getInt();
            float x = ((packed & 0xFF) - 7) / 15.0f;
            float y = (((packed >>> 8) & 0xFF) - 7) / 15.0f;
            float z = (((packed >>> 16) & 0xFF) - 7) / 15.0f;
            loX = Math.min(loX, x); hiX = Math.max(hiX, x);
            loY = Math.min(loY, y); hiY = Math.max(hiY, y);
            loZ = Math.min(loZ, z); hiZ = Math.max(hiZ, z);
            if (x >= -1.0f && x <= 17.0f && y >= -1.0f && y <= 17.0f
                && z >= -1.0f && z <= 17.0f) {
                ++inRange;
            }
        }
        StringBuilder idx = new StringBuilder();
        if (ib != null) {
            java.nio.ByteBuffer d = ib.duplicate();
            d.order(java.nio.ByteOrder.LITTLE_ENDIAN);
            int m = Math.min(24, d.remaining() / 2);
            for (int i = 0; i < m; i++) {
                idx.append(d.getShort() & 0xFFFF).append(' ');
            }
        }
        return String.format(java.util.Locale.ROOT,
            "records=%d decoded=%d bbox=[%.2f..%.2f, %.2f..%.2f, %.2f..%.2f] inRange=%d idxFirst=%s",
            records, n, loX, hiX, loY, hiY, loZ, hiZ, inRange, idx);
    }

    private Dx12RtScene() {}

    /**
     * 把一个区块 section 的某一渲染层网格送入 native 光追场景。
     * 只在 SOLID/CUTOUT 上调用——不透明几何才是太阳阴影的遮挡体。
     *
     * <p><b>26.4 vertex-buffer contract.</b> The terrain vertex buffer is no longer a vertex
     * array: it is a <em>packed face</em> stream. Each face record is
     * {@link ChunkSectionLayer#vertexBufferFaceSize()} bytes (32 for SOLID/CUTOUT: 8 x u32 =
     * packed section-local position + colour + brightness + light coords + bakedQuadIndex),
     * followed by a baked-quad palette of 128 B per unit quad. The native decoder
     * ({@code decodePackedTerrain} in {@code native/src/dx12_rt_scene.cpp}) re-derives the real
     * face count, the palette and the quad indices from those bytes. The Java-side counts reach
     * native only through the JNI bridge's byte-length product ({@code vertexBytes =
     * vertexStride * vertexCount}), so the ONLY contract here is: {@code stride * count} covers
     * the packed stream.
     *
     * <p>That contract used to be written as {@code vertexCount = remaining()/stride} and then
     * divided by 4 as if it were a vertex count, to synthesize a quad-index buffer that native
     * never read. The number is not a vertex count: it is an upper bound on 32-byte records
     * (it also counts the baked palette), so the synthesized index buffer was sized and shaped
     * by a category error. It was inert only because the native packed-vertex decode landed.
     * The byte range is now derived explicitly as {@code packedBytes}, the old quad maths is
     * gone, and the index buffer is a shared placeholder (native ignores its contents and only
     * requires non-null + >= 3 indices). That also removes the per-section direct
     * {@code ByteBuffer} allocation from DX12-JAVA-AUDIT §2.13.
     */
    public static void uploadSection(long node, ChunkSectionLayer layer,
            CompiledSectionMesh mesh, ByteBuffer vertexBuffer, ByteBuffer indexBuffer) {
        if (!enabled || !Dx12Native.isLoaded()) {
            return;
        }
        if (layer != ChunkSectionLayer.SOLID && layer != ChunkSectionLayer.CUTOUT) {
            if (layer == ChunkSectionLayer.TRANSLUCENT) {
                uploadWaterSection(node, layer, mesh, vertexBuffer, indexBuffer);
                return;
            }
            skipLayer.incrementAndGet();
            return;
        }
        SectionMesh.SectionDraw draw = mesh.getSectionDraw(layer);
        if (draw == null || vertexBuffer == null) {
            skipMissing.incrementAndGet();
            return;
        }
        // 26.4: ChunkSectionLayer no longer exposes vertexFormat(); vertexBufferFaceSize() is the
        // size of ONE PACKED FACE RECORD (32 B for SOLID/CUTOUT), not a per-vertex stride.
        int faceRecordBytes = layer.vertexBufferFaceSize();
        int packedBytes = vertexBuffer.remaining();
        if (faceRecordBytes <= 0 || packedBytes < faceRecordBytes * 3) {
            // Native rejects anything with fewer than 3 records; skip before crossing JNI.
            skipSmall.incrementAndGet();
            return;
        }
        if (packedBytes % faceRecordBytes != 0 && loggedUnaligned.compareAndSet(false, true)) {
            // The stream is face records + 128 B palette records, both multiples of 32, so a
            // remainder means the caller changed shape. JNI would hand the decoder
            // floor(bytes/stride)*stride bytes and silently drop the tail.
            LOGGER.warn("[shaderpack] RT packed terrain buffer is {} B, not a multiple of the {} B"
                + " face record: the trailing {} B will not reach the native decoder",
                packedBytes, faceRecordBytes, packedBytes % faceRecordBytes);
        }
        uploadBytes.addAndGet(packedBytes);
        uploadAttempts.incrementAndGet();
        if (loggedSolidProbe.compareAndSet(false, true)) {
            LOGGER.info("[shaderpack] RT solid probe (layout reference): layer=" + layer
                + " " + probePackedStream(vertexBuffer, indexBuffer));
        }
        if (loggedFirstAttempt.compareAndSet(false, true)) {
            LOGGER.info("[shaderpack] RT first chunk geometry: node={} layer={} packedBytes={}"
                + " faceRecordBytes={} (native decodes the packed stream; indices are a placeholder)",
                node, layer, packedBytes, faceRecordBytes);
        }
        // draw.hasCustomIndexBuffer() cannot be true for SOLID/CUTOUT (26.4 expands faces from
        // SV_VertexID; only TRANSLUCENT carries sorted indices, and that layer is skipped above).
        // Native ignores the index buffer for packed terrain, so pass the shared placeholder.
        placeholderIndexUploads.incrementAndGet();
        try {
            boolean ok = Dx12Native.dx12RtUpdateSection(node, layer.ordinal(),
                SectionPos.x(node), SectionPos.y(node), SectionPos.z(node),
                vertexBuffer, faceRecordBytes, packedBytes / faceRecordBytes,
                PLACEHOLDER_INDICES, PLACEHOLDER_INDEX_COUNT, PLACEHOLDER_INDEX32);
            if (ok) {
                materialGridsActive.add(node);
                uploadMaterialGrid(node);
                uploadAccepted.incrementAndGet();
                if (loggedFirstAccepted.compareAndSet(false, true)) {
                    LOGGER.info("[shaderpack] RT native 接受首个 section 几何: node={} layer={}",
                        node, layer);
                }
            } else {
                uploadRejected.incrementAndGet();
                if (loggedFirstRejected.compareAndSet(false, true)) {
                    LOGGER.warn("[shaderpack] RT native 拒绝 section 几何（返回 false）: node={} layer={}"
                        + " packedBytes={} —— 后续拒绝不再逐条记录", node, layer, packedBytes);
                }
            }
        } catch (Throwable t) {
            // 区块 worker 线程上抛异常会打断整批构建，这里只记录一次。
            if (!reportedUploadError) {
                reportedUploadError = true;
                LOGGER.error("[shaderpack] RT section 上传异常", t);
            }
        }
    }

    // -----------------------------------------------------------------------
    // 26.4 packed terrain: native re-decodes the vertices AND the quad indices from the
    // packed face stream (see decodePackedTerrain). The Java-side index buffer is therefore
    // never read: the JNI contract only needs a non-null direct buffer with >= 3 indices.
    // One shared 6-byte placeholder replaces a per-section direct ByteBuffer whose contents
    // were interpreted nowhere (DX12-JAVA-AUDIT §2.13). Workers only ever pass its address
    // to JNI, so sharing is safe.
    // -----------------------------------------------------------------------
    private static final int PLACEHOLDER_INDEX_COUNT = 3;
    private static final boolean PLACEHOLDER_INDEX32 = false;
    private static final ByteBuffer PLACEHOLDER_INDICES = buildPlaceholderIndices();

    private static ByteBuffer buildPlaceholderIndices() {
        ByteBuffer buffer = ByteBuffer.allocateDirect(PLACEHOLDER_INDEX_COUNT * 2)
            .order(ByteOrder.LITTLE_ENDIAN);
        buffer.putShort((short) 0).putShort((short) 1).putShort((short) 2);
        buffer.flip();
        return buffer;
    }

    /** section 被回收/重绑定时移除其几何。 */
    public static void removeSection(long node) {
        materialGridsActive.remove(node);
        materialGridsUploaded.remove(node);
        if (!enabled || !Dx12Native.isLoaded()) {
            return;
        }
        removedSections.incrementAndGet();
        Dx12Native.dx12RtRemoveSection(node);
    }

    /** 清空整个场景（换维度/退出世界/切换光影包）。 */
    public static void clear() {
        materialGridsActive.clear();
        materialGridsUploaded.clear();
        materialGridsInFlight.clear();
        if (!Dx12Native.isLoaded()) {
            return;
        }
        Dx12Native.dx12RtClearScene();
    }

    /** 追加在 RT stats 日志行尾的诊断摘要。 */
    public static String debugSummary() {
        return "uploads[try=" + uploadAttempts.get() + " ok=" + uploadAccepted.get()
            + " nativeFalse=" + uploadRejected.get() + " bytes=" + uploadBytes.get()
            + " placeholderIdx=" + placeholderIndexUploads.get()
            + " skip(layer=" + skipLayer.get() + " miss=" + skipMissing.get()
            + " small=" + skipSmall.get() + ") removed=" + removedSections.get()
            + " materialGrids[active=" + materialGridsActive.size()
            + " done=" + materialGridsUploaded.size() + "]]";
    }

    private static volatile boolean reportedUploadError = false;
    private static final AtomicBoolean loggedUnaligned = new AtomicBoolean();

    /** LabPBR 1b: one-shot per section upload of the 16x16x16 block-material id grid. */
    private static void uploadMaterialGrid(long node) {
        if (!Dx12Native.isLoaded()) {
            return;
        }
        try {
            var config = com.xgdt.dx12.config.Dx12Config.getInstance();
            if (!materialGridWanted(config.getRtxLights(), config.getRtLighting(),
                config.getRtPathTrace())) {
                return;
            }
            if (materialGridsUploaded.contains(node)) {
                return;
            }
            if (!materialGridsInFlight.add(node)) {
                return;
            }
            try {
                var level = net.minecraft.client.Minecraft.getInstance().level;
                if (level == null) {
                    return;
                }
                final int baseX = SectionPos.x(node) << 4;
                final int baseY = SectionPos.y(node) << 4;
                final int baseZ = SectionPos.z(node) << 4;
                final int[] ids = new int[4096];
                int filled = 0;
                final java.util.HashMap<net.minecraft.world.level.block.Block, Integer> cache =
                    new java.util.HashMap<>();
                for (int ly = 0; ly < 16; ++ly) {
                    for (int lz = 0; lz < 16; ++lz) {
                        for (int lx = 0; lx < 16; ++lx) {
                            var state = level.getBlockState(new net.minecraft.core.BlockPos(
                                baseX + lx, baseY + ly, baseZ + lz));
                            if (state.isAir()) {
                                continue;
                            }
                            Integer id = cache.get(state.getBlock());
                            if (id == null) {
                                var key = net.minecraft.core.registries.BuiltInRegistries.BLOCK
                                    .getKey(state.getBlock());
                                id = key == null ? state.getBlock().hashCode()
                                    : key.toString().hashCode();
                                cache.put(state.getBlock(), id);
                            }
                            ids[(ly * 16 + lz) * 16 + lx] = id;
                            ++filled;
                        }
                    }
                }
                Dx12Native.dx12RtSectionMaterials(node, ids);
                if (materialGridsActive.contains(node)) {
                    materialGridsUploaded.add(node);
                }
                if (materialGridsLogged.compareAndSet(false, true)) {
                    final int roundTrip = Dx12Native.dx12RtMaterialAt(
                        baseX + 8, baseY + 8, baseZ + 8);
                    LOGGER.info("[shaderpack] RT material grid uploaded: node={} sections={} filled={}"
                        + " roundTrip=({}, {}, {})= {}", node, Dx12Native.dx12RtMaterialSections(),
                        filled, baseX + 8, baseY + 8, baseZ + 8, roundTrip);
                }
            } finally {
                materialGridsInFlight.remove(node);
            }
        } catch (Throwable ignored) {
            // material capture must never affect terrain meshing
        }
    }
}
