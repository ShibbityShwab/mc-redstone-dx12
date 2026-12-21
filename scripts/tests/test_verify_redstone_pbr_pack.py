"""Unit tests for the independent Redstone PBR pack acceptance verifier.

Run from the repository root:
    python -m unittest discover -s scripts/tests -p "test_verify_redstone_pbr_pack.py" -v

All fixtures are tiny synthetic jars/packs built in disposable temp directories
with Pillow, NumPy and zipfile.  No production pack, real client jar, Prism
instance, options.txt, save, or Minecraft client is touched.
"""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
import warnings
import zipfile
from pathlib import Path
from unittest import mock

import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"
for _path in (str(SCRIPTS_DIR), str(REPO_ROOT)):
    if _path not in sys.path:
        sys.path.insert(0, _path)

import verify_redstone_pbr_pack as verifier  # noqa: E402
from tools.pbr_pack import profiles as P  # noqa: E402

BLOCK_PREFIX = P.BLOCK_TEXTURE_PREFIX
RELOCATED_PREFIX = P.RELOCATED_SIDECAR_PREFIX
ZIP_TS = verifier.ZIP_TIMESTAMP
BASE_TS = (2024, 5, 6, 7, 8, 10)
VANILLA_ATLAS_ENTRY = "assets/minecraft/atlases/blocks.json"
VANILLA_ATLAS_BYTES = (
    b'{"sources":[{"type":"minecraft:directory","source":"block","prefix":"block/"}]}\n'
)


# ---------------------------------------------------------------------------
# Synthetic fixture generation (independent of tools.pbr_pack.pack/analyzer)
# ---------------------------------------------------------------------------


def _png(image: Image.Image) -> bytes:
    buffer = io.BytesIO()
    image.save(buffer, format="PNG", optimize=True)
    return buffer.getvalue()


def _rgba_png(array: np.ndarray) -> bytes:
    return _png(Image.fromarray(array, mode="RGBA"))


def _palette_png_with_transparency(rgba: np.ndarray) -> bytes:
    """Encode an RGBA array as a P-mode PNG with tRNS at palette index 255."""
    rgb_image = Image.fromarray(rgba[..., :3], mode="RGB")
    quantized = rgb_image.quantize(colors=255, method=Image.Quantize.MEDIANCUT)
    indices = np.asarray(quantized, dtype=np.uint8).copy()
    indices[rgba[..., 3] == 0] = 255
    palette_image = Image.fromarray(indices, mode="P")
    palette = list(quantized.getpalette()[: 255 * 3])
    palette += [0, 0, 0] * (256 - len(palette) // 3)
    palette_image.putpalette(palette[:768])
    buffer = io.BytesIO()
    palette_image.save(buffer, format="PNG", transparency=255, optimize=True)
    return buffer.getvalue()


def _varied_rgb(
    seed: int, width: int, height: int, base: tuple[int, int, int], spread: int
) -> np.ndarray:
    ys, xs = np.mgrid[0:height, 0:width]
    out = np.empty((height, width, 3), dtype=np.int16)
    for channel in range(3):
        offset = (xs * (5 + 2 * channel) + ys * (9 + 4 * channel) + seed * (3 + channel)) % (
            spread + 1
        ) - spread // 2
        out[..., channel] = np.clip(base[channel] + offset, 0, 255)
    return out.astype(np.uint8)


# name, profile, width, height, kind, base rgb, spread
BLOCK_SPECS: tuple[tuple[str, str, int, int, str, tuple[int, int, int], int], ...] = (
    ("stone", "stone_rough", 16, 16, "varied", (125, 125, 125), 90),
    ("cobblestone", "stone_rough", 16, 16, "varied", (115, 112, 108), 90),
    ("stone_bricks", "masonry", 16, 16, "varied", (120, 118, 115), 80),
    ("oak_planks", "wood_planks", 16, 16, "varied", (150, 110, 70), 55),
    ("iron_block", "metal_iron", 16, 16, "varied", (180, 182, 186), 40),
    ("gold_block", "metal_gold", 16, 16, "varied", (230, 190, 55), 40),
    ("copper_block", "metal_copper", 16, 16, "copper_metal", (0, 0, 0), 0),
    ("oxidized_copper", "metal_copper", 16, 16, "copper_patina", (0, 0, 0), 0),
    ("glass", "glass", 16, 16, "glass", (150, 190, 210), 60),
    ("water_still", "water", 16, 32, "varied", (45, 100, 200), 55),
    ("lava_still", "lava", 16, 32, "varied", (225, 105, 30), 70),
    ("glowstone", "emitter_bright", 16, 16, "varied", (235, 205, 130), 70),
    ("sea_lantern", "emitter_bright", 16, 16, "varied", (170, 225, 215), 70),
    ("torch", "emitter_glow", 16, 16, "torch", (0, 0, 0), 0),
    ("lantern", "emitter_glow", 16, 16, "lantern", (0, 0, 0), 0),
    ("grass_block_top", "grass", 16, 16, "varied", (95, 150, 65), 60),
    ("dirt", "soil", 16, 16, "varied", (125, 85, 55), 55),
    ("oak_leaves", "foliage", 16, 16, "leaves", (60, 120, 45), 50),
    ("crying_obsidian", "crying_obsidian", 16, 16, "crying_obsidian", (28, 20, 48), 20),
    ("rail", "rail", 16, 16, "rail", (150, 150, 150), 60),
    ("ice", "ice", 16, 16, "varied", (130, 175, 235), 50),
    ("diamond_block", "crystal", 16, 16, "varied", (90, 210, 220), 60),
    ("oak_log", "wood_bark", 16, 16, "varied", (105, 80, 50), 50),
    ("deepslate", "deepslate", 16, 16, "varied", (70, 70, 78), 45),
    ("white_wool", "fabric", 16, 16, "varied", (205, 205, 205), 40),
    ("white_concrete", "concrete", 16, 16, "varied", (200, 200, 200), 30),
    ("raw_iron_block", "metal_rough", 16, 16, "varied", (150, 120, 105), 50),
    ("redstone_torch", "redstone", 16, 16, "redstone_torch", (0, 0, 0), 0),
    ("sculk", "sculk", 16, 16, "sculk", (0, 0, 0), 0),
    ("copper_bulb_lit", "metal_copper_lit", 16, 16, "copper_bulb", (0, 0, 0), 0),
    ("copper_lantern", "metal_copper_lit", 16, 48, "copper_lantern", (0, 0, 0), 0),
    (
        "exposed_copper_lantern",
        "metal_copper_lit",
        16,
        48,
        "copper_lantern",
        (0, 0, 0),
        0,
    ),
    (
        "weathered_copper_lantern",
        "metal_copper_lit",
        16,
        48,
        "copper_lantern",
        (0, 0, 0),
        0,
    ),
    (
        "oxidized_copper_lantern",
        "metal_copper_lit",
        16,
        48,
        "copper_lantern",
        (0, 0, 0),
        0,
    ),
    ("amethyst_cluster", "crystal_lit", 16, 16, "amethyst_crystal", (0, 0, 0), 0),
    ("large_amethyst_bud", "crystal_lit", 16, 16, "amethyst_crystal", (0, 0, 0), 0),
    ("medium_amethyst_bud", "crystal_lit", 16, 16, "amethyst_crystal", (0, 0, 0), 0),
    ("small_amethyst_bud", "crystal_lit", 16, 16, "amethyst_crystal", (0, 0, 0), 0),
    ("creaking_heart_awake", "emitter_glow", 16, 16, "creaking_heart", (0, 0, 0), 0),
    ("creaking_heart_top_awake", "emitter_glow", 16, 16, "creaking_heart", (0, 0, 0), 0),
)


def _base_rgba(spec: tuple[str, str, int, int, str, tuple[int, int, int], int]) -> np.ndarray:
    name, _profile, width, height, kind, base, spread = spec
    seed = sum((index + 1) * ord(char) for index, char in enumerate(name)) % 997
    ys, xs = np.mgrid[0:height, 0:width]
    alpha = np.full((height, width), 255, dtype=np.uint8)
    if kind == "varied":
        rgb = _varied_rgb(seed, width, height, base, spread)
    elif kind == "glass":
        rgb = _varied_rgb(seed, width, height, base, spread)
        alpha = np.where(((xs * 3 + ys * 5 + seed) % 5) == 0, 0, 255).astype(np.uint8)
    elif kind == "leaves":
        rgb = _varied_rgb(seed, width, height, base, spread)
        alpha = np.where(
            np.isin((xs * 5 + ys * 3 + seed) % 7, (0, 3)), 0, 255
        ).astype(np.uint8)
    elif kind == "crying_obsidian":
        rgb = _varied_rgb(seed, width, height, base, spread)
        bright = ((xs + 2 * ys + seed) % 11) == 0
        rgb[bright] = (235, 88, 255)
    elif kind == "redstone_torch":
        rgb = _varied_rgb(seed, width, height, (110, 72, 44), 30)
        head = (xs >= 4) & (xs <= 11) & (ys >= 2) & (ys <= 7)
        stick = (xs >= 6) & (xs <= 9) & (ys >= 6) & (ys <= 15)
        rgb[head] = np.stack(
            [
                np.full(int(head.sum()), 255, dtype=np.uint8),
                (30 + (xs[head] + ys[head]) % 30).astype(np.uint8),
                (30 + (xs[head] * 2 + ys[head]) % 30).astype(np.uint8),
            ],
            axis=1,
        )
        alpha = np.where(head | stick, 255, 0).astype(np.uint8)
    elif kind == "sculk":
        rgb = _varied_rgb(seed, width, height, (15, 45, 50), 30)
        cyan = ((xs * 5 + ys * 7 + seed) % 19) == 0
        rgb[cyan] = (35, 225, 225)
    elif kind == "torch":
        rgb = _varied_rgb(seed, width, height, (120, 80, 45), 25)
        head = (xs >= 4) & (xs <= 11) & (ys >= 2) & (ys <= 6)
        stick = (xs >= 6) & (xs <= 9) & (ys >= 6) & (ys <= 15)
        rgb[head] = np.stack(
            [
                np.full(int(head.sum()), 255, dtype=np.uint8),
                (224 + (xs[head] + ys[head]) % 12).astype(np.uint8),
                (100 + (xs[head] * 3 + ys[head]) % 40).astype(np.uint8),
            ],
            axis=1,
        )
        alpha = np.where(head | stick, 255, 0).astype(np.uint8)
    elif kind == "lantern":
        rgb = _varied_rgb(seed, width, height, (85, 70, 60), 30)
        body = (xs >= 3) & (xs <= 12) & (ys >= 2) & (ys <= 14)
        core = (xs >= 5) & (xs <= 10) & (ys >= 5) & (ys <= 11)
        rgb[core] = np.stack(
            [
                np.full(int(core.sum()), 255, dtype=np.uint8),
                (220 + (xs[core] + ys[core]) % 16).astype(np.uint8),
                (110 + (xs[core] * 3 + ys[core]) % 40).astype(np.uint8),
            ],
            axis=1,
        )
        alpha = np.where(body, 255, 0).astype(np.uint8)
    elif kind == "rail":
        rgb = _varied_rgb(seed, width, height, base, spread)
        rows = np.isin(ys, (2, 3, 4, 11, 12, 13)) & (xs >= 1) & (xs <= 14)
        notch = ((xs == 7) | (xs == 8)) & (ys >= 2) & (ys <= 13)
        alpha = np.where(rows | notch, 255, 0).astype(np.uint8)
    elif kind == "copper_metal":
        r = (214 + (xs * 3 + ys * 5 + seed) % 22).astype(np.uint8)
        g = (108 + (xs * 7 + ys * 11 + seed) % 22).astype(np.uint8)
        b = (42 + (xs + ys + seed) % 18).astype(np.uint8)
        rgb = np.stack([r, g, b], axis=-1)
    elif kind == "copper_patina":
        r = (62 + (xs * 3 + ys * 5 + seed) % 20).astype(np.uint8)
        g = (142 + (xs * 7 + ys * 11 + seed) % 26).astype(np.uint8)
        b = (118 + (xs + ys + seed) % 24).astype(np.uint8)
        rgb = np.stack([r, g, b], axis=-1)
    elif kind == "copper_bulb":
        r = (214 + (xs * 3 + ys * 5 + seed) % 22).astype(np.uint8)
        g = (108 + (xs * 7 + ys * 11 + seed) % 22).astype(np.uint8)
        b = (42 + (xs + ys + seed) % 18).astype(np.uint8)
        rgb = np.stack([r, g, b], axis=-1)
        core = (xs >= 5) & (xs <= 10) & (ys >= 5) & (ys <= 10)
        rgb[core] = np.stack(
            [
                np.full(int(core.sum()), 255, dtype=np.uint8),
                (232 + (xs[core] + ys[core]) % 15).astype(np.uint8),
                (150 + (xs[core] * 3 + ys[core]) % 40).astype(np.uint8),
            ],
            axis=1,
        )
    elif kind == "copper_lantern":
        # Dark warm copper frame (value below the bright-mask floor) with a hot core.
        r = (150 + (xs * 3 + ys * 5 + seed) % 30).astype(np.uint8)
        g = (74 + (xs * 7 + ys * 11 + seed) % 20).astype(np.uint8)
        b = (30 + (xs + ys + seed) % 16).astype(np.uint8)
        rgb = np.stack([r, g, b], axis=-1)
        body = (xs >= 3) & (xs <= 12) & (ys >= 2) & (ys <= 14)
        core = (xs >= 5) & (xs <= 10) & (ys >= 5) & (ys <= 11)
        rgb[core] = np.stack(
            [
                np.full(int(core.sum()), 255, dtype=np.uint8),
                (232 + (xs[core] + ys[core]) % 15).astype(np.uint8),
                (150 + (xs[core] * 3 + ys[core]) % 40).astype(np.uint8),
            ],
            axis=1,
        )
        alpha = np.where(body, 255, 0).astype(np.uint8)
    elif kind == "amethyst_crystal":
        # Deep violet crystal body with sparse bright lavender facets.
        rgb = _varied_rgb(seed, width, height, (95, 55, 160), 45)
        facets = ((xs * 3 + ys * 5 + seed) % 13) == 0
        rgb[facets] = (220, 162, 255)
    elif kind == "creaking_heart":
        # Charcoal/amber dormant tissue with sparse incandescent orange cracks.
        rgb = _varied_rgb(seed, width, height, (92, 54, 36), 35)
        cracks = ((xs * 5 + ys * 7 + seed) % 11) == 0
        rgb[cracks] = (252, 164, 68)
    else:  # pragma: no cover - defensive
        raise AssertionError(f"unknown fixture kind {kind!r}")
    return np.dstack([rgb, alpha]).astype(np.uint8)


def _base_png(name: str, rgba: np.ndarray) -> bytes:
    if name == "oak_leaves":
        return _palette_png_with_transparency(rgba)
    if name in ("stone", "dirt", "oak_planks"):
        return _png(Image.fromarray(rgba[..., :3], mode="RGB"))
    return _rgba_png(rgba)


def _smoothstep(edge0: float, edge1: float, value: np.ndarray) -> np.ndarray:
    t = np.clip((value - edge0) / (edge1 - edge0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def _copper_metal_mask(rgb: np.ndarray) -> np.ndarray:
    red, green, blue = rgb[..., 0], rgb[..., 1], rgb[..., 2]
    brightest = np.maximum(np.maximum(red, green), blue)
    darkest = np.minimum(np.minimum(red, green), blue)
    saturation = np.where(
        brightest > 0.0, (brightest - darkest) / np.maximum(brightest, 1e-12), 0.0
    )
    return (
        (red >= green * 1.12)
        & (red >= blue * 1.30)
        & (saturation >= 0.35)
        & (brightest >= 0.35)
    )


def _sidecar_arrays(
    base_rgba: np.ndarray, profile_id: str
) -> tuple[np.ndarray, np.ndarray]:
    """Independent deterministic fixture analyzer matching the LabPBR contract."""
    profile = P.PROFILES[profile_id]
    height, width = base_rgba.shape[:2]
    opaque = base_rgba[..., 3] > 0
    rgb = base_rgba[..., :3].astype(np.float64) / 255.0
    luminance = 0.2126 * rgb[..., 0] + 0.7152 * rgb[..., 1] + 0.0722 * rgb[..., 2]
    value = rgb.max(axis=2)
    frames = verifier.frames_for(width, height)
    frame_h = height // frames

    height_f = np.zeros((height, width), dtype=np.float64)
    for frame in range(frames):
        rows = slice(frame * frame_h, (frame + 1) * frame_h)
        op = opaque[rows]
        lum = luminance[rows]
        if bool(op.any()):
            lo = float(lum[op].min())
            hi = float(lum[op].max())
            if hi - lo > 1e-9:
                norm = (lum - lo) / (hi - lo)
            else:
                norm = np.full(lum.shape, 0.5)
            height_f[rows] = np.where(op, np.clip(norm, 0.0, 1.0), 0.0)

    slope_x = np.zeros((height, width), dtype=np.float64)
    slope_y = np.zeros((height, width), dtype=np.float64)
    for frame in range(frames):
        rows = slice(frame * frame_h, (frame + 1) * frame_h)
        hf = height_f[rows]
        op = opaque[rows]
        gx = 0.5 * (np.roll(hf, -1, axis=1) - np.roll(hf, 1, axis=1))
        gy = 0.5 * (np.roll(hf, -1, axis=0) - np.roll(hf, 1, axis=0))
        slope_x[rows] = np.where(op, -gx * profile.normal_strength * 2.0, 0.0)
        slope_y[rows] = np.where(op, -gy * profile.normal_strength * 2.0, 0.0)
    inverse = 1.0 / np.sqrt(slope_x * slope_x + slope_y * slope_y + 1.0)
    nx = slope_x * inverse
    ny = slope_y * inverse
    tilt = np.sqrt(nx * nx + ny * ny)
    shrink = np.where(tilt > 0.95, 0.95 / np.maximum(tilt, 1e-12), 1.0)
    nx *= shrink
    ny *= shrink
    normal_r = np.clip(np.rint(128.0 + nx * 127.0), 0, 255).astype(np.uint8)
    normal_g = np.clip(np.rint(128.0 + ny * 127.0), 0, 255).astype(np.uint8)

    height_mean = float(height_f[opaque].mean()) if bool(opaque.any()) else 0.5
    cavity = np.clip(height_mean - height_f, 0.0, 1.0)
    ao_values = np.clip(
        np.rint(255.0 - profile.ao_strength * 90.0 * cavity), 0, 255
    ).astype(np.uint8)
    ao = np.where(opaque, ao_values, 255).astype(np.uint8)
    height_u8 = np.where(
        opaque, np.clip(np.rint(height_f * 255.0), 0, 255), 0
    ).astype(np.uint8)
    normal = np.stack([normal_r, normal_g, ao, height_u8], axis=-1).astype(np.uint8)
    normal[~opaque] = (128, 128, 255, 0)

    metal_sel = np.zeros((height, width), dtype=bool)
    if profile.metal is not None:
        if profile.metal_mask == "copper_oxide":
            metal_sel = _copper_metal_mask(rgb) & opaque
        else:
            metal_sel = opaque.copy()

    roughness = np.full((height, width), float(profile.base_roughness), dtype=np.float64)
    if profile.patina_roughness is not None:
        roughness = np.where(opaque & ~metal_sel, float(profile.patina_roughness), roughness)
    roughness = np.where(
        opaque,
        np.clip(
            roughness + float(profile.roughness_variation) * (height_f - 0.5) * 0.8,
            P.SMOOTHNESS_MIN_ROUGHNESS,
            1.0,
        ),
        0.0,
    )
    spec_r = np.where(
        opaque,
        np.clip(np.rint(255.0 * (1.0 - np.sqrt(roughness))), 0, 255),
        128,
    ).astype(np.uint8)
    dielectric_green = P.dielectric_f0_to_green(profile.f0)
    spec_g = np.full((height, width), 128, dtype=np.uint8)
    spec_g[opaque] = dielectric_green
    if profile.metal is not None:
        metal_id = P.PREDEFINED_METAL_IDS[profile.metal]
        spec_g[metal_sel] = metal_id
    blue_value = P.material_blue(profile.porosity, profile.sss)
    spec_b = np.where(opaque, blue_value, 0).astype(np.uint8)

    mode = profile.emission_mode
    strength = float(profile.emissive_strength)
    if mode == "none" or strength <= 0.0:
        emission = np.zeros((height, width), dtype=np.float64)
    elif mode == "all":
        emission = strength * (0.25 + 0.75 * luminance) * 255.0
    elif mode == "bright":
        mask = _smoothstep(0.70, 0.96, value) * (0.82 + 0.18 * luminance)
        emission = strength * mask * 255.0
    elif mode == "red":
        redness = np.maximum(rgb[..., 0] - np.maximum(rgb[..., 1], rgb[..., 2]), 0.0)
        mask = _smoothstep(0.15, 0.65, redness) * (0.82 + 0.18 * rgb[..., 0])
        emission = strength * mask * 255.0
    elif mode == "cyan":
        cyan = np.maximum(np.minimum(rgb[..., 1], rgb[..., 2]) - rgb[..., 0], 0.0)
        mask = (
            _smoothstep(0.18, 0.55, cyan)
            * _smoothstep(0.30, 0.80, value)
            * (0.82 + 0.18 * luminance)
        )
        emission = strength * mask * 255.0
    else:  # pragma: no cover - shared taxonomy is validated
        raise AssertionError(f"unknown emission mode {mode!r}")
    emission = np.where(opaque, np.clip(np.rint(emission), 0, 254), 0.0).astype(np.uint8)
    if mode == "all" and strength > 0.0:
        emission = np.where(opaque, np.maximum(emission, 1), 0).astype(np.uint8)

    specular = np.stack([spec_r, spec_g, spec_b, emission], axis=-1).astype(np.uint8)
    specular[~opaque] = (128, 128, 0, 0)
    return specular, normal


def _fixture_stats(
    base_rgba: np.ndarray, spec_rgba: np.ndarray, normal_rgba: np.ndarray
) -> dict[str, float | int]:
    measured = verifier.measure_maps(base_rgba, spec_rgba, normal_rgba)
    nr = normal_rgba[..., 0].astype(np.float64)
    ng = normal_rgba[..., 1].astype(np.float64)

    def f6(value: float) -> float:
        return round(float(value), 6)

    return {
        "roughness_mean": f6(measured["roughness_mean_all"]),
        "roughness_min": f6(measured["roughness_min_all"]),
        "roughness_max": f6(measured["roughness_max_all"]),
        "metal_fraction": f6(measured["metal_fraction_all"]),
        "emissive_texels": int(measured["emissive_texels"]),
        "emissive_max": int(measured["emissive_max"]),
        "normal_mean_abs_xy": f6(
            (float(np.abs(nr - 128.0).mean()) + float(np.abs(ng - 128.0).mean())) * 0.5
        ),
        "height_mean": f6(measured["height_mean_all"]),
        "ao_mean": f6(measured["ao_mean_all"]),
        "opaque_fraction": f6(measured["opaque_fraction"]),
    }


def write_zip(
    path: Path,
    entries: dict[str, bytes],
    *,
    order: list[str] | None = None,
    timestamp: tuple[int, int, int, int, int, int] = ZIP_TS,
    extra_entries: tuple[tuple[str, bytes, tuple[int, int, int, int, int, int]], ...] = (),
) -> None:
    names = list(order) if order is not None else sorted(entries)
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)  # duplicate-name fixture writes
        _write_zip_entries(path, entries, names, timestamp, extra_entries)


def _write_zip_entries(
    path: Path,
    entries: dict[str, bytes],
    names: list[str],
    timestamp: tuple[int, int, int, int, int, int],
    extra_entries: tuple[tuple[str, bytes, tuple[int, int, int, int, int, int]], ...],
) -> None:
    with zipfile.ZipFile(path, "w") as zf:
        for name in names:
            info = zipfile.ZipInfo(name, date_time=timestamp)
            info.compress_type = (
                zipfile.ZIP_STORED if name.endswith(".png") else zipfile.ZIP_DEFLATED
            )
            info.external_attr = 0o100644 << 16
            info.create_system = 3
            zf.writestr(info, entries[name])
        for name, data, extra_ts in extra_entries:
            # ZipInfo.__init__ rewrites backslashes to '/' on Windows; assign the
            # raw name afterwards so unsafe-name tests exercise the exact bytes.
            info = zipfile.ZipInfo("placeholder", date_time=extra_ts)
            info.filename = name
            info.compress_type = zipfile.ZIP_STORED
            info.external_attr = 0o100644 << 16
            info.create_system = 3
            zf.writestr(info, data)


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Fixture:
    """Mutable synthetic jar + pack pair for verifier tests."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.root.mkdir(parents=True, exist_ok=True)
        self.jar_path = self.root / "tiny-client.jar"
        self.zip_path = self.root / "RedstonePBR-1.1.0.zip"
        self.profile_by_name: dict[str, str] = {}
        self.base_arrays: dict[str, np.ndarray] = {}
        self.spec_arrays: dict[str, np.ndarray] = {}
        self.normal_arrays: dict[str, np.ndarray] = {}
        self.jar_entries: dict[str, bytes] = {}
        self.jar_extra_entries: dict[str, bytes] = {}
        self.pack_entries: dict[str, bytes] = {}
        self.manifest: dict = {}

        for spec in BLOCK_SPECS:
            name, profile_id = spec[0], spec[1]
            rgba = _base_rgba(spec)
            self.profile_by_name[name] = profile_id
            self.base_arrays[name] = rgba
            self.spec_arrays[name], self.normal_arrays[name] = _sidecar_arrays(
                rgba, profile_id
            )
            self.jar_entries[f"{BLOCK_PREFIX}{name}.png"] = _base_png(name, rgba)

        self.jar_entries["assets/minecraft/lang/en_us.json"] = b'{"menu":"synthetic"}\n'
        self.jar_entries["assets/minecraft/textures/item/apple.png"] = _rgba_png(
            np.dstack(
                [
                    _varied_rgb(901, 8, 8, (180, 40, 40), 50),
                    np.full((8, 8), 255, dtype=np.uint8),
                ]
            )
        )
        self.jar_entries[f"{BLOCK_PREFIX}stone.png.mcmeta"] = b'{"animation":{"frametime":1}}\n'
        self.jar_entries["assets/othermod/lang/en_us.json"] = b'{"other":"asset"}\n'
        self.jar_entries["assets/.mcassetsroot"] = b""
        self.jar_entries[VANILLA_ATLAS_ENTRY] = VANILLA_ATLAS_BYTES
        self.jar_extra_entries["data/.mcassetsroot"] = b""
        self.jar_extra_entries[f"{BLOCK_PREFIX}"] = b""
        self.pack_entries = dict(self.jar_entries)
        self.pack_entries["pack.png"] = self._icon_bytes()
        self.pack_entries["pack.mcmeta"] = self._mcmeta_bytes()
        self.write_jar()
        self.manifest = self._build_manifest()
        self.write_pack()

    # -- builders --------------------------------------------------------

    @staticmethod
    def _icon_bytes(size: int = 64) -> bytes:
        icon = Image.new("RGBA", (size, size), (120, 60, 30, 255))
        for y in range(size):
            for x in range(size):
                if (x - size // 2) ** 2 + (y - size // 2) ** 2 < (size // 3) ** 2:
                    icon.putpixel((x, y), (255, 180, 80, 255))
        return _png(icon)

    @staticmethod
    def _mcmeta_bytes() -> bytes:
        payload = {
            "pack": {
                "pack_format": P.PACK_FORMAT,
                "min_format": list(P.MIN_FORMAT),
                "max_format": list(P.MAX_FORMAT),
                "description": P.PACK_DESCRIPTION,
            }
        }
        return (json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode(
            "utf-8"
        )

    def _build_manifest(self) -> dict:
        mapping = dict(self.profile_by_name)
        jar_bytes = self._jar_bytes()
        textures: dict[str, dict] = {}
        for name in self.base_arrays:
            textures[name] = {}
        manifest = {
            "schema": P.MANIFEST_SCHEMA,
            "pack": {
                "name": P.PACK_NAME,
                "version": P.PACK_VERSION,
                "id": P.PACK_ID,
                "format": P.PACK_FORMAT,
                "min_format": list(P.MIN_FORMAT),
                "max_format": list(P.MAX_FORMAT),
                "description": P.PACK_DESCRIPTION,
            },
            "source_jar": {
                "filename": self.jar_path.name,
                "sha256": _sha(jar_bytes),
                "size_bytes": len(jar_bytes),
            },
            "ai_cache": {
                "path": "resourcepack/ai/material_proposals.json",
                "sha256": _sha(
                    json.dumps(mapping, sort_keys=True, separators=(",", ":")).encode("utf-8")
                ),
                "model": "synthetic-test-model",
                "prompt_version": P.AI_PROMPT_VERSION,
                "mapped_textures": len(mapping),
            },
            "policy": {
                "vanilla_assets": "byte-identical",
                "vanilla_art": "byte-identical",
                "sidecar_layout": "relocated textures/labpbr/block (loader-preferred safe tree)",
                "pbr_standard": "LabPBR 1.3",
            },
            "counts": {},
            "profiles": P.profile_counts(mapping),
            "textures": textures,
        }
        self.manifest = manifest
        for name in self.base_arrays:
            self.materialize_texture(name)
        self.sync_manifest_entry()
        self.update_metadata()
        self.sync_manifest_entry()
        return manifest

    def _jar_bytes(self) -> bytes:
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as zf:
            entries = dict(self.jar_entries)
            entries.update(self.jar_extra_entries)
            entries["assets/"] = b""
            entries["assets/minecraft/textures/block/"] = b""
            for name in sorted(entries):
                info = zipfile.ZipInfo(name, date_time=BASE_TS)
                info.compress_type = (
                    zipfile.ZIP_DEFLATED if not name.endswith((".png", "/")) else zipfile.ZIP_STORED
                )
                zf.writestr(info, entries[name])
        return buffer.getvalue()

    # -- serialization / mutation helpers -------------------------------

    def write_jar(self) -> None:
        self.jar_path.write_bytes(self._jar_bytes())

    def materialize_texture(self, name: str) -> None:
        if name not in self.base_arrays:
            return
        base = self.base_arrays[name]
        spec = self.spec_arrays[name]
        normal = self.normal_arrays[name]
        base_path = f"{BLOCK_PREFIX}{name}.png"
        spec_path = f"{RELOCATED_PREFIX}{name}_s.png"
        normal_path = f"{RELOCATED_PREFIX}{name}_n.png"
        base_bytes = self.pack_entries[base_path]
        spec_bytes = _rgba_png(spec)
        normal_bytes = _rgba_png(normal)
        self.pack_entries[spec_path] = spec_bytes
        self.pack_entries[normal_path] = normal_bytes
        stats = _fixture_stats(base, spec, normal)
        self.manifest["textures"][name] = {
            "profile": self.manifest["textures"].get(name, {}).get(
                "profile", self.profile_by_name[name]
            ),
            "width": int(base.shape[1]),
            "height": int(base.shape[0]),
            "frames": verifier.frames_for(int(base.shape[1]), int(base.shape[0])),
            "base_sha256": _sha(base_bytes),
            "specular": {
                "sha256": _sha(spec_bytes),
                "size_bytes": len(spec_bytes),
                "stats": dict(stats),
            },
            "normal": {
                "sha256": _sha(normal_bytes),
                "size_bytes": len(normal_bytes),
                "stats": dict(stats),
            },
        }

    def refresh_source_jar(self) -> None:
        data = self.jar_path.read_bytes()
        self.manifest["source_jar"] = {
            "filename": self.jar_path.name,
            "sha256": _sha(data),
            "size_bytes": len(data),
        }

    def update_metadata(self) -> None:
        counts = {
            "vanilla_assets": len(self.jar_entries),
            "vanilla_pngs": sum(1 for name in self.jar_entries if name.endswith(".png")),
            "block_textures": len(self.manifest["textures"]),
            "specular_maps": len(self.manifest["textures"]),
            "normal_maps": len(self.manifest["textures"]),
            "relocated_sidecars": sum(
                1
                for name in self.pack_entries
                if name.startswith(RELOCATED_PREFIX) and name.endswith((".png",))
                and name[: -len(".png")].endswith(("_s", "_n"))
            ),
            "animated_strips": sum(
                1 for entry in self.manifest["textures"].values() if entry["frames"] > 1
            ),
            "zip_entries": len(self.pack_entries),
        }
        self.manifest["counts"] = counts
        self.manifest["profiles"] = P.profile_counts(
            {name: entry["profile"] for name, entry in self.manifest["textures"].items()}
        )
        self.refresh_source_jar()

    def sync_manifest_entry(self) -> None:
        self.pack_entries[P.MANIFEST_ENTRY] = (
            json.dumps(self.manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
        ).encode("utf-8")

    def write_pack(
        self,
        *,
        entries: dict[str, bytes] | None = None,
        order: list[str] | None = None,
        timestamp: tuple[int, int, int, int, int, int] = ZIP_TS,
        extra_entries: tuple[tuple[str, bytes, tuple[int, int, int, int, int, int]], ...] = (),
    ) -> None:
        write_zip(
            self.zip_path,
            self.pack_entries if entries is None else entries,
            order=order,
            timestamp=timestamp,
            extra_entries=extra_entries,
        )

    def rebuild(self) -> None:
        for name in list(self.base_arrays):
            self.materialize_texture(name)
        self.sync_manifest_entry()
        self.update_metadata()
        self.sync_manifest_entry()
        self.write_pack()

    def set_manifest(self) -> None:
        self.sync_manifest_entry()
        self.write_pack()

    def replace_base(self, name: str, rgba: np.ndarray) -> None:
        """Replace a pack (not jar) base PNG bytes with new RGBA pixels."""
        self.base_arrays[name] = rgba
        self.pack_entries[f"{BLOCK_PREFIX}{name}.png"] = _rgba_png(rgba)

    def set_profile(self, name: str, profile_id: str) -> None:
        """Reassign a texture's profile and regenerate consistent fixture maps."""
        self.manifest["textures"][name]["profile"] = profile_id
        self.spec_arrays[name], self.normal_arrays[name] = _sidecar_arrays(
            self.base_arrays[name], profile_id
        )

    def place_jar_at(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(self._jar_bytes())
        self.jar_path = path
        self.refresh_source_jar()
        self.sync_manifest_entry()
        self.write_pack()


# ---------------------------------------------------------------------------
# Test case
# ---------------------------------------------------------------------------


class VerifyRedstonePbrPackTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="pbr-verifier-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.empty_gradle = self.tmp / "empty-gradle-home"
        self.empty_gradle.mkdir()
        self._counter = 0
        self.fx = self.fresh()

    def fresh(self, tag: str = "fx") -> Fixture:
        self._counter += 1
        return Fixture(self.tmp / f"{tag}-{self._counter}")

    # -- helpers ---------------------------------------------------------

    def run_cli(
        self,
        *args: object,
        gradle_home: Path | None = None,
        use_jar: bool = True,
        expected_sha: str | None = None,
    ) -> tuple[int, str, str]:
        argv: list[str] = ["--zip", str(args[0] if args else self.fx.zip_path)]
        index = 1
        if use_jar:
            jar = args[index] if len(args) > index else self.fx.jar_path
            argv += ["--jar", str(jar)]
            index += 1
        if expected_sha is not None:
            argv += ["--expected-sha256", expected_sha]
        env = {"GRADLE_USER_HOME": str(gradle_home or self.empty_gradle)}
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.dict(os.environ, env):
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = verifier.main(argv)
        return code, stdout.getvalue(), stderr.getvalue()

    def check_line(self, stdout: str, name: str) -> str:
        for line in stdout.splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[0] in ("PASS", "FAIL") and parts[1] == name:
                return line
        self.fail(f"check {name!r} missing from output:\n{stdout}")

    def assert_check(
        self,
        stdout: str,
        name: str,
        status: str,
        *contains: str,
    ) -> str:
        line = self.check_line(stdout, name)
        self.assertTrue(
            line.startswith(status + "  "),
            f"expected {status} for {name}, got: {line}",
        )
        for text in contains:
            self.assertIn(text, line, f"missing {text!r} in line: {line}")
        return line

    # -- happy path ------------------------------------------------------

    def test_valid_fixture_passes_all_checks(self) -> None:
        self.assertEqual(P.PACK_VERSION, "1.1.0")
        self.assertEqual(self.fx.zip_path.name, "RedstonePBR-1.1.0.zip")
        sha = _sha(self.fx.zip_path.read_bytes())
        code, stdout, stderr = self.run_cli(expected_sha=sha)
        self.assertEqual(code, 0, f"stdout:\n{stdout}\nstderr:\n{stderr}")
        self.assertEqual(stderr, "")
        self.assertIn("VERDICT: PASS", stdout)
        check_lines = [line for line in stdout.splitlines() if line.startswith(("PASS", "FAIL"))]
        self.assertGreaterEqual(len(check_lines), 28)
        self.assertTrue(all(line.startswith("PASS  ") for line in check_lines), stdout)

        self.assert_check(stdout, "zip.integrity", "PASS", "testzip ok")
        self.assert_check(stdout, "zip.names", "PASS", "unique relative file paths")
        self.assert_check(stdout, "zip.determinism", "PASS")
        self.assert_check(
            stdout,
            "pack.mcmeta",
            "PASS",
            "pack_format=104",
            "min_format=[104, 0]",
            "plain {pack} metadata, no filter override, canonical bytes",
        )
        self.assert_check(stdout, "pack.icon", "PASS", "64x64")
        self.assert_check(stdout, "manifest.schema", "PASS", "schema=1")
        self.assert_check(stdout, "manifest.source_jar", "PASS", self.fx.jar_path.name)
        self.assert_check(stdout, "pack.entries", "PASS", "vanilla assets")
        self.assert_check(
            stdout,
            "vanilla.assets",
            "PASS",
            f"{len(self.fx.jar_entries)}/{len(self.fx.jar_entries)} jar assets byte-identical",
            "all jar assets, no overlay",
            f"{VANILLA_ATLAS_ENTRY} untouched",
            "vanilla_art=byte-identical",
            "non-minecraft assets=2",
            "assets/.mcassetsroot=True",
        )
        self.assert_check(
            stdout,
            "sidecars.relocated",
            "PASS",
            "0 sidecars under textures/block",
            "80 relocated sidecars under textures/labpbr/block (40 _s + 40 _n)",
            "stems match 40 base block stems",
            "base textures present",
            "collisions=0",
            "never stitched",
        )
        self.assert_check(
            stdout,
            "vanilla.sidecars",
            "PASS",
            f"bases={len(self.fx.base_arrays)}",
            "collisions=0",
            "legacy textures/block sidecars=0",
            "extras=0",
        )
        self.assert_check(
            stdout,
            "sidecars.format",
            "PASS",
            f"{len(self.fx.base_arrays)}/{len(self.fx.base_arrays)} textures decoded",
            "RGBA8",
        )
        cutout_line = self.assert_check(stdout, "semantics.cutout", "PASS", "transparent cutout texels")
        self.assertNotIn(" 0 transparent cutout texels", cutout_line)
        self.assert_check(stdout, "semantics.pixels", "PASS")
        self.assert_check(stdout, "manifest.textures", "PASS", "sha256/size_bytes")
        self.assert_check(stdout, "manifest.stats", "PASS", "recomputed pixel statistics match")
        self.assert_check(stdout, "manifest.counts", "PASS", "animated strips", "histogram matches")
        self.assert_check(stdout, "semantics.diversity", "PASS", "profiles_used=")
        self.assert_check(stdout, "semantics.emission", "PASS", "emission_mode=none")
        self.assert_check(stdout, "semantics.metal", "PASS", "copper_block metal=", "oxidized_copper patina=")
        self.assert_check(
            stdout,
            "semantics.representatives",
            "PASS",
            "checked 26/26 present representative textures",
        )
        self.assert_check(stdout, "pack.sha256", "PASS", f"expected {sha} == actual {sha}")

        # Both 16x32 strips (water_still, lava_still) are counted as animated.
        self.assertIn("6 animated strips", stdout)
        report = verifier.verify_pack(self.fx.zip_path, self.fx.jar_path, sha)
        self.assertTrue(report.ok)
        self.assertEqual(report.zip_sha256, sha)
        self.assertEqual(report.zip_size, self.fx.zip_path.stat().st_size)

    # -- vanilla asset byte identity ------------------------------------

    def test_mutated_base_byte_fails_vanilla_assets(self) -> None:
        rgba = self.fx.base_arrays["stone"].copy()
        rgba[1, 2, 0] = (int(rgba[1, 2, 0]) + 17) % 256
        self.fx.replace_base("stone", rgba)
        self.fx.rebuild()
        code, stdout, stderr = self.run_cli()
        self.assertEqual(code, 1, stdout + stderr)
        self.assert_check(
            stdout,
            "vanilla.assets",
            "FAIL",
            "modified vanilla asset",
            "assets/minecraft/textures/block/stone.png",
            "jar sha256=",
            "pack sha256=",
        )
        # Manifest was refreshed: the only defect is the changed vanilla byte.
        self.assert_check(stdout, "manifest.textures", "PASS")
        self.assert_check(stdout, "semantics.pixels", "PASS")
        self.assertIn("VERDICT: FAIL", stdout)

    def test_mutated_non_block_asset_fails(self) -> None:
        path = "assets/minecraft/lang/en_us.json"
        self.fx.pack_entries[path] = self.fx.pack_entries[path] + b" "
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(stdout, "vanilla.assets", "FAIL", "modified vanilla asset", path)

    def test_mutated_non_block_png_still_fails_vanilla_assets(self) -> None:
        path = "assets/minecraft/textures/item/apple.png"
        replacement = _rgba_png(
            np.dstack(
                [
                    _varied_rgb(902, 8, 8, (20, 190, 90), 60),
                    np.full((8, 8), 255, dtype=np.uint8),
                ]
            )
        )
        self.assertNotEqual(self.fx.pack_entries[path], replacement)
        self.fx.pack_entries[path] = replacement
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(stdout, "vanilla.assets", "FAIL", "modified vanilla asset", path)

    # -- vanilla blocks atlas stays byte-identical -----------------------

    def test_vanilla_blocks_atlas_missing_from_pack_fails(self) -> None:
        fx = self.fresh("atlas-missing-pack")
        del fx.pack_entries[VANILLA_ATLAS_ENTRY]
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "vanilla.assets",
            "FAIL",
            f"missing vanilla asset {VANILLA_ATLAS_ENTRY!r}",
        )
        self.assert_check(stdout, "sidecars.relocated", "PASS")
        self.assertIn("VERDICT: FAIL", stdout)

    def test_vanilla_blocks_atlas_missing_from_jar_fails(self) -> None:
        fx = self.fresh("atlas-missing-jar")
        del fx.jar_entries[VANILLA_ATLAS_ENTRY]
        fx.write_jar()
        fx.update_metadata()
        fx.sync_manifest_entry()
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "vanilla.assets",
            "FAIL",
            "client jar is missing the vanilla atlas definition",
            VANILLA_ATLAS_ENTRY,
        )
        self.assert_check(
            stdout,
            "pack.entries",
            "FAIL",
            f"unexpected entry {VANILLA_ATLAS_ENTRY!r}",
        )

    def test_mutated_blocks_atlas_fails_byte_identity(self) -> None:
        atlas_payload = json.loads(VANILLA_ATLAS_BYTES)
        with_filter = json.loads(json.dumps(atlas_payload))
        with_filter["sources"].append(
            {"type": "minecraft:filter", "pattern": {"namespace": "minecraft", "path": "^block/.*_[sn]$"}}
        )
        cases = {
            "extra-filter": (json.dumps(with_filter, separators=(",", ":")) + "\n").encode("utf-8"),
            "whitespace": VANILLA_ATLAS_BYTES + b"\n",
            "reformatted": (json.dumps(atlas_payload, indent=2) + "\n").encode("utf-8"),
        }
        for index, (label, data) in enumerate(cases.items()):
            with self.subTest(label=label):
                fx = self.fresh(f"atlas-mutated-{index}")
                self.assertNotEqual(data, VANILLA_ATLAS_BYTES)
                fx.pack_entries[VANILLA_ATLAS_ENTRY] = data
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(
                    stdout,
                    "vanilla.assets",
                    "FAIL",
                    "modified vanilla asset",
                    VANILLA_ATLAS_ENTRY,
                )
                self.assert_check(stdout, "sidecars.relocated", "PASS")
                self.assertIn("VERDICT: FAIL", stdout)

        # No special-casing: whatever vanilla blocks.json bytes the jar carries
        # (even a filter source) are copied byte-identically and accepted.
        fx = self.fresh("atlas-verbatim")
        custom = (
            b'{"sources":[{"type":"minecraft:filter","pattern":'
            b'{"namespace":"minecraft","path":"^block/.*$"}}]}\n'
        )
        fx.jar_entries[VANILLA_ATLAS_ENTRY] = custom
        fx.pack_entries[VANILLA_ATLAS_ENTRY] = custom
        fx.write_jar()
        fx.update_metadata()
        fx.sync_manifest_entry()
        fx.write_pack()
        code, stdout, stderr = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 0, stdout + stderr)
        self.assertIn("VERDICT: PASS", stdout)
        self.assert_check(stdout, "vanilla.assets", "PASS", f"{VANILLA_ATLAS_ENTRY} untouched")

    def test_pack_mcmeta_filter_override_and_noncanonical_bytes_fail(self) -> None:
        valid = json.loads(self.fx.pack_entries["pack.mcmeta"])
        self.assertEqual(set(valid), {"pack"})

        def serialize(payload: object) -> bytes:
            return (
                json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
            ).encode("utf-8")

        with_filter = json.loads(json.dumps(valid))
        with_filter["filter"] = {
            "block": [{"namespace": "minecraft", "path": "^atlases/blocks\\.json$"}]
        }
        extra_top = json.loads(json.dumps(valid))
        extra_top["comment"] = "extra"
        wrong_description = json.loads(json.dumps(valid))
        wrong_description["pack"]["description"] = "different description"
        reordered = {
            "pack": {
                "description": valid["pack"]["description"],
                "pack_format": valid["pack"]["pack_format"],
                "min_format": valid["pack"]["min_format"],
                "max_format": valid["pack"]["max_format"],
            }
        }
        cases = (
            (
                "filter-override",
                serialize(with_filter),
                "must be plain {pack} metadata with no filter override",
            ),
            (
                "unexpected-top-key",
                serialize(extra_top),
                "unexpected top-level key(s): ['comment']",
            ),
            (
                "wrong-description",
                serialize(wrong_description),
                "does not match contract PACK_DESCRIPTION",
            ),
            (
                "missing-pack-object",
                serialize({}),
                "'pack' object missing",
            ),
            (
                "non-canonical-bytes",
                json.dumps(valid).encode("utf-8"),
                "canonical plain {pack} document",
            ),
            (
                "non-canonical-key-order",
                (json.dumps(reordered, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
                "canonical plain {pack} document",
            ),
        )
        for index, (label, metadata_bytes, expected_fragment) in enumerate(cases):
            with self.subTest(label=label):
                fx = self.fresh(f"mcmeta-plain-{index}")
                fx.pack_entries["pack.mcmeta"] = metadata_bytes
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(stdout, "pack.mcmeta", "FAIL", expected_fragment)
                self.assert_check(stdout, "sidecars.relocated", "PASS")
                self.assertIn("VERDICT: FAIL", stdout)

    def test_extra_atlas_definition_in_pack_fails(self) -> None:
        extra_name = "assets/minecraft/atlases/extra.json"
        self.fx.pack_entries[extra_name] = VANILLA_ATLAS_BYTES
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.entries", "FAIL", f"unexpected entry {extra_name!r}")

    def test_missing_vanilla_non_block_assets_fail(self) -> None:
        for index, missing in enumerate(
            (
                "assets/othermod/lang/en_us.json",
                "assets/.mcassetsroot",
                "assets/minecraft/textures/block/stone.png.mcmeta",
                "assets/minecraft/textures/item/apple.png",
            )
        ):
            with self.subTest(missing=missing):
                fx = self.fresh(f"missing-{index}")
                del fx.pack_entries[missing]
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1)
                self.assert_check(
                    stdout, "vanilla.assets", "FAIL", f"missing vanilla asset {missing!r}"
                )

    def test_data_mcassetsroot_not_required_and_extra_top_level_fails(self) -> None:
        # Valid fixture already proves data/.mcassetsroot is not required.
        self.assertNotIn("data/.mcassetsroot", self.fx.pack_entries)
        self.fx.pack_entries["data/.mcassetsroot"] = b""
        self.fx.sync_manifest_entry()
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "pack.entries", "FAIL", "unexpected entry 'data/.mcassetsroot'"
        )

    # -- relocated sidecar tree ------------------------------------------

    def test_relocated_sidecar_missing_fails(self) -> None:
        for index, (suffix, kind) in enumerate(
            (("_s.png", "specular"), ("_n.png", "normal"))
        ):
            with self.subTest(kind=kind):
                fx = self.fresh(f"reloc-missing-{index}")
                missing = f"{RELOCATED_PREFIX}stone{suffix}"
                del fx.pack_entries[missing]
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(
                    stdout,
                    "sidecars.relocated",
                    "FAIL",
                    f"missing relocated {kind} sidecar",
                    missing,
                )
                self.assert_check(
                    stdout,
                    "vanilla.sidecars",
                    "FAIL",
                    f"missing {kind} sidecar",
                    missing,
                )
                self.assertIn("VERDICT: FAIL", stdout)

    def test_sidecar_beside_base_in_legacy_block_tree_fails(self) -> None:
        for suffix in ("_s.png", "_n.png"):
            with self.subTest(suffix=suffix):
                fx = self.fresh(f"reloc-beside-{suffix[1]}")
                relocated = f"{RELOCATED_PREFIX}stone{suffix}"
                legacy = f"{BLOCK_PREFIX}stone{suffix}"
                fx.pack_entries[legacy] = fx.pack_entries[relocated]
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(
                    stdout,
                    "sidecars.relocated",
                    "FAIL",
                    "legacy sidecar under textures/block",
                    legacy,
                )
                self.assert_check(
                    stdout,
                    "vanilla.sidecars",
                    "FAIL",
                    "extra block texture/sidecar",
                    legacy,
                )
                self.assertIn("VERDICT: FAIL", stdout)

    def test_sidecar_moved_from_relocated_to_legacy_tree_fails(self) -> None:
        for suffix, kind in (("_s.png", "specular"), ("_n.png", "normal")):
            with self.subTest(kind=kind):
                fx = self.fresh(f"reloc-moved-{kind}")
                relocated = f"{RELOCATED_PREFIX}stone{suffix}"
                legacy = f"{BLOCK_PREFIX}stone{suffix}"
                fx.pack_entries[legacy] = fx.pack_entries.pop(relocated)
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(
                    stdout,
                    "sidecars.relocated",
                    "FAIL",
                    "legacy sidecar under textures/block",
                    legacy,
                    f"missing relocated {kind} sidecar",
                )
                self.assert_check(
                    stdout,
                    "vanilla.sidecars",
                    "FAIL",
                    f"missing {kind} sidecar",
                    "extra block texture/sidecar",
                )

    def test_extra_relocated_sidecar_without_base_stem_fails(self) -> None:
        ghost = f"{RELOCATED_PREFIX}ghost_s.png"
        self.fx.pack_entries[ghost] = self.fx.pack_entries[f"{RELOCATED_PREFIX}stone_s.png"]
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "sidecars.relocated",
            "FAIL",
            "unexpected entry in relocated sidecar tree",
            ghost,
        )
        self.assert_check(stdout, "pack.entries", "FAIL", f"unexpected entry {ghost!r}")

    def test_relocated_sidecar_with_wrong_stem_or_prefix_fails(self) -> None:
        fx = self.fresh("reloc-foreign-tree")
        foreign = "assets/minecraft/textures/labpbr/block/nested/stone_s.png"
        fx.pack_entries[foreign] = fx.pack_entries[f"{RELOCATED_PREFIX}stone_s.png"]
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1, stdout)
        self.assert_check(
            stdout,
            "sidecars.relocated",
            "FAIL",
            "unexpected entry in relocated sidecar tree",
            foreign,
        )

    # -- sidecars presence / collisions ---------------------------------

    def test_missing_sidecar_fails(self) -> None:
        for index, (suffix, expected_msg) in enumerate(
            (("_s.png", "missing specular sidecar"), ("_n.png", "missing normal sidecar"))
        ):
            with self.subTest(suffix=suffix):
                fx = self.fresh(f"no-sidecar-{index}")
                missing = f"{RELOCATED_PREFIX}stone{suffix}"
                del fx.pack_entries[missing]
                fx.sync_manifest_entry()
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1)
                self.assert_check(stdout, "vanilla.sidecars", "FAIL", expected_msg, missing)
        self.assert_check(stdout, "sidecars.format", "PASS", "39/40 textures decoded")

    def test_extra_sidecar_fails(self) -> None:
        extra = f"{RELOCATED_PREFIX}ghost_s.png"
        self.fx.pack_entries[extra] = self.fx.pack_entries[f"{RELOCATED_PREFIX}stone_s.png"]
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "sidecars.relocated", "FAIL", "unexpected entry in relocated sidecar tree", extra
        )
        self.assert_check(stdout, "pack.entries", "FAIL", f"unexpected entry {extra!r}")

    def test_sidecar_collision_with_vanilla_asset_fails(self) -> None:
        fx = self.fresh("collision")
        collision = f"{RELOCATED_PREFIX}stone_s.png"
        # Add the colliding path as a *vanilla* jar asset too.
        fx.jar_entries[collision] = _rgba_png(np.full((16, 16, 4), 128, dtype=np.uint8))
        fx.pack_entries[collision] = fx.jar_entries[collision]
        fx.write_jar()
        fx.refresh_source_jar()
        fx.sync_manifest_entry()
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "vanilla.sidecars", "FAIL", "collides with vanilla asset", collision
        )

    # -- sidecar RGBA8 / dimensions / normal validity --------------------

    def test_bad_sidecar_dimensions_fail(self) -> None:
        for index, (kind, suffix) in enumerate(
            (("specular", "_s.png"), ("normal", "_n.png"))
        ):
            with self.subTest(kind=kind):
                fx = self.fresh(f"dims-{index}")
                # Both cases: 16x8 instead of 16x16 (full strip required).
                source = fx.spec_arrays["stone"] if kind == "specular" else fx.normal_arrays["stone"]
                small = np.ascontiguousarray(source[:8, :, :])
                path = f"{RELOCATED_PREFIX}stone{suffix}"
                fx.pack_entries[path] = _rgba_png(small)
                fx.sync_manifest_entry()
                fx.write_pack()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1)
                self.assert_check(
                    stdout,
                    "sidecars.format",
                    "FAIL",
                    "stone",
                    f"{kind} map",
                    "16x8",
                    "base is 16x16",
                    "full animation strip required",
                )

    def test_palette_and_rgb_sidecars_rejected(self) -> None:
        # Specular encoded as P-mode PNG, even with all channels preserved.
        spec = self.fx.spec_arrays["stone"]
        palette_png = _png(Image.fromarray(spec, mode="RGBA").convert("P"))
        path = f"{RELOCATED_PREFIX}stone_s.png"
        self.fx.pack_entries[path] = palette_png
        self.fx.sync_manifest_entry()
        self.fx.write_pack()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "sidecars.format",
            "FAIL",
            "stone",
            "specular map",
            "not an RGBA8 PNG",
            "color_type=3",
        )

        # Normal encoded as RGB (no alpha channel).
        fx = self.fresh("rgb-normal")
        normal = fx.normal_arrays["stone"]
        rgb_png = _png(Image.fromarray(normal[..., :3], mode="RGB"))
        npath = f"{RELOCATED_PREFIX}stone_n.png"
        fx.pack_entries[npath] = rgb_png
        fx.sync_manifest_entry()
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "sidecars.format",
            "FAIL",
            "stone",
            "normal map",
            "not an RGBA8 PNG",
            "color_type=2",
        )

    def test_invalid_normal_encoding_fails_with_coordinates_and_bounds(self) -> None:
        self.fx.normal_arrays["stone"][2, 3, 0] = 0
        self.fx.normal_arrays["stone"][2, 3, 1] = 0
        self.fx.rebuild()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        line = self.assert_check(
            stdout,
            "sidecars.normals",
            "FAIL",
            "stone",
            "invalid normal texel",
            "_n.RG=0,0",
            "x=3, y=2",
            "nx^2+ny^2=",
            "> 1.03",
            "unit-disk bound",
        )
        self.assertIn("2.032", line)

    def test_cutout_transparency_rules_fail(self) -> None:
        cases = (
            ("spec_emit", "spec", (3, 10), "transparent texel(s) emit", "_s.A=10"),
            ("spec_metal", "spec", (1, 234), "are metal", "_s.G=234"),
            ("normal_flat", "normal", (0, 140), "non-flat normal", "_n.RG=140,128"),
            ("normal_ao", "normal", (2, 200), "AO!=255", "_n.B=200"),
            ("normal_height", "normal", (3, 77), "height!=0", "_n.A=77"),
        )
        for index, (label, kind, (channel, value), expected, detail) in enumerate(cases):
            with self.subTest(case=label):
                fx = self.fresh(f"cutout-{index}")
                transparent = fx.base_arrays["glass"][..., 3] == 0
                ys, xs = np.nonzero(transparent)
                y, x = int(ys[0]), int(xs[0])
                if kind == "spec":
                    fx.spec_arrays["glass"][y, x, channel] = value
                else:
                    fx.normal_arrays["glass"][y, x, channel] = value
                fx.rebuild()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1)
                self.assert_check(
                    stdout,
                    "semantics.cutout",
                    "FAIL",
                    "glass",
                    expected,
                    detail,
                    f"x={x}, y={y}",
                )

    # -- profile channel semantics --------------------------------------

    def test_dielectric_metal_and_emission_violations_fail(self) -> None:
        # Metal byte on a dielectric profile.
        fx = self.fresh("dielectric-metal")
        fx.spec_arrays["stone"][0, 0, 1] = 230
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "stone",
            "dielectric profile stone_rough",
            "opaque metal texel",
            "_s.G=230",
            "x=0, y=0",
            "expected G<=229",
        )

        # Emission on an emission_mode=none profile.
        fx = self.fresh("none-emits")
        fx.spec_arrays["stone"][0, 0, 3] = 12
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "stone",
            "emission_mode=none",
            "_s.A max=12",
            "x=0, y=0",
        )
        self.assert_check(stdout, "semantics.emission", "FAIL", "stone", "emission_mode=none")

        # Reserved emission sentinel 255.
        fx = self.fresh("alpha-sentinel")
        fx.spec_arrays["lava_still"][0, 0, 3] = 255
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "lava_still",
            "reserved _s.A=255 sentinel",
            "x=0, y=0",
            "0..254",
        )
        self.assert_check(
            stdout, "manifest.stats", "FAIL", "lava_still", "emissive_max=255", "out of bounds [0, 254]"
        )

        # Wrong predefined metal id on iron.
        fx = self.fresh("wrong-metal-id")
        fx.spec_arrays["iron_block"][0, 0, 1] = 231
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "iron_block",
            "expects metal G=230",
            "_s.G=231",
            "x=0, y=0",
        )

        # Wrong copper id for a copper profile.
        fx = self.fresh("wrong-copper-id")
        fx.spec_arrays["copper_block"][0, 0, 1] = 255
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "semantics.pixels", "FAIL", "copper_block", "copper metal must use G=234", "_s.G=255"
        )

        # Wrong dielectric F0 byte.
        fx = self.fresh("wrong-f0")
        fx.spec_arrays["stone"][0, 0, 1] = 10
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "semantics.pixels", "FAIL", "stone", "dielectric profile stone_rough _s.G differs", "=128 +/-2"
        )

        # Wrong material B channel.
        fx = self.fresh("wrong-b")
        fx.spec_arrays["stone"][0, 0, 2] = 99
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "semantics.pixels", "FAIL", "stone", "_s.B differs from material_blue", "=22 +/-1", "first at x=0, y=0"
        )

        # Roughness inconsistent with the profile prior.
        fx = self.fresh("wrong-roughness")
        opaque = fx.base_arrays["stone"][..., 3] > 0
        wrong_smooth = P.roughness_to_smoothness(0.15)
        fx.spec_arrays["stone"][..., 0][opaque] = wrong_smooth
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "stone",
            "opaque roughness mean=",
            "base_roughness=0.82",
            "tolerance 0.2",
        )

    # -- aggregate diversity / emission / metal / representatives --------

    def test_flat_normal_placeholder_fails_diversity(self) -> None:
        for name in self.fx.normal_arrays:
            arr = self.fx.normal_arrays[name]
            arr[..., 0] = 128
            arr[..., 1] = 128
        self.fx.rebuild()
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.diversity",
            "FAIL",
            "flat normal map for structured texture",
            "normal_strength=",
            "opaque base RGB is non-uniform",
        )

    def test_single_profile_and_identical_speculars_fail_diversity(self) -> None:
        fx = self.fresh("one-profile")
        for entry in fx.manifest["textures"].values():
            entry["profile"] = "generic_decor"
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "semantics.diversity", "FAIL", "distinct profiles used", "need >= 20"
        )

        fx = self.fresh("identical-spec")
        shared = fx.spec_arrays["stone"].copy()
        for name in fx.spec_arrays:
            fx.spec_arrays[name] = np.resize(shared, fx.spec_arrays[name].shape)
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "semantics.diversity", "FAIL", "distinct specular maps", "placeholder repetition"
        )

    def test_emission_aggregate_and_representatives_fail(self) -> None:
        # Torch loses all emission: aggregate emission and representative fail.
        fx = self.fresh("torch-no-emit")
        fx.spec_arrays["torch"][..., 3] = 0
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.emission",
            "FAIL",
            "torch",
            "emission_mode=bright",
            "zero emission",
        )
        self.assert_check(
            stdout,
            "semantics.representatives",
            "FAIL",
            "torch (profile emitter_glow)",
            "localized emission",
        )

        # Lava "all" profile emitting on too few opaque texels.
        fx = self.fresh("lava-dim")
        fx.spec_arrays["lava_still"][..., 3] = 0
        fx.spec_arrays["lava_still"][0, :, 3] = 40  # only one of 32 rows emits
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.pixels",
            "FAIL",
            "lava_still",
            "emission_mode=all emits on only",
            "expected >= 0.95",
        )
        self.assert_check(
            stdout,
            "semantics.emission",
            "FAIL",
            "lava_still",
            "emission_mode=all emits on only",
        )

    def test_metal_aggregate_and_copper_patina_fail(self) -> None:
        # Oxidized copper turned fully metallic: no dielectric patina majority.
        fx = self.fresh("cu-no-patina")
        spec = fx.spec_arrays["oxidized_copper"]
        opaque = fx.base_arrays["oxidized_copper"][..., 3] > 0
        spec[..., 1][opaque] = P.PREDEFINED_METAL_IDS["copper"]
        spec[..., 0][opaque] = P.roughness_to_smoothness(0.32)
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.metal",
            "FAIL",
            "oxidized_copper",
            "patina dielectric fraction=0.000",
            "need majority dielectric patina > 0.5",
        )
        self.assert_check(
            stdout, "semantics.representatives", "FAIL", "oxidized_copper (profile metal_copper)", "patina fraction"
        )

        # Iron block loses its metal bytes.
        fx = self.fresh("iron-not-metal")
        spec = fx.spec_arrays["iron_block"]
        opaque = fx.base_arrays["iron_block"][..., 3] > 0
        spec[..., 1][opaque] = 128
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.metal",
            "FAIL",
            "iron_block",
            "metal profile metal_iron",
            "metal_fraction=0.000",
            "need majority",
        )
        self.assert_check(
            stdout, "semantics.representatives", "FAIL", "iron_block (profile metal_iron)", "metal fraction=0.000"
        )

        # copper_block loses its metal pixels.
        fx = self.fresh("copper-not-metal")
        spec = fx.spec_arrays["copper_block"]
        opaque = fx.base_arrays["copper_block"][..., 3] > 0
        spec[..., 1][opaque] = 128
        spec[..., 0][opaque] = P.roughness_to_smoothness(0.84)
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.metal",
            "FAIL",
            "copper_block: no opaque metal pixels",
        )
        self.assert_check(
            stdout, "semantics.representatives", "FAIL", "copper_block (profile metal_copper)", "no metal pixels"
        )

    def test_representative_profile_misassignment_fails(self) -> None:
        fx = self.fresh("rep-wrong")
        fx.set_profile("glass", "stone_rough")
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.representatives",
            "FAIL",
            "glass (profile stone_rough)",
            "expected smooth dielectric <= 0.2",
        )

        fx = self.fresh("rep-torch-wrong")
        fx.set_profile("torch", "stone_rough")
        fx.rebuild()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "semantics.representatives",
            "FAIL",
            "torch (profile stone_rough)",
            "expected emissive fixture profile",
        )

    # -- manifest hashes, sizes, frames, stats --------------------------

    def test_manifest_hash_and_size_mismatches_fail(self) -> None:
        fx = self.fresh("hash-base")
        fx.manifest["textures"]["stone"]["base_sha256"] = "0" * 64
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.textures",
            "FAIL",
            "stone: base_sha256 mismatch",
            "(manifest 0000000000000000...",
            "actual ",
        )

        fx = self.fresh("hash-spec")
        fx.manifest["textures"]["stone"]["specular"]["sha256"] = "f" * 64
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.textures", "FAIL", "stone: specular.sha256 mismatch", "manifest ffffffffffffffff..."
        )

        fx = self.fresh("size-normal")
        fx.manifest["textures"]["stone"]["normal"]["size_bytes"] += 7
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.textures",
            "FAIL",
            "stone: normal.size_bytes=",
            "actual zip entry size",
        )

        fx = self.fresh("wrong-frames")
        fx.manifest["textures"]["stone"]["frames"] = 2
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.textures", "FAIL", "stone: manifest frames=2, expected 1 for 16x16 base"
        )

        fx = self.fresh("missing-stats")
        del fx.manifest["textures"]["stone"]["specular"]["stats"]["height_mean"]
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.stats",
            "FAIL",
            "stone.specular.stats missing required field 'height_mean'",
        )

    def test_manifest_stats_mismatch_and_bounds_fail(self) -> None:
        fx = self.fresh("stat-rough")
        fx.manifest["textures"]["glass"]["specular"]["stats"]["roughness_mean"] = 0.99
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.stats",
            "FAIL",
            "glass.specular.stats.roughness_mean=0.99 does not match recomputed pixels",
        )

        fx = self.fresh("stat-emissive-bound")
        fx.manifest["textures"]["stone"]["specular"]["stats"]["emissive_max"] = 255
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.stats",
            "FAIL",
            "stone.specular.stats.emissive_max=255 out of bounds [0, 254]",
        )

        fx = self.fresh("stat-tilt")
        fx.manifest["textures"]["lava_still"]["normal"]["stats"]["normal_mean_abs_xy"] = 0.0
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout,
            "manifest.stats",
            "FAIL",
            "lava_still.normal.stats.normal_mean_abs_xy=0.0 does not match recomputed pixels",
        )

        fx = self.fresh("stat-order")
        stats = fx.manifest["textures"]["stone"]["specular"]["stats"]
        stats["roughness_min"] = 0.9
        stats["roughness_mean"] = 0.5
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.stats", "FAIL", "roughness order invalid", "need min<=mean<=max"
        )

    def test_manifest_counts_histogram_and_metadata_fail(self) -> None:
        fx = self.fresh("counts-block")
        fx.manifest["counts"]["block_textures"] += 1
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.counts", "FAIL", "counts.block_textures=", "!= manifest textures entries"
        )

        fx = self.fresh("counts-anim")
        fx.manifest["counts"]["animated_strips"] = 0
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.counts", "FAIL", "counts.animated_strips=0 != actual 6"
        )

        fx = self.fresh("counts-hist")
        fx.manifest["profiles"]["glass"] += 1
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.counts", "FAIL", "profiles['glass']=2 != actual 1"
        )

        fx = self.fresh("schema")
        fx.manifest["schema"] = 2
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "manifest.schema", "FAIL", "schema=2, expected 1")

        fx = self.fresh("source-sha")
        fx.manifest["source_jar"]["sha256"] = "0" * 64
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.source_jar", "FAIL", "sha256=0000", "actual jar sha256="
        )

        fx = self.fresh("source-name")
        fx.manifest["source_jar"]["filename"] = "other.jar"
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.source_jar", "FAIL", "filename='other.jar'", "jar file name"
        )

        fx = self.fresh("aicache-mapped")
        fx.manifest["ai_cache"]["mapped_textures"] = 5
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.ai_cache", "FAIL", "mapped_textures=5", f"manifest textures count {len(fx.base_arrays)}"
        )

        fx = self.fresh("policy")
        fx.manifest["policy"]["pbr_standard"] = "LabPBR 1.2"
        fx.set_manifest()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "manifest.policy", "FAIL", "policy.pbr_standard='LabPBR 1.2'", "expected 'LabPBR 1.3'"
        )

    def test_relocation_policy_and_count_contract_fails(self) -> None:
        cases = (
            (
                "old-vanilla-assets",
                "manifest.policy",
                lambda m: m["policy"].__setitem__(
                    "vanilla_assets", "byte-identical-except-atlas-filter"
                ),
                "policy.vanilla_assets='byte-identical-except-atlas-filter', expected 'byte-identical'",
            ),
            (
                "vanilla-art",
                "manifest.policy",
                lambda m: m["policy"].__setitem__("vanilla_art", "mostly-identical"),
                "policy.vanilla_art='mostly-identical', expected 'byte-identical'",
            ),
            (
                "sidecar-layout",
                "manifest.policy",
                lambda m: m["policy"].__setitem__("sidecar_layout", "legacy textures/block"),
                "policy.sidecar_layout='legacy textures/block'",
            ),
            (
                "old-atlas-filter-key",
                "manifest.policy",
                lambda m: m["policy"].__setitem__("atlas_filter", "replacement"),
                "policy has unexpected key 'atlas_filter'",
            ),
            (
                "extra-policy-key",
                "manifest.policy",
                lambda m: m["policy"].__setitem__("unexpected", "key"),
                "policy has unexpected key 'unexpected'",
            ),
            (
                "relocated-count",
                "manifest.counts",
                lambda m: m["counts"].__setitem__(
                    "relocated_sidecars", m["counts"]["relocated_sidecars"] - 1
                ),
                "counts.relocated_sidecars=79 != actual 80",
            ),
            (
                "relocated-count-missing",
                "manifest.counts",
                lambda m: m["counts"].pop("relocated_sidecars"),
                "counts.relocated_sidecars missing",
            ),
            (
                "vanilla-assets-count",
                "manifest.counts",
                lambda m: m["counts"].__setitem__(
                    "vanilla_assets", m["counts"]["vanilla_assets"] - 1
                ),
                "counts.vanilla_assets=",
            ),
            (
                "old-overlay-count-key",
                "manifest.counts",
                lambda m: m["counts"].__setitem__("atlas_filter_overlays", 1),
                "counts has unexpected key 'atlas_filter_overlays'",
            ),
            (
                "old-byte-identical-count-key",
                "manifest.counts",
                lambda m: m["counts"].__setitem__(
                    "vanilla_assets_byte_identical", m["counts"]["vanilla_assets"]
                ),
                "counts has unexpected key 'vanilla_assets_byte_identical'",
            ),
        )
        for index, (label, check_name, mutate, fragment) in enumerate(cases):
            with self.subTest(label=label):
                fx = self.fresh(f"relocation-contract-{index}")
                mutate(fx.manifest)
                fx.set_manifest()
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1, stdout)
                self.assert_check(stdout, check_name, "FAIL", fragment)
                self.assertIn("VERDICT: FAIL", stdout)

    def test_mcmeta_and_icon_failures(self) -> None:
        fx = self.fresh("mcmeta-format")
        meta = json.loads(fx.pack_entries["pack.mcmeta"])
        meta["pack"]["pack_format"] = 103
        fx.pack_entries["pack.mcmeta"] = json.dumps(meta).encode("utf-8")
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.mcmeta", "FAIL", "pack.pack_format=103, expected 104")

        fx = self.fresh("mcmeta-range")
        meta = json.loads(fx.pack_entries["pack.mcmeta"])
        meta["pack"]["max_format"] = [105, 0]
        fx.pack_entries["pack.mcmeta"] = json.dumps(meta).encode("utf-8")
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.mcmeta", "FAIL", "pack.max_format=[105, 0], expected [104, 0]")

        fx = self.fresh("mcmeta-json")
        fx.pack_entries["pack.mcmeta"] = b"{not valid json"
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.mcmeta", "FAIL", "invalid JSON")

        fx = self.fresh("mcmeta-missing")
        del fx.pack_entries["pack.mcmeta"]
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.mcmeta", "FAIL", "pack.mcmeta missing or unreadable")

        fx = self.fresh("icon-bad")
        fx.pack_entries["pack.png"] = b"this is not a png"
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.icon", "FAIL", "PNG signature")

        fx = self.fresh("icon-size")
        fx.pack_entries["pack.png"] = Fixture._icon_bytes(32)
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.icon", "FAIL", "32x32", "expected 64x64 or 256x256")

    def test_manifest_missing_or_malformed_fails_cleanly(self) -> None:
        fx = self.fresh("manifest-missing")
        del fx.pack_entries[P.MANIFEST_ENTRY]
        fx.write_pack()
        code, stdout, stderr = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1, stderr)
        self.assert_check(stdout, "manifest.parse", "FAIL", "missing or unreadable")
        self.assert_check(stdout, "manifest.schema", "FAIL", "cannot check")
        self.assert_check(stdout, "vanilla.assets", "PASS")
        self.assertIn("VERDICT: FAIL", stdout)

        fx = self.fresh("manifest-json")
        fx.pack_entries[P.MANIFEST_ENTRY] = b"{broken"
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "manifest.parse", "FAIL", "invalid JSON")

        fx = self.fresh("manifest-dup")
        raw = fx.pack_entries[P.MANIFEST_ENTRY]
        marker = b'"schema": 1,'
        self.assertIn(marker, raw)
        fx.pack_entries[P.MANIFEST_ENTRY] = raw.replace(marker, b'"schema": 1, "schema": 1,', 1)
        fx.write_pack()
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "manifest.parse", "FAIL", "duplicate JSON key 'schema'")

    # -- zip hygiene / determinism / expected sha -----------------------

    def test_bad_timestamps_and_ordering_fail(self) -> None:
        fx = self.fresh("bad-ts")
        fx.write_pack(timestamp=(2024, 1, 2, 3, 4, 6))
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "zip.determinism", "FAIL", "(2024, 1, 2, 3, 4, 6)", "(1980, 1, 1, 0, 0, 0)"
        )

        fx = self.fresh("bad-order")
        names = sorted(fx.pack_entries)
        names[0], names[1] = names[1], names[0]
        fx.write_pack(order=names)
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(
            stdout, "zip.determinism", "FAIL", "entry order differs at index 0"
        )
        self.assert_check(stdout, "zip.integrity", "PASS")

    def test_duplicate_unsafe_and_extra_entries_fail(self) -> None:
        # Duplicate entry name.
        fx = self.fresh("dup")
        stone = f"{BLOCK_PREFIX}stone.png"
        fx.write_pack(extra_entries=((stone, fx.pack_entries[stone], ZIP_TS),))
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "zip.names", "FAIL", "duplicate entry", stone)

        for label, bad_name, expected in (
            ("traversal", "../evil.txt", "path traversal segment '..'"),
            ("absolute", "/evil.txt", "absolute path"),
            ("drive", "C:/evil.txt", "drive-qualified path"),
            ("backslash", "assets\\evil.txt", "backslash in path"),
            ("directory", "assets/extra-dir/", "empty path segment or directory entry"),
        ):
            with self.subTest(label=label):
                fx = self.fresh(f"unsafe-{label}")
                fx.write_pack(extra_entries=((bad_name, b"x", ZIP_TS),))
                code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
                self.assertEqual(code, 1)
                self.assert_check(
                    stdout, "zip.names", "FAIL", bad_name.replace("\\", "\\\\"), expected
                )

        fx = self.fresh("unexpected-top")
        fx.write_pack(extra_entries=(("README.txt", b"hi", ZIP_TS),))
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.entries", "FAIL", "unexpected entry 'README.txt'")

    def test_corrupt_zip_and_non_zip_report_failures(self) -> None:
        fx = self.fresh("crc-corrupt")
        raw = bytearray(fx.zip_path.read_bytes())
        with zipfile.ZipFile(fx.zip_path) as zf:
            info = next(
                i for i in zf.infolist() if i.filename.endswith(".png") and i.compress_type == 0
            )
            offset = info.header_offset
            name_len = int.from_bytes(raw[offset + 26 : offset + 28], "little")
            extra_len = int.from_bytes(raw[offset + 28 : offset + 30], "little")
            data_offset = offset + 30 + name_len + extra_len
        raw[data_offset] ^= 0xFF
        fx.zip_path.write_bytes(bytes(raw))
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "zip.integrity", "FAIL", "testzip failed")
        self.assertIn("VERDICT: FAIL", stdout)

        fx = self.fresh("not-a-zip")
        fx.zip_path.write_bytes(b"this is definitely not a zip file")
        code, stdout, _ = self.run_cli(fx.zip_path, fx.jar_path)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "zip.integrity", "FAIL", "cannot open zip")
        self.assertIn("VERDICT: FAIL", stdout)

    def test_expected_sha256_mismatch_and_bad_arguments(self) -> None:
        sha = _sha(self.fx.zip_path.read_bytes())
        code, stdout, _ = self.run_cli(expected_sha="0" * 64)
        self.assertEqual(code, 1)
        self.assert_check(stdout, "pack.sha256", "FAIL", f"expected {'0' * 64} != actual {sha}")
        self.assert_check(stdout, "vanilla.assets", "PASS")

        code, stdout, stderr = self.run_cli(expected_sha="xyz")
        self.assertEqual(code, 2)
        self.assertIn("64 hex", stderr)
        self.assertEqual(stdout, "")

        code, stdout, stderr = self.run_cli(self.tmp / "does-not-exist.zip", use_jar=False)
        self.assertEqual(code, 2)
        self.assertIn("pack zip not found", stderr)

        code, stdout, stderr = self.run_cli(self.fx.zip_path, self.tmp / "no-such.jar")
        self.assertEqual(code, 2)
        self.assertIn("client jar not found", stderr)

        with self.assertRaises(SystemExit) as ctx:
            with contextlib.redirect_stderr(io.StringIO()):
                verifier.main([])
        self.assertEqual(ctx.exception.code, 2)

    def test_missing_jar_requires_full_check_and_autodiscovery(self) -> None:
        code, stdout, stderr = self.run_cli(use_jar=False, gradle_home=self.empty_gradle)
        self.assertEqual(code, 1, stderr)
        self.assertIn("VERDICT: FAIL", stdout)
        self.assert_check(
            stdout,
            "vanilla.assets",
            "FAIL",
            "no --jar supplied",
            "pass --jar <minecraft-client-deobf-26.4.jar>",
        )
        self.assert_check(stdout, "manifest.source_jar", "FAIL", "client jar unavailable")
        self.assert_check(stdout, "manifest.counts", "FAIL", "client jar unavailable")
        self.assert_check(stdout, "zip.integrity", "PASS")

        # Auto-discovery from GRADLE_USER_HOME finds the 26.4 jar.
        fx = self.fresh("discovery")
        fake_gradle = self.tmp / "fake-gradle-home"
        jar_path = (
            fake_gradle
            / "caches"
            / "fabric-loom"
            / "minecraftMaven"
            / "net"
            / "minecraft"
            / "minecraft-client-deobf"
            / P.MINECRAFT_VERSION
            / f"minecraft-client-deobf-{P.MINECRAFT_VERSION}.jar"
        )
        fx.place_jar_at(jar_path)
        code, stdout, stderr = self.run_cli(fx.zip_path, use_jar=False, gradle_home=fake_gradle)
        self.assertEqual(code, 0, stdout + stderr)
        self.assertIn("VERDICT: PASS", stdout)
        self.assert_check(stdout, "manifest.source_jar", "PASS", jar_path.name)

        # An explicit but missing --jar is a bad input (exit 2), not a FAIL report.
        code, stdout, stderr = self.run_cli(fx.zip_path, self.tmp / "missing.jar")
        self.assertEqual(code, 2)
        self.assertIn("client jar not found", stderr)

    def test_palette_base_with_transparency_is_read_as_cutout(self) -> None:
        # Kitchen-sink check that decoding a P-mode base with tRNS transparency works:
        # verify the fixture oak_leaves base really is palette+transparency and its
        # transparent pixels are neutral in the generated sidecars.
        base_bytes = self.fx.jar_entries[f"{BLOCK_PREFIX}oak_leaves.png"]
        with Image.open(io.BytesIO(base_bytes)) as image:
            self.assertEqual(image.mode, "P")
            self.assertEqual(image.info.get("transparency"), 255)
            rgba = np.asarray(image.convert("RGBA"))
        self.assertTrue((rgba[..., 3] == 0).any())
        code, stdout, _ = self.run_cli()
        self.assertEqual(code, 0, stdout)
        cut_line = self.check_line(stdout, "semantics.cutout")
        self.assertTrue(cut_line.startswith("PASS"))
        self.assertIn("transparent cutout texels across", cut_line)


if __name__ == "__main__":
    unittest.main()
