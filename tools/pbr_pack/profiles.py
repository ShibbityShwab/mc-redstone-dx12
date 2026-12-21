"""Shared contracts for the Redstone PBR resource-pack pipeline.

This module is the single source of truth for:
  * the fixed output/package identities used by the builder, verifier and docs;
  * the controlled material-profile taxonomy the AI classifier must use; and
  * the deterministic numeric prior (roughness, normal gain, dielectric F0,
    metal identity, emission mode, porosity/SSS, AO) that the texel analyzer
    turns into LabPBR 1.3 ``_s`` and ``_n`` maps.

The AI proposes a profile for each vanilla block texture.  It never writes pixels
and it never edits vanilla base colour.  The analyzer derives every texel of the
two sidecars deterministically from the vanilla pixels plus the chosen profile.

LabPBR 1.3 channel contract (linear data, never sRGB):
  _s.r  perceptual smoothness; roughness = clamp((1 - smoothness)^2, 0.04, 1)
  _s.g  0..229 dielectric F0 = (g/255)*0.08; 230..255 metal id (255 = custom,
        labPBR F0 = albedo)
  _s.b  0..64 porosity, 65..255 subsurface scattering
  _s.a  0..254 linear emissive; 255 = ignored/no emission sentinel
  _n.rg tangent-space normal XY in DirectX Y-down convention; Z reconstructed
  _n.b  material ambient occlusion (255 = none)
  _n.a  height (255 = top / neutral)
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Final

# ---------------------------------------------------------------------------
# Package identity / shared paths
# ---------------------------------------------------------------------------

PACK_NAME: Final = "RedstonePBR"
PACK_VERSION: Final = "1.1.0"
PACK_ID: Final = "redstone-pbr-vanilla-labpbr"
PACK_FILE_NAME: Final = f"{PACK_NAME}-{PACK_VERSION}.zip"

MINECRAFT_VERSION: Final = "26.4"
PACK_FORMAT: Final = 104
MIN_FORMAT: Final = (104, 0)
MAX_FORMAT: Final = (104, 0)
PACK_DESCRIPTION: Final = (
    "Redstone PBR 1.1.0 - untouched vanilla art with LabPBR 1.3 PBR maps for every "
    "block texture. Compact relocated sidecars, vanilla look, real depth; built for the "
    "Redstone DX12 renderer."
)

REPO_ROOT: Final = Path(__file__).resolve().parents[2]
DIST_DIR: Final = REPO_ROOT / "dist"
DEFAULT_PACK_PATH: Final = DIST_DIR / PACK_FILE_NAME
DEFAULT_MANIFEST_PATH: Final = DIST_DIR / f"{PACK_NAME}-{PACK_VERSION}.manifest.json"
DEFAULT_BUILD_DIR: Final = REPO_ROOT / ".tmp" / "pbr-pack-build"
BRANDING_DIR: Final = REPO_ROOT / "resourcepack" / "branding"
PACK_ICON_PATH: Final = BRANDING_DIR / "pack.png"
AI_CACHE_PATH: Final = REPO_ROOT / "resourcepack" / "ai" / "material_proposals.json"
AI_RECEIPT_PATH: Final = REPO_ROOT / "resourcepack" / "ai" / "generation_receipt.json"

VANILLA_ASSET_PREFIX: Final = "assets/"
BLOCK_TEXTURE_PREFIX: Final = "assets/minecraft/textures/block/"
BLOCK_TEXTURE_SUFFIX: Final = ".png"
RELOCATED_SIDECAR_PREFIX: Final = "assets/minecraft/textures/labpbr/block/"
SPECULAR_SUFFIX: Final = "_s.png"
NORMAL_SUFFIX: Final = "_n.png"

# LabPbrAtlasLoader prefers relocated sidecars at
# `assets/<namespace>/textures/labpbr/<sprite-path>_(s|n).png` and falls back to
# the legacy `textures/<sprite-path>_(s|n).png` tree.  This pack keeps every
# vanilla asset (including `assets/minecraft/atlases/blocks.json` and
# `pack.mcmeta`) byte-identical and writes generated maps only under
# RELOCATED_SIDECAR_PREFIX, so sidecars are never directory-scanned into the
# stitched blocks atlas.


MANIFEST_ENTRY: Final = "redstone_pbr/manifest.json"
MANIFEST_SCHEMA: Final = 1
AI_CACHE_SCHEMA: Final = 1
AI_PROMPT_VERSION: Final = "material-taxonomy-v1"


# ---------------------------------------------------------------------------
# LabPBR 1.3 encoding helpers (pure, shared by analyzer/tests/verifier)
# ---------------------------------------------------------------------------

SMOOTHNESS_MIN_ROUGHNESS: Final = 0.04
MAX_DIELECTRIC_F0: Final = 0.08

# Landed metal IDs from the LabPBR 1.2/1.3 predefined-metal table.  The Redstone
# path tracer treats every id >= 230 as a custom albedo-tinted metal; Iris and
# other compliant shader packs use the predefined ids for accurate F0/F82.
PREDEFINED_METAL_IDS: Final = {
    "iron": 230,
    "gold": 231,
    "aluminum": 232,
    "chrome": 233,
    "copper": 234,
    "lead": 235,
    "platinum": 236,
    "silver": 237,
    "custom": 255,
}


def clamp(value: float, lo: float, hi: float) -> float:
    """Clamp *value* to [lo, hi] (NaN maps to lo, matching the shader clamp)."""
    if value != value:  # NaN
        return lo
    return lo if value < lo else hi if value > hi else value


def roughness_to_smoothness(roughness: float) -> int:
    """Inverse of LabPBR's ``(1 - R/255)^2`` smoothness decode, clamped to 0..255."""
    r = clamp(roughness, 0.0, 1.0)
    return int(round(255.0 * (1.0 - (r ** 0.5))))


def smoothness_to_roughness(byte: int) -> float:
    """LabPBR 1.3 red-channel decode used by the renderer."""
    s = max(0, min(255, int(byte))) / 255.0
    return clamp((1.0 - s) ** 2, SMOOTHNESS_MIN_ROUGHNESS, 1.0)


def dielectric_f0_to_green(f0: float) -> int:
    """Encode a dielectric F0 in [0, 0.08) into the G channel's 0..229 range."""
    f = clamp(f0, 0.0, MAX_DIELECTRIC_F0)
    g = int(round((f / MAX_DIELECTRIC_F0) * 255.0))
    return max(0, min(229, g))


def green_to_dielectric_f0(byte: int) -> float:
    """LabPBR dielectric decode; metal ids (>=230) return 0.0."""
    g = max(0, min(255, int(byte)))
    return 0.0 if g >= 230 else (g / 255.0) * MAX_DIELECTRIC_F0


def porosity_to_blue(porosity: float) -> int:
    return int(round(clamp(porosity, 0.0, 1.0) * 64.0))


def sss_to_blue(sss: float) -> int:
    return 65 + int(round(clamp(sss, 0.0, 1.0) * 190.0))


def material_blue(porosity: float, sss: float) -> int:
    """LabPBR B channel: SSS takes precedence when positive."""
    if sss > 0.0:
        return sss_to_blue(sss)
    return porosity_to_blue(porosity)


def emissive_to_alpha(strength: float) -> int:
    """Encode emission without ever producing the reserved 255 sentinel."""
    return max(0, min(254, int(round(clamp(strength, 0.0, 1.0) * 255.0))))


# ---------------------------------------------------------------------------
# Controlled material taxonomy
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Profile:
    """Deterministic material prior proposed by AI and applied by the analyzer.

    ``base_roughness`` is a linear GGX roughness target; the analyzer converts
    it to LabPBR perceptual smoothness.  ``normal_strength`` is the slope gain
    applied to the normalized height proxy before normal quantization.
    ``micro_detail`` is the gain of high-pass (crevice/edge) detail relative to
    the normalized luminance form.  Values are tuning priors, not measured
    spectrophotometry; they are deliberately conservative so the vanilla pixel
    art reads as embossed materials rather than repainted textures.
    """

    id: str
    description: str
    base_roughness: float
    normal_strength: float
    micro_detail: float
    roughness_variation: float
    ao_strength: float
    f0: float = 0.04
    metal: str | None = None
    metal_mask: str = "opaque"  # opaque | copper_oxide | rail_steel
    emissive_strength: float = 0.0
    emission_mode: str = "none"  # none | all | bright | red | cyan
    porosity: float = 0.0
    sss: float = 0.0
    patina_roughness: float | None = None


# The descriptions are what the AI classifier reads.  Keep profiles mutually
# exclusive, concrete about typical Minecraft block names, and ordered from the
# most common terrain classes to specialized fixtures.
_RAW_PROFILES: tuple[Profile, ...] = (
    Profile(
        "stone_rough",
        "Rough natural or unpolished rock: stone, cobblestone, mossy cobblestone, andesite, "
        "diorite, granite, tuff, basalt side, netherrack, blackstone, end stone, bedrock, "
        "dripstone, pointed dripstone, ores in a rock host, and weathered stone variants.",
        0.82, 2.1, 0.95, 0.12, 0.52, porosity=0.35,
    ),
    Profile(
        "stone_smooth",
        "Cut, polished, manufactured or shallow-relief stone: smooth stone, polished andesite/"
        "diorite/granite/deepslate/blackstone, chiseled stone, quartz block, purpur, calcite, "
        "smooth basalt, polished tuff, lodestone, stonecutter base, grindstone stone.",
        0.52, 1.0, 0.55, 0.08, 0.28, porosity=0.14,
    ),
    Profile(
        "stone_granular",
        "Granular, sandy or soft compacted mineral: sand, red sand, sandstone and cut/red "
        "sandstone, gravel, clay, soul sand, soul soil, mud, packed mud, concrete powder, "
        "suspicious sand/gravel, powder snow (when predominantly white mineral grains).",
        0.9, 1.25, 0.8, 0.12, 0.35, porosity=0.42,
    ),
    Profile(
        "masonry",
        "Patterned masonry with recessed mortar/joints: bricks, stone bricks, mossy/cracked/"
        "chiseled stone bricks, mud bricks, nether bricks, red nether bricks, quartz bricks, "
        "deepslate bricks/tiles, tiled/end stone bricks, prismarine bricks, resin bricks, "
        "polished blackstone bricks, cut copper-like masonry patterns (copper uses metal).",
        0.76, 2.35, 0.8, 0.12, 0.6, porosity=0.35,
    ),
    Profile(
        "deepslate",
        "Dark layered slate/deepslate rock: deepslate, cobbled deepslate, polished deepslate, "
        "chiseled deepslate, reinforced deepslate, ancient debris slab/ore host, blackstone "
        "gilded/stone-like dark variants when not covered by metal or masonry.",
        0.74, 1.75, 1.0, 0.12, 0.46, porosity=0.18,
    ),
    Profile(
        "soil",
        "Loose or packed earth: dirt, coarse dirt, rooted dirt, grass_block_side (soil part), "
        "podzol_top/side, mycelium side, crimson/warped nylium, farmland, dirt_path, "
        "muddy_mangrove_roots, peat/soul soil, tilled soil.",
        0.94, 2.0, 0.95, 0.1, 0.5, porosity=0.5,
    ),
    Profile(
        "grass",
        "Living grassy or mossy ground cover: grass_block_top, grass_block_side_overlay, "
        "grass_block_snow top, moss_block, pale moss, moss carpet-like ground cover, "
        "snowy grass top, mycelium_top (soft living mat).",
        0.86, 1.3, 0.65, 0.1, 0.35, sss=0.35,
    ),
    Profile(
        "foliage",
        "Thin plant surfaces, usually with transparent cutout pixels: leaves, saplings, "
        "flowers, tall/short grass, ferns, crops, vines, hanging roots, lily pads, mushrooms, "
        "coral fans, dead bushes, seagrass, bamboo leaves, azalea leaves, wart blocks.",
        0.74, 1.35, 0.7, 0.12, 0.35, sss=0.55,
    ),
    Profile(
        "wood_planks",
        "Worked wood: planks, wooden doors/trapdoors, fences, gates, signs, hanging signs, "
        "shelves, barrel sides/tops, crafting table and cartography/fletching/smithing table "
        "wood faces, chests, bookshelf frames, composter, loom, note block, jukebox, beehive.",
        0.68, 1.75, 0.8, 0.12, 0.42, porosity=0.22,
    ),
    Profile(
        "wood_bark",
        "Rough outer tree bark and fibrous stems/logs: oak/spruce/birch/jungle/acacia/dark_oak/"
        "mangrove/cherry/pale_oak logs and wood, crimson/warped stems and hyphae, bamboo stalk, "
        "bamboo fence, hyphae tops, stripped bark tops only if bark remains.",
        0.88, 2.25, 0.95, 0.14, 0.55, porosity=0.36,
    ),
    Profile(
        "wood_smooth",
        "Stripped, smooth or polished wood: stripped logs/wood/stems/hyphae, smooth bamboo, "
        "bamboo mosaic/block sides, carved bamboo, smooth wooden panels and chiseled wood.",
        0.54, 1.15, 0.55, 0.08, 0.28, porosity=0.15,
    ),
    Profile(
        "fabric",
        "Woven or fibrous cloth: wool, carpets, banners, beds, dyed cloth, woven tapestries, "
        "hay bales when read as woven straw, target cloth, painting-like fabric, cobweb silk.",
        0.92, 1.45, 0.75, 0.12, 0.28, porosity=0.4,
    ),
    Profile(
        "metal_iron",
        "Clean iron/steel surfaces: iron_block, iron bars, chain, anvil, hopper, cauldron, "
        "iron door/trapdoor, heavy weighed pressure plates, stonecutter saw blade, and "
        "predominantly iron/steel machine housings. Do NOT use for wood/cobblestone "
        "composites (pistons, brewing stands, stonecutter body) or mixed rails.",
        0.28, 0.75, 0.5, 0.06, 0.22, metal="iron",
    ),
    Profile(
        "metal_gold",
        "Clean gold/brass/gold-toned metal surfaces: gold_block, bell, gilded accents only "
        "when the whole texture is predominantly metal, gold-like light fixtures.",
        0.22, 0.65, 0.45, 0.05, 0.2, metal="gold",
    ),
    Profile(
        "metal_copper",
        "Unlit copper family from bright orange metal to green patina: copper_block, cut/chiseled/"
        "copper, copper_grate, copper_door/trapdoor, copper bulb (unlit), exposed/weathered/"
        "oxidized copper, waxed copper faces, lightning_rod, copper signs/chains/bars. "
        "The analyzer treats bright copper as metal and green oxidation as rough dielectric. "
        "Lit copper fixtures (copper lanterns, lit copper bulbs) use metal_copper_lit instead.",
        0.32, 0.9, 0.6, 0.07, 0.28, metal="copper", metal_mask="copper_oxide",
        patina_roughness=0.84,
    ),
    Profile(
        "metal_copper_lit",
        "Lit copper fixtures: copper bulb texture variants with lit/glowing cores, and all "
        "copper lantern textures (copper, exposed, weathered, oxidized lanterns). Same copper/"
        "patina surface as metal_copper plus warm emission from the bright glowing core.",
        0.32, 0.9, 0.6, 0.07, 0.28, metal="copper", metal_mask="copper_oxide",
        emissive_strength=0.88, emission_mode="bright", patina_roughness=0.84,
    ),
    Profile(
        "metal_rough",
        "Raw, cast, alloy or heavily textured metal: raw_iron_block, raw_gold_block, "
        "raw_copper_block, netherite_block, ancient_debris metal, smithing table top metal, "
        "lodestone metal frame, iron/copper ore chunks when the whole face is metal-rich, "
        "minecart/rail metal bodies without transparent cutout.",
        0.56, 1.65, 0.8, 0.1, 0.45, metal="custom",
    ),
    Profile(
        "crystal",
        "Solid non-luminous crystalline blocks with internal facets: amethyst_block, "
        "budding_amethyst, calibrated_sculk_sensor_amethyst overlay, diamond_block, "
        "emerald_block, ice_crystal. Luminous amethyst cluster/buds use crystal_lit; "
        "beacon uses emitter_bright; quartz/prismarine building blocks use their stone profiles.",
        0.18, 1.4, 0.65, 0.05, 0.25, f0=0.055, sss=0.25,
    ),
    Profile(
        "crystal_lit",
        "Luminous crystal growths only: amethyst_cluster and small/medium/large amethyst buds. "
        "Glossy crystalline facets with bright purple highlights that emit localized light; "
        "the solid amethyst_block, budding_amethyst and diamond/emerald blocks use crystal.",
        0.18, 1.4, 0.65, 0.05, 0.25, f0=0.055, emissive_strength=0.78,
        emission_mode="bright", sss=0.25,
    ),
    Profile(
        "glass",
        "Clear, stained, tinted or patterned glass and glazing: glass, stained glass and panes, "
        "tinted glass, glass bottle-like transparent sheets, frosted glass, glass-like portal "
        "frames only when glassy and translucent.",
        0.06, 0.3, 0.4, 0.03, 0.1,
    ),
    Profile(
        "ice",
        "Frozen water and ice: ice, packed ice, blue ice, frosted ice, ice spikes/sheen, "
        "snowy ice patches, freeze variants (not plain white snow).",
        0.14, 1.0, 0.6, 0.06, 0.25, f0=0.03, sss=0.35,
    ),
    Profile(
        "snow",
        "White snow cover: snow, snow_block, powder snow, snow layers, snowy side/top overlays, "
        "snow-covered grass sides where snow dominates.",
        0.82, 1.35, 0.7, 0.08, 0.3, sss=0.3,
    ),
    Profile(
        "water",
        "Water textures only: water_still and water_flow animated strips, water overlay, "
        "bubble columns, underwater plants' water-only sheets if named water.",
        0.04, 0.75, 0.55, 0.02, 0.05, f0=0.02, sss=0.2,
    ),
    Profile(
        "lava",
        "Molten lava textures only: lava_still and lava_flow animated strips, where dark crust "
        "surrounds bright hot lava. Magma block's dark basalt with glowing seams uses emitter_glow.",
        0.42, 1.2, 0.75, 0.08, 0.25, emissive_strength=0.97, emission_mode="all",
    ),
    Profile(
        "emitter_bright",
        "Intrinsically luminous full-surface blocks where every opaque texel emits: glowstone, "
        "shroomlight, sea_lantern, ochre/verdant/pearlescent froglight, nether_portal, powered "
        "white-hot lightning_rod_on, beacon core, and glow_lichen (the lichen itself is the light).",
        0.6, 1.5, 0.75, 0.1, 0.35, emissive_strength=0.92, emission_mode="all",
    ),
    Profile(
        "emitter_glow",
        "Mostly ordinary fixtures with bright luminous cores/areas: torches and soul torches, "
        "lanterns and soul lanterns, candles and cakes with lit candles, campfires/fires, "
        "jack o lantern, active furnace/smoker/blast furnace fronts, redstone_lamp_on, "
        "end rod, beacon beam/core, sea pickle glowing tip, glow berries, respawn anchor, "
        "trial spawner active/ejecting cores, magma hot seams, sculk-like localized cyan cores. "
        "Do not use for lit candle bodies (use emitter_warm) or dim vault_top_ejecting faces.",
        0.58, 1.2, 0.65, 0.08, 0.3, emissive_strength=0.9, emission_mode="bright",
    ),
    Profile(
        "emitter_warm",
        "Soft warm everyday emitters whose whole small visible body glows rather than a hot "
        "core: every lit candle texture (candle_lit and all colored *_candle_lit variants). "
        "Uniform lower-strength emission is multiplied by the vanilla wax albedo so pale "
        "candles glow softly without thresholding the body; unlit candles stay wax_slime.",
        0.45, 1.0, 0.55, 0.06, 0.2, emissive_strength=0.55, emission_mode="all",
    ),
    Profile(
        "obsidian",
        "Dark volcanic glass/obsidian: obsidian, black concrete-like obsidian faces, "
        "crying obsidian bases (use crying_obsidian for the glowing tears variant), "
        "end portal frame obsidian parts.",
        0.38, 1.55, 0.8, 0.07, 0.35, f0=0.05, porosity=0.05,
    ),
    Profile(
        "crying_obsidian",
        "Crying obsidian variants only: dark obsidian with glowing purple/magenta tears; "
        "only the bright purple tears emit.",
        0.38, 1.55, 0.8, 0.07, 0.35, f0=0.05, emissive_strength=0.82, emission_mode="bright",
    ),
    Profile(
        "sculk",
        "Luminous sculk surfaces with cyan motes: sculk, sculk_vein, active sensor tendril, "
        "sensor side/top, catalyst sides/top/blooms, shrieker side and cyan inner shadows. "
        "Dark organic matter; only cyan/bright motes emit. Inactive tendrils and non-glowing "
        "undersides/top bone panels use plant_flesh or stone_rough.",
        0.82, 1.5, 0.75, 0.1, 0.4, sss=0.3, emissive_strength=0.78, emission_mode="cyan",
    ),
    Profile(
        "plant_flesh",
        "Dense plant/fungus tissue: pumpkin and melon sides/tops, cactus, dried_kelp_block, "
        "sugar_cane, chorus plant/fruit/flower, coral blocks, mushroom blocks, cocoa, bamboo "
        "block, twisting vines, thick stems. Thin cutout leaves/crops/kelp use foliage; woven "
        "hay uses fabric; bone, eggs and cake use stone/generic profiles.",
        0.78, 1.45, 0.7, 0.1, 0.38, sss=0.35,
    ),
    Profile(
        "wax_slime",
        "Glossy organic/wax/honey/slime/amber surfaces: honey_block, slime_block, wax/resin "
        "blocks, ambergris-like wax, shroomlight wax, glazed honeycomb-like smooth organics; "
        "not terracotta or glass.",
        0.24, 0.9, 0.5, 0.06, 0.22, sss=0.5,
    ),
    Profile(
        "redstone",
        "Only lit/active redstone components with bright red indicator pixels: lit redstone_torch, "
        "repeater_on, comparator_on, observer_back_on. Inert redstone_block, dust masks/lines/"
        "overlay, unlit lamp, unlit torch, unpowered repeater/comparator, observer_back and "
        "target rings are non-emissive (stone/textile/generic profiles).",
        0.62, 1.15, 0.65, 0.08, 0.3, emissive_strength=0.8, emission_mode="red",
    ),
    Profile(
        "concrete",
        "Smooth matte manufactured concrete: all concrete block colors, concrete_powder, "
        "hardened clay-like smooth color blocks, smooth terracotta-free plaster.",
        0.66, 0.75, 0.45, 0.06, 0.2, porosity=0.2,
    ),
    Profile(
        "terracotta",
        "Terracotta, glazed terracotta and pottery/ceramics: terracotta, glazed_terracotta, "
        "decorated_pot, flower_pot, brick-like ceramic clays, planter pots, ceramic tiles.",
        0.62, 1.15, 0.65, 0.08, 0.3, porosity=0.12,
    ),
    Profile(
        "rail",
        "Rail tracks on a transparent background: rail, rail_corner, powered_rail, "
        "activator_rail, detector_rail and their _on variants. Only cool grey steel rail pixels "
        "are iron metal (rail_steel mask); warm wood ties and red/gold powered accents remain "
        "dielectric, and transparent pixels stay neutral cutouts.",
        0.35, 0.9, 0.5, 0.05, 0.2, metal="iron", metal_mask="rail_steel",
    ),
    Profile(
        "porous",
        "Porous absorbent foam/sponge: sponge, wet_sponge, porous organic foam, dried kelp "
        "block when strongly pitted, honeycomb-like cavities.",
        0.95, 2.2, 0.9, 0.12, 0.55, porosity=0.65,
    ),
    Profile(
        "generic_decor",
        "Fallback for miscellaneous manufactured/decorative blocks not covered above: complex "
        "decorative block faces, machine panels, custom-looking props, potted plants, bells, "
        "utilities that do not fit another class. Use sparingly; default modest dielectric "
        "surface with no metal or emission.",
        0.7, 1.3, 0.65, 0.1, 0.32, porosity=0.1,
    ),
)

PROFILES: Final[dict[str, Profile]] = {p.id: p for p in _RAW_PROFILES}
PROFILE_ORDER: Final[tuple[str, ...]] = tuple(p.id for p in _RAW_PROFILES)

# Validate the taxonomy at import time so a typo can never silently leak into
# the AI prompt, analyzer tables, or generated pack.
assert len(PROFILE_ORDER) == len(set(PROFILE_ORDER)), "duplicate profile id"
for _p in _RAW_PROFILES:
    assert 0.04 <= _p.base_roughness <= 1.0, _p.id
    assert _p.normal_strength >= 0.0, _p.id
    assert _p.micro_detail >= 0.0, _p.id
    assert 0.0 <= _p.roughness_variation <= 0.5, _p.id
    assert 0.0 <= _p.ao_strength <= 1.0, _p.id
    assert 0.0 <= _p.f0 <= MAX_DIELECTRIC_F0, _p.id
    assert _p.metal is None or _p.metal in PREDEFINED_METAL_IDS, _p.id
    assert _p.metal_mask in ("opaque", "copper_oxide", "rail_steel"), _p.id
    assert 0.0 <= _p.emissive_strength <= 1.0, _p.id
    assert _p.emission_mode in ("none", "all", "bright", "red", "cyan"), _p.id
    assert 0.0 <= _p.porosity <= 1.0 and 0.0 <= _p.sss <= 1.0, _p.id
    assert not (_p.porosity > 0.0 and _p.sss > 0.0), _p.id
    assert _p.patina_roughness is None or 0.04 <= _p.patina_roughness <= 1.0, _p.id


def profile(id_or_none: str | None, default: str = "generic_decor") -> Profile:
    """Return the named profile, falling back to *default* for unknown ids."""
    return PROFILES.get(id_or_none or default, PROFILES[default])


def taxonomy_prompt_rows() -> list[dict[str, str]]:
    """Compact JSON-safe rows given to the AI classifier."""
    return [{"id": p.id, "description": p.description} for p in _RAW_PROFILES]


def profile_counts(assignments: dict[str, str]) -> dict[str, int]:
    """Stable profile histogram for a name->profile mapping."""
    counts = {pid: 0 for pid in PROFILE_ORDER}
    for pid in assignments.values():
        if pid in counts:
            counts[pid] += 1
    return counts
