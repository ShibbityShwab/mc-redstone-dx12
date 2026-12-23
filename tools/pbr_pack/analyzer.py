"""Deterministic LabPBR 1.3 texel analyzer for the Redstone PBR pack.

The analyzer turns untouched vanilla block pixels plus a controlled material
profile into a specular map (``_s.png``) and a normal map (``_n.png``).  It
does not use an AI service, network access, random numbers, or any state
outside the input image and profile.

Layout and conventions
----------------------
* Inputs and outputs are full RGBA8 vertical strips.  When ``height > width``
  and ``height % width == 0`` the strip is split into independent
  ``width x width`` frames; every filter wraps around each frame's own
  boundaries.
* ``alpha == 0`` is a cutout.  Cutout RGB never enters an opaque texel's
  filters, and cutout sidecar texels are fixed safe neutrals
  (``_s = (128, 128, 0, 0)``, ``_n = (128, 128, 255, 0)``).  Any alpha value
  from 1 through 255 is treated as opaque.
* Normals are DirectX Y-down: image ``+v`` points down, so a surface rising
  towards the bottom of the image encodes ``G < 128``.
* ``stats`` describe the emitted strip as a whole (all texels, including the
  neutral cutout texels), so every measurement can be checked directly
  against the two RGBA maps.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Final

import numpy as np
from PIL import Image

from .profiles import (
    PREDEFINED_METAL_IDS,
    Profile,
    SMOOTHNESS_MIN_ROUGHNESS,
    dielectric_f0_to_green,
    emissive_to_alpha,
    material_blue,
)

# Fixed safe values for alpha==0 texels.  They are also the "neutral
# dielectric / flat / no-AO / zero-height" fallback for any degenerate
# per-frame neighbourhood.
CUTOUT_SPECULAR: Final[tuple[int, int, int, int]] = (128, 128, 0, 0)
CUTOUT_NORMAL: Final[tuple[int, int, int, int]] = (128, 128, 255, 0)

# Tuning constants for the height/form and cavity response.  They are
# deliberately modest: the vanilla albedo remains untouched and the sidecars
# provide embossed relief rather than repainted extremes.
_DETAIL_SIGMA: Final = 1.15
_DETAIL_GAIN: Final = 1.9
_AO_SIGMA: Final = 2.1
_AO_GAIN: Final = 2.0
_AO_MAX_REDUCTION: Final = 0.82
_ROUGHNESS_CAVITY_GAIN: Final = 0.62
_ROUGHNESS_RELIEF_GAIN: Final = 0.32
_UNIFORM_HEIGHT: Final = 0.5


class AnalyzerError(ValueError):
    """Raised when an input image or profile cannot be analyzed."""


@dataclass(frozen=True)
class MapResult:
    """RGBA8 sidecar maps and JSON-safe measurements for one block texture."""

    profile: str
    specular: bytes
    normal: bytes
    frames: int
    stats: dict[str, float | int]


def _frame_layout(width: int, height: int) -> tuple[int, int, int]:
    """Return ``(frames, frame_height, frame_width)`` for the strip contract."""
    if width <= 0 or height <= 0:
        raise AnalyzerError(f"invalid image dimensions: {width}x{height}")
    if height > width and height % width == 0:
        return height // width, width, width
    return 1, height, width


def _gaussian_kernel(sigma: float) -> tuple[np.ndarray, int]:
    radius = max(1, int(math.ceil(3.0 * sigma)))
    offsets = np.arange(-radius, radius + 1, dtype=np.float64)
    kernel = np.exp(-0.5 * (offsets / sigma) ** 2)
    kernel /= kernel.sum()
    return kernel, radius


def _masked_blur(field: np.ndarray, opaque: np.ndarray, sigma: float) -> np.ndarray:
    """Periodic masked Gaussian blur over the last two (H, W) axes.

    Only opaque texels contribute to the numerator and denominator, so a
    cutout's RGB can never bleed into an adjacent opaque texel.  Shapes are
    ``(frames, H, W)``; the periodic rolls operate inside each frame.
    """
    kernel, radius = _gaussian_kernel(sigma)
    numerator = np.where(opaque, field, 0.0)
    denominator = opaque.astype(np.float64)
    for axis in (1, 2):
        next_num = np.zeros_like(numerator)
        next_den = np.zeros_like(denominator)
        for offset, weight in zip(range(-radius, radius + 1), kernel):
            next_num += float(weight) * np.roll(numerator, offset, axis=axis)
            next_den += float(weight) * np.roll(denominator, offset, axis=axis)
        numerator, denominator = next_num, next_den
    safe = denominator > 1e-12
    return np.where(safe, numerator / np.where(safe, denominator, 1.0), 0.0)


def _masked_difference(field: np.ndarray, opaque: np.ndarray, axis: int) -> np.ndarray:
    """Cutout-aware periodic slope along *axis* (image +x for 2, +y for 1).

    Fully opaque pixels use the periodic central difference.  At a cutout
    boundary the estimate falls back to the one-sided difference from the
    opaque neighbour; a pixel with cutouts on both sides gets zero slope.
    Cutout heights/RGBs are therefore never sampled by an opaque texel.
    """
    plus_mask = np.roll(opaque, -1, axis=axis)
    minus_mask = np.roll(opaque, 1, axis=axis)
    plus_field = np.roll(field, -1, axis=axis)
    minus_field = np.roll(field, 1, axis=axis)
    both = plus_mask & minus_mask
    central = 0.5 * (plus_field - minus_field)
    forward = plus_field - field
    backward = field - minus_field
    # At a strictly opaque local extremum the central difference cancels
    # exactly (for a 1-texel checkerboard, for example).  Fall back to the
    # periodic forward slope there so pixel-art highs/lows still encode
    # relief instead of producing an accidental flat map.
    opaque_slope = np.where(np.abs(central) > 1e-12, central, forward)
    slope = np.where(
        both,
        opaque_slope,
        np.where(plus_mask, forward, np.where(minus_mask, backward, 0.0)),
    )
    return np.where(opaque, slope, 0.0)


def _smoothstep(edge0: float, edge1: float, value: np.ndarray) -> np.ndarray:
    t = np.clip((value - edge0) / (edge1 - edge0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def _copper_metal_mask(red: np.ndarray, green: np.ndarray, blue: np.ndarray) -> np.ndarray:
    """Return bright, saturated warm copper/orange pixels (the metal phase).

    Greenish, dark and desaturated brown pixels fall on the patina/dielectric
    side.  The thresholds were calibrated against the vanilla copper family:
    clean/cut/chiseled copper is fully metallic, exposed copper is roughly
    half metal, and weathered/oxidized copper is dielectric patina.
    """
    brightest = np.maximum(np.maximum(red, green), blue)
    darkest = np.minimum(np.minimum(red, green), blue)
    saturation = np.where(brightest > 0.0, (brightest - darkest) / np.maximum(brightest, 1e-12), 0.0)
    return (
        (red >= green * 1.12)
        & (red >= blue * 1.30)
        & (saturation >= 0.35)
        & (brightest >= 0.35)
    )


def _rail_steel_mask(red: np.ndarray, green: np.ndarray, blue: np.ndarray) -> np.ndarray:
    """Return cool/neutral grey steel pixels for the vanilla rail textures.

    Rails mix grey steel running surfaces with brown wooden ties and saturated
    red/gold powered accents.  Only low-saturation, moderately bright pixels
    belong to the iron phase; neutral grey and its highlights count as steel,
    while warm wood and coloured accents stay dielectric.

    Thresholds (HSV saturation / value, same saturation definition as the
    copper mask) were calibrated on all eight 26.4 rail textures: saturation
    ``< 0.18`` and value ``> 0.30`` select 37.2-51.3% of each texture's opaque
    texels (the adversarial report's steel-like grey definition).  Vanilla wood
    ties sit at saturation ~0.48-0.57 and red/gold accents above 0.82, so they
    never enter the metal phase.  The 0.30 value floor rejects dark neutral
    pixels (cutouts are excluded separately by the caller's opaque mask).
    """
    brightest = np.maximum(np.maximum(red, green), blue)
    darkest = np.minimum(np.minimum(red, green), blue)
    saturation = np.where(brightest > 0.0, (brightest - darkest) / np.maximum(brightest, 1e-12), 0.0)
    return (saturation < 0.18) & (brightest > 0.30)


def _validate_profile(profile: Profile) -> None:
    if not isinstance(profile, Profile):
        raise AnalyzerError("profile must be a tools.pbr_pack.profiles.Profile")
    if profile.metal is not None and profile.metal not in PREDEFINED_METAL_IDS:
        raise AnalyzerError(f"profile {profile.id!r} names unknown metal {profile.metal!r}")
    if profile.emission_mode not in ("none", "all", "bright", "red", "cyan"):
        raise AnalyzerError(f"profile {profile.id!r} has unknown emission_mode {profile.emission_mode!r}")
    if profile.metal_mask not in ("opaque", "copper_oxide", "rail_steel"):
        raise AnalyzerError(f"profile {profile.id!r} has unknown metal_mask {profile.metal_mask!r}")
    if not 0.0 <= profile.base_roughness <= 1.0:
        raise AnalyzerError(f"profile {profile.id!r} base_roughness is outside 0..1")
    if profile.patina_roughness is not None and not 0.0 <= profile.patina_roughness <= 1.0:
        raise AnalyzerError(f"profile {profile.id!r} patina_roughness is outside 0..1")


def _stats_from_maps(
    specular: np.ndarray,
    normal: np.ndarray,
    opaque: np.ndarray,
) -> dict[str, float | int]:
    """Compute the manifest measurements from the final RGBA8 strips."""
    total = int(specular.shape[0])
    s_red = specular[:, 0].astype(np.float64)
    s_green = specular[:, 1].astype(np.float64)
    s_alpha = specular[:, 3]

    smoothness = s_red / 255.0
    roughness = np.clip((1.0 - smoothness) ** 2, SMOOTHNESS_MIN_ROUGHNESS, 1.0)
    opaque_count = int(opaque.sum())
    metal_texels = int((s_green >= 230.0).sum())
    emissive_texels = int((s_alpha > 0).sum())
    nx = normal[:, 0].astype(np.float64)
    ny = normal[:, 1].astype(np.float64)

    # Values are rounded to six decimal places so the manifest is compact,
    # stable and still comfortably tighter than any visual/telemetry need.
    def f6(value: float) -> float:
        return round(float(value), 6)

    stats: dict[str, float | int] = {
        "roughness_mean": f6(roughness.mean()),
        "roughness_min": f6(roughness.min()),
        "roughness_max": f6(roughness.max()),
        "metal_fraction": f6(metal_texels / total),
        "emissive_texels": emissive_texels,
        "emissive_max": int(s_alpha.max()) if total else 0,
        "normal_mean_abs_xy": f6((np.abs(nx - 128.0).mean() + np.abs(ny - 128.0).mean()) * 0.5),
        "height_mean": f6(normal[:, 3].astype(np.float64).mean()),
        "ao_mean": f6(normal[:, 2].astype(np.float64).mean()),
        "opaque_fraction": f6(opaque_count / total),
        # Helpful diagnostics beyond the required minimum.
        "opaque_texels": opaque_count,
        "metal_texels": metal_texels,
        "emissive_fraction": f6(emissive_texels / total),
        "height_min": int(normal[:, 3].min()),
        "height_max": int(normal[:, 3].max()),
        "ao_min": int(normal[:, 2].min()),
        "normal_mean_abs_x": f6(np.abs(nx - 128.0).mean()),
        "normal_mean_abs_y": f6(np.abs(ny - 128.0).mean()),
    }
    return stats


def analyze_texture(image: Image.Image, profile: Profile) -> MapResult:
    """Analyze one vanilla RGBA block image into LabPBR specular + normal maps."""
    if not isinstance(image, Image.Image):
        raise AnalyzerError("image must be a PIL.Image.Image")
    _validate_profile(profile)
    try:
        width, height = image.size
    except Exception as exc:  # pragma: no cover - defensive Pillow boundary
        raise AnalyzerError(f"cannot read image dimensions: {exc}") from exc
    frames, frame_h, frame_w = _frame_layout(int(width), int(height))

    # Converting through Pillow preserves palette transparency and produces
    # straight (non-premultiplied) RGBA8 values for every vanilla PNG mode.
    try:
        rgba_image = image.convert("RGBA")
        rgba_u8 = np.asarray(rgba_image, dtype=np.uint8)
    except Exception as exc:  # Pillow raises several decoder exception types
        raise AnalyzerError(f"cannot convert image to RGBA8: {exc}") from exc
    if rgba_u8.shape != (height, width, 4):
        raise AnalyzerError(f"unexpected RGBA buffer shape {rgba_u8.shape} for {width}x{height}")
    rgba = rgba_u8.reshape(frames, frame_h, frame_w, 4)

    rgb = rgba[..., :3].astype(np.float64) / 255.0
    alpha = rgba[..., 3]
    opaque = alpha > 0
    has_opaque = opaque.any(axis=(1, 2))  # (frames,)
    red = rgb[..., 0]
    green = rgb[..., 1]
    blue = rgb[..., 2]
    luminance = 0.2126 * red + 0.7152 * green + 0.0722 * blue
    value = np.maximum(np.maximum(red, green), blue)

    # --- Height proxy: normalized luminance form + periodic high-pass detail.
    # The high-pass is computed with a cutout-aware masked blur, so a
    # transparent neighbour cannot pull an opaque edge up or down.
    low_lum = _masked_blur(luminance, opaque, _DETAIL_SIGMA)
    detail = np.where(opaque, luminance - low_lum, 0.0)
    raw_height = luminance + profile.micro_detail * _DETAIL_GAIN * detail

    per_frame_min = np.min(np.where(opaque, raw_height, np.inf), axis=(1, 2), keepdims=True)
    per_frame_max = np.max(np.where(opaque, raw_height, -np.inf), axis=(1, 2), keepdims=True)
    finite = np.isfinite(per_frame_min) & np.isfinite(per_frame_max)
    span = np.where(finite, per_frame_max - per_frame_min, 0.0)
    has_span = finite & (span > 1e-9)
    normalized_raw = np.where(
        has_span,
        (raw_height - np.where(has_span, per_frame_min, 0.0)) / np.where(has_span, span, 1.0),
        _UNIFORM_HEIGHT,
    )
    height_f = np.where(opaque, np.clip(normalized_raw, 0.0, 1.0), 0.0)

    # --- Cutout-aware periodic slopes -> DirectX Y-down tangent normal.
    gradient_x = _masked_difference(height_f, opaque, axis=2)
    gradient_y = _masked_difference(height_f, opaque, axis=1)
    slope_x = -gradient_x * profile.normal_strength
    slope_y = -gradient_y * profile.normal_strength
    inverse_length = 1.0 / np.sqrt(slope_x * slope_x + slope_y * slope_y + 1.0)
    normal_x = slope_x * inverse_length
    normal_y = slope_y * inverse_length
    if not (np.isfinite(normal_x).all() and np.isfinite(normal_y).all()):  # pragma: no cover
        raise AnalyzerError("non-finite normal encountered")
    normal_r = np.clip(np.rint(128.0 + normal_x * 127.0), 0.0, 255.0).astype(np.uint8)
    normal_g = np.clip(np.rint(128.0 + normal_y * 127.0), 0.0, 255.0).astype(np.uint8)

    # --- AO from broad cavity depth (height below the opaque local mean).
    local_small = _masked_blur(height_f, opaque, _DETAIL_SIGMA)
    local_wide = _masked_blur(height_f, opaque, _AO_SIGMA)
    high_relief = np.where(opaque, height_f - local_small, 0.0)
    cavity = np.where(opaque, np.maximum(local_wide - height_f, 0.0), 0.0)
    occlusion = profile.ao_strength * np.clip(cavity * _AO_GAIN, 0.0, _AO_MAX_REDUCTION)
    ao = np.clip(np.rint(255.0 * (1.0 - occlusion)), 0.0, 255.0).astype(np.uint8)
    ao = np.where(opaque, ao, 255).astype(np.uint8)
    height_u8 = np.clip(np.rint(height_f * 255.0), 0.0, 255.0).astype(np.uint8)
    height_u8 = np.where(opaque, height_u8, 0).astype(np.uint8)

    # --- Emission masks.  All masks are zero on cutout pixels by construction
    # and are applied only with profile.emissive_strength afterwards.
    mode = profile.emission_mode
    strength = float(profile.emissive_strength)
    # Brightness relative to each frame's opaque value range lets the "bright"
    # masks find luminous cores even in dark-coloured fixtures (for example
    # pale sculk shrieker tops).  The absolute value factor keeps an entirely
    # dark, uniform texture from lighting up merely because it has one slightly
    # brighter texel.
    vmin = np.min(np.where(opaque, value, np.inf), axis=(1, 2), keepdims=True)
    vmax = np.max(np.where(opaque, value, -np.inf), axis=(1, 2), keepdims=True)
    vfinite = np.isfinite(vmin) & np.isfinite(vmax)
    vspan = np.where(vfinite, vmax - vmin, 0.0)
    vhas_span = vfinite & (vspan > 1e-6)
    relative_value = np.where(
        vhas_span,
        (value - np.where(vhas_span, vmin, 0.0)) / np.where(vhas_span, vspan, 1.0),
        0.0,
    )
    relative_value = np.where(opaque, np.clip(relative_value, 0.0, 1.0), 0.0)
    brightness_factor = 0.82 + 0.18 * np.clip(luminance, 0.0, 1.0)
    bright_mask = np.maximum(
        _smoothstep(0.70, 0.96, value),
        _smoothstep(0.70, 0.96, relative_value) * _smoothstep(0.28, 0.55, value),
    ) * brightness_factor
    if mode == "none" or strength <= 0.0:
        emission_mask = np.zeros(opaque.shape, dtype=np.float64)
    elif mode == "all":
        # Linear luminance weight with a positive floor: even dark molten
        # crust emits a little, while bright hot pixels emit much more.
        emission_mask = 0.16 + 0.84 * np.clip(luminance, 0.0, 1.0)
    elif mode == "bright":
        # HSV-style value catches saturated purple crying-obsidian tears that
        # perceptual luminance underweights, while dark frames/handles stay 0.
        emission_mask = bright_mask
    elif mode == "red":
        redness = np.maximum(red - np.maximum(green, blue), 0.0)
        red_mask = np.where(
            opaque,
            _smoothstep(0.15, 0.65, redness)
            * _smoothstep(0.30, 0.65, value)
            * (0.82 + 0.18 * red),
            0.0,
        )
        # Vanilla redstone dust is an LA greyscale mask tinted red at runtime;
        # it has no red dominance in the PNG itself.  For a frame with no
        # red-dominant pixel at all, emit its bright near-neutral dust pixels
        # instead (smooth brightness falloff, dark stick/stone stays zero).
        saturation = np.where(
            value > 0.0,
            (value - np.minimum(np.minimum(red, green), blue)) / np.maximum(value, 1e-12),
            0.0,
        )
        neutral_mask = np.where(
            opaque,
            _smoothstep(0.70, 0.96, value) * (1.0 - _smoothstep(0.15, 0.35, saturation)) * brightness_factor,
            0.0,
        )
        frame_has_red = (red_mask > 0.0).any(axis=(1, 2), keepdims=True)
        # The greyscale fallback is specifically for a tinted LA dust mask
        # with transparent surroundings, never for an unrelated opaque bright
        # surface in a colour-mask test.
        frame_has_cutout = (~opaque).any(axis=(1, 2), keepdims=True)
        emission_mask = np.where(
            frame_has_red,
            red_mask,
            np.where(frame_has_cutout, neutral_mask, 0.0),
        )
    elif mode == "cyan":
        cyan = np.maximum(np.minimum(green, blue) - red, 0.0)
        cyan_mask = np.where(
            opaque,
            _smoothstep(0.18, 0.55, cyan)
            * _smoothstep(0.30, 0.80, value)
            * brightness_factor,
            0.0,
        )
        # A few sculk-family faces are pale bone coloured and contain no cyan
        # in their base pixels; fall back to their relative bright highlights
        # only when the cyan mask found nothing on that pale frame (a normal
        # dark frame with one white speck must not light up as a cyan mote).
        frame_has_cyan = (cyan_mask > 0.0).any(axis=(1, 2), keepdims=True)
        opaque_counts = opaque.sum(axis=(1, 2))
        sorted_values = np.sort(np.where(opaque, value, -1.0).reshape(frames, -1), axis=1)[:, ::-1]
        median_values = np.array(
            [
                float(sorted_values[index, int(count) // 2]) if count > 0 else 0.0
                for index, count in enumerate(opaque_counts)
            ],
            dtype=np.float64,
        ).reshape(frames, 1, 1)
        frame_is_pale = median_values > 0.60
        emission_mask = np.where(
            frame_has_cyan,
            cyan_mask,
            np.where(frame_is_pale, bright_mask, 0.0),
        )
    else:  # pragma: no cover - guarded by _validate_profile
        raise AnalyzerError(f"unknown emission mode: {mode!r}")

    emission_mask = np.where(opaque, np.clip(emission_mask, 0.0, 1.0), 0.0)
    alpha_float = np.clip(np.rint(strength * emission_mask * 255.0), 0.0, 254.0)
    emission_alpha = alpha_float.astype(np.uint8)
    if mode == "all" and strength > 0.0:
        # Contract: every opaque texel of an "all" emitter must be > 0.
        emission_alpha = np.where(opaque, np.maximum(emission_alpha, 1), 0).astype(np.uint8)
    emission_alpha = np.where(opaque, emission_alpha, 0).astype(np.uint8)
    # Keep an explicit assertion close to the encoder contract: the reserved
    # 255 value can never escape from emissive_to_alpha's 0..254 range.
    if int(emission_alpha.max()) > 254:  # pragma: no cover
        raise AnalyzerError("emissive alpha exceeded LabPBR's 254 maximum")
    # Exercise the shared helper on the extreme so its contract stays linked
    # to the implementation's upper bound (and the value must remain 254).
    if emissive_to_alpha(1.0) != 254:  # pragma: no cover
        raise AnalyzerError("shared emissive encoder violated its bound")

    # --- Metal / F0 phase and per-texel roughness.  Emission is resolved
    # first so a lit copper fixture can keep its glowing core dielectric:
    # emitted texels must never be labelled predefined copper metal id 234.
    dielectric_green = dielectric_f0_to_green(profile.f0)
    metal_mask = np.zeros_like(opaque, dtype=bool)
    base_roughness = np.full(opaque.shape, float(profile.base_roughness), dtype=np.float64)
    if profile.metal is not None:
        metal_id = PREDEFINED_METAL_IDS[profile.metal]
        if profile.metal_mask == "copper_oxide":
            metal_mask = _copper_metal_mask(red, green, blue) & opaque
            if mode != "none" and strength > 0.0:
                # Lit copper (metal_copper_lit): the warm emissive hot core and
                # any other emitted texel are dielectric, not copper metal.
                metal_mask &= emission_alpha == 0
            dielectric_roughness = (
                profile.patina_roughness
                if profile.patina_roughness is not None
                else profile.base_roughness
            )
            base_roughness = np.where(
                opaque & ~metal_mask, float(dielectric_roughness), base_roughness
            )
        elif profile.metal_mask == "rail_steel":
            metal_mask = _rail_steel_mask(red, green, blue) & opaque
        else:
            metal_mask = opaque.copy()
        green_channel = np.full(opaque.shape, 128, dtype=np.uint8)
        green_channel[opaque] = dielectric_green
        green_channel[metal_mask] = int(metal_id)
    else:
        green_channel = np.full(opaque.shape, 128, dtype=np.uint8)
        green_channel[opaque] = dielectric_green

    roughness_delta = np.clip(
        -_ROUGHNESS_CAVITY_GAIN * high_relief - _ROUGHNESS_RELIEF_GAIN * (height_f - 0.5),
        -1.25,
        1.25,
    )
    local_roughness = np.clip(
        base_roughness + float(profile.roughness_variation) * roughness_delta,
        SMOOTHNESS_MIN_ROUGHNESS,
        1.0,
    )
    red_channel = np.clip(
        np.rint(255.0 * (1.0 - np.sqrt(local_roughness))),
        0.0,
        255.0,
    ).astype(np.uint8)
    red_channel = np.where(opaque, red_channel, 128).astype(np.uint8)

    # --- Material B channel: SSS takes precedence over porosity inside the
    # shared helper; transparent texels are explicit zero/no-material.
    blue_value = material_blue(profile.porosity, profile.sss)
    material_blue_channel = np.full(opaque.shape, blue_value, dtype=np.uint8)
    material_blue_channel = np.where(opaque, material_blue_channel, 0).astype(np.uint8)

    # --- Assemble RGBA8 strips in full-image row-major / vertical-frame order.
    specular_f = np.empty((frames, frame_h, frame_w, 4), dtype=np.uint8)
    specular_f[..., 0] = red_channel
    specular_f[..., 1] = green_channel
    specular_f[..., 2] = material_blue_channel
    specular_f[..., 3] = emission_alpha
    normal_f = np.empty((frames, frame_h, frame_w, 4), dtype=np.uint8)
    normal_f[..., 0] = normal_r
    normal_f[..., 1] = normal_g
    normal_f[..., 2] = ao
    normal_f[..., 3] = height_u8

    cut_spec = np.array(CUTOUT_SPECULAR, dtype=np.uint8)
    cut_norm = np.array(CUTOUT_NORMAL, dtype=np.uint8)
    specular_f = np.where(opaque[..., None], specular_f, cut_spec).astype(np.uint8)
    normal_f = np.where(opaque[..., None], normal_f, cut_norm).astype(np.uint8)

    # Flatten to the exact full-strip byte layout (all frames visible at once).
    specular_flat = specular_f.reshape(-1, 4)
    normal_flat = normal_f.reshape(-1, 4)
    opaque_flat = opaque.reshape(-1)
    stats = _stats_from_maps(specular_flat, normal_flat, opaque_flat)

    return MapResult(
        profile=profile.id,
        specular=specular_f.tobytes(order="C"),
        normal=normal_f.tobytes(order="C"),
        frames=frames,
        stats=stats,
    )


__all__ = [
    "AnalyzerError",
    "CUTOUT_NORMAL",
    "CUTOUT_SPECULAR",
    "MapResult",
    "analyze_texture",
]
