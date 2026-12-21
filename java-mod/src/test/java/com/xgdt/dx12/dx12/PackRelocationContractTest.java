package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import java.util.TreeSet;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import org.junit.jupiter.api.Test;

/**
 * Checks the production archive's relocated sidecar layout without bootstrapping Minecraft:
 * plain vanilla-compatible {@code pack.mcmeta}, no generated maps in the stitched block tree,
 * a complete {@code textures/labpbr/block/} tree matching the base block stems, and the
 * manifest policy/counts that describe it.
 */
final class PackRelocationContractTest {
    private static final String PACK_FILE = "RedstonePBR-1.1.0.zip";
    private static final String BASE_BLOCK_DIR = "assets/minecraft/textures/block/";
    private static final String SIDECAR_BLOCK_DIR = "assets/minecraft/textures/labpbr/block/";
    private static final String VANILLA_ATLAS = "assets/minecraft/atlases/blocks.json";
    private static final int BASE_BLOCKS = 1322;

    @Test
    void packMcmetaIsPlainPackAndNoSidecarsRemainInTheBlockTree() throws Exception {
        final Path pack = locatePack();
        final JsonObject mcmeta = readJson(pack, "pack.mcmeta");
        assertEquals(Set.of("pack"), mcmeta.keySet(),
            "pack.mcmeta must contain only the plain packed 'pack' object");
        assertFalse(mcmeta.has("filter"), "pack.mcmeta must not carry a filter override");
        final JsonObject section = mcmeta.getAsJsonObject("pack");
        assertNotNull(section, "pack.mcmeta is missing its 'pack' object");
        assertEquals(104, section.get("pack_format").getAsInt(), "pack_format");
        assertEquals("[104,0]", section.get("min_format").toString(), "min_format");
        assertEquals("[104,0]", section.get("max_format").toString(), "max_format");
        final String description = section.get("description").getAsString();
        assertTrue(description.contains("relocated sidecars"),
            "description should name the relocated sidecar layout: " + description);
        assertFalse(description.toLowerCase().contains("atlas filter"),
            "description must not mention the removed atlas filter overlay");

        int legacySidecars = 0;
        int relocatedSidecars = 0;
        try (ZipFile zip = new ZipFile(pack.toFile())) {
            final var entries = zip.entries();
            while (entries.hasMoreElements()) {
                final String name = entries.nextElement().getName();
                if (name.startsWith(BASE_BLOCK_DIR) && name.endsWith(".png")
                    && (name.endsWith("_s.png") || name.endsWith("_n.png"))) {
                    legacySidecars++;
                }
                if (name.startsWith(SIDECAR_BLOCK_DIR) && name.endsWith(".png")) {
                    relocatedSidecars++;
                }
            }
            assertNotNull(zip.getEntry(VANILLA_ATLAS),
                "the vanilla blocks atlas definition must stay in the pack");
            assertNotNull(zip.getEntry("pack.mcmeta"));
            assertNotNull(zip.getEntry("pack.png"));
            assertNotNull(zip.getEntry("redstone_pbr/manifest.json"));
        }
        assertEquals(0, legacySidecars, "no _s/_n sidecar may exist under textures/block/");
        assertEquals(BASE_BLOCKS * 2, relocatedSidecars,
            "all generated sidecars must live under textures/labpbr/block/");
    }

    @Test
    void relocatedTreeMatchesBaseBlockStemsExactly() throws Exception {
        final Path pack = locatePack();
        final TreeSet<String> baseStems = new TreeSet<>();
        final TreeSet<String> specularStems = new TreeSet<>();
        final TreeSet<String> normalStems = new TreeSet<>();
        final TreeSet<String> otherRelocated = new TreeSet<>();
        int legacySidecars = 0;
        try (ZipFile zip = new ZipFile(pack.toFile())) {
            final var entries = zip.entries();
            while (entries.hasMoreElements()) {
                final String name = entries.nextElement().getName();
                if (!name.endsWith(".png")) {
                    continue;
                }
                if (name.startsWith(BASE_BLOCK_DIR)) {
                    final String stem = name.substring(BASE_BLOCK_DIR.length(),
                        name.length() - ".png".length());
                    if (stem.contains("/")) {
                        continue;
                    }
                    if (stem.endsWith("_s") || stem.endsWith("_n")) {
                        legacySidecars++;
                    } else {
                        baseStems.add(stem);
                    }
                } else if (name.startsWith(SIDECAR_BLOCK_DIR)) {
                    final String relative = name.substring(SIDECAR_BLOCK_DIR.length(),
                        name.length() - ".png".length());
                    if (relative.endsWith("_s")) {
                        specularStems.add(relative.substring(0, relative.length() - 2));
                    } else if (relative.endsWith("_n")) {
                        normalStems.add(relative.substring(0, relative.length() - 2));
                    } else {
                        otherRelocated.add(relative);
                    }
                }
            }
            assertEquals(0, legacySidecars, "legacy block-tree sidecars must be zero");
            assertEquals(0, otherRelocated.size(),
                "relocated tree must contain only _s/_n sidecars: " + otherRelocated);
            assertEquals(BASE_BLOCKS, baseStems.size(), "base block texture count");
            assertEquals(BASE_BLOCKS, specularStems.size(), "relocated _s count");
            assertEquals(BASE_BLOCKS, normalStems.size(), "relocated _n count");
            assertEquals(baseStems, specularStems, "relocated _s stems must equal base stems");
            assertEquals(baseStems, normalStems, "relocated _n stems must equal base stems");

            for (String stem : baseStems) {
                assertNotNull(zip.getEntry(BASE_BLOCK_DIR + stem + ".png"),
                    "base texture must exist for relocated sidecar stem " + stem);
                assertNotNull(zip.getEntry(SIDECAR_BLOCK_DIR + stem + "_s.png"),
                    "specular sidecar missing for " + stem);
                assertNotNull(zip.getEntry(SIDECAR_BLOCK_DIR + stem + "_n.png"),
                    "normal sidecar missing for " + stem);
            }
        }
    }

    @Test
    void manifestPolicyCountsVersionAndZipEntriesMatchTheRelocatedPack() throws Exception {
        final Path pack = locatePack();
        final JsonObject manifest = readJson(pack, "redstone_pbr/manifest.json");
        final JsonObject packSection = manifest.getAsJsonObject("pack");
        assertEquals("RedstonePBR", packSection.get("name").getAsString());
        assertEquals("1.1.0", packSection.get("version").getAsString());
        assertEquals("redstone-pbr-vanilla-labpbr", packSection.get("id").getAsString());
        assertEquals(104, packSection.get("format").getAsInt());

        final JsonObject policy = manifest.getAsJsonObject("policy");
        assertEquals(Set.of("vanilla_assets", "vanilla_art", "sidecar_layout", "pbr_standard"),
            policy.keySet(), "manifest policy keys");
        assertEquals("byte-identical", policy.get("vanilla_assets").getAsString());
        assertEquals("byte-identical", policy.get("vanilla_art").getAsString());
        assertEquals("relocated textures/labpbr/block (loader-preferred safe tree)",
            policy.get("sidecar_layout").getAsString());
        assertEquals("LabPBR 1.3", policy.get("pbr_standard").getAsString());

        final JsonObject counts = manifest.getAsJsonObject("counts");
        assertEquals(Set.of("vanilla_assets", "vanilla_pngs", "block_textures", "specular_maps",
                "normal_maps", "relocated_sidecars", "animated_strips", "zip_entries"),
            counts.keySet(), "manifest counts keys");
        assertEquals(11786, counts.get("vanilla_assets").getAsInt());
        assertEquals(4010, counts.get("vanilla_pngs").getAsInt());
        assertEquals(1322, counts.get("block_textures").getAsInt());
        assertEquals(1322, counts.get("specular_maps").getAsInt());
        assertEquals(1322, counts.get("normal_maps").getAsInt());
        assertEquals(2644, counts.get("relocated_sidecars").getAsInt());
        assertEquals(54, counts.get("animated_strips").getAsInt());
        assertEquals(14433, counts.get("zip_entries").getAsInt());
        assertFalse(counts.has("vanilla_assets_byte_identical"));
        assertFalse(counts.has("atlas_filter_overlays"));

        int entries = 0;
        int relocatedSidecars = 0;
        int baseBlocks = 0;
        try (ZipFile zip = new ZipFile(pack.toFile())) {
            final var enumeration = zip.entries();
            while (enumeration.hasMoreElements()) {
                final ZipEntry entry = enumeration.nextElement();
                entries++;
                final String name = entry.getName();
                if (name.startsWith(SIDECAR_BLOCK_DIR) && name.endsWith(".png")) {
                    relocatedSidecars++;
                } else if (name.startsWith(BASE_BLOCK_DIR) && name.endsWith(".png")) {
                    baseBlocks++;
                }
            }
        }
        assertEquals(counts.get("zip_entries").getAsInt(), entries, "zip entry count vs manifest");
        assertEquals(counts.get("relocated_sidecars").getAsInt(), relocatedSidecars,
            "relocated sidecar entries vs manifest");
        assertEquals(counts.get("block_textures").getAsInt(), baseBlocks,
            "base block entries vs manifest");
        assertEquals(14433, entries, "production zip entry count");
    }

    private static JsonObject readJson(Path zipPath, String entry) throws Exception {
        try (ZipFile zip = new ZipFile(zipPath.toFile())) {
            final ZipEntry item = zip.getEntry(entry);
            assertNotNull(item, "missing zip entry " + entry);
            try (InputStreamReader reader = new InputStreamReader(zip.getInputStream(item),
                StandardCharsets.UTF_8)) {
                final JsonElement parsed = JsonParser.parseReader(reader);
                assertTrue(parsed.isJsonObject(), entry + " must be a JSON object");
                return parsed.getAsJsonObject();
            }
        }
    }

    private static Path locatePack() {
        final List<Path> starts = new ArrayList<>();
        starts.add(Path.of("").toAbsolutePath());
        starts.add(Path.of(System.getProperty("user.dir")).toAbsolutePath());
        for (Path start : starts) {
            for (Path dir = start; dir != null; dir = dir.getParent()) {
                final Path candidate = dir.resolve("dist").resolve(PACK_FILE);
                if (Files.isRegularFile(candidate)) {
                    return candidate.toAbsolutePath().normalize();
                }
            }
        }
        throw new AssertionError("could not locate dist/" + PACK_FILE + " from " + starts);
    }
}
