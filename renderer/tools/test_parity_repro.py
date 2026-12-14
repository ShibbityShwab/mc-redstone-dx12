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


def _write_png(path: Path, seed: int, noise: float, wall_delta: float) -> None:
    rng = np.random.default_rng(seed)
    img = _base_image()
    h, w = img.shape[:2]
    if wall_delta:
        x0 = int(w * 0.47)
        y1 = int(h * 0.70)
        img[:y1, x0:, :] = img[:y1, x0:, :] + np.float32(wall_delta)
    if noise:
        img = img + rng.normal(0.0, noise, img.shape).astype(np.float32)
    img = np.clip(img, 0.0, 1.0)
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

    if launches > 1:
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
            _write_png(png, seed=seed, noise=noise,
                       wall_delta=wall_delta if side == "rust" else 0.0)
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
    argv = [
        "capture", "--side", side, "--tag", f"{side}-aa",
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

    def test_cli_help(self) -> None:
        for args in (["--help"], ["capture", "--help"], ["report", "--help"]):
            proc = subprocess.run(
                [sys.executable, str(TOOL), *args],
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
