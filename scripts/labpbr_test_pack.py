#!/usr/bin/env python3
"""Build and install synthetic LabPBR test resource packs for the P-020c probes.

The synthetic packs generated here are deliberately extreme or category-guessed
test material: they are NOT photometric ground truth and must not be used as a
production PBR resource pack.  See docs/LABPBR-TEST-PACK-TOOL.md.

Subcommands:
    build      read vanilla block PNGs from the Fabric client jar and write LabPBRTest.zip
    install    back up options.txt (once) and add file/LabPBRTest.zip to resourcePacks
    uninstall  restore options.txt from the backup (or just remove the pack entry)
    status     print the current resourcePacks list and backup/zip presence

Requirements: Python 3.10+ and Pillow (PIL) for RGBA sidecar PNG encoding/decoding.
The test suite uses only the standard library ``unittest`` runner plus Pillow.

The tool only reads the client jar.  It writes the output zip, and (for install /
uninstall) only ``options.txt``, its ``options.txt.pre-labpbr-test`` backup, and
``resourcepacks/LabPBRTest.zip`` inside the explicitly named game directory.  It
never reads or writes a world save.
"""

from __future__ import annotations

import argparse
import io
import json
import math
import os
import re
import sys
import tempfile
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

from PIL import Image

# ---------------------------------------------------------------------------
# Public constants (also pinned by scripts/tests/test_labpbr_test_pack.py)
# ---------------------------------------------------------------------------

PACK_FORMAT = 104
MIN_FORMAT = [104, 0]
MAX_FORMAT = [104, 0]
CLIENT_VERSION = "26.4"

PACK_FILE_NAME = "LabPBRTest.zip"
PACK_ENTRY = "file/LabPBRTest.zip"
BACKUP_FILE_NAME = "options.txt.pre-labpbr-test"

MODES = ("mild", "metallic", "emissive", "realistic")

MILD_SPECULAR = (120, 128, 0, 0)
METALLIC_SPECULAR = (230, 245, 0, 0)
EMISSIVE_SPECULAR = (120, 128, 0, 100)

REALISTIC_DIELECTRIC_G = 128

# Peak +/- deviation from the neutral normal (128, 128) for the sine bump map.
NORMAL_AMPLITUDE = {"mild": 24, "metallic": 72, "emissive": 24, "realistic": 12}

BLOCK_PREFIX = "assets/minecraft/textures/block/"
BLOCK_ENTRY_RE = re.compile(r"^assets/minecraft/textures/block/([^/]+)\.png$")

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUTPUT_DIR = REPO_ROOT / "temp" / "test-packs"


class PackError(RuntimeError):
    """A user-facing, expected failure (bad path, unsafe backup, bad jar/zip)."""


# ---------------------------------------------------------------------------
# Path discovery
# ---------------------------------------------------------------------------


def default_gradle_user_home() -> Path:
    env = os.environ.get("GRADLE_USER_HOME")
    return Path(env) if env else Path.home() / ".gradle"


def default_output_dir() -> Path:
    """Repo-local scratch directory; generated zips are not meant to be committed."""
    return DEFAULT_OUTPUT_DIR


def default_pack_path() -> Path:
    return default_output_dir() / PACK_FILE_NAME


def client_jar_cache_dir(gradle_user_home: Path | str | None = None, version: str = CLIENT_VERSION) -> Path:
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
    gradle_user_home: Path | str | None = None, version: str = CLIENT_VERSION
) -> Path:
    """Return the newest ``*.jar`` under the Fabric Loom 26.4 client cache directory."""
    cache_dir = client_jar_cache_dir(gradle_user_home, version)
    candidates = [
        p
        for p in cache_dir.glob("*.jar")
        if p.is_file() and not p.name.endswith(("-sources.jar", "-javadoc.jar"))
    ]
    if not candidates:
        raise PackError(
            f"could not discover a Minecraft {version} client jar under {cache_dir}; "
            "pass --jar <minecraft-client-deobf-26.4.jar> or --gradle-user-home <dir>"
        )
    candidates.sort(key=lambda p: (p.stat().st_mtime_ns, p.name))
    return candidates[-1]


def resolve_minecraft_dir(instance_dir: Path | str | None, minecraft_dir: Path | str | None) -> Path:
    """Resolve exactly one of --instance-dir / --minecraft-dir to the game directory.

    --minecraft-dir is the directory that directly contains options.txt and
    resourcepacks/.  --instance-dir is a Prism/MultiMC instance folder; its game
    directory is normally ``minecraft/`` (MultiMC: ``.minecraft/``).
    """
    if (instance_dir is None) == (minecraft_dir is None):
        raise PackError("pass exactly one of --instance-dir or --minecraft-dir")
    if minecraft_dir is not None:
        path = Path(minecraft_dir)
        if not path.is_dir():
            raise PackError(f"--minecraft-dir is not a directory: {path}")
        return path
    root = Path(instance_dir)  # type: ignore[arg-type]
    if not root.is_dir():
        raise PackError(f"--instance-dir is not a directory: {root}")
    candidates = [root / "minecraft", root / ".minecraft", root]
    for candidate in candidates:
        if (candidate / "options.txt").is_file():
            return candidate
    tried = ", ".join(str(c / "options.txt") for c in candidates)
    raise PackError(
        f"could not find options.txt in the instance folder (tried: {tried}); "
        "pass --minecraft-dir <game dir> directly if the layout differs"
    )


# ---------------------------------------------------------------------------
# Jar reading and synthetic pixel generation
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class BlockSource:
    name: str
    member: str
    data: bytes
    width: int
    height: int


def load_block_sources(jar_path: Path | str) -> list[BlockSource]:
    """Read every top-level ``assets/minecraft/textures/block/<name>.png`` from the jar.

    The base PNG bytes are kept verbatim (never decoded and re-encoded); Pillow is
    only used to read the width/height needed for same-sized sidecar images.
    """
    path = Path(jar_path)
    if not path.is_file():
        raise PackError(f"client jar not found: {path}")
    try:
        with zipfile.ZipFile(path) as zf:
            sources: list[BlockSource] = []
            seen: set[str] = set()
            for info in zf.infolist():
                if info.is_dir():
                    continue
                match = BLOCK_ENTRY_RE.match(info.filename)
                if not match:
                    continue
                if info.filename in seen:
                    raise PackError(f"duplicate block PNG entry in jar: {info.filename}")
                seen.add(info.filename)
                data = zf.read(info)
                try:
                    with Image.open(io.BytesIO(data)) as image:
                        width, height = image.size
                except Exception as exc:  # Pillow raises several exception types
                    raise PackError(f"cannot decode block PNG {info.filename} from {path}: {exc}") from exc
                if width <= 0 or height <= 0:
                    raise PackError(f"invalid dimensions for block PNG {info.filename}: {width}x{height}")
                sources.append(BlockSource(match.group(1), info.filename, data, width, height))
    except zipfile.BadZipFile as exc:
        raise PackError(f"not a readable zip/jar: {path}: {exc}") from exc
    if not sources:
        raise PackError(f"no top-level block PNGs found ({BLOCK_PREFIX}*.png) in {path}")
    sources.sort(key=lambda s: s.name)
    return sources


# Selected plausible terrain blocks only.  Roughness is a per-category synthetic
# guess expressed as the LabPBR _s.R smoothness code (0 = rough, 255 = smooth);
# G stays 128 (dielectric), B = 0 and A = 0 (non-emissive) for every entry.
REALISTIC_RULES: tuple[tuple[str, re.Pattern[str], int], ...] = (
    (
        "grass",
        re.compile(
            r"^(?:grass_block_(?:top|side|side_overlay|snow)|short_grass|tall_grass_(?:top|bottom)|fern|moss_block)$"
        ),
        64,
    ),
    ("leaves", re.compile(r"_leaves$"), 50),
    ("planks", re.compile(r"_planks$"), 150),
    ("log", re.compile(r"_(?:log|log_top|wood|stem|hyphae)$"), 100),
    ("water", re.compile(r"^water_(?:still|flow)$"), 240),
    (
        "stone",
        re.compile(
            r"^(?:stone|smooth_stone|cobblestone|mossy_cobblestone|granite|diorite|andesite|"
            r"deepslate|cobbled_deepslate|tuff|netherrack|gravel|obsidian)$"
        ),
        90,
    ),
    (
        "dirt",
        re.compile(
            r"^(?:dirt|coarse_dirt|rooted_dirt|podzol_top|mycelium|mud|clay|sand|red_sand|"
            r"soul_sand|soul_soil)$"
        ),
        80,
    ),
)


def realistic_category(name: str) -> tuple[str, int] | None:
    """Return ``(category, _s.R)`` when *name* is in the realistic subset, else None."""
    for category, pattern, smoothness in REALISTIC_RULES:
        if pattern.search(name):
            return category, smoothness
    return None


def realistic_roughness(name: str) -> int | None:
    hit = realistic_category(name)
    return hit[1] if hit is not None else None


def specular_rgba(mode: str, name: str) -> tuple[int, int, int, int] | None:
    """Return the uniform LabPBR ``_s`` RGBA value for a block, or None if unselected."""
    if mode == "mild":
        return MILD_SPECULAR
    if mode == "metallic":
        return METALLIC_SPECULAR
    if mode == "emissive":
        return EMISSIVE_SPECULAR
    if mode == "realistic":
        smoothness = realistic_roughness(name)
        if smoothness is None:
            return None
        return (smoothness, REALISTIC_DIELECTRIC_G, 0, 0)
    raise PackError(f"unknown mode: {mode!r} (expected one of {', '.join(MODES)})")


def normal_pixel(mode: str, x: int, y: int, width: int, height: int) -> tuple[int, int, int, int]:
    """One LabPBR ``_n`` pixel: tiling sine R/G bump, B=255 (no AO), A=255 (no height).

    R follows one period across the texture width.  G follows one period across a
    vertical animation frame (``width`` when the height is a multiple of it) or
    across the texture height otherwise.  The origin is always neutral (128,128).
    """
    amplitude = NORMAL_AMPLITUDE[mode]
    period_x = width
    period_y = width if height % width == 0 else height
    red = 128 + int(round(amplitude * math.sin(2.0 * math.pi * x / period_x)))
    green = 128 + int(round(amplitude * math.sin(2.0 * math.pi * y / period_y)))
    return (max(0, min(255, red)), max(0, min(255, green)), 255, 255)


def encode_sidecar_png(pixels: list[tuple[int, int, int, int]], width: int, height: int) -> bytes:
    image = Image.new("RGBA", (width, height))
    image.putdata(pixels)
    buffer = io.BytesIO()
    image.save(buffer, format="PNG", optimize=True)
    return buffer.getvalue()


def encode_specular_png(rgba: tuple[int, int, int, int], width: int, height: int) -> bytes:
    return encode_sidecar_png([rgba] * (width * height), width, height)


def encode_normal_png(mode: str, width: int, height: int) -> bytes:
    pixels = [normal_pixel(mode, x, y, width, height) for y in range(height) for x in range(width)]
    return encode_sidecar_png(pixels, width, height)


# ---------------------------------------------------------------------------
# Pack building
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class BuildResult:
    mode: str
    jar_path: Path
    zip_path: Path
    jar_block_pngs: int
    textures: int
    skipped_textures: int
    sidecar_images: int
    zip_entries: int
    zip_bytes: int


def pack_mcmeta(mode: str) -> dict:
    return {
        "pack": {
            "pack_format": PACK_FORMAT,
            "min_format": list(MIN_FORMAT),
            "max_format": list(MAX_FORMAT),
            "description": (
                f"LabPBRTest synthetic test pack (mode: {mode}); generated by "
                "scripts/labpbr_test_pack.py for renderer testing only - not a realistic PBR pack."
            ),
        }
    }


def _zip_info(name: str) -> zipfile.ZipInfo:
    info = zipfile.ZipInfo(filename=name, date_time=(1980, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    info.create_system = 3  # Unix, so the fixed permission bits are portable metadata.
    info.external_attr = 0o100644 << 16
    return info


def _write_atomic(path: Path, data: bytes) -> None:
    """Replace *path* with *data* using a same-directory temp file + os.replace."""
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=str(path.parent))
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp_path, path)
    except BaseException:
        try:
            temp_path.unlink()
        except OSError:
            pass
        raise


def build_pack(mode: str, jar_path: Path | str, output_zip: Path | str) -> BuildResult:
    """Build ``output_zip`` from all (or the realistic subset of) jar block PNGs."""
    if mode not in MODES:
        raise PackError(f"unknown mode: {mode!r} (expected one of {', '.join(MODES)})")
    output = Path(output_zip)
    sources = load_block_sources(jar_path)
    total_in_jar = len(sources)

    if mode == "realistic":
        selected = [source for source in sources if realistic_roughness(source.name) is not None]
        if not selected:
            raise PackError(
                "realistic mode selected no block textures from the jar; "
                "the jar does not look like a Minecraft 26.4 vanilla client jar"
            )
    else:
        selected = sources

    base_names = {source.name for source in sources}
    written_names: set[str] = set()
    meta_bytes = (json.dumps(pack_mcmeta(mode), indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    output.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=output.name + ".", suffix=".tmp", dir=str(output.parent))
    temp_path = Path(temp_name)
    sidecar_images = 0
    entries = 0
    try:
        with os.fdopen(fd, "wb") as raw:
            with zipfile.ZipFile(raw, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
                def add(name: str, data: bytes) -> None:
                    nonlocal entries
                    if name in written_names:
                        raise PackError(f"internal error: duplicate pack entry {name}")
                    written_names.add(name)
                    zf.writestr(_zip_info(name), data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
                    entries += 1

                add("pack.mcmeta", meta_bytes)
                for source in selected:
                    spec = specular_rgba(mode, source.name)  # validates mode and selection
                    if spec is None:  # defensive: selected was filtered by the same rule
                        continue
                    spec_name = source.name + "_s"
                    normal_name = source.name + "_n"
                    # A vanilla texture called e.g. foo_s.png would collide with foo's sidecar.
                    for sidecar in (spec_name, normal_name):
                        if sidecar in base_names:
                            raise PackError(
                                f"block name collision: sidecar '{sidecar}.png' would overwrite a vanilla block PNG"
                            )
                    add(f"{BLOCK_PREFIX}{source.name}.png", source.data)
                    add(
                        f"{BLOCK_PREFIX}{spec_name}.png",
                        encode_specular_png(spec, source.width, source.height),
                    )
                    add(
                        f"{BLOCK_PREFIX}{normal_name}.png",
                        encode_normal_png(mode, source.width, source.height),
                    )
                    sidecar_images += 2
            raw.flush()
            os.fsync(raw.fileno())
        os.replace(temp_path, output)
    except BaseException:
        try:
            temp_path.unlink()
        except OSError:
            pass
        raise

    return BuildResult(
        mode=mode,
        jar_path=Path(jar_path),
        zip_path=output,
        jar_block_pngs=total_in_jar,
        textures=len(selected),
        skipped_textures=total_in_jar - len(selected),
        sidecar_images=sidecar_images,
        zip_entries=entries,
        zip_bytes=output.stat().st_size,
    )


# ---------------------------------------------------------------------------
# options.txt handling
# ---------------------------------------------------------------------------

_RESOURCE_PACKS_PREFIX = "resourcePacks:"


def _split_options_line(line: str) -> tuple[str, str, str]:
    """Return ``(bom, body_without_eol, eol)`` for one options.txt line."""
    body = line.rstrip("\r\n")
    eol = line[len(body) :]
    bom = "\ufeff" if body.startswith("\ufeff") else ""
    return bom, body[len(bom) :], eol


def _decode_resource_packs_value(raw: str) -> list[str]:
    try:
        value = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise PackError(f"options.txt resourcePacks is not valid JSON ({raw!r}): {exc}") from exc
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise PackError(f"options.txt resourcePacks must be a JSON list of strings, got {raw!r}")
    return list(value)


def read_resource_packs(text: str) -> list[str]:
    """Parse the ``resourcePacks:`` line of options.txt.  Malformed/missing lines are errors."""
    found: list[str] | None = None
    for line in text.splitlines():
        bom, body, _ = _split_options_line(line)
        del bom
        if body.startswith(_RESOURCE_PACKS_PREFIX):
            if found is not None:
                raise PackError("options.txt has multiple resourcePacks lines")
            found = _decode_resource_packs_value(body[len(_RESOURCE_PACKS_PREFIX) :].strip())
    if found is None:
        raise PackError("options.txt has no resourcePacks line")
    return found


def replace_resource_packs(text: str, packs: Sequence[str]) -> str:
    """Return *text* with only the resourcePacks line value replaced.

    All other lines, line endings and a possible BOM are preserved.  If the line is
    missing it is appended.  When the list is unchanged the input is returned as-is.
    """
    values = list(packs)
    new_value = json.dumps(values, separators=(",", ":"), ensure_ascii=False)
    lines = text.splitlines(keepends=True)
    index = -1
    for i, line in enumerate(lines):
        _bom, body, _eol = _split_options_line(line)
        if body.startswith(_RESOURCE_PACKS_PREFIX):
            if index != -1:
                raise PackError("options.txt has multiple resourcePacks lines")
            index = i
    if index == -1:
        eol = "\r\n" if "\r\n" in text else "\n"
        result = text
        if result and not result.endswith(("\n", "\r")):
            result += eol
        return result + _RESOURCE_PACKS_PREFIX + new_value + eol
    bom, body, eol = _split_options_line(lines[index])
    old_raw = body[len(_RESOURCE_PACKS_PREFIX) :].strip()
    old = _decode_resource_packs_value(old_raw)
    if old == values:
        return text
    lines[index] = bom + _RESOURCE_PACKS_PREFIX + new_value + eol
    return "".join(lines)


def apply_pack_entry(packs: Sequence[str]) -> list[str]:
    """Ensure ``vanilla`` and our file entry are present; preserve all other packs."""
    result = [item for item in packs if item != PACK_ENTRY]
    if "vanilla" not in result:
        result.insert(0, "vanilla")
    result.append(PACK_ENTRY)
    return result


def remove_pack_entry(packs: Sequence[str]) -> list[str]:
    return [item for item in packs if item != PACK_ENTRY]


def _read_options(path: Path) -> tuple[bytes, str, list[str]]:
    if not path.is_file():
        raise PackError(f"options.txt not found: {path}")
    raw = path.read_bytes()
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise PackError(f"options.txt is not valid UTF-8: {path}: {exc}") from exc
    return raw, text, read_resource_packs(text)


def validate_pack_zip(path: Path | str) -> None:
    """Check that *path* is a LabPBRTest pack zip with the required 26.4 metadata."""
    pack_path = Path(path)
    if not pack_path.is_file():
        raise PackError(f"pack zip not found: {pack_path}; run the build subcommand first")
    try:
        with zipfile.ZipFile(pack_path) as zf:
            names = set(zf.namelist())
            if "pack.mcmeta" not in names:
                raise PackError(f"{pack_path} is not a resource pack zip: pack.mcmeta is missing at its root")
            try:
                meta = json.loads(zf.read("pack.mcmeta").decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise PackError(f"{pack_path} has an unreadable pack.mcmeta: {exc}") from exc
            if not any(name.startswith(BLOCK_PREFIX) and name.endswith(".png") for name in names):
                raise PackError(f"{pack_path} has no {BLOCK_PREFIX}*.png entries")
    except zipfile.BadZipFile as exc:
        raise PackError(f"pack zip is not a readable zip: {pack_path}: {exc}") from exc
    pack = meta.get("pack") if isinstance(meta, dict) else None
    if not isinstance(pack, dict):
        raise PackError(f"{pack_path} pack.mcmeta has no 'pack' object")
    if (
        pack.get("pack_format") != PACK_FORMAT
        or pack.get("min_format") != list(MIN_FORMAT)
        or pack.get("max_format") != list(MAX_FORMAT)
    ):
        raise PackError(
            f"{pack_path} was not built for Minecraft 26.4 pack format {PACK_FORMAT} "
            f"(min_format/max_format {MIN_FORMAT}): "
            f"got pack_format={pack.get('pack_format')!r}, min_format={pack.get('min_format')!r}, "
            f"max_format={pack.get('max_format')!r}"
        )


# ---------------------------------------------------------------------------
# install / uninstall / status
# ---------------------------------------------------------------------------


def pack_destination(minecraft_dir: Path | str) -> Path:
    return Path(minecraft_dir) / "resourcepacks" / PACK_FILE_NAME


def backup_path(minecraft_dir: Path | str) -> Path:
    return Path(minecraft_dir) / BACKUP_FILE_NAME


def _ensure_pack_zip(source: Path, destination: Path) -> bool:
    """Copy source -> destination atomically unless they already have identical bytes."""
    if source.resolve() == destination.resolve():
        if not destination.is_file():
            raise PackError(f"pack zip not found: {source}")
        return False
    data = source.read_bytes()
    if destination.is_file() and destination.read_bytes() == data:
        return False
    _write_atomic(destination, data)
    return True


@dataclass(frozen=True)
class InstallResult:
    options_path: Path
    backup_path: Path
    zip_path: Path
    options_changed: bool
    backup_created: bool
    backup_overwritten: bool
    backup_preserved: bool
    zip_written: bool


def install_pack(minecraft_dir: Path | str, source_zip: Path | str, force: bool = False) -> InstallResult:
    """Install the pack zip and list it in options.txt, backing up options.txt once.

    Backup policy:
      * no backup + install changes resourcePacks -> create the backup first;
      * backup exists and our entry is already listed -> idempotent, backup untouched;
      * backup exists and differs from the current options.txt while our entry is
        absent -> refuse unless ``force`` (then the backup is replaced);
      * backup exists and equals the current options.txt (an interrupted earlier
        install) -> reuse it without rewriting.
    """
    mc = Path(minecraft_dir)
    options_path = mc / "options.txt"
    backup = backup_path(mc)
    destination = pack_destination(mc)
    source = Path(source_zip)

    validate_pack_zip(source)
    original_bytes, text, current = _read_options(options_path)
    target = apply_pack_entry(current)
    needs_change = target != current
    target_present = PACK_ENTRY in current

    backup_created = False
    backup_overwritten = False
    backup_preserved = backup.exists()

    if backup.exists() and needs_change and not target_present:
        try:
            backup_bytes = backup.read_bytes()
        except OSError as exc:
            raise PackError(f"cannot read existing backup {backup}: {exc}") from exc
        if backup_bytes != original_bytes:
            if not force:
                raise PackError(
                    f"backup already exists at {backup} and differs from the current options.txt; "
                    "refusing to overwrite it. Run uninstall first, or pass --force to replace the "
                    "backup with the current options.txt."
                )
            _write_atomic(backup, original_bytes)
            backup_overwritten = True
    elif not backup.exists() and needs_change and not target_present:
        # Exclusive create so an existing backup can never be clobbered here.
        mc.mkdir(parents=True, exist_ok=True)
        try:
            handle = open(backup, "xb")
        except FileExistsError as exc:
            raise PackError(
                f"backup appeared at {backup} while installing; refusing to overwrite it"
            ) from exc
        try:
            with handle:
                handle.write(original_bytes)
                handle.flush()
                os.fsync(handle.fileno())
        except BaseException:
            try:
                backup.unlink()
            except OSError:
                pass
            raise
        backup_created = True
        backup_preserved = True

    zip_written = _ensure_pack_zip(source, destination)
    if needs_change:
        new_text = replace_resource_packs(text, target)
        _write_atomic(options_path, new_text.encode("utf-8"))

    return InstallResult(
        options_path=options_path,
        backup_path=backup,
        zip_path=destination,
        options_changed=needs_change,
        backup_created=backup_created,
        backup_overwritten=backup_overwritten,
        backup_preserved=backup_preserved,
        zip_written=zip_written,
    )


@dataclass(frozen=True)
class UninstallResult:
    options_path: Path
    backup_path: Path
    zip_path: Path
    restored_from_backup: bool
    options_changed: bool
    backup_removed: bool
    zip_removed: bool
    resource_packs: list[str] | None


def uninstall_pack(minecraft_dir: Path | str) -> UninstallResult:
    """Restore options.txt from the backup if present, else remove our pack entry.

    Then delete ``resourcepacks/LabPBRTest.zip`` and the backup.  Idempotent.
    """
    mc = Path(minecraft_dir)
    if not mc.is_dir():
        raise PackError(f"minecraft directory not found: {mc}")
    options_path = mc / "options.txt"
    backup = backup_path(mc)
    destination = pack_destination(mc)
    restored = False
    options_changed = False
    backup_removed = False
    zip_removed = False
    packs_after: list[str] | None = None

    if backup.is_file():
        try:
            backup_bytes = backup.read_bytes()
        except OSError as exc:
            raise PackError(f"cannot read backup {backup}: {exc}") from exc
        _write_atomic(options_path, backup_bytes)
        restored = True
        options_changed = True
        try:
            packs_after = read_resource_packs(backup_bytes.decode("utf-8"))
        except (UnicodeDecodeError, PackError):
            packs_after = None
        backup.unlink()
        backup_removed = True
    elif options_path.is_file():
        _raw, text, current = _read_options(options_path)
        remaining = remove_pack_entry(current)
        packs_after = remaining
        if remaining != current:
            _write_atomic(options_path, replace_resource_packs(text, remaining).encode("utf-8"))
            options_changed = True
    # Else: no options.txt and no backup -> nothing to change in options.

    if destination.is_file() or destination.is_symlink():
        destination.unlink()
        zip_removed = True
    # A backup can only still exist here if it vanished between the check and now.
    if backup.is_file():
        backup.unlink()
        backup_removed = True

    return UninstallResult(
        options_path=options_path,
        backup_path=backup,
        zip_path=destination,
        restored_from_backup=restored,
        options_changed=options_changed,
        backup_removed=backup_removed,
        zip_removed=zip_removed,
        resource_packs=packs_after,
    )


@dataclass(frozen=True)
class Status:
    options_path: Path
    backup_path: Path
    zip_path: Path
    resource_packs: list[str]
    pack_entry_present: bool
    backup_present: bool
    installed_zip_present: bool


def status_pack(minecraft_dir: Path | str) -> Status:
    mc = Path(minecraft_dir)
    options_path = mc / "options.txt"
    _raw, _text, packs = _read_options(options_path)
    backup = backup_path(mc)
    destination = pack_destination(mc)
    return Status(
        options_path=options_path,
        backup_path=backup,
        zip_path=destination,
        resource_packs=packs,
        pack_entry_present=PACK_ENTRY in packs,
        backup_present=backup.is_file(),
        installed_zip_present=destination.is_file(),
    )


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _add_target_arguments(parser: argparse.ArgumentParser) -> None:
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(
        "--instance-dir",
        type=Path,
        help="Prism/MultiMC instance folder containing minecraft/options.txt or .minecraft/options.txt",
    )
    group.add_argument(
        "--minecraft-dir",
        type=Path,
        help="game directory that directly contains options.txt and resourcepacks/",
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="labpbr_test_pack.py",
        description=(
            "Build/install synthetic LabPBR test resource packs for the P-020c renderer probes. "
            "Synthetic material only - never a production PBR pack."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "examples:\n"
            "  python scripts/labpbr_test_pack.py build --mode mild\n"
            "  python scripts/labpbr_test_pack.py build --mode realistic --jar <client.jar>\n"
            "  python scripts/labpbr_test_pack.py install --instance-dir <Prism instance>\n"
            "  python scripts/labpbr_test_pack.py status --instance-dir <Prism instance>\n"
            "  python scripts/labpbr_test_pack.py uninstall --instance-dir <Prism instance>\n"
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_build = sub.add_parser("build", help="build LabPBRTest.zip from the vanilla client jar")
    p_build.add_argument("--mode", required=True, choices=MODES, help="synthetic material preset")
    p_build.add_argument(
        "--jar",
        type=Path,
        default=None,
        help="client jar override (default: newest *.jar under the Fabric Loom 26.4 cache)",
    )
    p_build.add_argument(
        "--gradle-user-home",
        type=Path,
        default=None,
        help="Gradle user home for jar discovery (default: $GRADLE_USER_HOME or ~/.gradle)",
    )
    p_build.add_argument(
        "--output-dir",
        type=Path,
        default=None,
        help=f"directory for {PACK_FILE_NAME} (default: {DEFAULT_OUTPUT_DIR})",
    )

    p_install = sub.add_parser(
        "install", help="back up options.txt once and add file/LabPBRTest.zip to resourcePacks"
    )
    _add_target_arguments(p_install)
    p_install.add_argument(
        "--zip",
        type=Path,
        default=None,
        help=f"pack zip to install (default: {DEFAULT_OUTPUT_DIR / PACK_FILE_NAME})",
    )
    p_install.add_argument(
        "--force",
        action="store_true",
        help=f"replace an existing differing {BACKUP_FILE_NAME} backup with the current options.txt",
    )

    p_uninstall = sub.add_parser(
        "uninstall", help="restore options.txt from the backup (or drop the pack entry) and delete the zip"
    )
    _add_target_arguments(p_uninstall)

    p_status = sub.add_parser("status", help="print current resourcePacks and backup/zip presence")
    _add_target_arguments(p_status)
    return parser


def _print_build(result: BuildResult) -> None:
    print(f"built: {result.zip_path} ({result.zip_bytes} bytes)")
    print(f"mode: {result.mode}")
    print(f"jar: {result.jar_path} (block PNGs: {result.jar_block_pngs})")
    print(
        f"textures: {result.textures} (skipped: {result.skipped_textures}); "
        f"sidecar images: {result.sidecar_images}; zip entries: {result.zip_entries}"
    )


def _print_install(result: InstallResult) -> None:
    if result.options_changed:
        print(f"installed: {result.zip_path}")
    else:
        print(f"already installed (options unchanged): {result.zip_path}")
    print(f"options: {result.options_path}")
    if result.backup_created:
        print(f"backup: created {result.backup_path}")
    elif result.backup_overwritten:
        print(f"backup: replaced with the current options.txt (--force) {result.backup_path}")
    elif result.backup_preserved:
        print(f"backup: preserved existing {result.backup_path}")
    else:
        print("backup: none (pack entry was already present before this tool ran)")
    print(f"zip: {'written' if result.zip_written else 'already up to date'} {result.zip_path}")


def _print_uninstall(result: UninstallResult) -> None:
    if result.restored_from_backup:
        print(f"restored options.txt from backup: {result.options_path}")
    elif result.options_changed:
        print(f"removed {PACK_ENTRY} from resourcePacks: {result.options_path}")
    else:
        print(f"pack entry not present in resourcePacks (options unchanged): {result.options_path}")
    print(f"backup: {'removed' if result.backup_removed else 'not present'}")
    print(f"zip: {'removed' if result.zip_removed else 'not present'}")
    if result.resource_packs is not None:
        print("resourcePacks: " + json.dumps(result.resource_packs, separators=(",", ":"), ensure_ascii=False))


def _print_status(status: Status) -> None:
    print(f"options: {status.options_path}")
    print("resourcePacks: " + json.dumps(status.resource_packs, separators=(",", ":"), ensure_ascii=False))
    print(f"pack entry {PACK_ENTRY}: {'present' if status.pack_entry_present else 'absent'}")
    print(
        f"backup {status.backup_path.name}: "
        + (f"present ({status.backup_path})" if status.backup_present else "absent")
    )
    print(
        f"installed zip: "
        + (f"present ({status.zip_path})" if status.installed_zip_present else f"absent ({status.zip_path})")
    )


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.command == "build":
            jar = args.jar if args.jar is not None else discover_client_jar(args.gradle_user_home)
            output_dir = args.output_dir if args.output_dir is not None else default_output_dir()
            result = build_pack(args.mode, jar, output_dir / PACK_FILE_NAME)
            _print_build(result)
            return 0

        mc = resolve_minecraft_dir(args.instance_dir, args.minecraft_dir)
        if args.command == "install":
            source = args.zip if args.zip is not None else default_pack_path()
            result_install = install_pack(mc, source, force=args.force)
            _print_install(result_install)
            return 0
        if args.command == "uninstall":
            result_uninstall = uninstall_pack(mc)
            _print_uninstall(result_uninstall)
            return 0
        if args.command == "status":
            _print_status(status_pack(mc))
            return 0
        raise PackError(f"unknown command: {args.command}")
    except PackError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
