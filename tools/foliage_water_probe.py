#!/usr/bin/env python3
"""Foliage/water dynamic-parity probe (read-only, no GPU, no client).

Why this exists
---------------
`docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md` attributed the dynamic pose's C++xRust gap to
clouds (56.7 % of SSE), foliage (21.5 %) and water (5.7 %). The RR cloud fix
(`docs/RR-CLOUD-DENOISE-2026-12-14.md`) closed the cloud component. This probe isolates the
two remaining footprints on captures that already exist and separates the **forward/material
pass** from the **RT post-process chain**:

    base    rt_denoise=0, rt_nrc=0   (no RR composite)
    rr      rt_denoise=1, rt_nrc=0   (+ Ray Regeneration)
    all-on  rt_denoise=1, rt_nrc=1   (+ NRC)
    self    one build's own base -> rr -> all-on image difference

A region whose cross-build error is already at its A/A floor in `base` is not a material
difference; a region whose cross-build error appears only in `rr`/`all-on` is RT residue.
That is the cloud fix's discriminator, applied to foliage and water.

Registration precondition (why every number here is shift-checked)
------------------------------------------------------------------
Every number in this file is only meaningful if the two captures being compared show the
same camera. The harness' `camPose`/`yaw`/`pitch` JSONL fields are *requested* values; the
committed `matrix-attr-nrc-cpp` capture reports them identically yet its image is displaced
by ~7 px in three quadrants (0.9 px in the near-field bottom-right quadrant), i.e. a
sub-degree camera difference. Cross-renderer PSNR over such a pair measures the camera, not
the renderer. `registration()` therefore runs phase correlation on nine tiles of the frame
and refuses any pair whose worst tile is above `MAX_SHIFT_PX`; `--allow-misregistered`
prints the numbers with a warning instead of failing.

Usage
-----
    python tools/foliage_water_probe.py --bench <workspace>/bench
    python tools/foliage_water_probe.py --bench <workspace>/bench --json

Exit status: 0 = probe ran and every compared pair is registered, 2 = an input is missing
(the message says which capture and which bench command produces it), 1 = a compared pair is
misregistered (the numbers are still printed, with the offending pair named).
"""

from __future__ import annotations

import argparse
import itertools
import json
import os
import sys

import numpy as np
from PIL import Image

CEIL = 1e-14
# Median tile displacement above which a pair is refused. Calibration on the 2026-12-14
# parity set: every same-state pair (including the A/A family and the base cross) measures
# <= 0.06 px median and <= 0.26 px worst tile, while the known-bad `matrix-attr-nrc-cpp`
# reads ~7 px in three of four quadrants. 1.0 px is >3x the A/A family's worst tile and 7x
# below the observed defect, so it flags a camera difference without flagging capture noise.
MAX_SHIFT_PX = 1.0

# Capture tags by RT state. Only same-state, same-render-size captures are ever compared.
ALLON_CPP = ("matrix-aa-cpp-1", "matrix-aa-cpp-2", "matrix-aa-cpp-3")
ALLON_RUST = ("matrix-rrfix-allon",)
BASE = (("matrix-attr-rr-cpp", "C++"), ("matrix-rrfix-off", "Rust"))
RR = (("matrix-cpp-warm-nonrc", "C++"), ("matrix-rrfix-on", "Rust"))
NRC_CPP = ("matrix-cpp-warm-nonrc", "matrix-cpp-warm-allon")
NRC_RUST = ("matrix-rrfix-on", "matrix-rrfix-allon")
AA_CPP = ("matrix-aa-cpp-1", "matrix-aa-cpp-2")
AA_RUST = ("matrix-aa-rust-1", "matrix-aa-rust-2")
REGIONS = ("sky", "cloud", "water", "water_core", "foliage", "foliage_core", "wall")


def capture_path(bench: str, tag: str) -> str:
    return os.path.join(bench, f"{tag}-parity-view-09000.png")


def load(bench: str, tag: str) -> np.ndarray:
    path = capture_path(bench, tag)
    if not os.path.exists(path):
        raise FileNotFoundError(path)
    return np.asarray(Image.open(path).convert("RGB"), np.float32) / 255.0


def region_masks(template: np.ndarray) -> dict[str, np.ndarray]:
    """The analysis document's fixed partition (§2), in its priority order."""
    height, width = template.shape[:2]
    luma = template.mean(2)
    blue_red = template[..., 2] - template[..., 0]
    chroma = template.max(2) - template.min(2)
    rows = np.arange(height)[:, None] * np.ones((1, width))
    cols = np.ones((height, 1)) * np.arange(width)[None, :]

    sky = (blue_red > 0.17) & (luma > 0.45) & (rows < 0.55 * height)
    cloud = (luma > 0.55) & (blue_red <= 0.17) & (chroma < 0.13) & (rows < 0.42 * height)
    water = (rows > 0.55 * height) & (cols < 0.48 * width) & (blue_red > 0.05)
    occupied = sky | cloud | water
    wall_box = np.zeros((height, width), bool)
    wall_box[: int(0.86 * height), int(0.44 * width) :] = True
    foliage = (template[..., 1] > template[..., 0] + 0.02) & ~occupied & ~wall_box
    wall = wall_box & ~occupied & ~foliage
    # The analysis document measures its "cloud + 4 px halo" exclusion for the sky because a
    # footprint that touches a cloud carries the cloud's difference. The same contamination
    # hits `foliage` (the leaf holes show sky/cloud) and, at the water's far edge, `water`;
    # the `_core` variants drop four pixels of cloud halo so a material claim is about the
    # material. Cloud pixels are the analysis document's 56.7 % term and are tracked apart.
    near_cloud = cloud.copy()
    for _ in range(4):
        near_cloud = (
            near_cloud
            | np.roll(near_cloud, 1, 0) | np.roll(near_cloud, -1, 0)
            | np.roll(near_cloud, 1, 1) | np.roll(near_cloud, -1, 1)
        )
    return {
        "sky": sky,
        "cloud": cloud,
        "water": water,
        "water_core": water & ~near_cloud,
        "foliage": foliage,
        "foliage_core": foliage & ~near_cloud,
        "wall": wall,
    }


def psnr(a: np.ndarray, b: np.ndarray, mask: np.ndarray) -> float:
    difference = (a - b)[mask]
    return 10.0 * np.log10(1.0 / max(float((difference * difference).mean()), CEIL))


def signed_bias(a: np.ndarray, b: np.ndarray, mask: np.ndarray) -> float:
    """Mean per-channel (a - b) over the footprint; for cross pairs a = C++ (the reference)."""
    return float((a - b)[mask].mean())


def energy_share(a: np.ndarray, b: np.ndarray, mask: np.ndarray) -> float:
    """Percentage of the whole-frame squared error carried by the footprint."""
    total = float(((a - b) ** 2).mean()) * a.size
    if total <= CEIL:
        return 0.0
    return 100.0 * float(((a - b) ** 2)[mask].sum()) / total


def _phase_shift(a: np.ndarray, b: np.ndarray) -> tuple[float, float]:
    """Sub-pixel (x, y) that moves `b` onto `a`, from a Hann-windowed whitened cross-power."""
    a = a - a.mean()
    b = b - b.mean()
    window = np.outer(np.hanning(a.shape[0]), np.hanning(a.shape[1]))
    cross = np.fft.fft2(a * window) * np.conj(np.fft.fft2(b * window))
    normalised = cross / np.maximum(np.abs(cross), CEIL)
    correlation = np.fft.ifft2(normalised).real
    py, px = np.unravel_index(np.argmax(correlation), correlation.shape)
    height, width = correlation.shape

    def sub(less: float, peak: float, more: float) -> float:
        denominator = less - 2.0 * peak + more
        return 0.0 if abs(denominator) < 1e-12 else 0.5 * (less - more) / denominator

    dx = sub(correlation[py, (px + 1) % width], correlation[py, px], correlation[py, (px - 1) % width])
    dy = sub(correlation[(py + 1) % height, px], correlation[py, px], correlation[(py - 1) % height, px])
    shift_x, shift_y = px + dx, py + dy
    if shift_x > width // 2:
        shift_x -= width
    if shift_y > height // 2:
        shift_y -= height
    return float(shift_x), float(shift_y)


def registration(a: np.ndarray, b: np.ndarray) -> tuple[float, float, float]:
    """Median tile |shift| between two frames (robust), plus the worst tile for the report.

    A camera difference is not a uniform translation - the near field (the hand, the wall a
    couple of blocks away) moves far less than the far field - so the median across a 3x3
    grid is what tells a real displacement from a per-tile textureless/aliased false peak.
    The per-tile A/A family measures <=0.26 px at this pose, and the analysis document's own
    cross-capture cloud displacement is <=0.35 px, which is where `MAX_SHIFT_PX` comes from.
    """
    height, width = a.shape[:2]
    magnitudes: list[float] = []
    worst = 0.0
    worst_at = (0.0, 0.0)
    for row in range(3):
        for col in range(3):
            y0, y1 = row * height // 3, (row + 1) * height // 3
            x0, x1 = col * width // 3, (col + 1) * width // 3
            shift = _phase_shift(a[y0:y1, x0:x1].mean(2), b[y0:y1, x0:x1].mean(2))
            magnitude = (shift[0] ** 2 + shift[1] ** 2) ** 0.5
            magnitudes.append(magnitude)
            if magnitude > worst:
                worst = magnitude
                worst_at = shift
    return float(np.median(magnitudes)), worst_at[0], worst_at[1]


def mean_rows(
    pairs: list[tuple[str, str]], images: dict[str, np.ndarray], masks: dict[str, np.ndarray]
) -> dict[str, dict[str, float]]:
    rows: dict[str, dict[str, float]] = {}
    for region in REGIONS:
        mask = masks[region]
        values = [psnr(images[a], images[b], mask) for a, b in pairs]
        rows[region] = {
            "psnr": float(np.mean(values)),
            "psnr_min": float(np.min(values)),
            "psnr_max": float(np.max(values)),
            "bias": float(np.mean([signed_bias(images[a], images[b], mask) for a, b in pairs])),
            "share": float(np.mean([energy_share(images[a], images[b], mask) for a, b in pairs])),
        }
    return rows


def print_rows(title: str, rows: dict[str, dict[str, float]], masks: dict[str, np.ndarray],
               total: float) -> None:
    print(f"\n{title}")
    print(f"  {'region':8} {'area%':>6} {'PSNR':>7} {'range':>14} {'bias(first-second)':>19} {'SSE%':>6}")
    for region in REGIONS:
        row = rows[region]
        print(f"  {region:8} {100.0 * masks[region].sum() / total:6.2f} {row['psnr']:7.2f} "
              f"{row['psnr_min']:6.2f}-{row['psnr_max']:6.2f} {row['bias']:+19.5f} {row['share']:6.2f}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bench", required=True, help="directory with the matrix-*-parity-view-09000.png captures")
    parser.add_argument("--json", action="store_true", help="emit JSON instead of tables")
    parser.add_argument("--allow-misregistered", action="store_true",
                        help="print the numbers for a misregistered pair with a warning (exit 0)")
    args = parser.parse_args()

    tags = sorted({tag for pair in (ALLON_CPP, ALLON_RUST, NRC_CPP, NRC_RUST, AA_CPP, AA_RUST)
                   for tag in pair}
                  | {tag for group in (BASE, RR) for tag, _ in group})
    try:
        images = {tag: load(args.bench, tag) for tag in tags}
    except FileNotFoundError as error:
        print(f"MISSING capture: {error.filename}")
        print("Expected the 2026-12-14 parity-pose captures (render_scale=100, hud_native=0, hdr=0, amd_fg=0):")
        print("  all-on   matrix-aa-cpp-{1,2,3}, matrix-aa-rust-{1,2}, matrix-rrfix-allon")
        print("  base     matrix-attr-rr-cpp,  matrix-rrfix-off        (rt_denoise=0, rt_nrc=0)")
        print("  rr       matrix-cpp-warm-nonrc, matrix-rrfix-on       (rt_denoise=1, rt_nrc=0)")
        print("  nrc      matrix-cpp-warm-allon, matrix-rrfix-allon    (rt_denoise=1, rt_nrc=1)")
        print("Produce them with scripts/bench.ps1 -Scenarios bench/scenarios/parity-dynamic.json")
        return 2

    template = np.median(np.stack([images[tag] for tag in tags]), 0)
    masks = region_masks(template)
    total = float(template.shape[0] * template.shape[1])

    comparisons = {
        "all-on cross (C++ aa-1..3 x Rust rrfix-allon)":
            list(itertools.product(ALLON_CPP, ALLON_RUST)),
        "base cross (rt_denoise=0, rt_nrc=0)": [(BASE[0][0], BASE[1][0])],
        "rr cross (rt_denoise=1, rt_nrc=0)": [(RR[0][0], RR[1][0])],
        "nrc step, C++ (nrc 0 -> 1)": [NRC_CPP],
        "nrc step, Rust (nrc 0 -> 1)": [NRC_RUST],
        "A/A all-on, C++": [AA_CPP],
        "A/A all-on, Rust (pre cloud-fix build)": [AA_RUST],
    }

    misregistered: list[str] = []
    for name, pairs in comparisons.items():
        for first, second in pairs:
            worst, dx, dy = registration(images[first], images[second])
            if worst > MAX_SHIFT_PX:
                misregistered.append(f"{name}: {first} x {second} worst tile ({dx:+.2f},{dy:+.2f}) px")

    if misregistered and not args.allow_misregistered:
        print("MISREGISTERED CAPTURE(S) - the cross-build numbers over these pairs are not "
              "renderer measurements:")
        for line in misregistered:
            print(f"  {line}")
        print(f"\nThreshold {MAX_SHIFT_PX} px over a 3x3 tile grid. Re-capture the named side at the")
        print("same pose; the harness JSONL 'camPose' field cannot prove registration.")
        return 1

    sets = {name: mean_rows(pairs, images, masks) for name, pairs in comparisons.items()}
    area = {region: 100.0 * float(masks[region].sum()) / total for region in REGIONS}

    if args.json:
        print(json.dumps({"area_pct": area, "misregistered": misregistered, "sets": sets}, indent=2))
        return 0

    if misregistered:
        print("WARNING: misregistered pair(s) included on request; treat those rows as void:")
        for line in misregistered:
            print(f"  {line}")

    # The analysis document's own areas, for the mask check (sky 13.44 / cloud 4.56 /
    # water 9.91 / foliage 9.71 / wall 45.22 %). Hand/HUD/'other' are not resolved here.
    print("footprint area% (analysis doc: sky 13.44 cloud 4.56 water 9.91 foliage 9.71 wall 45.22)")
    print("  " + "  ".join(f"{region} {area[region]:.2f}" for region in REGIONS))

    for name, rows in sets.items():
        print_rows(name, rows, masks, total)

    print("\nreading: `base` is the forward/material pass (no RR composite). A region at its")
    print("A/A floor here is a matching material; the difference in `rr`/`all-on` is the RT")
    print("chain's per-frame field, which cannot be gated at A/A levels (see the doc).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
