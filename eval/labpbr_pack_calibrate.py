"""Calibrate LabPBR `_s.png` emission alpha in a resource pack copy (offline, deterministic).

LabPBR convention: alpha 0 = no emission, alpha 255 = ignore/no-emission sentinel,
alpha 1..254 = emissive strength. The production RedstonePBR 1.0.0 pack's emitters are
~32x too hot for the guided renderer's additive emission path (see
docs/LABPBR-EMISSION-CALIBRATION-20261221.md), so this helper rewrites a **copy** of the
pack with the non-sentinel emission alpha multiplied by a factor (e.g. 1/32). RGB and all
other entries are left untouched; the input pack is never modified.

Two optional pack-layout fixes are available for current-main testing:
``relocate=True`` moves `_s/_n` sidecars out of the block atlas tree into
`textures/labpbr/block/`, ``minimal=True`` keeps only the block/labpbr PBR payload plus
minimal metadata, dropping bundled vanilla models/items/shaders/entity textures, and
``strip_environment=True`` drops bundled `textures/environment/` sky/cloud textures
(a pack-provided clouds texture otherwise makes clouds render even when the renderer's
cloud pin is off).
Only specular sidecars under `textures/block/` or `textures/labpbr/` are alpha-calibrated;
unrelated PNGs whose names merely end in `_s.png` (for example `particle/sga_s.png`) are
left byte-identical.
"""
from __future__ import annotations

import argparse
import io
import json
import zipfile
from pathlib import Path

from PIL import Image


def scale_alpha_map(factor: float) -> list[int]:
    """256-entry lookup for emission alpha: 0 and 255 sentinels stay exact."""
    if not (0.0 <= factor <= 1.0):
        raise ValueError("factor must be in [0, 1]")
    lut = [0] * 256
    for value in range(1, 255):
        lut[value] = min(254, max(0, int(value * factor + 0.5)))
    lut[255] = 255
    return lut


def _is_specular_sidecar(name: str) -> bool:
    lower = name.lower()
    return lower.endswith("_s.png") and ("/textures/block/" in lower or "/textures/labpbr/" in lower)


def _is_minimal_payload(name: str) -> bool:
    return (
        name.startswith("assets/minecraft/textures/block/")
        or name.startswith("assets/minecraft/textures/labpbr/")
        or name.startswith("redstone_pbr/")
        or name in ("pack.png", "pack.mcmeta")
    )


def calibrate_pack(src: Path, dst: Path, factor: float, relocate: bool = False,
                   minimal: bool = False, strip_environment: bool = False) -> dict:
    if src.resolve() == dst.resolve():
        raise ValueError("refusing to overwrite the input pack; choose a new output path")
    lut = scale_alpha_map(factor)
    stats = {
        "schema": "redstone.labpbr-pack-calibration/1",
        "input": str(src),
        "output": str(dst),
        "factor": factor,
        "entries": 0,
        "specularPngs": 0,
        "nonSentinelAlphaChanged": 0,
        "sentinel255Preserved": 0,
        "alphaZeroPreserved": 0,
        "relocatedSidecars": 0,
        "skippedEntries": 0,
        "skippedEnvironmentEntries": 0,
    }
    with zipfile.ZipFile(src, "r") as zin, zipfile.ZipFile(dst, "w") as zout:
        for info in zin.infolist():
            stats["entries"] += 1
            if minimal and not _is_minimal_payload(info.filename):
                stats["skippedEntries"] += 1
                continue
            if strip_environment and info.filename.startswith("assets/minecraft/textures/environment/"):
                stats["skippedEnvironmentEntries"] += 1
                continue
            data = zin.read(info)
            name = info.filename
            out_name = name
            if minimal and name == "pack.mcmeta":
                meta = json.loads(data.decode("utf-8-sig"))
                meta.pop("filter", None)
                data = json.dumps(meta, indent=2).encode("utf-8")
            if relocate and name.lower().endswith(("_s.png", "_n.png")) and "/textures/block/" in name:
                # Keep sidecars out of the block atlas: they are data, not block textures.
                out_name = name.replace("/textures/block/", "/textures/labpbr/block/")
                stats["relocatedSidecars"] += 1
            if _is_specular_sidecar(name):
                im = Image.open(io.BytesIO(data))
                if im.mode != "RGBA":
                    im = im.convert("RGBA")
                r, g, b, a = im.split()
                a_new = a.point(lut)
                old_bytes = a.tobytes()
                new_bytes = a_new.tobytes()
                for old, new in zip(old_bytes, new_bytes):
                    if old == 0:
                        stats["alphaZeroPreserved"] += 1
                    elif old == 255:
                        stats["sentinel255Preserved"] += 1
                    elif old != new:
                        stats["nonSentinelAlphaChanged"] += 1
                out = Image.merge("RGBA", (r, g, b, a_new))
                buf = io.BytesIO()
                out.save(buf, format="PNG")
                data = buf.getvalue()
                stats["specularPngs"] += 1
            if out_name == name:
                zout.writestr(info, data)
            else:
                zi = zipfile.ZipInfo(out_name, date_time=info.date_time)
                zi.compress_type = info.compress_type
                zi.external_attr = info.external_attr
                zi.internal_attr = info.internal_attr
                zi.create_system = info.create_system
                zout.writestr(zi, data)
    return stats


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("src", type=Path)
    ap.add_argument("dst", type=Path)
    ap.add_argument("--factor", type=float, default=1.0 / 32.0)
    ap.add_argument("--relocate-sidecars", action="store_true",
                    help="move _s/_n PNGs out of textures/block into textures/labpbr/block")
    ap.add_argument("--minimal", action="store_true",
                    help="keep only block/labpbr PBR payload and minimal metadata; drop bundled vanilla assets")
    ap.add_argument("--strip-environment", action="store_true",
                    help="drop bundled textures/environment sky/cloud assets (clouds.png etc.)")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()
    report = calibrate_pack(args.src, args.dst, args.factor, relocate=args.relocate_sidecars,
                            minimal=args.minimal, strip_environment=args.strip_environment)
    print(json.dumps(report, indent=2) if args.json else report)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
