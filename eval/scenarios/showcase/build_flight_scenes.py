#!/usr/bin/env python3
"""Author the two deterministic in-world showcase scenes.

Writes (next to this file):
  05_crystalline_cavern.json
  06_vista_skyloop.json

The script is the single source of truth for both the build commands and the
camera/path invariants.  It does not launch, contact, or instrument a client.
Run ``python eval/scenarios/showcase/build_flight_scenes.py --check`` to
validate the generated JSON and the occupancy/path checks without rewriting.
"""

from __future__ import annotations

import argparse
import json
import math
import re
from pathlib import Path
from typing import Dict, Iterable, List, Sequence, Tuple

HERE = Path(__file__).resolve().parent
CAVERN_PATH = HERE / "05_crystalline_cavern.json"
VISTA_PATH = HERE / "06_vista_skyloop.json"

# Dx12BenchEntrypoint / bench.ps1 defaults: samples=1, sample stride=14,
# bench_frames=75 (entrypoint fallback 90), plus the 10-frame fps start delay.
# A non-parallel (matrix) capture therefore happens about warmup+88 frames
# after pose lock; a parallel capture immediately after the one sample, about
# warmup+3 frames.  Motion continues during capture when motionDuringCapture
# is true, so allow ~2 more frames for the presented-frame callback.
# An absolute worst case is 900 fps frames plus a 120-frame capture timeout.
# Checks below cover every frame through that worst case.
MATRIX_AFTER_WARMUP = 1 + 10 + 75 + 2
PARALLEL_AFTER_WARMUP = 1 + 2
MOVING_CAPTURE_SLACK = 3
# After warmup: one sample tick + the 10-frame fps start delay + up to 900 fps
# frames + up to 120 capture-timeout frames + slack.
WORST_CASE_EXTRA_FRAMES = 900 + 120 + 40
MAX_EYE = 1.62
CLEARANCE = 1.25

Box = Tuple[Tuple[int, int, int], Tuple[int, int, int]]
Point = Tuple[float, float, float]


class Builder:
    """Collect server-thread commands for one scene and model its solids."""

    def __init__(self, name: str, clear_boxes: Sequence[Box]):
        self.name = name
        self.clear_boxes = list(clear_boxes)
        self.commands: List[str] = []
        self.solid: set[Tuple[int, int, int]] = set()
        self.fill_count = 0
        self.max_fill = 0
        self.fill_volumes: List[int] = []
        self.boxes: List[tuple[str, Box]] = []

    @staticmethod
    def _norm(a: int, b: int) -> Tuple[int, int]:
        return (a, b) if a <= b else (b, a)

    def fill(self, x1: int, y1: int, z1: int, x2: int, y2: int, z2: int, block: str) -> None:
        x1, x2 = self._norm(x1, x2)
        y1, y2 = self._norm(y1, y2)
        z1, z2 = self._norm(z1, z2)
        vol = (x2 - x1 + 1) * (y2 - y1 + 1) * (z2 - z1 + 1)
        assert vol <= 32768, f"{self.name}: fill volume {vol} > 32768 at {x1,y1,z1}..{x2,y2,z2}"
        self.commands.append(
            f"fill {x1} {y1} {z1} {x2} {y2} {z2} {block}"
        )
        self.fill_count += 1
        self.max_fill = max(self.max_fill, vol)
        self.fill_volumes.append(vol)
        self.boxes.append(("fill", ((x1, y1, z1), (x2, y2, z2))))
        pure = block.split("[", 1)[0]
        assert pure.startswith("minecraft:"), block
        bid = pure.split(":", 1)[1]
        if bid == "air":
            for x in range(x1, x2 + 1):
                for y in range(y1, y2 + 1):
                    for z in range(z1, z2 + 1):
                        self.solid.discard((x, y, z))
        else:
            for x in range(x1, x2 + 1):
                for y in range(y1, y2 + 1):
                    for z in range(z1, z2 + 1):
                        self.solid.add((x, y, z))

    def setblock(self, x: int, y: int, z: int, block: str) -> None:
        self.commands.append(f"setblock {x} {y} {z} {block}")
        self.boxes.append(("setblock", ((x, y, z), (x, y, z))))
        pure = block.split("[", 1)[0]
        assert pure.startswith("minecraft:"), block
        bid = pure.split(":", 1)[1]
        if bid == "air":
            self.solid.discard((x, y, z))
        else:
            self.solid.add((x, y, z))


# ---------------------------------------------------------------------------
# Shared geometry helpers
# ---------------------------------------------------------------------------

def glass_ring(b: Builder, cx: int, cz: int, y0: int, y1: int, outer: int, inner: int,
               ns_block: str, ew_block: str) -> None:
    """Rectangular glass ring: hole half-width ``inner``, outer half-width ``outer``."""
    assert outer > inner >= 0
    # N/S strips span the full outer width and sit outside the hole in z.
    b.fill(cx - outer, y0, cz - outer, cx + outer, y1, cz - inner - 1, ns_block)
    b.fill(cx - outer, y0, cz + inner + 1, cx + outer, y1, cz + outer, ns_block)
    # E/W strips fill only the hole's z extent, so the four strips never overlap.
    b.fill(cx - outer, y0, cz - inner, cx - inner - 1, y1, cz + inner, ew_block)
    b.fill(cx + inner + 1, y0, cz - inner, cx + outer, y1, cz + inner, ew_block)


def stepped_octagon_ring(b: Builder, cx: int, cy: int, z0: int, z1: int, radius: int,
                         cut: int, tube: int, steps: int, block: str) -> None:
    """Axis-aligned voxel approximation of a colossal octagonal hoop in the X/Y plane.

    Cardinal beams are exact; each 45-degree corner is a staircase of ``steps``
    overlapping rectangular chunks.  The union is continuous and fits inside
    |x-cx| <= radius, |y-cy| <= radius.
    """
    d = radius - cut
    assert steps >= 1 and d % steps == 0, (radius, cut, steps)
    w = d // steps
    # cardinal beams
    b.fill(cx - cut, cy + radius - tube + 1, z0, cx + cut, cy + radius, z1, block)
    b.fill(cx - cut, cy - radius, z0, cx + cut, cy - radius + tube - 1, z1, block)
    b.fill(cx - radius, cy - cut, z0, cx - radius + tube - 1, cy + cut, z1, block)
    b.fill(cx + radius - tube + 1, cy - cut, z0, cx + radius, cy + cut, z1, block)
    # four diagonal corners, each mirrored from the top-left formula
    for j in range(steps):
        x_left0 = cx - radius + j * w
        x_left1 = x_left0 + w - 1
        x_right0 = cx + radius - (j + 1) * w + 1
        x_right1 = cx + radius - j * w
        y_top0 = cy + cut + j * w - (tube - 1)
        y_top1 = cy + cut + (j + 1) * w - 1
        y_bot0 = cy - cut - (j + 1) * w + 1
        y_bot1 = cy - cut - j * w + (tube - 1)
        b.fill(x_left0, y_top0, z0, x_left1, y_top1, z1, block)   # top-left
        b.fill(x_right0, y_top0, z0, x_right1, y_top1, z1, block)  # top-right
        b.fill(x_left0, y_bot0, z0, x_left1, y_bot1, z1, block)   # bottom-left
        b.fill(x_right0, y_bot0, z0, x_right1, y_bot1, z1, block)  # bottom-right


def inside_box(p: Point, box: Box) -> bool:
    (x1, y1, z1), (x2, y2, z2) = box
    x, y, z = p
    return x1 <= x <= x2 + 1 and y1 <= y <= y2 + 1 and z1 <= z <= z2 + 1


def covered_by_clear(box: Box, clear_boxes: Sequence[Box]) -> bool:
    """True when every integer cell of ``box`` is inside the cleared union."""
    (x1, y1, z1), (x2, y2, z2) = box
    for x in range(x1, x2 + 1):
        for y in range(y1, y2 + 1):
            for z in range(z1, z2 + 1):
                if not any(inside_box((x, y, z), c) for c in clear_boxes):
                    return False
    return True


def block_distance(p: Point, cell: Tuple[int, int, int]) -> float:
    """Euclidean distance from a point to the closed unit block AABB."""
    dx = max(cell[0] - p[0], 0.0, p[0] - (cell[0] + 1))
    dy = max(cell[1] - p[1], 0.0, p[1] - (cell[1] + 1))
    dz = max(cell[2] - p[2], 0.0, p[2] - (cell[2] + 1))
    return math.sqrt(dx * dx + dy * dy + dz * dz)


def clearance_at(b: Builder, eye: Point, radius: float = CLEARANCE) -> float:
    """Smallest distance from the eye point to any solid block nearby."""
    lo_x, lo_y, lo_z = math.floor(eye[0] - radius), math.floor(eye[1] - radius), math.floor(eye[2] - radius)
    hi_x, hi_y, hi_z = math.ceil(eye[0] + radius), math.ceil(eye[1] + radius), math.ceil(eye[2] + radius)
    best = radius + 1.0
    for x in range(lo_x, hi_x + 1):
        for y in range(lo_y, hi_y + 1):
            for z in range(lo_z, hi_z + 1):
                if (x, y, z) in b.solid:
                    best = min(best, block_distance(eye, (x, y, z)))
    return best


def pose_at(shot: dict, frame: int) -> Tuple[float, float, float, float, float]:
    """Apply the entrypoint's per-frame motion exactly as advanceMotionPerFrame does."""
    x, y, z, yaw, pitch = shot["pose"]
    m = shot.get("motion") or {}
    dyaw = float(m.get("yawDegPerFrame", 0.0))
    dpitch = float(m.get("pitchDegPerFrame", 0.0))
    dx = float(m.get("dxPerFrame", 0.0))
    dy = float(m.get("dyPerFrame", 0.0))
    dz = float(m.get("dzPerFrame", 0.0))
    yaw = ((yaw + dyaw * frame + 180.0) % 360.0) - 180.0
    pitch = max(-90.0, min(90.0, pitch + dpitch * frame))
    return x + dx * frame, y + dy * frame, z + dz * frame, yaw, pitch


def check_scene(name: str, b: Builder, shots: Sequence[dict], clear_boxes: Sequence[Box]) -> dict:
    """Assert build coverage, budgets, and camera path/clearance invariants."""
    # 1. Every build block lies inside a volume the scene first cleared with air.
    uncovered = [box for kind, box in b.boxes if not covered_by_clear(box, clear_boxes)]
    assert not uncovered, f"{name}: {len(uncovered)} build boxes outside cleared union, e.g. {uncovered[:3]}"
    # 2. Command and fill budgets (the heavy rebuild is the first row).
    assert len(b.commands) <= 120, f"{name}: {len(b.commands)} build/setup commands > 120"
    assert b.max_fill <= 32768, f"{name}: max fill {b.max_fill} > 32768"
    # 3. Camera invariants.
    path_report = {}
    for shot in shots:
        frames = [0]
        worst_case_frames = shot["warmup"] + WORST_CASE_EXTRA_FRAMES
        nominal_parallel = shot["warmup"] + PARALLEL_AFTER_WARMUP
        nominal_matrix = shot["warmup"] + MATRIX_AFTER_WARMUP
        if shot.get("motionDuringCapture"):
            nominal_parallel += MOVING_CAPTURE_SLACK
            nominal_matrix += MOVING_CAPTURE_SLACK
        nominal_frames = {0, nominal_parallel, nominal_matrix}
        if shot.get("motion"):
            # Check every rendered frame from pose lock through the worst case,
            # not just the nominal capture frames: the worst case includes 900
            # fps frames and the 120-frame capture timeout, so a translating path
            # that crosses an arch or approaches a wall is covered frame by frame.
            frames = list(range(0, worst_case_frames + 1))
        nominal_pts = []
        worst_min = None
        for f in frames:
            x, y, z, yaw, pitch = pose_at(shot, f)
            eye = (x, y + MAX_EYE, z)
            d = clearance_at(b, eye)
            if d < CLEARANCE:
                raise AssertionError(
                    f"{name}/{shot['id']}: eye clearance {d:.2f} < {CLEARANCE} at frame {f} "
                    f"pose=({x:.2f},{y:.2f},{z:.2f},{yaw:.1f},{pitch:.1f})"
                )
            assert any(inside_box(eye, c) for c in clear_boxes), (
                f"{name}/{shot['id']}: eye {eye} leaves cleared/built volume at frame {f}"
            )
            if worst_min is None or d < worst_min[0]:
                worst_min = (d, f)
            if f in nominal_frames:
                nominal_pts.append((f, x, y, z, yaw, pitch, d))
        path_report[shot["id"]] = {
            "frames_checked": len(frames),
            "worst_case_frames": worst_case_frames if shot.get("motion") else 0,
            "nominal_parallel_capture_frame": nominal_parallel if shot.get("motion") else 0,
            "nominal_matrix_capture_frame": nominal_matrix if shot.get("motion") else 0,
            "min_eye_clearance": round(worst_min[0], 2),
            "at_frame": worst_min[1],
            "nominal_pose_samples": [
                {"frame": f, "feet": [round(x, 2), round(y, 2), round(z, 2)],
                 "yaw": round(yaw, 2), "pitch": round(pitch, 2), "eye_clearance": round(d, 2)}
                for f, x, y, z, yaw, pitch, d in nominal_pts
            ],
        }
    return {
        "scene": name,
        "build_commands": len(b.commands),
        "fill_commands": b.fill_count,
        "setblock_commands": len(b.commands) - b.fill_count,
        "max_fill": b.max_fill,
        "solid_blocks": len(b.solid),
        "clear_boxes": clear_boxes,
        "paths": path_report,
    }


def shots_to_json(title: str, comment: str, shots: Sequence[dict], rebuild_commands: Sequence[str],
                  row_setup: Sequence[str], clear_cmd_count: int) -> dict:
    """Assemble the subset of the scenario schema Dx12BenchEntrypoint reads."""
    out_shots = []
    for i, shot in enumerate(shots):
        s = {
            "id": shot["id"],
            "time": shot["time"],
            "pose": shot["pose"],
            "samples": shot["samples"],
            "warmup": shot["warmup"],
            "settle": "built",
            "capture": True,
        }
        if shot.get("motion"):
            s["motion"] = shot["motion"]
            s["motionDuringCapture"] = bool(shot.get("motionDuringCapture", False))
        commands: List[str] = list(row_setup)
        if i == 0:
            commands += rebuild_commands
        s["commands"] = commands
        assert len(commands) <= 120, f"{title}/{shot['id']}: row commands {len(commands)} > 120"
        out_shots.append(s)
    return {
        "_comment": comment,
        "pose": list(shots[0]["pose"]),
        "scenarios": out_shots,
    }


# ---------------------------------------------------------------------------
# 05 Crystalline Cavern
# ---------------------------------------------------------------------------

def build_cavern() -> Tuple[Builder, List[dict], List[Box]]:
    clear_boxes: List[Box] = [((9374, 178, 6174), (9426, 221, 6226))]
    b = Builder("cavern", clear_boxes)

    # Deterministic own-volume clear: 53x53x44 = 123,596 cells, 4 fills of 30,899.
    for y0 in (178, 189, 200, 211):
        b.fill(9374, y0, 6174, 9426, y0 + 10, 6226, "minecraft:air")

    # --- Floor and shell ---------------------------------------------------
    b.fill(9377, 180, 6177, 9423, 180, 6223, "minecraft:dark_prismarine")

    # Four 2-thick walls, y=181..200; interior is x=9379..9421, z=6179..6221.
    b.fill(9377, 181, 6177, 9423, 200, 6178, "minecraft:deepslate_bricks")
    b.fill(9377, 181, 6222, 9423, 200, 6223, "minecraft:deepslate_bricks")
    b.fill(9377, 181, 6179, 9378, 200, 6221, "minecraft:deepslate_bricks")
    b.fill(9422, 181, 6179, 9423, 200, 6221, "minecraft:deepslate_bricks")

    # --- Stepped prismatic glass dome, y=201..215 (5 tiers, cap is solid) ---
    glass_ring(b, 9400, 6200, 201, 203, 23, 20,
               "minecraft:cyan_stained_glass", "minecraft:light_blue_stained_glass")
    glass_ring(b, 9400, 6200, 204, 206, 20, 16,
               "minecraft:light_blue_stained_glass", "minecraft:blue_stained_glass")
    glass_ring(b, 9400, 6200, 207, 209, 16, 12,
               "minecraft:blue_stained_glass", "minecraft:cyan_stained_glass")
    glass_ring(b, 9400, 6200, 210, 212, 12, 8,
               "minecraft:cyan_stained_glass", "minecraft:light_blue_stained_glass")
    b.fill(9392, 213, 6192, 9408, 215, 6208, "minecraft:blue_stained_glass")
    b.fill(9398, 213, 6198, 9402, 215, 6202, "minecraft:white_stained_glass")

    # --- Quartz columns with prismarine capitals and glowing soffits -------
    for cx, cz in ((9384, 6184), (9416, 6184), (9384, 6216), (9416, 6216)):
        b.fill(cx - 1, 181, cz - 1, cx + 1, 197, cz + 1, "minecraft:quartz_pillar[axis=y]")
        b.fill(cx - 1, 198, cz - 1, cx + 1, 200, cz + 1, "minecraft:prismarine_bricks")
        b.setblock(cx, 198, cz, "minecraft:sea_lantern")

    # Sea-lantern frieze, one continuous band on all four inner wall faces.
    b.fill(9379, 192, 6178, 9421, 192, 6178, "minecraft:sea_lantern")
    b.fill(9379, 192, 6222, 9421, 192, 6222, "minecraft:sea_lantern")
    b.fill(9378, 192, 6179, 9378, 192, 6221, "minecraft:sea_lantern")
    b.fill(9422, 192, 6179, 9422, 192, 6221, "minecraft:sea_lantern")

    # --- Dark west entry tunnel (interior x=9380..9383, y=181..186, z=6197..6201)
    b.fill(9379, 180, 6195, 9383, 180, 6203, "minecraft:deepslate_bricks")  # tunnel floor
    b.fill(9379, 181, 6195, 9383, 186, 6196, "minecraft:deepslate_bricks")  # z- wall
    b.fill(9379, 181, 6202, 9383, 186, 6203, "minecraft:deepslate_bricks")  # z+ wall
    b.fill(9379, 187, 6195, 9383, 188, 6203, "minecraft:deepslate_bricks")  # ceiling
    b.fill(9379, 181, 6195, 9379, 188, 6203, "minecraft:deepslate_bricks")  # back wall at x=9379
    # two short hanging dripstone spears inside the tunnel
    b.setblock(9382, 186, 6197, "minecraft:pointed_dripstone[vertical_direction=down,thickness=base]")
    b.setblock(9382, 185, 6197, "minecraft:pointed_dripstone[vertical_direction=down,thickness=tip]")
    b.setblock(9381, 186, 6201, "minecraft:pointed_dripstone[vertical_direction=down,thickness=base]")
    b.setblock(9381, 185, 6201, "minecraft:pointed_dripstone[vertical_direction=down,thickness=tip]")

    # --- Sunken tide pool x=9392..9408, z=6190..6212, bottom y=178 ----------
    # One-cell-thick prismarine collar at y=179 seals the pool's second water
    # layer sideways: outside the pool y=179 is otherwise open air under the
    # y=180 floor slab, and source water would flow into that sub-floor void.
    b.fill(9391, 179, 6189, 9409, 179, 6213, "minecraft:prismarine_bricks")
    b.fill(9392, 178, 6190, 9408, 180, 6212, "minecraft:air")
    b.fill(9392, 178, 6190, 9408, 178, 6212, "minecraft:prismarine_bricks")
    b.fill(9392, 179, 6190, 9408, 180, 6212, "minecraft:water")

    # --- Southern aqueduct lip with a bounded falling water sheet -----------
    b.fill(9393, 195, 6211, 9407, 195, 6221, "minecraft:prismarine_bricks")
    b.fill(9396, 196, 6215, 9404, 196, 6221, "minecraft:water")
    # Upstand walls at both shelf edges stop source water from cascading off
    # the east/west sides; the only exit is north over the z=6211 lip into pool.
    b.fill(9393, 196, 6211, 9393, 197, 6221, "minecraft:prismarine_bricks")
    b.fill(9407, 196, 6211, 9407, 197, 6221, "minecraft:prismarine_bricks")
    b.setblock(9400, 194, 6213, "minecraft:sea_lantern")
    # four dripstone stalactites under the lip, away from the falling sheet
    for x, z in ((9394, 6214), (9395, 6214), (9406, 6214), (9407, 6214),
                 ):
        b.setblock(x, 194, z, "minecraft:pointed_dripstone[vertical_direction=down,thickness=base]")
        b.setblock(x, 193, z, "minecraft:pointed_dripstone[vertical_direction=down,thickness=tip]")
    # two prismarine pilasters supporting the lip from the pool rim
    b.fill(9394, 181, 6216, 9395, 194, 6217, "minecraft:prismarine_bricks")
    b.fill(9405, 181, 6216, 9406, 194, 6217, "minecraft:prismarine_bricks")

    # --- Packed-ice / blue-ice islets with amethyst growths ----------------
    # NW islet
    b.fill(9393, 180, 6192, 9395, 180, 6194, "minecraft:packed_ice")
    b.fill(9394, 181, 6193, 9395, 181, 6194, "minecraft:blue_ice")
    b.setblock(9394, 182, 6193, "minecraft:amethyst_cluster[facing=up]")
    # SE islet
    b.fill(9405, 180, 6204, 9407, 180, 6206, "minecraft:packed_ice")
    b.fill(9406, 181, 6205, 9407, 181, 6206, "minecraft:blue_ice")
    b.setblock(9406, 182, 6205, "minecraft:amethyst_cluster[facing=up]")
    # NE islet
    b.fill(9405, 180, 6193, 9407, 180, 6195, "minecraft:packed_ice")
    b.fill(9406, 181, 6194, 9407, 181, 6195, "minecraft:blue_ice")
    b.setblock(9406, 182, 6194, "minecraft:medium_amethyst_bud[facing=up]")

    # --- Four amethyst geode spires around the pool ------------------------
    for base_x, base_z, cluster, bud, facing in (
        (9385, 6189, (9385, 184, 6189), (9387, 183, 6190), "east"),
        (9413, 6189, (9414, 184, 6190), (9412, 183, 6189), "west"),
        (9385, 6210, (9386, 184, 6211), None, ""),
        (9413, 6210, (9413, 184, 6210), None, ""),
    ):
        b.fill(base_x, 181, base_z, base_x + 1, 183, base_z + 1, "minecraft:amethyst_block")
        b.setblock(*cluster, "minecraft:amethyst_cluster[facing=up]")
        if bud is not None:
            b.setblock(*bud, f"minecraft:large_amethyst_bud[facing={facing}]")

    # --- Central chain-and-lantern chandelier hanging from the glass cap ----
    b.fill(9400, 199, 6200, 9400, 212, 6200, "minecraft:iron_chain[axis=y]")
    b.setblock(9400, 198, 6200, "minecraft:lantern[hanging=true]")

    # --- Glass skywalks at y=184 (top surface y=185) ------------------------
    b.fill(9399, 184, 6179, 9401, 184, 6221, "minecraft:light_blue_stained_glass")
    # The east-west arm starts at x=9385, clear of the tunnel shell (x<=9383)
    # and its opening plane (x=9384), so the tunnel interior stays dark and empty.
    b.fill(9385, 184, 6199, 9421, 184, 6201, "minecraft:cyan_stained_glass")

    # --- Aquatic planting (water cells displaced; all waterlogged) ----------
    for x, z in ((9394, 6196), (9395, 6197), (9407, 6198), (9393, 6204)):
        b.setblock(x, 179, z, "minecraft:sea_pickle[pickles=4,waterlogged=true]")
    for x, z, block in (
        (9397, 6194, "tube_coral_fan"), (9402, 6206, "brain_coral_fan"),
        (9405, 6198, "fire_coral_fan"), (9395, 6208, "bubble_coral_fan"),
    ):
        b.setblock(x, 179, z, f"minecraft:{block}[waterlogged=true]")
    # Kelp grows upward: body blocks at the bottom, the age-25 head on top.
    for x, z in ((9398, 6192), (9401, 6207)):
        b.setblock(x, 180, z, "minecraft:kelp[age=25]")
        b.setblock(x, 179, z, "minecraft:kelp_plant")

    # --- Glow lichen accents and giant wall banners -------------------------
    # Glow lichen's default state has all six faces false (invisible and short-lived),
    # so every placement names the single face that is attached to a wall.
    for x, y, z, face in (
        (9380, 188, 6179, "north"),   # north wall inner face at z=6178
        (9421, 189, 6190, "east"),    # east wall inner face at x=9422
        (9383, 184, 6197, "north"),   # tunnel's z- wall inner face at z=6196
    ):
        b.setblock(x, y, z, f"minecraft:glow_lichen[{face}=true]")
    for x in (9388, 9412):
        b.setblock(x, 189, 6221, "minecraft:light_blue_wall_banner[facing=north]")
        b.setblock(x, 191, 6221, "minecraft:blue_wall_banner[facing=north]")

    # The west-entry tunnel must remain an air corridor apart from the two
    # deliberately placed dripstone pairs listed above.
    dripstone_cells = {(9382, 186, 6197), (9382, 185, 6197),
                        (9381, 186, 6201), (9381, 185, 6201)}
    tunnel_decor = dripstone_cells | {(9383, 184, 6197)}  # plus one wall lichen
    for x in range(9380, 9384):
        for y in range(181, 187):
            for z in range(6197, 6202):
                assert (x, y, z) not in b.solid or (x, y, z) in tunnel_decor, (
                    f"tunnel air cell ({x},{y},{z}) was overwritten by a later build command"
                )

    shots = [
        {
            "id": "cavern-hero-bridge",
            "time": 6000, "pose": [9400.5, 185.0, 6185.5, 0.0, -10.0],
            "samples": 1, "warmup": 600, "motion": None, "motionDuringCapture": False,
        },
        {
            "id": "cavern-reflection-low",
            "time": 6000, "pose": [9396.5, 181.0, 6186.5, -10.0, 9.0],
            "samples": 1, "warmup": 90, "motion": None, "motionDuringCapture": False,
        },
        {
            "id": "cavern-tunnel-exposure",
            "time": 6000, "pose": [9381.5, 181.0, 6199.5, -90.0, 0.0],
            "samples": 1, "warmup": 90, "motion": None, "motionDuringCapture": False,
        },
        {
            "id": "cavern-prism-glide",
            "time": 6000, "pose": [9400.5, 185.0, 6182.5, 0.0, -4.0],
            "samples": 1, "warmup": 30,
            "motion": {"dzPerFrame": 0.03, "dyPerFrame": 0.002, "yawDegPerFrame": -0.05},
            "motionDuringCapture": False,
        },
        {
            "id": "cavern-pan-moving-capture",
            "time": 6000, "pose": [9400.5, 185.0, 6200.5, 165.0, -2.0],
            "samples": 1, "warmup": 24,
            "motion": {"yawDegPerFrame": 1.8, "pitchDegPerFrame": 0.02},
            "motionDuringCapture": True,
        },
    ]
    return b, shots, clear_boxes


# ---------------------------------------------------------------------------
# 06 Vista Skyloop
# ---------------------------------------------------------------------------

def build_vista() -> Tuple[Builder, List[dict], List[Box]]:
    # The cleared union is the exact construction envelope:
    #  * main avenue envelope x=10168..10232, y=177..225, z=6112..6271
    #  * two detached wing-island envelopes
    #  * the lower slice of the near colossal hoop (y=166..173) outside main
    main_clear: Box = ((10168, 177, 6112), (10232, 225, 6271))
    wing_l: Box = ((10155, 174, 6188), (10167, 202, 6216))
    wing_r: Box = ((10233, 174, 6188), (10245, 202, 6216))
    ring_lower: Box = ((10173, 166, 6248), (10227, 176, 6249))
    clear_boxes: List[Box] = [main_clear, wing_l, wing_r, ring_lower]
    b = Builder("vista", clear_boxes)

    # Deterministic own-volume clear: main envelope 16 fills of 31,850.
    for z0 in range(6112, 6272, 10):
        b.fill(10168, 177, z0, 10232, 225, z0 + 9, "minecraft:air")
    b.fill(10155, 174, 6188, 10167, 202, 6216, "minecraft:air")   # 10,933 cells
    b.fill(10233, 174, 6188, 10245, 202, 6216, "minecraft:air")   # 10,933 cells
    b.fill(10173, 166, 6248, 10227, 176, 6249, "minecraft:air")   # 1,210 cells

    # --- Main sky-island: landing (A), grand plaza (B), south sanctuary (C)
    # A: x=10178..10222, z=6122..6158
    b.fill(10178, 177, 6122, 10222, 178, 6158, "minecraft:deepslate_bricks")
    b.fill(10178, 179, 6122, 10222, 179, 6158, "minecraft:prismarine_bricks")
    # B: x=10168..10232, z=6158..6242
    b.fill(10168, 177, 6158, 10232, 178, 6242, "minecraft:deepslate_bricks")
    b.fill(10168, 179, 6158, 10232, 179, 6242, "minecraft:prismarine_bricks")
    # C: x=10178..10222, z=6242..6268
    b.fill(10178, 177, 6242, 10222, 178, 6268, "minecraft:deepslate_bricks")
    b.fill(10178, 179, 6242, 10222, 179, 6268, "minecraft:stone_bricks")
    # Raised prismarine/quartz avenue along the full length (top y=181).
    b.fill(10195, 180, 6122, 10205, 180, 6268, "minecraft:prismarine_bricks")
    b.fill(10199, 180, 6122, 10201, 180, 6268, "minecraft:quartz_block")

    # --- Two detached floating wing islands (top y=178) ---------------------
    b.fill(10155, 174, 6190, 10167, 177, 6214, "minecraft:stone_bricks")
    b.fill(10155, 178, 6190, 10167, 178, 6214, "minecraft:prismarine_bricks")
    b.fill(10233, 174, 6190, 10245, 177, 6214, "minecraft:stone_bricks")
    b.fill(10233, 178, 6190, 10245, 178, 6214, "minecraft:prismarine_bricks")

    # --- Twin waterfall spillways off the plaza's west/east edges ----------
    # Left: channel water x=10170..10174, z=6170..6186; spout exits west.
    b.fill(10168, 179, 6169, 10175, 181, 6169, "minecraft:prismarine_bricks")
    b.fill(10168, 179, 6187, 10175, 181, 6187, "minecraft:prismarine_bricks")
    b.fill(10175, 180, 6170, 10175, 181, 6186, "minecraft:prismarine_bricks")
    b.fill(10170, 180, 6170, 10174, 180, 6186, "minecraft:water")
    # Right: channel water x=10226..10230, z=6170..6186; spout exits east.
    b.fill(10225, 179, 6169, 10232, 181, 6169, "minecraft:prismarine_bricks")
    b.fill(10225, 179, 6187, 10232, 181, 6187, "minecraft:prismarine_bricks")
    b.fill(10225, 180, 6170, 10225, 181, 6186, "minecraft:prismarine_bricks")
    b.fill(10226, 180, 6170, 10230, 180, 6186, "minecraft:water")

    # --- Three gothic / retro-futurist quartz-and-prismarine gate arches ----
    # Pillars x=10190..10192 and 10208..10210, opening x=10193..10207 (15 wide);
    # lintel spans y=205..207, so the camera glide (eye <= ~201) never touches it.
    banner_pairs = [
        ((6160, 6161, 6162, 6163), "cyan_wall_banner", "light_blue_wall_banner"),
        ((6196, 6197, 6198, 6199), "light_blue_wall_banner", "blue_wall_banner"),
        ((6232, 6233, 6234, 6235), "blue_wall_banner", "white_wall_banner"),
    ]
    for (z0, z1, z2, z3), low_banner, high_banner in banner_pairs:
        # 4-deep pillars, y=180..204
        b.fill(10190, 180, z0, 10192, 204, z3, "minecraft:quartz_pillar[axis=y]")
        b.fill(10208, 180, z0, 10210, 204, z3, "minecraft:quartz_pillar[axis=y]")
        # lintel, y=205..207
        b.fill(10190, 205, z0, 10210, 207, z3, "minecraft:prismarine_bricks")
        # stepped crown, y=208..210
        b.fill(10197, 208, z0, 10203, 210, z3, "minecraft:prismarine_bricks")
        # glowing soffit keystone (replaces central underside cell)
        b.setblock(10200, 205, z1, "minecraft:sea_lantern")
        # two-block-tall wall banners on the north faces of both pillars
        b.setblock(10191, 194, z0 - 1, f"minecraft:{low_banner}[facing=north]")
        b.setblock(10191, 196, z0 - 1, f"minecraft:{high_banner}[facing=north]")
        b.setblock(10209, 194, z0 - 1, f"minecraft:{low_banner}[facing=north]")
        b.setblock(10209, 196, z0 - 1, f"minecraft:{high_banner}[facing=north]")

    # --- Rows of glowing lanterns resting directly on the prismarine deck ---
    # Four rows: north landing (27 each) and south sanctuary (21 each).
    for x in (10183, 10217):
        b.fill(x, 180, 6128, x, 180, 6154, "minecraft:lantern[hanging=false]")
    for x in (10183, 10217):
        b.fill(x, 180, 6244, x, 180, 6264, "minecraft:lantern[hanging=false]")

    # --- Hay-stack campfire beacons (smoke columns) -------------------------
    # Main plaza: hay y=180..183, lit campfire at y=184.
    for x, z in ((10187, 6146), (10213, 6146), (10187, 6218), (10213, 6218)):
        b.fill(x, 180, z, x, 183, z, "minecraft:hay_block[axis=y]")
        b.setblock(x, 184, z, "minecraft:campfire[lit=true,facing=south]")
    # Wing islands: wing top y=178, hay y=179..182, lit campfire at y=183.
    for x, z in ((10161, 6202), (10239, 6202)):
        b.fill(x, 179, z, x, 182, z, "minecraft:hay_block[axis=y]")
        b.setblock(x, 183, z, "minecraft:campfire[lit=true,facing=south]")

    # --- Two colossal stepped-octagon hoops receding beyond the arches ------
    # Near hoop: z=6248..6249, R=27, cut=12, tube=2, 3 steps/corner -> 16 fills.
    stepped_octagon_ring(b, 10200, 198, 6248, 6249, 27, 12, 2, 3, "minecraft:prismarine_bricks")
    # Far hoop: z=6260..6261, R=21, cut=9, tube=2, 2 steps/corner -> 12 fills.
    stepped_octagon_ring(b, 10200, 198, 6260, 6261, 21, 9, 2, 2, "minecraft:quartz_block")
    # two sea-lantern jewels on the near hoop's crown
    b.setblock(10200, 224, 6248, "minecraft:sea_lantern")
    b.setblock(10200, 225, 6248, "minecraft:sea_lantern")

    shots = [
        {
            "id": "vista-avenue-glide",
            "time": 6000, "pose": [10200.5, 186.0, 6128.5, 0.0, -3.0],
            "samples": 1, "warmup": 90,
            "motion": {"dzPerFrame": 0.055, "dyPerFrame": 0.012, "yawDegPerFrame": 0.02},
            "motionDuringCapture": False,
        },
        {
            "id": "vista-colossal-rings-static",
            "time": 6000, "pose": [10200.5, 195.0, 6137.5, 0.0, -4.0],
            "samples": 1, "warmup": 90, "motion": None, "motionDuringCapture": False,
        },
        {
            "id": "vista-moving-pan-fg",
            "time": 9000, "pose": [10200.5, 192.0, 6150.5, 180.0, -2.0],
            "samples": 1, "warmup": 24,
            "motion": {"yawDegPerFrame": 1.6, "pitchDegPerFrame": 0.01},
            "motionDuringCapture": True,
        },
        {
            "id": "vista-wing-waterfall",
            "time": 12000, "pose": [10188.5, 185.0, 6176.5, 55.0, 14.0],
            "samples": 1, "warmup": 90, "motion": None, "motionDuringCapture": False,
        },
    ]
    return b, shots, clear_boxes


# ---------------------------------------------------------------------------
# Assembly / checks
# ---------------------------------------------------------------------------

CAVERN_COMMENT = (
    "Crystalline Cavern: deterministic flagship scene authored for eval only. "
    "Arena x=9400 z=6200, floor y=180, enclosed x=9377..9423 z=6177..6223 y=180..215. "
    "The first row clears its own 53x53x44 envelope with four 30,899-cell air fills and "
    "rebuilds the scene (server-thread commands, no slash). Later rows only re-assert "
    "gamerules/weather. All water is bounded by trench/shelf upstands; the only flowing "
    "sheet is a 9-source aqueduct fall from y=196 into the 17x23 sunken pool. "
    "Five static/moving shots target water mask/refraction, LabPBR glass, TAA/FG history, "
    "and dark-tunnel-to-bright-hall exposure. No profile block: launch overrides stay authoritative."
)
VISTA_COMMENT = (
    "Vista Skyloop: deterministic flagship sky-island avenue authored for eval only. "
    "Arena x=10200 z=6200; cleared construction envelope y=177..225 z=6112..6271 "
    "(main x=10168..10232) plus detached wing envelopes (y=174..202) and the near hoop's "
    "lower slice (y=166..176). "
    "The first row clears every built cell with air and rebuilds with server-thread "
    "commands (no slash). Avenue top y=181, three quartz/prismarine arches with soffit "
    "at y=205, z=6160/6196/6232; two receding stepped-octagon hoops at z=6248 (prismarine, "
    "R=27) and z=6260 (quartz, R=21). Water only flows "
    "in two walled 5x17 spillways and falls off the west/east edges into open sky. "
    "Four shots cover high-altitude +Z glide, static ring/horizon framing, a moving "
    "yaw capture, and wing/waterfall detail. No profile block: launch overrides stay authoritative."
)


def build_all() -> Tuple[dict, dict, dict, dict]:
    cave_b, cave_shots, cave_clear = build_cavern()
    cave_report = check_scene("crystalline_cavern", cave_b, cave_shots, cave_clear)
    cave_row_setup = [
        "gamerule doDaylightCycle false",
        "gamerule doWeatherCycle false",
        "gamerule doMobSpawning false",
        "gamerule randomTickSpeed 0",
        "difficulty peaceful",
        "weather clear",
        "forceload add 9374 6174 9426 6226",
    ]
    cave_doc = shots_to_json("Crystalline Cavern", CAVERN_COMMENT, cave_shots,
                             cave_b.commands, cave_row_setup, 4)
    cave_report["rebuild_row_commands"] = len(cave_doc["scenarios"][0]["commands"])

    vista_b, vista_shots, vista_clear = build_vista()
    vista_report = check_scene("vista_skyloop", vista_b, vista_shots, vista_clear)
    vista_row_setup = [
        "gamerule doDaylightCycle false",
        "gamerule doWeatherCycle false",
        "gamerule doMobSpawning false",
        "gamerule randomTickSpeed 0",
        "difficulty peaceful",
        "weather clear",
        "forceload add 10152 6112 10247 6271",
    ]
    vista_doc = shots_to_json("Vista Skyloop", VISTA_COMMENT, vista_shots,
                              vista_b.commands, vista_row_setup, 23)
    vista_report["rebuild_row_commands"] = len(vista_doc["scenarios"][0]["commands"])
    return cave_doc, cave_report, vista_doc, vista_report


def check_json_file(path: Path) -> dict:
    """Standalone structural validation of an on-disk scenario file."""
    doc = json.loads(path.read_text(encoding="utf-8"))
    assert isinstance(doc.get("pose"), list) and len(doc["pose"]) == 5
    rows = doc.get("scenarios")
    assert isinstance(rows, list) and len(rows) >= 1
    ids = set()
    total_fill_max = 0
    for row in rows:
        assert row["id"] not in ids, f"duplicate id {row['id']}"
        ids.add(row["id"])
        assert len(row["pose"]) == 5
        for key in ("time", "samples", "warmup", "settle", "capture", "commands"):
            assert key in row, f"{path.name}/{row['id']}: missing {key}"
        assert row["settle"] == "built" and row["capture"] is True
        assert 1 <= row["samples"] <= 8 and 20 <= row["warmup"] <= 900
        cmds = row["commands"]
        assert len(cmds) <= 120, f"{path.name}/{row['id']}: {len(cmds)} commands"
        for c in cmds:
            assert not c.startswith("/"), f"slash-prefixed command: {c!r}"
            if c.startswith("fill "):
                parts = c.split()
                assert len(parts) == 8, f"bad fill: {c}"
                x1, y1, z1, x2, y2, z2 = map(int, parts[1:7])
                vol = (abs(x2 - x1) + 1) * (abs(y2 - y1) + 1) * (abs(z2 - z1) + 1)
                assert vol <= 32768, f"fill too large ({vol}): {c}"
                total_fill_max = max(total_fill_max, vol)
        assert ("motionDuringCapture" in row) == bool(row.get("motion"))
        if row.get("motion") and any(k in row["motion"] for k in ("dxPerFrame", "dyPerFrame", "dzPerFrame")):
            assert row.get("motionDuringCapture") is False, (
                f"{path.name}/{row['id']}: translating motion must be static at capture"
            )
    return {
        "file": path.name,
        "shots": len(rows),
        "first_row_commands": len(rows[0]["commands"]),
        "max_row_commands": max(len(r["commands"]) for r in rows),
        "max_fill": total_fill_max,
        "moving_capture_shots": [r["id"] for r in rows if r.get("motionDuringCapture")],
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true",
                    help="validate existing JSON files without rewriting them")
    args = ap.parse_args()
    if args.check:
        print(json.dumps({
            "checked": [check_json_file(CAVERN_PATH), check_json_file(VISTA_PATH)],
        }, indent=2))
        return 0
    cave_doc, cave_report, vista_doc, vista_report = build_all()
    CAVERN_PATH.write_text(json.dumps(cave_doc, indent=2) + "\n", encoding="utf-8", newline="\n")
    VISTA_PATH.write_text(json.dumps(vista_doc, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(json.dumps({
        "written": [str(CAVERN_PATH), str(VISTA_PATH)],
        "reports": [cave_report, vista_report],
        "checked": [check_json_file(CAVERN_PATH), check_json_file(VISTA_PATH)],
    }, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
