# Redstone PBR pack — implementation contract

This file is the working contract between the pipeline units. The user-facing guide is
[PBR-RESOURCE-PACK.md](PBR-RESOURCE-PACK.md).

## Non-negotiables

1. **Vanilla art stays vanilla; 1.1.0 relocates the sidecars.** Every non-directory entry under
   `assets/` in the Fabric Loom `minecraft-client-deobf-26.4.jar` is present with **exact source
   bytes** — **11,786 of 11,786** assets are byte-identical, including all 4,010 PNGs and
   `assets/minecraft/atlases/blocks.json`. `pack.mcmeta` is plain `{pack:...}` metadata.
   Generated sidecars live only under the relocated loader-preferred tree
   `assets/minecraft/textures/labpbr/block/<base>_s.png` and `<base>_n.png` for every
   `assets/minecraft/textures/block/<base>.png` (1,322 base textures; 2,644 sidecars), with **0**
   generated `_s`/`_n` files under `assets/minecraft/textures/block/`. `LabPbrAtlasLoader` first
   resolves `assets/<namespace>/textures/labpbr/<sprite-path>_s.png|_n.png` (block sprite path
   `block/<base>`) and falls back to the legacy co-located path for older packs. This is main's
   `5ae536f` relocation design; see
   [`docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`](LABPBR-RELOCATED-SIDECARS-FIX-20261221.md).
   Never edit a vanilla PNG or any other vanilla asset path, and never emit a sidecar into the
   legacy `textures/block/` tree.
2. **One channel standard.** LabPBR 1.3, linear sidecar data, DirectX Y-down normals. See
   `tools/pbr_pack/profiles.py` (single source of truth for constants, encoders, taxonomy).
3. **Offline deterministic build.** No network and no AI call during `build`. The committed
   `resourcepack/ai/material_proposals.json` holds AI semantic proposals; pixels are generated
   deterministically by `analyzer.py` from the vanilla pixels and the profile. Same inputs must
   produce byte-identical zip entries and a byte-identical zip.
4. **No fabricated coverage.** Every block PNG gets both `_s` and `_n`; missing AI assignment is
   an error unless an explicit test-only override/cache is supplied. Never fall back silently.
5. **Honest evidence.** Unit tests use synthetic fixtures; acceptance uses the real 26.4 jar and
   the production zip. No live client launch, deploy, kill, options edit, or world-save write by
   these units. GPU/runtime claims are limited to what was actually run.

## Paths / owners

| Path | Owner | Purpose |
|---|---|---|
| `tools/pbr_pack/profiles.py`, `docs/PBR-PACK-CONTRACT.md` | lead | fixed contract; do not change IDs/constants without lead |
| `tools/pbr_pack/ai_materials.py`, `resourcepack/ai/*`, `scripts/tests/test_pbr_ai_materials.py` | AI unit | Gemini material classification + cache + tests |
| `tools/pbr_pack/analyzer.py`, `optimizer.py`, `pack.py`, `__main__.py`, `scripts/redstone_pbr_pack.py`, `scripts/tests/test_pbr_pack.py` | core unit | texel analyzer, lossless packaging, CLI, tests |
| `scripts/verify_redstone_pbr_pack.py`, `scripts/tests/test_verify_redstone_pbr_pack.py` | verifier unit | independent acceptance verifier |
| `renderer/docs/PBR-PACK-RENDERER-AUDIT.md` (+ targeted tests if a real gap is fixed) | renderer unit | consumption audit, flags, test evidence |
| `resourcepack/branding/*`, `tools/pbr_pack/preview.py`, `docs/PBR-RESOURCE-PACK.md` | branding/docs unit | icon, contact sheet, user guide |

## Shared schemas

### AI cache — `resourcepack/ai/material_proposals.json`

```json
{
  "schema": 1,
  "model": "gemini-3.1-flash-lite",
  "prompt_version": "material-taxonomy-v1",
  "generated_at": "2026-12-21T10:00:00Z",
  "source": {"minecraft_version": "26.4", "jar_sha256": "...", "block_png_count": 1322,
             "texture_names_sha256": "..."},
  "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0, "requests": 0},
  "textures": {
    "stone": {"profile": "stone_rough", "confidence": 0.98, "reason": "rough natural rock"}
  }
}
```

* Keys of `textures` are block names without `assets/minecraft/textures/block/` or `.png`
  (e.g. `acacia_door_bottom`). Values must name a profile in `profiles.PROFILE_ORDER`.
* Every block name in the 26.4 jar must be present. Extra/unknown names or unknown profiles are
  rejected by the builder.
* `generated_at`/usage are informational; the builder hashes only the canonical sorted mapping
  for its input digest. The cache is committed; `--no-network` / `--from-cache` operations never
  need an API key.
* Key lookup order: `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GOOGLE_GENAI_API_KEY`, then the DSH
  credential ref `refs.GOOGLE_API_KEY` in `~/.dsh/.credentials.yaml`. Never print, log, or commit
  the key. Do not read unrelated credential refs.

### Analyzer API (`tools/pbr_pack/analyzer.py`)

```python
@dataclass(frozen=True)
class MapResult:
    profile: str
    specular: bytes       # RGBA8, width*height*4, complete vertical strip (all animation frames)
    normal: bytes         # RGBA8, same layout
    frames: int
    stats: dict[str, float | int]   # JSON-safe per-texture measurements for the manifest

def analyze_texture(image: PIL.Image.Image, profile: Profile) -> MapResult
```

Required behavior:

* Preserve the full input dimensions. If `height > width` and `height % width == 0`, each
  `width x width` vertical frame is analyzed independently as a tile; the output is the full strip.
  (This applies to `water_still` 16x512, lava, fire, seaglass, lanterns, etc.)
* Per frame, tile with wrap-around boundaries (Minecraft block textures tile). Alpha-cutout pixels
  (`alpha == 0`) must not influence opaque normals/roughness/metal; their sidecar texels stay safe
  neutral/no-metal/no-emission (`_n` flat normal, AO=255, height=0; `_s` neutral roughness/F0, A=0).
  Partial alpha is treated as opaque for boundary purposes.
* Height proxy combines normalized luminance/form with local high-pass detail; it is deterministic
  from `(RGBA, Profile)` only. Normals: `n = normalize(-dH/du * strength, -dH/dv * strength, 1)`,
  encode `round(128 + n.xy * 127)` clamped 0..255; use periodic gradients/central differences.
  DirectX Y-down: +v is image down. The renderer's post-audit sign-aware default-cube T/B
  frame (derived from `FaceBakery.defaultFaceUV`) matches these axes on all six faces;
  non-axis/rotated custom UVs remain an explicit renderer approximation.
  No NaNs; Z reconstructed in shader is positive.
* `_n.B` AO: subtle cavity darkening from height below local mean, 255 = none. `_n.A` height:
  normalized 0..255. `_s.R`: inverse LabPBR smoothness of profile roughness with small per-texel
  variation from height/roughness; decode must land in `[0.04, 1.0]`. `_s.G`: dielectric
  `f0` via `dielectric_f0_to_green` or a LabPBR predefined metal ID for opaque pixels. Copper
  profile: saturated bright copper/orange pixels are metal id 234, green/brown patina is
  dielectric with `patina_roughness`. Emission is computed before metal: for `metal_copper_lit`
  every emissive texel is excluded from the copper metal mask, so lit cores stay dielectric
  (`emissive ∩ metal == 0` on all 10 measured lit copper fixtures). `rail` uses the
  `rail_steel` mask: only cool grey opaque steel pixels (HSV saturation < 0.18, value > 0.30)
  are iron id 230, while warm wooden ties and coloured accents stay dielectric (37.21%–51.28%
  opaque metal across the eight 26.4 rails). Other metal profiles apply the profile metal on
  all opaque pixels; `metal_iron` excludes wood/cobblestone composites (pistons, brewing
  stand, stonecutter body; `stonecutter_saw` stays `metal_iron`).
  `_s.B`: profiles declare at most one of `porosity` or `sss` (import-time assertion; never
  both). `material_blue(porosity, sss)` encodes porosity in 0..64 when SSS is zero and SSS in
  65..255 when positive; `fabric` and `porous` encode porosity, while `grass`, `snow`,
  `wax_slime`, `foliage`, `plant_flesh`, `ice`, `water`, `crystal`, `crystal_lit` and `sculk`
  encode SSS. `_s.A`: `emissive_to_alpha(profile
  strength * mask)`; 0 = none and must never be 255. Mask per mode: `all` = luminance-weighted
  (brighter emits more, still >0 for opaque), `bright`/`red`/`cyan` = thresholded color/luminance
  masks with smooth falloff, only bright relevant pixels emit. Preserve low-level variation so the
  map is not a single flat placeholder.
* `stats` are measured over the whole strip including neutral cutout texels; opaque-only
  ratios are recorded separately. They must include at least: `roughness_mean`, `roughness_min`, `roughness_max`,
  `metal_fraction`, `emissive_texels`, `emissive_max`, `normal_mean_abs_xy`, `height_mean`,
  `ao_mean` and `opaque_fraction`. Values JSON-safe (int/float).

### Optimizer API (`tools/pbr_pack/optimizer.py`)

* `encode_rgba_png(raw: bytes, width: int, height: int) -> bytes`: deterministic RGBA8 PNG. Verify
  decoded RGBA equals input exactly. Use Pillow level-9/optimized settings; do not quantize or
  alter channel values.
* `deterministic_zip(entries: Iterable[tuple[str, bytes]], ...) -> bytes` (or a write function):
  fixed order (sorted names), fixed timestamp `1980-01-01 00:00:00`, fixed permissions, per-entry
  choose method that yields smaller output (PNG base/sidecars typically STORED, text DEFLATED),
  no host paths/comments/extra fields. Atomic write when writing files.
* `sha256_hex(data: bytes) -> str`.

### Builder/CLI (`tools/pbr_pack/pack.py`, `scripts/redstone_pbr_pack.py`)

* Entrypoint: `python scripts/redstone_pbr_pack.py build [--jar PATH] [--ai-cache PATH]
  [--output PATH] [--manifest PATH] [--icon PATH] [--workers N]`.
  Defaults: auto-discover the 26.4 client jar (same order as `scripts/labpbr_test_pack.py`),
  `AI_CACHE_PATH`, `DEFAULT_PACK_PATH` (`dist/RedstonePBR-1.1.0.zip`), `DEFAULT_MANIFEST_PATH`,
  `PACK_ICON_PATH` (must exist when branding lands; tests pass a temp fixture icon).
* Pack contents:
  * `pack.mcmeta`: plain JSON with `pack.pack_format=104`, `pack.min_format=[104,0]`,
    `pack.max_format=[104,0]` and `pack.description=PACK_DESCRIPTION`. It must contain only the
    `pack` top-level key; the builder emits canonical bytes.
  * `pack.png`: icon bytes (not a vanilla texture; branding unit supplies valid 64x64 or 256x256 PNG).
  * every `assets/...` entry from the jar, byte-identical (exclude directories). Base entries from
    the jar are never transformed, and `assets/minecraft/atlases/blocks.json` is copied verbatim
    (456 bytes for the pinned 26.4 jar); no generated atlas definition is emitted.
    `.mcassetsroot` and non-minecraft namespaces are included.
  * `assets/minecraft/textures/labpbr/block/<name>_s.png` and `<name>_n.png` for every base block
    PNG; `assets/minecraft/textures/block/` contains only the jar's base block textures and no
    generated sidecars. Reject sidecar path collisions with any vanilla asset or another sidecar
    before writing output. The relocated tree is outside the `textures/block/` directory source,
    so the main loader resolves it without adding sprites to the vanilla blocks atlas.
  * `redstone_pbr/manifest.json` (schema 1 below); also write the same manifest bytes externally
    to the manifest path.
* Manifest required fields: `schema`, `pack` (`name`, `version`, `id`, `format`, `min_format`,
  `max_format`, `description`), `source_jar` (`filename`, `sha256`, `size_bytes`),
  `ai_cache` (`path` relative to repo, `sha256`, `model`, `prompt_version`, `mapped_textures`),
  `policy` (`vanilla_assets: "byte-identical"`, `vanilla_art: "byte-identical"`,
  `sidecar_layout: "relocated textures/labpbr/block (loader-preferred safe tree)"`,
  `pbr_standard: "LabPBR 1.3"`; exactly these four keys),
  `counts` (`vanilla_assets`, `vanilla_pngs`, `block_textures`, `specular_maps`, `normal_maps`,
  `relocated_sidecars`, `animated_strips`, `zip_entries`; exactly these eight keys),
  `profiles` (histogram), `textures` mapping name ->
  `{profile, width, height, frames, base_sha256, specular:{sha256,size_bytes,stats},
  normal:{sha256,size_bytes,stats}}`.
* Build result prints human summary: output path, bytes, sha256, asset/sidecar counts, profile
  histograms, elapsed. Provide `inspect --zip PATH` (read manifest/counts) and `verify --zip PATH
  [--jar PATH]` (built-in cross-check) returning non-zero on failure. Keep imports lazy enough that
  `python scripts/redstone_pbr_pack.py --help` works without Pillow/NumPy.
* Errors: clean stderr and exit code 2 (argparse also 2), no partial output left at final path.
* Unit tests use small synthetic jars/images and temp dirs; real-jar acceptance is run by lead.

## PBR quality bar

This is production content for the vanilla block set, not an extreme synthetic probe. It must
cover all 1322 textures with per-profile variation. Representative checks: stone/cobble gets deep
mortar/rock normals and rough dielectric; planks get directional grain and medium gloss; gold/iron
are true metals (G>=230), copper is partial metal/patina; glass/water/ice are smooth dielectrics;
glowstone/lava/sea lanterns emit substantially; torches/lanterns/furnace_on have localized emission
only; non-emissive vegetation/stone has `_s.A == 0` everywhere. Normals are never flat-placeholder
across all profiles, and no transparent texel emits or turns metal.

## Renderer shading extension — RedstonePBR 1.1.0

The path-tracer shader now consumes the previously metadata-only channels conservatively. It must
remain bit-neutral when sidecars are absent (defaults: AO=1, SSS=0, porosity=0, height=1):

* Decode `_s.B`: `B<=64/255` -> porosity `saturate(B*255/64)`; `B>64/255` -> SSS
  `saturate((B*255-65)/190)`. Invalid/unbound sidecars keep both at 0. Each profile encodes
  exactly one regime: `fabric` and `porous` now carry porosity, while `grass`, `snow`, `wax_slime`
  and other translucent profiles carry SSS (never both).
* Decode `_n.A` into height `A/255` when `_n` is valid.
* Porosity nudges roughness upward in `ApplyLabPbrTextures`:
  `roughness = saturate(roughness + 0.08 * porosity * (1 - roughness))` (keeps [0,1], zero when
  porosity=0).
* Material AO is `saturate(ao + 0.10 * height * (1.0 - ao))` when `_n` is valid, otherwise 1.
  Height only lets high points recover up to 10% of an existing cavity darkening; it never reduces
  AO when `ao=1` and never creates the systematic global darkening of the earlier draft. AO
  attenuates local block-light diffuse (AddDirect and primary NEE) and the primary **diffuse**
  indirect lobe only; it does not attenuate direct sun, indirect specular, or emission.
* SSS adds a bounded diffuse wrap only to sun direct diffuse:
  `wrap = 0.10 * saturate(sss)`, `ndlDiffuse = saturate((dot(N,L) + wrap) / (1 + wrap))`; specular
  still uses `saturate(dot(N,L))`. Shadowing still gates any sun contribution. SSS=0 equals the
  old `saturate(dot(N,L))` path.
* No new descriptors/ABI, no default flag changes, no change to vanilla albedo; CPU mirrors and
  shader-token tests pin these formulas. Normal mapping remains main's bounded 35% blend using
  `LabPbrFaceUVTangentBasis` with six sign-correct default-cube T/B axes and Gram-Schmidt projection
  for tilted normals; rotated/mirrored custom UVs remain approximate. No GPU/client execution is
  claimed. The main-branch runtime evidence in
  [`docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`](LABPBR-RELOCATED-SIDECARS-FIX-20261221.md)
  covers the relocated layout/loader with a calibrated candidate, not this final 1.1.0 archive.
