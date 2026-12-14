#!/usr/bin/env python3
"""Compare two Redstone Render captures for C++/Rust parity.

Static mode is the renderer gate: a wall-facing pose has no animated sky/water,
so PSNR/MAE must be tight. Dynamic mode reports the whole frame plus the
sky/water ROI; cloud and water animation make it informational, not a gate.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import numpy as np
from PIL import Image


def load(path: Path) -> np.ndarray:
    image = Image.open(path).convert("RGB")
    return np.asarray(image, dtype=np.float32) / 255.0


def metrics(a: np.ndarray, b: np.ndarray) -> dict[str, float]:
    if a.shape != b.shape:
        raise SystemExit(f"size mismatch: {a.shape} vs {b.shape}")
    d = np.abs(a - b)
    mse = float((d * d).mean())
    return {
        "mae": float(d.mean()),
        "rmse": float(np.sqrt(mse)),
        "psnr": float(20.0 * np.log10(1.0 / np.sqrt(mse))) if mse > 0 else 99.0,
        "pct_gt_005": float((d.max(2) > 0.05).mean() * 100.0),
        "mean_rgb": [float(x) for x in a.mean((0, 1))],
        "reference_mean_rgb": [float(x) for x in b.mean((0, 1))],
    }


def roi(a: np.ndarray, x0: float, y0: float, x1: float, y1: float) -> np.ndarray:
    h, w = a.shape[:2]
    return a[int(h * y0) : int(h * y1), int(w * x0) : int(w * x1)]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cpp", type=Path, required=True)
    parser.add_argument("--rust", type=Path, required=True)
    parser.add_argument("--mode", choices=("static", "dynamic"), default="dynamic")
    parser.add_argument("--min-wall-psnr", type=float, default=50.0)
    parser.add_argument("--max-wall-mae", type=float, default=0.002)
    parser.add_argument("--json", action="store_true")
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
        print(f"gate={result['gate']}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
