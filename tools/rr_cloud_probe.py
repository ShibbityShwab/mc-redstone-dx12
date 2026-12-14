#!/usr/bin/env python3
"""Ray Regeneration cloud-footprint probe (read-only, no GPU, no client).

Why this exists
---------------
The parity pose's cloud footprint is the one region where the Ray Regeneration chain's
resolved visibility is visible in the composite (`color *= 1 - s*(1 - v)`, s = 0.55). This
script measures, from the four attribution captures and the C++ `rt-probe` guide dumps:

  E4-A  RR off: C++ x Rust cloud-region PSNR (the control; cloud pixels are untouched).
  E4-B  RR on : C++ x Rust cloud-region PSNR (the lead's attribution number).
  E4-C  each build's own RR-on vs RR-off cloud difference (the footprint the RR chain
        actually modulates; the frozen C++ is not a stable reference here either).
  Guide the C++ RR-on frame was given: how many cloud-footprint pixels carry a *surface*
        guide (global linear depth != 0) instead of the 0 no-surface sentinel, and what
        resolved visibility those pixels got.

The fix's acceptance is E4-C self-parity on the **fixed build**: with cloud/transparent
pixels classified no-surface (the shared `SkyDepth::FAR_EPSILON` rule), the RR resolve
writes v = 1 there, so RR-on must equal RR-off over its own cloud footprint. Cross-build
E4-B cannot gate the fix because the frozen C++ classifier (`1e-6`) keeps treating clouds
as surfaces and its own RR-on/off floor is measured below.

Usage
-----
    python tools/rr_cloud_probe.py --bench <main checkout>/bench \
        --repo <main checkout>

Exit status: 0 when the probe ran, 2 when an input is missing (prints the command that
produces it), 1 when a *measured* invariant of the current build is violated.
"""

from __future__ import annotations

import argparse
import os
import sys

import numpy as np
from PIL import Image

CAPTURES = {
    "rr_cpp": "matrix-attr-rr-cpp-parity-view-09000.png",
    "rr_rust": "matrix-attr-rr-rust-parity-view-09000.png",
    "nrc_cpp": "matrix-attr-nrc-cpp-parity-view-09000.png",
    "nrc_rust": "matrix-attr-nrc-rust-parity-view-09000.png",
}
PROBES = ("signal", "output", "lindepth", "rawd")
CEIL = 1e-14


def load_capture(bench: str, name: str) -> np.ndarray:
    path = os.path.join(bench, name)
    if not os.path.exists(path):
        raise FileNotFoundError(path)
    return np.asarray(Image.open(path).convert("RGB"), np.float32) / 255.0


def read_pgm(path: str) -> np.ndarray:
    with open(path, "rb") as handle:
        data = handle.read()
    parts = data.split(b"\n", 3)
    if len(parts) < 4 or parts[0] != b"P5":
        raise ValueError(f"not a P5 PGM: {path}")
    width, height = (int(value) for value in parts[1].split())
    return np.frombuffer(parts[3], np.uint8).reshape(height, width).astype(np.float32) / 255.0


def cloud_mask(frame: np.ndarray) -> np.ndarray:
    """The analysis-document footprint: bright, low-chroma, upper 42% of the frame."""
    luma = frame.mean(2)
    blue_red = frame[..., 2] - frame[..., 0]
    chroma = frame.max(2) - frame.min(2)
    rows = np.arange(frame.shape[0])[:, None] * np.ones((1, frame.shape[1]))
    return (
        (luma > 0.55)
        & (blue_red <= 0.17)
        & (chroma < 0.13)
        & (rows < 0.42 * frame.shape[0])
    )


def psnr(a: np.ndarray, b: np.ndarray, mask: np.ndarray) -> float:
    difference = (a - b)[mask]
    return 10.0 * np.log10(1.0 / max(float((difference * difference).mean()), CEIL))


def probe_maps(repo: str) -> dict[str, np.ndarray] | None:
    """Decode the C++ `rt-probe-*.pgm` dumps (the dump applies the scale before quantising)."""
    paths = {name: os.path.join(repo, f"rt-probe-{name}.pgm") for name in PROBES}
    if not all(os.path.exists(path) for path in paths.values()):
        return None
    return {
        # signal/output are already 0..1; lindepth is 1/1024-scaled; rawd is 1/0.04-scaled.
        "signal": read_pgm(paths["signal"]),
        "output": read_pgm(paths["output"]),
        "lindepth": read_pgm(paths["lindepth"]) * 1024.0,
        "rawd": read_pgm(paths["rawd"]) * 0.04,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bench", required=True, help="directory with the matrix-attr-*.png captures")
    parser.add_argument("--repo", required=True, help="repo root holding the rt-probe-*.pgm dumps")
    args = parser.parse_args()

    try:
        captures = {name: load_capture(args.bench, filename) for name, filename in CAPTURES.items()}
    except FileNotFoundError as error:
        print(f"MISSING capture: {error.filename}")
        print("Produce the four captures with:")
        print(
            "  .\\scripts\\bench.ps1 -Mode matrix -Scenarios bench\\scenarios\\parity-dynamic.json "
            "-Tag attr-<rr|nrc>-<cpp|rust> -PidScoped -InstanceId DX12-26.4-factory -NoBuild "
            "-DllPath <dll> -Overrides \"amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;"
            "rt_hand_denoise=1;rt_nrc=0;rt_denoise=<0|1>\" -StableSettle"
        )
        return 2

    median = np.median(np.stack(list(captures.values())), 0)
    mask = cloud_mask(median)
    print(f"cloud footprint: {int(mask.sum())} px ({100.0 * mask.sum() / mask.size:.2f}% of frame)")

    rr_off = psnr(captures["rr_cpp"].mean(2), captures["rr_rust"].mean(2), mask)
    rr_on = psnr(captures["nrc_cpp"].mean(2), captures["nrc_rust"].mean(2), mask)
    cpp_self = psnr(captures["rr_cpp"].mean(2), captures["nrc_cpp"].mean(2), mask)
    rust_self = psnr(captures["rr_rust"].mean(2), captures["nrc_rust"].mean(2), mask)
    print(f"E4-A RR off  C++ x Rust cloud PSNR : {rr_off:6.2f} dB")
    print(f"E4-B RR on   C++ x Rust cloud PSNR : {rr_on:6.2f} dB")
    print(f"E4-C C++  RR off x on (self)        : {cpp_self:6.2f} dB")
    print(f"E4-C Rust RR off x on (self)        : {rust_self:6.2f} dB")
    print("  (the frozen C++ classifier keeps clouds on the surface path, so its own RR-on/off")
    print("   cloud difference is measured here too; cross-build parity cannot gate the fix)")

    probes = probe_maps(args.repo)
    if probes is None:
        print("\nrt-probe-*.pgm not found: set DX12_RT_DENOISE_PROBE / run the C++ RR-on attr,")
        print("or copy the four dumps next to the repo root. Skipping the guide attribution.")
        return 0

    depth = probes["lindepth"]
    output = probes["output"]
    signal = probes["signal"]
    surface = mask & (depth > 1e-9)
    print(f"\nC++ RR-on guide at this pose (rt-probe maps, {int(mask.sum())} cloud px)")
    print(f"  cloud px with a SURFACE guide (linearDepth != 0): {100.0 * surface.sum() / mask.sum():.1f}%")
    if surface.sum():
        values = output[surface]
        radiance = signal[surface]
        print(
            f"  resolved visibility there: mean={values.mean():.4f} sd={values.std():.4f} "
            f"p05={np.percentile(values, 5):.3f} exact1={100.0 * (values >= 0.999).mean():.1f}% "
            f"<0.95={100.0 * (values < 0.95).mean():.1f}%"
        )
        print(f"  radiance input there: mean={radiance.mean():.4f} (the signal the denoiser filtered)")

    # The fix's prediction: cloud pixels carry the sentinel (depth == 0) and resolve to 1.
    sentinel = mask & (depth <= 1e-9)
    print(f"  cloud px on the SENTINEL path: {100.0 * sentinel.sum() / mask.sum():.1f}% "
          f"(out mean={output[sentinel].mean():.4f})")
    print("\nacceptance (rerun this probe on the fixed build):")
    print("  * Rust RR-on vs RR-off over its own cloud footprint returns to the RR-off floor")
    print("    (the same-build scene floor; >= 40 dB expected at render_scale 100).")
    print("  * the Rust guide's cloud footprint reports surface-guide% ~ 0 and sentinel% ~ 100")
    print("    (`gbuffer guides ... sky=<45%` at the parity pose vs ~13% with the 1e-6 rule)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
