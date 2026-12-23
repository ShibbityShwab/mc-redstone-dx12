package com.xgdt.dx12.dx12;

import com.xgdt.dx12.config.Dx12Config;
import java.awt.image.BufferedImage;
import java.io.InputStream;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.atomic.AtomicInteger;
import javax.imageio.ImageIO;
import net.minecraft.client.Minecraft;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.packs.resources.Resource;
import net.minecraft.server.packs.resources.ResourceManager;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

/**
 * LabPBR material library (Remix phase 2, first slice) - real block-texture
 * colours for the local-light terms, plus LabPBR sidecar detection.
 *
 * <p>Why this exists: {@link RtxLightCollector} used to approximate a light's
 * colour from a hand-tuned block FAMILY table (torch warm, soul cyan, ...).
 * That is a guess, and it ignores every resource pack the player has active.
 * This library reads the actual block texture that the game's resource manager
 * resolved (vanilla or any pack, including LabPBR packs), averages it in linear
 * light and uses its HUE for the light, so the light a block emits matches the
 * texture the player sees. It also records whether the same pack ships the
 * LabPBR {@code _n} (normal) and {@code _s} (specular/roughness) sidecars, which
 * is the material data the reflection/GI phases consume next.
 *
 * <p>Deliberately independent of the 26.4 model/atlas classes: it lists
 * {@code textures/block/*.png} through the resource manager and matches a block
 * id to a texture name by prefix (with the few vanilla special cases), so it
 * keeps working when the model architecture changes and it works for pack
 * textures that are not stitched into the vanilla atlas.
 *
 * <p>Cost: one directory listing + a handful of tiny PNG decodes per resource
 * reload. Only entered when {@code rtx_lights=1} asks for a colour, so the
 * shipped profile never scans.
 */
public final class BlockMaterialLibrary {
    /** One resolved block material. Colours are LINEAR, normalised to max=1. */
    public record Material(float r, float g, float b, boolean normalMap,
                           boolean specularMap, String texture,
                           float roughness, float metalness, float emissive) {
        public boolean hasSidecar() {
            return this.normalMap || this.specularMap;
        }
    }

    /**
     * Explicit optical class carried in material-table flag bits 4..7 (P-022a). The codes are
     * shared with {@code renderer/crates/rt/src/materials.rs} and pinned in the path-trace shader
     * contract; older readers ignore these bits and keep using the legacy glass/foliage bits.
     */
    public enum OpticalClass {
        UNKNOWN(0),
        OPAQUE(1),
        WATER(2),
        FLOWING_WATER(3),
        GLASS(4),
        STAINED_GLASS(5),
        ICE(6),
        LEAVES_CUTOUT(7);

        private final int code;

        OpticalClass(int code) {
            this.code = code;
        }

        /** Four-bit code stored at {@code OPTICAL_CLASS_SHIFT}. */
        public int code() {
            return this.code;
        }

        /** Decode the class bits; zero with the legacy glass bit means glass. */
        public static OpticalClass fromFlags(int flags) {
            int code = (flags >>> OPTICAL_CLASS_SHIFT) & OPTICAL_CLASS_MASK;
            if (code == 0 && (flags & FLAG_GLASS) != 0) {
                return GLASS;
            }
            for (OpticalClass value : values()) {
                if (value.code == code) {
                    return value;
                }
            }
            return UNKNOWN;
        }
    }

    private static final Map<String, Resource> TEXTURES = new HashMap<>();
    private static final Map<Block, Material> CACHE = new HashMap<>();
    private static ResourceManager scannedWith;
    private static int textureCount;
    private static int baseTextureCount;
    private static int normalCount;
    private static int specularCount;
    private static final AtomicInteger FAILED_DECODES = new AtomicInteger();
    private static boolean scanFailed;
    private static boolean summaryLogged;

    /** Cooldown before a failed table build/upload may be retried by a caller request. */
    static final long PUSH_RETRY_COOLDOWN_NANOS = 5_000_000_000L;

    /**
     * Single-flight, generation-guarded upload lifecycle for the block-average material table.
     * Every attempt is tagged with the resource generation it was started for; an invalidate
     * advances the generation, clears the pushed state and discards any stale completion.
     * The worker id keeps a finishing old worker from clearing a newly started worker's state.
     */
    static final class PushLifecycle {
        static final long NO_GENERATION = -1L;
        static final long NO_WORKER = 0L;
        private static final long NO_COOLDOWN = Long.MIN_VALUE;

        enum AttemptResult {
            STALE,
            SUCCESS,
            FAILED
        }

        private long generation;
        private long pushedGeneration = NO_GENERATION;
        private long attemptGeneration = NO_GENERATION;
        private long retryNotBeforeNanos = NO_COOLDOWN;
        private long activeWorkerId = NO_WORKER;
        private long nextWorkerId;
        private boolean pending;

        synchronized long generation() {
            return generation;
        }

        synchronized boolean isPushed() {
            return pushedGeneration == generation;
        }

        synchronized boolean workerActive() {
            return activeWorkerId != NO_WORKER;
        }

        synchronized long attemptGeneration() {
            return attemptGeneration;
        }

        synchronized boolean pending() {
            return pending;
        }

        synchronized long retryNotBeforeNanos() {
            return retryNotBeforeNanos;
        }

        /** Invalidate the current generation: clear the success latch and discard retries. */
        synchronized long invalidate() {
            generation++;
            pushedGeneration = NO_GENERATION;
            retryNotBeforeNanos = NO_COOLDOWN;
            if (activeWorkerId != NO_WORKER) {
                pending = true;
            }
            return generation;
        }

        /**
         * Request an upload unless already pushed, cooling down, or covered by an in-flight
         * attempt. Returns the new worker id when the caller must start the worker thread,
         * otherwise {@link #NO_WORKER}.
         */
        synchronized long requestWorker(long nowNanos) {
            if (pushedGeneration == generation) {
                pending = false;
                return NO_WORKER;
            }
            if (nowNanos < retryNotBeforeNanos) {
                return NO_WORKER;
            }
            if (activeWorkerId != NO_WORKER) {
                if (attemptGeneration != generation) {
                    pending = true;
                }
                return NO_WORKER;
            }
            activeWorkerId = ++nextWorkerId;
            pending = true;
            return activeWorkerId;
        }

        /**
         * Start the next queued attempt for this worker, or retire the worker when idle,
         * pushed, or still inside the retry cooldown. Returns {@link #NO_GENERATION} when done.
         */
        synchronized long beginAttempt(long workerId, long nowNanos) {
            if (activeWorkerId != workerId || attemptGeneration != NO_GENERATION) {
                return NO_GENERATION;
            }
            if (!pending || pushedGeneration == generation
                    || nowNanos < retryNotBeforeNanos) {
                pending = false;
                activeWorkerId = NO_WORKER;
                return NO_GENERATION;
            }
            pending = false;
            attemptGeneration = generation;
            return generation;
        }

        synchronized boolean isCurrentAttempt(long workerId, long token) {
            return activeWorkerId == workerId && attemptGeneration == token
                && generation == token;
        }

        /**
         * Complete an attempt. Only the active worker's current-generation attempt may set
         * the success latch or cooldown; a completion from an invalidated generation is stale.
         */
        synchronized AttemptResult completeAttempt(long workerId, long token, boolean success,
                                                   long nowNanos) {
            if (activeWorkerId != workerId || attemptGeneration != token) {
                return AttemptResult.STALE;
            }
            attemptGeneration = NO_GENERATION;
            if (token != generation) {
                return AttemptResult.STALE;
            }
            if (success) {
                pushedGeneration = token;
                retryNotBeforeNanos = NO_COOLDOWN;
                pending = false;
                return AttemptResult.SUCCESS;
            }
            pushedGeneration = NO_GENERATION;
            retryNotBeforeNanos = addCooldown(nowNanos, PUSH_RETRY_COOLDOWN_NANOS);
            pending = false;
            return AttemptResult.FAILED;
        }

        synchronized void workerExited(long workerId) {
            if (activeWorkerId != workerId) {
                return;
            }
            activeWorkerId = NO_WORKER;
            attemptGeneration = NO_GENERATION;
            pending = false;
        }

        synchronized void workerStartFailed(long workerId, long nowNanos) {
            if (activeWorkerId != workerId) {
                return;
            }
            activeWorkerId = NO_WORKER;
            attemptGeneration = NO_GENERATION;
            pending = false;
            retryNotBeforeNanos = addCooldown(nowNanos, PUSH_RETRY_COOLDOWN_NANOS);
        }
    }

    private static final PushLifecycle UPLOAD = new PushLifecycle();

    private static long addCooldown(long nowNanos, long cooldownNanos) {
        final long deadline = nowNanos + cooldownNanos;
        return deadline < nowNanos ? Long.MAX_VALUE : deadline;
    }

    /**
     * True when the driver has observed a new non-null ResourceManager identity. A null
     * manager means "not ready yet" and must not erase the last observed manager.
     */
    static boolean resourceManagerChanged(Object previous, Object current) {
        return current != null && current != previous;
    }

    /** Drop every cache and the upload success latch (resource reload). */
    public static void invalidate() {
        synchronized (TEXTURES) {
            TEXTURES.clear();
            CACHE.clear();
            scannedWith = null;
            textureCount = 0;
            baseTextureCount = 0;
            normalCount = 0;
            specularCount = 0;
            FAILED_DECODES.set(0);
            scanFailed = false;
            summaryLogged = false;
            UPLOAD.invalidate();
        }
    }

    /**
     * Material for a block state, or {@code null} when the texture cannot be
     * found/decoded (caller keeps its family fallback). Never throws.
     */
    public static Material material(BlockState state) {
        if (state == null) {
            return null;
        }
        Block block = state.getBlock();
        synchronized (TEXTURES) {
            Material cached = CACHE.get(block);
            if (cached != null) {
                return cached;
            }
        }
        try {
            ensureScanned();
            Material m = load(block);
            synchronized (TEXTURES) {
                CACHE.put(block, m);   // null caches a miss too: no rescan per frame
            }
            return m;
        } catch (Throwable t) {
            return null;
        }
    }


    /** Per-row LabPBR flag bits (shared with the native `FLAG_*` constants). */
    private static final int FLAG_GLASS = 4;
    /** Bit 3 = foliage/cutout leaves; the opt-in G-buffer maps it to material id 1. */
    private static final int FLAG_FOLIAGE = 8;
    /** Bits 4..7 = explicit {@link OpticalClass} code (values 0..7). */
    static final int OPTICAL_CLASS_SHIFT = 4;
    static final int OPTICAL_CLASS_MASK = 0xF;

    private static final Set<String> ICE_KEYS = Set.of(
        "ice", "packed_ice", "blue_ice", "frosted_ice", "brittle_ice",
        "packed_ice_bricks", "chiseled_packed_ice", "ice_crystal");

    /** Explicit vanilla CUTOUT/CUTOUT_MIPPED vegetation and plant ids. */
    private static final Set<String> CUTOUT_KEYS = new HashSet<>(Set.of(
        "grass", "short_grass", "tall_grass", "fern", "large_fern", "dead_bush",
        "sugar_cane", "vine", "glow_lichen", "hanging_roots", "lily_pad",
        "seagrass", "tall_seagrass", "kelp", "kelp_plant", "sweet_berry_bush",
        "nether_sprouts", "crimson_roots", "warped_roots", "weeping_vines",
        "twisting_vines", "cactus_flower", "pink_petals", "wildflowers",
        "leaf_litter", "dandelion", "poppy", "blue_orchid", "allium",
        "azure_bluet", "red_tulip", "orange_tulip", "white_tulip", "pink_tulip",
        "oxeye_daisy", "cornflower", "lily_of_the_valley", "wither_rose",
        "torchflower", "closed_eyeblossom", "open_eyeblossom", "dripleaf",
        "small_dripleaf", "big_dripleaf", "big_dripleaf_stem", "bamboo",
        "bamboo_sapling", "mangrove_propagule", "azalea", "flowering_azalea",
        "pitcher_plant", "wheat", "carrots", "potatoes", "beetroots",
        "nether_wart", "cocoa", "sweet_berries", "torchflower_crop",
        "pitcher_crop", "pumpkin_stem", "melon_stem", "attached_pumpkin_stem",
        "attached_melon_stem", "cave_vines", "cave_vines_plant",
        "pale_hanging_moss", "pale_moss_carpet", "moss_carpet",
        "short_dry_grass", "tall_dry_grass", "bush", "firefly_bush",
        "golden_dandelion", "cactus", "chorus_flower", "chorus_plant"));

    static {
        // Flowers, saplings, crops, corals/fans and lily-like plants follow the same vanilla
        // naming families; keeping the explicit prefixes here avoids guessing from material
        // smoothness while still covering all colour/wood variants.
        for (String wood : new String[] {
            "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove",
            "cherry", "azalea", "pale_oak", "red_poplar", "orange_poplar",
            "yellow_poplar"
        }) {
            CUTOUT_KEYS.add(wood + "_sapling");
            CUTOUT_KEYS.add(wood + "_leaves");
        }
        for (String flower : new String[] {
            "sunflower", "lilac", "rose_bush", "peony"
        }) {
            CUTOUT_KEYS.add(flower);
        }
        for (String color : new String[] {
            "tube", "brain", "bubble", "fire", "horn"
        }) {
            CUTOUT_KEYS.add(color + "_coral");
            CUTOUT_KEYS.add(color + "_coral_fan");
            CUTOUT_KEYS.add(color + "_wall_fan");
        }
    }

    private BlockMaterialLibrary() {
    }

    /**
     * Explicit optical class for a registry key. Pure and deterministic (no Minecraft types),
     * so the class matrix is unit-testable. Unknown covers non-vanilla ids, empty ids and
     * non-water liquids; all other vanilla blocks are opaque unless listed above.
     */
    public static OpticalClass classifyKey(String blockKey) {
        if (blockKey == null || blockKey.isEmpty()) {
            return OpticalClass.UNKNOWN;
        }
        String lower = blockKey.toLowerCase(Locale.ROOT);
        int colon = lower.indexOf(':');
        String namespace = colon >= 0 ? lower.substring(0, colon) : "minecraft";
        String path = colon >= 0 ? lower.substring(colon + 1) : lower;
        if (!"minecraft".equals(namespace) || path.isEmpty()) {
            return OpticalClass.UNKNOWN;
        }
        if ("water".equals(path)) {
            return OpticalClass.WATER;
        }
        if ("flowing_water".equals(path)) {
            return OpticalClass.FLOWING_WATER;
        }
        if ("lava".equals(path) || "flowing_lava".equals(path)) {
            return OpticalClass.UNKNOWN;
        }
        if ("glass".equals(path) || "glass_pane".equals(path)) {
            return OpticalClass.GLASS;
        }
        if ("tinted_glass".equals(path)
            || path.endsWith("_stained_glass") || path.endsWith("_stained_glass_pane")) {
            return OpticalClass.STAINED_GLASS;
        }
        if (ICE_KEYS.contains(path)) {
            return OpticalClass.ICE;
        }
        if ("leaves".equals(path) || path.endsWith("_leaves") || CUTOUT_KEYS.contains(path)) {
            return OpticalClass.LEAVES_CUTOUT;
        }
        return OpticalClass.OPAQUE;
    }

    /**
     * Explicit optical class for a block state: key classification plus the fluid state's
     * source/flowing distinction for water (26.4 has one water block whose LEVEL/fluid state
     * distinguishes source and flowing water).
     */
    public static OpticalClass opticalClass(BlockState state) {
        if (state == null) {
            return OpticalClass.UNKNOWN;
        }
        Block block = state.getBlock();
        Identifier key = BuiltInRegistries.BLOCK.getKey(block);
        OpticalClass fromKey = classifyKey(key == null ? "" : key.toString());
        if (fromKey == OpticalClass.WATER || fromKey == OpticalClass.FLOWING_WATER) {
            try {
                return state.getFluidState().isSource()
                    ? OpticalClass.WATER : OpticalClass.FLOWING_WATER;
            } catch (Throwable ignored) {
                return fromKey;
            }
        }
        return fromKey;
    }

    /** Low-byte material flags: sidecar bits, legacy glass/foliage bits and optical class. */
    static int packLowFlags(boolean normalMap, boolean specularMap, boolean glassLike,
                            boolean foliageLike, OpticalClass opticalClass) {
        final int cls = opticalClass == null ? 0 : opticalClass.code();
        return (normalMap ? 1 : 0) | (specularMap ? 2 : 0)
            | (glassLike ? FLAG_GLASS : 0) | (foliageLike ? FLAG_FOLIAGE : 0)
            | ((cls & OPTICAL_CLASS_MASK) << OPTICAL_CLASS_SHIFT);
    }

    /** Decode the explicit optical class from a material-table flags word. */
    public static OpticalClass opticalClassOfFlags(int flags) {
        return OpticalClass.fromFlags(flags);
    }

    private enum UploadOutcome {
        SUCCESS,
        STALE
    }

    /**
     * Request the compact block material table upload (LabPBR 1b foundation).
     *
     * <p>At most one daemon thread named {@code dx12-block-materials} is active at a time.
     * A success is one-shot until {@link #invalidate()}; a failure leaves the table unpushed
     * and the next request is accepted only after {@link #PUSH_RETRY_COOLDOWN_NANOS}. The
     * render thread only enters the short state check here, never a scan, while waiting.
     *
     * @return true when this call started the daemon worker thread
     */
    public static boolean requestPush() {
        final long workerId;
        synchronized (TEXTURES) {
            workerId = UPLOAD.requestWorker(System.nanoTime());
        }
        if (workerId == PushLifecycle.NO_WORKER) {
            return false;
        }
        try {
            Thread t = new Thread(() -> runPushWorker(workerId), "dx12-block-materials");
            t.setDaemon(true);
            t.start();
            return true;
        } catch (Throwable t) {
            synchronized (TEXTURES) {
                UPLOAD.workerStartFailed(workerId, System.nanoTime());
            }
            System.err.println("[rt-materials] upload failed: " + t);
            System.err.flush();
            return false;
        }
    }

    /**
     * Compatibility entry point for callers of the old thread body: schedules the same
     * single-flight daemon upload as {@link #requestPush()}.
     */
    public static void pushToNative() {
        requestPush();
    }

    private static void runPushWorker(long workerId) {
        try {
            while (true) {
                final long token = UPLOAD.beginAttempt(workerId, System.nanoTime());
                if (token == PushLifecycle.NO_GENERATION) {
                    return;
                }
                final UploadOutcome outcome;
                try {
                    outcome = uploadForToken(workerId, token);
                } catch (Throwable t) {
                    UPLOAD.completeAttempt(workerId, token, false, System.nanoTime());
                    System.err.println("[rt-materials] upload failed: " + t);
                    System.err.flush();
                    continue;
                }
                if (outcome == UploadOutcome.STALE) {
                    UPLOAD.completeAttempt(workerId, token, false, System.nanoTime());
                }
            }
        } finally {
            UPLOAD.workerExited(workerId);
        }
    }

    /**
     * Build the block-average table for one generation and commit it under the same lock
     * that {@link #invalidate()} uses. A stale generation never calls the native setter.
     */
    private static UploadOutcome uploadForToken(long workerId, long token) {
        final long start = System.nanoTime();
        final int[] glassRows = new int[1];
        final int[] foliageRows = new int[1];
        final java.util.ArrayList<Integer> ids = new java.util.ArrayList<>();
        final java.util.ArrayList<Float> colours = new java.util.ArrayList<>();
        final java.util.ArrayList<Integer> flags = new java.util.ArrayList<>();
        final int[] pbrRows = new int[3];
        final int[] opticalRows = new int[OpticalClass.values().length];
        for (Block block : BuiltInRegistries.BLOCK) {
            try {
                Material m = material(block.defaultBlockState());
                if (m == null) {
                    continue;
                }
                Identifier key = BuiltInRegistries.BLOCK.getKey(block);
                final String blockKey = key == null ? "" : key.toString();
                // Bit 2 = glass-like (reflective surface); consumed by the RT glass path.
                // Bit 3 = foliage/cutout leaves, only with DX12_RT_COMPOSITE=1; the
                // G-buffer's material class 1 (AMD denoising.md 5.4) so Ray Regeneration
                // can reject leaf/background mixing. Both bits are additive: an old
                // native DLL ignores unknown bits.
                // Bits 4..7 = explicit optical class (P-022a); the path tracer consumes it
                // for primary dielectric transport. The legacy glass/foliage bits remain
                // unchanged for old consumers and the G-buffer.
                final OpticalClass opticalClass = opticalClass(block.defaultBlockState());
                opticalRows[opticalClass.code()]++;
                final boolean glassLike = opticalClass == OpticalClass.GLASS
                    || opticalClass == OpticalClass.STAINED_GLASS;
                final boolean foliageLike = RtOptions.RT_COMPOSITE
                    && blockKey.contains("leaves");
                if (glassLike) {
                    glassRows[0]++;
                }
                if (foliageLike) {
                    foliageRows[0]++;
                }
                ids.add(key == null ? block.hashCode() : blockKey.hashCode());
                colours.add(m.r());
                colours.add(m.g());
                colours.add(m.b());
                // Bits 8..27 carry coarse per-block PBR values decoded from the real _s
                // sidecar when present: roughness 8b, metalness 4b, emissive 8b. Low bits
                // keep their existing sidecar/glass/foliage meaning for old consumers.
                final int roughnessCode = LabPbrSidecar.roughnessCode(m.roughness());
                final int metalCode = LabPbrSidecar.metalnessCode(m.metalness());
                final int emissiveCode = LabPbrSidecar.emissiveCode(m.emissive());
                if (roughnessCode != 178) pbrRows[0]++;
                if (metalCode != 0) pbrRows[1]++;
                if (emissiveCode != 0) pbrRows[2]++;
                final int lowBits = packLowFlags(m.normalMap(), m.specularMap(),
                    glassLike, foliageLike, opticalClass);
                flags.add(LabPbrSidecar.packFlags(lowBits, m.roughness(), m.metalness(),
                    m.emissive()));
            } catch (Throwable ignored) {
                // one bad block must not abort the table
            }
        }
        final int n = ids.size();
        final int[] idArr = new int[n];
        final float[] rgbArr = new float[n * 3];
        final int[] flagArr = new int[n];
        for (int i = 0; i < n; ++i) {
            idArr[i] = ids.get(i);
            rgbArr[i * 3] = colours.get(i * 3);
            rgbArr[i * 3 + 1] = colours.get(i * 3 + 1);
            rgbArr[i * 3 + 2] = colours.get(i * 3 + 2);
            flagArr[i] = flags.get(i);
        }
        final long ms;
        synchronized (TEXTURES) {
            if (!UPLOAD.isCurrentAttempt(workerId, token)) {
                return UploadOutcome.STALE;
            }
            Dx12Native.dx12RtxMaterialsSet(n, idArr, rgbArr, flagArr);
            final PushLifecycle.AttemptResult result = UPLOAD.completeAttempt(
                workerId, token, true, System.nanoTime());
            if (result != PushLifecycle.AttemptResult.SUCCESS) {
                return UploadOutcome.STALE;
            }
            ms = (System.nanoTime() - start) / 1_000_000L;
        }
        int nativeCount = 0;
        try {
            nativeCount = Dx12Native.dx12RtxMaterialsCount();
        } catch (Throwable ignored) {
            nativeCount = -1;
        }
        String optInExtra = RtOptions.RT_COMPOSITE
            ? " glassRows=" + glassRows[0] + " foliageRows=" + foliageRows[0]
            : "";
        String opticalSummary = "optical[water=" + opticalRows[OpticalClass.WATER.code()]
            + " flowing=" + opticalRows[OpticalClass.FLOWING_WATER.code()]
            + " glass=" + opticalRows[OpticalClass.GLASS.code()]
            + " stained=" + opticalRows[OpticalClass.STAINED_GLASS.code()]
            + " ice=" + opticalRows[OpticalClass.ICE.code()]
            + " leavesCutout=" + opticalRows[OpticalClass.LEAVES_CUTOUT.code()]
            + " opaque=" + opticalRows[OpticalClass.OPAQUE.code()]
            + " unknown=" + opticalRows[OpticalClass.UNKNOWN.code()] + "]";
        System.err.println("[rt-materials] table: java=" + n + " native=" + nativeCount
            + " (" + ms + " ms) pbrSmooth=" + pbrRows[0] + " pbrMetal=" + pbrRows[1]
            + " pbrEmissive=" + pbrRows[2] + optInExtra + " " + opticalSummary
            + " | " + summary());
        System.err.flush();
        return UploadOutcome.SUCCESS;
    }

    /** True once the current resource generation's table has been uploaded. */
    public static boolean isPushed() {
        return UPLOAD.isPushed();
    }

    /**
     * One-line diagnostic (also logged once by the collector). {@code textures} is the number of
     * unique scanned entries: base block PNGs plus available legacy or relocated sidecars (a
     * relocated sidecar overrides its legacy twin), and {@code base_blocks} counts only base PNGs.
     */
    public static String summary() {
        synchronized (TEXTURES) {
            return String.format(Locale.ROOT,
                "textures=%d labpbr_n=%d labpbr_s=%d decoded_fail=%d base_blocks=%d%s",
                textureCount, normalCount, specularCount, FAILED_DECODES.get(),
                baseTextureCount, scanFailed ? " (scan failed)" : "");
        }
    }

    // ------------------------------------------------------------------
    // scanning
    // ------------------------------------------------------------------

    private static void ensureScanned() {
        Minecraft mc = Minecraft.getInstance();
        if (mc == null) {
            return;
        }
        ResourceManager rm = mc.getResourceManager();
        synchronized (TEXTURES) {
            if (!TEXTURES.isEmpty() && scannedWith == rm) {
                return;
            }
            TEXTURES.clear();
            CACHE.clear();
            scannedWith = rm;
            textureCount = 0;
            baseTextureCount = 0;
            normalCount = 0;
            specularCount = 0;
            FAILED_DECODES.set(0);
            scanFailed = false;
            summaryLogged = false;
        }
        // listResources merges every active pack; the winning (top) resource per
        // identifier is what the game would render, so this is pack-aware.
        Map<Identifier, Resource> found = rm.listResources("textures/block",
            id -> id.getPath().endsWith(".png"));
        // Relocated sidecars (textures/labpbr/block) are preferred over the legacy
        // co-located block tree, matching LabPbrAtlasLoader.sidecarResource. They
        // must be scanned separately because the block directory no longer contains
        // them; otherwise the block-average table silently loses PBR data.
        Map<Identifier, Resource> relocated = rm.listResources("textures/labpbr/block",
            id -> id.getPath().endsWith("_s.png") || id.getPath().endsWith("_n.png"));
        synchronized (TEXTURES) {
            mergeScannedTextures(TEXTURES, found, relocated);
            int bases = 0;
            int nrm = 0;
            int spec = 0;
            for (String name : TEXTURES.keySet()) {
                if (name.endsWith("_n")) {
                    ++nrm;
                } else if (name.endsWith("_s")) {
                    ++spec;
                } else {
                    ++bases;
                }
            }
            textureCount = TEXTURES.size();
            baseTextureCount = bases;
            normalCount = nrm;
            specularCount = spec;
            scanFailed = bases == 0;
        }
        int n = textureCount;
        if (n == 0) {
            System.err.println("[dx12-materials] block texture scan returned no textures "
                + "(resource manager not ready?)");
            System.err.flush();
        }
    }

    /**
     * Merge block-directory resources and relocated LabPBR sidecars into a scan map.
     * Package-private pure helper for unit tests. Only minecraft-namespace PNGs under
     * {@code textures/block/} or sidecars under {@code textures/labpbr/block/} are accepted;
     * a relocated sidecar overrides the same legacy-relative key.
     */
    static <T> void mergeScannedTextures(Map<String, T> target,
                                         Map<Identifier, T> blockResources,
                                         Map<Identifier, T> relocatedSidecars) {
        final String blockPrefix = "textures/block/";
        final String relocatedPrefix = "textures/labpbr/block/";
        for (Map.Entry<Identifier, T> e : blockResources.entrySet()) {
            Identifier id = e.getKey();
            if (!"minecraft".equals(id.getNamespace())) {
                continue;
            }
            String path = id.getPath();
            if (!path.startsWith(blockPrefix) || !path.endsWith(".png")) {
                continue;
            }
            String base = path.substring(blockPrefix.length());
            target.put(base.substring(0, base.length() - 4), e.getValue());
        }
        for (Map.Entry<Identifier, T> e : relocatedSidecars.entrySet()) {
            Identifier id = e.getKey();
            if (!"minecraft".equals(id.getNamespace())) {
                continue;
            }
            String path = id.getPath();
            if (!path.startsWith(relocatedPrefix)
                || !(path.endsWith("_s.png") || path.endsWith("_n.png"))) {
                continue;
            }
            String base = path.substring(relocatedPrefix.length());
            target.put(base.substring(0, base.length() - 4), e.getValue());
        }
    }

    private static Material load(Block block) {
        Identifier key = BuiltInRegistries.BLOCK.getKey(block);
        if (key == null) {
            return null;
        }
        String path = key.getPath();
        // Wall variants reuse the standing texture; a few vanilla blocks use a
        // different name than their id (lava still, campfire fire, ...).
        String base = path.startsWith("wall_") ? path.substring(5) : path;
        Resource tex = lookup(base);
        if (tex == null) {
            return null;
        }
        float[] rgb = averageLinear(tex);
        if (rgb == null) {
            return null;
        }
        // Keep the hue, preserve the previous light energy: the collector's
        // intensity term already encodes emission, so normalise the colour.
        float max = Math.max(rgb[0], Math.max(rgb[1], rgb[2]));
        if (!(max > 1e-4f)) {
            return null;
        }
        rgb[0] /= max;
        rgb[1] /= max;
        rgb[2] /= max;
        boolean hasN;
        boolean hasS;
        Resource specResource;
        synchronized (TEXTURES) {
            hasN = TEXTURES.containsKey(base + "_n");
            hasS = TEXTURES.containsKey(base + "_s");
            specResource = hasS ? TEXTURES.get(base + "_s") : null;
        }
        float roughness = LabPbrSidecar.DEFAULT_ROUGHNESS;
        float metalness = 0.0f;
        float emissive = 0.0f;
        if (specResource != null) {
            // Real LabPBR 1.3 _s sidecar: R = perceptual smoothness ((1-R/255)^2 roughness),
            // G >= 230 = metal, A 1..254 = linear emissive (255 ignored). B is porosity/SSS,
            // never emission; alpha is not an opacity weight. Average the first frame.
            float[] pbr = averageSpecular(specResource);
            if (pbr != null) {
                roughness = pbr[0];
                metalness = pbr[1];
                emissive = pbr[2];
            }
        }
        return new Material(rgb[0], rgb[1], rgb[2], hasN, hasS,
            "minecraft:textures/block/" + base + ".png", roughness, metalness, emissive);
    }

    /**
     * Average a LabPBR _s sidecar's first frame into (roughness, metalness, emissive).
     * Returns null on decode failure. This is a per-block average, not a texture fetch;
     * no atlas/UV is carried into the ray scene yet.
     */
    private static float[] averageSpecular(Resource res) {
        try (InputStream in = res.open()) {
            BufferedImage img = ImageIO.read(in);
            if (img == null) {
                FAILED_DECODES.incrementAndGet();
                return null;
            }
            final int w = img.getWidth();
            final int h = img.getHeight();
            if (w <= 0 || h <= 0) {
                return null;
            }
            final int frameH = (h > w * 3 / 2 && h % w == 0) ? w : h;
            final int[] pixels = img.getRGB(0, 0, w, frameH, null, 0, w);
            return LabPbrSidecar.average(pixels, w, frameH);
        } catch (Throwable t) {
            FAILED_DECODES.incrementAndGet();
            return null;
        }
    }

    /** Exact texture name first, then the shortest prefix match (torch_on ...). */
    private static Resource lookup(String base) {
        synchronized (TEXTURES) {
            Resource exact = TEXTURES.get(base);
            if (exact != null) {
                return exact;
            }
        }
        String best = null;
        synchronized (TEXTURES) {
            for (String name : TEXTURES.keySet()) {
                if (name.endsWith("_n") || name.endsWith("_s")) {
                    continue;
                }
                if (name.startsWith(base)
                    && (best == null || name.length() < best.length())) {
                    best = name;
                }
            }
            return best == null ? null : TEXTURES.get(best);
        }
    }

    /** Average colour of the first frame, sRGB -> linear. null on decode failure. */
    private static float[] averageLinear(Resource res) {
        try (InputStream in = res.open()) {
            BufferedImage img = ImageIO.read(in);
            if (img == null) {
                FAILED_DECODES.incrementAndGet();
                return null;
            }
            final int w = img.getWidth();
            final int h = img.getHeight();
            if (w <= 0 || h <= 0) {
                return null;
            }
            // Animated textures are vertical strips: only the first frame.
            final int frameH = (h > w * 3 / 2 && h % w == 0) ? w : h;
            // Brightness-weighted average: a block's light colour is the colour of
            // its EMISSIVE pixels, not the average of the whole sprite (a torch is
            // a dark stick plus a small flame; a plain average turns the flame's
            // orange into pale brown). Weighting by luminance^2 keeps the flame,
            // and therefore the hue the player sees, dominant.
            double r = 0, g = 0, b = 0, wsum = 0;
            final int step = Math.max(1, Math.max(w, frameH) / 64);
            for (int y = 0; y < frameH; y += step) {
                for (int x = 0; x < w; x += step) {
                    int argb = img.getRGB(x, y);
                    int a = (argb >>> 24) & 0xFF;
                    if (a < 8) {
                        continue;   // fully transparent pixels carry no colour
                    }
                    float rr = srgbToLinear((argb >>> 16) & 0xFF);
                    float gg = srgbToLinear((argb >>> 8) & 0xFF);
                    float bb = srgbToLinear(argb & 0xFF);
                    double lum = 0.2126 * rr + 0.7152 * gg + 0.0722 * bb;
                    double weight = lum * lum;
                    r += rr * weight;
                    g += gg * weight;
                    b += bb * weight;
                    wsum += weight;
                }
            }
            if (!(wsum > 1e-9)) {
                return null;
            }
            return new float[]{(float) (r / wsum), (float) (g / wsum), (float) (b / wsum)};
        } catch (Throwable t) {
            FAILED_DECODES.incrementAndGet();
            return null;
        }
    }

    private static float srgbToLinear(int channel) {
        return (float) Math.pow(channel / 255.0, 2.2);
    }

    // ------------------------------------------------------------------
    // diagnostics
    // ------------------------------------------------------------------

    /** Log the one-time summary (called by the collector's first scan). */
    public static void logSummaryOnce() {
        synchronized (TEXTURES) {
            if (summaryLogged) {
                return;
            }
            summaryLogged = true;
        }
        StringBuilder samples = new StringBuilder();
        Block[] interesting = {
            Blocks.TORCH, Blocks.SOUL_TORCH, Blocks.LANTERN, Blocks.SEA_LANTERN,
            Blocks.GLOWSTONE, Blocks.LAVA, Blocks.CAMPFIRE,
        };
        for (Block b : interesting) {
            Material m = material(b.defaultBlockState());
            if (m == null) {
                continue;
            }
            samples.append(' ').append(BuiltInRegistries.BLOCK.getKey(b).getPath())
                .append("=(").append(fmt(m.r())).append(',').append(fmt(m.g()))
                .append(',').append(fmt(m.b())).append(')')
                .append(m.normalMap() ? "N" : "").append(m.specularMap() ? "S" : "");
        }
        System.err.println("[dx12-materials] block textures: " + summary()
            + " | linear rgb" + samples);
        System.err.flush();
    }

    private static String fmt(float v) {
        return String.format(Locale.ROOT, "%.2f", v);
    }

    /**
     * True when any feature that consumes the material table/grids is enabled: rtx_lights,
     * rt_lighting, or the opt-in path tracer (which needs glass/water classification and
     * material lookup even when both legacy light keys are off).
     */
    public static boolean materialsWanted(int rtxLights, int rtLighting, int rtPathTrace) {
        return rtxLights == 1 || rtLighting == 1 || rtPathTrace == 1;
    }

    /** True when the owner enabled a feature that consumes the library. */
    public static boolean enabled() {
        Dx12Config config = Dx12Config.getInstance();
        return materialsWanted(config.getRtxLights(), config.getRtLighting(),
            config.getRtPathTrace());
    }
}
