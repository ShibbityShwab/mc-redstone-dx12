package jnibench;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.LongBuffer;
import java.util.Arrays;

/**
 * Real-JVM measurements of the per-draw {@code dx12PushDescriptors} marshalling shapes.
 *
 * <p>Run with {@code run.ps1}; the harness loads {@code jni_bench.dll} directly (no Minecraft, no
 * D3D12 device, no GPU lease). It reports ns per push for:
 *
 * <ul>
 *   <li>{@code current} — six {@code Get*ArrayLength} calls + region reads (the pre-optimisation
 *       bridge shape, and what the frozen C++ bridge also did);</li>
 *   <li>{@code guarded} — all six lengths but one raw {@code GetArrayLength} each (the ABI v1
 *       optimisation this branch ships, contract-preserving);</li>
 *   <li>{@code lean} — no length checks; diagnostic only, contract-invalid;</li>
 *   <li>{@code raw} — raw length checks + raw region reads;</li>
 *   <li>{@code packed} — the ABI v2 candidate: one direct {@code ByteBuffer} of records;</li>
 *   <li>{@code noop} — the JNI transition floor.</li>
 * </ul>
 */
public final class JniBench {
    private static final int ARRAY_SLOTS = 16;

    private static native long pushCurrent(int count, int[] types, long[] buffers, long[] offsets,
        long[] lengths, int[] texelFormats, long[] views);

    private static native long pushGuarded(int count, int[] types, long[] buffers, long[] offsets,
        long[] lengths, int[] texelFormats, long[] views);

    private static native long pushLean(int count, int[] types, long[] buffers, long[] offsets,
        long[] lengths, int[] texelFormats, long[] views);

    private static native long pushRaw(int count, int[] types, long[] buffers, long[] offsets,
        long[] lengths, int[] texelFormats, long[] views);

    private static native long pushPacked(ByteBuffer records, int count);

    private static native long noop(long value);

    /** The LOD pipeline's table: one DynamicTransforms CBV + one VoxelLod atlas SRV. */
    private static final int[] LOD_TYPES = {0, 1};
    /** terrain_translucent's shape from the port notes: four CBVs + three SRVs. */
    private static final int[] TERRAIN_TYPES = {0, 0, 0, 0, 1, 1, 1};

    public static void main(String[] args) throws Exception {
        if (args.length < 1) {
            System.err.println("usage: JniBench <path-to-jni_bench.dll>");
            System.exit(2);
        }
        System.load(args[0]);
        System.out.println("jvm=" + System.getProperty("java.version")
            + " os=" + System.getProperty("os.name")
            + " arch=" + System.getProperty("os.arch"));

        int[][] shapes = {LOD_TYPES, TERRAIN_TYPES};
        String[] names = {"lod(2)", "terrain(7)"};
        for (int shape = 0; shape < shapes.length; shape++) {
            runShape(names[shape], shapes[shape]);
        }
    }

    private static void runShape(String name, int[] typeTable) {
        int count = typeTable.length;
        int[] types = new int[ARRAY_SLOTS];
        long[] buffers = new long[ARRAY_SLOTS];
        long[] offsets = new long[ARRAY_SLOTS];
        long[] lengths = new long[ARRAY_SLOTS];
        int[] texelFormats = new int[ARRAY_SLOTS];
        long[] views = new long[ARRAY_SLOTS];
        for (int i = 0; i < count; i++) {
            types[i] = typeTable[i];
            buffers[i] = 0x1000_0000L + i;
            offsets[i] = i * 256L;
            lengths[i] = 256L;
            texelFormats[i] = 0;
            views[i] = 0x2000_0000L + i;
        }
        ByteBuffer packed = ByteBuffer.allocateDirect(48 * ARRAY_SLOTS)
            .order(ByteOrder.LITTLE_ENDIAN);
        LongBuffer records = packed.asLongBuffer();
        for (int i = 0; i < count; i++) {
            records.put(i * 6, types[i]);
            records.put(i * 6 + 1, buffers[i]);
            records.put(i * 6 + 2, offsets[i]);
            records.put(i * 6 + 3, lengths[i]);
            records.put(i * 6 + 4, views[i]);
            records.put(i * 6 + 5, texelFormats[i]);
        }

        long current = pushCurrent(count, types, buffers, offsets, lengths, texelFormats, views);
        long guarded = pushGuarded(count, types, buffers, offsets, lengths, texelFormats, views);
        long lean = pushLean(count, types, buffers, offsets, lengths, texelFormats, views);
        long raw = pushRaw(count, types, buffers, offsets, lengths, texelFormats, views);
        long packedSum = pushPacked(packed, count);
        if (current != guarded || current != lean || current != raw) {
            throw new IllegalStateException("marshalling variants disagree for " + name
                + ": current=" + current + " guarded=" + guarded + " lean=" + lean + " raw=" + raw);
        }
        // The packed shape hashes the same fields; its accumulator differs by the feedback sum,
        // so only require a non-zero result here (the native parser validates kinds and bounds).
        if (packedSum == 0) {
            throw new IllegalStateException("packed path returned no checksum for " + name);
        }
        verifyShortUnusedArrayContract(count, types, buffers, offsets, texelFormats, views);

        // Warm up every variant (JIT + JNI table stubs) before any timing round.
        long sink = 0;
        for (int i = 0; i < 200_000; i++) {
            sink += pushCurrent(count, types, buffers, offsets, lengths, texelFormats, views);
            sink += pushGuarded(count, types, buffers, offsets, lengths, texelFormats, views);
            sink += pushLean(count, types, buffers, offsets, lengths, texelFormats, views);
            sink += pushRaw(count, types, buffers, offsets, lengths, texelFormats, views);
            sink += pushPacked(packed, count);
            sink += noop(i);
        }
        if (sink == 0x5EED_5EEDL) {
            throw new IllegalStateException("unreachable sink guard");
        }
        final long seed = sink;

        final int rounds = 9;
        final int iterations = 400_000;
        double[] noopNs = new double[rounds];
        double[] currentNs = new double[rounds];
        double[] guardedNs = new double[rounds];
        double[] leanNs = new double[rounds];
        double[] rawNs = new double[rounds];
        double[] packedNs = new double[rounds];
        for (int round = 0; round < rounds; round++) {
            noopNs[round] = time(iterations, () -> seed + noop(1));
            currentNs[round] = time(iterations,
                () -> seed + pushCurrent(count, types, buffers, offsets, lengths, texelFormats, views));
            guardedNs[round] = time(iterations,
                () -> seed + pushGuarded(count, types, buffers, offsets, lengths, texelFormats, views));
            leanNs[round] = time(iterations,
                () -> seed + pushLean(count, types, buffers, offsets, lengths, texelFormats, views));
            rawNs[round] = time(iterations,
                () -> seed + pushRaw(count, types, buffers, offsets, lengths, texelFormats, views));
            packedNs[round] = time(iterations, () -> seed + pushPacked(packed, count));
        }
        System.out.printf("%nshape=%s count=%d arrays=%d%n", name, count, ARRAY_SLOTS - count);
        System.out.printf("  noop    %8.1f ns/call%n", median(noopNs));
        System.out.printf("  current %8.1f ns/call  (6 length + region reads, jni-rs safe)%n",
            median(currentNs));
        System.out.printf("  guarded %8.1f ns/call  (all six lengths, 1 raw GetArrayLength each)%n",
            median(guardedNs));
        System.out.printf("  lean    %8.1f ns/call  (NO length checks; contract-invalid)%n",
            median(leanNs));
        System.out.printf("  raw     %8.1f ns/call  (raw lengths + raw region reads)%n",
            median(rawNs));
        System.out.printf("  packed  %8.1f ns/call  (direct ByteBuffer, ABI v2 candidate)%n",
            median(packedNs));
        System.out.printf("  per-frame (1188 draws): current %.3f ms, guarded %.3f ms, raw %.3f ms,"
                + " packed %.3f ms%n",
            median(currentNs) * 1188 / 1e6, median(guardedNs) * 1188 / 1e6,
            median(rawNs) * 1188 / 1e6, median(packedNs) * 1188 / 1e6);
    }

    /** A timed loop body; it returns nothing meaningful, but a value keeps the calls live. */
    private interface Loop {
        long run();
    }

    private static double time(int iterations, Loop action) {
        long start = System.nanoTime();
        for (int i = 0; i < iterations; i++) {
            action.run();
        }
        long elapsed = System.nanoTime() - start;
        return (double) elapsed / iterations;
    }

    /**
     * The verifier's contract test: a short array the binding kinds never read must still be
     * rejected (the frozen C++ bridge checked all six lengths before any read). {@code lean} is the
     * diagnostic variant that lost that contract; this method proves the other three keep it.
     */
    private static void verifyShortUnusedArrayContract(int count, int[] types, long[] buffers,
            long[] offsets, int[] texelFormats, long[] views) {
        long[] shortLengths = new long[1];
        expectRejected("current", () -> pushCurrent(count, types, buffers, offsets, shortLengths,
            texelFormats, views));
        expectRejected("guarded", () -> pushGuarded(count, types, buffers, offsets, shortLengths,
            texelFormats, views));
        expectRejected("raw", () -> pushRaw(count, types, buffers, offsets, shortLengths,
            texelFormats, views));
        long accepted = pushLean(count, types, buffers, offsets, shortLengths, texelFormats, views);
        if (accepted == 0) {
            throw new IllegalStateException("lean unexpectedly rejected a short UNUSED array");
        }
        System.out.println("contract: short unused lengths[] rejected by current/guarded/raw, "
            + "accepted by lean as expected");
    }

    private static void expectRejected(String variant, Loop call) {
        long value;
        try {
            value = call.run();
        } catch (IllegalStateException expected) {
            // The native side throws IllegalStateException for the short-array caller error.
            return;
        }
        throw new IllegalStateException(variant
            + " accepted a short unused array (returned " + value + ")");
    }

    private static double median(double[] values) {
        double[] copy = Arrays.copyOf(values, values.length);
        Arrays.sort(copy);
        return copy[copy.length / 2];
    }

    private JniBench() {
    }
}
