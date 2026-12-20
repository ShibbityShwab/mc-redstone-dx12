package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.HashSet;
import java.util.Set;
import org.junit.jupiter.api.Test;

/** Pure P-022a optical-class classifier and material-flag contract tests. */
final class BlockOpticalClassTest {
    @Test
    void classifierCoversTheExplicitOpticalClassMatrix() {
        assertEquals(BlockMaterialLibrary.OpticalClass.WATER,
            BlockMaterialLibrary.classifyKey("minecraft:water"));
        assertEquals(BlockMaterialLibrary.OpticalClass.FLOWING_WATER,
            BlockMaterialLibrary.classifyKey("minecraft:flowing_water"));
        assertEquals(BlockMaterialLibrary.OpticalClass.GLASS,
            BlockMaterialLibrary.classifyKey("minecraft:glass"));
        assertEquals(BlockMaterialLibrary.OpticalClass.GLASS,
            BlockMaterialLibrary.classifyKey("minecraft:glass_pane"));
        assertEquals(BlockMaterialLibrary.OpticalClass.STAINED_GLASS,
            BlockMaterialLibrary.classifyKey("minecraft:red_stained_glass"));
        assertEquals(BlockMaterialLibrary.OpticalClass.STAINED_GLASS,
            BlockMaterialLibrary.classifyKey("minecraft:blue_stained_glass_pane"));
        assertEquals(BlockMaterialLibrary.OpticalClass.STAINED_GLASS,
            BlockMaterialLibrary.classifyKey("minecraft:tinted_glass"));
        for (String ice : new String[] {
            "ice", "packed_ice", "blue_ice", "frosted_ice", "brittle_ice"
        }) {
            assertEquals(BlockMaterialLibrary.OpticalClass.ICE,
                BlockMaterialLibrary.classifyKey("minecraft:" + ice), ice);
        }
        for (String cutout : new String[] {
            "oak_leaves", "red_poplar_leaves", "leaves", "short_grass", "tall_grass",
            "poppy", "oak_sapling", "sugar_cane", "kelp", "tube_coral_fan"
        }) {
            assertEquals(BlockMaterialLibrary.OpticalClass.LEAVES_CUTOUT,
                BlockMaterialLibrary.classifyKey("minecraft:" + cutout), cutout);
        }
        assertEquals(BlockMaterialLibrary.OpticalClass.OPAQUE,
            BlockMaterialLibrary.classifyKey("minecraft:torch"));
        assertEquals(BlockMaterialLibrary.OpticalClass.OPAQUE,
            BlockMaterialLibrary.classifyKey("minecraft:stone"));
        assertEquals(BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.classifyKey("minecraft:lava"));
        assertEquals(BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.classifyKey(""));
        assertEquals(BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.classifyKey(null));
        assertEquals(BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.classifyKey("examplemod:glass"));
    }

    @Test
    void opticalClassCodesAndFlagBitsAreStableSharedContract() {
        BlockMaterialLibrary.OpticalClass[] classes = {
            BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.OpticalClass.OPAQUE,
            BlockMaterialLibrary.OpticalClass.WATER,
            BlockMaterialLibrary.OpticalClass.FLOWING_WATER,
            BlockMaterialLibrary.OpticalClass.GLASS,
            BlockMaterialLibrary.OpticalClass.STAINED_GLASS,
            BlockMaterialLibrary.OpticalClass.ICE,
            BlockMaterialLibrary.OpticalClass.LEAVES_CUTOUT,
        };
        int[] expectedCodes = {0, 1, 2, 3, 4, 5, 6, 7};
        Set<Integer> seen = new HashSet<>();
        for (int i = 0; i < classes.length; ++i) {
            assertEquals(expectedCodes[i], classes[i].code(), classes[i].name());
            assertTrue(seen.add(classes[i].code()));
            int low = BlockMaterialLibrary.packLowFlags(false, false, false, false, classes[i]);
            assertEquals(classes[i].code() << 4, low, classes[i].name());
            assertEquals(classes[i], BlockMaterialLibrary.opticalClassOfFlags(low),
                classes[i].name());
        }
    }

    @Test
    void lowFlagsPreserveSidecarGlassAndFoliageBitsAndHighPbrBits() {
        // bit 0 normal, bit 1 specular, bit 2 legacy glass, bit 3 foliage, bits 4..7 class.
        int water = BlockMaterialLibrary.packLowFlags(true, true, false, false,
            BlockMaterialLibrary.OpticalClass.WATER);
        assertEquals(1 | 2 | (2 << 4), water);
        int glass = BlockMaterialLibrary.packLowFlags(false, true, true, false,
            BlockMaterialLibrary.OpticalClass.GLASS);
        assertEquals(2 | 4 | (4 << 4), glass);
        int leaves = BlockMaterialLibrary.packLowFlags(false, false, false, true,
            BlockMaterialLibrary.OpticalClass.LEAVES_CUTOUT);
        assertEquals(8 | (7 << 4), leaves);
        int ice = BlockMaterialLibrary.packLowFlags(false, false, false, false,
            BlockMaterialLibrary.OpticalClass.ICE);
        assertEquals(6 << 4, ice);
        assertNotEquals(0, ice & 0xF0, "class bits must survive the low-byte mask");

        int packed = LabPbrSidecar.packFlags(glass, 0.2f, 0.5f, 0.75f);
        assertEquals(glass, packed & 0xFF);
        assertEquals(BlockMaterialLibrary.OpticalClass.GLASS,
            BlockMaterialLibrary.opticalClassOfFlags(packed));
        // 4-bit metalness and 8-bit emissive quantise the requested 0.5 and 0.75.
        assertEquals(8.0f / 15.0f, LabPbrSidecar.decodeMetalness(packed), 1e-6f);
        assertEquals(191.0f / 255.0f, LabPbrSidecar.decodeEmissive(packed), 1e-6f);
    }

    @Test
    void legacyGlassBitWithoutClassBitsDecodesAsGlassAndUnknownDoesNotSetIt() {
        int legacy = 2 | 4; // _s sidecar + old glass heuristic, no class nibble
        assertEquals(BlockMaterialLibrary.OpticalClass.GLASS,
            BlockMaterialLibrary.opticalClassOfFlags(legacy));
        int unknown = BlockMaterialLibrary.packLowFlags(false, false, false, false,
            BlockMaterialLibrary.OpticalClass.UNKNOWN);
        assertEquals(0, unknown);
        assertEquals(BlockMaterialLibrary.OpticalClass.UNKNOWN,
            BlockMaterialLibrary.opticalClassOfFlags(unknown));
    }
}
