"""Regression tests for RedstonePBR 1.1 adversarial-review refinements.

Run from the repository root:
    python -m unittest scripts.tests.test_pbr_material_refinements -v

No network, credentials, GPU, Minecraft client or Prism instance is touched.
The optional real-jar rail test reads only the pinned 26.4 client jar.
"""

from __future__ import annotations

import dataclasses
import hashlib
import io
import json
import sys
import unittest
import zipfile
from pathlib import Path

import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack import ai_materials as ai  # noqa: E402
from tools.pbr_pack import analyzer  # noqa: E402
from tools.pbr_pack import profiles  # noqa: E402
from tools.pbr_pack.profiles import (  # noqa: E402
    dielectric_f0_to_green,
    material_blue,
    porosity_to_blue,
    sss_to_blue,
)

CACHE_PATH = REPO_ROOT / "resourcepack" / "ai" / "material_proposals.json"
RECEIPT_PATH = REPO_ROOT / "resourcepack" / "ai" / "generation_receipt.json"
CACHE_SHA256 = "d5372271281f130ceb75407a3f9478012486fa5edd8a04fe91824c6c9a495211"
RECEIPT_SHA256 = "2111a575c3b5d434b5de2bc25c8931fec4e3dff19de94b4cb83a5f710fc37242"
PREVIOUS_REVIEWED_CACHE_SHA256 = "79323a93a5125f7b15c2cef36b89e398775128718f2ec772cdee7cfb9d595d52"


def sidecar_arrays(result: analyzer.MapResult, width: int, height: int) -> tuple[np.ndarray, np.ndarray]:
    specular = np.frombuffer(result.specular, dtype=np.uint8).reshape(height, width, 4)
    normal = np.frombuffer(result.normal, dtype=np.uint8).reshape(height, width, 4)
    return specular, normal


def discover_jar():
    try:
        return ai.discover_client_jar()
    except ai.PbrAiError:
        return None


def jar_png(jar: Path, name: str) -> Image.Image:
    with zipfile.ZipFile(jar) as archive:
        payload = archive.read(f"assets/minecraft/textures/block/{name}.png")
    return Image.open(io.BytesIO(payload)).convert("RGBA")


class RailSteelMaskTests(unittest.TestCase):
    def test_rail_steel_mask_selects_only_cool_grey_opaque_pixels(self) -> None:
        # Columns: cool grey x2, warm wood x2, red accent, gold accent,
        # dark neutral (below the brightness floor), warm-tinted grey
        # (saturation just above the 0.18 cut).  One cutout at bottom-right.
        colors = [
            (156, 156, 156),
            (156, 156, 156),
            (135, 109, 69),
            (135, 109, 69),
            (212, 1, 2),
            (243, 193, 42),
            (40, 40, 40),
            (150, 120, 120),
        ]
        arr = np.zeros((6, 8, 4), dtype=np.uint8)
        for column, color in enumerate(colors):
            arr[:, column, :3] = color
            arr[:, column, 3] = 255
        arr[5, 7, 3] = 0  # transparent cutout
        opaque = arr[..., 3] > 0

        profile = profiles.PROFILES["rail"]
        self.assertEqual(profile.metal, "iron")
        self.assertEqual(profile.metal_mask, "rail_steel")
        result = analyzer.analyze_texture(Image.fromarray(arr, "RGBA"), profile)
        specular, normal = sidecar_arrays(result, 8, 6)
        metal = specular[..., 1] == 230
        dielectric_g = dielectric_f0_to_green(profile.f0)

        self.assertTrue(np.all(metal[:, 0:2]))
        self.assertTrue(np.all(opaque[:, 0:2]))
        for column in (2, 3, 4, 5, 6):
            self.assertTrue(np.all(specular[:, column, 1] == dielectric_g), column)
        # Warm-tinted grey (>0.18 saturation) stays dielectric on opaque rows.
        self.assertTrue(np.all(specular[:5, 7, 1] == dielectric_g))
        # Cutout texels stay exact safe neutrals; never metal.
        self.assertTrue(np.array_equal(specular[5, 7], np.array(analyzer.CUTOUT_SPECULAR, dtype=np.uint8)))
        self.assertTrue(np.array_equal(normal[5, 7], np.array(analyzer.CUTOUT_NORMAL, dtype=np.uint8)))
        self.assertEqual(int(metal.sum()), 12)
        self.assertEqual(int(result.stats["opaque_texels"]), int(opaque.sum()))
        self.assertEqual(int(result.stats["metal_texels"]), 12)
        self.assertAlmostEqual(float(result.stats["metal_fraction"]), 12.0 / 48.0, places=6)
        self.assertEqual(int(((specular[..., 1] >= 230) & opaque).sum()), 12)

        # The mask changes only the metal decision: normals/height/AO, roughness,
        # material-B and emission must be byte-identical to the old opaque mask.
        opaque_metal_profile = dataclasses.replace(profile, metal_mask="opaque")
        baseline = analyzer.analyze_texture(Image.fromarray(arr, "RGBA"), opaque_metal_profile)
        baseline_specular, baseline_normal = sidecar_arrays(baseline, 8, 6)
        self.assertEqual(result.normal, baseline.normal)
        self.assertTrue(np.array_equal(specular[..., 0], baseline_specular[..., 0]))
        self.assertTrue(np.array_equal(specular[..., 2], baseline_specular[..., 2]))
        self.assertTrue(np.array_equal(specular[..., 3], baseline_specular[..., 3]))
        self.assertFalse(np.array_equal(specular[..., 1], baseline_specular[..., 1]))
        self.assertTrue(np.array_equal(normal, baseline_normal))


class CopperHotCoreTests(unittest.TestCase):
    def test_copper_lit_emitted_core_is_dielectric_not_metal(self) -> None:
        # 3 dim copper columns, 2 hot orange-core columns, 2 patina columns,
        # 1 bright-but-emissive copper-orange column; bottom-right is a cutout.
        colors = (
            [(170, 100, 50)] * 3
            + [(255, 190, 90)] * 2
            + [(80, 160, 130)] * 2
            + [(220, 150, 80)] * 1
        )
        arr = np.zeros((6, 8, 4), dtype=np.uint8)
        for column, color in enumerate(colors):
            arr[:, column, :3] = color
            arr[:, column, 3] = 255
        arr[5, 7, 3] = 0
        opaque = arr[..., 3] > 0
        image = Image.fromarray(arr, "RGBA")

        lit_profile = profiles.PROFILES["metal_copper_lit"]
        unlit_profile = profiles.PROFILES["metal_copper"]
        self.assertEqual(lit_profile.metal, "copper")
        self.assertEqual(lit_profile.metal_mask, "copper_oxide")
        self.assertEqual(lit_profile.emission_mode, "bright")
        self.assertGreater(lit_profile.emissive_strength, 0.0)
        self.assertEqual(unlit_profile.emission_mode, "none")

        lit = analyzer.analyze_texture(image, lit_profile)
        spec, normal = sidecar_arrays(lit, 8, 6)
        metal = spec[..., 1] == 234
        emitted = spec[..., 3] > 0
        dielectric_g = dielectric_f0_to_green(lit_profile.f0)

        # Dim copper remains metal; hot/bright emitted columns become dielectric.
        self.assertTrue(np.all(metal[:, 0:3]))
        self.assertTrue(np.all(spec[:5, 7, 3] > 0))
        self.assertTrue(np.all(emitted[:, 3:5]))
        self.assertTrue(np.all(emitted[:5, 7]))
        self.assertFalse(np.any(emitted[:, 0:3]))
        self.assertFalse(np.any(emitted[:, 5:7]))

        # Every emitted texel is dielectric copper f0, never predefined copper metal.
        self.assertFalse(np.any(emitted & metal))
        self.assertTrue(np.all(spec[..., 1][emitted] == dielectric_g))
        self.assertTrue(np.all(spec[..., 1][opaque & ~metal] == dielectric_g))
        self.assertEqual(int(metal.sum()), 18)  # 3 columns x 6 rows
        self.assertEqual(int(emitted.sum()), 17)  # 12 hot-core + 5 bright-copper (cutout excluded)
        self.assertEqual(int(lit.stats["metal_texels"]), 18)
        self.assertEqual(int(lit.stats["emissive_texels"]), 17)
        self.assertTrue(np.array_equal(spec[5, 7], np.array(analyzer.CUTOUT_SPECULAR, dtype=np.uint8)))
        self.assertTrue(np.array_equal(normal[5, 7], np.array(analyzer.CUTOUT_NORMAL, dtype=np.uint8)))

        # Dielectric (emitted) core uses the patina roughness prior.
        core_columns = np.zeros((6, 8), dtype=bool)
        core_columns[:, 3:5] = True
        core_rough = np.clip((1.0 - spec[..., 0].astype(np.float64) / 255.0) ** 2, 0.04, 1.0)
        self.assertAlmostEqual(
            float(core_rough[core_columns].mean()),
            float(lit_profile.patina_roughness),
            delta=0.12,
        )

        # Without emission the same warm core passes the colour-only copper
        # mask, proving the exclusion is emission-aware rather than a retuned
        # colour threshold; the unlit profile also has zero emission.
        unlit = analyzer.analyze_texture(image, unlit_profile)
        unlit_spec, unlit_normal = sidecar_arrays(unlit, 8, 6)
        self.assertTrue(np.all(unlit_spec[..., 3] == 0))
        self.assertTrue(np.all(unlit_spec[:, 3:5, 1] == 234))
        self.assertTrue(np.all(unlit_spec[:5, 7, 1] == 234))
        self.assertTrue(np.all(unlit_spec[:, 0:3, 1] == 234))
        self.assertTrue(np.all(unlit_spec[:, 5:7, 1] == dielectric_g))
        self.assertEqual(int((unlit_spec[..., 1] == 234).sum()), 35)  # 18 + 12 + 5
        # Emission/metal selection never changes height, AO, normals or B channel.
        self.assertEqual(lit.normal, unlit.normal)
        self.assertTrue(np.array_equal(spec[..., 2], unlit_spec[..., 2]))


class RealJarRailTests(unittest.TestCase):
    EXPECTED_OPAQUE = {
        "activator_rail": 156,
        "activator_rail_on": 156,
        "detector_rail": 156,
        "detector_rail_on": 156,
        "powered_rail": 172,
        "powered_rail_on": 172,
        "rail": 144,
        "rail_corner": 108,
    }
    EXPECTED_METAL = {
        "activator_rail": 64,
        "activator_rail_on": 64,
        "detector_rail": 80,
        "detector_rail_on": 76,
        "powered_rail": 64,
        "powered_rail_on": 64,
        "rail": 64,
        "rail_corner": 46,
    }

    def test_all_eight_real_rail_textures_have_mixed_steel_fractions(self) -> None:
        jar = discover_jar()
        if jar is None:
            self.skipTest("Minecraft 26.4 client jar not available")
        cache = json.loads(CACHE_PATH.read_text(encoding="utf-8"))
        self.assertEqual(ai.sha256_file(jar), cache["source"]["jar_sha256"])
        self.assertEqual(set(self.EXPECTED_OPAQUE), set(ai.RAIL_TEXTURE_NAMES))
        self.assertEqual(set(self.EXPECTED_METAL), set(ai.RAIL_TEXTURE_NAMES))

        profile = profiles.PROFILES["rail"]
        self.assertEqual(profile.metal_mask, "rail_steel")
        dielectric_g = dielectric_f0_to_green(profile.f0)
        fractions: dict[str, float] = {}
        for name in sorted(ai.RAIL_TEXTURE_NAMES):
            arr = np.asarray(jar_png(jar, name))
            opaque = arr[..., 3] > 0
            self.assertEqual(int(opaque.sum()), self.EXPECTED_OPAQUE[name], name)
            result = analyzer.analyze_texture(Image.fromarray(arr, "RGBA"), profile)
            spec, normal = sidecar_arrays(result, arr.shape[1], arr.shape[0])
            metal = (spec[..., 1] == 230) & opaque
            self.assertEqual(int(metal.sum()), self.EXPECTED_METAL[name], name)
            fraction = metal.sum() / opaque.sum()
            fractions[name] = float(fraction)
            self.assertGreaterEqual(fraction, 0.35, name)
            self.assertLessEqual(fraction, 0.55, name)
            self.assertLess(fraction, 1.0, name)

            rgb = arr[..., :3].astype(np.float64) / 255.0
            value = rgb.max(axis=-1)
            minimum = rgb.min(axis=-1)
            saturation = np.divide(
                value - minimum,
                value,
                out=np.zeros_like(value),
                where=value > 0.0,
            )
            warm = opaque & (saturation >= 0.18)
            steel_like = opaque & (saturation < 0.18) & (value > 0.30)
            self.assertTrue(np.any(warm), name)
            self.assertTrue(np.array_equal(steel_like, metal), name)
            self.assertTrue(np.all(spec[..., 1][warm] == dielectric_g), name)
            self.assertTrue(np.all(spec[..., 3] == 0), name)

            cutout = ~opaque
            self.assertTrue(cutout.any(), name)
            self.assertTrue(
                np.all(spec[cutout] == np.array(analyzer.CUTOUT_SPECULAR, dtype=np.uint8)),
                name,
            )
            self.assertTrue(
                np.all(normal[cutout] == np.array(analyzer.CUTOUT_NORMAL, dtype=np.uint8)),
                name,
            )
            self.assertEqual(result.profile, "rail")
            self.assertEqual(int(result.stats["metal_texels"]), int(metal.sum()))
            self.assertAlmostEqual(
                float(result.stats["metal_fraction"]),
                float(metal.sum()) / float(opaque.size),
                places=6,
            )

        # All eight tuned fractions from the real jar (37.2%-51.3% of opaque).
        self.assertEqual(
            {name: round(fraction, 4) for name, fraction in fractions.items()},
            {
                "activator_rail": 0.4103,
                "activator_rail_on": 0.4103,
                "detector_rail": 0.5128,
                "detector_rail_on": 0.4872,
                "powered_rail": 0.3721,
                "powered_rail_on": 0.3721,
                "rail": 0.4444,
                "rail_corner": 0.4259,
            },
        )


class FinalCacheInvariantsTests(unittest.TestCase):
    def _load(self):
        cache_bytes = CACHE_PATH.read_bytes()
        receipt_bytes = RECEIPT_PATH.read_bytes()
        self.assertEqual(hashlib.sha256(cache_bytes).hexdigest(), CACHE_SHA256)
        self.assertEqual(hashlib.sha256(receipt_bytes).hexdigest(), RECEIPT_SHA256)
        self.assertNotIn(b"\r\n", cache_bytes)
        self.assertNotIn(b"\r\n", receipt_bytes)
        cache = json.loads(cache_bytes.decode("utf-8"))
        receipt = json.loads(receipt_bytes.decode("utf-8"))
        self.assertEqual(cache_bytes, ai.json_text(cache).encode("utf-8"))
        self.assertEqual(receipt_bytes, ai.json_text(receipt).encode("utf-8"))
        return cache, receipt

    def test_final_cache_semantics_override_ledger_and_single_material_regime(self) -> None:
        cache, receipt = self._load()
        textures = cache["textures"]
        names = sorted(textures)
        self.assertEqual(len(names), 1322)
        ai.validate_cache(cache, names)

        # Lit candles: exactly the emitter_warm family; unlit stay wax_slime.
        lit_candles = sorted(
            name for name in names if name == "candle_lit" or name.endswith("_candle_lit")
        )
        self.assertEqual(len(lit_candles), 17)
        self.assertIn("candle_lit", lit_candles)
        self.assertEqual(
            {name: textures[name]["profile"] for name in lit_candles},
            {name: "emitter_warm" for name in lit_candles},
        )
        self.assertEqual(
            {name for name in names if textures[name]["profile"] == "emitter_warm"},
            set(lit_candles),
        )
        unlit_candles = sorted(
            name for name in names if name == "candle" or name.endswith("_candle")
        )
        self.assertEqual(len(unlit_candles), 17)
        self.assertEqual(
            {textures[name]["profile"] for name in unlit_candles}, {"wax_slime"}
        )
        warm_profile = profiles.PROFILES["emitter_warm"]
        self.assertEqual(warm_profile.emission_mode, "all")
        self.assertGreater(warm_profile.emissive_strength, 0.0)
        self.assertLessEqual(warm_profile.emissive_strength, 0.6)

        # Dim vault tops are non-emissive; glow lichen is a full-surface emitter.
        for name in ("vault_top_ejecting", "vault_top_ejecting_ominous"):
            self.assertEqual(textures[name]["profile"], "generic_decor", name)
            self.assertEqual(
                profiles.PROFILES[textures[name]["profile"]].emission_mode, "none", name
            )
        self.assertEqual(textures["glow_lichen"]["profile"], "emitter_bright")
        self.assertEqual(profiles.PROFILES["emitter_bright"].emission_mode, "all")

        # Metal mislabels fixed; stonecutter_saw stays iron.
        metal_expectations = {
            "piston_top": "wood_planks",
            "piston_top_sticky": "wood_planks",
            "piston_side": "generic_decor",
            "piston_inner": "generic_decor",
            "brewing_stand": "generic_decor",
            "piston_bottom": "stone_rough",
            "brewing_stand_base": "stone_rough",
            "stonecutter_side": "stone_smooth",
            "stonecutter_bottom": "stone_smooth",
            "stonecutter_saw": "metal_iron",
        }
        for name, expected in metal_expectations.items():
            self.assertEqual(textures[name]["profile"], expected, name)

        enrichment_expectations = {
            "enchanting_table_bottom": "obsidian",
            "grindstone_pivot": "wood_planks",
            "pumpkin_stem": "foliage",
            "kelp": "foliage",
            "kelp_plant": "foliage",
            "bone_block_side": "stone_smooth",
            "bone_block_top": "stone_smooth",
            "hay_block_side": "fabric",
            "hay_block_top": "fabric",
            "turtle_egg": "generic_decor",
            "turtle_egg_slightly_cracked": "generic_decor",
            "turtle_egg_very_cracked": "generic_decor",
            "frogspawn": "generic_decor",
            "cake_bottom": "generic_decor",
            "cake_inner": "generic_decor",
            "cake_side": "generic_decor",
            "cake_top": "generic_decor",
            "sniffer_egg_very_cracked_south": "generic_decor",
            "sniffer_egg_very_cracked_top": "generic_decor",
            "sniffer_egg_very_cracked_west": "generic_decor",
        }
        for name, expected in enrichment_expectations.items():
            self.assertEqual(textures[name]["profile"], expected, name)

        # Every profile encodes at most one of porosity / SSS; the active regime
        # matches material_blue's B-channel encoder (SSS >= 65, porosity <= 64).
        for profile_id, profile in profiles.PROFILES.items():
            self.assertFalse(
                profile.porosity > 0.0 and profile.sss > 0.0,
                f"{profile_id} declares both porosity and SSS",
            )
            blue = material_blue(profile.porosity, profile.sss)
            if profile.sss > 0.0:
                self.assertGreaterEqual(blue, 65, profile_id)
                self.assertEqual(blue, sss_to_blue(profile.sss), profile_id)
            elif profile.porosity > 0.0:
                self.assertLessEqual(blue, 64, profile_id)
                self.assertEqual(blue, porosity_to_blue(profile.porosity), profile_id)
            else:
                self.assertEqual(blue, 0, profile_id)
        for porosity_profile in ("fabric", "porous"):
            self.assertGreater(profiles.PROFILES[porosity_profile].porosity, 0.0)
            self.assertEqual(profiles.PROFILES[porosity_profile].sss, 0.0)
        for sss_profile in ("grass", "snow", "wax_slime"):
            self.assertGreater(profiles.PROFILES[sss_profile].sss, 0.0)
            self.assertEqual(profiles.PROFILES[sss_profile].porosity, 0.0)

        # Lead-review ledger agrees with the cache and receipt hashes/histograms.
        lead = receipt["lead_review"]
        cache_sha = hashlib.sha256(CACHE_PATH.read_bytes()).hexdigest()
        self.assertEqual(receipt["cache_sha256"], cache_sha)
        self.assertEqual(lead["cache_sha256_after"], cache_sha)
        self.assertEqual(lead["cache_sha256_before"], PREVIOUS_REVIEWED_CACHE_SHA256)
        self.assertEqual(lead["override_count"], len(lead["overrides"]))
        self.assertEqual(lead["override_count"], 81)
        self.assertEqual(len({row["name"] for row in lead["overrides"]}), 81)
        override_names = {row["name"] for row in lead["overrides"]}
        required_changed = (
            set(lit_candles)
            | (set(metal_expectations) - {"stonecutter_saw"})
            | set(enrichment_expectations)
            | {"glow_lichen", "vault_top_ejecting", "vault_top_ejecting_ominous"}
        )
        self.assertLessEqual(required_changed, override_names)
        for row in lead["overrides"]:
            self.assertTrue({"ai_profile", "name", "reason", "reviewed_profile"} <= set(row))
            entry = textures[row["name"]]
            self.assertEqual(entry["profile"], row["reviewed_profile"], row["name"])
            self.assertEqual(entry["reason"], "Lead review override: " + row["reason"], row["name"])
        # stonecutter_saw stays metal_iron and was not an override.
        self.assertNotIn("stonecutter_saw", override_names)

        self.assertEqual(receipt["review"]["suspicious"], [])
        review = ai.review_assignments(textures)
        self.assertEqual(review["suspicious"], [])
        self.assertEqual(review["low_confidence"], receipt["review"]["low_confidence"])
        self.assertEqual(len(review["low_confidence"]), 56)
        assignments = {name: entry["profile"] for name, entry in textures.items()}
        self.assertEqual(
            receipt["review"]["profile_histogram"],
            {
                profile_id: count
                for profile_id, count in ai.profile_histogram(assignments).items()
                if count
            },
        )
        self.assertEqual(receipt["lead_review"]["ai_profile_histogram"].get("emitter_warm", 0), 0)
        self.assertEqual(sum(lead["ai_profile_histogram"].values()), 1322)

    def test_committed_cache_validates_against_all_1322_jar_names(self) -> None:
        jar = discover_jar()
        if jar is None:
            self.skipTest("Minecraft 26.4 client jar not available")
        cache = ai.load_json_file(CACHE_PATH)
        jar_names = ai.load_block_names_from_jar(jar)
        self.assertEqual(len(jar_names), 1322)
        ai.validate_cache(
            cache,
            jar_names,
            expected_jar_sha256=ai.sha256_file(jar),
            expected_prompt_version=profiles.AI_PROMPT_VERSION,
        )


if __name__ == "__main__":
    unittest.main()
