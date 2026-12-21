"""Benchmark / launch command builders and bench JSONL metric parsing.

All commands are argv lists handed straight to ``subprocess`` (never a shell
string). ``type:"bench"`` jobs and ``launch`` both go through the single
benchmark entrypoint ``scripts/bench.ps1``.
"""
from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any, Iterable

from .common import is_int, to_float

POWERSHELL = "powershell.exe"
PS_PREFIX = [POWERSHELL, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]
BENCH_SCRIPT = "scripts/bench.ps1"
LAUNCH_SCENARIO = "bench/scenarios/smoke-fps.json"
LAUNCH_CLIENT_STATE = "factory/tmp/client-DX12-26.4-factory.json"

#: The profile keys `scripts/bench.ps1` accepts via -Overrides. Kept in sync
#: with the `$profileKeys` table there so a typo is a validation error here.
ALLOWED_OVERRIDE_KEYS = frozenset(
    {
        "render_scale",
        "hud_native",
        "rt_shadows",
        "rt_samples",
        "rt_sun_angle",
        "rt_denoise",
        "rt_hand_denoise",
        "amd_fg",
        "fg_interp_gate_px",
        "upscale_mode",
        "upscale_sharpness",
        "rt_nrc",
        "nrc_res_div",
        "nrc_gain",
        "rt_hand_denoise_strength",
        "rt_shadow_strength",
        "rt_sun_cone_live",
        "hdr",
        "hdr_paper_white_nits",
        "lod_enabled",
        "lod_distance",
        "lod_quality",
        "rt_lighting",
        "rtx_lights",
        "rtx_sky",
        "rtx_reflections",
        "rt_path_trace",
    }
)

# ---------------------------------------------------------------------------
# Launch profiles (documented constants, no hidden behaviour)
# ---------------------------------------------------------------------------
# `playable`  - all shipped Redstone features on at native resolution (FSR
#               Native AA), LOD on; experimental RTGI selectors on except
#               path tracing (not a shipped feature). The "everything on"
#               in-world profile for screenshots/demos.
# `performance` - 50% render scale, RR/denoise/NRC off, FG on, light LOD;
#               shadows kept at 2 samples. The fps lane.
# `quality`   - native resolution, all features on, deeper shadow sampling,
#               long LOD distance. The image-quality lane.
# Every entry is a plain `key=value` bench.ps1 -Overrides item; values not
# listed fall back to bench.ps1's `shipped` profile.
LAUNCH_PROFILES: dict[str, dict[str, str]] = {
    "playable": {
        "render_scale": "100",
        "rt_shadows": "1",
        "rt_samples": "4",
        "rt_denoise": "1",
        "rt_hand_denoise": "1",
        "amd_fg": "1",
        "rt_nrc": "1",
        "hdr": "1",
        "lod_enabled": "1",
        "lod_distance": "512",
        "lod_quality": "2",
        "rt_lighting": "1",
        "rtx_lights": "1",
        "rtx_sky": "1",
        "rtx_reflections": "1",
        "rt_path_trace": "0",
    },
    "performance": {
        "render_scale": "50",
        "rt_shadows": "1",
        "rt_samples": "2",
        "rt_denoise": "0",
        "rt_hand_denoise": "0",
        "amd_fg": "1",
        "rt_nrc": "0",
        "hdr": "1",
        "lod_enabled": "1",
        "lod_distance": "384",
        "lod_quality": "0",
        "rt_lighting": "0",
        "rtx_lights": "0",
        "rtx_sky": "0",
        "rtx_reflections": "0",
        "rt_path_trace": "0",
    },
    "quality": {
        "render_scale": "100",
        "rt_shadows": "1",
        "rt_samples": "6",
        "rt_denoise": "1",
        "rt_hand_denoise": "1",
        "amd_fg": "1",
        "rt_nrc": "1",
        "hdr": "1",
        "lod_enabled": "1",
        "lod_distance": "768",
        "lod_quality": "2",
        "rt_lighting": "1",
        "rtx_lights": "1",
        "rtx_sky": "1",
        "rtx_reflections": "1",
        "rt_path_trace": "0",
    },
}

_TAG_SAFE = re.compile(r"[^A-Za-z0-9._-]+")
_OVERRIDE_KEY = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def sanitize_tag(value: Any, fallback: str = "matrix") -> str:
    """Make a tag safe as a Windows file-name component (bench uses it in paths)."""
    text = str(value or "").strip()
    text = _TAG_SAFE.sub("-", text).strip("-.")
    return text[:80] if text else fallback


def _switch(argv: list[str], flag: str, enabled: bool) -> None:
    if enabled:
        argv.append(flag)


def build_bench_argv(spec: dict[str, Any]) -> list[str]:
    """Expand a normalized bench job spec into the exact ``bench.ps1`` argv.

    Expected keys (normalized by ``suite.validate_job_spec``): mode, scenarios,
    tag, noBuild, instances, overrides, maxFps, winWidth, winHeight,
    warmupFrames, fpsFrames, gpuTiming, keepClient, pidScoped,
    clientStateFile, instanceId.
    """
    mode = spec.get("mode") or "matrix"
    tag = spec.get("tag") or spec.get("id") or "matrix"
    argv: list[str] = list(PS_PREFIX) + [BENCH_SCRIPT]
    argv += ["-Mode", mode, "-Scenarios", str(spec["scenarios"])]
    if spec.get("noBuild", True):
        argv.append("-NoBuild")
    if mode == "parallel":
        instances = spec.get("instances", 2)
        argv += ["-Instances", str(int(instances))]
    if spec.get("overrides"):
        argv += ["-Overrides", str(spec["overrides"])]
    if spec.get("maxFps") is not None:
        argv += ["-MaxFps", str(int(spec["maxFps"]))]
    if spec.get("winWidth") is not None:
        argv += ["-WinWidth", str(int(spec["winWidth"]))]
    if spec.get("winHeight") is not None:
        argv += ["-WinHeight", str(int(spec["winHeight"]))]
    if spec.get("warmupFrames") is not None:
        argv += ["-WarmupFrames", str(int(spec["warmupFrames"]))]
    if spec.get("fpsFrames") is not None:
        argv += ["-FpsFrames", str(int(spec["fpsFrames"]))]
    argv += ["-Tag", tag]
    _switch(argv, "-GpuTiming", bool(spec.get("gpuTiming")))
    _switch(argv, "-KeepClient", bool(spec.get("keepClient")))
    _switch(argv, "-PidScoped", bool(spec.get("pidScoped")))
    if spec.get("clientStateFile"):
        argv += ["-ClientStateFile", str(spec["clientStateFile"])]
    if spec.get("instanceId"):
        argv += ["-InstanceId", str(spec["instanceId"])]
    return argv


def build_launch_argv(
    profile: str,
    instance: str = "DX12-26.4-factory",
    *,
    tag: str | None = None,
) -> list[str]:
    """Build the fast in-world launch through ``bench.ps1``.

    ``-Mode matrix`` with the smoke-fps pose, 300 warm-up frames, a 60-frame
    fps window, maxFps 240, no build, client kept alive, PID-scoped, state file
    at factory/tmp/client-DX12-26.4-factory.json, plus the profile overrides.
    """
    if profile not in LAUNCH_PROFILES:
        raise ValueError(f"unknown launch profile {profile!r}; expected one of {', '.join(LAUNCH_PROFILES)}")
    overrides = ";".join(f"{key}={value}" for key, value in LAUNCH_PROFILES[profile].items())
    launch_tag = sanitize_tag(tag or f"launch-{profile}", fallback=f"launch-{profile}")
    argv: list[str] = list(PS_PREFIX) + [BENCH_SCRIPT]
    argv += [
        "-Mode",
        "matrix",
        "-Scenarios",
        LAUNCH_SCENARIO,
        "-WarmupFrames",
        "300",
        "-FpsFrames",
        "60",
        "-MaxFps",
        "240",
        "-NoBuild",
        "-KeepClient",
        "-PidScoped",
        "-ClientStateFile",
        LAUNCH_CLIENT_STATE,
        "-Overrides",
        overrides,
        "-Tag",
        launch_tag,
        "-InstanceId",
        instance,
    ]
    return argv


def launch_plan(profile: str, instance: str = "DX12-26.4-factory", tag: str | None = None) -> dict[str, Any]:
    argv = build_launch_argv(profile, instance, tag=tag)
    idx = argv.index("-Tag")
    return {
        "schema": "redstone.eval.launch/1",
        "profile": profile,
        "instance": instance,
        "tag": argv[idx + 1],
        "overrides": dict(LAUNCH_PROFILES[profile]),
        "scenario": LAUNCH_SCENARIO,
        "clientStateFile": LAUNCH_CLIENT_STATE,
        "argv": argv,
    }


def validate_overrides(value: Any) -> str:
    """Validate a ``-Overrides`` string; returns it stripped. Raises ValueError."""
    if value is None:
        return ""
    if not isinstance(value, str):
        raise ValueError("overrides must be a string of 'key=value;...' entries")
    text = value.strip()
    if not text:
        return ""
    for part in text.split(";"):
        if not part.strip():
            continue
        if "=" not in part:
            raise ValueError(f"bad overrides entry {part!r} (expected key=value)")
        key, _, val = part.partition("=")
        key = key.strip()
        val = val.strip()
        if not _OVERRIDE_KEY.match(key):
            raise ValueError(f"bad overrides key {key!r}")
        if key not in ALLOWED_OVERRIDE_KEYS:
            raise ValueError(f"unsupported overrides key {key!r}")
        if not val:
            raise ValueError(f"missing value for overrides key {key!r}")
    return text


# ---------------------------------------------------------------------------
# Bench JSONL metrics
# ---------------------------------------------------------------------------

def _mask_mean(value: Any) -> float | None:
    """A mask series is either a number or ``"frame=value frame=value"`` text."""
    number = to_float(value)
    if number is not None:
        return number
    if isinstance(value, (list, tuple)):
        nums = [to_float(item) for item in value]
        nums = [n for n in nums if n is not None]
        return sum(nums) / len(nums) if nums else None
    if isinstance(value, dict):
        nums = [to_float(item) for item in value.values()]
        nums = [n for n in nums if n is not None]
        return sum(nums) / len(nums) if nums else None
    if isinstance(value, str):
        nums = []
        for token in value.replace(",", " ").replace(";", " ").split():
            if "=" in token:
                token = token.rsplit("=", 1)[1]
            n = to_float(token)
            if n is not None:
                nums.append(n)
        return sum(nums) / len(nums) if nums else None
    return None


def bench_artifact_paths(repo_root: Path, tag: str, mode: str = "matrix") -> list[Path]:
    """Repo-relative (as Path objects) jsonl files a run with ``tag`` writes.

    matrix mode writes ``bench/matrix-<tag>.jsonl``. parallel mode writes one
    per instance slot (``bench/matrix-<tag>-i1.jsonl`` ...), because bench.ps1
    uses the per-slot run tag there; both forms are accepted.
    """
    bench_dir = Path(repo_root) / "bench"
    safe = sanitize_tag(tag)
    paths: list[Path] = []
    primary = bench_dir / f"matrix-{safe}.jsonl"
    if mode == "parallel":
        try:
            for candidate in sorted(bench_dir.glob(f"matrix-{safe}-i*.jsonl")):
                paths.append(candidate)
        except OSError:
            pass
    if primary.exists() or not paths:
        paths.append(primary)
    return paths


def parse_bench_rows(paths: Iterable[Path]) -> tuple[list[dict[str, Any]], list[Path]]:
    rows: list[dict[str, Any]] = []
    used: list[Path] = []
    for path in paths:
        try:
            if not path.is_file():
                continue
            with open(path, "r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        row = json.loads(line)
                    except ValueError:
                        continue
                    if isinstance(row, dict):
                        rows.append(row)
            used.append(path)
        except OSError:
            continue
    return rows, used


def metrics_from_rows(rows: Iterable[dict[str, Any]]) -> dict[str, float | None]:
    """Aggregate bench rows into the four contract metrics.

    fps / gpuFrameMs: mean over rows that report a numeric value (rows with
    ``fpsValid:false`` are ignored for fps). maskRaw / maskResolved: mean of
    every sample value in the ``"frame=value ..."`` series strings.
    """
    fps_vals: list[float] = []
    gpu_vals: list[float] = []
    raw_vals: list[float] = []
    res_vals: list[float] = []
    for row in rows:
        if row.get("fpsValid") is not False:
            fps = to_float(row.get("fps"))
            if fps is not None:
                fps_vals.append(fps)
        gpu = to_float(row.get("gpuFrameMs"))
        if gpu is not None:
            gpu_vals.append(gpu)
        raw = _mask_mean(row.get("maskRaw"))
        if raw is not None:
            raw_vals.append(raw)
        res = _mask_mean(row.get("maskResolved"))
        if res is not None:
            res_vals.append(res)

    def mean(values: list[float], digits: int = 4) -> float | None:
        return round(sum(values) / len(values), digits) if values else None

    return {
        "fps": mean(fps_vals, 3),
        "gpuFrameMs": mean(gpu_vals, 3),
        "maskRaw": mean(raw_vals, 4),
        "maskResolved": mean(res_vals, 4),
    }


def collect_bench_metrics(
    repo_root: Path, tag: str, mode: str = "matrix"
) -> tuple[dict[str, float | None], list[str], int]:
    """Read the bench rows for ``tag`` and return (metrics, artifact rel paths, row count)."""
    root = Path(repo_root)
    paths = bench_artifact_paths(root, tag, mode)
    rows, used = parse_bench_rows(paths)
    rels = [p.relative_to(root).as_posix() for p in used]
    return metrics_from_rows(rows), rels, len(rows)
