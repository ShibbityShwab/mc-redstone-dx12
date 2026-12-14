package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.ByteOrder;
import java.nio.IntBuffer;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * CPU-only tests for {@link Dx12MultiDrawIndexedArgs}: the 26.4 interleaved buffer layout, the
 * D3D12 argument reordering, the 1188-draw terrain-scale batch, validation, and the
 * {@code ChunkSection} root-CBV index used by the native batch.
 */
class Dx12MultiDrawIndexedArgsTest {

    private static IntBuffer interleaved(int... triples) {
        IntBuffer buffer = java.nio.ByteBuffer.allocateDirect(triples.length * 4)
            .order(ByteOrder.LITTLE_ENDIAN).asIntBuffer();
        buffer.put(triples);
        buffer.flip();
        return buffer;
    }

    @Test
    void packsFirstIndexIndexCountBaseVertexInThatOrder() {
        // 26.4 VkMultiDrawIndexedInfoEXT order: firstIndex, indexCount, vertexOffset.
        IntBuffer params = interleaved(7, 30, -5, 11, 6, 2);
        Dx12MultiDrawIndexedArgs.Plan plan = Dx12MultiDrawIndexedArgs.plan(params, 2);

        assertEquals(2, plan.count());
        assertEquals(30, plan.indexCounts()[0]);
        assertEquals(7, plan.firstIndices()[0]);
        assertEquals(-5, plan.baseVertices()[0]);
        assertEquals(6, plan.indexCounts()[1]);
        assertEquals(11, plan.firstIndices()[1]);
        assertEquals(2, plan.baseVertices()[1]);
        // The buffer was consumed exactly once.
        assertEquals(0, params.remaining());
    }

    @Test
    void packsThe1188DrawTerrainShapedBatch() {
        int draws = 1188;
        int[] triples = new int[draws * 3];
        for (int i = 0; i < draws; i++) {
            triples[i * 3] = i * 2;          // firstIndex
            triples[i * 3 + 1] = 6 + (i % 7); // indexCount
            triples[i * 3 + 2] = -i;          // baseVertex (signed)
        }
        IntBuffer params = interleaved(triples);
        Dx12MultiDrawIndexedArgs.Plan plan = Dx12MultiDrawIndexedArgs.plan(params, draws);

        assertEquals(draws, plan.count());
        assertEquals(23_760, draws * 20, "1188 records * 20-byte D3D12 argument");
        assertEquals(0, plan.firstIndices()[0]);
        assertEquals(6, plan.indexCounts()[0]);
        assertEquals(0, plan.baseVertices()[0]);
        assertEquals(1187 * 2, plan.firstIndices()[draws - 1]);
        assertEquals(1187, -plan.baseVertices()[draws - 1]);
        assertTrue(Dx12MultiDrawIndexedArgs.summary(plan).contains("n=1188"));
    }

    @Test
    void rejectsNegativeCountsAndShortBuffersWithoutConsuming() {
        IntBuffer params = interleaved(0, 6, 0, 1, 6, 0);
        params.position(0);
        assertThrows(IllegalArgumentException.class,
            () -> Dx12MultiDrawIndexedArgs.plan(params, 3));
        assertEquals(0, params.position(), "a rejected plan must not consume the buffer");

        assertThrows(IllegalArgumentException.class,
            () -> Dx12MultiDrawIndexedArgs.plan(params, -1));
        assertThrows(IllegalArgumentException.class,
            () -> Dx12MultiDrawIndexedArgs.plan(params, Dx12MultiDrawIndexedArgs.MAX_BATCH_DRAWS + 1));
    }

    @Test
    void rejectsNegativeUnsignedFieldsButAcceptsSignedBaseVertex() {
        assertThrows(IllegalArgumentException.class,
            () -> Dx12MultiDrawIndexedArgs.plan(interleaved(-1, 6, 0), 1));
        assertThrows(IllegalArgumentException.class,
            () -> Dx12MultiDrawIndexedArgs.plan(interleaved(0, -6, 0), 1));
        Dx12MultiDrawIndexedArgs.Plan signed =
            Dx12MultiDrawIndexedArgs.plan(interleaved(0, 6, -12), 1);
        assertEquals(-12, signed.baseVertices()[0]);
    }

    @Test
    void zeroDrawIsAValidEmptyPlan() {
        Dx12MultiDrawIndexedArgs.Plan plan =
            Dx12MultiDrawIndexedArgs.plan(interleaved(), 0);
        assertEquals(0, plan.count());
        assertEquals("n=0", Dx12MultiDrawIndexedArgs.summary(plan));
    }

    @Test
    void chunkSectionIsTheDenseCbvIndexNotTheBindingIndex() {
        List<Dx12BindGroupEntry> bindings = new ArrayList<>();
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER,
            "TerrainUniform", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.TEXEL_BUFFER,
            "TerrainVertexBuffer", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER,
            "DynamicTransforms", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.SAMPLED_IMAGE,
            "Sampler0", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER,
            "ChunkSection", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER,
            "Fog", null));

        // Binding index 4, but the third CBV -> root parameter 2.
        assertEquals(2, Dx12MultiDrawIndexedArgs.chunkSectionCbvIndex(bindings));
    }

    @Test
    void absentChunkSectionMeansNoCbvBatch() {
        List<Dx12BindGroupEntry> bindings = new ArrayList<>();
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.UNIFORM_BUFFER,
            "DynamicTransforms", null));
        bindings.add(new Dx12BindGroupEntry(Dx12BindGroupEntry.Type.SAMPLED_IMAGE,
            "Sampler0", null));
        assertEquals(Dx12MultiDrawIndexedArgs.NO_CBV,
            Dx12MultiDrawIndexedArgs.chunkSectionCbvIndex(bindings));
        assertEquals(Dx12MultiDrawIndexedArgs.NO_CBV,
            Dx12MultiDrawIndexedArgs.chunkSectionCbvIndex(null));
    }

    @Test
    void validatesCommonInstanceFields() {
        Dx12MultiDrawIndexedArgs.Plan plan =
            Dx12MultiDrawIndexedArgs.plan(interleaved(0, 6, 0), 1);
        assertNull(Dx12MultiDrawIndexedArgs.validateCommon(plan, 1, 0));
        assertTrue(Dx12MultiDrawIndexedArgs.validateCommon(plan, -1, 0) != null);
        assertTrue(Dx12MultiDrawIndexedArgs.validateCommon(plan, 1, -1) != null);
    }

    @Test
    void abiLevelIsNegotiatedFromTheProbeTokenOnly() {
        assertEquals(1, Dx12Native.parseAbiLevel(null));
        assertEquals(1, Dx12Native.parseAbiLevel("AMD Radeon RX 9070 (D3D_FEATURE_LEVEL_12_2); ok"));
        assertEquals(2, Dx12Native.parseAbiLevel(
            "AMD Radeon RX 9070 (D3D_FEATURE_LEVEL_12_2); ok; abi=2"));
        assertEquals(2, Dx12Native.parseAbiLevel("adapter; abi=2;"));
        assertEquals(12, Dx12Native.parseAbiLevel("adapter; abi=12"));
        assertEquals(1, Dx12Native.parseAbiLevel("adapter; abi="));
        assertEquals(1, Dx12Native.parseAbiLevel("adapter; abi=x"));
    }
}
