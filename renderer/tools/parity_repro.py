#!/usr/bin/env python3
"""A/A reproducibility tooling for the C++/Rust parity gate.

The parity gate used to be a single C++ capture against a single Rust capture.
The 2026-12-14 corpus audit (docs/PARITY-BENCH-ANALYSIS-2026-12-14.md) showed
that a single pair cannot be interpreted: the same renderer repeated on the
same pose/config/binary produced 47.56 dB (C++) and 30.88 dB (Rust) whole-frame
agreement, i.e. the run-to-run noise is as large as the cross-vendor signal.
This tool makes the noise explicit and gates on it.

What it does
------------
``capture`` runs one DLL (``--side cpp`` or ``--side rust``) through the
existing harness (``scripts/bench.ps1``) for N launches and writes a side
manifest. Each capture is one harness row plus its PNG. The manifest records
everything needed to decide whether two runs are comparable:

  * scene content: sections / built / tris / tlas, camera pose, world time, sun
  * presentation state: maxFps cap, vsync, HDR requested/active, window,
    guiScale (plus the full options.txt), adapter
  * the full effective renderer config (the row's ``effectiveConfig``)
  * DLL and mod-jar content hashes, git commit, scenario-file hash

``report`` reads one manifest per side and emits JSON + Markdown with:

  * pairwise PSNR / MAE for the three A/A pairs on each side (median + range),
    which is the per-side noise floor;
  * the same metrics for every content-valid C++ x Rust pair;
  * the scene-content precondition (triangles within 2%, TLAS built when RT is
    requested) and the state/config preconditions;
  * the registration precondition: phase-correlation median tile shift for
    every same-side and cross-side pair (the harness' requested pose cannot
    prove two captures show the same camera). A pair over 1.0 px makes the
    verdict ``inconclusive``; every tile shift is recorded, and
    ``--allow-registration-shift "<reason>"`` is the only explicit override;
  * the 3-sample mean of radiance and mask statistics (never the last JSON
    sample);
  * for ``--gate dynamic-masked``: the dynamic-pose region partition of
    ``docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md`` (cloud + 4 px halo, foliage and
    HUD excluded), its content/agreement preconditions, the masked A/A floor and
    masked cross-vendor statistics, and a threshold verdict on that region only.
    Whole-frame and per-region numbers stay informational, so the excluded
    material deltas remain visible instead of being hidden by the mask;
  * a pass / fail / inconclusive verdict.

Run ``parity_repro.py capture --help`` and ``parity_repro.py report --help``.
See renderer/docs/PARITY-REPRO.md for the exact commands and thresholds.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import statistics
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

import numpy as np
from PIL import Image

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT_DEFAULT = TOOL_DIR.parent.parent

MANIFEST_SCHEMA = "parity-repro-manifest/1"
REPORT_SCHEMA = "parity-repro-report/1"

# Same ROIs as renderer/tools/parity_compare.py so every number in the report is
# directly comparable to the published gate values.
WALL_ROI = (0.47, 0.0, 1.0, 0.70)
SKY_ROI = (0.0, 0.0, 0.47, 0.70)
ROIS = ("whole", "wall", "sky")
ROI_LABEL = {
    "whole": "whole frame",
    "wall": "wall ROI",
    "sky": "sky/water ROI",
    "masked": "masked kept region",
}

# Gate thresholds. Every one of these comes from docs/PARITY-BENCH-ANALYSIS-2026-12-14.md
# section 8 ("Proposed thresholds for W6 / W7"); do not tune them here without a
# matching A/A run and an update to renderer/docs/PARITY-REPRO.md.
#
# ``min_aa_psnr`` is the required per-side A/A floor on every ROI that the gate
# uses. ``margin_db`` (CLI, default 3.0) is the minimum separation between a PSNR
# threshold and that floor: a threshold closer to the noise floor can flap and
# cannot detect a small regression.
GATES = {
    "static": {
        "label": "core static renderer (wall pose, effects off)",
        "kind": "gate",
        "checks": [
            {"roi": "wall", "metric": "psnr", "op": ">=", "value": 50.0},
            {"roi": "wall", "metric": "mae", "op": "<=", "value": 0.0020},
        ],
        "min_aa_psnr": 55.0,
        "primary_roi": "wall",
    },
    "core-frozen": {
        "label": "frozen core/material (dynamic pose, tick freeze, effects off)",
        "kind": "gate",
        "checks": [
            {"roi": "whole", "metric": "psnr", "op": ">=", "value": 47.0},
            {"roi": "wall", "metric": "psnr", "op": ">=", "value": 55.0},
            {"roi": "whole", "metric": "pct_gt_005", "op": "<=", "value": 0.5},
        ],
        "min_aa_psnr": 55.0,
        "primary_roi": "wall",
    },
    "full-sdr": {
        "label": "full stack SDR (FSR4+RR+NRC+RT, wall pose)",
        "kind": "gate",
        "checks": [
            {"roi": "whole", "metric": "psnr", "op": ">=", "value": 49.5},
            {"roi": "wall", "metric": "psnr", "op": ">=", "value": 49.0},
            {"roi": "wall", "metric": "mae", "op": "<=", "value": 0.0020},
            {"roi": "wall", "metric": "pct_gt_005", "op": "<=", "value": 0.05},
        ],
        "min_aa_psnr": 50.0,
        "primary_roi": "wall",
    },
    "full-hdr": {
        "label": "full stack HDR+FG (hdr=2, amd_fg=1, wall pose)",
        "kind": "gate",
        "checks": [
            {"roi": "whole", "metric": "psnr", "op": ">=", "value": 49.0},
            {"roi": "wall", "metric": "psnr", "op": ">=", "value": 48.5},
            {"roi": "wall", "metric": "mae", "op": "<=", "value": 0.0019},
        ],
        "min_aa_psnr": 50.0,
        "primary_roi": "wall",
    },
    "dynamic": {
        "label": "dynamic pose (informational; certify the delta is outside the A/A floor)",
        "kind": "informational",
        "checks": [],
        "min_aa_psnr": 45.0,
        "primary_roi": "whole",
    },
    "dynamic-masked": {
        "label": "dynamic pose, cloud+halo/foliage/HUD excluded (masked regression gate)",
        "kind": "gate",
        "masked": True,
        # Calibrated 2026-12-14 on the six stable-settle captures in
        # docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md (3 C++ / 3 Rust, all-on):
        # masked kept region = 79.23% of the frame; masked A/A floor 50.15 dB;
        # masked cross-vendor median 42.60 dB (range 42.38-42.89), MAE median
        # 0.00238 (max 0.00251), >0.05 median 0.600% (max 0.635%).
        # The threshold is a regression bound 1.10 dB below the measured median
        # and 8.65 dB below the A/A floor; it does not lower any existing gate.
        # Re-derive it with a fresh 3+3 A/A corpus before changing it.
        "checks": [
            {"roi": "masked", "metric": "psnr", "op": ">=", "value": 41.5},
            {"roi": "masked", "metric": "mae", "op": "<=", "value": 0.0028},
            {"roi": "masked", "metric": "pct_gt_005", "op": "<=", "value": 0.8},
        ],
        "min_aa_psnr": 47.0,
        "primary_roi": "masked",
    },
}

# Masked-gate content preconditions (docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md).
# The shared template is the per-pixel median of every capture on both sides.
# The minima are a content fingerprint of the calibrated pose, not thresholds:
# they refuse a black/failed scene, a cloud-free pose or a different world that
# would otherwise compare two unrelated pictures. Measured values in brackets.
MASK_CONTENT_MIN_PCT = {
    "sky": 5.0,      # [13.44]
    "cloud": 2.0,    # [4.56]
    "water": 3.0,    # [9.91]
    "foliage": 4.0,  # [9.80]
    "wall": 25.0,    # [45.15]
}
MASK_KEPT_PCT_RANGE = (65.0, 95.0)  # [79.23]  a mask that excludes nothing useful fails
MASK_IOU_MIN = {"cloud": 0.85, "foliage": 0.85, "water": 0.90, "keep": 0.95}
# [cross-side: cloud 0.936, foliage 0.918, water 0.998, keep 0.989]
MASK_AREA_RATIO_RANGE = {"cloud": (0.80, 1.25), "foliage": (0.80, 1.25)}
# [cloud cpp/rust 0.946, foliage 1.015]
MASK_SHARED_KEEP_IOU_MIN = 0.97  # [cpp 0.995, rust 0.993]

# Registration precondition (every same-side and cross-side pair). The harness'
# camPose/yaw/pitch JSONL fields are the *requested* pose, so they cannot prove
# two captures show the same camera: on 2026-12-14 the committed C++ capture
# `matrix-attr-nrc-cpp` reported the canonical pose while its image was
# displaced by 7.62 px (docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md). A
# phase-correlation check is therefore run on every pair before any metric is
# attributed to a renderer.
#
# Method and calibration are the ones already validated in
# `tools/foliage_water_probe.py` and `tools/rr_cloud_probe.py`:
#   * 3x3 tile grid, Hann-windowed whitened cross-power, parabolic sub-pixel
#     peak, per-tile luma;
#   * the MEDIAN of the nine tile |shift| values is gated. The worst tile is
#     recorded but never gated: a textureless sky/cloud tile can produce an
#     aliased false peak (the committed A/A family measures <=0.06 px median
#     and <=0.26 px worst tile on the same frames).
#   * 1.0 px threshold: >16x the measured A/A median, >3x the A/A worst tile,
#     and 7.6x below the observed 7.62 px camera defect. Do not relax it
#     without a new A/A corpus; a threshold above the defect would let a
#     camera difference through as data.
REGISTRATION_METHOD = "phase-correlation-median-tile/1"
REGISTRATION_TILE_GRID = 3
REGISTRATION_MAX_MEDIAN_TILE_PX = 1.0
REGISTRATION_MIN_TILE_PX = 4
REGISTRATION_WAIVER_MAX_CHARS = 500

DEFAULT_OVERRIDES = (
    "amd_fg=0;hdr=0;render_scale=100;hud_native=0;"
    "rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0"
)

EXIT_PASS = 0
EXIT_FAIL = 1
EXIT_INCONCLUSIVE = 3
EXIT_INPUT = 4


class ToolError(RuntimeError):
    """A refusal or an unusable input; the CLI maps it to EXIT_INPUT."""


# ---------------------------------------------------------------------------
# Small utilities
# ---------------------------------------------------------------------------

def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def _read_jsonl(path: Path) -> list[dict]:
    rows: list[dict] = []
    with open(path, "r", encoding="utf-8-sig") as f:
        for lineno, line in enumerate(f, 1):
            line = line.strip()
            if not line:
                continue
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError as exc:
                raise ToolError(f"{path}:{lineno}: malformed JSONL: {exc}") from None
    return rows


def _write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=False) + "\n", encoding="utf-8")


def _num(value, default=None):
    try:
        return float(value)
    except (TypeError, ValueError):
        return default


def _int(value, default=None):
    try:
        return int(float(str(value).strip().strip('"')))
    except (TypeError, ValueError):
        return default


def _bool(value, default=None):
    if value is None:
        return default
    text = str(value).strip().strip('"').lower()
    if text in ("1", "true", "yes", "on"):
        return True
    if text in ("0", "false", "no", "off"):
        return False
    return default


def _median(values: list[float]) -> float:
    return float(statistics.median(values))


def _summary(values: list[float]) -> dict | None:
    vals = [float(v) for v in values if v is not None and math.isfinite(float(v))]
    if not vals:
        return None
    return {
        "n": len(vals),
        "values": vals,
        "median": _median(vals),
        "min": min(vals),
        "max": max(vals),
        "range": max(vals) - min(vals),
        "mean": sum(vals) / len(vals),
    }


def _fmt(value, digits=4, suffix="") -> str:
    if value is None:
        return "-"
    if isinstance(value, bool):
        return "yes" if value else "no"
    if isinstance(value, int):
        return str(value)
    return (f"%.{digits}f" % float(value)) + suffix


def _unique(values) -> str:
    texts = sorted({str(v) for v in values})
    if len(texts) <= 3:
        return ", ".join(texts)
    return texts[0] + f" ... ({len(texts)} distinct)"


def _state_cell(value) -> str:
    if value is None:
        return "unknown"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, dict):
        if {"width", "height"} <= set(value):
            return f"{value.get('width')}x{value.get('height')} (guiScale {value.get('gui_scale')})"
        return json.dumps(value, sort_keys=True)
    return str(value)


def _fmt_metric(metric: str, value) -> str:
    if value is None:
        return "-"
    if metric == "psnr":
        return f"{float(value):.2f}"
    if metric == "mae":
        return f"{float(value):.5f}"
    return f"{float(value):.3f}"


def _read_key_file(path: Path | None) -> dict[str, str]:
    """Parse an options.txt / .properties file into a dict (first separator wins)."""
    out: dict[str, str] = {}
    if path is None or not Path(path).is_file():
        return out
    for raw in Path(path).read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("!"):
            continue
        idx = line.find("=")
        idx2 = line.find(":")
        if idx < 0 or (0 <= idx2 < idx):
            idx = idx2
        if idx <= 0:
            continue
        out[line[:idx].strip()] = line[idx + 1 :].strip()
    return out


def _git_info(repo: Path) -> dict:
    def run(*args: str) -> str:
        try:
            p = subprocess.run(
                ["git", "-C", str(repo), *args],
                capture_output=True, text=True, timeout=20,
            )
            return p.stdout.strip() if p.returncode == 0 else ""
        except (OSError, subprocess.SubprocessError):
            return ""

    status = run("status", "--porcelain")
    return {
        "commit": run("rev-parse", "HEAD"),
        "branch": run("rev-parse", "--abbrev-ref", "HEAD"),
        "dirty": bool(status),
    }


def _parse_series(text) -> list[tuple[int, float]]:
    """'668=0.867 686=0.861' -> [(668, 0.867), (686, 0.861)]."""
    out: list[tuple[int, float]] = []
    if not text:
        return out
    for token in str(text).split():
        key, sep, val = token.partition("=")
        if not sep:
            continue
        try:
            out.append((int(key), float(val)))
        except ValueError:
            continue
    return out


def _series_summary(text) -> dict:
    pairs = _parse_series(text)
    values = [v for _, v in pairs]
    return {
        "applicable": bool(values),
        "samples": len(values),
        "frames": [f for f, _ in pairs],
        "values": values,
        "mean": (sum(values) / len(values)) if values else None,
        "last": values[-1] if values else None,
    }


def _parse_scene(row: dict) -> dict:
    raw = str(row.get("rt") or "")
    match = re.search(
        r"sections=(\d+)\s+built=(\d+)\s+tris=(\d+)\s+tlas=(\w+)", raw
    )
    built_top = _int(row.get("built"))
    if not match:
        return {
            "sections": None,
            "built": built_top,
            "tris": None,
            "tlas": None,
            "applicable": False,
            "raw": raw[:400],
        }
    sections, built, tris, tlas = match.groups()
    return {
        "sections": int(sections),
        "built": int(built),
        "tris": int(tris),
        "tlas": tlas,
        "applicable": tlas == "yes" and int(tris) > 0,
        "raw": raw[:400],
    }


_RAD_NUM = r"[-+]?(?:\d+(?:\.\d*)?|\.\d+)"


def _parse_radiance(text) -> dict:
    """Parse the one-line radiance statistic written by dx12RtDenoiseRadianceStats.

    Format (native/src/fsr_ray_regeneration.cpp):
      rt-radiance slot=N WxH meanRaw=X meanDen=X maxRaw=X maxDen=X |
      ratio(means)=X mean(den/raw)=X within5%=X% coverage=X% -> note
    """
    raw = str(text or "")
    if not raw:
        return {"applicable": False, "reason": "empty"}
    if "meanRaw=" not in raw:
        return {"applicable": False, "reason": raw[:220]}

    def grab(pattern: str):
        m = re.search(pattern, raw)
        return float(m.group(1)) if m else None

    return {
        "applicable": True,
        "slot": _int(grab(r"slot=(\d+)")),
        "width": _int(grab(r"slot=\d+\s+(\d+)x\d+")),
        "height": _int(grab(r"slot=\d+\s+\d+x(\d+)")),
        "meanRaw": grab(r"meanRaw=(" + _RAD_NUM + r")"),
        "meanDen": grab(r"meanDen=(" + _RAD_NUM + r")"),
        "maxRaw": grab(r"maxRaw=(" + _RAD_NUM + r")"),
        "maxDen": grab(r"maxDen=(" + _RAD_NUM + r")"),
        "ratio_means": grab(r"ratio\(means\)=(" + _RAD_NUM + r")"),
        "mean_den_raw": grab(r"mean\(den/raw\)=(" + _RAD_NUM + r")"),
        "within5_pct": grab(r"within5%=(" + _RAD_NUM + r")"),
        "coverage_pct": grab(r"coverage=(" + _RAD_NUM + r")"),
        "note": raw[:220],
    }


def _parse_hdr_evidence(path: Path | None, offset: int = 0) -> dict:
    """Find the last '[dx12-hdr] surface created: fmt=N hdr=0|1' line."""
    result = {
        "source": str(path) if path else None,
        "offset": offset,
        "active": None,
        "surface_fmt": None,
        "evidence": None,
        "matches": 0,
    }
    if path is None or not Path(path).is_file():
        return result
    p = Path(path)
    try:
        size = p.stat().st_size
        start = offset if 0 <= offset <= size else 0
        with open(p, "rb") as f:
            if start:
                f.seek(start)
            text = f.read().decode("utf-8", "replace")
    except OSError:
        return result
    hits = re.findall(
        r"\[dx12-hdr\] surface created: fmt=(\d+) hdr=([01])([^\r\n]*)", text
    )
    result["matches"] = len(hits)
    if hits:
        fmt, hdr, tail = hits[-1]
        result["surface_fmt"] = int(fmt)
        result["active"] = hdr == "1"
        result["evidence"] = f"[dx12-hdr] surface created: fmt={fmt} hdr={hdr}{tail}".strip()
    return result


def _resolve_instance(instance_dir: Path | None, instance_id: str | None) -> Path | None:
    if instance_dir:
        return Path(instance_dir)
    if not instance_id:
        return None
    appdata = os.environ.get("APPDATA")
    if not appdata:
        return None
    candidate = Path(appdata) / "PrismLauncher" / "instances" / instance_id
    return candidate if candidate.exists() else None


def _instance_files(instance_dir: Path | None) -> tuple[Path | None, Path | None]:
    """Return (options.txt, redstonerender.properties) under a Prism instance."""
    if not instance_dir:
        return None, None
    bases = [Path(instance_dir), Path(instance_dir) / ".minecraft"]
    options = next((b / "options.txt" for b in bases if (b / "options.txt").is_file()), None)
    config = next(
        (b / "config" / "redstonerender.properties"
         for b in bases
         if (b / "config" / "redstonerender.properties").is_file()),
        None,
    )
    return options, config


def _state_snapshot(
    options_path: Path | None,
    diag_path: Path | None,
    diag_offset: int,
    requested_max_fps: int | None,
) -> dict:
    options = _read_key_file(options_path)
    hdr = _parse_hdr_evidence(diag_path, diag_offset)
    width = _int(options.get("overrideWidth"))
    height = _int(options.get("overrideHeight"))
    gui_scale = _int(options.get("guiScale"))
    window = (
        {"width": width, "height": height, "gui_scale": gui_scale}
        if width is not None and height is not None else None
    )
    return {
        "options_path": str(options_path) if options_path else None,
        "options_sha256": _sha256_file(options_path) if options_path and options_path.is_file() else None,
        "options": options,
        "max_fps": _int(options.get("maxFps")),
        "max_fps_requested": requested_max_fps,
        "vsync": _bool(options.get("enableVsync")),
        "window": window,
        "gui_scale": gui_scale,
        "inactivity_fps_limit": options.get("inactivityFpsLimit"),
        "hdr": hdr,
    }


# ---------------------------------------------------------------------------
# capture: run the harness and write a side manifest
# ---------------------------------------------------------------------------

def _scenario_spec(path: Path) -> dict:
    if not path.is_file():
        raise ToolError(f"scenario file not found: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except json.JSONDecodeError as exc:
        raise ToolError(f"{path}: malformed scenario JSON: {exc}") from None
    scenarios = data.get("scenarios")
    if not isinstance(scenarios, list) or not scenarios:
        raise ToolError(f"{path}: no 'scenarios' array")
    return data


def _launch_tags(tag: str, launches: int) -> list[str]:
    return [tag] if launches == 1 else [f"{tag}-r{i + 1}" for i in range(launches)]


def _bench_command(
    py_exe: str | None,
    repo: Path,
    bench_dir: Path,
    scenario: Path,
    tag: str,
    max_fps: int,
    overrides: str,
    dll: Path | None,
    build: bool,
    pid_scoped: bool,
    instance_id: str | None,
    win_width: int,
    win_height: int,
) -> list[str]:
    cmd = [
        "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
        "-File", str(repo / "scripts" / "bench.ps1"),
        "-Mode", "matrix",
        "-Scenarios", str(scenario),
        "-Tag", tag,
        "-MaxFps", str(max_fps),
        "-WinWidth", str(win_width),
        "-WinHeight", str(win_height),
        "-RepoRoot", str(repo),
        "-BenchDir", str(bench_dir),
    ]
    if not build:
        cmd.append("-NoBuild")
    if dll:
        cmd += ["-DllPath", str(dll)]
    if overrides:
        cmd += ["-Overrides", overrides]
    if pid_scoped:
        cmd.append("-PidScoped")
        if instance_id:
            cmd += ["-InstanceId", instance_id]
    if py_exe:
        cmd += ["-Python", py_exe]
    return cmd


def _run_bench(cmd: list[str], repo: Path) -> None:
    printable = subprocess.list2cmdline(cmd)
    print(f"[parity-repro] running: {printable}")
    proc = subprocess.Popen(
        cmd,
        cwd=str(repo),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
    )
    assert proc.stdout is not None
    tail: list[str] = []
    for line in proc.stdout:
        line = line.rstrip("\r\n")
        print(f"  {line}")
        tail.append(line)
        if len(tail) > 25:
            tail.pop(0)
    rc = proc.wait()
    if rc != 0:
        raise ToolError(
            "bench.ps1 failed (exit %d):\n%s" % (rc, "\n".join(tail[-10:]))
        )


def _capture_from_row(
    row: dict,
    png_path: Path,
    launch_index: int,
    order: int,
) -> dict:
    capture = row.get("capture") or {}
    if not png_path.is_file():
        raise ToolError(
            f"capture for row '{row.get('id')}' not found: {png_path} "
            f"(row capture.ok={capture.get('ok')})"
        )
    with Image.open(png_path) as im:
        width, height = im.size
    return {
        "order": order,
        "launch_index": launch_index,
        "row_index": row.get("index"),
        "id": row.get("id"),
        "png": str(png_path.resolve()),
        "png_sha256": _sha256_file(png_path),
        "width": width,
        "height": height,
        "fps": row.get("fps"),
        "camPose": row.get("camPose"),
        "poseRequested": row.get("poseRequested"),
        "worldTime": row.get("worldTime"),
        "sunDeg": row.get("sunDeg"),
        "yaw": row.get("yaw"),
        "pitch": row.get("pitch"),
        "scene": _parse_scene(row),
        "mask": {
            "raw": _series_summary(row.get("maskRaw")),
            "hand": _series_summary(row.get("maskHand")),
            "resolved": _series_summary(row.get("maskResolved")),
        },
        "radiance": _parse_radiance(row.get("radiance")),
        "warnings": list(row.get("warnings") or []),
        "effectiveConfig": dict(row.get("effectiveConfig") or {}),
        "build": dict(row.get("build") or {}),
    }


def _load_launch(
    bench_dir: Path,
    tag: str,
    launch_index: int,
    expected_ids: list[str],
) -> list[dict]:
    jsonl = bench_dir / f"matrix-{tag}.jsonl"
    if not jsonl.is_file():
        raise ToolError(f"run artifacts missing: {jsonl}")
    rows = _read_jsonl(jsonl)
    if not rows:
        raise ToolError(f"{jsonl}: no rows")
    ids = [str(r.get("id")) for r in rows]
    if ids != expected_ids:
        raise ToolError(
            f"{jsonl}: scenario ids {ids!r} do not match the scenario file {expected_ids!r}"
        )
    captures: list[dict] = []
    for row in rows:
        cap = row.get("capture") or {}
        png = cap.get("png")
        png_path = Path(png) if png else bench_dir / (
            f"matrix-{tag}-{str(row.get('id')).replace('/', '-')}.png"
        )
        captures.append(_capture_from_row(row, Path(png_path), launch_index, len(captures)))
    return captures


def _launch_consistency(launches: list[dict]) -> tuple[bool, list[str]]:
    fields = ("max_fps", "vsync", "hdr_requested", "hdr_output_active", "window", "gui_scale")
    problems: list[str] = []
    values = {f: [] for f in fields}
    for launch in launches:
        state = launch["state"]
        values["max_fps"].append(state.get("max_fps"))
        values["vsync"].append(state.get("vsync"))
        values["hdr_requested"].append(launch.get("config", {}).get("hdr"))
        values["hdr_output_active"].append((state.get("hdr") or {}).get("active"))
        values["window"].append(state.get("window"))
        values["gui_scale"].append(state.get("gui_scale"))
    for field, vals in values.items():
        normalized = [json.dumps(v, sort_keys=True) for v in vals]
        if len(set(normalized)) > 1:
            problems.append(f"{field} differs between launches of this side: {vals!r}")
    return (not problems, problems)


def cmd_capture(args: argparse.Namespace) -> int:
    repo = Path(args.repo_root).resolve() if args.repo_root else REPO_ROOT_DEFAULT.resolve()
    bench_dir = Path(args.bench_dir).resolve() if args.bench_dir else repo / "bench"
    scenario = Path(args.scenario).resolve() if args.scenario else repo / "bench" / "scenarios" / "parity-static.json"
    scenario_data = _scenario_spec(scenario)
    expected_ids = [str(s.get("id")) for s in scenario_data["scenarios"]]
    dll = Path(args.dll).resolve() if args.dll else None
    if dll is not None and not dll.is_file():
        raise ToolError(f"DLL not found: {dll}")

    instance = _resolve_instance(
        Path(args.instance_dir) if args.instance_dir else None,
        args.instance_id,
    )
    options_path, _config_path = _instance_files(instance)
    if args.options:
        options_path = Path(args.options).resolve()
    diag_path = Path(args.diag_log).resolve() if args.diag_log else (
        Path(os.environ.get("DX12_WORKSPACE", str(repo))) / "dll-diag.log"
    )
    if not diag_path.is_file():
        diag_path = None

    launches_count = max(1, int(args.launches))
    tags = _launch_tags(args.tag, launches_count)
    if not args.no_launch:
        if args.tag and (bench_dir / f"matrix-{tags[0]}.jsonl").exists():
            print("[parity-repro] note: reusing tag; bench.ps1 clears its own JSONL/done artifacts")

    launches: list[dict] = []
    captures: list[dict] = []
    warnings: list[str] = []

    for index, tag in enumerate(tags):
        if args.no_launch:
            state = _state_snapshot(options_path, diag_path, 0, args.max_fps)
            launch_info = {"index": index, "tag": tag, "state": state, "no_launch": True}
        else:
            diag_offset = diag_path.stat().st_size if diag_path else 0
            cmd = _bench_command(
                args.python, repo, bench_dir, scenario, tag, args.max_fps,
                args.overrides, dll, args.build, args.pid_scoped,
                args.instance_id, args.win_width, args.win_height,
            )
            _run_bench(cmd, repo)
            state = _state_snapshot(options_path, diag_path, diag_offset, args.max_fps)
            done = bench_dir / f"matrix-{tag}.done"
            done_info = None
            if done.is_file():
                try:
                    done_info = json.loads(done.read_text(encoding="utf-8-sig"))
                except json.JSONDecodeError:
                    done_info = None
            launch_info = {
                "index": index,
                "tag": tag,
                "command": cmd,
                "state": state,
                "done": done_info,
                "jsonl": str((bench_dir / f"matrix-{tag}.jsonl").resolve()),
            }
        launch_captures = _load_launch(bench_dir, tag, index, expected_ids)
        if not args.no_launch:
            done = launch_info.get("done") or {}
            if done and done.get("ok") is False:
                raise ToolError(f"bench.ps1 reported ok=false for tag {tag}: {done.get('error')}")
            if done and _int(done.get("rows")) not in (None, len(launch_captures)):
                raise ToolError(
                    f"tag {tag}: done rows={done.get('rows')} but JSONL has "
                    f"{len(launch_captures)}"
                )
        launch_info["rows"] = len(launch_captures)
        launch_info["config"] = dict(launch_captures[0].get("effectiveConfig") or {})
        launches.append(launch_info)
        captures.extend(launch_captures)

    # Global capture order across launches; the per-launch loader only knows its
    # own rows, so renumber here to keep report labels and check names unique.
    for order, cap in enumerate(captures):
        cap["order"] = order

    if len(captures) < 3:
        raise ToolError(
            f"need at least 3 captures per side, got {len(captures)}. "
            "Use --launches 3 with a 1-scenario file, or --launches 1 with a "
            "3-scenario file such as bench/scenarios/parity-aa-static.json."
        )

    configs = [
        json.dumps(c.get("effectiveConfig") or {}, sort_keys=True) for c in captures
    ]
    config = captures[0].get("effectiveConfig") or {}
    if len(set(configs)) > 1:
        raise ToolError(
            "the repeated scenarios did not run with an identical effectiveConfig; "
            "an A/A side must keep config constant (use a scenario file with no per-scenario profile)"
        )
    build = captures[0].get("build") or {}
    for cap in captures[1:]:
        other = cap.get("build") or {}
        # The mod jar embeds a per-packaging generatedAtUtc stamp. Compare the
        # renderer artifact and adapter, not the archive byte hash, for same-side A/A.
        if (other.get("dllSha256") != build.get("dllSha256")
                or other.get("adapter") != build.get("adapter")):
            raise ToolError(
                "captures within one side came from different builds: "
                f"{build.get('dllSha256')} vs {other.get('dllSha256')}"
            )
    if dll is not None and build.get("dllSha256") and dll.is_file():
        actual = _sha256_file(dll)
        if actual != build.get("dllSha256"):
            raise ToolError(
                "DLL hash mismatch: --dll is %s but the rows recorded %s"
                % (actual[:16], str(build.get("dllSha256"))[:16])
            )
    if args.expect_dll_sha256 and build.get("dllSha256") != args.expect_dll_sha256:
        raise ToolError(
            f"expected DLL sha256 {args.expect_dll_sha256[:16]} but rows recorded "
            f"{str(build.get('dllSha256'))[:16]}"
        )

    consistent, inconsistent = _launch_consistency(launches)
    state0 = launches[0]["state"]
    if options_path is None:
        warnings.append(
            "options.txt not found: maxFps/vsync/window/guiScale are unrecorded; "
            "pass --instance-dir, --instance-id or --options"
        )
    if diag_path is None:
        warnings.append(
            "dll-diag.log not found: the HDR10 output state is unrecorded; "
            "pass --diag-log or use --allow-unknown-state at report time"
        )
    elif _parse_hdr_evidence(diag_path, 0).get("matches") == 0:
        warnings.append(
            "dll-diag.log has no '[dx12-hdr] surface created' line: the HDR10 "
            "output state is unrecorded"
        )
    for cap in captures:
        for row_warning in cap.get("warnings") or []:
            warnings.append(f"capture {cap.get('id')}: {row_warning}")
    warnings = list(dict.fromkeys(warnings))
    manifest = {
        "schema": MANIFEST_SCHEMA,
        "side": args.side,
        "tag": args.tag,
        "created_at": _now(),
        "tool": {"path": str(Path(__file__).resolve()), "sha256": _sha256_file(Path(__file__))},
        "repo": {"root": str(repo), **_git_info(repo)},
        "scenario": {
            "path": str(scenario),
            "sha256": _sha256_file(scenario),
            "ids": expected_ids,
        },
        "overrides": args.overrides,
        "dll_requested": str(dll) if dll else None,
        "build": build,
        "config": config,
        "state": {
            "max_fps": state0.get("max_fps"),
            "max_fps_requested": state0.get("max_fps_requested"),
            "vsync": state0.get("vsync"),
            "hdr_requested": config.get("hdr"),
            "hdr_output_active": (state0.get("hdr") or {}).get("active"),
            "surface_fmt": (state0.get("hdr") or {}).get("surface_fmt"),
            "hdr_evidence": (state0.get("hdr") or {}).get("evidence"),
            "window": state0.get("window"),
            "gui_scale": state0.get("gui_scale"),
            "inactivity_fps_limit": state0.get("inactivity_fps_limit"),
            "launches_consistent": consistent,
            "inconsistencies": inconsistent,
        },
        "launches": launches,
        "captures": captures,
        "warnings": warnings,
    }
    out = Path(args.out).resolve() if args.out else bench_dir / f"parity-{args.side}-{args.tag}.manifest.json"
    _write_json(out, manifest)
    print(f"[parity-repro] wrote {out} ({len(captures)} captures, {len(launches)} launch(es))")
    if not consistent:
        print("[parity-repro] WARNING: launch state was not constant within this side; "
              "the report will be inconclusive until it is.")
    return EXIT_PASS


# ---------------------------------------------------------------------------
# report: metrics, preconditions, verdict
# ---------------------------------------------------------------------------

def _load_manifest(path: Path, expected_side: str) -> dict:
    if not path.is_file():
        raise ToolError(f"manifest not found: {path}")
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        raise ToolError(f"{path}: malformed manifest JSON: {exc}") from None
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ToolError(f"{path}: unexpected manifest schema {manifest.get('schema')!r}")
    if manifest.get("side") != expected_side:
        raise ToolError(
            f"{path}: manifest side is {manifest.get('side')!r}, expected {expected_side!r}"
        )
    if not isinstance(manifest.get("captures"), list) or not manifest["captures"]:
        raise ToolError(f"{path}: no captures in manifest")
    if len(manifest["captures"]) < 3:
        raise ToolError(
            f"{path}: {len(manifest['captures'])} capture(s); the A/A gate needs >= 3 "
            "(re-run capture with --launches 3 or a 3-scenario file)"
        )
    return manifest


def _load_image(path: Path) -> np.ndarray:
    if not path.is_file():
        raise ToolError(f"capture not found: {path}")
    with Image.open(path) as im:
        return np.asarray(im.convert("RGB"), dtype=np.float32) / 255.0


def _phase_shift(a: np.ndarray, b: np.ndarray) -> tuple[float, float]:
    """Sub-pixel (x, y) displacement that moves frame ``b`` onto frame ``a``.

    Hann-windowed whitened cross-power with a parabolic sub-pixel peak, ported
    from ``tools/foliage_water_probe.py`` / ``tools/rr_cloud_probe.py`` (the
    probe files stay read-only evidence tools; this copy keeps the gate's
    dependency surface to renderer/tools). The input tiles are 2-D luma.
    """
    a = a - a.mean()
    b = b - b.mean()
    window = np.outer(np.hanning(a.shape[0]), np.hanning(a.shape[1]))
    cross = np.fft.fft2(a * window) * np.conj(np.fft.fft2(b * window))
    normalised = cross / np.maximum(np.abs(cross), 1e-14)
    correlation = np.fft.ifft2(normalised).real
    py, px = np.unravel_index(np.argmax(correlation), correlation.shape)
    height, width = correlation.shape

    def sub(less: float, peak: float, more: float) -> float:
        denominator = less - 2.0 * peak + more
        return 0.0 if abs(denominator) < 1e-12 else 0.5 * (less - more) / denominator

    dx = sub(
        correlation[py, (px + 1) % width],
        correlation[py, px],
        correlation[py, (px - 1) % width],
    )
    dy = sub(
        correlation[(py + 1) % height, px],
        correlation[py, px],
        correlation[(py - 1) % height, px],
    )
    shift_x, shift_y = px + dx, py + dy
    if shift_x > width // 2:
        shift_x -= width
    if shift_y > height // 2:
        shift_y -= height
    return float(shift_x), float(shift_y)


def registration(
    a: np.ndarray,
    b: np.ndarray,
    grid: int = REGISTRATION_TILE_GRID,
) -> dict:
    """Registration diagnostic for one pair: per-tile shifts + median/worst.

    A camera difference is not a uniform translation (the near field barely
    moves), so the median across a 3x3 grid is the robust signal and the worst
    tile is diagnostic only. ``registered`` is the gate: median <= threshold.
    """
    if a.shape != b.shape:
        raise ToolError(f"registration: frame size mismatch {a.shape} vs {b.shape}")
    if a.ndim == 3:
        a = a.mean(2)
    if b.ndim == 3:
        b = b.mean(2)
    height, width = a.shape[:2]
    result = {
        "applicable": False,
        "method": REGISTRATION_METHOD,
        "frame": [int(width), int(height)],
        "tile_grid": [int(grid), int(grid)],
        "threshold_px": REGISTRATION_MAX_MEDIAN_TILE_PX,
        "tiles": [],
        "median_shift_px": None,
        "max_shift_px": None,
        "max_tile": None,
        "registered": False,
    }
    if width // grid < REGISTRATION_MIN_TILE_PX or height // grid < REGISTRATION_MIN_TILE_PX:
        result["reason"] = (
            "frame %dx%d is too small for a %dx%d registration tile grid "
            "(need >=%d px per tile)"
            % (width, height, grid, grid, REGISTRATION_MIN_TILE_PX)
        )
        return result

    tiles: list[dict] = []
    magnitudes: list[float] = []
    for row in range(grid):
        for col in range(grid):
            y0, y1 = row * height // grid, (row + 1) * height // grid
            x0, x1 = col * width // grid, (col + 1) * width // grid
            dx, dy = _phase_shift(a[y0:y1, x0:x1], b[y0:y1, x0:x1])
            magnitude = math.hypot(dx, dy)
            magnitudes.append(magnitude)
            tiles.append(
                {
                    "row": row,
                    "col": col,
                    "dx": round(dx, 4),
                    "dy": round(dy, 4),
                    "magnitude": round(magnitude, 4),
                }
            )

    worst = int(np.argmax(magnitudes))
    median_shift = float(np.median(magnitudes))
    result.update(
        {
            "applicable": True,
            "tiles": tiles,
            "median_shift_px": round(median_shift, 4),
            "max_shift_px": round(float(magnitudes[worst]), 4),
            "max_tile": {
                "row": tiles[worst]["row"],
                "col": tiles[worst]["col"],
                "dx": tiles[worst]["dx"],
                "dy": tiles[worst]["dy"],
            },
            "registered": median_shift <= REGISTRATION_MAX_MEDIAN_TILE_PX,
        }
    )
    return result


def _registration_pair(
    kind: str,
    label: str,
    a_cap: dict,
    b_cap: dict,
    a_img: np.ndarray,
    b_img: np.ndarray,
) -> dict:
    entry = {
        "pair": label,
        "kind": kind,
        "a": a_cap.get("order"),
        "a_id": a_cap.get("id"),
        "a_launch": a_cap.get("launch_index"),
        "b": b_cap.get("order"),
        "b_id": b_cap.get("id"),
        "b_launch": b_cap.get("launch_index"),
    }
    entry.update(registration(a_img, b_img))
    return entry


def _registration_block(
    cpp_caps: list[dict],
    rust_caps: list[dict],
    cpp_imgs: list[np.ndarray],
    rust_imgs: list[np.ndarray],
    waiver_reason: str = "",
) -> dict:
    """Registration for every same-side and cross-side pair (the A/A pipeline).

    The gate never resamples an image: a pair over the threshold makes the run
    inconclusive instead of silently correcting the camera. The only escape is
    ``--allow-registration-shift`` with a recorded reason, which marks the
    shifted pairs WAIVED (the numbers are still stored and printed).
    """
    pairs: list[dict] = []
    for side_name, caps, imgs in (
        ("cpp", cpp_caps, cpp_imgs),
        ("rust", rust_caps, rust_imgs),
    ):
        for i in range(len(imgs)):
            for j in range(i + 1, len(imgs)):
                pairs.append(
                    _registration_pair(
                        "same-side",
                        f"{side_name}[{i}] x {side_name}[{j}]",
                        caps[i],
                        caps[j],
                        imgs[i],
                        imgs[j],
                    )
                )
    for i, c_cap in enumerate(cpp_caps):
        for j, r_cap in enumerate(rust_caps):
            pairs.append(
                _registration_pair(
                    "cross-side",
                    f"cpp[{i}] x rust[{j}]",
                    c_cap,
                    r_cap,
                    cpp_imgs[i],
                    rust_imgs[j],
                )
            )

    unapplicable = [p for p in pairs if not p["applicable"]]
    misregistered = [p for p in pairs if p["applicable"] and not p["registered"]]
    medians = [p["median_shift_px"] for p in pairs if p["applicable"]]
    worst = (
        max(
            (p for p in pairs if p["applicable"]),
            key=lambda p: p["median_shift_px"],
        )
        if medians
        else None
    )
    measured_ok = not misregistered and not unapplicable
    waiver_used = bool(waiver_reason) and bool(misregistered)
    accepted = not unapplicable and (not misregistered or waiver_used)
    return {
        "method": REGISTRATION_METHOD,
        "threshold_px": REGISTRATION_MAX_MEDIAN_TILE_PX,
        "tile_grid": [REGISTRATION_TILE_GRID, REGISTRATION_TILE_GRID],
        "rule": (
            "a pair is misregistered when the median of its %d tile |shift| "
            "values exceeds %s px; the worst tile is recorded, not gated"
            % (REGISTRATION_TILE_GRID**2, REGISTRATION_MAX_MEDIAN_TILE_PX)
        ),
        "pairs": pairs,
        "counts": {
            "same_side_cpp": len(cpp_imgs) * (len(cpp_imgs) - 1) // 2,
            "same_side_rust": len(rust_imgs) * (len(rust_imgs) - 1) // 2,
            "cross_side": len(cpp_imgs) * len(rust_imgs),
        },
        "misregistered": [
            {
                "pair": p["pair"],
                "kind": p["kind"],
                "median_shift_px": p["median_shift_px"],
                "max_shift_px": p["max_shift_px"],
            }
            for p in misregistered
        ],
        "misregistered_count": len(misregistered),
        "median_of_medians_px": round(float(np.median(medians)), 4) if medians else None,
        "worst_median_px": round(float(worst["median_shift_px"]), 4) if worst else None,
        "worst_pair": worst["pair"] if worst else None,
        "measured_ok": measured_ok,
        "ok": accepted,
        "accepted": accepted,
        "waiver": {
            "allowed": bool(waiver_reason),
            "used": waiver_used,
            "reason": waiver_reason or None,
        },
    }


def _registration_check(block: dict) -> dict:
    pairs = block["pairs"]
    if block["measured_ok"]:
        detail = (
            "all %d pairs registered (median tile |shift| <= %s px; worst median %s px on %s)"
            % (
                len(pairs),
                _fmt(block["threshold_px"], 2),
                _fmt(block["worst_median_px"], 4),
                block["worst_pair"],
            )
        )
        return {"name": "registration", "ok": True, "detail": detail}
    unapplicable = [p for p in pairs if not p["applicable"]]
    if unapplicable:
        detail = (
            "cannot register %d/%d pairs: %s"
            % (len(unapplicable), len(pairs), unapplicable[0].get("reason"))
        )
        return {"name": "registration", "ok": False, "detail": detail}
    if block["waiver"]["used"]:
        detail = (
            "WAIVED by --allow-registration-shift: %s. Misregistered pair(s): %s"
            % (
                block["waiver"]["reason"],
                ", ".join(
                    "%s median %s px" % (m["pair"], _fmt(m["median_shift_px"], 3))
                    for m in block["misregistered"]
                ),
            )
        )
        return {"name": "registration", "ok": True, "detail": detail}
    detail = (
        "%d/%d pairs misregistered (median tile |shift| > %s px): %s. "
        "The harness camPose field is the requested pose, not a registration "
        "proof. Re-capture the named pair at the same pose; pass "
        "--allow-registration-shift \"<reason>\" only to accept the shifted "
        "pairs explicitly."
        % (
            block["misregistered_count"],
            len(pairs),
            _fmt(block["threshold_px"], 2),
            "; ".join(
                "%s median %s px (worst %s px)"
                % (
                    m["pair"],
                    _fmt(m["median_shift_px"], 3),
                    _fmt(m["max_shift_px"], 3),
                )
                for m in block["misregistered"]
            ),
        )
    )
    return {"name": "registration", "ok": False, "detail": detail}


def _roi_names(partition: dict | None) -> list[str]:
    names = list(ROIS)
    if partition is not None:
        names.append("masked")
        for name in partition["region_order"]:
            if partition["areas_pct"][name] > 0.0:
                names.append(name)
    return names


def _pair_metrics(a: np.ndarray, b: np.ndarray, partition: dict | None = None) -> dict:
    from parity_compare import metrics, region_metrics, roi  # the gate's own metric code

    result = {
        "whole": metrics(a, b),
        "wall": metrics(roi(a, *WALL_ROI), roi(b, *WALL_ROI)),
        "sky": metrics(roi(a, *SKY_ROI), roi(b, *SKY_ROI)),
    }
    if partition is not None:
        masked = region_metrics(a, b, partition)
        result["masked"] = masked["masked"]
        result["regions"] = masked["regions"]
    return result


def _pair_public(m: dict, partition: dict | None) -> dict:
    """The per-pair metric subset stored in the report (keeps the JSON small)."""
    out = {
        "whole": m["whole"],
        "wall": m["wall"],
        "sky": m["sky"],
    }
    if partition is not None:
        out["masked"] = m["masked"]
        for name, stats in m["regions"].items():
            out[name] = stats
    return out


def _summarize_metrics(pairs: list[dict], roi_names: list[str]) -> dict:
    stats = {}
    for roi_name in roi_names:
        values = [p[roi_name] for p in pairs if roi_name in p]
        entry = {
            metric: _summary([v[metric] for v in values])
            for metric in ("psnr", "mae", "pct_gt_005")
        }
        if values and "sse_share_pct" in values[0]:
            entry["sse_share_pct"] = _summary([v["sse_share_pct"] for v in values])
        stats[roi_name] = entry
    return stats


def _aa_block(
    captures: list[dict],
    images: list[np.ndarray],
    partition: dict | None = None,
) -> dict:
    pairs = []
    for i in range(len(captures)):
        for j in range(i + 1, len(captures)):
            m = _pair_metrics(images[i], images[j], partition)
            entry = {
                "a": i,
                "b": j,
                "a_id": captures[i].get("id"),
                "b_id": captures[j].get("id"),
                "a_launch": captures[i].get("launch_index"),
                "b_launch": captures[j].get("launch_index"),
            }
            entry.update(_pair_public(m, partition))
            pairs.append(entry)
    return {"pairs": pairs, "roi": _summarize_metrics(pairs, _roi_names(partition))}


def _cross_block(
    cpp_caps: list[dict],
    rust_caps: list[dict],
    cpp_imgs: list[np.ndarray],
    rust_imgs: list[np.ndarray],
    max_tris_delta: float,
    partition: dict | None = None,
) -> dict:
    pairs = []
    for i, c_cap in enumerate(cpp_caps):
        for j, r_cap in enumerate(rust_caps):
            if cpp_imgs[i].shape != rust_imgs[j].shape:
                pairs.append(
                    {
                        "cpp": i, "rust": j,
                        "cpp_id": c_cap.get("id"), "rust_id": r_cap.get("id"),
                        "valid": False,
                        "invalid_reason": "capture size mismatch: %s vs %s"
                        % (cpp_imgs[i].shape[:2], rust_imgs[j].shape[:2]),
                        "content_ok": False,
                    }
                )
                continue
            content_ok, content_reason = _content_pair_ok(c_cap, r_cap, max_tris_delta)
            m = _pair_metrics(cpp_imgs[i], rust_imgs[j], partition)
            entry = {
                "cpp": i, "rust": j,
                "cpp_id": c_cap.get("id"), "rust_id": r_cap.get("id"),
                "valid": content_ok,
                "content_ok": content_ok,
                "content_reason": content_reason,
                "tris_ratio": _tris_ratio(c_cap, r_cap),
            }
            entry.update(_pair_public(m, partition))
            pairs.append(entry)
    valid = [p for p in pairs if p.get("valid")]
    return {
        "pairs": pairs,
        "valid_pairs": len(valid),
        "total_pairs": len(pairs),
        "stats": _summarize_metrics(valid, _roi_names(partition)),
    }


def _tris_ratio(c_cap: dict, r_cap: dict):
    c = (c_cap.get("scene") or {}).get("tris")
    r = (r_cap.get("scene") or {}).get("tris")
    if not c or not r:
        return None
    return float(c) / float(r)


def _content_pair_ok(c_cap: dict, r_cap: dict, max_tris_delta: float) -> tuple[bool, str]:
    cs = c_cap.get("scene") or {}
    rs = r_cap.get("scene") or {}
    c_on, r_on = bool(cs.get("applicable")), bool(rs.get("applicable"))
    if not c_on and not r_on:
        return True, "RT scene not built on either side (RT off); pose/time identity is the content check"
    if c_on != r_on:
        return False, "one side built an RT scene and the other did not (TLAS/streaming mismatch)"
    c_tris, r_tris = cs.get("tris"), rs.get("tris")
    if not c_tris or not r_tris:
        return False, "missing triangle count on a side with a built TLAS"
    ratio = float(c_tris) / float(r_tris)
    ok = abs(ratio - 1.0) <= max_tris_delta
    return ok, "tris ratio %.4f (limit +-%.1f%%)" % (ratio, max_tris_delta * 100.0)


def _mask_three_sample(manifest: dict) -> dict:
    out = {}
    for field in ("raw", "hand", "resolved"):
        per_capture = []
        all_values: list[float] = []
        for cap in manifest["captures"]:
            entry = (cap.get("mask") or {}).get(field) or {}
            values = entry.get("values") or []
            if values:
                per_capture.append(float(entry.get("mean")))
                all_values.extend(float(v) for v in values)
        out[field] = {
            "applicable": bool(per_capture),
            "captures": len(per_capture),
            "samples": len(all_values),
            "capture_means": per_capture,
            "mean": (sum(all_values) / len(all_values)) if all_values else None,
            "capture_range": (max(per_capture) - min(per_capture)) if len(per_capture) > 1 else None,
            "last_values": [
                ((cap.get("mask") or {}).get(field) or {}).get("last")
                for cap in manifest["captures"]
            ],
        }
    return out


def _radiance_three_sample(manifest: dict) -> dict:
    entries = [cap.get("radiance") or {} for cap in manifest["captures"]]
    usable = [e for e in entries if e.get("applicable") and e.get("meanRaw") is not None]
    means = [float(e["meanRaw"]) for e in usable]
    coverages = [float(e["coverage_pct"]) for e in usable if e.get("coverage_pct") is not None]
    ratios = [float(e["ratio_means"]) for e in usable if e.get("ratio_means") is not None]
    return {
        "applicable": bool(usable),
        "captures": len(usable),
        "meanRaw_values": means,
        "meanRaw": (sum(means) / len(means)) if means else None,
        "meanRaw_range": (max(means) - min(means)) if len(means) > 1 else None,
        "meanRaw_rel_range": (
            (max(means) - min(means)) / (sum(means) / len(means))
            if len(means) > 1 and sum(means) != 0 else None
        ),
        "coverage_values": coverages,
        "coverage_pct": (sum(coverages) / len(coverages)) if coverages else None,
        "ratio_means_values": ratios,
        "ratio_means": (sum(ratios) / len(ratios)) if ratios else None,
        "last_values": [e.get("meanRaw") for e in entries],
        "not_applicable": [e.get("reason") for e in entries if not e.get("applicable")],
    }


def _statistics_block(cpp: dict, rust: dict) -> dict:
    cpp_mask = _mask_three_sample(cpp)
    rust_mask = _mask_three_sample(rust)
    cpp_rad = _radiance_three_sample(cpp)
    rust_rad = _radiance_three_sample(rust)

    mask = {}
    for field in ("raw", "hand", "resolved"):
        c = cpp_mask[field]
        r = rust_mask[field]
        delta = None
        rel = None
        if c["mean"] is not None and r["mean"] is not None:
            delta = r["mean"] - c["mean"]
            rel = (delta / c["mean"] * 100.0) if c["mean"] != 0 else None
        aa_range = max(
            [x for x in (c["capture_range"], r["capture_range"]) if x is not None],
            default=None,
        )
        mask[field] = {
            "cpp": c,
            "rust": r,
            "delta": delta,
            "relative_pct": rel,
            "aa_capture_range": aa_range,
            "outside_aa_range": (
                abs(delta) > aa_range if (delta is not None and aa_range is not None) else None
            ),
        }

    radiance = {"cpp": cpp_rad, "rust": rust_rad}
    if cpp_rad["applicable"] and rust_rad["applicable"]:
        delta = rust_rad["meanRaw"] - cpp_rad["meanRaw"]
        rel = (delta / cpp_rad["meanRaw"] * 100.0) if cpp_rad["meanRaw"] else None
        aa_rel = max(
            [x for x in (cpp_rad["meanRaw_rel_range"], rust_rad["meanRaw_rel_range"])
             if x is not None],
            default=None,
        )
        radiance.update(
            {
                "delta": delta,
                "relative_pct": rel,
                "aa_relative_range": aa_rel,
                "outside_aa_range": (
                    abs(rel) > aa_rel * 100.0 if (rel is not None and aa_rel is not None) else None
                ),
            }
        )
    return {"mask": mask, "radiance": radiance}


def _check(checks: list[dict], name: str, ok: bool, detail: str = "") -> None:
    checks.append({"name": name, "ok": bool(ok), "detail": detail})


def _iou(a: np.ndarray, b: np.ndarray) -> float:
    union = int(np.logical_or(a, b).sum())
    if union == 0:
        return 1.0
    return float(np.logical_and(a, b).sum()) / float(union)


def _mask_block(
    cpp_imgs: list[np.ndarray], rust_imgs: list[np.ndarray]
) -> tuple[dict, dict]:
    """Build the dynamic-pose partition and its content/agreement preconditions.

    The template is the per-pixel median of every capture on both sides, exactly
    as in docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md. Per-side templates are built
    only to test that both renderers agree on the scene partition; the metrics
    use the shared template's keep mask so both sides are measured on the same
    pixel footprint.
    """
    from parity_compare import classify_regions, mask_sha256, median_template

    try:
        shared = classify_regions(median_template(cpp_imgs + rust_imgs))
        cpp_part = classify_regions(median_template(cpp_imgs))
        rust_part = classify_regions(median_template(rust_imgs))
    except Exception as exc:  # RegionError or shape mismatch; refuse, never guess
        raise ToolError(f"cannot build the dynamic-pose region mask: {exc}") from None

    checks: list[dict] = []
    frame = tuple(shared["frame"])
    _check(
        checks, "mask_frame",
        tuple(cpp_part["frame"]) == frame and tuple(rust_part["frame"]) == frame,
        "shared %dx%d, cpp %dx%d, rust %dx%d"
        % (frame[0], frame[1], cpp_part["frame"][0], cpp_part["frame"][1],
           rust_part["frame"][0], rust_part["frame"][1]),
    )
    lo, hi = MASK_KEPT_PCT_RANGE
    kept = shared["kept_pct"]
    _check(
        checks, "mask_kept_fraction",
        lo <= kept <= hi,
        "kept %.2f%% of the frame (need %.0f-%.0f%%); excluded cloud+%dpx halo, foliage, HUD"
        % (kept, lo, hi, shared["halo_px"]),
    )
    for name, minimum in MASK_CONTENT_MIN_PCT.items():
        area = shared["areas_pct"][name]
        _check(
            checks, f"mask_content_{name}",
            area >= minimum,
            "shared template %s area %.2f%% (need >= %.1f%%; calibrated pose composition)"
            % (name, area, minimum),
        )
    ious = {
        "cloud": _iou(cpp_part["classes"]["cloud"], rust_part["classes"]["cloud"]),
        "foliage": _iou(cpp_part["classes"]["foliage"], rust_part["classes"]["foliage"]),
        "water": _iou(cpp_part["classes"]["water"], rust_part["classes"]["water"]),
        "keep": _iou(cpp_part["keep"], rust_part["keep"]),
    }
    for name, minimum in MASK_IOU_MIN.items():
        _check(
            checks, f"mask_cross_{name}_iou",
            ious[name] >= minimum,
            "cpp x rust %s IoU %.3f (need >= %.2f); a different scene moves this"
            % (name, ious[name], minimum),
        )
    area_ratio = {
        "cloud": (cpp_part["areas_pct"]["cloud"] / rust_part["areas_pct"]["cloud"]
                  if rust_part["areas_pct"]["cloud"] else None),
        "foliage": (cpp_part["areas_pct"]["foliage"] / rust_part["areas_pct"]["foliage"]
                    if rust_part["areas_pct"]["foliage"] else None),
    }
    for name, (lower, upper) in MASK_AREA_RATIO_RANGE.items():
        ratio = area_ratio[name]
        _check(
            checks, f"mask_cross_{name}_area",
            ratio is not None and lower <= ratio <= upper,
            "cpp/rust %s area ratio %s (need %.2f-%.2f)"
            % (name, _fmt(ratio, 3), lower, upper),
        )
    shared_keep_iou = {
        "cpp": _iou(cpp_part["keep"], shared["keep"]),
        "rust": _iou(rust_part["keep"], shared["keep"]),
    }
    for side_name, iou in shared_keep_iou.items():
        _check(
            checks, f"mask_shared_keep_{side_name}",
            iou >= MASK_SHARED_KEEP_IOU_MIN,
            "%s keep mask vs shared keep mask IoU %.3f (need >= %.2f)"
            % (side_name, iou, MASK_SHARED_KEEP_IOU_MIN),
        )

    def side_public(part: dict) -> dict:
        return {
            "areas_pct": part["areas_pct"],
            "excluded_pct": part["excluded_pct"],
            "kept_pct": part["kept_pct"],
            "keep_sha256": mask_sha256(part["keep"]),
        }

    block = {
        "method": shared["method"],
        "halo_px": shared["halo_px"],
        "frame": [frame[0], frame[1]],
        "excluded_regions": list(shared["excluded_regions"]),
        "template_captures": len(cpp_imgs) + len(rust_imgs),
        "shared": side_public(shared),
        "sides": {"cpp": side_public(cpp_part), "rust": side_public(rust_part)},
        "agreement": {
            "iou": ious,
            "area_ratio": area_ratio,
            "shared_keep_iou": shared_keep_iou,
        },
        "checks": checks,
        "ok": all(c["ok"] for c in checks),
        "thresholds": {
            "content_min_pct": dict(MASK_CONTENT_MIN_PCT),
            "kept_pct_range": list(MASK_KEPT_PCT_RANGE),
            "iou_min": dict(MASK_IOU_MIN),
            "area_ratio_range": {k: list(v) for k, v in MASK_AREA_RATIO_RANGE.items()},
            "shared_keep_iou_min": MASK_SHARED_KEEP_IOU_MIN,
        },
    }
    return block, shared


def _config_diff(cpp_cfg: dict, rust_cfg: dict) -> list[dict]:
    keys = sorted(set(cpp_cfg) | set(rust_cfg))
    diffs = []
    for key in keys:
        c = str(cpp_cfg.get(key, "<missing>")).strip()
        r = str(rust_cfg.get(key, "<missing>")).strip()
        if c != r:
            diffs.append({"key": key, "cpp": c, "rust": r})
    return diffs


def _state_checks(cpp: dict, rust: dict, allow_unknown: bool) -> list[dict]:
    checks: list[dict] = []
    cs, rs = cpp.get("state") or {}, rust.get("state") or {}
    fields = [
        ("max_fps", "frame cap (options.txt maxFps)"),
        ("vsync", "vsync (options.txt enableVsync)"),
        ("hdr_requested", "HDR requested (hdr=)"),
        ("hdr_output_active", "HDR10 output active"),
        ("window", "window (overrideWidth x overrideHeight)"),
        ("gui_scale", "guiScale"),
    ]
    for key, label in fields:
        c, r = cs.get(key), rs.get(key)
        if c is None or r is None:
            if key == "hdr_output_active" and (c is not None or r is not None):
                _check(checks, key, False,
                       f"{label} known on one side only: "
                       f"cpp={_state_cell(c)} rust={_state_cell(r)}")
            elif allow_unknown:
                _check(checks, key, True,
                       f"{label} unknown (allowed): "
                       f"cpp={_state_cell(c)} rust={_state_cell(r)}")
            else:
                _check(checks, key, False, f"{label} not recorded "
                       f"(cpp={_state_cell(c)} rust={_state_cell(r)}); "
                       "pass --options/--instance-dir/--diag-log or --allow-unknown-state")
            continue
        _check(checks, key, c == r,
               f"{label}: cpp={_state_cell(c)} rust={_state_cell(r)}")

    for side_name, manifest in (("cpp", cpp), ("rust", rust)):
        state = manifest.get("state") or {}
        _check(
            checks, f"{side_name}_launches_consistent",
            bool(state.get("launches_consistent", True)),
            "; ".join(state.get("inconsistencies") or []),
        )
    return checks


def _scene_checks(cpp: dict, rust: dict, checks: list[dict],
                  allow_missing_mask: bool = False) -> None:
    c_caps, r_caps = cpp["captures"], rust["captures"]
    _check(checks, "capture_count", len(c_caps) >= 3 and len(r_caps) >= 3,
           f"cpp={len(c_caps)} rust={len(r_caps)} (need >=3 per side)")
    _check(checks, "capture_count_equal", len(c_caps) == len(r_caps),
           f"cpp={len(c_caps)} rust={len(r_caps)}")
    ids_cpp = [str(c.get("id")) for c in c_caps]
    ids_rust = [str(c.get("id")) for c in r_caps]
    _check(checks, "scenario_ids", ids_cpp == ids_rust,
           f"cpp={ids_cpp} rust={ids_rust}")

    dims_cpp = sorted({(c.get("width"), c.get("height")) for c in c_caps})
    dims_rust = sorted({(c.get("width"), c.get("height")) for c in r_caps})
    _check(checks, "capture_dims", dims_cpp == dims_rust and len(dims_cpp) == 1,
           f"cpp={dims_cpp} rust={dims_rust}")

    # Same pose/time/sun on every capture of both sides. A 0.15 deg sun tolerance
    # matches the harness's own 'sun mismatch' warning.
    def pose_vals(caps, key):
        vals = []
        for cap in caps:
            v = cap.get(key)
            if isinstance(v, str) and v != "n/a":
                try:
                    vals.append(tuple(float(x) for x in v.split(",")))
                except ValueError:
                    vals.append(v)
            else:
                vals.append(v)
        return vals

    for key in ("poseRequested", "camPose"):
        c_vals = pose_vals(c_caps, key)
        r_vals = pose_vals(r_caps, key)
        same = len(set(c_vals)) == 1 and len(set(r_vals)) == 1 and c_vals[0] == r_vals[0]
        if not same and isinstance(c_vals[0], tuple) and isinstance(r_vals[0], tuple):
            same = all(abs(a - b) <= 0.01 for a, b in zip(c_vals[0], r_vals[0]))
        _check(checks, f"scene_{key}", same,
               f"cpp=[{_unique(c_vals)}] rust=[{_unique(r_vals)}]")

    times = {c.get("worldTime") for c in c_caps} | {c.get("worldTime") for c in r_caps}
    _check(checks, "scene_worldTime", len(times) == 1, f"worldTime values={sorted(times, key=str)}")
    suns = [float(c["sunDeg"]) for c in c_caps + r_caps if c.get("sunDeg") is not None]
    sun_ok = len(suns) == 0 or (max(suns) - min(suns) <= 0.15)
    _check(checks, "scene_sunDeg", sun_ok, f"sunDeg range={_fmt(max(suns) - min(suns), 3) if suns else 'n/a'}")

    scenario_cpp = (cpp.get("scenario") or {}).get("sha256")
    scenario_rust = (rust.get("scenario") or {}).get("sha256")
    _check(checks, "scenario_file", scenario_cpp == scenario_rust and bool(scenario_cpp),
           f"cpp={str(scenario_cpp)[:16]} rust={str(scenario_rust)[:16]}")

    for side_name, manifest in (("cpp", cpp), ("rust", rust)):
        rt_requested = str((manifest.get("config") or {}).get("rt_shadows", "")).strip() == "1"
        missing = [c.get("id") for c in manifest["captures"]
                   if rt_requested and not (c.get("scene") or {}).get("applicable")]
        detail = ("rt_shadows=1 but no built TLAS on: " + ", ".join(map(str, missing))
                  if missing else "ok")
        _check(checks, f"{side_name}_rt_scene_built", not missing, detail)

    # If the mask series is empty while RT is requested, the row has no mask
    # evidence and the mask statistic would be silently absent.
    for side_name, manifest in (("cpp", cpp), ("rust", rust)):
        rt_requested = str((manifest.get("config") or {}).get("rt_shadows", "")).strip() == "1"
        empty = [c.get("id") for c in manifest["captures"]
                 if rt_requested and not ((c.get("mask") or {}).get("raw") or {}).get("applicable")]
        detail = ("rt_shadows=1 but maskRaw is empty on: " + ", ".join(map(str, empty))
                  if empty else "ok")
        if empty and allow_missing_mask:
            _check(checks, f"{side_name}_mask_present", True,
                   detail + " (allowed: image-derived gate; diagnostic readback absent)")
        else:
            _check(checks, f"{side_name}_mask_present", not empty, detail)


def _png_hash_checks(cpp: dict, rust: dict, checks: list[dict]) -> None:
    for side_name, manifest in (("cpp", cpp), ("rust", rust)):
        for cap in manifest["captures"]:
            path = Path(cap["png"])
            if not path.is_file():
                _check(checks, f"{side_name}_png_{cap['order']}", False, f"missing {path}")
                continue
            actual = _sha256_file(path)
            _check(
                checks, f"{side_name}_png_{cap['order']}",
                actual == cap.get("png_sha256"),
                f"{path.name}: manifest={str(cap.get('png_sha256'))[:16]} actual={actual[:16]}",
            )


def _gate_checks(gate: dict, aa_floor: dict, cross: dict, margin_db: float) -> tuple[list[dict], list[str]]:
    checks: list[dict] = []
    mismatches: list[str] = []
    for spec in gate["checks"]:
        roi_name = spec["roi"]
        metric = spec["metric"]
        threshold = float(spec["value"])
        observed = ((cross.get("stats") or {}).get(roi_name) or {}).get(metric)
        observed_median = observed["median"] if observed else None
        floor = aa_floor[roi_name]
        if metric == "psnr":
            op = spec["op"]
            passed = observed_median is not None and observed_median >= threshold
            noise_ok = floor["psnr"] is not None and threshold <= floor["psnr"] - margin_db
            noise_detail = (
                f"threshold {threshold:.2f} dB vs A/A floor {_fmt(floor['psnr'], 2)} dB "
                f"(needs >= {margin_db:.1f} dB below the floor)"
            )
        elif metric == "mae":
            op = spec["op"]
            passed = observed_median is not None and observed_median <= threshold
            noise_ok = floor["mae"] is not None and threshold >= floor["mae"]
            noise_detail = (
                f"threshold {threshold:.5f} vs A/A floor {_fmt(floor['mae'], 5)} "
                "(threshold must be at least the repeat noise)"
            )
        else:
            op = spec["op"]
            passed = observed_median is not None and observed_median <= threshold
            noise_ok = floor["pct_gt_005"] is not None and threshold >= floor["pct_gt_005"]
            noise_detail = (
                f"threshold {threshold:.3f}% vs A/A floor {_fmt(floor['pct_gt_005'], 3)}%"
            )
        checks.append(
            {
                "roi": roi_name,
                "metric": metric,
                "op": op,
                "threshold": threshold,
                "observed_median": observed_median,
                "observed_range": observed["range"] if observed else None,
                "pass": bool(passed),
                "threshold_above_noise": bool(noise_ok),
                "noise_detail": noise_detail,
            }
        )
        if not noise_ok:
            mismatches.append(
                f"{roi_name}.{metric} threshold {threshold:g} is inside the A/A noise "
                f"({noise_detail})"
            )
    return checks, mismatches


def _verdict(
    gate: dict,
    checks: list[dict],
    gate_checks: list[dict],
    noise_mismatches: list[str],
    aa_floor: dict,
    cross: dict,
    margin_db: float,
) -> tuple[str, list[str]]:
    failed_pre = [c for c in checks if not c["ok"]]
    reasons: list[str] = []
    if failed_pre:
        reasons.extend(f"precondition failed: {c['name']}: {c['detail']}" for c in failed_pre)
        return "inconclusive", reasons

    # Every PSNR-gated ROI must have an A/A floor at least min_aa_psnr.
    gated_psnr_rois = {c["roi"] for c in gate["checks"] if c["metric"] == "psnr"}
    if not gated_psnr_rois:
        gated_psnr_rois = {gate["primary_roi"]}
    for roi_name in sorted(gated_psnr_rois):
        floor = aa_floor[roi_name]["psnr"]
        if floor is None or floor < gate["min_aa_psnr"]:
            reasons.append(
                f"A/A floor on {roi_name} is {_fmt(floor, 2)} dB, below the required "
                f"{gate['min_aa_psnr']:.1f} dB: the measurement cannot certify a gate"
            )
    if reasons:
        return "inconclusive", reasons

    if noise_mismatches:
        reasons.extend(noise_mismatches)
        return "inconclusive", reasons

    if gate["kind"] == "informational":
        primary = gate["primary_roi"]
        floor = aa_floor[primary]["psnr"]
        observed = cross["stats"][primary]["psnr"]["median"]
        gap = floor - observed
        if gap >= margin_db:
            reasons.append(
                f"{primary} A/A floor {floor:.2f} dB vs cross-vendor {observed:.2f} dB: "
                f"the {gap:.2f} dB difference is outside the noise floor, so it is attributable "
                "to the renderers (no parity threshold is applied by this gate)"
            )
            return "pass", reasons
        reasons.append(
            f"{primary} A/A floor {floor:.2f} dB vs cross-vendor {observed:.2f} dB: "
            f"only {gap:.2f} dB apart, inside the {margin_db:.1f} dB margin - the cross number "
            "is indistinguishable from same-renderer noise"
        )
        return "inconclusive", reasons

    failures = [c for c in gate_checks if not c["pass"]]
    if failures:
        for c in failures:
            reasons.append(
                f"{_roi_label(c['roi'])}.{c['metric']} observed "
                f"{_fmt_metric(c['metric'], c['observed_median'])} "
                f"misses {c['op']} {c['threshold']:g}"
            )
        return "fail", reasons

    for c in gate_checks:
        reasons.append(
            f"{_roi_label(c['roi'])}.{c['metric']} observed "
            f"{_fmt_metric(c['metric'], c['observed_median'])} "
            f"{c['op']} {c['threshold']:g} (median of the valid cross-vendor pairs)"
        )
    noise_dominated = []
    for roi_name in sorted({c["roi"] for c in gate_checks}):
        floor = aa_floor[roi_name]["psnr"]
        observed = cross["stats"][roi_name]["psnr"]["median"]
        if observed is not None and floor is not None and observed >= floor - margin_db:
            noise_dominated.append(roi_name)
    if noise_dominated:
        reasons.append(
            "note: on " + ", ".join(_roi_label(name) for name in noise_dominated)
            + " the cross-vendor PSNR is within "
            f"{margin_db:.1f} dB of the A/A floor, so the value is a similarity bound, not "
            "an attributable per-renderer delta"
        )
    return "pass", reasons


def _gate_public(gate_name: str) -> dict:
    gate = GATES[gate_name]
    return {
        "name": gate_name,
        "label": gate["label"],
        "kind": gate["kind"],
        "masked": bool(gate.get("masked")),
        "checks": gate["checks"],
        "min_aa_psnr": gate["min_aa_psnr"],
        "primary_roi": gate["primary_roi"],
    }


def cmd_report(args: argparse.Namespace) -> int:
    if args.gate not in GATES:
        raise ToolError(f"unknown gate {args.gate!r}; choose from {', '.join(GATES)}")
    gate = GATES[args.gate]
    margin_db = float(args.margin_db)
    max_tris_delta = float(args.max_tris_delta)
    allow_unknown = bool(args.allow_unknown_state)
    waiver_reason = " ".join(str(args.allow_registration_shift or "").split())
    if args.allow_registration_shift and not waiver_reason:
        raise ToolError(
            "--allow-registration-shift needs a non-empty reason, e.g. "
            '--allow-registration-shift "capture r2 was taken with a known camera offset"'
        )
    if len(waiver_reason) > REGISTRATION_WAIVER_MAX_CHARS:
        raise ToolError(
            "--allow-registration-shift reason is %d characters; the limit is %d. "
            "Record the long explanation in the report file and keep the CLI reason short."
            % (len(waiver_reason), REGISTRATION_WAIVER_MAX_CHARS)
        )

    cpp = _load_manifest(Path(args.cpp), "cpp")
    rust = _load_manifest(Path(args.rust), "rust")

    cpp_imgs = []
    rust_imgs = []
    for cap in cpp["captures"]:
        img = _load_image(Path(cap["png"]))
        if (img.shape[1], img.shape[0]) != (cap.get("width"), cap.get("height")):
            raise ToolError(
                f"{cap['png']}: decoded size {img.shape[1]}x{img.shape[0]} does not match "
                f"manifest {cap.get('width')}x{cap.get('height')}"
            )
        cpp_imgs.append(img)
    for cap in rust["captures"]:
        img = _load_image(Path(cap["png"]))
        if (img.shape[1], img.shape[0]) != (cap.get("width"), cap.get("height")):
            raise ToolError(
                f"{cap['png']}: decoded size {img.shape[1]}x{img.shape[0]} does not match "
                f"manifest {cap.get('width')}x{cap.get('height')}"
            )
        rust_imgs.append(img)
    for side_name, imgs in (("cpp", cpp_imgs), ("rust", rust_imgs)):
        shapes = {img.shape for img in imgs}
        if len(shapes) > 1:
            raise ToolError(
                f"{side_name}: captures within the side have different sizes {sorted(shapes)}; "
                "an A/A side must use one window size"
            )

    # Registration precondition: computed on the raw captures, before any metric,
    # and never corrected (a pair is refused, not resampled).
    registration_block = _registration_block(
        cpp["captures"], rust["captures"], cpp_imgs, rust_imgs, waiver_reason
    )
    checks: list[dict] = []
    checks.append(_registration_check(registration_block))
    _scene_checks(cpp, rust, checks, allow_missing_mask=bool(args.allow_missing_mask))
    _png_hash_checks(cpp, rust, checks)
    checks.extend(_state_checks(cpp, rust, allow_unknown))

    cpp_cfg = dict(cpp.get("config") or {})
    rust_cfg = dict(rust.get("config") or {})
    config_diffs = _config_diff(cpp_cfg, rust_cfg)
    _check(checks, "effectiveConfig", not config_diffs,
           "differing keys: " + ", ".join(d["key"] for d in config_diffs) if config_diffs else "identical")

    cpp_build = cpp.get("build") or {}
    rust_build = rust.get("build") or {}
    jar_cpp = cpp_build.get("jarSha256")
    jar_rust = rust_build.get("jarSha256")
    jar_name_cpp = cpp_build.get("jarName")
    jar_name_rust = rust_build.get("jarName")
    _check(checks, "mod_jar", bool(jar_name_cpp) and jar_name_cpp == jar_name_rust,
           f"cpp={jar_name_cpp!r} rust={jar_name_rust!r} "
           f"(hashes cpp={str(jar_cpp)[:16]} rust={str(jar_rust)[:16]}; "
           "generatedAtUtc makes archive bytes non-reproducible)")
    adapter_cpp = cpp_build.get("adapter")
    adapter_rust = rust_build.get("adapter")
    _check(checks, "adapter", bool(adapter_cpp) and adapter_cpp == adapter_rust,
           f"cpp={adapter_cpp!r} rust={adapter_rust!r}")

    overrides_cpp = cpp.get("overrides")
    overrides_rust = rust.get("overrides")
    _check(checks, "overrides", overrides_cpp == overrides_rust,
           f"cpp={overrides_cpp!r} rust={overrides_rust!r}")

    partition = None
    mask_block = None
    if gate.get("masked"):
        shapes = {img.shape for img in cpp_imgs + rust_imgs}
        if len(shapes) != 1:
            raise ToolError(
                f"masked gate needs one capture size on both sides, got {sorted(shapes)}"
            )
        mask_block, partition = _mask_block(cpp_imgs, rust_imgs)
        checks.extend(mask_block["checks"])

    cpp_aa = _aa_block(cpp["captures"], cpp_imgs, partition)
    rust_aa = _aa_block(rust["captures"], rust_imgs, partition)
    aa_floor = {}
    for roi_name in _roi_names(partition):
        aa_floor[roi_name] = {
            "psnr": min(cpp_aa["roi"][roi_name]["psnr"]["min"],
                        rust_aa["roi"][roi_name]["psnr"]["min"]),
            "mae": max(cpp_aa["roi"][roi_name]["mae"]["max"],
                       rust_aa["roi"][roi_name]["mae"]["max"]),
            "pct_gt_005": max(cpp_aa["roi"][roi_name]["pct_gt_005"]["max"],
                              rust_aa["roi"][roi_name]["pct_gt_005"]["max"]),
        }

    cross = _cross_block(
        cpp["captures"], rust["captures"], cpp_imgs, rust_imgs, max_tris_delta, partition
    )
    if cross["valid_pairs"] < args.min_valid_pairs:
        reasons = sorted(
            {
                p.get("invalid_reason") or p.get("content_reason") or "not content-valid"
                for p in cross["pairs"]
                if not p.get("valid")
            }
        )[:3]
        _check(checks, "content_pairs", False,
               f"only {cross['valid_pairs']}/{cross['total_pairs']} cross pairs are content-valid "
               f"(need >= {args.min_valid_pairs}); scene content differs, so image metrics are not "
               f"parity. e.g. " + "; ".join(reasons))
    else:
        _check(checks, "content_pairs", True,
               f"{cross['valid_pairs']}/{cross['total_pairs']} cross pairs content-valid")

    gate_checks, noise_mismatches = _gate_checks(gate, aa_floor, cross, margin_db)
    verdict, reasons = _verdict(gate, checks, gate_checks, noise_mismatches, aa_floor, cross, margin_db)
    exit_code = {"pass": EXIT_PASS, "fail": EXIT_FAIL, "inconclusive": EXIT_INCONCLUSIVE}[verdict]

    informational = None
    if gate.get("masked"):
        # The whole-frame number and the excluded classes are always reported,
        # never gated: cloud rendering and cutout-leaf lighting are the tracked
        # non-opaque-material deltas. Keeping them visible is what stops the
        # mask from hiding a regression instead of scoping it.
        region_stats = {
            name: cross["stats"][name]
            for name in partition["region_order"]
            if name in cross["stats"]
        }
        informational = {
            "gated_roi": "masked",
            "whole": cross["stats"]["whole"],
            "masked_floor": aa_floor["masked"],
            "regions": region_stats,
            "excluded_regions": list(partition["excluded_regions"]),
            "note": "whole-frame and per-region numbers are informational; only the "
                    "masked ROI is gated",
        }
        whole_stat = cross["stats"]["whole"]["psnr"]
        masked_stat = cross["stats"]["masked"]["psnr"]
        whole_psnr = whole_stat["median"] if whole_stat else None
        masked_psnr = masked_stat["median"] if masked_stat else None
        if whole_psnr is None or masked_psnr is None:
            reasons.append(
                "informational (not gated): no content-valid cross pairs, so the whole-frame "
                "and region numbers are unavailable"
            )
        else:
            reasons.append(
                "informational (not gated): whole-frame %.2f dB; cloud %s dB, foliage %s dB, "
                "HUD %s dB"
                % (
                    whole_psnr,
                    _fmt(cross["stats"].get("cloud", {}).get("psnr", {}).get("median"), 2),
                    _fmt(cross["stats"].get("foliage", {}).get("psnr", {}).get("median"), 2),
                    _fmt(cross["stats"].get("hud", {}).get("psnr", {}).get("median"), 2),
                )
            )
            gap = aa_floor["masked"]["psnr"] - masked_psnr
            if verdict == "pass" and gap > margin_db:
                reasons.append(
                    "note: masked cross-vendor PSNR %.2f dB is %.2f dB below its A/A floor "
                    "%.2f dB; dynamic-masked is a regression bound on the kept region, not a "
                    "parity certification. Excluded regions are tracked in the informational block."
                    % (masked_psnr, gap, aa_floor["masked"]["psnr"])
                )
    stats = _statistics_block(cpp, rust)

    same_dll = bool(cpp_build.get("dllSha256")) and cpp_build.get("dllSha256") == rust_build.get("dllSha256")
    scene_check_names = {
        "capture_count", "capture_count_equal", "scenario_ids", "capture_dims",
        "scene_poseRequested", "scene_camPose", "scene_worldTime", "scene_sunDeg",
        "scenario_file", "cpp_rt_scene_built", "rust_rt_scene_built",
        "cpp_mask_present", "rust_mask_present", "content_pairs",
    }
    state_check_names = {
        "max_fps", "vsync", "hdr_requested", "hdr_output_active", "window",
        "gui_scale", "cpp_launches_consistent", "rust_launches_consistent",
        "mod_jar", "adapter", "overrides",
    }
    scene_checks = [
        c for c in checks
        if c["name"] in scene_check_names or c["name"].startswith("mask_")
    ]
    state_checks_list = [c for c in checks if c["name"] in state_check_names]
    report = {
        "schema": REPORT_SCHEMA,
        "generated_at": _now(),
        "gate": _gate_public(args.gate),
        "verdict": verdict,
        "exit_code": exit_code,
        "reasons": reasons,
        "margin_db": margin_db,
        "max_tris_delta": max_tris_delta,
        "inputs": {
            "cpp_manifest": {"path": str(Path(args.cpp).resolve()),
                             "sha256": _sha256_file(Path(args.cpp))},
            "rust_manifest": {"path": str(Path(args.rust).resolve()),
                              "sha256": _sha256_file(Path(args.rust))},
            "metric_source": str((TOOL_DIR / "parity_compare.py").resolve()),
            "tool": str(Path(__file__).resolve()),
            "note": "image hashes are the per-capture PNG sha256 recorded in the manifests; "
                    "the report verifies them before computing metrics",
        },
        "warnings": {
            "cpp": list(cpp.get("warnings") or []),
            "rust": list(rust.get("warnings") or []),
        },
        "cross_kind": "A/A (same DLL on both sides)" if same_dll else "C++/Rust",
        "sides": {
            "cpp": _side_public(cpp),
            "rust": _side_public(rust),
        },
        "preconditions": {
            "checks": checks,
            "ok": all(c["ok"] for c in checks),
            "scene_content": {
                "ok": all(c["ok"] for c in scene_checks),
                "checks": scene_checks,
                "triangles_limit": max_tris_delta,
                "valid_pairs": cross["valid_pairs"],
                "total_pairs": cross["total_pairs"],
                "pairs": [
                    {
                        "cpp": p.get("cpp"),
                        "rust": p.get("rust"),
                        "cpp_id": p.get("cpp_id"),
                        "rust_id": p.get("rust_id"),
                        "tris_ratio": p.get("tris_ratio"),
                        "ok": bool(p.get("valid")),
                        "reason": p.get("invalid_reason") or p.get("content_reason"),
                    }
                    for p in cross["pairs"]
                ],
            },
            "state": {
                "ok": all(c["ok"] for c in state_checks_list),
                "checks": state_checks_list,
            },
            "config": {"ok": not config_diffs, "diffs": config_diffs},
            "config_diffs": config_diffs,
        },
        "aa": {
            "cpp": cpp_aa,
            "rust": rust_aa,
            "floor": aa_floor,
            "min_aa_psnr": gate["min_aa_psnr"],
        },
        "registration": registration_block,
        "cross": cross,
        "mask": mask_block,
        "informational": informational,
        "gate_checks": gate_checks,
        "statistics": stats,
    }

    out_dir = Path(args.out_dir).resolve() if args.out_dir else Path(args.cpp).resolve().parent
    json_out = Path(args.json_out).resolve() if args.json_out else out_dir / "parity-repro-report.json"
    md_out = Path(args.md_out).resolve() if args.md_out else out_dir / "parity-repro-report.md"
    _write_json(json_out, report)
    markdown = _render_markdown(report)
    md_out.parent.mkdir(parents=True, exist_ok=True)
    md_out.write_text(markdown, encoding="utf-8")
    print(markdown)
    print(f"[parity-repro] wrote {json_out}")
    print(f"[parity-repro] wrote {md_out}")
    return exit_code


def _side_public(manifest: dict) -> dict:
    return {
        "tag": manifest.get("tag"),
        "side": manifest.get("side"),
        "scenario": manifest.get("scenario"),
        "overrides": manifest.get("overrides"),
        "build": manifest.get("build"),
        "config": manifest.get("config"),
        "state": manifest.get("state"),
        "launches": [
            {
                "index": l.get("index"),
                "tag": l.get("tag"),
                "command": l.get("command"),
                "done": l.get("done"),
                "jsonl": l.get("jsonl"),
            }
            for l in manifest.get("launches") or []
        ],
        "captures": [
            {
                "order": c.get("order"),
                "launch_index": c.get("launch_index"),
                "id": c.get("id"),
                "png": c.get("png"),
                "png_sha256": c.get("png_sha256"),
                "width": c.get("width"),
                "height": c.get("height"),
                "scene": c.get("scene"),
                "camPose": c.get("camPose"),
                "worldTime": c.get("worldTime"),
                "sunDeg": c.get("sunDeg"),
                "warnings": c.get("warnings"),
            }
            for c in manifest.get("captures") or []
        ],
    }


# ---------------------------------------------------------------------------
# Markdown
# ---------------------------------------------------------------------------

def _md_psnr_range(stat: dict | None) -> str:
    if not stat:
        return "-"
    return f"{stat['median']:.2f} ({stat['min']:.2f}-{stat['max']:.2f})"


def _md_escape(text) -> str:
    """Keep a free-form CLI reason from breaking a Markdown table/list."""
    return str(text).replace("|", "\\|").replace("\r", " ").replace("\n", " ").strip()


def _roi_label(name: str) -> str:
    if name in ROI_LABEL:
        return ROI_LABEL[name]
    return f"{name} region"


def _md_mae_range(stat: dict | None) -> str:
    if not stat:
        return "-"
    return f"{stat['median']:.5f} ({stat['min']:.5f}-{stat['max']:.5f})"


def _render_markdown(report: dict) -> str:
    gate = report["gate"]
    lines: list[str] = []
    add = lines.append
    verdict = report["verdict"]
    add(f"# Parity A/A report - {gate['label']}")
    add("")
    add(f"**Verdict: `{verdict.upper()}`** (exit {report['exit_code']})")
    add("")
    add(f"- generated: `{report['generated_at']}`")
    add(f"- comparison: **{report['cross_kind']}**; gate `{gate['name']}` "
        f"({'thresholds apply' if gate['kind'] == 'gate' else 'informational: no parity threshold'})")
    if gate.get("masked"):
        add("- scope: only the **masked kept region** is gated (cloud+halo, foliage and HUD "
            "excluded); whole-frame and per-region numbers are informational")
    add(f"- A/A margin: **{report['margin_db']:.1f} dB**; "
        f"scene-content limit: triangles within **{report['max_tris_delta'] * 100:.1f}%**")
    add("")
    if report["reasons"]:
        add("### Why")
        for reason in report["reasons"]:
            add(f"- {reason}")
        add("")
    add("## Preconditions")
    add("")
    pre = report["preconditions"]["checks"]
    scene_pre = report["preconditions"]["scene_content"]
    state_pre = report["preconditions"]["state"]
    config_pre = report["preconditions"]["config"]
    add(
        f"- Scene content: **{'PASS' if scene_pre['ok'] else 'FAIL'}** "
        f"({scene_pre['valid_pairs']}/{scene_pre['total_pairs']} content-valid pairs; "
        f"triangles within {scene_pre['triangles_limit'] * 100:.1f}%)"
    )
    registration = report.get("registration") or {}
    if registration:
        registration_ok = bool(registration.get("ok"))
        waived = bool((registration.get("waiver") or {}).get("used"))
        state = "WAIVED" if waived else ("PASS" if registration_ok else "FAIL")
        add(
            f"- Registration: **{state}** "
            f"({registration.get('misregistered_count', 0)} misregistered of "
            f"{len(registration.get('pairs') or [])} pairs; median tile threshold "
            f"{_fmt(registration.get('threshold_px'), 2)} px; worst median "
            f"{_fmt(registration.get('worst_median_px'), 4)} px)"
        )
    if report.get("mask"):
        add(f"- Mask content/agreement: **{'PASS' if report['mask']['ok'] else 'FAIL'}** "
            f"({report['mask']['method']}, {report['mask']['template_captures']} template captures)")
    add(f"- Presentation state and config: **{'PASS' if (state_pre['ok'] and config_pre['ok']) else 'FAIL'}**")
    add(f"- All checks: **{'PASS' if report['preconditions']['ok'] else 'FAIL'}**")
    add("")
    add("| check | ok | detail |")
    add("|---|---|---|")
    for c in pre:
        add(
            f"| `{c['name']}` | {'PASS' if c['ok'] else '**FAIL**'} | "
            f"{_md_escape(c['detail'])} |"
        )
    add("")
    warnings = report.get("warnings") or {}
    if warnings.get("cpp") or warnings.get("rust"):
        add("### Manifest warnings (informational)")
        add("")
        for side_name in ("cpp", "rust"):
            for warning in warnings.get(side_name) or []:
                add(f"- {side_name}: {warning}")
        add("")
    mask = report.get("mask")
    if mask:
        add("## Mask (dynamic-pose region partition)")
        add("")
        add(
            "Built from the per-pixel **median of all %d captures** (`%s`, halo %d px); the "
            "rules are colour/position rules on the content template, never on the diff, so "
            "the mask cannot be chosen from the error it measures. The gate excludes **%s**; "
            "the shared keep mask covers **%.2f%%** of the frame (`sha256 %s`)."
            % (
                mask["template_captures"],
                mask["method"],
                mask["halo_px"],
                ", ".join(mask["excluded_regions"]),
                mask["shared"]["kept_pct"],
                mask["shared"]["keep_sha256"][:16],
            )
        )
        add("")
        add("| class | shared area | cpp area | rust area | cross IoU | cpp/rust area |")
        add("|---|---|---|---|---|---|")
        for name in ("sky", "cloud", "water", "foliage", "wall", "hand", "hud", "other"):
            shared_area = mask["shared"]["areas_pct"].get(name)
            cpp_area = mask["sides"]["cpp"]["areas_pct"].get(name)
            rust_area = mask["sides"]["rust"]["areas_pct"].get(name)
            iou = mask["agreement"]["iou"].get(name)
            ratio = mask["agreement"]["area_ratio"].get(name)
            add(
                f"| {name} | {_fmt(shared_area, 2)}% | {_fmt(cpp_area, 2)}% | "
                f"{_fmt(rust_area, 2)}% | {_fmt(iou, 3)} | {_fmt(ratio, 3)} |"
            )
        add("")
        add(f"Excluded: **{_fmt(mask['shared']['excluded_pct'], 2)}%** of the frame; "
            f"kept: **{_fmt(mask['shared']['kept_pct'], 2)}%**.")
        add("")
    registration = report.get("registration")
    if registration:
        add("## Registration (phase-correlation median tile shift)")
        add("")
        add(
            "The harness records the *requested* pose (`camPose`/`yaw`/`pitch`), not proof "
            "that two captures show the same camera. On 2026-12-14 the committed C++ "
            "`matrix-attr-nrc-cpp` capture reported the canonical pose while its image was "
            "displaced by 7.62 px, so every same-side and cross-side pair is now "
            "phase-correlated on a %dx%d tile grid (`%s`: Hann-windowed whitened cross-power, "
            "parabolic sub-pixel peak). A pair is **misregistered** when the **median of its "
            "%d tile displacements exceeds %s px**; the worst tile is recorded but not gated, "
            "because a textureless sky/cloud tile can produce an aliased false peak (the "
            "committed A/A family measures <=0.06 px median, <=0.26 px worst tile). This is "
            "the method and 1.0 px calibration of `tools/foliage_water_probe.py` and "
            "`tools/rr_cloud_probe.py`. A misregistered pair makes the verdict "
            "`inconclusive` for every gate; nothing is resampled or corrected."
            % (
                registration["tile_grid"][0],
                registration["tile_grid"][1],
                registration["method"],
                registration["tile_grid"][0] * registration["tile_grid"][1],
                _fmt(registration["threshold_px"], 2),
            )
        )
        add("")
        add("| pair | kind | median px | max tile px | worst tile (dx, dy) / grid pos | result |")
        add("|---|---|---|---|---|---|")
        for pair in registration["pairs"]:
            worst_tile = pair.get("max_tile") or {}
            result = "registered" if pair["registered"] else "**misregistered**"
            if not pair["registered"] and registration["waiver"]["used"]:
                result += " (waived)"
            if not pair["applicable"]:
                result = "**not applicable**"
            add(
                f"| `{pair['pair']}` | {pair['kind']} | "
                f"{_fmt(pair['median_shift_px'], 4)} | {_fmt(pair['max_shift_px'], 4)} | "
                f"({_fmt(worst_tile.get('dx'), 2)}, {_fmt(worst_tile.get('dy'), 2)}) "
                f"at ({worst_tile.get('row')},{worst_tile.get('col')}) | {result} |"
            )
        add("")
        if registration["misregistered_count"]:
            add("Misregistered pair tile shifts (dx, dy in px, row-major):")
            add("")
            for pair in registration["pairs"]:
                if pair["registered"] or not pair["applicable"]:
                    continue
                cells = ", ".join(
                    "[%d,%d](%s,%s)" % (
                        tile["row"], tile["col"],
                        _fmt(tile["dx"], 2), _fmt(tile["dy"], 2),
                    )
                    for tile in pair["tiles"]
                )
                add(f"- `{pair['pair']}`: {cells}")
            add("")
            if registration["waiver"]["used"]:
                add(
                    "**Waived** by `--allow-registration-shift`: %s"
                    % _md_escape(registration["waiver"]["reason"])
                )
            else:
                add(
                    "These pairs are camera differences, not renderer differences. Re-capture "
                    "the named side at the same pose; `--allow-registration-shift \"<reason>\"` "
                    "is the only explicit override and its reason is recorded here."
                )
            add("")
    add("## State / scene / build")
    add("")
    add("| field | cpp | rust |")
    add("|---|---|---|")
    cs = report["sides"]["cpp"]["state"] or {}
    rs = report["sides"]["rust"]["state"] or {}
    for key in ("max_fps", "vsync", "hdr_requested", "hdr_output_active", "window", "gui_scale"):
        add(f"| `{key}` | `{_state_cell(cs.get(key))}` | `{_state_cell(rs.get(key))}` |")
    add(f"| `dll_sha256` | `{str(report['sides']['cpp']['build'].get('dllSha256'))[:16]}` "
        f"| `{str(report['sides']['rust']['build'].get('dllSha256'))[:16]}` |")
    add(f"| `jar_sha256` | `{str(report['sides']['cpp']['build'].get('jarSha256'))[:16]}` "
        f"| `{str(report['sides']['rust']['build'].get('jarSha256'))[:16]}` |")
    add(f"| `adapter` | `{report['sides']['cpp']['build'].get('adapter')}` "
        f"| `{report['sides']['rust']['build'].get('adapter')}` |")
    add(f"| `scenario` | `{str(report['sides']['cpp']['scenario'].get('sha256'))[:16]}` "
        f"| `{str(report['sides']['rust']['scenario'].get('sha256'))[:16]}` |")
    add("")
    add("### Full effective config (the row's `effectiveConfig`, not a whitelist)")
    add("")
    cpp_cfg = report["sides"]["cpp"]["config"] or {}
    rust_cfg = report["sides"]["rust"]["config"] or {}
    keys = sorted(set(cpp_cfg) | set(rust_cfg))
    add("| key | cpp | rust | match |")
    add("|---|---|---|---|")
    for key in keys:
        c = str(cpp_cfg.get(key, "<missing>"))
        r = str(rust_cfg.get(key, "<missing>"))
        add(f"| `{key}` | `{c}` | `{r}` | {'yes' if c == r else '**NO**'} |")
    add("")
    add("Scene content per capture (RT scene counts come from the row's `rt` field):")
    add("")
    add("| side | capture | id | launch | sections | built | tris | tlas | camPose | time | sun |")
    add("|---|---|---|---|---|---|---|---|---|---|---|")
    for side_name in ("cpp", "rust"):
        for cap in report["sides"][side_name]["captures"]:
            scene = cap.get("scene") or {}
            add(
                f"| {side_name} | {cap['order']} | `{cap['id']}` | {cap.get('launch_index')} | "
                f"{scene.get('sections')} | {scene.get('built')} | {scene.get('tris')} | "
                f"{scene.get('tlas')} | `{cap.get('camPose')}` | {cap.get('worldTime')} | "
                f"{_fmt(cap.get('sunDeg'), 3)} |"
            )
    add("")

    add("## A/A floor (same renderer, same config, pairwise)")
    add("")
    masked = bool(report.get("mask"))
    aa_roi_names = list(ROIS) + (["masked"] if masked else [])
    add("| side | ROI | PSNR dB median (min-max) | MAE median (min-max) | >0.05% median (max) |")
    add("|---|---|---|---|---|")
    for side_name in ("cpp", "rust"):
        aa = report["aa"][side_name]["roi"]
        for roi_name in aa_roi_names:
            psnr = aa[roi_name]["psnr"]
            mae = aa[roi_name]["mae"]
            pct = aa[roi_name]["pct_gt_005"]
            add(
                f"| {side_name} | {_roi_label(roi_name)} | {_md_psnr_range(psnr)} | "
                f"{_md_mae_range(mae)} | {pct['median']:.2f} ({pct['max']:.2f}) |"
            )
    add("")
    add("Combined conservative floor (min PSNR / max MAE across both sides):")
    add("")
    add("| ROI | PSNR floor dB | MAE floor | >0.05% floor |")
    add("|---|---|---|---|")
    for roi_name in aa_roi_names:
        floor = report["aa"]["floor"][roi_name]
        add(f"| {_roi_label(roi_name)} | **{_fmt(floor['psnr'], 2)}** | "
            f"{_fmt(floor['mae'], 5)} | {_fmt(floor['pct_gt_005'], 3)}% |")
    add("")

    add("## Cross-vendor pairs")
    add("")
    add(f"Content-valid pairs: **{report['cross']['valid_pairs']}/{report['cross']['total_pairs']}**.")
    add("")
    if masked:
        add("| pair | valid | tris ratio | whole PSNR | whole MAE | wall PSNR | wall MAE | sky PSNR | **masked PSNR** |")
        add("|---|---|---|---|---|---|---|---|---|")
    else:
        add("| pair | valid | tris ratio | whole PSNR | whole MAE | wall PSNR | wall MAE | sky PSNR |")
        add("|---|---|---|---|---|---|---|---|")
    for pair in report["cross"]["pairs"]:
        whole = pair.get("whole")
        if not pair.get("valid") and whole is None:
            add(f"| cpp[{pair['cpp']}] x rust[{pair['rust']}] | **no** | - | - | - | - | - | - |"
                + (" - |" if masked else ""))
            continue
        line = (
            f"| cpp[{pair['cpp']}] x rust[{pair['rust']}] | "
            f"{'yes' if pair.get('valid') else '**no**'} | "
            f"{_fmt(pair.get('tris_ratio'), 4)} | "
            f"{whole['psnr']:.2f} | {whole['mae']:.5f} | "
            f"{pair['wall']['psnr']:.2f} | {pair['wall']['mae']:.5f} | "
            f"{pair['sky']['psnr']:.2f} |"
        )
        if masked:
            line += f" **{pair['masked']['psnr']:.2f}** |"
        add(line)
    add("")
    add("Median (range) over the content-valid pairs:")
    add("")
    add("| ROI | PSNR dB | MAE | >0.05% |")
    add("|---|---|---|---|")
    cross_roi_names = list(ROIS) + (["masked"] if masked else [])
    for roi_name in cross_roi_names:
        stats = report["cross"]["stats"][roi_name]
        if not stats["psnr"]:
            add(f"| {_roi_label(roi_name)} | - | - | - |")
            continue
        add(
            f"| {_roi_label(roi_name)} | {_md_psnr_range(stats['psnr'])} | "
            f"{_md_mae_range(stats['mae'])} | "
            f"{stats['pct_gt_005']['median']:.2f} ({stats['pct_gt_005']['max']:.2f}) |"
        )
    add("")
    if masked:
        add("### Per-region cross-vendor result (informational)")
        add("")
        add("| region | area | A/A floor dB | cross dB median (range) | MSE ratio | SSE share | MAE |")
        add("|---|---|---|---|---|---|---|")
        for name in ("sky", "cloud", "water", "foliage", "wall", "hand", "hud", "other"):
            stats = report["cross"]["stats"].get(name)
            if not stats or not stats["psnr"]:
                continue
            floor = report["aa"]["floor"].get(name)
            floor_psnr = floor["psnr"] if floor else None
            cross_psnr = stats["psnr"]["median"]
            ratio = 10.0 ** ((floor_psnr - cross_psnr) / 10.0) if floor_psnr is not None else None
            share = stats.get("sse_share_pct")
            add(
                f"| {name} | {_fmt(report['mask']['shared']['areas_pct'].get(name), 2)}% | "
                f"{_fmt(floor_psnr, 2)} | {_md_psnr_range(stats['psnr'])} | "
                f"{_fmt(ratio, 2)}x | {_fmt(share['median'] if share else None, 2)}% | "
                f"{_fmt(stats['mae']['median'], 5)} |"
            )
        add("")
        add("`MSE ratio` is `10^((A/A floor - cross) / 10)`: 1.0x means the cross result is at "
            "the same-renderer noise floor. The masked ROI is the only gated number; the "
            "region table exists so the excluded material deltas stay visible.")
        add("")

    add("## Gate checks")
    add("")
    if report["gate_checks"]:
        add("| ROI | metric | threshold | observed median (range) | result | threshold vs noise |")
        add("|---|---|---|---|---|---|")
        for c in report["gate_checks"]:
            observed = _fmt_metric(c["metric"], c["observed_median"])
            if c["observed_range"] is not None:
                observed += f" (range {_fmt_metric(c['metric'], c['observed_range'])})"
            add(
                f"| {_roi_label(c['roi'])} | {c['metric']} | {c['op']} {c['threshold']:g} | "
                f"{observed} | {'PASS' if c['pass'] else '**FAIL**'} | "
                f"{'ok' if c['threshold_above_noise'] else '**inside noise**'}: {c['noise_detail']} |"
            )
    else:
        primary = gate["primary_roi"]
        floor = report["aa"]["floor"][primary]["psnr"]
        observed = report["cross"]["stats"][primary]["psnr"]["median"]
        gap = floor - observed
        add(f"- gate is informational: no parity threshold is applied.")
        add(f"- {primary} A/A floor **{floor:.2f} dB** vs cross-vendor **{observed:.2f} dB** "
            f"(gap {gap:.2f} dB; {report['margin_db']:.1f} dB needed to attribute).")
    add("")
    info = report.get("informational")
    if info:
        add("## Informational (not gated)")
        add("")
        whole = info["whole"]["psnr"]
        add(
            "The mask scopes the threshold; it does not hide the rest of the frame. These "
            "numbers are reported on every run and are **not** part of the verdict:"
        )
        add("")
        add("| ROI | PSNR dB median (range) | MAE | >0.05% |")
        add("|---|---|---|---|")
        whole_pct = info["whole"].get("pct_gt_005") or {}
        add(
            f"| whole frame | {_md_psnr_range(whole)} | {_md_mae_range(info['whole']['mae'])} | "
            f"{_fmt(whole_pct.get('median'), 2)} |"
        )
        for name in ("sky", "cloud", "water", "foliage", "wall", "hand", "hud", "other"):
            stats = info["regions"].get(name)
            if not stats or not stats.get("psnr"):
                continue
            add(
                f"| {name}{' (excluded)' if name in info['excluded_regions'] else ''} | "
                f"{_md_psnr_range(stats['psnr'])} | {_md_mae_range(stats['mae'])} | "
                f"{_fmt(stats['pct_gt_005']['median'], 2)} |"
            )
        add("")
        add(f"Masked ROI A/A floor: **{_fmt(info['masked_floor']['psnr'], 2)} dB**; "
            f"excluded classes: {', '.join(info['excluded_regions'])}.")
        add("")

    add("## 3-sample means (never the last JSON sample)")
    add("")
    rad = report["statistics"]["radiance"]
    add("### Radiance")
    add("")
    if rad.get("applicable", rad["cpp"]["applicable"] and rad["rust"]["applicable"]):
        add("| side | captures | meanRaw (3-sample mean) | range | coverage % | ratio(means) | last samples |")
        add("|---|---|---|---|---|---|---|")
        for side_name in ("cpp", "rust"):
            r = rad[side_name]
            add(
                f"| {side_name} | {r['captures']} | **{_fmt(r['meanRaw'], 4)}** | "
                f"{_fmt(r['meanRaw_range'], 4)} | {_fmt(r['coverage_pct'], 1)} | "
                f"{_fmt(r['ratio_means'], 3)} | "
                f"{', '.join(_fmt(v, 4) for v in r['last_values'])} |"
            )
        add("")
        add(f"cross-vendor meanRaw delta: **{_fmt(rad.get('relative_pct'), 2)}%** "
            f"(A/A relative range {_fmt((rad.get('aa_relative_range') or 0) * 100, 2)}%; "
            f"outside A/A range: **{'yes' if rad.get('outside_aa_range') else 'no'}**).")
    else:
        add("Not applicable: the radiance statistic was empty on one or both sides "
            "(legacy visibility path / RT denoise off).")
        for side_name in ("cpp", "rust"):
            if rad[side_name].get("not_applicable"):
                add(f"- {side_name}: {rad[side_name]['not_applicable'][0]}")
    add("")
    add("### Mask (mean of every sample in every capture, not the last value)")
    add("")
    add("| field | cpp mean (captures; samples) | rust mean (captures; samples) | delta | relative | outside A/A range |")
    add("|---|---|---|---|---|---|")
    for field in ("raw", "hand", "resolved"):
        m = report["statistics"]["mask"][field]
        c, r = m["cpp"], m["rust"]
        add(
            f"| {field} | {_fmt(c['mean'], 5)} ({c['captures']}; {c['samples']}) | "
            f"{_fmt(r['mean'], 5)} ({r['captures']}; {r['samples']}) | "
            f"{_fmt(m['delta'], 5)} | {_fmt(m['relative_pct'], 2)}% | "
            f"{'yes' if m['outside_aa_range'] else ('no' if m['outside_aa_range'] is False else 'n/a')} |"
        )
    add("")
    add("Each capture's mask series carries `samples` values (3 in the committed parity scenarios). "
        "The table above averages **all** of them across all captures; `last_values` is shown only "
        "in the JSON to prove the tool never compares a single last sample.")
    add("")
    add("## Evidence")
    add("")
    add(f"- cpp manifest: `{report['inputs']['cpp_manifest']['path']}` "
        f"(sha256 `{report['inputs']['cpp_manifest']['sha256'][:16]}`)")
    add(f"- rust manifest: `{report['inputs']['rust_manifest']['path']}` "
        f"(sha256 `{report['inputs']['rust_manifest']['sha256'][:16]}`)")
    add(f"- metric code: `{report['inputs']['metric_source']}`")
    add("")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    sub = parser.add_subparsers(dest="command", required=True)

    cap = sub.add_parser("capture", help="run one side through bench.ps1 and write its manifest")
    cap.add_argument("--side", choices=("cpp", "rust"), required=True)
    cap.add_argument("--tag", required=True, help="bench tag; launches get -r1.. suffixes")
    cap.add_argument("--scenario", default="", help="scenario JSON (default bench/scenarios/parity-static.json)")
    cap.add_argument("--launches", type=int, default=3,
                     help="separate client launches for this side (default 3; 3 captures across launches)")
    cap.add_argument("--overrides", default=DEFAULT_OVERRIDES,
                     help="bench.ps1 -Overrides string (default: parity all-off profile)")
    cap.add_argument("--dll", default="", help="DLL to deploy (passed to bench.ps1 -DllPath)")
    cap.add_argument("--instance-dir", default="",
                     help="Prism instance root or .minecraft dir (for options.txt/config)")
    cap.add_argument("--instance-id", default="", help="bench.ps1 -InstanceId (PID-scoped lane)")
    cap.add_argument("--options", default="", help="explicit options.txt path")
    cap.add_argument("--diag-log", default="", help="dll-diag.log path (default $DX12_WORKSPACE/dll-diag.log)")
    cap.add_argument("--bench-dir", default="", help="artifact dir (default <repo>/bench)")
    cap.add_argument("--repo-root", default="", help="repo root (default: derived from this file)")
    cap.add_argument("--python", default=sys.executable, help="Python path handed to bench.ps1 -Python")
    cap.add_argument("--max-fps", type=int, default=120, help="bench.ps1 -MaxFps (default 120)")
    cap.add_argument("--win-width", type=int, default=1280)
    cap.add_argument("--win-height", type=int, default=720)
    cap.add_argument("--pid-scoped", action="store_true", help="run through scripts/factory-client.ps1")
    cap.add_argument("--build", action="store_true", help="let bench.ps1 build (default: -NoBuild)")
    cap.add_argument("--no-launch", action="store_true",
                     help="do not launch; build the manifest from artifacts already on disk")
    cap.add_argument("--expect-dll-sha256", default="",
                     help="refuse if the rows recorded a different DLL hash")
    cap.add_argument("--out", default="", help="manifest path")
    cap.set_defaults(func=cmd_capture)

    rep = sub.add_parser(
        "report",
        help="compare two side manifests and emit JSON + Markdown",
        description="Compare two >=3-capture side manifests. Gates: "
        + ", ".join(GATES)
        + ". 'dynamic-masked' gates the cloud+4px-halo/foliage/HUD-excluded "
        "dynamic pose; whole-frame and per-region numbers stay informational.",
    )
    rep.add_argument("--cpp", required=True, help="cpp manifest JSON")
    rep.add_argument("--rust", required=True, help="rust manifest JSON")
    rep.add_argument("--gate", choices=tuple(GATES), default="static")
    rep.add_argument("--margin-db", type=float, default=3.0,
                     help="PSNR separation from the A/A floor required to interpret a check (default 3.0)")
    rep.add_argument("--max-tris-delta", type=float, default=0.02,
                     help="scene-content limit on |tris_cpp/tris_rust - 1| (default 0.02)")
    rep.add_argument("--min-valid-pairs", type=int, default=3,
                     help="minimum content-valid cross-vendor pairs (default 3)")
    rep.add_argument("--allow-unknown-state", action="store_true",
                     help="do not fail the state precondition when maxFps/vsync/HDR are unrecorded")
    rep.add_argument("--allow-missing-mask", action="store_true",
                     help="accept absent mask readback for the image-derived dynamic-masked gate")
    rep.add_argument("--allow-registration-shift", default="", metavar="REASON",
                     help="accept pairs whose median tile phase-correlation shift exceeds "
                          "1.0 px; REASON is required and is recorded in the report, the "
                          "shifted pairs stay listed and their tile shifts stay recorded. "
                          "Omit it and a misregistered pair makes the verdict inconclusive")
    rep.add_argument("--out-dir", default="", help="dir for the default report file names")
    rep.add_argument("--json-out", default="", help="explicit JSON report path")
    rep.add_argument("--md-out", default="", help="explicit Markdown report path")
    rep.set_defaults(func=cmd_report)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except ToolError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return EXIT_INPUT


if __name__ == "__main__":
    sys.exit(main())
