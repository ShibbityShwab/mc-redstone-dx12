package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.HashMap;
import java.util.Map;
import net.minecraft.resources.Identifier;
import org.junit.jupiter.api.Test;

/**
 * The relocated sidecar tree must feed the block-average material table as well as the per-texel
 * atlas loader. These pure merge tests pin namespace/prefix filtering and relocated-over-legacy
 * precedence without needing a Minecraft client.
 */
final class BlockMaterialLibraryRelocationTest {
    private static Identifier id(String path) {
        return Identifier.fromNamespaceAndPath("minecraft", path);
    }

    @Test
    void relocatedSidecarsMergeWithBlocksAndOverrideLegacyTwins() {
        final Map<String, String> scan = new HashMap<>();
        final Map<Identifier, String> blocks = new HashMap<>();
        blocks.put(id("textures/block/stone.png"), "base-stone");
        blocks.put(id("textures/block/stone_s.png"), "legacy-stone-s");
        blocks.put(id("textures/block/stone_n.png"), "legacy-stone-n");
        blocks.put(id("textures/block/iron_block.png"), "base-iron");
        final Map<Identifier, String> relocated = new HashMap<>();
        relocated.put(id("textures/labpbr/block/stone_s.png"), "relocated-stone-s");
        relocated.put(id("textures/labpbr/block/stone_n.png"), "relocated-stone-n");
        relocated.put(id("textures/labpbr/block/iron_block_s.png"), "relocated-iron-s");

        BlockMaterialLibrary.mergeScannedTextures(scan, blocks, relocated);

        assertEquals(5, scan.size(), "2 bases + 3 unique sidecar keys");
        assertEquals("base-stone", scan.get("stone"));
        assertEquals("base-iron", scan.get("iron_block"));
        assertEquals("relocated-stone-s", scan.get("stone_s"), "relocated must win");
        assertEquals("relocated-stone-n", scan.get("stone_n"), "relocated must win");
        assertEquals("relocated-iron-s", scan.get("iron_block_s"));
        assertFalse(scan.containsKey("textures/labpbr/block/stone_s.png"));
    }

    @Test
    void relocatedOnlyPackPopulatesBothSidecarCountsAndBaseBlocks() {
        final Map<String, String> scan = new HashMap<>();
        final Map<Identifier, String> blocks = new HashMap<>();
        blocks.put(id("textures/block/stone.png"), "base-stone");
        blocks.put(id("textures/block/oak_leaves.png"), "base-leaves");
        final Map<Identifier, String> relocated = new HashMap<>();
        for (String base : new String[] {"stone", "oak_leaves"}) {
            relocated.put(id("textures/labpbr/block/" + base + "_s.png"), "s-" + base);
            relocated.put(id("textures/labpbr/block/" + base + "_n.png"), "n-" + base);
        }
        BlockMaterialLibrary.mergeScannedTextures(scan, blocks, relocated);
        int bases = 0;
        int normal = 0;
        int specular = 0;
        for (String name : scan.keySet()) {
            if (name.endsWith("_n")) {
                ++normal;
            } else if (name.endsWith("_s")) {
                ++specular;
            } else {
                ++bases;
            }
        }
        assertEquals(6, scan.size(), "2 bases + 4 relocated sidecars");
        assertEquals(2, bases);
        assertEquals(2, normal);
        assertEquals(2, specular);
        assertEquals("s-stone", scan.get("stone_s"));
    }

    @Test
    void unrelatedNamespacesPathsAndNonSidecarFilesAreIgnored() {
        final Map<String, String> scan = new HashMap<>();
        final Map<Identifier, String> blocks = new HashMap<>();
        blocks.put(id("textures/block/stone.png"), "base");
        blocks.put(Identifier.fromNamespaceAndPath("other", "textures/block/stone.png"), "wrong-ns");
        blocks.put(Identifier.fromNamespaceAndPath("minecraft", "textures/item/apple.png"), "wrong-path");
        final Map<Identifier, String> relocated = new HashMap<>();
        relocated.put(id("textures/labpbr/block/stone_s.png"), "safe-s");
        relocated.put(id("textures/labpbr/block/stone.png"), "relocated-base-ignored");
        relocated.put(id("textures/labpbr/block/stone_s.png.mcmeta"), "mcmeta-ignored");
        relocated.put(Identifier.fromNamespaceAndPath("other", "textures/labpbr/block/stone_n.png"), "wrong-ns");
        BlockMaterialLibrary.mergeScannedTextures(scan, blocks, relocated);
        assertEquals(Map.of("stone", "base", "stone_s", "safe-s"), scan);
        assertTrue(scan.containsKey("stone_s"));
    }
}
