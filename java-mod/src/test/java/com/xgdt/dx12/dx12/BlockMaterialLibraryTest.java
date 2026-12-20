package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;

/** Pure gate test: path-trace-only sessions must still request the material table. */
final class BlockMaterialLibraryTest {
    @Test
    void materialTableIsWantedByAnyLegacyLightKeyOrPathTrace() {
        assertTrue(BlockMaterialLibrary.materialsWanted(1, 0, 0));
        assertTrue(BlockMaterialLibrary.materialsWanted(0, 1, 0));
        assertTrue(BlockMaterialLibrary.materialsWanted(0, 0, 1), "rt_path_trace=1 alone");
        assertTrue(BlockMaterialLibrary.materialsWanted(1, 1, 1));
        assertFalse(BlockMaterialLibrary.materialsWanted(0, 0, 0));
        assertFalse(BlockMaterialLibrary.materialsWanted(2, 2, 2));
    }
}
