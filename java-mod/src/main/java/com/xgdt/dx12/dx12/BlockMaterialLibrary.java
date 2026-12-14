package com.xgdt.dx12.dx12;

import com.xgdt.dx12.config.Dx12Config;
import java.awt.image.BufferedImage;
import java.io.InputStream;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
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

    private static final Map<String, Resource> TEXTURES = new HashMap<>();
    private static final Map<Block, Material> CACHE = new HashMap<>();
    private static ResourceManager scannedWith;
    private static int textureCount;
    private static int normalCount;
    private static int specularCount;
    private static final AtomicInteger FAILED_DECODES = new AtomicInteger();
    private static boolean scanFailed;
    private static boolean summaryLogged;
    private static volatile boolean pushed;

    private BlockMaterialLibrary() {
    }

    /** Drop every cache (resource reload) - callable from a pack-reload hook later. */
    public static void invalidate() {
        synchronized (TEXTURES) {
            TEXTURES.clear();
            CACHE.clear();
            scannedWith = null;
            textureCount = 0;
            normalCount = 0;
            specularCount = 0;
            FAILED_DECODES.set(0);
            scanFailed = false;
            summaryLogged = false;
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

    /** One-shot upload of the compact block material table to native (LabPBR 1b foundation). */
    private static final int[] glassRows = new int[1];
    private static final int[] foliageRows = new int[1];

    public static void pushToNative() {
        if (pushed) {
            return;
        }
        final long start = System.nanoTime();
        try {
            final java.util.ArrayList<Integer> ids = new java.util.ArrayList<>();
            final java.util.ArrayList<Float> colours = new java.util.ArrayList<>();
            final java.util.ArrayList<Integer> flags = new java.util.ArrayList<>();
            final int[] pbrRows = new int[3];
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
                    final boolean glassLike = blockKey.contains("glass");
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
                    final int roughnessCode = Math.round(Math.max(0.04f, Math.min(0.97f,
                        m.roughness())) * 255f) & 0xFF;
                    final int metalCode = Math.round(Math.max(0.0f, Math.min(1.0f,
                        m.metalness())) * 15f) & 0xF;
                    final int emissiveCode = Math.round(Math.max(0.0f, Math.min(1.0f,
                        m.emissive())) * 255f) & 0xFF;
                    if (roughnessCode != 178) pbrRows[0]++;
                    if (metalCode != 0) pbrRows[1]++;
                    if (emissiveCode != 0) pbrRows[2]++;
                    flags.add((m.normalMap() ? 1 : 0) | (m.specularMap() ? 2 : 0)
                        | (glassLike ? FLAG_GLASS : 0) | (foliageLike ? FLAG_FOLIAGE : 0)
                        | (roughnessCode << 8) | (metalCode << 16) | (emissiveCode << 20));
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
            Dx12Native.dx12RtxMaterialsSet(n, idArr, rgbArr, flagArr);
            pushed = true;
            final long ms = (System.nanoTime() - start) / 1_000_000L;
            int nativeCount = 0;
            try {
                nativeCount = Dx12Native.dx12RtxMaterialsCount();
            } catch (Throwable ignored) {
                nativeCount = -1;
            }
            String optInExtra = RtOptions.RT_COMPOSITE
                ? " glassRows=" + glassRows[0] + " foliageRows=" + foliageRows[0]
                : "";
            System.err.println("[rt-materials] table: java=" + n + " native=" + nativeCount
                + " (" + ms + " ms) pbrSmooth=" + pbrRows[0] + " pbrMetal=" + pbrRows[1]
                + " pbrEmissive=" + pbrRows[2] + optInExtra + " | " + summary());
            System.err.flush();
        } catch (Throwable t) {
            System.err.println("[rt-materials] upload failed: " + t);
            System.err.flush();
        }
    }

    /** True once the table has been uploaded (one-shot per session). */
    public static boolean isPushed() {
        return pushed;
    }
    /** One-line diagnostic (also logged once by the collector). */
    public static String summary() {
        synchronized (TEXTURES) {
            return String.format(Locale.ROOT,
                "textures=%d labpbr_n=%d labpbr_s=%d decoded_fail=%d%s",
                textureCount, normalCount, specularCount, FAILED_DECODES.get(),
                scanFailed ? " (scan failed)" : "");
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
        int n = 0;
        int nrm = 0;
        int spec = 0;
        synchronized (TEXTURES) {
            for (Map.Entry<Identifier, Resource> e : found.entrySet()) {
                Identifier id = e.getKey();
                if (!"minecraft".equals(id.getNamespace())) {
                    continue;
                }
                String path = id.getPath();
                final String prefix = "textures/block/";
                if (!path.startsWith(prefix)) {
                    continue;
                }
                String base = path.substring(prefix.length());
                if (!base.endsWith(".png")) {
                    continue;
                }
                base = base.substring(0, base.length() - 4);
                TEXTURES.put(base, e.getValue());
                ++n;
                if (base.endsWith("_n")) {
                    ++nrm;
                } else if (base.endsWith("_s")) {
                    ++spec;
                }
            }
            textureCount = n;
            normalCount = nrm;
            specularCount = spec;
            scanFailed = n == 0;
        }
        if (n == 0) {
            System.err.println("[dx12-materials] block texture scan returned no textures "
                + "(resource manager not ready?)");
            System.err.flush();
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
        float roughness = 0.70f;
        float metalness = 0.0f;
        float emissive = 0.0f;
        if (specResource != null) {
            // Real LabPBR _s sidecar: R = perceptual smoothness, G = metalness/F0 mask,
            // B = emissive mask. Average the first frame over non-transparent texels.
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
            final int step = Math.max(1, Math.max(w, frameH) / 64);
            double smooth = 0.0, metal = 0.0, emissive = 0.0, weight = 0.0;
            for (int y = 0; y < frameH; y += step) {
                for (int x = 0; x < w; x += step) {
                    int argb = img.getRGB(x, y);
                    int a = (argb >>> 24) & 0xFF;
                    if (a < 8) {
                        continue;
                    }
                    double wgt = a / 255.0;
                    smooth += (((argb >>> 16) & 0xFF) / 255.0) * wgt;
                    metal += (((argb >>> 8) & 0xFF) / 255.0) * wgt;
                    emissive += ((argb & 0xFF) / 255.0) * wgt;
                    weight += wgt;
                }
            }
            if (!(weight > 1e-9)) {
                return null;
            }
            float roughness = (float) Math.max(0.04, Math.min(0.97, 1.0 - smooth / weight));
            float metalness = (float) Math.max(0.0, Math.min(1.0, metal / weight));
            float emissiveAvg = (float) Math.max(0.0, Math.min(1.0, emissive / weight));
            return new float[] {roughness, metalness, emissiveAvg};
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

    /** True when the owner enabled the feature that consumes the library. */
    public static boolean enabled() {
        return Dx12Config.getInstance().getRtxLights() == 1;
    }
}
