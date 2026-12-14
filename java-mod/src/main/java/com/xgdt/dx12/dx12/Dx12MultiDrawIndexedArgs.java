package com.xgdt.dx12.dx12;

import java.nio.IntBuffer;
import java.util.List;
import org.jspecify.annotations.Nullable;

/**
 * CPU-side packing and validation for {@code RenderPassBackend.multiDrawIndexed(IntBuffer,...)}
 * and for the native indexed-draw batch.
 *
 * <h2>Why this class exists</h2>
 *
 * <p>26.4's interleaved multi-draw buffer is {@code drawCount} records of
 * {@code (firstIndex, indexCount, baseVertex)} — the layout of
 * {@code VkMultiDrawIndexedInfoEXT} ({@code firstIndex}, {@code indexCount},
 * {@code vertexOffset}). D3D12 has no equivalent direct call: the closest primitive is
 * {@code D3D12_DRAW_INDEXED_ARGUMENTS} ({@code IndexCountPerInstance}, {@code InstanceCount},
 * {@code StartIndexLocation}, {@code BaseVertexLocation}, {@code StartInstanceLocation}), which
 * <b>reorders</b> the record and adds the two common instance fields. Packing it in the wrong
 * order silently draws the wrong ranges (there is no validation error), so the packer lives in
 * this pure class and is covered by unit tests instead of being an inline loop.
 *
 * <p>The per-entry byte span is 20 bytes. The signed {@code baseVertex} is preserved as an
 * {@code int}; the unsigned fields are validated non-negative before they reach a D3D12
 * {@code UINT} argument.
 *
 * <p>This class is deliberately free of Minecraft imports so it can be unit-tested without a
 * client or a device.
 */
final class Dx12MultiDrawIndexedArgs {
    /** {@code firstIndex, indexCount, baseVertex} per entry in the 26.4 IntBuffer. */
    static final int INTS_PER_DRAW = 3;
    /**
     * Hard cap for one batch. It is also the advertised
     * {@code DeviceLimits.maxMultiDrawDirectInterleavedDrawCount}, so the frontend rejects a
     * larger call before it reaches the backend. Terrain groups are far below this.
     */
    static final int MAX_BATCH_DRAWS = 4096;
    /** No per-draw root CBV: the batch records plain {@code DrawIndexedInstanced}. */
    static final int NO_CBV = -1;

    private Dx12MultiDrawIndexedArgs() {
    }

    /**
     * One validated batch.
     *
     * @param count        number of records
     * @param indexCounts  {@code IndexCountPerInstance} per record
     * @param firstIndices {@code StartIndexLocation} per record
     * @param baseVertices {@code BaseVertexLocation} per record (signed)
     */
    record Plan(
        int count,
        int[] indexCounts,
        int[] firstIndices,
        int[] baseVertices
    ) {
    }

    /**
     * Consume {@code drawCount * 3} ints from {@code drawParameters} and return the packed
     * record fields. The buffer position advances only when the whole batch validates, so a
     * rejected call does not leave a half-consumed buffer behind.
     *
     * @throws IllegalArgumentException when the count is out of range or the buffer is short
     */
    static Plan plan(IntBuffer drawParameters, int drawCount) {
        if (drawCount < 0) {
            throw new IllegalArgumentException("drawCount must be non-negative (got " + drawCount + ")");
        }
        if (drawCount == 0) {
            return new Plan(0, new int[0], new int[0], new int[0]);
        }
        if (drawCount > MAX_BATCH_DRAWS) {
            throw new IllegalArgumentException("drawCount " + drawCount
                + " exceeds the indexed batch cap " + MAX_BATCH_DRAWS);
        }
        if (drawParameters == null) {
            throw new IllegalArgumentException("drawParameters is null");
        }
        int needed = drawCount * INTS_PER_DRAW;
        if (drawParameters.remaining() < needed) {
            throw new IllegalArgumentException("drawParameters has " + drawParameters.remaining()
                + " remaining ints, needs " + needed + " for " + drawCount + " draws");
        }
        int[] indexCounts = new int[drawCount];
        int[] firstIndices = new int[drawCount];
        int[] baseVertices = new int[drawCount];
        int base = drawParameters.position();
        for (int i = 0; i < drawCount; i++) {
            int p = base + i * INTS_PER_DRAW;
            int firstIndex = drawParameters.get(p);
            int indexCount = drawParameters.get(p + 1);
            int baseVertex = drawParameters.get(p + 2);
            if (firstIndex < 0) {
                throw new IllegalArgumentException("draw " + i + " firstIndex " + firstIndex
                    + " is negative (D3D12 StartIndexLocation is UINT)");
            }
            if (indexCount < 0) {
                throw new IllegalArgumentException("draw " + i + " indexCount " + indexCount
                    + " is negative (D3D12 IndexCountPerInstance is UINT)");
            }
            indexCounts[i] = indexCount;
            firstIndices[i] = firstIndex;
            baseVertices[i] = baseVertex;
        }
        drawParameters.position(base + needed);
        return new Plan(drawCount, indexCounts, firstIndices, baseVertices);
    }

    /**
     * Dense root-CBV index of the per-draw {@code ChunkSection} uniform, or {@link #NO_CBV} when
     * the pipeline does not declare it. The index is the same one
     * {@code Dx12RenderPassBackend.pushDescriptors} uses: the {@code k}-th UNIFORM_BUFFER in the
     * pipeline's flat binding order, which the native root signature maps to root parameter
     * {@code k}.
     *
     * <p>The 26.4 terrain stream changes exactly this root CBV before every draw (bytecode:
     * {@code LevelRenderer.lambda$prepareChunkRenders$2} → {@code uploader.setUniform("ChunkSection", …)};
     * {@code ChunkSectionsToRender$DrawSeparate.render} → {@code drawMultipleIndexed} → frontend
     * replay → {@code drawIndexed}). A native batch can therefore bind the other state once and
     * replay only this CBV plus the draw arguments, which is what makes the 1188-draw terrain
     * path batchable without touching the pipeline, vertex/index buffers or descriptor table.
     */
    static int chunkSectionCbvIndex(@Nullable List<Dx12BindGroupEntry> bindings) {
        if (bindings == null) {
            return NO_CBV;
        }
        int cbv = 0;
        for (Dx12BindGroupEntry entry : bindings) {
            if (entry.type() != Dx12BindGroupEntry.Type.UNIFORM_BUFFER) {
                continue;
            }
            if ("ChunkSection".equals(entry.name())) {
                return cbv;
            }
            cbv++;
        }
        return NO_CBV;
    }

    /**
     * Validate the common draw/instance fields before a native batch call. Returns {@code null}
     * when the batch is valid, otherwise the reason (the backend logs it once and falls back to
     * the serial path rather than recording a malformed batch).
     */
    static @Nullable String validateCommon(Plan plan, int instanceCount, int firstInstance) {
        if (plan.count() <= 0) {
            return "empty batch";
        }
        if (instanceCount < 0) {
            return "instanceCount " + instanceCount + " is negative";
        }
        if (firstInstance < 0) {
            return "firstInstance " + firstInstance + " is negative";
        }
        return null;
    }

    /** Short one-line summary for the diag line; cheap enough to call once per flush. */
    static String summary(Plan plan) {
        if (plan.count() == 0) {
            return "n=0";
        }
        int zero = 0;
        int maxIndexCount = 0;
        long sum = 0L;
        for (int i = 0; i < plan.count(); i++) {
            int c = plan.indexCounts()[i];
            if (c == 0) {
                zero++;
            }
            maxIndexCount = Math.max(maxIndexCount, c);
            sum += c;
        }
        return "n=" + plan.count() + " sumIndex=" + sum + " maxIndex=" + maxIndexCount
            + " zeroEntries=" + zero;
    }
}
