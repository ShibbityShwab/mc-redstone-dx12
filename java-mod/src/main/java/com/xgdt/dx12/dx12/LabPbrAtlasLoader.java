package com.xgdt.dx12.dx12;

import java.awt.image.BufferedImage;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import javax.imageio.ImageIO;
import net.minecraft.client.Minecraft;
import net.minecraft.client.renderer.texture.SpriteContents;
import net.minecraft.client.renderer.texture.TextureAtlas;
import net.minecraft.client.renderer.texture.TextureAtlasSprite;
import net.minecraft.resources.Identifier;
import net.minecraft.server.packs.resources.Resource;
import net.minecraft.server.packs.resources.ResourceManager;

/**
 * Builds the per-texel LabPBR {@code _s}/{@code _n} sidecar atlases from the active resource
 * pack (P-020c).
 *
 * <p>For every sprite in the stitched {@code minecraft:blocks} atlas the loader takes the
 * sprite's <em>UV-basis</em> origin (see {@link #uvBasisOrigin}) and frame size
 * ({@code SpriteContents.width()/height()}), resolves the matching sidecar resource
 * {@code <namespace>:textures/<path>_s.png} / {@code _n.png} from the resource manager (top
 * pack wins, exactly like the base texture), decodes it and copies its first frame into that
 * rectangle with nearest scaling. After every content blit, each painted sprite's padding ring
 * (up to its stitched cell boundary, derived from the UV-basis origin minus the raw stitch
 * origin) is filled with clamped edge texels; only still-neutral, unpainted ring texels are
 * written, so neighbouring content and earlier rings are preserved. Sprites without a sidecar
 * keep the neutral fill, and when a pack has no sidecar at all the resulting atlas has both
 * bound flags clear (the native side binds no texture and the shader keeps the exact
 * block-average material path).
 *
 * <p>Called once per atlas rebuild on the render thread (atlas texture handle/generation
 * changes only on resource reload).
 */
public final class LabPbrAtlasLoader {
    private static final String TEXTURE_PREFIX = "textures/";
    /**
     * Sidecars in the relocated tree are not block textures, so they are not stitched into the
     * vanilla block atlas. Keeping them under textures/block made every _s/_n PNG a block
     * sprite (1332 -> 3976 sprites) and contaminated the base raster texture mapping.
     */
    private static final String RELOCATED_SIDECAR_PREFIX = "textures/labpbr/";
    private static final Field SPRITES_FIELD = resolveSpritesField();

    private LabPbrAtlasLoader() {
    }

    /** Result of one build; also the cache-key payload for the driver. */
    public static final class BuildResult {
        public final LabPbrAtlas atlas;
        public final int spriteCount;
        public final int specularCount;
        public final int normalCount;
        public final int sidecarDecodeFailures;
        /** Specular texels with alpha 1..254 (LabPBR emissive); 0 means the atlas has none. */
        public final long emissiveTexels;
        /** Specular texels with alpha 255 (LabPBR ignore/no-emission sentinel). */
        public final long emissiveSentinelTexels;
        /** Sprites whose UV-basis origin differs from {@code getX()/getY()} by stitching padding. */
        public final int paddedOriginSprites;
        /** Largest per-axis padding observed between the stitch origin and the UV basis (texels). */
        public final int maxOriginPadding;
        /** Sidecar padding texels filled by clamped-edge extrusion across {@code _s} and {@code _n}. */
        public final long uvPadExtrudedTexels;
        public final long buildNanos;

        BuildResult(LabPbrAtlas atlas, int spriteCount, int specularCount, int normalCount,
                    int sidecarDecodeFailures, long emissiveTexels,
                    long emissiveSentinelTexels, int paddedOriginSprites,
                    int maxOriginPadding, long uvPadExtrudedTexels, long buildNanos) {
            this.atlas = atlas;
            this.spriteCount = spriteCount;
            this.specularCount = specularCount;
            this.normalCount = normalCount;
            this.sidecarDecodeFailures = sidecarDecodeFailures;
            this.emissiveTexels = emissiveTexels;
            this.emissiveSentinelTexels = emissiveSentinelTexels;
            this.paddedOriginSprites = paddedOriginSprites;
            this.maxOriginPadding = maxOriginPadding;
            this.uvPadExtrudedTexels = uvPadExtrudedTexels;
            this.buildNanos = buildNanos;
        }

        public String summary() {
            return "sprites=" + spriteCount + " labpbr_s=" + specularCount
                + " labpbr_n=" + normalCount + " decodeFail=" + sidecarDecodeFailures
                + " flags=" + atlas.flags() + " size=" + atlas.width() + "x" + atlas.height()
                + " _s.emissiveTexels=" + emissiveTexels
                + " _s.alpha255=" + emissiveSentinelTexels
                + " uvOriginPadded=" + paddedOriginSprites
                + " uvOriginPadMax=" + maxOriginPadding + "px"
                + " uvPadExtruded=" + uvPadExtrudedTexels
                + " (" + (buildNanos / 1_000_000L) + " ms)";
        }
    }

    /**
     * Atlas texel origin of a sprite's <em>UV basis</em> from the normalized {@code u0}/{@code v0}
     * of {@link TextureAtlasSprite}. Minecraft 26.4 stitches a sprite region at
     * {@code (getX(), getY())} but builds {@code getU()/getV()} from
     * {@code (x + padding)/atlasWidth}: {@code Stitcher} reserves
     * {@code (1 << mipLevel) << clamp(maxAnisotropyBit - 1, 0, 4)} texels of padding around
     * the content, and {@code BakedQuad.packedUV} stores {@code sprite.getU(u)/getV(v)}. The
     * baked hit-attribute UVs are therefore in that padded, atlas-global basis; a sidecar atlas
     * must place the sprite's pixels at the same origin or every real terrain sample reads the
     * neighbouring padding/unpainted texels (neutral fill). Derived from the public UV accessors
     * so it tracks the engine's own basis without reflecting the private {@code padding} field.
     */
    static int uvBasisOrigin(float u0, int atlasSize) {
        if (atlasSize <= 0 || !(u0 > 0.0f)) {
            return 0;
        }
        final int origin = Math.round(u0 * (float) atlasSize);
        return Math.max(0, Math.min(atlasSize - 1, origin));
    }

    /**
     * Padding P of one sprite on each axis: the UV-basis origin
     * ({@code round(u0 * atlasSize)}, which rounds to {@code getX() + padding}) minus the raw
     * stitch origin {@code getX()}. {@code Stitcher} allocates P texels around the content on
     * every side, so the same delta extends the padding ring right/bottom as well.
     */
    static int uvPadding(int uvBasisOrigin, int stitchOrigin) {
        return Math.abs(uvBasisOrigin - stitchOrigin);
    }

    /**
     * Build the sidecar atlases for {@code atlas}. Never throws: an unavailable atlas or resource
     * manager yields a neutral atlas with zero sprites/flags (the caller then keeps the
     * block-average fallback).
     */
    public static BuildResult build(Minecraft minecraft, TextureAtlas atlas) {
        final long start = System.nanoTime();
        int width = LabPbrAtlas.ATLAS_WIDTH;
        int height = LabPbrAtlas.ATLAS_HEIGHT;
        try {
            if (atlas.getTexture() != null && atlas.getTexture().texture() != null) {
                final int w = atlas.getTexture().texture().getWidth(0);
                final int h = atlas.getTexture().texture().getHeight(0);
                if (w > 0 && h > 0 && w <= 8192 && h <= 8192) {
                    width = w;
                    height = h;
                }
            }
        } catch (Throwable ignored) {
            // default 2048x2048 (the stitched vanilla atlas size)
        }
        final LabPbrAtlas out = new LabPbrAtlas(width, height);
        final List<ExtrudeRect> specularExtrusions = new ArrayList<>();
        final List<ExtrudeRect> normalExtrusions = new ArrayList<>();
        int spriteCount = 0;
        int specularCount = 0;
        int normalCount = 0;
        int failures = 0;
        int paddedOrigins = 0;
        int maxPadding = 0;
        try {
            final ResourceManager rm = minecraft.getResourceManager();
            Map<Identifier, Resource> sidecars = rm.listResources("textures", id -> {
                final String path = id.getPath();
                return path.endsWith("_s.png") || path.endsWith("_n.png");
            });
            List<TextureAtlasSprite> sprites = atlasSprites(atlas);
            if (sprites.isEmpty()) {
                sprites = blockSpritesFromResources(atlas, rm);
            }
            for (TextureAtlasSprite sprite : sprites) {
                if (sprite == null) {
                    continue;
                }
                final SpriteContents contents = sprite.contents();
                if (contents == null) {
                    continue;
                }
                // UV basis, not getX()/getY(): the baked palette UVs come from sprite.getU/getV,
                // whose origin is inset by the stitcher's padding.
                final int ox = uvBasisOrigin(sprite.getU0(), width);
                final int oy = uvBasisOrigin(sprite.getV0(), height);
                final int dw = contents.width();
                final int dh = contents.height();
                if (ox < 0 || oy < 0 || dw <= 0 || dh <= 0 || ox + dw > width || oy + dh > height) {
                    continue;
                }
                spriteCount++;
                final int padX = uvPadding(ox, sprite.getX());
                final int padY = uvPadding(oy, sprite.getY());
                if (padX != 0 || padY != 0) {
                    paddedOrigins++;
                    maxPadding = Math.max(maxPadding, Math.max(padX, padY));
                }
                final Identifier name = contents.name();
                if (name == null) {
                    continue;
                }
                final String namespace = name.getNamespace();
                final String path = name.getPath();
                final Resource specular = sidecarResource(sidecars, namespace, path, "_s.png");
                if (specular != null) {
                    final DecodedImage image = readArgb(specular);
                    if (image != null) {
                        out.blitSpecular(ox, oy, dw, dh, image.argb, image.width, image.height);
                        specularExtrusions.add(new ExtrudeRect(ox, oy, dw, dh, padX, padY));
                        specularCount++;
                    } else {
                        failures++;
                    }
                }
                final Resource normal = sidecarResource(sidecars, namespace, path, "_n.png");
                if (normal != null) {
                    final DecodedImage image = readArgb(normal);
                    if (image != null) {
                        out.blitNormal(ox, oy, dw, dh, image.argb, image.width, image.height);
                        normalExtrusions.add(new ExtrudeRect(ox, oy, dw, dh, padX, padY));
                        normalCount++;
                    } else {
                        failures++;
                    }
                }
            }
        } catch (Throwable ignored) {
            // keep whatever was filled; the flags reflect only successfully copied sidecars
        }
        // Extrude only after all content blits so a ring can never overwrite a later sprite's
        // content. Each labpbr atlas keeps its own painted bitset, so _s and _n are independent.
        long uvPadExtrudedTexels = 0L;
        for (ExtrudeRect r : specularExtrusions) {
            uvPadExtrudedTexels += out.extrudeSpecular(r.x, r.y, r.w, r.h, r.padX, r.padY);
        }
        for (ExtrudeRect r : normalExtrusions) {
            uvPadExtrudedTexels += out.extrudeNormal(r.x, r.y, r.w, r.h, r.padX, r.padY);
        }
        return new BuildResult(out, spriteCount, specularCount, normalCount, failures,
            out.emissiveTexelCount(), out.emissiveSentinelTexelCount(),
            paddedOrigins, maxPadding, uvPadExtrudedTexels,
            System.nanoTime() - start);
    }

    /** One successfully blitted sprite's content rect plus its UV-basis padding on each axis. */
    private static final class ExtrudeRect {
        final int x;
        final int y;
        final int w;
        final int h;
        final int padX;
        final int padY;

        ExtrudeRect(int x, int y, int w, int h, int padX, int padY) {
            this.x = x;
            this.y = y;
            this.w = w;
            this.h = h;
            this.padX = padX;
            this.padY = padY;
        }
    }

    /** One decoded sidecar image (ARGB rows, top-left origin). */
    static final class DecodedImage {
        final int width;
        final int height;
        final int[] argb;

        DecodedImage(int width, int height, int[] argb) {
            this.width = width;
            this.height = height;
            this.argb = argb;
        }
    }

    /** Decode a sidecar PNG to ARGB pixels; null on failure. */
    private static DecodedImage readArgb(Resource resource) {
        try (InputStream in = resource.open()) {
            return decodePng(in);
        } catch (Throwable t) {
            return null;
        }
    }

    /**
     * Decode a sidecar PNG stream to non-premultiplied ARGB pixels. Package-private so the unit
     * test can feed a synthetic RGBA PNG with a non-opaque emissive alpha byte and prove that
     * {@code ImageIO}/{@code BufferedImage.getRGB} preserves it into the atlas (LabPBR 1.3 uses
     * PNG alpha as the emissive channel, not as opacity).
     */
    static DecodedImage decodePng(InputStream in) {
        try {
            BufferedImage image = ImageIO.read(in);
            if (image == null) {
                return null;
            }
            final int w = image.getWidth();
            final int h = image.getHeight();
            if (w <= 0 || h <= 0) {
                return null;
            }
            // getRGB returns non-premultiplied TYPE_INT_ARGB pixels for PNG RGBA sources, so
            // both the RGB channels and alpha 1..254 survive unchanged.
            final int[] pixels = image.getRGB(0, 0, w, h, null, 0, w);
            return new DecodedImage(w, h, pixels);
        } catch (Throwable t) {
            return null;
        }
    }

    private static Field resolveSpritesField() {
        try {
            Field field = TextureAtlas.class.getDeclaredField("sprites");
            field.setAccessible(true);
            return field;
        } catch (Throwable ignored) {
            return null;
        }
    }

    @SuppressWarnings("unchecked")
    /**
     * Resolve a LabPBR sidecar for a block sprite. The relocated tree
     * ({@code textures/labpbr/<sprite-path>_s.png|_n.png}) is preferred because its files never
     * enter the block atlas sprite list. The legacy co-located path under {@code textures/block}
     * is kept as a fallback for existing packs; those packs still suffer the base-atlas
     * contamination until they are relocated.
     */
    static <T> T sidecarResource(Map<Identifier, T> sidecars, String namespace,
                                 String spritePath, String suffix) {
        T relocated = sidecars.get(Identifier.fromNamespaceAndPath(namespace,
            RELOCATED_SIDECAR_PREFIX + spritePath + suffix));
        if (relocated != null) {
            return relocated;
        }
        return sidecars.get(Identifier.fromNamespaceAndPath(namespace,
            TEXTURE_PREFIX + spritePath + suffix));
    }

    private static List<TextureAtlasSprite> atlasSprites(TextureAtlas atlas) {
        if (SPRITES_FIELD == null) {
            return List.of();
        }
        try {
            Object value = SPRITES_FIELD.get(atlas);
            if (value instanceof List<?> list) {
                return (List<TextureAtlasSprite>) list;
            }
        } catch (Throwable ignored) {
            // fall through to the resource-list fallback
        }
        return List.of();
    }

    /** Fallback when the private {@code sprites} list is inaccessible: query the block textures. */
    private static List<TextureAtlasSprite> blockSpritesFromResources(TextureAtlas atlas,
                                                                    ResourceManager rm) {
        List<TextureAtlasSprite> sprites = new ArrayList<>();
        try {
            Map<Identifier, Resource> found = rm.listResources("textures/block",
                id -> id.getPath().endsWith(".png"));
            for (Identifier id : found.keySet()) {
                String path = id.getPath();
                if (path.endsWith("_n.png") || path.endsWith("_s.png")
                    || !path.startsWith(TEXTURE_PREFIX) || !path.endsWith(".png")) {
                    continue;
                }
                String spritePath = path.substring(TEXTURE_PREFIX.length(), path.length() - 4);
                final Identifier spriteId =
                    Identifier.fromNamespaceAndPath(id.getNamespace(), spritePath);
                final TextureAtlasSprite sprite;
                try {
                    sprite = atlas.getSprite(spriteId);
                } catch (Throwable ignored) {
                    continue;
                }
                if (sprite != null && sprite != atlas.missingSprite()) {
                    sprites.add(sprite);
                }
            }
        } catch (Throwable ignored) {
            // empty list; the atlas stays neutral with both flags clear
        }
        return sprites;
    }
}
