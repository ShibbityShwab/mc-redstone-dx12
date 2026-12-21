#!/usr/bin/env python3
"""Deterministic builder + validator for the showcase stress scenes.

The generated files are the two flagship "taxing unique scene" stops of the
showcase tour:

    03_crimson_horde.json    a lava-lit nether colosseum holding 212 static mobs
    04_redstone_foundry.json a redstone/block-entity display hall with a 570-lamp
                             matrix, logic rows, a block-entity menagerie and a
                             glass/water coolant tank

Both scenes are built by server commands (``Dx12BenchEntrypoint`` row
``commands``, executed on the integrated server thread with ALL_PERMISSIONS and
suppressed output).  Only the FIRST row of each file carries the (large) build
command list; later rows are camera-only and reuse the world state, exactly like
``bench/scenarios/flatbox-lab.json``.  Every file is a pure function of the
constants and seeds below: re-running the generator reproduces the files
byte-for-byte, and the ``--check`` mode validates the on-disk JSON without
writing anything.

Usage (from the repo root):

    python eval/scenarios/showcase/build_stress_scenes.py            # write both files + validate
    python eval/scenarios/showcase/build_stress_scenes.py --check    # validate on-disk files only
    python eval/scenarios/showcase/build_stress_scenes.py --no-jar   # skip 26.4 jar ID verification

Nothing here launches Minecraft, touches a save or touches the GPU.
"""
from __future__ import annotations

import argparse
import json
import math
import random
import re
import sys
import zipfile
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
DEFAULT_JAR = Path.home() / ".gradle/caches/fabric-loom/26.4/minecraft-client.jar"

ARENA_FILE = "03_crimson_horde.json"
FOUNDRY_FILE = "04_redstone_foundry.json"

# Frame budget by which camera motion keeps advancing after warm-up ends:
# samples (1) + fps lead-in (10) + fps window (90) + capture frames (~8), plus margin.
MOTION_TRAIL_FRAMES = 112

ALLOWED_MOTION_KEYS = {
    "yawDegPerFrame",
    "pitchDegPerFrame",
    "dxPerFrame",
    "dyPerFrame",
    "dzPerFrame",
}
REQUIRED_MOB_NBT = (
    "NoAI:1b",
    "Silent:1b",
    "Invulnerable:1b",
    "PersistenceRequired:1b",
    "NoGravity:1b",
)
ALLOWED_ROW_KEYS = {
    "id", "time", "pose", "warmup", "samples", "settle", "capture",
    "motion", "motionDuringCapture", "commands",
}
BASE_GAMERULES = [
    "gamerule minecraft:advance_time false",
    "gamerule minecraft:advance_weather false",
    "gamerule minecraft:spawn_mobs false",
    "weather clear",
]

FILL_RE = re.compile(
    r"^fill (-?\d+) (-?\d+) (-?\d+) (-?\d+) (-?\d+) (-?\d+) minecraft:([a-z0-9_]+)(?:\[([^\]]*)\])?$"
)
SETBLOCK_RE = re.compile(
    r"^setblock (-?\d+) (-?\d+) (-?\d+) minecraft:([a-z0-9_]+)(?:\[([^\]]*)\])?$"
)
SUMMON_RE = re.compile(
    r"^summon minecraft:([a-z0-9_]+) (-?\d+(?:\.\d+)?) (-?\d+(?:\.\d+)?) (-?\d+(?:\.\d+)?) (\{.+\})$"
)
KILL_RE = re.compile(
    r"^execute positioned (-?\d+) (-?\d+) (-?\d+) run kill @e\[type=minecraft:([a-z0-9_]+),distance=\.\.(\d+)\]$"
)
FORCELOAD_RE = re.compile(r"^forceload add (-?\d+) (-?\d+) (-?\d+) (-?\d+)$")
GAMERULE_RE = re.compile(r"^gamerule (?:minecraft:)?[a-z_]+ (?:true|false)$")
DIFFICULTY_RE = re.compile(r"^difficulty (?:peaceful|easy|normal|hard)$")
WEATHER_RE = re.compile(r"^weather (?:clear|rain|thunder)$")


# ---------------------------------------------------------------------------
# Command builder
# ---------------------------------------------------------------------------
class Builder:
    """Collects command strings; every fill is bounds- and volume-checked."""

    MAX_FILL_VOLUME = 32768

    def __init__(self) -> None:
        self.cmds: list[str] = []
        self.max_fill_volume = 0
        self.max_fill_command = ""

    def raw(self, command: str) -> None:
        assert "\n" not in command and not command.startswith("/"), command
        self.cmds.append(command)

    def fill(self, x1: int, y1: int, z1: int, x2: int, y2: int, z2: int, block: str) -> None:
        x1, x2 = sorted((int(x1), int(x2)))
        y1, y2 = sorted((int(y1), int(y2)))
        z1, z2 = sorted((int(z1), int(z2)))
        volume = (x2 - x1 + 1) * (y2 - y1 + 1) * (z2 - z1 + 1)
        if volume > self.MAX_FILL_VOLUME:
            raise ValueError(
                f"fill volume {volume} exceeds {self.MAX_FILL_VOLUME}: "
                f"({x1},{y1},{z1})..({x2},{y2},{z2}) {block}"
            )
        command = f"fill {x1} {y1} {z1} {x2} {y2} {z2} minecraft:{block}"
        if volume > self.max_fill_volume:
            self.max_fill_volume, self.max_fill_command = volume, command
        self.cmds.append(command)

    def setblock(self, x: int, y: int, z: int, block: str) -> None:
        self.cmds.append(f"setblock {int(x)} {int(y)} {int(z)} minecraft:{block}")

    def summon(self, kind: str, x: float, y: float, z: float, nbt: str) -> None:
        self.cmds.append(f"summon minecraft:{kind} {x:.2f} {y:.2f} {z:.2f} {nbt}")

    def kill(self, px: int, py: int, pz: int, radius: int, kind: str) -> None:
        self.cmds.append(
            f"execute positioned {px} {py} {pz} run kill @e[type=minecraft:{kind},distance=..{radius}]"
        )


def _isqrt(n: int) -> int:
    return math.isqrt(n)


def disc_half_width(dz: int, radius: int) -> int:
    """Largest |dx| with dx*dx + dz*dz <= radius*radius (block-centre metric)."""
    rest = radius * radius - dz * dz
    return _isqrt(rest) if rest >= 0 else -1


def annulus_segments(dz: int, r_in: int, r_out: int, cx: int) -> list[tuple[int, int]]:
    """Absolute x intervals of the ring r_in < radius <= r_out at row ``dz``.

    The inner disc (radius <= r_in) is excluded and the outer disc (radius
    <= r_out) is included, so adjacent rings tile without overlap.
    """
    if abs(dz) > r_out:
        return []
    wo = disc_half_width(dz, r_out)
    if abs(dz) > r_in:
        return [(cx - wo, cx + wo)]
    wi = disc_half_width(dz, r_in)
    segs: list[tuple[int, int]] = []
    if cx - wo <= cx - wi - 1:
        segs.append((cx - wo, cx - wi - 1))
    if cx + wi + 1 <= cx + wo:
        segs.append((cx + wi + 1, cx + wo))
    return segs


def clear_box_fills(b: Builder, box: tuple[int, int, int, int, int, int]) -> None:
    """Fill an axis-aligned box with air using disjoint slabs <= 32768 blocks."""
    x0, y0, z0, x1, y1, z1 = box
    area = (x1 - x0 + 1) * (z1 - z0 + 1)
    layers = max(1, Builder.MAX_FILL_VOLUME // area)
    y = y0
    while y <= y1:
        ye = min(y1, y + layers - 1)
        b.fill(x0, y, z0, x1, ye, z1, "air")
        y = ye + 1


# ---------------------------------------------------------------------------
# 03 - Crimson Horde: nether colosseum at (7800, 180, 6200)
# ---------------------------------------------------------------------------
A_CX, A_CZ = 7800, 6200
A_FLOOR_Y = 180                      # top block of the arena floor is y=180 -> feet at 181
A_CLEAR = (7744, 136, 6084, 7856, 260, 6316)
A_FORCELOAD = (7744, 6084, 7856, 6316)  # block coords (/forceload takes blocks); 8 x 15 = 120 chunks
A_BASE_R = 46
A_SEEDS = {"roster": 0xC0FFEE, "placement": 0xA11CE, "stands": 0x57A7D}

# zone -> (inner radius, outer radius, feet Y)
A_ZONES = {
    "floor": (11.0, 26.0, 181.02),
    "tier1": (30.0, 34.0, 182.02),
    "tier2": (34.0, 38.0, 183.02),
    "tier3": (38.0, 42.0, 184.02),
}
A_ZONE_QUOTA = {"floor": 132, "tier1": 20, "tier2": 26, "tier3": 34}  # 212 mobile-free mobs
A_STAND_COUNT = 10

# Shots: (id, time, pose, warmup, motion, motionDuringCapture, doc)
A_SHOTS = [
    {
        "id": "crimson-hero",
        "time": 6000,
        "pose": (7800.5, 199.0, 6126.5, 0.0, 23.5),
        "warmup": 180,
        "intent": "Wide hero from the south balcony: whole bowl over the rim, lava core, all 222 entities, daylight colours.",
    },
    {
        "id": "crimson-herd-pan",
        "time": 9000,
        "pose": (7800.5, 184.6, 6172.0, -22.0, 21.0),
        "warmup": 160,
        "motion": {"yawDegPerFrame": 0.08},
        "motionDuringCapture": True,
        "intent": "Close-up pan from the outer floor ring across the colourful herd towards the lava core: coloured sheep, chickens, rabbits, villagers, glowing magma rim; golden-hour tint.",
    },
    {
        "id": "crimson-crowd-sweep",
        "time": 6000,
        "pose": (7800.5, 184.0, 6182.5, -35.0, 14.0),
        "warmup": 250,
        "motion": {"yawDegPerFrame": 0.22},
        "motionDuringCapture": True,
        "intent": "Sweeping yaw (250-frame warm-up + fps trail) through the crowd and across the lava pool: temporal history, trail, and shadow-proxy stress.",
    },
    {
        "id": "crimson-balcony-dolly",
        "time": 12000,
        "pose": (7800.5, 201.0, 6116.5, 0.0, 22.0),
        "warmup": 240,
        "motion": {"dzPerFrame": 0.05, "dyPerFrame": -0.015},
        "motionDuringCapture": True,
        "intent": "Forward/down dolly from the balcony over the rim at sunset: translational parallax ghosting and far-tier reveal.",
    },
    {
        "id": "crimson-lava-night",
        "time": 18000,
        "pose": (7792.0, 183.3, 6184.5, -27.0, 20.0),
        "warmup": 200,
        "motion": {"yawDegPerFrame": 0.05},
        "motionDuringCapture": True,
        "intent": "Final midnight lava-lit shot from the arena floor: emissive lava/shroomlight, warm bounce, HDR highlights, slow pan.",
    },
]

A_PROFESSIONS = [
    "armorer", "butcher", "cartographer", "cleric", "farmer", "fisherman", "fletcher",
    "leatherworker", "librarian", "mason", "nitwit", "shepherd", "toolsmith", "weaponsmith",
]
A_VILLAGER_TYPES = ["plains", "taiga", "snowy", "savanna", "desert", "swamp", "jungle"]
A_MOB_WIDTH = {
    "sheep": 0.9, "cow": 0.9, "pig": 0.9, "chicken": 0.4, "rabbit": 0.4,
    "hoglin": 1.4, "zombified_piglin": 0.6, "strider": 0.9, "magma_cube": 1.1,
    "villager": 0.6, "armor_stand": 0.5,
}


def arena_mob_roster(rng: random.Random) -> list[tuple[str, str, float]]:
    """(entity kind, extra NBT fragment, width). 212 mobs, deterministic order."""
    roster: list[tuple[str, str, float]] = []

    sheep_colors: list[int] = []
    for color in range(16):
        sheep_colors += [color, color, color]
    sheep_colors += [14, 4]  # 50: three of every colour plus two extra reds/yellow
    rng.shuffle(sheep_colors)
    for color in sheep_colors:
        roster.append(("sheep", f",Color:{color}b,Sheared:0b", A_MOB_WIDTH["sheep"]))

    for _ in range(24):
        roster.append(("cow", "", A_MOB_WIDTH["cow"]))
    for _ in range(26):
        roster.append(("pig", "", A_MOB_WIDTH["pig"]))
    for _ in range(28):
        roster.append(("chicken", "", A_MOB_WIDTH["chicken"]))
    for i in range(20):
        roster.append(("rabbit", f",RabbitType:{i % 6}", A_MOB_WIDTH["rabbit"]))
    for _ in range(18):
        roster.append(("hoglin", ",IsImmuneToZombification:1b", A_MOB_WIDTH["hoglin"]))
    for _ in range(16):
        roster.append(("zombified_piglin", "", A_MOB_WIDTH["zombified_piglin"]))
    for _ in range(8):
        roster.append(("strider", "", A_MOB_WIDTH["strider"]))
    # NBT "Size" is stored as getSize()-1 (AbstractCubeMob): 1 -> getSize 2, 0 -> getSize 1.
    for i in range(8):
        roster.append(("magma_cube", f",Size:{1 if i % 2 == 0 else 0}", A_MOB_WIDTH["magma_cube"]))
    for i, profession in enumerate(A_PROFESSIONS):  # 14 villagers, one per profession
        level = 1 + (i % 5)
        vtype = A_VILLAGER_TYPES[i % len(A_VILLAGER_TYPES)]
        extra = (
            f',VillagerData:{{profession:"minecraft:{profession}",'
            f'level:{level},type:"minecraft:{vtype}"}}'
        )
        roster.append(("villager", extra, A_MOB_WIDTH["villager"]))
    return roster


def build_arena() -> dict:
    seed_rng = random.Random(A_SEEDS["roster"])
    roster = arena_mob_roster(seed_rng)
    assert len(roster) == sum(A_ZONE_QUOTA.values()) == 212

    # Shuffle so every zone gets a colourful cross-section of the roster.
    order = list(range(len(roster)))
    seed_rng.shuffle(order)
    quota_order = (
        ["floor"] * A_ZONE_QUOTA["floor"]
        + ["tier1"] * A_ZONE_QUOTA["tier1"]
        + ["tier2"] * A_ZONE_QUOTA["tier2"]
        + ["tier3"] * A_ZONE_QUOTA["tier3"]
    )
    placement_rng = random.Random(A_SEEDS["placement"])

    # Static camera XZ columns that must stay clear of entity bodies.
    cam_exclusions = [(7800.5, 6172.0), (7800.5, 6182.5), (7792.0, 6184.5)]
    placed: list[tuple[float, float, float]] = []  # x, z, half-width

    def place_one(zone: str, half: float) -> tuple[float, float, float]:
        r_in, r_out, feet_y = A_ZONES[zone]
        r_lo = r_in + half + 0.25
        r_hi = r_out - half - 0.35
        if zone == "floor":
            r_lo = r_in + half + 0.10
            r_hi = r_out - half - 0.50
        for _ in range(200000):
            r = r_lo + (r_hi - r_lo) * placement_rng.random()
            ang = placement_rng.random() * math.tau
            x = A_CX + r * math.cos(ang)
            z = A_CZ + r * math.sin(ang)
            # The block cell under the feet must really belong to this zone: the
            # ring boundaries are jagged in block space, so a radius that looks
            # inside the band can still put the feet cell inside the next tier.
            cdx = math.floor(x) - A_CX
            cdz = math.floor(z) - A_CZ
            cr2 = cdx * cdx + cdz * cdz
            if zone == "floor":
                if cr2 > 30 * 30:
                    continue
            elif not (r_in * r_in < cr2 <= r_out * r_out):
                continue
            if any((x - ex) ** 2 + (z - ez) ** 2 < (2.4 + half) ** 2 for ex, ez in cam_exclusions):
                continue
            if any((x - px) ** 2 + (z - pz) ** 2 < (half + ph + 0.20) ** 2 for px, pz, ph in placed):
                continue
            placed.append((x, z, half))
            return x, feet_y, z
        raise RuntimeError(f"could not place entity in zone {zone}")

    def nbt_for(extra: str, x: float, z: float) -> str:
        # Face the arena centre with a deterministic jitter.
        yaw = math.degrees(math.atan2(-(A_CX - x), (A_CZ - z))) + placement_rng.uniform(-25.0, 25.0)
        yaw = ((yaw + 180.0) % 360.0) - 180.0
        base = ",".join(REQUIRED_MOB_NBT)
        return f"{{{base}{extra},Rotation:[{yaw:.1f}f,0.0f]}}"

    summons: list[str] = []
    for roster_index, zone in zip(order, quota_order):
        kind, extra, width = roster[roster_index]
        x, y, z = place_one(zone, width / 2.0)
        summons.append((kind, x, y, z, nbt_for(extra, x, z)))

    # 10 armour stands as static entity proxies on the top tier.
    stand_rng = random.Random(A_SEEDS["stands"])
    for i in range(A_STAND_COUNT):
        half = A_MOB_WIDTH["armor_stand"] / 2.0
        # place_one uses placement_rng; reuse it so spacing is shared.
        x, y, z = place_one("tier3", half)
        yaw = math.degrees(math.atan2(-(A_CX - x), (A_CZ - z))) + stand_rng.uniform(-30.0, 30.0)
        yaw = ((yaw + 180.0) % 360.0) - 180.0
        small = ",Small:1b" if i % 4 == 3 else ""
        extra = f",ShowArms:1b,NoBasePlate:1b{small}"
        base = ",".join(REQUIRED_MOB_NBT)
        summons.append((
            "armor_stand", x, y, z,
            f"{{{base}{extra},Rotation:[{yaw:.1f}f,0.0f]}}",
        ))

    b = Builder()
    b.raw(f"forceload add {A_FORCELOAD[0]} {A_FORCELOAD[1]} {A_FORCELOAD[2]} {A_FORCELOAD[3]}")
    for rule in BASE_GAMERULES:
        b.raw(rule)
    b.raw("difficulty normal")

    # 1. Clear the whole volume first so the build floats in isolated sky.
    clear_box_fills(b, A_CLEAR)

    # 2. Scoped cleanup of our own entity types (never players / unrelated types).
    for kind in (
        "sheep", "cow", "pig", "chicken", "rabbit", "hoglin",
        "zombified_piglin", "strider", "magma_cube", "villager", "armor_stand",
    ):
        b.kill(A_CX, A_FLOOR_Y, A_CZ, 64, kind)
    for kind in ("item", "experience_orb"):
        b.kill(A_CX, A_FLOOR_Y, A_CZ, 64, kind)

    # 3. Cylindrical plinth under the arena: y=158..179, radius 46.
    for dz in range(-A_BASE_R, A_BASE_R + 1):
        w = disc_half_width(dz, A_BASE_R)
        z = A_CZ + dz
        b.fill(A_CX - w, 158, z, A_CX + w, 168, z, "blackstone")
        b.fill(A_CX - w, 169, z, A_CX + w, 179, z, "polished_blackstone_bricks")

    # 4. Floor disc at y=180.
    for dz in range(-A_BASE_R, A_BASE_R + 1):
        w = disc_half_width(dz, A_BASE_R)
        z = A_CZ + dz
        b.fill(A_CX - w, A_FLOOR_Y, z, A_CX + w, A_FLOOR_Y, z, "crimson_nylium")
    # Central lava pool (radius 8) + magma ring (8 < r <= 10), both at floor level.
    for dz in range(-8, 9):
        w = disc_half_width(dz, 8)
        z = A_CZ + dz
        b.fill(A_CX - w, A_FLOOR_Y, z, A_CX + w, A_FLOOR_Y, z, "lava")
    for dz in range(-10, 11):
        z = A_CZ + dz
        for x0, x1 in annulus_segments(dz, 8, 10, A_CX):
            b.fill(x0, A_FLOOR_Y, z, x1, A_FLOOR_Y, z, "magma_block")

    # 5. Shroomlight inlays in the floor (two rings) for emissive accents.
    inlay_cells: set[tuple[int, int]] = set()
    for k in range(15):
        ang = math.radians(12.0 + 24.0 * k)
        x, z = round(A_CX + 24.0 * math.cos(ang)), round(A_CZ + 24.0 * math.sin(ang))
        inlay_cells.add((x, z))
        b.setblock(x, A_FLOOR_Y, z, "shroomlight")
    for k in range(12):
        ang = math.radians(15.0 + 30.0 * k)
        x, z = round(A_CX + 16.0 * math.cos(ang)), round(A_CZ + 16.0 * math.sin(ang))
        if (x, z) not in inlay_cells:
            inlay_cells.add((x, z))
            b.setblock(x, A_FLOOR_Y, z, "shroomlight")

    # 6. Three concentric seating tiers: (30,34] y=181; (34,38] y=181..182; (38,42] y=181..183.
    for r_in, r_out, y0, y1, block in (
        (30, 34, 181, 181, "crimson_planks"),
        (34, 38, 181, 182, "warped_planks"),
        (38, 42, 181, 183, "polished_blackstone_bricks"),
    ):
        for dz in range(-r_out, r_out + 1):
            z = A_CZ + dz
            for x0, x1 in annulus_segments(dz, r_in, r_out, A_CX):
                b.fill(x0, y0, z, x1, y1, z, block)

    # 7. Colosseum wall (44,46] y=181..186 + crimson cap ring (43,47] y=187..188.
    for dz in range(-46, 47):
        z = A_CZ + dz
        for x0, x1 in annulus_segments(dz, 44, 46, A_CX):
            b.fill(x0, 181, z, x1, 186, z, "polished_blackstone_bricks")
    for dz in range(-47, 48):
        z = A_CZ + dz
        for x0, x1 in annulus_segments(dz, 43, 47, A_CX):
            b.fill(x0, 187, z, x1, 188, z, "crimson_planks")

    # 8. Four diagonal gate pillars rising above the wall, shroomlight-lit.
    for sx, sz in ((-32, -32), (32, -32), (-32, 32), (32, 32)):
        px, pz = A_CX + sx, A_CZ + sz
        b.fill(px - 1, 181, pz - 1, px + 1, 194, pz + 1, "crimson_stem")
        b.fill(px - 1, 195, pz - 1, px + 1, 196, pz + 1, "shroomlight")
        b.fill(px - 1, 197, pz - 1, px + 1, 197, pz + 1, "polished_blackstone_bricks")

    summon_start = len(b.cmds)
    for kind, x, y, z, nbt in summons:
        b.summon(kind, x, y, z, nbt)

    rows = []
    for i, shot in enumerate(A_SHOTS):
        row: dict = {
            "id": shot["id"],
            "time": shot["time"],
            "pose": list(shot["pose"]),
            "warmup": shot["warmup"],
            "samples": 1,
            "settle": "built",
            "capture": True,
        }
        if "motion" in shot:
            row["motion"] = dict(shot["motion"])
        if shot.get("motionDuringCapture"):
            row["motionDuringCapture"] = True
        if i == 0:
            row["commands"] = list(b.cmds)
        rows.append(row)

    entity_counts = Counter(s[0] for s in summons)
    doc = {
        "_comment": (
            "Crimson Horde: deterministic nether colosseum stress scene at "
            "(7800, 180, 6200). 212 static NoAI mobs + 10 armour stands, lava pool, "
            "shroomlight inlays, three seating tiers, gate pillars and a low rim so every "
            "shot sees the whole bowl. Built by the first row only (fill air first, scoped "
            "kill before summons); later rows are camera-only. No profile block: launch "
            "knobs belong to the suite. Generated by "
            "eval/scenarios/showcase/build_stress_scenes.py; see notes-stress.md."
        ),
        "_generator": "eval/scenarios/showcase/build_stress_scenes.py",
        "_scene": {
            "name": "crimson-horde",
            "site": {"x": A_CX, "y": A_FLOOR_Y, "z": A_CZ},
            "clear_box": {"x": [A_CLEAR[0], A_CLEAR[3]], "y": [A_CLEAR[1], A_CLEAR[4]],
                          "z": [A_CLEAR[2], A_CLEAR[5]]},
            "forceload_block_range": list(A_FORCELOAD),
            "forceload_chunks": ((A_FORCELOAD[2] >> 4) - (A_FORCELOAD[0] >> 4) + 1)
            * ((A_FORCELOAD[3] >> 4) - (A_FORCELOAD[1] >> 4) + 1),
            "mobs": sum(1 for s in summons if s[0] != "armor_stand"),
            "armor_stands": entity_counts.get("armor_stand", 0),
            "entity_counts": dict(sorted(entity_counts.items())),
            "shots": {shot["id"]: shot["intent"] for shot in A_SHOTS},
        },
        # Fallback pose only (every row carries its own); mirrors benchmark-tour.json.
        "pose": list(A_SHOTS[0]["pose"]),
        "scenarios": rows,
    }
    spec = {
        "file": ARENA_FILE,
        "doc": doc,
        "clear": A_CLEAR,
        "forceload": A_FORCELOAD,
        "bounds": (A_CX - 47, 158, A_CZ - 47, A_CX + 47, 197, A_CZ + 47),
        "mob_range": (150, 220),
        "min_camera_entity_gap": 2.0,
        "expected_shots": [shot["id"] for shot in A_SHOTS],
        "entity_types": set(A_MOB_WIDTH),
        "require_summon_nbt": True,
        "summon_count": len(summons),
        "mob_count": sum(1 for s in summons if s[0] != "armor_stand"),
    }
    return spec


# ---------------------------------------------------------------------------
# 04 - Redstone Foundry: static redstone + block-entity hall at (8600, 180, 6200)
# ---------------------------------------------------------------------------
F_CX, F_CZ = 8600, 6200
F_FLOOR_Y = 180
F_CLEAR = (8520, 140, 6116, 8660, 260, 6284)
F_FORCELOAD = (8520, 6116, 8660, 6284)  # block coords (/forceload takes blocks); 10 x 11 = 110 chunks
F_SHOTS = [
    {
        "id": "foundry-hero",
        "time": 6000,
        "pose": (8594.5, 202.0, 6198.5, 180.0, 42.0),
        "warmup": 180,
        "intent": "High-angle interior hero from above the logic rows looking north: the whole 570-lamp matrix fills the frame (five lit and five dark stripes), with the logic rows, copper pillars, north wall, ice strip and north end of the coolant tank.",
    },
    {
        "id": "foundry-lamp-flyover",
        "time": 6000,
        "pose": (8590.5, 186.5, 6166.5, -78.0, 42.0),
        "warmup": 260,
        "motion": {"dxPerFrame": 0.06, "dzPerFrame": 0.02},
        "motionDuringCapture": True,
        "intent": "Macro flythrough east over the 570-lamp matrix: emissive stripes, specular glints, translation ghosting over repeating geometry, ice/tank at the far edge.",
    },
    {
        "id": "foundry-be-pan",
        "time": 9000,
        "pose": (8590.5, 184.0, 6207.5, -8.0, 24.0),
        "warmup": 180,
        "motion": {"yawDegPerFrame": 0.10},
        "motionDuringCapture": True,
        "intent": "Block-entity close-up pan: chests, barrels, coloured shulkers, hoppers, enchanting tables, bells, anvils, beehives, pots, banners, lecterns.",
    },
    {
        "id": "foundry-coolant-pan",
        "time": 6000,
        "pose": (8620.5, 184.2, 6214.5, -141.0, 12.0),
        "warmup": 200,
        "motion": {"yawDegPerFrame": 0.09},
        "motionDuringCapture": True,
        "intent": "Glass/water coolant tank pan over the blue-ice channel towards the lamp grid: translucency sort, refraction, tint and reflection stress.",
    },
    {
        "id": "foundry-night-glow",
        "time": 18000,
        "pose": (8564.5, 186.0, 6184.5, -116.0, 16.0),
        "warmup": 220,
        "motion": {"yawDegPerFrame": 0.06},
        "motionDuringCapture": True,
        "intent": "Final midnight low-angle shot from the logic corner across the warm lamp field, BE rows, ice strip and tank: emissive/HDR clipping and NRC noise at night.",
    },
]
F_SHULKERS = [
    "shulker_box", "white_shulker_box", "red_shulker_box", "orange_shulker_box",
    "yellow_shulker_box", "lime_shulker_box", "green_shulker_box", "cyan_shulker_box",
    "light_blue_shulker_box", "blue_shulker_box", "purple_shulker_box", "magenta_shulker_box",
    "pink_shulker_box", "brown_shulker_box", "light_gray_shulker_box", "gray_shulker_box",
    "black_shulker_box",
]
F_BANNERS = [
    "white", "red", "orange", "yellow", "lime", "green", "cyan",
    "light_blue", "blue", "purple", "magenta", "pink", "black",
]

# Offline hero-framing gate (see docs/FOUNDRY-HERO-FRAMING-2026-12-21.md).
# Matrix top-face footprint: x 8566..8622, z 6160..6178 (10 rows on odd z, 57 columns), top at y=182.
# Projection reference: Minecraft camera basis, 70 deg vertical FOV, 16:9 capture (2560x1440).
# The old south-west aerial (8528.5, 213.0, 6124.5, -43.0, 22.0) fails these bounds
# (matrix only 24.1% of frame width, 3.0-4.0 px per lamp row, 8 lamp centres occluded).
F_HERO_MATRIX = (8566, 182, 6160, 8622, 182, 6178)
F_HERO_VFOV_DEG = 70.0
F_HERO_ASPECT = 16.0 / 9.0
F_HERO_MIN_WIDTH_FRACTION = 0.70
F_HERO_MIN_HEIGHT_FRACTION = 0.20
F_HERO_MAX_ABS_NDC = 0.95


def build_foundry() -> dict:
    b = Builder()
    b.raw(f"forceload add {F_FORCELOAD[0]} {F_FORCELOAD[1]} {F_FORCELOAD[2]} {F_FORCELOAD[3]}")
    for rule in BASE_GAMERULES:
        b.raw(rule)
    b.raw("difficulty peaceful")

    # 1. Clear the whole volume first.
    clear_box_fills(b, F_CLEAR)

    # 2. Hygiene only (the foundry summons no entities); scoped, never players.
    for kind in ("item", "experience_orb"):
        b.kill(F_CX, F_FLOOR_Y, F_CZ, 64, kind)

    # 3. Plinth: x 8546..8654, z 6146..6254, y 170..179.
    for y0, y1, block in ((170, 171, "deepslate_bricks"), (172, 173, "deepslate_bricks"),
                          (174, 175, "deepslate_bricks"), (176, 177, "polished_deepslate"),
                          (178, 179, "polished_deepslate")):
        b.fill(8546, y0, 6146, 8654, y1, 6254, block)

    # 4. Hall floor x 8550..8650, z 6150..6250 at y=180.
    b.fill(8550, 180, 6150, 8650, 180, 6250, "smooth_stone")

    # 5. Perimeter wall: 6 deepslate bricks + 1 waxed cut copper cap.
    for y0, y1, block in ((181, 186, "deepslate_bricks"), (187, 187, "waxed_cut_copper")):
        b.fill(8550, y0, 6150, 8550, y1, 6250, block)
        b.fill(8650, y0, 6150, 8650, y1, 6250, block)
        b.fill(8550, y0, 6150, 8650, y1, 6150, block)
        b.fill(8550, y0, 6250, 8650, y1, 6250, block)

    # 6. Copper pillars with shroomlight tops: 4 corners + 3 per wall.
    pillars = [(8550, 6150), (8650, 6150), (8550, 6250), (8650, 6250)]
    pillars += [(x, 6150) for x in (8575, 8600, 8625)]
    pillars += [(x, 6250) for x in (8575, 8600, 8625)]
    pillars += [(8550, z) for z in (6175, 6200, 6225)]
    pillars += [(8650, z) for z in (6175, 6200, 6225)]
    for px, pz in pillars:
        b.fill(px, 181, pz, px, 190, pz, "waxed_copper_block")
        b.fill(px, 191, pz, px, 192, pz, "shroomlight")

    # 7. Lamp matrix: 10 rows (z = 6160..6178 step 2) x 57 columns (x 8566..8622) = 570 lamps.
    #    Even rows sit on redstone blocks and are lit; odd rows sit on stone and stay dark.
    for row in range(10):
        z = 6160 + 2 * row
        b.fill(8566, 181, z, 8622, 181, z, "redstone_lamp")
        if row % 2 == 0:
            b.fill(8566, 180, z, 8622, 180, z, "redstone_block")

    # 8. Copper-bulb strip (21 powered bulbs) between the rails and the BE rows.
    b.fill(8560, 181, 6206, 8580, 181, 6206, "copper_bulb")
    b.fill(8560, 180, 6206, 8580, 180, 6206, "redstone_block")

    # 9. Logic rows z=6184..6204.
    #    Repeater lane A: redstone block -> 10 east-facing repeaters, mixed delays.
    b.setblock(8560, 181, 6184, "redstone_block")
    b.fill(8561, 181, 6184, 8570, 181, 6184, "repeater[facing=east,delay=1]")
    b.fill(8564, 181, 6184, 8565, 181, 6184, "repeater[facing=east,delay=2]")
    b.setblock(8570, 181, 6184, "repeater[facing=east,delay=4]")
    #    Repeater lane B: all delay 1, last two delay 3.
    b.setblock(8560, 181, 6186, "redstone_block")
    b.fill(8561, 181, 6186, 8570, 181, 6186, "repeater[facing=east,delay=1]")
    b.fill(8569, 181, 6186, 8570, 181, 6186, "repeater[facing=east,delay=3]")
    #    Comparator lane: 6 compare-mode + redstone block + 4 subtract-mode comparators.
    b.setblock(8560, 181, 6188, "redstone_block")
    b.fill(8561, 181, 6188, 8566, 181, 6188, "comparator[facing=east,mode=compare]")
    b.setblock(8567, 181, 6188, "redstone_block")
    b.fill(8568, 181, 6188, 8571, 181, 6188, "comparator[facing=east,mode=subtract]")
    #    Seven spaced observers facing east into air: never see an update, never pulse.
    for i in range(7):
        b.setblock(8562 + 3 * i, 181, 6190, "observer[facing=east]")
    #    Pistons: two unpowered, two powered-extending (east), three other orientations.
    b.setblock(8562, 181, 6192, "piston[facing=east]")
    b.setblock(8565, 181, 6192, "redstone_block")
    b.setblock(8566, 181, 6192, "piston[facing=east]")
    b.setblock(8569, 181, 6192, "redstone_block")
    b.setblock(8570, 181, 6192, "sticky_piston[facing=east]")
    b.setblock(8574, 181, 6192, "piston[facing=up]")
    b.setblock(8578, 181, 6192, "sticky_piston[facing=south]")
    b.setblock(8582, 181, 6192, "piston[facing=west]")
    #    Note blocks on four different instrument bases (unpowered, silent).
    b.fill(8562, 181, 6194, 8577, 181, 6194, "note_block")
    b.fill(8562, 180, 6194, 8565, 180, 6194, "gold_block")
    b.fill(8566, 180, 6194, 8569, 180, 6194, "iron_block")
    b.fill(8570, 180, 6194, 8573, 180, 6194, "packed_ice")
    b.fill(8574, 180, 6194, 8577, 180, 6194, "bone_block")
    #    Rails: plain, unpowered golden, powered golden (on redstone blocks), detector, activator.
    b.fill(8560, 181, 6196, 8580, 181, 6196, "rail[shape=east_west]")
    b.fill(8560, 181, 6198, 8580, 181, 6198, "powered_rail[shape=east_west,powered=false]")
    b.fill(8560, 181, 6200, 8580, 181, 6200, "powered_rail[shape=east_west,powered=false]")
    b.fill(8560, 180, 6200, 8580, 180, 6200, "redstone_block")
    b.fill(8560, 181, 6202, 8580, 181, 6202, "detector_rail[shape=east_west,powered=false]")
    b.fill(8560, 181, 6204, 8580, 181, 6204, "activator_rail[shape=east_west,powered=false]")

    # 10. Block-entity menagerie rows z=6208..6232 (all y=181 on the hall floor).
    for x in range(8560, 8580, 2):            # 10 chests
        b.setblock(x, 181, 6208, "chest")
    for x in range(8584, 8606, 2):            # 11 trapped chests
        b.setblock(x, 181, 6208, "trapped_chest")
    for x in range(8560, 8592, 2):            # 16 barrels
        b.setblock(x, 181, 6210, "barrel")
    for i, color in enumerate(F_SHULKERS):    # 17 coloured shulker boxes
        b.setblock(8560 + 2 * i, 181, 6212, color)
    b.fill(8560, 181, 6214, 8574, 181, 6214, "hopper")  # 15 hoppers
    appliances = [
        (8560, "furnace"), (8562, "furnace"), (8564, "blast_furnace"), (8566, "blast_furnace"),
        (8568, "smoker"), (8570, "smoker"), (8574, "brewing_stand"), (8578, "brewing_stand"),
        (8582, "brewing_stand"), (8588, "cauldron"), (8592, "cauldron"), (8596, "cauldron"),
    ]
    for x, block in appliances:
        b.setblock(x, 181, 6216, block)
    for x in range(8562, 8586, 4):            # 6 enchanting tables
        b.setblock(x, 181, 6218, "enchanting_table")
    for x in (8562, 8568, 8574, 8580):        # 4 bells
        b.setblock(x, 181, 6220, "bell[attachment=floor,facing=north]")
    anvils = [
        (8562, "anvil"), (8566, "chipped_anvil"), (8570, "damaged_anvil"),
        (8574, "anvil[facing=east]"), (8578, "anvil[facing=south]"), (8582, "anvil[facing=west]"),
    ]
    for x, block in anvils:
        b.setblock(x, 181, 6222, block)
    beehives = [
        (8562, "beehive"), (8566, "beehive"), (8570, "beehive[facing=east]"),
        (8574, "bee_nest"), (8578, "bee_nest[facing=east]"),
    ]
    for x, block in beehives:
        b.setblock(x, 181, 6224, block)
    for x in range(8562, 8586, 3):            # 8 decorated pots
        b.setblock(x, 181, 6226, "decorated_pot")
    for i, color in enumerate(F_BANNERS):     # 13 coloured standing banners
        b.setblock(8562 + 4 * i, 181, 6228, f"{color}_banner")
    for x in (8562, 8566, 8570, 8574):        # 4 lecterns
        b.setblock(x, 181, 6230, "lectern")
    for x in (8562, 8566, 8570, 8574, 8578):  # 5 tripwire hooks
        b.setblock(x, 181, 6232, "tripwire_hook")

    # 11. Cooling strip along the east side: ice channel (x=8626..8628) at floor level and
    #     an enclosed glass/water tank (x=8630..8634, z=6159..6239, y=181..184).
    b.fill(8626, 180, 6158, 8626, 180, 6238, "blue_ice")
    b.fill(8627, 180, 6158, 8627, 180, 6238, "packed_ice")
    b.fill(8628, 180, 6158, 8628, 180, 6238, "polished_deepslate")
    b.fill(8630, 181, 6159, 8630, 184, 6239, "glass")
    b.fill(8634, 181, 6159, 8634, 184, 6239, "glass")
    b.fill(8630, 184, 6160, 8634, 184, 6238, "glass")
    b.fill(8630, 181, 6159, 8634, 184, 6159, "glass")
    b.fill(8630, 181, 6239, 8634, 184, 6239, "glass")
    # Water last: the tank is already fully enclosed, so the sources cannot flow.
    b.fill(8631, 181, 6160, 8633, 183, 6238, "water")

    rows = []
    for i, shot in enumerate(F_SHOTS):
        row: dict = {
            "id": shot["id"],
            "time": shot["time"],
            "pose": list(shot["pose"]),
            "warmup": shot["warmup"],
            "samples": 1,
            "settle": "built",
            "capture": True,
        }
        if "motion" in shot:
            row["motion"] = dict(shot["motion"])
        if shot.get("motionDuringCapture"):
            row["motionDuringCapture"] = True
        if i == 0:
            row["commands"] = list(b.cmds)
        rows.append(row)

    doc = {
        "_comment": (
            "Redstone Foundry: deterministic static redstone + block-entity display hall at "
            "(8600, 180, 6200). 570 redstone lamps (285 lit by redstone blocks), copper bulbs, "
            "repeater/comparator lanes, observers, pistons, note blocks, rails, 17 shulker colours, "
            "chests/barrels/hoppers/enchanting tables/bells/anvils/beehives/pots/banners/lecterns, "
            "and an enclosed glass+water tank beside blue/packed ice. No clocks or observers "
            "looking at changing blocks. Built by the first row only; later rows are camera-only. "
            "No profile block: launch knobs belong to the suite. Generated by "
            "eval/scenarios/showcase/build_stress_scenes.py; see notes-stress.md."
        ),
        "_generator": "eval/scenarios/showcase/build_stress_scenes.py",
        "_scene": {
            "name": "redstone-foundry",
            "site": {"x": F_CX, "y": F_FLOOR_Y, "z": F_CZ},
            "clear_box": {"x": [F_CLEAR[0], F_CLEAR[3]], "y": [F_CLEAR[1], F_CLEAR[4]],
                          "z": [F_CLEAR[2], F_CLEAR[5]]},
            "forceload_block_range": list(F_FORCELOAD),
            "forceload_chunks": ((F_FORCELOAD[2] >> 4) - (F_FORCELOAD[0] >> 4) + 1)
            * ((F_FORCELOAD[3] >> 4) - (F_FORCELOAD[1] >> 4) + 1),
            "lamps": 570,
            "lamps_lit": 285,
            "shots": {shot["id"]: shot["intent"] for shot in F_SHOTS},
        },
        "pose": list(F_SHOTS[0]["pose"]),
        "scenarios": rows,
    }
    spec = {
        "file": FOUNDRY_FILE,
        "doc": doc,
        "clear": F_CLEAR,
        "forceload": F_FORCELOAD,
        "bounds": (8546, 170, 6146, 8654, 192, 6254),
        "mob_range": None,
        "min_camera_entity_gap": None,
        "expected_shots": [shot["id"] for shot in F_SHOTS],
        "entity_types": set(),
        "require_summon_nbt": False,
        "summon_count": 0,
        "mob_count": 0,
        "hero_framing": {
            "shot": "foundry-hero",
            "matrix": F_HERO_MATRIX,
            "vfov_deg": F_HERO_VFOV_DEG,
            "aspect": F_HERO_ASPECT,
            "min_width_fraction": F_HERO_MIN_WIDTH_FRACTION,
            "min_height_fraction": F_HERO_MIN_HEIGHT_FRACTION,
            "max_abs_ndc": F_HERO_MAX_ABS_NDC,
        },
    }
    return spec


# ---------------------------------------------------------------------------
# Validation (no Minecraft process involved)
# ---------------------------------------------------------------------------
def _expand_box(x1: int, y1: int, z1: int, x2: int, y2: int, z2: int) -> list[tuple[int, int, int]]:
    return [
        (x, y, z)
        for x in range(x1, x2 + 1)
        for y in range(y1, y2 + 1)
        for z in range(z1, z2 + 1)
    ]


def _parse_pose(value, where: str, errors: list[str]) -> tuple[float, float, float, float, float] | None:
    if not isinstance(value, list) or len(value) != 5 or not all(
        isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) for v in value
    ):
        errors.append(f"{where}: pose must be five finite numbers [x,y,z,yaw,pitch]")
        return None
    x, y, z, yaw, pitch = (float(v) for v in value)
    if not (-90.0 <= pitch <= 90.0):
        errors.append(f"{where}: pitch {pitch} outside [-90, 90]")
    if not (-360.0 <= yaw <= 360.0):
        errors.append(f"{where}: yaw {yaw} outside [-360, 360]")
    return x, y, z, yaw, pitch


def _project_to_ndc(pose, point, vfov_deg: float, aspect: float):
    """Project a world point through the Minecraft camera basis to NDC (y up), or None if behind."""
    px, py, pz, yaw, pitch = pose
    y = math.radians(yaw)
    p = math.radians(pitch)
    fwd = (-math.sin(y) * math.cos(p), -math.sin(p), math.cos(y) * math.cos(p))
    right = (-math.cos(y), 0.0, -math.sin(y))
    up = (
        right[1] * fwd[2] - right[2] * fwd[1],
        right[2] * fwd[0] - right[0] * fwd[2],
        right[0] * fwd[1] - right[1] * fwd[0],
    )
    vx, vy, vz = point[0] - px, point[1] - (py + 1.62), point[2] - pz
    depth = vx * fwd[0] + vy * fwd[1] + vz * fwd[2]
    if depth <= 0.01:
        return None
    sx = vx * right[0] + vy * right[1] + vz * right[2]
    sy = vx * up[0] + vy * up[1] + vz * up[2]
    th = math.tan(math.radians(vfov_deg) / 2.0)
    tw = th * aspect
    return sx / depth / tw, sy / depth / th, depth


def _check_hero_framing(pose, motion, occupied, framing: dict, where: str):
    """Validate the hero framing offline: whole matrix in frame, large enough, unobstructed.

    Returns (errors, metrics).  No Minecraft process is involved: the occupancy grid is the
    one implied by the validated build commands.
    """
    errors: list[str] = []
    if any(abs(float(v)) > 0.0 for v in (motion or {}).values()):
        errors.append(f"{where}: hero-framing gate requires a static pose (motion is non-zero)")
    x0, ty, z0, x1, _ty1, z1 = framing["matrix"]
    vfov = framing["vfov_deg"]
    aspect = framing["aspect"]
    corners = [(x0, ty, z0), (x1 + 1, ty, z0), (x1 + 1, ty, z1 + 1), (x0, ty, z1 + 1)]
    projected = [_project_to_ndc(pose, corner, vfov, aspect) for corner in corners]
    if any(p is None for p in projected):
        errors.append(f"{where}: a corner of the hero lamp matrix is behind the camera")
        return errors, {}
    nxs = [p[0] for p in projected]
    nys = [p[1] for p in projected]
    width_fraction = (max(nxs) - min(nxs)) / 2.0
    height_fraction = (max(nys) - min(nys)) / 2.0
    max_abs_ndc = max(max(abs(v) for v in nxs), max(abs(v) for v in nys))
    if max_abs_ndc > framing["max_abs_ndc"]:
        errors.append(
            f"{where}: hero lamp matrix leaves the frame (max |NDC| {max_abs_ndc:.3f} > "
            f"{framing['max_abs_ndc']:.2f} at {vfov:g} deg vfov, aspect {aspect:.3f})"
        )
    if width_fraction < framing["min_width_fraction"]:
        errors.append(
            f"{where}: hero lamp matrix spans only {width_fraction:.3f} of the frame width "
            f"(< {framing['min_width_fraction']:.2f})"
        )
    if height_fraction < framing["min_height_fraction"]:
        errors.append(
            f"{where}: hero lamp matrix spans only {height_fraction:.3f} of the frame height "
            f"(< {framing['min_height_fraction']:.2f})"
        )

    px, py, pz, _yaw, _pitch = pose
    eye = (px, py + 1.62, pz)
    missing = 0
    blocked = 0
    visible = 0
    first_blocked = None
    for row in range(10):
        for col in range(57):
            lx, lz = x0 + col, z0 + 2 * row
            lamp_cell = (lx, ty - 1, lz)
            if lamp_cell not in occupied:
                missing += 1
                continue
            target = (lx + 0.5, ty - 0.01, lz + 0.5)
            dx, dy, dz = target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]
            distance = math.sqrt(dx * dx + dy * dy + dz * dz)
            steps = max(1, int(distance / 0.1))
            blocked_here = False
            for s in range(1, steps + 1):
                f = s / (steps + 1.0)
                cell = (
                    math.floor(eye[0] + dx * f),
                    math.floor(eye[1] + dy * f),
                    math.floor(eye[2] + dz * f),
                )
                if cell == lamp_cell:
                    continue
                if cell in occupied:
                    blocked_here = True
                    if first_blocked is None:
                        first_blocked = (cell, lx, lz)
                    break
            if blocked_here:
                blocked += 1
            else:
                visible += 1
    if missing:
        errors.append(f"{where}: hero matrix is missing {missing} of 570 lamp cells")
    if blocked:
        cell, lx, lz = first_blocked
        errors.append(
            f"{where}: {blocked} of 570 lamp top centres are occluded from the eye "
            f"(first blocking cell {cell} on the ray to lamp column (x={lx}, z={lz}))"
        )
    metrics = {
        "shot": framing["shot"],
        "width_fraction": round(width_fraction, 4),
        "height_fraction": round(height_fraction, 4),
        "max_abs_ndc": round(max_abs_ndc, 4),
        "visible_lamp_centres": visible,
        "lamp_centres": 570,
        "blocked_lamp_centres": blocked,
        "missing_lamp_cells": missing,
        "depth_range": (round(min(p[2] for p in projected), 2), round(max(p[2] for p in projected), 2)),
    }
    return errors, metrics


def validate_scene(spec: dict, jar_blocks: set[str] | None, jar_entities: set[str] | None,
                   jar_state_texts: dict[str, str] | None) -> tuple[list[str], dict]:
    """Validate schema, commands, geometry, poses and entity placement."""
    errors: list[str] = []
    doc = spec["doc"]
    name = spec["file"]
    clear = spec["clear"]
    cx0, cy0, cz0, cx1, cy1, cz1 = clear
    clear_volume = (cx1 - cx0 + 1) * (cy1 - cy0 + 1) * (cz1 - cz0 + 1)

    scenarios = doc.get("scenarios")
    if not isinstance(scenarios, list) or not scenarios:
        return [f"{name}: scenarios[] missing or empty"], {}

    occupied: set[tuple[int, int, int]] = set()
    air_fill_volume = 0
    kinds: Counter[str] = Counter()
    blocks_used: set[str] = set()
    state_uses: dict[str, set[str]] = {}
    summons: list[tuple[str, float, float, float]] = []
    kill_targets: list[tuple[str, int]] = []
    max_fill_volume = 0
    first_row_commands = 0
    ids: list[str] = []
    cam_columns: list[tuple[float, float]] = []
    cam_points: list[tuple[float, float, float]] = []
    poses_by_id: dict[str, tuple[float, float, float, float, float]] = {}
    motions_by_id: dict[str, dict[str, float]] = {}
    first_summon_at: int | None = None
    last_kill_at: int | None = None

    def inside_clear(x: int, y: int, z: int) -> bool:
        return cx0 <= x <= cx1 and cy0 <= y <= cy1 and cz0 <= z <= cz1

    def note_state(block_id: str, states: str | None) -> None:
        if not states:
            return
        for part in states.split(","):
            if "=" not in part:
                errors.append(f"{name}: malformed block state '{part}' on {block_id}")
                continue
            key, value = part.split("=", 1)
            state_uses.setdefault(block_id, set()).add(f"{key}={value}")

    for row_index, row in enumerate(scenarios):
        where = f"{name} row[{row_index}]"
        if not isinstance(row, dict):
            errors.append(f"{where}: not an object")
            continue
        unknown = set(row) - ALLOWED_ROW_KEYS
        if unknown:
            errors.append(f"{where}: unknown keys {sorted(unknown)}")
        rid = row.get("id")
        if not isinstance(rid, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{2,48}", rid):
            errors.append(f"{where}: id '{rid}' must be lowercase kebab-case")
        else:
            ids.append(rid)
        for key in ("time", "warmup", "samples"):
            if not isinstance(row.get(key), int) or isinstance(row.get(key), bool):
                errors.append(f"{where}: {key} must be an integer")
        if isinstance(row.get("warmup"), int) and not (30 <= row["warmup"] <= 900):
            errors.append(f"{where}: warmup {row.get('warmup')} outside [30, 900]")
        if row.get("samples") != 1:
            errors.append(f"{where}: samples must be 1 for reproducible showcase captures")
        if row.get("settle") != "built":
            errors.append(f"{where}: settle must be 'built'")
        if row.get("capture") is not True:
            errors.append(f"{where}: capture must be true")
        pose = _parse_pose(row.get("pose"), where, errors)
        motion = row.get("motion")
        md = {"yawDegPerFrame": 0.0, "pitchDegPerFrame": 0.0,
              "dxPerFrame": 0.0, "dyPerFrame": 0.0, "dzPerFrame": 0.0}
        if motion is not None:
            if not isinstance(motion, dict) or not motion:
                errors.append(f"{where}: motion must be a non-empty object")
            else:
                for key, value in motion.items():
                    if key not in ALLOWED_MOTION_KEYS:
                        errors.append(f"{where}: unknown motion key '{key}'")
                    elif not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value):
                        errors.append(f"{where}: motion.{key} must be finite")
                    else:
                        md[key] = float(value)
        if "motionDuringCapture" in row and motion is None:
            errors.append(f"{where}: motionDuringCapture without motion")
        if pose is not None:
            px, py, pz, yaw, pitch = pose
            if isinstance(rid, str):
                poses_by_id[rid] = pose
                motions_by_id[rid] = md

            def check_camera(fx: float, fy: float, fz: float, tag: str) -> None:
                if not (cx0 <= fx <= cx1 and cy0 <= fy + 1.62 <= cy1 and cz0 <= fz <= cz1):
                    errors.append(f"{where} {tag}: camera ({fx:.2f},{fy:.2f},{fz:.2f}) leaves the cleared box")
                feet_cell = (math.floor(fx), math.floor(fy), math.floor(fz))
                eye_cell = (math.floor(fx), math.floor(fy + 1.62), math.floor(fz))
                for cell, what in ((feet_cell, "feet"), (eye_cell, "eye")):
                    if cell in occupied:
                        errors.append(f"{where} {tag}: camera {what} cell {cell} is inside a placed block")
                if py < A_FLOOR_Y + 1.0 and spec["mob_range"] is not None:
                    errors.append(f"{where}: pose y {py} below the arena floor surface")

            frames = (row.get("warmup", 0) if isinstance(row.get("warmup"), int) else 0)
            frames += MOTION_TRAIL_FRAMES
            moving = any(abs(v) > 0 for v in md.values())
            frame_range = range(0, frames + 1) if moving else range(0, 1)
            for f in frame_range:
                fx = px + md["dxPerFrame"] * f
                fy = py + md["dyPerFrame"] * f
                fz = pz + md["dzPerFrame"] * f
                check_camera(fx, fy, fz, f"frame+{f}")
                cam_columns.append((fx, fz))
                # Player/entity position (feet) is what ChunkMap's tracking distance uses.
                cam_points.append((fx, fy, fz))

        commands = row.get("commands")
        if commands is not None:
            if not isinstance(commands, list) or not commands:
                errors.append(f"{where}: commands must be a non-empty array when present")
            elif row_index != 0:
                errors.append(f"{where}: only the first row may carry commands (build is once per launch)")
            else:
                first_row_commands = len(commands)
                for ci, command in enumerate(commands):
                    cw = f"{where} cmd[{ci}]"
                    if not isinstance(command, str) or not command or command.startswith("/") \
                            or "\n" in command or "\r" in command or not command.isascii():
                        errors.append(f"{cw}: command must be a single ASCII line without leading '/'")
                        continue
                    m = FILL_RE.match(command)
                    if m:
                        x1, y1, z1, x2, y2, z2 = (int(m.group(i)) for i in range(1, 7))
                        block = m.group(7)
                        states = m.group(8)
                        if not (x1 <= x2 and y1 <= y2 and z1 <= z2):
                            errors.append(f"{cw}: fill corners not ascending")
                        vol = (x2 - x1 + 1) * (y2 - y1 + 1) * (z2 - z1 + 1)
                        max_fill_volume = max(max_fill_volume, vol)
                        if vol > 32768:
                            errors.append(f"{cw}: fill volume {vol} > 32768")
                        if not all(inside_clear(x, y, z) for x, y, z in
                                   ((x1, y1, z1), (x2, y2, z2))):
                            errors.append(f"{cw}: fill {block} leaves the cleared box")
                        if block == "air":
                            if states:
                                errors.append(f"{cw}: air fill with block states")
                            air_fill_volume += vol
                            kinds["fill-air"] += 1
                        else:
                            blocks_used.add(block)
                            note_state(block, states)
                            kinds["fill"] += 1
                            occupied.update(_expand_box(x1, y1, z1, x2, y2, z2))
                        continue
                    m = SETBLOCK_RE.match(command)
                    if m:
                        x, y, z = int(m.group(1)), int(m.group(2)), int(m.group(3))
                        block, states = m.group(4), m.group(5)
                        if not inside_clear(x, y, z):
                            errors.append(f"{cw}: setblock {block} leaves the cleared box")
                        blocks_used.add(block)
                        note_state(block, states)
                        kinds["setblock"] += 1
                        occupied.add((x, y, z))
                        continue
                    m = SUMMON_RE.match(command)
                    if m:
                        if first_summon_at is None:
                            first_summon_at = ci
                        kind = m.group(1)
                        x, y, z = (float(m.group(i)) for i in (2, 3, 4))
                        nbt = m.group(5)
                        summons.append((kind, x, y, z))
                        kinds["summon"] += 1
                        if spec["entity_types"] and kind not in spec["entity_types"]:
                            errors.append(f"{cw}: unexpected summoned entity '{kind}'")
                        if spec["require_summon_nbt"]:
                            for tag in REQUIRED_MOB_NBT:
                                if tag not in nbt:
                                    errors.append(f"{cw}: summon {kind} missing {tag}")
                        if spec["mob_range"] is not None:
                            if not (cx0 <= x <= cx1 and cz0 <= z <= cz1):
                                errors.append(f"{cw}: summon outside cleared box")
                            r = math.hypot(x - A_CX, z - A_CZ)
                            if r > 42.3:
                                errors.append(f"{cw}: summon {kind} at radius {r:.2f} outside the tiers")
                            cell = (math.floor(x), math.floor(y), math.floor(z))
                            head = (math.floor(x), math.floor(y) + 1, math.floor(z))
                            if cell in occupied or head in occupied:
                                errors.append(f"{cw}: summon {kind} at {x:.2f},{y:.2f},{z:.2f} is inside a block")
                        continue
                    m = KILL_RE.match(command)
                    if m:
                        last_kill_at = ci
                        kx, ky, kz, kind, radius = int(m.group(1)), int(m.group(2)), int(m.group(3)), m.group(4), int(m.group(5))
                        kill_targets.append((kind, radius))
                        kinds["kill"] += 1
                        if (kx, ky, kz) != (A_CX, A_FLOOR_Y, A_CZ) and (kx, ky, kz) != (F_CX, F_FLOOR_Y, F_CZ):
                            errors.append(f"{cw}: kill not positioned at this scene's own site")
                        if kind == "player":
                            errors.append(f"{cw}: kill targets players")
                        if not (8 <= radius <= 64):
                            errors.append(f"{cw}: kill radius {radius} outside [8, 64]")
                        continue
                    m = FORCELOAD_RE.match(command)
                    if m:
                        fx1, fz1, fx2, fz2 = (int(m.group(i)) for i in range(1, 5))
                        kinds["forceload"] += 1
                        want = spec["forceload"]
                        if (min(fx1, fx2), min(fz1, fz2), max(fx1, fx2), max(fz1, fz2)) != want:
                            errors.append(f"{cw}: forceload {command} != expected block range {want}")
                        n_chunks = ((fx2 >> 4) - (fx1 >> 4) + 1) * ((fz2 >> 4) - (fz1 >> 4) + 1)
                        if n_chunks > 256:
                            errors.append(f"{cw}: forceload covers {n_chunks} chunks (> 256)")
                        continue
                    if GAMERULE_RE.match(command) or DIFFICULTY_RE.match(command) or WEATHER_RE.match(command):
                        kinds["rule"] += 1
                        continue
                    errors.append(f"{cw}: unrecognised command: {command[:120]}")

    if len(set(ids)) != len(ids):
        errors.append(f"{name}: duplicate scenario ids")
    if ids != spec["expected_shots"]:
        errors.append(f"{name}: shot ids {ids} != expected {spec['expected_shots']}")
    if first_row_commands == 0:
        errors.append(f"{name}: first row carries no commands")

    # Clear pass must cover the whole cleared box exactly.
    if air_fill_volume != clear_volume:
        errors.append(f"{name}: air fills total {air_fill_volume} != cleared box volume {clear_volume}")
    if not occupied:
        errors.append(f"{name}: no blocks were placed")
    # /forceload takes block coordinates and loads every chunk they touch; it must cover the
    # cleared box both at block level and therefore at chunk level.
    fx1, fz1, fx2, fz2 = spec["forceload"]
    if not (fx1 <= cx0 and cx1 <= fx2 and fz1 <= cz0 and cz1 <= fz2):
        errors.append(f"{name}: forceload block range does not cover the cleared box")
    if (fx1 >> 4) != (cx0 >> 4) or (fx2 >> 4) != (cx1 >> 4) or (fz1 >> 4) != (cz0 >> 4) \
            or (fz2 >> 4) != (cz1 >> 4):
        errors.append(f"{name}: forceload range must be the exact block range of the cleared box")

    # Bounds of all placed blocks must stay inside the clear box; report the real bbox.
    xs = [c[0] for c in occupied]
    ys = [c[1] for c in occupied]
    zs = [c[2] for c in occupied]
    bbox = (min(xs), min(ys), min(zs), max(xs), max(ys), max(zs)) if occupied else (0, 0, 0, 0, 0, 0)
    if occupied and not (cx0 <= bbox[0] and bbox[3] <= cx1 and cy0 <= bbox[1] and bbox[4] <= cy1
                         and cz0 <= bbox[2] and bbox[5] <= cz1):
        errors.append(f"{name}: placed-block bbox {bbox} leaves the cleared box {clear}")

    # Offline hero-framing gate (Foundry only): the 570-lamp matrix must be whole,
    # large and unobstructed in the declared reference frame.
    hero_metrics = None
    framing = spec.get("hero_framing")
    if framing is not None:
        hero_id = framing["shot"]
        hero_pose = poses_by_id.get(hero_id)
        if hero_pose is None:
            errors.append(f"{name}: hero-framing shot '{hero_id}' is missing or has no valid pose")
        else:
            hero_errors, hero_metrics = _check_hero_framing(
                hero_pose, motions_by_id.get(hero_id), occupied, framing, f"{name} {hero_id}"
            )
            errors += hero_errors

    # Entity accounting.
    entity_counts = Counter(s[0] for s in summons)
    mob_count = sum(v for k, v in entity_counts.items() if k != "armor_stand")
    if spec["mob_range"] is not None:
        lo, hi = spec["mob_range"]
        if not (lo <= mob_count <= hi):
            errors.append(f"{name}: mob count {mob_count} outside [{lo}, {hi}]")
    if len(summons) != spec["summon_count"] or mob_count != spec["mob_count"]:
        errors.append(f"{name}: summon accounting {len(summons)}/{mob_count} != expected "
                      f"{spec['summon_count']}/{spec['mob_count']}")
    # Every cleanup type must be a type this scene owns (or generic item/orb hygiene).
    owned = set(entity_counts) | {"item", "experience_orb"}
    cleaned = {kind for kind, _radius in kill_targets}
    for kind, _radius in kill_targets:
        if kind not in owned:
            errors.append(f"{name}: kill targets '{kind}' which this scene never summons")
    for kind in sorted(entity_counts):
        if kind not in cleaned:
            errors.append(f"{name}: summoned entity type '{kind}' has no scoped cleanup kill")
    if first_summon_at is not None and last_kill_at is not None and last_kill_at > first_summon_at:
        errors.append(f"{name}: a cleanup kill runs after the first summon (frame {last_kill_at} > {first_summon_at})")
    if spec["require_summon_nbt"]:
        for kind in entity_counts:
            if kind not in spec["entity_types"]:
                errors.append(f"{name}: summoned entity type '{kind}' not declared")
    # Cameras must not share a column with an entity body.
    gap = spec["min_camera_entity_gap"]
    if gap is not None:
        for kind, x, y, z in summons:
            for lx, lz in cam_columns:
                if (x - lx) ** 2 + (z - lz) ** 2 < gap ** 2:
                    errors.append(
                        f"{name}: {kind} at ({x:.2f},{z:.2f}) within {gap} blocks of a camera column "
                        f"({lx:.2f},{lz:.2f})"
                    )
                    break
        # The server only sends an entity to a client inside its clientTrackingRange.
        # The shortest range among this roster is 8 chunks = 128 blocks (rabbit,
        # hoglin, zombified piglin); keep every camera eye well inside it so the
        # hero/aerial shots see the full horde rather than a partial one.
        for kind, x, y, z in summons:
            nearest = min(
                ((x - px) ** 2 + (y - py) ** 2 + (z - pz) ** 2) ** 0.5
                for px, py, pz in cam_points
            )
            if nearest > 124.0:
                errors.append(
                    f"{name}: {kind} at ({x:.1f},{y:.1f},{z:.1f}) is {nearest:.1f} blocks from a camera eye "
                    f"(> 124; outside the 128-block tracking range of hoglin/rabbit/zombified_piglin)"
                )
                break

    # Optional 26.4-client-jar ID / state verification.
    if jar_blocks is not None and jar_entities is not None:
        for block in sorted(blocks_used):
            if block not in jar_blocks:
                errors.append(f"{name}: block minecraft:{block} has no blockstate in the 26.4 client jar")
        for kind in sorted(entity_counts):
            if jar_entities is not None and kind not in jar_entities:
                errors.append(f"{name}: entity minecraft:{kind} has no lang/entity key in the 26.4 client jar")
        if jar_state_texts is not None:
            for block, uses in sorted(state_uses.items()):
                text = jar_state_texts.get(block, "")
                for use in sorted(uses):
                    if f'"{use}' not in text and f',{use}' not in text and f'"{use}"' not in text:
                        errors.append(f"{name}: state '{use}' not found in 26.4 blockstate json for {block}")

    metrics = {
        "file": name,
        "scenarios": len(scenarios),
        "first_row_commands": first_row_commands,
        "commands_by_kind": dict(sorted(kinds.items())),
        "max_fill_volume": max_fill_volume,
        "air_fill_volume": air_fill_volume,
        "clear_volume": clear_volume,
        "placed_blocks": len(occupied),
        "placed_bbox": bbox,
        "summons": len(summons),
        "mobs": mob_count,
        "entity_counts": dict(sorted(entity_counts.items())),
        "distinct_blocks": len(blocks_used),
        "blocks": sorted(blocks_used),
        "shots": ids,
        "hero_framing": hero_metrics,
    }
    return errors, metrics


def load_jar_sets(jar_path: Path) -> tuple[set[str] | None, set[str] | None, dict[str, str] | None]:
    if not jar_path.is_file():
        return None, None, None
    with zipfile.ZipFile(jar_path) as z:
        names = z.namelist()
        prefix = "assets/minecraft/blockstates/"
        blocks = {n[len(prefix):-len(".json")] for n in names if n.startswith(prefix) and n.endswith(".json")}
        lang = json.loads(z.read("assets/minecraft/lang/en_us.json").decode("utf-8"))
        entities = {k[len("entity.minecraft."):] for k in lang if k.startswith("entity.minecraft.")}
        used_guess = {
            "redstone_lamp", "repeater", "comparator", "observer", "piston", "sticky_piston",
            "note_block", "hopper", "chest", "trapped_chest", "barrel", "shulker_box",
            "enchanting_table", "bell", "anvil", "chipped_anvil", "damaged_anvil", "beehive",
            "bee_nest", "decorated_pot", "lectern", "tripwire_hook", "mushroom_stem",
            "powered_rail", "detector_rail", "activator_rail", "rail", "copper_bulb",
            "white_banner",
        }
        state_texts: dict[str, str] = {}
        for name in names:
            if not name.startswith(prefix) or not name.endswith(".json"):
                continue
            block = name[len(prefix):-len(".json")]
            if block in used_guess or block.endswith("_banner") or block.endswith("_shulker_box") \
                    or block in ("redstone_lamp", "copper_bulb"):
                state_texts[block] = z.read(name).decode("utf-8")
    return blocks, entities, state_texts


def formatted(doc: dict) -> str:
    return json.dumps(doc, indent=2, ensure_ascii=True) + "\n"


def _find_jar() -> Path:
    candidates = [DEFAULT_JAR, REPO_ROOT / "tools" / "minecraft-client.jar"]
    for c in candidates:
        if c.is_file():
            return c
    return DEFAULT_JAR


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="validate the on-disk files, write nothing")
    parser.add_argument("--no-jar", action="store_true", help="skip 26.4 client jar ID verification")
    parser.add_argument("--jar", type=Path, default=None, help="path to the Minecraft 26.4 client jar")
    args = parser.parse_args(argv)

    jar_path = args.jar if args.jar is not None else _find_jar()
    jar_blocks = jar_entities = jar_state_texts = None
    if not args.no_jar:
        jar_blocks, jar_entities, jar_state_texts = load_jar_sets(jar_path)
        if jar_blocks is None:
            print(f"warning: 26.4 client jar not found at {jar_path}; skipping ID verification", file=sys.stderr)

    built = [build_arena(), build_foundry()]
    all_errors: list[str] = []
    all_metrics: list[dict] = []
    for spec in built:
        target = HERE / spec["file"]
        if args.check:
            if not target.is_file():
                all_errors.append(f"{spec['file']}: missing on disk")
                continue
            try:
                doc = json.loads(target.read_text(encoding="utf-8"))
            except Exception as exc:  # noqa: BLE001 - report every parse failure
                all_errors.append(f"{spec['file']}: JSON parse failed: {exc}")
                continue
            if doc != spec["doc"]:
                all_errors.append(f"{spec['file']}: on-disk content differs from generator output (regenerate)")
            spec = dict(spec, doc=doc)
        errors, metrics = validate_scene(spec, jar_blocks, jar_entities, jar_state_texts)
        all_errors += errors
        all_metrics.append(metrics)

    for spec in built:
        if args.check:
            continue
        target = HERE / spec["file"]
        text = formatted(spec["doc"])
        target.write_text(text, encoding="utf-8", newline="\n")

    for metrics in all_metrics:
        print(
            f"{metrics['file']}: scenarios={metrics['scenarios']} firstRowCommands={metrics['first_row_commands']} "
            f"kinds={metrics['commands_by_kind']}"
        )
        print(
            f"  maxFillVolume={metrics['max_fill_volume']} clearVolume={metrics['clear_volume']} "
            f"placedBlocks={metrics['placed_blocks']} bbox={metrics['placed_bbox']} distinctBlocks={metrics['distinct_blocks']}"
        )
        print(
            f"  summons={metrics['summons']} mobs={metrics['mobs']} entities={metrics['entity_counts']}"
        )
        print(f"  shots={metrics['shots']}")
        hf = metrics.get("hero_framing")
        if hf:
            print(
                f"  heroFraming={hf['shot']} matrixWidthFraction={hf['width_fraction']} "
                f"matrixHeightFraction={hf['height_fraction']} maxAbsNDC={hf['max_abs_ndc']} "
                f"visibleLampCentres={hf['visible_lamp_centres']}/{hf['lamp_centres']} "
                f"depthRange={hf['depth_range']}"
            )

    if all_errors:
        print(f"\nVALIDATION FAILED ({len(all_errors)} error(s)):", file=sys.stderr)
        for err in all_errors:
            print("  - " + err, file=sys.stderr)
        return 1
    mode = "checked" if args.check else "wrote + validated"
    print(f"\nOK: {mode} {len(built)} showcase scene files"
          + ("" if args.no_jar else f" (IDs verified against {jar_path})"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
