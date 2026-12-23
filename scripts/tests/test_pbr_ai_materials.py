"""Unit tests for tools/pbr_pack/ai_materials.py.

Run from the repository root:
    python -m unittest discover -s scripts/tests -p "test_pbr_ai_materials.py" -v

All HTTP is served by in-memory fake transports.  No test reads a real
credential, contacts Google, or touches the Minecraft client/Prism instances.
"""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack import ai_materials as ai  # noqa: E402
from tools.pbr_pack import profiles  # noqa: E402


def write_jar(path: Path, names: list[str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for name in names:
            archive.writestr(f"assets/minecraft/textures/block/{name}.png", b"png-" + name.encode())
        archive.writestr("assets/minecraft/textures/item/apple.png", b"not a block")
        archive.writestr("assets/minecraft/textures/block/nested/thing.png", b"nested decoy")
        archive.writestr("assets/minecraft/textures/block/readme.txt", "not a png")


def synthetic_cache(names: list[str], *, model: str = "gemini-3.1-flash-lite") -> dict:
    assignments = {
        name: {
            "profile": profiles.PROFILE_ORDER[index % len(profiles.PROFILE_ORDER)],
            "confidence": 0.9,
            "reason": "synthetic test material",
        }
        for index, name in enumerate(sorted(names))
    }
    source = {
        "minecraft_version": profiles.MINECRAFT_VERSION,
        "jar_sha256": "a" * 64,
        "block_png_count": len(names),
        "texture_names_sha256": ai.texture_names_sha256(names),
    }
    return ai.build_cache(
        model=model,
        assignments=assignments,
        source=source,
        usage={"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "requests": 1},
        generated_at="2026-12-21T10:00:00Z",
    )


def gemini_envelope(
    classifications: list[dict],
    *,
    prompt_tokens: int = 100,
    completion_tokens: int = 40,
    finish_reason: str = "STOP",
) -> ai.HttpResponse:
    text = json.dumps({"classifications": classifications})
    payload = {
        "candidates": [
            {
                "content": {"parts": [{"text": text}]},
                "finishReason": finish_reason,
            }
        ],
        "usageMetadata": {
            "promptTokenCount": prompt_tokens,
            "candidatesTokenCount": completion_tokens,
            "totalTokenCount": prompt_tokens + completion_tokens,
        },
    }
    return ai.HttpResponse(200, json.dumps(payload).encode("utf-8"), {"content-type": "application/json"})


def raw_gemini_text(text: str, *, finish_reason: str = "STOP") -> ai.HttpResponse:
    payload = {
        "candidates": [
            {"content": {"parts": [{"text": text}]}, "finishReason": finish_reason}
        ],
        "usageMetadata": {
            "promptTokenCount": 11,
            "candidatesTokenCount": 7,
            "totalTokenCount": 18,
        },
    }
    return ai.HttpResponse(200, json.dumps(payload).encode("utf-8"), {})


def requested_names_from_request(body: bytes | None) -> list[str]:
    assert body is not None
    request = json.loads(body.decode("utf-8"))
    text = request["contents"][0]["parts"][0]["text"]
    lines = text.splitlines()
    marker_index = lines.index(ai.REQUESTED_NAMES_MARKER)
    return json.loads(lines[marker_index + 1])


def classification_items(names: list[str], *, profile_for=None) -> list[dict]:
    if profile_for is None:
        profile_for = lambda name: profiles.PROFILE_ORDER[
            sum(ord(ch) for ch in name) % len(profiles.PROFILE_ORDER)
        ]
    return [
        {
            "name": name,
            "profile": profile_for(name),
            "confidence": 0.9,
            "reason": "synthetic test material",
        }
        for name in names
    ]


class RecordingTransport:
    def __init__(self, handler):
        self.handler = handler
        self.calls: list[dict] = []

    def __call__(self, method, url, headers, body, timeout):
        self.calls.append(
            {
                "method": method,
                "url": url,
                "headers": dict(headers),
                "body": body,
                "timeout": timeout,
            }
        )
        return self.handler(method, url, dict(headers), body, timeout)


class CredentialResolutionTests(unittest.TestCase):
    def test_environment_precedence_and_empty_values(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            credentials = Path(tmp) / "credentials.yaml"
            credentials.write_text(
                "refs:\n  GOOGLE_API_KEY: ref-key\n", encoding="utf-8"
            )
            env = {
                "GEMINI_API_KEY": "gemini-env",
                "GOOGLE_API_KEY": "google-env",
                "GOOGLE_GENAI_API_KEY": "genai-env",
            }
            self.assertEqual(ai.resolve_api_key(env, credentials), "gemini-env")
            env["GEMINI_API_KEY"] = "   "
            self.assertEqual(ai.resolve_api_key(env, credentials), "google-env")
            env["GOOGLE_API_KEY"] = ""
            self.assertEqual(ai.resolve_api_key(env, credentials), "genai-env")
            env["GOOGLE_GENAI_API_KEY"] = "\t"
            self.assertEqual(ai.resolve_api_key(env, credentials), "ref-key")

    def test_environment_key_does_not_open_credentials_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does-not-exist.yaml"
            value = ai.resolve_api_key({"GOOGLE_API_KEY": " env-only "}, missing)
            self.assertEqual(value, "env-only")
            # An unreadable path is only consulted when no environment key exists.
            self.assertIsNone(ai.resolve_api_key({}, missing))

    def test_dsh_ref_is_scoped_and_supports_yaml_scalars(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            credentials = Path(tmp) / "credentials.yaml"
            credentials.write_text(
                "\n".join(
                    [
                        "version: 1",
                        "records:",
                        "  unrelated: secret-record-value",
                        "refs:",
                        "  OTHER_TOKEN: unrelated-ref-secret",
                        "  GOOGLE_API_KEY: 'single''quoted-key' # inline comment",
                        "other:",
                        "  GOOGLE_API_KEY: wrong-top-level",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            self.assertEqual(
                ai.resolve_api_key({}, credentials), "single'quoted-key"
            )
            self.assertEqual(
                ai.read_dsh_credential_ref(credentials, "DATABASE_URL"), None
            )

            escaped = Path(tmp) / "escaped.yaml"
            escaped.write_text(
                'refs:\n  GOOGLE_API_KEY: "double-quoted\\nkey"\n', encoding="utf-8"
            )
            self.assertEqual(ai.resolve_api_key({}, escaped), "double-quoted\nkey")

            nested_only = Path(tmp) / "nested.yaml"
            nested_only.write_text(
                "refs:\n  GROUP:\n    GOOGLE_API_KEY: nested-wrong\n",
                encoding="utf-8",
            )
            self.assertIsNone(ai.resolve_api_key({}, nested_only))

    def test_missing_key_error_is_safe(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(ai.CredentialError) as caught:
                ai.require_api_key(env={}, credentials_path=Path(tmp) / "missing.yaml")
            self.assertIn("GEMINI_API_KEY", str(caught.exception))


class JarAndJsonTests(unittest.TestCase):
    def test_load_block_names_and_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            jar = Path(tmp) / "client.jar"
            write_jar(jar, ["stone", "oak_planks", "acacia_door_bottom"])
            names = ai.load_block_names_from_jar(jar)
            self.assertEqual(names, ["acacia_door_bottom", "oak_planks", "stone"])
            source = ai.jar_source_metadata(jar, names)
            self.assertEqual(source["minecraft_version"], profiles.MINECRAFT_VERSION)
            self.assertEqual(source["jar_sha256"], hashlib.sha256(jar.read_bytes()).hexdigest())
            self.assertEqual(source["block_png_count"], 3)
            self.assertEqual(
                source["texture_names_sha256"],
                hashlib.sha256(b"acacia_door_bottom\noak_planks\nstone\n").hexdigest(),
            )
            bad = Path(tmp) / "bad.jar"
            bad.write_bytes(b"not a zip")
            with self.assertRaises(ai.PbrAiError):
                ai.load_block_names_from_jar(bad)

    def test_texture_names_hash_is_order_independent(self) -> None:
        self.assertEqual(
            ai.texture_names_sha256(["b", "a"]),
            ai.texture_names_sha256(["a", "b", "a"]),
        )
        self.assertEqual(
            ai.texture_names_sha256(["a", "b"]),
            hashlib.sha256(b"a\nb\n").hexdigest(),
        )

    def test_discover_client_jar_prefers_newest_non_sources(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            cache_dir = (
                home
                / "caches"
                / "fabric-loom"
                / "minecraftMaven"
                / "net"
                / "minecraft"
                / "minecraft-client-deobf"
                / profiles.MINECRAFT_VERSION
            )
            cache_dir.mkdir(parents=True)
            old = cache_dir / "old.jar"
            newest = cache_dir / "newest.jar"
            sources = cache_dir / "newest-sources.jar"
            old.write_bytes(b"old")
            newest.write_bytes(b"new")
            sources.write_bytes(b"sources")
            old_mtime = 1_700_000_000
            old.touch()
            os.utime(old, (old_mtime, old_mtime))
            os.utime(newest, (old_mtime + 10, old_mtime + 10))
            # Make the sources jar newest so exclusion is actually exercised.
            os.utime(sources, (old_mtime + 20, old_mtime + 20))
            self.assertEqual(ai.discover_client_jar(home), newest)

    def test_json_format_is_canonical_and_rejects_duplicate_keys(self) -> None:
        value = {"z": 1, "a": {"é": "café"}, "list": [3, 2, 1]}
        text = ai.json_text(value)
        self.assertTrue(text.endswith("\n"))
        self.assertNotIn("\r", text)
        self.assertEqual(json.loads(text), value)
        self.assertIn('  "a": {', text)
        self.assertIn("café", text)  # ensure_ascii=False
        self.assertLess(text.index('"a"'), text.index('"z"'))
        self.assertEqual(text, ai.json_text(value))

        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "dup.json"
            path.write_text('{"a": 1, "a": 2}', encoding="utf-8")
            with self.assertRaises(ai.CacheValidationError):
                ai.load_json_file(path)


class CacheValidationTests(unittest.TestCase):
    def test_valid_cache_passes(self) -> None:
        names = ["stone", "iron_block", "oak_leaves"]
        cache = synthetic_cache(names)
        ai.validate_cache(cache, names)
        ai.validate_cache(cache, names, expected_prompt_version=profiles.AI_PROMPT_VERSION)

    def test_missing_and_extra_names_are_rejected(self) -> None:
        names = ["stone", "iron_block"]
        cache = synthetic_cache(names)
        with self.assertRaises(ai.CacheValidationError) as missing:
            ai.validate_cache(cache, ["stone", "iron_block", "extra"])
        self.assertIn("missing", str(missing.exception))
        self.assertIn("extra", str(missing.exception))

        cache["textures"]["ghost_block"] = {
            "profile": "stone_rough",
            "confidence": 0.5,
            "reason": "not in jar",
        }
        with self.assertRaises(ai.CacheValidationError) as extra:
            ai.validate_cache(cache, names)
        self.assertIn("unknown extra", str(extra.exception))
        self.assertIn("ghost_block", str(extra.exception))

    def test_unknown_profile_and_malformed_entry_are_rejected(self) -> None:
        names = ["stone"]
        cache = synthetic_cache(names)
        cache["textures"]["stone"]["profile"] = "not_a_profile"
        with self.assertRaises(ai.CacheValidationError) as caught:
            ai.validate_cache(cache, names)
        self.assertIn("unknown profile", str(caught.exception))
        self.assertIn("not_a_profile", str(caught.exception))

        bad_confidence = synthetic_cache(names)
        bad_confidence["textures"]["stone"]["confidence"] = 1.5
        with self.assertRaises(ai.CacheValidationError) as conf:
            ai.validate_cache(bad_confidence, names)
        self.assertIn("malformed", str(conf.exception))

        empty_reason = synthetic_cache(names)
        empty_reason["textures"]["stone"]["reason"] = "   "
        with self.assertRaises(ai.CacheValidationError):
            ai.validate_cache(empty_reason, names)

    def test_source_metadata_and_schema_are_checked(self) -> None:
        names = ["stone", "iron_block"]
        cache = synthetic_cache(names)
        cache["schema"] = 2
        with self.assertRaises(ai.CacheValidationError) as schema:
            ai.validate_cache(cache, names)
        self.assertIn("schema must be 1", str(schema.exception))

        wrong_hash = synthetic_cache(names)
        wrong_hash["source"]["texture_names_sha256"] = "0" * 64
        with self.assertRaises(ai.CacheValidationError) as names_hash:
            ai.validate_cache(wrong_hash, names)
        self.assertIn("texture_names_sha256", str(names_hash.exception))

        wrong_jar = synthetic_cache(names)
        with self.assertRaises(ai.CacheValidationError) as jar_hash:
            ai.validate_cache(wrong_jar, names, expected_jar_sha256="b" * 64)
        self.assertIn("source.jar_sha256", str(jar_hash.exception))

        wrong_count = synthetic_cache(names)
        wrong_count["source"]["block_png_count"] = 3
        with self.assertRaises(ai.CacheValidationError) as count:
            ai.validate_cache(wrong_count, names)
        self.assertIn("block_png_count", str(count.exception))

    def test_review_flags_copper_rail_glass_and_lit_fixtures(self) -> None:
        textures = {
            "copper_bulb_lit_powered": {
                "profile": "metal_copper",
                "confidence": 0.99,
                "reason": "lit copper bulb",
            },
            "oxidized_copper": {
                "profile": "generic_decor",
                "confidence": 0.99,
                "reason": "brown block",
            },
            "powered_rail_on": {
                "profile": "foliage",
                "confidence": 0.99,
                "reason": "red and grey",
            },
            "furnace_front_on": {
                "profile": "stone_rough",
                "confidence": 0.60,
                "reason": "stone face",
            },
            "redstone_torch": {
                "profile": "emitter_glow",
                "confidence": 0.99,
                "reason": "lit torch",
            },
            "target_side": {
                "profile": "generic_decor",
                "confidence": 0.99,
                "reason": "target side",
            },
            "redstone_torch_off": {
                "profile": "redstone",
                "confidence": 0.99,
                "reason": "unlit torch assigned the emissive component profile",
            },
            "copper_lantern": {
                "profile": "metal_copper",
                "confidence": 0.99,
                "reason": "copper lantern wrongly left non-emissive",
            },
            "exposed_copper_lantern": {
                "profile": "metal_copper_lit",
                "confidence": 0.99,
                "reason": "lit copper lantern with patina and emission",
            },
            "amethyst_cluster": {
                "profile": "crystal",
                "confidence": 0.99,
                "reason": "luminous growth wrongly left non-emissive",
            },
            "creaking_heart_awake": {
                "profile": "plant_flesh",
                "confidence": 0.99,
                "reason": "awake heart wrongly left non-emissive",
            },
            "brown_candle": {
                "profile": "generic_decor",
                "confidence": 0.99,
                "reason": "wax fixture",
            },
            "copper_torch": {
                "profile": "emitter_glow",
                "confidence": 0.99,
                "reason": "lit copper torch",
            },
            "lightning_rod_on": {
                "profile": "emitter_bright",
                "confidence": 0.99,
                "reason": "powered white-hot rod",
            },
            "ice_crystal": {
                "profile": "crystal",
                "confidence": 0.99,
                "reason": "cutout crystalline ice shard",
            },
            "stone": {
                "profile": "stone_rough",
                "confidence": 0.99,
                "reason": "rock",
            },
        }
        review = ai.review_assignments(textures, low_confidence_threshold=0.75)
        self.assertEqual([row["name"] for row in review["low_confidence"]], ["furnace_front_on"])
        suspicious = {row["name"]: row["flags"] for row in review["suspicious"]}
        self.assertIn("copper_bulb_lit_powered", suspicious)
        self.assertIn("oxidized_copper", suspicious)
        self.assertIn("powered_rail_on", suspicious)
        self.assertIn("furnace_front_on", suspicious)
        self.assertIn("redstone_torch", suspicious)
        # target_side is an inert concentric-ring block, so a non-emissive
        # profile is correct; the unlit torch wrongly using `redstone` is the
        # inert/emissive mismatch this review heuristic must flag.
        self.assertNotIn("target_side", suspicious)
        self.assertIn("redstone_torch_off", suspicious)
        self.assertIn("copper_lantern", suspicious)
        self.assertNotIn("exposed_copper_lantern", suspicious)
        self.assertIn("amethyst_cluster", suspicious)
        self.assertIn("creaking_heart_awake", suspicious)
        self.assertIn("brown_candle", suspicious)
        self.assertNotIn("copper_torch", suspicious)
        self.assertNotIn("lightning_rod_on", suspicious)
        self.assertNotIn("ice_crystal", suspicious)
        self.assertNotIn("stone", suspicious)

    def test_review_flags_adversarial_semantic_refinements(self) -> None:
        wrong_profiles = {
            "candle_lit": "emitter_glow",
            "white_candle_lit": "emitter_glow",
            "glow_lichen": "emitter_glow",
            "vault_top_ejecting": "emitter_glow",
            "vault_top_ejecting_ominous": "emitter_glow",
            "piston_top": "metal_iron",
            "piston_top_sticky": "metal_iron",
            "piston_side": "metal_iron",
            "piston_inner": "metal_iron",
            "brewing_stand": "metal_iron",
            "piston_bottom": "metal_iron",
            "brewing_stand_base": "metal_iron",
            "stonecutter_side": "metal_iron",
            "stonecutter_bottom": "metal_iron",
            "enchanting_table_bottom": "wood_planks",
            "grindstone_pivot": "stone_smooth",
            "pumpkin_stem": "plant_flesh",
            "kelp": "plant_flesh",
            "kelp_plant": "plant_flesh",
            "bone_block_side": "plant_flesh",
            "bone_block_top": "plant_flesh",
            "hay_block_side": "plant_flesh",
            "hay_block_top": "plant_flesh",
            "turtle_egg": "plant_flesh",
            "frogspawn": "foliage",
            "cake_bottom": "plant_flesh",
            "cake_top": "plant_flesh",
            "cake_side": "plant_flesh",
            "copper_bulb_lit": "metal_copper",
        }
        wrong_textures = {
            name: {"profile": profile, "confidence": 0.99, "reason": "old mislabel"}
            for name, profile in wrong_profiles.items()
        }
        wrong_review = ai.review_assignments(wrong_textures)
        wrong_suspicious = {row["name"]: row["flags"] for row in wrong_review["suspicious"]}
        self.assertEqual(set(wrong_suspicious), set(wrong_profiles))
        self.assertIn("lit candle expected emitter_warm", wrong_suspicious["candle_lit"])
        self.assertIn("lit candle expected emitter_warm", wrong_suspicious["white_candle_lit"])
        self.assertTrue(any("emitter_bright" in flag for flag in wrong_suspicious["glow_lichen"]))
        self.assertTrue(any("generic_decor" in flag for flag in wrong_suspicious["vault_top_ejecting"]))
        self.assertTrue(
            any("generic_decor" in flag for flag in wrong_suspicious["vault_top_ejecting_ominous"])
        )
        self.assertTrue(any("wood_planks" in flag for flag in wrong_suspicious["piston_top"]))
        self.assertTrue(any("wood_planks" in flag for flag in wrong_suspicious["piston_top_sticky"]))
        self.assertTrue(any("generic_decor" in flag for flag in wrong_suspicious["brewing_stand"]))
        self.assertTrue(any("stone_rough" in flag for flag in wrong_suspicious["piston_bottom"]))
        self.assertTrue(any("stone_smooth" in flag for flag in wrong_suspicious["stonecutter_side"]))
        self.assertTrue(any("obsidian" in flag for flag in wrong_suspicious["enchanting_table_bottom"]))
        self.assertTrue(any("wood_planks" in flag for flag in wrong_suspicious["grindstone_pivot"]))
        self.assertTrue(any("foliage" in flag for flag in wrong_suspicious["kelp_plant"]))
        self.assertTrue(any("fabric" in flag for flag in wrong_suspicious["hay_block_side"]))
        self.assertTrue(any("generic_decor" in flag for flag in wrong_suspicious["frogspawn"]))
        self.assertTrue(
            any("metal_copper_lit" in flag for flag in wrong_suspicious["copper_bulb_lit"])
        )

        correct_profiles = {
            "candle_lit": "emitter_warm",
            "white_candle_lit": "emitter_warm",
            "candle": "wax_slime",
            "white_candle": "wax_slime",
            "glow_lichen": "emitter_bright",
            "vault_top_ejecting": "generic_decor",
            "vault_top_ejecting_ominous": "generic_decor",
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
            "cake_top": "generic_decor",
            "cake_side": "generic_decor",
            "sniffer_egg_very_cracked_south": "generic_decor",
            "sniffer_egg_very_cracked_top": "generic_decor",
            "sniffer_egg_very_cracked_west": "generic_decor",
            "copper_bulb_lit": "metal_copper_lit",
            "copper_lantern": "metal_copper_lit",
            "copper_bulb": "metal_copper",
        }
        correct_textures = {
            name: {"profile": profile, "confidence": 0.99, "reason": "reviewed material"}
            for name, profile in correct_profiles.items()
        }
        correct_review = ai.review_assignments(correct_textures)
        self.assertEqual(correct_review["low_confidence"], [])
        self.assertEqual(correct_review["suspicious"], [])


class GeminiClientAndClassificationTests(unittest.TestCase):
    def test_request_shape_uses_complete_catalog_and_valid_enum(self) -> None:
        secret = "fake-secret-key-for-shape-test"
        transport = RecordingTransport(
            lambda method, url, headers, body, timeout: gemini_envelope(
                classification_items(requested_names_from_request(body))
            )
        )
        client = ai.GeminiClient(
            secret,
            model="gemini-3.1-flash-lite",
            transport=transport,
            sleep=lambda _: None,
        )
        names = ["stone", "glass", "oak_leaves"]
        assignments = ai.classify_materials(client, names, batch_size=10, max_workers=1)
        self.assertEqual(set(assignments), set(names))
        self.assertEqual(len(transport.calls), 1)
        call = transport.calls[0]
        self.assertEqual(call["method"], "POST")
        self.assertTrue(
            call["url"].endswith("/models/gemini-3.1-flash-lite:generateContent")
        )
        self.assertEqual(call["headers"]["x-goog-api-key"], secret)
        self.assertNotIn(secret.encode(), call["body"])
        request = json.loads(call["body"].decode("utf-8"))
        config = request["generationConfig"]
        self.assertEqual(config["responseMimeType"], "application/json")
        self.assertEqual(
            config["responseSchema"]["properties"]["classifications"]["items"][
                "properties"
            ]["profile"]["enum"],
            list(profiles.PROFILE_ORDER),
        )
        system = request["systemInstruction"]["parts"][0]["text"]
        self.assertIn(profiles.AI_PROMPT_VERSION, system)
        for row in profiles.taxonomy_prompt_rows():
            self.assertIn(row["id"], system)
            self.assertIn(row["description"], system)
        self.assertEqual(requested_names_from_request(call["body"]), sorted(names))
        self.assertEqual(client.usage["requests"], 1)
        self.assertNotIn(secret, repr(client))

    def test_batching_concurrent_merge_covers_every_name_once(self) -> None:
        names = [f"synthetic_block_{index:03d}" for index in range(250)]
        seen_batches: list[list[str]] = []

        def handler(method, url, headers, body, timeout):
            requested = requested_names_from_request(body)
            seen_batches.append(requested)
            return gemini_envelope(
                classification_items(requested),
                prompt_tokens=len(requested),
                completion_tokens=2 * len(requested),
            )

        transport = RecordingTransport(handler)
        client = ai.GeminiClient(
            "fake-key", transport=transport, sleep=lambda _: None, max_attempts=1
        )
        result = ai.run_classification(
            client, names, batch_size=100, max_workers=3
        )
        self.assertEqual(len(result.assignments), 250)
        self.assertEqual(set(result.assignments), set(names))
        self.assertEqual(sorted(result.assignments), list(result.assignments))
        self.assertEqual(len(transport.calls), 3)
        self.assertEqual(sorted(len(batch) for batch in seen_batches), [50, 100, 100])
        flattened = [name for batch in seen_batches for name in batch]
        self.assertEqual(sorted(flattened), sorted(names))
        self.assertEqual(len(flattened), len(set(flattened)))
        self.assertEqual([row["index"] for row in result.batches], [0, 1, 2])
        self.assertEqual(client.usage["requests"], 3)
        self.assertEqual(client.usage["prompt_tokens"], 250)
        self.assertEqual(client.usage["completion_tokens"], 500)
        self.assertEqual(client.usage["total_tokens"], 750)

    def test_partial_unknown_profile_unknown_name_duplicate_and_missing_are_repaired(self) -> None:
        names = ["alpha", "beta", "gamma", "delta", "epsilon"]
        calls: list[list[str]] = []

        def handler(method, url, headers, body, timeout):
            requested = requested_names_from_request(body)
            calls.append(requested)
            if len(calls) == 1:
                return gemini_envelope(
                    [
                        {"name": "alpha", "profile": "stone_rough", "confidence": 0.9, "reason": "rock"},
                        {"name": "beta", "profile": "stone_rough", "confidence": 0.8, "reason": "rock"},
                        {"name": "gamma", "profile": "not_a_real_profile", "confidence": 0.9, "reason": "bad id"},
                        {"name": "ghost_texture", "profile": "glass", "confidence": 0.9, "reason": "not requested"},
                        {"name": "alpha", "profile": "glass", "confidence": 0.9, "reason": "duplicate"},
                    ]
                )
            return gemini_envelope(
                [
                    {"name": name, "profile": "stone_rough", "confidence": 0.85, "reason": "repaired rock"}
                    for name in requested
                ]
            )

        client = ai.GeminiClient(
            "fake-key",
            transport=RecordingTransport(handler),
            sleep=lambda _: None,
            max_attempts=1,
        )
        result = ai.run_classification(
            client, names, batch_size=10, max_workers=1, max_repair_rounds=2
        )
        self.assertEqual(len(calls), 2)
        self.assertEqual(set(calls[1]), {"delta", "epsilon", "gamma"})
        self.assertEqual(set(result.assignments), set(names))
        self.assertNotIn("ghost_texture", result.assignments)
        self.assertEqual(result.assignments["alpha"]["profile"], "stone_rough")
        self.assertEqual(result.repaired_entries, 3)
        self.assertEqual(result.rejected_items, 3)
        self.assertEqual(result.batches[0]["repair_requests"], 1)
        self.assertEqual(result.batches[0]["first_pass_valid"], 2)
        self.assertEqual(client.usage["requests"], 2)

    def test_persistent_unknown_profile_fails_after_repair_budget(self) -> None:
        names = ["alpha", "beta"]
        calls: list[list[str]] = []

        def handler(method, url, headers, body, timeout):
            requested = requested_names_from_request(body)
            calls.append(requested)
            return gemini_envelope(
                [
                    {"name": name, "profile": "made_up_profile", "confidence": 0.9, "reason": "nope"}
                    for name in requested
                ]
            )

        client = ai.GeminiClient(
            "fake-key",
            transport=RecordingTransport(handler),
            sleep=lambda _: None,
            max_attempts=1,
        )
        with self.assertRaises(ai.ClassificationError) as caught:
            ai.run_classification(
                client,
                names,
                batch_size=10,
                max_workers=1,
                max_repair_rounds=2,
                max_format_retries=1,
            )
        self.assertIn("2 texture name(s)", str(caught.exception))
        self.assertEqual(len(calls), 3)
        self.assertEqual(set(calls[1]), set(names))

    def test_malformed_structured_json_is_retried(self) -> None:
        names = ["stone"]
        calls = 0

        def handler(method, url, headers, body, timeout):
            nonlocal calls
            calls += 1
            if calls == 1:
                return raw_gemini_text("this is not JSON")
            return gemini_envelope(classification_items(requested_names_from_request(body)))

        client = ai.GeminiClient(
            "fake-key",
            transport=RecordingTransport(handler),
            sleep=lambda _: None,
            max_attempts=1,
        )
        result = ai.run_classification(
            client,
            names,
            batch_size=10,
            max_workers=1,
            max_format_retries=2,
        )
        self.assertIn(result.assignments["stone"]["profile"], profiles.PROFILES)
        self.assertEqual(result.batches[0]["format_retries"], 1)
        self.assertEqual(client.usage["requests"], 2)

    def test_http_429_is_retried_with_retry_after_and_counted(self) -> None:
        names = ["stone"]
        calls = 0
        sleeps: list[float] = []

        def handler(method, url, headers, body, timeout):
            nonlocal calls
            calls += 1
            if calls == 1:
                return ai.HttpResponse(
                    429,
                    b'{"error":{"message":"rate limited"}}',
                    {"retry-after": "0"},
                )
            return gemini_envelope(classification_items(requested_names_from_request(body)))

        client = ai.GeminiClient(
            "fake-key",
            transport=RecordingTransport(handler),
            sleep=sleeps.append,
            max_attempts=3,
        )
        assignments = ai.classify_materials(client, names, batch_size=10, max_workers=1)
        self.assertEqual(set(assignments), set(names))
        self.assertEqual(sleeps, [0.0])
        self.assertEqual(client.usage["requests"], 2)
        self.assertEqual(client.usage["total_tokens"], 140)

    def test_errors_and_repr_do_not_disclose_key(self) -> None:
        secret = "fake-secret-key-must-not-leak"

        def handler(method, url, headers, body, timeout):
            return ai.HttpResponse(
                400,
                json.dumps({"error": {"message": f"bad credential {secret}"}}).encode(),
                {},
            )

        client = ai.GeminiClient(
            secret,
            transport=RecordingTransport(handler),
            sleep=lambda _: None,
            max_attempts=1,
        )
        with self.assertRaises(ai.GeminiAPIError) as caught:
            ai.classify_materials(client, ["stone"], max_workers=1)
        self.assertNotIn(secret, str(caught.exception))
        self.assertIn("[REDACTED]", str(caught.exception))
        self.assertNotIn(secret, repr(client))
        self.assertNotIn(secret, str(client))

        def raising_transport(method, url, headers, body, timeout):
            raise ConnectionError(f"connection failed with {secret}")

        client2 = ai.GeminiClient(
            secret,
            transport=raising_transport,
            sleep=lambda _: None,
            max_attempts=2,
        )
        with self.assertRaises(ai.GeminiAPIError) as network:
            client2.generate_content(
                system_instruction="system", user_text=ai._user_prompt(["stone"])
            )
        self.assertNotIn(secret, str(network.exception))
        self.assertEqual(client2.usage["requests"], 2)

    def test_choose_model_fallback_and_list_models(self) -> None:
        models = ["gemini-2.5-flash", "other-model", "gemini-3.1-flash-lite"]
        self.assertEqual(ai.choose_model(models), "gemini-3.1-flash-lite")
        self.assertEqual(
            ai.choose_model(["gemini-2.5-flash", "other-model"]),
            "gemini-2.5-flash",
        )
        with self.assertRaises(ai.PbrAiError):
            ai.choose_model(["other-model"])

        def handler(method, url, headers, body, timeout):
            self.assertEqual(method, "GET")
            self.assertTrue(url.endswith("/models?pageSize=1000"))
            payload = {
                "models": [
                    {"name": "models/gemini-3.1-flash-lite", "supportedGenerationMethods": ["generateContent"]},
                    {"name": "models/embed-only", "supportedGenerationMethods": ["embedContent"]},
                    {"name": "models/gemini-2.5-flash", "supportedGenerationMethods": ["generateContent"]},
                ]
            }
            return ai.HttpResponse(200, json.dumps(payload).encode(), {})

        client = ai.GeminiClient(
            "fake-key", transport=RecordingTransport(handler), sleep=lambda _: None
        )
        self.assertEqual(
            client.list_models(), ["gemini-2.5-flash", "gemini-3.1-flash-lite"]
        )
        self.assertEqual(client.usage["requests"], 0)


class ReceiptAndCliTests(unittest.TestCase):
    def _fake_cache_and_names(self, tmp: Path):
        names = ["glass", "iron_block", "oak_leaves", "powered_rail_on", "stone"]
        profile_map = {
            "glass": "glass",
            "iron_block": "metal_iron",
            "oak_leaves": "foliage",
            "powered_rail_on": "rail",
            "stone": "stone_rough",
        }
        transport = RecordingTransport(
            lambda method, url, headers, body, timeout: gemini_envelope(
                classification_items(
                    requested_names_from_request(body),
                    profile_for=lambda name: profile_map[name],
                )
            )
        )
        return names, transport

    def test_rebuild_cli_rejects_no_key_and_from_cache_is_offline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = Path(tmp_str)
            names, transport = self._fake_cache_and_names(tmp)
            jar = tmp / "client.jar"
            write_jar(jar, names)
            secret = "fake-cli-secret-key-98765"
            cache_path = tmp / "material_proposals.json"
            receipt_path = tmp / "generation_receipt.json"
            fake_client = ai.GeminiClient(
                secret,
                model="gemini-3.1-flash-lite",
                transport=transport,
                sleep=lambda _: None,
                max_attempts=1,
            )

            stdout = io.StringIO()
            stderr = io.StringIO()
            with mock.patch.object(ai, "require_api_key", return_value=secret), mock.patch.object(
                ai, "GeminiClient", lambda key, model: fake_client
            ), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                exit_code = ai.main(
                    [
                        "--rebuild",
                        "--jar",
                        str(jar),
                        "--cache",
                        str(cache_path),
                        "--receipt",
                        str(receipt_path),
                        "--model",
                        "gemini-3.1-flash-lite",
                        "--batch-size",
                        "3",
                        "--workers",
                        "1",
                    ]
                )
            self.assertEqual(exit_code, 0, stderr.getvalue())
            self.assertTrue(cache_path.is_file())
            self.assertTrue(receipt_path.is_file())
            cache_bytes = cache_path.read_bytes()
            receipt_bytes = receipt_path.read_bytes()
            cache_text = cache_bytes.decode("utf-8")
            receipt_text = receipt_bytes.decode("utf-8")
            self.assertNotIn(secret, cache_text)
            self.assertNotIn(secret, receipt_text)
            self.assertNotIn(secret, stdout.getvalue())
            self.assertNotIn(secret, stderr.getvalue())
            self.assertNotIn("\r\n", cache_text)
            self.assertNotIn("\r\n", receipt_text)
            self.assertTrue(cache_text.endswith("\n"))
            self.assertTrue(receipt_text.endswith("\n"))
            cache = json.loads(cache_text)
            receipt = json.loads(receipt_text)
            self.assertEqual(cache_text, ai.json_text(cache))
            self.assertEqual(receipt_text, ai.json_text(receipt))
            self.assertEqual(len(cache["textures"]), len(names))
            self.assertEqual(receipt["model"], "gemini-3.1-flash-lite")
            self.assertEqual(receipt["prompt_version"], profiles.AI_PROMPT_VERSION)
            self.assertEqual(receipt["validation"]["mapped_textures"], len(names))
            self.assertEqual(receipt["batching"]["batches"], 2)
            self.assertEqual(receipt["usage"]["requests"], 2)
            self.assertNotIn("systemInstruction", receipt_text)
            self.assertNotIn(ai.REQUESTED_NAMES_MARKER, receipt_text)
            self.assertEqual(cache["usage"], receipt["usage"])
            self.assertEqual(receipt["review"]["suspicious"], [])
            self.assertIn("profile histogram (nonzero):", stdout.getvalue())
            self.assertIn("valid: 5 textures", stdout.getvalue())

            # Offline path: no key resolution, no HTTP client, no urlopen.
            offline_out = io.StringIO()
            offline_err = io.StringIO()
            with mock.patch.object(
                ai, "require_api_key", side_effect=AssertionError("offline path requested a key")
            ), mock.patch.object(
                ai, "GeminiClient", side_effect=AssertionError("offline path created a client")
            ), mock.patch(
                "urllib.request.urlopen", side_effect=AssertionError("offline path touched network")
            ), contextlib.redirect_stdout(offline_out), contextlib.redirect_stderr(offline_err):
                code = ai.main(
                    ["--from-cache", "--jar", str(jar), "--cache", str(cache_path)]
                )
            self.assertEqual(code, 0, offline_err.getvalue())
            self.assertIn("valid: 5 textures", offline_out.getvalue())
            self.assertIn("stone_rough: 1", offline_out.getvalue())
            self.assertIn("low-confidence assignments", offline_out.getvalue())
            self.assertIn("suspicious assignments", offline_out.getvalue())

            tampered = json.loads(cache_text)
            tampered["textures"]["stone"]["profile"] = "bogus_profile"
            bad_path = tmp / "tampered.json"
            ai.write_json_file(bad_path, tampered)
            tampered_out = io.StringIO()
            tampered_err = io.StringIO()
            with contextlib.redirect_stdout(tampered_out), contextlib.redirect_stderr(tampered_err):
                bad_code = ai.main(
                    ["--from-cache", "--jar", str(jar), "--cache", str(bad_path)]
                )
            self.assertEqual(bad_code, 2)
            self.assertIn("unknown profile", tampered_err.getvalue())
            self.assertNotIn(secret, tampered_err.getvalue())

    def test_receipt_low_confidence_summary_contains_no_prompts_or_key(self) -> None:
        names = ["stone"]
        transport = RecordingTransport(
            lambda method, url, headers, body, timeout: gemini_envelope(
                [
                    {
                        "name": "stone",
                        "profile": "stone_rough",
                        "confidence": 0.4,
                        "reason": "uncertain rock",
                    }
                ]
            )
        )
        client = ai.GeminiClient(
            "fake-receipt-key", transport=transport, sleep=lambda _: None, max_attempts=1
        )
        result = ai.run_classification(client, names, batch_size=10, max_workers=1)
        source = {
            "minecraft_version": profiles.MINECRAFT_VERSION,
            "jar_sha256": "c" * 64,
            "block_png_count": 1,
            "texture_names_sha256": ai.texture_names_sha256(names),
        }
        cache = ai.build_cache(
            model="gemini-3.1-flash-lite",
            assignments=result.assignments,
            source=source,
            usage=client.usage,
            generated_at="2026-12-21T10:00:00Z",
        )
        ai.validate_cache(cache, names)
        receipt = ai.build_receipt(
            cache=cache,
            result=result,
            batch_size=10,
            workers=1,
            low_confidence_threshold=0.75,
        )
        self.assertEqual(
            [row["name"] for row in receipt["review"]["low_confidence"]], ["stone"]
        )
        serialized = ai.json_text({"cache": cache, "receipt": receipt})
        self.assertNotIn("fake-receipt-key", serialized)
        self.assertNotIn(ai.REQUESTED_NAMES_MARKER, serialized)
        self.assertNotIn("systemInstruction", serialized)


class CommittedCacheTests(unittest.TestCase):
    CACHE_SHA256 = "d5372271281f130ceb75407a3f9478012486fa5edd8a04fe91824c6c9a495211"
    RECEIPT_SHA256 = "2111a575c3b5d434b5de2bc25c8931fec4e3dff19de94b4cb83a5f710fc37242"

    def test_committed_cache_receipt_hashes_and_review_are_clean(self) -> None:
        cache_path = REPO_ROOT / "resourcepack" / "ai" / "material_proposals.json"
        receipt_path = REPO_ROOT / "resourcepack" / "ai" / "generation_receipt.json"
        cache_bytes = cache_path.read_bytes()
        receipt_bytes = receipt_path.read_bytes()
        cache_sha = hashlib.sha256(cache_bytes).hexdigest()
        receipt_sha = hashlib.sha256(receipt_bytes).hexdigest()
        self.assertEqual(cache_sha, self.CACHE_SHA256)
        self.assertEqual(receipt_sha, self.RECEIPT_SHA256)
        self.assertNotIn(b"\r\n", cache_bytes)
        self.assertNotIn(b"\r\n", receipt_bytes)

        cache = ai.load_json_file(cache_path)
        receipt = ai.load_json_file(receipt_path)
        self.assertEqual(cache_bytes, ai.json_text(cache).encode("utf-8"))
        self.assertEqual(receipt_bytes, ai.json_text(receipt).encode("utf-8"))

        names = sorted(cache["textures"])
        self.assertEqual(len(names), 1322)
        ai.validate_cache(cache, names)
        self.assertEqual(receipt["cache_sha256"], cache_sha)
        lead = receipt["lead_review"]
        self.assertEqual(lead["cache_sha256_after"], cache_sha)
        self.assertEqual(lead["override_count"], len(lead["overrides"]))
        self.assertEqual(lead["override_count"], 81)
        self.assertEqual(len({row["name"] for row in lead["overrides"]}), 81)
        for row in lead["overrides"]:
            entry = cache["textures"][row["name"]]
            self.assertEqual(entry["profile"], row["reviewed_profile"], row["name"])
            self.assertEqual(entry["reason"], "Lead review override: " + row["reason"], row["name"])

        review = ai.review_assignments(cache["textures"])
        self.assertEqual(review["low_confidence"], receipt["review"]["low_confidence"])
        self.assertEqual(len(review["low_confidence"]), 56)
        self.assertEqual(review["suspicious"], [])
        self.assertEqual(receipt["review"]["suspicious"], [])
        assignments = {
            name: entry["profile"] for name, entry in cache["textures"].items()
        }
        self.assertEqual(
            receipt["review"]["profile_histogram"],
            {
                profile_id: count
                for profile_id, count in ai.profile_histogram(assignments).items()
                if count
            },
        )


if __name__ == "__main__":
    unittest.main()
