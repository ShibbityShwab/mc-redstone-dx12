#!/usr/bin/env python3
"""Generator + offline validator for the two vanilla material showcase benchmarks.

Writes, next to this file:
    01_lumen_atrium.json   bright colonnade / glass / water / emissive / metal scene
    02_soul_forge.json     dark volcanic forge with lava, soul fire, furnaces and anvils

Run:
    python eval/scenarios/showcase/build_materials_scenes.py            # regenerate + self-check
    python eval/scenarios/showcase/build_materials_scenes.py --check    # validate existing files only
    python eval/scenarios/showcase/build_materials_scenes.py --jar PATH # override the MC 26.4 client jar

Nothing here launches Minecraft or touches a world. The optional --jar validation opens the
local vanilla 26.4 client jar (read-only) and checks every block id and every explicit block
state property against assets/minecraft/blockstates/*.json, and every fill volume against the
32768-block command limit. A small voxel simulation then replays the build commands and walks
every camera frame (default and worst-case warm-up/sample/fps/capture frame budgets) to prove
that the eye stays in air inside the arena and that the gaze is not immediately blocked.

Determinism: no RNG, stable ordering, sorted coordinate normalisation, fixed time per shot,
weather clear, and the same 26.4 gamerule spellings the bench entrypoint uses for its own
baseline (minecraft:advance_time / advance_weather / spawn_mobs). No redstone, no random-tick
blocks. pose = [x, y(feet), z, yaw, pitch]; the camera eye is at y + 1.62.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys
import zipfile
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
ATRIUM_PATH = HERE / "01_lumen_atrium.json"
FORGE_PATH = HERE / "02_soul_forge.json"

ATRIUM_REGION = (6172, 6228, 180, 205, 6172, 6228)  # x0,x1,y0,y1,z0,z1
FORGE_REGION = (6972, 7028, 180, 205, 6172, 6228)

FORCELOAD_RULES = [
    "gamerule minecraft:advance_time false",
    "gamerule minecraft:advance_weather false",
    "gamerule minecraft:spawn_mobs false",
    "difficulty peaceful",
    "weather clear",
]

FILL_LIMIT = 32768
EYE_HEIGHT = 1.62
KNOWN_ENTITIES = {"minecraft:armor_stand", "minecraft:item_frame"}
AIR = ("minecraft:air", "minecraft:cave_air", "minecraft:void_air")

# Keys Dx12BenchEntrypoint.loadPlan() actually reads on a scenario object. Anything else would
# be silently ignored by the loader, so the generator refuses to emit it.
ALLOWED_SCENARIO_KEYS = {
    "id", "pose", "motion", "motionDuringCapture", "uiProbe", "uiProbeKeep", "sun", "time",
    "samples", "capture", "warmup", "settle", "settleStable", "settleK", "settleEpsilon",
    "settleTimeoutFrames", "settleWallSec", "profile", "commands",
}
ALLOWED_TOP_KEYS = {"_comment", "pose", "settle", "profile", "scenarios"}


# --------------------------------------------------------------------------------------
# Command helpers
# --------------------------------------------------------------------------------------
def _blk(name: str) -> str:
    if "[" in name:
        head, rest = name.split("[", 1)
        return (head if head.startswith("minecraft:") else "minecraft:" + head) + "[" + rest
    return name if name.startswith("minecraft:") else "minecraft:" + name


def fill(x0, y0, z0, x1, y1, z1, block) -> str:
    xa, xb = sorted((int(x0), int(x1)))
    ya, yb = sorted((int(y0), int(y1)))
    za, zb = sorted((int(z0), int(z1)))
    return f"fill {xa} {ya} {za} {xb} {yb} {zb} {_blk(block)}"


def setb(x, y, z, block) -> str:
    return f"setblock {int(x)} {int(y)} {int(z)} {_blk(block)}"


def summon(entity, x, y, z, nbt=None) -> str:
    eid = entity if entity.startswith("minecraft:") else "minecraft:" + entity
    text = f"summon {eid} {x} {y} {z}"
    if nbt:
        text += " " + nbt
    return text


def _cleanup_region(region) -> list[str]:
    x0, x1, y0, y1, z0, z1 = region
    # Region is cleared in <=32768-block slabs: 57*10*57 = 32490, 57*10*57, 57*6*57 = 19494.
    return [
        fill(x0, y0, z0, x1, y0 + 9, z1, "minecraft:air"),
        fill(x0, y0 + 10, z0, x1, y0 + 19, z1, "minecraft:air"),
        fill(x0, y0 + 20, z0, x1, y1, z1, "minecraft:air"),
    ]


def _entity_cleanup(region) -> list[str]:
    """Remove only our own decorative entities inside the arena (re-run hygiene)."""
    x0, x1, _y0, _y1, z0, z1 = region
    dx, dy, dz = x1 - x0, 36, z1 - z0
    return [
        f"kill @e[type=minecraft:armor_stand,x={x0},y=170,z={z0},dx={dx},dy={dy},dz={dz}]",
        f"kill @e[type=minecraft:item_frame,x={x0},y=170,z={z0},dx={dx},dy={dy},dz={dz}]",
    ]


# --------------------------------------------------------------------------------------
# Lumen Atrium (6200, 6200)
# --------------------------------------------------------------------------------------
def build_atrium() -> list[str]:
    c: list[str] = []
    X0, X1, Y0, Y1, Z0, Z1 = ATRIUM_REGION

    # --- isolated arena: forceload, deterministic air reset, own entities only ---
    c.append("forceload add 6172 6172 6228 6228")
    c += _cleanup_region(ATRIUM_REGION)
    c += _entity_cleanup(ATRIUM_REGION)

    # --- floor substrate: y=180 deepslate, y=181 polished deepslate, y=182 visible floor ---
    c += [
        fill(X0, 180, Z0, X1, 180, Z1, "minecraft:deepslate"),
        fill(X0, 181, Z0, X1, 181, Z1, "minecraft:polished_deepslate"),
        fill(X0, 182, Z0, X1, 182, Z1, "minecraft:deepslate_tiles"),
    ]
    # nave: mirror-like smooth quartz flanked by gold inlay strips
    c += [
        fill(6194, 182, 6180, 6206, 182, 6220, "minecraft:smooth_quartz"),
        fill(6192, 182, 6180, 6193, 182, 6220, "minecraft:gold_block"),
        fill(6207, 182, 6180, 6208, 182, 6220, "minecraft:gold_block"),
    ]
    # side aisles: polished basalt with dark polished-deepslate-slab-like deepslate_tiles bands
    c += [
        fill(6177, 182, 6181, 6191, 182, 6221, "minecraft:polished_basalt"),
        fill(6209, 182, 6181, 6223, 182, 6221, "minecraft:polished_basalt"),
    ]
    for z in (6183, 6200, 6217):
        c += [
            fill(6177, 182, z, 6191, 182, z + 1, "minecraft:deepslate_tiles"),
            fill(6209, 182, z, 6223, 182, z + 1, "minecraft:deepslate_tiles"),
        ]
    # saturated matte inlays
    c += [
        fill(6178, 182, 6182, 6181, 182, 6185, "minecraft:red_concrete"),
        fill(6219, 182, 6182, 6222, 182, 6185, "minecraft:cyan_concrete"),
    ]
    # central medallion: polished blackstone, gold ring, lapis jewel
    c += [
        fill(6195, 182, 6193, 6205, 182, 6207, "minecraft:polished_blackstone"),
        fill(6198, 182, 6196, 6202, 182, 6204, "minecraft:gold_block"),
        fill(6199, 182, 6198, 6201, 182, 6202, "minecraft:lapis_block"),
    ]
    # flush, fully contained water channels lit from below by sea lanterns (y=181 glow, y=182 water)
    c += [
        fill(6184, 181, 6184, 6186, 181, 6214, "minecraft:sea_lantern"),
        fill(6184, 182, 6184, 6186, 182, 6214, "minecraft:water"),
        fill(6214, 181, 6184, 6216, 181, 6214, "minecraft:sea_lantern"),
        fill(6214, 182, 6184, 6216, 182, 6214, "minecraft:water"),
    ]

    # --- hall shell: walls x=6176/6224, z=6176/6224, y=180..199 ---
    c += [
        fill(6176, 180, 6176, 6176, 199, 6224, "minecraft:deepslate_tiles"),
        fill(6224, 180, 6176, 6224, 199, 6224, "minecraft:deepslate_tiles"),
        fill(6177, 180, 6176, 6223, 199, 6176, "minecraft:deepslate_tiles"),
        fill(6177, 180, 6224, 6223, 199, 6224, "minecraft:deepslate_tiles"),
    ]
    # wall base course (y=180..184) and continuous gold band (y=185); south wall stays plain
    c += [
        fill(6176, 180, 6176, 6176, 184, 6224, "minecraft:polished_deepslate"),
        fill(6224, 180, 6176, 6224, 184, 6224, "minecraft:polished_deepslate"),
        fill(6177, 180, 6176, 6223, 184, 6176, "minecraft:polished_deepslate"),
        fill(6176, 185, 6176, 6176, 185, 6224, "minecraft:gold_block"),
        fill(6224, 185, 6176, 6224, 185, 6224, "minecraft:gold_block"),
        fill(6177, 185, 6176, 6223, 185, 6176, "minecraft:gold_block"),
    ]
    # six stained-glass window bays, 10 wide x 8 tall, y=186..193 (open to cleared sky outside)
    for z0, mat in (
        (6184, "minecraft:red_stained_glass"),
        (6196, "minecraft:yellow_stained_glass"),
        (6208, "minecraft:cyan_stained_glass"),
    ):
        c.append(fill(6176, 186, z0, 6176, 193, z0 + 9, mat))
    for z0, mat in (
        (6184, "minecraft:magenta_stained_glass"),
        (6196, "minecraft:purple_stained_glass"),
        (6208, "minecraft:light_blue_stained_glass"),
    ):
        c.append(fill(6224, 186, z0, 6224, 193, z0 + 9, mat))

    # north wall: gold rose frame, concentric stained glass, lancets, translucent copper grates
    c += [
        fill(6191, 185, 6176, 6209, 195, 6176, "minecraft:gold_block"),
        fill(6193, 186, 6176, 6207, 194, 6176, "minecraft:blue_stained_glass"),
        fill(6195, 187, 6176, 6205, 193, 6176, "minecraft:magenta_stained_glass"),
        fill(6197, 188, 6176, 6203, 192, 6176, "minecraft:yellow_stained_glass"),
        fill(6199, 189, 6176, 6201, 191, 6176, "minecraft:orange_stained_glass"),
        fill(6181, 187, 6176, 6184, 193, 6176, "minecraft:red_stained_glass"),
        fill(6216, 187, 6176, 6219, 193, 6176, "minecraft:cyan_stained_glass"),
        fill(6178, 187, 6176, 6180, 193, 6176, "minecraft:copper_grate"),
        fill(6220, 187, 6176, 6222, 193, 6176, "minecraft:oxidized_copper_grate"),
    ]

    # --- colonnade: two continuous plinth rails (y=183), 12 shafts (y=184..192) ---
    c += [
        fill(6188, 183, 6183, 6191, 183, 6216, "minecraft:polished_blackstone"),
        fill(6208, 183, 6183, 6211, 183, 6216, "minecraft:polished_blackstone"),
    ]
    left = [
        ("quartz_pillar", 6184), ("gold_block", 6190), ("copper_block", 6196),
        ("oxidized_copper", 6202), ("prismarine_bricks", 6208), ("red_concrete", 6214),
    ]
    right = [
        ("deepslate_tiles", 6184), ("polished_basalt", 6190), ("amethyst_block", 6196),
        ("purpur_pillar", 6202), ("cyan_concrete", 6208), ("iron_block", 6214),
    ]
    for mat, z in left:
        c.append(fill(6189, 184, z, 6190, 192, z + 1, f"minecraft:{mat}"))
    for mat, z in right:
        c.append(fill(6209, 184, z, 6210, 192, z + 1, f"minecraft:{mat}"))
    # crystal growth on the west face of the amethyst column (x=6209..6210, z=6196..6197)
    c += [
        setb(6208, 186, 6196, "minecraft:amethyst_cluster[facing=west]"),
        setb(6208, 188, 6196, "minecraft:medium_amethyst_bud[facing=west]"),
        setb(6208, 191, 6197, "minecraft:large_amethyst_bud[facing=west]"),
    ]
    # coffered quartz entablature: capitals (y=193..194), architrave (y=195..196), two cross ribs
    c += [
        fill(6188, 193, 6183, 6191, 194, 6216, "minecraft:chiseled_quartz_block"),
        fill(6208, 193, 6183, 6211, 194, 6216, "minecraft:chiseled_quartz_block"),
        fill(6188, 195, 6183, 6191, 196, 6216, "minecraft:quartz_block"),
        fill(6208, 195, 6183, 6211, 196, 6216, "minecraft:quartz_block"),
        fill(6192, 195, 6190, 6207, 196, 6190, "minecraft:chiseled_quartz_block"),
        fill(6192, 195, 6206, 6207, 196, 6206, "minecraft:chiseled_quartz_block"),
    ]

    # --- two chandeliers hung from the roof on iron chains (z=6191 and z=6209) ---
    for z, tip in ((6191, "sea_lantern"), (6209, "ochre_froglight")):
        c.append(fill(6200, 194, z, 6200, 196, z, "minecraft:iron_chain[axis=y]"))
        c.append(fill(6198, 193, z, 6202, 193, z, f"minecraft:{tip}"))       # x arms
        c.append(fill(6200, 193, z - 2, 6200, 193, z + 2, f"minecraft:{tip}"))  # z arms
        c.append(fill(6199, 193, z - 1, 6201, 193, z + 1, "minecraft:shroomlight"))  # 3x3 core
        c.append(fill(6200, 193, z, 6200, 193, z, "minecraft:glowstone"))     # hot centre
        for dx, dz in ((-2, 0), (2, 0), (0, -2), (0, 2)):
            c.append(setb(6200 + dx, 192, z + dz, "minecraft:end_rod[facing=down]"))

    # --- roof: deepslate ceiling at y=197, glass skylight, tinted-glass spine, stepped glass vault ---
    c += [
        fill(6176, 197, 6176, 6224, 197, 6224, "minecraft:deepslate_tiles"),
        fill(6194, 197, 6182, 6206, 197, 6218, "minecraft:light_blue_stained_glass"),
        fill(6199, 197, 6184, 6201, 197, 6216, "minecraft:tinted_glass"),
    ]
    for k, (mat, half) in enumerate((
        ("light_blue_stained_glass", 9),
        ("cyan_stained_glass", 7),
        ("purple_stained_glass", 5),
        ("magenta_stained_glass", 3),
    )):
        y = 198 + k
        c.append(fill(6200 - half, y, 6184, 6200 + half, y, 6216, f"minecraft:{mat}"))

    # --- apse dais, altar, candles, campfires and luminous blocks ---
    c += [
        fill(6192, 183, 6179, 6208, 183, 6183, "minecraft:smooth_quartz"),
        fill(6196, 184, 6179, 6204, 184, 6181, "minecraft:chiseled_quartz_block"),
        fill(6198, 185, 6180, 6202, 185, 6181, "minecraft:gold_block"),
        setb(6196, 185, 6180, "minecraft:soul_campfire[lit=true]"),
        setb(6204, 185, 6180, "minecraft:soul_campfire[lit=true]"),
        setb(6193, 184, 6182, "minecraft:campfire[lit=true]"),
        setb(6207, 184, 6182, "minecraft:campfire[lit=true]"),
        setb(6192, 184, 6179, "minecraft:pearlescent_froglight"),
        setb(6208, 184, 6179, "minecraft:pearlescent_froglight"),
        fill(6190, 186, 6177, 6190, 193, 6177, "minecraft:ochre_froglight"),
        fill(6210, 186, 6177, 6210, 193, 6177, "minecraft:verdant_froglight"),
    ]
    candles = [
        (6197, 185, 6180, "white_candle[candles=4,lit=true]"),
        (6203, 185, 6180, "magenta_candle[candles=4,lit=true]"),
        (6196, 185, 6179, "red_candle[candles=2,lit=true]"),
        (6204, 185, 6179, "purple_candle[candles=3,lit=true]"),
        (6198, 186, 6180, "yellow_candle[candles=3,lit=true]"),
        (6200, 186, 6180, "orange_candle[candles=4,lit=true]"),
        (6202, 186, 6180, "light_blue_candle[candles=2,lit=true]"),
        (6204, 185, 6181, "pink_candle[candles=2,lit=true]"),
    ]
    for x, y, z, block in candles:
        c.append(setb(x, y, z, block))

    # --- decorations: banners, armor stands, item frames, block entities ---
    c += [
        setb(6192, 184, 6183, "minecraft:red_banner"),
        setb(6208, 184, 6183, "minecraft:cyan_banner"),
    ]
    guard_nbt = "{NoGravity:1b,Invulnerable:1b,ShowArms:1b,Rotation:[0f,0f]}"
    for x, y, z in (
        (6194.5, 184.0, 6180.5), (6206.5, 184.0, 6180.5),
        (6193.5, 183.0, 6202.5), (6207.5, 183.0, 6202.5),
    ):
        c.append(summon("minecraft:armor_stand", x, y, z, guard_nbt))
    for x in (6198.5, 6200.5, 6202.5):
        # 26.4 BlockAttachedEntity stores the supporting block as block_pos:[x,y,z] (the old
        # TileX/TileY/TileZ keys are gone); Facing:2b = north, attached to the rose glass at z=6176.
        c.append(summon("minecraft:item_frame", x, 190.0, 6177.03125,
                        f"{{Facing:2b,block_pos:[{int(x)},190,6176]}}"))
    c += [
        setb(6196, 183, 6189, "minecraft:enchanting_table"),
        setb(6190, 183, 6182, "minecraft:chest"),
        setb(6210, 183, 6182, "minecraft:barrel[facing=up]"),
        setb(6210, 183, 6179, "minecraft:potted_blue_orchid"),
        setb(6190, 183, 6179, "minecraft:lectern[facing=south]"),
    ]
    return c


# --------------------------------------------------------------------------------------
# Soul Forge (7000, 6200)
# --------------------------------------------------------------------------------------
def build_forge() -> list[str]:
    c: list[str] = []
    X0, X1, Y0, Y1, Z0, Z1 = FORGE_REGION

    # --- isolated arena: forceload, deterministic air reset, own entities only ---
    c.append("forceload add 6972 6172 7028 6228")
    c += _cleanup_region(FORGE_REGION)
    c += _entity_cleanup(FORGE_REGION)

    # --- floor substrate: blackstone, deepslate, polished blackstone bricks (visible y=182) ---
    c += [
        fill(X0, 180, Z0, X1, 180, Z1, "minecraft:blackstone"),
        fill(X0, 181, Z0, X1, 181, Z1, "minecraft:deepslate"),
        fill(X0, 182, Z0, X1, 182, Z1, "minecraft:polished_blackstone_bricks"),
    ]
    # side aisles: polished basalt with deepslate_tiles bands
    c += [
        fill(6978, 182, 6182, 6991, 182, 6221, "minecraft:polished_basalt"),
        fill(7009, 182, 6182, 7022, 182, 6221, "minecraft:polished_basalt"),
    ]
    for z in (6185, 6197, 6209):
        c += [
            fill(6978, 182, z, 6991, 182, z + 1, "minecraft:deepslate_tiles"),
            fill(7009, 182, z, 7022, 182, z + 1, "minecraft:deepslate_tiles"),
        ]
    # central aisle (z=6198..6221) with copper borders; processional dark floor
    c += [
        fill(6993, 182, 6198, 7007, 182, 6221, "minecraft:polished_blackstone"),
        fill(6992, 182, 6198, 6992, 182, 6221, "minecraft:cut_copper"),
        fill(7008, 182, 6198, 7008, 182, 6221, "minecraft:cut_copper"),
    ]
    # gilded blackstone strips flanking the pool apron + magma block tiles at the north corners
    c += [
        fill(6991, 182, 6185, 6993, 182, 6194, "minecraft:gilded_blackstone"),
        fill(7007, 182, 6185, 7009, 182, 6194, "minecraft:gilded_blackstone"),
        fill(6990, 182, 6183, 6991, 182, 6184, "minecraft:magma_block"),
        fill(7009, 182, 6183, 7010, 182, 6184, "minecraft:magma_block"),
    ]
    # two flush, contained side lava rills along the nave (y=182)
    c += [
        fill(6984, 182, 6190, 6985, 182, 6210, "minecraft:lava"),
        fill(7015, 182, 6190, 7016, 182, 6210, "minecraft:lava"),
    ]

    # --- hall shell: walls x=6976/7024, z=6176/6224, y=180..199 ---
    c += [
        fill(6976, 180, 6176, 6976, 199, 6224, "minecraft:deepslate_tiles"),
        fill(7024, 180, 6176, 7024, 199, 6224, "minecraft:deepslate_tiles"),
        fill(6977, 180, 6176, 7023, 199, 6176, "minecraft:deepslate_tiles"),
        fill(6977, 180, 6224, 7023, 199, 6224, "minecraft:deepslate_tiles"),
    ]
    # wall base course (blackstone) and gilded band (y=185); south wall stays plain
    c += [
        fill(6976, 180, 6176, 6976, 184, 6224, "minecraft:blackstone"),
        fill(7024, 180, 6176, 7024, 184, 6224, "minecraft:blackstone"),
        fill(6977, 180, 6176, 7023, 184, 6176, "minecraft:blackstone"),
        fill(6976, 185, 6176, 6976, 185, 6224, "minecraft:gilded_blackstone"),
        fill(7024, 185, 6176, 7024, 185, 6224, "minecraft:gilded_blackstone"),
        fill(6977, 185, 6176, 7023, 185, 6176, "minecraft:gilded_blackstone"),
    ]
    # six stained-glass window bays, 10 wide x 8 tall (y=186..193), open to cleared sky outside
    for z0, mat in (
        (6184, "minecraft:red_stained_glass"),
        (6196, "minecraft:orange_stained_glass"),
        (6208, "minecraft:yellow_stained_glass"),
    ):
        c.append(fill(6976, 186, z0, 6976, 193, z0 + 9, mat))
    for z0, mat in (
        (6184, "minecraft:purple_stained_glass"),
        (6196, "minecraft:magenta_stained_glass"),
        (6208, "minecraft:cyan_stained_glass"),
    ):
        c.append(fill(7024, 186, z0, 7024, 193, z0 + 9, mat))
    # opaque tinted-glass slits between the bays (light-blocking contrast to stained glass)
    c += [
        fill(6976, 186, 6194, 6976, 193, 6195, "minecraft:tinted_glass"),
        fill(7024, 186, 6194, 7024, 193, 6195, "minecraft:tinted_glass"),
    ]
    # north lancets flanking the monolith
    c += [
        fill(6985, 186, 6176, 6992, 194, 6176, "minecraft:red_stained_glass"),
        fill(7008, 186, 6176, 7015, 194, 6176, "minecraft:orange_stained_glass"),
    ]

    # --- lava monolith: stone fireplace body, chiseled cheeks, lintel, lava fall, pool, rim ---
    c += [
        fill(6994, 180, 6178, 7006, 196, 6181, "minecraft:polished_blackstone_bricks"),
        fill(6994, 184, 6182, 6996, 196, 6182, "minecraft:chiseled_polished_blackstone"),
        fill(7004, 184, 6182, 7006, 196, 6182, "minecraft:chiseled_polished_blackstone"),
        fill(6997, 195, 6182, 7003, 196, 6182, "minecraft:chiseled_polished_blackstone"),
        fill(6997, 184, 6182, 7003, 194, 6182, "minecraft:lava"),
        fill(6994, 182, 6182, 7006, 182, 6196, "minecraft:lava"),
        fill(6993, 183, 6182, 6993, 183, 6197, "minecraft:polished_blackstone_bricks"),
        fill(7007, 183, 6182, 7007, 183, 6197, "minecraft:polished_blackstone_bricks"),
        fill(6994, 183, 6197, 7006, 183, 6197, "minecraft:polished_blackstone_bricks"),
    ]
    # crying-obsidian pylons on the rim, framing the fall (2x2, y=183..194)
    c += [
        fill(6992, 183, 6182, 6993, 194, 6183, "minecraft:crying_obsidian"),
        fill(7007, 183, 6182, 7008, 194, 6183, "minecraft:crying_obsidian"),
    ]

    # --- four massive pillars (2x2 shafts on 4x4 bases, gilded band, blackstone side beams) ---
    pillars = [
        (6988, 6989, 6188, 6189), (7011, 7012, 6188, 6189),
        (6988, 6989, 6208, 6209), (7011, 7012, 6208, 6209),
    ]
    for x0, x1, z0, z1 in pillars:
        c.append(fill(x0 - 1, 183, z0 - 1, x1 + 1, 184, z1 + 1, "minecraft:chiseled_polished_blackstone"))
        c.append(fill(x0, 185, z0, x1, 194, z1, "minecraft:polished_blackstone_bricks"))
        c.append(fill(x0, 189, z0, x1, 190, z1, "minecraft:gilded_blackstone"))
    c += [
        fill(6987, 195, 6187, 6990, 196, 6210, "minecraft:blackstone"),
        fill(7010, 195, 6187, 7013, 196, 6210, "minecraft:blackstone"),
    ]
    # three cross beams (y=195..196) with emissive light strips on their undersides (y=195)
    for z, mat in ((6190, "shroomlight"), (6200, "ochre_froglight"), (6210, "shroomlight")):
        c.append(fill(6991, 195, z, 7009, 196, z, "minecraft:polished_blackstone"))
        c.append(fill(6998, 195, z, 7002, 195, z, f"minecraft:{mat}"))
    # six hanging pendants: iron chains (y=191..194) + soul lanterns west / warm lanterns east (y=190)
    for z in (6190, 6200, 6210):
        for x, lamp in ((6994, "soul_lantern"), (7006, "lantern")):
            c.append(fill(x, 191, z, x, 194, z, "minecraft:iron_chain[axis=y]"))
            c.append(setb(x, 190, z, f"minecraft:{lamp}[hanging=true]"))

    # --- east furnace bank: 3-wide pedestal, alternating furnace types facing west, glow accents ---
    c.append(fill(7020, 183, 6184, 7022, 183, 6216, "minecraft:polished_blackstone_bricks"))
    for z0, z1, mat in (
        (6184, 6189, "furnace"), (6190, 6195, "blast_furnace"), (6196, 6201, "smoker"),
        (6202, 6207, "furnace"), (6208, 6213, "blast_furnace"), (6214, 6216, "smoker"),
    ):
        c.append(fill(7021, 184, z0, 7021, 184, z1, f"minecraft:{mat}[facing=west]"))
    c += [
        setb(7020, 184, 6186, "minecraft:ochre_froglight"),
        setb(7020, 184, 6201, "minecraft:ochre_froglight"),
        setb(7020, 184, 6216, "minecraft:copper_bulb[lit=true]"),
    ]

    # --- west soul-fire bench: 1x25 polished pedestal (y=183) + five soul campfires (y=184) ---
    c.append(fill(6982, 183, 6190, 6982, 183, 6214, "minecraft:polished_blackstone_bricks"))
    for z in (6190, 6196, 6202, 6208, 6214):
        c.append(setb(6982, 184, z, "minecraft:soul_campfire[lit=true]"))
    # two more soul campfires on pedestals at the north corners of the pool apron
    for x, z in ((6990, 6184), (7010, 6184)):
        c.append(setb(x, 183, z, "minecraft:polished_blackstone_bricks"))
        c.append(setb(x, 184, z, "minecraft:soul_campfire[lit=true]"))

    # --- anvils: central pedestal piece plus three at the west work area ---
    c += [
        setb(7000, 183, 6205, "minecraft:polished_blackstone_bricks"),
        setb(7000, 184, 6205, "minecraft:anvil[facing=south]"),
        setb(6986, 183, 6196, "minecraft:anvil[facing=north]"),
        setb(6986, 183, 6200, "minecraft:chipped_anvil[facing=east]"),
        setb(6990, 183, 6202, "minecraft:damaged_anvil[facing=south]"),
    ]
    # --- work props, block entities, banners, skulls ---
    c += [
        setb(6986, 183, 6204, "minecraft:smithing_table"),
        setb(6986, 183, 6206, "minecraft:stonecutter[facing=east]"),
        setb(6988, 183, 6216, "minecraft:chest"),
        setb(7018, 183, 6184, "minecraft:barrel[facing=up]"),
        setb(6993, 183, 6216, "minecraft:skeleton_skull"),
        setb(7007, 183, 6216, "minecraft:wither_skeleton_skull"),
        setb(6989, 183, 6184, "minecraft:red_banner"),
        setb(7011, 183, 6184, "minecraft:orange_banner"),
        setb(6986, 183, 6184, "minecraft:chiseled_polished_blackstone"),
        setb(6986, 184, 6184, "minecraft:soul_lantern"),
        setb(7014, 183, 6184, "minecraft:chiseled_polished_blackstone"),
        setb(7014, 184, 6184, "minecraft:soul_lantern"),
    ]

    # --- roof: dark ceiling y=197 with a central iron-bar smoke vent (sky/particle hole) ---
    c += [
        fill(6976, 197, 6176, 7024, 197, 6224, "minecraft:deepslate_tiles"),
        fill(6997, 197, 6190, 7003, 197, 6202, "minecraft:iron_bars"),
    ]
    return c


# --------------------------------------------------------------------------------------
# Scenario plans
# --------------------------------------------------------------------------------------
@dataclass
class Shot:
    id: str
    time: int
    pose: tuple[float, float, float, float, float]
    warmup: int = 120
    motion: dict[str, float] | None = None
    motion_during_capture: bool = False
    note: str = ""


ATRIUM_SHOTS = [
    Shot("atrium-hero-colonnade", 6000, (6200.5, 188.0, 6220.5, 180.0, 4.0), 120,
         note="wide static hero: nave centreline looking north down the full colonnade to the rose window"),
    Shot("atrium-reflection-closeup", 10000, (6204.4, 183.65, 6194.5, 78.0, 22.0), 120,
         note="low static close-up across smooth quartz / gold inlay / polished blackstone medallion toward the west water channel and copper column"),
    Shot("atrium-pan-flythrough", 6000, (6200.5, 187.2, 6216.5, 170.0, 3.0), 180,
         motion={"yawDegPerFrame": -0.09, "dzPerFrame": -0.012}, motion_during_capture=True,
         note="moving pan + forward drift down the nave; still inside air for the worst-case fps/capture frame budget"),
    Shot("atrium-glass-vault", 9000, (6200.5, 185.4, 6202.5, 180.0, -30.0), 120,
         note="static upward shot: chandelier end rods against the stained-glass roof, tinted-glass spine and sky"),
    Shot("atrium-ember-apse", 12000, (6200.5, 185.0, 6193.5, 180.0, 5.0), 120,
         note="static low-pitch glow shot: candles, soul/normal campfires, froglights, frosted rose window at sunset"),
]

FORGE_SHOTS = [
    Shot("forge-hero-lava", 12100, (7000.5, 186.5, 6220.5, 180.0, 2.0), 240,
         note="wide static hero: nave centreline looking north to the lava fall, pool, pillars and hanging lanterns; 240-frame warmup lets the newly placed lava fall finish flowing before capture"),
    Shot("forge-pool-closeup", 12100, (7000.5, 184.6, 6200.5, 180.0, 12.0), 120,
         note="static low close-up across the lava pool to the falling lava curtain and crying-obsidian pylons"),
    Shot("forge-pan-smelters", 12100, (7000.5, 186.0, 6212.5, 200.0, 3.0), 180,
         motion={"yawDegPerFrame": 0.10, "dzPerFrame": -0.012}, motion_during_capture=True,
         note="moving pan from the north-east apse across the east pillar to the furnace bank with slow forward drift"),
    Shot("forge-crane-soulrise", 12100, (7003.5, 183.0, 6209.5, 205.0, 12.0), 180,
         motion={"yawDegPerFrame": 0.07, "pitchDegPerFrame": -0.07, "dyPerFrame": 0.008},
         motion_during_capture=False,
         note="rising crane shot east of the central anvil (dy +0.008/frame) with yaw/pitch drift toward the furnace bank and smoke-filled vault"),
    Shot("forge-soul-anvil-closeup", 12100, (6995.5, 184.6, 6201.5, 86.0, 5.0), 120,
         note="static close-up west across the rim to soul campfires on the blackstone bench with anvils and soul lanterns"),
]

ATRIUM_COMMENT = (
    "LUMEN ATRIUM - vanilla MC 26.4 material/light showcase in an isolated sky-build arena centred on "
    "(6200, 185, 6200). Writes are confined to x 6172..6228, y 180..205, z 6172..6228 (radius <= 28 per "
    "axis around 6200, 6200). Scenario 1 is self-contained: forceload 6172 6172 6228 6228, three air-reset "
    "fills, kill of only our own armor_stand/item_frame entities inside the box, then layered fills and "
    "setblocks building the colonnade, water channels, stained glass, skylight/vault, chandeliers, dais, "
    "altar, emissives, banners and block entities. Scenarios 2-5 are camera/time only and reuse the arena. "
    "No profile block on purpose: the evaluation suite launch overrides own every renderer knob. "
    "SHOTS: (1) atrium-hero-colonnade static wide from the south entrance looking north down the full "
    "colonnade to the rose window; (2) atrium-reflection-closeup low static close-up on smooth quartz/gold "
    "inlay/polished blackstone with the sea-lantern-lit water channel and copper column; (3) "
    "atrium-pan-flythrough moving yaw pan (-0.09 deg/frame) with forward drift (-0.012 blocks/frame), "
    "captured during motion; (4) atrium-glass-vault static upward shot of chandelier end rods against the "
    "stained-glass roof, tinted-glass spine and sky; (5) atrium-ember-apse static glow close-up of "
    "candles, soul/normal campfires, three froglights and the sunset-lit rose window. "
    "BUG SURFACES: emissive atlas/LabPBR _s alpha and primary emission from glowstone, shroomlight, sea "
    "lanterns, three froglights, end rods, eight coloured candles, campfires and soul campfires directly "
    "beside neutral stone (emissive-only bleed, additive lift, atlas alpha misreads); HDR clipping and "
    "NRC additive black lift where several emitters stack over gold and smooth quartz in shots 1-5; "
    "coloured-metal F0 guide through gold_block, copper_block, oxidized_copper, iron_block and lapis/gold "
    "floors against dielectric quartz, prismarine, purpur, concrete and deepslate columns; RR/NRC ghosting "
    "and reprojection in the moving pan where bright end rods/chandeliers cross the stained-glass vault and "
    "the gold/lapis medallion; water mask and caustics/SSR on the two sea-lantern-lit water channels and "
    "the polished floor/inlays; glass translucency, tinted-glass sky occlusion and cutout alpha in the "
    "stained-glass windows and roof, copper_grate/oxidized_copper_grate panels, tinted_glass spine, glass "
    "vault, amethyst clusters and empty item frames; shadow acne / light leaks on quartz plinths, the dais "
    "and column bases under stacked emitters; sky holes through the skylight and grates. "
    "DETERMINISM: fixed poses and per-frame motion, fixed time set per shot (6000/10000/6000/9000/12000), "
    "weather clear, advance_time/advance_weather/spawn_mobs frozen with the same 26.4 gamerule names the "
    "bench entrypoint baseline uses, no redstone, no random-tick blocks, no mob spawning; kill selectors "
    "are limited to our own entity types inside the arena box. pose = [x, y(feet), z, yaw, pitch]; the "
    "camera eye is at y + 1.62 and every frame of every motion path (default and worst-case fps/capture "
    "budgets) was checked in air by build_materials_scenes.py. Vanilla blocks only; no resource pack is "
    "required (LabPBR sidecar-specific defects need a pack; without one the block-average fallback is the "
    "reference, while the emissive/glass/metal/water/shadow surfaces above remain valid)."
)

FORGE_COMMENT = (
    "SOUL FORGE - vanilla MC 26.4 dark volcanic interior showcase in an isolated sky-build arena centred "
    "on (7000, 185, 6200). Writes are confined to x 6972..7028, y 180..205, z 6172..6228 (radius <= 28 per "
    "axis around 7000, 6200). Scenario 1 is self-contained: forceload 6972 6172 7028 6228, three air-reset "
    "fills, kill of only our own armor_stand/item_frame entities inside the box, then layered fills and "
    "setblocks building the blackstone/deepslate hall, lava-fall monolith with a contained 13x15 pool and "
    "two contained lava rills, crying-obsidian pylons, four pillars, furnace/blast-furnace/smoker bank, "
    "soul campfire bench, anvils, chains and hanging lanterns, glass windows, block entities and the "
    "iron-bar smoke vent. Scenarios 2-5 are camera/time only and reuse the arena. No profile block on "
    "purpose: the evaluation suite launch overrides own every renderer knob. "
    "SHOTS: (1) forge-hero-lava static wide from the south end looking north at the lava fall, pool, "
    "pillars and pendant lanterns; (2) forge-pool-closeup low static close-up across the lava pool to the "
    "falling lava curtain and pylons; (3) forge-pan-smelters moving yaw pan (+0.10 deg/frame) with forward "
    "drift (-0.012 blocks/frame) from the apse across the east pillar to the furnace bank, captured during "
    "motion; (4) forge-crane-soulrise rising crane shot (dy +0.008/frame, yaw +0.07, pitch -0.07 per frame) "
    "toward the smoke-filled vault; (5) forge-soul-anvil-closeup static close-up west across the rim to "
    "soul campfires on the bench with anvils, soul lanterns and soul-fire particles. "
    "BUG SURFACES: fire/smoke/flame particle sorting, soft-particle depth and translucency against dark "
    "walls, bars and lava; emissive/LabPBR alpha and additive HDR clipping where seven soul campfires, "
    "shroomlight strips, ochre froglights, a copper bulb, magma blocks and the lava pool stack in one view "
    "(shots 1-5); orange lava bounce versus cyan soul-lantern/crying-obsidian light on blackstone; "
    "coloured-metal F0 guide with cut_copper strips, copper_bulb, iron chains, iron bars and iron_block "
    "accents among dielectric blackstone/deepslate/basalt; RR/NRC ghosting and reprojection in the moving "
    "pan and crane where lantern glows pass the pillars and glass; shadows/acne/leaks through the "
    "stained-glass and tinted-glass slits, the iron-bar vent and the lava fall's contained edges "
    "(possible light through thin rim seams or the vent bars); wetness/caustics not present here (no "
    "water) - reflections are the floor's polished blackstone/copper and lava emissive. "
    "DETERMINISM: fixed poses and per-frame motion, fixed time set 12100 for every shot, weather clear, "
    "advance_time/advance_weather/spawn_mobs frozen with the same 26.4 gamerule names the bench entrypoint "
    "baseline uses, no redstone, no random-tick blocks, no mob spawning; kill selectors are limited to our "
    "own entity types inside the arena box. Lava flow is confined by solid boundaries; campfires are "
    "placed lit=true and no flammable blocks sit next to lava. pose = [x, y(feet), z, yaw, pitch]; the "
    "camera eye is at y + 1.62 and every frame of every motion path (default and worst-case fps/capture "
    "budgets) was checked in air by build_materials_scenes.py. Vanilla blocks only; no resource pack is "
    "required (LabPBR sidecar-specific defects need a pack; without one the block-average fallback is the "
    "reference)."
)


def make_document(comment: str, shots: list[Shot], build: list[str]) -> dict:
    scenarios = []
    for index, shot in enumerate(shots):
        commands = list(FORCELOAD_RULES)
        if index == 0:
            commands += build
        entry: dict = {
            "id": shot.id,
            "time": shot.time,
            "pose": list(shot.pose),
            "samples": 1,
            "warmup": shot.warmup,
            "settle": "built",
            "capture": True,
        }
        if shot.motion:
            entry["motion"] = dict(shot.motion)
            if shot.motion_during_capture:
                entry["motionDuringCapture"] = True
        entry["commands"] = commands
        scenarios.append(entry)
    return {"_comment": comment, "pose": list(shots[0].pose), "scenarios": scenarios}


def atrium_document() -> dict:
    return make_document(ATRIUM_COMMENT, ATRIUM_SHOTS, build_atrium())


def forge_document() -> dict:
    return make_document(FORGE_COMMENT, FORGE_SHOTS, build_forge())


# --------------------------------------------------------------------------------------
# Offline validation
# --------------------------------------------------------------------------------------
FILL_RE = re.compile(
    r"^fill (-?\d+) (-?\d+) (-?\d+) (-?\d+) (-?\d+) (-?\d+) (minecraft:[a-z0-9_]+(?:\[[^\]]+\])?)$"
)
SET_RE = re.compile(r"^setblock (-?\d+) (-?\d+) (-?\d+) (minecraft:[a-z0-9_]+(?:\[[^\]]+\])?)$")
SUMMON_RE = re.compile(
    r"^summon (minecraft:[a-z0-9_]+) (-?\d+(?:\.\d+)?) (-?\d+(?:\.\d+)?) (-?\d+(?:\.\d+)?)( \{.*\})?$"
)
FORCELOAD_RE = re.compile(r"^forceload add (-?\d+) (-?\d+) (-?\d+) (-?\d+)$")
ALLOWED_SIMPLE = (
    re.compile(r"^gamerule minecraft:(advance_time|advance_weather|spawn_mobs) (true|false)$"),
    re.compile(r"^weather (clear|rain|thunder)$"),
    re.compile(r"^difficulty (peaceful|easy|normal|hard)$"),
    re.compile(r"^time set \d+$"),
)
BLOCK_RE = re.compile(r"^(minecraft:[a-z0-9_]+)(?:\[([^\]]*)\])?$")
KILL_RE = re.compile(r"^kill @e\[type=(minecraft:[a-z0-9_]+),x=-?\d+,y=-?\d+,z=-?\d+,dx=\d+,dy=\d+,dz=\d+\]$")


def default_jar() -> Path | None:
    appdata = os.environ.get("APPDATA")
    candidates = []
    if appdata:
        candidates.append(Path(appdata) / "PrismLauncher/libraries/com/mojang/minecraft/26.4/minecraft-26.4-client.jar")
    candidates.append(Path.home() / "AppData/Roaming/PrismLauncher/libraries/com/mojang/minecraft/26.4/minecraft-26.4-client.jar")
    for path in candidates:
        if path.is_file():
            return path
    return None


def load_blockstates(jar_path: Path) -> tuple[set[str], dict[str, dict[str, set[str]]]]:
    """Return (block names, {block: {property: {legal values}}}) from the vanilla client jar."""
    names: set[str] = set()
    props: dict[str, dict[str, set[str]]] = {}
    with zipfile.ZipFile(jar_path) as zf:
        for info in zf.infolist():
            full = info.filename
            if not (full.startswith("assets/minecraft/blockstates/") and full.endswith(".json")):
                continue
            name = full.rsplit("/", 1)[1][: -len(".json")]
            names.add(name)
            data = json.loads(zf.read(full).decode("utf-8"))
            values: dict[str, set[str]] = {}

            def add_key(key: str) -> None:
                for part in key.split(","):
                    if "=" in part:
                        prop, val = part.split("=", 1)
                        values.setdefault(prop.strip(), set()).add(val.strip())

            for key in (data.get("variants") or {}):
                add_key(key)
            for case in (data.get("multipart") or []):
                when = case.get("when") or {}
                for prop, val in when.items():
                    if isinstance(val, str):
                        values.setdefault(prop, set()).add(val)
                    elif isinstance(val, list):
                        for item in val:
                            if isinstance(item, dict):
                                for prop2, val2 in item.items():
                                    if isinstance(val2, str):
                                        values.setdefault(prop2, set()).add(val2)
            props[name] = values
    return names, props


def check_block(block: str, names, props, errors: list[str], where: str) -> None:
    m = BLOCK_RE.match(block)
    if not m:
        errors.append(f"{where}: malformed block reference {block!r}")
        return
    full, state = m.group(1), m.group(2)
    name = full[len("minecraft:"):]
    if names is not None:
        if name not in names:
            errors.append(f"{where}: unknown 26.4 block id {block!r}")
            return
        if state is not None:
            known = props.get(name, {})
            for part in state.split(","):
                if "=" not in part:
                    errors.append(f"{where}: malformed state {part!r} in {block!r}")
                    continue
                prop, val = part.split("=", 1)
                if prop not in known:
                    errors.append(f"{where}: block {name} has no state property {prop!r} (known: {sorted(known)})")
                elif val not in known[prop]:
                    errors.append(f"{where}: {name}[{prop}={val}] not legal (legal: {sorted(known[prop])})")


def _in_region(x, y, z, region) -> bool:
    x0, x1, y0, y1, z0, z1 = region
    return x0 <= x <= x1 and y0 <= y <= y1 and z0 <= z <= z1


def validate_document(
    doc: dict,
    *,
    label: str,
    region: tuple[int, int, int, int, int, int],
    names=None,
    props=None,
) -> dict:
    """Validate schema, commands, voxel geometry, camera clearance. Returns statistics."""
    errors: list[str] = []
    stats: dict = {"label": label, "errors": errors, "shots": []}
    if not isinstance(doc, dict):
        errors.append(f"{label}: top level is not an object")
        return stats
    extra = set(doc) - ALLOWED_TOP_KEYS
    if extra:
        errors.append(f"{label}: unexpected top-level keys {sorted(extra)}")
    for key in ("_comment", "pose", "scenarios"):
        if key not in doc:
            errors.append(f"{label}: missing top-level {key!r}")
    comment = doc.get("_comment")
    if not isinstance(comment, str) or len(comment) < 80:
        errors.append(f"{label}: _comment must be a descriptive string")
    if "profile" in doc:
        errors.append(f"{label}: top-level profile block is forbidden (suite overrides own renderer knobs)")
    shots = doc.get("scenarios")
    if not isinstance(shots, list) or not shots:
        errors.append(f"{label}: scenarios must be a non-empty list")
        return stats
    if len({s.get("id") for s in shots}) != len(shots):
        errors.append(f"{label}: scenario ids are not unique")

    grid: dict[tuple[int, int, int], str] = {}
    total_fill_blocks = 0
    total_fill_commands = 0
    total_setblocks = 0
    total_summons = 0

    for index, shot in enumerate(shots):
        where = f"{label}[{index}:{shot.get('id')}]"
        if not isinstance(shot, dict):
            errors.append(f"{where}: scenario is not an object")
            continue
        if set(shot) - ALLOWED_SCENARIO_KEYS:
            errors.append(f"{where}: keys the bench loader would ignore: {sorted(set(shot) - ALLOWED_SCENARIO_KEYS)}")
        if "profile" in shot:
            errors.append(f"{where}: per-scenario profile block is forbidden")
        sid = shot.get("id")
        if not isinstance(sid, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{2,47}", sid):
            errors.append(f"{where}: id must be a short lowercase slug")
        pose = shot.get("pose")
        if not (isinstance(pose, list) and len(pose) == 5 and all(isinstance(v, (int, float)) for v in pose)):
            errors.append(f"{where}: pose must be [x,y,z,yaw,pitch]")
            continue
        t = shot.get("time")
        if not isinstance(t, int) or not 0 <= t < 24000:
            errors.append(f"{where}: time must be an int in [0,24000)")
        for key, lo, hi in (("warmup", 30, 600), ("samples", 1, 8)):
            val = shot.get(key)
            if not isinstance(val, int) or not lo <= val <= hi:
                errors.append(f"{where}: {key} must be an int in [{lo},{hi}]")
        if shot.get("settle") != "built":
            errors.append(f"{where}: settle must be 'built' (no RT settle-state dependence)")
        if shot.get("capture") is not True:
            errors.append(f"{where}: capture must be true")
        motion = shot.get("motion")
        if motion is not None:
            if not isinstance(motion, dict) or not motion:
                errors.append(f"{where}: motion must be a non-empty object")
                motion = None
            else:
                allowed_motion = {"yawDegPerFrame", "pitchDegPerFrame", "dxPerFrame", "dyPerFrame", "dzPerFrame"}
                if set(motion) - allowed_motion:
                    errors.append(f"{where}: unknown motion keys {sorted(set(motion) - allowed_motion)}")
                for k, v in motion.items():
                    if not isinstance(v, (int, float)) or abs(v) > 2.0:
                        errors.append(f"{where}: motion {k}={v!r} must be a small number")
        if "motionDuringCapture" in shot and motion is None:
            errors.append(f"{where}: motionDuringCapture without motion")
        commands = shot.get("commands")
        if not isinstance(commands, list) or not commands:
            errors.append(f"{where}: commands must be a non-empty list")
            continue

        # ---- replay commands ----
        shot_fills = shot_sets = shot_summons = 0
        for ci, command in enumerate(commands):
            cw = f"{where}.commands[{ci}]"
            if not isinstance(command, str) or not command:
                errors.append(f"{cw}: empty/non-string command")
                continue
            if command.startswith("/"):
                errors.append(f"{cw}: leading slash is forbidden: {command[:40]!r}")
                continue
            if command.startswith("forceload "):
                m = FORCELOAD_RE.match(command)
                if not m:
                    errors.append(f"{cw}: bad forceload syntax {command!r}")
                else:
                    a, b, c_, d = map(int, m.groups())
                    if not all(_in_region(x, 185, z, region) for x, z in ((a, b), (c_, d))):
                        errors.append(f"{cw}: forceload outside assigned region")
                continue
            if command.startswith("kill "):
                m = KILL_RE.match(command)
                if not m or m.group(1) not in KNOWN_ENTITIES:
                    errors.append(f"{cw}: kill selector must be our own entity types inside the arena: {command!r}")
                continue
            if any(rx.match(command) for rx in ALLOWED_SIMPLE):
                continue
            m = FILL_RE.match(command)
            if m:
                x0, y0, z0, x1, y1, z1 = map(int, m.groups()[:6])
                block = m.group(7)
                check_block(block, names, props, errors, cw)
                if not (x0 <= x1 and y0 <= y1 and z0 <= z1):
                    errors.append(f"{cw}: fill coordinates must be ordered min..max: {command!r}")
                    continue
                if not (_in_region(x0, y0, z0, region) and _in_region(x1, y1, z1, region)):
                    errors.append(f"{cw}: fill leaves the assigned region: {command!r}")
                    continue
                volume = (x1 - x0 + 1) * (y1 - y0 + 1) * (z1 - z0 + 1)
                if volume > FILL_LIMIT:
                    errors.append(f"{cw}: fill volume {volume} > {FILL_LIMIT}: {command!r}")
                total_fill_blocks += volume
                total_fill_commands += 1
                shot_fills += 1
                for x in range(x0, x1 + 1):
                    for y in range(y0, y1 + 1):
                        for z in range(z0, z1 + 1):
                            grid[(x, y, z)] = block
                continue
            m = SET_RE.match(command)
            if m:
                x, y, z = map(int, m.groups()[:3])
                block = m.group(4)
                check_block(block, names, props, errors, cw)
                if not _in_region(x, y, z, region):
                    errors.append(f"{cw}: setblock leaves the assigned region: {command!r}")
                    continue
                grid[(x, y, z)] = block
                total_setblocks += 1
                shot_sets += 1
                continue
            m = SUMMON_RE.match(command)
            if m:
                entity = m.group(1)
                x, y, z = (float(m.group(i)) for i in (2, 3, 4))
                if entity not in KNOWN_ENTITIES:
                    errors.append(f"{cw}: unexpected summoned entity {entity!r}")
                if not _in_region(math.floor(x), math.floor(y), math.floor(z), region):
                    errors.append(f"{cw}: summon leaves the assigned region: {command!r}")
                total_summons += 1
                shot_summons += 1
                continue
            errors.append(f"{cw}: unrecognised command {command!r}")

        # ---- camera clearance over the full motion budget ----
        warmup = int(shot.get("warmup") or 0)
        mdc = bool(shot.get("motionDuringCapture")) and motion is not None
        if motion:
            max_default = warmup + 4 + 10 + 90 + (120 if mdc else 0)
            max_extreme = warmup + 4 + 10 + 900 + (120 if mdc else 0)
            frames = list(range(0, max_extreme + 1))
        else:
            max_default = max_extreme = 0
            frames = [0]
        mv = motion or {}
        min_clear = 99
        max_clear = -1
        blocked_frames = []
        out_of_region = []
        eye_ys = []
        yaws = []
        for f in frames:
            x = pose[0] + mv.get("dxPerFrame", 0.0) * f
            y = pose[1] + mv.get("dyPerFrame", 0.0) * f
            z = pose[2] + mv.get("dzPerFrame", 0.0) * f
            yaw = pose[3] + mv.get("yawDegPerFrame", 0.0) * f
            pitch = pose[4] + mv.get("pitchDegPerFrame", 0.0) * f
            eye_y = y + EYE_HEIGHT
            eye = (math.floor(x), math.floor(eye_y), math.floor(z))
            feet = (math.floor(x), math.floor(y + 0.02), math.floor(z))
            lo = (math.floor(x - 0.25), math.floor(eye_y - 0.25), math.floor(z - 0.25))
            hi = (math.floor(x + 0.25), math.floor(eye_y + 0.25), math.floor(z + 0.25))
            ok = True
            for cx in range(lo[0], hi[0] + 1):
                for cy in range(lo[1], hi[1] + 1):
                    for cz in range(lo[2], hi[2] + 1):
                        if grid.get((cx, cy, cz), "minecraft:air") not in AIR:
                            ok = False
            if grid.get(feet, "minecraft:air") not in AIR or grid.get(eye, "minecraft:air") not in AIR:
                ok = False
            if not (_in_region(eye[0], eye[1], eye[2], region) and _in_region(feet[0], feet[1], feet[2], region)):
                out_of_region.append(f)
                ok = False
            if not (-90.0 <= pitch <= 90.0):
                blocked_frames.append((f, "pitch out of range"))
                ok = False
            # gaze clearance: first 3 blocks along the look vector must stay in air
            if ok:
                yr, pr = math.radians(yaw), math.radians(pitch)
                dx = -math.sin(yr) * math.cos(pr)
                dy = -math.sin(pr)
                dz = math.cos(yr) * math.cos(pr)
                for step in range(1, 16):
                    t = step * 0.2
                    cell = (math.floor(x + dx * t), math.floor(eye_y + dy * t), math.floor(z + dz * t))
                    if grid.get(cell, "minecraft:air") not in AIR:
                        blocked_frames.append((f, f"gaze blocked at t={t:.1f} by {grid.get(cell)}"))
                        ok = False
                        break
            if not ok and not blocked_frames:
                blocked_frames.append((f, "eye/feet not in air"))
            # floor depth below the feet (first non-air, then first full/solid-looking block)
            depth = 0
            for down in range(0, 40):
                cell = (math.floor(x), math.floor(y + 0.02) - 1 - down, math.floor(z))
                if grid.get(cell, "minecraft:air") not in AIR:
                    depth = down + 1
                    break
            if ok:
                min_clear = min(min_clear, depth)
                max_clear = max(max_clear, depth)
            eye_ys.append(eye_y)
            yaws.append(yaw)
        if blocked_frames:
            preview = "; ".join(f"f{f}:{why}" for f, why in blocked_frames[:5])
            errors.append(f"{where}: camera not clear in {len(blocked_frames)} frame(s): {preview}")
        if out_of_region:
            errors.append(f"{where}: camera leaves the assigned region in {len(out_of_region)} frame(s) (first f{out_of_region[0]})")
        stats["shots"].append({
            "id": sid,
            "commands": len(commands),
            "fills": shot_fills,
            "setblocks": shot_sets,
            "summons": shot_summons,
            "motion": bool(motion),
            "motionDuringCapture": mdc,
            "frames_checked": len(frames),
            "frames_default_max": max_default,
            "frames_extreme_max": max_extreme,
            "eye_y_min": round(min(eye_ys), 3) if eye_ys else None,
            "eye_y_max": round(max(eye_ys), 3) if eye_ys else None,
            "floor_clear_min": min_clear if min_clear != 99 else None,
            "floor_clear_max": max_clear if max_clear >= 0 else None,
            "yaw_at_warmup": round(yaws[warmup], 2) if motion and warmup < len(yaws) else None,
            "yaw_at_default_max": round(yaws[max_default], 2) if motion else None,
            "yaw_at_extreme_max": round(yaws[max_extreme], 2) if motion else None,
        })

    stats.update({
        "fill_commands": total_fill_commands,
        "setblock_commands": total_setblocks,
        "summon_commands": total_summons,
        "fill_blocks_total": total_fill_blocks,
        "first_scenario_commands": len(shots[0].get("commands") or []),
        "total_commands": sum(len(s.get("commands") or []) for s in shots),
        "jar_checked": names is not None,
    })
    return stats


def validate_file(doc: dict, label: str, region, names, props) -> dict:
    return validate_document(doc, label=label, region=region, names=names, props=props)


# --------------------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------------------
def _load_existing(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _dump(path: Path, doc: dict) -> None:
    path.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="validate the checked-in JSON files without rewriting them")
    parser.add_argument("--jar", type=Path, default=None, help="path to minecraft-26.4-client.jar (default: PrismLauncher 26.4)")
    parser.add_argument("--no-jar", action="store_true", help="skip block-id/blockstate validation against the jar")
    args = parser.parse_args(argv)

    jar = None if args.no_jar else (args.jar or default_jar())
    names = props = None
    if jar is not None:
        if not Path(jar).is_file():
            print(f"ERROR: jar not found: {jar}", file=sys.stderr)
            return 2
        names, props = load_blockstates(Path(jar))
        print(f"jar: {jar} ({len(names)} blockstate ids)")
    else:
        print("jar: skipped (block ids and block-state properties not checked)")

    atrium = atrium_document()
    forge = forge_document()
    if args.check:
        docs = [(ATRIUM_PATH, atrium, "01_lumen_atrium.json", ATRIUM_REGION),
                (FORGE_PATH, forge, "02_soul_forge.json", FORGE_REGION)]
        for path, fresh, label, region in docs:
            if not path.is_file():
                print(f"ERROR: missing {path}", file=sys.stderr)
                return 2
            on_disk = _load_existing(path)
            if on_disk != fresh:
                print(f"ERROR: {path.name} is not the generator output (regenerate with no --check)", file=sys.stderr)
                return 2
    else:
        ATRIUM_PATH.parent.mkdir(parents=True, exist_ok=True)
        _dump(ATRIUM_PATH, atrium)
        _dump(FORGE_PATH, forge)
        print(f"wrote {ATRIUM_PATH}")
        print(f"wrote {FORGE_PATH}")

    results = []
    for path, label, region in ((ATRIUM_PATH, "01_lumen_atrium.json", ATRIUM_REGION),
                                (FORGE_PATH, "02_soul_forge.json", FORGE_REGION)):
        doc = _load_existing(path)
        results.append(validate_file(doc, label, region, names, props))

    failed = False
    report = {}
    for res in results:
        report[res["label"]] = res
        errs = res["errors"]
        print(f"\n== {res['label']} ==")
        print(f"  first-scenario commands: {res['first_scenario_commands']}  total commands: {res['total_commands']}")
        print(f"  fills: {res['fill_commands']}  setblocks: {res['setblock_commands']}  summons: {res['summon_commands']}")
        print(f"  fill blocks written (cumulative, incl. air reset): {res['fill_blocks_total']}")
        for s in res["shots"]:
            print(f"  - {s['id']}: cmds={s['commands']} fills={s['fills']} setblocks={s['setblocks']} summons={s['summons']} "
                  f"frames={s['frames_checked']} eye_y={s['eye_y_min']}..{s['eye_y_max']} "
                  f"floor_below={s['floor_clear_min']}..{s['floor_clear_max']}")
            if s["motion"]:
                print(f"      motion: warmup yaw={s['yaw_at_warmup']} -> default-max yaw={s['yaw_at_default_max']} "
                      f"-> extreme-max yaw={s['yaw_at_extreme_max']} (default frames {s['frames_default_max']}, extreme {s['frames_extreme_max']})")
        if errs:
            failed = True
            print(f"  ERRORS ({len(errs)}):")
            for e in errs[:40]:
                print("   -", e)
        else:
            print("  OK: schema, command grammar, region bounds, fill limit, block ids/states (when jar loaded), camera clearance")
    print("\nRESULT:", "FAIL" if failed else "PASS")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
