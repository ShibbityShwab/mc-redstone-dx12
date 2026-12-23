"""Lossless, deterministic PNG and ZIP packaging helpers for the PBR pack.

Nothing here reads the clock, host paths, locale, or environment.  PNG sidecars
are RGBA8 and are decoded and byte-compared after encoding; ZIP entries are
sorted, timestamped 1980-01-01, given fixed Unix 0644 permissions and stored
or deflated strictly according to which method produces the smaller payload.
"""

from __future__ import annotations

import hashlib
import io
import os
import tempfile
import zipfile
import zlib
from pathlib import Path
from typing import Iterable

ZIP_DATE_TIME = (1980, 1, 1, 0, 0, 0)
ZIP_FILE_ATTRIBUTES = 0o100644 << 16
ZIP_EXTERNAL_SYSTEM = 3  # Unix, making the fixed 0644 mode meaningful.


class OptimizerError(ValueError):
    """Raised when an encoder input is malformed or fails its round-trip check."""


def sha256_hex(data: bytes) -> str:
    """Return the lowercase SHA-256 hex digest of *data*."""
    return hashlib.sha256(bytes(data)).hexdigest()


def encode_rgba_png(raw: bytes, width: int, height: int) -> bytes:
    """Encode exact RGBA8 bytes as a deterministic, losslessly verified PNG."""
    if isinstance(width, bool) or isinstance(height, bool) or not isinstance(width, int) or not isinstance(height, int):
        raise OptimizerError("PNG dimensions must be integers")
    if width <= 0 or height <= 0:
        raise OptimizerError(f"PNG dimensions must be positive, got {width}x{height}")
    if not isinstance(raw, (bytes, bytearray, memoryview)):
        raise OptimizerError("raw RGBA data must be bytes-like")
    raw_bytes = bytes(raw)
    expected = width * height * 4
    if len(raw_bytes) != expected:
        raise OptimizerError(
            f"RGBA buffer has {len(raw_bytes)} bytes, expected {expected} for {width}x{height}"
        )

    # Imported lazily so lightweight CLI/profile modules never require Pillow.
    from PIL import Image

    try:
        image = Image.frombytes("RGBA", (width, height), raw_bytes)
        buffer = io.BytesIO()
        # optimize=True selects the best PNG filter/compression choices while
        # keeping the RGBA8 color type and every channel value untouched.
        image.save(buffer, format="PNG", optimize=True, compress_level=9)
        png_bytes = buffer.getvalue()
    except Exception as exc:
        raise OptimizerError(f"Pillow failed to encode RGBA PNG: {exc}") from exc
    if not png_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
        raise OptimizerError("encoder did not produce a PNG signature")

    # Required lossless guarantee: decode the produced bytes and compare every
    # RGBA byte against the input.  A mismatch is a hard error, never shipped.
    try:
        with Image.open(io.BytesIO(png_bytes)) as check:
            check.load()
            if check.format != "PNG" or check.mode != "RGBA" or check.size != (width, height):
                raise OptimizerError(
                    f"encoded PNG changed layout: mode={check.mode}, size={check.size}, expected RGBA {width}x{height}"
                )
            if check.tobytes() != raw_bytes:
                raise OptimizerError("encoded PNG did not round-trip to the exact input RGBA bytes")
    except OptimizerError:
        raise
    except Exception as exc:
        raise OptimizerError(f"encoded PNG failed round-trip verification: {exc}") from exc
    return png_bytes


def _validate_entry_name(name: str) -> None:
    if not isinstance(name, str) or not name:
        raise OptimizerError("ZIP entry name must be a non-empty string")
    if "\x00" in name or "\\" in name or name.startswith("/"):
        raise OptimizerError(f"unsafe ZIP entry name: {name!r}")
    if ":" in name:
        raise OptimizerError(f"drive/colon in ZIP entry name is not allowed: {name!r}")
    parts = name.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise OptimizerError(f"ZIP entry name must be a normalized relative file path: {name!r}")


def normalize_entries(entries: Iterable[tuple[str, bytes]]) -> list[tuple[str, bytes]]:
    """Validate, copy and sort ``(name, bytes)`` entries; reject duplicates."""
    normalized: dict[str, bytes] = {}
    for entry in entries:
        try:
            name, data = entry
        except (TypeError, ValueError) as exc:
            raise OptimizerError("ZIP entries must be (name, bytes) pairs") from exc
        _validate_entry_name(name)
        if not isinstance(data, (bytes, bytearray, memoryview)):
            raise OptimizerError(f"ZIP entry {name!r} payload must be bytes-like")
        if name in normalized:
            raise OptimizerError(f"duplicate ZIP entry name: {name!r}")
        normalized[name] = bytes(data)
    return [(name, normalized[name]) for name in sorted(normalized)]


def _raw_deflate(data: bytes) -> bytes:
    compressor = zlib.compressobj(level=9, method=zlib.DEFLATED, wbits=-15)
    return compressor.compress(data) + compressor.flush()


def choose_zip_method(data: bytes) -> int:
    """Return the fixed ZIP method yielding the smaller stored/deflated size.

    Ties stay STORED, avoiding needless compression work in readers.  Exposed
    so tests and the built-in verifier can repeat the exact same choice.
    """
    raw = bytes(data)
    compressed = _raw_deflate(raw)
    return zipfile.ZIP_DEFLATED if len(compressed) < len(raw) else zipfile.ZIP_STORED


def _zip_info(name: str, method: int) -> zipfile.ZipInfo:
    info = zipfile.ZipInfo(filename=name, date_time=ZIP_DATE_TIME)
    info.compress_type = method
    info.create_system = ZIP_EXTERNAL_SYSTEM
    info.create_version = 20
    info.extract_version = 20
    info.reserved = 0
    info.flag_bits = 0
    info.volume = 0
    info.internal_attr = 0
    info.external_attr = ZIP_FILE_ATTRIBUTES
    info.comment = b""
    info.extra = b""
    return info


def deterministic_zip(entries: Iterable[tuple[str, bytes]]) -> bytes:
    """Return a byte-deterministic ZIP with sorted entries and minimal methods."""
    normalized = normalize_entries(entries)
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_STORED, allowZip64=True) as archive:
        for name, data in normalized:
            method = choose_zip_method(data)
            info = _zip_info(name, method)
            if method == zipfile.ZIP_DEFLATED:
                archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
            else:
                archive.writestr(info, data, compress_type=zipfile.ZIP_STORED)
    return buffer.getvalue()


def write_bytes_atomic(path: Path | str, data: bytes) -> None:
    """Replace *path* atomically using a sibling temp file and ``os.replace``."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=target.name + ".", suffix=".tmp", dir=str(target.parent))
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp_path, target)
    except BaseException:
        try:
            temp_path.unlink()
        except OSError:
            pass
        raise


def write_deterministic_zip(path: Path | str, entries: Iterable[tuple[str, bytes]]) -> bytes:
    """Build the deterministic ZIP in memory, then atomically replace *path*."""
    data = deterministic_zip(entries)
    write_bytes_atomic(path, data)
    return data


__all__ = [
    "OptimizerError",
    "ZIP_DATE_TIME",
    "ZIP_EXTERNAL_SYSTEM",
    "ZIP_FILE_ATTRIBUTES",
    "choose_zip_method",
    "deterministic_zip",
    "encode_rgba_png",
    "normalize_entries",
    "sha256_hex",
    "write_bytes_atomic",
    "write_deterministic_zip",
]
