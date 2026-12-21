"""Suite schema validation and job-spec normalisation.

A normalized job spec is what ``runner.Runner.submit`` consumes and what the
plan printer shows. The HTTP API accepts the same job/spec subset, with a
couple of friendly defaults (generated id / inferred type) that a suite file
does not need.
"""
from __future__ import annotations

import json
import re
import uuid
from pathlib import Path
from typing import Any

from . import benchcmd
from .benchcmd import sanitize_tag
from .common import (
    DEFAULT_QUALITY_PARALLEL,
    KINDS,
    LANE_BY_KIND,
    SUITE_SCHEMA,
    is_int,
    safe_job_id,
)

PLAN_SCHEMA = "redstone.eval.plan/1"
SUPPORTED_BENCH_MODES = ("matrix", "parallel")
_INSTANCE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")


class SuiteError(ValueError):
    """Invalid suite file or job spec (reported as HTTP 400 / CLI exit 2)."""


def generate_job_id(prefix: str = "job") -> str:
    return f"{prefix}-{uuid.uuid4().hex[:10]}"


def _require_str(value: Any, what: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise SuiteError(f"{what} must be a non-empty string")
    return value.strip()


def _optional_bool(value: Any, what: str, default: bool = False) -> bool:
    if value is None:
        return default
    if not isinstance(value, bool):
        raise SuiteError(f"{what} must be true or false")
    return value


def _optional_int(value: Any, what: str, low: int, high: int) -> int | None:
    if value is None:
        return None
    if not is_int(value):
        raise SuiteError(f"{what} must be an integer")
    if value < low or value > high:
        raise SuiteError(f"{what} must be between {low} and {high} (got {value})")
    return int(value)


def _safe_rel_path(value: Any, what: str) -> str:
    text = _require_str(value, what).replace("\\", "/")
    if text.startswith("/") or re.match(r"^[A-Za-z]:", text) or ".." in text.split("/"):
        raise SuiteError(f"{what} must be a repo-relative path without '..'")
    return text


def _normalize_bench(spec: dict[str, Any], job_id: str, tag_prefix: str | None) -> tuple[dict[str, Any], str]:
    mode = spec.get("mode", "matrix")
    if mode not in SUPPORTED_BENCH_MODES:
        raise SuiteError(f"job {job_id!r}: mode must be one of {', '.join(SUPPORTED_BENCH_MODES)}")
    scenarios = _require_str(spec.get("scenarios"), f"job {job_id!r}: scenarios")

    base_tag = sanitize_tag(spec.get("tag") or job_id, fallback=job_id)
    if tag_prefix:
        prefix = sanitize_tag(tag_prefix, fallback="")
        if prefix and not (base_tag == prefix or base_tag.startswith(prefix + "-")):
            base_tag = f"{prefix}-{base_tag}"
    tag = sanitize_tag(base_tag, fallback=job_id)

    no_build = _optional_bool(spec.get("noBuild"), f"job {job_id!r}: noBuild", True)
    instances = _optional_int(spec.get("instances"), f"job {job_id!r}: instances", 1, 3)
    if mode == "parallel":
        if instances is None:
            instances = 2
        if instances < 2:
            raise SuiteError(f"job {job_id!r}: parallel mode needs instances >= 2")
    else:
        instances = None

    try:
        overrides = benchcmd.validate_overrides(spec.get("overrides"))
    except ValueError as exc:
        raise SuiteError(f"job {job_id!r}: {exc}") from exc
    max_fps = _optional_int(spec.get("maxFps"), f"job {job_id!r}: maxFps", 1, 100000)
    win_width = _optional_int(spec.get("winWidth"), f"job {job_id!r}: winWidth", 16, 16384)
    win_height = _optional_int(spec.get("winHeight"), f"job {job_id!r}: winHeight", 16, 16384)
    warmup = _optional_int(spec.get("warmupFrames"), f"job {job_id!r}: warmupFrames", 0, 1000000)
    fps_frames = _optional_int(spec.get("fpsFrames"), f"job {job_id!r}: fpsFrames", 1, 1000000)
    gpu_timing = _optional_bool(spec.get("gpuTiming"), f"job {job_id!r}: gpuTiming", False)
    keep_client = _optional_bool(spec.get("keepClient"), f"job {job_id!r}: keepClient", False)
    pid_scoped = _optional_bool(spec.get("pidScoped"), f"job {job_id!r}: pidScoped", False)
    if mode == "parallel" and pid_scoped:
        raise SuiteError(
            f"job {job_id!r}: parallel mode cannot use pidScoped "
            "(the factory lane is one instance; slot copies have no verified client state)"
        )

    client_state = spec.get("clientStateFile")
    if client_state is not None:
        client_state = _safe_rel_path(client_state, f"job {job_id!r}: clientStateFile")

    instance_id = spec.get("instanceId")
    if instance_id is not None:
        instance_id = _require_str(instance_id, f"job {job_id!r}: instanceId")
        if not _INSTANCE_RE.match(instance_id):
            raise SuiteError(f"job {job_id!r}: instanceId has unsupported characters")

    bench: dict[str, Any] = {
        "id": job_id,
        "mode": mode,
        "scenarios": scenarios,
        "tag": tag,
        "noBuild": no_build,
        "instances": instances,
        "overrides": overrides,
        "maxFps": max_fps,
        "winWidth": win_width,
        "winHeight": win_height,
        "warmupFrames": warmup,
        "fpsFrames": fps_frames,
        "gpuTiming": gpu_timing,
        "keepClient": keep_client,
        "pidScoped": pid_scoped,
        "clientStateFile": client_state,
        "instanceId": instance_id,
    }
    expected = f"bench/matrix-{tag}.jsonl" if mode == "matrix" else f"bench/matrix-{tag}-i1.jsonl"
    return bench, expected


def validate_job_spec(
    raw: Any,
    *,
    where: str = "job",
    generate_id: bool = False,
    default_tags: list[str] | None = None,
    tag_prefix: str | None = None,
) -> dict[str, Any]:
    """Validate/normalise one job spec. Raises SuiteError with a clear message."""
    if not isinstance(raw, dict):
        raise SuiteError(f"{where}: job spec must be an object")
    label = where

    raw_id = raw.get("id")
    if raw_id is None or raw_id == "":
        if not generate_id:
            raise SuiteError(f"{where}: id is required")
        job_id = generate_job_id()
    else:
        if not safe_job_id(raw_id):
            raise SuiteError(
                f"{where}: id {raw_id!r} is invalid (use 1-64 chars of letters, digits, '.', '_', '-')"
            )
        job_id = raw_id
        label = f"job {job_id!r}"

    kind = raw.get("kind")
    if kind not in KINDS:
        raise SuiteError(f"{label}: unknown kind {kind!r} (expected one of {', '.join(KINDS)})")

    title = raw.get("title")
    if title is None or (isinstance(title, str) and not title.strip()):
        title = job_id
    elif not isinstance(title, str):
        raise SuiteError(f"{label}: title must be a string")
    title = title.strip()[:200]

    tags_raw = raw.get("tags")
    if tags_raw is None:
        tags = list(default_tags) if default_tags else [kind]
    else:
        if not isinstance(tags_raw, list) or not all(isinstance(t, str) for t in tags_raw):
            raise SuiteError(f"{label}: tags must be a list of strings")
        tags = [t[:60] for t in tags_raw]

    jtype = raw.get("type")
    if jtype is None:
        # Friendly inference for API callers; suite files normally spell it out.
        if "argv" in raw:
            jtype = "command"
        elif "scenarios" in raw or "mode" in raw:
            jtype = "bench"
    if jtype not in ("bench", "command"):
        raise SuiteError(f"{label}: type must be 'bench' or 'command' (got {jtype!r})")

    dry_run = _optional_bool(raw.get("dryRun"), f"{label}: dryRun", False)

    spec: dict[str, Any] = {
        "id": job_id,
        "title": title,
        "kind": kind,
        "lane": LANE_BY_KIND[kind],
        "type": jtype,
        "tags": tags,
        "dryRun": dry_run,
    }

    if jtype == "command":
        argv = raw.get("argv")
        if not isinstance(argv, list) or not argv:
            raise SuiteError(f"{label}: argv must be a non-empty list of strings")
        if not all(isinstance(item, str) for item in argv):
            raise SuiteError(f"{label}: argv entries must all be strings")
        if not argv[0].strip():
            raise SuiteError(f"{label}: argv[0] must be a non-empty program name")
        spec["argv"] = list(argv)
        spec["bench"] = None
        spec["artifact"] = None
        return spec

    bench, expected = _normalize_bench(raw, job_id, tag_prefix)
    spec["bench"] = bench
    spec["argv"] = benchcmd.build_bench_argv(bench)
    spec["artifact"] = expected
    return spec


def validate_suite(data: Any, *, source_path: str | None = None, tag_prefix: str | None = None) -> dict[str, Any]:
    """Validate a suite document; returns the normalized suite."""
    if not isinstance(data, dict):
        raise SuiteError("suite must be a JSON object")
    if data.get("schema") != SUITE_SCHEMA:
        raise SuiteError(f"suite schema must be {SUITE_SCHEMA!r} (got {data.get('schema')!r})")

    name = _require_str(data.get("name"), "suite name")
    description = data.get("description", "")
    if description is None:
        description = ""
    if not isinstance(description, str):
        raise SuiteError("suite description must be a string")

    qp_raw = data.get("qualityParallel", DEFAULT_QUALITY_PARALLEL)
    if isinstance(qp_raw, bool) or not isinstance(qp_raw, int):
        raise SuiteError("qualityParallel must be an integer (clamped to 1..3)")
    quality_parallel = max(1, min(3, int(qp_raw)))

    jobs_raw = data.get("jobs")
    if not isinstance(jobs_raw, list):
        raise SuiteError("suite jobs must be a list")
    if not jobs_raw:
        raise SuiteError("suite jobs must not be empty")

    jobs: list[dict[str, Any]] = []
    seen: set[str] = set()
    for index, raw in enumerate(jobs_raw):
        spec = validate_job_spec(raw, where=f"jobs[{index}]", default_tags=[name], tag_prefix=tag_prefix)
        if spec["id"] in seen:
            raise SuiteError(f"duplicate job id {spec['id']!r}")
        seen.add(spec["id"])
        jobs.append(spec)

    return {
        "schema": SUITE_SCHEMA,
        "name": name,
        "description": description,
        "qualityParallel": quality_parallel,
        "qualityParallelRequested": qp_raw,
        "source": source_path,
        "jobs": jobs,
    }


def load_suite(path: Path | str, *, tag_prefix: str | None = None) -> dict[str, Any]:
    path = Path(path)
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise SuiteError(f"cannot read suite {str(path)!r}: {exc}") from exc
    try:
        data = json.loads(text)
    except ValueError as exc:
        raise SuiteError(f"suite {str(path)!r} is not valid JSON: {exc}") from exc
    return validate_suite(data, source_path=str(path), tag_prefix=tag_prefix)


def build_plan(suite: dict[str, Any]) -> dict[str, Any]:
    jobs: list[dict[str, Any]] = []
    for spec in suite["jobs"]:
        job: dict[str, Any] = {
            "id": spec["id"],
            "title": spec["title"],
            "kind": spec["kind"],
            "lane": spec["lane"],
            "type": spec["type"],
            "tags": spec["tags"],
            "argv": spec["argv"],
            "artifact": spec["artifact"],
            "dryRun": bool(spec.get("dryRun", False)),
        }
        if spec.get("bench"):
            job["benchTag"] = spec["bench"]["tag"]
            job["benchMode"] = spec["bench"]["mode"]
        jobs.append(job)
    return {
        "schema": PLAN_SCHEMA,
        "suite": suite["name"],
        "suitePath": suite.get("source"),
        "description": suite.get("description", ""),
        "qualityParallel": suite["qualityParallel"],
        "jobs": jobs,
    }
