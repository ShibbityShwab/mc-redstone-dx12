#!/usr/bin/env python3
"""Tests for `tools/foliage_water_probe.py` (no GPU, no client, no captures needed).

Runs with the bundled interpreter:

    python tools/test_foliage_water_probe.py

Two layers:

1. Unit: the fixed footprint rules reproduce the analysis document's masks on a synthetic
   template, and the registration detector catches a shifted frame while accepting an
   identical one.
2. End-to-end: the probe's exit codes (0 registered / 1 misregistered / 2 missing input) on
   synthetic capture sets written to a temporary `--bench` directory.

The synthetic frames are 320x180. The `MAX_SHIFT_PX` gate is calibrated on the real
1280x720 parity captures (see the probe's docstring), so the end-to-end shift here is well
above the threshold on purpose: this test pins the mechanism and the exit codes, not the
calibration constant.
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
PROBE = os.path.join(HERE, "foliage_water_probe.py")
WIDTH, HEIGHT = 320, 180

# The tags the probe compares, grouped by RT state; every tag needs a PNG in a synthetic bench.
TAGS = (
    "matrix-aa-cpp-1", "matrix-aa-cpp-2", "matrix-aa-cpp-3", "matrix-aa-rust-1",
    "matrix-aa-rust-2", "matrix-rrfix-allon", "matrix-attr-rr-cpp", "matrix-rrfix-off",
    "matrix-cpp-warm-nonrc", "matrix-rrfix-on", "matrix-cpp-warm-allon",
)


def load_probe():
    spec = importlib.util.spec_from_file_location("foliage_water_probe", PROBE)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def scene(seed: int = 7) -> np.ndarray:
    """A synthetic parity-like frame with one unambiguous patch per region: a blue sky band,
    a bright low-chroma cloud slab inside it, a blue water band bottom-left, a textured wall
    box right, and a green canopy patch in the middle-left."""
    rng = np.random.default_rng(seed)
    frame = np.zeros((HEIGHT, WIDTH, 3), np.float32)
    frame[:] = np.array([0.30, 0.50, 0.90])                          # blue sky everywhere
    frame[: int(0.55 * HEIGHT), :] = np.array([0.36, 0.56, 0.93])     # upper band: B - R > 0.17
    frame[int(0.10 * HEIGHT): int(0.22 * HEIGHT), int(0.30 * WIDTH): int(0.55 * WIDTH)] = \
        np.array([0.80, 0.81, 0.82])                                  # cloud: bright, low chroma
    frame[int(0.62 * HEIGHT):, : int(0.45 * WIDTH)] = np.array([0.10, 0.22, 0.42])
    frame[int(0.30 * HEIGHT): int(0.55 * HEIGHT), : int(0.28 * WIDTH)] = np.array([0.13, 0.32, 0.10])
    wall_rows = slice(0, int(0.86 * HEIGHT))
    wall_cols = slice(int(0.48 * WIDTH), WIDTH)
    frame[wall_rows, wall_cols] = np.array([0.18, 0.11, 0.07])
    texture = 0.05 * rng.standard_normal(frame[wall_rows, wall_cols].shape)
    frame[wall_rows, wall_cols] += texture.astype(np.float32)
    return np.clip(frame, 0.0, 1.0)


def shifted(frame: np.ndarray, dx: int, dy: int) -> np.ndarray:
    out = np.roll(np.roll(frame, dy, 0), dx, 1)
    return out


def write_frame(path: str, frame: np.ndarray) -> None:
    Image.fromarray((np.clip(frame, 0, 1) * 255.0).astype(np.uint8)).save(path)


def write_bench(bench: str, bad: bool) -> None:
    base = scene()
    for tag in TAGS:
        frame = base.copy()
        if tag == "matrix-attr-nrc-cpp":     # not loaded by this probe, kept for realism
            frame = shifted(frame, 6, 3)
        if bad and tag == "matrix-cpp-warm-allon":
            frame = shifted(frame, 8, 3)     # a camera-like displacement > MAX_SHIFT_PX
        write_frame(os.path.join(bench, f"{tag}-parity-view-09000.png"), frame)


def run_probe(bench: str) -> tuple[int, str]:
    result = subprocess.run(
        [sys.executable, PROBE, "--bench", bench],
        capture_output=True, text=True, timeout=300,
    )
    return result.returncode, result.stdout + result.stderr


def test_masks_classify_each_region() -> None:
    probe = load_probe()
    masks = probe.region_masks(scene())
    total = float(WIDTH * HEIGHT)
    area = {name: 100.0 * float(mask.sum()) / total for name, mask in masks.items()}

    def at(region: str, y: float, x: float) -> bool:
        return bool(masks[region][int(y * HEIGHT), int(x * WIDTH)])

    # Each constructed patch lands in its own class and nowhere else.
    assert at("sky", 0.45, 0.40), "blue upper sky not classified sky"
    assert at("cloud", 0.16, 0.42), "bright low-chroma slab not classified cloud"
    assert at("water", 0.80, 0.20), "blue lower-left band not classified water"
    assert at("foliage", 0.45, 0.15), "green patch not classified foliage"
    assert at("wall", 0.70, 0.70), "textured right box not classified wall"
    assert not at("wall", 0.16, 0.42), "cloud also classified wall"
    assert not at("foliage", 0.80, 0.20), "water also classified foliage"
    # The four material classes are disjoint; the core variants are subsets.
    for first, second in (("water", "foliage"), ("wall", "foliage"), ("water", "wall"),
                          ("sky", "cloud")):
        assert not (masks[first] & masks[second]).any(), f"{first} overlaps {second}"
    assert np.all(masks["water_core"] <= masks["water"])
    assert np.all(masks["foliage_core"] <= masks["foliage"])
    # The four classes cover the frame apart from the hand/HUD/'other' tail the probe does
    # not resolve (the analysis document's tail is 12.6 % + 3.2 % hand + 1.3 % HUD).
    assert sum(area[name] for name in ("sky", "cloud", "water", "foliage", "wall")) > 80.0, area
    print("masks: " + " ".join(f"{k}={v:.1f}%" for k, v in area.items()))


def test_registration_gate() -> None:
    probe = load_probe()
    frame = scene()
    same, _, _ = probe.registration(frame, frame.copy())
    assert same < 0.05, f"identical frames read as shifted by {same:.3f} px"
    moved, dx, dy = probe.registration(frame, shifted(frame, 6, 3))
    assert moved > 1.0, f"a 6,3 px displacement was not detected (median {moved:.2f} px)"
    print(f"registration: identical {same:.3f} px, displaced {moved:.2f} px at ({dx:+.0f},{dy:+.0f})")


def test_exit_codes() -> None:
    with tempfile.TemporaryDirectory() as bench:
        write_bench(bench, bad=False)
        code, output = run_probe(bench)
        assert code == 0, f"registered set exited {code}\n{output}"
        assert "all-on cross" in output and "base cross" in output
        with tempfile.TemporaryDirectory() as missing:
            write_bench(missing, bad=False)
            os.remove(os.path.join(missing, "matrix-rrfix-off-parity-view-09000.png"))
            code, output = run_probe(missing)
            assert code == 2, f"missing capture exited {code}\n{output}"
            assert "MISSING capture" in output
    print("exit codes: 0 registered / 2 missing input")


def test_misregistered_set_is_refused() -> None:
    with tempfile.TemporaryDirectory() as bench:
        write_bench(bench, bad=True)
        code, output = run_probe(bench)
        assert code == 1, f"misregistered set exited {code}\n{output}"
        assert "MISREGISTERED" in output
        assert "matrix-cpp-warm-allon" in output
    print("exit codes: 1 misregistered (named the offending capture)")


def test_json_output() -> None:
    import json
    with tempfile.TemporaryDirectory() as bench:
        write_bench(bench, bad=False)
        result = subprocess.run(
            [sys.executable, PROBE, "--bench", bench, "--json"],
            capture_output=True, text=True, timeout=300,
        )
        assert result.returncode == 0, result.stdout + result.stderr
        payload = json.loads(result.stdout)
        assert set(payload["area_pct"]) >= {"water", "foliage", "wall"}
        assert "all-on cross (C++ aa-1..3 x Rust rrfix-allon)" in payload["sets"]
    print("json: schema and set names present")


def main() -> int:
    tests = [
        test_masks_classify_each_region,
        test_registration_gate,
        test_exit_codes,
        test_misregistered_set_is_refused,
        test_json_output,
    ]
    failures = 0
    for test in tests:
        try:
            test()
            print(f"PASS {test.__name__}")
        except AssertionError as error:
            failures += 1
            print(f"FAIL {test.__name__}: {error}")
    print(f"\n{len(tests) - failures}/{len(tests)} tests passed")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
