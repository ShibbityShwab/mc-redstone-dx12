#!/usr/bin/env python3
"""Offline protocol planner and analyzer for the NRC closed-gate deadband A/B.

This module is stdlib-only and never launches a client, a GPU probe, or a benchmark.
It has two subcommands:

    plan     Emit the serial four-arm launch plan (exact PowerShell commands, env,
             tags, expected artifacts, and the scenario contract). It writes nothing
             unless --output is given.
    analyze  Parse bench JSONL rows, native/Java NRC diag logs, and optional PNG
             captures; emit a pass / fail / inconclusive report with numeric checks.

The measured runtime question is deliberately not answered here. The protocol and
thresholds are documented in docs/NRC-DEADBAND-AB-PROTOCOL-2026-12-21.md.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import struct
import sys
import zlib
from pathlib import Path
from typing import Any, Iterable

SCHEMA_PLAN = "redstone.nrc-deadband.plan/1"
SCHEMA_MANIFEST = "redstone.nrc-deadband.results/1"
SCHEMA_REPORT = "redstone.nrc-deadband.report/1"

DEFAULT_SCENARIO = "eval/scenarios/nrc-deadband-long.json"
DEFAULT_SCENARIO_ID = "nrc-deadband-long-forest"
DEFAULT_RUN_ID = "ab"
DEFAULT_WARMUP_FRAMES = 4000
MIN_PROTOCOL_WARMUP_FRAMES = 3000
MAX_PROTOCOL_WARMUP_FRAMES = 5000
COVERAGE_RAMP_FRAMES = 1800
HOLDOUT_EPOCH_FRAMES = 96
CADENCE = 16
DEFAULT_MAX_GATE = 0.02

ARM_ORDER = ("A", "B", "C", "D")
REQUIRED_ARMS_DEFAULT = ("A", "B", "C")

ARM_SPECS: dict[str, dict[str, Any]] = {
    "A": {
        "title": "control: frozen full-grid inference",
        "purpose": "Baseline: cadence unset and max_gate unset (exact-zero semantics, full pass every frame).",
        "env": {},
        "expected": {"cadence": 1, "max_gate": 0.0, "fixed_gate": None, "provider_counters": False},
    },
    "B": {
        "title": "exact-zero cadence 16",
        "purpose": "Cadence 16 only: inference is skipped only when raw gate is exactly zero; any positive gate restores full inference.",
        "env": {
            "DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE": "16",
            "DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE": "0",
        },
        "expected": {"cadence": 16, "max_gate": 0.0, "fixed_gate": None, "provider_counters": True},
    },
    "C": {
        "title": "deadband candidate: cadence 16 + max_gate 0.02",
        "purpose": "Candidate: raw gates in (0, 0.02] are written as exact-zero effective gate and cadence-skipped; raw gate > 0.02 restores the full frozen pass.",
        "env": {
            "DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE": "16",
            "DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE": "0.02",
        },
        "expected": {"cadence": 16, "max_gate": 0.02, "fixed_gate": None, "provider_counters": True},
    },
    "D": {
        "title": "diagnostic ceiling: fixed gate 0 + cadence 16",
        "purpose": "Optional diagnostic only: DX12_NRC_FIXED_GATE=0 pins the raw gate to exact zero for the whole session, so cadence 16 is permanently in its closed-gate state. Not a shippable candidate.",
        "env": {
            "DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE": "16",
            "DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE": "0",
            "DX12_NRC_FIXED_GATE": "0",
        },
        "expected": {"cadence": 16, "max_gate": 0.0, "fixed_gate": 0.0, "provider_counters": True},
    },
}

ENV_CADENCE = "DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE"
ENV_MAX_GATE = "DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE"
ENV_FIXED_GATE = "DX12_NRC_FIXED_GATE"
ENV_PATH_BRIDGE = "DX12_NRC_PATH_BRIDGE"
ENV_WORKSPACE = "DX12_WORKSPACE"

DEFAULT_THRESHOLDS: dict[str, float] = {
    # protocol / evidence sufficiency
    "min_warmup_frames": float(MIN_PROTOCOL_WARMUP_FRAMES),
    "max_gate": DEFAULT_MAX_GATE,
    "min_frame_evidence": 2.0,
    "min_metric_samples": 4.0,
    "min_timing_samples": 30.0,
    # training-only convergence (fractions are relative declines)
    "min_convergence_improvement": 0.10,
    "max_train_divergence": 1.10,
    "max_tail_rise": 0.25,
    # timing: candidate C vs control A
    "min_nrc_mean_reduction": 0.25,
    "min_nrc_p50_reduction": 0.25,
    "min_gpu_mean_reduction": 0.03,
    "min_gpu_p50_reduction": 0.02,
    "min_fps_gain": 0.03,
    "max_arm_regression": 0.05,
    # visual (8-bit /255 display-encoded PNG channel units unless stated)
    "ab_max_mean_abs_8bit": 0.5,
    "ab_max_abs_8bit": 4.0,
    "ab_max_fraction_over_2": 0.005,
    "deadband_bound_factor": 0.04,
    "deadband_quantization_envelope_8bit": 0.5,
    "deadband_max_abs_floor_8bit": 4.0,
    "deadband_max_fraction_over_2": 0.005,
    "flicker_max_adjacent_mean_8bit": 1.0,
    "flicker_cadence_ratio": 2.0,
    "pop_min_mean_8bit": 0.5,
    "min_flicker_frames": 3.0,
}


class AnalysisError(Exception):
    """A fatal input/usage problem in the analyzer."""


# ---------------------------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------------------------


def _status_rank(status: str) -> int:
    return {"pass": 0, "inconclusive": 1, "fail": 2}.get(status, 2)


def _gate(gate_id: str, status: str, detail: str, **evidence: Any) -> dict[str, Any]:
    out: dict[str, Any] = {"id": gate_id, "status": status, "detail": detail}
    if evidence:
        out["evidence"] = evidence
    return out


def _worst(statuses: Iterable[str]) -> str:
    worst = "pass"
    for status in statuses:
        if _status_rank(status) > _status_rank(worst):
            worst = status
    return worst


def _finite(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value))


def _num(value: Any, default: float | None = None) -> float | None:
    if isinstance(value, bool):
        return default
    if isinstance(value, (int, float)):
        return float(value) if math.isfinite(float(value)) else default
    if isinstance(value, str):
        try:
            out = float(value)
        except ValueError:
            return default
        return out if math.isfinite(out) else default
    return default


def _median(values: list[float]) -> float:
    if not values:
        return float("nan")
    ordered = sorted(values)
    mid = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[mid]
    return 0.5 * (ordered[mid - 1] + ordered[mid])


def _mean(values: list[float]) -> float:
    return sum(values) / len(values) if values else float("nan")


def _rel_reduction(baseline: float, candidate: float) -> float:
    if not (math.isfinite(baseline) and math.isfinite(candidate)) or baseline == 0:
        return float("nan")
    return (baseline - candidate) / baseline


def _fmt(value: Any, digits: int = 4) -> str:
    if isinstance(value, bool):
        return str(value).lower()
    if isinstance(value, (int, float)) and math.isfinite(float(value)):
        return f"{float(value):.{digits}f}"
    return str(value)


def _ps_quote(text: str) -> str:
    return "'" + str(text).replace("'", "''") + "'"


def _find_repo_root(start: Path | None = None) -> Path:
    here = (start or Path(__file__).resolve()).resolve()
    for candidate in (here, *here.parents):
        if (candidate / "scripts" / "bench.ps1").is_file() and (candidate / "eval").is_dir():
            return candidate
    return Path(__file__).resolve().parent.parent


# ---------------------------------------------------------------------------------------------
# Plan
# ---------------------------------------------------------------------------------------------


def _load_scenario(repo_root: Path, scenario_rel: str = DEFAULT_SCENARIO) -> tuple[Path, dict[str, Any]]:
    path = (repo_root / scenario_rel).resolve()
    if not path.is_file():
        raise AnalysisError(f"protocol scenario not found: {path}")
    try:
        scenario = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise AnalysisError(f"protocol scenario unreadable: {path}: {exc}") from exc
    rows = scenario.get("scenarios") or []
    if len(rows) != 1:
        raise AnalysisError(f"protocol scenario must contain exactly one row, got {len(rows)}: {path}")
    return path, scenario


def _bench_command(repo_root: Path, scenario_path: Path, tag: str, dll_path: str | None,
                   instance_id: str, timeout_sec: int) -> tuple[list[str], str]:
    bench = repo_root / "scripts" / "bench.ps1"
    bench_args = [
        "-Mode", "matrix", "-Scenarios", _ps_quote(str(scenario_path)), "-Tag", _ps_quote(tag),
        "-MaxFps", "240", "-WinWidth", "2560", "-WinHeight", "1440",
        "-WarmupFrames", "900", "-FpsFrames", "480", "-Samples", "5", "-SampleStride", "30",
        "-StableSettle", "-SettleK", "5", "-SettleEpsilon", "0",
        "-SettleTimeoutFrames", "900", "-SettleWallSec", "30",
        "-GpuTiming", "-NoBuild", "-PidScoped", "-InstanceId", _ps_quote(instance_id),
        "-TimeoutSec", str(int(timeout_sec)),
    ]
    if dll_path:
        bench_args += ["-DllPath", _ps_quote(dll_path)]
    raw_args = [
        "-Mode", "matrix", "-Scenarios", str(scenario_path), "-Tag", tag,
        "-MaxFps", "240", "-WinWidth", "2560", "-WinHeight", "1440",
        "-WarmupFrames", "900", "-FpsFrames", "480", "-Samples", "5", "-SampleStride", "30",
        "-StableSettle", "-SettleK", "5", "-SettleEpsilon", "0",
        "-SettleTimeoutFrames", "900", "-SettleWallSec", "30",
        "-GpuTiming", "-NoBuild", "-PidScoped", "-InstanceId", instance_id,
        "-TimeoutSec", str(int(timeout_sec)),
    ]
    if dll_path:
        raw_args += ["-DllPath", dll_path]
    parts = [
        "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", _ps_quote(str(bench)),
        *bench_args,
    ]
    return raw_args, " ".join(parts)


def _env_lines(arm_env: dict[str, str], repo_root: Path) -> list[str]:
    lines = [f"$env:{ENV_WORKSPACE} = {_ps_quote(str(repo_root))}",
             f"$env:{ENV_PATH_BRIDGE} = '1'"]
    for key in (ENV_CADENCE, ENV_MAX_GATE, ENV_FIXED_GATE):
        if key in arm_env:
            lines.append(f"$env:{key} = '{arm_env[key]}'")
        else:
            lines.append(f"Remove-Item Env:{key} -ErrorAction SilentlyContinue")
    return lines


def build_plan(run_id: str = DEFAULT_RUN_ID, out_dir: str | None = None, include_d: bool = False,
               instance_id: str = "DX12-26.4-factory", repo_root: str | None = None,
               dll_path: str | None = None, timeout_sec: int = 1800) -> dict[str, Any]:
    """Build the deterministic serial launch plan. Performs no filesystem writes."""
    root = Path(repo_root).resolve() if repo_root else _find_repo_root()
    scenario_path, scenario = _load_scenario(root)
    row = scenario["scenarios"][0]
    warmup = int(row.get("warmup", 0))
    if warmup < MIN_PROTOCOL_WARMUP_FRAMES or warmup > MAX_PROTOCOL_WARMUP_FRAMES:
        raise AnalysisError(
            f"scenario warmup={warmup} outside protocol range {MIN_PROTOCOL_WARMUP_FRAMES}..{MAX_PROTOCOL_WARMUP_FRAMES}")
    if row.get("settle") != "stable":
        raise AnalysisError("protocol scenario must use settle='stable' so geometry quiescence is proven")
    if "capture" not in scenario or not scenario.get("capture", True):
        pass  # scenario capture is read from the row; single captures are still not flicker evidence
    if not row.get("capture", True):
        raise AnalysisError("protocol scenario must capture a PNG")
    profile = scenario.get("profile", {})
    for key, expected in (("rt_nrc", 1), ("rt_path_trace", 1), ("lod_enabled", 0), ("amd_fg", 0),
                          ("nrc_res_div", 1), ("render_scale", 100)):
        if str(profile.get(key, "")) != str(expected):
            raise AnalysisError(f"protocol scenario profile {key} must be {expected}, got {profile.get(key)!r}")
    if int(row.get("time", -1)) != 9000:
        raise AnalysisError("protocol scenario must pin time=9000 (fixed forest sun)")

    out_rel = out_dir or f"bench/nrc-deadband/{run_id}"
    out_path = (root / out_rel) if not Path(out_rel).is_absolute() else Path(out_rel)
    arms_to_run = [a for a in ARM_ORDER if a != "D" or include_d]
    arms: list[dict[str, Any]] = []
    for arm_id in arms_to_run:
        spec = ARM_SPECS[arm_id]
        tag = f"nrc-deadband-{run_id}-{arm_id}"
        env = (_env_lines(spec["env"], root))
        if arm_id == "D":
            env = [line for line in env if not line.startswith(f"Remove-Item Env:{ENV_FIXED_GATE}")]
            env.append(f"$env:{ENV_FIXED_GATE} = '0'")
        bench_arg_list, bench = _bench_command(root, scenario_path, tag, dll_path, instance_id, timeout_sec)
        arm_dir = out_path / f"arm-{arm_id}"
        arms.append({
            "id": arm_id,
            "title": spec["title"],
            "purpose": spec["purpose"],
            "tag": tag,
            "env": dict(spec["env"]),
            "unset": [k for k in (ENV_CADENCE, ENV_MAX_GATE, ENV_FIXED_GATE) if k not in spec["env"]],
            "expected": dict(spec["expected"]),
            "benchArgs": bench,
            "benchArgList": bench_arg_list,
            "commands": env + [bench],
            "artifacts": {
                "jsonl": str((root / "bench" / f"matrix-{tag}.jsonl").resolve()),
                "diagSlice": str((arm_dir / "dll-diag.log").resolve()),
                "latestLog": str((arm_dir / "latest.log").resolve()),
                "capture": str((root / "bench" / f"matrix-{tag}-{DEFAULT_SCENARIO_ID}.png").resolve()),
                "report": str((arm_dir / "report.json").resolve()),
            },
        })

    serial_driver = (
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File "
        + _ps_quote(str(root / "scripts" / "nrc-deadband-ab.ps1"))
        + f" -Execute -RunId {_ps_quote(run_id)} -InstanceId {_ps_quote(instance_id)}"
        + (" -IncludeD" if include_d else "")
        + (f" -DllPath {_ps_quote(dll_path)}" if dll_path else "")
    )
    dry_driver = serial_driver.replace(" -Execute", " -DryRun")

    cadence_inferences_in_ramp = sum(1 for frame in range(1, COVERAGE_RAMP_FRAMES + 1) if frame % CADENCE == 0)
    return {
        "schema": SCHEMA_PLAN,
        "runId": run_id,
        "repoRoot": str(root),
        "serial": True,
        "exclusive": True,
        "gpuLaunchedByPlanner": False,
        "launchCount": len(arms),
        "scenario": {"path": str(scenario_path), "repoRelative": DEFAULT_SCENARIO,
                     "id": str(row.get("id")), "pose": scenario.get("pose"),
                     "profile": profile, "row": row},
        "warmup": {
            "recommendedFrames": warmup,
            "protocolMinFrames": MIN_PROTOCOL_WARMUP_FRAMES,
            "protocolMaxFrames": MAX_PROTOCOL_WARMUP_FRAMES,
            "coverageRampFrames": COVERAGE_RAMP_FRAMES,
            "holdoutEpochFrames": HOLDOUT_EPOCH_FRAMES,
            "holdoutEpochsAtRecommendedWarmup": warmup / HOLDOUT_EPOCH_FRAMES,
            "postRampFrames": warmup - COVERAGE_RAMP_FRAMES,
            "cadenceInferencesInCoverageRamp": cadence_inferences_in_ramp,
            "cadenceSkipsInCoverageRamp": COVERAGE_RAMP_FRAMES - cadence_inferences_in_ramp,
            "rationale": (
                "1800 training frames (path_bridge_full_coverage_train_steps) are the coprime-stride "
                "full-coverage ramp at nrc_res_div=1 and the frame at which the bridge coverage ramp reaches "
                "1.0; it is not a converged network. 4000 frames add 2200 post-ramp frames (about 41.7 "
                "hold-out epochs at epoch=96) so held-out error, rolling error, n_train and n_drift have a "
                "post-ramp trend to judge. 3000 frames is the minimum accepted protocol length; 5000 is the "
                "recommended upper bound for one serial repeat."
            ),
        },
        "preflight": [
            "Use one build (same DLL SHA-256 and jar SHA-256) for all arms; do not rebuild, deploy, or edit the scenario between arms.",
            "Arm order is fixed A, B, C[, D]. Each arm is a fresh launch; env vars are read at process start, so they cannot be changed in-session.",
            "scripts/nrc-deadband-ab.ps1 sets bench_phase_timeout_sec=300 in the instance redstonerender.properties for the run (4000 frames exceed the default 45 s phase timeout; valid range 5..300) and restores the file afterwards.",
            "The driver pauses no other workload itself: own the client/GPU window (factory client lease) before -Execute.",
            "Each arm uses -GpuTiming, -FpsFrames 480, -StableSettle, -NoBuild, -PidScoped; amd_fg=0 so rendered fps is the measured cadence; LOD is pinned off as in the playable all-on profile. The 480-frame fps window fits the harness's fixed 8 s limit at >=60 fps rendered.",
            "DX12_NRC_PATH_BRIDGE=1 is pinned for every arm; A leaves cadence and max_gate unset, B/C/D pin them per the env table.",
        ],
        "arms": arms,
        "driver": {
            "execute": serial_driver,
            "dryRun": dry_driver,
            "defaultModeWithoutExecute": "dry-run (prints the plan; launches nothing and writes no instance config)",
        },
        "analysis": {
            "command": (
                "python eval/nrc_deadband.py analyze "
                + _ps_quote(str(out_path / "results-manifest.json"))
            ),
            "requiresForPass": [
                "A, B, C bench rows + diag logs (D optional unless --require-d)",
                "A/B and A/C matching captures and a temporal flicker burst (e.g. C frames spanning a cadence boundary)",
                "C gate crossing: at least one evidence line with gateRaw > 0.02 after deadband-only lines",
            ],
        },
        "defaultsNote": "Planner changes no default: DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE and ..._MAX_GATE remain unset/0 in the shipped configuration; D is diagnostic only.",
    }


# ---------------------------------------------------------------------------------------------
# Bench JSONL
# ---------------------------------------------------------------------------------------------


def _read_jsonl(path: Path) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    try:
        with path.open("r", encoding="utf-8-sig") as handle:
            for lineno, line in enumerate(handle, 1):
                line = line.strip()
                if not line:
                    continue
                try:
                    parsed = json.loads(line)
                except json.JSONDecodeError as exc:
                    raise AnalysisError(f"{path}:{lineno}: invalid JSON: {exc}") from exc
                if not isinstance(parsed, dict):
                    raise AnalysisError(f"{path}:{lineno}: JSONL row is not an object")
                rows.append(parsed)
    except OSError as exc:
        raise AnalysisError(f"cannot read bench JSONL {path}: {exc}") from exc
    return rows


def _select_row(path: Path, scenario_id: str, row_index: int | None = None) -> dict[str, Any] | None:
    rows = _read_jsonl(path)
    if not rows:
        return None
    if row_index is not None:
        if 0 <= row_index < len(rows):
            return rows[row_index]
        raise AnalysisError(f"rowIndex {row_index} out of range for {path} ({len(rows)} rows)")
    matching = [row for row in rows if str(row.get("id", "")) == scenario_id]
    if len(matching) == 1:
        return matching[0]
    if len(matching) > 1:
        raise AnalysisError(f"{path}: {len(matching)} rows match id {scenario_id!r}; set rowIndex in the manifest")
    if len(rows) == 1:
        return rows[0]
    return None


# ---------------------------------------------------------------------------------------------
# Diag log parsing (formats mirror radiance_cache.rs and Dx12RtShadowDriver.java)
# ---------------------------------------------------------------------------------------------

NUM_RE = r"[-+]?(?:nan|NaN|inf|Inf|infinity|Infinity|\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?"
_FRAME_LINE_RE = re.compile(r"\[dx12-nrc-gi\]\s+frame\s+(\d+):")
_METRIC_LINE_RE = re.compile(r"\[dx12-nrc-gi\]\s+metric f=frame=(\d+)")
_JAVA_DIAG_RE = re.compile(r"nrc diag:")


def _kv_float(line: str, key: str) -> float | None:
    match = re.search(rf"(?<![A-Za-z0-9_]){re.escape(key)}\s*=\s*({NUM_RE})", line)
    return float(match.group(1)) if match else None


def _kv_int(line: str, key: str) -> int | None:
    value = _kv_float(line, key)
    return int(value) if value is not None and math.isfinite(value) else None


def _kv_token(line: str, key: str) -> str | None:
    match = re.search(rf"(?<![A-Za-z0-9_]){re.escape(key)}=(\S+)", line)
    return match.group(1) if match else None


def _structured_metric_fields(line: str) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key in ("rel_l1_heldout", "rel_l1_heldout_rolling", "rel_l1_train", "rel_drift_heldout"):
        value = _kv_float(line, key)
        if value is not None:
            out[key] = value
    for key in ("n_heldout", "n_train", "n_drift", "n_rolling"):
        value = _kv_int(line, key)
        if value is not None:
            out[key] = value
    return out


def parse_frame_line(line: str) -> dict[str, Any] | None:
    """Parse one Rust `[dx12-nrc-gi] frame N:` periodic evidence line."""
    if not _FRAME_LINE_RE.search(line):
        return None
    record: dict[str, Any] = {"kind": "frame"}
    match = _FRAME_LINE_RE.search(line)
    assert match is not None
    record["frame"] = int(match.group(1))
    size = re.search(r"(\d+)x(\d+)\s+grid=(\d+)x(\d+)\s+\((\d+)\)", line)
    if size:
        record["width"], record["height"], record["grid_w"], record["grid_h"], record["grid_count"] = (
            int(value) for value in size.groups())
    match = re.search(r"inference~(\d+)", line)
    record["inference"] = int(match.group(1)) if match else None
    match = re.search(r"\strain=(\d+)", line)
    record["train_samples"] = int(match.group(1)) if match else None
    match = re.search(r"\breset=(\d+)", line)
    record["reset"] = int(match.group(1)) if match else None
    record["lr"] = _kv_float(line, "lr")
    record["frames"] = _kv_int(line, "frames")
    record["bridge_gate"] = _kv_float(line, "bridgeGate")
    record["targets"] = _kv_token(line, "targets")
    record["calib"] = _kv_int(line, "calib")
    record["pred_copy"] = _kv_int(line, "predCopy")
    record["guides"] = _kv_token(line, "guides")
    record["gate_lock"] = _kv_token(line, "gateLock")
    match = re.search(r"(?:^|\s)provider=(infer\+train|infer-only|train-only|skip)(?=\s|$)", line)
    record["provider_mode"] = match.group(1) if match else None
    record["cadence"] = _kv_int(line, "cadence")
    record["max_gate"] = _kv_float(line, "maxGate")
    record["gate_raw"] = _kv_float(line, "gateRaw")
    record["infer_pass"] = _kv_int(line, "inferPass")
    record["train_pass"] = _kv_int(line, "trainPass")
    record["skipped_infer"] = _kv_int(line, "skippedInfer")
    record["skipped_idle"] = _kv_int(line, "skippedIdle")
    record["has_provider_counters"] = all(record.get(key) is not None for key in (
        "cadence", "max_gate", "gate_raw", "infer_pass", "train_pass", "skipped_infer", "provider_mode"))
    return record


def parse_native_metric_line(line: str) -> dict[str, Any] | None:
    """Parse one Rust `[dx12-nrc-gi] metric f=frame=...` line."""
    if "metric f=" not in line or not _METRIC_LINE_RE.search(line):
        return None
    record: dict[str, Any] = {"kind": "metric", "source": "native_metric", "frame": None}
    match = _METRIC_LINE_RE.search(line)
    if match:
        record["frame"] = int(match.group(1))
    match = re.search(r"counters=(\d+)/(\d+)", line)
    if match:
        record["counters_infer"], record["counters_train"] = int(match.group(1)), int(match.group(2))
    match = re.search(r"canary=(0x[0-9A-Fa-f]+)", line)
    record["canary"] = match.group(1) if match else None
    match = re.search(r"\bgrid=(\d+)", line)
    record["grid_count"] = int(match.group(1)) if match else None
    match = re.search(
        rf"metric\[held relL1=({NUM_RE})\s+roll=({NUM_RE})\s+n=(\d+)\s+train relL1=({NUM_RE})\s+n=(\d+)\]",
        line)
    if match:
        record.update({
            "rel_l1_heldout": float(match.group(1)),
            "rel_l1_heldout_rolling": float(match.group(2)),
            "n_heldout": int(match.group(3)),
            "rel_l1_train": float(match.group(4)),
            "n_train": int(match.group(5)),
        })
    record["lr"] = _kv_float(line, "lr")
    record["resets"] = _kv_int(line, "resets")
    for key, value in _structured_metric_fields(line).items():
        record[key] = value
    return record


def parse_java_diag_line(line: str) -> dict[str, Any] | None:
    """Parse one Java `nrc diag:` line (System.err -> latest.log).

    This line is the only place `drift=<rel_drift_heldout> n=<n_drift>` is printed; the
    Rust `metric f=` summary has no n_drift field. It carries no frame number.
    """
    if "nrc diag:" not in line:
        return None
    record: dict[str, Any] = {"kind": "metric", "source": "java_diag", "frame": None}
    match = re.search(r"counters=(\d+)/(\d+)", line)
    if match:
        record["counters_infer"], record["counters_train"] = int(match.group(1)), int(match.group(2))
    match = re.search(r"canary=(0x[0-9A-Fa-f]+)", line)
    record["canary"] = match.group(1) if match else None
    match = re.search(
        rf"heldout relL1=({NUM_RE})(?:\s+absL1={NUM_RE})?(?:\s+meanTarget={NUM_RE})?\s+n=(\d+)", line)
    if match:
        record["rel_l1_heldout"] = float(match.group(1))
        record["n_heldout"] = int(match.group(2))
    match = re.search(
        rf"train relL1=({NUM_RE})(?:\s+absL1={NUM_RE})?(?:\s+meanTarget={NUM_RE})?\s+n=(\d+)", line)
    if match:
        record["rel_l1_train"] = float(match.group(1))
        record["n_train"] = int(match.group(2))
    record["rel_l1_heldout_rolling"] = _kv_float(line, "roll")
    record["lr"] = _kv_float(line, "lr")
    record["resets"] = _kv_int(line, "resets")
    match = re.search(rf"\bdrift=({NUM_RE})\s+n=(\d+)", line)
    if match:
        record["rel_drift_heldout"] = float(match.group(1))
        record["n_drift"] = int(match.group(2))
    match = re.search(r"\bframes=(\d+)", line)
    if match:
        record["frames"] = int(match.group(1))
    for key, value in _structured_metric_fields(line).items():
        record[key] = value
    return record


def parse_diag_log(path: Path) -> dict[str, Any]:
    """Stream a diag/log file and return the NRC records relevant to the A/B."""
    if not path.is_file():
        raise AnalysisError(f"diag log not found: {path}")
    frame_lines: list[dict[str, Any]] = []
    native_metrics: list[dict[str, Any]] = []
    java_diag: list[dict[str, Any]] = []
    try:
        with path.open("r", encoding="utf-8", errors="replace") as handle:
            for seq, raw in enumerate(handle):
                if "dx12-nrc-gi" not in raw and "nrc diag:" not in raw:
                    continue
                record = parse_frame_line(raw)
                if record is not None:
                    record["seq"] = len(frame_lines)
                    frame_lines.append(record)
                    continue
                record = parse_native_metric_line(raw)
                if record is not None:
                    record["seq"] = len(native_metrics)
                    native_metrics.append(record)
                    continue
                record = parse_java_diag_line(raw)
                if record is not None:
                    record["seq"] = len(java_diag)
                    java_diag.append(record)
    except OSError as exc:
        raise AnalysisError(f"cannot read diag log {path}: {exc}") from exc
    return {"path": str(path), "frame_lines": frame_lines,
            "native_metrics": native_metrics, "java_diag": java_diag}


def _merge_log_evidence(paths: list[Path]) -> dict[str, Any]:
    merged: dict[str, Any] = {"paths": [str(p) for p in paths], "frame_lines": [],
                              "native_metrics": [], "java_diag": [], "parse_errors": []}
    for path in paths:
        try:
            parsed = parse_diag_log(path)
        except AnalysisError as exc:
            merged["parse_errors"].append(str(exc))
            continue
        for key in ("frame_lines", "native_metrics", "java_diag"):
            merged[key].extend(parsed[key])
    # Stable order by sequence *within each file* is preserved by concatenation; frame lines get
    # re-sorted by frame number, metrics keep file/line order.
    merged["frame_lines"].sort(key=lambda r: (r["frame"], r["seq"]))
    for key in ("native_metrics", "java_diag"):
        for seq, record in enumerate(merged[key]):
            record["seq"] = seq
    return merged


# ---------------------------------------------------------------------------------------------
# Mechanism checks
# ---------------------------------------------------------------------------------------------


def _resets_delta(native_metrics: list[dict[str, Any]], start_frame: int, end_frame: int) -> int | None:
    """Resets accumulated over (start_frame, end_frame] from native metric lines, if covered."""
    points = [(m["frame"], m.get("resets")) for m in native_metrics
              if m.get("frame") is not None and m.get("resets") is not None]
    if not points:
        return None
    before = [p for p in points if p[0] <= start_frame]
    inside = [p for p in points if start_frame < p[0] <= end_frame]
    if not inside:
        # A metric cadence of every 10 frames can leave short windows uncovered; only claim zero
        # when a point exists at/before the start and at/after the end with no resets change.
        after = [p for p in points if p[0] >= end_frame]
        if before and after and before[-1][1] == after[0][1]:
            return 0
        return None
    base = before[-1][1] if before else 0
    return max(0, int(inside[-1][1]) - int(base))


def _check_arm_mechanism(arm_id: str, lines: list[dict[str, Any]], spec: dict[str, Any],
                         native_metrics: list[dict[str, Any]], thresholds: dict[str, float]) -> tuple[dict[str, Any], dict[str, Any]]:
    min_evidence = int(thresholds["min_frame_evidence"])
    expected = spec["expected"]
    summary: dict[str, Any] = {"arm": arm_id, "evidenceLines": len(lines)}
    failures: list[str] = []
    inconclusives: list[str] = []

    # Real diag logs also contain provider startup lines in the same `frame N:` family:
    # "promoted the ... buffers" notices and the initial 1715x964 pre-resize frames. Only
    # final-window frame lines carrying bridge guide evidence (or provider counters) are
    # mechanism evidence; ignoring the startup lines keeps the full-grid/guide checks strict.
    evidence_input = [r for r in lines
                        if r.get("width") is not None and r.get("height") is not None
                        and (r.get("guides") is not None or r.get("has_provider_counters"))]
    ignored = len(lines) - len(evidence_input)
    # Deduplicate exact duplicate frame records (e.g. a harvested slice overlapping a previous one),
    # but treat conflicting records at one frame as broken evidence.
    by_frame: dict[int, dict[str, Any]] = {}
    duplicates = 0
    for record in evidence_input:
        frame = record["frame"]
        prior = by_frame.get(frame)
        if prior is None:
            by_frame[frame] = record
        elif prior == record:
            duplicates += 1
        else:
            failures.append(f"conflicting diag evidence lines for frame {frame}")
    records = [by_frame[frame] for frame in sorted(by_frame)]
    summary["uniqueEvidenceLines"] = len(records)
    summary["duplicatesDropped"] = duplicates
    summary["ignoredNonEvidenceFrameLines"] = ignored
    if len(records) < min_evidence:
        status = "fail" if failures else "inconclusive"
        detail = (failures[0] if failures else
                  f"only {len(records)} frame evidence line(s); need >= {min_evidence}")
        summary["status"] = status
        return _gate(f"mechanism.{arm_id}", status, detail,
                     **{k: v for k, v in summary.items() if k != "status"}), summary

    # Every arm should evidence the path-primary bridge guides and the 2560x1440 full grid.
    for record in records:
        if record.get("guides") != "path-primary":
            failures.append(f"frame {record['frame']}: guides={record.get('guides')!r}, expected path-primary")
            break
    sizes = {(r.get("width"), r.get("height")) for r in records}
    grids = {r.get("grid_count") for r in records}
    if len(sizes) > 1:
        failures.append(f"render size changed within the arm: {sorted(sizes)}")
    if len(grids) > 1:
        failures.append(f"grid_count changed within the arm: {sorted(grids)}")
    summary["renderSize"] = sorted(sizes)
    summary["gridCount"] = sorted(g for g in grids if g is not None)

    if arm_id == "A":
        for record in records:
            if record.get("cadence") not in (None, 1):
                failures.append(f"frame {record['frame']}: control A has cadence={record.get('cadence')}")
            if record.get("max_gate") not in (None, 0.0):
                failures.append(f"frame {record['frame']}: control A has maxGate={record.get('max_gate')}")
            if record.get("provider_mode") in ("train-only", "skip", "infer-only"):
                failures.append(f"frame {record['frame']}: control A has provider={record.get('provider_mode')}")
            if record.get("skipped_infer") not in (None, 0):
                failures.append(f"frame {record['frame']}: control A reports skippedInfer={record.get('skipped_infer')}")
        summary["expected"] = {"cadence": 1, "maxGate": 0.0, "providerCountersExpected": False}
        summary["status"] = "fail" if failures else "pass"
        detail = failures[0] if failures else (
            f"control A: {len(records)} evidence lines, no cadence/threshold/provider skip active")
        return _gate(f"mechanism.{arm_id}", summary["status"], detail,
                     **{k: v for k, v in summary.items() if k != "status"}), summary

    # B/C/D must carry the full provider-counter suffix from the source.
    incomplete = [r["frame"] for r in records if not r.get("has_provider_counters")]
    if incomplete:
        inconclusives.append(f"provider counter fields missing on {len(incomplete)} line(s), e.g. frame {incomplete[0]}")
    complete = [r for r in records if r.get("has_provider_counters")]

    cadence = int(expected["cadence"])
    max_gate = float(expected["max_gate"])
    arm_ok = True
    states: list[bool] = []  # True = closed/deadband effective gate zero
    for record in complete:
        frame = record["frame"]
        raw = record["gate_raw"]
        eff = record["bridge_gate"]
        if not _finite(raw) or not _finite(eff):
            failures.append(f"frame {frame}: non-finite gateRaw={raw} bridgeGate={eff}")
            arm_ok = False
            states.append(False)
            continue
        if raw < 0:
            failures.append(f"frame {frame}: negative gateRaw={raw}")
        if record["cadence"] != cadence:
            failures.append(f"frame {frame}: cadence={record['cadence']}, expected {cadence}")
        if abs(record["max_gate"] - max_gate) > 5e-5:
            failures.append(f"frame {frame}: maxGate={record['max_gate']}, expected {max_gate}")
        if record["skipped_idle"] != 0:
            failures.append(f"frame {frame}: skippedIdle={record['skipped_idle']}, expected 0 (training every frame)")
        if record["train_pass"] != record["frames"]:
            failures.append(f"frame {frame}: trainPass={record['train_pass']} != frames={record['frames']} (training must run every frame)")
        if record["infer_pass"] + record["skipped_infer"] != record["frames"]:
            failures.append(f"frame {frame}: inferPass+skippedInfer={record['infer_pass'] + record['skipped_infer']} != frames={record['frames']}")
        if arm_id == "D" and abs(raw) > 1e-9:
            failures.append(f"frame {frame}: diagnostic D has gateRaw={raw}, expected pinned 0")
        closed = raw <= max_gate + 1e-9
        states.append(closed)
        if closed:
            if abs(eff) > 1e-9:
                failures.append(f"frame {frame}: raw gate {raw} is inside deadband (maxGate={max_gate}) but effective bridgeGate={eff}, expected 0")
            # Reset frames run the full path even inside the deadband (reset=1).
            if not record.get("reset") and record["targets"] not in (None, "sampled-only"):
                failures.append(f"frame {frame}: closed gate but targets={record['targets']}, expected sampled-only")
            if (frame % cadence != 0 and record["provider_mode"] == "infer+train"
                    and not record.get("reset")):
                failures.append(
                    f"frame {frame}: closed non-cadence line ran infer+train without reset=1")
        else:
            if abs(eff - raw) > 1.1e-4:
                failures.append(f"frame {frame}: open gate bridgeGate={eff} != gateRaw={raw} (above maxGate={max_gate})")
            if record["targets"] not in (None, "full-grid"):
                failures.append(f"frame {frame}: open gate but targets={record['targets']}, expected full-grid")
            if record["provider_mode"] != "infer+train":
                failures.append(f"frame {frame}: open gate provider={record['provider_mode']}, expected infer+train")

    # Before/after crossing. The live gate is allowed to come back down later (confidence is
    # measured), so "crossing" is the first open evidence line after at least one deadband-closed
    # line, with at least two consecutive open lines sampled. Every open line anywhere in the run
    # is separately checked above for provider=infer+train, full-grid targets and raw==effective.
    open_indices = [i for i, closed in enumerate(states) if not closed]
    max_open_run = 0
    run = 0
    for closed in states:
        run = 0 if closed else run + 1
        max_open_run = max(max_open_run, run)
    first_open = open_indices[0] if open_indices else None
    closed_before_first_open = sum(1 for s in states[:first_open] if s) if first_open is not None else 0
    closed_after_first_open = (sum(1 for s in states[first_open:] if s)
                               if first_open is not None else 0)
    summary["beforeAfter"] = {
        "closedLines": sum(1 for s in states if s),
        "openLines": sum(1 for s in states if not s),
        "crossingFrame": (complete[first_open]["frame"] if first_open is not None else None),
        "crossingGateRaw": (complete[first_open]["gate_raw"] if first_open is not None else None),
        "closedLinesBeforeCrossing": closed_before_first_open,
        "closedLinesAfterCrossing": closed_after_first_open,
        "maxConsecutiveOpenLines": max_open_run,
    }
    if arm_id == "C":
        if not open_indices:
            inconclusives.append("no gate crossing observed: every evidence line has gateRaw <= 0.02, so restore-to-full-inference is unverified")
        elif first_open == 0 or closed_before_first_open == 0:
            inconclusives.append("every evidence line is already above 0.02; deadband-before-crossing state is unverified")
        elif max_open_run < 2:
            inconclusives.append("no two consecutive evidence lines lie above 0.02 after the crossing; post-crossing full inference is not sampled twice")
    elif arm_id == "B":
        if any(not s for s in states) and not any(s for s in states):
            inconclusives.append("exact-zero arm B has no gateRaw == 0 evidence line before the positive gate")
    elif arm_id == "D":
        if open_indices:
            failures.append("diagnostic D saw an open gate despite DX12_NRC_FIXED_GATE=0")

    # Counter deltas between consecutive evidence lines.
    interval_results: list[dict[str, Any]] = []
    for index in range(1, len(complete)):
        prev, cur = complete[index - 1], complete[index]
        if not _finite(prev.get("gate_raw")) or not _finite(cur.get("gate_raw")):
            continue
        frame_a, frame_b = prev["frame"], cur["frame"]
        df = cur["frames"] - prev["frames"]
        d_infer = cur["infer_pass"] - prev["infer_pass"]
        d_skip = cur["skipped_infer"] - prev["skipped_infer"]
        d_train = cur["train_pass"] - prev["train_pass"]
        closed = states[index]
        prev_closed = states[index - 1]
        resets = _resets_delta(native_metrics, frame_a, frame_b)
        info: dict[str, Any] = {"from": frame_a, "to": frame_b, "closed": closed,
                                "previousClosed": prev_closed, "dFrames": df,
                                "dInfer": d_infer, "dSkip": d_skip, "dTrain": d_train,
                                "resets": resets, "provider": cur.get("provider_mode")}
        interval_results.append(info)
        if df <= 0:
            failures.append(f"frame {frame_b}: frames counter did not advance from frame {frame_a}")
            continue
        if d_infer < 0 or d_skip < 0 or d_train < 0:
            failures.append(f"frame {frame_b}: counter regression in (infer={d_infer}, skip={d_skip}, train={d_train})")
            continue
        if d_train != df:
            failures.append(f"frames {frame_a}->{frame_b}: trainPass delta {d_train} != frames delta {df}")
        # Counter deltas between the sparse evidence lines can only be bounded: with cadence N a
        # closed gate runs at least the multiples of N in (frame_a, frame_b], and an open or
        # reset frame can add inference up to every frame. The gate can dip/rise between the
        # printed lines, so neither dInfer == cadence count nor dInfer == dFrames is sound for
        # an interval; provider=, gateRaw/bridgeGate, targets and trainPass are checked at
        # every printed line instead.
        base = frame_b // cadence - frame_a // cadence
        info["expectedCadenceInferences"] = base
        info["transition"] = (not closed) != (not prev_closed)
        if d_infer < base:
            failures.append(
                f"frames {frame_a}->{frame_b}: inferPass delta {d_infer} < {base} cadence frames")
        if d_infer > df:
            failures.append(
                f"frames {frame_a}->{frame_b}: inferPass delta {d_infer} > frames delta {df}")
        if d_skip != df - d_infer:
            failures.append(
                f"frames {frame_a}->{frame_b}: skippedInfer delta {d_skip} != frames delta {df} - inferPass delta {d_infer}")
    summary["intervals"] = interval_results
    summary["expected"] = {"cadence": cadence, "maxGate": max_gate,
                           "fixedGate": expected.get("fixed_gate")}
    if failures:
        status = "fail"
        detail = failures[0] + (f" (+{len(failures) - 1} more)" if len(failures) > 1 else "")
    elif inconclusives:
        status = "inconclusive"
        detail = inconclusives[0] + (f" (+{len(inconclusives) - 1} more)" if len(inconclusives) > 1 else "")
    else:
        status = "pass"
        cross = summary["beforeAfter"].get("crossingFrame")
        detail = (f"cadence {cadence}, maxGate {max_gate}: {len(complete)} counter lines matched"
                  + (f"; crossing at frame {cross}" if cross is not None else "; no crossing expected/observed"))
    summary["failures"] = failures
    summary["inconclusives"] = inconclusives
    summary["status"] = status
    return _gate(f"mechanism.{arm_id}", status, detail,
                 **{k: v for k, v in summary.items() if k not in ("intervals", "status")},
                 intervalCount=len(interval_results)), summary


# ---------------------------------------------------------------------------------------------
# Timing checks
# ---------------------------------------------------------------------------------------------


def _timing_metric(row: dict[str, Any], name: str) -> dict[str, float] | None:
    source = row.get(name)
    if not isinstance(source, dict):
        return None
    out: dict[str, float] = {}
    for key in ("count", "mean", "p50", "p95", "max"):
        value = _num(source.get(key))
        if value is None:
            return None
        out[key] = value
    return out


def evaluate_arm_timing(arm_id: str, row: dict[str, Any] | None, thresholds: dict[str, float]
                        ) -> tuple[list[dict[str, Any]], dict[str, Any] | None]:
    gates: list[dict[str, Any]] = []
    if row is None:
        return [_gate(f"timing.{arm_id}.evidence", "inconclusive", "bench row missing")], None
    failures: list[str] = []
    inconclusives: list[str] = []
    info: dict[str, Any] = {"arm": arm_id}

    gpu_timing = row.get("gpuTiming")
    if not isinstance(gpu_timing, dict) or row.get("gpuTimingEnabled") is not True:
        inconclusives.append("GPU timing is off or gpuTiming object missing")
        gpu_timing = gpu_timing if isinstance(gpu_timing, dict) else {}
    else:
        if gpu_timing.get("nativeEnabled") is not True:
            inconclusives.append("gpuTiming.nativeEnabled is not true")
        freq = _num(gpu_timing.get("frequencyHz"))
        if freq is None or freq <= 0:
            failures.append(f"gpuTiming.frequencyHz invalid: {gpu_timing.get('frequencyHz')!r}")
        for key in ("anomalies", "droppedNoSlot", "droppedOverflow", "droppedAbandoned", "droppedEmpty"):
            value = gpu_timing.get(key)
            if not isinstance(value, (int, float)) or isinstance(value, bool):
                inconclusives.append(f"gpuTiming.{key} missing")
            elif value != 0:
                failures.append(f"gpuTiming.{key}={value}, expected 0")
        info["gpuTiming"] = {k: gpu_timing.get(k) for k in (
            "requested", "nativeEnabled", "frequencyHz", "windowFrames", "headerFrames", "pending",
            "anomalies", "droppedNoSlot", "droppedOverflow", "droppedAbandoned", "droppedEmpty",
            "reportDropped")}
        info["reportDroppedNote"] = (
            "reportDropped is the 2048-entry timing-report ring rolling over; it is a diagnostic, not a "
            "GPU drop counter, and does not gate.")

    min_samples = int(thresholds["min_timing_samples"])
    frame = _timing_metric(row, "gpuFrameMs")
    nrc_source = row.get("gpuPassMs", {}).get("nrc_update") if isinstance(row.get("gpuPassMs"), dict) else None
    nrc = _timing_metric({"nrc": nrc_source}, "nrc")
    if frame is None:
        inconclusives.append("gpuFrameMs missing or incomplete")
    if nrc is None:
        inconclusives.append("gpuPassMs.nrc_update missing or incomplete")
    if frame is not None and nrc is not None:
        if frame["count"] < min_samples:
            inconclusives.append(f"gpuFrameMs.count={int(frame['count'])} < {min_samples} samples")
        if nrc["count"] < min_samples:
            inconclusives.append(f"nrc_update.count={int(nrc['count'])} < {min_samples} samples")
        if frame["mean"] <= 0 or frame["p50"] <= 0:
            failures.append(f"gpuFrameMs non-positive (mean={frame['mean']}, p50={frame['p50']})")
        if nrc["mean"] <= 0 or nrc["p50"] <= 0:
            failures.append(f"nrc_update non-positive (mean={nrc['mean']}, p50={nrc['p50']})")
        if nrc["mean"] > frame["mean"] * 1.01 + 1e-9:
            inconclusives.append(
                f"nrc_update mean {nrc['mean']:.3f} ms exceeds gpuFrame mean {frame['mean']:.3f} ms; label mismatch or stale timing")
        if isinstance(gpu_timing, dict) and isinstance(gpu_timing.get("windowFrames"), (int, float)):
            if gpu_timing["windowFrames"] < min_samples:
                inconclusives.append(f"gpuTiming.windowFrames={gpu_timing['windowFrames']} < {min_samples}")

    fps = _num(row.get("fpsRendered"))
    fps_field = "fpsRendered"
    if fps is None:
        fps = _num(row.get("fps"))
        fps_field = "fps"
    if fps is None or fps <= 0:
        inconclusives.append("fpsRendered/fps missing or invalid")
    if row.get("fpsValid") is not True:
        inconclusives.append(f"fpsValid={row.get('fpsValid')!r}")
    if row.get("windowFocused") is not True:
        inconclusives.append(f"windowFocused={row.get('windowFocused')!r}; timing window is not focused")
    if "warnings" not in row:
        inconclusives.append("warnings field missing")
    elif row.get("warnings"):
        failures.append(f"bench warnings present: {row.get('warnings')}")

    info.update({
        "nrc_update": nrc, "gpuFrame": frame, "fps": fps, "fpsField": fps_field,
        "fpsValid": row.get("fpsValid"), "windowFocused": row.get("windowFocused"),
    })
    path_source = row.get("gpuPassMs", {}).get("path_trace") if isinstance(row.get("gpuPassMs"), dict) else None
    info["path_trace"] = _timing_metric({"p": path_source}, "p")

    if failures:
        status = "fail"
        detail = failures[0] + (f" (+{len(failures) - 1} more)" if len(failures) > 1 else "")
    elif inconclusives:
        status = "inconclusive"
        detail = inconclusives[0] + (f" (+{len(inconclusives) - 1} more)" if len(inconclusives) > 1 else "")
    else:
        status = "pass"
        detail = (f"gpuTiming clean, samples={int(nrc['count'])}, nrc_update mean/p50="
                  f"{nrc['mean']:.3f}/{nrc['p50']:.3f} ms, gpuFrame mean/p50="
                  f"{frame['mean']:.3f}/{frame['p50']:.3f} ms, fps={fps:.2f}")
    gates.append(_gate(f"timing.{arm_id}.evidence", status, detail,
                       **{k: v for k, v in info.items() if k != "arm"}))
    return gates, info


def evaluate_timing_comparisons(timings: dict[str, dict[str, Any]], required_arms: list[str],
                                thresholds: dict[str, float]) -> list[dict[str, Any]]:
    gates: list[dict[str, Any]] = []
    usable = all(a in timings and timings[a].get("nrc_update") and timings[a].get("gpuFrame")
                 and timings[a].get("fps") for a in required_arms)
    if not usable:
        gates.append(_gate("timing.comparison", "inconclusive",
                           "timing comparison needs complete nrc_update, gpuFrame and fps for every required arm"))
        return gates
    a = timings["A"]
    comparisons: dict[str, Any] = {}
    regression_failures: list[str] = []
    tol = float(thresholds["max_arm_regression"])
    for arm_id in required_arms:
        if arm_id == "A":
            continue
        t = timings[arm_id]
        entry = {
            "nrc_mean_reduction": _rel_reduction(a["nrc_update"]["mean"], t["nrc_update"]["mean"]),
            "nrc_p50_reduction": _rel_reduction(a["nrc_update"]["p50"], t["nrc_update"]["p50"]),
            "gpu_mean_reduction": _rel_reduction(a["gpuFrame"]["mean"], t["gpuFrame"]["mean"]),
            "gpu_p50_reduction": _rel_reduction(a["gpuFrame"]["p50"], t["gpuFrame"]["p50"]),
            "fps_gain": _rel_reduction(a["fps"], t["fps"]) * -1.0,
        }
        comparisons[arm_id] = entry
        if entry["nrc_mean_reduction"] < -tol:
            regression_failures.append(f"{arm_id}: nrc_update mean regressed {-entry['nrc_mean_reduction'] * 100:.1f}% (> {tol * 100:.0f}%)")
        if entry["gpu_mean_reduction"] < -tol:
            regression_failures.append(f"{arm_id}: gpuFrame mean regressed {-entry['gpu_mean_reduction'] * 100:.1f}% (> {tol * 100:.0f}%)")
        if entry["fps_gain"] < -tol:
            regression_failures.append(f"{arm_id}: fps regressed {-entry['fps_gain'] * 100:.1f}% (> {tol * 100:.0f}%)")
    gates.append(_gate("timing.no_regression", "fail" if regression_failures else "pass",
                       regression_failures[0] if regression_failures else
                       f"experimental arms within +/-{tol * 100:.0f}% of control A on nrc_update, gpuFrame mean and fps",
                       comparisons=comparisons))

    req = {
        "nrc_mean_reduction": float(thresholds["min_nrc_mean_reduction"]),
        "nrc_p50_reduction": float(thresholds["min_nrc_p50_reduction"]),
        "gpu_mean_reduction": float(thresholds["min_gpu_mean_reduction"]),
        "gpu_p50_reduction": float(thresholds["min_gpu_p50_reduction"]),
        "fps_gain": float(thresholds["min_fps_gain"]),
    }
    c = comparisons.get("C")
    if c is None:
        gates.append(_gate("timing.candidate_C_gain", "inconclusive", "arm C timing comparison missing"))
    else:
        misses = []
        for key, need in req.items():
            got = c.get(key)
            if not _finite(got):
                misses.append(f"{key}=NaN (need >= {need:.3f})")
            elif got < need:
                misses.append(f"{key}={got:.4f} < {need:.4f}")
        if misses:
            status = "fail"
            detail = "candidate C does not show the required measured timing win: " + "; ".join(misses)
        else:
            status = "pass"
            detail = (f"candidate C vs A: nrc_update mean -{c['nrc_mean_reduction'] * 100:.1f}% / p50 "
                      f"-{c['nrc_p50_reduction'] * 100:.1f}%; gpuFrame mean -{c['gpu_mean_reduction'] * 100:.1f}% / "
                      f"p50 -{c['gpu_p50_reduction'] * 100:.1f}%; fps +{c['fps_gain'] * 100:.1f}%")
        gates.append(_gate("timing.candidate_C_gain", status, detail, requirements=req, observed=c))
    if "B" in comparisons:
        b = comparisons["B"]
        gates.append(_gate("timing.arm_B_informational", "pass",
                           (f"arm B reported (not required to win; exact-zero only): nrc_update mean "
                            f"-{b['nrc_mean_reduction'] * 100:.1f}%, gpuFrame mean -{b['gpu_mean_reduction'] * 100:.1f}%, "
                            f"fps +{b['fps_gain'] * 100:.1f}%"), observed=b))
    if "D" in comparisons:
        d = comparisons["D"]
        gates.append(_gate("timing.arm_D_diagnostic", "pass",
                           (f"arm D diagnostic ceiling: nrc_update mean -{d['nrc_mean_reduction'] * 100:.1f}%, "
                            f"gpuFrame mean -{d['gpu_mean_reduction'] * 100:.1f}%, fps +{d['fps_gain'] * 100:.1f}%"),
                           observed=d))
    return gates


# ---------------------------------------------------------------------------------------------
# Training-only convergence checks
# ---------------------------------------------------------------------------------------------


def _series_fingerprint(sample: dict[str, Any]) -> tuple[Any, ...]:
    return (
        sample.get("counters_infer"), sample.get("counters_train"),
        sample.get("rel_l1_heldout"), sample.get("rel_l1_heldout_rolling"),
        sample.get("rel_l1_train"), sample.get("rel_drift_heldout"),
    )


def _slope(values: list[float]) -> float:
    n = len(values)
    if n < 2:
        return 0.0
    mean_x = (n - 1) / 2.0
    mean_y = sum(values) / n
    denom = sum((i - mean_x) ** 2 for i in range(n))
    if denom == 0:
        return 0.0
    return sum((i - mean_x) * (values[i] - mean_y) for i in range(n)) / denom


def evaluate_training(arm_id: str, evidence: dict[str, Any], thresholds: dict[str, float]
                      ) -> tuple[dict[str, Any], dict[str, Any]]:
    gate_id = f"training.{arm_id}"
    summary: dict[str, Any] = {"arm": arm_id}
    native = evidence.get("native_metrics", [])
    java_all = evidence.get("java_diag", [])
    # The Java `nrc diag:` line is emitted every 10 s. Drop its pre-live all-zero startup
    # readback (counters=0/0, n_heldout=0, n_train=0); it is not a training sample.
    java = [r for r in java_all
            if not ((r.get("n_heldout") in (None, 0)) and (r.get("n_train") in (None, 0)))]
    summary["nativeMetricLines"] = len(native)
    summary["javaDiagLines"] = len(java_all)
    summary["javaDiagTrainingLines"] = len(java)
    if not native and not java:
        return _gate(gate_id, "inconclusive", "no NRC metric/training evidence lines found in logs"), summary

    failures: list[str] = []
    inconclusives: list[str] = []
    min_samples = int(thresholds["min_metric_samples"])

    # Non-finite values and stale readbacks are checked on every source, including the sparse
    # Java diag series that supplies n_drift.
    for source_name, values in (("native_metric", native), ("java_diag", java)):
        if not values:
            continue
        for sample in values:
            for key in ("rel_l1_heldout", "rel_l1_heldout_rolling", "rel_l1_train", "rel_drift_heldout"):
                if sample.get(key) is not None and not _finite(sample.get(key)):
                    failures.append(f"non-finite {key}={sample.get(key)} in {source_name}")
                    break
        if source_name == "native_metric":
            frames = [s.get("frame") for s in values if s.get("frame") is not None]
            if len(frames) != len(values) or len(set(frames)) != len(frames):
                failures.append("native metric frames are missing or duplicated (stale/out-of-order readback)")
            elif any(b <= a for a, b in zip(frames, frames[1:])):
                failures.append("native metric frame numbers do not strictly increase (stale readback)")
        repeat = 1
        prev_fp: tuple[Any, ...] | None = None
        for sample in values:
            fp = _series_fingerprint(sample)
            if fp == prev_fp:
                repeat += 1
                if repeat >= 3:
                    failures.append(f"{source_name}: identical metric values repeated for {repeat} consecutive readbacks (stale)")
                    break
            else:
                repeat = 1
                prev_fp = fp

    # The dense native `metric f=` lines (every 10 frames) carry the convergence trend. The
    # Java `nrc diag:` lines (every 10 s) are the only source of n_drift and are used as the
    # supplementary drift/training-validity evidence. Fall back to whichever source exists.
    if len(native) >= min_samples:
        series_name, series = "native_metric", native
    elif len(java) >= min_samples:
        series_name, series = "java_diag", java
    elif native:
        series_name, series = "native_metric", native
    else:
        series_name, series = "java_diag", java
    summary["selectedSeries"] = series_name
    summary["samples"] = len(series)

    drift_name = None
    drift_series: list[dict[str, Any]] = []
    if java and any(r.get("n_drift") is not None for r in java):
        drift_name, drift_series = "java_diag", java
    elif native and any(r.get("n_drift") is not None for r in native):
        drift_name, drift_series = "native_metric", native
    summary["driftSeries"] = drift_name
    summary["driftEvidenceAvailable"] = bool(drift_series)
    if not drift_series:
        inconclusives.append(
            "no n_drift evidence: n_drift is carried only by the Java `nrc diag:` line (latest.log); harvest it or add structured n_drift= fields")
    else:
        valid_drift = [r for r in drift_series
                       if (r.get("n_drift") or 0) > 0 and (r.get("n_train") or 0) > 0
                       and (r.get("n_heldout") or 0) > 0]
        late_drift = valid_drift[len(valid_drift) // 2:] if valid_drift else []
        summary["driftValidLines"] = len(valid_drift)
        summary["driftLateValidLines"] = len(late_drift)
        summary["lateMedian_n_drift"] = _median([float(r.get("n_drift")) for r in late_drift]) if late_drift else 0.0
        summary["lateMedian_n_train"] = _median([float(r.get("n_train")) for r in late_drift]) if late_drift else 0.0
        summary["lateMedian_n_heldout"] = _median([float(r.get("n_heldout")) for r in late_drift]) if late_drift else 0.0
        if not late_drift or len(valid_drift) < 2:
            inconclusives.append(
                "n_drift, n_train or n_heldout is zero in the late Java diag readbacks (no valid drift/training sample)")

    if len(series) < min_samples:
        inconclusives.append(f"only {len(series)} metric readback(s) in {series_name}; need >= {min_samples}")
        status = "fail" if failures else "inconclusive"
        summary["status"] = status
        detail = failures[0] if failures else inconclusives[0]
        return _gate(gate_id, status, detail,
                     **{k: v for k, v in summary.items() if k != "status"}), summary

    third = max(1, len(series) // 3)
    first = series[:third]
    last = series[-third:]
    summary["sampleWindows"] = {"first": len(first), "late": len(last)}
    summary["firstFrames"] = {"first": first[0].get("frame"), "last": last[-1].get("frame")}

    def vals(window: list[dict[str, Any]], key: str) -> list[float]:
        return [float(s[key]) for s in window if s.get(key) is not None and _finite(s.get(key))]

    held_first = vals(first, "rel_l1_heldout")
    held_last = vals(last, "rel_l1_heldout")
    roll_first = vals(first, "rel_l1_heldout_rolling")
    roll_last = vals(last, "rel_l1_heldout_rolling")
    train_first = vals(first, "rel_l1_train")
    train_last = vals(last, "rel_l1_train")
    if not held_first or not held_last:
        inconclusives.append("rel_l1_heldout missing from the first or late metric window")
    if not roll_first or not roll_last:
        inconclusives.append("rel_l1_heldout_rolling missing from the first or late metric window")
    if not train_first or not train_last:
        inconclusives.append("rel_l1_train missing from the first or late metric window")

    for count_key in ("n_heldout", "n_train"):
        late_counts = [int(s[count_key]) for s in last if s.get(count_key) is not None]
        summary[f"lateMedian_{count_key}"] = _median([float(v) for v in late_counts]) if late_counts else None
        if len(late_counts) < len(last):
            inconclusives.append(f"{count_key} missing on some late metric readbacks")
        elif _median([float(v) for v in late_counts]) <= 0:
            inconclusives.append(f"{count_key} is zero in the late metric window (no valid training samples)")

    metrics_out: dict[str, Any] = {}
    if held_first and held_last:
        early_h, late_h = _median(held_first), _median(held_last)
        imp_h = _rel_reduction(early_h, late_h)
        metrics_out.update({"heldoutEarlyMedian": early_h, "heldoutLateMedian": late_h,
                            "heldoutImprovement": imp_h})
        need = float(thresholds["min_convergence_improvement"])
        if not _finite(imp_h) or imp_h <= 0:
            failures.append(f"non-convergence: held-out rel L1 did not decline (early median {early_h:.4f} -> late {late_h:.4f})")
        elif imp_h < need:
            failures.append(f"held-out rel L1 decline {imp_h * 100:.1f}% < required {need * 100:.1f}% (early {early_h:.4f} -> late {late_h:.4f})")
        late_values = [float(s["rel_l1_heldout"]) for s in last
                       if s.get("rel_l1_heldout") is not None and _finite(s.get("rel_l1_heldout"))]
        if len(late_values) >= 2:
            rise = _slope(late_values) * (len(late_values) - 1)
            rise_ratio = rise / max(abs(late_h), 1e-9)
            metrics_out["lateTailRiseRatio"] = rise_ratio
            if rise_ratio > float(thresholds["max_tail_rise"]):
                failures.append(f"late held-out error is rising ({rise_ratio * 100:.1f}% across the tail); not converged")
    if roll_first and roll_last:
        early_r, late_r = _median(roll_first), _median(roll_last)
        imp_r = _rel_reduction(early_r, late_r)
        metrics_out.update({"rollingEarlyMedian": early_r, "rollingLateMedian": late_r,
                            "rollingImprovement": imp_r})
        need = float(thresholds["min_convergence_improvement"])
        if not _finite(imp_r) or imp_r < need:
            failures.append(f"rolling held-out rel L1 decline {imp_r * 100 if _finite(imp_r) else float('nan'):.1f}% < required {need * 100:.1f}%")
    if train_first and train_last:
        early_t, late_t = _median(train_first), _median(train_last)
        div = float(thresholds["max_train_divergence"])
        metrics_out.update({"trainEarlyMedian": early_t, "trainLateMedian": late_t})
        if early_t > 0:
            ratio = late_t / early_t
            metrics_out["trainLateOverEarly"] = ratio
            if ratio > div:
                failures.append(f"train rel L1 diverged: late/early = {ratio:.2f} > {div:.2f} (early {early_t:.4f} -> late {late_t:.4f})")
        elif late_t > 0:
            failures.append(f"train rel L1 grew from {early_t:.4f} to {late_t:.4f}")
    summary["metrics"] = metrics_out

    if failures:
        status = "fail"
        detail = failures[0] + (f" (+{len(failures) - 1} more)" if len(failures) > 1 else "")
    elif inconclusives:
        status = "inconclusive"
        detail = inconclusives[0] + (f" (+{len(inconclusives) - 1} more)" if len(inconclusives) > 1 else "")
    else:
        status = "pass"
        m = metrics_out
        detail = (f"{series_name}: held-out rel L1 {m.get('heldoutEarlyMedian', float('nan')):.4f} -> "
                  f"{m.get('heldoutLateMedian', float('nan')):.4f} (-{m.get('heldoutImprovement', 0) * 100:.1f}%), "
                  f"rolling -{m.get('rollingImprovement', 0) * 100:.1f}%, train late/early "
                  f"{m.get('trainLateOverEarly', float('nan')):.2f}; late n_heldout/n_train/n_drift = "
                  f"{summary.get('lateMedian_n_heldout')}/{summary.get('lateMedian_n_train')}/{summary.get('lateMedian_n_drift')}")
    summary["status"] = status
    summary["failures"] = failures
    summary["inconclusives"] = inconclusives
    return _gate(gate_id, status, detail,
                 **{k: v for k, v in summary.items() if k != "status"}), summary


# ---------------------------------------------------------------------------------------------
# PNG decode and visual checks (8-bit RGB/RGBA/gray, non-interlaced)
# ---------------------------------------------------------------------------------------------


class PngError(Exception):
    pass


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(path: Path) -> tuple[int, int, bytes]:
    """Decode a non-interlaced 8-bit PNG to packed RGB bytes."""
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise PngError(f"cannot read PNG {path}: {exc}") from exc
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise PngError(f"{path}: not a PNG (bad signature)")
    pos = 8
    width = height = bit_depth = color_type = interlace = None
    idat = bytearray()
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        kind = data[pos + 4:pos + 8]
        chunk = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            if length != 13:
                raise PngError(f"{path}: bad IHDR length")
            width, height, bit_depth, color_type, _comp, _filter, interlace = struct.unpack(">IIBBBBB", chunk)
        elif kind == b"IDAT":
            idat.extend(chunk)
        elif kind == b"IEND":
            break
    if width is None or height is None:
        raise PngError(f"{path}: missing IHDR")
    if bit_depth != 8 or interlace != 0 or color_type not in (0, 2, 4, 6):
        raise PngError(f"{path}: unsupported PNG (bit_depth={bit_depth}, color_type={color_type}, interlace={interlace}); need non-interlaced 8-bit gray/RGB/RGBA")
    channels = {0: 1, 2: 3, 4: 2, 6: 4}[color_type]
    try:
        raw = zlib.decompress(bytes(idat))
    except zlib.error as exc:
        raise PngError(f"{path}: IDAT decompression failed: {exc}") from exc
    stride = width * channels
    if len(raw) < height * (stride + 1):
        raise PngError(f"{path}: truncated pixel data")
    out = bytearray()
    prior = bytearray(stride)
    offset = 0
    for _row in range(height):
        filter_type = raw[offset]
        offset += 1
        line = bytearray(raw[offset:offset + stride])
        offset += stride
        if filter_type == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xFF
        elif filter_type == 2:
            for i in range(stride):
                line[i] = (line[i] + prior[i]) & 0xFF
        elif filter_type == 3:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((left + prior[i]) >> 1)) & 0xFF
        elif filter_type == 4:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                up = prior[i]
                up_left = prior[i - channels] if i >= channels else 0
                line[i] = (line[i] + _paeth(left, up, up_left)) & 0xFF
        elif filter_type != 0:
            raise PngError(f"{path}: unsupported PNG filter {filter_type}")
        if channels == 3:
            out.extend(line)
        elif channels == 4:
            for i in range(0, stride, 4):
                out.extend(line[i:i + 3])
        elif channels == 2:
            for i in range(0, stride, 2):
                out.extend((line[i], line[i], line[i]))
        else:
            for value in line:
                out.extend((value, value, value))
        prior = line
    return width, height, bytes(out)


def _diff_images(a: bytes, b: bytes, threshold_over: int = 2) -> dict[str, float]:
    if len(a) != len(b):
        raise PngError("image sizes differ")
    total = 0
    maximum = 0
    over = 0
    count = len(a)
    for left, right in zip(a, b):
        diff = left - right
        if diff < 0:
            diff = -diff
        total += diff
        if diff > maximum:
            maximum = diff
        if diff > threshold_over:
            over += 1
    return {"mean_abs_8bit": total / count if count else 0.0, "max_abs_8bit": float(maximum),
            "fraction_over_2": over / count if count else 0.0, "channels": count,
            "mean_abs_norm": (total / count / 255.0) if count else 0.0,
            "max_abs_norm": maximum / 255.0}


def _load_capture(path: Path) -> tuple[int, int, bytes]:
    if not path.is_file():
        raise PngError(f"capture not found: {path}")
    return decode_png(path)


def evaluate_visual(captures: dict[str, str], flicker_entries: list[dict[str, Any]],
                    thresholds: dict[str, float]) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    gates: list[dict[str, Any]] = []
    summary: dict[str, Any] = {"pairs": {}, "flicker": []}

    def pair_check(pair_id: str, left_arm: str, right_arm: str, kind: str) -> None:
        left_path = captures.get(left_arm)
        right_path = captures.get(right_arm)
        if not left_path or not right_path:
            gates.append(_gate(f"visual.{pair_id}", "inconclusive",
                               f"capture for arm {left_arm if not left_path else right_arm} not supplied"))
            return
        try:
            lw, lh, lbytes = _load_capture(Path(left_path))
            rw, rh, rbytes = _load_capture(Path(right_path))
        except PngError as exc:
            gates.append(_gate(f"visual.{pair_id}", "inconclusive", str(exc)))
            return
        if (lw, lh) != (rw, rh):
            gates.append(_gate(f"visual.{pair_id}", "fail",
                               f"capture dimensions differ: {left_arm}={lw}x{lh} vs {right_arm}={rw}x{rh}"))
            return
        diff = _diff_images(lbytes, rbytes)
        max_gate = float(thresholds["max_gate"])
        if kind == "identity":
            mean_limit = float(thresholds["ab_max_mean_abs_8bit"])
            abs_limit = float(thresholds["ab_max_abs_8bit"])
            frac_limit = float(thresholds["ab_max_fraction_over_2"])
            theoretical = 0.0
        else:
            theoretical = float(thresholds["deadband_bound_factor"]) * max_gate * 255.0
            mean_limit = max(theoretical, float(thresholds["deadband_quantization_envelope_8bit"]))
            abs_limit = max(theoretical, float(thresholds["deadband_max_abs_floor_8bit"]))
            frac_limit = float(thresholds["deadband_max_fraction_over_2"])
        entry = {"kind": kind, "left": left_arm, "right": right_arm, "dimensions": [lw, lh],
                 "mean_abs_8bit": diff["mean_abs_8bit"], "max_abs_8bit": diff["max_abs_8bit"],
                 "fraction_over_2": diff["fraction_over_2"], "mean_abs_norm": diff["mean_abs_norm"],
                 "max_abs_norm": diff["max_abs_norm"], "limits": {
                     "mean_abs_8bit": mean_limit, "max_abs_8bit": abs_limit, "fraction_over_2": frac_limit},
                 "theoreticalLinearBoundNorm": float(thresholds["deadband_bound_factor"]) * max_gate if kind != "identity" else 0.0,
                 "theoreticalLinearBound8bit": theoretical}
        summary["pairs"][pair_id] = entry
        reasons = []
        if diff["mean_abs_8bit"] > mean_limit:
            reasons.append(f"mean abs diff {diff['mean_abs_8bit']:.3f}/255 > {mean_limit:.3f}/255")
        if diff["max_abs_8bit"] > abs_limit:
            reasons.append(f"max abs diff {diff['max_abs_8bit']:.1f}/255 > {abs_limit:.1f}/255")
        if diff["fraction_over_2"] > frac_limit:
            reasons.append(f"fraction of channels differing by >2 is {diff['fraction_over_2']:.4%} > {frac_limit:.4%}")
        if reasons:
            gates.append(_gate(f"visual.{pair_id}", "fail",
                               f"{left_arm} vs {right_arm} ({kind}) over bound: " + "; ".join(reasons), **entry))
        else:
            gates.append(_gate(f"visual.{pair_id}", "pass",
                               (f"{left_arm} vs {right_arm} ({kind}): mean {diff['mean_abs_8bit']:.4f}/255, "
                                f"max {diff['max_abs_8bit']:.0f}/255, frac>2 {diff['fraction_over_2']:.5%}"), **entry))

    pair_check("A_B_identity", "A", "B", "identity")
    pair_check("A_C_deadband", "A", "C", "deadband")

    # Flicker: temporal burst, optional frame indices to separate cadence-boundary pairs.
    min_frames = int(thresholds["min_flicker_frames"])
    adjacent_limit = float(thresholds["flicker_max_adjacent_mean_8bit"])
    pop_min = float(thresholds["pop_min_mean_8bit"])
    cadence_ratio = float(thresholds["flicker_cadence_ratio"])
    if not flicker_entries:
        gates.append(_gate("visual.flicker", "inconclusive",
                           "no temporal flicker burst supplied; a single still cannot prove no one-frame pop"))
        return gates, summary

    any_fail = False
    any_inconclusive = False
    for entry_index, entry in enumerate(flicker_entries):
        arm = str(entry.get("arm", "?"))
        frames = [str(p) for p in entry.get("frames", [])]
        indices = entry.get("frameIndices")
        gate_id = f"visual.flicker.{arm}" if len(flicker_entries) == 1 else f"visual.flicker.{arm}.{entry_index}"
        out: dict[str, Any] = {"arm": arm, "frameCount": len(frames), "frameIndices": indices}
        if len(frames) < min_frames:
            gates.append(_gate(gate_id, "inconclusive",
                               f"flicker burst has {len(frames)} frame(s); need >= {min_frames}"))
            any_inconclusive = True
            continue
        images: list[tuple[int, int, bytes]] = []
        load_error = None
        for frame_path in frames:
            try:
                images.append(_load_capture(Path(frame_path)))
            except PngError as exc:
                load_error = str(exc)
                break
        if load_error:
            gates.append(_gate(gate_id, "inconclusive", load_error))
            any_inconclusive = True
            continue
        if len({(w, h) for w, h, _ in images}) != 1:
            gates.append(_gate(gate_id, "fail", f"flicker frames have inconsistent dimensions: {sorted({(w, h) for w, h, _ in images})}"))
            any_fail = True
            continue
        diffs = [_diff_images(images[i][2], images[i + 1][2]) for i in range(len(images) - 1)]
        out["adjacentDiffs"] = [{"i": i, "mean_abs_8bit": d["mean_abs_8bit"], "max_abs_8bit": d["max_abs_8bit"]}
                                for i, d in enumerate(diffs)]
        failures: list[str] = []
        for i, diff in enumerate(diffs):
            if diff["mean_abs_8bit"] > adjacent_limit:
                failures.append(f"adjacent frames {i}->{i + 1}: mean abs diff {diff['mean_abs_8bit']:.3f}/255 > {adjacent_limit:.3f}/255")
        # One-frame pop: both adjacent steps are large while the skip step is small.
        for i in range(1, len(images) - 1):
            d_prev, d_next = diffs[i - 1], diffs[i]
            d_skip = _diff_images(images[i - 1][2], images[i + 1][2])
            if (d_prev["mean_abs_8bit"] >= pop_min and d_next["mean_abs_8bit"] >= pop_min
                    and d_skip["mean_abs_8bit"] <= 0.5 * min(d_prev["mean_abs_8bit"], d_next["mean_abs_8bit"])
                    and d_skip["mean_abs_8bit"] + 0.25 < min(d_prev["mean_abs_8bit"], d_next["mean_abs_8bit"])):
                failures.append(
                    f"one-frame pop at burst index {i}: step diffs {d_prev['mean_abs_8bit']:.3f}/{d_next['mean_abs_8bit']:.3f} "
                    f"but {i - 1}->{i + 1} is {d_skip['mean_abs_8bit']:.3f}/255")
                break
        boundary_evaluated = False
        if isinstance(indices, list) and len(indices) == len(frames):
            try:
                frame_numbers = [int(value) for value in indices]
            except (TypeError, ValueError):
                frame_numbers = []
            if frame_numbers:
                cadence = int(thresholds.get("cadence_for_flicker", 16))
                boundary_means: list[float] = []
                other_means: list[float] = []
                for i, diff in enumerate(diffs):
                    crosses = frame_numbers[i + 1] // cadence > frame_numbers[i] // cadence
                    (boundary_means if crosses else other_means).append(diff["mean_abs_8bit"])
                out["cadenceBoundaryPairs"] = len(boundary_means)
                out["nonBoundaryPairs"] = len(other_means)
                if boundary_means and other_means:
                    boundary_evaluated = True
                    b_mean = _mean(boundary_means)
                    o_mean = _mean(other_means)
                    out["boundaryMeanAbs8bit"] = b_mean
                    out["nonBoundaryMeanAbs8bit"] = o_mean
                    allowed = max(adjacent_limit, o_mean * cadence_ratio)
                    if b_mean > allowed:
                        failures.append(
                            f"cadence-boundary flicker: mean abs {b_mean:.3f}/255 > max({adjacent_limit:.3f}, "
                            f"{cadence_ratio:.1f} x non-boundary {o_mean:.3f}) = {allowed:.3f}/255")
                elif boundary_means:
                    boundary_evaluated = True
                    out["boundaryMeanAbs8bit"] = _mean(boundary_means)
                    out["nonBoundaryPairs"] = 0
        out["boundaryEvaluated"] = boundary_evaluated
        if failures:
            any_fail = True
            out["failures"] = failures
            gates.append(_gate(gate_id, "fail", failures[0], **out))
        else:
            max_mean = max(d["mean_abs_8bit"] for d in diffs)
            gates.append(_gate(gate_id, "pass",
                               (f"arm {arm}: {len(frames)} frames, max adjacent mean {max_mean:.4f}/255, no pop; "
                                f"cadence-boundary ratio {'evaluated' if boundary_evaluated else 'not evaluated (no/incomplete frameIndices)'}"),
                               **out))
        summary["flicker"].append(out)
    if any_fail:
        return gates, summary
    if any_inconclusive:
        return gates, summary
    return gates, summary


# ---------------------------------------------------------------------------------------------
# Comparability / protocol checks
# ---------------------------------------------------------------------------------------------


def _row_profile_signature(row: dict[str, Any]) -> str:
    return json.dumps(row.get("effectiveConfig", {}), sort_keys=True, separators=(",", ":"))


def evaluate_comparability(rows: dict[str, dict[str, Any] | None], required_arms: list[str],
                           thresholds: dict[str, float]) -> list[dict[str, Any]]:
    gates: list[dict[str, Any]] = []
    missing = [a for a in required_arms if rows.get(a) is None]
    if missing:
        gates.append(_gate("comparability.arms", "inconclusive",
                           f"missing bench row for required arm(s): {', '.join(missing)}"))
        return gates
    present = [a for a in required_arms if rows.get(a) is not None]
    gates.append(_gate("comparability.arms", "pass", f"bench rows present for {', '.join(present)}"))

    # Build / jar / adapter equality.
    build_failures: list[str] = []
    build_inconclusive: list[str] = []
    for key in ("dllSha256", "jarSha256", "adapter"):
        values = {a: (rows[a].get("build") or {}).get(key) for a in present if isinstance(rows[a].get("build"), dict)}
        if len(values) != len(present) or any(not v for v in values.values()):
            build_inconclusive.append(f"build.{key} missing on at least one arm")
        elif len(set(values.values())) != 1:
            build_failures.append(f"build.{key} differs across arms: " + ", ".join(f"{a}={values[a]}" for a in present))
    status = "fail" if build_failures else ("inconclusive" if build_inconclusive else "pass")
    gates.append(_gate("comparability.build", status,
                       build_failures[0] if build_failures else (build_inconclusive[0] if build_inconclusive else
                       "same dllSha256, jarSha256 and adapter on every arm"),
                       hashes={a: {"dllSha256": (rows[a].get("build") or {}).get("dllSha256"),
                                    "jarSha256": (rows[a].get("build") or {}).get("jarSha256"),
                                    "adapter": (rows[a].get("build") or {}).get("adapter")} for a in present}))

    # Same scenario id, profile, pose, sample settings and warmup.
    common_failures: list[str] = []
    common_inconclusive: list[str] = []
    ids = {a: rows[a].get("id") for a in present}
    if len(set(ids.values())) != 1:
        common_failures.append("bench rows are different scenario ids: " + ", ".join(f"{a}={ids[a]}" for a in present))
    profiles = {a: _row_profile_signature(rows[a]) for a in present}
    if len(set(profiles.values())) != 1:
        common_failures.append("effectiveConfig differs across arms (profile was not held fixed)")
    pose_keys = ("poseRequested", "camPose", "yaw", "pitch")
    for key in pose_keys:
        values = {a: rows[a].get(key) for a in present}
        if any(v is None for v in values.values()):
            common_inconclusive.append(f"{key} missing on at least one arm")
        elif len({json.dumps(v, sort_keys=True) for v in values.values()}) != 1:
            common_failures.append(f"{key} differs across arms: " + ", ".join(f"{a}={values[a]}" for a in present))
    for key in ("warmupFrames", "sampleCount", "sampleStride"):
        values = {a: rows[a].get(key) for a in present}
        if any(v is None for v in values.values()):
            common_inconclusive.append(f"{key} missing on at least one arm")
        elif len(set(values.values())) != 1:
            common_failures.append(f"{key} differs across arms: " + ", ".join(f"{a}={values[a]}" for a in present))
    if len({rows[a].get("warmupFrames") for a in present}) == 1:
        wf = rows[present[0]].get("warmupFrames")
        if isinstance(wf, (int, float)) and wf < float(thresholds["min_warmup_frames"]):
            common_inconclusive.append(
                f"warmupFrames={wf} < protocol minimum {int(thresholds['min_warmup_frames'])}; convergence/crossing not sufficiently observed")
    status = "fail" if common_failures else ("inconclusive" if common_inconclusive else "pass")
    gates.append(_gate("comparability.pose_profile", status,
                       common_failures[0] if common_failures else (common_inconclusive[0] if common_inconclusive else
                       "same scenario id, effectiveConfig, pose, warmup and sample settings on every arm")))

    # Geometry match and zero capture/sample deltas.
    geo_failures: list[str] = []
    geo_inconclusive: list[str] = []
    captures_geo: dict[str, dict[str, Any]] = {}
    for arm in present:
        row = rows[arm]
        scene = row.get("scene")
        if not isinstance(scene, dict):
            geo_inconclusive.append(f"{arm}: scene counters missing")
            continue
        at_capture = scene.get("atCapture")
        capture_delta = scene.get("captureDelta")
        sample_delta = scene.get("sampleDelta")
        if not isinstance(at_capture, dict) or not isinstance(capture_delta, dict):
            geo_inconclusive.append(f"{arm}: scene.atCapture/captureDelta missing")
            continue
        captures_geo[arm] = {k: at_capture.get(k) for k in ("sections", "built", "tris", "tlas")}
        for delta_name, delta in (("captureDelta", capture_delta), ("sampleDelta", sample_delta)):
            if not isinstance(delta, dict):
                if delta_name == "captureDelta":
                    geo_inconclusive.append(f"{arm}: {delta_name} missing")
                continue
            for key in ("sections", "built", "tris"):
                value = delta.get(key)
                if not isinstance(value, (int, float)) or isinstance(value, bool):
                    geo_inconclusive.append(f"{arm}: {delta_name}.{key} missing")
                elif value != 0:
                    geo_failures.append(f"{arm}: {delta_name}.{key}={value}, expected 0")
            if delta.get("tlasChanged") is True:
                geo_failures.append(f"{arm}: {delta_name}.tlasChanged=true, expected false")
    if len(captures_geo) == len(present):
        for key in ("sections", "built", "tris", "tlas"):
            values = {a: captures_geo[a].get(key) for a in present}
            if any(v is None for v in values.values()):
                geo_inconclusive.append(f"scene.atCapture.{key} missing on at least one arm")
            elif len({json.dumps(v, sort_keys=True) for v in values.values()}) != 1:
                geo_failures.append(f"geometry mismatch: scene.atCapture.{key} differs across arms: "
                                    + ", ".join(f"{a}={values[a]}" for a in present))
        tris = [captures_geo[a].get("tris") for a in present]
        if all(isinstance(v, (int, float)) for v in tris) and any(v <= 0 for v in tris):
            geo_failures.append(f"geometry missing: tris={tris}")
    status = "fail" if geo_failures else ("inconclusive" if geo_inconclusive else "pass")
    gates.append(_gate("geometry.match", status,
                       geo_failures[0] if geo_failures else (geo_inconclusive[0] if geo_inconclusive else
                       "sections/built/tris/tlas identical across arms; captureDelta and sampleDelta zero"),
                       atCapture=captures_geo))

    # Stable settle is required to call the geometry-settled. Built-count settle is not enough.
    settle_failures: list[str] = []
    settle_inconclusive: list[str] = []
    settle_evidence: dict[str, Any] = {}
    for arm in present:
        settle = rows[arm].get("settle")
        if not isinstance(settle, dict):
            settle_inconclusive.append(f"{arm}: settle object missing")
            continue
        settle_evidence[arm] = {k: settle.get(k) for k in ("mode", "settled", "timedOut", "checks", "frames")}
        if settle.get("mode") != "stable":
            settle_inconclusive.append(f"{arm}: settle.mode={settle.get('mode')!r}, not 'stable'; geometry quiescence not proven")
        if settle.get("timedOut") is True:
            settle_failures.append(f"{arm}: settle timed out (UNSTABLE scene state)")
        if settle.get("settled") is not True:
            if settle.get("mode") == "stable" and settle.get("timedOut") is not True:
                settle_inconclusive.append(f"{arm}: settle.settled is not true")
    status = "fail" if settle_failures else ("inconclusive" if settle_inconclusive else "pass")
    gates.append(_gate("protocol.settle", status,
                       settle_failures[0] if settle_failures else (settle_inconclusive[0] if settle_inconclusive else
                       "stable settle reached on every arm (settled, no timeout)"),
                       settle=settle_evidence))
    return gates


# ---------------------------------------------------------------------------------------------
# Manifest loading and report orchestration
# ---------------------------------------------------------------------------------------------


def _normalize_manifest(raw: dict[str, Any], bench_args: dict[str, list[str]], log_args: dict[str, list[str]],
                        capture_args: dict[str, str], frames_args: dict[str, list[str]],
                        require_d: bool) -> dict[str, Any]:
    manifest = dict(raw)
    arms_in = manifest.get("arms") or {}
    if not isinstance(arms_in, dict):
        raise AnalysisError("manifest.arms must be an object keyed by A, B, C, D")
    arms: dict[str, dict[str, Any]] = {}
    for arm_id, value in arms_in.items():
        if arm_id not in ARM_ORDER:
            raise AnalysisError(f"unknown arm {arm_id!r} in manifest; expected one of {ARM_ORDER}")
        if isinstance(value, str):
            value = {"bench": value}
        if not isinstance(value, dict):
            raise AnalysisError(f"manifest.arms.{arm_id} must be an object or a bench JSONL path")
        logs = value.get("logs")
        if logs is None:
            logs = []
        elif isinstance(logs, str):
            logs = [logs]
        elif not isinstance(logs, list):
            raise AnalysisError(f"manifest.arms.{arm_id}.logs must be a string or list")
        # The same physical log passed twice (e.g. dll-diag.log and latest.log resolving to one
        # file) must not duplicate metric readbacks and look like stale evidence.
        deduped_logs: list[str] = []
        seen_logs: set[str] = set()
        for entry in logs:
            key = str(Path(str(entry)).resolve()).lower()
            if key not in seen_logs:
                seen_logs.add(key)
                deduped_logs.append(str(entry))
        arms[arm_id] = {
            "bench": value.get("bench") or value.get("benchJsonl"),
            "logs": deduped_logs,
            "capture": value.get("capture"),
            "frames": list(value.get("frames") or []),
            "frameIndices": value.get("frameIndices"),
            "rowIndex": value.get("rowIndex"),
        }
    for arm_id, paths in bench_args.items():
        arms.setdefault(arm_id, {"bench": None, "logs": [], "capture": None, "frames": [], "frameIndices": None, "rowIndex": None})
        if len(paths) > 1:
            raise AnalysisError(f"--bench {arm_id} given more than once")
        arms[arm_id]["bench"] = paths[0]
    for arm_id, paths in log_args.items():
        arms.setdefault(arm_id, {"bench": None, "logs": [], "capture": None, "frames": [], "frameIndices": None, "rowIndex": None})
        arms[arm_id]["logs"].extend(paths)
    for arm_id, path in capture_args.items():
        arms.setdefault(arm_id, {"bench": None, "logs": [], "capture": None, "frames": [], "frameIndices": None, "rowIndex": None})
        arms[arm_id]["capture"] = path
    for arm_id, paths in frames_args.items():
        arms.setdefault(arm_id, {"bench": None, "logs": [], "capture": None, "frames": [], "frameIndices": None, "rowIndex": None})
        arms[arm_id]["frames"].extend(paths)
    manifest["arms"] = arms
    manifest["captures"] = dict(manifest.get("captures") or {})
    for arm_id, arm in arms.items():
        if arm.get("capture"):
            manifest["captures"].setdefault(arm_id, arm["capture"])
    flicker = manifest.get("flicker")
    if flicker is None:
        flicker = []
    if isinstance(flicker, dict):
        flicker = [flicker]
    if not isinstance(flicker, list):
        raise AnalysisError("manifest.flicker must be a list")
    # Arms with frames but no explicit flicker entry become one entry each.
    for arm_id, arm in arms.items():
        if arm.get("frames"):
            flicker.append({"arm": arm_id, "frames": arm["frames"], "frameIndices": arm.get("frameIndices")})
    manifest["flicker"] = flicker
    required = manifest.get("requiredArms")
    if required is None:
        required = list(REQUIRED_ARMS_DEFAULT)
        if require_d:
            required.append("D")
        elif "D" in arms and arms["D"].get("bench"):
            # D is optional; include it for reporting if fully supplied, but do not require it.
            pass
    required = [str(a) for a in required]
    for arm_id in required:
        if arm_id not in ARM_ORDER:
            raise AnalysisError(f"manifest.requiredArms has unknown arm {arm_id!r}")
    if require_d and "D" not in required:
        required.append("D")
    for arm_id in ("A", "B", "C"):
        if arm_id not in required:
            raise AnalysisError("requiredArms must include A, B and C")
    manifest["requiredArms"] = required
    thresholds = dict(DEFAULT_THRESHOLDS)
    overrides = manifest.get("thresholds") or {}
    if not isinstance(overrides, dict):
        raise AnalysisError("manifest.thresholds must be an object")
    for key, value in overrides.items():
        if key not in DEFAULT_THRESHOLDS:
            raise AnalysisError(f"unknown threshold {key!r}")
        number = _num(value)
        if number is None:
            raise AnalysisError(f"threshold {key} must be a finite number")
        thresholds[key] = number
    manifest["thresholds"] = thresholds
    manifest["scenarioId"] = str(manifest.get("scenarioId") or DEFAULT_SCENARIO_ID)
    return manifest


def analyze_manifest(manifest: dict[str, Any]) -> dict[str, Any]:
    thresholds = manifest["thresholds"]
    required_arms: list[str] = manifest["requiredArms"]
    scenario_id = manifest["scenarioId"]
    arms_cfg: dict[str, dict[str, Any]] = manifest["arms"]
    gates: list[dict[str, Any]] = []
    arms_out: dict[str, Any] = {}

    rows: dict[str, dict[str, Any] | None] = {}
    for arm_id in ARM_ORDER:
        if arm_id not in arms_cfg:
            continue
        arm = arms_cfg[arm_id]
        if not arm.get("bench"):
            rows[arm_id] = None
            arms_out[arm_id] = {"bench": None, "logs": [], "benchError": "bench JSONL path not supplied"}
            continue
        bench_path = Path(arm["bench"])
        try:
            row = _select_row(bench_path, scenario_id, arm.get("rowIndex"))
            rows[arm_id] = row
            arms_out[arm_id] = {"bench": str(bench_path), "logs": list(arm.get("logs") or [])}
            if row is None:
                arms_out[arm_id]["benchError"] = f"no row with id {scenario_id!r}"
                gates.append(_gate(f"evidence.bench.{arm_id}", "inconclusive",
                                   f"{bench_path}: no row with id {scenario_id!r}"))
        except AnalysisError as exc:
            rows[arm_id] = None
            arms_out[arm_id] = {"bench": str(bench_path), "logs": list(arm.get("logs") or []), "benchError": str(exc)}
            gates.append(_gate(f"evidence.bench.{arm_id}", "inconclusive", str(exc)))

    # Ensure required arms are represented in rows (as None when missing) for comparability.
    for arm_id in required_arms:
        rows.setdefault(arm_id, None)

    comparability_gates = evaluate_comparability(rows, required_arms, thresholds)
    gates.extend(comparability_gates)

    # Per-arm logs, mechanism, timing, training.
    timings: dict[str, dict[str, Any]] = {}
    for arm_id in ARM_ORDER:
        arm = arms_cfg.get(arm_id)
        row = rows.get(arm_id)
        if arm is None:
            continue
        log_paths = [Path(p) for p in arm.get("logs") or []]
        evidence: dict[str, Any] = {"frame_lines": [], "native_metrics": [], "java_diag": [], "parse_errors": []}
        if not log_paths:
            gates.append(_gate(f"evidence.logs.{arm_id}", "inconclusive",
                               f"no diag/latest log supplied for arm {arm_id}"))
        else:
            exists = [p for p in log_paths if p.is_file()]
            missing_logs = [str(p) for p in log_paths if not p.is_file()]
            if missing_logs:
                gates.append(_gate(f"evidence.logs.{arm_id}", "inconclusive",
                                   f"log file(s) not found: {', '.join(missing_logs)}"))
            if exists:
                evidence = _merge_log_evidence(exists)
                parse_errors = evidence.get("parse_errors") or []
                if parse_errors:
                    gates.append(_gate(f"evidence.logs.{arm_id}", "inconclusive",
                                       f"unreadable log(s): {parse_errors[0]}"))
        arms_out.setdefault(arm_id, {})["logEvidence"] = {
            "frameLines": len(evidence["frame_lines"]),
            "nativeMetricLines": len(evidence["native_metrics"]),
            "javaDiagLines": len(evidence["java_diag"]),
        }

        if arm_id in ARM_SPECS:
            # Arm A (control) legitimately omits provider counters. B/C/D must show them.
            spec = ARM_SPECS[arm_id]
            if arm_id == "D" and "D" not in required_arms and row is None:
                continue
            mech_gate, mech_summary = _check_arm_mechanism(
                arm_id, evidence["frame_lines"], spec, evidence["native_metrics"], thresholds)
            gates.append(mech_gate)
            arms_out[arm_id]["mechanism"] = mech_summary
            train_gate, train_summary = evaluate_training(arm_id, evidence, thresholds)
            gates.append(train_gate)
            arms_out[arm_id]["training"] = train_summary

        timing_gates, timing_info = evaluate_arm_timing(arm_id, row, thresholds)
        gates.extend(timing_gates)
        if timing_info is not None:
            timings[arm_id] = timing_info

    # Timing comparison only over arms that are required plus any fully present optional arm.
    compare_arms = list(required_arms)
    for extra in ("D",):
        if extra not in compare_arms and extra in rows and rows[extra] is not None and extra in timings:
            if (arms_cfg.get(extra) or {}).get("bench"):
                compare_arms.append(extra)
    gates.extend(evaluate_timing_comparisons(timings, compare_arms, thresholds))

    # Visual checks: captures and flicker.
    captures = manifest.get("captures") or {}
    visual_gates, visual_summary = evaluate_visual(captures, manifest.get("flicker") or [], thresholds)
    gates.extend(visual_gates)

    verdict = _worst(g["status"] for g in gates)
    counts = {status: sum(1 for g in gates if g["status"] == status) for status in ("pass", "fail", "inconclusive")}
    failing = [g["id"] for g in gates if g["status"] == "fail"]
    unconclusive = [g["id"] for g in gates if g["status"] == "inconclusive"]
    if verdict == "pass":
        summary = "PASS: every required mechanism, convergence, timing, geometry and visual gate passed."
    elif verdict == "fail":
        summary = "FAIL: " + ", ".join(failing[:6]) + (" ..." if len(failing) > 6 else "")
    else:
        summary = "INCONCLUSIVE: missing/insufficient evidence at " + ", ".join(unconclusive[:6]) + (
            " ..." if len(unconclusive) > 6 else "")
    return {
        "schema": SCHEMA_REPORT,
        "verdict": verdict,
        "summary": summary,
        "gateCounts": counts,
        "failedGates": failing,
        "inconclusiveGates": unconclusive,
        "gates": gates,
        "arms": arms_out,
        "timing": timings,
        "visual": visual_summary,
        "thresholds": thresholds,
        "requiredArms": required_arms,
        "runtimeMeasurementPerformed": False,
        "note": ("Offline analysis only. PASS is relative to the protocol thresholds and the supplied evidence; "
                 "it is not proof of the spec's linear-light bound (PNG diffs are display-encoded channel units)."),
    }


# ---------------------------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------------------------


def _parse_arm_value(text: str, option: str) -> tuple[str, str]:
    if "=" not in text:
        raise AnalysisError(f"{option} expects ARM=PATH, got {text!r}")
    arm, path = text.split("=", 1)
    arm = arm.strip().upper()
    if arm not in ARM_ORDER:
        raise AnalysisError(f"{option}: unknown arm {arm!r}; expected A, B, C or D")
    if not path:
        raise AnalysisError(f"{option}: missing path after ARM=")
    return arm, path


def _print_human(report: dict[str, Any]) -> None:
    print(f"VERDICT: {report['verdict'].upper()}")
    print(report["summary"])
    counts = report["gateCounts"]
    print(f"gates: {counts['pass']} pass, {counts['fail']} fail, {counts['inconclusive']} inconclusive")
    for gate in report["gates"]:
        print(f"[{gate['status']:12s}] {gate['id']}: {gate['detail']}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="nrc_deadband.py",
        description="Offline NRC closed-gate deadband A/B planner and analyzer (never launches the client or GPU).")
    sub = parser.add_subparsers(dest="command", required=True)

    plan_p = sub.add_parser("plan", help="emit the serial four-arm launch plan")
    plan_p.add_argument("--run-id", default=DEFAULT_RUN_ID)
    plan_p.add_argument("--out-dir", default=None, help="artifact directory (default bench/nrc-deadband/<run-id>)")
    plan_p.add_argument("--include-d", action="store_true", help="include optional diagnostic arm D")
    plan_p.add_argument("--instance-id", default="DX12-26.4-factory")
    plan_p.add_argument("--repo-root", default=None)
    plan_p.add_argument("--dll-path", default=None)
    plan_p.add_argument("--timeout-sec", type=int, default=1800)
    plan_p.add_argument("--json", action="store_true", help="print the plan JSON")
    plan_p.add_argument("--output", default=None, help="also write the plan JSON to this path")

    an_p = sub.add_parser("analyze", help="analyze bench JSONL, diag logs and optional captures")
    an_p.add_argument("manifest", nargs="?", help="results manifest JSON (schema redstone.nrc-deadband.results/1)")
    an_p.add_argument("--bench", action="append", default=[], metavar="ARM=PATH", help="bench JSONL row source")
    an_p.add_argument("--log", action="append", default=[], metavar="ARM=PATH",
                      help="diag log (dll-diag.log and/or latest.log); repeat for multiple logs per arm")
    an_p.add_argument("--capture", action="append", default=[], metavar="ARM=PATH", help="single capture PNG for an arm")
    an_p.add_argument("--frames", action="append", default=[], metavar="ARM=PATH",
                      help="repeatable: append one PNG to the temporal flicker burst for an arm")
    an_p.add_argument("--require-d", action="store_true", help="treat diagnostic arm D as required")
    an_p.add_argument("--json", action="store_true", help="print the report JSON")
    an_p.add_argument("--output", default=None, help="write the report JSON to this path")
    an_p.add_argument("--quiet", action="store_true", help="suppress the human summary")

    args = parser.parse_args(argv)
    if args.command == "plan":
        try:
            plan = build_plan(run_id=args.run_id, out_dir=args.out_dir, include_d=args.include_d,
                              instance_id=args.instance_id, repo_root=args.repo_root,
                              dll_path=args.dll_path, timeout_sec=args.timeout_sec)
        except AnalysisError as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 3
        text = json.dumps(plan, indent=2, sort_keys=False)
        if args.output:
            Path(args.output).write_text(text + "\n", encoding="utf-8")
        if args.json:
            print(text)
        else:
            print(f"NRC deadband A/B plan  runId={plan['runId']}  arms={plan['launchCount']}  serial=True exclusive=True")
            print(f"scenario: {plan['scenario']['path']} (id={plan['scenario']['id']})")
            print(f"warm-up: {plan['warmup']['recommendedFrames']} frames "
                  f"(coverage ramp {plan['warmup']['coverageRampFrames']}; holds ~{plan['warmup']['holdoutEpochsAtRecommendedWarmup']:.1f} epochs)")
            print(f"driver dry-run: {plan['driver']['dryRun']}")
            print(f"driver execute: {plan['driver']['execute']}")
            for arm in plan["arms"]:
                print(f"\n=== Arm {arm['id']} — {arm['title']} ===")
                for line in arm["commands"]:
                    print(line)
                print("artifacts:", ", ".join(f"{k}={v}" for k, v in arm["artifacts"].items()))
            print("\nNo client or GPU was launched. Defaults remain unset/0.")
        return 0

    if args.command == "analyze":
        try:
            bench_args: dict[str, list[str]] = {}
            log_args: dict[str, list[str]] = {}
            capture_args: dict[str, str] = {}
            frames_args: dict[str, list[str]] = {}
            if args.manifest:
                manifest_path = Path(args.manifest)
                if not manifest_path.is_file():
                    raise AnalysisError(f"manifest not found: {manifest_path}")
                try:
                    raw = json.loads(manifest_path.read_text(encoding="utf-8"))
                except (OSError, json.JSONDecodeError) as exc:
                    raise AnalysisError(f"manifest unreadable: {manifest_path}: {exc}") from exc
                if not isinstance(raw, dict):
                    raise AnalysisError("manifest must be a JSON object")
                if raw.get("schema") not in (None, SCHEMA_MANIFEST):
                    raise AnalysisError(f"unexpected manifest schema {raw.get('schema')!r}; expected {SCHEMA_MANIFEST}")
            else:
                raw = {"schema": SCHEMA_MANIFEST}
            for text in args.bench:
                arm, path = _parse_arm_value(text, "--bench")
                bench_args.setdefault(arm, []).append(path)
            for text in args.log:
                arm, path = _parse_arm_value(text, "--log")
                log_args.setdefault(arm, []).append(path)
            for text in args.capture:
                arm, path = _parse_arm_value(text, "--capture")
                capture_args[arm] = path
            for text in args.frames:
                arm, path = _parse_arm_value(text, "--frames")
                frames_args.setdefault(arm, []).append(path)
            if not raw.get("arms") and not bench_args:
                raise AnalysisError("no manifest and no --bench rows supplied")
            manifest = _normalize_manifest(raw, bench_args, log_args, capture_args, frames_args, args.require_d)
            report = analyze_manifest(manifest)
        except AnalysisError as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 3
        text = json.dumps(report, indent=2)
        if args.output:
            Path(args.output).write_text(text + "\n", encoding="utf-8")
        if args.json:
            print(text)
        elif not args.quiet:
            _print_human(report)
        return {"pass": 0, "fail": 1, "inconclusive": 2}[report["verdict"]]

    return 3


if __name__ == "__main__":
    sys.exit(main())
