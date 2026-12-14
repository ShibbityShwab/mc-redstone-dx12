package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/**
 * Pins the 26.4 {@code GpuSurface} semantics this adapter maps:
 *
 * <ul>
 *   <li>{@code createSurface}'s boolean is {@code preferDXGI}, not vsync;</li>
 *   <li>a native D3D12 surface is always DXGI-backed, whatever the preference;</li>
 *   <li>the advertised present modes are the DXGI subset of 26.4's enum: {@code FIFO} is
 *       mandatory, {@code FIFO_RELAXED} is not part of the contract, and {@code IMMEDIATE}/
 *       {@code MAILBOX} are only advertised when the native swapchain reports them (tearing).</li>
 * </ul>
 *
 * <p>The client-jar side of these facts is re-checked by
 * {@code scripts/verify-surface-26.4.ps1}; this test protects the adapter's translation without
 * needing the client jar or the native DLL.
 */
final class Dx12SurfaceContractTest {

    @Test
    void presentModeOrdinalsMatchThe26_4Enum() {
        // GpuSurface.PresentMode: IMMEDIATE, MAILBOX, FIFO, FIFO_RELAXED in declaration order.
        assertEquals(0, Dx12SurfaceContract.IMMEDIATE);
        assertEquals(1, Dx12SurfaceContract.MAILBOX);
        assertEquals(2, Dx12SurfaceContract.FIFO);
        assertEquals(3, Dx12SurfaceContract.FIFO_RELAXED);
    }

    @Test
    void tearingSwapchainAdvertisesImmediateMailboxAndFifo() {
        assertArrayEquals(new int[] {0, 1, 2},
            Dx12SurfaceContract.advertisedModes(new int[] {0, 1, 2}));
    }

    @Test
    void nonTearingSwapchainAdvertisesMailboxAndFifoWithoutImmediate() {
        assertArrayEquals(new int[] {1, 2},
            Dx12SurfaceContract.advertisedModes(new int[] {1, 2}));
    }

    @Test
    void fifoRelaxedIsNeverAdvertised() {
        // The frozen C++ oracle reports {0,2,3}; the adapter must drop 3 at the boundary, since
        // 26.4's D3D12GpuSurface rejects FIFO_RELAXED instead of presenting it as FIFO.
        assertArrayEquals(new int[] {0, 2},
            Dx12SurfaceContract.advertisedModes(new int[] {0, 2, 3}));
        assertArrayEquals(new int[] {2},
            Dx12SurfaceContract.advertisedModes(new int[] {3}));
    }

    @Test
    void fifoIsAlwaysAvailableForTheVsyncPath() {
        // PresentMode.getSupportedVsyncMode(modes, vsync=true) only looks for FIFO; dropping it
        // would throw "No supported presentation mode was found" at startup with vsync on.
        assertArrayEquals(new int[] {2}, Dx12SurfaceContract.advertisedModes(null));
        assertArrayEquals(new int[] {2}, Dx12SurfaceContract.advertisedModes(new int[0]));
        assertArrayEquals(new int[] {0, 2},
            Dx12SurfaceContract.advertisedModes(new int[] {0}));
    }

    @Test
    void duplicatesAndUnknownOrdinalsAreIgnoredInCanonicalOrder() {
        assertArrayEquals(new int[] {0, 1, 2},
            Dx12SurfaceContract.advertisedModes(new int[] {2, 1, 0, 1, 0, 99, -1}));
    }

    @Test
    void bothPreferenceValuesResolveToTheActualDXGISurface() {
        assertTrue(Dx12SurfaceContract.actualIsDXGI(true));
        assertTrue(Dx12SurfaceContract.actualIsDXGI(false),
            "a D3D12 backend cannot hand the game a non-DXGI surface");
        // Minecraft gates the createSurface preference on this capability; it must stay true or
        // the game would always pass false and no DXGI surface would ever be requested.
        assertTrue(Dx12SurfaceContract.DXGI_SURFACE_FEATURE);
    }

    @Test
    void theDiagnosticSaysThePreferenceIsNotVsync() {
        for (boolean preferDXGI : new boolean[] {true, false}) {
            String line = Dx12SurfaceContract.describePreference(preferDXGI);
            assertTrue(line.contains("preferDXGI=" + preferDXGI), line);
            assertTrue(line.contains("actual isDXGI=true"), line);
            assertTrue(line.contains("vsync is selected separately via PresentMode"), line);
            assertFalse(line.contains("mode="), line);
        }
    }
}
