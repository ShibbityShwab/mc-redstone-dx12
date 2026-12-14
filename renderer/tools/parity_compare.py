#!/usr/bin/env python3
"""Compare two Redstone Render captures for C++/Rust parity.

Static mode is the renderer gate: a wall-facing pose has no animated sky/water,
so PSNR/MAE must be tight. Dynamic mode reports the whole frame plus the
sky/water ROI; cloud and water animation make it informational, not a gate.

``--regions`` adds the dynamic-pose region partition validated in
``docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md``: a per-pixel median template is
classified into sky / cloud / water / foliage / wall / hand / hud / other, the
gate excludes cloud (plus a 4 px halo), foliage and HUD, and the tool reports
PSNR/MAE/SSE for the masked region and for each class. This is the metric code
the A/A gate in ``parity_repro.py`` imports; the threshold gate is there because
it needs 3+ captures per side to measure the A/A floor.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import numpy as np
from PIL import Image

# ---------------------------------------------------------------------------
# Dynamic-pose region partition
# ---------------------------------------------------------------------------
#
# The rules and the measurements behind them are in
# docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md section 2. They are colour/position
# rules on a per-pixel median template, never on a diff, so the mask cannot be
# biased by whatever is being measured. Do not retune them without re-running
# the region attribution; the masked-gate thresholds in parity_repro.py were
# calibrated on this exact partition.
REGION_METHOD = "dynamic-regions/1"
REGION_NAMES = ("sky", "cloud", "water", "foliage", "wall", "hand", "hud", "other")
REGION_INDEX = {name: index for index, name in enumerate(REGION_NAMES)}
# The gate excludes these classes: cloud rendering and cutout-leaf lighting are
# the known non-opaque-material deltas (56.7% + 21.5% of the dynamic-pose SSE)
# and the HUD is a separate composite path. Clouds get a halo because the error
# extends past the cloud silhouette; 4 px is where the measured MSE ratio stops
# improving (docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md section 4).
MASK_EXCLUDED_REGIONS = ("cloud", "foliage", "hud")
CLOUD_HALO_PX = 4

SKY_MIN_BR = 0.17  # B - R
SKY_MIN_Y = 0.45
SKY_MAX_Y_FRACTION = 0.55
CLOUD_MIN_Y = 0.55
CLOUD_MAX_BR = 0.17
CLOUD_MAX_CHROMA = 0.13  # max(RGB) - min(RGB)
CLOUD_MAX_Y_FRACTION = 0.42
WATER_MIN_Y_FRACTION = 0.55
WATER_MAX_X_FRACTION = 0.48
WATER_MIN_BR = 0.05
FOLIAGE_G_OVER_R = 0.02
WALL_MIN_X_FRACTION = 0.44
WALL_MAX_Y_FRACTION = 0.86
HAND_MIN_X_FRACTION = 0.58
HAND_MIN_Y_FRACTION = 0.62
HAND_MIN_R = 0.35
HAND_R_OVER_B = 0.06
# Vanilla HUD (hud_native=0) at the calibrated 1280x720 window: the hotbar is
# centred at the bottom and the crosshair at the centre. Measure both generously;
# the HUD carries only ~0.1% of the dynamic-pose SSE but is a separate path.
HUD_HOTBAR_X_FRACTION = (0.275, 0.725)
HUD_HOTBAR_MIN_Y_FRACTION = 0.885
HUD_CROSSHAIR_HALF_FRACTION = 0.012


class RegionError(ValueError):
    """The template or image cannot be partitioned."""


def load(path: Path) -> np.ndarray:
    image = Image.open(path).convert("RGB")
    return np.asarray(image, dtype=np.float32) / 255.0


def metrics(a: np.ndarray, b: np.ndarray) -> dict[str, float]:
    if a.shape != b.shape:
        raise SystemExit(f"size mismatch: {a.shape} vs {b.shape}")
    d = np.abs(a - b)
    mse = float((d * d).mean())
    pixels = int(d.reshape(-1, 3).shape[0]) if d.ndim == 2 else int(d.shape[0] * d.shape[1])
    per_pixel = d.max(2) if d.ndim == 3 else d.max(1)
    return {
        "pixels": pixels,
        "mae": float(d.mean()),
        "rmse": float(np.sqrt(mse)),
        "psnr": float(20.0 * np.log10(1.0 / np.sqrt(mse))) if mse > 0 else 99.0,
        "sse": float((d * d).sum()),
        "pct_gt_005": float((per_pixel > 0.05).mean() * 100.0),
        "mean_rgb": [float(x) for x in a.reshape(-1, 3).mean(0)],
        "reference_mean_rgb": [float(x) for x in b.reshape(-1, 3).mean(0)],
    }


def roi(a: np.ndarray, x0: float, y0: float, x1: float, y1: float) -> np.ndarray:
    h, w = a.shape[:2]
    return a[int(h * y0) : int(h * y1), int(w * x0) : int(w * x1)]


def _grid(shape: tuple[int, int]) -> tuple[np.ndarray, np.ndarray]:
    h, w = shape
    yy = np.arange(h)[:, None] * np.ones((1, w), dtype=np.float32)
    xx = np.ones((h, 1), dtype=np.float32) * np.arange(w)[None, :]
    return yy, xx


def dilate_disk(mask: np.ndarray, radius: int) -> np.ndarray:
    """Grow a boolean mask by a disk of ``radius`` pixels (no wrapper-around)."""
    if radius <= 0:
        return mask.copy()
    h, w = mask.shape
    out = mask.copy()
    for dy in range(-radius, radius + 1):
        for dx in range(-radius, radius + 1):
            if dx * dx + dy * dy > radius * radius:
                continue
            y0, y1 = max(0, dy), min(h, h + dy)
            x0, x1 = max(0, dx), min(w, w + dx)
            if y0 >= y1 or x0 >= x1:
                continue
            shifted = np.zeros_like(mask)
            shifted[y0:y1, x0:x1] = mask[y0 - dy : y1 - dy, x0 - dx : x1 - dx]
            out |= shifted
    return out


def classify_regions(template: np.ndarray) -> dict:
    """Partition a dynamic-pose template into the analysis-document classes.

    Returns the label map, per-class boolean masks, the gate exclusion mask
    (cloud + halo, foliage, HUD), the keep mask and the class area fractions.
    The rules run in the document's priority order so every pixel has exactly
    one label.
    """
    if template.ndim != 3 or template.shape[2] != 3:
        raise RegionError(f"template must be HxWx3 RGB, got {template.shape}")
    h, w = template.shape[:2]
    if h < 8 or w < 8:
        raise RegionError(f"template too small for the region partition: {w}x{h}")
    template = np.clip(template.astype(np.float32), 0.0, 1.0)
    y = template.mean(2)
    br = template[..., 2] - template[..., 0]
    chroma = template.max(2) - template.min(2)
    yy, xx = _grid((h, w))

    sky = (br > SKY_MIN_BR) & (y > SKY_MIN_Y) & (yy < SKY_MAX_Y_FRACTION * h)
    cloud = (
        (y > CLOUD_MIN_Y)
        & (br <= CLOUD_MAX_BR)
        & (chroma < CLOUD_MAX_CHROMA)
        & (yy < CLOUD_MAX_Y_FRACTION * h)
    )
    water = (
        (yy > WATER_MIN_Y_FRACTION * h)
        & (xx < WATER_MAX_X_FRACTION * w)
        & (br > WATER_MIN_BR)
    )
    foliage = (template[..., 1] > template[..., 0] + FOLIAGE_G_OVER_R) & ~sky & ~cloud & ~water
    hud = (
        (xx > HUD_HOTBAR_X_FRACTION[0] * w)
        & (xx < HUD_HOTBAR_X_FRACTION[1] * w)
        & (yy > HUD_HOTBAR_MIN_Y_FRACTION * h)
    ) | (
        (np.abs(xx - 0.5 * w) <= HUD_CROSSHAIR_HALF_FRACTION * w)
        & (np.abs(yy - 0.5 * h) <= HUD_CROSSHAIR_HALF_FRACTION * h)
    )
    hand = (
        (xx > HAND_MIN_X_FRACTION * w)
        & (yy > HAND_MIN_Y_FRACTION * h)
        & (template[..., 0] > HAND_MIN_R)
        & (template[..., 0] > template[..., 2] + HAND_R_OVER_B)
        & ~water
        & ~hud
    )
    wall = (
        (xx > WALL_MIN_X_FRACTION * w)
        & (yy < WALL_MAX_Y_FRACTION * h)
        & ~sky
        & ~cloud
        & ~water
        & ~foliage
        & ~hand
        & ~hud
    )

    # Priority order: cloud > sky > water > foliage > hud > hand > wall > other.
    # (These are the assignments validated by the analysis document; each pixel
    # receives exactly one class so the per-region statistics partition the SSE.)
    labels = np.full((h, w), REGION_INDEX["other"], dtype=np.int8)
    labels[sky] = REGION_INDEX["sky"]
    labels[cloud] = REGION_INDEX["cloud"]
    labels[water] = REGION_INDEX["water"]
    labels[foliage] = REGION_INDEX["foliage"]
    labels[hud] = REGION_INDEX["hud"]
    labels[hand] = REGION_INDEX["hand"]
    labels[wall] = REGION_INDEX["wall"]
    classes = {name: labels == REGION_INDEX[name] for name in REGION_NAMES}

    cloud_halo = dilate_disk(classes["cloud"], CLOUD_HALO_PX)
    excluded = np.zeros((h, w), dtype=bool)
    for name in MASK_EXCLUDED_REGIONS:
        if name == "cloud":
            excluded |= cloud_halo
        else:
            excluded |= classes[name]
    keep = ~excluded
    total = float(h * w)
    return {
        "method": REGION_METHOD,
        "halo_px": CLOUD_HALO_PX,
        "frame": [int(w), int(h)],
        "excluded_regions": list(MASK_EXCLUDED_REGIONS),
        "region_order": list(REGION_NAMES),
        "labels": labels,
        "classes": classes,
        "cloud_halo": cloud_halo,
        "excluded": excluded,
        "keep": keep,
        "areas_pct": {name: 100.0 * float(classes[name].mean()) for name in REGION_NAMES},
        "excluded_pct": 100.0 * float(excluded.mean()),
        "kept_pct": 100.0 * float(keep.mean()),
        "pixels": int(h * w),
    }


def mask_sha256(mask: np.ndarray) -> str:
    import hashlib

    packed = np.packbits(mask.astype(np.uint8)).tobytes()
    return hashlib.sha256(packed).hexdigest()


def region_metrics(cpp: np.ndarray, rust: np.ndarray, partition: dict) -> dict:
    """Whole-frame, masked-kept and per-class metrics for one capture pair."""
    if cpp.shape != rust.shape:
        raise RegionError(f"size mismatch: {cpp.shape} vs {rust.shape}")
    whole = metrics(cpp, rust)
    masked = metrics(cpp[partition["keep"]], rust[partition["keep"]])
    regions: dict[str, dict] = {}
    total_sse = whole["sse"]
    for name in REGION_NAMES:
        m = partition["classes"][name]
        pixels = int(m.sum())
        if pixels == 0:
            continue
        stats = metrics(cpp[m], rust[m])
        stats["area_pct"] = 100.0 * pixels / partition["pixels"]
        stats["sse_share_pct"] = (100.0 * stats["sse"] / total_sse) if total_sse > 0 else 0.0
        regions[name] = stats
    return {"whole": whole, "masked": masked, "regions": regions}


def median_template(images: list[np.ndarray]) -> np.ndarray:
    if not images:
        raise RegionError("no images for the region template")
    shapes = {image.shape for image in images}
    if len(shapes) > 1:
        raise RegionError(f"template images have different shapes: {sorted(shapes)}")
    return np.median(np.stack([image.astype(np.float32) for image in images]), axis=0)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cpp", type=Path, required=True)
    parser.add_argument("--rust", type=Path, required=True)
    parser.add_argument("--mode", choices=("static", "dynamic"), default="dynamic")
    parser.add_argument("--min-wall-psnr", type=float, default=50.0)
    parser.add_argument("--max-wall-mae", type=float, default=0.002)
    parser.add_argument("--json", action="store_true")
    parser.add_argument(
        "--regions",
        action="store_true",
        help="classify the dynamic-pose regions from a median template and report "
        "masked + per-region metrics (informational; the threshold gate is parity_repro.py)",
    )
    parser.add_argument(
        "--template",
        type=Path,
        action="append",
        default=[],
        help="extra capture(s) for the median template (repeatable); default: --cpp and --rust",
    )
    parser.add_argument("--mask-out", type=Path, help="write the gate keep mask as an 8-bit PNG")
    args = parser.parse_args()

    cpp = load(args.cpp)
    rust = load(args.rust)
    whole = metrics(cpp, rust)
    wall = metrics(
        roi(cpp, 0.47, 0.0, 1.0, 0.70),
        roi(rust, 0.47, 0.0, 1.0, 0.70),
    )
    sky = metrics(
        roi(cpp, 0.0, 0.0, 0.47, 0.70),
        roi(rust, 0.0, 0.0, 0.47, 0.70),
    )
    result = {
        "mode": args.mode,
        "cpp": str(args.cpp),
        "rust": str(args.rust),
        "whole": whole,
        "wall_roi": wall,
        "sky_water_roi": sky,
    }

    partition = None
    region_result = None
    if args.regions:
        template_images = [cpp, rust]
        for path in args.template:
            template_images.append(load(path))
        partition = classify_regions(median_template(template_images))
        region_result = region_metrics(cpp, rust, partition)
        result["region_mask"] = {
            "method": partition["method"],
            "halo_px": partition["halo_px"],
            "frame": partition["frame"],
            "excluded_regions": partition["excluded_regions"],
            "template_captures": len(template_images),
            "areas_pct": partition["areas_pct"],
            "excluded_pct": partition["excluded_pct"],
            "kept_pct": partition["kept_pct"],
            "keep_sha256": mask_sha256(partition["keep"]),
        }
        result["masked"] = region_result["masked"]
        result["region_metrics"] = region_result["regions"]
        if args.mask_out:
            args.mask_out.parent.mkdir(parents=True, exist_ok=True)
            Image.fromarray((partition["keep"].astype(np.uint8) * 255), "L").save(args.mask_out)

    if args.mode == "static":
        passed = wall["psnr"] >= args.min_wall_psnr and wall["mae"] <= args.max_wall_mae
        result["gate"] = {
            "min_wall_psnr": args.min_wall_psnr,
            "max_wall_mae": args.max_wall_mae,
            "pass": passed,
        }
    else:
        result["gate"] = {
            "informational": True,
            "note": "Animated sky/water/clouds make whole-frame PSNR temporal; use static mode for the renderer gate.",
        }
        passed = True

    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print(f"mode={args.mode} size={cpp.shape[1]}x{cpp.shape[0]}")
        print(
            "whole  PSNR %.2f dB MAE %.5f >0.05 %.2f%%"
            % (whole["psnr"], whole["mae"], whole["pct_gt_005"])
        )
        print(
            "wall   PSNR %.2f dB MAE %.5f >0.05 %.2f%%"
            % (wall["psnr"], wall["mae"], wall["pct_gt_005"])
        )
        print(
            "sky    PSNR %.2f dB MAE %.5f >0.05 %.2f%%"
            % (sky["psnr"], sky["mae"], sky["pct_gt_005"])
        )
        if region_result is not None and partition is not None:
            print(
                "mask   method=%s halo=%dpx kept=%.2f%% excluded=%.2f%% frame=%dx%d"
                % (
                    partition["method"],
                    partition["halo_px"],
                    partition["kept_pct"],
                    partition["excluded_pct"],
                    partition["frame"][0],
                    partition["frame"][1],
                )
            )
            print(
                "       PSNR %.2f dB MAE %.5f >0.05 %.2f%%"
                % (
                    region_result["masked"]["psnr"],
                    region_result["masked"]["mae"],
                    region_result["masked"]["pct_gt_005"],
                )
            )
            print("regions (PSNR dB / MAE / area % / SSE share %):")
            for name, stats in region_result["regions"].items():
                print(
                    "  %-8s %6.2f  %.5f  %5.2f%%  %5.2f%%"
                    % (
                        name,
                        stats["psnr"],
                        stats["mae"],
                        stats["area_pct"],
                        stats["sse_share_pct"],
                    )
                )
        print(f"gate={result['gate']}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
