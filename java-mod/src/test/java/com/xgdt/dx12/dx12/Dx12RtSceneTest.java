package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/** Pure gate test for per-section LabPBR material grids (rt_path_trace=1 alone must enable). */
final class Dx12RtSceneTest {
    @Test
    void materialGridIsWantedByAnyLegacyLightKeyOrPathTrace() {
        assertTrue(Dx12RtScene.materialGridWanted(1, 0, 0));
        assertTrue(Dx12RtScene.materialGridWanted(0, 1, 0));
        assertTrue(Dx12RtScene.materialGridWanted(0, 0, 1), "rt_path_trace=1 alone");
        assertTrue(Dx12RtScene.materialGridWanted(1, 1, 1));
        assertFalse(Dx12RtScene.materialGridWanted(0, 0, 0));
        assertFalse(Dx12RtScene.materialGridWanted(2, 2, 2));
    }
}
