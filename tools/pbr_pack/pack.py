"""Deterministic Redstone PBR resource-pack builder, inspector and verifier.

Only the standard library plus ``profiles`` is imported at module load time;
Pillow/NumPy are loaded lazily inside build/verify workers.  Consequently
``python scripts/redstone_pbr_pack.py --help`` and ``inspect`` keep working in
a lightweight Python environment without image libraries.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import re
import sys
import tempfile
import time
import zipfile
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

from .optimizer import (
    OptimizerError,
    ZIP_DATE_TIME,
    ZIP_EXTERNAL_SYSTEM,
    ZIP_FILE_ATTRIBUTES,
    choose_zip_method,
    deterministic_zip,
    sha256_hex,
    write_bytes_atomic,
)
from .profiles import (
    AI_CACHE_PATH,
    AI_CACHE_SCHEMA,
    AI_PROMPT_VERSION,
    BLOCK_TEXTURE_PREFIX,
    BLOCK_TEXTURE_SUFFIX,
    DEFAULT_MANIFEST_PATH,
    DEFAULT_PACK_PATH,
    MANIFEST_ENTRY,
    MANIFEST_SCHEMA,
    MAX_FORMAT,
    MINECRAFT_VERSION,
    MIN_FORMAT,
    NORMAL_SUFFIX,
    PACK_DESCRIPTION,
    PACK_FORMAT,
    PACK_ICON_PATH,
    PACK_ID,
    PACK_FILE_NAME,
    PACK_NAME,
    PACK_VERSION,
    PROFILES,
    PROFILE_ORDER,
    RELOCATED_SIDECAR_PREFIX,
    REPO_ROOT,
    SPECULAR_SUFFIX,
    VANILLA_ASSET_PREFIX,
    profile_counts,
)

BLOCK_ENTRY_RE = re.compile(r"^assets/minecraft/textures/block/([^/]+)\.png$")
VANILLA_ATLAS_ENTRY = "assets/minecraft/atlases/blocks.json"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
REQUIRED_COUNT_KEYS = (
    "vanilla_assets",
    "vanilla_pngs",
    "block_textures",
    "specular_maps",
    "normal_maps",
    "relocated_sidecars",
    "animated_strips",
    "zip_entries",
)
MANIFEST_POLICY = {
    "vanilla_assets": "byte-identical",
    "vanilla_art": "byte-identical",
    "sidecar_layout": "relocated textures/labpbr/block (loader-preferred safe tree)",
    "pbr_standard": "LabPBR 1.3",
}


class PackError(RuntimeError):
    """A user-facing expected failure with a clean stderr/exit-code-2 path."""


# ---------------------------------------------------------------------------
# Path discovery, constants and small validation helpers
# ---------------------------------------------------------------------------


def default_gradle_user_home() -> Path:
    env = os.environ.get("GRADLE_USER_HOME")
    return Path(env) if env else Path.home() / ".gradle"


def client_jar_cache_dir(
    gradle_user_home: Path | str | None = None,
    version: str = MINECRAFT_VERSION,
) -> Path:
    home = Path(gradle_user_home) if gradle_user_home is not None else default_gradle_user_home()
    return (
        home
        / "caches"
        / "fabric-loom"
        / "minecraftMaven"
        / "net"
        / "minecraft"
        / "minecraft-client-deobf"
        / version
    )


def discover_client_jar(
    gradle_user_home: Path | str | None = None,
    version: str = MINECRAFT_VERSION,
) -> Path:
    """Return the newest client jar using the same order as labpbr_test_pack.py."""
    cache_dir = client_jar_cache_dir(gradle_user_home, version)
    candidates = [
        path
        for path in cache_dir.glob("*.jar")
        if path.is_file() and not path.name.endswith(("-sources.jar", "-javadoc.jar"))
    ]
    if not candidates:
        raise PackError(
            f"could not discover a Minecraft {version} client jar under {cache_dir}; "
            "pass --jar <minecraft-client-deobf-26.4.jar> or --gradle-user-home <dir>"
        )
    candidates.sort(key=lambda path: (path.stat().st_mtime_ns, path.name))
    return candidates[-1]


def default_workers() -> int:
    return max(1, min(8, os.cpu_count() or 1))


def pack_mcmeta() -> dict:
    return {
        "pack": {
            "pack_format": PACK_FORMAT,
            "min_format": list(MIN_FORMAT),
            "max_format": list(MAX_FORMAT),
            "description": PACK_DESCRIPTION,
        }
    }


def _json_bytes(payload: object) -> bytes:
    return (json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")


def pack_mcmeta_bytes() -> bytes:
    return _json_bytes(pack_mcmeta())


def manifest_pack_identity() -> dict:
    return {
        "name": PACK_NAME,
        "version": PACK_VERSION,
        "id": PACK_ID,
        "format": PACK_FORMAT,
        "min_format": list(MIN_FORMAT),
        "max_format": list(MAX_FORMAT),
        "description": PACK_DESCRIPTION,
    }


def _validate_zip_member_name(name: str, kind: str) -> None:
    if not isinstance(name, str) or not name:
        raise PackError(f"{kind} entry has an empty name")
    if "\x00" in name or "\\" in name or name.startswith("/") or ":" in name:
        raise PackError(f"{kind} entry has an unsafe name: {name!r}")
    parts = name.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise PackError(f"{kind} entry is not a normalized relative file path: {name!r}")


def _expected_frames(width: int, height: int) -> int:
    if height > width and height % width == 0:
        return height // width
    return 1


def _decode_png_dimensions(data: bytes, label: str) -> tuple[int, int]:
    if not isinstance(data, (bytes, bytearray)) or not bytes(data).startswith(PNG_SIGNATURE):
        raise PackError(f"{label} is not a PNG file")
    from PIL import Image

    try:
        with Image.open(io.BytesIO(data)) as image:
            if image.format != "PNG":
                raise PackError(f"{label} is not a PNG file")
            image.load()
            width, height = image.size
    except PackError:
        raise
    except Exception as exc:
        raise PackError(f"{label} cannot be decoded as a PNG: {exc}") from exc
    if width <= 0 or height <= 0:
        raise PackError(f"{label} has invalid dimensions {width}x{height}")
    return int(width), int(height)


def _load_icon_bytes(icon_path: Path) -> bytes:
    path = Path(icon_path)
    if not path.is_file():
        raise PackError(f"pack icon not found: {path} (pass --icon <valid PNG>)")
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise PackError(f"cannot read pack icon {path}: {exc}") from exc
    _decode_png_dimensions(data, f"pack icon {path}")
    return data


# ---------------------------------------------------------------------------
# Jar and AI-cache inputs
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class JarData:
    path: Path
    sha256: str
    size_bytes: int
    assets: dict[str, bytes]
    blocks: dict[str, bytes]
    block_names: tuple[str, ...]


@dataclass(frozen=True)
class AICacheInput:
    path: Path
    mapping: dict[str, str]
    model: str
    prompt_version: str
    canonical_sha256: str


def read_jar(jar_path: Path | str) -> JarData:
    """Read every non-directory ``assets/`` entry, preserving exact bytes."""
    path = Path(jar_path)
    if not path.is_file():
        raise PackError(f"client jar not found: {path}")
    try:
        jar_bytes = path.read_bytes()
    except OSError as exc:
        raise PackError(f"cannot read client jar {path}: {exc}") from exc
    assets: dict[str, bytes] = {}
    try:
        with zipfile.ZipFile(io.BytesIO(jar_bytes)) as archive:
            for info in archive.infolist():
                name = info.filename
                if info.is_dir() or name.endswith("/"):
                    continue
                if not name.startswith(VANILLA_ASSET_PREFIX):
                    continue
                _validate_zip_member_name(name, "jar asset")
                if name in assets:
                    raise PackError(f"duplicate asset entry in jar: {name}")
                try:
                    assets[name] = archive.read(info)
                except Exception as exc:
                    raise PackError(f"cannot read jar asset {name}: {exc}") from exc
    except PackError:
        raise
    except (zipfile.BadZipFile, OSError) as exc:
        raise PackError(f"not a readable zip/jar: {path}: {exc}") from exc
    if not assets:
        raise PackError(f"client jar has no non-directory assets/ entries: {path}")
    if VANILLA_ATLAS_ENTRY not in assets:
        raise PackError(
            f"client jar is missing the vanilla atlas definition {VANILLA_ATLAS_ENTRY}; "
            "the relocated-sidecar pack keeps the 26.4 vanilla atlas byte-identical"
        )
    assets = {name: assets[name] for name in sorted(assets)}
    blocks: dict[str, bytes] = {}
    for name, data in assets.items():
        match = BLOCK_ENTRY_RE.match(name)
        if match:
            blocks[match.group(1)] = data
    if not blocks:
        raise PackError(f"no top-level block PNGs ({BLOCK_TEXTURE_PREFIX}*.png) found in {path}")
    block_names = tuple(sorted(blocks))
    return JarData(
        path=path,
        sha256=sha256_hex(jar_bytes),
        size_bytes=len(jar_bytes),
        assets=assets,
        blocks=blocks,
        block_names=block_names,
    )


def sidecar_paths_for(block_name: str) -> tuple[str, str]:
    base = RELOCATED_SIDECAR_PREFIX + block_name
    return base + SPECULAR_SUFFIX, base + NORMAL_SUFFIX


def check_sidecar_collisions(jar: JarData) -> dict[str, str]:
    """Validate every generated sidecar path before any output is written.

    Returns generated sidecar path -> human label (e.g. ``"stone_s (specular)"``).
    """
    vanilla_paths = set(jar.assets)
    sidecars: dict[str, str] = {}
    for name in jar.block_names:
        spec_path, norm_path = sidecar_paths_for(name)
        for path, label in ((spec_path, "specular"), (norm_path, "normal")):
            if path in vanilla_paths:
                raise PackError(
                    f"sidecar path collision: {path} ({label} sidecar for {name!r}) "
                    "already exists as a vanilla asset"
                )
            if path in sidecars:
                raise PackError(
                    f"sidecar path collision: {path} ({label} for {name!r}) also belongs to {sidecars[path]}"
                )
            sidecars[path] = f"{name} ({label})"
    return sidecars


def canonical_ai_mapping_bytes(mapping: dict[str, str]) -> bytes:
    """Canonical compact sorted name->profile mapping hashed as the AI input digest."""
    ordered = {name: mapping[name] for name in sorted(mapping)}
    return json.dumps(ordered, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def load_ai_cache(ai_cache_path: Path | str, block_names: Sequence[str]) -> AICacheInput:
    """Strictly validate the AI cache against the exact block-name set."""
    path = Path(ai_cache_path)
    if not path.is_file():
        raise PackError(f"AI cache not found: {path}")
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise PackError(f"cannot read AI cache {path}: {exc}") from exc
    try:
        payload = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PackError(f"AI cache is not valid UTF-8 JSON ({path}): {exc}") from exc
    if not isinstance(payload, dict):
        raise PackError(f"AI cache root must be a JSON object: {path}")
    schema = payload.get("schema")
    if type(schema) is not int or schema != AI_CACHE_SCHEMA:
        raise PackError(f"AI cache schema must be {AI_CACHE_SCHEMA}, got {schema!r}")
    model = payload.get("model")
    prompt_version = payload.get("prompt_version")
    if not isinstance(model, str) or not model.strip():
        raise PackError("AI cache must contain a non-empty string 'model'")
    if not isinstance(prompt_version, str) or not prompt_version.strip():
        raise PackError("AI cache must contain a non-empty string 'prompt_version'")
    if prompt_version != AI_PROMPT_VERSION:
        raise PackError(
            f"AI cache prompt_version {prompt_version!r} does not match the taxonomy "
            f"{AI_PROMPT_VERSION!r}"
        )
    textures = payload.get("textures")
    if not isinstance(textures, dict):
        raise PackError("AI cache must contain a 'textures' object")

    mapping: dict[str, str] = {}
    for name, value in textures.items():
        if not isinstance(name, str) or not name:
            raise PackError(f"AI cache contains an invalid texture name: {name!r}")
        if isinstance(value, str):
            profile_id = value
        elif isinstance(value, dict):
            profile_id = value.get("profile")
        else:
            profile_id = None
        if not isinstance(profile_id, str) or profile_id not in PROFILES:
            raise PackError(
                f"AI cache entry {name!r} names unknown profile {profile_id!r}; "
                f"expected one of {', '.join(PROFILE_ORDER)}"
            )
        mapping[name] = profile_id

    expected = set(block_names)
    actual = set(mapping)
    missing = sorted(expected - actual)
    extra = sorted(actual - expected)
    if missing or extra:
        def preview(items: list[str]) -> str:
            shown = ", ".join(repr(item) for item in items[:8])
            if len(items) > 8:
                shown += f", ... (+{len(items) - 8} more)"
            return shown

        parts = []
        if missing:
            parts.append(f"missing {len(missing)} block name(s): {preview(missing)}")
        if extra:
            parts.append(f"extra {len(extra)} unknown name(s): {preview(extra)}")
        raise PackError("AI cache texture names do not match jar block PNGs: " + "; ".join(parts))
    canonical_digest = sha256_hex(canonical_ai_mapping_bytes(mapping))
    return AICacheInput(
        path=path,
        mapping=mapping,
        model=model,
        prompt_version=prompt_version,
        canonical_sha256=canonical_digest,
    )


def _relative_to_repo(path: Path | str) -> str:
    resolved = Path(path).resolve()
    try:
        relative = os.path.relpath(resolved, REPO_ROOT.resolve())
    except ValueError:
        return resolved.name
    posix = relative.replace("\\", "/")
    if posix == ".." or posix.startswith("../"):
        # Explicit test caches may live outside the checkout's temp tree.  The
        # manifest contract forbids '..'/absolute paths, so keep only the
        # cache's stable relative filename in that synthetic-only case.
        return resolved.name
    return posix


# ---------------------------------------------------------------------------
# Texture workers and atomic two-file commit
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class _BuiltTexture:
    name: str
    profile_id: str
    width: int
    height: int
    frames: int
    stats: dict[str, float | int]
    specular_png: bytes
    normal_png: bytes


@dataclass(frozen=True)
class BuildResult:
    zip_path: Path
    manifest_path: Path
    zip_size_bytes: int
    zip_sha256: str
    manifest_sha256: str
    counts: dict[str, int]
    profiles: dict[str, int]
    elapsed_seconds: float
    manifest: dict


def _build_one_texture(task: tuple[str, bytes, str]) -> _BuiltTexture:
    name, base_bytes, profile_id = task
    try:
        from PIL import Image

        from .analyzer import analyze_texture
        from .optimizer import encode_rgba_png

        material = PROFILES[profile_id]
        with Image.open(io.BytesIO(base_bytes)) as image:
            image.load()
            width, height = image.size
            result = analyze_texture(image, material)
        if result.profile != profile_id:
            raise PackError(f"analyzer returned profile {result.profile!r}, expected {profile_id!r}")
        specular_png = encode_rgba_png(result.specular, width, height)
        normal_png = encode_rgba_png(result.normal, width, height)
        return _BuiltTexture(
            name=name,
            profile_id=profile_id,
            width=int(width),
            height=int(height),
            frames=int(result.frames),
            stats=result.stats,
            specular_png=specular_png,
            normal_png=normal_png,
        )
    except PackError:
        raise
    except Exception as exc:
        raise PackError(f"failed to analyze/encode block texture {name!r} ({profile_id}): {exc}") from exc


def _prepare_temp_file(target: Path, data: bytes) -> Path:
    fd, temp_name = tempfile.mkstemp(prefix=target.name + ".", suffix=".tmp", dir=str(target.parent))
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
    except BaseException:
        try:
            temp_path.unlink()
        except OSError:
            pass
        raise
    return temp_path


def _commit_pair(
    output_path: Path,
    zip_bytes: bytes,
    manifest_path: Path,
    manifest_bytes: bytes,
) -> None:
    """Stage both files first, then replace finals with best-effort rollback."""
    if output_path.resolve() == manifest_path.resolve():
        raise PackError("--output and --manifest must be different files")
    try:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        manifest_path.parent.mkdir(parents=True, exist_ok=True)
        if output_path.exists() and not output_path.is_file():
            raise PackError(f"output path exists and is not a file: {output_path}")
        if manifest_path.exists() and not manifest_path.is_file():
            raise PackError(f"manifest path exists and is not a file: {manifest_path}")
        old_zip = output_path.read_bytes() if output_path.is_file() else None
        old_manifest = manifest_path.read_bytes() if manifest_path.is_file() else None
    except PackError:
        raise
    except OSError as exc:
        raise PackError(f"cannot prepare output paths: {exc}") from exc

    zip_temp: Path | None = None
    manifest_temp: Path | None = None
    try:
        zip_temp = _prepare_temp_file(output_path, zip_bytes)
        manifest_temp = _prepare_temp_file(manifest_path, manifest_bytes)
        try:
            os.replace(manifest_temp, manifest_path)
            manifest_temp = None
            os.replace(zip_temp, output_path)
            zip_temp = None
        except BaseException:
            # If the first replace succeeded and the second failed, put the old
            # pair (or absence) back so no mismatched/bad final zip is left.
            for target, old in ((manifest_path, old_manifest), (output_path, old_zip)):
                try:
                    if old is None:
                        if target.exists() and target.is_file():
                            target.unlink()
                    else:
                        write_bytes_atomic(target, old)
                except OSError:
                    pass
            raise
    except OSError as exc:
        raise PackError(f"cannot commit build outputs: {exc}") from exc
    finally:
        for temp_path in (zip_temp, manifest_temp):
            if temp_path is not None:
                try:
                    temp_path.unlink()
                except OSError:
                    pass


# ---------------------------------------------------------------------------
# Builder
# ---------------------------------------------------------------------------


def build_pack(
    jar_path: Path | str | None = None,
    ai_cache_path: Path | str | None = None,
    output_path: Path | str | None = None,
    manifest_path: Path | str | None = None,
    icon_path: Path | str | None = None,
    workers: int | None = None,
    gradle_user_home: Path | str | None = None,
) -> BuildResult:
    """Build the complete LabPBR pack plus its external manifest atomically."""
    started = time.perf_counter()
    if workers is None:
        workers = default_workers()
    if isinstance(workers, bool) or not isinstance(workers, int) or workers < 1:
        raise PackError("--workers must be a positive integer")

    jar = Path(jar_path) if jar_path is not None else discover_client_jar(gradle_user_home)
    cache = Path(ai_cache_path) if ai_cache_path is not None else AI_CACHE_PATH
    output = Path(output_path) if output_path is not None else DEFAULT_PACK_PATH
    manifest_out = Path(manifest_path) if manifest_path is not None else DEFAULT_MANIFEST_PATH
    icon = Path(icon_path) if icon_path is not None else PACK_ICON_PATH

    output_resolved = output.resolve()
    manifest_resolved = manifest_out.resolve()
    if output_resolved == manifest_resolved:
        raise PackError("--output and --manifest must be different files")
    input_labels = (
        ("client jar", jar, jar_path is not None),
        ("AI cache", cache, ai_cache_path is not None),
        ("pack icon", icon, icon_path is not None),
    )
    # Compare resolved paths even when optional defaults do not exist yet; the
    # real loader below produces the friendly missing-input error.
    for label, candidate, is_explicit in input_labels:
        candidate_resolved = candidate.resolve()
        if output_resolved == candidate_resolved:
            raise PackError(f"--output must not overwrite the {label}: {candidate}")
        if manifest_resolved == candidate_resolved:
            raise PackError(f"--manifest must not overwrite the {label}: {candidate}")

    jar_data = read_jar(jar)
    sidecars = check_sidecar_collisions(jar_data)
    ai_input = load_ai_cache(cache, jar_data.block_names)
    icon_bytes = _load_icon_bytes(icon)

    tasks = [(name, jar_data.blocks[name], ai_input.mapping[name]) for name in jar_data.block_names]
    if workers <= 1 or len(tasks) <= 1:
        built = [_build_one_texture(task) for task in tasks]
    else:
        with ThreadPoolExecutor(max_workers=min(workers, len(tasks))) as executor:
            built = list(executor.map(_build_one_texture, tasks))
    if [item.name for item in built] != list(jar_data.block_names):
        raise PackError("internal error: analyzed texture order diverged from sorted jar blocks")

    # Every jar asset (including the vanilla blocks atlas definition, any other
    # vanilla JSON and pack.mcmeta's own pack section) is copied byte-identically.
    # Generated maps live only under the relocated textures/labpbr/block/ tree,
    # which LabPbrAtlasLoader prefers and the vanilla block atlas never scans.
    entries: dict[str, bytes] = dict(jar_data.assets)
    manifest_textures: dict[str, dict] = {}
    for item in built:
        spec_path, norm_path = sidecar_paths_for(item.name)
        if spec_path not in sidecars or norm_path not in sidecars:
            raise PackError(f"internal error: sidecar path missing from collision table for {item.name!r}")
        # Re-check against the accumulating entry table so a future collision
        # with another asset class can never silently overwrite a vanilla file.
        for path in (spec_path, norm_path):
            if path in entries or path in ("pack.mcmeta", "pack.png", MANIFEST_ENTRY):
                raise PackError(f"entry path collision while assembling pack: {path}")
        entries[spec_path] = item.specular_png
        entries[norm_path] = item.normal_png
        manifest_textures[item.name] = {
            "profile": item.profile_id,
            "width": item.width,
            "height": item.height,
            "frames": item.frames,
            "base_sha256": sha256_hex(jar_data.blocks[item.name]),
            "specular": {
                "sha256": sha256_hex(item.specular_png),
                "size_bytes": len(item.specular_png),
                "stats": item.stats,
            },
            "normal": {
                "sha256": sha256_hex(item.normal_png),
                "size_bytes": len(item.normal_png),
                "stats": item.stats,
            },
        }

    vanilla_assets_count = len(jar_data.assets)
    for asset_name, asset_bytes in jar_data.assets.items():
        if entries.get(asset_name) != asset_bytes:
            raise PackError(f"internal error: vanilla jar asset was modified: {asset_name}")
    vanilla_pngs_count = sum(1 for name in jar_data.assets if name.endswith(".png"))
    block_count = len(built)
    counts = {
        "vanilla_assets": vanilla_assets_count,
        "vanilla_pngs": vanilla_pngs_count,
        "block_textures": block_count,
        "specular_maps": block_count,
        "normal_maps": block_count,
        "relocated_sidecars": len(sidecars),
        "animated_strips": sum(1 for item in built if item.frames > 1),
        "zip_entries": vanilla_assets_count + 2 * block_count + 3,
    }
    histogram = profile_counts(ai_input.mapping)
    manifest = {
        "schema": MANIFEST_SCHEMA,
        "pack": manifest_pack_identity(),
        "source_jar": {
            "filename": jar_data.path.name,
            "sha256": jar_data.sha256,
            "size_bytes": jar_data.size_bytes,
        },
        "ai_cache": {
            "path": _relative_to_repo(cache),
            "sha256": ai_input.canonical_sha256,
            "model": ai_input.model,
            "prompt_version": ai_input.prompt_version,
            "mapped_textures": len(ai_input.mapping),
        },
        "policy": dict(MANIFEST_POLICY),
        "counts": counts,
        "profiles": histogram,
        "textures": manifest_textures,
    }
    mcmeta_bytes = pack_mcmeta_bytes()
    manifest_bytes = _json_bytes(manifest)
    for name, data in (
        ("pack.mcmeta", mcmeta_bytes),
        ("pack.png", icon_bytes),
        (MANIFEST_ENTRY, manifest_bytes),
    ):
        if name in entries:
            raise PackError(f"generated pack entry would overwrite an existing entry: {name}")
        entries[name] = data
    if len(entries) != counts["zip_entries"]:
        raise PackError(
            f"internal error: assembled {len(entries)} entries, expected {counts['zip_entries']}"
        )

    try:
        # deterministic_zip normalizes/sorts again, rejects duplicates and
        # selects the smaller stored/deflated payload for every entry.
        zip_bytes = deterministic_zip(entries.items())
    except OptimizerError as exc:
        raise PackError(f"could not assemble deterministic ZIP: {exc}") from exc
    zip_sha = sha256_hex(zip_bytes)
    manifest_sha = sha256_hex(manifest_bytes)
    _commit_pair(output, zip_bytes, manifest_out, manifest_bytes)
    elapsed = time.perf_counter() - started
    return BuildResult(
        zip_path=output,
        manifest_path=manifest_out,
        zip_size_bytes=len(zip_bytes),
        zip_sha256=zip_sha,
        manifest_sha256=manifest_sha,
        counts=dict(counts),
        profiles=dict(histogram),
        elapsed_seconds=elapsed,
        manifest=manifest,
    )


# ---------------------------------------------------------------------------
# Inspect and built-in verification
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class InspectResult:
    zip_path: Path
    zip_size_bytes: int
    zip_sha256: str
    entry_count: int
    manifest: dict
    relocated_sidecars: int = 0
    legacy_block_sidecars: int = 0


def _read_zip_bytes(zip_path: Path | str) -> tuple[Path, bytes]:
    path = Path(zip_path)
    if not path.is_file():
        raise PackError(f"pack zip not found: {path}")
    try:
        return path, path.read_bytes()
    except OSError as exc:
        raise PackError(f"cannot read pack zip {path}: {exc}") from exc


def _validate_pack_mcmeta_bytes(data: bytes, label: str = "pack.mcmeta") -> None:
    """Require the exact plain vanilla-compatible pack.mcmeta document."""
    expected_bytes = pack_mcmeta_bytes()
    try:
        payload = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PackError(f"{label} is not valid UTF-8 JSON: {exc}") from exc
    _require(isinstance(payload, dict), f"{label} root must be a JSON object")
    assert isinstance(payload, dict)
    _require(
        "filter" not in payload,
        f"{label} must be plain vanilla-compatible metadata with no filter override "
        f"(found top-level key 'filter': {payload.get('filter')!r})",
    )
    extra_keys = sorted(set(payload) - {"pack"})
    _require(
        not extra_keys,
        f"{label} has unexpected top-level key(s): {extra_keys}; expected only 'pack'",
    )
    _require("pack" in payload, f"{label} is missing required 'pack' object")
    _require(
        payload.get("pack") == pack_mcmeta()["pack"],
        f"{label} pack section does not match the pinned 26.4 pack metadata",
    )
    _require(
        data == expected_bytes,
        f"{label} must equal pack.pack_mcmeta_bytes() exactly "
        f"(expected {len(expected_bytes)} bytes, got {len(data)})",
    )


def _legacy_block_sidecar_names(names: Sequence[str]) -> list[str]:
    """Return any _s/_n PNGs still sitting in the legacy textures/block tree."""
    return sorted(
        name
        for name in names
        if name.startswith(BLOCK_TEXTURE_PREFIX)
        and name.endswith(BLOCK_TEXTURE_SUFFIX)
        and name[: -len(BLOCK_TEXTURE_SUFFIX)].endswith(("_s", "_n"))
    )


def _relocation_layout_issues(
    entries: dict[str, bytes] | Sequence[str],
    textures: dict,
) -> tuple[list[str], set[str], set[str]]:
    """Validate the relocated sidecar tree against manifest texture names.

    Returns ``(issues, expected_relocated_sidecar_paths, legacy_block_sidecar_names)``.
    """
    name_set = set(entries)
    issues: list[str] = []
    expected_sidecars: set[str] = set()
    for name in textures:
        spec_path, norm_path = sidecar_paths_for(name)
        expected_sidecars.update((spec_path, norm_path))
        if spec_path not in name_set:
            issues.append(f"missing relocated specular sidecar {spec_path!r}")
        if norm_path not in name_set:
            issues.append(f"missing relocated normal sidecar {norm_path!r}")
        base_path = BLOCK_TEXTURE_PREFIX + name + BLOCK_TEXTURE_SUFFIX
        if base_path not in name_set:
            issues.append(f"missing base block texture {base_path!r} for relocated sidecar")
    relocated_entries = {
        name for name in name_set if name.startswith(RELOCATED_SIDECAR_PREFIX)
    }
    for name in sorted(relocated_entries - expected_sidecars):
        issues.append(f"unexpected entry in relocated sidecar tree: {name!r}")
    for name in sorted(expected_sidecars - relocated_entries):
        if name not in name_set:
            continue  # already reported as missing above
        issues.append(f"sidecar is not in the relocated tree: {name!r}")
    legacy = _legacy_block_sidecar_names(sorted(name_set))
    for name in legacy:
        issues.append(
            f"legacy block-tree sidecar {name!r} is forbidden; generated maps must live under "
            f"{RELOCATED_SIDECAR_PREFIX}"
        )
    return issues, expected_sidecars, set(legacy)


def inspect_pack(zip_path: Path | str) -> InspectResult:
    path, zip_bytes = _read_zip_bytes(zip_path)
    try:
        with zipfile.ZipFile(io.BytesIO(zip_bytes)) as archive:
            names = archive.namelist()
            if "pack.mcmeta" not in names:
                raise PackError(f"{path} is missing required root entry pack.mcmeta")
            if MANIFEST_ENTRY not in names:
                raise PackError(f"{path} has no {MANIFEST_ENTRY}")
            raw_manifest = archive.read(MANIFEST_ENTRY)
            raw_mcmeta = archive.read("pack.mcmeta")
    except PackError:
        raise
    except (zipfile.BadZipFile, OSError, KeyError) as exc:
        raise PackError(f"not a readable pack zip: {path}: {exc}") from exc
    try:
        manifest = json.loads(raw_manifest.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PackError(f"pack manifest is not valid UTF-8 JSON: {exc}") from exc
    if not isinstance(manifest, dict):
        raise PackError("pack manifest root must be a JSON object")
    if type(manifest.get("schema")) is not int or manifest.get("schema") != MANIFEST_SCHEMA:
        raise PackError(f"unsupported pack manifest schema: {manifest.get('schema')!r}")
    if not isinstance(manifest.get("pack"), dict) or not isinstance(manifest.get("counts"), dict):
        raise PackError("pack manifest is missing its 'pack' or 'counts' object")
    if manifest.get("policy") != MANIFEST_POLICY:
        raise PackError("pack manifest policy does not match the relocated-sidecar contract")
    if manifest.get("pack") != manifest_pack_identity():
        raise PackError("pack manifest identity does not match the pinned contract")
    _validate_pack_mcmeta_bytes(raw_mcmeta)
    counts = manifest["counts"]
    for key in REQUIRED_COUNT_KEYS:
        _require(
            type(counts.get(key)) is int and counts.get(key, -1) >= 0,
            f"manifest counts.{key} must be a non-negative integer",
        )
    extra_count_keys = sorted(set(counts) - set(REQUIRED_COUNT_KEYS))
    _require(
        not extra_count_keys,
        f"manifest counts has unexpected key(s): {extra_count_keys}",
    )
    textures = manifest.get("textures")
    _require(
        isinstance(textures, dict) and bool(textures),
        "pack manifest 'textures' must be a non-empty object",
    )
    assert isinstance(textures, dict)
    layout_issues, expected_sidecars, legacy_sidecars = _relocation_layout_issues(names, textures)
    _require(
        not layout_issues,
        "relocated sidecar tree is incomplete or has forbidden legacy entries: "
        + "; ".join(layout_issues[:5]),
    )
    _require(
        len(names) == counts["zip_entries"],
        f"manifest counts.zip_entries={counts['zip_entries']} disagrees with {len(names)} zip entries",
    )
    _require(
        counts["block_textures"] == len(textures),
        f"manifest counts.block_textures={counts['block_textures']} disagrees with "
        f"{len(textures)} manifest textures",
    )
    _require(
        counts["relocated_sidecars"] == len(expected_sidecars),
        f"manifest counts.relocated_sidecars={counts['relocated_sidecars']} disagrees with "
        f"{len(expected_sidecars)} relocated sidecar entries",
    )
    _require(
        counts["specular_maps"] == len(textures) and counts["normal_maps"] == len(textures),
        "manifest counts.specular_maps/normal_maps disagree with the manifest texture count",
    )
    return InspectResult(
        zip_path=path,
        zip_size_bytes=len(zip_bytes),
        zip_sha256=sha256_hex(zip_bytes),
        entry_count=len(names),
        manifest=manifest,
        relocated_sidecars=len(expected_sidecars),
        legacy_block_sidecars=len(legacy_sidecars),
    )


@dataclass(frozen=True)
class VerifyResult:
    zip_path: Path
    zip_sha256: str
    zip_size_bytes: int
    manifest_sha256: str
    counts: dict[str, int]
    textures_checked: int
    jar_checked: bool
    relocated_sidecars: int = 0
    legacy_block_sidecars: int = 0


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise PackError(message)


def _check_sha(value: object, label: str) -> str:
    _require(
        isinstance(value, str) and bool(SHA256_RE.fullmatch(value)),
        f"{label} must be a 64-character lowercase SHA-256 hex digest",
    )
    assert isinstance(value, str)
    return value


def _decode_rgba_sidecar(data: bytes, label: str, width: int, height: int) -> bytes:
    from PIL import Image

    if not data.startswith(PNG_SIGNATURE):
        raise PackError(f"{label} is not a PNG file")
    try:
        with Image.open(io.BytesIO(data)) as image:
            if image.format != "PNG":
                raise PackError(f"{label} is not a PNG file")
            if image.mode != "RGBA":
                raise PackError(f"{label} must be RGBA, got mode {image.mode!r}")
            if image.size != (width, height):
                raise PackError(
                    f"{label} is {image.size[0]}x{image.size[1]}, expected {width}x{height}"
                )
            image.load()
            return image.tobytes()
    except PackError:
        raise
    except Exception as exc:
        raise PackError(f"{label} cannot be decoded as RGBA PNG: {exc}") from exc


def _stats_difference(recorded: object, expected: dict[str, float | int]) -> list[str]:
    if not isinstance(recorded, dict):
        return ["<not a JSON object>"]
    differences = []
    for key, expected_value in expected.items():
        if key not in recorded:
            differences.append(f"{key}: missing")
        elif recorded[key] != expected_value:
            differences.append(f"{key}: manifest={recorded[key]!r} decoded={expected_value!r}")
    return differences


def verify_pack(zip_path: Path | str, jar_path: Path | str | None = None) -> VerifyResult:
    """Cross-check a built pack's metadata, hashes, maps, stats and optional jar."""
    path, zip_bytes = _read_zip_bytes(zip_path)
    zip_sha = sha256_hex(zip_bytes)
    zip_size = len(zip_bytes)
    try:
        with zipfile.ZipFile(io.BytesIO(zip_bytes)) as archive:
            infos = archive.infolist()
            names = [info.filename for info in infos]
            _require(len(names) == len(set(names)), "pack zip contains duplicate entry names")
            _require(
                all(not info.is_dir() and not info.filename.endswith("/") for info in infos),
                "pack zip contains directory entries",
            )
            _require(names == sorted(names), "pack zip entries are not in deterministic sorted order")
            for info in infos:
                _require(
                    info.date_time == ZIP_DATE_TIME,
                    f"entry {info.filename!r} does not use timestamp {ZIP_DATE_TIME}",
                )
                _require(
                    info.create_system == ZIP_EXTERNAL_SYSTEM and info.external_attr == ZIP_FILE_ATTRIBUTES,
                    f"entry {info.filename!r} does not use fixed Unix 0644 metadata",
                )
                _require(
                    info.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED),
                    f"entry {info.filename!r} uses unsupported ZIP method {info.compress_type}",
                )
                _require(not info.comment and not info.extra, f"entry {info.filename!r} has comment/extra metadata")
            bad = archive.testzip()
            _require(bad is None, f"pack zip CRC failure at entry {bad!r}")
            entries = {name: archive.read(name) for name in names}
    except PackError:
        raise
    except (zipfile.BadZipFile, OSError, KeyError) as exc:
        raise PackError(f"not a readable pack zip: {path}: {exc}") from exc

    for required in ("pack.mcmeta", "pack.png", MANIFEST_ENTRY):
        if required not in entries:
            raise PackError(f"pack zip is missing required root entry {required}")
    # Every entry must be either a vanilla asset (under assets/), a generated
    # relocated sidecar (also under assets/), or one of the three allowed root
    # files.  Unexpected/legacy sidecar placement is rejected below against the
    # manifest texture list and the relocated prefix.
    for name in entries:
        if not name.startswith(VANILLA_ASSET_PREFIX) and name not in ("pack.mcmeta", "pack.png", MANIFEST_ENTRY):
            raise PackError(f"unexpected non-asset entry in pack zip: {name!r}")
    for info in infos:
        expected_method = choose_zip_method(entries[info.filename])
        _require(
            info.compress_type == expected_method,
            f"entry {info.filename!r} does not use the smaller stored/deflated method {expected_method}",
        )

    # pack.mcmeta must be exactly the deterministic plain {pack} document with
    # no filter override; every jar asset (including the vanilla blocks atlas
    # definition) stays byte-identical.
    _validate_pack_mcmeta_bytes(entries["pack.mcmeta"])
    _decode_png_dimensions(entries["pack.png"], "pack.png")

    manifest_bytes = entries[MANIFEST_ENTRY]
    manifest_sha = sha256_hex(manifest_bytes)
    try:
        manifest = json.loads(manifest_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PackError(f"pack manifest is not valid UTF-8 JSON: {exc}") from exc
    _require(isinstance(manifest, dict), "pack manifest root must be a JSON object")
    _require(
        type(manifest.get("schema")) is int and manifest.get("schema") == MANIFEST_SCHEMA,
        f"pack manifest schema must be {MANIFEST_SCHEMA}",
    )
    _require(
        manifest.get("pack") == manifest_pack_identity(),
        "manifest pack identity/format/description does not match the pinned contract",
    )
    _require(
        manifest.get("policy") == MANIFEST_POLICY,
        "manifest policy does not match the pinned contract",
    )

    source = manifest.get("source_jar")
    _require(isinstance(source, dict), "manifest source_jar must be an object")
    assert isinstance(source, dict)
    _require(isinstance(source.get("filename"), str) and bool(source.get("filename")), "manifest source_jar.filename must be a non-empty string")
    _check_sha(source.get("sha256"), "manifest source_jar.sha256")
    _require(
        type(source.get("size_bytes")) is int and source.get("size_bytes", -1) >= 0,
        "manifest source_jar.size_bytes must be a non-negative integer",
    )

    ai_cache = manifest.get("ai_cache")
    _require(isinstance(ai_cache, dict), "manifest ai_cache must be an object")
    assert isinstance(ai_cache, dict)
    _require(isinstance(ai_cache.get("path"), str) and bool(ai_cache.get("path")), "manifest ai_cache.path must be a non-empty string")
    _check_sha(ai_cache.get("sha256"), "manifest ai_cache.sha256")
    _require(isinstance(ai_cache.get("model"), str) and bool(ai_cache.get("model")), "manifest ai_cache.model must be a non-empty string")
    _require(isinstance(ai_cache.get("prompt_version"), str) and bool(ai_cache.get("prompt_version")), "manifest ai_cache.prompt_version must be a non-empty string")
    _require(
        type(ai_cache.get("mapped_textures")) is int and ai_cache.get("mapped_textures", -1) >= 0,
        "manifest ai_cache.mapped_textures must be a non-negative integer",
    )

    counts = manifest.get("counts")
    _require(isinstance(counts, dict), "manifest counts must be an object")
    assert isinstance(counts, dict)
    for key in REQUIRED_COUNT_KEYS:
        _require(
            type(counts.get(key)) is int and counts.get(key, -1) >= 0,
            f"manifest counts.{key} must be a non-negative integer",
        )
    extra_count_keys = sorted(set(counts) - set(REQUIRED_COUNT_KEYS))
    _require(
        not extra_count_keys,
        f"manifest counts has unexpected key(s): {extra_count_keys}",
    )

    textures = manifest.get("textures")
    _require(isinstance(textures, dict) and bool(textures), "manifest textures must be a non-empty object")
    assert isinstance(textures, dict)
    profiles_histogram = manifest.get("profiles")
    _require(isinstance(profiles_histogram, dict), "manifest profiles must be a histogram object")

    layout_issues, expected_sidecar_tree, legacy_sidecars = _relocation_layout_issues(
        entries, textures
    )
    _require(
        not layout_issues,
        "relocated sidecar tree is incomplete or has forbidden legacy entries: "
        + "; ".join(layout_issues[:5]),
    )

    # These imports are deliberately here: inspect/--help never need Pillow/NumPy.
    try:
        import numpy as np
        from PIL import Image

        from .analyzer import CUTOUT_NORMAL, CUTOUT_SPECULAR, _stats_from_maps, analyze_texture
    except ImportError as exc:
        raise PackError(f"verify requires Pillow and NumPy: {exc}") from exc

    cutout_spec_array = np.asarray(CUTOUT_SPECULAR, dtype=np.uint8)
    cutout_norm_array = np.asarray(CUTOUT_NORMAL, dtype=np.uint8)
    profile_mapping: dict[str, str] = {}
    base_paths: set[str] = set()
    specular_paths: set[str] = set()
    normal_paths: set[str] = set()
    animated = 0

    for name in sorted(textures):
        record = textures[name]
        _require(isinstance(name, str) and bool(name) and "/" not in name and "\\" not in name, f"invalid texture name in manifest: {name!r}")
        _require(isinstance(record, dict), f"manifest texture {name!r} must be an object")
        assert isinstance(record, dict)
        profile_id = record.get("profile")
        _require(isinstance(profile_id, str) and profile_id in PROFILES, f"texture {name!r} has unknown profile {profile_id!r}")
        assert isinstance(profile_id, str)
        profile_mapping[name] = profile_id
        for key in ("width", "height", "frames"):
            _require(type(record.get(key)) is int and record.get(key, 0) > 0, f"texture {name!r} {key} must be a positive integer")
        width = record["width"]
        height = record["height"]
        frames = record["frames"]
        assert isinstance(width, int) and isinstance(height, int) and isinstance(frames, int)
        _require(frames == _expected_frames(width, height), f"texture {name!r} frames={frames} disagrees with {width}x{height} strip rule")
        if frames > 1:
            animated += 1

        base_path = BLOCK_TEXTURE_PREFIX + name + BLOCK_TEXTURE_SUFFIX
        spec_path, norm_path = sidecar_paths_for(name)
        base_paths.add(base_path)
        specular_paths.add(spec_path)
        normal_paths.add(norm_path)
        _require(base_path in entries, f"missing base block texture {base_path}")
        _require(spec_path in entries, f"missing specular sidecar {spec_path}")
        _require(norm_path in entries, f"missing normal sidecar {norm_path}")
        base_bytes = entries[base_path]
        _require(record.get("base_sha256") == sha256_hex(base_bytes), f"{name}: base_sha256 does not match the vanilla PNG bytes")
        spec_png = entries[spec_path]
        norm_png = entries[norm_path]
        for kind, sidecar_record, png_bytes in (
            ("specular", record.get("specular"), spec_png),
            ("normal", record.get("normal"), norm_png),
        ):
            _require(isinstance(sidecar_record, dict), f"{name}: {kind} manifest record must be an object")
            assert isinstance(sidecar_record, dict)
            _require(sidecar_record.get("sha256") == sha256_hex(png_bytes), f"{name}: {kind} sha256 does not match PNG bytes")
            _require(type(sidecar_record.get("size_bytes")) is int and sidecar_record.get("size_bytes") == len(png_bytes), f"{name}: {kind} size_bytes does not match PNG bytes")
            _require(isinstance(sidecar_record.get("stats"), dict), f"{name}: {kind} stats must be an object")

        # Decode the untouched base, re-run the deterministic analyzer and
        # verify both sidecar pixel buffers byte-for-byte plus all stats.
        try:
            with Image.open(io.BytesIO(base_bytes)) as base_image:
                base_image.load()
                if base_image.format != "PNG":
                    raise PackError(f"{name}: base block asset is not a PNG")
                if base_image.size != (width, height):
                    raise PackError(
                        f"{name}: base PNG is {base_image.size[0]}x{base_image.size[1]}, manifest says {width}x{height}"
                    )
                base_rgba = base_image.convert("RGBA").tobytes()
                expected_maps = analyze_texture(base_image, PROFILES[profile_id])
        except PackError:
            raise
        except Exception as exc:
            raise PackError(f"{name}: cannot decode/analyze base texture: {exc}") from exc
        _require(expected_maps.frames == frames, f"{name}: analyzer frame count {expected_maps.frames} disagrees with manifest {frames}")
        spec_raw = _decode_rgba_sidecar(spec_png, f"{name}_s.png", width, height)
        norm_raw = _decode_rgba_sidecar(norm_png, f"{name}_n.png", width, height)
        _require(spec_raw == expected_maps.specular, f"{name}: specular pixels do not match the deterministic analyzer output")
        _require(norm_raw == expected_maps.normal, f"{name}: normal pixels do not match the deterministic analyzer output")

        spec_array = np.frombuffer(spec_raw, dtype=np.uint8).reshape(-1, 4)
        norm_array = np.frombuffer(norm_raw, dtype=np.uint8).reshape(-1, 4)
        base_array = np.frombuffer(base_rgba, dtype=np.uint8).reshape(-1, 4)
        opaque = base_array[:, 3] > 0
        expected_stats = _stats_from_maps(spec_array, norm_array, opaque)
        _require(expected_stats == expected_maps.stats, f"{name}: analyzer stats disagree with the emitted maps")
        for kind, sidecar_record in (("specular", record["specular"]), ("normal", record["normal"])):
            diffs = _stats_difference(sidecar_record["stats"], expected_stats)
            _require(not diffs, f"{name}: {kind}.stats mismatch: {'; '.join(diffs[:5])}")

        # LabPBR safety invariants on every texel of the decoded maps.
        _require(not bool((spec_array[:, 3] == 255).any()), f"{name}: specular alpha uses reserved 255 emission sentinel")
        cutouts = ~opaque
        if cutouts.any():
            _require(
                bool(np.all(spec_array[cutouts] == cutout_spec_array)),
                f"{name}: cutout specular texels are not neutral/no-metal/no-emission",
            )
            _require(
                bool(np.all(norm_array[cutouts] == cutout_norm_array)),
                f"{name}: cutout normal texels are not flat/zero-height/no-AO",
            )
        _require(
            not bool(((spec_array[:, 1] >= 230) & cutouts).any()),
            f"{name}: a transparent texel is marked metallic",
        )

    expected_sidecars = specular_paths | normal_paths
    _require(
        expected_sidecars == expected_sidecar_tree,
        "manifest textures and relocated sidecar paths diverged",
    )
    expected_top_block_entries = base_paths
    actual_top_block_entries = {
        name
        for name in entries
        if name.startswith(BLOCK_TEXTURE_PREFIX)
        and name.endswith(BLOCK_TEXTURE_SUFFIX)
        and name.count("/") == 4
    }
    missing_top = sorted(expected_top_block_entries - actual_top_block_entries)
    extra_top = sorted(actual_top_block_entries - expected_top_block_entries)
    _require(not missing_top, f"pack is missing expected base block entries: {missing_top[:5]}")
    _require(
        not extra_top,
        f"pack contains unexpected textures/block entries (sidecars must be relocated): {extra_top[:5]}",
    )
    _require(
        not legacy_sidecars,
        f"pack contains forbidden legacy textures/block sidecars: {sorted(legacy_sidecars)[:5]}",
    )

    vanilla_asset_entries = {
        name for name in entries if name.startswith(VANILLA_ASSET_PREFIX) and name not in expected_sidecars
    }
    computed_counts = {
        "vanilla_assets": len(vanilla_asset_entries),
        "vanilla_pngs": sum(1 for name in vanilla_asset_entries if name.endswith(".png")),
        "block_textures": len(textures),
        "specular_maps": len(specular_paths),
        "normal_maps": len(normal_paths),
        "relocated_sidecars": len(expected_sidecars),
        "animated_strips": animated,
        "zip_entries": len(entries),
    }
    for key in REQUIRED_COUNT_KEYS:
        _require(
            counts.get(key) == computed_counts[key],
            f"manifest counts.{key}={counts.get(key)!r} disagrees with pack contents ({computed_counts[key]})",
        )
    _require(
        profiles_histogram == profile_counts(profile_mapping),
        "manifest profiles histogram disagrees with the per-texture profile assignments",
    )
    _require(
        ai_cache.get("mapped_textures") == len(textures),
        "manifest ai_cache.mapped_textures disagrees with texture count",
    )
    _require(
        ai_cache.get("sha256") == sha256_hex(canonical_ai_mapping_bytes(profile_mapping)),
        "manifest ai_cache.sha256 is not the canonical sorted mapping digest",
    )

    jar_checked = False
    if jar_path is not None:
        jar_data = read_jar(jar_path)
        _require(manifest["source_jar"]["filename"] == jar_data.path.name, "manifest source_jar.filename does not match --jar")
        _require(manifest["source_jar"]["sha256"] == jar_data.sha256, "manifest source_jar.sha256 does not match --jar")
        _require(manifest["source_jar"]["size_bytes"] == jar_data.size_bytes, "manifest source_jar.size_bytes does not match --jar")
        _require(set(textures) == set(jar_data.block_names), "manifest block texture names do not match --jar's top-level block PNGs")
        for sidecar_path in expected_sidecars:
            _require(sidecar_path not in jar_data.assets, f"generated sidecar path collides with a jar asset: {sidecar_path}")
        _require(set(vanilla_asset_entries) == set(jar_data.assets), "pack vanilla asset set does not match --jar's assets/ entries")
        for asset_name, asset_bytes in jar_data.assets.items():
            _require(
                entries.get(asset_name) == asset_bytes,
                f"vanilla asset is not byte-identical to --jar: {asset_name}",
            )
        _require(
            VANILLA_ATLAS_ENTRY in jar_data.assets,
            f"--jar is missing the vanilla blocks atlas definition {VANILLA_ATLAS_ENTRY}",
        )
        _require(counts.get("vanilla_assets") == len(jar_data.assets), "vanilla_assets count does not match --jar")
        _require(
            counts.get("vanilla_pngs") == sum(1 for name in jar_data.assets if name.endswith(".png")),
            "vanilla_pngs count does not match --jar",
        )
        _require(counts.get("block_textures") == len(jar_data.block_names), "block_textures count does not match --jar")
        _require(
            counts.get("relocated_sidecars") == len(expected_sidecars),
            "relocated_sidecars count does not match the generated relocated tree",
        )
        jar_checked = True

    return VerifyResult(
        zip_path=path,
        zip_sha256=zip_sha,
        zip_size_bytes=zip_size,
        manifest_sha256=manifest_sha,
        counts=dict(computed_counts),
        textures_checked=len(textures),
        jar_checked=jar_checked,
        relocated_sidecars=len(expected_sidecars),
        legacy_block_sidecars=len(legacy_sidecars),
    )


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="redstone_pbr_pack.py",
        description=(
            "Build, inspect and verify the deterministic RedstonePBR LabPBR 1.3 resource pack. "
            "Build is fully offline: every vanilla asset (including the vanilla blocks atlas "
            "definition and plain pack.mcmeta) stays byte-identical, and every block PNG gets "
            "deterministic specular (_s) and normal (_n) sidecars under the relocated "
            f"{RELOCATED_SIDECAR_PREFIX} tree preferred by LabPbrAtlasLoader, from the "
            "validated AI profile cache."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "examples:\n"
            "  python scripts/redstone_pbr_pack.py build --jar <client.jar> --ai-cache <cache.json> "
            f"--icon <pack.png> --output dist/{PACK_FILE_NAME} --manifest <manifest.json> --workers 8\n"
            f"  python scripts/redstone_pbr_pack.py inspect --zip dist/{PACK_FILE_NAME}\n"
            f"  python scripts/redstone_pbr_pack.py verify --zip dist/{PACK_FILE_NAME} --jar <client.jar>\n"
        ),
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    p_build = subparsers.add_parser(
        "build",
        help="build the pack zip and external manifest from the client jar and strict AI cache",
    )
    p_build.add_argument("--jar", type=Path, default=None, help="Minecraft 26.4 client jar (default: newest Fabric Loom 26.4 cache jar)")
    p_build.add_argument("--ai-cache", type=Path, default=None, help=f"material proposal cache (default: {AI_CACHE_PATH})")
    p_build.add_argument("--output", type=Path, default=None, help=f"output pack zip (default: {DEFAULT_PACK_PATH})")
    p_build.add_argument("--manifest", type=Path, default=None, help=f"external manifest JSON (default: {DEFAULT_MANIFEST_PATH})")
    p_build.add_argument("--icon", type=Path, default=None, help=f"pack.png icon bytes (default: {PACK_ICON_PATH})")
    p_build.add_argument("--workers", type=int, default=None, help=f"parallel texture workers (default: {default_workers()})")
    p_build.add_argument("--gradle-user-home", type=Path, default=None, help="Gradle user home for default jar discovery")

    p_inspect = subparsers.add_parser("inspect", help="read a pack zip's manifest and print counts")
    p_inspect.add_argument("--zip", type=Path, default=None, help=f"pack zip (default: {DEFAULT_PACK_PATH})")

    p_verify = subparsers.add_parser("verify", help="cross-check a pack zip, optionally against the source jar")
    p_verify.add_argument("--zip", type=Path, default=None, help=f"pack zip (default: {DEFAULT_PACK_PATH})")
    p_verify.add_argument("--jar", type=Path, default=None, help="source client jar to verify byte-identical assets and identity")
    return parser


def _print_histogram(histogram: dict[str, int]) -> None:
    parts = [f"{profile_id}={histogram[profile_id]}" for profile_id in PROFILE_ORDER if histogram.get(profile_id, 0) > 0]
    print("profiles: " + (", ".join(parts) if parts else "(none)"))


def _print_build(result: BuildResult) -> None:
    counts = result.counts
    print(f"built: {result.zip_path}")
    print(f"bytes: {result.zip_size_bytes}")
    print(f"sha256: {result.zip_sha256}")
    print(f"manifest: {result.manifest_path} (sha256 {result.manifest_sha256})")
    print(
        "counts: "
        f"vanilla_assets={counts['vanilla_assets']}; "
        f"vanilla_pngs={counts['vanilla_pngs']}; "
        f"block_textures={counts['block_textures']}; specular_maps={counts['specular_maps']}; "
        f"normal_maps={counts['normal_maps']}; relocated_sidecars={counts['relocated_sidecars']}; "
        f"animated_strips={counts['animated_strips']}; "
        f"zip_entries={counts['zip_entries']}"
    )
    _print_histogram(result.profiles)
    print(f"elapsed: {result.elapsed_seconds:.2f}s")


def _print_inspect(result: InspectResult) -> None:
    manifest = result.manifest
    pack = manifest.get("pack") if isinstance(manifest.get("pack"), dict) else {}
    counts = manifest.get("counts") if isinstance(manifest.get("counts"), dict) else {}
    print(f"pack: {pack.get('name')} {pack.get('version')} ({pack.get('id')})")
    print(f"zip: {result.zip_path}")
    print(f"bytes: {result.zip_size_bytes}")
    print(f"sha256: {result.zip_sha256}")
    print(f"entries: {result.entry_count}")
    count_parts = [f"{key}={counts[key]}" for key in REQUIRED_COUNT_KEYS if key in counts]
    print("counts: " + (", ".join(count_parts) if count_parts else "(none)"))
    print(
        f"relocated sidecars: {result.relocated_sidecars} under {RELOCATED_SIDECAR_PREFIX}; "
        f"{result.legacy_block_sidecars} under {BLOCK_TEXTURE_PREFIX}"
    )
    profiles = manifest.get("profiles")
    if isinstance(profiles, dict):
        numeric = {str(k): v for k, v in profiles.items() if isinstance(v, int) and not isinstance(v, bool)}
        ordered = {pid: numeric.get(pid, 0) for pid in PROFILE_ORDER if pid in numeric}
        _print_histogram(ordered)
    for label, key in (("source jar", "source_jar"), ("ai cache", "ai_cache")):
        section = manifest.get(key)
        if isinstance(section, dict):
            if key == "source_jar":
                print(
                    f"{label}: {section.get('filename')} "
                    f"sha256={section.get('sha256')} size={section.get('size_bytes')}"
                )
            else:
                print(
                    f"{label}: {section.get('path')} sha256={section.get('sha256')} "
                    f"model={section.get('model')} prompt={section.get('prompt_version')} "
                    f"mapped={section.get('mapped_textures')}"
                )


def _print_verify(result: VerifyResult) -> None:
    print(f"verify OK: {result.zip_path}")
    print(f"bytes: {result.zip_size_bytes}")
    print(f"sha256: {result.zip_sha256}")
    print(
        f"entries: {result.counts['zip_entries']}; block_textures={result.counts['block_textures']}; "
        f"textures_checked={result.textures_checked}"
    )
    print(f"source jar cross-check: {'OK' if result.jar_checked else 'skipped (no --jar)'}")
    print(
        "relocated sidecar tree OK: "
        f"{result.legacy_block_sidecars} under textures/block; "
        f"{result.relocated_sidecars} under textures/labpbr/block (never stitched)"
    )


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            result = build_pack(
                jar_path=args.jar,
                ai_cache_path=args.ai_cache,
                output_path=args.output,
                manifest_path=args.manifest,
                icon_path=args.icon,
                workers=args.workers,
                gradle_user_home=args.gradle_user_home,
            )
            _print_build(result)
            return 0
        if args.command == "inspect":
            target = args.zip if args.zip is not None else DEFAULT_PACK_PATH
            _print_inspect(inspect_pack(target))
            return 0
        if args.command == "verify":
            target = args.zip if args.zip is not None else DEFAULT_PACK_PATH
            _print_verify(verify_pack(target, args.jar))
            return 0
        raise PackError(f"unknown command: {args.command}")
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


__all__ = [
    "BuildResult",
    "InspectResult",
    "MANIFEST_POLICY",
    "PackError",
    "VerifyResult",
    "build_pack",
    "build_parser",
    "canonical_ai_mapping_bytes",
    "check_sidecar_collisions",
    "client_jar_cache_dir",
    "default_workers",
    "discover_client_jar",
    "inspect_pack",
    "load_ai_cache",
    "main",
    "pack_mcmeta",
    "pack_mcmeta_bytes",
    "read_jar",
    "sidecar_paths_for",
    "verify_pack",
]
