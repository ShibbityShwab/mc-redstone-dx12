#!/usr/bin/env python3
"""Independent acceptance verifier for the Redstone PBR resource pack.

Checks a built ``RedstonePBR-1.1.0.zip`` against ``docs/PBR-PACK-CONTRACT.md``
without importing the builder, analyzer or optimizer.  Only the shared profile
metadata/constants and pure LabPBR encode/decode helpers from
``tools.pbr_pack.profiles`` are reused; every PNG is decoded, every pixel is
measured and every hash is recomputed here.

Usage:
    python scripts/verify_redstone_pbr_pack.py --zip dist/RedstonePBR-1.1.0.zip \
        --jar <minecraft-client-deobf-26.4.jar> [--expected-sha256 HEX]

Exit codes: 0 = every check passed, 1 = at least one check failed,
2 = bad arguments or missing/unusable input files.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import math
import os
import re
import sys
import zipfile
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack import profiles as P  # noqa: E402

ZIP_TIMESTAMP = (1980, 1, 1, 0, 0, 0)
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
MAX_EXAMPLES = 8
HEX64_RE = re.compile(r"[0-9a-fA-F]{64}")

FIXED_ENTRIES = ("pack.mcmeta", "pack.png", P.MANIFEST_ENTRY)
MANIFEST_TOP_KEYS = (
    "schema",
    "pack",
    "source_jar",
    "ai_cache",
    "policy",
    "counts",
    "profiles",
    "textures",
)
MANIFEST_PACK_KEYS = ("name", "version", "id", "format", "min_format", "max_format", "description")
STATS_REQUIRED = (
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
COUNT_KEYS = (
    "vanilla_assets",
    "vanilla_pngs",
    "block_textures",
    "specular_maps",
    "normal_maps",
    "relocated_sidecars",
    "animated_strips",
    "zip_entries",
)
EXPECTED_POLICY = {
    "vanilla_assets": "byte-identical",
    "vanilla_art": "byte-identical",
    "sidecar_layout": "relocated textures/labpbr/block (loader-preferred safe tree)",
    "pbr_standard": "LabPBR 1.3",
}
VANILLA_ATLAS_ENTRY = "assets/minecraft/atlases/blocks.json"
REPRESENTATIVE_NAMES = (
    "stone",
    "cobblestone",
    "oak_planks",
    "iron_block",
    "gold_block",
    "copper_block",
    "oxidized_copper",
    "glass",
    "water_still",
    "lava_still",
    "glowstone",
    "sea_lantern",
    "torch",
    "lantern",
    "stone_bricks",
    "grass_block_top",
    "copper_lantern",
    "exposed_copper_lantern",
    "weathered_copper_lantern",
    "oxidized_copper_lantern",
    "amethyst_cluster",
    "large_amethyst_bud",
    "medium_amethyst_bud",
    "small_amethyst_bud",
    "creaking_heart_awake",
    "creaking_heart_top_awake",
)
MAX_NORMAL_XY2 = 1.03

_MISSING = object()


class InputError(Exception):
    """Bad arguments or missing/unusable inputs (CLI exit code 2)."""


class _JsonError(ValueError):
    """Strict JSON parse error."""


# ---------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def hash_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def is_number(value: Any) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(float(value))
    )


def frames_for(width: int, height: int) -> int:
    """Animation frames per contract: full square vertical frames when divisible."""
    if width > 0 and height > width and height % width == 0:
        return height // width
    return 1


def _first_xy(mask: np.ndarray) -> tuple[int, int]:
    ys, xs = np.nonzero(mask)
    return int(xs[0]), int(ys[0])


def _short(value: Any, limit: int = 100) -> str:
    text = repr(value)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def unsafe_name_reason(name: str) -> str | None:
    """Return why a zip entry name is unsafe/not a plain relative file path."""
    if not name:
        return "empty name"
    if "\x00" in name:
        return "NUL byte in name"
    if "\\" in name:
        return "backslash in path"
    if name.startswith("/"):
        return "absolute path"
    if re.match(r"^[A-Za-z]:", name):
        return "drive-qualified path"
    parts = name.split("/")
    if any(part == ".." for part in parts):
        return "path traversal segment '..'"
    if any(part == "." for part in parts):
        return "'.' path segment"
    if any(part == "" for part in parts):
        return "empty path segment or directory entry"
    return None


def discover_client_jar() -> Path | None:
    """Locate the Fabric Loom 26.4 client jar in the Gradle cache, if present."""
    gradle_home = os.environ.get("GRADLE_USER_HOME")
    home = Path(gradle_home) if gradle_home else Path.home() / ".gradle"
    version = P.MINECRAFT_VERSION
    candidate = (
        home
        / "caches"
        / "fabric-loom"
        / "minecraftMaven"
        / "net"
        / "minecraft"
        / "minecraft-client-deobf"
        / version
        / f"minecraft-client-deobf-{version}.jar"
    )
    return candidate if candidate.is_file() else None


def read_raw_central_directory_names(path: Path) -> list[str]:
    """Read entry names straight from the central directory.

    Python's ``zipfile`` rewrites backslashes to '/' in ``ZipInfo.filename`` on
    Windows, which would hide a backslash entry name from the path-safety check.
    Returns [] when the archive uses zip64 or cannot be parsed this way; callers
    then fall back to ``ZipFile.namelist()``.
    """
    try:
        size = path.stat().st_size
        with open(path, "rb") as handle:
            tail_len = min(size, 65557)
            handle.seek(size - tail_len)
            tail = handle.read(tail_len)
            pos = tail.rfind(b"PK\x05\x06")
            if pos < 0 or pos + 22 > len(tail):
                return []
            eocd = tail[pos : pos + 22]
            total = int.from_bytes(eocd[10:12], "little")
            cd_size = int.from_bytes(eocd[12:16], "little")
            cd_offset = int.from_bytes(eocd[16:20], "little")
            if total == 0xFFFF or cd_size == 0xFFFFFFFF or cd_offset == 0xFFFFFFFF:
                return []
            if cd_offset + cd_size > size or cd_size == 0:
                return []
            handle.seek(cd_offset)
            directory = handle.read(cd_size)
    except OSError:
        return []
    names: list[str] = []
    offset = 0
    for _ in range(total):
        if offset + 46 > len(directory) or directory[offset : offset + 4] != b"PK\x01\x02":
            return []
        flags = int.from_bytes(directory[offset + 8 : offset + 10], "little")
        name_len = int.from_bytes(directory[offset + 28 : offset + 30], "little")
        extra_len = int.from_bytes(directory[offset + 30 : offset + 32], "little")
        comment_len = int.from_bytes(directory[offset + 32 : offset + 34], "little")
        raw = directory[offset + 46 : offset + 46 + name_len]
        encoding = "utf-8" if flags & 0x800 else "cp437"
        names.append(raw.decode(encoding, errors="replace"))
        offset += 46 + name_len + extra_len + comment_len
    return names


# ---------------------------------------------------------------------------
# Strict JSON / PNG decoding
# ---------------------------------------------------------------------------


def _no_duplicate_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise _JsonError(f"duplicate JSON key {key!r}")
        obj[key] = value
    return obj


def _reject_constant(token: str) -> Any:
    raise _JsonError(f"non-finite JSON constant {token!r}")


def load_json_bytes(data: bytes, label: str) -> Any:
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise _JsonError(f"{label}: not valid UTF-8: {exc}") from exc
    try:
        return json.loads(
            text,
            object_pairs_hook=_no_duplicate_pairs,
            parse_constant=_reject_constant,
        )
    except _JsonError:
        raise
    except json.JSONDecodeError as exc:
        raise _JsonError(f"{label}: invalid JSON: {exc}") from exc


def decode_base_png(data: bytes) -> tuple[np.ndarray, tuple[int, int], str]:
    """Decode any vanilla base PNG to an RGBA uint8 array (alpha for cutouts)."""
    if not data.startswith(PNG_SIGNATURE):
        raise ValueError("bad PNG signature")
    try:
        with Image.open(io.BytesIO(data)) as image:
            if image.format != "PNG":
                raise ValueError(f"format {image.format!r}, expected PNG")
            mode = image.mode
            size = image.size
            image.load()
            array = np.asarray(image.convert("RGBA"), dtype=np.uint8)
    except ValueError:
        raise
    except Exception as exc:  # noqa: BLE001 - Pillow raises several types
        raise ValueError(f"invalid PNG: {type(exc).__name__}: {exc}") from exc
    if array.ndim != 3 or array.shape[2] != 4:
        raise ValueError(f"unexpected decoded array shape {array.shape}")
    return array.copy(), size, mode


def decode_sidecar_png(data: bytes) -> tuple[np.ndarray, tuple[int, int]]:
    """Strictly decode a LabPBR sidecar: true RGBA8 PNG (IHDR depth 8, type 6)."""
    if not data.startswith(PNG_SIGNATURE):
        raise ValueError("bad PNG signature")
    if len(data) < 33 or data[12:16] != b"IHDR":
        raise ValueError("missing PNG IHDR chunk")
    bit_depth = data[24]
    color_type = data[25]
    if bit_depth != 8 or color_type != 6:
        raise ValueError(
            f"PNG IHDR bit_depth={bit_depth} color_type={color_type}; "
            "expected RGBA8 (bit_depth=8 color_type=6)"
        )
    try:
        with Image.open(io.BytesIO(data)) as image:
            if image.format != "PNG":
                raise ValueError(f"format {image.format!r}, expected PNG")
            if image.mode != "RGBA":
                raise ValueError(f"Pillow mode {image.mode!r}, expected 'RGBA'")
            size = image.size
            image.load()
            array = np.asarray(image, dtype=np.uint8)
    except ValueError:
        raise
    except Exception as exc:  # noqa: BLE001
        raise ValueError(f"invalid PNG: {type(exc).__name__}: {exc}") from exc
    if array.ndim != 3 or array.shape[2] != 4:
        raise ValueError(f"unexpected decoded array shape {array.shape}")
    return array.copy(), size


# ---------------------------------------------------------------------------
# Independent pixel measurements
# ---------------------------------------------------------------------------


def roughness_from_specular_r(spec_rgba: np.ndarray) -> np.ndarray:
    smoothness = spec_rgba[..., 0].astype(np.float64) / 255.0
    return np.clip((1.0 - smoothness) ** 2, P.SMOOTHNESS_MIN_ROUGHNESS, 1.0)


def _normal_candidates(normal_rgba: np.ndarray, opaque: np.ndarray) -> list[float]:
    """Recomputed plausible definitions of normal_mean_abs_xy from pixels.

    The contract names the statistic but not its exact unit/normalisation, so
    the verifier accepts any of the natural mean-|xy| definitions (normalised
    by 127/127.5/128/255 or raw byte offsets, over all or only opaque texels).
    """
    r = normal_rgba[..., 0].astype(np.float64)
    g = normal_rgba[..., 1].astype(np.float64)
    dx = r - 128.0
    dy = g - 128.0
    masks = [np.ones(dx.shape, dtype=bool)]
    if bool(opaque.any()):
        masks.append(opaque)
    candidates: set[float] = set()
    l1b = np.abs(dx) + np.abs(dy)
    half_l1b = 0.5 * l1b
    lenb = np.sqrt(dx * dx + dy * dy)
    for mask in masks:
        candidates.add(round(float(l1b[mask].mean()), 6))
        candidates.add(round(float(half_l1b[mask].mean()), 6))
        candidates.add(round(float(lenb[mask].mean()), 6))
    for denom in (127.0, 127.5, 128.0, 255.0):
        nx = dx / denom
        ny = dy / denom
        l1 = np.abs(nx) + np.abs(ny)
        half_l1 = 0.5 * l1
        length = np.sqrt(nx * nx + ny * ny)
        for mask in masks:
            candidates.add(round(float(l1[mask].mean()), 6))
            candidates.add(round(float(half_l1[mask].mean()), 6))
            candidates.add(round(float(length[mask].mean()), 6))
    return sorted(candidates)


def measure_maps(
    base_rgba: np.ndarray, spec_rgba: np.ndarray, normal_rgba: np.ndarray
) -> dict[str, Any]:
    """Measure LabPBR statistics directly from decoded pixel arrays."""
    opaque = base_rgba[..., 3] > 0
    texel_count = int(opaque.size)
    opaque_count = int(opaque.sum())
    rough = roughness_from_specular_r(spec_rgba)
    spec_a = spec_rgba[..., 3]
    spec_g = spec_rgba[..., 1]
    normal_a = normal_rgba[..., 3].astype(np.float64)
    normal_b = normal_rgba[..., 2].astype(np.float64)
    metal_opaque = opaque & (spec_g >= 230)

    stats: dict[str, Any] = {
        "opaque_count": opaque_count,
        "texel_count": texel_count,
        "opaque_fraction": opaque_count / texel_count if texel_count else 0.0,
        "emissive_texels": int((spec_a > 0).sum()),
        "emissive_max": int(spec_a.max()) if texel_count else 0,
        "metal_fraction_opaque": float(metal_opaque.sum() / opaque_count) if opaque_count else 0.0,
        "metal_fraction_all": float(metal_opaque.sum() / texel_count) if texel_count else 0.0,
        "height_mean_all": float(normal_a.mean()) if texel_count else 0.0,
        "ao_mean_all": float(normal_b.mean()) if texel_count else 0.0,
        "normal_candidates": _normal_candidates(normal_rgba, opaque),
    }
    for tag, mask in (("opaque", opaque), ("all", None)):
        if mask is None:
            r_vals = rough.reshape(-1)
            h_vals = normal_a.reshape(-1)
            b_vals = normal_b.reshape(-1)
        else:
            r_vals = rough[mask]
            h_vals = normal_a[mask]
            b_vals = normal_b[mask]
        if r_vals.size:
            stats[f"roughness_mean_{tag}"] = float(r_vals.mean())
            stats[f"roughness_min_{tag}"] = float(r_vals.min())
            stats[f"roughness_max_{tag}"] = float(r_vals.max())
            stats[f"height_mean_{tag}"] = float(h_vals.mean())
            stats[f"ao_mean_{tag}"] = float(b_vals.mean())
        else:
            stats[f"roughness_mean_{tag}"] = None
            stats[f"roughness_min_{tag}"] = None
            stats[f"roughness_max_{tag}"] = None
            stats[f"height_mean_{tag}"] = None
            stats[f"ao_mean_{tag}"] = None
    return stats


# ---------------------------------------------------------------------------
# Report plumbing
# ---------------------------------------------------------------------------


@dataclass
class Check:
    name: str
    ok: bool
    detail: str


@dataclass
class Report:
    checks: list[Check] = field(default_factory=list)
    zip_sha256: str = ""
    zip_size: int = 0

    def add(self, name: str, ok: bool, detail: str) -> None:
        self.checks.append(Check(name=name, ok=bool(ok), detail=" ".join(str(detail).split())))

    @property
    def ok(self) -> bool:
        return bool(self.checks) and all(check.ok for check in self.checks)

    def render(self) -> str:
        lines: list[str] = []
        for check in self.checks:
            status = "PASS" if check.ok else "FAIL"
            lines.append(f"{status}  {check.name:<26} {check.detail}".rstrip())
        failed = sum(1 for check in self.checks if not check.ok)
        verdict = "PASS" if self.ok else "FAIL"
        lines.append(
            f"VERDICT: {verdict} ({len(self.checks) - failed}/{len(self.checks)} checks passed; "
            f"sha256={self.zip_sha256} bytes={self.zip_size})"
        )
        return "\n".join(lines)


class Issues:
    """Accumulates failures with a bounded number of examples."""

    def __init__(self, limit: int = MAX_EXAMPLES) -> None:
        self.count = 0
        self.limit = limit
        self._items: list[str] = []

    def add(self, message: str) -> None:
        self.count += 1
        if len(self._items) < self.limit:
            self._items.append(" ".join(str(message).split()))

    def __bool__(self) -> bool:
        return self.count > 0

    def detail(self, ok_detail: str) -> str:
        if self.count == 0:
            return ok_detail
        more = self.count - len(self._items)
        tail = f" (+{more} more)" if more > 0 else ""
        return f"{self.count} failure(s): " + " | ".join(self._items) + tail


# ---------------------------------------------------------------------------
# Verifier
# ---------------------------------------------------------------------------


class PackVerifier:
    def __init__(
        self,
        zip_path: str | os.PathLike[str],
        jar_path: str | os.PathLike[str] | None = None,
        expected_sha256: str | None = None,
    ) -> None:
        self.zip_path = Path(zip_path)
        self.jar_path = Path(jar_path) if jar_path is not None else None
        self.expected_sha256 = expected_sha256.lower() if expected_sha256 else None
        self.report = Report()
        self.zip_size = 0
        self.zip_sha256 = ""

        self.zf: zipfile.ZipFile | None = None
        self.infos: list[zipfile.ZipInfo] = []
        self.names: list[str] = []
        self.info_by_name: dict[str, zipfile.ZipInfo] = {}
        self.read_errors: dict[str, str] = {}

        self.jar_loaded = False
        self.jar_sha256 = ""
        self.jar_size = 0
        self.jar_assets: dict[str, bytes] = {}
        self.jar_block_bases: dict[str, str] = {}
        self.jar_missing_reason = ""

        self.mcmeta: dict[str, Any] | None = None
        self.mcmeta_error = ""
        self.manifest: dict[str, Any] | None = None
        self.manifest_error = ""

        self.base_stems: list[str] = []
        self.base_block_names: dict[str, str] = {}
        self.expected_sidecars: dict[str, tuple[str, str]] = {}
        self.records: dict[str, dict[str, Any]] = {}
        self.actual_animated = 0
        self.total_cutout_texels = 0
        self.cutout_textures = 0

    # -- entry helpers ---------------------------------------------------

    @staticmethod
    def base_path(stem: str) -> str:
        return f"{P.BLOCK_TEXTURE_PREFIX}{stem}{P.BLOCK_TEXTURE_SUFFIX}"

    @staticmethod
    def spec_path(stem: str) -> str:
        return f"{P.RELOCATED_SIDECAR_PREFIX}{stem}{P.SPECULAR_SUFFIX}"

    @staticmethod
    def normal_path(stem: str) -> str:
        return f"{P.RELOCATED_SIDECAR_PREFIX}{stem}{P.NORMAL_SUFFIX}"

    def has_entry(self, name: str) -> bool:
        return name in self.info_by_name

    def read_entry(self, name: str) -> bytes | None:
        info = self.info_by_name.get(name)
        if info is None:
            return None
        assert self.zf is not None
        try:
            return self.zf.read(info)
        except Exception as exc:  # noqa: BLE001 - corrupted members must report cleanly
            self.read_errors[name] = f"{type(exc).__name__}: {exc}"
            return None

    # -- top-level flow --------------------------------------------------

    def run(self) -> Report:
        if not self.zip_path.is_file():
            raise InputError(f"pack zip not found: {self.zip_path}")
        try:
            self.zip_size = self.zip_path.stat().st_size
            self.zip_sha256 = hash_file(self.zip_path)
        except OSError as exc:
            raise InputError(f"cannot read pack zip {self.zip_path}: {exc}") from exc
        self.report.zip_size = self.zip_size
        self.report.zip_sha256 = self.zip_sha256

        try:
            self.zf = zipfile.ZipFile(self.zip_path)
        except (zipfile.BadZipFile, OSError) as exc:
            self.report.add("zip.integrity", False, f"cannot open zip: {exc}")
            self._check_expected_sha()
            return self.report

        with self.zf:
            self.infos = self.zf.infolist()
            self.names = [info.filename for info in self.infos]
            for info in self.infos:
                self.info_by_name.setdefault(info.filename, info)

            self._check_zip_structure()
            self._load_jar()
            self._check_mcmeta_and_icon()
            self._load_manifest()
            self._check_manifest_structure()
            self._check_entries_and_sidecars()

            if self.manifest is None:
                self._report_manifest_unavailable()
            else:
                self._process_textures()
                self._check_manifest_counts_and_histogram()
                self._check_aggregate()

            self._check_expected_sha()
            if self.read_errors:
                problems = Issues()
                for name, message in self.read_errors.items():
                    problems.add(f"cannot read {name!r}: {message}")
                self.report.add("zip.read", False, problems.detail("all entries readable"))

        return self.report

    # -- zip structure ---------------------------------------------------

    def _check_zip_structure(self) -> None:
        assert self.zf is not None
        integrity = Issues()
        try:
            bad = self.zf.testzip()
        except Exception as exc:  # noqa: BLE001
            bad = f"<exception {type(exc).__name__}: {exc}>"
        if bad is not None:
            integrity.add(f"testzip failed at {bad!r}")
        self.report.add(
            "zip.integrity",
            not integrity,
            integrity.detail(f"testzip ok ({len(self.infos)} entries)"),
        )

        names = Issues()
        raw_names = read_raw_central_directory_names(self.zip_path)
        checked_names = raw_names if len(raw_names) == len(self.names) else self.names
        counts = Counter(checked_names)
        for name, count in counts.items():
            if count > 1:
                names.add(f"duplicate entry {name!r} x{count}")
        for name in checked_names:
            reason = unsafe_name_reason(name)
            if reason:
                names.add(f"unsafe entry {name!r}: {reason}")
        self.report.add(
            "zip.names",
            not names,
            names.detail(
                f"{len(self.names)} unique relative file paths; no traversal, absolute or directory entries"
            ),
        )

        determinism = Issues()
        ordered = sorted(self.names)
        if self.names != ordered:
            for index, (got, want) in enumerate(zip(self.names, ordered)):
                if got != want:
                    determinism.add(
                        f"entry order differs at index {index}: got {got!r}, sorted order expects {want!r}"
                    )
                    break
        for info in self.infos:
            if info.date_time != ZIP_TIMESTAMP:
                determinism.add(
                    f"timestamp {info.date_time!r} on {info.filename!r}; "
                    "expected (1980, 1, 1, 0, 0, 0)"
                )
        self.report.add(
            "zip.determinism",
            not determinism,
            determinism.detail("sorted entry names; fixed 1980-01-01 00:00:00 timestamps on every entry"),
        )

        metadata = Issues()
        if self.zf.comment:
            metadata.add(f"zip comment present ({len(self.zf.comment)} bytes)")
        for info in self.infos:
            if info.extra:
                metadata.add(f"extra field present on {info.filename!r} ({len(info.extra)} bytes)")
            if info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                metadata.add(
                    f"unsupported compression type {info.compress_type} on {info.filename!r}"
                )
            if info.flag_bits & 0x1:
                metadata.add(f"encrypted entry {info.filename!r}")
        attrs = {info.external_attr for info in self.infos}
        if len(attrs) > 1:
            metadata.add(f"non-uniform external attributes: {sorted(attrs)}")
        systems = {info.create_system for info in self.infos}
        if len(systems) > 1:
            metadata.add(f"mixed create_system values: {sorted(systems)}")
        self.report.add(
            "zip.metadata",
            not metadata,
            metadata.detail(
                "uniform permissions, no comments/extra fields, stored/deflated entries only"
            ),
        )

    # -- jar -------------------------------------------------------------

    def _load_jar(self) -> None:
        jar = self.jar_path
        if jar is None:
            discovered = discover_client_jar()
            if discovered is None:
                self.jar_missing_reason = (
                    "no --jar supplied and no 26.4 client jar found in "
                    "GRADLE_USER_HOME/~/.gradle fabric-loom cache"
                )
                return
            jar = discovered
            self.jar_path = jar
        if not jar.is_file():
            raise InputError(f"client jar not found: {jar}")
        try:
            self.jar_size = jar.stat().st_size
            self.jar_sha256 = hash_file(jar)
            assets: dict[str, bytes] = {}
            with zipfile.ZipFile(jar) as zf:
                bad = zf.testzip()
                if bad is not None:
                    raise InputError(f"client jar failed CRC check at {bad!r}: {jar}")
                for info in zf.infolist():
                    if info.is_dir():
                        continue
                    if info.filename.startswith(P.VANILLA_ASSET_PREFIX):
                        assets[info.filename] = zf.read(info)
        except zipfile.BadZipFile as exc:
            raise InputError(f"client jar is not a valid zip: {jar}: {exc}") from exc
        except OSError as exc:
            raise InputError(f"cannot read client jar {jar}: {exc}") from exc
        self.jar_assets = assets
        self.jar_loaded = True
        bases: dict[str, str] = {}
        for name in assets:
            if not name.startswith(P.BLOCK_TEXTURE_PREFIX):
                continue
            if not name.endswith(P.BLOCK_TEXTURE_SUFFIX):
                continue
            rel = name[len(P.BLOCK_TEXTURE_PREFIX) :]
            if "/" not in rel and len(rel) > len(P.BLOCK_TEXTURE_SUFFIX):
                bases[rel[: -len(P.BLOCK_TEXTURE_SUFFIX)]] = name
        self.jar_block_bases = bases

    # -- pack.mcmeta / pack.png -----------------------------------------

    def _check_mcmeta_and_icon(self) -> None:
        meta_issues = Issues()
        mcmeta: dict[str, Any] | None = None
        data = self.read_entry("pack.mcmeta")
        if data is None:
            meta_issues.add("pack.mcmeta missing or unreadable")
        else:
            try:
                obj = load_json_bytes(data, "pack.mcmeta")
                if not isinstance(obj, dict):
                    raise _JsonError("pack.mcmeta: root is not a JSON object")
                if "filter" in obj:
                    meta_issues.add(
                        "pack.mcmeta must be plain {pack} metadata with no filter override "
                        "(found top-level key 'filter')"
                    )
                unexpected_top = sorted(set(obj) - {"pack", "filter"})
                if unexpected_top:
                    meta_issues.add(
                        f"pack.mcmeta has unexpected top-level key(s): {unexpected_top}"
                    )
                pack = obj.get("pack")
                if not isinstance(pack, dict):
                    raise _JsonError("pack.mcmeta: 'pack' object missing")
                if pack.get("pack_format") != P.PACK_FORMAT:
                    meta_issues.add(
                        f"pack.pack_format={pack.get('pack_format')!r}, expected {P.PACK_FORMAT}"
                    )
                if pack.get("min_format") != list(P.MIN_FORMAT):
                    meta_issues.add(
                        f"pack.min_format={pack.get('min_format')!r}, expected {list(P.MIN_FORMAT)}"
                    )
                if pack.get("max_format") != list(P.MAX_FORMAT):
                    meta_issues.add(
                        f"pack.max_format={pack.get('max_format')!r}, expected {list(P.MAX_FORMAT)}"
                    )
                if pack.get("description") != P.PACK_DESCRIPTION:
                    meta_issues.add(
                        f"pack.description={_short(pack.get('description'), 60)} does not match contract PACK_DESCRIPTION"
                    )
                if set(obj) != {"pack"}:
                    meta_issues.add(
                        f"pack.mcmeta must contain only the 'pack' object; got keys {sorted(set(obj))}"
                    )
                canonical = (
                    json.dumps(obj, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
                ).encode("utf-8")
                if data != canonical:
                    meta_issues.add(
                        "pack.mcmeta bytes do not equal the canonical plain {pack} document"
                    )
                mcmeta = obj
            except _JsonError as exc:
                meta_issues.add(str(exc))
        self.mcmeta = mcmeta
        self.report.add(
            "pack.mcmeta",
            not meta_issues,
            meta_issues.detail(
                f"pack_format={P.PACK_FORMAT}, min_format={list(P.MIN_FORMAT)}, "
                f"max_format={list(P.MAX_FORMAT)}, description matches contract; "
                "plain {pack} metadata, no filter override, canonical bytes"
            ),
        )

        icon_issues = Issues()
        icon = self.read_entry("pack.png")
        icon_summary = "pack.png"
        if icon is None:
            icon_issues.add("pack.png missing or unreadable")
        elif not icon.startswith(PNG_SIGNATURE):
            icon_issues.add("pack.png does not start with the PNG signature")
        else:
            try:
                with Image.open(io.BytesIO(icon)) as image:
                    image.load()
                    fmt, size, mode = image.format, image.size, image.mode
                width, height = size
                icon_summary = f"pack.png valid PNG {width}x{height} {mode}"
                if fmt != "PNG":
                    icon_issues.add(f"pack.png format is {fmt!r}, expected PNG")
                if width != height:
                    icon_issues.add(f"pack.png is {width}x{height}, expected a square icon")
                if width not in (64, 256):
                    icon_issues.add(
                        f"pack.png is {width}x{height}, expected 64x64 or 256x256 per contract"
                    )
            except Exception as exc:  # noqa: BLE001
                icon_issues.add(f"pack.png is not a decodable PNG: {type(exc).__name__}: {exc}")
        self.report.add("pack.icon", not icon_issues, icon_issues.detail(icon_summary))

    # -- manifest --------------------------------------------------------

    def _load_manifest(self) -> None:
        data = self.read_entry(P.MANIFEST_ENTRY)
        if data is None:
            self.manifest_error = f"{P.MANIFEST_ENTRY} missing or unreadable"
        else:
            try:
                obj = load_json_bytes(data, P.MANIFEST_ENTRY)
                if not isinstance(obj, dict):
                    raise _JsonError(f"{P.MANIFEST_ENTRY}: root is not a JSON object")
                self.manifest = obj
            except _JsonError as exc:
                self.manifest_error = str(exc)
        self.report.add(
            "manifest.parse",
            self.manifest is not None,
            f"{P.MANIFEST_ENTRY} parses as a JSON object"
            if self.manifest is not None
            else self.manifest_error,
        )

    def _report_manifest_unavailable(self) -> None:
        reason = self.manifest_error or "manifest unavailable"
        for name in (
            "manifest.schema",
            "manifest.identity",
            "manifest.source_jar",
            "manifest.ai_cache",
            "manifest.policy",
            "manifest.textures",
            "manifest.stats",
            "manifest.counts",
            "sidecars.relocated",
            "sidecars.format",
            "sidecars.normals",
            "semantics.cutout",
            "semantics.pixels",
            "semantics.diversity",
            "semantics.emission",
            "semantics.metal",
            "semantics.representatives",
        ):
            self.report.add(name, False, f"cannot check: {reason}")

    def _check_manifest_structure(self) -> None:
        m = self.manifest
        if m is None:
            return

        schema = Issues()
        if not is_int(m.get("schema")) or m.get("schema") != P.MANIFEST_SCHEMA:
            schema.add(f"schema={m.get('schema')!r}, expected {P.MANIFEST_SCHEMA}")
        for key in MANIFEST_TOP_KEYS:
            if key not in m:
                schema.add(f"missing top-level key {key!r}")
            elif key != "schema" and not isinstance(m[key], dict):
                schema.add(f"top-level {key!r} must be an object, got {type(m[key]).__name__}")
        self.report.add(
            "manifest.schema",
            not schema,
            schema.detail("schema=1; required top-level keys and object types present"),
        )

        identity = Issues()
        pack = m.get("pack") if isinstance(m.get("pack"), dict) else {}
        expected_pack: dict[str, Any] = {
            "name": P.PACK_NAME,
            "version": P.PACK_VERSION,
            "id": P.PACK_ID,
            "format": P.PACK_FORMAT,
            "min_format": list(P.MIN_FORMAT),
            "max_format": list(P.MAX_FORMAT),
            "description": P.PACK_DESCRIPTION,
        }
        for key in MANIFEST_PACK_KEYS:
            got = pack.get(key, _MISSING)
            if got != expected_pack[key]:
                identity.add(
                    f"manifest.pack.{key}={_short(None if got is _MISSING else got, 60)}, "
                    f"expected {_short(expected_pack[key], 60)}"
                )
        if self.mcmeta is not None and isinstance(self.mcmeta.get("pack"), dict):
            meta_pack = self.mcmeta["pack"]
            if pack.get("format") != meta_pack.get("pack_format"):
                identity.add(
                    f"manifest.pack.format={pack.get('format')!r} != "
                    f"pack.mcmeta pack_format={meta_pack.get('pack_format')!r}"
                )
            if pack.get("min_format") != meta_pack.get("min_format"):
                identity.add("manifest.pack.min_format != pack.mcmeta pack.min_format")
            if pack.get("max_format") != meta_pack.get("max_format"):
                identity.add("manifest.pack.max_format != pack.mcmeta pack.max_format")
            if pack.get("description") != meta_pack.get("description"):
                identity.add("manifest.pack.description != pack.mcmeta pack.description")
        elif not isinstance(pack.get("name"), str):
            identity.add("manifest.pack is missing or not an object")
        self.report.add(
            "manifest.identity",
            not identity,
            identity.detail(
                f"name={P.PACK_NAME} version={P.PACK_VERSION} id={P.PACK_ID} format={P.PACK_FORMAT}; "
                "min/max and description match pack.mcmeta"
            ),
        )

        source = Issues()
        sj = m.get("source_jar")
        if not isinstance(sj, dict):
            source.add("source_jar missing or not an object")
        else:
            filename = sj.get("filename")
            jar_sha = sj.get("sha256")
            jar_size = sj.get("size_bytes")
            if (
                not isinstance(filename, str)
                or not filename
                or filename != Path(filename).name
                or "/" in filename
                or "\\" in filename
            ):
                source.add(f"filename={filename!r} must be a bare jar file name")
            if not isinstance(jar_sha, str) or not HEX64_RE.fullmatch(jar_sha):
                source.add(f"sha256={_short(jar_sha)} is not 64 hex characters")
            if not is_int(jar_size) or jar_size <= 0:
                source.add(f"size_bytes={jar_size!r} must be a positive integer")
            if self.jar_loaded and self.jar_path is not None:
                if isinstance(jar_sha, str) and jar_sha.lower() != self.jar_sha256:
                    source.add(f"sha256={jar_sha} != actual jar sha256={self.jar_sha256}")
                if jar_size != self.jar_size:
                    source.add(f"size_bytes={jar_size!r} != actual jar size {self.jar_size}")
                if isinstance(filename, str) and filename != self.jar_path.name:
                    source.add(f"filename={filename!r} != jar file name {self.jar_path.name!r}")
            else:
                source.add("client jar unavailable: cannot verify source_jar sha256/size_bytes")
        self.report.add(
            "manifest.source_jar",
            not source,
            source.detail(
                f"filename={self.jar_path.name if self.jar_path else '?'} "
                f"sha256={self.jar_sha256} size_bytes={self.jar_size} match the supplied jar"
            ),
        )

        cache = Issues()
        ac = m.get("ai_cache")
        textures_obj = m.get("textures")
        texture_count = len(textures_obj) if isinstance(textures_obj, dict) else None
        cache_ok_detail = "ai_cache metadata present"
        if not isinstance(ac, dict):
            cache.add("ai_cache missing or not an object")
        else:
            path = ac.get("path")
            cache_sha = ac.get("sha256")
            model = ac.get("model")
            prompt = ac.get("prompt_version")
            mapped = ac.get("mapped_textures")
            path_ok = (
                isinstance(path, str)
                and bool(path)
                and not Path(path).is_absolute()
                and re.match(r"^[A-Za-z]:", path) is None
                and "\\" not in path
                and ".." not in Path(path).parts
            )
            if not path_ok:
                cache.add(f"path={_short(path)} must be a relative repo path without '..'")
            if not isinstance(cache_sha, str) or not HEX64_RE.fullmatch(cache_sha):
                cache.add(f"sha256={_short(cache_sha)} is not 64 hex characters")
            if not isinstance(model, str) or not model.strip():
                cache.add(f"model={_short(model)} must be a non-empty string")
            if prompt != P.AI_PROMPT_VERSION:
                cache.add(f"prompt_version={_short(prompt)}, expected {P.AI_PROMPT_VERSION!r}")
            if not is_int(mapped) or mapped < 0:
                cache.add(f"mapped_textures={mapped!r} must be a non-negative integer")
            elif texture_count is not None and mapped != texture_count:
                cache.add(
                    f"mapped_textures={mapped} != manifest textures count {texture_count}"
                )
            cache_ok_detail = (
                f"path={path} prompt_version={prompt} model={model} mapped_textures={mapped}"
            )
        self.report.add("manifest.ai_cache", not cache, cache.detail(cache_ok_detail))

        policy = Issues()
        pol = m.get("policy")
        if not isinstance(pol, dict):
            policy.add("policy missing or not an object")
        else:
            for key, want in EXPECTED_POLICY.items():
                if pol.get(key) != want:
                    policy.add(f"policy.{key}={pol.get(key)!r}, expected {want!r}")
            for key in sorted(set(pol) - set(EXPECTED_POLICY)):
                policy.add(f"policy has unexpected key {key!r}")
        self.report.add(
            "manifest.policy",
            not policy,
            policy.detail(
                "vanilla_assets='byte-identical', vanilla_art='byte-identical', "
                "sidecar_layout='relocated textures/labpbr/block (loader-preferred safe tree)', "
                "pbr_standard='LabPBR 1.3'"
            ),
        )

    # -- entries, vanilla assets, sidecars -------------------------------

    def _check_relocation(self) -> None:
        issues = Issues()
        name_set = set(self.names)
        relocated = [
            name
            for name in self.names
            if name.startswith(P.RELOCATED_SIDECAR_PREFIX)
            and name.endswith(P.BLOCK_TEXTURE_SUFFIX)
            and name[: -len(P.BLOCK_TEXTURE_SUFFIX)].endswith(("_s", "_n"))
        ]
        relocated_set = set(relocated)
        legacy = [
            name
            for name in self.names
            if name.startswith(P.BLOCK_TEXTURE_PREFIX)
            and name.endswith(P.BLOCK_TEXTURE_SUFFIX)
            and name[: -len(P.BLOCK_TEXTURE_SUFFIX)].endswith(("_s", "_n"))
        ]
        expected = {path for pair in self.expected_sidecars.values() for path in pair}
        for name in sorted(legacy)[:MAX_EXAMPLES]:
            issues.add(
                f"legacy sidecar under textures/block: {name!r} "
                f"(generated maps must live under {P.RELOCATED_SIDECAR_PREFIX})"
            )
        if len(legacy) > MAX_EXAMPLES:
            issues.add(f"... and {len(legacy) - MAX_EXAMPLES} more legacy block sidecars")
        missing = sorted(expected - relocated_set)
        for name in missing[:MAX_EXAMPLES]:
            kind = "specular" if name.endswith(P.SPECULAR_SUFFIX) else "normal"
            issues.add(f"missing relocated {kind} sidecar {name!r}")
        if len(missing) > MAX_EXAMPLES:
            issues.add(f"... and {len(missing) - MAX_EXAMPLES} more missing relocated sidecars")
        tree_entries = {
            name for name in self.names if name.startswith(P.RELOCATED_SIDECAR_PREFIX)
        }
        extra = sorted(tree_entries - expected)
        for name in extra[:MAX_EXAMPLES]:
            issues.add(f"unexpected entry in relocated sidecar tree: {name!r}")
        if len(extra) > MAX_EXAMPLES:
            issues.add(f"... and {len(extra) - MAX_EXAMPLES} more unexpected relocated entries")
        if self.jar_loaded:
            collisions = sorted(expected & set(self.jar_assets))
            for name in collisions[:MAX_EXAMPLES]:
                issues.add(f"relocated sidecar path collides with vanilla jar asset {name!r}")
            if len(collisions) > MAX_EXAMPLES:
                issues.add(f"... and {len(collisions) - MAX_EXAMPLES} more relocated collisions")
        missing_bases = [stem for stem in self.base_stems if self.base_path(stem) not in name_set]
        for stem in missing_bases[:MAX_EXAMPLES]:
            issues.add(f"base texture missing for relocated sidecar stem: {self.base_path(stem)!r}")
        if len(missing_bases) > MAX_EXAMPLES:
            issues.add(f"... and {len(missing_bases) - MAX_EXAMPLES} more missing base textures")
        sidecar_stems = {
            name[len(P.RELOCATED_SIDECAR_PREFIX):]
            .removesuffix(P.SPECULAR_SUFFIX)
            .removesuffix(P.NORMAL_SUFFIX)
            for name in relocated
        }
        unexpected_stems = sorted(sidecar_stems - set(self.base_stems))
        if unexpected_stems:
            issues.add(
                f"relocated sidecar stems not present in base block stems: {unexpected_stems[:MAX_EXAMPLES]}"
            )
        spec_count = sum(1 for name in relocated if name.endswith(P.SPECULAR_SUFFIX))
        normal_count = sum(1 for name in relocated if name.endswith(P.NORMAL_SUFFIX))
        detail = (
            f"0 sidecars under textures/block; {len(relocated)} relocated sidecars under "
            f"textures/labpbr/block ({spec_count} _s + {normal_count} _n); stems match "
            f"{len(self.base_stems)} base block stems; base textures present; collisions=0; "
            "loader-preferred tree, never stitched"
        )
        self.report.add("sidecars.relocated", not issues, issues.detail(detail))

    def _check_entries_and_sidecars(self) -> None:
        name_set = set(self.names)
        pack_assets = [
            name
            for name in self.names
            if name.startswith(P.VANILLA_ASSET_PREFIX) and not name.endswith("/")
        ]

        if self.jar_loaded:
            self.base_stems = sorted(self.jar_block_bases)
            self.base_block_names = {
                stem: self.jar_block_bases[stem] for stem in self.base_stems
            }
        else:
            manifest_textures = (
                self.manifest.get("textures")
                if isinstance(self.manifest, dict)
                and isinstance(self.manifest.get("textures"), dict)
                else None
            )
            if manifest_textures is not None and all(
                isinstance(key, str) for key in manifest_textures
            ):
                self.base_stems = sorted(manifest_textures)
            else:
                stems = []
                for name in pack_assets:
                    if not name.startswith(P.BLOCK_TEXTURE_PREFIX) or not name.endswith(".png"):
                        continue
                    rel = name[len(P.BLOCK_TEXTURE_PREFIX):]
                    if "/" in rel:
                        continue
                    stem = rel[: -len(".png")]
                    if stem.endswith(("_s", "_n")):
                        continue
                    stems.append(stem)
                self.base_stems = sorted(set(stems))
            self.base_block_names = {
                stem: self.base_path(stem) for stem in self.base_stems
            }

        self.expected_sidecars = {
            stem: (self.spec_path(stem), self.normal_path(stem))
            for stem in self.base_stems
        }
        expected_sidecar_paths = {
            path for pair in self.expected_sidecars.values() for path in pair
        }

        self._check_relocation()

        if self.jar_loaded:
            vanilla_names = set(self.jar_assets)

            entries = Issues()
            allowed = vanilla_names | expected_sidecar_paths | set(FIXED_ENTRIES)
            for name in self.names:
                if name not in allowed:
                    entries.add(f"unexpected entry {name!r}")
            self.report.add(
                "pack.entries",
                not entries,
                entries.detail(
                    f"all {len(self.names)} entries are vanilla assets, relocated LabPBR sidecars, "
                    "pack.mcmeta, pack.png or the manifest"
                ),
            )

            vanilla = Issues()
            missing = sorted(vanilla_names - name_set)
            for name in missing:
                vanilla.add(f"missing vanilla asset {name!r}")
            byte_identical = 0
            for name in sorted(vanilla_names & name_set):
                data = self.read_entry(name)
                if data is None:
                    continue
                if data != self.jar_assets[name]:
                    vanilla.add(
                        f"modified vanilla asset {name!r} "
                        f"(jar sha256={sha256_bytes(self.jar_assets[name])[:16]}..., "
                        f"pack sha256={sha256_bytes(data)[:16]}..., "
                        f"bytes {len(self.jar_assets[name])}->{len(data)})"
                    )
                else:
                    byte_identical += 1
            if VANILLA_ATLAS_ENTRY not in vanilla_names:
                vanilla.add(
                    f"client jar is missing the vanilla atlas definition {VANILLA_ATLAS_ENTRY!r}; "
                    "the pack must keep the vanilla blocks atlas definition byte-identical"
                )
            non_minecraft = [n for n in vanilla_names if not n.startswith("assets/minecraft/")]
            png_count = sum(1 for n in vanilla_names if n.endswith(".png"))
            atlas_entry = self.jar_assets.get(VANILLA_ATLAS_ENTRY)
            atlas_note = (
                f"{VANILLA_ATLAS_ENTRY} untouched ({len(atlas_entry)} bytes, "
                f"sha256={sha256_bytes(atlas_entry)[:16]}...); "
                if atlas_entry is not None
                else f"{VANILLA_ATLAS_ENTRY} missing from jar; "
            )
            self.report.add(
                "vanilla.assets",
                not vanilla,
                vanilla.detail(
                    f"{byte_identical}/{len(vanilla_names)} jar assets byte-identical "
                    f"(all jar assets, no overlay); {atlas_note}"
                    f"vanilla_art=byte-identical; "
                    f"(vanilla_pngs={png_count}; non-minecraft assets={len(non_minecraft)}; "
                    f"assets/.mcassetsroot={'assets/.mcassetsroot' in vanilla_names}; "
                    f"jar sha256={self.jar_sha256[:16]}... size={self.jar_size})"
                ),
            )

            sidecars = Issues()
            collisions = sorted(expected_sidecar_paths & vanilla_names)
            for path in collisions:
                sidecars.add(f"sidecar path collides with vanilla asset {path!r}")
            missing_s = [stem for stem in self.base_stems if self.spec_path(stem) not in name_set]
            missing_n = [stem for stem in self.base_stems if self.normal_path(stem) not in name_set]
            for stem in missing_s:
                sidecars.add(
                    f"missing specular sidecar {self.spec_path(stem)!r} for base {self.base_path(stem)!r}"
                )
            for stem in missing_n:
                sidecars.add(
                    f"missing normal sidecar {self.normal_path(stem)!r} for base {self.base_path(stem)!r}"
                )
            pack_block_pngs = [
                n
                for n in pack_assets
                if n.startswith(P.BLOCK_TEXTURE_PREFIX) and n.endswith(".png")
            ]
            extras = [
                n
                for n in sorted(pack_block_pngs)
                if n not in vanilla_names and n not in expected_sidecar_paths
            ]
            for name in extras:
                sidecars.add(f"extra block texture/sidecar {name!r}")
            self.report.add(
                "vanilla.sidecars",
                not sidecars,
                sidecars.detail(
                    f"bases={len(self.base_stems)}; relocated specular _s={len(self.base_stems) - len(missing_s)}; "
                    f"relocated normal _n={len(self.base_stems) - len(missing_n)}; collisions=0; "
                    "legacy textures/block sidecars=0; extras=0"
                ),
            )
            return

        # -- jar-less partial mode (full acceptance requires the jar) ------
        entries = Issues()
        for name in self.names:
            if name in FIXED_ENTRIES:
                continue
            if name.startswith(P.VANILLA_ASSET_PREFIX) and not name.endswith("/"):
                if name.startswith(P.BLOCK_TEXTURE_PREFIX) and name.endswith(".png"):
                    if (
                        name not in self.base_block_names.values()
                        and name not in expected_sidecar_paths
                    ):
                        entries.add(f"unexpected block texture/sidecar entry {name!r}")
                continue
            entries.add(
                f"unexpected entry {name!r} (outside assets/, pack.mcmeta, pack.png, manifest)"
            )
        self.report.add(
            "pack.entries",
            not entries,
            entries.detail("no unexpected top-level entries (jar-less partial check)"),
        )

        reason = self.jar_missing_reason or "client jar unavailable"
        self.report.add(
            "vanilla.assets",
            False,
            f"{reason}; pass --jar <minecraft-client-deobf-26.4.jar> for the required "
            "byte-identical vanilla asset and source_jar checks",
        )

        sidecars = Issues()
        base_paths = set(self.base_block_names.values())
        collisions = sorted(expected_sidecar_paths & base_paths)
        for path in collisions:
            sidecars.add(f"sidecar path collides with base texture {path!r}")
        for stem in self.base_stems:
            if self.spec_path(stem) not in name_set:
                sidecars.add(
                    f"missing specular sidecar {self.spec_path(stem)!r} for base {stem!r}"
                )
            if self.normal_path(stem) not in name_set:
                sidecars.add(
                    f"missing normal sidecar {self.normal_path(stem)!r} for base {stem!r}"
                )
        extras = [
            n
            for n in sorted(pack_assets)
            if n.startswith(P.BLOCK_TEXTURE_PREFIX)
            and n.endswith(".png")
            and n not in base_paths
            and n not in expected_sidecar_paths
        ]
        for name in extras:
            sidecars.add(f"extra block texture/sidecar {name!r}")
        self.report.add(
            "vanilla.sidecars",
            not sidecars,
            sidecars.detail(
                f"jar-less: {len(self.base_stems)} bases each have relocated _s and _n sidecars; "
                "collisions=0; extras=0"
            ),
        )

    # -- per-texture processing -----------------------------------------

    def _process_textures(self) -> None:
        m = self.manifest
        assert m is not None
        tex_obj = m.get("textures")
        manifest_tex: dict[str, Any] = tex_obj if isinstance(tex_obj, dict) else {}

        buckets: dict[str, Issues] = {
            key: Issues()
            for key in (
                "format",
                "normals",
                "cutout",
                "pixels",
                "manifest_textures",
                "manifest_stats",
            )
        }
        mt = buckets["manifest_textures"]
        if not isinstance(tex_obj, dict):
            mt.add("manifest.textures missing or not an object")

        expected = set(self.base_stems)
        for stem in sorted(expected - set(manifest_tex)):
            mt.add(f"manifest texture entry missing for base {stem!r}")
        for stem in sorted(set(manifest_tex) - expected):
            mt.add(f"manifest texture entry {stem!r} has no matching base block PNG")

        keep_extras = {k: v for k, v in manifest_tex.items() if k not in expected}

        for stem in self.base_stems:
            base_name = self.base_block_names.get(stem, self.base_path(stem))
            spec_name = self.spec_path(stem)
            normal_name = self.normal_path(stem)
            base_bytes = self.read_entry(base_name)
            spec_bytes = self.read_entry(spec_name)
            normal_bytes = self.read_entry(normal_name)
            entry = manifest_tex.get(stem)

            if base_bytes is None:
                buckets["format"].add(f"{stem}: base PNG {base_name!r} missing or unreadable")
                if isinstance(entry, dict):
                    self._check_manifest_entry_without_pixels(stem, entry, buckets)
                continue

            base_sha = sha256_bytes(base_bytes)
            try:
                base_rgba, base_size, _base_mode = decode_base_png(base_bytes)
            except ValueError as exc:
                buckets["format"].add(f"{stem}: base PNG {base_name!r} cannot decode: {exc}")
                if isinstance(entry, dict):
                    self._check_manifest_entry_without_pixels(stem, entry, buckets)
                continue

            width, height = base_size
            frames = frames_for(width, height)
            self.actual_animated += int(frames > 1)

            profile: Any = None
            if entry is None:
                pass
            elif not isinstance(entry, dict):
                mt.add(f"{stem}: manifest texture entry is not an object")
            else:
                for key in (
                    "profile",
                    "width",
                    "height",
                    "frames",
                    "base_sha256",
                    "specular",
                    "normal",
                ):
                    if key not in entry:
                        mt.add(f"{stem}: manifest field {key!r} missing")
                profile_id = entry.get("profile")
                if not isinstance(profile_id, str) or profile_id not in P.PROFILES:
                    mt.add(f"{stem}: unknown or invalid profile {_short(profile_id)}")
                else:
                    profile = P.PROFILES[profile_id]
                if not is_int(entry.get("width")) or not is_int(entry.get("height")):
                    mt.add(
                        f"{stem}: manifest width/height must be integers, got "
                        f"{entry.get('width')!r}/{entry.get('height')!r}"
                    )
                elif entry.get("width") != width or entry.get("height") != height:
                    mt.add(
                        f"{stem}: manifest width/height={entry.get('width')}x{entry.get('height')}, "
                        f"decoded base is {width}x{height}"
                    )
                if not is_int(entry.get("frames")):
                    mt.add(f"{stem}: manifest frames must be an integer, got {entry.get('frames')!r}")
                elif entry.get("frames") != frames:
                    mt.add(
                        f"{stem}: manifest frames={entry.get('frames')}, expected {frames} "
                        f"for {width}x{height} base"
                    )
                bsha = entry.get("base_sha256")
                if not isinstance(bsha, str) or not HEX64_RE.fullmatch(bsha):
                    mt.add(f"{stem}: base_sha256={_short(bsha)} is not 64 hex characters")
                elif bsha.lower() != base_sha:
                    mt.add(
                        f"{stem}: base_sha256 mismatch (manifest {bsha[:16]}..., actual {base_sha[:16]}...)"
                    )
                for kind, data in (("specular", spec_bytes), ("normal", normal_bytes)):
                    sub = entry.get(kind)
                    if not isinstance(sub, dict):
                        mt.add(f"{stem}: manifest {kind} object missing or not an object")
                        continue
                    if data is not None:
                        actual_sha = sha256_bytes(data)
                        sha = sub.get("sha256")
                        size = sub.get("size_bytes")
                        if not isinstance(sha, str) or not HEX64_RE.fullmatch(sha):
                            mt.add(f"{stem}: {kind}.sha256={_short(sha)} is not 64 hex characters")
                        elif sha.lower() != actual_sha:
                            mt.add(
                                f"{stem}: {kind}.sha256 mismatch (manifest {sha[:16]}..., "
                                f"actual {actual_sha[:16]}...)"
                            )
                        if not is_int(size) or size != len(data):
                            mt.add(
                                f"{stem}: {kind}.size_bytes={size!r} != actual zip entry size {len(data)}"
                            )
                    stats = sub.get("stats")
                    if not isinstance(stats, dict):
                        buckets["manifest_stats"].add(
                            f"{stem}.{kind}.stats missing or not an object"
                        )
                    else:
                        self._check_stats_fields(
                            stem, kind, stats, width * height, buckets["manifest_stats"]
                        )

            spec_arr: np.ndarray | None = None
            normal_arr: np.ndarray | None = None
            for kind, data, name in (
                ("specular", spec_bytes, spec_name),
                ("normal", normal_bytes, normal_name),
            ):
                if data is None:
                    # Missing sidecars are reported under vanilla.sidecars; manifest hash
                    # mismatches are reported above.
                    continue
                try:
                    arr, size = decode_sidecar_png(data)
                except ValueError as exc:
                    buckets["format"].add(f"{stem}: {kind} map {name!r} is not an RGBA8 PNG: {exc}")
                    continue
                if size != base_size:
                    buckets["format"].add(
                        f"{stem}: {kind} map {name!r} is {size[0]}x{size[1]}, base is "
                        f"{width}x{height} (full animation strip required)"
                    )
                    continue
                if kind == "specular":
                    spec_arr = arr
                else:
                    normal_arr = arr

            if spec_arr is None or normal_arr is None:
                continue

            record = self._analyse_texture(
                stem, base_rgba, spec_arr, normal_arr, profile, buckets
            )
            measured = measure_maps(base_rgba, spec_arr, normal_arr)
            record["measured"] = measured
            record["spec_sha"] = sha256_bytes(spec_bytes) if spec_bytes is not None else ""
            record["normal_sha"] = sha256_bytes(normal_bytes) if normal_bytes is not None else ""
            self.records[stem] = record

            if isinstance(entry, dict):
                for kind in ("specular", "normal"):
                    sub = entry.get(kind)
                    stats = sub.get("stats") if isinstance(sub, dict) else None
                    if isinstance(stats, dict):
                        self._compare_stats(
                            stem, kind, stats, measured, buckets["manifest_stats"]
                        )

        # Manifest entries that have no matching base texture still need type checks.
        for stem, entry in sorted(keep_extras.items()):
            if isinstance(entry, dict):
                self._check_manifest_entry_without_pixels(stem, entry, buckets)

        fmt_issues = buckets["format"]
        self.report.add(
            "sidecars.format",
            not fmt_issues,
            fmt_issues.detail(
                f"{len(self.records)}/{len(self.base_stems)} textures decoded: all _s/_n maps are "
                "true RGBA8 PNGs with dimensions identical to their base (full animation strips)"
            ),
        )
        norm_issues = buckets["normals"]
        self.report.add(
            "sidecars.normals",
            not norm_issues,
            norm_issues.detail(
                f"{len(self.records)} normal maps: decoded RG and AO/height bytes in range; "
                f"every texel decodes inside the unit disk (nx^2+ny^2 <= {MAX_NORMAL_XY2})"
            ),
        )
        cut_issues = buckets["cutout"]
        self.report.add(
            "semantics.cutout",
            not cut_issues,
            cut_issues.detail(
                f"{self.total_cutout_texels} transparent cutout texels across "
                f"{self.cutout_textures} textures: _s.A=0, _s.G<230, _n RG=128/128, AO=255, height=0"
            ),
        )
        pix_issues = buckets["pixels"]
        self.report.add(
            "semantics.pixels",
            not pix_issues,
            pix_issues.detail(
                f"{len(self.records)} textures: profile channel semantics match "
                "(emission_mode, dielectric F0, metal IDs, LabPBR B, roughness bounds)"
            ),
        )
        self.report.add(
            "manifest.textures",
            not mt,
            mt.detail(
                f"{len(self.base_stems)} texture entries: every base mapped to a valid profile; "
                "sha256/size_bytes/base_sha256/width/height/frames match zip entries"
            ),
        )
        stat_issues = buckets["manifest_stats"]
        self.report.add(
            "manifest.stats",
            not stat_issues,
            stat_issues.detail(
                f"{len(self.records)} textures: required stats present with valid types/ranges and "
                "recomputed pixel statistics match (opaque_fraction, emissive, metal, roughness, AO, height, tilt)"
            ),
        )

    def _check_manifest_entry_without_pixels(
        self, stem: str, entry: dict[str, Any], buckets: dict[str, Issues]
    ) -> None:
        """Light structural checks for entries whose base PNG was missing/unreadable."""
        mt = buckets["manifest_textures"]
        pid = entry.get("profile")
        if not isinstance(pid, str) or pid not in P.PROFILES:
            mt.add(f"{stem}: unknown or invalid profile {_short(pid)}")
        for kind in ("specular", "normal"):
            sub = entry.get(kind)
            if not isinstance(sub, dict):
                mt.add(f"{stem}: manifest {kind} object missing or not an object")
            elif not isinstance(sub.get("stats"), dict):
                buckets["manifest_stats"].add(f"{stem}.{kind}.stats missing or not an object")

    def _analyse_texture(
        self,
        stem: str,
        base_rgba: np.ndarray,
        spec_arr: np.ndarray,
        normal_arr: np.ndarray,
        profile: Any,
        buckets: dict[str, Issues],
    ) -> dict[str, Any]:
        opaque = base_rgba[..., 3] > 0
        transparent = ~opaque
        opaque_count = int(opaque.sum())
        texel_count = int(opaque.size)

        spec_g = spec_arr[..., 1]
        spec_b = spec_arr[..., 2]
        spec_a = spec_arr[..., 3]
        norm_r = normal_arr[..., 0]
        norm_g = normal_arr[..., 1]
        norm_b = normal_arr[..., 2]
        norm_a = normal_arr[..., 3]

        # Reserved emitter sentinel is never legal, on any texel.
        sentinel = spec_a == 255
        if bool(sentinel.any()):
            count = int(sentinel.sum())
            x, y = _first_xy(sentinel)
            buckets["pixels"].add(
                f"{stem}: reserved _s.A=255 sentinel in {count} texel(s), first at x={x}, y={y} "
                "(allowed emission bounds 0..254)"
            )

        # Transparent cutouts must stay completely neutral.
        if bool(transparent.any()):
            cut = buckets["cutout"]
            bad = transparent & (spec_a != 0)
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                cut.add(
                    f"{stem}: {count} transparent texel(s) emit (_s.A={int(spec_a[y, x])} at x={x}, y={y}; "
                    f"transparent max={int(spec_a[transparent].max())}; expected A=0)"
                )
            bad = transparent & (spec_g >= 230)
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                cut.add(
                    f"{stem}: {count} transparent texel(s) are metal (_s.G={int(spec_g[y, x])} at x={x}, y={y}; "
                    "expected G<230)"
                )
            bad = transparent & ((norm_r != 128) | (norm_g != 128))
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                cut.add(
                    f"{stem}: {count} transparent texel(s) have non-flat normal "
                    f"(_n.RG={int(norm_r[y, x])},{int(norm_g[y, x])} at x={x}, y={y}; expected 128,128)"
                )
            bad = transparent & (norm_b != 255)
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                cut.add(
                    f"{stem}: {count} transparent texel(s) have AO!=255 (_n.B={int(norm_b[y, x])} "
                    f"at x={x}, y={y}; expected B=255)"
                )
            bad = transparent & (norm_a != 0)
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                cut.add(
                    f"{stem}: {count} transparent texel(s) have height!=0 (_n.A={int(norm_a[y, x])} "
                    f"at x={x}, y={y}; expected A=0)"
                )
            self.total_cutout_texels += int(transparent.sum())
            self.cutout_textures += 1

        # Normal encoding validity: every decoded XY must lie in the unit disk.
        nx = (norm_r.astype(np.float64) - 128.0) / 127.0
        ny = (norm_g.astype(np.float64) - 128.0) / 127.0
        xy2 = nx * nx + ny * ny
        invalid = xy2 > MAX_NORMAL_XY2
        if bool(invalid.any()):
            count = int(invalid.sum())
            x, y = _first_xy(invalid)
            buckets["normals"].add(
                f"{stem}: {count} invalid normal texel(s): _n.RG={int(norm_r[y, x])},{int(norm_g[y, x])} "
                f"at x={x}, y={y} decodes to nx^2+ny^2={float(xy2[y, x]):.3f} > {MAX_NORMAL_XY2} "
                "(unit-disk bound)"
            )

        # Base uniformity drives the expected-tilt aggregate check.
        opaque_rgb = base_rgba[..., :3][opaque]
        if opaque_rgb.size:
            opaque_nonuniform = bool(len(np.unique(opaque_rgb, axis=0)) > 1)
        else:
            opaque_nonuniform = False
        # Sparse cutout textures whose opaque texels have no opaque 4-neighbour
        # per periodic animation frame cannot produce a gradient by construction
        # (e.g. firefly_bush_emissive), so flat normals there are legitimate.
        opaque_has_neighbors = False
        if bool(opaque.any()):
            frame_count = frames_for(base_rgba.shape[1], base_rgba.shape[0])
            frame_h = base_rgba.shape[0] // frame_count
            for frame_index in range(frame_count):
                frame_mask = opaque[frame_index * frame_h : (frame_index + 1) * frame_h, :]
                if not bool(frame_mask.any()):
                    continue
                neighbours = (
                    np.roll(frame_mask, 1, axis=0)
                    | np.roll(frame_mask, 1, axis=1)
                    | np.roll(frame_mask, -1, axis=0)
                    | np.roll(frame_mask, -1, axis=1)
                )
                if bool((frame_mask & neighbours).any()):
                    opaque_has_neighbors = True
                    break

        rough = roughness_from_specular_r(spec_arr)
        rough_mean_opaque: float | None = None

        if profile is not None:
            pix = buckets["pixels"]
            mode = profile.emission_mode
            emissive_texels = int((spec_a > 0).sum())
            emissive_max = int(spec_a.max()) if texel_count else 0
            if mode == "none":
                if emissive_texels > 0:
                    x, y = _first_xy(spec_a > 0)
                    pix.add(
                        f"{stem}: profile {profile.id} emission_mode=none but {emissive_texels} texel(s) "
                        f"emit (_s.A max={emissive_max} at x={x}, y={y}; expected A=0 everywhere)"
                    )
            elif mode == "all" and opaque_count > 0:
                frac = float((spec_a[opaque] > 0).mean())
                if emissive_max == 0:
                    pix.add(
                        f"{stem}: profile {profile.id} emission_mode=all but _s.A=0 everywhere "
                        "(expected nonzero emission for opaque texels)"
                    )
                elif frac < 0.95:
                    pix.add(
                        f"{stem}: profile {profile.id} emission_mode=all emits on only {frac:.3f} of "
                        "opaque texels (expected >= 0.95; bounds 0..254)"
                    )

            if profile.metal is None:
                bad = opaque & (spec_g >= 230)
                if bool(bad.any()):
                    count = int(bad.sum())
                    x, y = _first_xy(bad)
                    pix.add(
                        f"{stem}: dielectric profile {profile.id} has {count} opaque metal texel(s) "
                        f"(_s.G={int(spec_g[y, x])} at x={x}, y={y}; expected G<=229)"
                    )
                expected_g = P.dielectric_f0_to_green(profile.f0)
                bad = opaque & (np.abs(spec_g.astype(np.int16) - expected_g) > 2)
                if bool(bad.any()):
                    count = int(bad.sum())
                    x, y = _first_xy(bad)
                    vals = spec_g[opaque]
                    pix.add(
                        f"{stem}: dielectric profile {profile.id} _s.G differs from "
                        f"dielectric_f0_to_green({profile.f0})={expected_g} +/-2 on {count} opaque texel(s) "
                        f"(range {int(vals.min())}..{int(vals.max())}; first at x={x}, y={y})"
                    )
            else:
                metal_sel = opaque & (spec_g >= 230)
                metal_count = int(metal_sel.sum())
                if profile.metal_mask == "opaque":
                    if opaque_count == 0:
                        pix.add(f"{stem}: metal profile {profile.id} has no opaque texels")
                    else:
                        expected_id = P.PREDEFINED_METAL_IDS.get(profile.metal)
                        if profile.metal != "custom" and expected_id is not None:
                            bad = opaque & (spec_g != expected_id)
                            if bool(bad.any()):
                                count = int(bad.sum())
                                x, y = _first_xy(bad)
                                pix.add(
                                    f"{stem}: profile {profile.id} expects metal G={expected_id} on all opaque "
                                    f"texels; {count} differ (_s.G={int(spec_g[y, x])} at x={x}, y={y}; "
                                    "metal id bounds 230..255)"
                                )
                        else:
                            bad = opaque & (spec_g < 230)
                            if bool(bad.any()):
                                count = int(bad.sum())
                                x, y = _first_xy(bad)
                                pix.add(
                                    f"{stem}: profile {profile.id} expects metal G>=230 on all opaque texels; "
                                    f"{count} dielectric (_s.G={int(spec_g[y, x])} at x={x}, y={y})"
                                )
                        frac = metal_count / opaque_count
                        if frac <= 0.5:
                            pix.add(
                                f"{stem}: profile {profile.id} metal_fraction={frac:.3f} of opaque texels "
                                "(expected majority metal > 0.5, G>=230)"
                            )
                elif profile.metal_mask == "copper_oxide":
                    copper_id = P.PREDEFINED_METAL_IDS["copper"]
                    bad = metal_sel & (spec_g != copper_id)
                    if bool(bad.any()):
                        count = int(bad.sum())
                        x, y = _first_xy(bad)
                        pix.add(
                            f"{stem}: profile {profile.id} copper metal must use G={copper_id}; "
                            f"{count} texel(s) differ (_s.G={int(spec_g[y, x])} at x={x}, y={y})"
                        )

            expected_b = P.material_blue(profile.porosity, profile.sss)
            bad = opaque & (np.abs(spec_b.astype(np.int16) - expected_b) > 1)
            if bool(bad.any()):
                count = int(bad.sum())
                x, y = _first_xy(bad)
                vals = spec_b[opaque]
                pix.add(
                    f"{stem}: profile {profile.id} _s.B differs from material_blue"
                    f"(porosity={profile.porosity}, sss={profile.sss})={expected_b} +/-1 on {count} "
                    f"opaque texel(s) (range {int(vals.min())}..{int(vals.max())}; first at x={x}, y={y}; "
                    "LabPBR B bounds 0..255, SSS 65..255)"
                )

            if opaque_count > 0:
                rvals = rough[opaque]
                rough_mean_opaque = float(rvals.mean())
                if profile.patina_roughness is None:
                    if abs(rough_mean_opaque - profile.base_roughness) > 0.2:
                        pix.add(
                            f"{stem}: profile {profile.id} opaque roughness mean={rough_mean_opaque:.3f}, "
                            f"base_roughness={profile.base_roughness:.3f} (tolerance 0.2; decoded bounds 0.04..1.0)"
                        )
                else:
                    metal_sel = opaque & (spec_g >= 230)
                    patina_sel = opaque & (spec_g < 230)
                    if bool(metal_sel.any()):
                        value = float(rough[metal_sel].mean())
                        if abs(value - profile.base_roughness) > 0.2:
                            pix.add(
                                f"{stem}: profile {profile.id} copper-metal roughness mean={value:.3f}, "
                                f"base_roughness={profile.base_roughness:.3f} (tolerance 0.2)"
                            )
                    if bool(patina_sel.any()):
                        value = float(rough[patina_sel].mean())
                        if abs(value - profile.patina_roughness) > 0.2:
                            pix.add(
                                f"{stem}: profile {profile.id} patina dielectric roughness mean={value:.3f}, "
                                f"patina_roughness={profile.patina_roughness:.3f} (tolerance 0.2)"
                            )

        emissive_texels = int((spec_a > 0).sum())
        return {
            "name": stem,
            "profile": profile.id if profile is not None else None,
            "opaque_count": opaque_count,
            "texel_count": texel_count,
            "transparent_texels": int(transparent.sum()),
            "opaque_nonuniform": opaque_nonuniform,
            "opaque_has_neighbors": opaque_has_neighbors,
            "has_tilt": bool(((norm_r != 128) | (norm_g != 128)).any()),
            "distinct_spec_r": int(np.unique(spec_arr[..., 0][opaque]).size) if opaque_count else 0,
            "distinct_height": int(np.unique(norm_a[opaque]).size) if opaque_count else 0,
            "emissive_texels": emissive_texels,
            "emissive_max": int(spec_a.max()) if texel_count else 0,
            "emissive_fraction_opaque": (
                float((spec_a[opaque] > 0).mean()) if opaque_count else 0.0
            ),
            "metal_fraction_opaque": (
                float((opaque & (spec_g >= 230)).sum() / opaque_count) if opaque_count else 0.0
            ),
            "dielectric_fraction_opaque": (
                float((opaque & (spec_g < 230)).sum() / opaque_count) if opaque_count else 0.0
            ),
            "roughness_mean_opaque": rough_mean_opaque,
            "emission_mode": profile.emission_mode if profile is not None else None,
            "emissive_strength": profile.emissive_strength if profile is not None else 0.0,
            "normal_strength": profile.normal_strength if profile is not None else 0.0,
            "metal": profile.metal if profile is not None else None,
            "metal_mask": profile.metal_mask if profile is not None else None,
            "sss": profile.sss if profile is not None else 0.0,
        }

    # -- stats validation ------------------------------------------------

    def _check_stats_fields(
        self,
        stem: str,
        kind: str,
        stats: dict[str, Any],
        texel_count: int,
        issues: Issues,
    ) -> None:
        prefix = f"{stem}.{kind}.stats"
        for key in STATS_REQUIRED:
            if key not in stats:
                issues.add(f"{prefix} missing required field {key!r}")
            elif not is_number(stats[key]):
                issues.add(f"{prefix}.{key}={stats[key]!r} is not a finite number")
        if any(key not in stats or not is_number(stats[key]) for key in STATS_REQUIRED):
            return
        rmin, rmean, rmax = (
            float(stats["roughness_min"]),
            float(stats["roughness_mean"]),
            float(stats["roughness_max"]),
        )
        if not (0.04 - 1e-6 <= rmin <= 1.0 + 1e-6):
            issues.add(f"{prefix}.roughness_min={rmin} out of decoded bounds [0.04, 1.0]")
        if not (0.04 - 1e-6 <= rmax <= 1.0 + 1e-6):
            issues.add(f"{prefix}.roughness_max={rmax} out of decoded bounds [0.04, 1.0]")
        if not (rmin - 1e-6 <= rmean <= rmax + 1e-6):
            issues.add(
                f"{prefix} roughness order invalid: min={rmin} mean={rmean} max={rmax} "
                "(need min<=mean<=max)"
            )
        mf = float(stats["metal_fraction"])
        if not (0.0 <= mf <= 1.0):
            issues.add(f"{prefix}.metal_fraction={mf} out of [0, 1]")
        em_t = stats["emissive_texels"]
        if not is_int(em_t):
            if float(em_t).is_integer():
                em_t = int(em_t)
            else:
                issues.add(f"{prefix}.emissive_texels={em_t!r} must be an integer count")
                em_t = None
        if em_t is not None and not (0 <= em_t <= texel_count):
            issues.add(
                f"{prefix}.emissive_texels={em_t} out of bounds [0, {texel_count}]"
            )
        em_m = stats["emissive_max"]
        if not is_int(em_m):
            if float(em_m).is_integer():
                em_m = int(em_m)
            else:
                issues.add(f"{prefix}.emissive_max={em_m!r} must be an integer")
                em_m = None
        if em_m is not None and not (0 <= em_m <= 254):
            issues.add(f"{prefix}.emissive_max={em_m} out of bounds [0, 254] (255 is reserved)")
        if em_t is not None and em_m is not None:
            if (em_t == 0) != (em_m == 0):
                issues.add(
                    f"{prefix} inconsistent emission: emissive_texels={em_t} vs emissive_max={em_m}"
                )
        if float(stats["normal_mean_abs_xy"]) < 0.0:
            issues.add(f"{prefix}.normal_mean_abs_xy={stats['normal_mean_abs_xy']!r} must be >= 0")
        for key in ("height_mean", "ao_mean"):
            value = float(stats[key])
            if not (0.0 <= value <= 255.0):
                issues.add(f"{prefix}.{key}={value} out of decoded byte bounds [0, 255]")
        of = float(stats["opaque_fraction"])
        if not (0.0 <= of <= 1.0):
            issues.add(f"{prefix}.opaque_fraction={of} out of [0, 1]")

    def _compare_stats(
        self,
        stem: str,
        kind: str,
        stats: dict[str, Any],
        measured: dict[str, Any],
        issues: Issues,
    ) -> None:
        prefix = f"{stem}.{kind}.stats"
        opaque_count = measured["opaque_count"]

        def value(key: str) -> float | None:
            raw = stats.get(key)
            return float(raw) if is_number(raw) else None

        def mismatch(key: str, expected_desc: str) -> None:
            issues.add(
                f"{prefix}.{key}={stats.get(key)!r} does not match recomputed pixels "
                f"({expected_desc})"
            )

        of = value("opaque_fraction")
        if of is not None and abs(of - measured["opaque_fraction"]) > 1e-3:
            mismatch("opaque_fraction", f"actual {measured['opaque_fraction']:.6f}; bounds 0..1")

        for key in ("emissive_texels", "emissive_max"):
            got = value(key)
            actual = measured[key]
            if got is not None and abs(got - actual) > 1e-6:
                bounds = "0..texels" if key == "emissive_texels" else "0..254"
                mismatch(key, f"actual {actual}; bounds {bounds}")

        mf = value("metal_fraction")
        if mf is not None:
            candidates = [measured["metal_fraction_opaque"], measured["metal_fraction_all"]]
            if min(abs(mf - c) for c in candidates) > 1e-3:
                mismatch(
                    "metal_fraction",
                    f"actual opaque-fraction {measured['metal_fraction_opaque']:.6f} or "
                    f"all-texel fraction {measured['metal_fraction_all']:.6f}",
                )

        if opaque_count > 0:
            for suffix in ("mean", "min", "max"):
                got = value(f"roughness_{suffix}")
                if got is None:
                    continue
                candidates = [
                    c
                    for c in (
                        measured.get(f"roughness_{suffix}_opaque"),
                        measured.get(f"roughness_{suffix}_all"),
                    )
                    if c is not None
                ]
                if not any(abs(got - c) <= 0.004 for c in candidates):
                    cand_text = ", ".join(f"{c:.6f}" for c in candidates)
                    mismatch(
                        f"roughness_{suffix}",
                        f"actual opaque/all {cand_text}; decoded bounds 0.04..1.0",
                    )

        for key in ("height_mean", "ao_mean"):
            got = value(key)
            if got is None:
                continue
            candidates = [
                c for c in (measured.get(f"{key}_all"), measured.get(f"{key}_opaque")) if c is not None
            ]
            if not any(abs(got - c) <= 0.1 for c in candidates):
                cand_text = ", ".join(f"{c:.4f}" for c in candidates)
                mismatch(key, f"actual all/opaque mean {cand_text}; byte bounds 0..255")

        tilt = value("normal_mean_abs_xy")
        if tilt is not None:
            candidates = measured["normal_candidates"]
            if max(candidates) < 1e-9:
                if abs(tilt) > 1e-6:
                    mismatch("normal_mean_abs_xy", "flat normal map recomputes to 0")
            elif not any(
                abs(tilt - c) <= max(0.003, 0.05 * abs(c)) for c in candidates
            ):
                closest = min(candidates, key=lambda c: abs(tilt - c))
                mismatch(
                    "normal_mean_abs_xy",
                    f"closest recomputed mean|xy|={closest:.6f}; bounds 0..254",
                )

    # -- counts / histogram ---------------------------------------------

    def _check_manifest_counts_and_histogram(self) -> None:
        m = self.manifest
        assert m is not None
        issues = Issues()
        counts = m.get("counts") if isinstance(m.get("counts"), dict) else {}
        if not isinstance(m.get("counts"), dict):
            issues.add("counts missing or not an object")
        for key in COUNT_KEYS:
            if key not in counts:
                issues.add(f"counts.{key} missing")
            elif not is_int(counts[key]) or counts[key] < 0:
                issues.add(f"counts.{key}={counts[key]!r} must be a non-negative integer")
        for key in sorted(set(counts) - set(COUNT_KEYS)):
            issues.add(f"counts has unexpected key {key!r}")

        manifest_tex = m.get("textures") if isinstance(m.get("textures"), dict) else {}
        actual_s = sum(1 for stem in self.base_stems if self.has_entry(self.spec_path(stem)))
        actual_n = sum(1 for stem in self.base_stems if self.has_entry(self.normal_path(stem)))
        actual_relocated = sum(
            1
            for name in self.names
            if name.startswith(P.RELOCATED_SIDECAR_PREFIX)
            and name.endswith(".png")
            and name[: -len(".png")].endswith(("_s", "_n"))
        )
        actual = {
            "block_textures": len(self.base_stems),
            "specular_maps": actual_s,
            "normal_maps": actual_n,
            "relocated_sidecars": actual_relocated,
            "animated_strips": self.actual_animated,
            "zip_entries": len(self.names),
        }
        for key, actual_value in actual.items():
            got = counts.get(key)
            if is_int(got) and got != actual_value:
                issues.add(f"counts.{key}={got} != actual {actual_value}")
        got = counts.get("block_textures")
        if is_int(got) and got != len(manifest_tex):
            issues.add(f"counts.block_textures={got} != manifest textures entries {len(manifest_tex)}")
        if self.jar_loaded:
            byte_identical = 0
            for name, jar_bytes in self.jar_assets.items():
                entry = self.read_entry(name)
                if entry is not None and entry == jar_bytes:
                    byte_identical += 1
            for key, actual_value in (
                ("vanilla_assets", len(self.jar_assets)),
                ("vanilla_pngs", sum(1 for n in self.jar_assets if n.endswith(".png"))),
            ):
                got = counts.get(key)
                if is_int(got) and got != actual_value:
                    issues.add(f"counts.{key}={got} != actual {actual_value}")
            if byte_identical != len(self.jar_assets):
                issues.add(
                    f"only {byte_identical}/{len(self.jar_assets)} jar assets are byte-identical"
                )
        else:
            issues.add(
                "client jar unavailable: cannot verify counts.vanilla_assets/vanilla_pngs"
            )

        mapping: dict[str, str] = {}
        for stem, entry in manifest_tex.items():
            if isinstance(entry, dict) and isinstance(entry.get("profile"), str):
                mapping[stem] = entry["profile"]
        valid_mapping = {k: v for k, v in mapping.items() if v in P.PROFILES}
        expected_hist = P.profile_counts(valid_mapping)
        hist = m.get("profiles")
        if not isinstance(hist, dict):
            issues.add("profiles histogram missing or not an object")
        else:
            for key in sorted(hist):
                if key not in P.PROFILES:
                    issues.add(f"profiles histogram has unknown profile id {key!r}")
                elif not is_int(hist[key]) or hist[key] < 0:
                    issues.add(f"profiles[{key!r}]={hist[key]!r} must be a non-negative integer")
                elif hist[key] != expected_hist[key]:
                    issues.add(
                        f"profiles[{key!r}]={hist[key]} != actual {expected_hist[key]}"
                    )
            for pid in P.PROFILE_ORDER:
                if pid not in hist:
                    issues.add(
                        f"profiles histogram missing profile id {pid!r} (expected {expected_hist[pid]})"
                    )
            if len(valid_mapping) != len(mapping):
                issues.add(
                    f"{len(mapping) - len(valid_mapping)} texture(s) have invalid/missing profiles"
                )
            if len(mapping) != len(manifest_tex):
                issues.add(
                    f"{len(manifest_tex) - len(mapping)} manifest texture entries lack a profile string"
                )
        used = sum(1 for value in expected_hist.values() if value > 0)
        self.report.add(
            "manifest.counts",
            not issues,
            issues.detail(
                f"counts match zip ({len(self.names)} entries, {len(self.base_stems)} block textures, "
                f"{actual_s} _s, {actual_n} _n, {actual_relocated} relocated sidecars, "
                f"{self.actual_animated} animated strips); "
                f"histogram matches {len(valid_mapping)} textures across {used} profiles"
            ),
        )

    # -- aggregate semantics --------------------------------------------

    def _check_aggregate(self) -> None:
        recs = [record for record in self.records.values() if record.get("profile")]
        self._check_diversity(recs)
        self._check_emission(recs)
        self._check_metal(recs)
        self._check_representatives(recs)

    def _check_diversity(self, recs: list[dict[str, Any]]) -> None:
        issues = Issues()
        detail_ok = "no analysed textures with valid profiles"
        if not recs:
            issues.add("no textured maps were analysed with a valid manifest profile")
        else:
            count = len(recs)
            used = sorted({r["profile"] for r in recs})
            need_profiles = min(20, count)
            if len(used) < need_profiles:
                issues.add(
                    f"only {len(used)} distinct profiles used across {count} textures "
                    f"(need >= {need_profiles}; taxonomy has {len(P.PROFILE_ORDER)})"
                )
            expected_tilt = [
                r
                for r in recs
                if r["opaque_nonuniform"]
                and r.get("opaque_has_neighbors", True)
                and r["normal_strength"] >= 0.5
            ]
            flat_expected = [r for r in expected_tilt if not r["has_tilt"]]
            for record in flat_expected:
                issues.add(
                    f"flat normal map for structured texture {record['name']} "
                    f"(profile {record['profile']}, normal_strength={record['normal_strength']}, "
                    "opaque base RGB is non-uniform)"
                )
            tilt_count = sum(1 for r in recs if r["has_tilt"])
            if count and tilt_count / count < 0.85:
                issues.add(
                    f"only {tilt_count}/{count} textures have nonzero normal tilt (need >= 85%)"
                )

            profile_means: dict[str, list[float]] = {}
            for record in recs:
                if record["roughness_mean_opaque"] is not None:
                    profile_means.setdefault(record["profile"], []).append(
                        record["roughness_mean_opaque"]
                    )
            means = {pid: sum(vals) / len(vals) for pid, vals in profile_means.items()}
            spread = 0.0
            if len(means) >= 2:
                lo, hi = min(means.values()), max(means.values())
                spread = hi - lo
                if spread < 0.25:
                    issues.add(
                        f"profile mean roughness spread={spread:.3f} ({lo:.3f}..{hi:.3f}) across "
                        f"{len(means)} profiles; need >= 0.25"
                    )
                distinct_means = len({round(v, 2) for v in means.values()})
                need_means = min(5, len(means))
                if distinct_means < need_means:
                    issues.add(
                        f"only {distinct_means} distinct profile roughness means across {len(means)} "
                        f"profiles (need >= {need_means})"
                    )
            elif recs:
                issues.add("fewer than two profiles have roughness measurements")

            spec_hashes = {r.get("spec_sha", "") for r in recs}
            normal_hashes = {r.get("normal_sha", "") for r in recs}
            need_distinct = 1 if count < 2 else max(2, (count + 1) // 2)
            if len(spec_hashes) < need_distinct:
                issues.add(
                    f"only {len(spec_hashes)} distinct specular maps across {count} textures "
                    f"(need >= {need_distinct}); placeholder repetition suspected"
                )
            if len(normal_hashes) < need_distinct:
                issues.add(
                    f"only {len(normal_hashes)} distinct normal maps across {count} textures "
                    f"(need >= {need_distinct}); placeholder repetition suspected"
                )

            nonuniform = [
                r for r in recs if r["opaque_nonuniform"] and r["opaque_count"] >= 2
            ]
            if nonuniform:
                varied_r = sum(1 for r in nonuniform if r["distinct_spec_r"] > 1)
                if varied_r / len(nonuniform) < 0.8:
                    issues.add(
                        f"specular R has no per-texel variation in {len(nonuniform) - varied_r}/"
                        f"{len(nonuniform)} non-uniform textures (need >= 80% varied)"
                    )
                varied_h = sum(1 for r in nonuniform if r["distinct_height"] > 1)
                if varied_h / len(nonuniform) < 0.8:
                    issues.add(
                        f"normal height (_n.A) has no variation in {len(nonuniform) - varied_h}/"
                        f"{len(nonuniform)} non-uniform textures (need >= 80% varied)"
                    )
            detail_ok = (
                f"profiles_used={len(used)}/{len(P.PROFILE_ORDER)}; "
                f"normal_tilt={tilt_count}/{count} ({len(expected_tilt) - len(flat_expected)}/"
                f"{len(expected_tilt)} expected structured maps tilted); "
                f"roughness_profile_spread={spread:.3f} across {len(means)} profiles; "
                f"distinct_maps={len(spec_hashes)}/{count} spec, {len(normal_hashes)}/{count} normal"
            )
        self.report.add("semantics.diversity", not issues, issues.detail(detail_ok))

    def _check_emission(self, recs: list[dict[str, Any]]) -> None:
        issues = Issues()
        non_emissive = [r for r in recs if r["emission_mode"] == "none"]
        emissive_profiles = [r for r in recs if r["emission_mode"] not in (None, "none")]
        for record in non_emissive:
            if record["emissive_texels"] != 0:
                issues.add(
                    f"{record['name']}: profile {record['profile']} has emission_mode=none but "
                    f"{record['emissive_texels']} texel(s) emit (_s.A max={record['emissive_max']}; "
                    "expected 0 everywhere)"
                )
        for record in emissive_profiles:
            pid = record["profile"]
            mode = record["emission_mode"]
            # A fully transparent overlay (e.g. redstone_dust_overlay) has no
            # drawable texel.  The cutout contract forces _s.A=0 and neutral
            # normals on every alpha=0 texel, so zero emission is the only
            # valid result; do not demand a glow from pixels that cannot draw.
            if record["opaque_count"] == 0:
                continue
            if record["emissive_texels"] == 0:
                issues.add(
                    f"{record['name']}: profile {pid} (emission_mode={mode}, "
                    f"emissive_strength={record['emissive_strength']}) has zero emission "
                    "(_s.A==0 everywhere; expected nonzero emission for its mask)"
                )
            elif mode == "all" and record["opaque_count"] and record["emissive_fraction_opaque"] < 0.95:
                issues.add(
                    f"{record['name']}: profile {pid} emission_mode=all emits on only "
                    f"{record['emissive_fraction_opaque']:.3f} of opaque texels (need >= 0.95)"
                )
        emit_ok = sum(1 for r in emissive_profiles if r["emissive_texels"] > 0)
        self.report.add(
            "semantics.emission",
            not issues,
            issues.detail(
                f"{len(non_emissive)} emission_mode=none textures have _s.A==0 everywhere; "
                f"{emit_ok}/{len(emissive_profiles)} emissive-profile textures have nonzero emission"
            ),
        )

    def _check_metal(self, recs: list[dict[str, Any]]) -> None:
        issues = Issues()
        opaque_metal_profiles = [
            r for r in recs if r["metal"] is not None and r["metal_mask"] == "opaque"
        ]
        for record in opaque_metal_profiles:
            if record["opaque_count"] == 0:
                issues.add(f"{record['name']}: metal profile {record['profile']} has no opaque texels")
            elif record["metal_fraction_opaque"] <= 0.5:
                issues.add(
                    f"{record['name']}: metal profile {record['profile']} has metal_fraction="
                    f"{record['metal_fraction_opaque']:.3f} of opaque texels "
                    "(need majority > 0.5 with _s.G>=230)"
                )
        by_name = {r["name"]: r for r in recs}
        copper_notes: list[str] = []
        if "copper_block" in by_name:
            record = by_name["copper_block"]
            if record["metal"] != "copper":
                issues.add(
                    f"copper_block: profile {record['profile']} is not a copper-metal profile "
                    "(expected metal='copper')"
                )
            elif record["metal_fraction_opaque"] <= 0.0:
                issues.add(
                    "copper_block: no opaque metal pixels (_s.G>=230; expected bright copper metal "
                    "under profile metal_copper)"
                )
            else:
                copper_notes.append(f"copper_block metal={record['metal_fraction_opaque']:.3f}")
        if "oxidized_copper" in by_name:
            record = by_name["oxidized_copper"]
            if record["metal"] != "copper":
                issues.add(
                    f"oxidized_copper: profile {record['profile']} is not a copper-metal profile "
                    "(expected metal='copper')"
                )
            elif record["dielectric_fraction_opaque"] <= 0.5 or record["metal_fraction_opaque"] >= 0.5:
                issues.add(
                    f"oxidized_copper: patina dielectric fraction={record['dielectric_fraction_opaque']:.3f} "
                    f"of opaque texels, metal_fraction={record['metal_fraction_opaque']:.3f} "
                    "(need majority dielectric patina > 0.5 with _s.G<230)"
                )
            else:
                copper_notes.append(
                    f"oxidized_copper patina={record['dielectric_fraction_opaque']:.3f}"
                )
        detail_ok = (
            f"{len(opaque_metal_profiles)} opaque-metal-profile textures are majority metal; "
            + ("; ".join(copper_notes) if copper_notes else "copper_block/oxidized_copper not present")
        )
        self.report.add("semantics.metal", not issues, issues.detail(detail_ok))

    def _check_representatives(self, recs: list[dict[str, Any]]) -> None:
        issues = Issues()
        by_name = {r["name"]: r for r in recs}
        checked: list[str] = []
        for name in REPRESENTATIVE_NAMES:
            record = by_name.get(name)
            if record is None:
                continue
            checked.append(name)
            pid = record["profile"]
            profile = P.PROFILES[pid]
            rough = record["roughness_mean_opaque"]
            metal_frac = record["metal_fraction_opaque"]
            dielectric_frac = record["dielectric_fraction_opaque"]
            emit_frac = record["emissive_fraction_opaque"]

            def expect(condition: bool, message: str) -> None:
                if not condition:
                    issues.add(f"{name} (profile {pid}): {message}")

            if name in ("stone", "cobblestone", "stone_bricks"):
                expect(record["metal"] is None, f"expected rough dielectric, got metal={record['metal']!r}")
                expect(record["emission_mode"] == "none", f"expected no emission, got mode={record['emission_mode']}")
                expect(
                    rough is not None and rough >= 0.55,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected >= 0.55 (rough rock)",
                )
                expect(record["has_tilt"], "normal map is flat; expected structured rock relief")
                expect(record["opaque_nonuniform"], "base texture has no opaque variation")
            elif name == "oak_planks":
                expect(record["metal"] is None, f"expected dielectric wood, got metal={record['metal']!r}")
                expect(record["emission_mode"] == "none", f"expected no emission, got mode={record['emission_mode']}")
                expect(
                    rough is not None and 0.4 <= rough <= 0.85,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected medium gloss 0.4..0.85",
                )
                expect(record["has_tilt"], "normal map is flat; expected directional plank grain relief")
            elif name == "grass_block_top":
                expect(record["metal"] is None, f"expected dielectric grass, got metal={record['metal']!r}")
                expect(record["emission_mode"] == "none", f"expected no emission, got mode={record['emission_mode']}")
                expect(
                    rough is not None and rough >= 0.55,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected >= 0.55",
                )
                expect(profile.sss > 0, "profile has no subsurface scattering (sss>0 expected for grass)")
                expect(record["has_tilt"], "normal map is flat")
            elif name == "iron_block":
                expect(record["metal"] is not None, f"expected true metal, got profile metal={record['metal']!r}")
                expect(metal_frac > 0.5, f"metal fraction={metal_frac:.3f}; expected majority opaque metal")
                expect(
                    rough is not None and rough <= 0.65,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected <= 0.65 for iron",
                )
            elif name == "gold_block":
                expect(record["metal"] is not None, f"expected true metal, got profile metal={record['metal']!r}")
                expect(metal_frac > 0.5, f"metal fraction={metal_frac:.3f}; expected majority opaque metal")
                expect(
                    rough is not None and rough <= 0.55,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected <= 0.55 for gold",
                )
            elif name == "copper_block":
                expect(
                    record["metal"] == "copper",
                    f"expected metal='copper' (metal_copper profile family), got {record['metal']!r}",
                )
                expect(metal_frac > 0.0, "no metal pixels (expected bright copper metal, _s.G>=230)")
            elif name == "oxidized_copper":
                expect(
                    record["metal"] == "copper",
                    f"expected metal='copper' (metal_copper profile family), got {record['metal']!r}",
                )
                expect(
                    dielectric_frac > 0.5,
                    f"dielectric patina fraction={dielectric_frac:.3f}; expected majority (>0.5) patina with _s.G<230",
                )
                expect(
                    rough is not None and rough >= 0.55,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected rough patina >= 0.55",
                )
            elif name == "glass":
                expect(record["metal"] is None, f"expected dielectric glass, got metal={record['metal']!r}")
                expect(record["emission_mode"] == "none", f"expected no emission, got mode={record['emission_mode']}")
                expect(
                    rough is not None and rough <= 0.2,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected smooth dielectric <= 0.2",
                )
                expect(
                    dielectric_frac == 1.0 or record["opaque_count"] == 0 or dielectric_frac > 0.999,
                    f"dielectric opaque fraction={dielectric_frac:.3f}; expected all opaque texels G<230",
                )
            elif name == "water_still":
                expect(record["metal"] is None, f"expected dielectric water, got metal={record['metal']!r}")
                expect(record["emission_mode"] == "none", f"expected no emission, got mode={record['emission_mode']}")
                expect(
                    rough is not None and rough <= 0.2,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected smooth water <= 0.2",
                )
                expect(profile.sss > 0, "profile has no subsurface scattering (expected SSS>0 for water)")
            elif name == "lava_still":
                expect(
                    record["emission_mode"] != "none",
                    f"profile emission_mode={record['emission_mode']!r}; expected emissive lava profile",
                )
                expect(
                    emit_frac >= 0.25,
                    f"emissive fraction of opaque texels={emit_frac:.3f}; expected >= 0.25 (lava emits substantially)",
                )
            elif name in ("glowstone", "sea_lantern"):
                expect(
                    record["emission_mode"] != "none",
                    f"profile emission_mode={record['emission_mode']!r}; expected emissive profile",
                )
                expect(
                    emit_frac >= 0.25 and record["emissive_strength"] >= 0.5,
                    f"emissive fraction={emit_frac:.3f}, strength={record['emissive_strength']}; "
                    "expected >= 0.25 opaque texels and strength >= 0.5 (emits substantially)",
                )
            elif name in ("torch", "lantern"):
                expect(
                    record["emission_mode"] != "none",
                    f"profile emission_mode={record['emission_mode']!r}; expected emissive fixture profile",
                )
                expect(
                    record["emissive_texels"] > 0 and 0.0 < emit_frac <= 0.85,
                    f"emissive fraction of opaque texels={emit_frac:.3f}; expected localized emission "
                    "(0 < fraction <= 0.85, not every opaque texel)",
                )
            elif name.endswith("_copper_lantern") or name == "copper_lantern":
                expect(
                    record["metal"] == "copper",
                    f"expected metal='copper' (metal_copper_lit family), got {record['metal']!r}",
                )
                expect(
                    record["emission_mode"] == "bright" and record["emissive_strength"] >= 0.5,
                    f"profile {pid} emission_mode={record['emission_mode']!r}, "
                    f"strength={record['emissive_strength']}; expected localized bright copper lantern glow",
                )
                expect(
                    record["emissive_texels"] > 0 and 0.0 < emit_frac <= 0.85,
                    f"emissive fraction of opaque texels={emit_frac:.3f}; expected localized glow "
                    "(0 < fraction <= 0.85; lit copper lantern)",
                )
                if name in ("copper_lantern", "exposed_copper_lantern"):
                    expect(
                        metal_frac > 0.10,
                        f"metal fraction={metal_frac:.3f}; expected bright metallic copper pixels (>0.10)",
                    )
            elif name in (
                "amethyst_cluster",
                "large_amethyst_bud",
                "medium_amethyst_bud",
                "small_amethyst_bud",
            ):
                expect(
                    pid == "crystal_lit" and record["metal"] is None,
                    f"expected glossy luminous crystal_lit dielectric, got profile {pid!r}, metal={record['metal']!r}",
                )
                expect(
                    rough is not None and rough <= 0.4,
                    f"roughness mean={rough if rough is None else round(rough, 3)}; expected glossy crystal <= 0.4",
                )
                expect(
                    record["emission_mode"] == "bright" and record["emissive_texels"] > 0
                    and 0.0 < emit_frac <= 0.95,
                    f"emissive fraction={emit_frac:.3f}, mode={record['emission_mode']!r}; "
                    "expected luminous amethyst emission (0 < fraction <= 0.95)",
                )
                expect(record["has_tilt"], "normal map is flat; expected faceted crystal relief")
            elif name in ("creaking_heart_awake", "creaking_heart_top_awake"):
                expect(
                    record["metal"] is None,
                    f"expected dielectric plant tissue, got metal={record['metal']!r}",
                )
                expect(
                    record["emission_mode"] != "none" and record["emissive_texels"] > 0
                    and 0.0 < emit_frac <= 0.85,
                    f"emissive fraction={emit_frac:.3f}, mode={record['emission_mode']!r}; "
                    "expected localized awake-heart incandescence (0 < fraction <= 0.85)",
                )
        detail_ok = (
            f"checked {len(checked)}/{len(REPRESENTATIVE_NAMES)} present representative textures: "
            + (", ".join(checked) if checked else "none present")
        )
        self.report.add("semantics.representatives", not issues, issues.detail(detail_ok))

    # -- expected zip sha ------------------------------------------------

    def _check_expected_sha(self) -> None:
        if self.expected_sha256 is None:
            return
        ok = self.zip_sha256 == self.expected_sha256
        self.report.add(
            "pack.sha256",
            ok,
            f"expected {self.expected_sha256} {'==' if ok else '!='} actual {self.zip_sha256}",
        )


def verify_pack(
    zip_path: str | os.PathLike[str],
    jar_path: str | os.PathLike[str] | None = None,
    expected_sha256: str | None = None,
) -> Report:
    """Verify *zip_path* against the contract; returns a Report (never exits)."""
    return PackVerifier(zip_path, jar_path, expected_sha256).run()


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="verify_redstone_pbr_pack.py",
        description=(
            "Independent acceptance verifier for the Redstone PBR resource pack "
            "(docs/PBR-PACK-CONTRACT.md). Prints PASS/FAIL per check; exits 0 on pass, "
            "1 on verification failure, 2 on bad arguments or missing inputs."
        ),
    )
    parser.add_argument("--zip", required=True, help="built resource-pack zip to verify")
    parser.add_argument(
        "--jar",
        default=None,
        help=(
            "Minecraft 26.4 client jar for the full byte-identical vanilla asset check "
            "(if omitted, the Fabric Loom Gradle cache is searched; full check fails without a jar)"
        ),
    )
    parser.add_argument(
        "--expected-sha256",
        default=None,
        metavar="HEX",
        help="optional expected sha256 of the zip file (64 hex characters)",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    expected = args.expected_sha256
    if expected is not None:
        expected = expected.strip().lower()
        if not HEX64_RE.fullmatch(expected):
            print(
                f"error: --expected-sha256 must be 64 hex characters, got {args.expected_sha256!r}",
                file=sys.stderr,
            )
            return 2

    zip_path = Path(args.zip)
    if not zip_path.is_file():
        print(f"error: pack zip not found: {zip_path}", file=sys.stderr)
        return 2

    jar_path: Path | None = None
    if args.jar is not None:
        jar_path = Path(args.jar)
        if not jar_path.is_file():
            print(f"error: client jar not found: {jar_path}", file=sys.stderr)
            return 2

    try:
        report = verify_pack(zip_path, jar_path, expected)
    except InputError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    print(report.render())
    return 0 if report.ok else 1


if __name__ == "__main__":
    sys.exit(main())
