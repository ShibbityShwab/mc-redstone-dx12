"""Unit tests for the deterministic Redstone PBR core pipeline.

Run from the repository root:
    python -m unittest discover -s scripts/tests -p "test_pbr_pack.py" -v

All fixtures are synthetic (in-memory images, tiny jars, temporary AI cache and
temporary pack icon).  No test reads the live AI cache, the real client jar,
the running Minecraft client, the network, or any final dist output.
"""

from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import inspect
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack import analyzer, optimizer, pack  # noqa: E402
from tools.pbr_pack.analyzer import (  # noqa: E402
    CUTOUT_NORMAL,
    CUTOUT_SPECULAR,
    AnalyzerError,
    analyze_texture,
)
from tools.pbr_pack.optimizer import (  # noqa: E402
    OptimizerError,
    deterministic_zip,
    encode_rgba_png,
    sha256_hex,
    write_deterministic_zip,
)
from tools.pbr_pack.profiles import (  # noqa: E402
    AI_PROMPT_VERSION,
    BLOCK_TEXTURE_PREFIX,
    DEFAULT_MANIFEST_PATH,
    DEFAULT_PACK_PATH,
    MANIFEST_ENTRY,
    NORMAL_SUFFIX,
    PACK_DESCRIPTION,
    PACK_FILE_NAME,
    PACK_FORMAT,
    PACK_ID,
    PACK_NAME,
    PACK_VERSION,
    PROFILES,
    PROFILE_ORDER,
    RELOCATED_SIDECAR_PREFIX,
    SPECULAR_SUFFIX,
    dielectric_f0_to_green,
    material_blue,
    porosity_to_blue,
    profile_counts,
    smoothness_to_roughness,
    sss_to_blue,
)


REQUIRED_STATS = (
    "roughness_mean",
    "roughness_min",
    "roughness_max",
    "metal_fraction",
    "emissive_texels",
    "emissive_max",
    "normal_mean_abs_xy",
    "height_mean",
    "ao_mean",
    "opaque_fraction",
)


# ---------------------------------------------------------------------------
# Synthetic fixture helpers
# ---------------------------------------------------------------------------


def png_bytes(image: Image.Image, optimize: bool = False) -> bytes:
    buffer = io.BytesIO()
    image.save(buffer, format="PNG", optimize=optimize)
    return buffer.getvalue()


def pattern_array(seed: int, width: int = 16, height: int = 16) -> np.ndarray:
    yy, xx = np.mgrid[0:height, 0:width]
    arr = np.empty((height, width, 4), dtype=np.uint8)
    arr[..., 0] = (xx * 17 + yy * 5 + seed * 29) % 256
    arr[..., 1] = (xx * 7 + yy * 19 + seed * 43) % 256
    arr[..., 2] = (xx * 13 + yy * 11 + seed * 71) % 256
    arr[..., 3] = 255
    return arr


def pattern_array_cutout(seed: int, width: int = 16, height: int = 16) -> np.ndarray:
    arr = pattern_array(seed, width, height)
    yy, xx = np.mgrid[0:height, 0:width]
    arr[((xx + yy + seed) % 5) == 0, 3] = 0
    # Partial alpha is opaque for filtering/boundary purposes.
    arr[height // 2, width // 2, 3] = 128
    return arr


def pattern_image(seed: int, width: int = 16, height: int = 16) -> Image.Image:
    return Image.fromarray(pattern_array(seed, width, height), "RGBA")


def pattern_cutout_image(seed: int = 3, width: int = 16, height: int = 16) -> Image.Image:
    return Image.fromarray(pattern_array_cutout(seed, width, height), "RGBA")


def animated_image(width: int = 8, frames: int = 3, seed: int = 4) -> Image.Image:
    arr = np.zeros((width * frames, width, 4), dtype=np.uint8)
    yy, xx = np.mgrid[0:width, 0:width]
    for frame in range(frames):
        block = arr[frame * width : (frame + 1) * width]
        if frame % 3 == 0:
            block[..., 0] = (xx * 31 + frame * 17) % 256
            block[..., 1] = (yy * 29 + frame * 11) % 256
            block[..., 2] = ((xx + yy) * 13 + seed * 7) % 256
        elif frame % 3 == 1:
            block[..., 0] = ((xx + yy + frame) % 2) * 220 + 20
            block[..., 1] = (yy * 23 + 40) % 256
            block[..., 2] = (xx * 19 + 70) % 256
        else:
            block[..., 0] = (xx * 9 + yy * 27 + 15) % 256
            block[..., 1] = (xx * 11 + yy * 7 + 90) % 256
            block[..., 2] = (xx * 3 + yy * 17 + 160) % 256
        block[..., 3] = 255
        # A cutout pattern in the last frame exercises per-frame cutout safety.
        block[((xx + yy + frame) % 7) == 0, 3] = 0
    return Image.fromarray(arr, "RGBA")


def sidecar_arrays(result: analyzer.MapResult, width: int, height: int) -> tuple[np.ndarray, np.ndarray]:
    specular = np.frombuffer(result.specular, dtype=np.uint8).reshape(height, width, 4)
    normal = np.frombuffer(result.normal, dtype=np.uint8).reshape(height, width, 4)
    return specular, normal


def base_fixture_images() -> dict[str, Image.Image]:
    return {
        "stone": pattern_image(1),
        "oak_planks": pattern_image(2).convert("RGB"),
        "leaves": pattern_cutout_image(3),
        "water_still": animated_image(8, 3, 4),
    }


FIXTURE_MAPPING = {
    "stone": "stone_rough",
    "oak_planks": "wood_planks",
    "leaves": "foliage",
    "water_still": "water",
}

VANILLA_ATLAS_BYTES = (
    b'{"sources":[{"type":"minecraft:directory","source":"block","prefix":"block/"}]}\n'
)
VANILLA_ATLAS_ENTRY = "assets/minecraft/atlases/blocks.json"


def write_synthetic_jar(
    path: Path,
    block_images: dict[str, Image.Image],
    *,
    decoys: bool = True,
    atlas_bytes: bytes | None = VANILLA_ATLAS_BYTES,
    extra_assets: dict[str, bytes] | None = None,
) -> dict[str, bytes]:
    """Write a tiny jar and return the exact expected vanilla asset bytes."""
    payload: dict[str, bytes] = {}
    for name, image in block_images.items():
        payload[f"{BLOCK_TEXTURE_PREFIX}{name}.png"] = png_bytes(image)
    if atlas_bytes is not None:
        payload[VANILLA_ATLAS_ENTRY] = atlas_bytes
    if extra_assets:
        payload.update(extra_assets)
    if decoys:
        payload["assets/minecraft/textures/item/apple.png"] = png_bytes(
            Image.new("RGBA", (8, 8), (200, 30, 40, 255))
        )
        payload["assets/.mcassetsroot"] = b""
        payload["assets/othermod/textures/entity/thing.png"] = png_bytes(
            Image.new("RGBA", (8, 8), (20, 140, 180, 255))
        )
        payload["assets/othermod/sounds/beep.ogg"] = b"OggS\x00synthetic"
        payload["assets/minecraft/textures/block/nested/thing.png"] = png_bytes(
            Image.new("RGBA", (4, 4), (50, 60, 70, 255))
        )
        payload["assets/minecraft/textures/block/readme.txt"] = b"not a block PNG\n"
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("assets/minecraft/textures/block/", b"")  # directory entry
        for name in sorted(payload):
            archive.writestr(name, payload[name])
        # Non-assets entries must never leak into the resource pack.
        archive.writestr("com/example/Foo.class", b"\xca\xfe\xba\xbe\x00\x00\x00\x34")
        archive.writestr("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n")
    return payload


def cache_payload(mapping: dict[str, str], **overrides: object) -> dict:
    payload: dict = {
        "schema": 1,
        "model": "fixture-model",
        "prompt_version": AI_PROMPT_VERSION,
        "generated_at": "2026-12-21T00:00:00Z",
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0, "requests": 0},
        "source": {"minecraft_version": "26.4", "jar_sha256": "fixture", "block_png_count": len(mapping)},
        "textures": {
            name: {"profile": profile_id, "confidence": 0.9, "reason": "synthetic fixture"}
            for name, profile_id in mapping.items()
        },
    }
    payload.update(overrides)
    return payload


def write_json(path: Path, payload: object) -> None:
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


class TemporaryDirectoryTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="pbr-core-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)


# ---------------------------------------------------------------------------
# Analyzer tests
# ---------------------------------------------------------------------------


class AnalyzerTests(unittest.TestCase):
    def test_result_layout_stats_types_and_channel_contract(self) -> None:
        image = pattern_image(5, 8, 8)
        material = PROFILES["stone_rough"]
        result = analyze_texture(image, material)
        self.assertIsInstance(result, analyzer.MapResult)
        self.assertEqual(result.profile, "stone_rough")
        self.assertEqual(result.frames, 1)
        self.assertEqual(len(result.specular), 8 * 8 * 4)
        self.assertEqual(len(result.normal), 8 * 8 * 4)
        specular, normal = sidecar_arrays(result, 8, 8)

        for key in REQUIRED_STATS:
            self.assertIn(key, result.stats)
            self.assertIsInstance(result.stats[key], (int, float))
            self.assertNotIsInstance(result.stats[key], bool)
        json.dumps(result.stats)
        self.assertGreater(result.stats["normal_mean_abs_xy"], 0.0)
        self.assertGreater(len(np.unique(normal[..., 0])), 1)
        self.assertGreater(len(np.unique(normal[..., 1])), 1)
        self.assertGreater(len(np.unique(normal[..., 3])), 1)
        self.assertGreater(len(np.unique(specular[..., 0])), 1)
        self.assertTrue(np.all((specular[..., 0] <= 204)))  # inverse of LabPBR roughness >= 0.04
        self.assertTrue(np.all(specular[..., 1] == dielectric_f0_to_green(material.f0)))
        self.assertTrue(np.all(specular[..., 2] == material_blue(material.porosity, material.sss)))
        self.assertTrue(np.all(specular[..., 3] == 0))
        self.assertTrue(np.all(normal[..., 2] <= 255))
        nx = (normal[..., 0].astype(np.float64) - 128.0) / 127.0
        ny = (normal[..., 1].astype(np.float64) - 128.0) / 127.0
        self.assertTrue(np.all(nx * nx + ny * ny <= 1.03))
        self.assertEqual(result.stats["opaque_fraction"], 1.0)
        self.assertEqual(result.stats["metal_fraction"], 0.0)
        self.assertEqual(result.stats["emissive_texels"], 0)
        self.assertEqual(result.stats["emissive_max"], 0)
        self.assertGreaterEqual(result.stats["ao_min"], 0)
        self.assertLessEqual(result.stats["ao_mean"], 255.0)
        self.assertGreaterEqual(result.stats["roughness_min"], 0.04)
        self.assertLessEqual(result.stats["roughness_max"], 1.0)

    def test_stats_match_emitted_maps(self) -> None:
        width, height = 12, 12
        material = dataclasses.replace(PROFILES["grass"], emission_mode="all", emissive_strength=0.5)
        result = analyze_texture(pattern_cutout_image(7, width, height), material)
        specular, normal = sidecar_arrays(result, width, height)
        opaque = np.frombuffer(pattern_array_cutout(7, width, height)[..., 3].tobytes(), np.uint8) > 0
        red = specular[..., 0].astype(np.float64)
        roughness = np.clip((1.0 - red / 255.0) ** 2, 0.04, 1.0)
        expected = {
            "roughness_mean": round(float(roughness.mean()), 6),
            "roughness_min": round(float(roughness.min()), 6),
            "roughness_max": round(float(roughness.max()), 6),
            "metal_fraction": round(float((specular[..., 1] >= 230).mean()), 6),
            "emissive_texels": int((specular[..., 3] > 0).sum()),
            "emissive_max": int(specular[..., 3].max()),
            "normal_mean_abs_xy": round(
                float(
                    0.5
                    * (
                        np.abs(normal[..., 0].astype(np.float64) - 128.0).mean()
                        + np.abs(normal[..., 1].astype(np.float64) - 128.0).mean()
                    )
                ),
                6,
            ),
            "height_mean": round(float(normal[..., 3].mean()), 6),
            "ao_mean": round(float(normal[..., 2].mean()), 6),
            "opaque_fraction": round(float(opaque.mean()), 6),
        }
        for key, value in expected.items():
            self.assertEqual(result.stats[key], value, key)
        self.assertGreater(result.stats["emissive_texels"], 0)
        self.assertLess(result.stats["emissive_max"], 255)

    def test_uniform_and_all_cutout_are_neutral_without_nan(self) -> None:
        uniform = Image.new("RGBA", (8, 8), (128, 128, 128, 255))
        result = analyze_texture(uniform, PROFILES["stone_rough"])
        specular, normal = sidecar_arrays(result, 8, 8)
        self.assertTrue(np.all(normal[..., 0] == 128))
        self.assertTrue(np.all(normal[..., 1] == 128))
        self.assertTrue(np.all(normal[..., 2] == 255))
        self.assertTrue(np.all(normal[..., 3] == 128))
        self.assertEqual(len(np.unique(specular[..., 0])), 1)
        self.assertAlmostEqual(
            smoothness_to_roughness(int(specular[0, 0, 0])), PROFILES["stone_rough"].base_roughness, delta=0.01
        )

        empty = Image.new("RGBA", (8, 8), (255, 0, 255, 0))
        empty_result = analyze_texture(empty, PROFILES["emitter_bright"])
        empty_spec, empty_norm = sidecar_arrays(empty_result, 8, 8)
        self.assertTrue(np.all(empty_spec == np.asarray(CUTOUT_SPECULAR, dtype=np.uint8)))
        self.assertTrue(np.all(empty_norm == np.asarray(CUTOUT_NORMAL, dtype=np.uint8)))
        self.assertEqual(empty_result.stats["opaque_fraction"], 0.0)
        self.assertEqual(empty_result.stats["emissive_texels"], 0)
        self.assertEqual(empty_result.stats["metal_fraction"], 0.0)

    def test_cutout_neutral_and_cutout_rgb_never_influences_opaque_texels(self) -> None:
        arr = pattern_array_cutout(11, 12, 10)
        original = Image.fromarray(arr, "RGBA")
        mutated_arr = arr.copy()
        cut = arr[..., 3] == 0
        # Wild cutout RGB values would produce huge slopes/roughness if leaked.
        mutated_arr[..., 0][cut] = 255
        mutated_arr[..., 1][cut] = 0
        mutated_arr[..., 2][cut] = 255
        mutated = Image.fromarray(mutated_arr, "RGBA")
        for material in (
            PROFILES["stone_rough"],
            PROFILES["metal_copper"],
            PROFILES["emitter_glow"],
            PROFILES["sculk"],
            PROFILES["redstone"],
        ):
            first = analyze_texture(original, material)
            second = analyze_texture(mutated, material)
            self.assertEqual(first.profile, material.id)
            self.assertEqual(first.specular, second.specular, material.id)
            self.assertEqual(first.normal, second.normal, material.id)
            self.assertEqual(first.stats, second.stats, material.id)
            specular, normal = sidecar_arrays(first, 12, 10)
            cut_positions = cut
            self.assertTrue(np.all(specular[cut_positions] == np.asarray(CUTOUT_SPECULAR, dtype=np.uint8)))
            self.assertTrue(np.all(normal[cut_positions] == np.asarray(CUTOUT_NORMAL, dtype=np.uint8)))
            # Cutout neighbours are not all forced flat: opaque edges have relief.
            opaque_normal = normal[~cut]
            self.assertTrue(np.any(opaque_normal[:, 0] != 128) or np.any(opaque_normal[:, 1] != 128))

    def test_partial_alpha_is_opaque_and_metal_only_on_opaque_texels(self) -> None:
        arr = pattern_array(13, 8, 8)
        arr[0, 0, 3] = 0
        arr[3, 4, 3] = 1  # partial alpha: must behave exactly as opaque for boundaries
        arr[4, 4, 3] = 127
        result = analyze_texture(Image.fromarray(arr, "RGBA"), PROFILES["metal_iron"])
        specular, normal = sidecar_arrays(result, 8, 8)
        opaque = arr[..., 3] > 0
        self.assertTrue(np.all(specular[..., 1][opaque] == 230))
        self.assertTrue(np.all(specular[..., 1][~opaque] == 128))
        self.assertTrue(np.all(specular[~opaque, 3] == 0))
        self.assertEqual(normal[0, 0, 0], 128)
        self.assertEqual(normal[0, 0, 1], 128)
        self.assertEqual(normal[0, 0, 2], 255)
        self.assertEqual(normal[0, 0, 3], 0)
        self.assertEqual(result.stats["opaque_fraction"], round(float(opaque.mean()), 6))
        self.assertEqual(result.stats["metal_fraction"], round(float(opaque.mean()), 6))
        self.assertEqual(result.stats["metal_texels"], int(opaque.sum()))

    def test_directx_y_down_normal_direction_and_strength(self) -> None:
        width, height = 16, 16
        ramp = np.zeros((height, width, 4), dtype=np.uint8)
        ramp[..., 3] = 255
        ramp[..., 0] = ramp[..., 1] = ramp[..., 2] = np.linspace(10, 245, width, dtype=np.uint8)[None, :]
        horizontal = analyze_texture(Image.fromarray(ramp, "RGBA"), PROFILES["stone_rough"])
        _, hnorm = sidecar_arrays(horizontal, width, height)
        center_x = hnorm[4:12, 4:12]
        self.assertTrue(np.all(center_x[..., 0] < 128), "height rising to the right must encode normal X < 0 (R < 128)")
        self.assertTrue(np.all(center_x[..., 1] == 128))

        ramp_y = ramp.transpose(1, 0, 2).copy()
        vertical = analyze_texture(Image.fromarray(ramp_y, "RGBA"), PROFILES["stone_rough"])
        _, vnorm = sidecar_arrays(vertical, width, height)
        center_y = vnorm[4:12, 4:12]
        self.assertTrue(
            np.all(center_y[..., 1] < 128),
            "height rising towards image bottom (+v) must encode DirectX normal Y < 0 (G < 128)",
        )
        self.assertTrue(np.all(center_y[..., 0] == 128))
        nx = (center_x[..., 0].astype(np.float64) - 128.0) / 127.0
        ny = (center_x[..., 1].astype(np.float64) - 128.0) / 127.0
        self.assertTrue(np.all(nx * nx + ny * ny <= 1.03))

        # Stronger profile gain => larger mean XY emboss on the same pixels.
        smooth = analyze_texture(pattern_image(19, 16, 16), PROFILES["stone_smooth"])
        rough = analyze_texture(pattern_image(19, 16, 16), PROFILES["stone_rough"])
        self.assertGreater(rough.stats["normal_mean_abs_xy"], smooth.stats["normal_mean_abs_xy"])

    def test_wrap_around_shift_equivariance_and_nyquist_relief(self) -> None:
        arr = pattern_array(23, 9, 9)
        material = PROFILES["masonry"]
        original = analyze_texture(Image.fromarray(arr, "RGBA"), material)
        shift = (2, -3)  # (rows, cols), non-zero in both axes and wrapping
        shifted_arr = np.roll(arr, shift=shift, axis=(0, 1))
        shifted = analyze_texture(Image.fromarray(shifted_arr, "RGBA"), material)
        ospec, onorm = sidecar_arrays(original, 9, 9)
        sspec, snorm = sidecar_arrays(shifted, 9, 9)
        np.testing.assert_array_equal(sspec, np.roll(ospec, shift=shift, axis=(0, 1)))
        np.testing.assert_array_equal(snorm, np.roll(onorm, shift=shift, axis=(0, 1)))
        self.assertEqual(original.stats, shifted.stats)

        # A 1-texel checkerboard is the periodic Nyquist extreme; central
        # differences cancel, so the fallback must still yield visible relief.
        checker = np.zeros((4, 4, 4), dtype=np.uint8)
        checker[..., 3] = 255
        for y in range(4):
            for x in range(4):
                checker[y, x, :3] = 255 if (x + y) % 2 == 0 else 0
        result = analyze_texture(Image.fromarray(checker, "RGBA"), PROFILES["stone_rough"])
        _, cnorm = sidecar_arrays(result, 4, 4)
        self.assertGreater(result.stats["normal_mean_abs_xy"], 10.0)
        self.assertTrue(np.any(cnorm[..., 0] != 128))
        self.assertTrue(np.any(cnorm[..., 1] != 128))

    def test_roughness_ao_and_height_have_variation_but_conservative_bounds(self) -> None:
        image = pattern_image(29, 16, 16)
        material = PROFILES["stone_rough"]
        result = analyze_texture(image, material)
        specular, normal = sidecar_arrays(result, 16, 16)
        self.assertGreater(len(np.unique(specular[..., 0])), 2)
        self.assertGreater(len(np.unique(normal[..., 3])), 2)
        self.assertLessEqual(int(specular[..., 0].max()), 204)
        self.assertTrue(np.all(normal[..., 2] <= 255))
        self.assertLess(int(normal[..., 2].min()), 255)
        self.assertEqual(int(normal[..., 2].max()), 255)
        self.assertGreaterEqual(int(normal[..., 3].min()), 0)
        self.assertEqual(int(normal[..., 3].max()), 255)
        # Roughness variation is small around the profile prior, not a re-roll.
        decoded = np.array(
            [smoothness_to_roughness(int(v)) for v in np.unique(specular[..., 0])]
        )
        self.assertLess(decoded.max() - decoded.min(), 0.30)
        self.assertAlmostEqual(float(decoded.mean()), material.base_roughness, delta=0.12)

        # Height channel is normalized over opaque texels and full-range here.
        self.assertEqual(result.stats["height_min"], 0)
        self.assertEqual(result.stats["height_max"], 255)

    def test_roughness_priors_across_gloss_classes(self) -> None:
        image = pattern_image(31, 12, 12)
        means = {}
        for pid in ("stone_rough", "stone_smooth", "wood_planks", "metal_iron", "metal_gold", "glass", "ice", "water"):
            material = PROFILES[pid]
            result = analyze_texture(image, material)
            specular, _ = sidecar_arrays(result, 12, 12)
            red = specular[..., 0].astype(np.float64)
            decoded = np.clip((1.0 - red / 255.0) ** 2, 0.04, 1.0)
            self.assertTrue(np.all((decoded >= 0.04) & (decoded <= 1.0)), pid)
            self.assertAlmostEqual(float(decoded.mean()), material.base_roughness, delta=0.12, msg=pid)
            self.assertTrue(np.all(red <= 204), pid)
            means[pid] = float(decoded.mean())
        self.assertGreater(means["stone_rough"], means["glass"] + 0.5)
        self.assertGreater(means["stone_rough"], means["metal_iron"] + 0.3)
        self.assertGreater(means["wood_planks"], means["metal_gold"] + 0.2)

    def test_metal_profiles_set_predefined_ids_and_cutout_is_not_metal(self) -> None:
        material_ids = (
            ("metal_iron", 230),
            ("metal_gold", 231),
            ("metal_rough", 255),
        )
        image = pattern_cutout_image(37, 10, 10)
        cutout = pattern_array_cutout(37, 10, 10)
        arr_alpha = cutout[..., 3] > 0
        for pid, metal_id in material_ids:
            result = analyze_texture(image, PROFILES[pid])
            specular, _ = sidecar_arrays(result, 10, 10)
            self.assertTrue(np.all(specular[..., 1][arr_alpha] == metal_id), pid)
            self.assertTrue(np.all(specular[..., 1][~arr_alpha] == 128), pid)
            self.assertAlmostEqual(result.stats["metal_fraction"], result.stats["opaque_fraction"], places=6)

        # The rail profile uses the mixed rail_steel mask: only cool/neutral
        # grey opaque pixels are iron; warm ties/accents stay dielectric and
        # cutout texels stay neutral.
        rail = PROFILES["rail"]
        rail_result = analyze_texture(image, rail)
        rail_specular, _ = sidecar_arrays(rail_result, 10, 10)
        rgb = cutout[..., :3].astype(np.float64) / 255.0
        brightest = rgb.max(axis=-1)
        darkest = rgb.min(axis=-1)
        saturation = np.where(
            brightest > 0.0, (brightest - darkest) / np.maximum(brightest, 1e-12), 0.0
        )
        rail_steel = arr_alpha & (saturation < 0.18) & (brightest > 0.30)
        self.assertTrue(bool(np.any(rail_steel)))
        self.assertTrue(bool(np.any(arr_alpha & ~rail_steel)))
        self.assertTrue(np.all(rail_specular[..., 1][rail_steel] == 230))
        self.assertTrue(
            np.all(
                rail_specular[..., 1][arr_alpha & ~rail_steel]
                == dielectric_f0_to_green(rail.f0)
            )
        )
        self.assertTrue(np.all(rail_specular[..., 1][~arr_alpha] == 128))

    def test_copper_bright_orange_is_metal_and_green_patina_is_dielectric(self) -> None:
        arr = np.zeros((6, 8, 4), dtype=np.uint8)
        arr[..., 3] = 255
        arr[:, :4, :3] = (220, 125, 70)  # bright saturated warm copper
        arr[:, 4:, :3] = (80, 160, 130)  # green patina
        arr[0, 1, 3] = 0
        arr[2, 5, :3] = (95, 80, 65)  # desaturated brown patina, still dielectric
        material = PROFILES["metal_copper"]
        result = analyze_texture(Image.fromarray(arr, "RGBA"), material)
        specular, _ = sidecar_arrays(result, 8, 6)
        opaque = arr[..., 3] > 0
        metal_id = 234
        self.assertTrue(np.all(specular[:, :4, 1][opaque[:, :4]] == metal_id))
        self.assertTrue(np.all(specular[:, 4:, 1][opaque[:, 4:]] == dielectric_f0_to_green(material.f0)))
        self.assertEqual(specular[2, 5, 1], dielectric_f0_to_green(material.f0))
        self.assertEqual(specular[0, 1, 1], 128)
        self.assertEqual(specular[0, 1, 3], 0)
        rough = np.clip((1.0 - specular[..., 0].astype(np.float64) / 255.0) ** 2, 0.04, 1.0)
        self.assertAlmostEqual(float(rough[:, :4][opaque[:, :4]].mean()), material.base_roughness, delta=0.12)
        patina_mask = opaque & (specular[..., 1] < 230)
        self.assertAlmostEqual(float(rough[patina_mask].mean()), material.patina_roughness, delta=0.12)
        self.assertGreater(result.stats["metal_fraction"], 0.3)
        self.assertLess(result.stats["metal_fraction"], 0.8)

    def test_material_blue_porosity_sss_wins_and_cutout_is_zero(self) -> None:
        image = pattern_cutout_image(41, 8, 8)
        opaque = pattern_array_cutout(41, 8, 8)[..., 3] > 0
        cases = (
            (PROFILES["stone_rough"], material_blue(PROFILES["stone_rough"].porosity, 0.0)),
            (PROFILES["grass"], material_blue(PROFILES["grass"].porosity, PROFILES["grass"].sss)),
            (dataclasses.replace(PROFILES["stone_rough"], porosity=0.9, sss=0.0), porosity_to_blue(0.9)),
            (dataclasses.replace(PROFILES["stone_rough"], porosity=0.9, sss=0.5), sss_to_blue(0.5)),
        )
        for material, expected in cases:
            result = analyze_texture(image, material)
            specular, _ = sidecar_arrays(result, 8, 8)
            self.assertTrue(np.all(specular[..., 2][opaque] == expected), material.id)
            self.assertTrue(np.all(specular[..., 2][~opaque] == 0), material.id)
        self.assertGreater(sss_to_blue(0.5), 64)
        self.assertLessEqual(sss_to_blue(1.0), 255)

    def test_emission_modes_all_bright_red_cyan_none(self) -> None:
        transparent = Image.new("RGBA", (1, 1), (255, 255, 255, 0))
        self.assertEqual(
            analyze_texture(transparent, PROFILES["emitter_bright"]).stats["emissive_texels"], 0
        )

        # none
        none = analyze_texture(pattern_image(43, 8, 8), PROFILES["stone_rough"])
        nspec, _ = sidecar_arrays(none, 8, 8)
        self.assertTrue(np.all(nspec[..., 3] == 0))

        # all: brightness-weighted, strictly >0 on every opaque texel, never 255.
        all_arr = np.zeros((4, 4, 4), dtype=np.uint8)
        all_arr[..., 3] = 255
        all_arr[:, :2, :3] = 8
        all_arr[:, 2:, :3] = 255
        all_arr[0, 0, 3] = 0
        all_material = dataclasses.replace(PROFILES["emitter_bright"], emissive_strength=1.0)
        all_result = analyze_texture(Image.fromarray(all_arr, "RGBA"), all_material)
        all_spec, _ = sidecar_arrays(all_result, 4, 4)
        self.assertEqual(int(all_spec[0, 0, 3]), 0)
        self.assertTrue(np.all(all_spec[..., 3][all_arr[..., 3] > 0] > 0))
        self.assertGreater(int(all_spec[2, 3, 3]), int(all_spec[2, 1, 3]))
        self.assertEqual(int(all_spec[..., 3].max()), 254)
        self.assertEqual(all_result.stats["emissive_max"], 254)
        self.assertEqual(all_result.stats["emissive_texels"], int((all_spec[..., 3] > 0).sum()))

        # bright: dark is zero, bright+colored highlights emit; uniform dark stays dark.
        bright_arr = np.zeros((5, 6, 4), dtype=np.uint8)
        bright_arr[..., 3] = 255
        bright_arr[..., :3] = 20
        bright_arr[1, 1, :3] = (250, 250, 250)
        bright_arr[2, 4, :3] = (130, 30, 220)
        bright_arr[0, 0, 3] = 0
        bright_result = analyze_texture(Image.fromarray(bright_arr, "RGBA"), PROFILES["emitter_glow"])
        bright_spec, _ = sidecar_arrays(bright_result, 6, 5)
        self.assertGreater(int(bright_spec[1, 1, 3]), 100)
        self.assertGreater(int(bright_spec[2, 4, 3]), 0)
        self.assertEqual(int(bright_spec[3, 3, 3]), 0)
        self.assertEqual(int(bright_spec[0, 0, 3]), 0)
        dark_arr = bright_arr.copy()
        dark_arr[1, 1, :3] = 35
        dark_arr[2, 4, :3] = (30, 20, 40)
        dark_result = analyze_texture(Image.fromarray(dark_arr, "RGBA"), PROFILES["emitter_glow"])
        self.assertEqual(dark_result.stats["emissive_texels"], 0)

        # red: bright red emits, unrelated dark/green/dark-red pixels do not.
        red_arr = np.zeros((4, 5, 4), dtype=np.uint8)
        red_arr[..., 3] = 255
        red_arr[..., :3] = (20, 80, 20)
        red_arr[1, 1, :3] = (245, 20, 20)
        red_arr[1, 3, :3] = (40, 0, 0)
        red_arr[0, 0, 3] = 0
        red_result = analyze_texture(Image.fromarray(red_arr, "RGBA"), PROFILES["redstone"])
        red_spec, _ = sidecar_arrays(red_result, 5, 4)
        self.assertGreater(int(red_spec[1, 1, 3]), 100)
        self.assertEqual(int(red_spec[1, 3, 3]), 0)
        self.assertEqual(int(red_spec[2, 3, 3]), 0)
        self.assertEqual(int(red_spec[0, 0, 3]), 0)
        # Runtime-tinted greyscale redstone dust fallback: bright neutral emits.
        dust = np.zeros((2, 4, 4), dtype=np.uint8)
        dust[..., 3] = 0
        dust[..., :3] = 30
        dust[:, 1:3, 3] = 255
        dust[:, 1:3, :3] = 235
        dust[1, 0, 3] = 255
        dust_result = analyze_texture(Image.fromarray(dust, "RGBA"), PROFILES["redstone"])
        dust_spec, _ = sidecar_arrays(dust_result, 4, 2)
        self.assertGreater(int(dust_spec[0, 1, 3]), 100)
        self.assertEqual(int(dust_spec[0, 0, 3]), 0)
        self.assertEqual(int(dust_spec[1, 0, 3]), 0)
        opaque_white = np.full((2, 4, 4), 255, dtype=np.uint8)
        opaque_white[..., :3] = 240
        opaque_white_result = analyze_texture(Image.fromarray(opaque_white, "RGBA"), PROFILES["redstone"])
        self.assertEqual(opaque_white_result.stats["emissive_texels"], 0)

        # cyan: bright cyan motes emit, dark teal and non-cyan stay zero when cyan exists.
        cyan_arr = np.zeros((5, 5, 4), dtype=np.uint8)
        cyan_arr[..., 3] = 255
        cyan_arr[..., :3] = (8, 30, 35)
        cyan_arr[1, 1, :3] = (20, 220, 230)
        cyan_arr[2, 3, :3] = (240, 240, 240)  # non-cyan bright: no fallback because cyan exists
        cyan_arr[0, 0, 3] = 0
        cyan_result = analyze_texture(Image.fromarray(cyan_arr, "RGBA"), PROFILES["sculk"])
        cyan_spec, _ = sidecar_arrays(cyan_result, 5, 5)
        self.assertGreater(int(cyan_spec[1, 1, 3]), 100)
        self.assertEqual(int(cyan_spec[2, 3, 3]), 0)
        self.assertEqual(int(cyan_spec[3, 3, 3]), 0)
        self.assertEqual(int(cyan_spec[0, 0, 3]), 0)
        # Pale no-cyan fallback (sculk_shrieker_top-like): relative highlights emit.
        pale = np.zeros((2, 4, 4), dtype=np.uint8)
        pale[..., 3] = 255
        pale[..., 0] = 200
        pale[..., 1] = 210
        pale[..., 2] = 190
        pale[0, 0, :3] = (235, 240, 225)
        pale_result = analyze_texture(Image.fromarray(pale, "RGBA"), PROFILES["sculk"])
        pale_spec, _ = sidecar_arrays(pale_result, 4, 2)
        self.assertGreater(int(pale_spec[0, 0, 3]), 0)
        self.assertLess(pale_result.stats["emissive_max"], 255)
        dark_with_white = cyan_arr.copy()
        dark_with_white[1, 1, :3] = (240, 240, 240)
        dark_with_white[2, 3, :3] = (8, 30, 35)
        dark_with_white_result = analyze_texture(
            Image.fromarray(dark_with_white, "RGBA"), PROFILES["sculk"]
        )
        self.assertEqual(dark_with_white_result.stats["emissive_texels"], 0)

    def test_animated_strip_preserves_full_height_and_frames_are_independent(self) -> None:
        width, frames = 8, 3
        height = width * frames
        strip_image = animated_image(width, frames, 4)
        material = PROFILES["stone_rough"]
        result = analyze_texture(strip_image, material)
        self.assertEqual(result.frames, frames)
        self.assertEqual(len(result.specular), width * height * 4)
        self.assertEqual(len(result.normal), width * height * 4)
        spec_strip = np.frombuffer(result.specular, dtype=np.uint8).reshape(height, width, 4)
        norm_strip = np.frombuffer(result.normal, dtype=np.uint8).reshape(height, width, 4)
        for index in range(frames):
            frame_image = strip_image.crop((0, index * width, width, (index + 1) * width))
            separate = analyze_texture(frame_image, material)
            sep_spec, sep_norm = sidecar_arrays(separate, width, width)
            np.testing.assert_array_equal(spec_strip[index * width : (index + 1) * width], sep_spec)
            np.testing.assert_array_equal(norm_strip[index * width : (index + 1) * width], sep_norm)

        # Changing only the middle frame leaves the first and third frames exact.
        arr = np.asarray(strip_image).copy()
        arr[width : 2 * width, :, :3] = 255 - arr[width : 2 * width, :, :3]
        changed = analyze_texture(Image.fromarray(arr, "RGBA"), material)
        changed_spec = np.frombuffer(changed.specular, dtype=np.uint8).reshape(height, width, 4)
        changed_norm = np.frombuffer(changed.normal, dtype=np.uint8).reshape(height, width, 4)
        np.testing.assert_array_equal(changed_spec[:width], spec_strip[:width])
        np.testing.assert_array_equal(changed_norm[:width], norm_strip[:width])
        np.testing.assert_array_equal(changed_spec[2 * width :], spec_strip[2 * width :])
        np.testing.assert_array_equal(changed_norm[2 * width :], norm_strip[2 * width :])
        self.assertNotEqual(changed_spec[width : 2 * width].tobytes(), spec_strip[width : 2 * width].tobytes())

        # Non-divisible and wide images are single tiles, preserving all bytes.
        for size in ((8, 12), (16, 8)):
            tile = pattern_image(47, *size)
            tile_result = analyze_texture(tile, PROFILES["stone_smooth"])
            self.assertEqual(tile_result.frames, 1)
            self.assertEqual(len(tile_result.specular), size[0] * size[1] * 4)
            self.assertEqual(len(tile_result.normal), size[0] * size[1] * 4)

    def test_invalid_profile_or_image_is_rejected(self) -> None:
        image = pattern_image(51, 4, 4)
        bad = dataclasses.replace(PROFILES["stone_rough"], metal="unobtainium")
        with self.assertRaises(AnalyzerError):
            analyze_texture(image, bad)
        bad_mode = dataclasses.replace(PROFILES["stone_rough"], emission_mode="strobe")
        with self.assertRaises(AnalyzerError):
            analyze_texture(image, bad_mode)
        with self.assertRaises(AnalyzerError):
            analyze_texture("not a PIL image", PROFILES["stone_rough"])  # type: ignore[arg-type]


# ---------------------------------------------------------------------------
# Optimizer tests
# ---------------------------------------------------------------------------


class OptimizerTests(TemporaryDirectoryTestCase):
    def test_encode_rgba_png_exact_roundtrip_and_determinism(self) -> None:
        width, height = 16, 16
        raw = bytes((i * 37 + 11) % 256 for i in range(width * height * 4))
        first = encode_rgba_png(raw, width, height)
        second = encode_rgba_png(raw, width, height)
        self.assertEqual(first, second)
        self.assertTrue(first.startswith(b"\x89PNG\r\n\x1a\n"))
        with Image.open(io.BytesIO(first)) as decoded:
            decoded.load()
            self.assertEqual(decoded.format, "PNG")
            self.assertEqual(decoded.mode, "RGBA")
            self.assertEqual(decoded.size, (width, height))
            self.assertEqual(decoded.tobytes(), raw)
        with self.assertRaises(OptimizerError):
            encode_rgba_png(raw[:-1], width, height)
        with self.assertRaises(OptimizerError):
            encode_rgba_png(raw + b"x", width, height)
        with self.assertRaises(OptimizerError):
            encode_rgba_png(raw, 0, height)
        with self.assertRaises(OptimizerError):
            encode_rgba_png(raw, True, height)  # type: ignore[arg-type]
        with self.assertRaises(OptimizerError):
            encode_rgba_png("not bytes", width, height)  # type: ignore[arg-type]

    def test_rgba_all_channel_values_survive_exactly(self) -> None:
        raw = bytes(range(256)) * 4  # 16x16 with every byte value in every channel
        png = encode_rgba_png(raw, 16, 16)
        with Image.open(io.BytesIO(png)) as decoded:
            decoded.load()
            self.assertEqual(decoded.tobytes(), raw)

    def test_deterministic_zip_order_metadata_and_method_choice(self) -> None:
        random_data = b"".join(hashlib.sha256(f"entry-{i}".encode()).digest() for i in range(64))
        text_data = (b"deterministic text entry " * 200) + b"\n"
        entries = [("z/text.txt", text_data), ("a/random.bin", random_data), ("m/empty", b"")]
        first = deterministic_zip(entries)
        second = deterministic_zip(reversed(entries))
        self.assertEqual(first, second)
        self.assertEqual(optimizer.choose_zip_method(random_data), zipfile.ZIP_STORED)
        self.assertEqual(optimizer.choose_zip_method(text_data), zipfile.ZIP_DEFLATED)
        self.assertEqual(optimizer.choose_zip_method(b""), zipfile.ZIP_STORED)

        with zipfile.ZipFile(io.BytesIO(first)) as archive:
            self.assertIsNone(archive.testzip())
            self.assertEqual(archive.comment, b"")
            infos = archive.infolist()
            self.assertEqual([info.filename for info in infos], sorted(name for name, _ in entries))
            self.assertEqual([info.filename for info in infos], ["a/random.bin", "m/empty", "z/text.txt"])
            for info in infos:
                self.assertEqual(info.date_time, optimizer.ZIP_DATE_TIME)
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual(info.external_attr, 0o100644 << 16)
                self.assertEqual(info.create_system, 3)
                self.assertEqual(info.comment, b"")
                self.assertEqual(info.extra, b"")
                self.assertEqual(info.flag_bits, 0)
                data = archive.read(info)
                expected_method = (
                    zipfile.ZIP_DEFLATED if info.filename == "z/text.txt" else zipfile.ZIP_STORED
                )
                self.assertEqual(info.compress_type, expected_method, info.filename)
        self.assertEqual(zipfile.ZipFile(io.BytesIO(first)).read("a/random.bin"), random_data)
        self.assertEqual(zipfile.ZipFile(io.BytesIO(first)).read("z/text.txt"), text_data)

    def test_deterministic_zip_rejects_bad_names_duplicates_and_bad_payloads(self) -> None:
        for bad_name in ("", "/abs", "../up", "a/../b", "a//b", "a/", "a\\b", "a:stream", "nul\x00byte"):
            with self.assertRaises(OptimizerError, msg=bad_name):
                deterministic_zip([(bad_name, b"x")])
        with self.assertRaises(OptimizerError):
            deterministic_zip([("same", b"1"), ("same", b"2")])
        with self.assertRaises(OptimizerError):
            deterministic_zip([("name", "not bytes")])  # type: ignore[list-item]
        with self.assertRaises(OptimizerError):
            deterministic_zip([("only-name",)])  # type: ignore[list-item]

    def test_write_deterministic_zip_is_atomic_and_cleans_temp_files(self) -> None:
        target = self.tmp / "out" / "pack.zip"
        entries = [("a.txt", b"hello" * 100), ("b.bin", bytes(range(256)))]
        written = write_deterministic_zip(target, entries)
        self.assertEqual(written, target.read_bytes())
        self.assertEqual(written, deterministic_zip(entries))
        old = target.read_bytes()

        # Invalid entries fail before replacing the existing final file.
        with self.assertRaises(OptimizerError):
            write_deterministic_zip(target, [("a", b"1"), ("a", b"2")])
        self.assertEqual(target.read_bytes(), old)
        self.assertEqual(sorted(p.name for p in target.parent.iterdir()), ["pack.zip"])

        # A failure of os.replace leaves the old file intact and removes temps.
        real_replace = os.replace
        with mock.patch("tools.pbr_pack.optimizer.os.replace", side_effect=OSError("disk full")):
            with self.assertRaises(OSError):
                write_deterministic_zip(target, [("new.txt", b"new")])
        self.assertEqual(target.read_bytes(), old)
        self.assertEqual(sorted(p.name for p in target.parent.iterdir()), ["pack.zip"])
        self.assertIs(os.replace, real_replace)

    def test_sha256_hex_known_vectors(self) -> None:
        self.assertEqual(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        self.assertEqual(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        self.assertEqual(sha256_hex(memoryview(b"abc")), sha256_hex(b"abc"))


# ---------------------------------------------------------------------------
# Builder / CLI tests
# ---------------------------------------------------------------------------


class PackBuilderTests(TemporaryDirectoryTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.jar = self.tmp / "fixture-client.jar"
        self.images = base_fixture_images()
        self.payload = write_synthetic_jar(self.jar, self.images)
        self.block_names = sorted(self.images)
        self.mapping = dict(FIXTURE_MAPPING)
        self.cache = self.tmp / "fixture-cache.json"
        write_json(self.cache, cache_payload(self.mapping))
        self.icon = self.tmp / "fixture-icon.png"
        self.icon_bytes = png_bytes(Image.new("RGBA", (64, 64), (150, 40, 35, 255)), optimize=True)
        self.icon.write_bytes(self.icon_bytes)

    def build(
        self,
        *,
        name: str = "fixture-pack.zip",
        jar: Path | None = None,
        cache: Path | None = None,
        icon: Path | None = None,
        workers: int = 1,
        output: Path | None = None,
        manifest: Path | None = None,
    ) -> pack.BuildResult:
        out = output if output is not None else self.tmp / "out" / name
        manifest_path = (
            manifest
            if manifest is not None
            else self.tmp / "out" / (Path(name).stem + ".manifest.json")
        )
        return pack.build_pack(
            jar_path=jar if jar is not None else self.jar,
            ai_cache_path=cache if cache is not None else self.cache,
            output_path=out,
            manifest_path=manifest_path,
            icon_path=icon if icon is not None else self.icon,
            workers=workers,
        )

    def run_cli(self, *argv: object) -> tuple[int, str, str]:
        out = io.StringIO()
        err = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pack.main([str(arg) for arg in argv])
        return code, out.getvalue(), err.getvalue()

    @staticmethod
    def zip_entries(path: Path) -> dict[str, bytes]:
        with zipfile.ZipFile(path) as archive:
            return {info.filename: archive.read(info) for info in archive.infolist()}

    def write_entries_zip(self, path: Path, entries: dict[str, bytes]) -> None:
        path.write_bytes(deterministic_zip(entries.items()))

    def serialize_manifest(self, entries: dict[str, bytes], mutate) -> dict[str, bytes]:
        changed = dict(entries)
        manifest = json.loads(changed[MANIFEST_ENTRY].decode("utf-8"))
        mutate(manifest)
        changed[MANIFEST_ENTRY] = (
            json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
        ).encode("utf-8")
        return changed

    def test_build_contents_manifest_counts_and_byte_identical_assets(self) -> None:
        result = self.build(workers=1)
        out, manifest_path = result.zip_path, result.manifest_path
        self.assertTrue(out.is_file())
        self.assertTrue(manifest_path.is_file())
        self.assertEqual(result.zip_size_bytes, out.stat().st_size)
        self.assertEqual(result.zip_sha256, sha256_hex(out.read_bytes()))
        external_manifest_bytes = manifest_path.read_bytes()
        self.assertEqual(result.manifest_sha256, sha256_hex(external_manifest_bytes))
        self.assertGreaterEqual(result.elapsed_seconds, 0.0)

        entries = self.zip_entries(out)
        expected_names = set(self.payload)
        for name in self.block_names:
            expected_names.add(f"{RELOCATED_SIDECAR_PREFIX}{name}{SPECULAR_SUFFIX}")
            expected_names.add(f"{RELOCATED_SIDECAR_PREFIX}{name}{NORMAL_SUFFIX}")
        expected_names.update({"pack.mcmeta", "pack.png", MANIFEST_ENTRY})
        self.assertEqual(set(entries), expected_names)
        self.assertEqual(len(entries), len(expected_names))
        self.assertNotIn("com/example/Foo.class", entries)
        self.assertNotIn("META-INF/MANIFEST.MF", entries)
        self.assertNotIn(f"{BLOCK_TEXTURE_PREFIX}nested/thing_s.png", entries)
        self.assertEqual(
            [name for name in entries if name.startswith(BLOCK_TEXTURE_PREFIX) and name.endswith(("_s.png", "_n.png"))],
            [],
            "no generated sidecar may remain in the legacy textures/block tree",
        )
        for name, data in self.payload.items():
            self.assertEqual(entries[name], data, f"vanilla asset not byte-identical: {name}")
        self.assertEqual(entries[VANILLA_ATLAS_ENTRY], VANILLA_ATLAS_BYTES)
        self.assertEqual(json.loads(entries[VANILLA_ATLAS_ENTRY]), json.loads(VANILLA_ATLAS_BYTES))
        self.assertIn("assets/.mcassetsroot", entries)
        self.assertEqual(entries["assets/.mcassetsroot"], b"")
        self.assertIn("assets/othermod/sounds/beep.ogg", entries)
        self.assertEqual(entries["pack.png"], self.icon_bytes)

        meta = json.loads(entries["pack.mcmeta"].decode("utf-8"))
        self.assertEqual(meta["pack"]["pack_format"], PACK_FORMAT)
        self.assertEqual(meta["pack"]["min_format"], [104, 0])
        self.assertEqual(meta["pack"]["max_format"], [104, 0])
        self.assertEqual(meta["pack"]["description"], PACK_DESCRIPTION)
        self.assertEqual(set(meta), {"pack"})
        self.assertNotIn("filter", meta)
        self.assertEqual(
            meta,
            {
                "pack": {
                    "pack_format": PACK_FORMAT,
                    "min_format": [104, 0],
                    "max_format": [104, 0],
                    "description": PACK_DESCRIPTION,
                }
            },
        )
        self.assertEqual(entries["pack.mcmeta"], pack.pack_mcmeta_bytes())
        self.assertEqual(entries[MANIFEST_ENTRY], external_manifest_bytes)

        manifest = json.loads(external_manifest_bytes.decode("utf-8"))
        self.assertEqual(manifest["schema"], 1)
        self.assertEqual(
            manifest["pack"],
            {
                "name": PACK_NAME,
                "version": PACK_VERSION,
                "id": PACK_ID,
                "format": PACK_FORMAT,
                "min_format": [104, 0],
                "max_format": [104, 0],
                "description": PACK_DESCRIPTION,
            },
        )
        self.assertEqual(
            manifest["source_jar"],
            {
                "filename": self.jar.name,
                "sha256": sha256_hex(self.jar.read_bytes()),
                "size_bytes": self.jar.stat().st_size,
            },
        )
        ai = manifest["ai_cache"]
        self.assertFalse(Path(ai["path"]).is_absolute())
        self.assertNotIn("..", Path(ai["path"]).parts)
        self.assertNotIn("\\", ai["path"])
        self.assertEqual(ai["model"], "fixture-model")
        self.assertEqual(ai["prompt_version"], AI_PROMPT_VERSION)
        self.assertEqual(ai["mapped_textures"], len(self.block_names))
        self.assertEqual(ai["sha256"], sha256_hex(pack.canonical_ai_mapping_bytes(self.mapping)))
        self.assertEqual(
            manifest["policy"],
            {
                "vanilla_assets": "byte-identical",
                "vanilla_art": "byte-identical",
                "sidecar_layout": "relocated textures/labpbr/block (loader-preferred safe tree)",
                "pbr_standard": "LabPBR 1.3",
            },
        )
        expected_counts = {
            "vanilla_assets": len(self.payload),
            "vanilla_pngs": sum(1 for name in self.payload if name.endswith(".png")),
            "block_textures": len(self.block_names),
            "specular_maps": len(self.block_names),
            "normal_maps": len(self.block_names),
            "relocated_sidecars": 2 * len(self.block_names),
            "animated_strips": 1,
            "zip_entries": len(expected_names),
        }
        self.assertEqual(manifest["counts"], expected_counts)
        self.assertEqual(result.counts, expected_counts)
        self.assertEqual(manifest["profiles"], profile_counts(self.mapping))
        self.assertEqual(result.profiles, profile_counts(self.mapping))
        self.assertEqual(set(manifest["profiles"]), set(PROFILE_ORDER))
        self.assertEqual(sum(manifest["profiles"].values()), len(self.block_names))

        self.assertEqual(set(manifest["textures"]), set(self.block_names))
        for name, record in manifest["textures"].items():
            expected_pid = self.mapping[name]
            self.assertEqual(record["profile"], expected_pid)
            base_bytes = self.payload[f"{BLOCK_TEXTURE_PREFIX}{name}.png"]
            with Image.open(io.BytesIO(base_bytes)) as base:
                width, height = base.size
            self.assertEqual((record["width"], record["height"]), (width, height))
            self.assertEqual(record["frames"], height // width if height > width and height % width == 0 else 1)
            self.assertEqual(record["base_sha256"], sha256_hex(base_bytes))
            for kind, suffix in (("specular", SPECULAR_SUFFIX), ("normal", NORMAL_SUFFIX)):
                sidecar_bytes = entries[f"{RELOCATED_SIDECAR_PREFIX}{name}{suffix}"]
                sidecar_record = record[kind]
                self.assertEqual(sidecar_record["sha256"], sha256_hex(sidecar_bytes))
                self.assertEqual(sidecar_record["size_bytes"], len(sidecar_bytes))
                for key in REQUIRED_STATS:
                    self.assertIn(key, sidecar_record["stats"])
                with Image.open(io.BytesIO(sidecar_bytes)) as decoded:
                    decoded.load()
                    self.assertEqual(decoded.format, "PNG")
                    self.assertEqual(decoded.mode, "RGBA")
                    self.assertEqual(decoded.size, (width, height))
            self.assertEqual(record["specular"]["stats"], record["normal"]["stats"])
        self.assertEqual(
            manifest["textures"]["water_still"]["frames"], 3
        )

        # Each entry uses the smaller stored/deflated method.
        with zipfile.ZipFile(out) as archive:
            for info in archive.infolist():
                self.assertEqual(info.compress_type, optimizer.choose_zip_method(entries[info.filename]))
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual(info.external_attr, 0o100644 << 16)
                self.assertEqual(info.create_system, 3)
            self.assertIsNone(archive.testzip())
            self.assertEqual(archive.comment, b"")
            self.assertIn("pack.mcmeta", archive.namelist())
        self.assertEqual(
            next(i for i in zipfile.ZipFile(out).infolist() if i.filename == "pack.mcmeta").compress_type,
            zipfile.ZIP_DEFLATED,
        )

    def test_build_is_deterministic_across_workers_and_informational_cache_fields(self) -> None:
        first = self.build(name="a/pack.zip", workers=1)
        # Changing informational cache metadata must not alter the canonical
        # mapping digest or either output byte.
        payload = cache_payload(self.mapping)
        payload["generated_at"] = "2030-01-01T12:34:56Z"
        payload["usage"] = {"prompt_tokens": 999, "completion_tokens": 999, "total_tokens": 1998, "requests": 7}
        for entry in payload["textures"].values():
            entry["confidence"] = 0.123
            entry["reason"] = "changed informational metadata"
        write_json(self.cache, payload)
        second = self.build(name="b/pack.zip", workers=4)
        self.assertEqual(first.zip_sha256, second.zip_sha256)
        self.assertEqual(first.manifest_sha256, second.manifest_sha256)
        self.assertEqual(first.zip_path.read_bytes(), second.zip_path.read_bytes())
        self.assertEqual(first.manifest_path.read_bytes(), second.manifest_path.read_bytes())
        self.assertEqual(first.manifest["ai_cache"], second.manifest["ai_cache"])

    def test_cli_build_summary_inspect_and_verify(self) -> None:
        out = self.tmp / "cli" / "pack.zip"
        manifest = self.tmp / "cli" / "manifest.json"
        code, stdout, stderr = self.run_cli(
            "build",
            "--jar",
            self.jar,
            "--ai-cache",
            self.cache,
            "--output",
            out,
            "--manifest",
            manifest,
            "--icon",
            self.icon,
            "--workers",
            "2",
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(stderr, "")
        self.assertIn(str(out), stdout)
        self.assertIn("bytes:", stdout)
        self.assertIn("sha256:", stdout)
        self.assertIn("block_textures=4", stdout)
        self.assertIn("specular_maps=4", stdout)
        self.assertIn("normal_maps=4", stdout)
        self.assertIn("profiles:", stdout)
        self.assertIn("stone_rough=1", stdout)
        self.assertIn("elapsed:", stdout)
        self.assertTrue(out.is_file() and manifest.is_file())

        code, stdout, stderr = self.run_cli("inspect", "--zip", out)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(stderr, "")
        self.assertIn(f"pack: {PACK_NAME} {PACK_VERSION} ({PACK_ID})", stdout)
        self.assertIn("entries:", stdout)
        self.assertIn("block_textures=4", stdout)
        self.assertIn("stone_rough=1", stdout)
        inspected = pack.inspect_pack(out)
        self.assertEqual(inspected.entry_count, 3 + len(self.payload) + 2 * len(self.block_names))
        self.assertEqual(inspected.manifest["schema"], 1)

        for extra in ((), ("--jar", self.jar)):
            code, stdout, stderr = self.run_cli("verify", "--zip", out, *extra)
            self.assertEqual(code, 0, stderr)
            self.assertEqual(stderr, "")
            self.assertIn("verify OK:", stdout)
            self.assertIn("textures_checked=4", stdout)
            self.assertIn(
                "relocated sidecar tree OK: 0 under textures/block; "
                "8 under textures/labpbr/block (never stitched)",
                stdout,
            )
        with_jar = pack.verify_pack(out, self.jar)
        self.assertTrue(with_jar.jar_checked)
        self.assertEqual(with_jar.textures_checked, 4)
        without_jar = pack.verify_pack(out)
        self.assertFalse(without_jar.jar_checked)
        self.assertEqual(without_jar.counts, with_jar.counts)
        self.assertEqual(without_jar.zip_sha256, with_jar.zip_sha256)

    def test_ai_cache_is_strict_about_names_profiles_and_schema(self) -> None:
        missing = dict(self.mapping)
        del missing["stone"]
        extra = dict(self.mapping)
        extra["ghost_block"] = "stone_rough"
        unknown = dict(self.mapping)
        unknown["stone"] = "unobtainium_profile"
        cases: list[tuple[dict, str]] = [
            (cache_payload(missing), "missing"),
            (cache_payload(extra), "extra"),
            (cache_payload(unknown), "unknown profile"),
            (cache_payload(self.mapping, schema=2), "schema"),
            (cache_payload(self.mapping, model=""), "model"),
            (cache_payload(self.mapping, prompt_version="wrong-version"), "prompt_version"),
        ]
        for index, (payload, expected_fragment) in enumerate(cases):
            cache_path = self.tmp / f"bad-cache-{index}.json"
            write_json(cache_path, payload)
            out = self.tmp / f"bad-out-{index}.zip"
            manifest = self.tmp / f"bad-manifest-{index}.json"
            with self.assertRaises(pack.PackError) as caught:
                self.build(cache=cache_path, output=out, manifest=manifest)
            self.assertIn(expected_fragment.lower(), str(caught.exception).lower())
            self.assertFalse(out.exists())
            self.assertFalse(manifest.exists())
        # Malformed JSON and non-dict roots are clean CLI errors (exit 2).
        malformed = self.tmp / "malformed-cache.json"
        malformed.write_text("{not json", encoding="utf-8")
        out = self.tmp / "malformed.zip"
        code, stdout, stderr = self.run_cli(
            "build",
            "--jar",
            self.jar,
            "--ai-cache",
            malformed,
            "--output",
            out,
            "--manifest",
            self.tmp / "malformed.manifest.json",
            "--icon",
            self.icon,
        )
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("error:", stderr)
        self.assertNotIn("Traceback", stderr)
        self.assertFalse(out.exists())

    def test_failed_build_leaves_existing_output_untouched(self) -> None:
        out = self.tmp / "existing" / "pack.zip"
        manifest = self.tmp / "existing" / "manifest.json"
        out.parent.mkdir(parents=True)
        out.write_bytes(b"previous valid pack sentinel")
        manifest.write_bytes(b"previous valid manifest sentinel")
        bad_mapping = dict(self.mapping)
        del bad_mapping["leaves"]
        bad_cache = self.tmp / "bad-cache-existing.json"
        write_json(bad_cache, cache_payload(bad_mapping))
        with self.assertRaises(pack.PackError):
            self.build(cache=bad_cache, output=out, manifest=manifest)
        self.assertEqual(out.read_bytes(), b"previous valid pack sentinel")
        self.assertEqual(manifest.read_bytes(), b"previous valid manifest sentinel")

    def test_sidecar_collision_with_vanilla_asset_is_rejected_before_output(self) -> None:
        collision_images = {"foo": pattern_image(61, 8, 8)}
        collision_jar = self.tmp / "collision.jar"
        colliding_asset = f"{RELOCATED_SIDECAR_PREFIX}foo{SPECULAR_SUFFIX}"
        write_synthetic_jar(
            collision_jar,
            collision_images,
            extra_assets={colliding_asset: png_bytes(pattern_image(62, 8, 8))},
        )
        collision_cache = self.tmp / "collision-cache.json"
        write_json(
            collision_cache,
            cache_payload({"foo": "stone_rough"}),
        )
        out = self.tmp / "collision-pack.zip"
        manifest = self.tmp / "collision-manifest.json"
        with self.assertRaises(pack.PackError) as caught:
            self.build(
                jar=collision_jar,
                cache=collision_cache,
                output=out,
                manifest=manifest,
            )
        self.assertIn("collision", str(caught.exception).lower())
        self.assertIn(colliding_asset, str(caught.exception))
        self.assertFalse(out.exists())
        self.assertFalse(manifest.exists())

    def test_missing_or_invalid_icon_and_bad_workers_are_clean_errors(self) -> None:
        out = self.tmp / "icon-fail.zip"
        manifest = self.tmp / "icon-fail.json"
        with self.assertRaises(pack.PackError):
            self.build(icon=self.tmp / "absent.png", output=out, manifest=manifest)
        self.assertFalse(out.exists())
        bad_icon = self.tmp / "bad-icon.png"
        bad_icon.write_bytes(b"definitely not a PNG")
        with self.assertRaises(pack.PackError):
            self.build(icon=bad_icon, output=out, manifest=manifest)
        self.assertFalse(out.exists())
        with self.assertRaises(pack.PackError):
            self.build(workers=0, output=out, manifest=manifest)
        self.assertFalse(out.exists())
        code, stdout, stderr = self.run_cli(
            "build",
            "--jar",
            self.jar,
            "--ai-cache",
            self.cache,
            "--output",
            out,
            "--manifest",
            manifest,
            "--icon",
            self.icon,
            "--workers",
            "0",
        )
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("--workers", stderr)
        self.assertNotIn("Traceback", stderr)
        self.assertFalse(out.exists())

    def test_verify_detects_tampering_and_wrong_jar(self) -> None:
        built = self.build(name="tamper/source.zip")
        entries = self.zip_entries(built.zip_path)
        (self.tmp / "tamper").mkdir(exist_ok=True)

        # 1. Vanilla asset changed (to another valid PNG): base sha mismatch.
        base_tampered = dict(entries)
        base_tampered[f"{BLOCK_TEXTURE_PREFIX}stone.png"] = png_bytes(
            Image.new("RGBA", (16, 16), (10, 200, 30, 255))
        )
        path = self.tmp / "tamper" / "base.zip"
        self.write_entries_zip(path, base_tampered)
        with self.assertRaises(pack.PackError):
            pack.verify_pack(path, self.jar)
        code, _, stderr = self.run_cli("verify", "--zip", path, "--jar", self.jar)
        self.assertEqual(code, 2)
        self.assertIn("error:", stderr)
        self.assertNotIn("Traceback", stderr)

        # 2. A single sidecar byte changed: PNG manifest hash mismatch.
        sidecar_tampered = dict(entries)
        sidecar_name = f"{RELOCATED_SIDECAR_PREFIX}stone{SPECULAR_SUFFIX}"
        damaged = bytearray(sidecar_tampered[sidecar_name])
        damaged[-1] ^= 0xFF
        sidecar_tampered[sidecar_name] = bytes(damaged)
        path = self.tmp / "tamper" / "sidecar.zip"
        self.write_entries_zip(path, sidecar_tampered)
        with self.assertRaises(pack.PackError):
            pack.verify_pack(path)
        code, _, stderr = self.run_cli("verify", "--zip", path)
        self.assertEqual(code, 2)
        self.assertIn("error:", stderr)

        # 3. Manifest stats edited, sidecars and hashes untouched: recomputed
        # stats from decoded pixels must catch the lie.
        stats_tampered = dict(entries)
        manifest = json.loads(stats_tampered[MANIFEST_ENTRY].decode("utf-8"))
        manifest["textures"]["stone"]["specular"]["stats"]["roughness_mean"] += 0.25
        stats_tampered[MANIFEST_ENTRY] = (
            json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
        ).encode("utf-8")
        path = self.tmp / "tamper" / "stats.zip"
        self.write_entries_zip(path, stats_tampered)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path)
        self.assertIn("stats", str(caught.exception).lower())

        # 4. Manifest count edited: counts cross-check fails.
        count_tampered = dict(entries)
        manifest = json.loads(count_tampered[MANIFEST_ENTRY].decode("utf-8"))
        manifest["counts"]["zip_entries"] += 1
        count_tampered[MANIFEST_ENTRY] = (
            json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
        ).encode("utf-8")
        path = self.tmp / "tamper" / "counts.zip"
        self.write_entries_zip(path, count_tampered)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path)
        self.assertIn("counts", str(caught.exception).lower())

        # 5. Wrong source jar: identity and byte comparisons fail cleanly.
        other_jar = self.tmp / "other.jar"
        write_synthetic_jar(other_jar, {"quartz": pattern_image(67, 8, 8)})
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(built.zip_path, other_jar)
        self.assertIn("source_jar", str(caught.exception))
        code, _, stderr = self.run_cli("verify", "--zip", built.zip_path, "--jar", other_jar)
        self.assertEqual(code, 2)
        self.assertIn("error:", stderr)

    def test_build_requires_vanilla_blocks_atlas_and_copies_it_verbatim(self) -> None:
        out = self.tmp / "atlas-fail.zip"
        manifest = self.tmp / "atlas-fail.json"
        no_atlas = self.tmp / "no-atlas.jar"
        write_synthetic_jar(no_atlas, self.images, atlas_bytes=None)
        with self.assertRaises(pack.PackError) as caught:
            self.build(jar=no_atlas, output=out, manifest=manifest)
        self.assertIn("atlases/blocks.json", str(caught.exception))
        self.assertIn("missing", str(caught.exception).lower())
        self.assertFalse(out.exists())
        self.assertFalse(manifest.exists())

        code, stdout, stderr = self.run_cli(
            "build",
            "--jar",
            no_atlas,
            "--ai-cache",
            self.cache,
            "--output",
            out,
            "--manifest",
            manifest,
            "--icon",
            self.icon,
        )
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("error:", stderr)
        self.assertNotIn("Traceback", stderr)
        self.assertFalse(out.exists())
        self.assertFalse(manifest.exists())

        # The vanilla blocks atlas is never rewritten or special-cased: even an
        # unusual whitespace/extra-key layout of the jar's blocks.json is copied
        # byte-identically with no overlay.
        custom_atlas = (
            b'{"comment": "jar formatting preserved", "sources": '
            b'[{"type": "minecraft:directory", "source": "block", "prefix": "block/"}]}\n'
        )
        self.assertNotEqual(custom_atlas, VANILLA_ATLAS_BYTES)
        custom_jar = self.tmp / "custom-atlas.jar"
        write_synthetic_jar(custom_jar, self.images, atlas_bytes=custom_atlas)
        built = self.build(jar=custom_jar, name="custom-atlas/pack.zip")
        entries = self.zip_entries(built.zip_path)
        self.assertEqual(entries[VANILLA_ATLAS_ENTRY], custom_atlas)
        self.assertEqual(json.loads(entries[VANILLA_ATLAS_ENTRY]), json.loads(custom_atlas))

    def test_relocation_layout_rejects_missing_legacy_and_extra_sidecars(self) -> None:
        built = self.build(name="relocate/source.zip")
        entries = self.zip_entries(built.zip_path)
        manifest = json.loads(entries[MANIFEST_ENTRY].decode("utf-8"))
        textures = manifest["textures"]
        stone_s = f"{RELOCATED_SIDECAR_PREFIX}stone{SPECULAR_SUFFIX}"
        stone_n = f"{RELOCATED_SIDECAR_PREFIX}stone{NORMAL_SUFFIX}"
        legacy_stone_s = f"{BLOCK_TEXTURE_PREFIX}stone{SPECULAR_SUFFIX}"

        # Baseline: the built archive is a clean relocated tree.
        issues, expected, legacy = pack._relocation_layout_issues(entries, textures)
        self.assertEqual(issues, [])
        self.assertEqual(legacy, set())
        self.assertEqual(expected, {
            f"{RELOCATED_SIDECAR_PREFIX}{name}{suffix}"
            for name in self.block_names
            for suffix in (SPECULAR_SUFFIX, NORMAL_SUFFIX)
        })
        self.assertIn(stone_s, expected)
        self.assertIn(stone_n, expected)

        work = self.tmp / "relocate"
        work.mkdir(exist_ok=True)

        # 1. Missing relocated sidecar.
        missing = dict(entries)
        del missing[stone_s]
        missing_issues, _, _ = pack._relocation_layout_issues(missing, textures)
        self.assertTrue(any("missing relocated specular sidecar" in issue for issue in missing_issues))
        path = work / "missing-relocated.zip"
        self.write_entries_zip(path, missing)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path, self.jar)
        self.assertIn("missing relocated specular sidecar", str(caught.exception))
        with self.assertRaises(pack.PackError) as caught:
            pack.inspect_pack(path)
        self.assertIn("relocated sidecar tree", str(caught.exception))
        for command in ("verify", "inspect"):
            code, stdout, stderr = self.run_cli(command, "--zip", path)
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("relocated sidecar tree", stderr)
            self.assertNotIn("Traceback", stderr)

        # 2. Sidecar beside its base in the legacy textures/block tree.
        beside = dict(entries)
        beside[legacy_stone_s] = entries[stone_s]
        beside_issues, _, legacy = pack._relocation_layout_issues(beside, textures)
        self.assertIn(legacy, ({legacy_stone_s},))
        self.assertTrue(any("legacy block-tree sidecar" in issue for issue in beside_issues))
        path = work / "sidecar-beside-base.zip"
        self.write_entries_zip(path, beside)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path, self.jar)
        self.assertIn("legacy block-tree sidecar", str(caught.exception))
        with self.assertRaises(pack.PackError) as caught:
            pack.inspect_pack(path)
        self.assertIn("legacy block-tree sidecar", str(caught.exception))

        # 3. Sidecar moved out of the relocated tree to the legacy location.
        moved = dict(entries)
        del moved[stone_s]
        moved[legacy_stone_s] = entries[stone_s]
        path = work / "moved-to-legacy.zip"
        self.write_entries_zip(path, moved)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path, self.jar)
        self.assertIn("missing relocated specular sidecar", str(caught.exception))
        with self.assertRaises(pack.PackError) as caught:
            pack.inspect_pack(path)
        self.assertIn("relocated sidecar tree", str(caught.exception))

        # 4. Unexpected extra sidecar in the relocated tree without a base texture.
        extra = dict(entries)
        ghost = f"{RELOCATED_SIDECAR_PREFIX}ghost{SPECULAR_SUFFIX}"
        extra[ghost] = entries[stone_s]
        extra_issues, _, _ = pack._relocation_layout_issues(extra, textures)
        self.assertTrue(any("unexpected entry in relocated sidecar tree" in issue and "ghost_s.png" in issue for issue in extra_issues))
        path = work / "extra-relocated.zip"
        self.write_entries_zip(path, extra)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path, self.jar)
        self.assertIn("unexpected entry in relocated sidecar tree", str(caught.exception))
        self.assertIn(ghost, str(caught.exception))
        with self.assertRaises(pack.PackError) as caught:
            pack.inspect_pack(path)
        self.assertIn("unexpected entry in relocated sidecar tree", str(caught.exception))

        # 5. A sidecar left in the legacy tree in place of a relocated normal map.
        missing_n = dict(entries)
        del missing_n[stone_n]
        missing_n[f"{BLOCK_TEXTURE_PREFIX}stone{NORMAL_SUFFIX}"] = entries[stone_n]
        path = work / "missing-normal-legacy.zip"
        self.write_entries_zip(path, missing_n)
        with self.assertRaises(pack.PackError) as caught:
            pack.verify_pack(path, self.jar)
        self.assertIn("missing relocated normal sidecar", str(caught.exception))
        with self.assertRaises(pack.PackError) as caught:
            pack.inspect_pack(path)
        self.assertIn("relocated sidecar tree", str(caught.exception))

    def test_verify_and_inspect_require_exact_plain_pack_mcmeta(self) -> None:
        built = self.build(name="mcmeta/source.zip")
        entries = self.zip_entries(built.zip_path)
        work = self.tmp / "mcmeta"
        work.mkdir(exist_ok=True)
        expected = json.loads(entries["pack.mcmeta"].decode("utf-8"))
        self.assertEqual(set(expected), {"pack"})

        def serialize(payload: object) -> bytes:
            return (
                json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
            ).encode("utf-8")

        with_filter = json.loads(json.dumps(expected))
        with_filter["filter"] = {"block": [{"namespace": "minecraft", "path": "^atlases/blocks\\.json$"}]}
        wrong_format = json.loads(json.dumps(expected))
        wrong_format["pack"]["pack_format"] = 103
        extra_top = json.loads(json.dumps(expected))
        extra_top["comment"] = "not allowed"
        missing_pack: dict = {}
        cases = {
            "filter_override": (serialize(with_filter), "no filter override"),
            "wrong_format": (serialize(wrong_format), "pack section"),
            "extra_top_key": (serialize(extra_top), "unexpected top-level key"),
            "missing_pack": (serialize(missing_pack), "missing required 'pack'"),
            "non_exact_bytes": (json.dumps(expected).encode("utf-8"), "pack.pack_mcmeta_bytes()"),
        }
        for label, (metadata, fragment) in cases.items():
            with self.subTest(label=label):
                changed = dict(entries)
                changed["pack.mcmeta"] = metadata
                path = work / f"{label}.zip"
                self.write_entries_zip(path, changed)
                with self.assertRaises(pack.PackError) as caught:
                    pack.verify_pack(path, self.jar)
                self.assertIn("pack.mcmeta", str(caught.exception))
                self.assertIn(fragment, str(caught.exception))
                with self.assertRaises(pack.PackError) as caught_inspect:
                    pack.inspect_pack(path)
                self.assertIn("pack.mcmeta", str(caught_inspect.exception))
                for command in ("verify", "inspect"):
                    code, stdout, stderr = self.run_cli(command, "--zip", path)
                    self.assertEqual(code, 2)
                    self.assertEqual(stdout, "")
                    self.assertIn("pack.mcmeta", stderr)
                    self.assertNotIn("Traceback", stderr)

    def test_verify_rejects_policy_count_and_vanilla_asset_lies(self) -> None:
        built = self.build(name="policy/source.zip")
        entries = self.zip_entries(built.zip_path)
        work = self.tmp / "policy"
        work.mkdir(exist_ok=True)

        mutations = {
            "old-policy": (
                lambda m: m["policy"].__setitem__(
                    "vanilla_assets", "byte-identical-except-atlas-filter"
                ),
                "policy",
            ),
            "vanilla-art": (
                lambda m: m["policy"].__setitem__("vanilla_art", "mostly-identical"),
                "policy",
            ),
            "old-atlas-policy": (
                lambda m: m["policy"].__setitem__("atlas_filter", "replacement"),
                "policy",
            ),
            "sidecar-layout": (
                lambda m: m["policy"].__setitem__("sidecar_layout", "legacy textures/block"),
                "policy",
            ),
            "extra-policy": (
                lambda m: m["policy"].__setitem__("unexpected", "key"),
                "policy",
            ),
            "relocated-count": (
                lambda m: m["counts"].__setitem__(
                    "relocated_sidecars", m["counts"]["relocated_sidecars"] - 1
                ),
                "counts.relocated_sidecars",
            ),
            "missing-relocated-count": (
                lambda m: m["counts"].pop("relocated_sidecars"),
                "counts.relocated_sidecars",
            ),
            "old-count-key": (
                lambda m: m["counts"].__setitem__("atlas_filter_overlays", 1),
                "counts has unexpected key",
            ),
        }
        for label, (mutate, fragment) in mutations.items():
            with self.subTest(label=label):
                changed = self.serialize_manifest(entries, mutate)
                path = work / f"{label}.zip"
                self.write_entries_zip(path, changed)
                with self.assertRaises(pack.PackError) as caught:
                    pack.verify_pack(path, self.jar)
                self.assertIn(fragment, str(caught.exception))
                if fragment == "policy":
                    with self.assertRaises(pack.PackError):
                        pack.inspect_pack(path)
                code, stdout, stderr = self.run_cli("verify", "--zip", path, "--jar", self.jar)
                self.assertEqual(code, 2)
                self.assertEqual(stdout, "")
                self.assertIn("error:", stderr)
                self.assertNotIn("Traceback", stderr)

        replacements = {
            "non-block-png": (
                "assets/minecraft/textures/item/apple.png",
                png_bytes(Image.new("RGBA", (8, 8), (1, 2, 3, 255))),
            ),
            "othermod-ogg": ("assets/othermod/sounds/beep.ogg", b"OggS\x00tampered"),
        }
        for label, (name, replacement) in replacements.items():
            with self.subTest(label=label):
                changed = dict(entries)
                self.assertNotEqual(changed[name], replacement)
                changed[name] = replacement
                path = work / f"{label}.zip"
                self.write_entries_zip(path, changed)
                with self.assertRaises(pack.PackError) as caught:
                    pack.verify_pack(path, self.jar)
                self.assertIn("not byte-identical", str(caught.exception))

    def test_inspect_verify_error_paths_are_clean(self) -> None:
        missing = self.tmp / "does-not-exist.zip"
        for args in (("inspect", "--zip", missing), ("verify", "--zip", missing)):
            code, stdout, stderr = self.run_cli(*args)
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("error:", stderr)
            self.assertNotIn("Traceback", stderr)
        corrupt = self.tmp / "corrupt.zip"
        corrupt.write_bytes(b"this is not a zip archive")
        for args in (("inspect", "--zip", corrupt), ("verify", "--zip", corrupt)):
            code, stdout, stderr = self.run_cli(*args)
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("error:", stderr)
            self.assertNotIn("Traceback", stderr)

    def test_commit_failure_rolls_back_old_pair_and_cleans_temps(self) -> None:
        directory = self.tmp / "atomic"
        out = directory / "pack.zip"
        manifest = directory / "manifest.json"
        directory.mkdir()
        out.write_bytes(b"old-zip")
        manifest.write_bytes(b"old-manifest")
        real_replace = os.replace
        calls = {"count": 0}

        def flaky_replace(src: object, dst: object) -> None:
            calls["count"] += 1
            if calls["count"] == 2:  # let manifest replace, fail the zip replace
                raise OSError("simulated replace failure")
            real_replace(src, dst)

        with mock.patch("tools.pbr_pack.pack.os.replace", side_effect=flaky_replace):
            with self.assertRaises(pack.PackError):
                self.build(output=out, manifest=manifest)
        self.assertEqual(out.read_bytes(), b"old-zip")
        self.assertEqual(manifest.read_bytes(), b"old-manifest")
        self.assertEqual(sorted(p.name for p in directory.iterdir()), ["manifest.json", "pack.zip"])

        # With no previous final files, a failed commit leaves neither final.
        fresh_dir = self.tmp / "atomic-fresh"
        fresh_out = fresh_dir / "pack.zip"
        fresh_manifest = fresh_dir / "manifest.json"
        calls["count"] = 0
        with mock.patch("tools.pbr_pack.pack.os.replace", side_effect=flaky_replace):
            with self.assertRaises(pack.PackError):
                self.build(output=fresh_out, manifest=fresh_manifest)
        self.assertFalse(fresh_out.exists())
        self.assertFalse(fresh_manifest.exists())
        self.assertEqual(list(fresh_dir.iterdir()), [])

    def test_jar_discovery_uses_newest_non_sources_jar_and_pins_metadata(self) -> None:
        gradle_home = self.tmp / "gradle-home"
        cache_dir = pack.client_jar_cache_dir(gradle_home)
        cache_dir.mkdir(parents=True)
        for filename, stamp in (
            ("old.jar", 1_700_000_000),
            ("new.jar", 1_700_000_100),
            ("new-sources.jar", 1_700_000_300),
            ("new-javadoc.jar", 1_700_000_400),
        ):
            path = cache_dir / filename
            path.write_bytes(b"dummy")
            os.utime(path, (stamp, stamp))
        self.assertEqual(pack.discover_client_jar(gradle_home).name, "new.jar")
        empty_home = self.tmp / "empty-gradle"
        with self.assertRaises(pack.PackError):
            pack.discover_client_jar(empty_home)
        metadata = pack.pack_mcmeta()
        self.assertEqual(metadata["pack"]["pack_format"], 104)
        self.assertEqual(metadata["pack"]["min_format"], [104, 0])
        self.assertEqual(metadata["pack"]["max_format"], [104, 0])
        self.assertEqual(metadata["pack"]["description"], PACK_DESCRIPTION)
        self.assertEqual(set(metadata), {"pack"})
        self.assertNotIn("filter", metadata)

    def test_help_and_inspect_work_without_pillow_or_numpy(self) -> None:
        built = self.build(name="blocked/pack.zip")
        blocker = self.tmp / "import-blocker"
        blocker.mkdir()
        (blocker / "sitecustomize.py").write_text(
            "import builtins\n"
            "_real_import = builtins.__import__\n"
            "def _guard(name, globals=None, locals=None, fromlist=(), level=0):\n"
            "    if name.split('.', 1)[0] in {'PIL', 'numpy'}:\n"
            "        raise ImportError('blocked heavy dependency: ' + name)\n"
            "    return _real_import(name, globals, locals, fromlist, level)\n"
            "builtins.__import__ = _guard\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["PYTHONPATH"] = str(blocker) + os.pathsep + env.get("PYTHONPATH", "")
        # Prove the blocker really rejects the heavy libraries in this env.
        blocked = subprocess.run(
            [sys.executable, "-c", "import PIL"],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertNotEqual(blocked.returncode, 0)
        script = REPO_ROOT / "scripts" / "redstone_pbr_pack.py"
        help_run = subprocess.run(
            [sys.executable, str(script), "--help"],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(help_run.returncode, 0, help_run.stderr)
        self.assertIn("build", help_run.stdout)
        self.assertIn("inspect", help_run.stdout)
        self.assertIn("verify", help_run.stdout)
        self.assertNotIn("Traceback", help_run.stderr)

        module_help = subprocess.run(
            [sys.executable, "-m", "tools.pbr_pack", "--help"],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(module_help.returncode, 0, module_help.stderr)
        self.assertIn("build", module_help.stdout)

        inspect_run = subprocess.run(
            [sys.executable, str(script), "inspect", "--zip", str(built.zip_path)],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(inspect_run.returncode, 0, inspect_run.stderr)
        self.assertIn(f"pack: {PACK_NAME} {PACK_VERSION}", inspect_run.stdout)
        self.assertIn("block_textures=4", inspect_run.stdout)

    def test_relocated_tree_is_outside_the_vanilla_block_directory_source(self) -> None:
        built = self.build(name="outside/source.zip")
        entries = self.zip_entries(built.zip_path)
        meta = json.loads(entries["pack.mcmeta"].decode("utf-8"))
        self.assertEqual(set(meta), {"pack"})
        atlas = json.loads(entries[VANILLA_ATLAS_ENTRY].decode("utf-8"))
        self.assertIn(
            {"type": "minecraft:directory", "source": "block", "prefix": "block/"},
            atlas["sources"],
        )
        self.assertFalse(any(source.get("type") == "minecraft:filter" for source in atlas["sources"]))
        block_pngs = sorted(
            name
            for name in entries
            if name.startswith(BLOCK_TEXTURE_PREFIX) and name.endswith(".png")
        )
        self.assertEqual(len(block_pngs), len(self.block_names) + 1)  # + nested decoy
        self.assertTrue(
            all(not name[: -len(".png")].endswith(("_s", "_n")) for name in block_pngs)
        )
        relocated = sorted(name for name in entries if name.startswith(RELOCATED_SIDECAR_PREFIX))
        self.assertEqual(len(relocated), 2 * len(self.block_names))
        # Relocated sprites resolve to "labpbr/block/<stem>", never the "block/<stem>"
        # sprite ids generated by vanilla's unchanged directory(block/) source.
        self.assertTrue(
            all(name.startswith("assets/minecraft/textures/labpbr/") for name in relocated)
        )
        self.assertFalse(any(name.startswith("assets/minecraft/textures/block/labpbr/") for name in entries))


class ContractVersionTests(unittest.TestCase):
    def test_pack_identity_relocation_paths_description_and_preview_label(self) -> None:
        self.assertEqual(PACK_VERSION, "1.1.0")
        self.assertEqual(PACK_FILE_NAME, "RedstonePBR-1.1.0.zip")
        self.assertEqual(DEFAULT_PACK_PATH.name, PACK_FILE_NAME)
        self.assertEqual(DEFAULT_MANIFEST_PATH.name, "RedstonePBR-1.1.0.manifest.json")
        self.assertIn("1.1.0", PACK_DESCRIPTION)
        self.assertIn("relocated sidecars", PACK_DESCRIPTION.lower())
        self.assertNotIn("atlas filter", PACK_DESCRIPTION.lower())
        self.assertEqual(RELOCATED_SIDECAR_PREFIX, "assets/minecraft/textures/labpbr/block/")
        self.assertFalse(RELOCATED_SIDECAR_PREFIX.startswith(BLOCK_TEXTURE_PREFIX))
        self.assertEqual(
            pack.sidecar_paths_for("stone"),
            (
                "assets/minecraft/textures/labpbr/block/stone_s.png",
                "assets/minecraft/textures/labpbr/block/stone_n.png",
            ),
        )
        self.assertEqual(len(PROFILE_ORDER), 38)
        self.assertEqual(
            pack.MANIFEST_POLICY,
            {
                "vanilla_assets": "byte-identical",
                "vanilla_art": "byte-identical",
                "sidecar_layout": "relocated textures/labpbr/block (loader-preferred safe tree)",
                "pbr_standard": "LabPBR 1.3",
            },
        )
        self.assertNotIn("vanilla_assets_byte_identical", pack.REQUIRED_COUNT_KEYS)
        self.assertNotIn("atlas_filter_overlays", pack.REQUIRED_COUNT_KEYS)
        self.assertIn("relocated_sidecars", pack.REQUIRED_COUNT_KEYS)
        from tools.pbr_pack import preview

        source = inspect.getsource(preview._draw_header)
        self.assertIn("V{PACK_VERSION}", source)
        self.assertNotIn("V1.0.0", source)


if __name__ == "__main__":
    unittest.main()
