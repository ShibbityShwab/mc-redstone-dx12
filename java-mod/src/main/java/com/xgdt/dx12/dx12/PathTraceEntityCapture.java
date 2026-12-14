package com.xgdt.dx12.dx12;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.particle.Particle;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.phys.AABB;

/**
 * Scoped dynamic-proxy capture for the opt-in path tracer ({@code rt_path_trace=1} only).
 *
 * <p>This is deliberately a bounded AABB proxy upload, not a mesh/TLAS capture: nearby visible
 * world entities (up to 24, including dropped item entities) and live client particles (remaining
 * slots up to 32 total) become axis-aligned proxy boxes consumed by the path-trace shader's
 * analytic primary intersection. The hybrid renderer still supplies the real textured entity/
 * particle appearance. First-person held items and skinned/model-accurate entity geometry are not
 * captured in this slice and remain hybrid-carrier only. Nothing here runs while the path-trace
 * key is off.
 */
final class PathTraceEntityCapture {
    private static final int MAX_BOXES = 32;
    private static final int MAX_ENTITIES = 24;
    private static final int FLOATS_PER_BOX = 16;
    private static final double ENTITY_RADIUS_XZ = 48.0;
    private static final double ENTITY_RADIUS_Y = 32.0;

    private static final float[] SCRATCH = new float[MAX_BOXES * FLOATS_PER_BOX];
    private static final boolean PROXIES_OFF = "0".equals(System.getenv("DX12_PT_PROXIES"));
    private static boolean offLogged;
    private static int lastCount;
    private static int tick;
    private static boolean particlesDisabled;
    private static boolean particlesReflectFailedLogged;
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
            if (lastCount != 0) {
                upload(0);
            }
            return;
        }
        // Proxy transforms are refreshed every second rendered frame; static/camera-relative path
        // signals remain denoised. Keep the native upload tiny (32 boxes max).
        if ((tick++ & 1) != 0) {
            return;
        }
        if (!Dx12Native.isLoaded()) {
            return;
        }
        int count = 0;
        int entities = 0;
        int particles = 0;
        try {
            Minecraft mc = Minecraft.getInstance();
            if (mc == null || mc.level == null) {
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
                    kind, r, g, b, emission)) {
                    count++;
                    entities++;
                }
            }
            if (!particlesDisabled && count < MAX_BOXES) {
                int added = captureParticles(mc, count);
                count += added;
                particles += added;
            }
        } catch (Throwable t) {
            if (!logOnce) {
                logOnce = true;
                System.err.println("[rt-path-trace] entity proxy capture failed; continuing "
                    + "hybrid-only carriers: " + t);
                System.err.flush();
            }
        }
        upload(count);
        if ((tick % 300) == 1) {
            System.err.println("[rt-path-trace] entity proxies: entities=" + entities
                + " particles=" + particles + " boxes=" + count + " (scoped AABB primary proxies; "
                + "no mesh/TLAS, no held items)");
            System.err.flush();
        }
    }

    private static int captureParticles(Minecraft mc, int startCount) {
        int added = 0;
        try {
            if (particleMapField == null) {
                particleMapField = mc.particleEngine.getClass().getDeclaredField("particles");
                particleMapField.setAccessible(true);
            }
            Object mapObject = particleMapField.get(mc.particleEngine);
            if (!(mapObject instanceof Map<?, ?> map)) {
                return 0;
            }
            for (Object value : map.values()) {
                if (startCount + added >= MAX_BOXES) {
                    break;
                }
                if (value == null) {
                    continue;
                }
                if (groupQueueField == null) {
                    Field field = value.getClass().getDeclaredField("particles");
                    field.setAccessible(true);
                    groupQueueField = field;
                }
                Object queueObject = groupQueueField.get(value);
                if (!(queueObject instanceof Queue<?> queue)) {
                    continue;
                }
                List<Object> snapshot;
                try {
                    snapshot = new ArrayList<>((Collection<?>) queue);
                } catch (Throwable ignored) {
                    continue;
                }
                for (Object element : snapshot) {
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
                        0.92f, 0.90f, 0.84f, 0.10f)) {
                        added++;
                    }
                }
            }
        } catch (Throwable t) {
            particlesDisabled = true;
            if (!particlesReflectFailedLogged) {
                particlesReflectFailedLogged = true;
                System.err.println("[rt-path-trace] particle proxy enumeration unavailable; "
                    + "world entities still uploaded: " + t);
                System.err.flush();
            }
        }
        return added;
    }

    private static boolean addBox(int index, double minX, double minY, double minZ,
            double maxX, double maxY, double maxZ, int kind, float r, float g, float b,
            float emission) {
        if (index < 0 || index >= MAX_BOXES) {
            return false;
        }
        if (!(Double.isFinite(minX) && Double.isFinite(minY) && Double.isFinite(minZ)
            && Double.isFinite(maxX) && Double.isFinite(maxY) && Double.isFinite(maxZ))) {
            return false;
        }
        if (maxX - minX < 1.0e-4 || maxY - minY < 1.0e-4 || maxZ - minZ < 1.0e-4) {
            return false;
        }
        int o = index * FLOATS_PER_BOX;
        SCRATCH[o] = (float) minX;
        SCRATCH[o + 1] = (float) minY;
        SCRATCH[o + 2] = (float) minZ;
        SCRATCH[o + 3] = kind;
        SCRATCH[o + 4] = (float) maxX;
        SCRATCH[o + 5] = (float) maxY;
        SCRATCH[o + 6] = (float) maxZ;
        SCRATCH[o + 7] = 0.0f;
        SCRATCH[o + 8] = r;
        SCRATCH[o + 9] = g;
        SCRATCH[o + 10] = b;
        SCRATCH[o + 11] = emission;
        SCRATCH[o + 12] = 0.0f;
        SCRATCH[o + 13] = 0.0f;
        SCRATCH[o + 14] = 0.0f;
        SCRATCH[o + 15] = 0.0f;
        return true;
    }

    private static void upload(int count) {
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
}
