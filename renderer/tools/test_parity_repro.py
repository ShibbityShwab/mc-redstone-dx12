#!/usr/bin/env python3
"""CPU-only tests for renderer/tools/parity_repro.py.

These tests never launch Minecraft and never need a GPU or a lease. They build
synthetic harness artifacts (JSONL rows + PNG captures + options.txt + a
dll-diag.log) in a temp directory, then exercise the real CLI paths:

  * capture --no-launch  -> side manifest (state/scene/config/hashes)
  * report               -> pairwise metrics, A/A floor, scene precondition,
                            3-sample radiance/mask statistics, verdict

Run with:
  python renderer/tools/test_parity_repro.py -v
"""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image

TOOL_DIR = Path(__file__).resolve().parent
REPO = TOOL_DIR.parent.parent
TOOL = TOOL_DIR / "parity_repro.py"
sys.path.insert(0, str(TOOL_DIR))

import parity_compare  # noqa: E402
import parity_repro  # noqa: E402


CFG = {
    "amd_fg": "0",
    "dx12_bench": "0",
    "fg_interp_gate_px": "0",
    "hdr": "0",
    "hdr_paper_white_nits": "203",
    "hud_native": "0",
    "nrc_debug_view": "0",
    "nrc_gain": "25",
    "nrc_res_div": "2",
    "render_scale": "100",
    "rt_denoise": "1",
    "rt_hand_denoise": "0",
    "rt_lighting": "0",
    "rt_mask_arm": "0",
    "rt_nrc": "0",
    "rt_samples": "4",
    "rt_shadow_strength": "55",
    "rt_shadows": "1",
    "rt_sun_angle": "0.267",
    "rt_sun_cone_live": "0",
    "rtx_lights": "0",
    "rtx_reflections": "0",
    "rt_path_trace": "0",
    "rtx_sky": "0",
}
JAR_SHA = hashlib.sha256(b"redstonerender-test-jar").hexdigest()


def _dll_sha(side: str) -> str:
    return hashlib.sha256(("test-dll-" + side).encode()).hexdigest()


def _base_image(width: int = 160, height: int = 90) -> np.ndarray:
    yy, xx = np.mgrid[0:height, 0:width]
    r = 0.35 + 0.20 * xx / width
    g = 0.30 + 0.20 * yy / height
    b = 0.25 + 0.10 * (xx + yy) / (width + height)
    return np.clip(np.stack([r, g, b], axis=-1), 0.0, 1.0).astype(np.float32)


SCENE_TEXTURE_AMPLITUDE = 0.05


def _scene_texture(width: int = 160, height: int = 90) -> np.ndarray:
    """A shared, deterministic luminance texture for the synthetic captures.

    The A/A pipeline now runs a phase-correlation registration precondition, and
    phase correlation needs structure: a flat colour ramp (the original synthetic
    frame) has no reliable peak, so the check would report a false displacement on
    a test artifact that no real capture resembles. Real captures are textured.
    This adds the same field to every synthetic frame (and equally to all three
    channels, so no classifier colour rule changes) before the per-capture noise,
    which is exactly the shared-scene / independent-noise split of a real A/A
    pair.
    """
    rng = np.random.default_rng(20261214)
    field = rng.normal(0.0, SCENE_TEXTURE_AMPLITUDE, (height, width)).astype(np.float32)
    return field[..., None]


def _write_png(
    path: Path,
    seed: int,
    noise: float,
    wall_delta: float,
    shift: tuple[int, int] = (0, 0),
) -> None:
    rng = np.random.default_rng(seed)
    img = _base_image()
    h, w = img.shape[:2]
    if wall_delta:
        x0 = int(w * 0.47)
        y1 = int(h * 0.70)
        img[:y1, x0:, :] = img[:y1, x0:, :] + np.float32(wall_delta)
    img = img + _scene_texture(w, h)
    if noise:
        img = img + rng.normal(0.0, noise, img.shape).astype(np.float32)
    img = np.clip(img, 0.0, 1.0)
    if shift != (0, 0):
        img = np.roll(np.roll(img, int(shift[1]), 0), int(shift[0]), 1)
    Image.fromarray((img * 255.0 + 0.5).astype(np.uint8), "RGB").save(path)


# ---------------------------------------------------------------------------
# Synthetic dynamic pose for the masked gate (sky/cloud/water/foliage/wall/
# hand/HUD composition matching docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md).
# ---------------------------------------------------------------------------
DYNAMIC_CLOUD_SLABS = (
    (0.05, 0.32, 0.06, 0.16),
    (0.40, 0.65, 0.10, 0.22),
    (0.70, 0.95, 0.05, 0.14),
)


def _dynamic_image(width: int = 160, height: int = 90) -> np.ndarray:
    img = np.zeros((height, width, 3), np.float32)
    img[...] = (0.18, 0.17, 0.16)  # ground / other
    img[: int(0.40 * height)] = (0.55, 0.72, 0.95)  # sky
    for x0, x1, y0, y1 in DYNAMIC_CLOUD_SLABS:
        img[int(y0 * height) : int(y1 * height), int(x0 * width) : int(x1 * width)] = (
            0.92,
            0.92,
            0.92,
        )
    img[int(0.58 * height) :, : int(0.44 * width)] = (0.22, 0.40, 0.72)  # water/ice
    img[: int(0.84 * height), int(0.46 * width) :] = (0.45, 0.38, 0.31)  # wall
    img[int(0.40 * height) : int(0.58 * height), int(0.02 * width) : int(0.42 * width)] = (
        0.16,
        0.44,
        0.16,
    )  # foliage
    img[int(0.66 * height) :, int(0.62 * width) :] = (0.84, 0.74, 0.60)  # first-person hand
    # The HUD class is geometric in the classifier; drawing the bar keeps the
    # synthetic frame representative and lets a HUD-only delta be injected.
    img[int(0.91 * height) : int(0.985 * height), int(0.30 * width) : int(0.70 * width)] = (
        0.30,
        0.30,
        0.30,
    )
    cy, cx = height // 2, width // 2
    img[cy - 1 : cy + 1, cx - 3 : cx + 3] = (0.95, 0.95, 0.95)  # crosshair
    return img


def _write_dynamic_png(
    path: Path,
    seed: int,
    noise: float,
    *,
    side: str = "cpp",
    cloud_delta: float = 0.0,
    foliage_delta: float = 0.0,
    hud_delta: float = 0.0,
    kept_delta: float = 0.0,
    flip: bool = False,
    blank: bool = False,
    shift: tuple[int, int] = (0, 0),
) -> None:
    """Write a synthetic dynamic-pose capture.

    ``cloud_delta``/``foliage_delta``/``hud_delta`` are excluded by the mask;
    ``kept_delta`` lands on the wall (kept region) and must fail the gate;
    ``flip`` makes the Rust scene a different composition for the mask
    disagreement preconditions.
    """
    rng = np.random.default_rng(seed)
    img = _dynamic_image()
    h, w = img.shape[:2]
    if blank:
        img = np.full_like(img, 0.02)
    if cloud_delta:
        visible_cloud = np.all(
            np.abs(img - np.array([0.92, 0.92, 0.92], np.float32)) < 1e-3, axis=2
        )
        img[visible_cloud] += np.float32(cloud_delta)
    if foliage_delta:
        leaves = np.all(
            np.abs(img - np.array([0.16, 0.44, 0.16], np.float32)) < 1e-3, axis=2
        )
        img[leaves] += np.float32(foliage_delta)
    if hud_delta:
        img[int(0.91 * h) : int(0.985 * h), int(0.30 * w) : int(0.70 * w)] += np.float32(
            hud_delta
        )
    if kept_delta:
        # Mid-height wall column: inside the wall box, away from hand/HUD/water.
        img[int(0.10 * h) : int(0.55 * h), int(0.50 * w) : int(0.95 * w)] += np.float32(
            kept_delta
        )
    if flip:
        img = img[::-1, :, :]
    img = img + _scene_texture(w, h)
    if noise:
        img = img + rng.normal(0.0, noise, img.shape).astype(np.float32)
    img = np.clip(img, 0.0, 1.0)
    if shift != (0, 0):
        img = np.roll(np.roll(img, int(shift[1]), 0), int(shift[0]), 1)
    Image.fromarray((img * 255.0 + 0.5).astype(np.uint8), "RGB").save(path)


def _mask_series(last: float) -> str:
    return "100=0.500 120=0.500 140=%.3f" % last


def _radiance_text(mean_raw: float) -> str:
    return (
        "rt-radiance slot=2 160x90 meanRaw=%.4f meanDen=%.4f maxRaw=1.000 maxDen=1.000 | "
        "ratio(means)=0.950 mean(den/raw)=0.950 within5%%=50.0%% coverage=22.0%% -> "
        "denoiser preserves radiance scale" % (mean_raw, mean_raw * 0.95)
    )


def _row(
    *,
    side: str,
    tag: str,
    index: int,
    scenario_id: str,
    png: Path,
    radiance_raw: float,
    mask_last: float,
    tris: int,
) -> dict:
    return {
        "schema": "harness/1",
        "mode": "matrix",
        "runTag": tag,
        "instance": 1,
        "index": index,
        "id": scenario_id,
        "timestamp": "2026-12-14T00:00:00Z",
        "fps": 119.5,
        "fpsValid": True,
        "camPose": "20.17,70.24,-381.82",
        "poseRequested": "20.17,68.62,-381.82",
        "worldTime": 9000,
        "sunDeg": 34.599,
        "warmupFrames": 600,
        "sampleCount": 3,
        "maskRaw": _mask_series(mask_last),
        "maskHand": _mask_series(mask_last),
        "maskResolved": _mask_series(mask_last),
        "radiance": _radiance_text(radiance_raw),
        "rt": f"sections=900 built=901 tris={tris} tlas=yes",
        "built": 901,
        "effectiveConfig": dict(CFG),
        "build": {
            "dllSha256": _dll_sha(side),
            "jarName": "DirectXmod-test.jar",
            "jarSha256": JAR_SHA,
            "adapter": "AMD Radeon RX 9070 XT",
            "java": "25.0.5.1",
        },
        "capture": {"png": str(png), "ok": True},
        "warnings": [],
    }


def _write_options(path: Path, max_fps: int = 120) -> None:
    path.write_text(
        "\n".join(
            [
                "enableVsync:true",
                "guiScale:0",
                "maxFps:%d" % max_fps,
                "inactivityFpsLimit:\"afk\"",
                "pauseOnLostFocus:false",
                "overrideWidth:160",
                "overrideHeight:90",
            ]
        )
        + "\n",
        encoding="utf-8",
    )


def fourier_shift(image: np.ndarray, dx: float, dy: float) -> np.ndarray:
    """Circular sub-pixel translation via a Fourier phase ramp (test helper)."""
    height, width = image.shape[:2]
    fx = np.fft.fftfreq(width)[None, :]
    fy = np.fft.fftfreq(height)[:, None]
    ramp = np.exp(-2j * np.pi * (fx * dx + fy * dy))
    spectrum = np.fft.fft2(image)
    shifted = np.fft.ifft2(spectrum * (ramp[..., None] if image.ndim == 3 else ramp))
    return np.real(shifted).astype(np.float32)


def write_side(
    tmp: Path,
    side: str,
    *,
    launches: int = 3,
    noise: float = 0.0006,
    wall_delta: float = 0.0,
    tris: int = 1_000_000,
    max_fps: int = 120,
    mask_last: float = 0.100,
    diag: bool = True,
    dynamic: bool = False,
    cloud_delta: float = 0.0,
    foliage_delta: float = 0.0,
    hud_delta: float = 0.0,
    kept_delta: float = 0.0,
    flip: bool = False,
    blank: bool = False,
    shift: tuple[int, int] = (0, 0),
) -> Path:
    bench = tmp / "bench"
    bench.mkdir(parents=True, exist_ok=True)
    options = tmp / f"options-{side}.txt"
    _write_options(options, max_fps=max_fps)
    diag_path = tmp / f"diag-{side}.log"
    if diag:
        diag_path.write_text(
            "[2026-12-14 00:00:00] [dx12-hdr] surface created: fmt=28 hdr=0 "
            "(SDR R8G8B8A8); hdr=0 (SDR swapchain)\n",
            encoding="utf-8",
        )
    elif diag_path.exists():
        diag_path.unlink()

    if dynamic:
        # Three launches of the one-scenario dynamic pose: the strict A/A mode.
        scenario = REPO / "bench" / "scenarios" / "parity-dynamic.json"
        tags = [f"{side}-dyn-r{i + 1}" for i in range(launches)]
        ids_per_launch = ["parity-view-09000"]
    elif launches > 1:
        scenario = REPO / "bench" / "scenarios" / "parity-static.json"
        tags = [f"{side}-aa-r{i + 1}" for i in range(launches)]
        ids_per_launch = ["parity-wall-09000"]
    else:
        scenario = REPO / "bench" / "scenarios" / "parity-aa-static.json"
        tags = [f"{side}-aa"]
        ids_per_launch = ["parity-wall-09000-r1", "parity-wall-09000-r2", "parity-wall-09000-r3"]

    for launch_index, tag in enumerate(tags):
        rows = []
        for row_index, scenario_id in enumerate(ids_per_launch):
            png = bench / f"matrix-{tag}-{scenario_id}.png"
            seed = (
                1000
                + launch_index * 100
                + row_index * 10
                + (0 if side == "cpp" else 1)
            )
            if dynamic:
                rust_only = side == "rust"
                _write_dynamic_png(
                    png,
                    seed=seed,
                    noise=noise,
                    side=side,
                    cloud_delta=cloud_delta if rust_only else 0.0,
                    foliage_delta=foliage_delta if rust_only else 0.0,
                    hud_delta=hud_delta if rust_only else 0.0,
                    kept_delta=kept_delta if rust_only else 0.0,
                    flip=flip and rust_only,
                    blank=blank,
                    shift=shift,
                )
            else:
                _write_png(png, seed=seed, noise=noise,
                           wall_delta=wall_delta if side == "rust" else 0.0,
                           shift=shift)
            rows.append(
                _row(
                    side=side,
                    tag=tag,
                    index=row_index,
                    scenario_id=scenario_id,
                    png=png,
                    radiance_raw=0.100 + 0.010 * launch_index + 0.001 * row_index,
                    mask_last=mask_last,
                    tris=tris,
                )
            )
        (bench / f"matrix-{tag}.jsonl").write_text(
            "".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8"
        )
        (bench / f"matrix-{tag}.done").write_text(
            json.dumps({"rows": len(rows), "scenarios": len(rows), "ok": True}),
            encoding="utf-8",
        )

    manifest = tmp / f"{side}.manifest.json"
    tag = f"{side}-dyn" if dynamic else f"{side}-aa"
    argv = [
        "capture", "--side", side, "--tag", tag,
        "--launches", str(launches), "--scenario", str(scenario),
        "--no-launch", "--bench-dir", str(bench),
        "--options", str(options), "--diag-log", str(diag_path),
        "--out", str(manifest),
    ]
    with contextlib.redirect_stdout(io.StringIO()):
        rc = parity_repro.main(argv)
    if rc != 0:
        raise AssertionError(f"capture for {side} returned {rc}")
    return manifest


def run_report(
    tmp: Path,
    cpp: Path,
    rust: Path,
    extra: list[str] | None = None,
    gate: str = "static",
) -> tuple[int, dict]:
    out = tmp / "out"
    argv = [
        "report", "--cpp", str(cpp), "--rust", str(rust),
        "--gate", gate, "--out-dir", str(out),
    ] + (extra or [])
    with contextlib.redirect_stdout(io.StringIO()):
        rc = parity_repro.main(argv)
    report = json.loads((out / "parity-repro-report.json").read_text(encoding="utf-8"))
    return rc, report


class ParityReproTests(unittest.TestCase):
    def test_scenario_files(self) -> None:
        for name in ("parity-aa-static.json", "parity-aa-dynamic.json"):
            data = json.loads((REPO / "bench" / "scenarios" / name).read_text(encoding="utf-8"))
            self.assertEqual(len(data["scenarios"]), 3, name)
            self.assertEqual(len({s["id"] for s in data["scenarios"]}), 3, name)

    def test_gate_registry_thresholds_pinned(self) -> None:
        """Adding dynamic-masked must not move any existing gate threshold."""
        self.assertEqual(
            parity_repro.GATES["static"]["checks"],
            [
                {"roi": "wall", "metric": "psnr", "op": ">=", "value": 50.0},
                {"roi": "wall", "metric": "mae", "op": "<=", "value": 0.0020},
            ],
        )
        self.assertEqual(parity_repro.GATES["static"]["min_aa_psnr"], 55.0)
        self.assertEqual(
            [(c["roi"], c["metric"], c["value"]) for c in parity_repro.GATES["core-frozen"]["checks"]],
            [("whole", "psnr", 47.0), ("wall", "psnr", 55.0), ("whole", "pct_gt_005", 0.5)],
        )
        self.assertEqual(
            [(c["roi"], c["metric"], c["value"]) for c in parity_repro.GATES["full-sdr"]["checks"]],
            [
                ("whole", "psnr", 49.5), ("wall", "psnr", 49.0),
                ("wall", "mae", 0.0020), ("wall", "pct_gt_005", 0.05),
            ],
        )
        self.assertEqual(
            [(c["roi"], c["metric"], c["value"]) for c in parity_repro.GATES["full-hdr"]["checks"]],
            [("whole", "psnr", 49.0), ("wall", "psnr", 48.5), ("wall", "mae", 0.0019)],
        )
        self.assertEqual(parity_repro.GATES["dynamic"]["kind"], "informational")
        self.assertEqual(parity_repro.GATES["dynamic"]["checks"], [])
        self.assertEqual(
            [(c["roi"], c["metric"], c["value"]) for c in parity_repro.GATES["dynamic-masked"]["checks"]],
            [("masked", "psnr", 41.5), ("masked", "mae", 0.0028), ("masked", "pct_gt_005", 0.8)],
        )
        self.assertEqual(parity_repro.GATES["dynamic-masked"]["min_aa_psnr"], 47.0)
        self.assertTrue(parity_repro.GATES["dynamic-masked"]["masked"])

    def test_registration_threshold_pinned(self) -> None:
        """The registration threshold is a documented constant, not a tunable."""
        self.assertEqual(parity_repro.REGISTRATION_METHOD, "phase-correlation-median-tile/1")
        self.assertEqual(parity_repro.REGISTRATION_TILE_GRID, 3)
        self.assertEqual(parity_repro.REGISTRATION_MAX_MEDIAN_TILE_PX, 1.0)

    def test_registration_detects_shift_and_records_tiles(self) -> None:
        """Unit: the estimator measures a known sub-pixel shift and records 9 tiles."""
        rng = np.random.default_rng(11)
        frame = rng.random((90, 160)).astype(np.float32)
        same = parity_repro.registration(frame, frame.copy())
        self.assertTrue(same["registered"])
        self.assertLess(same["median_shift_px"], 0.1)
        self.assertEqual(len(same["tiles"]), 9)
        self.assertEqual(same["tile_grid"], [3, 3])
        self.assertEqual(same["threshold_px"], parity_repro.REGISTRATION_MAX_MEDIAN_TILE_PX)
        for tile in same["tiles"]:
            self.assertEqual(set(tile), {"row", "col", "dx", "dy", "magnitude"})

        # A 3 px, -2 px displacement must be detected as an unregistered pair
        # (the reported shift is the vector that would move the second frame
        # back onto the first, so only the magnitude is fixed).
        expected = (3.0**2 + 2.0**2) ** 0.5
        moved = parity_repro.registration(
            frame, np.roll(np.roll(frame, -2, 0), 3, 1)
        )
        self.assertFalse(moved["registered"])
        self.assertAlmostEqual(moved["median_shift_px"], expected, delta=0.25)
        self.assertGreaterEqual(moved["max_shift_px"], moved["median_shift_px"])
        self.assertIsNotNone(moved["max_tile"])

        # The estimator resolves a genuine sub-pixel displacement and the 1.0 px
        # gate boundary is where it is documented to be: 0.4 px passes, 2 px
        # does not. (The parabolic peak is a magnitude estimate, not a
        # calibrated sub-pixel displacement meter; only the gate constant is
        # pinned here.)
        small = parity_repro.registration(frame, fourier_shift(frame, 0.4, 0.3))
        self.assertTrue(small["registered"])
        self.assertGreater(small["median_shift_px"], 0.1)
        self.assertLess(small["median_shift_px"], 1.0)
        over = parity_repro.registration(frame, np.roll(frame, 2, 1))
        self.assertFalse(over["registered"])
        self.assertGreater(over["median_shift_px"], 1.0)

        # The gate fails closed on a frame too small to tile.
        tiny = parity_repro.registration(np.zeros((6, 6), np.float32), np.zeros((6, 6), np.float32))
        self.assertFalse(tiny["applicable"])
        self.assertFalse(tiny["registered"])

    def test_registration_matrix_records_every_pair(self) -> None:
        """Report: every same-side and cross-side pair is registered and recorded."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0018)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 0, report["reasons"])
            reg = report["registration"]
            self.assertTrue(reg["ok"])
            self.assertTrue(reg["accepted"])
            self.assertEqual(reg["threshold_px"], 1.0)
            self.assertEqual(reg["tile_grid"], [3, 3])
            self.assertEqual(
                reg["counts"],
                {"same_side_cpp": 3, "same_side_rust": 3, "cross_side": 9},
            )
            self.assertEqual(len(reg["pairs"]), 15)
            self.assertEqual(reg["misregistered_count"], 0)
            self.assertFalse(reg["waiver"]["allowed"])
            for pair in reg["pairs"]:
                self.assertEqual(len(pair["tiles"]), 9)
                self.assertLess(pair["median_shift_px"], 0.5)
                for tile in pair["tiles"]:
                    magnitude = (tile["dx"] ** 2 + tile["dy"] ** 2) ** 0.5
                    self.assertAlmostEqual(tile["magnitude"], magnitude, delta=1e-3)
            check = next(
                c for c in report["preconditions"]["checks"] if c["name"] == "registration"
            )
            self.assertTrue(check["ok"])
            self.assertIn("15 pairs registered", check["detail"])
            md = (tmp / "out" / "parity-repro-report.md").read_text(encoding="utf-8")
            self.assertIn("Registration (phase-correlation median tile shift)", md)
            self.assertIn("15 pairs registered", md)

    def test_dynamic_masked_misregistration_is_inconclusive(self) -> None:
        """A shifted masked pair can never pass or fail the dynamic-masked gate."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(tmp, "rust", dynamic=True, shift=(5, 2))
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertEqual(report["verdict"], "inconclusive")
            reg = report["registration"]
            self.assertFalse(reg["ok"])
            self.assertGreater(reg["misregistered_count"], 0)
            same = [p for p in reg["pairs"] if p["kind"] == "same-side"]
            cross = [p for p in reg["pairs"] if p["kind"] == "cross-side"]
            self.assertTrue(all(p["registered"] for p in same))
            self.assertTrue(all(not p["registered"] for p in cross))
            expected = (5.0**2 + 2.0**2) ** 0.5
            for pair in cross:
                self.assertAlmostEqual(pair["median_shift_px"], expected, delta=0.6)
            check = next(
                c for c in report["preconditions"]["checks"] if c["name"] == "registration"
            )
            self.assertFalse(check["ok"])
            self.assertIn("registration", " ".join(report["reasons"]))
            md = (tmp / "out" / "parity-repro-report.md").read_text(encoding="utf-8")
            self.assertIn("Misregistered pair tile shifts", md)

    def test_registration_waiver_needs_reason_and_is_recorded(self) -> None:
        """--allow-registration-shift is explicit, reason-bearing and never silent."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", shift=(5, 2))
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 3, report["reasons"])
            self.assertEqual(report["verdict"], "inconclusive")
            self.assertFalse(report["registration"]["ok"])
            self.assertFalse(report["registration"]["waiver"]["allowed"])

            err = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                rc_empty = parity_repro.main(
                    [
                        "report", "--cpp", str(cpp), "--rust", str(rust),
                        "--gate", "static",
                        "--allow-registration-shift", "   ",
                        "--out-dir", str(tmp / "waiver-reject"),
                    ]
                )
            self.assertEqual(rc_empty, 4)
            self.assertIn("non-empty reason", err.getvalue())

            reason = (
                "synthetic camera offset: the rust capture is deliberately shifted "
                "5,2 px for this test"
            )
            rc2, report2 = run_report(
                tmp, cpp, rust, extra=["--allow-registration-shift", reason]
            )
            self.assertIn(report2["verdict"], ("pass", "fail"), report2["reasons"])
            reg = report2["registration"]
            self.assertTrue(reg["ok"])
            self.assertTrue(reg["accepted"])
            self.assertTrue(reg["waiver"]["used"])
            self.assertEqual(reg["waiver"]["reason"], reason)
            check = next(
                c for c in report2["preconditions"]["checks"] if c["name"] == "registration"
            )
            self.assertTrue(check["ok"])
            self.assertIn("WAIVED", check["detail"])
            self.assertIn(reason, check["detail"])
            md = (tmp / "out" / "parity-repro-report.md").read_text(encoding="utf-8")
            self.assertIn("Waived", md)
            self.assertIn(reason, md)

    def test_pass_across_launches(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0018)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 0, report["reasons"])
            self.assertEqual(report["verdict"], "pass")
            self.assertEqual(report["cross_kind"], "C++/Rust")
            self.assertTrue(report["preconditions"]["ok"])
            self.assertGreaterEqual(report["aa"]["floor"]["wall"]["psnr"], 55.0)
            self.assertEqual(report["cross"]["valid_pairs"], 9)
            self.assertTrue(report["inputs"]["cpp_manifest"]["sha256"])
            self.assertEqual(report["sides"]["cpp"]["state"]["max_fps"], 120)
            self.assertIs(report["sides"]["cpp"]["state"]["vsync"], True)
            self.assertIs(report["sides"]["cpp"]["state"]["hdr_output_active"], False)
            self.assertEqual(report["sides"]["cpp"]["state"]["hdr_requested"], "0")
            self.assertGreaterEqual(len(report["sides"]["cpp"]["config"]), len(CFG))

            # 3 captures per side, never a single capture.
            self.assertEqual(len(report["sides"]["cpp"]["captures"]), 3)
            self.assertEqual(len(report["sides"]["rust"]["captures"]), 3)

            # Rows carry [0.10, 0.11, 0.12] meanRaw; the report must use the
            # 3-sample mean (0.11), not the last JSON sample (0.12).
            rad = report["statistics"]["radiance"]
            self.assertAlmostEqual(rad["cpp"]["meanRaw"], 0.110, places=6)
            self.assertEqual([round(v, 3) for v in rad["cpp"]["last_values"]],
                             [0.100, 0.110, 0.120])

            # Mask series are 0.5, 0.5, 0.1 per capture; the mean must be 0.3667,
            # not the last JSON sample (0.1).
            raw = report["statistics"]["mask"]["raw"]["cpp"]
            self.assertAlmostEqual(raw["mean"], (0.5 + 0.5 + 0.1) / 3.0, places=6)
            self.assertAlmostEqual(raw["last_values"][0], 0.100, places=6)
            self.assertGreater(abs(raw["mean"] - raw["last_values"][0]), 0.2)

            md = (tmp / "out" / "parity-repro-report.md").read_text(encoding="utf-8")
            self.assertIn("A/A floor", md)
            self.assertIn("3-sample means", md)
            self.assertIn("scene", md.lower())

    def test_dynamic_gate_certifies_real_delta(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.030)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic")
            self.assertEqual(rc, 0, report["reasons"])
            self.assertEqual(report["verdict"], "pass")
            self.assertEqual(report["gate_checks"], [])
            self.assertIn("outside the noise floor", " ".join(report["reasons"]))

    def test_dynamic_gate_inconclusive_within_noise(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertEqual(report["verdict"], "inconclusive")
            self.assertIn("indistinguishable", " ".join(report["reasons"]))

    def test_pass_one_launch_three_scenarios(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", launches=1)
            rust = write_side(tmp, "rust", launches=1, wall_delta=0.0018)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 0, report["reasons"])
            self.assertEqual(len(report["sides"]["cpp"]["captures"]), 3)
            self.assertEqual(
                len({c["launch_index"] for c in report["sides"]["cpp"]["captures"]}), 1
            )

    def test_scene_content_mismatch_is_inconclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0018, tris=1_500_000)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 3, report["reasons"])
            self.assertEqual(report["verdict"], "inconclusive")
            self.assertFalse(report["preconditions"]["ok"])
            text = " ".join(report["reasons"])
            self.assertIn("content", text.lower())
            self.assertIn("tris", text.lower())

    def test_state_mismatch_is_inconclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0018, max_fps=60)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 3, report["reasons"])
            self.assertIn("max_fps", " ".join(report["reasons"]))

    def test_noisy_aa_floor_is_inconclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", noise=0.020)
            rust = write_side(tmp, "rust", noise=0.020)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 3, report["reasons"])
            self.assertLess(report["aa"]["floor"]["wall"]["psnr"], 55.0)
            self.assertIn("A/A floor", " ".join(report["reasons"]))

    def test_real_regression_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.030)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 1, report["reasons"])
            self.assertEqual(report["verdict"], "fail")
            self.assertGreaterEqual(report["aa"]["floor"]["wall"]["psnr"], 55.0)

    def test_unknown_hdr_state_needs_flag(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", diag=False)
            rust = write_side(tmp, "rust", wall_delta=0.0018, diag=False)
            rc, report = run_report(tmp, cpp, rust)
            self.assertEqual(rc, 3, report["reasons"])
            self.assertIn("hdr_output_active", " ".join(report["reasons"]))
            rc2, report2 = run_report(
                tmp, cpp, rust, extra=["--allow-unknown-state"]
            )
            self.assertEqual(rc2, 0, report2["reasons"])

    def test_capture_refuses_fewer_than_three(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            # One launch, one scenario -> one capture: refuse instead of writing a
            # manifest that cannot produce an A/A floor.
            bench = tmp / "bench"
            bench.mkdir()
            options = tmp / "options.txt"
            _write_options(options)
            png = bench / "matrix-cpp-aa-parity-wall-09000.png"
            _write_png(png, seed=1, noise=0.0, wall_delta=0.0)
            row = _row(
                side="cpp", tag="cpp-aa", index=0, scenario_id="parity-wall-09000",
                png=png, radiance_raw=0.1, mask_last=0.1, tris=1_000_000,
            )
            (bench / "matrix-cpp-aa.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            argv = [
                "capture", "--side", "cpp", "--tag", "cpp-aa", "--launches", "1",
                "--scenario", str(REPO / "bench" / "scenarios" / "parity-static.json"),
                "--no-launch", "--bench-dir", str(bench), "--options", str(options),
                "--out", str(tmp / "m.json"),
            ]
            err = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                rc = parity_repro.main(argv)
            self.assertEqual(rc, 4)
            self.assertIn("at least 3", err.getvalue())

    def test_missing_capture_is_input_error(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp")
            rust = write_side(tmp, "rust", wall_delta=0.0018)
            manifest = json.loads(Path(cpp).read_text(encoding="utf-8"))
            Path(manifest["captures"][0]["png"]).unlink()
            err = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                rc = parity_repro.main(
                    ["report", "--cpp", str(cpp), "--rust", str(rust), "--gate", "static"]
                )
            self.assertEqual(rc, 4)
            self.assertIn("capture not found", err.getvalue())

    def test_mask_classifier_contract(self) -> None:
        """The classifier must reproduce the calibrated pose composition and exclusions."""
        image = _dynamic_image()
        part = parity_compare.classify_regions(image)
        self.assertEqual(part["method"], "dynamic-regions/1")
        self.assertEqual(part["halo_px"], 4)
        # Every class the gate relies on must be present in the calibrated pose.
        for name, minimum in parity_repro.MASK_CONTENT_MIN_PCT.items():
            self.assertGreaterEqual(part["areas_pct"][name], minimum, name)
        lo, hi = parity_repro.MASK_KEPT_PCT_RANGE
        self.assertGreaterEqual(part["kept_pct"], lo)
        self.assertLessEqual(part["kept_pct"], hi)
        # Cloud, foliage and HUD are excluded; the wall/hand are kept.
        cloud_pixels = part["classes"]["cloud"]
        self.assertGreater(int(cloud_pixels.sum()), 0)
        self.assertFalse(bool(part["keep"][cloud_pixels].any()))
        self.assertFalse(bool(part["keep"][part["classes"]["foliage"]].any()))
        self.assertFalse(bool(part["keep"][part["classes"]["hud"]].any()))
        wall = part["classes"]["wall"]
        self.assertGreater(int(wall.sum()), 0)
        # The cloud halo may nibble a few wall pixels at a cloud/wall silhouette,
        # but the wall is a kept region and must stay overwhelmingly gated.
        self.assertGreater(float(part["keep"][wall].mean()), 0.90)
        # The 4 px halo actually grows the exclusion beyond the cloud silhouette.
        self.assertGreater(int(part["cloud_halo"].sum()), int(cloud_pixels.sum()))
        # A classify call never touches the diff, so it is order-independent.
        flipped = parity_compare.classify_regions(_dynamic_image()[:, ::-1, :])
        self.assertNotEqual(
            [round(part["areas_pct"][n], 1) for n in parity_compare.REGION_NAMES],
            [round(flipped["areas_pct"][n], 1) for n in parity_compare.REGION_NAMES],
        )

    def test_dynamic_masked_pass_with_excluded_deltas(self) -> None:
        """A delta confined to cloud+halo/foliage/HUD must pass; whole frame is informational."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(
                tmp,
                "rust",
                dynamic=True,
                cloud_delta=0.08,
                foliage_delta=0.05,
                hud_delta=0.20,
            )
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 0, report["reasons"])
            self.assertEqual(report["verdict"], "pass")
            self.assertTrue(report["preconditions"]["ok"])
            self.assertTrue(report["mask"]["ok"])
            self.assertTrue(report["gate"]["masked"])
            self.assertIsNotNone(report["mask"])
            self.assertEqual(report["mask"]["excluded_regions"], ["cloud", "foliage", "hud"])
            self.assertGreaterEqual(report["aa"]["floor"]["masked"]["psnr"], 47.0)
            # The gated number ignores the excluded deltas...
            self.assertGreater(report["cross"]["stats"]["masked"]["psnr"]["median"], 41.5)
            # ... while the whole-frame number is much worse and is NOT gated.
            whole = report["informational"]["whole"]["psnr"]["median"]
            self.assertLess(whole, report["cross"]["stats"]["masked"]["psnr"]["median"] - 10.0)
            self.assertNotIn("whole", {c["roi"] for c in report["gate_checks"]})
            # The excluded regions stay visible in the report.
            self.assertLess(report["informational"]["regions"]["cloud"]["psnr"]["median"], 35.0)
            self.assertIn("informational (not gated)", " ".join(report["reasons"]))
            md = (tmp / "out" / "parity-repro-report.md").read_text(encoding="utf-8")
            self.assertIn("masked kept region", md)
            self.assertIn("Per-region cross-vendor result (informational)", md)
            self.assertIn("Informational (not gated)", md)

    def test_dynamic_masked_kept_regression_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(tmp, "rust", dynamic=True, kept_delta=0.03)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 1, report["reasons"])
            self.assertEqual(report["verdict"], "fail")
            failures = [c for c in report["gate_checks"] if not c["pass"]]
            self.assertTrue(failures)
            self.assertEqual({c["roi"] for c in failures}, {"masked"})

    def test_dynamic_masked_scene_content_mismatch_inconclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(tmp, "rust", dynamic=True, tris=1_500_000)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertEqual(report["verdict"], "inconclusive")
            self.assertFalse(report["preconditions"]["ok"])
            text = " ".join(report["reasons"]).lower()
            self.assertIn("content", text)
            self.assertIn("tris", text)

    def test_dynamic_masked_different_scene_inconclusive(self) -> None:
        """A different composition must fail the mask content/agreement precondition."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(tmp, "rust", dynamic=True, flip=True)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertFalse(report["mask"]["ok"])
            text = " ".join(report["reasons"]).lower()
            self.assertIn("mask", text)
            failed = [c["name"] for c in report["mask"]["checks"] if not c["ok"]]
            self.assertTrue(failed)

    def test_dynamic_masked_blank_scene_inconclusive(self) -> None:
        """A black/failed scene has no calibrated composition, so it cannot pass."""
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True, blank=True)
            rust = write_side(tmp, "rust", dynamic=True, blank=True)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertFalse(report["mask"]["ok"])
            content_failures = [
                c["name"] for c in report["mask"]["checks"]
                if not c["ok"] and c["name"].startswith("mask_content_")
            ]
            self.assertTrue(content_failures)

    def test_dynamic_masked_noisy_floor_inconclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True, noise=0.02)
            rust = write_side(tmp, "rust", dynamic=True, noise=0.02)
            rc, report = run_report(tmp, cpp, rust, gate="dynamic-masked")
            self.assertEqual(rc, 3, report["reasons"])
            self.assertLess(report["aa"]["floor"]["masked"]["psnr"], 47.0)
            self.assertIn("A/A floor", " ".join(report["reasons"]))

    def test_dynamic_masked_requires_three_captures_per_side(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp = write_side(tmp, "cpp", dynamic=True)
            rust = write_side(tmp, "rust", dynamic=True)
            # A manifest with only two captures cannot produce an A/A floor.
            manifest = json.loads(Path(cpp).read_text(encoding="utf-8"))
            manifest["captures"] = manifest["captures"][:2]
            short = tmp / "short.manifest.json"
            short.write_text(json.dumps(manifest), encoding="utf-8")
            err = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                rc = parity_repro.main(
                    ["report", "--cpp", str(short), "--rust", str(rust),
                     "--gate", "dynamic-masked"]
                )
            self.assertEqual(rc, 4)
            self.assertIn("needs >= 3", err.getvalue())

    def test_parity_compare_regions_cli(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            cpp_png = tmp / "cpp.png"
            rust_png = tmp / "rust.png"
            _write_dynamic_png(cpp_png, seed=1, noise=0.0)
            _write_dynamic_png(rust_png, seed=2, noise=0.0, cloud_delta=0.08)
            tool = TOOL_DIR / "parity_compare.py"
            proc = subprocess.run(
                [sys.executable, str(tool), "--cpp", str(cpp_png), "--rust", str(rust_png),
                 "--mode", "dynamic", "--regions", "--json",
                 "--mask-out", str(tmp / "keep.png")],
                capture_output=True, text=True, timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertIn("region_mask", data)
            self.assertIn("masked", data)
            self.assertGreater(data["whole"]["psnr"], 10.0)
            # The cloud-only delta is excluded from the masked number but visible in the region.
            self.assertGreater(data["masked"]["psnr"], data["whole"]["psnr"] + 5.0)
            self.assertLess(data["region_metrics"]["cloud"]["psnr"], 30.0)
            self.assertGreater(data["region_metrics"]["wall"]["psnr"], 40.0)
            self.assertTrue((tmp / "keep.png").is_file())
            # Without --regions the legacy output is unchanged and dynamic stays informational.
            proc2 = subprocess.run(
                [sys.executable, str(tool), "--cpp", str(cpp_png), "--rust", str(rust_png),
                 "--mode", "dynamic", "--json"],
                capture_output=True, text=True, timeout=120,
            )
            self.assertEqual(proc2.returncode, 0, proc2.stderr)
            self.assertNotIn("region_mask", json.loads(proc2.stdout))
            self.assertTrue(json.loads(proc2.stdout)["gate"]["informational"])

    def test_cli_help(self) -> None:
        for args in (["--help"], ["capture", "--help"], ["report", "--help"]):
            proc = subprocess.run(
                [sys.executable, str(TOOL), *args],
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)


@unittest.skipUnless(
    os.environ.get("PARITY_CAPTURE_CORPUS"),
    "set PARITY_CAPTURE_CORPUS=<bench dir with matrix-aa-{cpp,rust}-{1,2,3}-parity-view-09000.png> "
    "to replay the committed stable-settle capture corpus",
)
class CorpusEvidenceTests(unittest.TestCase):
    """Replay the six real 2026-12-14 captures through the masked metrics.

    The corpus is machine-local (bench artifacts are ignored), so this test is
    skipped by default. It is the regression test for the published numbers in
    docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md: the partition must keep ~79.2% of
    the frame, the masked A/A floor must be ~50.15 dB, the masked cross-vendor
    median ~42.60 dB, and clouds must still carry ~57% of the squared error.
    The manifest/capture plumbing is exercised by the synthetic tests (the
    corpus rows cannot be replayed through `capture` because the mod jar hash
    differs between the 2026-12-14 launches, which is itself a provenance
    finding recorded in PARITY-REPRO.md).
    """

    def test_real_corpus_masked_metrics(self) -> None:
        corpus = Path(os.environ["PARITY_CAPTURE_CORPUS"])
        tags = [
            ("C1", "aa-cpp-1"), ("C2", "aa-cpp-2"), ("C3", "aa-cpp-3"),
            ("R1", "aa-rust-1"), ("R2", "aa-rust-2"), ("R3", "aa-rust-3"),
        ]
        images = {}
        for tag, stem in tags:
            path = corpus / f"matrix-{stem}-parity-view-09000.png"
            self.assertTrue(path.is_file(), f"missing corpus capture {path}")
            images[tag] = parity_compare.load(path)
        partition = parity_compare.classify_regions(
            parity_compare.median_template(list(images.values()))
        )
        self.assertAlmostEqual(partition["kept_pct"], 79.23, delta=0.10)
        aa_pairs = [
            ("C1", "C2"), ("C1", "C3"), ("C2", "C3"),
            ("R1", "R2"), ("R1", "R3"), ("R2", "R3"),
        ]
        cross_pairs = [
            (c, r) for c in ("C1", "C2", "C3") for r in ("R1", "R2", "R3")
        ]
        aa = [parity_compare.region_metrics(images[a], images[b], partition) for a, b in aa_pairs]
        cross = [
            parity_compare.region_metrics(images[a], images[b], partition)
            for a, b in cross_pairs
        ]
        self.assertAlmostEqual(min(m["masked"]["psnr"] for m in aa), 50.15, delta=0.05)
        cross_psnr = sorted(m["masked"]["psnr"] for m in cross)
        self.assertAlmostEqual(cross_psnr[4], 42.60, delta=0.05)
        self.assertAlmostEqual(cross_psnr[0], 42.38, delta=0.05)
        self.assertAlmostEqual(cross_psnr[-1], 42.89, delta=0.05)
        cloud_share = sorted(m["regions"]["cloud"]["sse_share_pct"] for m in cross)
        self.assertAlmostEqual(cloud_share[4], 57.0, delta=1.0)
        cloud_psnr = sorted(m["regions"]["cloud"]["psnr"] for m in cross)
        self.assertAlmostEqual(cloud_psnr[4], 25.51, delta=0.30)
        wall_psnr = sorted(m["regions"]["wall"]["psnr"] for m in cross)
        self.assertAlmostEqual(wall_psnr[4], 53.25, delta=0.30)
        # Whole-frame stays ~36.4 dB: the mask is doing the scoping, not the gate.
        whole = sorted(m["whole"]["psnr"] for m in cross)
        self.assertAlmostEqual(whole[4], 36.44, delta=0.10)

    def test_real_corpus_registration(self) -> None:
        """The six committed captures are registered; the known-bad one is caught."""
        corpus = Path(os.environ["PARITY_CAPTURE_CORPUS"])
        stems = [
            "aa-cpp-1", "aa-cpp-2", "aa-cpp-3",
            "aa-rust-1", "aa-rust-2", "aa-rust-3",
        ]
        images = []
        for stem in stems:
            path = corpus / f"matrix-{stem}-parity-view-09000.png"
            self.assertTrue(path.is_file(), f"missing corpus capture {path}")
            images.append(parity_compare.load(path))
        worst = 0.0
        for i in range(len(images)):
            for j in range(i + 1, len(images)):
                result = parity_repro.registration(images[i], images[j])
                self.assertTrue(
                    result["registered"],
                    f"{stems[i]} x {stems[j]}: median {result['median_shift_px']:.3f} px",
                )
                self.assertEqual(len(result["tiles"]), 9)
                worst = max(worst, result["median_shift_px"])
        # Published calibration for this corpus: every pair <= 0.06 px median.
        self.assertLess(worst, 0.10, f"worst A/A median {worst:.3f} px")

        # The 2026-12-14 evidence defect: matrix-attr-nrc-cpp reports the
        # canonical camPose but is displaced ~7.62 px. The precondition must
        # catch it when the capture is present next to the corpus.
        bad = corpus / "matrix-attr-nrc-cpp-parity-view-09000.png"
        if bad.is_file():
            defect = parity_repro.registration(
                parity_compare.load(corpus / "matrix-aa-cpp-1-parity-view-09000.png"),
                parity_compare.load(bad),
            )
            self.assertFalse(defect["registered"])
            self.assertGreater(defect["median_shift_px"], 3.0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
