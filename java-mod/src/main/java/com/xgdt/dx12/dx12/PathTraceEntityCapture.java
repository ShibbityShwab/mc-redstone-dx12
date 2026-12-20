package com.xgdt.dx12.dx12;

import java.lang.reflect.Field;
import java.util.IdentityHashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.particle.Particle;
import net.minecraft.client.particle.ParticleGroup;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.phys.AABB;

/**
 * Scoped dynamic-proxy capture for the opt-in path tracer ({@code rt_path_trace=1} only).
 *
 * <p>This is a bounded AABB proxy capture, not a mesh capture: nearby visible world entities (up
 * to 24, including dropped item entities) and live client particles (remaining slots up to 32
 * total) become axis-aligned proxy boxes. Since P-021b the native side turns every valid box
 * into one TLAS instance of a shared unit-cube BLAS (6 faces / 12 triangles) in the same main
 * TLAS the path tracer traces, with a scale+translate transform onto the AABB and flat proxy
 * hit-attribute records (kind, colour, emission, thickness). Primary, shadow, GI, water
 * reflection and transmission rays therefore all see the boxes. They remain <em>proxy cubes</em>:
 * no skinned entity/player models, no block-entity, held-item or dropped-item meshes, no
 * textured quads or UVs, and no per-entity texture/atlas sampling; the hybrid renderer still
 * supplies the real textured entity/particle appearance. Nothing here runs while the path-trace
 * key is off.
 *
 * <p><b>16-float record layout</b> (matches the native {@code dx12RtPathTraceSetEntityBoxes}
 * contract: 16 floats per box; native prepends the count header float4 and copies all 16 floats
 * verbatim into the {@code EntityBoxes} t6 diagnostic buffer, and parses words 0-2 into TLAS
 * proxy instances):
 * <pre>
 *   word0: minX, minY, minZ, kind          (0 entity, 1 item, 2 particle)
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
    static final int MAX_BOXES = 32;
    private static final int MAX_ENTITIES = 24;
    static final int FLOATS_PER_BOX = 16;
    private static final double ENTITY_RADIUS_XZ = 48.0;
    private static final double ENTITY_RADIUS_Y = 32.0;

    private static final float[] SCRATCH = new float[MAX_BOXES * FLOATS_PER_BOX];
    private static final float[] PREVIOUS_CENTER = new float[3];
    private static final MotionHistory MOTION = new MotionHistory();
    private static final boolean PROXIES_OFF = "0".equals(System.getenv("DX12_PT_PROXIES"));
    private static boolean offLogged;
    private static int lastCount;
    private static long tick;
    private static boolean particlesDisabled;
    private static boolean particlesReflectFailedLogged;
    private static int particleIterationFailures;
    private static boolean logOnce;
    private static Field particleMapField;
    private static Field groupQueueField;

    private PathTraceEntityCapture() {
    }

    /** Called on the client render thread from Dx12RtShadowDriver only while path trace is on. */
    static void update(float cameraX, float cameraY, float cameraZ) {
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
        // signals remain denoised. Keep the native upload tiny (32 boxes max).
        if ((tick++ & 1L) != 0) {
            return;
        }
        if (!Dx12Native.isLoaded()) {
            return;
        }
        int count = 0;
        int entities = 0;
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
            List<Entity> found = level.getEntities((Entity) null, area,
                e -> e != null && e != cameraEntity && !e.isInvisible() && !e.isSpectator());
            MOTION.beginFrame();
            motionFrameOpen = true;
            for (Entity entity : found) {
                if (entities >= MAX_ENTITIES || count >= MAX_BOXES) {
                    break;
                }
                AABB box = entity.getBoundingBox();
                if (box == null) {
                    continue;
                }
                // Skip boxes that contain the camera (avoids a proxy blocking the first-person view).
                if (cameraX >= box.minX && cameraX <= box.maxX
                    && cameraY >= box.minY && cameraY <= box.maxY
                    && cameraZ >= box.minZ && cameraZ <= box.maxZ) {
                    continue;
                }
                float r = 0.72f, g = 0.68f, b = 0.62f, emission = 0.0f;
                int kind = 0;
                if (entity instanceof ItemEntity) {
                    kind = 1;
                    r = 0.80f; g = 0.72f; b = 0.46f;
                }
                if (addBox(count, box.minX, box.minY, box.minZ, box.maxX, box.maxY, box.maxZ,
                    kind, r, g, b, emission, entity)) {
                    count++;
                    entities++;
                }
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
                + " particles=" + particles + " boxes=" + count
                + " (TLAS proxy cubes: each box is one instance of a shared 6-face/12-triangle "
                + "unit-cube BLAS in the main path-trace TLAS with a scale+translate AABB "
                + "transform and flat proxy hit attributes; traced for primary/shadow/GI/"
                + "reflection/transmission rays, not analytic-primary-only; still AABB proxy "
                + "cubes only: no skinned entity/player models, no block-entity/item/held-item "
                + "meshes, no textured quads or UV/atlas sampling; particle/kind emission is "
                + "indirect-bounce only; word3=previous AABB centre+valid flag, currently unread "
                + "by the shader; particleEnumeration="
                + (particlesDisabled ? "disabled" : "ok") + ")");
            System.err.flush();
        }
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
                            box.maxX, box.maxY, box.maxZ, 2,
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
                    + "(reflection setup failed); world entities still uploaded: " + t);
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
     * Java-side identity tracking for the previous-position record. Keys are the live Entity or
     * Particle objects (reference identity), so a box only reports motion when it is the same
     * object as in the previous uploaded sample; disappeared objects are pruned at endFrame.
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
