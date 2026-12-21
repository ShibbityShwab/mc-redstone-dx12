#!/usr/bin/env python3
"""Gemini semantic material classification for the Redstone PBR resource pack.

The classifier asks Google's Generative Language API to choose exactly one
material profile from :mod:`tools.pbr_pack.profiles` for every vanilla block
texture name.  The committed JSON cache is consumed offline by the pack
builder; nothing in this module's validation or cache-printing paths touches
the network.

No API key is ever logged, serialized, or included in an exception message.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import dataclasses
import datetime as _dt
import hashlib
import json
import math
import os
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path
from typing import Any, Callable, Iterable, Mapping, Sequence

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from tools.pbr_pack import profiles

# ---------------------------------------------------------------------------
# Public constants
# ---------------------------------------------------------------------------

AI_CACHE_SCHEMA = profiles.AI_CACHE_SCHEMA
PROMPT_VERSION = profiles.AI_PROMPT_VERSION

DEFAULT_MODEL = "gemini-3.1-flash-lite"
FALLBACK_MODELS = ("gemini-2.5-flash",)
MODEL_FALLBACKS = FALLBACK_MODELS
API_BASE = "https://generativelanguage.googleapis.com/v1beta"
KEY_ENV_ORDER = ("GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GENAI_API_KEY")
DSH_CREDENTIALS_RELPATH = Path(".dsh") / ".credentials.yaml"
DSH_REF_NAME = "GOOGLE_API_KEY"

DEFAULT_BATCH_SIZE = 120
DEFAULT_WORKERS = 3
DEFAULT_LOW_CONFIDENCE = 0.75
DEFAULT_MAX_REPAIR_ROUNDS = 4
DEFAULT_MAX_FORMAT_RETRIES = 3

DEFAULT_CACHE_PATH = profiles.AI_CACHE_PATH
DEFAULT_RECEIPT_PATH = profiles.AI_RECEIPT_PATH

BLOCK_TEXTURE_PREFIX = profiles.BLOCK_TEXTURE_PREFIX
BLOCK_TEXTURE_SUFFIX = profiles.BLOCK_TEXTURE_SUFFIX
BLOCK_TEXTURE_RE = re.compile(r"^assets/minecraft/textures/block/([^/]+)\.png$")
REQUESTED_NAMES_MARKER = "Requested block texture names (JSON array):"

_HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
_YAML_SIMPLE_KEY_RE = re.compile(r"^([A-Za-z0-9_.-]+)\s*:\s*(.*)$")


# ---------------------------------------------------------------------------
# Exceptions and result types
# ---------------------------------------------------------------------------


class PbrAiError(RuntimeError):
    """Base class for expected, user-facing AI-material failures."""


class CredentialError(PbrAiError):
    """No usable Google API key was found."""


class CacheValidationError(PbrAiError):
    """The material cache violates the shared PBR pack contract."""


class GeminiAPIError(PbrAiError):
    """The Generative Language API returned an error or was unreachable."""


class GeminiResponseError(PbrAiError):
    """A successful HTTP response did not contain usable structured output."""


class ClassificationError(PbrAiError):
    """The classifier could not obtain valid coverage for every texture name."""


@dataclasses.dataclass(frozen=True)
class HttpResponse:
    """Minimal transport response used by :class:`GeminiClient`."""

    status: int
    body: bytes
    headers: dict[str, str] = dataclasses.field(default_factory=dict)


@dataclasses.dataclass(frozen=True)
class ClassificationResult:
    """Merged classification plus deterministic per-batch return summaries."""

    assignments: dict[str, dict[str, Any]]
    batches: list[dict[str, Any]]
    repaired_entries: int
    rejected_items: int


Transport = Callable[[str, str, Mapping[str, str], bytes | None, float], HttpResponse]


# ---------------------------------------------------------------------------
# Credential discovery (environment first, then only refs.GOOGLE_API_KEY)
# ---------------------------------------------------------------------------


def default_credentials_path() -> Path:
    return Path.home() / DSH_CREDENTIALS_RELPATH


def _find_quoted_end(value: str, quote: str) -> int:
    escaped = False
    idx = 1
    while idx < len(value):
        ch = value[idx]
        if quote == '"' and escaped:
            escaped = False
            idx += 1
            continue
        if quote == '"' and ch == "\\":
            escaped = True
            idx += 1
            continue
        if ch == quote:
            if quote == "'" and idx + 1 < len(value) and value[idx + 1] == "'":
                idx += 2
                continue
            return idx
        idx += 1
    return -1


def _parse_yaml_scalar(raw: str) -> str | None:
    """Parse a one-line YAML scalar without constructing the whole document."""
    value = raw.strip()
    if not value or value.startswith("#"):
        return None
    if value[0] in ("'", '"'):
        quote = value[0]
        end = _find_quoted_end(value, quote)
        if end < 0:
            return None
        inner = value[1:end]
        if quote == "'":
            parsed = inner.replace("''", "'")
        else:
            try:
                parsed = json.loads('"' + inner + '"')
            except json.JSONDecodeError:
                return None
        return parsed if isinstance(parsed, str) and parsed else None
    # Plain scalar: a YAML comment starts only after whitespace.
    parsed = re.split(r"\s+#", value, maxsplit=1)[0].strip()
    if parsed in ("", "~", "null", "Null", "NULL"):
        return None
    return parsed


def read_dsh_credential_ref(
    credentials_path: Path | str | None = None,
    ref_name: str = DSH_REF_NAME,
) -> str | None:
    """Return only ``refs.<ref_name>`` from a DSH credentials YAML file.

    This deliberately scans just the top-level ``refs`` mapping instead of
    loading the entire document, so unrelated credential records and refs are
    never parsed, returned, or inspected.
    """
    path = Path(credentials_path) if credentials_path is not None else default_credentials_path()
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError):
        return None

    in_refs = False
    refs_indent = 0
    child_indent: int | None = None
    for raw_line in lines:
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw_line) - len(raw_line.lstrip(" "))
        if not in_refs:
            if indent == 0 and re.match(r"^refs\s*:\s*(?:#.*)?$", stripped):
                in_refs = True
                refs_indent = indent
                child_indent = None
            continue
        if indent <= refs_indent:
            break
        if child_indent is None:
            child_indent = indent
        if indent != child_indent:
            # A nested mapping value belongs to another ref; do not inspect it.
            continue
        match = _YAML_SIMPLE_KEY_RE.match(stripped)
        if not match or match.group(1) != ref_name:
            continue
        value = _parse_yaml_scalar(match.group(2))
        return value if value and value.strip() else None
    return None


def resolve_api_key(
    env: Mapping[str, str] | None = None,
    credentials_path: Path | str | None = None,
) -> str | None:
    """Resolve the Google API key in the contract's precedence order.

    Order: ``GEMINI_API_KEY``, ``GOOGLE_API_KEY``, ``GOOGLE_GENAI_API_KEY``,
    then ``refs.GOOGLE_API_KEY`` in ``~/.dsh/.credentials.yaml``.  Empty or
    whitespace-only environment values are treated as absent.  The credentials
    file is not opened at all when an environment key is present.
    """
    environment = os.environ if env is None else env
    for name in KEY_ENV_ORDER:
        value = environment.get(name)
        if isinstance(value, str) and value.strip():
            return value.strip()
    value = read_dsh_credential_ref(credentials_path, DSH_REF_NAME)
    return value.strip() if value and value.strip() else None


def require_api_key(
    env: Mapping[str, str] | None = None,
    credentials_path: Path | str | None = None,
) -> str:
    key = resolve_api_key(env=env, credentials_path=credentials_path)
    if not key:
        raise CredentialError(
            "No Google API key found; set GEMINI_API_KEY, GOOGLE_API_KEY, or "
            "GOOGLE_GENAI_API_KEY, or configure refs.GOOGLE_API_KEY in "
            "~/.dsh/.credentials.yaml (offline --from-cache validation needs no key)."
        )
    return key


# ---------------------------------------------------------------------------
# Jar metadata and canonical JSON helpers
# ---------------------------------------------------------------------------


def sha256_file(path: Path | str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_block_names_from_jar(jar_path: Path | str) -> list[str]:
    """Return sorted unique top-level block texture names from the client jar."""
    path = Path(jar_path)
    if not path.is_file():
        raise PbrAiError(f"client jar not found: {path}")
    names: list[str] = []
    seen_entries: set[str] = set()
    try:
        with zipfile.ZipFile(path) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                match = BLOCK_TEXTURE_RE.match(info.filename)
                if not match:
                    continue
                if info.filename in seen_entries:
                    raise PbrAiError(f"duplicate block PNG entry in jar: {info.filename}")
                seen_entries.add(info.filename)
                names.append(match.group(1))
    except zipfile.BadZipFile as exc:
        raise PbrAiError(f"not a readable zip/jar: {path}: {exc}") from exc
    if not names:
        raise PbrAiError(
            f"no top-level block PNGs found ({BLOCK_TEXTURE_PREFIX}*.png) in {path}"
        )
    names.sort()
    if len(set(names)) != len(names):
        raise PbrAiError(f"duplicate block texture names in jar: {path}")
    return names


def texture_names_sha256(names: Iterable[str]) -> str:
    """Hash sorted texture names as LF-joined UTF-8 text plus a trailing LF."""
    normalized = sorted(set(names))
    payload = ("\n".join(normalized) + "\n").encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def jar_source_metadata(
    jar_path: Path | str,
    names: Iterable[str] | None = None,
) -> dict[str, Any]:
    block_names = list(names) if names is not None else load_block_names_from_jar(jar_path)
    return {
        "minecraft_version": profiles.MINECRAFT_VERSION,
        "jar_sha256": sha256_file(jar_path),
        "block_png_count": len(block_names),
        "texture_names_sha256": texture_names_sha256(block_names),
    }


def default_gradle_user_home() -> Path:
    env = os.environ.get("GRADLE_USER_HOME")
    return Path(env) if env else Path.home() / ".gradle"


def discover_client_jar(
    gradle_user_home: Path | str | None = None,
    version: str = profiles.MINECRAFT_VERSION,
) -> Path:
    """Discover the newest Fabric Loom client jar, as labpbr_test_pack does."""
    home = Path(gradle_user_home) if gradle_user_home is not None else default_gradle_user_home()
    cache_dir = (
        home
        / "caches"
        / "fabric-loom"
        / "minecraftMaven"
        / "net"
        / "minecraft"
        / "minecraft-client-deobf"
        / version
    )
    candidates = [
        path
        for path in cache_dir.glob("*.jar")
        if path.is_file() and not path.name.endswith(("-sources.jar", "-javadoc.jar"))
    ]
    if not candidates:
        raise PbrAiError(
            f"could not discover a Minecraft {version} client jar under {cache_dir}; "
            "pass --jar <minecraft-client-deobf-26.4.jar> or --gradle-user-home <dir>"
        )
    candidates.sort(key=lambda path: (path.stat().st_mtime_ns, path.name))
    return candidates[-1]


def _no_duplicate_object_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise CacheValidationError(f"duplicate JSON object key: {key!r}")
        result[key] = value
    return result


def load_json_file(path: Path | str) -> Any:
    json_path = Path(path)
    try:
        text = json_path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        raise PbrAiError(f"cannot read JSON file {json_path}: {exc}") from None
    try:
        return json.loads(text, object_pairs_hook=_no_duplicate_object_pairs)
    except CacheValidationError:
        raise
    except json.JSONDecodeError as exc:
        raise CacheValidationError(f"invalid JSON in {json_path}: {exc}") from None


def json_text(value: Any) -> str:
    """Deterministic pretty JSON: sorted keys, 2-space indent, LF, trailing LF."""
    return json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n"


def write_json_file(path: Path | str, value: Any) -> None:
    json_path = Path(path)
    json_path.parent.mkdir(parents=True, exist_ok=True)
    json_path.write_bytes(json_text(value).encode("utf-8"))


# ---------------------------------------------------------------------------
# Cache validation and review helpers
# ---------------------------------------------------------------------------


def _is_finite_number(value: Any) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(float(value))
    )


def _is_nonnegative_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def _sample(items: Sequence[str], limit: int = 12) -> str:
    shown = ", ".join(items[:limit])
    return shown + (f", ... (+{len(items) - limit} more)" if len(items) > limit else "")


def validate_cache(
    cache: Mapping[str, Any],
    expected_names: Iterable[str] | None = None,
    *,
    expected_jar_sha256: str | None = None,
    expected_prompt_version: str | None = None,
) -> None:
    """Validate the schema and exact coverage of a material cache.

    Raises :class:`CacheValidationError` with all detected problems.  Returns
    normally only when the cache is valid.
    """
    errors: list[str] = []
    if not isinstance(cache, Mapping):
        raise CacheValidationError("cache root must be a JSON object")

    if cache.get("schema") != AI_CACHE_SCHEMA:
        errors.append(f"schema must be {AI_CACHE_SCHEMA}, got {cache.get('schema')!r}")

    model = cache.get("model")
    if not isinstance(model, str) or not model.strip():
        errors.append("model must be a non-empty string")
    prompt_version = cache.get("prompt_version")
    if not isinstance(prompt_version, str) or not prompt_version.strip():
        errors.append("prompt_version must be a non-empty string")
    elif expected_prompt_version is not None and prompt_version != expected_prompt_version:
        errors.append(
            f"prompt_version is {prompt_version!r}, expected {expected_prompt_version!r}"
        )
    generated_at = cache.get("generated_at")
    if not isinstance(generated_at, str) or not generated_at.strip():
        errors.append("generated_at must be a non-empty string")

    source = cache.get("source")
    if not isinstance(source, Mapping):
        errors.append("source must be a JSON object")
        source = {}
    if not isinstance(source.get("minecraft_version"), str) or not source.get("minecraft_version"):
        errors.append("source.minecraft_version must be a non-empty string")
    jar_sha = source.get("jar_sha256")
    if not isinstance(jar_sha, str) or not _HEX64_RE.fullmatch(jar_sha):
        errors.append("source.jar_sha256 must be a 64-character lowercase hex digest")
    elif expected_jar_sha256 is not None and jar_sha != expected_jar_sha256.lower():
        errors.append("source.jar_sha256 does not match the source jar")
    count = source.get("block_png_count")
    if not _is_nonnegative_int(count):
        errors.append("source.block_png_count must be a non-negative integer")
    names_sha = source.get("texture_names_sha256")
    if not isinstance(names_sha, str) or not _HEX64_RE.fullmatch(names_sha):
        errors.append(
            "source.texture_names_sha256 must be a 64-character lowercase hex digest"
        )

    usage = cache.get("usage")
    if not isinstance(usage, Mapping):
        errors.append("usage must be a JSON object")
        usage = {}
    for field in ("prompt_tokens", "completion_tokens", "total_tokens", "requests"):
        if not _is_nonnegative_int(usage.get(field)):
            errors.append(f"usage.{field} must be a non-negative integer")

    textures = cache.get("textures")
    if not isinstance(textures, Mapping) or not textures:
        errors.append("textures must be a non-empty JSON object")
        textures = {}

    bad_profiles: list[str] = []
    bad_entries: list[str] = []
    for name in sorted(textures):
        entry = textures[name]
        if not isinstance(name, str) or not name:
            bad_entries.append(repr(name))
            continue
        if not isinstance(entry, Mapping):
            bad_entries.append(name)
            continue
        profile_id = entry.get("profile")
        if not isinstance(profile_id, str) or profile_id not in profiles.PROFILES:
            bad_profiles.append(f"{name}={profile_id!r}")
        confidence = entry.get("confidence")
        if not _is_finite_number(confidence) or not 0.0 <= float(confidence) <= 1.0:
            bad_entries.append(name)
            continue
        reason = entry.get("reason")
        if not isinstance(reason, str) or not reason.strip():
            bad_entries.append(name)
    if bad_profiles:
        errors.append(f"unknown profile id(s): {_sample(bad_profiles)}")
    if bad_entries:
        errors.append(
            "malformed texture entr(y/ies) (need profile/confidence in [0,1]/non-empty reason): "
            + _sample(bad_entries)
        )

    if expected_names is not None:
        expected = set(expected_names)
        actual = set(textures)
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        if missing:
            errors.append(
                f"missing {len(missing)} expected texture name(s): {_sample(missing)}"
            )
        if extra:
            errors.append(
                f"unknown extra texture name(s) ({len(extra)}): {_sample(extra)}"
            )
        if _is_nonnegative_int(count) and count != len(expected):
            errors.append(
                f"source.block_png_count is {count}, expected {len(expected)}"
            )
        if isinstance(names_sha, str) and names_sha != texture_names_sha256(expected):
            errors.append(
                "source.texture_names_sha256 does not match the expected texture names"
            )

    if errors:
        raise CacheValidationError("; ".join(errors))


RAIL_TEXTURE_NAMES = frozenset(
    {
        "rail",
        "rail_corner",
        "powered_rail",
        "powered_rail_on",
        "activator_rail",
        "activator_rail_on",
        "detector_rail",
        "detector_rail_on",
    }
)

_ALWAYS_LIT_FIXTURES = frozenset(
    {
        "furnace_front_on",
        "blast_furnace_front_on",
        "smoker_front_on",
        "redstone_lamp_on",
        "campfire_log_lit",
        "soul_campfire_log_lit",
        "campfire_fire",
        "soul_campfire_fire",
        "torch",
        "soul_torch",
        "copper_torch",
        "lantern",
        "soul_lantern",
        "jack_o_lantern",
        "end_rod",
    }
)

_LUMINOUS_CRYSTAL_NAMES = frozenset(
    {
        "amethyst_cluster",
        "large_amethyst_bud",
        "medium_amethyst_bud",
        "small_amethyst_bud",
    }
)

_AWAKE_CREAKING_HEART_NAMES = frozenset(
    {
        "creaking_heart_awake",
        "creaking_heart_top_awake",
    }
)

_REDSTONE_TEXTURE_NAMES = frozenset(
    {
        "redstone_torch",
        "repeater_on",
        "comparator_on",
        "observer_back_on",
    }
)

# Inert/unlit redstone surfaces are valid inputs to the AI, but they must never
# be assigned an emissive profile by it.  The first classifier pass put the
# block-of-redstone, unlit lamp/torch, dust masks, unlit repeater/comparator
# bases, target rings, and the observer's unpowered back into the emissive
# `redstone` profile; this set lets the offline review flag that class of
# error without demanding emission from objects that do not glow.
_REDSTONE_INERT_TEXTURE_NAMES = frozenset(
    {
        "redstone_block",
        "redstone_dust_dot",
        "redstone_dust_line0",
        "redstone_dust_line1",
        "redstone_dust_overlay",
        "redstone_torch_off",
        "redstone_lamp",
        "repeater",
        "comparator",
        "target_side",
        "target_top",
        "observer_back",
    }
)

# Adversarial-review refinements: explicit expectations so the offline review
# helper flags the old mislabels (and any future accidental regression) rather
# than staying silent on them.
_REFINEMENT_EXPECTATIONS: dict[str, tuple[str, str]] = {
    "glow_lichen": ("emitter_bright", "glow lichen is a full-surface emitter expected emitter_bright"),
    "vault_top_ejecting": (
        "generic_decor",
        "dim vault_top_ejecting face expected non-emissive generic_decor",
    ),
    "vault_top_ejecting_ominous": (
        "generic_decor",
        "dim vault_top_ejecting face expected non-emissive generic_decor",
    ),
    "piston_top": ("wood_planks", "piston top is wooden planks, not solid metal"),
    "piston_top_sticky": ("wood_planks", "sticky piston top is wooden planks, not solid metal"),
    "piston_side": ("generic_decor", "piston side is mixed stone/wood decor, not solid metal"),
    "piston_inner": ("generic_decor", "piston inner plate is mixed stone/wood decor, not solid metal"),
    "brewing_stand": ("generic_decor", "brewing stand is mixed cobble/rod/bottle decor, not solid metal"),
    "piston_bottom": ("stone_rough", "piston bottom is rough cobblestone, not solid metal"),
    "brewing_stand_base": ("stone_rough", "brewing stand base is rough cobblestone, not solid metal"),
    "stonecutter_side": ("stone_smooth", "stonecutter side is a stone/wood base, not solid metal"),
    "stonecutter_bottom": ("stone_smooth", "stonecutter bottom is a smooth stone slab, not solid metal"),
    "stonecutter_saw": ("metal_iron", "stonecutter saw blade is the iron part"),
    "enchanting_table_bottom": ("obsidian", "enchanting table bottom is dark obsidian, not wood planks"),
    "grindstone_pivot": ("wood_planks", "grindstone pivot is brown wood grain, not polished stone"),
    "pumpkin_stem": ("foliage", "pumpkin stem is thin cutout foliage, not dense plant flesh"),
    "kelp": ("foliage", "kelp is a thin cutout aquatic plant, not dense plant flesh"),
    "kelp_plant": ("foliage", "kelp plant is a thin cutout aquatic plant, not dense plant flesh"),
    "bone_block_side": ("stone_smooth", "bone block side is white mineral, not plant flesh"),
    "bone_block_top": ("stone_smooth", "bone block top is white mineral, not plant flesh"),
    "hay_block_side": ("fabric", "hay bale side is woven straw fabric, not plant flesh"),
    "hay_block_top": ("fabric", "hay bale top is woven straw fabric, not plant flesh"),
    "turtle_egg": ("generic_decor", "turtle egg is an egg surface, not plant flesh"),
    "turtle_egg_slightly_cracked": (
        "generic_decor",
        "cracked turtle egg is an egg surface, not plant flesh",
    ),
    "turtle_egg_very_cracked": (
        "generic_decor",
        "cracked turtle egg is an egg surface, not plant flesh",
    ),
    "frogspawn": ("generic_decor", "frogspawn is a translucent egg mass, not foliage"),
    "cake_bottom": ("generic_decor", "cake face is food/frosting, not plant flesh"),
    "cake_inner": ("generic_decor", "cake face is food/frosting, not plant flesh"),
    "cake_side": ("generic_decor", "cake face is food/frosting, not plant flesh"),
    "cake_top": ("generic_decor", "cake face is food/frosting, not plant flesh"),
    "sniffer_egg_very_cracked_south": (
        "generic_decor",
        "cracked sniffer egg face is an egg shell like its generic_decor siblings",
    ),
    "sniffer_egg_very_cracked_top": (
        "generic_decor",
        "cracked sniffer egg face is an egg shell like its generic_decor siblings",
    ),
    "sniffer_egg_very_cracked_west": (
        "generic_decor",
        "cracked sniffer egg face is an egg shell like its generic_decor siblings",
    ),
}


def _is_lit_candle(name: str) -> bool:
    """True for the uncoloured candle_lit and every coloured *_candle_lit."""
    return name == "candle_lit" or name.endswith("_candle_lit")


def review_assignments(
    textures: Mapping[str, Mapping[str, Any]],
    *,
    low_confidence_threshold: float = DEFAULT_LOW_CONFIDENCE,
) -> dict[str, list[dict[str, Any]]]:
    """Return low-confidence rows and high-confidence heuristic review flags."""
    low_confidence: list[dict[str, Any]] = []
    suspicious: list[dict[str, Any]] = []
    for name in sorted(textures):
        entry = textures[name]
        profile_id = str(entry["profile"])
        confidence = float(entry["confidence"])
        item = {
            "name": name,
            "profile": profile_id,
            "confidence": confidence,
            "reason": str(entry.get("reason", "")),
        }
        if confidence < low_confidence_threshold:
            low_confidence.append(item)

        flags: list[str] = []
        is_copper_surface = (
            "copper" in name and not name.endswith("_ore") and name != "raw_copper_block"
            and name != "copper_torch"
        )
        if is_copper_surface:
            if "copper_lantern" in name:
                expected = "metal_copper_lit"
                if profile_id != expected:
                    flags.append("lit copper lantern expected metal_copper_lit")
            elif "copper_bulb" in name:
                expected = "metal_copper_lit" if "_bulb_lit" in name else "metal_copper"
                if profile_id != expected:
                    flags.append(f"copper bulb variant expected {expected}")
            elif profile_id not in ("metal_copper", "metal_copper_lit"):
                flags.append("copper surface expected metal_copper/metal_copper_lit")
        if name == "copper_torch" and profile_id != "emitter_glow":
            flags.append("lit copper torch expected emitter_glow")
        if name == "lightning_rod_on" and profile_id not in ("emitter_bright", "emitter_glow"):
            flags.append("powered white-hot lightning rod expected emitter_bright/emitter_glow")
        if name in _REDSTONE_TEXTURE_NAMES and profile_id != "redstone":
            flags.append("lit/active redstone component expected redstone")
        if (
            name in _REDSTONE_INERT_TEXTURE_NAMES
            and profile_id in profiles.PROFILES
            and profiles.PROFILES[profile_id].emission_mode != "none"
        ):
            flags.append("inert/unlit redstone surface must not use an emissive profile")
        if name in RAIL_TEXTURE_NAMES and profile_id != "rail":
            flags.append("transparent rail texture expected rail")
        if (
            name in ("glass", "glass_pane_top", "tinted_glass")
            or name.endswith("_stained_glass")
            or name.endswith("_stained_glass_pane_top")
        ) and profile_id != "glass":
            flags.append("glass surface expected glass")
        if name in ("water_still", "water_flow", "water_overlay") and profile_id != "water":
            flags.append("water texture expected water")
        if (
            name == "ice"
            or "packed_ice" in name
            or name.startswith(("frosted_ice_", "brittle_ice_", "icicle_"))
        ) and profile_id != "ice":
            flags.append("frozen-water texture expected ice")
        if name == "ice_crystal" and profile_id not in ("ice", "crystal"):
            flags.append("ice crystal shard expected ice or crystal")
        if name in _ALWAYS_LIT_FIXTURES and profile_id != "emitter_glow":
            flags.append("lit fixture expected emitter_glow")
        if _is_lit_candle(name) and profile_id != "emitter_warm":
            flags.append("lit candle expected emitter_warm")
        refinement = _REFINEMENT_EXPECTATIONS.get(name)
        if refinement is not None:
            expected, message = refinement
            if profile_id != expected:
                flags.append(f"{message} (expected {expected})")
        if name in _LUMINOUS_CRYSTAL_NAMES and profile_id != "crystal_lit":
            flags.append("luminous amethyst growth expected crystal_lit")
        if name in _AWAKE_CREAKING_HEART_NAMES and profile_id != "emitter_glow":
            flags.append("awake creaking-heart face expected emitter_glow")
        if (name == "candle" or name.endswith("_candle")) and profile_id != "wax_slime":
            flags.append("unlit wax candle expected wax_slime")
        if (name.endswith("_leaves") or name.endswith("_sapling")) and profile_id != "foliage":
            flags.append("cutout leaves/sapling expected foliage")
        if flags:
            suspicious.append({**item, "flags": flags})
    return {"low_confidence": low_confidence, "suspicious": suspicious}


def profile_histogram(assignments: Mapping[str, str]) -> dict[str, int]:
    """Full ordered profile histogram, including zero-count profiles."""
    return profiles.profile_counts(dict(assignments))


# ---------------------------------------------------------------------------
# Gemini HTTP client (stdlib transport, injectable for tests)
# ---------------------------------------------------------------------------


RETRYABLE_STATUS_CODES = frozenset({408, 429, 500, 502, 503, 504})
RESPONSE_SCHEMA: dict[str, Any] = {
    "type": "object",
    "properties": {
        "classifications": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "profile": {
                        "type": "string",
                        "enum": list(profiles.PROFILE_ORDER),
                    },
                    "confidence": {"type": "number"},
                    "reason": {"type": "string"},
                },
                "required": ["name", "profile", "confidence", "reason"],
            },
        }
    },
    "required": ["classifications"],
}


def _urllib_transport(
    method: str,
    url: str,
    headers: Mapping[str, str],
    body: bytes | None,
    timeout: float,
) -> HttpResponse:
    request = urllib.request.Request(url, data=body, headers=dict(headers), method=method)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            response_headers = {key.lower(): value for key, value in response.headers.items()}
            return HttpResponse(int(response.status), response.read(), response_headers)
    except urllib.error.HTTPError as exc:
        response_headers = {key.lower(): value for key, value in exc.headers.items()}
        return HttpResponse(int(exc.code), exc.read(), response_headers)


def _normalize_model_name(model: str) -> str:
    value = model.strip()
    if value.startswith("models/"):
        value = value[len("models/") :]
    if not value:
        raise PbrAiError("model name must be non-empty")
    return value


class GeminiClient:
    """Small JSON-only Generative Language API client.

    ``transport`` has the signature
    ``(method, url, headers, body, timeout) -> HttpResponse`` and defaults to
    stdlib ``urllib``.  Tests inject a fake transport, so no unit test touches
    the real API.
    """

    def __init__(
        self,
        api_key: str,
        model: str = DEFAULT_MODEL,
        *,
        base_url: str = API_BASE,
        transport: Transport | None = None,
        timeout: float = 120.0,
        max_attempts: int = 4,
        retry_base_seconds: float = 2.0,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        if not isinstance(api_key, str) or not api_key.strip():
            raise CredentialError("GeminiClient requires a non-empty API key")
        self._api_key = api_key.strip()
        self.model = _normalize_model_name(model)
        self._base_url = base_url.rstrip("/")
        self._transport: Transport = transport or _urllib_transport
        self._timeout = float(timeout)
        self._max_attempts = max(1, int(max_attempts))
        self._retry_base_seconds = max(0.0, float(retry_base_seconds))
        self._sleep = sleep
        self._usage_lock = threading.Lock()
        self._usage: dict[str, int] = {
            "prompt_tokens": 0,
            "completion_tokens": 0,
            "total_tokens": 0,
            "requests": 0,
        }

    def __repr__(self) -> str:
        return f"GeminiClient(model={self.model!r}, api_key='[REDACTED]')"

    __str__ = __repr__

    @property
    def usage(self) -> dict[str, int]:
        with self._usage_lock:
            return dict(self._usage)

    def reset_usage(self) -> None:
        with self._usage_lock:
            for key in self._usage:
                self._usage[key] = 0

    def _safe(self, value: Any) -> str:
        text = str(value).replace(self._api_key, "[REDACTED]")
        return text if len(text) <= 600 else text[:597] + "..."

    def _headers(self) -> dict[str, str]:
        return {
            "Accept": "application/json",
            "Content-Type": "application/json",
            "User-Agent": "redstone-pbr-ai-materials/1.0",
            "x-goog-api-key": self._api_key,
        }

    def _bump_requests(self) -> None:
        with self._usage_lock:
            self._usage["requests"] += 1

    def _record_usage(self, metadata: Any) -> None:
        if not isinstance(metadata, Mapping):
            return
        prompt = int(metadata.get("promptTokenCount", 0) or 0)
        candidates = int(metadata.get("candidatesTokenCount", 0) or 0)
        thoughts = int(metadata.get("thoughtsTokenCount", 0) or 0)
        completion = candidates + thoughts
        total_raw = metadata.get("totalTokenCount")
        if total_raw is not None:
            total = int(total_raw or 0)
            if total >= prompt:
                completion = max(completion, total - prompt)
            total = max(total, prompt + completion)
        else:
            total = prompt + completion
        with self._usage_lock:
            self._usage["prompt_tokens"] += prompt
            self._usage["completion_tokens"] += completion
            self._usage["total_tokens"] += total

    def _retry_delay(self, attempt: int, headers: Mapping[str, str]) -> float:
        retry_after = headers.get("retry-after") or headers.get("Retry-After")
        if retry_after:
            try:
                return min(60.0, max(0.0, float(retry_after)))
            except ValueError:
                pass
        return min(60.0, self._retry_base_seconds * (2 ** attempt))

    def _error_message(self, status: int, body: bytes) -> str:
        message = ""
        try:
            payload = json.loads(body.decode("utf-8"))
            if isinstance(payload, Mapping):
                error = payload.get("error")
                if isinstance(error, Mapping):
                    message = str(error.get("message", ""))
                elif error:
                    message = str(error)
        except (UnicodeError, json.JSONDecodeError):
            message = body.decode("utf-8", errors="replace").strip()
        return f"Gemini API HTTP {status}: {self._safe(message or 'request failed')}"

    def _http_request(
        self,
        method: str,
        url: str,
        body: bytes | None,
        *,
        count_request: bool,
    ) -> HttpResponse:
        last_message = "request failed"
        for attempt in range(self._max_attempts):
            if count_request:
                self._bump_requests()
            try:
                response = self._transport(method, url, self._headers(), body, self._timeout)
            except Exception as exc:  # transport/network failure
                last_message = f"Gemini transport error: {type(exc).__name__}: {self._safe(exc)}"
                if attempt + 1 < self._max_attempts:
                    self._sleep(self._retry_delay(attempt, {}))
                    continue
                raise GeminiAPIError(last_message) from None

            status = int(response.status)
            headers = {str(k).lower(): str(v) for k, v in (response.headers or {}).items()}
            if 200 <= status < 300:
                return response
            last_message = self._error_message(status, response.body)
            if status in RETRYABLE_STATUS_CODES and attempt + 1 < self._max_attempts:
                self._sleep(self._retry_delay(attempt, headers))
                continue
            raise GeminiAPIError(last_message)
        raise GeminiAPIError(last_message)

    def list_models(self) -> list[str]:
        """Return sorted model ids that support generateContent."""
        response = self._http_request(
            "GET",
            f"{self._base_url}/models?pageSize=1000",
            None,
            count_request=False,
        )
        try:
            payload = json.loads(response.body.decode("utf-8"))
        except (UnicodeError, json.JSONDecodeError) as exc:
            raise GeminiResponseError(f"Gemini model list was not JSON: {exc}") from None
        if not isinstance(payload, Mapping):
            raise GeminiResponseError("Gemini model list root was not an object")
        model_rows = payload.get("models", [])
        if not isinstance(model_rows, list):
            raise GeminiResponseError("Gemini model list had no models array")
        models: list[str] = []
        for row in model_rows:
            if not isinstance(row, Mapping):
                continue
            name = row.get("name")
            if not isinstance(name, str) or not name:
                continue
            if name.startswith("models/"):
                name = name[len("models/") :]
            methods = row.get("supportedGenerationMethods")
            if isinstance(methods, list) and "generateContent" not in methods:
                continue
            models.append(name)
        return sorted(set(models))

    def generate_content(
        self,
        *,
        system_instruction: str,
        user_text: str,
        response_schema: Mapping[str, Any] = RESPONSE_SCHEMA,
        temperature: float = 0.1,
        max_output_tokens: int = 16384,
    ) -> dict[str, Any]:
        """Call generateContent and return the decoded structured JSON object."""
        model_path = urllib.parse.quote(self.model, safe="-._")
        url = f"{self._base_url}/models/{model_path}:generateContent"
        request_payload = {
            "systemInstruction": {"parts": [{"text": system_instruction}]},
            "contents": [{"role": "user", "parts": [{"text": user_text}]}],
            "generationConfig": {
                "temperature": temperature,
                "maxOutputTokens": max_output_tokens,
                "responseMimeType": "application/json",
                "responseSchema": dict(response_schema),
            },
        }
        body = json.dumps(request_payload, ensure_ascii=False).encode("utf-8")
        response = self._http_request("POST", url, body, count_request=True)
        try:
            payload = json.loads(response.body.decode("utf-8"))
        except (UnicodeError, json.JSONDecodeError) as exc:
            raise GeminiResponseError(f"Gemini response envelope was not JSON: {exc}") from None
        if not isinstance(payload, Mapping):
            raise GeminiResponseError("Gemini response envelope root was not an object")
        self._record_usage(payload.get("usageMetadata"))

        feedback = payload.get("promptFeedback")
        if isinstance(feedback, Mapping) and feedback.get("blockReason"):
            raise GeminiResponseError(
                f"Gemini blocked the prompt: {self._safe(feedback.get('blockReason'))}"
            )
        candidates = payload.get("candidates")
        if not isinstance(candidates, list) or not candidates:
            raise GeminiResponseError("Gemini returned no candidates")
        candidate = candidates[0]
        if not isinstance(candidate, Mapping):
            raise GeminiResponseError("Gemini candidate was not an object")
        finish_reason = str(candidate.get("finishReason", ""))
        content = candidate.get("content")
        parts = content.get("parts") if isinstance(content, Mapping) else None
        if not isinstance(parts, list):
            parts = []
        text = "".join(
            str(part.get("text", ""))
            for part in parts
            if isinstance(part, Mapping) and not part.get("thought")
        ).strip()
        if not text:
            raise GeminiResponseError(
                f"Gemini returned no structured text (finishReason={finish_reason or 'unknown'})"
            )
        try:
            decoded = json.loads(text)
        except json.JSONDecodeError as exc:
            detail = "truncated output" if finish_reason == "MAX_TOKENS" else exc.msg
            raise GeminiResponseError(
                f"Gemini structured output was not valid JSON ({detail}; "
                f"finishReason={finish_reason or 'unknown'})"
            ) from None
        if not isinstance(decoded, dict):
            raise GeminiResponseError("Gemini structured output root was not an object")
        return decoded


def choose_model(
    available: Sequence[str],
    preferred: str = DEFAULT_MODEL,
    fallbacks: Sequence[str] = FALLBACK_MODELS,
) -> str:
    """Choose the preferred available model, then a listed fallback."""
    available_set = set(available)
    for candidate in (preferred, *fallbacks):
        if candidate in available_set:
            return candidate
    raise PbrAiError(
        f"None of the preferred models {[preferred, *fallbacks]} are available; "
        "pass --model with an id from --list-models"
    )


# ---------------------------------------------------------------------------
# Structured semantic classification
# ---------------------------------------------------------------------------

_SYSTEM_PROMPT = f"""You are a meticulous PBR material classifier for Minecraft Java {profiles.MINECRAFT_VERSION} block textures.
Assign every requested texture name to exactly one profile from the controlled taxonomy catalog below (prompt version: {PROMPT_VERSION}). Choose only a profile id that appears in the catalog; never invent or abbreviate an id.

Use the complete texture name, including face suffixes (_top, _side, _bottom) and state suffixes (_on, _lit, _off, _powered, _emissive, _active, _inactive, _ominous, _stageN, _overlay, _particle), together with your knowledge of the block surface the face shows. Classify the dominant visible material, not just the block's gameplay function. Use the full profile descriptions and their listed examples to resolve overlaps.

Tricky cases to handle carefully:
* Copper surfaces at every weathering stage (copper, exposed_copper, weathered_copper, oxidized_copper, and their cut/chiseled/grate/bars/chain/door/trapdoor/lightning_rod forms) use metal_copper for unlit fixtures; the analyzer itself separates bright copper metal from green-brown patina. Lit copper fixtures — all copper lantern variants (copper_lantern, exposed_copper_lantern, weathered_copper_lantern, oxidized_copper_lantern) and lit copper bulbs (names containing _copper_bulb_lit) — use metal_copper_lit. Unlit *_copper_bulb and *_copper_bulb_powered variants use metal_copper. Copper_torch is a lit torch on a stick, not a copper block surface: use emitter_glow. Copper ore and raw_copper_block follow the catalog descriptions.
* Active versus inactive: lit/active fixtures follow the emission profiles in the catalog. Every lit candle (candle_lit and all coloured *_candle_lit variants) uses emitter_warm: the whole small wax body emits softly and uniformly. Other localized lit cores (torches, soul torches, copper_torch, lanterns, fires, campfire_log_lit, soul_campfire_log_lit, *_furnace_front_on, *_smoker_front_on, *_blast_furnace_front_on, redstone_lamp_on, jack_o_lantern, end_rod, etc.) use emitter_glow; intrinsically luminous full surfaces (glowstone, shroomlight, sea_lantern, froglights, nether_portal, beacon, glow_lichen) use emitter_bright; lit copper fixtures use metal_copper_lit; crying_obsidian/sculk/lava/redstone use their named profiles. Powered lightning_rod_on is a white-hot fully emissive active state: use emitter_bright (or emitter_glow); ordinary lightning_rod and the exposed/weathered/oxidized rods use metal_copper. Dim non-luminous faces such as vault_top_ejecting and vault_top_ejecting_ominous are non-emissive generic_decor; never assign them emitter_glow. Unlit fixtures such as furnace_front, campfire_log, *_candle (candle and coloured variants without _lit) and redstone_torch_off use their underlying material/profile rather than an emissive one. All unlit wax candles (candle and *_candle, without _lit) use wax_slime. Only lit/active redstone components with bright red indicator pixels use redstone: redstone_torch, repeater_on, comparator_on, observer_back_on. Inert redstone_block, redstone dust dot/lines/overlay, unlit redstone_lamp, redstone_torch_off, unpowered repeater/comparator, target_side/top and observer_back are non-emissive stone/textile/generic profiles; redstone_lamp_on uses emitter_glow. Do not put redstone_torch in emitter_glow.
* Metal mislabels: wood/stone composites such as piston parts, brewing stand parts and stonecutter body faces are not solid iron. Piston top and top_sticky are wood_planks; piston side/inner and brewing_stand are generic_decor; piston_bottom and brewing_stand_base are stone_rough; stonecutter_side and stonecutter_bottom are stone_smooth; only stonecutter_saw stays metal_iron. All rail textures on transparent background (rail, rail_corner, powered_rail, powered_rail_on, activator_rail, activator_rail_on, detector_rail, detector_rail_on) use rail; its rail_steel mask makes only cool grey steel pixels iron metal while warm wood ties and red/gold accents remain dielectric and transparent pixels stay neutral cutouts.
* Enrichment consistency: enchanting_table_bottom is obsidian; grindstone_pivot is wood_planks; pumpkin_stem, kelp and kelp_plant are thin cutout foliage; bone_block_side/top are stone_smooth; hay_block_side/top are woven fabric; turtle_egg and its cracked variants, frogspawn, cake_bottom/inner/side/top and sniffer_egg_very_cracked_south/top/west are generic_decor.
* Glass, stained glass and glass pane tops use glass. Water still/flow/overlay use water. Ice, frosted/brittle/packed/blue ice and icicle forms use ice. Snow cover and powder snow use snow.
* Thin transparent cutout vegetation (leaves, saplings, flowers, grass, ferns, crops, vines, seagrass, coral fans, lily pads, mushrooms, roots, hanging growth) uses foliage unless the catalog explicitly describes a denser flesh/ground/emissive profile. Emissive plant states (cave_vines_lit, cave_vines_plant_lit, open_eyeblossom_emissive, firefly_bush_emissive, glow_lichen) use their emissive profile, not plain foliage. Wood faces use the appropriate wood profile, not foliage.

Confidence is a number from 0.0 to 1.0. Use confidence below {DEFAULT_LOW_CONFIDENCE} only when the profile choice is genuinely ambiguous. Reason must be a concise phrase of at most 18 words naming the visible material or surface evidence.

Complete controlled profile catalog (JSON rows with id and description):
{json.dumps(profiles.taxonomy_prompt_rows(), ensure_ascii=False, separators=(",", ":"))}

Return a JSON object with a "classifications" array containing one object per requested name, with the exact requested spelling, no duplicates, and no omissions. Each object must have exactly the fields name, profile, confidence, reason."""

_REPAIR_INSTRUCTION = (
    "Repair request: the previous answer omitted or returned invalid data for the names above. "
    "Return exactly one valid object for every listed name using only catalog profile ids and "
    "the required name/profile/confidence/reason fields. Do not return any other names."
)


def _user_prompt(names: Sequence[str], *, repair: bool = False) -> str:
    names_json = json.dumps(list(names), ensure_ascii=False)
    lines = [
        REQUESTED_NAMES_MARKER,
        names_json,
        _REPAIR_INSTRUCTION
        if repair
        else "Classify every requested texture name now; return exactly one object per name.",
    ]
    return "\n".join(lines)


def _extract_classifications(payload: Mapping[str, Any]) -> list[Any]:
    if not isinstance(payload, Mapping):
        raise GeminiResponseError("structured response root was not an object")
    items = payload.get("classifications")
    if not isinstance(items, list):
        raise GeminiResponseError("structured response is missing the classifications array")
    return items


def _classify_one_batch(
    client: Any,
    names: Sequence[str],
    *,
    max_repair_rounds: int,
    max_format_retries: int,
) -> tuple[dict[str, dict[str, Any]], dict[str, Any]]:
    requested = list(dict.fromkeys(names))
    requested_set = set(requested)
    valid: dict[str, dict[str, Any]] = {}
    report: dict[str, Any] = {
        "requested": len(requested),
        "first_pass_valid": 0,
        "repaired_entries": 0,
        "repair_requests": 0,
        "format_retries": 0,
        "rejected_items": 0,
    }
    if not requested:
        return {}, report

    pending = requested[:]
    round_index = 0
    while pending:
        if round_index > max_repair_rounds:
            sample = _sample(pending, limit=10)
            raise ClassificationError(
                f"could not classify {len(pending)} texture name(s) after "
                f"{max_repair_rounds} repair round(s): {sample}"
            )
        if round_index > 0:
            report["repair_requests"] += 1

        payload: Mapping[str, Any] | None = None
        last_error: GeminiResponseError | None = None
        for format_attempt in range(max_format_retries):
            if format_attempt > 0:
                report["format_retries"] += 1
            try:
                payload = client.generate_content(
                    system_instruction=_SYSTEM_PROMPT,
                    user_text=_user_prompt(pending, repair=round_index > 0),
                    response_schema=RESPONSE_SCHEMA,
                )
                items = _extract_classifications(payload)
                last_error = None
                break
            except GeminiResponseError as exc:
                last_error = exc
                if format_attempt + 1 >= max_format_retries:
                    raise ClassificationError(
                        f"invalid structured response after {max_format_retries} attempt(s): {exc}"
                    ) from None
        if last_error is not None or payload is None:
            raise ClassificationError(f"invalid structured response: {last_error}")
        if not isinstance(items, list):
            raise ClassificationError("classifications was not an array")

        seen_in_response: set[str] = set()
        for item in items:
            if not isinstance(item, Mapping):
                report["rejected_items"] += 1
                continue
            raw_name = item.get("name")
            if not isinstance(raw_name, str):
                report["rejected_items"] += 1
                continue
            name = raw_name.strip()
            if name not in requested_set:
                report["rejected_items"] += 1
                continue
            if name in valid or name in seen_in_response:
                report["rejected_items"] += 1
                continue
            profile_value = item.get("profile")
            if not isinstance(profile_value, str):
                report["rejected_items"] += 1
                continue
            profile_id = profile_value.strip()
            if profile_id not in profiles.PROFILES:
                report["rejected_items"] += 1
                continue
            confidence_value = item.get("confidence")
            if not _is_finite_number(confidence_value):
                report["rejected_items"] += 1
                continue
            confidence = float(confidence_value)
            if not 0.0 <= confidence <= 1.0:
                report["rejected_items"] += 1
                continue
            reason_value = item.get("reason")
            if not isinstance(reason_value, str):
                report["rejected_items"] += 1
                continue
            reason = " ".join(reason_value.split())
            if not reason:
                report["rejected_items"] += 1
                continue
            seen_in_response.add(name)
            valid[name] = {
                "profile": profile_id,
                "confidence": confidence,
                "reason": reason,
            }

        if round_index == 0:
            report["first_pass_valid"] = len(valid)
        round_index += 1
        pending = [name for name in requested if name not in valid]

    report["repaired_entries"] = len(valid) - int(report["first_pass_valid"])
    ordered = {name: valid[name] for name in requested if name in valid}
    return ordered, report


def run_classification(
    client: Any,
    names: Iterable[str],
    *,
    batch_size: int = DEFAULT_BATCH_SIZE,
    max_workers: int = DEFAULT_WORKERS,
    max_repair_rounds: int = DEFAULT_MAX_REPAIR_ROUNDS,
    max_format_retries: int = DEFAULT_MAX_FORMAT_RETRIES,
    progress: Callable[[int, int, Mapping[str, Any]], None] | None = None,
) -> ClassificationResult:
    """Classify *names* in concurrent batches and merge exact coverage."""
    if batch_size <= 0:
        raise ValueError("batch_size must be positive")
    if max_workers <= 0:
        raise ValueError("max_workers must be positive")
    if max_repair_rounds < 0:
        raise ValueError("max_repair_rounds must be non-negative")
    if max_format_retries <= 0:
        raise ValueError("max_format_retries must be positive")
    cleaned = [str(name) for name in names]
    if any(not name.strip() for name in cleaned):
        raise ValueError("texture names must be non-empty strings")
    all_names = sorted(set(cleaned))
    if not all_names:
        return ClassificationResult(assignments={}, batches=[], repaired_entries=0, rejected_items=0)

    chunks = [
        all_names[start : start + batch_size]
        for start in range(0, len(all_names), batch_size)
    ]
    total_batches = len(chunks)

    def work(index: int, chunk: Sequence[str]) -> tuple[int, dict[str, Any], dict[str, Any]]:
        assignments, report = _classify_one_batch(
            client,
            chunk,
            max_repair_rounds=max_repair_rounds,
            max_format_retries=max_format_retries,
        )
        report = {"index": index, **report}
        return index, assignments, report

    results: list[tuple[int, dict[str, Any], dict[str, Any]]] = []
    if max_workers == 1 or total_batches == 1:
        for index, chunk in enumerate(chunks):
            results.append(work(index, chunk))
            if progress is not None:
                progress(len(results), total_batches, results[-1][2])
    else:
        executor = concurrent.futures.ThreadPoolExecutor(
            max_workers=min(max_workers, total_batches),
            thread_name_prefix="pbr-ai",
        )
        try:
            futures = {
                executor.submit(work, index, chunk): index
                for index, chunk in enumerate(chunks)
            }
            for future in concurrent.futures.as_completed(futures):
                result = future.result()
                results.append(result)
                if progress is not None:
                    progress(len(results), total_batches, result[2])
        finally:
            executor.shutdown(wait=True, cancel_futures=True)

    results.sort(key=lambda row: row[0])
    merged: dict[str, dict[str, Any]] = {}
    reports: list[dict[str, Any]] = []
    for _index, assignments, report in results:
        for name in assignments:
            if name in merged:
                raise ClassificationError(f"internal coverage error: duplicate assignment for {name}")
        merged.update(assignments)
        reports.append(report)

    if set(merged) != set(all_names):
        missing = sorted(set(all_names) - set(merged))
        raise ClassificationError(
            f"classification coverage incomplete ({len(merged)}/{len(all_names)}); "
            f"missing: {_sample(missing, limit=10)}"
        )
    ordered = {name: merged[name] for name in sorted(merged)}
    return ClassificationResult(
        assignments=ordered,
        batches=reports,
        repaired_entries=sum(int(row.get("repaired_entries", 0)) for row in reports),
        rejected_items=sum(int(row.get("rejected_items", 0)) for row in reports),
    )


def classify_materials(
    client: Any,
    names: Iterable[str],
    *,
    batch_size: int = DEFAULT_BATCH_SIZE,
    max_workers: int = DEFAULT_WORKERS,
    max_repair_rounds: int = DEFAULT_MAX_REPAIR_ROUNDS,
    max_format_retries: int = DEFAULT_MAX_FORMAT_RETRIES,
    progress: Callable[[int, int, Mapping[str, Any]], None] | None = None,
) -> dict[str, dict[str, Any]]:
    """Return sorted ``name -> {profile, confidence, reason}`` for every name."""
    return run_classification(
        client,
        names,
        batch_size=batch_size,
        max_workers=max_workers,
        max_repair_rounds=max_repair_rounds,
        max_format_retries=max_format_retries,
        progress=progress,
    ).assignments


# ---------------------------------------------------------------------------
# Cache / receipt construction and CLI
# ---------------------------------------------------------------------------


def utc_now() -> str:
    return _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def build_cache(
    *,
    model: str,
    assignments: Mapping[str, Mapping[str, Any]],
    source: Mapping[str, Any],
    usage: Mapping[str, int],
    generated_at: str | None = None,
) -> dict[str, Any]:
    """Construct the contract schema-1 cache with sorted texture keys."""
    textures = {
        name: {
            "profile": str(assignments[name]["profile"]),
            "confidence": float(assignments[name]["confidence"]),
            "reason": " ".join(str(assignments[name]["reason"]).split()),
        }
        for name in sorted(assignments)
    }
    return {
        "schema": AI_CACHE_SCHEMA,
        "model": _normalize_model_name(model),
        "prompt_version": PROMPT_VERSION,
        "generated_at": generated_at or utc_now(),
        "source": {
            "minecraft_version": str(source["minecraft_version"]),
            "jar_sha256": str(source["jar_sha256"]),
            "block_png_count": int(source["block_png_count"]),
            "texture_names_sha256": str(source["texture_names_sha256"]),
        },
        "usage": {
            "prompt_tokens": int(usage.get("prompt_tokens", 0)),
            "completion_tokens": int(usage.get("completion_tokens", 0)),
            "total_tokens": int(usage.get("total_tokens", 0)),
            "requests": int(usage.get("requests", 0)),
        },
        "textures": textures,
    }


def build_receipt(
    *,
    cache: Mapping[str, Any],
    result: ClassificationResult,
    batch_size: int = DEFAULT_BATCH_SIZE,
    workers: int = DEFAULT_WORKERS,
    low_confidence_threshold: float = DEFAULT_LOW_CONFIDENCE,
) -> dict[str, Any]:
    """Build a prompt/key-free generation receipt with return summaries."""
    textures = cache["textures"]
    assignments = {name: entry["profile"] for name, entry in textures.items()}
    full_histogram = profile_histogram(assignments)
    review = review_assignments(
        textures, low_confidence_threshold=low_confidence_threshold
    )
    usage = dict(cache["usage"])
    return {
        "schema": 1,
        "model": cache["model"],
        "prompt_version": cache["prompt_version"],
        "generated_at": cache["generated_at"],
        "source": dict(cache["source"]),
        "usage": usage,
        "batching": {
            "batch_size": batch_size,
            "batches": len(result.batches),
            "workers": workers,
            "repair_requests": sum(int(row.get("repair_requests", 0)) for row in result.batches),
            "format_retries": sum(int(row.get("format_retries", 0)) for row in result.batches),
            "repaired_entries": result.repaired_entries,
            "rejected_items": result.rejected_items,
        },
        "validation": {
            "valid": True,
            "mapped_textures": len(textures),
            "profile_ids_valid": True,
            "names_exact_match": True,
        },
        "batches": [dict(row) for row in result.batches],
        "review": {
            "low_confidence_threshold": float(low_confidence_threshold),
            "low_confidence": review["low_confidence"],
            "suspicious": review["suspicious"],
            "profile_histogram": {
                profile_id: count
                for profile_id, count in full_histogram.items()
                if count
            },
        },
    }


def print_cache_summary(
    cache: Mapping[str, Any],
    *,
    cache_path: Path | str | None = None,
    low_confidence_threshold: float = DEFAULT_LOW_CONFIDENCE,
    stream: Any = None,
) -> dict[str, list[dict[str, Any]]]:
    """Print a compact offline summary; return the review lists for callers."""
    out = sys.stdout if stream is None else stream
    textures = cache["textures"]
    assignments = {name: entry["profile"] for name, entry in textures.items()}
    counts = profile_histogram(assignments)
    review = review_assignments(
        textures, low_confidence_threshold=low_confidence_threshold
    )
    if cache_path is not None:
        print(f"cache: {cache_path}", file=out)
    print(
        f"valid: {len(textures)} textures | model={cache['model']} | "
        f"prompt_version={cache['prompt_version']}",
        file=out,
    )
    source = cache["source"]
    print(
        f"source: minecraft={source['minecraft_version']} "
        f"jar_sha256={source['jar_sha256']} "
        f"names_sha256={source['texture_names_sha256']}",
        file=out,
    )
    usage = cache.get("usage", {})
    print(
        "usage: "
        f"requests={usage.get('requests', 0)} "
        f"prompt_tokens={usage.get('prompt_tokens', 0)} "
        f"completion_tokens={usage.get('completion_tokens', 0)} "
        f"total_tokens={usage.get('total_tokens', 0)}",
        file=out,
    )
    print("profile histogram (nonzero):", file=out)
    for profile_id in profiles.PROFILE_ORDER:
        count = counts[profile_id]
        if count:
            print(f"  {profile_id}: {count}", file=out)

    low_threshold = float(low_confidence_threshold)
    print(f"low-confidence assignments (<{low_threshold:.2f}): {len(review['low_confidence'])}", file=out)
    for item in review["low_confidence"]:
        print(
            f"  {item['name']}: {item['profile']} "
            f"confidence={item['confidence']:.2f} reason={item['reason']!r}",
            file=out,
        )
    if not review["low_confidence"]:
        print("  (none)", file=out)
    print(
        f"suspicious assignments (heuristic review): {len(review['suspicious'])}",
        file=out,
    )
    for item in review["suspicious"]:
        print(
            f"  {item['name']}: {item['profile']} "
            f"confidence={item['confidence']:.2f} "
            f"flags={' | '.join(item['flags'])} reason={item['reason']!r}",
            file=out,
        )
    if not review["suspicious"]:
        print("  (none)", file=out)
    return review


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python -m tools.pbr_pack.ai_materials",
        description=(
            "Validate or rebuild the Gemini semantic material-proposal cache. "
            "--from-cache is offline and never needs an API key."
        ),
    )
    parser.add_argument(
        "command",
        nargs="?",
        choices=("validate", "show", "rebuild"),
        default=None,
        help="validate/show the existing cache (default), or rebuild it with Gemini",
    )
    parser.add_argument(
        "--from-cache",
        action="store_true",
        help="validate and print the committed cache offline (no network, no key)",
    )
    parser.add_argument(
        "--rebuild",
        action="store_true",
        help="call Gemini for all jar textures and rewrite cache and receipt",
    )
    parser.add_argument("--jar", type=Path, default=None, help="Minecraft 26.4 client jar")
    parser.add_argument(
        "--gradle-user-home",
        type=Path,
        default=None,
        help="Gradle user home for client jar auto-discovery",
    )
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE_PATH)
    parser.add_argument("--receipt", type=Path, default=DEFAULT_RECEIPT_PATH)
    parser.add_argument(
        "--credentials-file",
        type=Path,
        default=None,
        help="DSH credentials YAML path (default: ~/.dsh/.credentials.yaml)",
    )
    parser.add_argument("--model", default=None, help=f"Gemini model id (default: {DEFAULT_MODEL})")
    parser.add_argument("--batch-size", type=int, default=DEFAULT_BATCH_SIZE)
    parser.add_argument("--workers", type=int, default=DEFAULT_WORKERS)
    parser.add_argument(
        "--max-repair-rounds",
        type=int,
        default=DEFAULT_MAX_REPAIR_ROUNDS,
    )
    parser.add_argument(
        "--low-confidence",
        type=float,
        default=DEFAULT_LOW_CONFIDENCE,
        help="review threshold in [0,1] for low-confidence assignments",
    )
    parser.add_argument(
        "--list-models",
        action="store_true",
        help="list generateContent-capable models using the configured key, then exit",
    )
    return parser


def _resolve_jar(args: argparse.Namespace) -> Path:
    if args.jar is not None:
        return args.jar
    return discover_client_jar(args.gradle_user_home)


def _run_validate(args: argparse.Namespace) -> int:
    jar_path = _resolve_jar(args)
    names = load_block_names_from_jar(jar_path)
    source = jar_source_metadata(jar_path, names)
    cache = load_json_file(args.cache)
    validate_cache(
        cache,
        names,
        expected_jar_sha256=source["jar_sha256"],
    )
    print_cache_summary(
        cache,
        cache_path=args.cache,
        low_confidence_threshold=args.low_confidence,
    )
    return 0


def _run_rebuild(args: argparse.Namespace) -> int:
    key = require_api_key(credentials_path=args.credentials_file)
    jar_path = _resolve_jar(args)
    names = load_block_names_from_jar(jar_path)
    source = jar_source_metadata(jar_path, names)

    if args.model is not None:
        chosen_model = _normalize_model_name(args.model)
    else:
        discovery_client = GeminiClient(key, model=DEFAULT_MODEL)
        available = discovery_client.list_models()
        chosen_model = choose_model(available)
    client = GeminiClient(key, model=chosen_model)

    def on_progress(done: int, total: int, report: Mapping[str, Any]) -> None:
        print(
            f"[batch {done}/{total}] requested={report['requested']} "
            f"first_pass_valid={report['first_pass_valid']} "
            f"repaired={report['repaired_entries']}",
            file=sys.stderr,
            flush=True,
        )

    result = run_classification(
        client,
        names,
        batch_size=args.batch_size,
        max_workers=args.workers,
        max_repair_rounds=args.max_repair_rounds,
        progress=on_progress,
    )
    cache = build_cache(
        model=chosen_model,
        assignments=result.assignments,
        source=source,
        usage=client.usage,
    )
    validate_cache(cache, names, expected_jar_sha256=source["jar_sha256"])
    receipt = build_receipt(
        cache=cache,
        result=result,
        batch_size=args.batch_size,
        workers=args.workers,
        low_confidence_threshold=args.low_confidence,
    )
    # Defence in depth: never serialize a key even if some future field leaks it.
    if key in json_text(cache) or key in json_text(receipt):
        raise PbrAiError("refusing to write cache/receipt containing the API key")
    write_json_file(args.cache, cache)
    write_json_file(args.receipt, receipt)
    print_cache_summary(
        cache,
        cache_path=args.cache,
        low_confidence_threshold=args.low_confidence,
    )
    print(f"receipt: {args.receipt}")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    if args.batch_size <= 0:
        parser.error("--batch-size must be positive")
    if args.workers <= 0:
        parser.error("--workers must be positive")
    if args.max_repair_rounds < 0:
        parser.error("--max-repair-rounds must be non-negative")
    if not 0.0 <= args.low_confidence <= 1.0:
        parser.error("--low-confidence must be in [0, 1]")

    wants_rebuild = args.rebuild or args.command == "rebuild"
    wants_validate = args.from_cache or args.command in ("validate", "show")
    if wants_rebuild and wants_validate:
        parser.error("choose either --from-cache/validate or rebuild, not both")
    if args.command is None and not args.from_cache and not args.rebuild and not args.list_models:
        wants_validate = True

    try:
        if args.list_models:
            key = require_api_key(credentials_path=args.credentials_file)
            client = GeminiClient(key)
            print("\n".join(client.list_models()))
            return 0
        if wants_rebuild:
            return _run_rebuild(args)
        return _run_validate(args)
    except PbrAiError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
