"""Offline tests for the REDSTONE SHOWCASE regression gate.

No client, GPU, PowerShell harness or network is touched. PNG fixtures are
generated in temporary directories with stdlib zlib; the committed baseline
evidence is only read.
"""
from __future__ import annotations

import copy
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from eval import showcase_gate  # noqa: E402
from eval.lib import suites  # noqa: E402


GATE = REPO_ROOT / "eval" / "showcase_gate.py"
BASELINE = REPO_ROOT / "docs" / "evidence" / "showcase-baseline-20261221"
ENVELOPE = BASELINE / showcase_gate.ENVELOPE_FILENAME
SUITE = REPO_ROOT / "eval" / "suites" / "showcase-regression.json"
SCENES = showcase_gate.SCENES


# ---------------------------------------------------------------------------
# Fixture helpers
# ---------------------------------------------------------------------------


def _chunk(tag: bytes, data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)


def png_from_raw(width: int, height: int, raw: bytes, color_type: int = 2) -> bytes:
    ihdr = struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", ihdr)
        + _chunk(b"IDAT", zlib.compress(raw, 6))
        + _chunk(b"IEND", b"")
    )


def solid_png_bytes(width: int, height: int, color: tuple[int, int, int] = (128, 128, 128)) -> bytes:
    row = b"\x00" + bytes(color) * width
    return png_from_raw(width, height, row * height, 2)


def _paeth(a: int, b: int, c: int) -> int:
    pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def encode_filtered_png(
    width: int,
    height: int,
    rows: list[bytes],
    filter_types: list[int],
    color_type: int = 2,
) -> bytes:
    """Encode rows with the requested PNG row filters (tests the decoder)."""
    bpp = 3 if color_type == 2 else 4
    stride = width * bpp
    out = bytearray()
    prev = bytes(stride)
    for y in range(height):
        row = rows[y]
        assert len(row) == stride
        filter_type = filter_types[y % len(filter_types)]
        filtered = bytearray(stride)
        for i in range(stride):
            left = row[i - bpp] if i >= bpp else 0
            up = prev[i]
            up_left = prev[i - bpp] if i >= bpp else 0
            if filter_type == 0:
                predictor = 0
            elif filter_type == 1:
                predictor = left
            elif filter_type == 2:
                predictor = up
            elif filter_type == 3:
                predictor = (left + up) // 2
            elif filter_type == 4:
                predictor = _paeth(left, up, up_left)
            else:
                raise ValueError(filter_type)
            filtered[i] = (row[i] - predictor) & 0xFF
        out.append(filter_type)
        out.extend(filtered)
        prev = row
    return png_from_raw(width, height, bytes(out), color_type)


def read_base_rows() -> dict[str, list[dict]]:
    rows: dict[str, list[dict]] = {}
    for scene in SCENES:
        path = BASELINE / f"showcase-perf-{scene}.jsonl"
        rows[scene] = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    return rows


def clone_base_rows() -> dict[str, list[dict]]:
    return copy.deepcopy(read_base_rows())


def read_rows(path: Path) -> list[dict]:
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def write_rows(path: Path, rows: list[dict]) -> None:
    path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")


def png_name(scene: str, shot: str, kind: str = "perf") -> str:
    return f"matrix-showcase-{kind}-{scene}-{shot}.png"


def write_current_tree(directory: Path, rows_by_scene: dict[str, list[dict]], kind: str = "perf") -> None:
    """Write a complete, nominally passing capture directory for one row kind."""
    directory.mkdir(parents=True, exist_ok=True)
    for scene in SCENES:
        rows = rows_by_scene[scene]
        for row in rows:
            shot = row["id"]
            name = png_name(scene, shot, kind)
            if kind == "quality":
                row["mode"] = "parallel"
                row["runTag"] = f"showcase-quality-{scene}"
                row["fps"] = None
                row["fpsValid"] = False
            row["capture"] = {"png": name, "ok": True}
            (directory / name).write_bytes(solid_png_bytes(2560, 1440, (128, 128, 128)))
        file_name = (
            f"showcase-perf-{scene}.jsonl"
            if kind == "baseline"
            else f"matrix-showcase-{kind}-{scene}.jsonl"
        )
        write_rows(directory / file_name, rows)


class ShowcaseGateTestCase(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._good_tmp = tempfile.TemporaryDirectory(prefix="showcase-gate-good-")
        cls.good = Path(cls._good_tmp.name) / "bench"
        write_current_tree(cls.good, clone_base_rows(), "perf")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._good_tmp.cleanup()

    # ---- helpers ---------------------------------------------------------

    def fresh_current(self, kind: str = "perf") -> Path:
        tmp = tempfile.TemporaryDirectory(prefix="showcase-gate-test-")
        self.addCleanup(tmp.cleanup)
        target = Path(tmp.name) / "bench"
        if kind == "perf":
            shutil.copytree(self.good, target)
        else:
            write_current_tree(target, clone_base_rows(), kind)
        return target

    def run_gate(self, *args: object, timeout: int = 240) -> tuple[subprocess.CompletedProcess, dict | None]:
        env = dict(os.environ)
        env["PYTHONUTF8"] = "1"
        proc = subprocess.run(
            [sys.executable, str(GATE), *[str(a) for a in args]],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        payload = None
        if proc.stdout.strip():
            try:
                payload = json.loads(proc.stdout)
            except ValueError:
                payload = None
        return proc, payload

    def mutate_row(self, current: Path, scene: str, shot: str, mutator, kind: str = "perf") -> None:
        path = current / f"matrix-showcase-{kind}-{scene}.jsonl"
        rows = read_rows(path)
        changed = False
        for row in rows:
            if row["id"] == shot:
                mutator(row)
                changed = True
        self.assertTrue(changed, f"shot {shot!r} not found in {path.name}")
        write_rows(path, rows)

    def assert_regression(
        self,
        proc: subprocess.CompletedProcess,
        data: dict | None,
        code: str,
        scene: str | None = None,
        shot: str | None = None,
    ) -> list[dict]:
        self.assertEqual(proc.returncode, 1, f"stderr={proc.stderr!r} stdout={proc.stdout[:500]!r}")
        self.assertIsNotNone(data, f"stdout was not JSON: {proc.stdout[:500]!r}")
        self.assertFalse(data["ok"])
        self.assertEqual(data["verdict"], "fail")
        matches = [
            failure
            for failure in data["failures"]
            if failure["code"] == code
            and (scene is None or failure.get("scene") == scene)
            and (shot is None or failure.get("shot") == shot)
        ]
        self.assertTrue(
            matches,
            f"no failure {code!r} for {scene}/{shot}; got "
            f"{[(f['code'], f.get('scene'), f.get('shot')) for f in data['failures']]}",
        )
        return matches

    # ---- baseline self-check --------------------------------------------

    def test_real_baseline_passes_against_itself(self) -> None:
        proc, data = self.run_gate("--current", BASELINE, "--json")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIsNotNone(data)
        self.assertTrue(data["ok"])
        self.assertEqual(data["verdict"], "pass")
        self.assertEqual(data["rowsKind"], "baseline")
        self.assertIsNone(data["tagPrefix"])
        self.assertEqual(data["failures"], [])
        summary = data["summary"]
        self.assertEqual(summary["expectedShots"], 29)
        self.assertEqual(summary["expectedByScene"], {"atrium": 5, "forge": 5, "horde": 5, "foundry": 5, "cavern": 5, "vista": 4})
        self.assertEqual(summary["checkedShots"], 29)
        self.assertEqual(summary["uniqueRows"], 29)
        self.assertEqual(summary["failures"], 0)
        self.assertGreater(summary["checksEvaluated"], 100)
        self.assertEqual(len(data["selection"]), 6)
        for record in data["selection"]:
            self.assertEqual(record["file"], f"showcase-perf-{record['scene']}.jsonl")
            self.assertEqual(record["candidates"], [record["file"]])
        for scene in SCENES:
            info = data["scenes"][scene]
            self.assertTrue(info["ok"], scene)
            self.assertEqual(info["checkedShots"], showcase_gate.EXPECTED_COUNTS[scene])
            self.assertAlmostEqual(info["fps"]["currentMean"], info["fps"]["baselineMean"], places=6)
            shots = info["shots"]
            png_sources = [s for s in shots if s["capture"]["source"] == "png"]
            envelope_sources = [s for s in shots if s["capture"]["source"] == "baseline-envelope"]
            # Six committed hero frames resolve to physical PNGs; the other 23
            # baseline captures are pinned by the committed image envelope.
            expected_heroes = sum(
                1 for (hero_scene, _shot) in showcase_gate.BASELINE_HERO_ALIASES if hero_scene == scene
            )
            self.assertEqual(len(png_sources), expected_heroes, scene)
            self.assertEqual(len(envelope_sources), len(shots) - expected_heroes, scene)
        all_shots = [s for scene in SCENES for s in data["scenes"][scene]["shots"]]
        self.assertEqual(sum(1 for s in all_shots if s["capture"]["source"] == "png"), 6)
        self.assertEqual(sum(1 for s in all_shots if s["capture"]["source"] == "baseline-envelope"), 23)
        horde = data["scenes"]["horde"]
        self.assertAlmostEqual(horde["maskRaw"]["currentMin"], 0.836, places=6)
        self.assertAlmostEqual(horde["maskResolved"]["currentMin"], 0.835, places=6)
        self.assertAlmostEqual(horde["maskRaw"]["floorMin"], 0.816, places=6)
        self.assertAlmostEqual(horde["maskResolved"]["floorMin"], 0.815, places=6)
        atrium = data["scenes"]["atrium"]
        self.assertAlmostEqual(atrium["maskResolved"]["floorMin"], 0.985, places=6)
        self.assertAlmostEqual(atrium["maskRaw"]["floorMin"], 0.99, places=6)

    def test_human_summary_is_printed_without_json(self) -> None:
        proc, _ = self.run_gate("--current", BASELINE)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("showcase regression gate: PASS", proc.stdout)
        self.assertIn("29/29 expected", proc.stdout)
        for scene in SCENES:
            self.assertIn(f"  {scene:<8}", proc.stdout)
        self.assertIn("0.836", proc.stdout)
        self.assertEqual(proc.stderr, "")

    # ---- row-set validation ---------------------------------------------

    def test_missing_row_count_is_a_regression(self) -> None:
        current = self.fresh_current()
        path = current / "matrix-showcase-perf-atrium.jsonl"
        rows = read_rows(path)
        removed = rows.pop()
        write_rows(path, rows)
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(proc, data, "row_count", "atrium")
        self.assertEqual(matches[0]["expected"], 5)
        self.assertEqual(matches[0]["actual"], 4)
        self.assert_regression(proc, data, "missing_shot", "atrium", removed["id"])
        self.assertEqual(data["summary"]["uniqueRows"], 28)
        self.assertEqual(data["summary"]["checkedShots"], 28)
        self.assertEqual(data["summary"]["failures"], len(data["failures"]))
        self.assertIn("row_count_total", {f["code"] for f in data["failures"]})

    def test_duplicate_shot_row_is_a_regression(self) -> None:
        current = self.fresh_current()
        path = current / "matrix-showcase-perf-atrium.jsonl"
        rows = read_rows(path)
        rows.append(copy.deepcopy(rows[0]))
        write_rows(path, rows)
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "row_count", "atrium")
        self.assert_regression(proc, data, "duplicate_shot", "atrium", rows[0]["id"])

    def test_unexpected_shot_id_is_a_regression(self) -> None:
        current = self.fresh_current()
        path = current / "matrix-showcase-perf-atrium.jsonl"
        rows = read_rows(path)
        original = rows[0]["id"]
        rows[0]["id"] = "atrium-not-a-baseline-shot"
        write_rows(path, rows)
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "unexpected_shot", "atrium", "atrium-not-a-baseline-shot")
        self.assert_regression(proc, data, "missing_shot", "atrium", original)

    def test_missing_scene_row_file_is_a_regression(self) -> None:
        current = self.fresh_current()
        (current / "matrix-showcase-perf-vista.jsonl").unlink()
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(proc, data, "row_file_missing", "vista")
        self.assertIn("matrix-showcase-perf-vista*.jsonl", matches[0]["message"])
        self.assertEqual(data["summary"]["uniqueRows"], 25)

    # ---- warnings / capture checks --------------------------------------

    def test_unexpected_warning_is_a_regression(self) -> None:
        current = self.fresh_current()

        def add_warning(row: dict) -> None:
            row["warnings"] = ["settle timeout after 4000ms"]

        self.mutate_row(current, "atrium", "atrium-hero-colonnade", add_warning)
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(
            proc, data, "unexpected_warning", "atrium", "atrium-hero-colonnade"
        )
        self.assertEqual(matches[0]["actual"], ["settle timeout after 4000ms"])

    def test_capture_ok_false_is_a_regression(self) -> None:
        current = self.fresh_current()
        self.mutate_row(
            current, "forge", "forge-hero-lava", lambda row: row["capture"].__setitem__("ok", False)
        )
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "capture_failed", "forge", "forge-hero-lava")
        self.assertFalse(data["scenes"]["forge"]["ok"])

    def test_missing_capture_png_is_a_regression(self) -> None:
        current = self.fresh_current()
        (current / "matrix-showcase-perf-atrium-atrium-hero-colonnade.png").unlink()
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "capture_missing", "atrium", "atrium-hero-colonnade")

    def test_invalid_png_is_a_regression(self) -> None:
        current = self.fresh_current()
        (current / "matrix-showcase-perf-atrium-atrium-hero-colonnade.png").write_bytes(b"not a png")
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "png_invalid", "atrium", "atrium-hero-colonnade")

    def test_wrong_png_dimensions_are_a_regression(self) -> None:
        current = self.fresh_current()
        (current / "matrix-showcase-perf-forge-forge-hero-lava.png").write_bytes(
            solid_png_bytes(1280, 720, (128, 128, 128))
        )
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(proc, data, "png_dimensions", "forge", "forge-hero-lava")
        self.assertEqual(matches[0]["actual"], {"width": 1280, "height": 720})
        self.assertEqual(matches[0]["expected"], {"width": 2560, "height": 1440})

    # ---- fps floors / config overrides ----------------------------------

    def test_fps_below_floor_is_a_regression(self) -> None:
        current = self.fresh_current()
        self.mutate_row(current, "atrium", "atrium-hero-colonnade", lambda row: row.__setitem__("fps", 41.0))
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(
            proc, data, "fps_below_floor", "atrium", "atrium-hero-colonnade"
        )
        failure = matches[0]
        self.assertAlmostEqual(failure["actual"], 41.0, places=6)
        self.assertAlmostEqual(failure["baseline"], 52.271339, places=5)
        self.assertAlmostEqual(failure["floor"], 52.271339 * 0.8, places=4)
        self.assertEqual(failure["ratio"], 0.8)

    def test_config_can_lower_the_fps_floor(self) -> None:
        current = self.fresh_current()
        self.mutate_row(current, "atrium", "atrium-hero-colonnade", lambda row: row.__setitem__("fps", 41.0))
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "thresholds.json"
            config.write_text(json.dumps({"fpsFloorRatio": 0.75}), encoding="utf-8")
            proc, data = self.run_gate("--current", current, "--config", config, "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1000]}")
        self.assertTrue(data["ok"])
        self.assertEqual(data["thresholds"]["fpsFloorRatio"], 0.75)
        # Scene-specific masks from the defaults survive the override.
        self.assertEqual(data["thresholds"]["sceneOverrides"]["horde"]["maskRawMin"], 0.80)

    def test_config_scene_override_applies_to_one_scene(self) -> None:
        current = self.fresh_current()
        self.mutate_row(current, "atrium", "atrium-hero-colonnade", lambda row: row.__setitem__("fps", 41.0))
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "thresholds.json"
            config.write_text(json.dumps({"sceneOverrides": {"atrium": {"fpsFloorRatio": 0.70}}}), encoding="utf-8")
            proc, data = self.run_gate("--current", current, "--config", config, "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1000]}")
        self.assertTrue(data["ok"])
        self.assertEqual(data["thresholds"]["sceneOverrides"]["atrium"]["fpsFloorRatio"], 0.70)
        self.assertEqual(data["thresholds"]["sceneOverrides"]["horde"]["maskRawMin"], 0.80)
        self.assertEqual(data["scenes"]["atrium"]["fps"]["ratio"], 0.70)
        self.assertEqual(data["scenes"]["forge"]["fps"]["ratio"], 0.80)

    def test_quality_rows_need_allow_no_fps(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            quality = Path(tmp) / "bench"
            write_current_tree(quality, clone_base_rows(), "quality")
            proc, data = self.run_gate("--current", quality, "--rows", "quality", "--json")
            self.assertEqual(proc.returncode, 1, proc.stderr)
            self.assertIsNotNone(data)
            self.assert_regression(proc, data, "fps_missing", "atrium", "atrium-hero-colonnade")
            self.assertEqual(len([f for f in data["failures"] if f["code"] == "fps_missing"]), 29)

            proc, data = self.run_gate(
                "--current", quality, "--rows", "quality", "--allow-no-fps", "--json"
            )
            self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1200]}")
            self.assertTrue(data["ok"])
            self.assertEqual(data["rowsKind"], "quality")
            self.assertEqual(data["tagPrefix"], "showcase-quality")
            self.assertTrue(data["allowNoFps"])
            for scene in SCENES:
                info = data["scenes"][scene]
                self.assertTrue(info["ok"], scene)
                self.assertEqual(info["fps"]["status"], "skipped")
                self.assertEqual(info["fps"]["claimedShots"], 0)
                self.assertIsNone(info["fps"]["currentMean"])
                for shot in info["shots"]:
                    self.assertEqual(shot["fps"]["status"], "skipped")
                    self.assertIsNone(shot["fps"]["floor"])

            # --quality is the same explicit quality-row switch.
            proc, data = self.run_gate("--current", quality, "--quality", "--allow-no-fps", "--json")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(data["rowsKind"], "quality")

    # ---- mask floors and the Horde exception ----------------------------

    def test_mask_regression_non_horde(self) -> None:
        current = self.fresh_current()
        self.mutate_row(
            current,
            "atrium",
            "atrium-hero-colonnade",
            lambda row: row.__setitem__("maskResolved", "770=0.970"),
        )
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(
            proc, data, "mask_resolved_below_floor", "atrium", "atrium-hero-colonnade"
        )
        self.assertAlmostEqual(matches[0]["floor"], 0.985, places=6)
        self.assertAlmostEqual(matches[0]["actual"], 0.970, places=6)
        self.assertEqual(matches[0]["absMin"], 0.98)
        self.assertEqual(matches[0]["tolerance"], 0.015)

        raw_current = self.fresh_current()
        self.mutate_row(
            raw_current,
            "atrium",
            "atrium-hero-colonnade",
            lambda row: row.__setitem__("maskRaw", 0.985),
        )
        proc, data = self.run_gate("--current", raw_current, "--json")
        matches = self.assert_regression(
            proc, data, "mask_raw_below_floor", "atrium", "atrium-hero-colonnade"
        )
        self.assertAlmostEqual(matches[0]["floor"], 0.99, places=6)
        self.assertAlmostEqual(matches[0]["baseline"], 1.0, places=6)

    def test_non_horde_rejects_a_horde_like_mask_value(self) -> None:
        current = self.fresh_current()
        for shot in (
            "atrium-hero-colonnade",
            "atrium-reflection-closeup",
            "atrium-pan-flythrough",
            "atrium-glass-vault",
            "atrium-ember-apse",
        ):
            self.mutate_row(
                current,
                "atrium",
                shot,
                lambda row: (row.__setitem__("maskRaw", 0.82), row.__setitem__("maskResolved", 0.82)),
            )
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "mask_raw_below_floor", "atrium")
        self.assert_regression(proc, data, "mask_resolved_below_floor", "atrium")
        floors = {
            f["code"]: f["floor"]
            for f in data["failures"]
            if f["scene"] == "atrium" and f["code"].startswith("mask_")
        }
        self.assertAlmostEqual(floors["mask_raw_below_floor"], 0.99, places=6)
        self.assertAlmostEqual(floors["mask_resolved_below_floor"], 0.985, places=6)

    def test_horde_mask_exception_allows_its_lower_band(self) -> None:
        base = read_base_rows()
        horde_shots = [row["id"] for row in base["horde"]]
        current = self.fresh_current()
        for shot in horde_shots:
            self.mutate_row(
                current,
                "horde",
                shot,
                lambda row: (row.__setitem__("maskRaw", 0.82), row.__setitem__("maskResolved", 0.82)),
            )
        proc, data = self.run_gate("--current", current, "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1500]}")
        self.assertTrue(data["ok"])
        horde = data["scenes"]["horde"]
        self.assertAlmostEqual(horde["maskRaw"]["currentMin"], 0.82, places=6)
        self.assertAlmostEqual(horde["maskResolved"]["currentMin"], 0.82, places=6)
        self.assertAlmostEqual(horde["maskRaw"]["floorMin"], 0.816, places=6)
        self.assertAlmostEqual(horde["maskResolved"]["floorMin"], 0.815, places=6)
        self.assertTrue(horde["maskRaw"]["ok"])
        self.assertTrue(horde["maskResolved"]["ok"])

    def test_horde_mask_still_fails_below_its_own_floor(self) -> None:
        base = read_base_rows()
        horde_shots = [row["id"] for row in base["horde"]]

        current = self.fresh_current()
        for shot in horde_shots:
            self.mutate_row(current, "horde", shot, lambda row: row.__setitem__("maskResolved", 0.81))
        proc, data = self.run_gate("--current", current, "--json")
        matches = self.assert_regression(proc, data, "mask_resolved_below_floor", "horde")
        self.assertAlmostEqual(matches[0]["floor"], 0.815, places=6)
        self.assertEqual(matches[0]["absMin"], 0.80)
        self.assertEqual(matches[0]["tolerance"], 0.02)
        self.assertNotIn("mask_raw_below_floor", {f["code"] for f in data["failures"]})

        raw_current = self.fresh_current()
        for shot in horde_shots:
            self.mutate_row(raw_current, "horde", shot, lambda row: row.__setitem__("maskRaw", 0.815))
        proc, data = self.run_gate("--current", raw_current, "--json")
        matches = self.assert_regression(proc, data, "mask_raw_below_floor", "horde")
        self.assertAlmostEqual(matches[0]["floor"], 0.816, places=6)
        self.assertNotIn("mask_resolved_below_floor", {f["code"] for f in data["failures"]})

    def test_config_can_adjust_mask_floors(self) -> None:
        current = self.fresh_current()
        self.mutate_row(
            current, "atrium", "atrium-hero-colonnade", lambda row: row.__setitem__("maskResolved", 0.97)
        )
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "mask_resolved_below_floor", "atrium")
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "thresholds.json"
            config.write_text(json.dumps({"maskResolvedMin": 0.90, "maskTolerance": 0.05}), encoding="utf-8")
            proc, data = self.run_gate("--current", current, "--config", config, "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1200]}")
        self.assertTrue(data["ok"])
        shot = data["scenes"]["atrium"]["shots"][0]
        self.assertAlmostEqual(shot["maskResolved"]["floor"], 0.95, places=6)
        self.assertTrue(shot["maskResolved"]["ok"])

    def test_missing_or_invalid_mask_is_a_regression(self) -> None:
        current = self.fresh_current()
        self.mutate_row(
            current,
            "atrium",
            "atrium-hero-colonnade",
            lambda row: row.__setitem__("maskResolved", "not-a-mask"),
        )
        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(
            proc, data, "mask_resolved_invalid", "atrium", "atrium-hero-colonnade"
        )
        missing = self.fresh_current()
        self.mutate_row(
            missing, "atrium", "atrium-hero-colonnade", lambda row: row.pop("maskRaw", None)
        )
        proc, data = self.run_gate("--current", missing, "--json")
        self.assert_regression(proc, data, "mask_raw_missing", "atrium", "atrium-hero-colonnade")

    # ---- row-file selection ---------------------------------------------

    def test_selection_picks_newest_and_rejects_equal_mtime_ambiguity(self) -> None:
        current = self.fresh_current()
        old = current / "matrix-showcase-perf-atrium.jsonl"
        old_renamed = current / "matrix-showcase-perf-atrium-zold.jsonl"
        new = current / "matrix-showcase-perf-atrium-znew.jsonl"
        old.rename(old_renamed)
        shutil.copyfile(old_renamed, new)
        t = 1_700_000_000_000_000_000
        os.utime(old_renamed, ns=(t, t))
        os.utime(new, ns=(t + 1_000_000_000, t + 1_000_000_000))

        proc, data = self.run_gate("--current", current, "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1200]}")
        atrium = next(item for item in data["selection"] if item["scene"] == "atrium")
        self.assertEqual(atrium["file"], new.name)
        self.assertEqual(atrium["candidates"], [new.name, old_renamed.name])

        os.utime(old_renamed, ns=(t, t))
        os.utime(new, ns=(t, t))
        proc, data = self.run_gate("--current", current, "--json")
        self.assertEqual(proc.returncode, 2)
        self.assertIsNotNone(data)
        self.assertEqual(data["verdict"], "error")
        message = data["errors"][0]["message"]
        self.assertIn("ambiguous", message)
        self.assertIn(old_renamed.name, message)
        self.assertIn(new.name, message)
        self.assertIn("ERROR", proc.stderr)

    def test_tag_prefix_narrows_row_selection(self) -> None:
        current = self.fresh_current()
        for scene in SCENES:
            source = current / f"matrix-showcase-perf-{scene}.jsonl"
            target = current / f"matrix-eval-showcase-perf-{scene}.jsonl"
            source.rename(target)
        # A newer decoy without the requested tag prefix would be preferred if
        # the prefix were ignored.
        decoy = current / "matrix-showcase-perf-atrium-decoy.jsonl"
        rows = read_rows(current / "matrix-eval-showcase-perf-atrium.jsonl")
        rows[0]["warnings"] = ["decoy row should not be selected"]
        write_rows(decoy, rows)
        t = 1_700_000_000_000_000_000
        for path in current.glob("*.jsonl"):
            os.utime(path, ns=(t, t))
        os.utime(decoy, ns=(t + 5_000_000_000, t + 5_000_000_000))

        proc, data = self.run_gate("--current", current, "--json")
        self.assert_regression(proc, data, "unexpected_warning", "atrium")

        proc, data = self.run_gate(
            "--current", current, "--tag-prefix", "eval-showcase-perf", "--json"
        )
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1200]}")
        self.assertTrue(data["ok"])
        self.assertEqual(data["tagPrefix"], "eval-showcase-perf")
        for record in data["selection"]:
            self.assertTrue(record["file"].startswith("matrix-eval-showcase-perf-"), record)
            self.assertNotIn("decoy", record["candidates"])

    # ---- malformed / missing inputs -> exit 2 ---------------------------

    def test_malformed_and_missing_inputs_exit_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmpdir = Path(tmp)
            missing = tmpdir / "does-not-exist"

            proc, data = self.run_gate("--current", missing, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(data["verdict"], "error")
            self.assertIn("current capture directory", data["errors"][0]["message"])
            self.assertIn("ERROR", proc.stderr)

            proc, data = self.run_gate("--current", self.good, "--baseline", missing, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(data["verdict"], "error")
            self.assertIn("baseline directory", data["errors"][0]["message"])

            corrupt = self.fresh_current()
            with (corrupt / "matrix-showcase-perf-atrium.jsonl").open("a", encoding="utf-8") as handle:
                handle.write("{this is not json\n")
            proc, data = self.run_gate("--current", corrupt, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(data["verdict"], "error")
            self.assertIn("invalid JSON", data["errors"][0]["message"])

            no_envelope = tmpdir / "baseline-without-envelope"
            shutil.copytree(BASELINE, no_envelope, ignore=shutil.ignore_patterns("*.png"))
            (no_envelope / showcase_gate.ENVELOPE_FILENAME).unlink()
            proc, data = self.run_gate("--current", self.good, "--baseline", no_envelope, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertIn("image envelope missing", data["errors"][0]["message"])

            bad_config = tmpdir / "bad-config.json"
            bad_config.write_text("{not json", encoding="utf-8")
            proc, data = self.run_gate("--current", self.good, "--config", bad_config, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertIn("not valid JSON", data["errors"][0]["message"])

            unknown_config = tmpdir / "unknown-config.json"
            unknown_config.write_text(json.dumps({"fpsFloorRatio": 0.9, "bogusThreshold": 1}), encoding="utf-8")
            proc, data = self.run_gate("--current", self.good, "--config", unknown_config, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertIn("unknown key", data["errors"][0]["message"])

            out_of_range = tmpdir / "range-config.json"
            out_of_range.write_text(json.dumps({"fpsFloorRatio": 1.5}), encoding="utf-8")
            proc, data = self.run_gate("--current", self.good, "--config", out_of_range, "--json")
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertIn("fpsFloorRatio", data["errors"][0]["message"])

    def test_empty_current_directory_reports_missing_rows_not_a_crash(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            empty = Path(tmp) / "empty-bench"
            empty.mkdir()
            proc, data = self.run_gate("--current", empty, "--json")
            self.assertEqual(proc.returncode, 1, proc.stderr)
            self.assertIsNotNone(data)
            self.assertEqual(data["verdict"], "fail")
            missing = [f for f in data["failures"] if f["code"] == "row_file_missing"]
            self.assertEqual(len(missing), 6)
            self.assertEqual(data["summary"]["uniqueRows"], 0)
            self.assertEqual(data["summary"]["checkedShots"], 0)

    # ---- dependency-light PNG decoder -----------------------------------

    def test_png_decoder_supports_all_filters_and_rgba(self) -> None:
        width, height = 7, 5
        pixels = bytearray()
        for y in range(height):
            for x in range(width):
                pixels.extend(((x * 31 + y * 17) & 255, (x * 13 + y * 47) & 255, (x * 7 + y * 89) & 255))
        rows = [bytes(pixels[y * width * 3 : (y + 1) * width * 3]) for y in range(height)]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "filters.png"
            path.write_bytes(encode_filtered_png(width, height, rows, [0, 1, 2, 3, 4], 2))
            w, h, bpp, decoded = showcase_gate.decode_png(path)
            self.assertEqual((w, h, bpp), (width, height, 3))
            self.assertEqual(bytes(decoded), bytes(pixels))
            self.assertEqual(showcase_gate.read_png_ihdr(path), (width, height))

            # RGBA rows with Paeth/Sub on every row.
            rgba_rows = []
            for y in range(height):
                row = bytearray()
                for x in range(width):
                    row.extend(((x * 19 + y * 3) & 255, (x * 5 + y * 41) & 255, (x * 11 + y * 23) & 255, 200))
                rgba_rows.append(bytes(row))
            rgba_path = Path(tmp) / "rgba.png"
            rgba_path.write_bytes(encode_filtered_png(width, height, rgba_rows, [4, 3, 1, 2, 0], 6))
            w, h, bpp, decoded = showcase_gate.decode_png(rgba_path)
            self.assertEqual((w, h, bpp), (width, height, 4))
            self.assertEqual(bytes(decoded), b"".join(rgba_rows))

    def test_luma_stats_are_exact_on_known_pixels(self) -> None:
        # 2x2 RGB: black, white, pure red, pure blue.
        pixels = bytearray(
            [0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255]
        )
        stats = showcase_gate.stats_from_pixels(2, 2, 3, pixels)
        self.assertAlmostEqual(stats["lumaMean"], (0 + 255 + 54 + 19) / 4, places=9)
        self.assertEqual(stats["lumaP99"], 255.0)
        self.assertAlmostEqual(stats["brightFrac"], 0.25, places=9)  # white only
        self.assertAlmostEqual(stats["darkFrac"], 0.25, places=9)  # black only
        self.assertAlmostEqual(stats["clipFrac"], 0.75, places=9)  # any channel >= 250
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "known.png"
            path.write_bytes(solid_png_bytes(2, 2, (10, 20, 30)))
            self.assertEqual(showcase_gate.read_png_ihdr(path), (2, 2))
            self.assertAlmostEqual(showcase_gate.image_stats(path)["clipFrac"], 0.0)
            bad = Path(tmp) / "bad.png"
            bad.write_bytes(b"\x89PNG\r\n\x1a\nbroken")
            with self.assertRaises(showcase_gate.PngError):
                showcase_gate.image_stats(bad)

    # ---- committed image envelope / optional image health ---------------

    def test_committed_image_envelope_matches_baseline_rows_and_hero_pngs(self) -> None:
        document = json.loads(ENVELOPE.read_text(encoding="utf-8"))
        self.assertEqual(document["schema"], showcase_gate.ENVELOPE_SCHEMA)
        self.assertEqual(document["width"], 2560)
        self.assertEqual(document["height"], 1440)
        self.assertEqual(document["shotCount"], 29)
        self.assertEqual(len(document["shots"]), 29)
        base = read_base_rows()
        expected_keys = {f"{scene}/{row['id']}" for scene in SCENES for row in base[scene]}
        self.assertEqual(set(document["shots"]), expected_keys)
        for scene in SCENES:
            for row in base[scene]:
                key = f"{scene}/{row['id']}"
                entry = document["shots"][key]
                self.assertEqual(entry["scene"], scene)
                self.assertEqual(entry["shot"], row["id"])
                self.assertEqual(entry["file"], row["capture"]["png"].replace("\\", "/").rsplit("/", 1)[-1])
                self.assertEqual((entry["width"], entry["height"]), (2560, 1440))
                self.assertEqual(entry["lumaP99"], int(entry["lumaP99"]))
                for stat in ("lumaMean", "lumaP99"):
                    self.assertTrue(0 <= entry[stat] <= 255)
                for stat in ("brightFrac", "darkFrac", "clipFrac"):
                    self.assertTrue(0 <= entry[stat] <= 1)

        # Recompute the six committed hero PNGs with the documented method and
        # check the envelope entries + provenance hashes.
        for (scene, shot), alias in showcase_gate.BASELINE_HERO_ALIASES.items():
            path = BASELINE / alias
            raw = path.read_bytes()
            entry = document["shots"][f"{scene}/{shot}"]
            self.assertEqual(entry["bytes"], len(raw))
            self.assertEqual(entry["sha256"], hashlib.sha256(raw).hexdigest())
            stats = showcase_gate.image_stats(path)
            self.assertAlmostEqual(entry["lumaMean"], round(stats["lumaMean"], 3), places=3)
            self.assertEqual(entry["lumaP99"], int(stats["lumaP99"]))
            self.assertAlmostEqual(entry["brightFrac"], round(stats["brightFrac"], 6), places=6)
            self.assertAlmostEqual(entry["darkFrac"], round(stats["darkFrac"], 6), places=6)
            self.assertAlmostEqual(entry["clipFrac"], round(stats["clipFrac"], 6), places=6)
        # Values quoted in the parity-gap matrix: Atrium hero p99 luma 234.1 and
        # reflection close-up 7.61% clipped pixels.
        self.assertEqual(document["shots"]["atrium/atrium-hero-colonnade"]["lumaP99"], 234)
        self.assertAlmostEqual(
            document["shots"]["atrium/atrium-reflection-closeup"]["clipFrac"], 0.0761, places=4
        )

    def test_image_health_baseline_self_passes(self) -> None:
        proc, data = self.run_gate("--current", BASELINE, "--image-health", "--json")
        self.assertEqual(proc.returncode, 0, f"{proc.stderr}\n{proc.stdout[:1500]}")
        self.assertTrue(data["ok"])
        self.assertTrue(data["imageHealth"]["enabled"])
        measured = sum(data["scenes"][scene]["imageHealth"]["measuredShots"] for scene in SCENES)
        envelope_only = sum(data["scenes"][scene]["imageHealth"]["envelopeShots"] for scene in SCENES)
        self.assertEqual(measured, 6)
        self.assertEqual(envelope_only, 23)
        for scene in SCENES:
            info = data["scenes"][scene]
            self.assertTrue(info["imageHealth"]["ok"], scene)
            for shot in info["shots"]:
                health = shot["imageHealth"]
                self.assertIsNotNone(health)
                self.assertTrue(health["ok"], (scene, shot["shot"]))
                self.assertEqual(set(health["metrics"]), {"lumaMean", "lumaP99", "brightFrac", "darkFrac", "clipFrac"})
                for metric in health["metrics"].values():
                    self.assertLessEqual(metric["delta"], metric["limit"] + 1e-9)

    def test_image_health_catches_atrium_washout(self) -> None:
        current = self.fresh_current()
        hero = current / "matrix-showcase-perf-atrium-atrium-hero-colonnade.png"
        # Luma 240 is a washed-out frame: mean +~99, p99 +6, bright fraction
        # 100% instead of 0.16%, and no channel clipping.
        hero.write_bytes(solid_png_bytes(2560, 1440, (240, 240, 240)))
        # Remove the other PNGs so only the changed image needs decoding; their
        # capture_missing failures are expected in this focused test.
        for path in current.glob("*.png"):
            if path != hero:
                path.unlink()
        proc, data = self.run_gate("--current", current, "--image-health", "--json")
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIsNotNone(data)
        matches = self.assert_regression(
            proc, data, "image_luma_mean", "atrium", "atrium-hero-colonnade"
        )
        self.assertGreater(matches[0]["delta"], 50.0)
        self.assertEqual(matches[0]["tolerance"], 12.0)
        self.assert_regression(proc, data, "image_bright_frac", "atrium", "atrium-hero-colonnade")
        self.assert_regression(proc, data, "capture_missing", "forge")
        shot = next(
            s
            for s in data["scenes"]["atrium"]["shots"]
            if s["shot"] == "atrium-hero-colonnade"
        )
        self.assertFalse(shot["imageHealth"]["ok"])
        self.assertEqual(shot["imageHealth"]["source"], "png")
        self.assertFalse(shot["imageHealth"]["metrics"]["lumaMean"]["ok"])
        self.assertTrue(shot["imageHealth"]["metrics"]["lumaP99"]["ok"])

    def test_image_health_config_tolerance_can_be_relaxed(self) -> None:
        current = self.fresh_current()
        hero = current / "matrix-showcase-perf-atrium-atrium-hero-colonnade.png"
        # Luma 158: mean delta ~16.7 (over the default 12, under a relaxed 20);
        # p99 delta ~76 is relaxed separately to 90.
        hero.write_bytes(solid_png_bytes(2560, 1440, (158, 158, 158)))
        for path in current.glob("*.png"):
            if path != hero:
                path.unlink()
        proc, data = self.run_gate("--current", current, "--image-health", "--json")
        self.assert_regression(proc, data, "image_luma_mean", "atrium", "atrium-hero-colonnade")
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "image.json"
            config.write_text(
                json.dumps(
                    {
                        "imageHealth": {
                            "lumaMeanDelta": 20.0,
                            "lumaP99Delta": 90.0,
                            "brightFracDelta": 0.05,
                            "darkFracDelta": 0.05,
                            "clipFracDelta": 0.05,
                        }
                    }
                ),
                encoding="utf-8",
            )
            proc, data = self.run_gate(
                "--current", current, "--image-health", "--config", config, "--json"
            )
        # Gray 158 is within the relaxed luma-mean/p99 tolerances; the other
        # missing captures still fail the gate.
        self.assertNotIn(
            "image_luma_mean", {f["code"] for f in data["failures"]}
        )
        self.assertEqual(data["thresholds"]["imageHealth"]["lumaMeanDelta"], 20.0)
        self.assertTrue(
            next(
                s for s in data["scenes"]["atrium"]["shots"] if s["shot"] == "atrium-hero-colonnade"
            )["imageHealth"]["ok"]
        )

    # ---- eval suite registration ----------------------------------------

    def test_showcase_regression_suite_validates_with_eval_lib(self) -> None:
        suite = suites.load_suite(str(SUITE))
        self.assertEqual(suite["schema"], "redstone.eval.suite/1")
        self.assertEqual(suite["name"], "showcase-regression")
        self.assertEqual(len(suite["jobs"]), 1)
        job = suite["jobs"][0]
        self.assertEqual(job["id"], "showcase-regression-gate")
        self.assertEqual(job["kind"], "correctness")
        self.assertEqual(job["type"], "command")
        self.assertEqual(job["argv"], ["python", "eval/showcase_gate.py", "--json"])
        self.assertEqual(job["lane"], "correctness")
        self.assertIsNone(job["bench"])
        self.assertIn("showcase", job["tags"])
        plan = suites.build_plan(suite)
        self.assertEqual(plan["schema"], "redstone.eval.plan/1")
        self.assertEqual(plan["jobs"][0]["argv"], ["python", "eval/showcase_gate.py", "--json"])


if __name__ == "__main__":
    unittest.main()
