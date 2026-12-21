package com.xgdt.dx12.dx12;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.IdentityHashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.particle.Particle;
import net.minecraft.client.particle.ParticleGroup;
import net.minecraft.core.BlockPos;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.phys.AABB;

/**
 * Scoped dynamic-proxy capture for the opt-in path tracer ({@code rt_path_trace=1} only).
 *
 * <p>This is a bounded AABB proxy capture, not a mesh capture. It packs at most
 * {@link #MAX_BOXES} (64) axis-aligned proxy boxes per upload:
 * <ul>
 *   <li>nearby visible world entities and dropped item entities (nearest first, up to
 *       {@link #MAX_ENTITIES} = 24), kind 0/1;</li>
 *   <li>client-side block entities from loaded chunks inside the same radius as entities
 *       (nearest first, up to {@link #MAX_BLOCK_ENTITIES} = 32), kind 3;</li>
 *   <li>first-person held items: one camera-basis AABB approximation for a non-empty main-hand
 *       stack and one for a non-empty off-hand stack (up to {@link #MAX_HELD_ITEMS} = 2),
 *       kind 4;</li>
 *   <li>live client particles filling whatever slots remain, kind 2.</li>
 * </ul>
 * The sub-caps sum to 58, so entities, block entities and held items always fit and at least six
 * slots remain for particles when every earlier bucket is full. Block-entity and entity
 * candidates are sorted nearest-first with deterministic tie-breaks; particles keep their
 * group/queue iteration order. Since P-021b the native side turns every valid box into one TLAS
 * instance of a shared unit-cube BLAS (6 faces / 12 triangles) in the same main TLAS the path
 * tracer traces, with a scale+translate transform onto the AABB and flat proxy hit-attribute
 * records (kind, colour, emission, thickness). Primary, shadow, GI, water reflection and
 * transmission rays therefore all see the boxes. They remain <em>proxy cubes</em>: no skinned
 * entity/player models, no block-entity, held-item or dropped-item meshes, no textured quads or
 * UVs, and no per-entity texture/atlas sampling; the hybrid renderer still supplies the real
 * textured appearance. Nothing here runs while the path-trace key is off.
 *
 * <p><b>Block-entity boxes (MC 26.4).</b> {@code BlockEntity} has no render-bounding-box method
 * in this Minecraft version (javap-verified: no {@code getRenderBoundingBox} in the client jar,
 * and none on {@code BlockEntityRenderer}). Each block entity therefore uses its 1x1x1 block-cell
 * AABB inflated by {@link #BLOCK_ENTITY_INFLATE} (2 mm) as the render-bounds substitute. Double
 * chests/beds that own a block entity in both block cells get both cells; tall renderers
 * (banners/signs) remain inside one cell. The flat tint is an approximation from the block
 * state's map colour (sRGB channel / 255 * 0.8); emission is the block state's light emission
 * / 15 (so the shader's existing x4 proxy scale reaches at most the LabPBR 4x emissive ceiling).
 *
 * <p><b>Held-item boxes.</b> In first person only, a non-empty main-hand or off-hand stack gets
 * a fixed-size AABB placed from the path-tracer camera basis: 0.72 blocks forward, 0.32 right
 * (main) / left (off), 0.28 down, half extents 0.14 x 0.18 x 0.14. It is an axis-aligned
 * approximation of the first-person hand position, not an item mesh and not a per-item model;
 * third-person/spectator cameras capture no held-item proxy.
 *
 * <p><b>16-float record layout</b> (matches the native {@code dx12RtPathTraceSetEntityBoxes}
 * contract: 16 floats per box; native prepends the count header float4 and copies all 16 floats
 * verbatim into the {@code EntityBoxes} t6 diagnostic buffer, and parses words 0-2 into TLAS
 * proxy instances):
 * <pre>
 *   word0: minX, minY, minZ, kind          (0 entity, 1 item, 2 particle, 3 block entity,
 *                                           4 held item)
 *   word1: maxX, maxY, maxZ, 0 (reserved, stays zero)
 *   word2: r, g, b, emission
 *   word3: prevCenterX, prevCenterY, prevCenterZ, hasPrev (1 or 0)
 * </pre>
 * Words 0-2 build the TLAS proxy instance (AABB, kind, flat colour, emission); words 3 is still
 * reserved: it records the previous uploaded sample's AABB centre for this same Java object,
 * giving native motion code a previous-position record without an ABI change. The current HLSL
 * ignores word 3 entirely, so this is a data-only foundation until native motion consumption
 * lands. Emission is added only at continuation (GI) vertices, matching terrain emission; the
 * primary four RR signals stay albedo-free and carry no primary emission.
 */
final class PathTraceEntityCapture {
    static final int MAX_BOXES = 64;
    static final int MAX_ENTITIES = 24;
    static final int MAX_BLOCK_ENTITIES = 32;
    static final int MAX_HELD_ITEMS = 2;
    static final int FLOATS_PER_BOX = 16;
    static final int KIND_ENTITY = 0;
    static final int KIND_ITEM = 1;
    static final int KIND_PARTICLE = 2;
    static final int KIND_BLOCK_ENTITY = 3;
    static final int KIND_HELD_ITEM = 4;
    /** Slots guaranteed to remain for particles when every other bucket is full. */
    private static final int PARTICLE_RESERVED_MIN = MAX_BOXES - MAX_ENTITIES
        - MAX_BLOCK_ENTITIES - MAX_HELD_ITEMS;
    private static final double ENTITY_RADIUS_XZ = 48.0;
    private static final double ENTITY_RADIUS_Y = 32.0;
    private static final double CHUNK_SIZE = 16.0;
    /** Inflate the block-entity cell AABB slightly so it fully covers the block render volume. */
    static final double BLOCK_ENTITY_INFLATE = 0.002;
    private static final float BLOCK_ENTITY_FALLBACK_R = 0.72f;
    private static final float BLOCK_ENTITY_FALLBACK_G = 0.68f;
    private static final float BLOCK_ENTITY_FALLBACK_B = 0.62f;
    private static final float HELD_ITEM_R = 0.80f;
    private static final float HELD_ITEM_G = 0.76f;
    private static final float HELD_ITEM_B = 0.68f;
    /** First-person hand placement relative to the camera basis, in blocks. */
    private static final double HELD_ITEM_FORWARD = 0.72;
    private static final double HELD_ITEM_SIDE = 0.32;
    private static final double HELD_ITEM_DOWN = 0.28;
    private static final double HELD_ITEM_HALF_WIDTH = 0.14;
    private static final double HELD_ITEM_HALF_HEIGHT = 0.18;
    private static final double HELD_ITEM_HALF_DEPTH = 0.14;

    private static final float[] SCRATCH = new float[MAX_BOXES * FLOATS_PER_BOX];
    private static final float[] PREVIOUS_CENTER = new float[3];
    private static final float[] TINT = new float[3];
    private static final Object HELD_MAIN_KEY = new Object();
    private static final Object HELD_OFFHAND_KEY = new Object();
    private static final MotionHistory MOTION = new MotionHistory();
    private static final boolean PROXIES_OFF = "0".equals(System.getenv("DX12_PT_PROXIES"));
    private static final boolean BLOCK_ENTITY_PROXIES =
        "1".equals(System.getenv("DX12_PT_BLOCK_ENTITY_PROXIES"));
    private static boolean offLogged;
    private static int lastCount;
    private static long tick;
    private static boolean particlesDisabled;
    private static boolean particlesReflectFailedLogged;
    private static int particleIterationFailures;
    private static boolean blockEntityFailureLogged;
    private static boolean logOnce;
    private static Field particleMapField;
    private static Field groupQueueField;

    private PathTraceEntityCapture() {
    }

    /**
     * Called on the client render thread from Dx12RtShadowDriver only while path trace is on.
     * The camera basis is the exact basis the path-trace dispatch uses this frame (normalised
     * right/up/forward), so held-item proxies track the first-person camera view.
     */
    static void update(float cameraX, float cameraY, float cameraZ,
            float rightX, float rightY, float rightZ,
            float upX, float upY, float upZ,
            float forwardX, float forwardY, float forwardZ) {
        if (PROXIES_OFF) {
            if (!offLogged) {
                offLogged = true;
                System.err.println("[rt-path-trace] entity proxies disabled by "
                    + "DX12_PT_PROXIES=0 (proxy-off control)");
                System.err.flush();
            }
            MOTION.clear();
            if (lastCount != 0) {
                upload(0);
            }
            return;
        }
        // Proxy transforms are refreshed every second rendered frame; static/camera-relative path
        // signals remain denoised. Keep the native upload bounded (64 boxes max).
        if ((tick++ & 1L) != 0) {
            return;
        }
        if (!Dx12Native.isLoaded()) {
            return;
        }
        int count = 0;
        int entities = 0;
        int blockEntities = 0;
        int heldItems = 0;
        int particles = 0;
        boolean motionFrameOpen = false;
        try {
            Minecraft mc = Minecraft.getInstance();
            if (mc == null || mc.level == null) {
                MOTION.clear();
                upload(0);
                return;
            }
            ClientLevel level = mc.level;
            Entity cameraEntity = mc.getCameraEntity();
            AABB area = new AABB(
                cameraX - ENTITY_RADIUS_XZ, cameraY - ENTITY_RADIUS_Y, cameraZ - ENTITY_RADIUS_XZ,
                cameraX + ENTITY_RADIUS_XZ, cameraY + ENTITY_RADIUS_Y, cameraZ + ENTITY_RADIUS_XZ);
            List<Entity> found = new ArrayList<>(level.getEntities((Entity) null, area,
                e -> e != null && e != cameraEntity && !e.isInvisible() && !e.isSpectator()));
            // Nearest-first with an entity-id tie-break: when more than MAX_ENTITIES are nearby,
            // the boxes closest to the camera survive deterministically.
            found.sort((a, b) -> {
                int cmp = Double.compare(
                    distanceSquared(a.getX(), a.getY(), a.getZ(), cameraX, cameraY, cameraZ),
                    distanceSquared(b.getX(), b.getY(), b.getZ(), cameraX, cameraY, cameraZ));
                return cmp != 0 ? cmp : Integer.compare(a.getId(), b.getId());
            });
            MOTION.beginFrame();
            motionFrameOpen = true;
            for (Entity entity : found) {
                if (entities >= MAX_ENTITIES || count >= MAX_BOXES - MAX_HELD_ITEMS) {
                    break;
                }
                AABB box = entity.getBoundingBox();
                if (box == null) {
                    continue;
                }
                // Skip boxes that contain the camera (avoids a proxy blocking the first-person view).
                if (box.contains(cameraX, cameraY, cameraZ)) {
                    continue;
                }
                float r = 0.72f, g = 0.68f, b = 0.62f, emission = 0.0f;
                int kind = KIND_ENTITY;
                if (entity instanceof ItemEntity) {
                    kind = KIND_ITEM;
                    r = 0.80f; g = 0.72f; b = 0.46f;
                }
                if (addBox(count, box.minX, box.minY, box.minZ, box.maxX, box.maxY, box.maxZ,
                    kind, r, g, b, emission, entity)) {
                    count++;
                    entities++;
                }
            }
            // Block entities come after entities but reserve MAX_HELD_ITEMS slots so the held-item
            // proxies always fit; particles only get the remaining slots.
            if (count < MAX_BOXES - MAX_HELD_ITEMS) {
                int added = captureBlockEntities(level, cameraX, cameraY, cameraZ, count);
                count += added;
                blockEntities += added;
            }
            if (count < MAX_BOXES) {
                int added = captureHeldItems(mc, cameraX, cameraY, cameraZ,
                    rightX, rightY, rightZ, upX, upY, upZ, forwardX, forwardY, forwardZ, count);
                count += added;
                heldItems += added;
            }
            if (!particlesDisabled && count < MAX_BOXES) {
                int added = captureParticles(mc, count);
                count += added;
                particles += added;
            }
            MOTION.endFrame();
            motionFrameOpen = false;
        } catch (Throwable t) {
            if (motionFrameOpen) {
                // Commit the previous-centre records for boxes that were already packed.
                MOTION.endFrame();
            }
            if (!logOnce) {
                logOnce = true;
                System.err.println("[rt-path-trace] entity proxy capture failed; continuing "
                    + "hybrid-only carriers: " + t);
                System.err.flush();
            }
        }
        upload(count);
        if ((tick % 300L) == 1L) {
            System.err.println("[rt-path-trace] entity proxies: entities=" + entities
                + " blockEntities=" + blockEntities + " heldItems=" + heldItems
                + " particles=" + particles + " boxes=" + count + " cap=" + MAX_BOXES
                + " (TLAS proxy cubes: each box is one instance of a shared 6-face/12-triangle "
                + "unit-cube BLAS in the main path-trace TLAS with a scale+translate AABB "
                + "transform and flat proxy hit attributes; traced for primary/shadow/GI/"
                + "reflection/transmission rays, not analytic-primary-only; capture budgets: "
                + "entities<=" + MAX_ENTITIES + " blockEntities<=" + MAX_BLOCK_ENTITIES
                + " heldItems<=" + MAX_HELD_ITEMS + " particles=remaining slots (at least "
                + PARTICLE_RESERVED_MIN + "), entity/block-entity candidates nearest-first; "
                + "still AABB "
                + "proxy cubes only: no skinned entity/player models, no block-entity/item/"
                + "held-item meshes, no textured quads or UV/atlas sampling; block-entity boxes="
                + "block-cell AABB+" + BLOCK_ENTITY_INFLATE + " (MC 26.4 has no "
                + "BlockEntity.getRenderBoundingBox), map-colour tint, block-light/15 emission; "
                + "held-item boxes=first-person camera-basis AABB approximation for non-empty "
                + "main/offhand stacks; proxy emission is indirect-bounce only; word3=previous "
                + "AABB centre+valid flag, currently unread by the shader; particleEnumeration="
                + (particlesDisabled ? "disabled" : "ok") + ")");
            System.err.flush();
        }
    }

    /**
     * Collect block entities from loaded client chunks that overlap the entity proxy radius.
     * MC 26.4 has no {@code BlockEntity.getRenderBoundingBox}; the proxy box is the block cell
     * (inflated by {@link #BLOCK_ENTITY_INFLATE}). Candidates are nearest-first with a BlockPos
     * tie-break so the bounded selection is deterministic.
     */
    private static int captureBlockEntities(ClientLevel level, float cameraX, float cameraY,
            float cameraZ, int startCount) {
        if (!blockEntityProxiesEnabled()) {
            return 0;
        }
        int added = 0;
        try {
            int minChunkX = (int) Math.floor((cameraX - ENTITY_RADIUS_XZ) / CHUNK_SIZE);
            int maxChunkX = (int) Math.floor((cameraX + ENTITY_RADIUS_XZ) / CHUNK_SIZE);
            int minChunkZ = (int) Math.floor((cameraZ - ENTITY_RADIUS_XZ) / CHUNK_SIZE);
            int maxChunkZ = (int) Math.floor((cameraZ + ENTITY_RADIUS_XZ) / CHUNK_SIZE);
            List<BlockEntity> candidates = new ArrayList<>();
            for (int chunkX = minChunkX; chunkX <= maxChunkX; chunkX++) {
                for (int chunkZ = minChunkZ; chunkZ <= maxChunkZ; chunkZ++) {
                    if (!level.hasChunk(chunkX, chunkZ)) {
                        continue;
                    }
                    ChunkAccess chunk = level.getChunk(chunkX, chunkZ, ChunkStatus.FULL, false);
                    if (!(chunk instanceof LevelChunk levelChunk)) {
                        continue;
                    }
                    Map<BlockPos, BlockEntity> blockEntities = levelChunk.getBlockEntities();
                    if (blockEntities == null) {
                        continue;
                    }
                    for (BlockEntity blockEntity : blockEntities.values()) {
                        if (blockEntity == null || blockEntity.isRemoved()) {
                            continue;
                        }
                        if (blockEntity.getLevel() != level) {
                            continue;
                        }
                        candidates.add(blockEntity);
                    }
                }
            }
            candidates.sort((a, b) -> {
                BlockPos pa = a.getBlockPos();
                BlockPos pb = b.getBlockPos();
                if (pa == null || pb == null) {
                    return pa == null ? (pb == null ? 0 : 1) : -1;
                }
                int cmp = Double.compare(
                    distanceSquared(pa.getX() + 0.5, pa.getY() + 0.5, pa.getZ() + 0.5,
                        cameraX, cameraY, cameraZ),
                    distanceSquared(pb.getX() + 0.5, pb.getY() + 0.5, pb.getZ() + 0.5,
                        cameraX, cameraY, cameraZ));
                return cmp != 0 ? cmp : Long.compare(pa.asLong(), pb.asLong());
            });
            for (BlockEntity blockEntity : candidates) {
                if (added >= MAX_BLOCK_ENTITIES
                    || startCount + added >= MAX_BOXES - MAX_HELD_ITEMS) {
                    break;
                }
                BlockPos pos = blockEntity.getBlockPos();
                if (pos == null) {
                    continue;
                }
                AABB box = blockEntityBounds(pos.getX(), pos.getY(), pos.getZ());
                if (!boxWithinArea(box, cameraX, cameraY, cameraZ, ENTITY_RADIUS_XZ,
                    ENTITY_RADIUS_Y)) {
                    continue;
                }
                // Same first-person protection as entity boxes: never let a block entity that
                // contains the camera block the view.
                if (box.contains(cameraX, cameraY, cameraZ)) {
                    continue;
                }
                int mapRgb = 0;
                int lightEmission = 0;
                try {
                    BlockState state = blockEntity.getBlockState();
                    if (state != null) {
                        mapRgb = state.getMapColor(level, pos).col;
                        lightEmission = state.getLightEmission();
                    }
                } catch (Throwable ignored) {
                    // Keep the neutral fallback tint and zero emission for this block entity.
                }
                blockEntityTint(mapRgb, TINT);
                float emission = blockEntityEmission(lightEmission);
                if (addBox(startCount + added, box.minX, box.minY, box.minZ,
                    box.maxX, box.maxY, box.maxZ, KIND_BLOCK_ENTITY,
                    TINT[0], TINT[1], TINT[2], emission, blockEntity)) {
                    added++;
                }
            }
        } catch (Throwable t) {
            if (!blockEntityFailureLogged) {
                blockEntityFailureLogged = true;
                System.err.println("[rt-path-trace] block-entity proxy enumeration failed; "
                    + "entities/held items/particles still captured: " + t);
                System.err.flush();
            }
        }
        return added;
    }

    /**
     * Block-entity proxy boxes are opt-in after the banner self-shadow defect: their 1x1x1
     * AABBs coincide with rendered block-entity cells and blacken standing/wall banners in RT
     * shadows. Entity/particle/held-item proxies remain on; set DX12_PT_BLOCK_ENTITY_PROXIES=1
     * to restore the block-entity boxes for diagnostics or an eventual native self-hit fix.
     */
    static boolean blockEntityProxiesEnabled() {
        return BLOCK_ENTITY_PROXIES;
    }

    /**
     * First-person held-item proxies: one AABB for a non-empty main-hand stack and one for a
     * non-empty off-hand stack. No proxy is captured in third person, spectator mode or when
     * both hands are empty.
     */
    private static int captureHeldItems(Minecraft mc, float cameraX, float cameraY,
            float cameraZ, float rightX, float rightY, float rightZ,
            float upX, float upY, float upZ,
            float forwardX, float forwardY, float forwardZ, int startCount) {
        if (mc.player == null || mc.options == null || mc.options.getCameraType() == null) {
            return 0;
        }
        if (!mc.options.getCameraType().isFirstPerson() || mc.player.isSpectator()) {
            return 0;
        }
        int added = 0;
        ItemStack main = mc.player.getMainHandItem();
        if (main != null && !main.isEmpty()) {
            added += addHeldItem(false, cameraX, cameraY, cameraZ,
                rightX, rightY, rightZ, upX, upY, upZ, forwardX, forwardY, forwardZ,
                startCount + added);
        }
        if (added < MAX_HELD_ITEMS && startCount + added < MAX_BOXES) {
            ItemStack offhand = mc.player.getOffhandItem();
            if (offhand != null && !offhand.isEmpty()) {
                added += addHeldItem(true, cameraX, cameraY, cameraZ,
                    rightX, rightY, rightZ, upX, upY, upZ, forwardX, forwardY, forwardZ,
                    startCount + added);
            }
        }
        return added;
    }

    private static int addHeldItem(boolean offhand, float cameraX, float cameraY, float cameraZ,
            float rightX, float rightY, float rightZ, float upX, float upY, float upZ,
            float forwardX, float forwardY, float forwardZ, int index) {
        if (index < 0 || index >= MAX_BOXES) {
            return 0;
        }
        AABB box = heldItemBounds(cameraX, cameraY, cameraZ, rightX, rightY, rightZ,
            upX, upY, upZ, forwardX, forwardY, forwardZ, offhand);
        if (box == null || box.contains(cameraX, cameraY, cameraZ)) {
            return 0;
        }
        Object key = offhand ? HELD_OFFHAND_KEY : HELD_MAIN_KEY;
        return addBox(index, box.minX, box.minY, box.minZ, box.maxX, box.maxY, box.maxZ,
            KIND_HELD_ITEM, HELD_ITEM_R, HELD_ITEM_G, HELD_ITEM_B, 0.0f, key) ? 1 : 0;
    }

    /**
     * Bounded particle enumeration. 26.4 concrete groups inherit the {@code particles} queue from
     * {@link ParticleGroup}; {@code getDeclaredField} on the concrete class never finds it, so the
     * field is resolved on the declaring superclass (walking the hierarchy defensively) and the
     * queue is iterated directly without copying it.
     */
    private static int captureParticles(Minecraft mc, int startCount) {
        int added = 0;
        try {
            if (particleMapField == null) {
                Field field = findDeclaredField(mc.particleEngine.getClass(), "particles");
                field.setAccessible(true);
                particleMapField = field;
            }
            Object mapObject = particleMapField.get(mc.particleEngine);
            if (!(mapObject instanceof Map<?, ?> map)) {
                return 0;
            }
            for (Object value : map.values()) {
                if (startCount + added >= MAX_BOXES) {
                    break;
                }
                if (!(value instanceof ParticleGroup group)) {
                    continue;
                }
                if (groupQueueField == null) {
                    Field field = findDeclaredField(ParticleGroup.class, "particles");
                    field.setAccessible(true);
                    groupQueueField = field;
                }
                Object queueObject;
                try {
                    queueObject = groupQueueField.get(group);
                } catch (Throwable ignored) {
                    continue;
                }
                if (!(queueObject instanceof Queue<?> queue)) {
                    continue;
                }
                try {
                    for (Object element : queue) {
                        if (startCount + added >= MAX_BOXES) {
                            break;
                        }
                        if (!(element instanceof Particle particle)) {
                            continue;
                        }
                        AABB box;
                        try {
                            box = particle.getBoundingBox();
                        } catch (Throwable ignored) {
                            continue;
                        }
                        if (box == null || box.getSize() < 1.0e-4) {
                            continue;
                        }
                        if (addBox(startCount + added, box.minX, box.minY, box.minZ,
                            box.maxX, box.maxY, box.maxZ, KIND_PARTICLE,
                            0.92f, 0.90f, 0.84f, 0.10f, particle)) {
                            added++;
                        }
                    }
                } catch (Throwable iterationFailure) {
                    // One concurrently-mutated/unusual group queue must not disable all particles.
                    if (particleIterationFailures++ == 0) {
                        System.err.println("[rt-path-trace] particle group queue iteration failed "
                            + "for " + group.getClass().getName() + "; other groups still captured: "
                            + iterationFailure);
                        System.err.flush();
                    }
                }
            }
        } catch (Throwable t) {
            particlesDisabled = true;
            if (!particlesReflectFailedLogged) {
                particlesReflectFailedLogged = true;
                System.err.println("[rt-path-trace] particle proxy enumeration unavailable "
                    + "(reflection setup failed); other proxies still uploaded: " + t);
                System.err.flush();
            }
        }
        return added;
    }

    /** Find a declared field on {@code type} or any superclass (getDeclaredField is not inherited). */
    static Field findDeclaredField(Class<?> type, String name) throws NoSuchFieldException {
        for (Class<?> current = type; current != null; current = current.getSuperclass()) {
            try {
                return current.getDeclaredField(name);
            } catch (NoSuchFieldException ignored) {
                // Keep walking up to the declaring superclass.
            }
        }
        throw new NoSuchFieldException(name + " not found in hierarchy of "
            + (type == null ? "null" : type.getName()));
    }

    /** Squared world-space distance between two points. */
    static double distanceSquared(double x, double y, double z,
            double otherX, double otherY, double otherZ) {
        double dx = x - otherX;
        double dy = y - otherY;
        double dz = z - otherZ;
        return dx * dx + dy * dy + dz * dz;
    }

    /**
     * Block-entity proxy AABB: the 1x1x1 block cell inflated by {@link #BLOCK_ENTITY_INFLATE}.
     * Minecraft 26.4 exposes no {@code BlockEntity.getRenderBoundingBox()} (javap-verified), so
     * this cell is the deterministic render-bounds substitute.
     */
    static AABB blockEntityBounds(int x, int y, int z) {
        return new AABB(
            x - BLOCK_ENTITY_INFLATE, y - BLOCK_ENTITY_INFLATE, z - BLOCK_ENTITY_INFLATE,
            x + 1.0 + BLOCK_ENTITY_INFLATE, y + 1.0 + BLOCK_ENTITY_INFLATE,
            z + 1.0 + BLOCK_ENTITY_INFLATE);
    }

    /**
     * Block-entity proxy tint from a packed sRGB map colour ({@code 0xRRGGBB}), scaled to a
     * linear-ish flat albedo approximation. A zero/NONE/NULL colour falls back to the neutral
     * entity-proxy tint.
     */
    static void blockEntityTint(int rgb, float[] out) {
        if (out == null || out.length < 3) {
            return;
        }
        int color = rgb & 0xFFFFFF;
        if (color == 0) {
            out[0] = BLOCK_ENTITY_FALLBACK_R;
            out[1] = BLOCK_ENTITY_FALLBACK_G;
            out[2] = BLOCK_ENTITY_FALLBACK_B;
            return;
        }
        out[0] = 0.8f * (((color >> 16) & 0xFF) / 255.0f);
        out[1] = 0.8f * (((color >> 8) & 0xFF) / 255.0f);
        out[2] = 0.8f * ((color & 0xFF) / 255.0f);
    }

    /**
     * Block-entity proxy emission from the block state's light emission (0..15). The shader
     * multiplies proxy emission by 4, so a full-bright emitter reaches the same 4x ceiling as
     * the LabPBR emissive decode.
     */
    static float blockEntityEmission(int lightEmission) {
        if (lightEmission <= 0) {
            return 0.0f;
        }
        return Math.min(lightEmission, 15) / 15.0f;
    }

    /** Same radius filter as the entity query: an inclusive camera-centred XZ/Y box test. */
    static boolean boxWithinArea(AABB box, double cameraX, double cameraY, double cameraZ,
            double radiusXZ, double radiusY) {
        if (box == null) {
            return false;
        }
        return box.maxX >= cameraX - radiusXZ && box.minX <= cameraX + radiusXZ
            && box.maxY >= cameraY - radiusY && box.minY <= cameraY + radiusY
            && box.maxZ >= cameraZ - radiusXZ && box.minZ <= cameraZ + radiusXZ;
    }

    /**
     * First-person held-item proxy AABB from the camera basis. The basis vectors are normalised
     * defensively; a non-finite or degenerate basis returns {@code null} (skip the proxy).
     * Main hand sits on the camera's right, off-hand on its left, both slightly below and in
     * front of the camera so the box never contains the camera.
     */
    static AABB heldItemBounds(double cameraX, double cameraY, double cameraZ,
            double rightX, double rightY, double rightZ,
            double upX, double upY, double upZ,
            double forwardX, double forwardY, double forwardZ, boolean offhand) {
        if (!(Double.isFinite(cameraX) && Double.isFinite(cameraY) && Double.isFinite(cameraZ)
            && Double.isFinite(rightX) && Double.isFinite(rightY) && Double.isFinite(rightZ)
            && Double.isFinite(upX) && Double.isFinite(upY) && Double.isFinite(upZ)
            && Double.isFinite(forwardX) && Double.isFinite(forwardY)
            && Double.isFinite(forwardZ))) {
            return null;
        }
        double rightLength = Math.sqrt(rightX * rightX + rightY * rightY + rightZ * rightZ);
        double upLength = Math.sqrt(upX * upX + upY * upY + upZ * upZ);
        double forwardLength = Math.sqrt(forwardX * forwardX + forwardY * forwardY
            + forwardZ * forwardZ);
        if (rightLength < 1.0e-6 || upLength < 1.0e-6 || forwardLength < 1.0e-6) {
            return null;
        }
        rightX /= rightLength;
        rightY /= rightLength;
        rightZ /= rightLength;
        upX /= upLength;
        upY /= upLength;
        upZ /= upLength;
        forwardX /= forwardLength;
        forwardY /= forwardLength;
        forwardZ /= forwardLength;
        double side = offhand ? -HELD_ITEM_SIDE : HELD_ITEM_SIDE;
        double centerX = cameraX + forwardX * HELD_ITEM_FORWARD + rightX * side
            - upX * HELD_ITEM_DOWN;
        double centerY = cameraY + forwardY * HELD_ITEM_FORWARD + rightY * side
            - upY * HELD_ITEM_DOWN;
        double centerZ = cameraZ + forwardZ * HELD_ITEM_FORWARD + rightZ * side
            - upZ * HELD_ITEM_DOWN;
        return new AABB(
            centerX - HELD_ITEM_HALF_WIDTH, centerY - HELD_ITEM_HALF_HEIGHT,
            centerZ - HELD_ITEM_HALF_DEPTH,
            centerX + HELD_ITEM_HALF_WIDTH, centerY + HELD_ITEM_HALF_HEIGHT,
            centerZ + HELD_ITEM_HALF_DEPTH);
    }

    private static boolean addBox(int index, double minX, double minY, double minZ,
            double maxX, double maxY, double maxZ, int kind, float r, float g, float b,
            float emission, Object motionKey) {
        boolean hasPrevious = MOTION.lookupPrevious(motionKey, PREVIOUS_CENTER);
        if (!writeBox(SCRATCH, index, minX, minY, minZ, maxX, maxY, maxZ, kind, r, g, b,
            emission, hasPrevious, PREVIOUS_CENTER[0], PREVIOUS_CENTER[1],
            PREVIOUS_CENTER[2])) {
            return false;
        }
        MOTION.record(motionKey,
            (float) ((minX + maxX) * 0.5),
            (float) ((minY + maxY) * 0.5),
            (float) ((minZ + maxZ) * 0.5));
        return true;
    }

    /**
     * Pure 16-float box record writer: validates the AABB and writes one native-layout record.
     * The previous centre is written into reserved word3 only when {@code hasPrevious} is true
     * (with a non-finite previous centre treated as no previous sample).
     */
    static boolean writeBox(float[] dst, int index, double minX, double minY, double minZ,
            double maxX, double maxY, double maxZ, int kind, float r, float g, float b,
            float emission, boolean hasPrevious, float prevCenterX, float prevCenterY,
            float prevCenterZ) {
        if (dst == null || index < 0 || index >= MAX_BOXES
            || dst.length < (index + 1) * FLOATS_PER_BOX) {
            return false;
        }
        if (!(Double.isFinite(minX) && Double.isFinite(minY) && Double.isFinite(minZ)
            && Double.isFinite(maxX) && Double.isFinite(maxY) && Double.isFinite(maxZ))) {
            return false;
        }
        if (maxX - minX < 1.0e-4 || maxY - minY < 1.0e-4 || maxZ - minZ < 1.0e-4) {
            return false;
        }
        final boolean previousValid = hasPrevious && Float.isFinite(prevCenterX)
            && Float.isFinite(prevCenterY) && Float.isFinite(prevCenterZ);
        int o = index * FLOATS_PER_BOX;
        dst[o] = (float) minX;
        dst[o + 1] = (float) minY;
        dst[o + 2] = (float) minZ;
        dst[o + 3] = kind;
        dst[o + 4] = (float) maxX;
        dst[o + 5] = (float) maxY;
        dst[o + 6] = (float) maxZ;
        dst[o + 7] = 0.0f;
        dst[o + 8] = r;
        dst[o + 9] = g;
        dst[o + 10] = b;
        dst[o + 11] = emission;
        dst[o + 12] = previousValid ? prevCenterX : 0.0f;
        dst[o + 13] = previousValid ? prevCenterY : 0.0f;
        dst[o + 14] = previousValid ? prevCenterZ : 0.0f;
        dst[o + 15] = previousValid ? 1.0f : 0.0f;
        return true;
    }

    private static void upload(int count) {
        if (count <= 0 && lastCount <= 0) {
            lastCount = 0;
            return;
        }
        lastCount = count;
        try {
            Dx12Native.dx12RtPathTraceSetEntityBoxes(SCRATCH, count);
        } catch (Throwable t) {
            if (!logOnce) {
                logOnce = true;
                System.err.println("[rt-path-trace] entity proxy upload failed: " + t);
                System.err.flush();
            }
        }
    }

    /**
     * Java-side identity tracking for the previous-position record. Keys are the live Entity,
     * BlockEntity or Particle objects (reference identity) or the two fixed held-item slot keys,
     * so a box only reports motion when it is the same object as in the previous uploaded sample;
     * disappeared objects are pruned at endFrame.
     */
    static final class MotionHistory {
        private static final class Track {
            float prevX;
            float prevY;
            float prevZ;
            float pendingX;
            float pendingY;
            float pendingZ;
            boolean hasPrevious;
            boolean seen;
        }

        private final IdentityHashMap<Object, Track> tracks = new IdentityHashMap<>();

        void beginFrame() {
            for (Track track : tracks.values()) {
                track.seen = false;
            }
        }

        boolean lookupPrevious(Object key, float[] out) {
            if (key == null || out == null || out.length < 3) {
                return false;
            }
            Track track = tracks.get(key);
            if (track == null || !track.hasPrevious) {
                return false;
            }
            out[0] = track.prevX;
            out[1] = track.prevY;
            out[2] = track.prevZ;
            return true;
        }

        void record(Object key, float centerX, float centerY, float centerZ) {
            if (key == null || !(Float.isFinite(centerX) && Float.isFinite(centerY)
                && Float.isFinite(centerZ))) {
                return;
            }
            Track track = tracks.get(key);
            if (track == null) {
                track = new Track();
                tracks.put(key, track);
            }
            track.pendingX = centerX;
            track.pendingY = centerY;
            track.pendingZ = centerZ;
            track.seen = true;
        }

        void endFrame() {
            Iterator<Map.Entry<Object, Track>> iterator = tracks.entrySet().iterator();
            while (iterator.hasNext()) {
                Track track = iterator.next().getValue();
                if (!track.seen) {
                    iterator.remove();
                    continue;
                }
                track.prevX = track.pendingX;
                track.prevY = track.pendingY;
                track.prevZ = track.pendingZ;
                track.hasPrevious = true;
                track.seen = false;
            }
        }

        int trackedCount() {
            return tracks.size();
        }

        void clear() {
            tracks.clear();
        }
    }
}
