#!/usr/bin/env python3
"""Deterministic regression gate for the REDSTONE SHOWCASE capture set.

Compares a current capture directory (default ``bench/``) with the committed
baseline evidence (default ``docs/evidence/showcase-baseline-20261221/``):

  29 scene/shot rows (Atrium 5, Forge 5, Horde 5, Foundry 5, Cavern 5, Vista 4),
  ``capture.ok is True``, ``warnings == []``, a physical capture PNG in the
  current capture directory at 2560x1440, per-row and scene-mean fps floors,
  per-row mask floors (with the documented Crimson Horde exception), and an
  optional per-shot luma/exposure envelope read from the committed baseline
  image-envelope JSON.

Python standard library only (Pillow is not required). The PNG decoder
(zlib + all five row filters, 8-bit RGB/RGBA, non-interlaced) is used by the
envelope generator and by the optional ``--image-health`` check.

Exit codes: 0 pass, 1 regression / incomplete capture, 2 usage or I/O error.

Run ``python eval/showcase_gate.py --help`` for the CLI. The full semantics
and threshold documentation live in
``docs/SHOWCASE-REGRESSION-GATES-2026-12-21.md``.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import struct
import sys
import zlib
from copy import deepcopy
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parents[1]
SCHEMA = "redstone.showcase.gate/1"
ENVELOPE_SCHEMA = "redstone.showcase.image-envelope/1"
ENVELOPE_FILENAME = "showcase-baseline-image-envelope.json"
DEFAULT_BASELINE = REPO_ROOT / "docs" / "evidence" / "showcase-baseline-20261221"
DEFAULT_CURRENT = REPO_ROOT / "bench"

#: Scene order is part of the deterministic output ordering.
SCENES = ("atrium", "forge", "horde", "foundry", "cavern", "vista")
EXPECTED_COUNTS = {"atrium": 5, "forge": 5, "horde": 5, "foundry": 5, "cavern": 5, "vista": 4}
EXPECTED_TOTAL = 29
EXPECTED_WIDTH, EXPECTED_HEIGHT = 2560, 1440

#: The baseline evidence folder commits the six hero frames under numbered
#: names. They are byte-identical to the corresponding bench captures.
BASELINE_HERO_ALIASES = {
    ("atrium", "atrium-hero-colonnade"): "01_lumen_atrium-hero.png",
    ("forge", "forge-hero-lava"): "02_soul_forge-hero.png",
    ("horde", "crimson-hero"): "03_crimson_horde-hero.png",
    ("foundry", "foundry-hero"): "04_redstone_foundry-hero.png",
    ("cavern", "cavern-hero-bridge"): "05_crystalline_cavern-hero.png",
    ("vista", "vista-avenue-glide"): "06_vista_skyloop-hero.png",
}

#: Documented defaults. A ``--config`` JSON file deep-merges over this dict.
DEFAULT_THRESHOLDS: dict[str, Any] = {
    "fpsFloorRatio": 0.80,
    "maskRawMin": 0.99,
    "maskResolvedMin": 0.98,
    "maskTolerance": 0.015,
    "sceneOverrides": {
        # Crimson Horde's dark colosseum silhouette / bossbar / player hand
        # makes it a known scene-specific signal: baseline raw 0.836,
        # resolved 0.835. Floor = max(0.80, baseline - 0.02).
        "horde": {"maskRawMin": 0.80, "maskResolvedMin": 0.80, "maskTolerance": 0.02},
    },
    "imageHealth": {
        "lumaMeanDelta": 12.0,
        "lumaP99Delta": 10.0,
        "brightFracDelta": 0.05,
        "darkFracDelta": 0.05,
        "clipFracDelta": 0.05,
    },
}

_SCALAR_KEYS = ("fpsFloorRatio", "maskRawMin", "maskResolvedMin", "maskTolerance")
_IMAGE_DELTA_KEYS = (
    "lumaMeanDelta",
    "lumaP99Delta",
    "brightFracDelta",
    "darkFracDelta",
    "clipFracDelta",
)
_TAG_PREFIX_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")

#: (envelope stat, config delta key, failure code)
IMAGE_METRICS = (
    ("lumaMean", "lumaMeanDelta", "image_luma_mean"),
    ("lumaP99", "lumaP99Delta", "image_luma_p99"),
    ("brightFrac", "brightFracDelta", "image_bright_frac"),
    ("darkFrac", "darkFracDelta", "image_dark_frac"),
    ("clipFrac", "clipFracDelta", "image_clip_frac"),
)

ENVELOPE_METHOD = {
    "luma": "Rec.709 weights on sRGB-encoded 8-bit channels: (54*R + 183*G + 19*B + 128) >> 8",
    "lumaMean": "arithmetic mean over all pixels, 0..255 scale",
    "lumaP99": "nearest-rank 99th percentile: smallest luma value whose cumulative pixel count >= ceil(0.99*N)",
    "brightFrac": "fraction of pixels with luma >= 235",
    "darkFrac": "fraction of pixels with luma <= 16",
    "clipFrac": "fraction of pixels where any of R, G, B >= 250",
    "generator": (
        "python eval/showcase_gate.py --write-image-envelope "
        "docs/evidence/showcase-baseline-20261221/showcase-baseline-image-envelope.json "
        "--baseline docs/evidence/showcase-baseline-20261221 --current bench"
    ),
}


class GateError(Exception):
    """Base class for gate failures that are not regressions."""


class InputError(GateError):
    """Usage or I/O error: the gate cannot produce a trustworthy verdict (exit 2)."""


class PngError(ValueError):
    """A capture is not a PNG this dependency-light decoder can read."""


# ---------------------------------------------------------------------------
# Threshold configuration
# ---------------------------------------------------------------------------


def _is_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def _load_json_file(path: Path, what: str) -> Any:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise InputError(f"cannot read {what} {str(path)!r}: {exc}") from exc
    try:
        return json.loads(text)
    except ValueError as exc:
        raise InputError(f"{what} {str(path)!r} is not valid JSON: {exc}") from exc


def _validate_scalar_thresholds(cfg: dict[str, Any], where: str) -> None:
    if not _is_number(cfg.get("fpsFloorRatio")) or not 0 < float(cfg["fpsFloorRatio"]) <= 1:
        raise InputError(f"{where}: fpsFloorRatio must be a number in (0, 1]")
    for key in ("maskRawMin", "maskResolvedMin"):
        if not _is_number(cfg.get(key)) or not 0 <= float(cfg[key]) <= 1:
            raise InputError(f"{where}: {key} must be a number in [0, 1]")
    if not _is_number(cfg.get("maskTolerance")) or not 0 <= float(cfg["maskTolerance"]) <= 1:
        raise InputError(f"{where}: maskTolerance must be a number in [0, 1]")


def _validate_thresholds(cfg: dict[str, Any], where: str) -> None:
    _validate_scalar_thresholds(cfg, where)
    overrides = cfg.get("sceneOverrides")
    if not isinstance(overrides, dict):
        raise InputError(f"{where}: sceneOverrides must be an object")
    for scene, values in overrides.items():
        if scene not in SCENES:
            raise InputError(f"{where}: sceneOverrides has unknown scene {scene!r}")
        if not isinstance(values, dict):
            raise InputError(f"{where}: sceneOverrides.{scene} must be an object")
        for key, value in values.items():
            if key not in _SCALAR_KEYS:
                raise InputError(f"{where}: sceneOverrides.{scene} has unknown key {key!r}")
            if not _is_number(value) or value < 0:
                raise InputError(f"{where}: sceneOverrides.{scene}.{key} must be a non-negative number")
            if key == "fpsFloorRatio" and not 0 < float(value) <= 1:
                raise InputError(f"{where}: sceneOverrides.{scene}.fpsFloorRatio must be in (0, 1]")
            if key in ("maskRawMin", "maskResolvedMin", "maskTolerance") and not 0 <= float(value) <= 1:
                raise InputError(f"{where}: sceneOverrides.{scene}.{key} must be in [0, 1]")
    image = cfg.get("imageHealth")
    if not isinstance(image, dict):
        raise InputError(f"{where}: imageHealth must be an object")
    for key in image:
        if key not in _IMAGE_DELTA_KEYS:
            raise InputError(f"{where}: imageHealth has unknown key {key!r}")
    for key in _IMAGE_DELTA_KEYS:
        value = image.get(key)
        if not _is_number(value) or value < 0:
            raise InputError(f"{where}: imageHealth.{key} must be a non-negative number")
        if key.endswith("FracDelta") and float(value) > 1:
            raise InputError(f"{where}: imageHealth.{key} must be in [0, 1]")


def load_thresholds(path: str | Path | None) -> dict[str, Any]:
    """Return defaults deep-merged with an optional ``--config`` JSON file."""
    cfg = deepcopy(DEFAULT_THRESHOLDS)
    if path is not None:
        where = str(path)
        user = _load_json_file(Path(path), "config")
        if not isinstance(user, dict):
            raise InputError(f"config {where!r} must be a JSON object")
        for key, value in user.items():
            if key not in DEFAULT_THRESHOLDS:
                raise InputError(f"config {where!r}: unknown key {key!r}")
            if key == "sceneOverrides":
                if not isinstance(value, dict):
                    raise InputError(f"config {where!r}: sceneOverrides must be an object")
                for scene, values in value.items():
                    if scene not in SCENES:
                        raise InputError(f"config {where!r}: sceneOverrides has unknown scene {scene!r}")
                    if not isinstance(values, dict):
                        raise InputError(f"config {where!r}: sceneOverrides.{scene} must be an object")
                    target = cfg["sceneOverrides"].setdefault(scene, {})
                    for sub_key, sub_value in values.items():
                        if sub_key not in _SCALAR_KEYS:
                            raise InputError(
                                f"config {where!r}: sceneOverrides.{scene} has unknown key {sub_key!r}"
                            )
                        if isinstance(sub_value, (dict, list, bool)) or not isinstance(sub_value, (int, float)):
                            raise InputError(
                                f"config {where!r}: sceneOverrides.{scene}.{sub_key} must be a number"
                            )
                        target[sub_key] = sub_value
            elif isinstance(DEFAULT_THRESHOLDS[key], dict):
                if not isinstance(value, dict):
                    raise InputError(f"config {where!r}: {key} must be an object")
                target = cfg[key]
                for sub_key, sub_value in value.items():
                    if sub_key not in DEFAULT_THRESHOLDS[key]:
                        raise InputError(f"config {where!r}: {key} has unknown key {sub_key!r}")
                    if isinstance(sub_value, (dict, list, bool)) or not isinstance(sub_value, (int, float)):
                        raise InputError(f"config {where!r}: {key}.{sub_key} must be a number")
                    target[sub_key] = sub_value
            else:
                if isinstance(value, (dict, list, bool)) or not isinstance(value, (int, float)):
                    raise InputError(f"config {where!r}: {key} must be a number")
                cfg[key] = value
    _validate_thresholds(cfg, str(path) if path is not None else "defaults")
    return cfg


def scene_thresholds(cfg: dict[str, Any], scene: str) -> dict[str, float]:
    """Effective scalar thresholds for one scene (defaults + scene override)."""
    out = {key: float(cfg[key]) for key in _SCALAR_KEYS}
    for key, value in cfg.get("sceneOverrides", {}).get(scene, {}).items():
        out[key] = float(value)
    return out


# ---------------------------------------------------------------------------
# Dependency-light PNG decode (stdlib zlib only)
# ---------------------------------------------------------------------------

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def read_png_ihdr(path: Path) -> tuple[int, int]:
    """Read width/height from the PNG IHDR chunk without decoding pixels."""
    try:
        with open(path, "rb") as handle:
            head = handle.read(24)
    except OSError as exc:
        raise PngError(f"cannot read PNG header: {exc}") from exc
    if len(head) < 24 or head[:8] != PNG_SIGNATURE:
        raise PngError("not a PNG (bad or missing signature)")
    length = struct.unpack(">I", head[8:12])[0]
    if head[12:16] != b"IHDR" or length != 13:
        raise PngError("PNG does not start with a 13-byte IHDR chunk")
    width, height = struct.unpack(">II", head[16:24])
    if width <= 0 or height <= 0:
        raise PngError(f"invalid PNG dimensions {width}x{height}")
    return width, height


def _paeth(a: int, b: int, c: int) -> int:
    pa = abs(b - c)
    pb = abs(a - c)
    pc = abs(a + b - 2 * c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(path: Path) -> tuple[int, int, int, bytearray]:
    """Decode an 8-bit RGB/RGBA non-interlaced PNG to ``(w, h, bpp, pixels)``.

    Supports all five PNG row filters. Raises :class:`PngError` for any other
    PNG flavour or for truncated/corrupt data.
    """
    path = Path(path)
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise PngError(f"cannot read PNG: {exc}") from exc
    if len(data) < 8 or data[:8] != PNG_SIGNATURE:
        raise PngError("not a PNG (bad or missing signature)")
    pos = 8
    ihdr: tuple[int, int, int, int, int, int, int] | None = None
    idat: list[bytes] = []
    saw_iend = False
    total = len(data)
    while pos < total:
        if pos + 8 > total:
            raise PngError("truncated PNG chunk header")
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        ctype = data[pos + 4 : pos + 8]
        end = pos + 12 + length
        if end > total:
            raise PngError(f"truncated PNG chunk {ctype!r}")
        chunk = data[pos + 8 : pos + 8 + length]
        crc = struct.unpack(">I", data[pos + 8 + length : end])[0]
        if zlib.crc32(ctype + chunk) & 0xFFFFFFFF != crc:
            raise PngError(f"bad CRC in PNG chunk {ctype!r}")
        pos = end
        if ctype == b"IHDR":
            if ihdr is not None:
                raise PngError("duplicate IHDR")
            if length != 13:
                raise PngError("IHDR must be 13 bytes")
            ihdr = struct.unpack(">IIBBBBB", chunk)
        elif ctype == b"IDAT":
            idat.append(chunk)
        elif ctype == b"IEND":
            saw_iend = True
            break
    if ihdr is None:
        raise PngError("missing IHDR")
    if not saw_iend:
        raise PngError("missing IEND")
    width, height, bit_depth, color_type, compression, filter_method, interlace = ihdr
    if width <= 0 or height <= 0:
        raise PngError(f"invalid PNG dimensions {width}x{height}")
    if bit_depth != 8:
        raise PngError(f"unsupported PNG bit depth {bit_depth} (only 8-bit is supported)")
    if color_type not in (2, 6):
        raise PngError(f"unsupported PNG colour type {color_type} (only RGB=2 / RGBA=6)")
    if compression != 0 or filter_method != 0:
        raise PngError("unsupported PNG compression/filter method")
    if interlace != 0:
        raise PngError("interlaced PNG is not supported")
    if not idat:
        raise PngError("missing IDAT data")
    try:
        raw = zlib.decompress(b"".join(idat))
    except zlib.error as exc:
        raise PngError(f"invalid zlib stream: {exc}") from exc
    bpp = 3 if color_type == 2 else 4
    stride = width * bpp
    expected = height * (stride + 1)
    if len(raw) != expected:
        raise PngError(f"decompressed size {len(raw)} != expected {expected}")
    pixels = bytearray(height * stride)
    prev = bytearray(stride)
    cursor = 0
    for y in range(height):
        filter_type = raw[cursor]
        cursor += 1
        row = bytearray(raw[cursor : cursor + stride])
        cursor += stride
        if filter_type == 0:
            pass
        elif filter_type == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif filter_type == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif filter_type == 3:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif filter_type == 4:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev[i]
                up_left = prev[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + _paeth(left, up, up_left)) & 0xFF
        else:
            raise PngError(f"unknown PNG row filter {filter_type} on row {y}")
        pixels[y * stride : (y + 1) * stride] = row
        prev = row
    return width, height, bpp, pixels


def stats_from_pixels(width: int, height: int, bpp: int, pixels: bytearray) -> dict[str, float]:
    """Compute the documented luma/exposure envelope for decoded pixels."""
    n = width * height
    if n <= 0:
        raise PngError("empty image")
    hist = [0] * 256
    bright = 0
    dark = 0
    clip = 0
    length = len(pixels)
    if bpp == 3:
        for i in range(0, length, 3):
            r = pixels[i]
            g = pixels[i + 1]
            b = pixels[i + 2]
            y = (54 * r + 183 * g + 19 * b + 128) >> 8
            hist[y] += 1
            if y >= 235:
                bright += 1
            elif y <= 16:
                dark += 1
            if r >= 250 or g >= 250 or b >= 250:
                clip += 1
    else:
        for i in range(0, length, 4):
            r = pixels[i]
            g = pixels[i + 1]
            b = pixels[i + 2]
            y = (54 * r + 183 * g + 19 * b + 128) >> 8
            hist[y] += 1
            if y >= 235:
                bright += 1
            elif y <= 16:
                dark += 1
            if r >= 250 or g >= 250 or b >= 250:
                clip += 1
    mean = sum(value * count for value, count in enumerate(hist)) / n
    rank = (99 * n + 99) // 100  # ceil(0.99 * N)
    cumulative = 0
    p99 = 255
    for value, count in enumerate(hist):
        cumulative += count
        if cumulative >= rank:
            p99 = value
            break
    return {
        "lumaMean": mean,
        "lumaP99": float(p99),
        "brightFrac": bright / n,
        "darkFrac": dark / n,
        "clipFrac": clip / n,
    }


def image_stats(path: Path) -> dict[str, float]:
    """Decode one PNG and return its luma/exposure envelope."""
    width, height, bpp, pixels = decode_png(path)
    return stats_from_pixels(width, height, bpp, pixels)


# ---------------------------------------------------------------------------
# Input loading (baseline rows, image envelope, current row selection)
# ---------------------------------------------------------------------------


def _basename(png_path: Any) -> str:
    """Return the final path component for either Windows or POSIX separators."""
    if not isinstance(png_path, str):
        return ""
    return png_path.replace("\\", "/").rstrip("/").rsplit("/", 1)[-1]


def read_jsonl(path: Path, where: str) -> list[dict[str, Any]]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise InputError(f"cannot read {where} {str(path)!r}: {exc}") from exc
    rows: list[dict[str, Any]] = []
    for line_number, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except ValueError as exc:
            raise InputError(f"{where} {str(path)!r} line {line_number}: invalid JSON: {exc}") from exc
        if not isinstance(obj, dict):
            raise InputError(f"{where} {str(path)!r} line {line_number}: row must be a JSON object")
        rows.append(obj)
    return rows


def parse_mask(value: Any) -> float | None:
    """Parse a mask measurement.

    The harness writes strings like ``"770=1.000"`` (sample count = mean mask).
    Plain numbers are accepted too. Returns ``None`` when the value is absent
    or unparseable.
    """
    if value is None or isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        number = float(value)
    elif isinstance(value, str):
        text = value.strip()
        if not text:
            return None
        if "=" in text:
            text = text.rsplit("=", 1)[1].strip()
        try:
            number = float(text)
        except ValueError:
            return None
    else:
        return None
    if not math.isfinite(number) or not 0.0 <= number <= 1.0:
        return None
    return number


def classify_fps(row: dict[str, Any]) -> tuple[str, float | None]:
    """Return ``("claimed", fps)``, ``("none", None)`` or ``("invalid", None)``."""
    fps = row.get("fps")
    if fps is None:
        return "none", None
    if isinstance(fps, bool) or not isinstance(fps, (int, float)):
        return "invalid", None
    value = float(fps)
    if not math.isfinite(value) or value < 0:
        return "invalid", None
    if row.get("fpsValid") is False:
        return "none", None
    return "claimed", value


def _load_baseline_rows(baseline_dir: Path) -> dict[str, dict[str, Any]]:
    if not baseline_dir.is_dir():
        raise InputError(f"baseline directory does not exist or is not a directory: {str(baseline_dir)!r}")
    shots: dict[str, dict[str, Any]] = {}
    for scene in SCENES:
        path = baseline_dir / f"showcase-perf-{scene}.jsonl"
        if not path.is_file():
            raise InputError(f"baseline row file missing: {str(path)!r}")
        rows = read_jsonl(path, "baseline rows")
        expected = EXPECTED_COUNTS[scene]
        if len(rows) != expected:
            raise InputError(
                f"baseline {path.name}: {len(rows)} rows, expected {expected} for scene {scene!r}"
            )
        for index, row in enumerate(rows, 1):
            shot = row.get("id")
            if not isinstance(shot, str) or not shot.strip():
                raise InputError(f"baseline {path.name} row {index}: missing/non-string 'id'")
            shot = shot.strip()
            key = f"{scene}/{shot}"
            if key in shots:
                raise InputError(f"baseline has duplicate shot {key!r}")
            if row.get("warnings") != []:
                raise InputError(f"baseline {key}: warnings must be [] (got {row.get('warnings')!r})")
            capture = row.get("capture")
            if not isinstance(capture, dict) or capture.get("ok") is not True:
                raise InputError(f"baseline {key}: capture.ok must be true")
            png = capture.get("png")
            if not isinstance(png, str) or not _basename(png):
                raise InputError(f"baseline {key}: capture.png must be a non-empty path")
            status, fps = classify_fps(row)
            if status != "claimed" or fps is None or fps <= 0:
                raise InputError(f"baseline {key}: a positive numeric fps is required to form the floor")
            mask_raw = parse_mask(row.get("maskRaw"))
            mask_resolved = parse_mask(row.get("maskResolved"))
            if mask_raw is None or mask_resolved is None:
                raise InputError(f"baseline {key}: maskRaw/maskResolved missing or unparseable")
            shots[key] = {
                "key": key,
                "scene": scene,
                "shot": shot,
                "rowFile": path.name,
                "fps": fps,
                "maskRaw": mask_raw,
                "maskResolved": mask_resolved,
                "png": png,
                "pngBasename": _basename(png),
                "width": EXPECTED_WIDTH,
                "height": EXPECTED_HEIGHT,
            }
    if len(shots) != EXPECTED_TOTAL:
        raise InputError(f"baseline has {len(shots)} shots, expected {EXPECTED_TOTAL}")
    return shots


def _validate_stat(name: str, value: Any, where: str) -> float:
    if not _is_number(value):
        raise InputError(f"{where}: {name} must be a finite number")
    number = float(value)
    if name in ("lumaMean", "lumaP99"):
        if not 0.0 <= number <= 255.0:
            raise InputError(f"{where}: {name} must be in [0, 255]")
    elif not 0.0 <= number <= 1.0:
        raise InputError(f"{where}: {name} must be a fraction in [0, 1]")
    return number


def load_image_envelope(path: Path) -> dict[str, dict[str, Any]]:
    data = _load_json_file(path, "baseline image envelope")
    if not isinstance(data, dict):
        raise InputError(f"baseline image envelope {str(path)!r} must be a JSON object")
    if data.get("schema") != ENVELOPE_SCHEMA:
        raise InputError(
            f"baseline image envelope schema must be {ENVELOPE_SCHEMA!r} (got {data.get('schema')!r})"
        )
    raw_shots = data.get("shots")
    if not isinstance(raw_shots, dict) or not raw_shots:
        raise InputError(f"baseline image envelope {str(path)!r}: 'shots' must be a non-empty object")
    shots: dict[str, dict[str, Any]] = {}
    for key, entry in raw_shots.items():
        where = f"baseline image envelope shot {key!r}"
        if not isinstance(key, str) or "/" not in key:
            raise InputError(f"{where}: key must be 'scene/shot'")
        scene, shot = key.split("/", 1)
        if scene not in SCENES or not shot:
            raise InputError(f"{where}: unknown scene or empty shot id")
        if not isinstance(entry, dict):
            raise InputError(f"{where}: entry must be an object")
        if entry.get("scene") != scene or entry.get("shot") != shot:
            raise InputError(f"{where}: scene/shot fields do not match the key")
        file_name = entry.get("file")
        if not isinstance(file_name, str) or not _basename(file_name):
            raise InputError(f"{where}: 'file' must be a PNG file name")
        width, height = entry.get("width"), entry.get("height")
        if isinstance(width, bool) or isinstance(height, bool) or width != EXPECTED_WIDTH or height != EXPECTED_HEIGHT:
            raise InputError(
                f"{where}: width/height must be {EXPECTED_WIDTH}x{EXPECTED_HEIGHT} (got {width}x{height})"
            )
        byte_count = entry.get("bytes")
        if isinstance(byte_count, bool) or not isinstance(byte_count, int) or byte_count <= 0:
            raise InputError(f"{where}: 'bytes' must be a positive integer")
        digest = entry.get("sha256")
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise InputError(f"{where}: 'sha256' must be 64 lowercase hex characters")
        record: dict[str, Any] = {
            "scene": scene,
            "shot": shot,
            "file": _basename(file_name),
            "width": width,
            "height": height,
            "bytes": byte_count,
            "sha256": digest,
        }
        for stat_name in ("lumaMean", "lumaP99", "brightFrac", "darkFrac", "clipFrac"):
            record[stat_name] = _validate_stat(stat_name, entry.get(stat_name), where)
        shots[key] = record
    if len(shots) != EXPECTED_TOTAL:
        raise InputError(f"baseline image envelope has {len(shots)} shots, expected {EXPECTED_TOTAL}")
    return shots


def load_baseline(baseline_dir: Path) -> dict[str, Any]:
    """Load and cross-check the committed baseline rows and image envelope."""
    baseline_dir = Path(baseline_dir)
    shots = _load_baseline_rows(baseline_dir)
    envelope_path = baseline_dir / ENVELOPE_FILENAME
    if not envelope_path.is_file():
        raise InputError(f"baseline image envelope missing: {str(envelope_path)!r}")
    envelope = load_image_envelope(envelope_path)
    missing = sorted(set(shots) - set(envelope))
    extra = sorted(set(envelope) - set(shots))
    if missing or extra:
        raise InputError(
            "baseline image envelope does not match the baseline rows: "
            f"missing={missing[:5]} extra={extra[:5]}"
        )
    for key, shot in shots.items():
        entry = envelope[key]
        if entry["file"] != shot["pngBasename"]:
            raise InputError(
                f"baseline image envelope shot {key!r}: file {entry['file']!r} != row capture {shot['pngBasename']!r}"
            )
    return {
        "dir": baseline_dir,
        "shots": shots,
        "envelope": envelope,
        "envelopePath": envelope_path,
    }


def _candidate_files(current_dir: Path, scene: str, rows_kind: str, prefix: str | None) -> list[Path]:
    if rows_kind == "baseline":
        path = current_dir / f"showcase-perf-{scene}.jsonl"
        return [path] if path.is_file() else []
    assert prefix is not None
    if rows_kind == "perf":
        pattern = f"matrix-{prefix}-{scene}*.jsonl"
    else:  # quality job tags carry the scene later in the tag name
        pattern = f"matrix-{prefix}-*{scene}*.jsonl"
    return [p for p in current_dir.glob(pattern) if p.is_file()]


def select_row_files(
    current_dir: Path, rows_kind: str, prefix: str | None
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Pick exactly one newest row file per scene.

    Returns ``(selection, failures)``. Equal newest mtimes are ambiguous and
    raise :class:`InputError` (exit 2) rather than guessing.
    """
    selection: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    for scene in SCENES:
        candidates = _candidate_files(current_dir, scene, rows_kind, prefix)
        if not candidates:
            selection.append(
                {
                    "scene": scene,
                    "file": None,
                    "candidates": [],
                    "pattern": _pattern_for(rows_kind, prefix, scene),
                }
            )
            failures.append(
                {
                    "code": "row_file_missing",
                    "scene": scene,
                    "shot": None,
                    "message": (
                        f"no current {rows_kind} row file for scene {scene!r} in {str(current_dir)!r} "
                        f"(expected {_pattern_for(rows_kind, prefix, scene)})"
                    ),
                }
            )
            continue
        try:
            decorated = [(p.stat().st_mtime_ns, p.name, p) for p in candidates]
        except OSError as exc:
            raise InputError(f"cannot stat candidate row file for scene {scene!r}: {exc}") from exc
        decorated.sort(key=lambda item: (item[0], item[1]), reverse=True)
        if len(decorated) > 1 and decorated[0][0] == decorated[1][0]:
            names = [item[1] for item in decorated if item[0] == decorated[0][0]]
            raise InputError(
                f"ambiguous row files for scene {scene!r}: {names} share the newest mtime "
                f"{decorated[0][0]} ns; remove stale files or narrow the selection with --tag-prefix"
            )
        selection.append(
            {
                "scene": scene,
                "file": decorated[0][1],
                "candidates": [item[1] for item in decorated],
                "pattern": _pattern_for(rows_kind, prefix, scene),
            }
        )
    return selection, failures


def _pattern_for(rows_kind: str, prefix: str | None, scene: str) -> str:
    if rows_kind == "baseline":
        return f"showcase-perf-{scene}.jsonl"
    if rows_kind == "perf":
        return f"matrix-{prefix}-{scene}*.jsonl"
    return f"matrix-{prefix}-*{scene}*.jsonl"


# ---------------------------------------------------------------------------
# The gate
# ---------------------------------------------------------------------------


def _failure(code: str, scene: str | None, shot: str | None, message: str, **extra: Any) -> dict[str, Any]:
    record: dict[str, Any] = {"code": code, "scene": scene, "shot": shot, "message": message}
    record.update(extra)
    return record


def _round_stat(value: float) -> float:
    return round(float(value), 6)


def run_gate(
    current_dir: Path | str,
    baseline_dir: Path | str,
    *,
    rows_kind: str | None = None,
    tag_prefix: str | None = None,
    allow_no_fps: bool = False,
    thresholds: dict[str, Any] | None = None,
    image_health: bool = False,
) -> dict[str, Any]:
    """Evaluate one capture directory against the committed baseline.

    Raises :class:`InputError` for usage/I/O/malformed-row problems (exit 2)
    and returns a result dict for pass (exit 0) or regression failure (exit 1).
    """
    current_dir = Path(current_dir)
    baseline_dir = Path(baseline_dir)
    thresholds = deepcopy(DEFAULT_THRESHOLDS) if thresholds is None else thresholds
    _validate_thresholds(thresholds, "thresholds")

    if not current_dir.is_dir():
        raise InputError(f"current capture directory does not exist or is not a directory: {str(current_dir)!r}")

    baseline = load_baseline(baseline_dir)
    base_shots: dict[str, dict[str, Any]] = baseline["shots"]
    envelope: dict[str, dict[str, Any]] = baseline["envelope"]

    if rows_kind is None:
        rows_kind = "baseline" if current_dir.resolve() == baseline_dir.resolve() else "perf"
    if rows_kind not in ("perf", "quality", "baseline"):
        raise InputError(f"unknown rows kind {rows_kind!r}")
    if rows_kind == "baseline":
        if tag_prefix:
            raise InputError("--tag-prefix cannot be used with baseline row files (showcase-perf-<scene>.jsonl)")
        prefix: str | None = None
    else:
        prefix = tag_prefix if tag_prefix is not None else ("showcase-perf" if rows_kind == "perf" else "showcase-quality")
        if not _TAG_PREFIX_RE.match(prefix):
            raise InputError(
                f"invalid --tag-prefix {prefix!r}: use letters, digits, '.', '_' or '-' (glob characters are not allowed)"
            )

    failures: list[dict[str, Any]] = []
    checks = 0
    selection, selection_failures = select_row_files(current_dir, rows_kind, prefix)
    failures.extend(selection_failures)

    # ---- gather current rows, keyed by scene/shot -------------------------
    current_shots: dict[str, dict[str, Any]] = {}
    for record in selection:
        scene = record["scene"]
        if record["file"] is None:
            continue
        path = current_dir / record["file"]
        rows = read_jsonl(path, "current rows")
        checks += 1
        expected_count = EXPECTED_COUNTS[scene]
        if len(rows) != expected_count:
            failures.append(
                _failure(
                    "row_count",
                    scene,
                    None,
                    f"scene {scene!r} has {len(rows)} rows in {record['file']!r}; expected {expected_count}",
                    expected=expected_count,
                    actual=len(rows),
                    rowFile=record["file"],
                )
            )
        seen: set[str] = set()
        for index, row in enumerate(rows, 1):
            shot = row.get("id")
            if not isinstance(shot, str) or not shot.strip():
                raise InputError(f"{record['file']!r} row {index}: missing/non-string 'id'")
            shot = shot.strip()
            key = f"{scene}/{shot}"
            if key in seen or key in current_shots:
                failures.append(
                    _failure(
                        "duplicate_shot",
                        scene,
                        shot,
                        f"duplicate row for shot {key!r} in {record['file']!r}",
                        rowFile=record["file"],
                    )
                )
                continue
            seen.add(key)
            current_shots[key] = {"row": row, "scene": scene, "rowFile": record["file"]}

    checks += 1
    if len(current_shots) != EXPECTED_TOTAL:
        failures.append(
            _failure(
                "row_count_total",
                None,
                None,
                f"found {len(current_shots)} unique scene/shot rows; expected {EXPECTED_TOTAL} (5+5+5+5+5+4)",
                expected=EXPECTED_TOTAL,
                actual=len(current_shots),
            )
        )
    for key in base_shots:
        if key not in current_shots:
            failures.append(
                _failure(
                    "missing_shot",
                    base_shots[key]["scene"],
                    base_shots[key]["shot"],
                    f"expected scene/shot row {key!r} is missing from the current rows",
                )
            )
    for key in current_shots:
        if key not in base_shots:
            failures.append(
                _failure(
                    "unexpected_shot",
                    current_shots[key]["scene"],
                    key.split("/", 1)[1],
                    f"current row {key!r} is not part of the baseline shot set",
                )
            )

    # ---- per-shot checks --------------------------------------------------
    shots_by_scene: dict[str, list[dict[str, Any]]] = {scene: [] for scene in SCENES}
    for key, base_shot in base_shots.items():
        if key not in current_shots:
            continue
        scene = base_shot["scene"]
        shot = base_shot["shot"]
        entry = current_shots[key]
        row: dict[str, Any] = entry["row"]
        row_file: str = entry["rowFile"]
        sthr = scene_thresholds(thresholds, scene)
        fail_start = len(failures)
        shot_health: dict[str, Any] | None = None

        # warnings
        checks += 1
        warnings = row.get("warnings")
        if warnings != []:
            failures.append(
                _failure(
                    "unexpected_warning",
                    scene,
                    shot,
                    f"{key}: warnings must be [] (got {warnings!r})",
                    actual=warnings,
                    rowFile=row_file,
                )
            )

        # capture.ok and physical PNG
        capture = row.get("capture")
        checks += 1
        if not isinstance(capture, dict) or capture.get("ok") is not True:
            failures.append(
                _failure(
                    "capture_failed",
                    scene,
                    shot,
                    f"{key}: capture.ok is not true (got {capture.get('ok') if isinstance(capture, dict) else capture!r})",
                    actual=capture if not isinstance(capture, dict) else capture.get("ok"),
                    rowFile=row_file,
                )
            )
        declared_png = capture.get("png") if isinstance(capture, dict) else None
        png_basename = _basename(declared_png)
        resolved_png: Path | None = None
        capture_source: str | None = None
        width = height = None
        checks += 1
        if not png_basename:
            failures.append(
                _failure(
                    "capture_missing",
                    scene,
                    shot,
                    f"{key}: capture.png is missing or empty in row {row_file!r}",
                    rowFile=row_file,
                )
            )
        else:
            primary = current_dir / png_basename
            if primary.is_file():
                resolved_png = primary
                capture_source = "png"
            elif rows_kind == "baseline":
                alias = BASELINE_HERO_ALIASES.get((scene, shot))
                alias_path = current_dir / alias if alias else None
                if alias_path is not None and alias_path.is_file():
                    resolved_png = alias_path
                    capture_source = "png"
                else:
                    # The evidence folder commits six hero PNGs; the other 23
                    # baseline captures are pinned by the committed envelope.
                    capture_source = "baseline-envelope"
                    width = base_shot["width"]
                    height = base_shot["height"]
            else:
                failures.append(
                    _failure(
                        "capture_missing",
                        scene,
                        shot,
                        f"{key}: capture PNG {png_basename!r} not found in current capture directory {str(current_dir)!r}",
                        expectedPng=png_basename,
                        rowFile=row_file,
                    )
                )

        if resolved_png is not None:
            checks += 1
            try:
                width, height = read_png_ihdr(resolved_png)
            except PngError as exc:
                failures.append(
                    _failure(
                        "png_invalid",
                        scene,
                        shot,
                        f"{key}: capture {resolved_png.name!r} is not a readable PNG: {exc}",
                        png=resolved_png.name,
                    )
                )
            else:
                if (width, height) != (base_shot["width"], base_shot["height"]):
                    failures.append(
                        _failure(
                            "png_dimensions",
                            scene,
                            shot,
                            f"{key}: capture {resolved_png.name!r} is {width}x{height}; expected {base_shot['width']}x{base_shot['height']}",
                            actual={"width": width, "height": height},
                            expected={"width": base_shot["width"], "height": base_shot["height"]},
                            png=resolved_png.name,
                        )
                    )

        # fps: per-row floor and later scene-mean floor
        checks += 1
        fps_status, fps_value = classify_fps(row)
        fps_floor: float | None = None
        fps_ok = True
        if fps_status == "invalid":
            fps_ok = False
            failures.append(
                _failure(
                    "fps_invalid",
                    scene,
                    shot,
                    f"{key}: fps is present but not a finite non-negative number (got {row.get('fps')!r})",
                    actual=row.get("fps"),
                )
            )
        elif fps_status == "none":
            if allow_no_fps:
                fps_status = "skipped"
            else:
                fps_ok = False
                fps_status = "missing"
                failures.append(
                    _failure(
                        "fps_missing",
                        scene,
                        shot,
                        f"{key}: row makes no valid fps claim (fps={row.get('fps')!r}, fpsValid={row.get('fpsValid')!r}); "
                        "quality-only rows require --allow-no-fps",
                    )
                )
        else:
            fps_floor = base_shot["fps"] * sthr["fpsFloorRatio"]
            if fps_value is None or fps_value < fps_floor - 1e-9:
                fps_ok = False
                failures.append(
                    _failure(
                        "fps_below_floor",
                        scene,
                        shot,
                        f"{key}: fps {fps_value:.3f} < floor {fps_floor:.3f} "
                        f"(baseline {base_shot['fps']:.3f} x {sthr['fpsFloorRatio']:.3f})",
                        actual=round(fps_value, 6) if fps_value is not None else None,
                        baseline=round(base_shot["fps"], 6),
                        floor=round(fps_floor, 6),
                        ratio=sthr["fpsFloorRatio"],
                    )
                )

        # masks
        mask_results: dict[str, dict[str, Any]] = {}
        for field, abs_key, fail_code in (
            ("maskRaw", "maskRawMin", "mask_raw_below_floor"),
            ("maskResolved", "maskResolvedMin", "mask_resolved_below_floor"),
        ):
            checks += 1
            label = "raw" if field == "maskRaw" else "resolved"
            value = row.get(field)
            baseline_value = base_shot[field]
            abs_min = sthr[abs_key]
            tolerance = sthr["maskTolerance"]
            floor_value = max(abs_min, baseline_value - tolerance)
            if value is None:
                failures.append(
                    _failure(
                        f"mask_{label}_missing",
                        scene,
                        shot,
                        f"{key}: {field} is missing",
                        field=field,
                    )
                )
                mask_results[field] = {
                    "current": None, "baseline": baseline_value, "floor": _round_stat(floor_value), "ok": False
                }
                continue
            current_mask = parse_mask(value)
            if current_mask is None:
                failures.append(
                    _failure(
                        f"mask_{label}_invalid",
                        scene,
                        shot,
                        f"{key}: {field} value {value!r} is not a mask in [0, 1]",
                        field=field,
                        actual=value,
                    )
                )
                mask_results[field] = {
                    "current": None, "baseline": baseline_value, "floor": _round_stat(floor_value), "ok": False
                }
                continue
            ok = current_mask >= floor_value - 1e-12
            if not ok:
                failures.append(
                    _failure(
                        fail_code,
                        scene,
                        shot,
                        f"{key}: {field} {current_mask:.4f} < floor {floor_value:.4f} "
                        f"(max(absMin {abs_min:.4f}, baseline {baseline_value:.4f} - tolerance {tolerance:.4f}))",
                        actual=round(current_mask, 6),
                        baseline=round(baseline_value, 6),
                        floor=round(floor_value, 6),
                        absMin=abs_min,
                        tolerance=tolerance,
                        field=field,
                    )
                )
            mask_results[field] = {
                "current": _round_stat(current_mask),
                "baseline": _round_stat(baseline_value),
                "floor": _round_stat(floor_value),
                "ok": ok,
            }

        # optional image-health envelope
        if image_health:
            env_entry = envelope[key]
            threshold_image = thresholds["imageHealth"]
            if capture_source == "png" and resolved_png is not None:
                checks += 1
                shot_health = {"source": "png", "png": resolved_png.name, "ok": True, "metrics": {}}
                try:
                    actual_stats = image_stats(resolved_png)
                except PngError as exc:
                    shot_health["ok"] = False
                    shot_health["error"] = str(exc)
                    failures.append(
                        _failure(
                            "image_decode",
                            scene,
                            shot,
                            f"{key}: cannot decode capture {resolved_png.name!r} for image health: {exc}",
                            png=resolved_png.name,
                        )
                    )
                else:
                    for stat_name, delta_key, fail_code in IMAGE_METRICS:
                        actual_value = actual_stats[stat_name]
                        baseline_value = env_entry[stat_name]
                        delta = abs(actual_value - baseline_value)
                        limit = float(threshold_image[delta_key])
                        metric_ok = delta <= limit + 1e-9
                        shot_health["metrics"][stat_name] = {
                            "current": _round_stat(actual_value),
                            "baseline": _round_stat(baseline_value),
                            "delta": _round_stat(delta),
                            "limit": limit,
                            "ok": metric_ok,
                        }
                        if not metric_ok:
                            shot_health["ok"] = False
                            failures.append(
                                _failure(
                                    fail_code,
                                    scene,
                                    shot,
                                    f"{key}: image {stat_name} {actual_value:.6g} vs baseline {baseline_value:.6g}; "
                                    f"delta {delta:.6g} exceeds tolerance {limit:.6g}",
                                    actual=round(actual_value, 6),
                                    baseline=round(baseline_value, 6),
                                    delta=round(delta, 6),
                                    tolerance=limit,
                                    field=stat_name,
                                )
                            )
            elif capture_source == "baseline-envelope":
                # Baseline self-check: the committed envelope is the baseline.
                shot_health = {
                    "source": "baseline-envelope",
                    "png": None,
                    "ok": True,
                    "metrics": {
                        stat_name: {
                            "current": _round_stat(env_entry[stat_name]),
                            "baseline": _round_stat(env_entry[stat_name]),
                            "delta": 0.0,
                            "limit": float(threshold_image[delta_key]),
                            "ok": True,
                        }
                        for stat_name, delta_key, _code in IMAGE_METRICS
                    },
                }

        shots_by_scene[scene].append(
            {
                "scene": scene,
                "shot": shot,
                "rowFile": row_file,
                "ok": len(failures) == fail_start,
                "warnings": warnings,
                "capture": {
                    "declaredPng": declared_png if isinstance(declared_png, str) else None,
                    "source": capture_source,
                    "png": resolved_png.name if resolved_png is not None else None,
                    "width": width,
                    "height": height,
                },
                "fps": {
                    "status": fps_status,
                    "current": round(fps_value, 6) if fps_value is not None else None,
                    "baseline": round(base_shot["fps"], 6),
                    "floor": round(fps_floor, 6) if fps_floor is not None else None,
                    "ok": fps_ok,
                },
                "maskRaw": mask_results["maskRaw"],
                "maskResolved": mask_results["maskResolved"],
                "imageHealth": shot_health,
            }
        )

    # ---- scene summaries --------------------------------------------------
    scenes: dict[str, Any] = {}
    for scene in SCENES:
        shot_results = shots_by_scene[scene]
        sthr = scene_thresholds(thresholds, scene)
        claimed = [item for item in shot_results if item["fps"]["status"] == "claimed"]
        fps_info: dict[str, Any] = {
            "currentMean": None,
            "baselineMean": None,
            "floor": None,
            "ratio": sthr["fpsFloorRatio"],
            "claimedShots": len(claimed),
            "status": "skipped",
            "ok": True,
        }
        if claimed:
            current_mean = sum(item["fps"]["current"] for item in claimed) / len(claimed)
            baseline_mean = sum(item["fps"]["baseline"] for item in claimed) / len(claimed)
            mean_floor = baseline_mean * sthr["fpsFloorRatio"]
            mean_ok = current_mean >= mean_floor - 1e-9
            fps_info.update(
                {
                    "currentMean": round(current_mean, 6),
                    "baselineMean": round(baseline_mean, 6),
                    "floor": round(mean_floor, 6),
                    "status": "claimed",
                    "ok": mean_ok,
                }
            )
            checks += 1
            if not mean_ok:
                failures.append(
                    _failure(
                        "fps_mean_below_floor",
                        scene,
                        None,
                        f"scene {scene!r}: mean fps {current_mean:.3f} < floor {mean_floor:.3f} "
                        f"(baseline mean {baseline_mean:.3f} x {sthr['fpsFloorRatio']:.3f})",
                        actual=round(current_mean, 6),
                        baseline=round(baseline_mean, 6),
                        floor=round(mean_floor, 6),
                        ratio=sthr["fpsFloorRatio"],
                    )
                )
        elif not allow_no_fps:
            fps_info["status"] = "missing"
            fps_info["ok"] = False

        raw_values = [item["maskRaw"] for item in shot_results if item["maskRaw"]["current"] is not None]
        resolved_values = [
            item["maskResolved"] for item in shot_results if item["maskResolved"]["current"] is not None
        ]
        scene_failures = [f for f in failures if f.get("scene") == scene]
        scenes[scene] = {
            "ok": not scene_failures,
            "expectedShots": EXPECTED_COUNTS[scene],
            "checkedShots": len(shot_results),
            "shots": shot_results,
            "fps": fps_info,
            "maskRaw": {
                "currentMin": min((v["current"] for v in raw_values), default=None),
                "baselineMin": min(
                    (base_shots[f"{scene}/{r['shot']}"]["maskRaw"] for r in shot_results), default=None
                ),
                "floorMin": min((v["floor"] for v in raw_values), default=None),
                "ok": not any(f["code"].startswith("mask_raw") for f in scene_failures),
            },
            "maskResolved": {
                "currentMin": min((v["current"] for v in resolved_values), default=None),
                "baselineMin": min(
                    (base_shots[f"{scene}/{r['shot']}"]["maskResolved"] for r in shot_results), default=None
                ),
                "floorMin": min((v["floor"] for v in resolved_values), default=None),
                "ok": not any(f["code"].startswith("mask_resolved") for f in scene_failures),
            },
            "imageHealth": {
                "ok": not any(f["code"].startswith("image_") for f in scene_failures),
                "measuredShots": sum(
                    1 for r in shot_results if r["imageHealth"] and r["imageHealth"]["source"] == "png"
                ),
                "envelopeShots": sum(
                    1
                    for r in shot_results
                    if r["imageHealth"] and r["imageHealth"]["source"] == "baseline-envelope"
                ),
            },
        }

    matched = sum(1 for key in current_shots if key in base_shots)
    return {
        "schema": SCHEMA,
        "ok": not failures,
        "verdict": "pass" if not failures else "fail",
        "currentDir": str(current_dir),
        "baselineDir": str(baseline_dir),
        "rowsKind": rows_kind,
        "tagPrefix": prefix,
        "allowNoFps": bool(allow_no_fps),
        "imageHealth": {
            "enabled": bool(image_health),
            "envelope": str(baseline["envelopePath"]),
        },
        "thresholds": thresholds,
        "selection": selection,
        "summary": {
            "expectedShots": EXPECTED_TOTAL,
            "expectedByScene": dict(EXPECTED_COUNTS),
            "checkedShots": matched,
            "uniqueRows": len(current_shots),
            "checksEvaluated": checks,
            "failures": len(failures),
        },
        "scenes": scenes,
        "failures": failures,
    }


# ---------------------------------------------------------------------------
# Envelope generator (run once when a baseline is recorded)
# ---------------------------------------------------------------------------


def write_image_envelope(
    baseline_dir: Path | str, capture_source: Path | str, output_path: Path | str
) -> dict[str, Any]:
    """Derive the committed image-envelope JSON from baseline row PNGs."""
    baseline_dir = Path(baseline_dir)
    capture_source = Path(capture_source)
    output_path = Path(output_path)
    if not capture_source.is_dir():
        raise InputError(f"capture source directory does not exist: {str(capture_source)!r}")
    base_shots = _load_baseline_rows(baseline_dir)
    entries: dict[str, dict[str, Any]] = {}
    for key, shot in base_shots.items():
        png_path = capture_source / shot["pngBasename"]
        if not png_path.is_file():
            alias = BASELINE_HERO_ALIASES.get((shot["scene"], shot["shot"]))
            if alias and (capture_source / alias).is_file():
                png_path = capture_source / alias
            else:
                raise InputError(
                    f"cannot build image envelope: capture PNG for {key!r} not found in {str(capture_source)!r} "
                    f"(looked for {shot['pngBasename']!r})"
                )
        try:
            width, height, bpp, pixels = decode_png(png_path)
        except PngError as exc:
            raise InputError(f"cannot build image envelope: {key}: {png_path.name}: {exc}") from exc
        if (width, height) != (EXPECTED_WIDTH, EXPECTED_HEIGHT):
            raise InputError(
                f"cannot build image envelope: {key}: {png_path.name} is {width}x{height}, "
                f"expected {EXPECTED_WIDTH}x{EXPECTED_HEIGHT}"
            )
        stats = stats_from_pixels(width, height, bpp, pixels)
        try:
            raw = png_path.read_bytes()
        except OSError as exc:
            raise InputError(f"cannot read {str(png_path)!r}: {exc}") from exc
        entries[key] = {
            "scene": shot["scene"],
            "shot": shot["shot"],
            "file": shot["pngBasename"],
            "width": width,
            "height": height,
            "bytes": len(raw),
            "sha256": hashlib.sha256(raw).hexdigest(),
            "lumaMean": round(stats["lumaMean"], 3),
            "lumaP99": int(stats["lumaP99"]),
            "brightFrac": round(stats["brightFrac"], 6),
            "darkFrac": round(stats["darkFrac"], 6),
            "clipFrac": round(stats["clipFrac"], 6),
        }
    document = {
        "schema": ENVELOPE_SCHEMA,
        "description": (
            "Committed baseline luma/exposure envelope for the 29 REDSTONE SHOWCASE shots, derived from "
            "the 2560x1440 baseline capture PNGs by eval/showcase_gate.py (stdlib PNG decoder, no Pillow)."
        ),
        "method": ENVELOPE_METHOD,
        "width": EXPECTED_WIDTH,
        "height": EXPECTED_HEIGHT,
        "shotCount": len(entries),
        "shots": entries,
    }
    try:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    except OSError as exc:
        raise InputError(f"cannot write image envelope {str(output_path)!r}: {exc}") from exc
    return document


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def format_human(result: dict[str, Any]) -> str:
    lines = [f"showcase regression gate: {result['verdict'].upper()}"]
    rows_note = f"{result['rowsKind']} rows"
    if result.get("tagPrefix"):
        rows_note += f" (tag-prefix {result['tagPrefix']})"
    lines.append(f"  current : {result['currentDir']}  [{rows_note}]")
    lines.append(f"  baseline: {result['baselineDir']}")
    summary = result["summary"]
    lines.append(
        f"  shots   : {summary['checkedShots']}/{summary['expectedShots']} expected, "
        f"{summary['uniqueRows']} unique rows, {summary['failures']} failure(s), "
        f"{summary['checksEvaluated']} checks"
    )
    if result["imageHealth"]["enabled"]:
        lines.append("  image health: enabled (luma mean/p99, bright/dark/clip fractions vs committed envelope)")
    lines.append("")
    lines.append(
        f"  {'scene':<8} {'shots':>5} {'fps mean':>10} {'floor':>8} {'raw min':>8} {'res min':>8}  result"
    )
    for scene in SCENES:
        info = result["scenes"][scene]
        fps = info["fps"]
        fps_text = f"{fps['currentMean']:.2f}" if fps["currentMean"] is not None else fps["status"]
        floor_text = f"{fps['floor']:.2f}" if fps["floor"] is not None else "-"
        raw_text = f"{info['maskRaw']['currentMin']:.3f}" if info["maskRaw"]["currentMin"] is not None else "-"
        res_text = (
            f"{info['maskResolved']['currentMin']:.3f}" if info["maskResolved"]["currentMin"] is not None else "-"
        )
        lines.append(
            f"  {scene:<8} {info['checkedShots']:>2}/{info['expectedShots']:<2} {fps_text:>10} {floor_text:>8} "
            f"{raw_text:>8} {res_text:>8}  {'PASS' if info['ok'] else 'FAIL'}"
        )
    if result["failures"]:
        lines.append("")
        lines.append("failures:")
        for failure in result["failures"]:
            where = failure.get("scene") or "-"
            if failure.get("shot"):
                where += "/" + failure["shot"]
            lines.append(f"  FAIL [{failure['code']}] {where}: {failure['message']}")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="showcase_gate.py",
        description=(
            "Deterministic REDSTONE SHOWCASE regression gate: 29 scene/shot rows, capture/warnings/dimensions, "
            "fps and mask floors, optional luma envelope. Exit 0 pass, 1 regression, 2 usage/IO error."
        ),
    )
    parser.add_argument(
        "--current",
        default=None,
        help=f"current capture directory (default: {DEFAULT_CURRENT})",
    )
    parser.add_argument(
        "--baseline",
        default=None,
        help=f"committed baseline evidence directory (default: {DEFAULT_BASELINE})",
    )
    rows_group = parser.add_mutually_exclusive_group()
    rows_group.add_argument(
        "--rows",
        choices=("perf", "quality", "baseline"),
        default=None,
        help=(
            "row selection kind: perf = matrix-showcase-perf-<scene>*.jsonl (default for a normal capture dir), "
            "quality = matrix-showcase-quality-*<scene>*.jsonl, baseline = showcase-perf-<scene>.jsonl; "
            "default is baseline when --current resolves to --baseline"
        ),
    )
    rows_group.add_argument(
        "--quality",
        action="store_true",
        help="shorthand for --rows quality (quality capture rows make no fps claim; combine with --allow-no-fps)",
    )
    parser.add_argument(
        "--tag-prefix",
        default=None,
        help=(
            "tag stem used in row file names (default: showcase-perf for perf, showcase-quality for quality); "
            "perf matches matrix-<prefix>-<scene>*.jsonl, quality matches matrix-<prefix>-*<scene>*.jsonl"
        ),
    )
    parser.add_argument(
        "--allow-no-fps",
        action="store_true",
        help="allow rows without an fps claim (quality-only rows); fps is still checked wherever claimed",
    )
    parser.add_argument("--config", default=None, help="JSON file overriding documented threshold defaults")
    parser.add_argument(
        "--image-health",
        action="store_true",
        help=(
            "decode current PNGs with the stdlib decoder and enforce the per-shot luma/exposure envelope "
            "(slower: full decode of each capture)"
        ),
    )
    parser.add_argument("--json", action="store_true", help="print the structured result instead of the human summary")
    parser.add_argument(
        "--write-image-envelope",
        metavar="PATH",
        default=None,
        help=(
            "maintenance mode: derive the baseline image-envelope JSON from --baseline rows and the capture PNGs "
            "in --current (or the default bench dir), write it to PATH and exit"
        ),
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        baseline_dir = Path(args.baseline) if args.baseline else DEFAULT_BASELINE
        current_dir = Path(args.current) if args.current else DEFAULT_CURRENT
        if args.write_image_envelope:
            document = write_image_envelope(baseline_dir, current_dir, args.write_image_envelope)
            print(
                f"wrote showcase image envelope: {len(document['shots'])} shots "
                f"({EXPECTED_WIDTH}x{EXPECTED_HEIGHT}) -> {args.write_image_envelope}"
            )
            return 0
        thresholds = load_thresholds(args.config)
        rows_kind = args.rows
        if args.quality:
            rows_kind = "quality"
        result = run_gate(
            current_dir,
            baseline_dir,
            rows_kind=rows_kind,
            tag_prefix=args.tag_prefix,
            allow_no_fps=args.allow_no_fps,
            thresholds=thresholds,
            image_health=args.image_health,
        )
    except InputError as exc:
        if args.json:
            error_doc = {
                "schema": SCHEMA,
                "ok": False,
                "verdict": "error",
                "errors": [{"code": "input_error", "message": str(exc)}],
                "failures": [],
            }
            print(json.dumps(error_doc, ensure_ascii=False, indent=2))
        print(f"showcase_gate: ERROR: {exc}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    else:
        print(format_human(result))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
