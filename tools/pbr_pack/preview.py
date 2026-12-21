#!/usr/bin/env python3
"""Render the Redstone PBR production look-dev board.

The board is a deterministic, offline proof image sourced from the real
Minecraft 26.4 client jar, the committed semantic profile proposals, and the
real LabPBR maps produced by :func:`tools.pbr_pack.analyzer.analyze_texture`.
It is deliberately an illustrative 2D look-dev rendering, not a capture from
the Redstone renderer or Minecraft.

Run either form::

    python tools/pbr_pack/preview.py
    python -m tools.pbr_pack.preview

Use ``--help`` for the optional ``--jar``, ``--cache``, ``--zip`` and
``--out`` overrides.  When ``--zip`` is supplied (the production pack by
default), the selected base PNGs and both sidecars are checked against the
fresh analyzer output before the board is written.
"""

from __future__ import annotations

import argparse
import functools
import hashlib
import io
import json
import math
import os
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

import numpy as np
from PIL import Image, ImageDraw, ImageFont

# Keep both ``python tools/pbr_pack/preview.py`` and ``-m tools.pbr_pack.preview``
# working without relying on the caller's PYTHONPATH.
REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack.analyzer import MapResult, analyze_texture
from tools.pbr_pack.pack import DEFAULT_PACK_PATH, PackError, discover_client_jar
from tools.pbr_pack.profiles import (
    AI_CACHE_PATH,
    AI_CACHE_SCHEMA,
    BLOCK_TEXTURE_PREFIX,
    BLOCK_TEXTURE_SUFFIX,
    BRANDING_DIR,
    MANIFEST_ENTRY,
    MANIFEST_SCHEMA,
    MAX_DIELECTRIC_F0,
    NORMAL_SUFFIX,
    PACK_VERSION,
    PROFILES,
    RELOCATED_SIDECAR_PREFIX,
    SMOOTHNESS_MIN_ROUGHNESS,
    SPECULAR_SUFFIX,
    Profile,
)

__all__ = [
    "DEFAULT_PREVIEW_PATH",
    "PreviewError",
    "PreviewSummary",
    "SELECTED_TEXTURES",
    "main",
    "render_preview",
]

DEFAULT_PREVIEW_PATH = BRANDING_DIR / "preview.png"

# Twelve representative surfaces: masonry, worked wood, bark, clean iron and
# gold, copper with its dielectric patina, a full emitter, a localized cutout
# fixture, an animated water strip, cutout foliage, grass with SSS metadata, and
# woven fabric.  Each entry is (block texture name, reason it is in the study).
SELECTED_TEXTURES: tuple[tuple[str, str], ...] = (
    ("stone_bricks", "rough masonry / strong normal relief"),
    ("oak_planks", "worked wood grain"),
    ("oak_log", "fibrous bark"),
    ("iron_block", "conductor: iron"),
    ("gold_block", "conductor: gold"),
    ("oxidized_copper", "copper profile with non-metal patina"),
    ("glowstone", "full-surface emission"),
    ("lantern", "localized emission with cutout and animation strip"),
    ("water_still", "smooth dielectric with animated strip"),
    ("oak_leaves", "cutout foliage"),
    ("grass_block_top", "living ground cover with SSS metadata"),
    ("white_wool", "rough woven fabric"),
)

BOARD_WIDTH = 1640
MARGIN = 48
COLUMN_GAP = 24
CARD_GAP = 24
CARD_PAD = 26
SWATCH_GAP = 12
SWATCH_SIZE = 168
CARD_WIDTH = (BOARD_WIDTH - 2 * MARGIN - COLUMN_GAP) // 2
CARD_HEIGHT = 310
GRID_COLUMNS = 2

CHECK_PIXEL = 12

# Palette (RGB), kept together for a consistent dark, restrained look.
BG_TOP = (7, 10, 17)
BG_BOTTOM = (11, 16, 26)
CARD_FILL = (16, 23, 34)
CARD_OUTLINE = (35, 48, 66)
TEXT_MAIN = (238, 243, 250)
TEXT_BODY = (184, 197, 214)
TEXT_MUTED = (137, 154, 175)
TEXT_DIM = (104, 122, 144)
ACCENT_WARM = (255, 143, 108)
ACCENT_AMBER = (255, 186, 108)
ACCENT_TEAL = (101, 220, 208)
KEY_ROUGH = (255, 122, 104)
KEY_METAL = (105, 229, 139)
KEY_EMIT = (109, 168, 255)
CHECK_LIGHT = (48, 59, 76)
CHECK_DARK = (31, 40, 54)

_BLOCK_ENTRY = "{prefix}{name}{suffix}"
_NORMAL_ENTRY = "{prefix}{name}_n.png"
_SPECULAR_ENTRY = "{prefix}{name}_s.png"


class PreviewError(RuntimeError):
    """Expected user-facing error with a clean message and exit code 2."""


@dataclass(frozen=True)
class _RenderItem:
    """One selected block, its validated maps and first-frame render data."""

    name: str
    profile_id: str
    width: int
    height: int
    frames: int
    albedo_frame: np.ndarray
    normal_frame: np.ndarray
    specular_frame: np.ndarray
    roughness_mean: float
    metal_fraction: float
    emission_fraction: float


@dataclass(frozen=True)
class PreviewSummary:
    """Outcome of a successful board render."""

    output: Path
    width: int
    height: int
    size_bytes: int
    sha256: str
    pack_sha256: str
    matched_entries: int
    textures: tuple[str, ...]


# ---------------------------------------------------------------------------
# Inputs and cross-checking against the production pack
# ---------------------------------------------------------------------------


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    try:
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
    except OSError as exc:
        raise PreviewError(f"cannot read {path}: {exc}") from exc
    return digest.hexdigest()


def _load_profile_map(cache_path: Path) -> dict[str, Profile]:
    try:
        document = json.loads(cache_path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise PreviewError(f"cannot read AI cache {cache_path}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise PreviewError(f"AI cache {cache_path} is not valid JSON: {exc}") from exc
    if not isinstance(document, dict) or document.get("schema") != AI_CACHE_SCHEMA:
        raise PreviewError(f"AI cache {cache_path} must have schema {AI_CACHE_SCHEMA}")
    textures = document.get("textures")
    if not isinstance(textures, dict):
        raise PreviewError(f"AI cache {cache_path} has no textures mapping")
    resolved: dict[str, Profile] = {}
    for name, _reason in SELECTED_TEXTURES:
        entry = textures.get(name)
        if not isinstance(entry, dict):
            raise PreviewError(f"AI cache has no proposal for selected texture {name!r}")
        profile_id = entry.get("profile")
        if not isinstance(profile_id, str) or profile_id not in PROFILES:
            raise PreviewError(
                f"AI cache profile for selected texture {name!r} is invalid: {profile_id!r}"
            )
        resolved[name] = PROFILES[profile_id]
    return resolved


def _read_pack_identity(zip_path: Path, jar_sha256: str) -> tuple[dict[str, object], bytes, str]:
    if not zip_path.is_file():
        raise PreviewError(f"production pack zip not found: {zip_path}")
    try:
        with zipfile.ZipFile(zip_path) as archive:
            try:
                manifest_bytes = archive.read(MANIFEST_ENTRY)
                icon_bytes = archive.read("pack.png")
            except KeyError as exc:
                raise PreviewError(f"pack zip {zip_path} is missing {exc.args[0]!r}") from exc
            manifest = json.loads(manifest_bytes.decode("utf-8"))
    except (OSError, zipfile.BadZipFile) as exc:
        raise PreviewError(f"cannot read pack zip {zip_path}: {exc}") from exc
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PreviewError(f"pack manifest in {zip_path} is not valid JSON: {exc}") from exc
    if not isinstance(manifest, dict) or manifest.get("schema") != MANIFEST_SCHEMA:
        raise PreviewError(f"pack manifest in {zip_path} must have schema {MANIFEST_SCHEMA}")
    source_jar = manifest.get("source_jar")
    if not isinstance(source_jar, dict) or source_jar.get("sha256") != jar_sha256:
        raise PreviewError(
            "selected --jar does not match the source_jar sha256 recorded by --zip; "
            "pass the matching 26.4 client jar and pack"
        )
    return manifest, icon_bytes, _sha256_file(zip_path)


def _load_selected_items(
    jar_path: Path,
    cache_path: Path,
    zip_path: Path,
) -> tuple[list[_RenderItem], dict[str, object], bytes, str, int]:
    if not jar_path.is_file():
        raise PreviewError(f"client jar not found: {jar_path}")
    if not cache_path.is_file():
        raise PreviewError(f"AI cache not found: {cache_path}")

    jar_sha256 = _sha256_file(jar_path)
    resolved_profiles = _load_profile_map(cache_path)
    manifest, icon_bytes, pack_sha256 = _read_pack_identity(zip_path, jar_sha256)

    items: list[_RenderItem] = []
    matched_entries = 0
    try:
        with zipfile.ZipFile(jar_path) as jar, zipfile.ZipFile(zip_path) as pack:
            for name, _reason in SELECTED_TEXTURES:
                profile = resolved_profiles[name]
                base_entry = _BLOCK_ENTRY.format(
                    prefix=BLOCK_TEXTURE_PREFIX, name=name, suffix=BLOCK_TEXTURE_SUFFIX
                )
                normal_entry = _NORMAL_ENTRY.format(prefix=RELOCATED_SIDECAR_PREFIX, name=name)
                specular_entry = _SPECULAR_ENTRY.format(prefix=RELOCATED_SIDECAR_PREFIX, name=name)
                try:
                    raw_base = jar.read(base_entry)
                except KeyError as exc:
                    raise PreviewError(f"client jar is missing {base_entry!r}") from exc
                try:
                    packed_base = pack.read(base_entry)
                    packed_normal = pack.read(normal_entry)
                    packed_specular = pack.read(specular_entry)
                except KeyError as exc:
                    raise PreviewError(
                        f"pack zip {zip_path} is missing {exc.args[0]!r}"
                    ) from exc
                if packed_base != raw_base:
                    raise PreviewError(
                        f"{name}: pack base PNG is not byte-identical to the vanilla jar"
                    )

                try:
                    with Image.open(io.BytesIO(raw_base)) as base_image:
                        base_rgba_image = base_image.convert("RGBA")
                except OSError as exc:
                    raise PreviewError(f"{name}: cannot decode vanilla PNG: {exc}") from exc
                width, height = base_rgba_image.size
                result: MapResult = analyze_texture(base_rgba_image, profile)

                for label, packed_png, expected in (
                    ("_n", packed_normal, result.normal),
                    ("_s", packed_specular, result.specular),
                ):
                    try:
                        with Image.open(io.BytesIO(packed_png)) as sidecar_image:
                            if sidecar_image.mode != "RGBA" or sidecar_image.size != (width, height):
                                raise PreviewError(
                                    f"{name}{label}: pack sidecar dimensions/mode do not match "
                                    f"the analyzer strip ({width}x{height} RGBA)"
                                )
                            decoded = sidecar_image.tobytes()
                    except OSError as exc:
                        raise PreviewError(f"{name}{label}: cannot decode pack sidecar: {exc}") from exc
                    if decoded != expected:
                        raise PreviewError(
                            f"{name}{label}: pack sidecar pixels differ from the fresh analyzer output"
                        )

                matched_entries += 3
                base_all = np.asarray(base_rgba_image, dtype=np.uint8)
                normal_all = np.frombuffer(result.normal, dtype=np.uint8).reshape(height, width, 4)
                specular_all = np.frombuffer(result.specular, dtype=np.uint8).reshape(height, width, 4)
                frame_h = height // result.frames
                albedo_frame = np.array(base_all[:frame_h, :width], dtype=np.uint8, copy=True)
                normal_frame = np.array(normal_all[:frame_h, :width], dtype=np.uint8, copy=True)
                specular_frame = np.array(specular_all[:frame_h, :width], dtype=np.uint8, copy=True)

                opaque = albedo_frame[..., 3] > 0
                if bool(opaque.any()):
                    roughness = _decode_roughness(specular_frame[..., 0])
                    roughness_mean = float(roughness[opaque].mean())
                    metal_fraction = float((specular_frame[..., 1] >= 230)[opaque].mean())
                    emission_fraction = float((specular_frame[..., 3] > 0)[opaque].mean())
                else:
                    roughness_mean = metal_fraction = emission_fraction = 0.0

                items.append(
                    _RenderItem(
                        name=name,
                        profile_id=profile.id,
                        width=width,
                        height=height,
                        frames=result.frames,
                        albedo_frame=albedo_frame,
                        normal_frame=normal_frame,
                        specular_frame=specular_frame,
                        roughness_mean=roughness_mean,
                        metal_fraction=metal_fraction,
                        emission_fraction=emission_fraction,
                    )
                )
    except (OSError, zipfile.BadZipFile) as exc:
        raise PreviewError(f"cannot read input archives: {exc}") from exc
    return items, manifest, icon_bytes, pack_sha256, matched_entries


# ---------------------------------------------------------------------------
# Map decoding and illustrative offline look-dev shading
# ---------------------------------------------------------------------------


def _decode_normal(normal_frame: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Decode DirectX Y-down LabPBR RG into a unit normal with positive Z."""
    nx = (normal_frame[..., 0].astype(np.float64) - 128.0) / 127.0
    ny = (normal_frame[..., 1].astype(np.float64) - 128.0) / 127.0
    length_xy = np.sqrt(nx * nx + ny * ny)
    # Quantisation can leave a vector a hair outside the unit disk.  Rescale
    # only that case so Z is always a real, positive value.
    pull_in = np.where(length_xy > 1.0, 1.0 / np.maximum(length_xy, 1e-12), 1.0)
    nx = nx * pull_in
    ny = ny * pull_in
    nz = np.sqrt(np.clip(1.0 - nx * nx - ny * ny, 0.0, 1.0))
    length = np.sqrt(nx * nx + ny * ny + nz * nz)
    length = np.maximum(length, 1e-12)
    return nx / length, ny / length, nz / length


def _decode_roughness(smoothness_byte: np.ndarray) -> np.ndarray:
    """Vectorised mirror of ``profiles.smoothness_to_roughness`` for a frame."""
    smoothness = np.clip(smoothness_byte.astype(np.float64), 0.0, 255.0) / 255.0
    return np.clip((1.0 - smoothness) ** 2, SMOOTHNESS_MIN_ROUGHNESS, 1.0)


def _decode_dielectric_f0(green_byte: np.ndarray) -> np.ndarray:
    """Vectorised mirror of the LabPBR ``_s.G`` dielectric decode."""
    green = np.clip(green_byte.astype(np.float64), 0.0, 255.0)
    return np.where(green >= 230.0, 0.0, (green / 255.0) * MAX_DIELECTRIC_F0)


def _normal_preview(frame: np.ndarray, opaque: np.ndarray) -> np.ndarray:
    """Return an RGBA normal-map visualisation: decoded XYZ as RGB, cutout alpha."""
    nx, ny, nz = _decode_normal(frame)
    rgb = np.stack((nx * 0.5 + 0.5, ny * 0.5 + 0.5, nz * 0.5 + 0.5), axis=-1)
    rgba = np.empty((*frame.shape[:2], 4), dtype=np.uint8)
    rgba[..., :3] = np.clip(np.rint(rgb * 255.0), 0, 255).astype(np.uint8)
    rgba[..., 3] = np.where(opaque, 255, 0).astype(np.uint8)
    return rgba


def _pbr_false_colour(frame: np.ndarray, opaque: np.ndarray) -> np.ndarray:
    """Additive false colour: R roughness, G metal identity, B emission.

    Roughness and emission use display gamma lifts so smooth dielectrics and
    faint emissive cores remain legible on a dark board.  The legend and footer
    state that the lifts are presentational, not part of LabPBR decoding.
    """
    roughness = _decode_roughness(frame[..., 0])
    metal = frame[..., 1] >= 230
    emission_raw = np.where(frame[..., 3] >= 255, 0.0, frame[..., 3].astype(np.float64) / 255.0)
    red = np.power(np.clip(roughness, 0.0, 1.0), 0.55)
    green = metal.astype(np.float64)
    blue = np.power(np.clip(emission_raw, 0.0, 1.0), 0.80)
    rgb = np.stack((red, green, blue), axis=-1)
    rgba = np.empty((*frame.shape[:2], 4), dtype=np.uint8)
    rgba[..., :3] = np.clip(np.rint(rgb * 255.0), 0, 255).astype(np.uint8)
    rgba[..., 3] = np.where(opaque, 255, 0).astype(np.uint8)
    return rgba


def _srgb_to_linear(value: np.ndarray) -> np.ndarray:
    return np.where(value <= 0.04045, value / 12.92, ((value + 0.055) / 1.055) ** 2.4)


def _linear_to_srgb(value: np.ndarray) -> np.ndarray:
    value = np.clip(value, 0.0, 1.0)
    return np.where(
        value <= 0.0031308,
        value * 12.92,
        1.055 * np.power(np.maximum(value, 1e-12), 1.0 / 2.4) - 0.055,
    )


def _normalise_vector(vector: Sequence[float]) -> np.ndarray:
    array = np.asarray(vector, dtype=np.float64)
    return array / math.sqrt(float(np.dot(array, array)))


def _aces_filmic(linear: np.ndarray, exposure: float = 1.0) -> np.ndarray:
    """Narkowicz ACES approximation, used purely for the illustrative look-dev."""
    x = np.maximum(linear * exposure, 0.0)
    return np.clip((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0)


def _shade_relit_frame(
    albedo_frame: np.ndarray,
    normal_frame: np.ndarray,
    specular_frame: np.ndarray,
) -> np.ndarray:
    """Shade frame 0 offline with warm key + cool fill + GGX-style specular.

    The only inputs are the vanilla RGBA pixels and decoded pack maps:
    tangent normal, roughness (``_s.R``), dielectric F0 / metal ID (``_s.G``),
    and emission (``_s.A``).  There is no renderer capture, game data, shadow
    ray, IBL, temporal accumulation or unshaded channel (AO/height/porosity/SSS).
    """
    opaque = albedo_frame[..., 3] > 0
    albedo_srgb = albedo_frame[..., :3].astype(np.float64) / 255.0
    albedo_linear = _srgb_to_linear(albedo_srgb)
    nx, ny, nz = _decode_normal(normal_frame)
    normal = np.stack((nx, ny, nz), axis=-1)

    smoothness_byte = specular_frame[..., 0]
    roughness = _decode_roughness(smoothness_byte)
    green_byte = specular_frame[..., 1]
    is_metal = green_byte >= 230
    dielectric_f0 = _decode_dielectric_f0(green_byte)
    f0 = np.where(is_metal[..., None], albedo_linear, dielectric_f0[..., None])
    diffuse_albedo = np.where(is_metal[..., None], 0.0, albedo_linear)

    # Signed directions use image convention: +x right, +y down, +z out.
    viewer = np.array([0.0, 0.0, 1.0], dtype=np.float64)
    lights = (
        # (unit vector towards light, linear light colour, artistic intensity)
        (_normalise_vector((-0.55, -0.62, 0.56)), np.array([1.00, 0.82, 0.64]), 5.6),
        (_normalise_vector((0.62, 0.36, 0.70)), np.array([0.32, 0.52, 1.00]), 1.8),
    )
    alpha = np.maximum(roughness, 0.04) ** 2
    alpha2 = alpha * alpha
    no_v = np.clip(nz, 1e-4, 1.0)
    k = ((roughness + 1.0) ** 2) / 8.0
    g_v = no_v / (no_v * (1.0 - k) + k)

    radiance = np.zeros_like(albedo_linear)
    for light_dir, light_colour, intensity in lights:
        no_l = np.clip(normal @ light_dir, 0.0, 1.0)
        half_vector = viewer + light_dir
        half_vector = half_vector / math.sqrt(float(np.dot(half_vector, half_vector)))
        no_h = np.clip(normal @ half_vector, 0.0, 1.0)
        vo_h = float(np.clip(np.dot(viewer, half_vector), 0.0, 1.0))
        denom = no_h * no_h * (alpha2 - 1.0) + 1.0
        distribution = alpha2 / (math.pi * np.maximum(denom * denom, 1e-12))
        g_l = no_l / (no_l * (1.0 - k) + k)
        fresnel = f0 + (1.0 - f0) * ((1.0 - vo_h) ** 5)
        specular = (
            distribution[..., None]
            * (g_v * g_l)[..., None]
            * fresnel
            / (4.0 * no_v * np.maximum(no_l, 1e-4))[..., None]
        )
        diffuse_term = (1.0 - fresnel) * diffuse_albedo / math.pi
        radiance += (
            (diffuse_term + specular)
            * (no_l * intensity)[..., None]
            * light_colour[None, None, :]
        )

    # A gentle procedural studio reflection keeps metal forms readable away
    # from the narrow GGX highlights.  It is an offline look-dev cue built
    # from the decoded normal, roughness and F0/metal response: no IBL asset,
    # sky texture, probe or renderer environment is loaded.
    reflect_x = 2.0 * nz * nx
    reflect_y = 2.0 * nz * ny
    sky_mix = np.clip(0.50 - 0.55 * reflect_y + 0.18 * reflect_x, 0.0, 1.0)
    studio = (
        sky_mix[..., None] * np.array([0.72, 0.80, 0.96])
        + (1.0 - sky_mix)[..., None] * np.array([0.18, 0.15, 0.14])
    )
    warm_lobe = np.clip(0.55 - 0.45 * reflect_y - 0.30 * reflect_x, 0.0, 1.0) ** 2
    studio += warm_lobe[..., None] * np.array([0.55, 0.30, 0.16])
    studio_weight = 0.70 * (1.0 - 0.45 * roughness)
    radiance += f0 * studio * studio_weight[..., None]

    emission_raw = np.where(
        specular_frame[..., 3] >= 255,
        0.0,
        specular_frame[..., 3].astype(np.float64) / 255.0,
    )
    # Match the renderer's documented primary-emission shape (albedo * A * 4)
    # for this illustrative view.  Emission is additive in linear light.
    radiance += albedo_linear * (emission_raw * 4.0)[..., None]
    radiance = np.nan_to_num(radiance, nan=0.0, posinf=64.0, neginf=0.0)
    mapped = _aces_filmic(radiance, exposure=1.04)
    srgb = _linear_to_srgb(mapped)

    rgba = np.empty((*albedo_frame.shape[:2], 4), dtype=np.uint8)
    rgba[..., :3] = np.clip(np.rint(srgb * 255.0), 0, 255).astype(np.uint8)
    rgba[..., 3] = np.where(opaque, 255, 0).astype(np.uint8)
    return rgba


# ---------------------------------------------------------------------------
# Fonts, textures and drawing helpers
# ---------------------------------------------------------------------------


def _font_dirs() -> tuple[Path, ...]:
    candidates = []
    windir = os.environ.get("WINDIR")
    if windir:
        candidates.append(Path(windir) / "Fonts")
    candidates.append(Path("C:/Windows/Fonts"))
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        candidates.append(Path(local_app_data) / "Microsoft" / "Windows" / "Fonts")
    candidates.extend(
        (
            Path("/usr/share/fonts/truetype/dejavu"),
            Path("/usr/share/fonts/truetype/liberation2"),
            Path("/System/Library/Fonts/Supplemental"),
        )
    )
    return tuple(candidates)


_FONT_CHOICES: dict[str, tuple[str, ...]] = {
    "regular": ("segoeui.ttf", "DejaVuSans.ttf", "arial.ttf"),
    "semibold": ("seguisb.ttf", "segoeuib.ttf", "DejaVuSans-Bold.ttf", "arialbd.ttf"),
    "bold": ("segoeuib.ttf", "seguisb.ttf", "DejaVuSans-Bold.ttf", "arialbd.ttf"),
    "mono": ("consola.ttf", "DejaVuSansMono.ttf", "cour.ttf"),
    "monobold": ("consolab.ttf", "DejaVuSansMono-Bold.ttf", "courbd.ttf"),
}


@functools.lru_cache(maxsize=64)
def _font(role: str, size: int) -> ImageFont.FreeTypeFont:
    for filename in _FONT_CHOICES[role]:
        for directory in _font_dirs():
            candidate = directory / filename
            if candidate.is_file():
                try:
                    return ImageFont.truetype(str(candidate), size)
                except OSError:
                    continue
        try:
            return ImageFont.truetype(filename, size)
        except OSError:
            continue
    return ImageFont.load_default(size=size)


def _text_width(font: ImageFont.FreeTypeFont, text: str) -> float:
    return float(font.getlength(text))


def _draw_text(
    draw: ImageDraw.ImageDraw,
    x: float,
    ink_top: float,
    text: str,
    font: ImageFont.FreeTypeFont,
    fill: tuple[int, int, int],
    align: str = "left",
) -> tuple[float, float]:
    """Draw text using its visible ink top, and return (advance width, ink height)."""
    bbox = font.getbbox(text)
    advance = float(font.getlength(text))
    left = x if align == "left" else x - advance
    draw.text((left - bbox[0], ink_top - bbox[1]), text, font=font, fill=fill)
    return advance, float(bbox[3] - bbox[1])


def _draw_tracked(
    draw: ImageDraw.ImageDraw,
    x: float,
    ink_top: float,
    text: str,
    font: ImageFont.FreeTypeFont,
    fill: tuple[int, int, int],
    tracking: float,
    align: str = "left",
) -> float:
    """Draw uppercase overline text with tracking; return total width."""
    bbox = font.getbbox(text)
    widths = [float(font.getlength(character)) for character in text]
    total = sum(widths) + tracking * max(0, len(text) - 1)
    cursor = x if align == "left" else x - total
    y_draw = ink_top - bbox[1]
    for character, width in zip(text, widths):
        draw.text((cursor, y_draw), character, font=font, fill=fill)
        cursor += width + tracking
    return total


def _rounded_mask(width: int, height: int, radius: int, supersample: int = 4) -> Image.Image:
    big = Image.new("L", (width * supersample, height * supersample), 0)
    big_draw = ImageDraw.Draw(big)
    big_draw.rounded_rectangle(
        (0, 0, width * supersample - 1, height * supersample - 1),
        radius=radius * supersample,
        fill=255,
    )
    return big.resize((width, height), Image.Resampling.LANCZOS)


def _make_background(width: int, height: int) -> Image.Image:
    yy, xx = np.mgrid[0:height, 0:width].astype(np.float64)
    vertical = yy / max(1, height - 1)
    top = np.asarray(BG_TOP, dtype=np.float64)
    bottom = np.asarray(BG_BOTTOM, dtype=np.float64)
    background = top[None, None, :] + (bottom - top)[None, None, :] * vertical[..., None]
    warm_glow = np.exp(
        -(((xx - 180.0) / 560.0) ** 2 + ((yy - 130.0) / 430.0) ** 2)
    )
    background += warm_glow[..., None] * np.array([20.0, 7.0, 4.0])
    cool_glow = np.exp(
        -(((xx - (width - 150.0)) / 520.0) ** 2 + ((yy - 100.0) / 380.0) ** 2)
    )
    background += cool_glow[..., None] * np.array([2.5, 12.0, 17.0])
    # A tiny ordered dither breaks 8-bit gradient banding without adding noise.
    dither = (((xx.astype(np.int64) * 17 + yy.astype(np.int64) * 29) % 3) - 1) * 0.35
    background = np.clip(np.rint(background + dither[..., None]), 0, 255).astype(np.uint8)
    return Image.fromarray(background, "RGB")


def _checker_rgba(size: int, cell: int = CHECK_PIXEL) -> Image.Image:
    yy, xx = np.mgrid[0:size, 0:size]
    parity = ((xx // cell + yy // cell) % 2).astype(bool)
    pixels = np.empty((size, size, 4), dtype=np.uint8)
    pixels[parity] = (*CHECK_LIGHT, 255)
    pixels[~parity] = (*CHECK_DARK, 255)
    return Image.fromarray(pixels, "RGBA")


def _composite_checker(rgba: np.ndarray, checker: Image.Image, tile: bool = False) -> Image.Image:
    if tile:
        rgba = np.tile(rgba, (3, 3, 1))
    image = Image.fromarray(np.ascontiguousarray(rgba), "RGBA")
    image = image.resize((SWATCH_SIZE, SWATCH_SIZE), Image.Resampling.NEAREST)
    return Image.alpha_composite(checker, image).convert("RGB")


def _profile_accent(profile: Profile) -> tuple[int, int, int]:
    if profile.metal is not None:
        return KEY_METAL
    if profile.emissive_strength > 0.0 and profile.emission_mode != "none":
        return ACCENT_AMBER
    return KEY_EMIT


def _draw_profile_pill(
    draw: ImageDraw.ImageDraw,
    right: float,
    top: float,
    profile: Profile,
) -> None:
    font = _font("mono", 15)
    text_width = _text_width(font, profile.id)
    height = 28
    pad_left = 12
    pad_right = 13
    dot = 7
    gap = 8
    width = pad_left + dot + gap + text_width + pad_right
    left = right - width
    draw.rounded_rectangle(
        (left, top, right, top + height),
        radius=height / 2,
        fill=(20, 31, 45),
        outline=(51, 70, 94),
        width=1,
    )
    centre_y = top + height / 2
    draw.ellipse(
        (left + pad_left, centre_y - dot / 2, left + pad_left + dot, centre_y + dot / 2),
        fill=_profile_accent(profile),
    )
    bbox = font.getbbox(profile.id)
    ink_height = bbox[3] - bbox[1]
    _draw_text(
        draw,
        left + pad_left + dot + gap,
        top + (height - ink_height) / 2,
        profile.id,
        font,
        (215, 228, 242),
    )


def _draw_swatch(
    board: Image.Image,
    draw: ImageDraw.ImageDraw,
    image: Image.Image,
    x: int,
    y: int,
    radius: int = 10,
) -> None:
    mask = _rounded_mask(SWATCH_SIZE, SWATCH_SIZE, radius)
    board.paste(image, (x, y), mask)
    draw.rounded_rectangle(
        (x, y, x + SWATCH_SIZE - 1, y + SWATCH_SIZE - 1),
        radius=radius,
        outline=(44, 59, 79),
        width=1,
    )


def _draw_card(
    board: Image.Image,
    draw: ImageDraw.ImageDraw,
    x: int,
    y: int,
    index: int,
    item: _RenderItem,
    checker: Image.Image,
) -> None:
    profile = PROFILES[item.profile_id]
    # Soft card shadow, then the card itself.
    draw.rounded_rectangle(
        (x, y + 4, x + CARD_WIDTH, y + CARD_HEIGHT + 4),
        radius=16,
        fill=(4, 7, 12),
    )
    draw.rounded_rectangle(
        (x, y, x + CARD_WIDTH, y + CARD_HEIGHT),
        radius=16,
        fill=CARD_FILL,
        outline=CARD_OUTLINE,
        width=1,
    )

    inner_x = x + CARD_PAD
    content_right = x + CARD_WIDTH - CARD_PAD
    # Index + texture identity.
    index_font = _font("mono", 13)
    number = f"{index:02d}"
    _draw_text(draw, inner_x, y + 23, number, index_font, ACCENT_WARM)
    number_width = _text_width(index_font, number)
    name_x = inner_x + number_width + 13
    _draw_text(draw, name_x, y + 18, item.name, _font("monobold", 22), TEXT_MAIN)
    _draw_profile_pill(draw, content_right, y + 14, profile)

    frame_note = "1 frame" if item.frames == 1 else f"{item.frames} frames (frame 0 shown)"
    meta = (
        f"{item.width}×{item.height}  ·  {frame_note}  ·  "
        f"mean roughness {item.roughness_mean:.2f}  ·  "
        f"metal {item.metal_fraction * 100:.0f}%  ·  "
        f"emission {item.emission_fraction * 100:.0f}%"
    )
    _draw_text(draw, inner_x, y + 48, meta, _font("regular", 13), TEXT_MUTED)

    opaque = item.albedo_frame[..., 3] > 0
    albedo_rgba = np.array(item.albedo_frame, dtype=np.uint8, copy=True)
    # For normal / PBR / relit views alpha is strictly the binary opaque mask,
    # matching the analyzer's cutout contract (any source alpha > 0 is opaque).
    normal_rgba = _normal_preview(item.normal_frame, opaque)
    pbr_rgba = _pbr_false_colour(item.specular_frame, opaque)
    relit_rgba = _shade_relit_frame(item.albedo_frame, item.normal_frame, item.specular_frame)

    swatches = (
        ("Vanilla albedo", "unchanged · nearest neighbour", _composite_checker(albedo_rgba, checker)),
        ("Normal _n", "decoded XYZ · tangent space", _composite_checker(normal_rgba, checker)),
        ("PBR channels", "R rough · G metal · B emit", _composite_checker(pbr_rgba, checker)),
        ("Relit look-dev", "offline 2D · 3×3 tiled", _composite_checker(relit_rgba, checker, tile=True)),
    )
    for slot, (title, subtitle, swatch) in enumerate(swatches):
        sx = inner_x + slot * (SWATCH_SIZE + SWATCH_GAP)
        _draw_text(draw, sx + 1, y + 78, title, _font("semibold", 15), TEXT_MAIN)
        _draw_text(draw, sx + 1, y + 98, subtitle, _font("regular", 12), TEXT_DIM)
        _draw_swatch(board, draw, swatch, sx, y + 120)


def _draw_header(
    board: Image.Image,
    draw: ImageDraw.ImageDraw,
    manifest: dict[str, object],
    icon_bytes: bytes,
) -> int:
    # Original Gemini-generated pack icon, read from the production pack itself.
    try:
        with Image.open(io.BytesIO(icon_bytes)) as raw_icon:
            icon = raw_icon.convert("RGB").resize((112, 112), Image.Resampling.LANCZOS)
    except OSError as exc:
        raise PreviewError(f"cannot decode pack.png from the production zip: {exc}") from exc

    icon_x, icon_y, icon_size = MARGIN, 42, 112
    draw.rounded_rectangle(
        (icon_x - 4, icon_y - 4, icon_x + icon_size + 3, icon_y + icon_size + 3),
        radius=26,
        fill=(19, 29, 44),
        outline=(62, 80, 103),
        width=1,
    )
    board.paste(icon, (icon_x, icon_y), _rounded_mask(icon_size, icon_size, 22))

    text_x = icon_x + icon_size + 28
    _draw_tracked(
        draw,
        text_x,
        45,
        f"RESOURCE PACK   /   LOOK-DEV BOARD   /   V{PACK_VERSION}",
        _font("semibold", 13),
        ACCENT_WARM,
        2.0,
    )
    _draw_text(draw, text_x, 68, "Redstone PBR", _font("bold", 64), TEXT_MAIN)
    _draw_text(
        draw,
        text_x,
        143,
        "Untouched vanilla albedo. Deterministic LabPBR 1.3 sidecars. Real depth, by construction.",
        _font("regular", 19),
        TEXT_BODY,
    )

    counts = manifest.get("counts")
    if not isinstance(counts, dict):
        counts = {}
    block_textures = int(counts.get("block_textures", len(PROFILES)))
    sidecar_maps = int(counts.get("specular_maps", 0)) + int(counts.get("normal_maps", 0))
    stats = (
        (f"{block_textures:,}", "block textures"),
        (f"{sidecar_maps:,}", "LabPBR sidecars"),
        (f"{len(PROFILES)}", "material profiles"),
    )
    stat_width = 168
    stat_x = BOARD_WIDTH - MARGIN - stat_width * len(stats)
    for index, (value, label) in enumerate(stats):
        x = stat_x + index * stat_width
        if index:
            draw.line(
                (x - 2, 64, x - 2, 122),
                fill=(39, 53, 72),
                width=1,
            )
        _draw_text(draw, x + 12, 63, value, _font("semibold", 36), TEXT_MAIN)
        _draw_text(draw, x + 13, 108, label, _font("regular", 13), TEXT_MUTED)

    draw.line((MARGIN, 184, BOARD_WIDTH - MARGIN, 184), fill=(30, 43, 60), width=1)

    # Honest framing banner, deliberately the strongest warm accent on the page.
    banner_top, banner_bottom = 204, 280
    draw.rounded_rectangle(
        (MARGIN, banner_top, BOARD_WIDTH - MARGIN, banner_bottom),
        radius=14,
        fill=(28, 21, 20),
        outline=(88, 57, 42),
        width=1,
    )
    draw.rounded_rectangle((66, 222, 70, 262), radius=2, fill=ACCENT_AMBER)
    _draw_tracked(
        draw,
        90,
        221,
        "ILLUSTRATIVE OFFLINE LOOK-DEV PREVIEW",
        _font("semibold", 14),
        ACCENT_AMBER,
        1.6,
    )
    _draw_text(
        draw,
        90,
        245,
        "Built from the pack maps — NOT a Redstone renderer capture or in-game screenshot.",
        _font("regular", 18),
        (239, 226, 208),
    )
    return banner_bottom + 16


def _draw_legend(draw: ImageDraw.ImageDraw, top: int) -> int:
    height = 44
    draw.rounded_rectangle(
        (MARGIN, top, BOARD_WIDTH - MARGIN, top + height),
        radius=12,
        fill=(11, 17, 27),
        outline=(28, 41, 58),
        width=1,
    )
    cursor = MARGIN + 20
    text_y = top + 14
    label_font = _font("regular", 14)
    letter_font = _font("monobold", 15)
    for letter, colour, label in (
        ("R", KEY_ROUGH, "roughness (lifted)"),
        ("G", KEY_METAL, "metal  (G ≥ 230)"),
        ("B", KEY_EMIT, "emission (lifted)"),
    ):
        _draw_text(draw, cursor, text_y - 1, letter, letter_font, colour)
        cursor += _text_width(letter_font, letter) + 6
        _draw_text(draw, cursor, text_y, label, label_font, TEXT_BODY)
        cursor += _text_width(label_font, label) + 24
    draw.line((cursor - 8, top + 11, cursor - 8, top + 33), fill=(40, 55, 74), width=1)
    cursor += 12
    draw.rounded_rectangle(
        (cursor, top + 14, cursor + 15, top + 29), radius=3, fill=CHECK_LIGHT
    )
    for c in range(2):
        for r in range(2):
            if (c + r) % 2:
                cx = cursor + c * 8
                cy = top + 14 + r * 8
                draw.rectangle((cx, cy, cx + 7, cy + 7), fill=CHECK_DARK)
    draw.rounded_rectangle((cursor, top + 14, cursor + 15, top + 29), radius=3, outline=(67, 85, 108), width=1)
    cursor += 22
    cutout_label = "cutout"
    _draw_text(draw, cursor, text_y, cutout_label, label_font, TEXT_BODY)

    note = "additive false colour  ·  roughness + emission lifted for legibility"
    _draw_text(
        draw,
        BOARD_WIDTH - MARGIN - 20,
        top + 15,
        note,
        _font("regular", 13),
        TEXT_DIM,
        align="right",
    )
    return top + height


def _draw_footer(
    draw: ImageDraw.ImageDraw,
    top: int,
    manifest: dict[str, object],
    zip_path: Path,
    pack_sha256: str,
    size_bytes: int,
) -> int:
    draw.line((MARGIN, top, BOARD_WIDTH - MARGIN, top), fill=(30, 43, 60), width=1)
    ink = top + 22
    _draw_tracked(
        draw,
        MARGIN,
        ink,
        "PROVENANCE & METHOD",
        _font("semibold", 12),
        ACCENT_WARM,
        1.7,
    )
    body_font = _font("regular", 14)
    lines = (
        "Albedo: untouched vanilla 26.4 jar.  Sidecars: deterministic analyzer.py · LabPBR 1.3.  PBR swatch: additive RGB false colour.",
        "Relit: offline 2D GGX-style shading from albedo + decoded normal + roughness/F0/metal + emission; 3×3 tiled; warm key, cool fill + studio bounce.",
        "ACES filmic + sRGB. AO, height, porosity and SSS are not shaded here; no shadows, IBL or renderer capture. Runtime biome/fluid tints are not applied.",
    )
    for index, line in enumerate(lines):
        _draw_text(draw, MARGIN, ink + 23 + index * 22, line, body_font, TEXT_BODY)

    right = BOARD_WIDTH - MARGIN
    _draw_tracked(
        draw,
        right,
        ink,
        "PRODUCTION PACK",
        _font("semibold", 12),
        ACCENT_TEAL,
        1.7,
        align="right",
    )
    pack = manifest.get("pack")
    version = str(pack.get("version", "")) if isinstance(pack, dict) else ""
    pack_name = str(pack.get("name", "")) if isinstance(pack, dict) else ""
    file_label = f"{pack_name}-{version}.zip" if pack_name and version else zip_path.name
    _draw_text(
        draw,
        right,
        ink + 23,
        f"{file_label}  ·  {size_bytes:,} bytes",
        _font("mono", 13),
        TEXT_MAIN,
        align="right",
    )
    _draw_text(
        draw,
        right,
        ink + 44,
        f"SHA-256  {pack_sha256}",
        _font("mono", 12),
        TEXT_MUTED,
        align="right",
    )
    _draw_text(
        draw,
        right,
        ink + 64,
        "LabPBR 1.3  ·  pack_format 104  ·  Minecraft 26.4",
        _font("mono", 12),
        TEXT_DIM,
        align="right",
    )
    return ink + 66 + 36


def _render_board(
    items: list[_RenderItem],
    manifest: dict[str, object],
    icon_bytes: bytes,
    zip_path: Path,
    pack_sha256: str,
    zip_size: int,
) -> Image.Image:
    # Height is fixed by the six-row, two-column card grid + header + legend + footer.
    rows = math.ceil(len(items) / GRID_COLUMNS)
    legend_end = 340
    grid_top = legend_end + 26
    grid_bottom = grid_top + rows * CARD_HEIGHT + (rows - 1) * CARD_GAP
    footer_rule = grid_bottom + 32
    board_height = footer_rule + 22 + 66 + 36

    board = _make_background(BOARD_WIDTH, board_height)
    draw = ImageDraw.Draw(board)
    banner_end = _draw_header(board, draw, manifest, icon_bytes)
    legend_end_actual = _draw_legend(draw, banner_end)
    checker = _checker_rgba(SWATCH_SIZE)
    for index, item in enumerate(items):
        row, column = divmod(index, GRID_COLUMNS)
        x = MARGIN + column * (CARD_WIDTH + COLUMN_GAP)
        y = grid_top + row * (CARD_HEIGHT + CARD_GAP)
        _draw_card(board, draw, x, y, index + 1, item, checker)
    _draw_footer(draw, footer_rule, manifest, zip_path, pack_sha256, zip_size)
    # Guard layout assumptions without silently crop-clipping anything.
    assert legend_end_actual == legend_end, (legend_end_actual, legend_end)
    return board


# ---------------------------------------------------------------------------
# Public API and CLI
# ---------------------------------------------------------------------------


def render_preview(
    *,
    jar_path: Path,
    cache_path: Path,
    zip_path: Path,
    out_path: Path,
) -> PreviewSummary:
    """Build and atomically write the illustrated look-dev board."""
    items, manifest, icon_bytes, pack_sha256, matched_entries = _load_selected_items(
        Path(jar_path), Path(cache_path), Path(zip_path)
    )
    zip_size = Path(zip_path).stat().st_size
    board = _render_board(items, manifest, icon_bytes, Path(zip_path), pack_sha256, zip_size)
    output_buffer = io.BytesIO()
    board.save(output_buffer, format="PNG", optimize=True, compress_level=9)
    png_bytes = output_buffer.getvalue()
    out_path = Path(out_path)
    try:
        out_path.parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise PreviewError(f"cannot create output directory {out_path.parent}: {exc}") from exc
    temporary = out_path.with_name(f".{out_path.name}.tmp")
    try:
        temporary.write_bytes(png_bytes)
        os.replace(temporary, out_path)
    except OSError as exc:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass
        raise PreviewError(f"cannot write {out_path}: {exc}") from exc
    return PreviewSummary(
        output=out_path,
        width=board.width,
        height=board.height,
        size_bytes=len(png_bytes),
        sha256=hashlib.sha256(png_bytes).hexdigest(),
        pack_sha256=pack_sha256,
        matched_entries=matched_entries,
        textures=tuple(item.name for item in items),
    )


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python -m tools.pbr_pack.preview",
        description=(
            "Render the Redstone PBR production look-dev board from the real 26.4 client jar, "
            "committed AI proposals, and deterministic LabPBR maps, cross-checked against the "
            "production zip. The result is illustrative offline 2D shading, not a renderer capture."
        ),
    )
    parser.add_argument(
        "--jar",
        type=Path,
        default=None,
        metavar="PATH",
        help="Minecraft 26.4 client jar (default: newest Fabric Loom 26.4 cache jar)",
    )
    parser.add_argument(
        "--cache",
        type=Path,
        default=AI_CACHE_PATH,
        metavar="PATH",
        help=f"AI material proposal cache (default: {AI_CACHE_PATH})",
    )
    parser.add_argument(
        "--zip",
        dest="zip_path",
        type=Path,
        default=DEFAULT_PACK_PATH,
        metavar="PATH",
        help=f"production pack zip to inspect and cross-check (default: {DEFAULT_PACK_PATH})",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=DEFAULT_PREVIEW_PATH,
        metavar="PATH",
        help=f"output PNG path (default: {DEFAULT_PREVIEW_PATH})",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    try:
        jar_path = args.jar if args.jar is not None else discover_client_jar()
        summary = render_preview(
            jar_path=jar_path,
            cache_path=args.cache,
            zip_path=args.zip_path,
            out_path=args.out,
        )
    except (PreviewError, PackError) as exc:
        print(f"preview: error: {exc}", file=sys.stderr)
        return 2
    try:
        display_path = summary.output.resolve().relative_to(REPO_ROOT)
    except ValueError:
        display_path = summary.output
    print(f"Wrote {display_path}")
    print(
        f"  board: {summary.width}x{summary.height} px | optimised PNG | "
        f"{summary.size_bytes:,} bytes | sha256 {summary.sha256}"
    )
    print(
        f"  evidence: {len(summary.textures)}/12 representative block textures | "
        f"fresh analyzer maps checked against {summary.matched_entries}/36 selected pack entries"
    )
    print(f"  pack: sha256 {summary.pack_sha256}")
    print("  framing: illustrative offline look-dev preview, NOT a Redstone renderer capture")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
