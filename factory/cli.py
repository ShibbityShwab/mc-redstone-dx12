#!/usr/bin/env python3
"""factory - repo-local autonomous software factory for mc-redstone-dx12.

Design rules (see factory/README.md):
  * stdout is one JSON object when --json is passed; logs go to stderr/files.
  * no agent-composed shell: every operation is an argument list, never a string.
  * long work is a detached run with run.json, logs and a report on disk.
  * GPU/client work takes a lease stored in the shared git directory.
  * cases are JSON files under factory/cases (committed); runs under factory/runs.
"""
from __future__ import annotations

import argparse
import contextlib
import csv
import ctypes
import hashlib
import importlib.util
import inspect
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import threading
import time
import unittest
import uuid
from datetime import datetime, timezone
from pathlib import Path

VERSION = "0.1.0"
ROOT = Path(__file__).resolve().parent.parent

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_REFUSED = 2
EXIT_NONDET = 3
EXIT_PARTIAL = 4
EXIT_INTERNAL = 5

CASE_STATES = ["new", "triaged", "working", "review", "blocked", "done", "cancelled"]
CASE_TRANSITIONS = {
    "new": {"triaged", "cancelled"},
    "triaged": {"working", "blocked", "cancelled", "done"},
    "working": {"review", "blocked", "cancelled"},
    "review": {"working", "blocked", "done", "cancelled"},
    "blocked": {"triaged", "working", "cancelled"},
    "done": set(),
    "cancelled": set(),
}
TERMINAL_CASE_STATES = {"done", "cancelled"}
RUN_TERMINAL = {"pass", "fail", "refused", "error", "cancelled", "partial"}

# W7: every authored HLSL source now lives in the Rust shader crate. The old
# C++ embed-header drift check became a source-presence/no-deleted-tree check;
# the hash pins themselves are gated by `cargo test -p redstone-shaders`.
AUTHORED_SHADERS = [
    "rt_sun_cone_shadow",
    "rt_lighting",
    "rt_reflections",
    "nrc_gi",
    "rr_prepare",
    "rr_gbuffer_prepare",
    "rr_gbuffer_resolve",
    "dxr_smoke",
    "sun_mask_probe",
    "rt_gbuffer",
    "rt_hand_denoise_spatial",
    "rt_hand_denoise_temporal",
]
ALLOWED_PROFILE_KEYS = {
    "render_scale", "hud_native", "rt_shadows", "rt_samples", "rt_sun_angle",
    "rt_denoise", "rt_hand_denoise", "rt_shadow_strength", "amd_fg", "rt_nrc",
    "rt_lighting", "rtx_lights", "rtx_sky", "rtx_reflections", "rt_path_trace",
    "fg_interp_gate_px", "upscale_mode", "upscale_sharpness", "nrc_res_div", "nrc_gain",
    "rt_hand_denoise_strength",
    "lod_enabled", "lod_distance", "lod_quality",
}
REQUIRED_SCRIPTS = [
    "scripts/check.ps1",
    "scripts/bench.ps1",
    "scripts/common.ps1",
    "scripts/deploy-dx12-26.4.ps1",
    "scripts/build-renderer.ps1",
    "scripts/test-renderer.ps1",
    "scripts/factory-client.ps1",
    "scripts/gpu-probes.ps1",
    "renderer/Cargo.toml",
    "renderer/crates/shaders/src/catalog.rs",
]

# Tokens that must never appear in the PID-scoped client path: a name/wildcard
# kill cannot prove ownership, so it is forbidden there by static contract.
KILL_SCOPE_FORBIDDEN = ["Stop-Process -Name", "Stop-Process -Id $_.", "taskkill /IM",
                        "Get-Process prismlauncher | Stop-Process", "kill-process -name"]
SAVE_GUARD_SCHEMA = "factory/save-guard/1"
CLIENT_SCHEMA = "factory/client/1"
GPU_PROBE_SCHEMA = "factory/gpu-probes/1"
GPU_PROBE_SETS = ("shader", "gpu")
GPU_PROBE_REQUIREMENTS = ("fsr4", "dxc")
GPU_PROBE_DEFAULT_TIMEOUT = 180
GPU_PROBE_MAX_TIMEOUT = 1800
FFX_REQUIRED_DLLS = [
    "amd_fidelityfx_dx12.dll",
    "amd_fidelityfx_upscaler_dx12.dll",
    "amd_fidelityfx_framegeneration_dx12.dll",
    "amd_fidelityfx_denoiser_dx12.dll",
    "amd_fidelityfx_radiancecache_dx12.dll",
]


class FactoryError(Exception):
    def __init__(self, code: int, message: str, detail=None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.detail = detail


# ---------------------------------------------------------------------------
# small utilities
# ---------------------------------------------------------------------------

def now_ts() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def epoch() -> float:
    return time.time()


def read_json(path: Path, default=None):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        if default is not None:
            return default
        raise
    except json.JSONDecodeError as exc:
        raise FactoryError(EXIT_INTERNAL, f"invalid JSON: {path}", str(exc))


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + f".tmp.{os.getpid()}.{uuid.uuid4().hex[:6]}")
    last_error = None
    # A virus scanner or another reader can hold a freshly created temp file for a
    # few milliseconds on Windows; one PermissionError must not kill a 15-minute run.
    for attempt in range(4):
        try:
            with open(tmp, "w", encoding="utf-8", newline="\n") as f:
                f.write(text)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, path)
            return
        except PermissionError as exc:
            last_error = exc
            time.sleep(0.05 * (attempt + 1))
    raise last_error


def atomic_write_json(path: Path, data) -> None:
    atomic_write_text(path, json.dumps(data, indent=2, ensure_ascii=False, sort_keys=True) + "\n")


def tail_text(path: Path, limit: int = 16000) -> str:
    try:
        size = path.stat().st_size
        with open(path, "rb") as f:
            if size > limit:
                f.seek(size - limit)
            data = f.read()
        text = data.decode("utf-8", errors="replace")
        return ("[tail: last %d bytes]\n" % limit) + text if size > limit else text
    except FileNotFoundError:
        return ""


def rel(repo: Path, path: Path) -> str:
    try:
        return str(path.resolve().relative_to(repo.resolve())).replace("\\", "/")
    except ValueError:
        return str(path)


@contextlib.contextmanager
def file_lock(path: Path, timeout: float = 10.0):
    path.parent.mkdir(parents=True, exist_ok=True)
    deadline = time.monotonic() + timeout
    while True:
        try:
            fd = os.open(str(path), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
            try:
                os.write(fd, str(os.getpid()).encode("ascii"))
            finally:
                os.close(fd)
            break
        except FileExistsError:
            if time.monotonic() > deadline:
                raise FactoryError(EXIT_REFUSED, f"lock busy: {path}")
            try:
                if time.time() - path.stat().st_mtime > 30:
                    path.unlink(missing_ok=True)
                    continue
            except FileNotFoundError:
                continue
            time.sleep(0.05)
    try:
        yield
    finally:
        path.unlink(missing_ok=True)


def repo_from_args(args) -> Path:
    repo = Path(args.repo).resolve() if getattr(args, "repo", None) else ROOT
    if not (repo / "factory").is_dir():
        raise FactoryError(EXIT_REFUSED, f"not a factory repo (missing factory/): {repo}")
    return repo


def load_policy(repo: Path) -> dict:
    path = repo / "factory" / "policy.json"
    if not path.exists():
        return {}
    return read_json(path, {})


# ---------------------------------------------------------------------------
# install topology: user instance vs the dedicated factory instance
# ---------------------------------------------------------------------------

def policy_repo(policy: dict) -> dict:
    return policy.get("repo", {}) if isinstance(policy, dict) else {}


def factory_instance(repo: Path) -> str:
    return str(policy_repo(load_policy(repo)).get("factoryInstance") or "DX12-26.4-factory")


def user_instance(repo: Path) -> str:
    return str(policy_repo(load_policy(repo)).get("instance") or "DX12-26.4")


def user_save_name(repo: Path) -> str:
    return str(policy_repo(load_policy(repo)).get("userSave") or "New World")


def harness_save_name(repo: Path) -> str:
    return str(policy_repo(load_policy(repo)).get("harnessSave") or "FrozenAB2")


def prism_instances_dir(repo: Path) -> Path:
    policy = load_policy(repo)
    explicit = policy_repo(policy).get("prismInstances")
    if explicit:
        return Path(str(explicit))
    env = os.environ.get("PRISM_INSTANCES")
    if env:
        return Path(env)
    return Path(os.environ.get("APPDATA", "")) / "PrismLauncher" / "instances"


def instance_dir(repo: Path, name: str) -> Path:
    return prism_instances_dir(repo) / name


def client_script(repo: Path) -> Path:
    return repo / "scripts" / "factory-client.ps1"


def client_state_path(repo: Path, instance: str | None = None, run_id: str | None = None) -> Path:
    inst = instance or factory_instance(repo)
    if run_id:
        return runs_dir(repo) / run_id / "client-state.json"
    return repo / "factory" / "tmp" / f"client-{inst}.json"


def run_factory_client(repo: Path, action: str, instance: str, state: Path, *,
                       timeout: int = 300, extra: list[str] | None = None,
                       process_snapshot: Path | None = None) -> dict:
    """Invoke scripts/factory-client.ps1 with an argument list (no shell)."""
    script = client_script(repo)
    if not script.exists():
        raise FactoryError(EXIT_REFUSED, f"missing PID-scoped client script: {rel(repo, script)}")
    cmd = [powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
           "-Action", action, "-InstanceId", instance, "-RepoRoot", str(repo),
           "-StateFile", str(state), "-TimeoutSec", str(int(timeout))]
    if process_snapshot:
        cmd += ["-ProcessSnapshot", str(process_snapshot)]
    if extra:
        cmd += list(extra)
    # File-backed stdio, not pipes: a launched javaw can inherit the caller's
    # pipe handle, which makes capture_output wait for the whole game session even
    # after factory-client exited. Files have no EOF wait.
    tmp = repo / "factory" / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    out_path = tmp / f"factory-client-{action}.stdout.log"
    err_path = tmp / f"factory-client-{action}.stderr.log"
    try:
        with open(out_path, "wb") as fo, open(err_path, "wb") as fe:
            proc = subprocess.run(cmd, cwd=str(repo), stdin=subprocess.DEVNULL,
                                  stdout=fo, stderr=fe,
                                  timeout=max(90, int(timeout) + 90))
    except subprocess.TimeoutExpired:
        raise FactoryError(EXIT_PARTIAL, f"factory-client {action} timed out")
    stdout = out_path.read_text(encoding="utf-8", errors="replace")
    stderr = err_path.read_text(encoding="utf-8", errors="replace")
    payload = None
    for line in stdout.splitlines():
        if line.startswith("FACTORY-CLIENT: "):
            try:
                payload = json.loads(line[len("FACTORY-CLIENT: "):])
            except json.JSONDecodeError:
                payload = None
    return {
        "action": action, "exitCode": proc.returncode, "ok": proc.returncode == 0,
        "result": payload,
        "stdout": stdout[-16000:], "stderr": stderr[-8000:],
    }


# ---------------------------------------------------------------------------
# save guard + offscreen sensor checks
# ---------------------------------------------------------------------------

def _hash_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def tree_digest(root: Path) -> dict:
    """Deterministic fingerprint of a directory tree (path + size + sha256)."""
    root = root.resolve()
    files: list[dict] = []
    total = 0
    if root.is_dir():
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames.sort()
            for name in sorted(filenames):
                p = Path(dirpath) / name
                try:
                    if p.is_symlink() or not p.is_file():
                        continue
                    size = p.stat().st_size
                    files.append({"path": str(p.relative_to(root)).replace("\\", "/"),
                                  "size": size, "sha256": _hash_file(p)})
                    total += size
                except OSError:
                    continue
    h = hashlib.sha256()
    for f in files:
        h.update(f["path"].encode("utf-8"))
        h.update(b"\0")
        h.update(f["sha256"].encode("ascii"))
        h.update(b"\n")
    return {"root": str(root), "exists": root.is_dir(), "files": len(files),
            "bytes": total, "sha256": h.hexdigest() if files else ""}


def user_save_dir(repo: Path) -> Path:
    return instance_dir(repo, user_instance(repo)) / ".minecraft" / "saves" / user_save_name(repo)


def capture_user_save(repo: Path) -> dict:
    return {"schema": SAVE_GUARD_SCHEMA, "instance": user_instance(repo),
            "save": user_save_name(repo), "tree": tree_digest(user_save_dir(repo)),
            "capturedAt": now_ts()}


def check_device_hung(repo: Path, ctx: dict) -> dict:
    """Report-only sensor: did this run end in a post-sampling device removal?

    The renderer teardown can DEVICE_HUNG after a healthy measurement (CASE-0008);
    this never gates the run, but it must be visible in the report so the next
    run's validity and the case evidence are honest.
    """
    findings, rows = [], []
    dll = repo / "dll-diag.log"
    if dll.exists():
        lines = tail_text(dll, 4_000_000).splitlines()
        start = 0
        for i in range(len(lines) - 1, -1, -1):
            if "diag log opened" in lines[i]:
                start = i
                break
        window = lines[start:]
        for line in window:
            if ("DEVICE LOST" in line or "GetDeviceRemovedReason" in line
                    or "0x887A0006" in line or "0x887A0005" in line):
                findings.append({"channel": "dll-diag", "line": line.strip()[:500]})
    latest = (instance_dir(repo, factory_instance(repo)) / ".minecraft" / "logs" / "latest.log")
    if latest.exists():
        try:
            text = latest.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        for line in text.splitlines():
            if ("GetDeviceRemovedReason" in line or "dx12MapBuffer: Map: HRESULT" in line
                    or "dx12CreateBuffer: CreateCommittedResource" in line):
                findings.append({"channel": "latest.log", "line": line.strip()[:500]})
    dedup = []
    seen = set()
    for f in findings:
        key = f["line"]
        if key in seen:
            continue
        seen.add(key)
        dedup.append(f)
    status = "fail" if dedup else "pass"
    return {"id": "guard.device_hung",
            "name": "no post-sampling device removal in this run (report-only)",
            "status": status, "reportOnly": True,
            "detail": (f"{len(dedup)} device-removal line(s) after sampling; see CASE-0008"
                       if dedup else "no device-removal lines in this run's channels"),
            "data": {"findings": dedup[:10]}}


RUNTIME_CHANNELS_FILE = "runtime-channels-start.json"

# Device-removal markers are the same ones the report-only guard uses, but these
# checks are gating: CASE-0003 accepts only 0 removals across the core gate+soak,
# and DRED breadcrumbs must be present on any removal.
_DEVICE_REMOVAL_PATTERNS = (
    "DEVICE LOST", "GetDeviceRemovedReason", "0x887A0005", "0x887A0006",
    "dx12MapBuffer: Map: HRESULT", "dx12CreateBuffer: CreateCommittedResource",
)


def _is_device_removal_line(line: str) -> bool:
    return any(pattern in line for pattern in _DEVICE_REMOVAL_PATTERNS)


def record_runtime_channels_start(repo: Path, ctx: dict) -> dict:
    """Record the byte offset of the native diag sink before any client launch.

    dll-diag.log is append-only for the run, so an offset gives an exact slice of
    this run's device-removal evidence (CASE-0003 needs both the core gate session
    and the soak session, so the report-only guard's "last session" window is not
    enough). latest.log rotates per launch and is therefore read whole.
    """
    dll = repo / "dll-diag.log"
    latest = instance_dir(repo, factory_instance(repo)) / ".minecraft" / "logs" / "latest.log"
    data = {
        "at": now_ts(),
        "tier": ctx.get("tier"),
        "dllDiag": {"path": str(dll),
                    "offset": dll.stat().st_size if dll.is_file() else 0},
        "latestLog": {"path": str(latest),
                      "size": latest.stat().st_size if latest.is_file() else 0},
    }
    atomic_write_json(Path(ctx["runDir"]) / RUNTIME_CHANNELS_FILE, data)
    return {"id": "runtime.channels_start", "name": "channel offsets recorded",
            "status": "pass",
            "detail": f"dll-diag offset {data['dllDiag']['offset']} bytes",
            "data": data}


def _runtime_channel_slices(repo: Path, ctx: dict) -> list[dict]:
    run_dir = Path(ctx["runDir"])
    marker = run_dir / RUNTIME_CHANNELS_FILE
    start = read_json(marker, {}) if marker.exists() else {}
    dll = repo / "dll-diag.log"
    latest = instance_dir(repo, factory_instance(repo)) / ".minecraft" / "logs" / "latest.log"
    out = []
    if dll.is_file():
        offset = int((start.get("dllDiag") or {}).get("offset") or 0)
        size = dll.stat().st_size
        if offset < 0 or offset > size:
            offset = 0
        with open(dll, "rb") as handle:
            handle.seek(offset)
            text = handle.read().decode("utf-8", errors="replace")
        out.append({"channel": "dll-diag", "text": text, "offset": offset, "size": size})
    if latest.is_file():
        try:
            text = latest.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        out.append({"channel": "latest.log", "text": text, "offset": 0,
                    "size": latest.stat().st_size,
                    "note": "latest.log only holds the last client session"})
    return out


def check_runtime_device_removed(repo: Path, ctx: dict) -> dict:
    """CASE-0003 gate: zero device removals across this run's client sessions."""
    findings, channels = [], []
    for channel in _runtime_channel_slices(repo, ctx):
        lines = channel["text"].splitlines()
        hits = [line.strip()[:500] for line in lines if _is_device_removal_line(line)]
        channels.append({"channel": channel["channel"], "offset": channel["offset"],
                         "lines": len(lines), "removals": len(hits)})
        for line in hits:
            findings.append({"channel": channel["channel"], "line": line})
    dedup, seen = [], set()
    for row in findings:
        if row["line"] in seen:
            continue
        seen.add(row["line"])
        dedup.append(row)
    status = "fail" if dedup else "pass"
    return {"id": "runtime.device_removed",
            "name": "zero device removals across core gate + soak",
            "status": status,
            "detail": (f"{len(dedup)} device-removal line(s) in this run; see CASE-0008/0003"
                       if dedup else
                       "no device-removal lines in this run's channels"),
            "data": {"channels": channels, "findings": dedup[:10]}}


def check_runtime_dred(repo: Path, ctx: dict) -> dict:
    """CASE-0003 gate: DRED must be armed, and any removal must carry breadcrumbs."""
    dll_lines = []
    for channel in _runtime_channel_slices(repo, ctx):
        if channel["channel"] == "dll-diag":
            dll_lines = channel["text"].splitlines()
    armed = [line.strip()[:300] for line in dll_lines
             if "[dx12-dred]" in line and "DRED enabled" in line]
    losses = [line.strip()[:500] for line in dll_lines if _is_device_removal_line(line)]
    unbreadcrumbed = [line for line in losses
                      if "dred[" not in line.lower() and "drednodes" not in line.lower()]
    if not armed:
        status, detail = "fail", ("DRED not armed (no `[dx12-dred] DRED enabled` line); "
                                  "client lane must launch with DX12_DRED=1")
    elif unbreadcrumbed:
        status, detail = "fail", (f"{len(unbreadcrumbed)} removal(s) without DRED breadcrumbs "
                                  f"of {len(losses)} total")
    else:
        status = "pass"
        detail = (f"DRED armed at {len(armed)} device creation(s); "
                  f"{len(losses)} removal(s), all with breadcrumbs")
    return {"id": "runtime.dred.breadcrumbs",
            "name": "DRED armed; removals carry reason + last-op chain",
            "status": status, "detail": detail,
            "data": {"armed": armed[:3], "removals": losses[:5],
                     "unbreadcrumbed": unbreadcrumbed[:5]}}


def make_save_guard_before(check_id: str):
    def fn(repo: Path, ctx: dict) -> dict:
        snapshot = capture_user_save(repo)
        path = Path(ctx["runDir"]) / "save-guard.json"
        atomic_write_json(path, snapshot)
        tree = snapshot["tree"]
        if not tree["exists"]:
            return {"id": check_id, "name": "user save fingerprint captured",
                    "status": "fail", "detail": f"user save missing: {tree['root']}",
                    "data": {"snapshot": rel(repo, path), "tree": tree}}
        return {"id": check_id, "name": "user save fingerprint captured", "status": "pass",
                "detail": f"{tree['files']} file(s), {tree['bytes']} bytes, treeSha256={tree['sha256'][:16]}",
                "data": {"snapshot": rel(repo, path), "tree": tree}}
    return fn


def make_save_guard_after(check_id: str):
    def fn(repo: Path, ctx: dict) -> dict:
        path = Path(ctx["runDir"]) / "save-guard.json"
        if not path.exists():
            return {"id": check_id, "name": "user save unchanged by the client run",
                    "status": "fail", "detail": "no before-snapshot; guard did not run"}
        before = read_json(path, {})
        after = capture_user_save(repo)
        tree_after = after["tree"]
        before_tree = before.get("tree", {})
        same = bool(before_tree.get("exists")) and before_tree.get("sha256") == tree_after.get("sha256")
        detail = ("user save tree unchanged" if same else
                  f"USER SAVE CHANGED: before={str(before_tree.get('sha256'))[:16]} after={str(tree_after.get('sha256'))[:16]}")
        detail += f" ({tree_after['files']} file(s), {tree_after['bytes']} bytes)"
        return {"id": check_id, "name": "user save unchanged by the client run",
                "status": "pass" if same else "fail", "detail": detail,
                "data": {"before": before_tree, "after": tree_after}}
    return fn


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def check_pid_scoped_refusal(repo: Path, ctx: dict) -> dict:
    """Deterministic proof that the client kill scope is PID/ownership only.

    Feeds synthetic process tables to scripts/factory-client.ps1: an unowned
    javaw for the factory instance, an unrelated PrismLauncher, another
    instance's client, an owned row (replaceable), and a PID whose command line
    no longer matches the recorded state. The script must refuse every unowned
    case and accept only the owned one. No real process is touched.
    """
    check_id = "integration.pid_scoped_refusal"
    factory = factory_instance(repo)
    other = user_instance(repo)
    inst_root = prism_instances_dir(repo)
    fixture_dir = Path(ctx["runDir"]) / "pid-scope"
    fixture_dir.mkdir(parents=True, exist_ok=True)
    javaw_path = r"C:\jdk-25\bin\javaw.exe"
    prism_path = r"C:\PrismLauncher\prismlauncher.exe"
    unowned_cmd = f"javaw.exe --gameDir C:/Prism/instances/{factory}/.minecraft"
    other_cmd = f"prismlauncher.exe --launch {other}"
    bare_cmd = "prismlauncher.exe"
    owned_row = {"Name": "javaw.exe", "ProcessId": 41001, "ExecutablePath": javaw_path,
                 "CommandLine": unowned_cmd}
    other_row = {"Name": "prismlauncher.exe", "ProcessId": 41002,
                 "ExecutablePath": prism_path, "CommandLine": other_cmd}
    bare_row = {"Name": "prismlauncher.exe", "ProcessId": 41003,
                "ExecutablePath": prism_path, "CommandLine": bare_cmd}
    owned_state = {"schema": CLIENT_SCHEMA, "instance": factory, "gamePid": 41001,
                   "gameExe": javaw_path, "gameCmdlineHash": _sha256_text(unowned_cmd)}
    rows, errors = [], []

    def run_case(name, snapshot_rows, *, state=None, action="preflight", expect=0,
                 reason_contains=""):
        snap = fixture_dir / f"{name}.snapshot.json"
        st = fixture_dir / f"{name}.state.json"
        atomic_write_json(snap, snapshot_rows)
        if state is not None:
            atomic_write_json(st, state)
        else:
            st.unlink(missing_ok=True)
        res = run_factory_client(repo, action, factory, st, timeout=60,
                                 extra=["-PrismInstances", str(inst_root)],
                                 process_snapshot=snap)
        payload = res["result"] or {}
        reason = str(payload.get("reason") or "")
        ok = res["exitCode"] == expect and (not reason_contains or reason_contains in reason)
        rows.append({"case": name, "action": action, "expectExit": expect,
                     "exit": res["exitCode"], "ok": ok, "refused": payload.get("refused"),
                     "reason": reason[:300]})
        if not ok:
            errors.append(f"{name}: exit={res['exitCode']} expected={expect} "
                          f"reason={reason[:200]!r} stderr={res['stderr'][-300:]!r}")
        return payload

    if not (inst_root / factory).is_dir():
        return {"id": check_id, "name": "PID-scoped client refuses unowned kill",
                "status": "warn",
                "detail": f"factory instance {factory!r} not provisioned; run `instance provision`",
                "data": {"rows": rows, "errors": errors}}

    run_case("empty", [])
    run_case("unowned-target", [owned_row], expect=2, reason_contains="refuses to kill")
    run_case("other-instance", [other_row], expect=2, reason_contains="refuses to kill")
    run_case("bare-launcher", [bare_row], expect=2, reason_contains="refuses to kill")
    run_case("owned-replaceable", [owned_row], state=owned_state, expect=0)
    changed_row = dict(owned_row, CommandLine=f"javaw.exe --gameDir C:/Prism/instances/{other}/.minecraft")
    run_case("identity-changed", [changed_row], state=owned_state, action="stop", expect=2)
    status = "pass" if not errors else "fail"
    return {"id": check_id, "name": "PID-scoped client refuses unowned kill", "status": status,
            "detail": (f"{len(rows)} kill-scope case(s) verified; no real process touched"
                       if not errors else "; ".join(errors[:4])),
            "data": {"rows": rows, "errors": errors, "instance": factory}}


def check_abi_contract(repo: Path, ctx: dict) -> dict:
    """Run the source-side ABI gate (`gen_abi.py --check`), CPU-only and client-free.

    After W7 the frozen C++ DLL is only the committed `data/cpp-exports.txt`
    snapshot, so this is the only ABI check that can run in a checkout.
    """
    check_id = "unit.abi_contract"
    started = time.monotonic()
    proc = subprocess.run(
        [sys.executable, str(repo / "renderer" / "tools" / "abi" / "gen_abi.py"),
         "--repo-root", str(repo), "--check"],
        cwd=str(repo), capture_output=True, text=True, timeout=120, errors="replace")
    out = (proc.stdout or "") + "\n" + (proc.stderr or "")
    ok = proc.returncode == 0 and "ABI drift" not in out
    line = next((ln.strip() for ln in out.splitlines() if ln.strip().startswith("OK ")), "")
    return {
        "id": check_id, "name": "JNI ABI v1 source contract matches the frozen export snapshot",
        "status": "pass" if ok else "fail",
        "detail": line or (out.strip().splitlines()[-1][:300] if out.strip() else
                           f"gen_abi.py exit {proc.returncode}"),
        "durationSec": round(time.monotonic() - started, 2),
        "data": {"exitCode": proc.returncode, "tail": out[-4000:]},
    }


def check_controller_selftest(repo: Path, ctx: dict) -> dict:
    """Deterministic proof of the controller loop's CLI contracts.

    Runs the hermetic factory test suite as a unit-tier check, so the
    dispatch/attach/accept/cancel/kill-scope contracts are re-proven on every
    unit tick instead of relying on prose.
    """
    check_id = "unit.controller_selftest"
    started = time.monotonic()
    proc = subprocess.run(
        [sys.executable, "-m", "unittest", "discover", "-s", str(repo / "factory" / "tests")],
        cwd=str(repo), capture_output=True, text=True, timeout=300, errors="replace")
    out = (proc.stdout or "") + "\n" + (proc.stderr or "")
    passed = proc.returncode == 0 and "OK" in out
    fails = [line.strip() for line in out.splitlines()
             if line.strip().startswith(("FAIL:", "ERROR:"))][:6]
    ran = re.search(r"Ran (\d+) tests?", out)
    detail = (f"{ran.group(1) + ' ' if ran else ''}factory CLI tests OK"
              if passed else ("; ".join(fails) or f"unittest exit {proc.returncode}"))
    return {"id": check_id, "name": "factory controller selftest", "status": "pass" if passed else "fail",
            "detail": detail, "durationSec": round(time.monotonic() - started, 2),
            "data": {"exitCode": proc.returncode,
                     "tests": int(ran.group(1)) if ran else None,
                     "tail": out[-6000:]}}


def check_user_hold_refusal(repo: Path, ctx: dict) -> dict:
    """Prove a user hold makes a client-tier run refuse before touching anything."""
    check_id = "integration.user_hold_refusal"
    existing = hold_view(repo)
    we_set = not bool(existing.get("held"))
    before_pids = sorted(process_pids({"javaw.exe", "prismlauncher.exe"}))
    run_id, status, error = None, None, ""
    try:
        if we_set:
            set_hold(repo, "factory integration refusal probe")
        started = start_run(repo, "smoke", None, False)
        run_id = started["runId"]
        run = wait_run(repo, run_id, 180)
        status = run.get("status")
        error = str(run.get("error") or "")
    finally:
        if we_set:
            clear_hold(repo)
    after_pids = sorted(process_pids({"javaw.exe", "prismlauncher.exe"}))
    ok = (status == "refused" and "user hold" in error and before_pids == after_pids)
    return {"id": check_id, "name": "user hold refuses a client-tier run", "status": "pass" if ok else "fail",
            "detail": (f"run {run_id} refused before lease/launch; client pids unchanged ({len(before_pids)})"
                       if ok else
                       f"hold refusal not proven: status={status} error={error!r} pids {before_pids}->{after_pids}"),
            "data": {"runId": run_id, "status": status, "error": error,
                     "holdWasSet": not we_set, "pidsBefore": before_pids, "pidsAfter": after_pids}}


def load_local_env(repo: Path) -> dict:
    """Apply machine-local, git-ignored environment (factory/env.local.json).

    Worktrees are clean checkouts: toolchain paths that live beside the main
    checkout (NGX SDK, CMake, Ninja, JDK, gradle cache, FSR DLLs) are inherited
    from the main repo's legacy layout only when the script runs from there. A
    local, ignored env file makes the factory lane reproducible from any
    worktree without committing machine paths. An already-set variable wins.
    """
    path = repo / "factory" / "env.local.json"
    if os.environ.get("FACTORY_ENV_FILE"):
        path = Path(os.environ["FACTORY_ENV_FILE"])
    if not path.exists():
        return {}
    data = read_json(path, {})
    applied = {}
    if isinstance(data, dict):
        for key, value in data.items():
            if isinstance(key, str) and isinstance(value, str) and key not in os.environ:
                os.environ[key] = value
                applied[key] = value
    return applied


def git_common_dir(repo: Path) -> Path:
    try:
        out = subprocess.check_output(
            ["git", "-C", str(repo), "rev-parse", "--git-common-dir"],
            text=True, stderr=subprocess.STDOUT, timeout=20,
        ).strip()
    except (subprocess.SubprocessError, FileNotFoundError) as exc:
        raise FactoryError(EXIT_REFUSED, "git-common-dir unavailable", str(exc))
    p = Path(out)
    if not p.is_absolute():
        p = (repo / p).resolve()
    return p


def git_provenance(repo: Path) -> dict:
    def git(*args):
        try:
            return subprocess.check_output(
                ["git", "-C", str(repo), *args], text=True,
                stderr=subprocess.DEVNULL, timeout=20,
            ).strip()
        except (subprocess.SubprocessError, FileNotFoundError):
            return ""
    porcelain = git("status", "--porcelain")
    dirty = [line for line in porcelain.splitlines() if line.strip()]
    return {
        "branch": git("rev-parse", "--abbrev-ref", "HEAD"),
        "head": git("rev-parse", "HEAD"),
        "dirty": len(dirty),
        "dirtySample": dirty[:20],
    }


def pid_alive(pid: int) -> bool:
    if not pid:
        return False
    if os.name == "nt":
        PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
        STILL_ACTIVE = 259
        handle = ctypes.windll.kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, int(pid))
        if not handle:
            return False
        try:
            code = ctypes.c_ulong()
            if not ctypes.windll.kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return False
            return code.value == STILL_ACTIVE
        finally:
            ctypes.windll.kernel32.CloseHandle(handle)
    try:
        os.kill(int(pid), 0)
        return True
    except OSError:
        return False


def kill_tree(pid: int) -> None:
    if not pid:
        return
    if os.name == "nt":
        subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    else:
        try:
            os.killpg(int(pid), 9)
        except OSError:
            try:
                os.kill(int(pid), 9)
            except OSError:
                pass


def powershell_exe() -> str:
    candidate = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    return str(candidate) if candidate.exists() else "powershell.exe"


def process_pids(names: set[str]) -> list[int]:
    if os.name != "nt":
        return []
    try:
        out = subprocess.run(["tasklist", "/FO", "CSV", "/NH"], capture_output=True,
                             text=True, timeout=20, errors="replace").stdout
    except (subprocess.SubprocessError, FileNotFoundError):
        return []
    pids: list[int] = []
    for row in csv.reader(out.splitlines()):
        if len(row) >= 2 and row[0].lower() in names:
            try:
                pids.append(int(row[1]))
            except ValueError:
                pass
    return pids


def run_process(cmd: list[str], cwd: Path, timeout_sec: float, out_path: Path,
                err_path: Path, env=None) -> dict:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    err_path.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    timed_out = False
    rc = -999
    with open(out_path, "wb") as fo, open(err_path, "wb") as fe:
        try:
            proc = subprocess.Popen(
                cmd, cwd=str(cwd), stdin=subprocess.DEVNULL,
                stdout=fo, stderr=fe, env=env,
            )
        except OSError as exc:
            return {
                "exitCode": -1, "timedOut": False, "durationSec": 0.0,
                "stdoutPath": rel(cwd, out_path), "stderrPath": rel(cwd, err_path),
                "stdoutTail": "", "stderrTail": str(exc), "spawnError": str(exc),
            }
        try:
            rc = proc.wait(timeout=timeout_sec)
        except subprocess.TimeoutExpired:
            timed_out = True
            kill_tree(proc.pid)
            try:
                rc = proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                rc = -9
    duration = time.monotonic() - started
    return {
        "exitCode": rc,
        "timedOut": timed_out,
        "durationSec": round(duration, 2),
        "stdoutPath": rel(cwd, out_path),
        "stderrPath": rel(cwd, err_path),
        "stdoutTail": tail_text(out_path),
        "stderrTail": tail_text(err_path),
    }


def probe(cmd: list[str], cwd: Path, timeout: float = 20.0) -> dict:
    try:
        p = subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True,
                           timeout=timeout, errors="replace")
        return {"ok": p.returncode == 0, "exitCode": p.returncode,
                "stdout": p.stdout.strip(), "stderr": p.stderr.strip()}
    except (subprocess.SubprocessError, FileNotFoundError, OSError) as exc:
        return {"ok": False, "exitCode": -1, "stdout": "", "stderr": str(exc)}


# ---------------------------------------------------------------------------
# leases and user hold
# ---------------------------------------------------------------------------

def lease_file(repo: Path, kind: str) -> Path:
    return git_common_dir(repo) / f"factory-lease-{kind}.json"


def hold_file(repo: Path) -> Path:
    return git_common_dir(repo) / "factory-user-hold.json"


def lease_view(repo: Path, kind: str) -> dict:
    path = lease_file(repo, kind)
    if not path.exists():
        return {"kind": kind, "held": False}
    data = read_json(path, {})
    alive = pid_alive(int(data.get("pid", 0)))
    fresh = epoch() - float(data.get("heartbeat", 0)) < float(data.get("ttlSec", 0) or 0)
    age = epoch() - float(data.get("heartbeat", 0))
    return {
        "kind": kind, "held": True, "stale": (not fresh) or ((not alive) and age > 30),
        "graceSec": 30,
        "leaseId": data.get("leaseId"), "owner": data.get("owner"),
        "pid": data.get("pid"), "alive": alive, "fresh": fresh,
        "createdAt": data.get("createdAt"), "heartbeat": data.get("heartbeat"),
        "ttlSec": data.get("ttlSec"), "note": data.get("note"),
        "path": str(path),
    }


def acquire_lease(repo: Path, kind: str, owner: str, ttl: int, note: str = "") -> dict:
    path = lease_file(repo, kind)
    path.parent.mkdir(parents=True, exist_ok=True)
    for _ in range(20):
        if path.exists():
            view = lease_view(repo, kind)
            if not view.get("stale"):
                raise FactoryError(EXIT_REFUSED,
                                   f"{kind} lease held by {view.get('owner') or '?'} (pid {view.get('pid')})",
                                   view)
            old = read_json(path, {})
            path.unlink(missing_ok=True)
            (repo / "factory" / "runs").mkdir(parents=True, exist_ok=True)
            with open(repo / "factory" / "runs" / "leases.log", "a", encoding="utf-8") as f:
                f.write(json.dumps({"at": now_ts(), "event": "stale-replaced", "kind": kind, "old": old}) + "\n")
        payload = {
            "schema": "factory/lease/1", "kind": kind, "leaseId": uuid.uuid4().hex,
            "owner": owner, "pid": os.getpid(), "host": platform.node(),
            "createdAt": now_ts(), "heartbeat": epoch(), "ttlSec": int(ttl), "note": note,
        }
        try:
            fd = os.open(str(path), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except FileExistsError:
            time.sleep(0.05)
            continue
        try:
            os.write(fd, json.dumps(payload, indent=2).encode("utf-8"))
        finally:
            os.close(fd)
        return payload
    raise FactoryError(EXIT_REFUSED, f"could not acquire {kind} lease (contention)")


def renew_lease(repo: Path, kind: str, lease_id: str) -> dict:
    path = lease_file(repo, kind)
    data = read_json(path, {})
    if data.get("leaseId") != lease_id:
        raise FactoryError(EXIT_REFUSED, "lease id mismatch")
    data["heartbeat"] = epoch()
    atomic_write_json(path, data)
    return data


def release_lease(repo: Path, kind: str, lease_id: str) -> dict:
    path = lease_file(repo, kind)
    if not path.exists():
        return {"released": False, "reason": "not held"}
    data = read_json(path, {})
    if data.get("leaseId") != lease_id:
        raise FactoryError(EXIT_REFUSED, "lease id mismatch (not owner)")
    path.unlink(missing_ok=True)
    return {"released": True, "kind": kind, "leaseId": lease_id}


def hold_view(repo: Path) -> dict:
    path = hold_file(repo)
    if not path.exists():
        return {"held": False}
    data = read_json(path, {})
    return {"held": True, "path": str(path), **data}


def set_hold(repo: Path, reason: str) -> dict:
    path = hold_file(repo)
    data = {"schema": "factory/hold/1", "reason": reason, "pid": os.getpid(),
            "createdAt": now_ts(), "host": platform.node()}
    atomic_write_json(path, data)
    return data


def clear_hold(repo: Path) -> dict:
    path = hold_file(repo)
    if path.exists():
        path.unlink()
        return {"held": False, "released": True}
    return {"held": False, "released": False}


# ---------------------------------------------------------------------------
# cases
# ---------------------------------------------------------------------------

def cases_dir(repo: Path) -> Path:
    d = repo / "factory" / "cases"
    d.mkdir(parents=True, exist_ok=True)
    return d


def case_files(repo: Path) -> list[Path]:
    return sorted(p for p in cases_dir(repo).glob("*.json"))


def load_cases(repo: Path) -> list[dict]:
    out = []
    for p in case_files(repo):
        try:
            data = read_json(p)
        except FactoryError:
            continue
        if isinstance(data, dict):
            data["_path"] = p
            out.append(data)
    return out


def case_by_id(repo: Path, case_id: str) -> dict | None:
    for c in load_cases(repo):
        if c.get("id") == case_id:
            return c
    return None


def next_case_id(repo: Path) -> str:
    highest = 0
    for c in load_cases(repo):
        m = re.match(r"CASE-(\d+)$", str(c.get("id", "")))
        if m:
            highest = max(highest, int(m.group(1)))
    return f"CASE-{highest + 1:04d}"


def save_case(case: dict) -> None:
    path = Path(case["_path"])
    data = {k: v for k, v in case.items() if not k.startswith("_")}
    data["updatedAt"] = now_ts()
    atomic_write_json(path, data)
    case.update(data)


def create_case(repo: Path, title: str, *, severity="P2", lane="unit", risk="low",
                scope=None, checks=None, fingerprint="", source=None, note="",
                needs_owner=False, status="new") -> dict:
    with file_lock(cases_dir(repo) / ".lock"):
        if fingerprint:
            for existing in load_cases(repo):
                if existing.get("fingerprint") == fingerprint and existing.get("status") not in TERMINAL_CASE_STATES:
                    return {"case": existing, "created": False}
        case = {
            "schema": "factory/case/1",
            "id": next_case_id(repo),
            "title": title,
            "status": status,
            "severity": severity,
            "lane": lane,
            "risk": risk,
            "scope": list(scope or []),
            "acceptance": [{"kind": "check", "id": c, "expect": "pass"} for c in (checks or [])],
            "fingerprint": fingerprint,
            "source": source or {"kind": "manual"},
            "needsOwner": bool(needs_owner),
            "createdAt": now_ts(),
            "updatedAt": now_ts(),
            "history": [{"at": now_ts(), "by": "factory", "event": "created", "note": note}],
            "evidence": [],
        }
        case["_path"] = cases_dir(repo) / f"{case['id']}.json"
        save_case(case)
        return {"case": case, "created": True}


def update_case(repo: Path, case: dict, *, state=None, note=None, owner=None,
                severity=None, needs_owner=None, evidence=None) -> dict:
    path = Path(case["_path"])
    with file_lock(cases_dir(repo) / ".lock"):
        current = read_json(path)
        old_state = current.get("status")
        if state and state != old_state:
            if state not in CASE_TRANSITIONS.get(old_state, set()):
                raise FactoryError(EXIT_REFUSED, f"illegal case transition {old_state} -> {state}")
            current["status"] = state
            current.setdefault("history", []).append(
                {"at": now_ts(), "by": owner or "factory", "event": f"state:{old_state}->{state}",
                 "note": note or ""})
        elif note:
            current.setdefault("history", []).append(
                {"at": now_ts(), "by": owner or "factory", "event": "note", "note": note})
        if severity:
            current["severity"] = severity
        if needs_owner is not None:
            current["needsOwner"] = bool(needs_owner)
        if evidence:
            current.setdefault("evidence", []).append(evidence)
        current["updatedAt"] = now_ts()
        atomic_write_json(path, current)
        current["_path"] = path
        return current


def upsert_case_from_check(repo: Path, report: dict, check: dict) -> dict:
    check_id = str(check.get("id"))
    run_id = report.get("runId")
    fingerprint = f"{report.get('tier')}:{check_id}"
    title = f"[{report.get('tier')}] {check_id} failing: {str(check.get('detail') or '')[:160]}"
    scope_map = {
        "unit.renderer_tests": ["renderer/"],
        "unit.abi_contract": ["renderer/tools/abi/", "renderer/docs/ABI.md"],
        "static.shader_sources": ["renderer/crates/shaders/"],
        "static.scenario_schema": ["bench/scenarios/"],
        "smoke.check": ["scripts/", "java-mod/", "renderer/"],
        "core.check": ["scripts/", "java-mod/", "renderer/"],
        "full.check": ["scripts/", "java-mod/", "renderer/"],
        "integration.check": ["scripts/", "factory/", "java-mod/", "renderer/"],
        "integration.pid_scoped_refusal": ["scripts/", "factory/"],
        "integration.user_hold_refusal": ["factory/"],
        "guard.save_before": ["factory/"],
        "guard.save_after": ["factory/"],
        "static.abi_stub_audit": ["factory/", "renderer/tools/abi/",
                                  "renderer/crates/native/src/exports/"],
        "static.abi_contract": ["factory/", "renderer/tools/abi/",
                                "renderer/docs/ABI.md",
                                "renderer/crates/native/src/exports/"],
        "static.gpu_probes": ["factory/gpu-probes.json", "scripts/gpu-probes.ps1",
                              "renderer/crates/"],
        "gpu.build": ["factory/", "scripts/gpu-probes.ps1", "renderer/"],
        "gpu.evidence": ["factory/", "scripts/gpu-probes.ps1", "renderer/"],
        "static.validation_log_policy": ["factory/", "renderer/tools/validation/"],
        "static.parity_evidence": ["factory/", "renderer/tools/parity/",
                                   "renderer/docs/PARITY.md", "docs/evidence/"],
        "static.lod_floor": ["factory/", "renderer/tools/status/", "docs/STATUS.md"],
        "static.feature_status": ["factory/", "renderer/tools/status/", "docs/STATUS.md"],
    }
    existing = None
    for c in load_cases(repo):
        if c.get("fingerprint") == fingerprint and c.get("status") not in TERMINAL_CASE_STATES:
            existing = c
            break
    if existing:
        with file_lock(cases_dir(repo) / ".lock"):
            current = read_json(Path(existing["_path"]))
            current.setdefault("history", []).append({
                "at": now_ts(), "by": "factory", "event": "recurred",
                "note": f"run {run_id}: {check_id} {check.get('status')}",
            })
            ev = {"runId": run_id, "check": check_id, "status": check.get("status"),
                  "report": report.get("reportPath")}
            current.setdefault("evidence", []).append(ev)
            current["updatedAt"] = now_ts()
            atomic_write_json(Path(existing["_path"]), current)
            current["_path"] = Path(existing["_path"])
            return {"case": current, "created": False}
    scope = scope_map.get(check_id, [])
    if not scope and check_id.startswith("gpu."):
        scope = ["renderer/", "factory/", "scripts/"]
    created = create_case(
        repo, title,
        severity="P3" if check.get("reportOnly") else "P2",
        lane=str(report.get("tier") or "unit"),
        risk="low",
        scope=scope,
        checks=[check_id],
        fingerprint=fingerprint,
        source={"kind": "tick", "runId": run_id, "report": report.get("reportPath")},
        note=f"{check_id} status={check.get('status')} detail={check.get('detail')}",
    )
    case = created["case"]
    update_case(repo, case, evidence={"runId": run_id, "check": check_id,
                                      "status": check.get("status"),
                                      "report": report.get("reportPath")})
    return {"case": case, "created": created["created"]}


# ---------------------------------------------------------------------------
# static checks
# ---------------------------------------------------------------------------

def _skill_frontmatter_chars(text: str) -> int:
    if text.startswith("---"):
        end = text.find("\n---", 3)
        if end != -1:
            return end + 4
    return min(len(text), 500)


def context_footprint(repo: Path) -> dict:
    """Measure the context an agent pays for before it does any work.

    Injected context (AGENTS.md + skill catalog descriptions) is paid on every
    conversation. On-demand context (README, policy, skill bodies, cases) is only
    paid when read. The talk's cost pyramid says to keep both small and move
    repeated prose into deterministic tools.
    """
    policy = load_policy(repo)
    principles = policy.get("principles", {})
    budget = int(principles.get("contextBudgetChars", 80000) or 80000)
    injected_budget = int(principles.get("injectedBudgetChars", 40000) or 40000)
    files = []

    def add(label, path: Path, scope: str):
        try:
            text = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            return
        chars = len(text)
        files.append({"label": label, "path": rel(repo, path), "scope": scope,
                      "chars": chars, "approxTokens": (chars + 3) // 4})

    add("workspace instructions", repo / "AGENTS.md", "injected")
    add("factory README", repo / "factory" / "README.md", "on-demand")
    add("factory policy", repo / "factory" / "policy.json", "on-demand")
    for skill in sorted((repo / ".dsh" / "skills").glob("*/SKILL.md")):
        text = skill.read_text(encoding="utf-8")
        head = _skill_frontmatter_chars(text)
        files.append({"label": f"skill:{skill.parent.name}:catalog", "path": rel(repo, skill),
                      "scope": "injected", "chars": head, "approxTokens": (head + 3) // 4})
        body = len(text) - head
        if body > 0:
            files.append({"label": f"skill:{skill.parent.name}:body", "path": rel(repo, skill),
                          "scope": "on-demand", "chars": body, "approxTokens": (body + 3) // 4})
    for case in sorted((repo / "factory" / "cases").glob("*.json")):
        add(f"case:{case.stem}", case, "on-demand")
    injected = sum(f["chars"] for f in files if f["scope"] == "injected")
    on_demand = sum(f["chars"] for f in files if f["scope"] == "on-demand")
    injected_tokens = (injected + 3) // 4
    total_tokens = (injected + on_demand + 3) // 4
    warnings = []
    if injected > injected_budget:
        warnings.append(f"injected context {injected} chars exceeds budget {injected_budget}")
    if injected + on_demand > budget:
        warnings.append(f"total context {injected + on_demand} chars exceeds budget {budget}")
    return {
        "files": files,
        "injectedChars": injected, "injectedTokens": injected_tokens,
        "onDemandChars": on_demand,
        "totalChars": injected + on_demand, "approxTokens": total_tokens,
        "injectedBudgetChars": injected_budget, "budgetChars": budget,
        "warnings": warnings,
        "summary": (f"injected~{injected_tokens}tok ({injected} chars), "
                    f"on-demand={on_demand} chars, total~{total_tokens}tok, "
                    f"warnings={len(warnings)}"),
    }


def check_factory_state(repo: Path) -> dict:
    errors = []
    try:
        load_policy(repo)
    except Exception as exc:
        errors.append(f"policy: {exc}")
    cases = 0
    for p in sorted((repo / "factory" / "cases").glob("*.json")):
        cases += 1
        try:
            data = read_json(p)
        except Exception as exc:
            errors.append(f"{rel(repo, p)}: {exc}")
            continue
        for key in ("id", "title", "status", "lane", "severity"):
            if key not in data:
                errors.append(f"{rel(repo, p)}: missing {key}")
        if data.get("status") not in CASE_STATES:
            errors.append(f"{rel(repo, p)}: invalid status {data.get('status')!r}")
    return {
        "id": "static.factory_state", "name": "factory policy and case ledger are valid",
        "status": "fail" if errors else "pass",
        "detail": "; ".join(errors[:6]) if errors else f"policy valid; {cases} case file(s) valid",
        "data": {"errors": errors, "cases": cases},
    }


def check_context_budget(repo: Path) -> dict:
    ctx = context_footprint(repo)
    return {
        "id": "static.context_budget", "name": "agent context footprint is bounded",
        "status": "warn" if ctx["warnings"] else "pass",
        "detail": "; ".join(ctx["warnings"]) if ctx["warnings"] else ctx["summary"],
        "data": ctx,
    }


def check_release_hygiene(repo: Path) -> dict:
    """Offline licence/dependency policy gate for the Rust release tree.

    Runs the stdlib-only companion to renderer/deny.toml: the allowlist, pinned
    registry inventory/checksums, canonical licence texts (Unicode-3.0,
    Unlicense, MIT, Apache-2.0), reconciled workspace SPDX metadata and the
    deterministic notices.  It is explicitly NOT a RustSec advisory scan:
    cargo-deny and its advisory database are unavailable offline.
    """
    check_id = "static.release_hygiene"
    started = time.monotonic()
    script = repo / "renderer" / "tools" / "check-dependency-policy.py"
    if not script.is_file():
        return {"id": check_id, "name": "offline release licence/dependency policy",
                "status": "fail", "detail": "missing renderer/tools/check-dependency-policy.py",
                "durationSec": round(time.monotonic() - started, 2),
                "data": {"exitCode": None, "tail": ""}}
    try:
        proc = subprocess.run(
            [sys.executable, str(script)], cwd=str(repo), capture_output=True,
            text=True, timeout=120, errors="replace")
        out = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
        ok = proc.returncode == 0
        lines = [line.strip() for line in out.splitlines() if line.strip()]
        detail = lines[-1] if lines else f"dependency policy exit {proc.returncode}"
        if not ok:
            fails = [line for line in lines if line.startswith("FAIL:")][:4]
            detail = "; ".join(fails) or detail
        return {"id": check_id, "name": "offline release licence/dependency policy",
                "status": "pass" if ok else "fail",
                "detail": detail, "durationSec": round(time.monotonic() - started, 2),
                "data": {"exitCode": proc.returncode, "tail": out[-6000:],
                         "rustsecScanRan": False}}
    except Exception as exc:  # noqa: BLE001 - a gate must report failure, not crash the run
        return {"id": check_id, "name": "offline release licence/dependency policy",
                "status": "fail", "detail": f"dependency policy error: {exc}",
                "durationSec": round(time.monotonic() - started, 2),
                "data": {"exitCode": None, "tail": "", "rustsecScanRan": False}}


def check_shader_sources(repo: Path) -> dict:
    """Every authored shader lives in the Rust crate and nothing embeds the deleted tree."""
    errors, rows = [], []
    hlsl_dir = repo / "renderer" / "crates" / "shaders" / "hlsl"
    for slug in AUTHORED_SHADERS:
        src = hlsl_dir / f"{slug}.hlsl"
        found = src.is_file()
        rows.append({"source": rel(repo, src), "present": found})
        if not found:
            errors.append(f"missing authored shader {rel(repo, src)}")
    # A `include_str!` that still points into `native/` would break the next build
    # after the W7 cutover. Catch it statically before cargo does.
    for path in sorted((repo / "renderer" / "crates").rglob("*.rs")):
        for line_no, line in enumerate(
                path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            if "include_str!" in line and "native/" in line:
                errors.append(f"{rel(repo, path)}:{line_no}: include_str! still reads the deleted C++ tree")
    return {
        "id": "static.shader_sources", "name": "authored shaders live in the Rust crate",
        "status": "fail" if errors else "pass",
        "detail": ("; ".join(errors[:6]) if errors
                   else f"{len(AUTHORED_SHADERS)} authored shader(s) in renderer/crates/shaders/hlsl"),
        "data": {"rows": rows, "errors": errors, "expected": len(AUTHORED_SHADERS)},
    }


def check_scenarios(repo: Path) -> dict:
    errors, warnings, rows = [], [], []
    scenarios_dir = repo / "bench" / "scenarios"
    files = sorted(scenarios_dir.glob("*.json")) if scenarios_dir.is_dir() else []
    if not files:
        return {"id": "static.scenario_schema", "name": "bench scenarios are valid",
                "status": "fail", "detail": "no scenario files found", "data": {}}
    for p in files:
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            errors.append(f"{rel(repo, p)}: invalid JSON: {exc}")
            continue
        if not isinstance(data, dict):
            errors.append(f"{rel(repo, p)}: root must be an object")
            continue
        items = data.get("scenarios")
        if not isinstance(items, list) or not items:
            errors.append(f"{rel(repo, p)}: scenarios must be a non-empty list")
            continue
        base_profile = data.get("profile") or {}
        if not isinstance(base_profile, dict):
            errors.append(f"{rel(repo, p)}: profile must be an object")
            base_profile = {}
        for key in base_profile:
            if key not in ALLOWED_PROFILE_KEYS:
                warnings.append(f"{rel(repo, p)}: unknown profile key {key!r}")
        pose = data.get("pose")
        if pose is not None and not (isinstance(pose, list) and 3 <= len(pose) <= 5
                                     and all(isinstance(v, (int, float)) for v in pose)):
            errors.append(f"{rel(repo, p)}: pose must be a list of 3-5 numbers")
        for idx, item in enumerate(items):
            if not isinstance(item, dict):
                errors.append(f"{rel(repo, p)}: scenario[{idx}] must be an object")
                continue
            sid = item.get("id")
            if not isinstance(sid, str) or not sid.strip():
                errors.append(f"{rel(repo, p)}: scenario[{idx}] missing string id")
            if "time" in item and not (isinstance(item["time"], int) and 0 <= item["time"] <= 23999):
                errors.append(f"{rel(repo, p)}: scenario[{idx}] time must be int 0..23999")
            if "samples" in item and not (isinstance(item["samples"], int) and 1 <= item["samples"] <= 8):
                warnings.append(f"{rel(repo, p)}: scenario[{idx}] samples={item['samples']!r} outside 1..8; the runner clamps it")
            if "warmup" in item and not (isinstance(item["warmup"], int) and item["warmup"] >= 0):
                errors.append(f"{rel(repo, p)}: scenario[{idx}] warmup must be int >= 0")
            profile = item.get("profile")
            if profile is not None:
                if not isinstance(profile, dict):
                    errors.append(f"{rel(repo, p)}: scenario[{idx}] profile must be an object")
                else:
                    for key in profile:
                        if key not in ALLOWED_PROFILE_KEYS:
                            warnings.append(f"{rel(repo, p)}: scenario[{idx}] unknown profile key {key!r}")
        rows.append({"file": rel(repo, p), "scenarios": len(items)})
    return {
        "id": "static.scenario_schema", "name": "bench scenarios are valid",
        "status": "fail" if errors else "pass",
        "detail": "; ".join(errors) if errors else f"{len(files)} scenarios file(s) valid ({len(warnings)} warning(s))",
        "data": {"rows": rows, "errors": errors, "warnings": warnings},
    }


def check_scripts(repo: Path) -> dict:
    missing = [s for s in REQUIRED_SCRIPTS if not (repo / s).exists()]
    return {
        "id": "static.scripts_present", "name": "required harness scripts exist",
        "status": "fail" if missing else "pass",
        "detail": "missing: " + ", ".join(missing) if missing else f"{len(REQUIRED_SCRIPTS)} scripts present",
        "data": {"missing": missing},
    }


def check_factory_instance(repo: Path) -> dict:
    """The dedicated instance is the only client the factory lane may target."""
    check_id = "static.factory_instance"
    root = prism_instances_dir(repo)
    factory = factory_instance(repo)
    user = user_instance(repo)
    user_save = user_save_name(repo)
    harness = harness_save_name(repo)
    fdir = root / factory
    marker = fdir / "factory-instance.json"
    errors, warns = [], []
    if not root.is_dir():
        warns.append(f"Prism instances dir not found: {root}")
    if not (fdir / ".minecraft").is_dir():
        warns.append(f"factory instance not provisioned: {fdir}")
    else:
        if not marker.exists():
            errors.append(f"{rel(repo, marker)} missing: instance provenance unproven")
        saves = fdir / ".minecraft" / "saves"
        if not (saves / harness).is_dir():
            errors.append(f"factory instance is missing harness save {harness!r}")
        if (saves / user_save).exists():
            errors.append(f"factory instance contains the user save {user_save!r}; it must be excluded")
        if not (fdir / ".minecraft" / "mods").is_dir():
            errors.append("factory instance has no mods directory")
    user_dir = root / user / ".minecraft" / "saves" / user_save
    if root.is_dir() and not user_dir.is_dir():
        warns.append(f"user save not found: {user_dir}")
    if errors:
        status = "fail"
        detail = "; ".join(errors[:5])
    elif warns:
        status = "warn"
        detail = "; ".join(warns[:5])
    else:
        status = "pass"
        detail = f"{factory}: harness save {harness!r}, user save {user_save!r} excluded"
    return {"id": check_id, "name": "dedicated factory instance is provisioned and isolated",
            "status": status, "detail": detail,
            "data": {"instancesDir": str(root), "factoryInstance": factory,
                     "userInstance": user, "userSave": user_save,
                     "harnessSave": harness, "errors": errors, "warnings": warns}}


def check_client_kill_scope(repo: Path) -> dict:
    """Static contract: the PID-scoped path can only kill verified-owned PIDs."""
    check_id = "static.client_kill_scope"
    errors, rows = [], []
    script = client_script(repo)
    required_markers = ["Test-OwnedRow", "Stop-Process -Id", "FACTORY-CLIENT:",
                        "factory refuses to kill an unowned", "-ProcessSnapshot"]
    if not script.exists():
        errors.append(f"missing {rel(repo, script)}")
    else:
        text = script.read_text(encoding="utf-8", errors="replace")
        for marker in required_markers:
            rows.append({"file": rel(repo, script), "marker": marker, "found": marker in text})
            if marker not in text:
                errors.append(f"{rel(repo, script)}: missing ownership marker {marker!r}")
        lowered = text.lower()
        for forbidden in KILL_SCOPE_FORBIDDEN:
            found = forbidden.lower() in lowered
            rows.append({"file": rel(repo, script), "forbidden": forbidden, "found": found})
            if found:
                errors.append(f"{rel(repo, script)}: forbidden unowned-kill token {forbidden!r}")
    for name in ("scripts/deploy-dx12-26.4.ps1", "scripts/bench.ps1", "scripts/check.ps1"):
        p = repo / name
        text = p.read_text(encoding="utf-8", errors="replace") if p.exists() else ""
        has = "PidScoped" in text
        if name != "scripts/check.ps1":
            has = has and "factory-client.ps1" in text
        rows.append({"file": name, "marker": "pid-scoped plumbing", "found": has})
        if not has:
            errors.append(f"{name}: missing -PidScoped plumbing")
    return {"id": check_id, "name": "client kill scope is PID/ownership only",
            "status": "fail" if errors else "pass",
            "detail": ("kill scope verified: no name/wildcard kill in the factory path"
                       if not errors else "; ".join(errors[:5])),
            "data": {"rows": rows, "errors": errors}}


def check_sensors(repo: Path) -> dict:
    """Static contract for the sensors that survived the W7 C++ cutover.

    W7 deleted `native/tests/build-and-run-dx12host.ps1` and the PIX capture
    sensor with the frozen tree. The replacement GPU lane is the manifest-driven
    Rust probe runner (`scripts/gpu-probes.ps1` + `factory/gpu-probes.json`),
    gated by `static.gpu_probes` and executed by the shader/gpu tiers; this check
    covers the remaining scripts: the client watchdog and the world-template
    installer.
    """
    check_id = "static.sensors"
    errors, rows = [], []
    requirements = {
        "client-watch": (repo / "scripts" / "client-watch.ps1",
                         ["IsHungAppWindow", "DEVICE LOST", "watch.json", "frozen",
                          "screenshots"]),
        "world-template": (repo / "scripts" / "world-template.ps1",
                           ["snapshot", "install", "status", "treeSha256",
                            "bench-template"]),
    }
    for name, (path, markers) in requirements.items():
        if not path.exists():
            errors.append(f"missing {rel(repo, path)}")
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for marker in markers:
            found = marker in text
            rows.append({"file": rel(repo, path), "marker": marker, "found": found})
            if not found:
                errors.append(f"{rel(repo, path)}: missing {marker!r}")
    return {
        "id": check_id, "name": "surviving sensor scripts carry deterministic contracts",
        "status": "fail" if errors else "pass",
        "detail": ("sensors verified: client watchdog + world-template installer"
                   if not errors else "; ".join(errors[:5])),
        "data": {"rows": rows, "errors": errors},
    }


def gpu_probes_path(repo: Path) -> Path:
    return repo / "factory" / "gpu-probes.json"


def load_gpu_probes(repo: Path) -> dict:
    path = gpu_probes_path(repo)
    if not path.is_file():
        raise FactoryError(EXIT_REFUSED, f"missing GPU probe manifest: {rel(repo, path)}")
    data = read_json(path)
    if data.get("schema") != GPU_PROBE_SCHEMA:
        raise FactoryError(EXIT_REFUSED,
                           f"{rel(repo, path)}: schema is {data.get('schema')!r}, "
                           f"expected {GPU_PROBE_SCHEMA!r}")
    return data


def _iter_ignored_rust_tests(repo: Path) -> list[dict]:
    """Every `#[ignore]`d Rust test under renderer/crates, with its file and line."""
    root = repo / "renderer" / "crates"
    if not root.is_dir():
        return []
    ignored = []
    for path in sorted(root.rglob("*.rs")):
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for index, line in enumerate(lines):
            match = re.match(r"\s*#\[ignore(?:\s*=\s*\"(.*?)\")?\]", line)
            if not match:
                continue
            fn_name = None
            for probe_index in range(index + 1, min(index + 9, len(lines))):
                fn = re.match(r"\s*(?:pub\s+)?fn\s+([A-Za-z0-9_]+)",
                              lines[probe_index])
                if fn:
                    fn_name = fn.group(1)
                    break
            if not fn_name:
                continue
            rel_path = path.relative_to(repo).as_posix()
            ignored.append({"file": rel_path, "function": fn_name,
                            "line": index + 1, "message": match.group(1) or ""})
    return ignored


def check_gpu_probes(repo: Path) -> dict:
    """The committed Rust GPU-probe manifest must classify every ignored test.

    This is the deterministic half of the W7 blocker: the shader tier no longer
    has to be CPU-only because a manifest-driven runner exists, but the runner is
    only trustworthy if a new `#[ignore]` probe cannot silently escape it. Any
    added/removed/renamed ignored test is a manifest drift failure here.
    """
    check_id = "static.gpu_probes"
    path = gpu_probes_path(repo)
    errors: list[str] = []
    rows: list[dict] = []
    if not (repo / "renderer" / "crates").is_dir():
        # The frozen C++-only checkout has no Rust probe tree; the lane is not
        # applicable there, and this check must not turn its unit tier red.
        return {"id": check_id, "name": "Rust GPU probe manifest classifies every #[ignore] test",
                "status": "pass",
                "detail": "renderer/crates absent; Rust GPU probe lane not applicable",
                "data": {"applicable": False, "errors": []}}
    try:
        data = load_gpu_probes(repo)
    except Exception as exc:
        return {"id": check_id, "name": "Rust GPU probe manifest classifies every #[ignore] test",
                "status": "fail", "detail": str(exc), "data": {"errors": [str(exc)]}}
    runner = repo / "scripts" / "gpu-probes.ps1"
    if not runner.is_file():
        errors.append(f"missing runner {rel(repo, runner)}")
    else:
        runner_text = runner.read_text(encoding="utf-8", errors="replace")
        for marker in ("GPU-PROBES BUILD: PASS", "GPU-PROBES PROBE: PASS",
                       "--ignored", "--exact", "DX12_DEBUG_LAYER"):
            if marker not in runner_text:
                errors.append(f"{rel(repo, runner)}: missing runner marker {marker!r}")
    if (data.get("build") or {}).get("action") != "build":
        errors.append("manifest.build.action must be 'build'")

    ignored = _iter_ignored_rust_tests(repo)
    if not ignored:
        errors.append("no #[ignore]d tests found under renderer/crates (Rust tree missing?)")
    by_file_fn = {(row["file"], row["function"]): row for row in ignored}
    package_by_crate = {
        "ffx": "redstone-ffx", "gpu": "redstone-gpu",
        "rt": "redstone-rt", "native": "redstone-native",
    }

    probes = data.get("probes")
    if not isinstance(probes, list) or not probes:
        errors.append("manifest.probes must be a non-empty list")
        probes = []
    excluded = data.get("excluded")
    if not isinstance(excluded, list):
        errors.append("manifest.excluded must be a list")
        excluded = []
    declared_probes = {(str(p.get("file", "")).replace("\\", "/"),
                        str(p.get("test", "")).rsplit("::", 1)[-1])
                       for p in probes if isinstance(p, dict)}
    declared_excluded = {(str(p.get("file", "")).replace("\\", "/"),
                          str(p.get("test", "")).rsplit("::", 1)[-1])
                         for p in excluded if isinstance(p, dict)}

    ids = set()
    test_keys = set()
    shader_count = 0
    for probe in probes:
        if not isinstance(probe, dict):
            errors.append("manifest.probes entries must be objects")
            continue
        probe_id = str(probe.get("id") or "")
        package = str(probe.get("package") or "")
        target = str(probe.get("target") or "")
        test = str(probe.get("test") or "")
        file = str(probe.get("file") or "").replace("\\", "/")
        sets = probe.get("sets")
        requires = probe.get("requires", [])
        timeout = probe.get("timeoutSec")
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", probe_id):
            errors.append(f"invalid probe id {probe_id!r}")
        elif probe_id in ids:
            errors.append(f"duplicate probe id {probe_id!r}")
        ids.add(probe_id)
        key = (file, test.rsplit("::", 1)[-1])
        if key in test_keys:
            errors.append(f"duplicate probe test {file}::{test}")
        test_keys.add(key)
        parts = Path(file).parts
        if len(parts) < 5 or parts[:2] != ("renderer", "crates"):
            errors.append(f"{probe_id}: file must live under renderer/crates")
            continue
        crate = parts[2]
        expected_package = package_by_crate.get(crate)
        if package != expected_package:
            errors.append(f"{probe_id}: package {package!r} should be {expected_package!r}")
        parsed = by_file_fn.get(key)
        if not parsed:
            errors.append(f"{probe_id}: no #[ignore] fn {test.rsplit('::', 1)[-1]} in {file}")
        if target == "lib":
            if parts[3] != "src":
                errors.append(f"{probe_id}: target=lib but file is not under the crate src")
            if "::tests::" not in test:
                errors.append(f"{probe_id}: lib test path must be '<module>::tests::<fn>'")
        elif target.startswith("test:"):
            stem = target.split(":", 1)[1]
            if (len(parts) < 5 or parts[3] != "tests"
                    or Path(parts[4]).stem != stem):
                errors.append(f"{probe_id}: target {target!r} does not match {file}")
            if test != test.rsplit("::", 1)[-1]:
                errors.append(f"{probe_id}: integration test name must be the bare fn name")
        else:
            errors.append(f"{probe_id}: target must be 'lib' or 'test:<stem>'")
        if not isinstance(sets, list) or not sets or any(x not in GPU_PROBE_SETS for x in sets):
            errors.append(f"{probe_id}: sets must be a non-empty subset of {GPU_PROBE_SETS}")
        elif "shader" in sets:
            shader_count += 1
        if not isinstance(requires, list) or any(x not in GPU_PROBE_REQUIREMENTS for x in requires):
            errors.append(f"{probe_id}: requires must be a subset of {GPU_PROBE_REQUIREMENTS}")
        if not isinstance(timeout, int) or not (30 <= timeout <= GPU_PROBE_MAX_TIMEOUT):
            errors.append(f"{probe_id}: timeoutSec must be an int in 30..{GPU_PROBE_MAX_TIMEOUT}")
        rows.append({"id": probe_id, "package": package, "target": target,
                     "test": test, "sets": sets if isinstance(sets, list) else [],
                     "requires": requires if isinstance(requires, list) else []})

    for entry in excluded:
        if not isinstance(entry, dict):
            errors.append("manifest.excluded entries must be objects")
            continue
        file = str(entry.get("file") or "").replace("\\", "/")
        test = str(entry.get("test") or "")
        reason = str(entry.get("reason") or "").strip()
        key = (file, test.rsplit("::", 1)[-1])
        if not reason:
            errors.append(f"excluded {file}::{test}: reason is required")
        if key not in by_file_fn:
            errors.append(f"excluded {file}::{test}: no such #[ignore] test")
        if key in declared_probes:
            errors.append(f"excluded {file}::{test}: also declared as a probe")

    all_ignored = set(by_file_fn)
    classified = declared_probes | declared_excluded
    missing = sorted(all_ignored - classified)
    for file, fn_name in missing:
        errors.append(f"unclassified #[ignore] test {file}::{fn_name}")
    stale = sorted(classified - all_ignored)
    for file, fn_name in stale:
        errors.append(f"manifest names a missing #[ignore] test {file}::{fn_name}")
    if data.get("defaultTimeoutSec") != GPU_PROBE_DEFAULT_TIMEOUT:
        errors.append(f"defaultTimeoutSec must be {GPU_PROBE_DEFAULT_TIMEOUT}")
    build = data.get("build") or {}
    if not isinstance(build.get("timeoutSec"), int) or build.get("timeoutSec") <= 0:
        errors.append("build.timeoutSec must be a positive int")
    if not shader_count:
        errors.append("at least one probe must be in the 'shader' set")

    return {
        "id": check_id,
        "name": "Rust GPU probe manifest classifies every #[ignore] test",
        "status": "fail" if errors else "pass",
        "detail": ("; ".join(errors[:6]) if errors else
                   f"{len(probes)} probes ({shader_count} in the shader set), "
                   f"{len(excluded)} documented non-GPU exclusions, 0 unclassified"),
        "data": {"errors": errors, "probes": len(probes), "shaderProbes": shader_count,
                 "excluded": len(excluded), "ignoredTests": len(ignored),
                 "manifest": rel(repo, path), "rows": rows},
    }


def check_gfx_scenes(repo: Path) -> dict:
    """Static contract for the safe graphics benchmark scenes (factory gfx tier)."""
    check_id = "static.gfx_scenes"
    errors, rows = [], []
    suite = repo / "scripts" / "gfx-suite.py"
    if not suite.exists():
        errors.append("missing scripts/gfx-suite.py")
    else:
        text = suite.read_text(encoding="utf-8", errors="replace")
        for marker in ("summary.json", "unsafe_rows", "playerHealth", "scene"):
            if marker not in text:
                errors.append(f"scripts/gfx-suite.py: missing {marker!r}")
    scenes = sorted((repo / "bench" / "scenes").glob("*.json")) \
        if (repo / "bench" / "scenes").is_dir() else []
    if not scenes:
        errors.append("no bench/scenes/*.json scene files")
    # gfx scenes must not build platforms/clear entities near a committed benchmark
    # pose: doing that once silently invalidated the core-matrix baseline. Keep the
    # scene stage >=256 horizontal blocks away from every non-gfx scenario pose.
    baseline_poses = []
    for scenario in sorted((repo / "bench" / "scenarios").glob("*.json")):
        if scenario.name.startswith(("gfx-", "graphics-debug")):
            continue
        try:
            data = json.loads(scenario.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        candidates = [data.get("pose")] + [row.get("pose") for row in data.get("scenarios") or []]
        for pose in candidates:
            if isinstance(pose, list) and len(pose) >= 3:
                baseline_poses.append((float(pose[0]), float(pose[2]), scenario.name))
    # Every scene row must be self-contained: platform under the pose, safe spawn and
    # gamerules, invulnerability, capture on. A row that only teleports is exactly the
    # class of scene that spawned the player in mid-air and killed them.
    required = ("fill ", "setworldspawn", "spawnpoint",
                "gamerule doMobSpawning false", "gamerule fallDamage false",
                "effect give @s minecraft:resistance")
    for scene in scenes:
        try:
            data = json.loads(scene.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"{rel(repo, scene)}: invalid JSON ({exc})")
            continue
        scenarios = data.get("scenarios") or []
        rows.append({"file": rel(repo, scene), "scenarios": len(scenarios)})
        if not scenarios:
            errors.append(f"{rel(repo, scene)}: no scenarios")
        for row in scenarios:
            rid = row.get("id", "?")
            if len(row.get("pose") or []) < 3:
                errors.append(f"{rel(repo, scene)}[{rid}]: missing pose")
            else:
                px, pz = float(row["pose"][0]), float(row["pose"][2])
                for bx, bz, bfile in baseline_poses:
                    dist = ((px - bx) ** 2 + (pz - bz) ** 2) ** 0.5
                    if dist < 256.0:
                        errors.append(f"{rel(repo, scene)}[{rid}]: pose {dist:.0f} blocks from "
                                      f"benchmark pose in {bfile} (must be >=256)")
                        break
            if row.get("capture") is not True:
                errors.append(f"{rel(repo, scene)}[{rid}]: capture must be true")
            commands = " ".join(str(c) for c in (row.get("commands") or []))
            for marker in required:
                if marker not in commands:
                    errors.append(f"{rel(repo, scene)}[{rid}]: missing safe setup {marker!r}")
    return {"id": check_id, "name": "safe graphics scenes are self-contained",
            "status": "fail" if errors else "pass",
            "detail": (f"{len(scenes)} scene file(s) valid"
                       if not errors else "; ".join(errors[:5])),
            "data": {"rows": rows, "errors": errors}}


def _gfx_summary(repo: Path):
    path = repo / "bench" / "gfx-suite" / "summary.json"
    if not path.exists():
        return None
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


def _gfx_rows(summary) -> list[tuple[str, dict]]:
    rows = []
    for scene in (summary or {}).get("scenes", []):
        for row in scene.get("rows") or []:
            rows.append((str(scene.get("scene")), row))
    return rows


def check_gfx_safety(repo: Path, ctx: dict) -> dict:
    """Gfx acceptance gate: every captured row stayed safe and on its requested pose."""
    summary = _gfx_summary(repo)
    issues, total = [], 0
    if summary is None:
        issues.append("missing bench/gfx-suite/summary.json (gfx.suite did not run)")
    else:
        for scene, row in _gfx_rows(summary):
            total += 1
            rid = row.get("id", "?")
            if row.get("playerAlive") is not True:
                issues.append(f"{scene}/{rid}: player not alive")
            health = row.get("playerHealth")
            if not isinstance(health, (int, float)) or health < 20:
                issues.append(f"{scene}/{rid}: player health {health!r} < 20")
            capture = row.get("capture")
            if not capture or not (repo / capture).exists():
                issues.append(f"{scene}/{rid}: missing capture PNG")
            for warning in row.get("warnings") or []:
                if "pose drift" in str(warning) or "player unsafe" in str(warning):
                    issues.append(f"{scene}/{rid}: {warning}")
    return {"id": "gfx.safety", "name": "graphics suite rows are safe and pose-locked",
            "status": "fail" if issues or total == 0 else "pass",
            "detail": (f"{total} row(s) safe: player alive at 20 hp, capture present, no pose drift"
                       if not issues else "; ".join(issues[:6])),
            "data": {"rows": total, "issues": issues}}


def check_gfx_masks(repo: Path, ctx: dict) -> dict:
    """Gfx acceptance gate: every row produced numeric shadow masks and a valid fps."""
    summary = _gfx_summary(repo)
    issues, total = [], 0
    if summary is None:
        issues.append("missing bench/gfx-suite/summary.json (gfx.suite did not run)")
    else:
        for scene, row in _gfx_rows(summary):
            total += 1
            rid = row.get("id", "?")
            for key in ("maskRaw", "maskHand", "maskResolved"):
                value = row.get(key)
                if not isinstance(value, (int, float)) or not (0.0 <= value <= 1.0):
                    issues.append(f"{scene}/{rid}: {key}={value!r} not in [0,1]")
            fps = row.get("fps")
            if not isinstance(fps, (int, float)) or fps <= 0:
                issues.append(f"{scene}/{rid}: fps={fps!r} invalid")
    return {"id": "gfx.masks", "name": "graphics suite produced shadow masks and fps",
            "status": "fail" if issues or total == 0 else "pass",
            "detail": (f"{total} row(s) with numeric raw/hand/resolved masks and fps"
                       if not issues else "; ".join(issues[:6])),
            "data": {"rows": total, "issues": issues}}


def run_gfx_suite(repo: Path, ctx: dict) -> dict:
    """Execute the committed safe scene suite and classify on its exit contract."""
    logs = Path(ctx["runDir"]) / "logs"
    env = dict(os.environ)
    env.update({"DX12_DRED": "1", "DX12_WORKSPACE": str(repo),
                "DX12_INSTANCE": factory_instance(repo)})
    template = repo / "factory" / "offline-launch.json"
    if template.exists():
        env["DX12_OFFLINE"] = "1"
        env["DX12_OFFLINE_TEMPLATE"] = str(template)

    template = repo / "factory" / "offline-launch.json"
    if template.exists():
        env["DX12_OFFLINE"] = "1"
        env["DX12_OFFLINE_TEMPLATE"] = str(template)

    res = run_process(
        [sys.executable, str(repo / "scripts" / "gfx-suite.py"), "--no-build"],
        repo, 1500,
        logs / "gfx_suite.stdout.log", logs / "gfx_suite.stderr.log", env=env)
    if res.get("timedOut"):
        return {"id": "gfx.suite", "name": "safe graphics scene suite",
                "status": "error", "detail": "gfx suite timed out", "data": res}
    tail = [line.strip() for line in (res.get("stdoutTail") or "").splitlines() if line.strip()]
    status = "pass" if res.get("exitCode") == 0 else "fail"
    return {"id": "gfx.suite", "name": "safe graphics scene suite",
            "status": status,
            "detail": (tail[-1][:300] if status == "pass"
                       else "; ".join(tail[-3:])[:300] or f"gfx suite exit {res.get('exitCode')}"),
            "data": {"exitCode": res.get("exitCode")}}


_CLIENT_WATCH_PROCS: dict[str, subprocess.Popen] = {}


def client_watch_verdict(summary) -> tuple[str, str, dict]:
    """Classify a client-watch summary: freeze/device-lost/runaway fail the run."""
    if not isinstance(summary, dict):
        return "warn", "client watcher summary missing (watch start failed?)", {}
    issues = []
    if summary.get("frozen"):
        issues.append(f"client froze ({summary.get('maxStallSec')}s without log/frame progress)")
    if summary.get("deviceLost"):
        issues.append("DEVICE LOST observed by the client watcher")
    if summary.get("runaway"):
        issues.append(f"runaway run duration {summary.get('durationSec')}s")
    mem = summary.get("maxWorkingSetMb") or 0
    limit = summary.get("memoryLimitMb") or 12288
    if mem and mem > limit:
        issues.append(f"working set {mem}MB > {limit}MB")
    data = {
        "samples": summary.get("samples"),
        "clientSeen": summary.get("clientSeen"),
        "frozen": summary.get("frozen"),
        "deviceLost": summary.get("deviceLost"),
        "runaway": summary.get("runaway"),
        "maxStallSec": summary.get("maxStallSec"),
        "maxWorkingSetMb": mem,
        "screenshots": summary.get("screenshots") or [],
        "reason": summary.get("reason"),
    }
    if issues:
        return "fail", "; ".join(issues), data
    if not summary.get("clientSeen"):
        return "warn", "client watcher saw no client (launch refused or exited instantly)", data
    return ("pass",
            f"client watcher: {summary.get('samples')} samples, max stall "
            f"{summary.get('maxStallSec')}s, {len(data['screenshots'])} screenshot(s), "
            "no freeze/device-lost/runaway", data)


def start_client_watch(repo: Path, ctx: dict) -> dict:
    """Start the client watchdog before a client step; stopped after the last one."""
    out = Path(ctx["runDir"]) / "watch"
    out.mkdir(parents=True, exist_ok=True)
    stop = out / "stop.flag"
    if stop.exists():
        stop.unlink()
    script = repo / "scripts" / "client-watch.ps1"
    if not script.exists():
        return {"id": "guard.client_watch_start", "name": "client watchdog",
                "status": "fail", "detail": "missing scripts/client-watch.ps1",
                "data": {}}
    cmd = [powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
           "-InstanceId", factory_instance(repo), "-RepoRoot", str(repo),
           "-OutDir", str(out), "-StopFile", str(stop),
           "-IntervalSec", "5", "-FreezeSec", "45", "-MaxMinutes", "45"]
    try:
        stdout = open(out / "watcher.stdout.log", "wb")
        stderr = open(out / "watcher.stderr.log", "wb")
        proc = subprocess.Popen(cmd, cwd=str(repo), stdin=subprocess.DEVNULL,
                                stdout=stdout, stderr=stderr, env=dict(os.environ))
    except OSError as exc:
        return {"id": "guard.client_watch_start", "name": "client watchdog",
                "status": "error", "detail": f"watcher spawn failed: {exc}", "data": {}}
    _CLIENT_WATCH_PROCS[str(ctx["runId"])] = proc
    (Path(ctx["runDir"]) / "watch.pid").write_text(str(proc.pid), encoding="utf-8")
    return {"id": "guard.client_watch_start", "name": "client watchdog",
            "status": "pass", "detail": f"watcher pid {proc.pid} started",
            "data": {"pid": proc.pid, "outDir": rel(repo, out)}}


def stop_client_watch(repo: Path, ctx: dict) -> dict:
    """Stop the watchdog, read its summary and gate freeze/device-lost/runaway."""
    out = Path(ctx["runDir"]) / "watch"
    stop = out / "stop.flag"
    out.mkdir(parents=True, exist_ok=True)
    stop.write_text("stop\n", encoding="utf-8")
    proc = _CLIENT_WATCH_PROCS.pop(str(ctx["runId"]), None)
    if proc is not None:
        try:
            proc.wait(timeout=45)
        except subprocess.TimeoutExpired:
            proc.kill()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
    summary = None
    summary_path = out / "watch.json"
    if summary_path.exists():
        try:
            summary = json.loads(summary_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            summary = None
    status, detail, data = client_watch_verdict(summary)
    return {"id": "guard.client_watch", "name": "client watchdog (freeze/crash/runaway)",
            "status": status, "detail": detail, "data": data}


def check_offline_launch(repo: Path) -> dict:
    """Static contract for the factory-owned offline launch lane."""
    check_id = "static.offline_launch"
    errors, rows = [], []
    client = repo / "scripts" / "factory-client.ps1"
    template = repo / "scripts" / "offline-template.ps1"
    requirements = {
        "factory-client": (client, ["DX12_OFFLINE", "offline-launch.ps1",
                                    "templatePath", "helper"]),
        "offline-template": (template, ["CommandLineToArgvW", "offline-launch/2",
                                        "stdin", "assetIndex", "FactoryBench"]),
        "offline-launcher": (repo / "scripts" / "offline-launch.ps1",
                             ["CreateProcessW", "PROC_THREAD_ATTRIBUTE_HANDLE_LIST",
                              "offline-stdin.txt"]),
    }
    for name, (path, markers) in requirements.items():
        if not path.exists():
            errors.append(f"missing {rel(repo, path)}")
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for marker in markers:
            found = marker in text
            rows.append({"file": rel(repo, path), "marker": marker, "found": found})
            if not found:
                errors.append(f"{rel(repo, path)}: missing offline marker {marker!r}")
    return {"id": check_id, "name": "factory-owned offline launch lane is wired",
            "status": "fail" if errors else "pass",
            "detail": ("offline lane: sanitized javaw template + dummy credentials; no account changes"
                       if not errors else "; ".join(errors[:5])),
            "data": {"rows": rows, "errors": errors}}


def run_world_template(repo: Path, action: str, world: str = "FrozenAB2") -> dict:
    """Invoke scripts/world-template.ps1 and return its WORLD-TEMPLATE payload."""
    script = repo / "scripts" / "world-template.ps1"
    if not script.exists():
        raise FactoryError(EXIT_REFUSED, f"missing {rel(repo, script)}")
    cmd = [powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
           "-Action", action, "-InstanceId", factory_instance(repo), "-RepoRoot", str(repo),
           "-WorldName", world]
    proc = subprocess.run(cmd, cwd=str(repo), capture_output=True, text=True,
                          timeout=600, errors="replace")
    payload = None
    for line in proc.stdout.splitlines():
        if line.startswith("WORLD-TEMPLATE: "):
            try:
                payload = json.loads(line[len("WORLD-TEMPLATE: "):])
            except json.JSONDecodeError:
                payload = None
    return {"ok": proc.returncode == 0 and payload is not None,
            "exitCode": proc.returncode, "result": payload,
            "stdout": proc.stdout[-8000:], "stderr": proc.stderr[-4000:]}


def install_world_template(repo: Path, ctx: dict) -> dict:
    """Reset the factory world from the committed benchmark template before launch."""
    if str(os.environ.get("DX12_SKIP_WORLD_INSTALL") or "") == "1":
        return {"id": "guard.world_install", "name": "benchmark world template installed",
                "status": "pass", "skipped": True,
                "detail": "world install skipped (DX12_SKIP_WORLD_INSTALL=1; fresh-world bootstrap)",
                "data": {}}
    res = run_world_template(repo, "install")
    if res["ok"]:
        data = res["result"] or {}
        return {"id": "guard.world_install", "name": "benchmark world template installed",
                "status": "pass",
                "detail": (f"world reset from template ({data.get('files')} files, "
                           f"{data.get('bytes')} bytes, sha {str(data.get('treeSha256'))[:12]})"),
                "data": data}
    detail = (res["stderr"] or res["stdout"] or f"exit {res['exitCode']}").strip().splitlines()
    return {"id": "guard.world_install", "name": "benchmark world template installed",
            "status": "fail",
            "detail": ("world template install failed: " + "; ".join(detail[-3:]))[:300],
            "data": res.get("result") or {}}


def cmd_world(args) -> int:
    repo = repo_from_args(args)
    if args.world_command == "snapshot":
        res = run_world_template(repo, "snapshot", args.world)
        if res["ok"]:
            data = res["result"] or {}
            summary = (f"snapshot {args.world}: {data.get('files')} files, {data.get('bytes')} bytes, "
                       f"tree {str(data.get('treeSha256'))[:16]}")
        else:
            summary = "world snapshot failed"
    elif args.world_command == "install":
        res = run_world_template(repo, "install", args.world)
        summary = "world installed from template" if res["ok"] else "world install failed"
    else:
        res = run_world_template(repo, "status", args.world)
        summary = ("world template OK" if res["ok"] else "world template missing/hash mismatch")
    emit(args, {"ok": res["ok"], "exitCode": res["exitCode"], "world": args.world,
                "result": res["result"], "stdout": res["stdout"], "stderr": res["stderr"],
                "summary": summary})
    return EXIT_OK if res["ok"] else (EXIT_REFUSED if res["exitCode"] == 2 else EXIT_FAIL)


def check_world_template(repo: Path) -> dict:
    """Static contract for the resettable benchmark-world template."""
    check_id = "static.world_template"
    errors, rows = [], []
    script = repo / "scripts" / "world-template.ps1"
    if not script.exists():
        errors.append(f"missing {rel(repo, script)}")
    else:
        text = script.read_text(encoding="utf-8", errors="replace")
        for marker in ("snapshot", "install", "status", "treeSha256", "bench-template",
                       "players"):
            found = marker in text
            rows.append({"file": rel(repo, script), "marker": marker, "found": found})
            if not found:
                errors.append(f"{rel(repo, script)}: missing {marker!r}")
    manifest = repo / "bench" / "worlds" / "FrozenAB2.manifest.json"
    if manifest.exists():
        try:
            data = json.loads(manifest.read_text(encoding="utf-8"))
            for key in ("schema", "treeSha256", "files", "bytes"):
                if key not in data:
                    errors.append(f"{rel(repo, manifest)}: missing {key!r}")
            rows.append({"file": rel(repo, manifest), "marker": "manifest",
                         "found": bool(data.get("treeSha256"))})
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"{rel(repo, manifest)}: invalid JSON ({exc})")
    return {"id": check_id, "name": "benchmark world template is resettable",
            "status": "fail" if errors else "pass",
            "detail": ("world template script/manifest verified (template files stay outside git)"
                       if not errors else "; ".join(errors[:5])),
            "data": {"rows": rows, "errors": errors}}


def check_spec_pins(repo: Path) -> dict:
    """The spec registry must agree with the repo pins and stay internally valid.

    This is the deterministic guard against agents citing a deprecated spec: if
    java-mod/gradle.properties moves and docs/specs/sources.json is not re-pinned,
    the unit tier goes red instead of the repo quietly documenting the wrong
    Minecraft/Fabric/Java version.
    """
    check_id = "static.spec_pins"
    errors, warns, rows = [], [], []
    files = {
        "sources": repo / "docs" / "specs" / "sources.json",
        "anchors": repo / "docs" / "specs" / "anchors.json",
        "guide": repo / "docs" / "SPECS.md",
        "tool": repo / "scripts" / "specs.py",
    }
    for name, path in files.items():
        exists = path.exists()
        rows.append({"file": rel(repo, path), "exists": exists})
        if not exists:
            errors.append(f"missing {rel(repo, path)}")
    required_sources = ["d3d12-spec", "learn-directx", "jls25", "jvms25", "jni25",
                        "fabric-docs", "fabric-meta", "minecraft-26-4-version"]
    required_oracles = ["windows-sdk-d3d12-headers", "jdk-javap", "loom-remapped-client-jar"]
    sources = {}
    if files["sources"].exists():
        try:
            sources = read_json(files["sources"], {})
        except Exception as exc:
            errors.append(f"{rel(repo, files['sources'])}: {exc}")
    ids: set[str] = set()
    if sources:
        if sources.get("schema") != "mc-redstone-dx12/specs/1":
            errors.append(f"unexpected sources schema {sources.get('schema')!r}")
        entries = sources.get("sources") or []
        ids = {str(row.get("id")) for row in entries if isinstance(row, dict)}
        missing = [sid for sid in required_sources if sid not in ids]
        if missing:
            errors.append("missing source ids: " + ", ".join(missing))
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            for key in ("id", "title", "authority", "useFor"):
                if not entry.get(key):
                    errors.append(f"source {entry.get('id')}: missing {key!r}")
        oracle_ids = {str(row.get("id")) for row in sources.get("oracles") or []}
        missing_oracles = [oid for oid in required_oracles if oid not in oracle_ids]
        if missing_oracles:
            errors.append("missing oracle ids: " + ", ".join(missing_oracles))
        pins = sources.get("repoPins") or {}
        gradle = _gradle_pins(repo)
        pin_rows = []
        for key in ("minecraft", "fabricLoader", "fabricApi"):
            match = str(pins.get(key)) == str(gradle.get(key))
            pin_rows.append({"pin": key, "registry": pins.get(key),
                             "gradle": gradle.get(key), "match": match})
            if not match:
                errors.append(f"registry {key}={pins.get(key)!r} != gradle.properties "
                              f"{key}={gradle.get(key)!r}; run `python scripts/specs.py index`")
        try:
            java_major = int(pins.get("javaMajor") or 0)
        except (TypeError, ValueError):
            java_major = 0
        if java_major != 25:
            errors.append(f"registry javaMajor={pins.get('javaMajor')!r} != 25")
        rows.append({"pins": pin_rows, "javaMajor": java_major})
        if sources.get("indexErrors"):
            warns.append(f"last specs index had {len(sources['indexErrors'])} source error(s)")
    if files["anchors"].exists():
        try:
            anchors = read_json(files["anchors"], {})
        except Exception as exc:
            anchors = {}
            errors.append(f"{rel(repo, files['anchors'])}: {exc}")
        if anchors:
            if anchors.get("schema") != "mc-redstone-dx12/specs-anchors/1":
                errors.append(f"unexpected anchors schema {anchors.get('schema')!r}")
            anchor_ids = set((anchors.get("sources") or {}).keys())
            unknown = sorted(anchor_ids - ids) if ids else []
            if unknown:
                errors.append("anchors index unknown source ids: " + ", ".join(unknown))
            docs = sum((row.get("documentCount") or 0)
                       for row in (anchors.get("sources") or {}).values())
            anchor_count = sum((row.get("anchorCount") or 0)
                               for row in (anchors.get("sources") or {}).values())
            if docs <= 0:
                errors.append("anchors index has no documents")
            rows.append({"indexedSources": len(anchor_ids), "documents": docs,
                         "anchors": anchor_count})
    status = "fail" if errors else ("warn" if warns else "pass")
    detail = ("; ".join(errors[:5]) if errors else
              ("; ".join(warns[:3]) if warns else
               "spec registry in sync with gradle pins; local oracles referenced"))
    return {"id": check_id, "name": "spec registry is pinned in sync with the repo",
            "status": status, "detail": detail,
            "data": {"rows": rows, "errors": errors, "warnings": warns}}


def _gradle_pins(repo: Path) -> dict:
    path = repo / "java-mod" / "gradle.properties"
    values = {}
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return {"minecraft": "", "fabricLoader": "", "fabricApi": ""}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        values[key.strip()] = value.strip()
    return {
        "minecraft": values.get("minecraft_version", ""),
        "fabricLoader": values.get("loader_version", ""),
        "fabricApi": values.get("fabric_api_version", ""),
    }


# ---------------------------------------------------------------------------
# W6 parity / native-quality static gates
# ---------------------------------------------------------------------------

W6_DEFAULTS = {
    "abiExports": 199,
    "abiJavaNatives": 197,
    "abiOrphans": 2,
    "evidenceMaxAgeDays": 30,
}


def _w6_contract(repo: Path) -> dict:
    """The ABI/freshness contract, overridable by factory/policy.json."""
    out = dict(W6_DEFAULTS)
    try:
        w6 = load_policy(repo).get("w6") or {}
    except Exception:
        return out
    for key in out:
        if key not in w6 or w6[key] is None:
            continue
        try:
            out[key] = int(w6[key])
        except (TypeError, ValueError):
            pass
    return out


def _load_python_tool(path: Path, name: str):
    """Import a repo tool by path so the gate consumes its canonical parser."""
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot import {path}")
    module = importlib.util.module_from_spec(spec)
    # dataclasses resolve annotations through sys.modules[cls.__module__].
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except Exception:
        sys.modules.pop(name, None)
        raise
    return module


def _parse_timestamp(value) -> datetime | None:
    text = str(value or "").strip()
    if not text:
        return None
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        try:
            parsed = datetime.strptime(text[:10], "%Y-%m-%d")
        except ValueError:
            return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed


def _freshness(value, max_days: int) -> tuple[bool, float | None, str]:
    parsed = _parse_timestamp(value)
    if parsed is None:
        return False, None, f"missing/invalid recordedAt {value!r}"
    age = (datetime.now(timezone.utc) - parsed).total_seconds() / 86400.0
    if age < -1.0:
        return False, age, f"recordedAt {value!r} is in the future"
    if age > max_days:
        return False, age, f"evidence is {age:.1f} days old (> {max_days})"
    return True, age, ""


def _png_size(path: Path) -> tuple[int, int] | None:
    try:
        data = path.read_bytes()[:24]
    except OSError:
        return None
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    return int.from_bytes(data[16:20], "big"), int.from_bytes(data[20:24], "big")


def _as_float(value) -> float | None:
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def check_abi_stub_audit(repo: Path) -> dict:
    """ABI v1 is still the drop-in contract: 199 exports, 0 unaccounted stubs."""
    check_id = "static.abi_stub_audit"
    contract = _w6_contract(repo)
    errors: list[str] = []
    paths = {
        "gen": repo / "renderer" / "tools" / "abi" / "gen_abi.py",
        "audit": repo / "renderer" / "tools" / "abi" / "stub_audit.py",
        "manifest": repo / "renderer" / "tools" / "abi" / "abi_manifest.json",
        "exports": repo / "renderer" / "tools" / "abi" / "data" / "cpp-exports.txt",
        "allow": repo / "renderer" / "tools" / "abi" / "intentional_stubs.txt",
        "java": repo / "java-mod" / "src" / "main" / "java" / "com" / "xgdt"
                / "dx12" / "dx12" / "Dx12Native.java",
        "rust_exports": repo / "renderer" / "crates" / "native" / "src" / "exports",
    }
    for label, path in paths.items():
        if not path.exists():
            errors.append(f"missing {rel(repo, path)} ({label})")
    if errors:
        return {"id": check_id, "name": "ABI v1 export/stub audit",
                "status": "fail", "detail": "; ".join(errors[:5]),
                "data": {"errors": errors}}
    try:
        gen = _load_python_tool(paths["gen"], "factory_w6_gen_abi")
        audit = _load_python_tool(paths["audit"], "factory_w6_stub_audit")
        java = gen.parse_java(paths["java"])
        java_exports, other_exports = gen.parse_all_exports(
            paths["exports"].read_text(encoding="utf-8")
        )
        manifest = gen.load_manifest(paths["manifest"])
        classes = manifest.get("declaration_classes") or [manifest.get("java_class")]
        prefixes = tuple(audit.jni_prefix_for_class(c) for c in classes if c)
        additions = gen.load_additions(manifest)
        methods = gen.build_methods(manifest, java, {}, java_exports, additions)
        rows = audit.audit(paths["rust_exports"], prefixes=prefixes)
    except SystemExit as exc:
        return {"id": check_id, "name": "ABI v1 export/stub audit",
                "status": "fail", "detail": f"ABI drift: {exc}",
                "data": {"errors": [str(exc)]}}
    except Exception as exc:
        return {"id": check_id, "name": "ABI v1 export/stub audit",
                "status": "fail", "detail": f"audit tool failed: {type(exc).__name__}: {exc}",
                "data": {"errors": [str(exc)]}}

    allow: dict[str, str] = {}
    for line in paths["allow"].read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, _, reason = line.partition("#")
        if name.strip():
            allow[name.strip()] = reason.strip()
    stubs = [(file_name, name) for file_name, name, status in rows if status == "STUB"]
    unregistered = [
        (file_name, name) for file_name, name, status in rows if status == "UNREGISTERED"
    ]
    stub_names = {name for _, name in stubs}
    unaccounted = [(file_name, name) for file_name, name in stubs if name not in allow]
    stale_allow = sorted(set(allow) - stub_names)
    orphans = [method for method in methods if method.java is None]
    # `java_exports` is the frozen v1 snapshot (199). A v2 addition is a real product export
    # implemented in Rust, so the total the audit/source must account for is frozen + additions.
    total_exports = len(java_exports) + len(additions)
    expected_rows = total_exports

    if total_exports != contract["abiExports"]:
        errors.append(
            f"expected {contract['abiExports']} Java_* exports "
            f"({len(java_exports)} frozen + {len(additions)} v2), found {total_exports}"
        )
    if len(java) != contract["abiJavaNatives"]:
        errors.append(f"expected {contract['abiJavaNatives']} Java natives, found {len(java)}")
    if len(orphans) != contract["abiOrphans"]:
        errors.append(f"expected {contract['abiOrphans']} orphan exports, found {len(orphans)}")
    if len(methods) != expected_rows:
        errors.append(f"manifest/method count {len(methods)} != export count {expected_rows}")
    if len(rows) != expected_rows:
        errors.append(f"stub audit saw {len(rows)} export bodies, expected {expected_rows}")
    if unregistered:
        errors.append(
            "exports under no registered JNI class prefix: "
            + ", ".join(name for _, name in unregistered[:8])
        )
    if unaccounted:
        errors.append("unaccounted stubs: " + ", ".join(name for _, name in unaccounted[:8]))
    if stale_allow:
        errors.append("intentional_stubs.txt lists non-stubs: " + ", ".join(stale_allow[:8]))

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        detail = (f"{total_exports} exports ({len(java)} Java + {len(orphans)} orphans; "
                  f"{len(additions)} v2 addition(s)), "
                  f"{len(rows) - len(stubs)} implemented, {len(stubs)} intentional stubs, "
                  "0 unaccounted")
    return {
        "id": check_id,
        "name": "ABI v1 export/stub audit",
        "status": status,
        "detail": detail,
        "data": {
            "exports": total_exports,
            "frozenExports": len(java_exports),
            "javaNatives": len(java),
            "orphans": len(orphans),
            "otherExports": len(other_exports),
            "implemented": len(rows) - len(stubs),
            "stubs": len(stubs),
            "intentional": len(stubs) - len(unaccounted),
            "unaccounted": [{"file": f, "export": n} for f, n in unaccounted],
            "unregistered": [{"file": f, "symbol": n} for f, n in unregistered],
            "additions": [addition["name"] for addition in additions],
            "staleAllowlist": stale_allow,
            "errors": errors,
        },
    }


ABI_CONTRACT_DEFAULTS = {
    "description": (
        "ABI v1 contract checked by static.abi_contract from the live gen_abi.py --check "
        "report. Counts are the frozen 197 declarations / 199 exports / 2 orphans and "
        "197 frozen C++ bridge descriptors with exactly one reviewed Java-wins exception."
    ),
    "exports": 199,
    "javaNatives": 197,
    "orphans": 2,
    "cppSigs": 197,
    "cppSigExceptions": ["dx12AsyncSendCommandsReady"],
    "additionsMode": "v1",
    "additions": [],
}


def _abi_contract(repo: Path) -> dict:
    """The ABI contract, overridable by factory/policy.json `abiContract`."""
    out = {
        key: (list(value) if isinstance(value, list) else value)
        for key, value in ABI_CONTRACT_DEFAULTS.items()
    }
    try:
        overrides = load_policy(repo).get("abiContract") or {}
    except Exception:
        return out
    if not isinstance(overrides, dict):
        return out
    for key in ("exports", "javaNatives", "orphans", "cppSigs"):
        if overrides.get(key) is None:
            continue
        try:
            out[key] = int(overrides[key])
        except (TypeError, ValueError):
            pass
    for key in ("cppSigExceptions", "additions"):
        if overrides.get(key) is not None:
            try:
                out[key] = [str(value) for value in overrides[key]]
            except TypeError:
                pass
    if overrides.get("additionsMode") is not None:
        out["additionsMode"] = str(overrides["additionsMode"])
    return out


def check_abi_contract(repo: Path) -> dict:
    """Run the canonical ABI gate and assert the v1 contract shape.

    This is the unit-tier sensor for the descriptor chain: the generator itself
    proves Java source -> descriptor snapshot -> Rust export shape -> frozen C++
    bridge types, and this check pins the counts, the single reviewed exception,
    zero unlisted/stale exceptions, and the additions mode.
    """
    check_id = "static.abi_contract"
    gen = repo / "renderer" / "tools" / "abi" / "gen_abi.py"
    if not gen.exists():
        return {"id": check_id, "name": "ABI v1 contract (descriptor chain)",
                "status": "fail", "detail": f"missing {rel(repo, gen)}",
                "data": {"errors": [f"missing {rel(repo, gen)}"]}}
    try:
        proc = subprocess.run(
            [sys.executable, str(gen), "--check", "--json"],
            cwd=repo,
            capture_output=True,
            text=True,
            timeout=180,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return {"id": check_id, "name": "ABI v1 contract (descriptor chain)",
                "status": "fail", "detail": f"gen_abi.py --check failed to run: {exc}",
                "data": {"errors": [str(exc)]}}
    if proc.returncode != 0:
        tail = (proc.stderr or proc.stdout or "").strip().splitlines()
        detail = tail[-1] if tail else f"exit {proc.returncode}"
        return {"id": check_id, "name": "ABI v1 contract (descriptor chain)",
                "status": "fail", "detail": f"gen_abi.py --check failed: {detail}",
                "data": {"errors": tail[-8:], "exit": proc.returncode}}
    try:
        report = json.loads(proc.stdout)
    except (TypeError, ValueError) as exc:
        return {"id": check_id, "name": "ABI v1 contract (descriptor chain)",
                "status": "fail", "detail": f"gen_abi.py --check emitted no JSON report: {exc}",
                "data": {"errors": [str(exc)]}}

    contract = _abi_contract(repo)
    errors: list[str] = []
    if report.get("javaNatives") != contract["javaNatives"]:
        errors.append(
            f"javaNatives={report.get('javaNatives')} != {contract['javaNatives']}"
        )
    if report.get("frozenExports") != contract["exports"]:
        errors.append(
            f"frozenExports={report.get('frozenExports')} != {contract['exports']}"
        )
    if report.get("orphans") != contract["orphans"]:
        errors.append(f"orphans={report.get('orphans')} != {contract['orphans']}")
    # W7 deleted the frozen C++ tree: the C++/Java type comparison can only run from a
    # `cpp-reference-2026-12-13` checkout, and the generator reports 0 comparisons when
    # it cannot run. 0 means "not executable here", never a smaller contract: the pinned
    # count is still required whenever bridge sources are present.
    cpp_present = (repo / "native" / "src").is_dir()
    if report.get("cppSigs") != contract["cppSigs"]:
        if not cpp_present and report.get("cppSigs") == 0:
            pass
        else:
            errors.append(f"cppSigs={report.get('cppSigs')} != {contract['cppSigs']}")
    exceptions = sorted(report.get("cppSigExceptions") or [])
    if exceptions != sorted(contract["cppSigExceptions"]):
        errors.append(
            f"cppSigExceptions={exceptions} != {sorted(contract['cppSigExceptions'])}"
        )
    if report.get("cppSigUnlisted") != 0:
        errors.append(f"cppSigUnlisted={report.get('cppSigUnlisted')} (expected 0)")
    if report.get("cppSigStale") != 0:
        errors.append(f"cppSigStale={report.get('cppSigStale')} (expected 0)")
    if report.get("unaccounted") != 0:
        errors.append(f"unaccounted={report.get('unaccounted')} (expected 0)")
    # Descriptor chain: every Java declaration is in the snapshot, and the
    # generator's source/snapshot/Rust/C++ comparison is fresh and merge-safe.
    if report.get("signatures") != report.get("javaNatives"):
        errors.append(
            f"descriptor signatures={report.get('signatures')} != "
            f"javaNatives={report.get('javaNatives')}"
        )
    if report.get("snapshot") != report.get("javaNatives"):
        errors.append(
            f"snapshot={report.get('snapshot')} != javaNatives={report.get('javaNatives')}"
        )
    if report.get("doc") != "fresh":
        errors.append(f"ABI doc is {report.get('doc')!r}, expected 'fresh'")
    if report.get("regen") != "safe":
        errors.append(f"regeneration is {report.get('regen')!r}, expected 'safe'")
    additions = sorted(report.get("additions") or [])
    if additions != sorted(contract["additions"]):
        errors.append(f"additions={additions} != {sorted(contract['additions'])}")
    if report.get("additionsMode") != contract["additionsMode"]:
        errors.append(
            f"additionsMode={report.get('additionsMode')!r} != "
            f"{contract['additionsMode']!r}"
        )

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        addition_count = len(additions)
        cpp_note = (
            ""
            if cpp_present
            else " (C++ bridge comparison skipped: native/ absent after W7; "
            "snapshot + manifest contract complete)"
        )
        total_exports = report["frozenExports"] + addition_count
        detail = (
            f"{total_exports} exports ({report['frozenExports']} frozen + "
            f"{addition_count} v2; {report['javaNatives']} Java + {report['orphans']} orphans); "
            f"cpp_sigs={report['cppSigs']} "
            f"exceptions={len(exceptions)} unlisted=0 stale=0; descriptors "
            f"{report['signatures']}/{report['snapshot']}; additions={addition_count} "
            f"mode={report['additionsMode']}; doc=fresh regen=safe{cpp_note}"
        )
    return {
        "id": check_id,
        "name": "ABI v1 contract (descriptor chain)",
        "status": status,
        "detail": detail,
        "data": {
            "errors": errors,
            "contract": {key: value for key, value in contract.items()
                         if key != "description"},
            "report": report,
        },
    }


def check_validation_log_policy(repo: Path) -> dict:
    """The validation sink may show only documented W2 debt: 0 errors, 820 only."""
    check_id = "static.validation_log_policy"
    errors: list[str] = []
    policy_path = repo / "renderer" / "tools" / "validation" / "policy.json"
    evidence_path = repo / "renderer" / "tools" / "validation" / "evidence.json"
    tool_path = repo / "renderer" / "tools" / "validation" / "audit_log.py"
    for path in (policy_path, evidence_path, tool_path):
        if not path.exists():
            errors.append(f"missing {rel(repo, path)}")
    if errors:
        return {"id": check_id, "name": "validation log policy",
                "status": "fail", "detail": "; ".join(errors),
                "data": {"errors": errors}}
    try:
        policy = read_json(policy_path)
        evidence = read_json(evidence_path)
    except Exception as exc:
        return {"id": check_id, "name": "validation log policy",
                "status": "fail", "detail": f"invalid policy/evidence JSON: {exc}",
                "data": {"errors": [str(exc)]}}

    if policy.get("schema") != "factory/validation-policy/1":
        errors.append(f"unexpected policy schema {policy.get('schema')!r}")
    if policy.get("failOnError") is not True:
        errors.append("policy must fail on validation errors")
    if policy.get("failOnCorruption") is not True:
        errors.append("policy must fail on validation corruption")
    allowed = {str(k): v for k, v in (policy.get("allowedWarnings") or {}).items()}
    if "820" not in allowed:
        errors.append("policy does not document warning id 820")
    elif isinstance(allowed["820"], dict):
        doc = allowed["820"].get("doc")
        if not doc:
            errors.append("820 policy entry has no doc link")
        elif not (repo / doc).exists():
            errors.append(f"820 policy doc is missing: {doc}")
        if not allowed["820"].get("disposition"):
            errors.append("820 policy entry has no disposition")
    zero_classes = {str(x) for x in (policy.get("zeroClassIds") or [])}
    missing_zero = sorted({"527", "538", "654"} - zero_classes)
    if missing_zero:
        errors.append("policy zeroClassIds missing: " + ", ".join(missing_zero))

    if evidence.get("schema") != "factory/validation-evidence/1":
        errors.append(f"unexpected evidence schema {evidence.get('schema')!r}")
    if evidence.get("classification") != "pass":
        errors.append(f"evidence classification is {evidence.get('classification')!r}")
    if evidence.get("violations"):
        errors.append("evidence recorded violations")
    if int(evidence.get("errors") or 0) != 0:
        errors.append(f"evidence errors={evidence.get('errors')}")
    if int(evidence.get("corruption") or 0) != 0:
        errors.append(f"evidence corruption={evidence.get('corruption')}")
    sessions = evidence.get("sessions") or []
    if not sessions:
        errors.append("evidence has no sessions")
    for session in sessions:
        index = session.get("session")
        if not session.get("complete"):
            errors.append(f"session {index} is incomplete")
        if int(session.get("error") or 0) or int(session.get("corruption") or 0):
            errors.append(f"session {index} has errors/corruption")
        for ident in (session.get("warnings") or {}):
            if str(ident) not in allowed:
                errors.append(f"session {index} has undocumented warning id={ident}")
    warnings = {str(k): int(v) for k, v in (evidence.get("warnings") or {}).items()}
    if "820" not in warnings:
        errors.append("evidence does not document a warning-820 class")
    unknown_warnings = sorted(set(warnings) - set(allowed))
    if unknown_warnings:
        errors.append("evidence has undocumented warning ids: " + ", ".join(unknown_warnings))
    sha = str(evidence.get("sourceLogSha256") or "")
    if len(sha) != 64 or any(ch not in "0123456789abcdef" for ch in sha.lower()):
        errors.append("evidence sourceLogSha256 is not a sha256")
    max_days = int(policy.get("maxEvidenceAgeDays") or _w6_contract(repo)["evidenceMaxAgeDays"])
    fresh, age, reason = _freshness(
        evidence.get("sourceLogMtime") or evidence.get("recordedAt"), max_days
    )
    if not fresh:
        errors.append(reason)

    # If the machine-local sink log is still present, re-audit it and compare.
    reaudited = False
    source_log = evidence.get("sourceLog")
    if source_log:
        log_path = Path(source_log)
        if not log_path.is_absolute():
            log_path = repo / log_path
        if log_path.is_file():
            try:
                tool = _load_python_tool(tool_path, "factory_w6_validation_audit")
                raw = log_path.read_bytes()
                if hashlib.sha256(raw).hexdigest() != sha:
                    errors.append("present sink log sha256 differs from evidence")
                if int(evidence.get("sourceLogBytes") or 0) != len(raw):
                    errors.append("present sink log size differs from evidence")
                result = tool.classify_text(
                    log_path.read_text(encoding="utf-8", errors="replace"), policy
                )
                reaudited = True
                if result.get("classification") != "pass":
                    errors.append("present sink log fails the policy on re-audit")
                if int(result.get("errors") or 0) != int(evidence.get("errors") or 0):
                    errors.append("present sink log error count differs from evidence")
                if {str(k): int(v) for k, v in (result.get("warnings") or {}).items()} != warnings:
                    errors.append("present sink log warning ids differ from evidence")
            except Exception as exc:
                errors.append(f"re-audit of {source_log} failed: {exc}")

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        detail = (f"0 errors / 0 corruption; warnings 820 x{warnings.get('820', 0)} "
                  f"documented W2 debt; evidence {age:.1f}d old"
                  + ("; local sink re-audited" if reaudited else ""))
    return {
        "id": check_id,
        "name": "validation log policy",
        "status": status,
        "detail": detail,
        "data": {
            "errors": errors,
            "errorsCount": int(evidence.get("errors") or 0),
            "corruption": int(evidence.get("corruption") or 0),
            "warnings": warnings,
            "ageDays": round(age, 2) if age is not None else None,
            "reaudited": reaudited,
            "sourceLog": evidence.get("sourceLog"),
        },
    }


def check_parity_evidence(repo: Path) -> dict:
    """W6 parity is gated on fresh, checksummed captures and the documented metrics."""
    check_id = "static.parity_evidence"
    errors: list[str] = []
    evidence_path = repo / "renderer" / "tools" / "parity" / "evidence.json"
    tool_path = repo / "renderer" / "tools" / "parity_compare.py"
    doc_path = repo / "renderer" / "docs" / "PARITY.md"
    for path in (evidence_path, tool_path, doc_path):
        if not path.exists():
            errors.append(f"missing {rel(repo, path)}")
    if errors:
        return {"id": check_id, "name": "W6 parity evidence is fresh and gated",
                "status": "fail", "detail": "; ".join(errors),
                "data": {"errors": errors}}
    try:
        data = read_json(evidence_path)
    except Exception as exc:
        return {"id": check_id, "name": "W6 parity evidence is fresh and gated",
                "status": "fail", "detail": f"invalid evidence JSON: {exc}",
                "data": {"errors": [str(exc)]}}
    if data.get("schema") != "factory/parity-evidence/1":
        errors.append(f"unexpected evidence schema {data.get('schema')!r}")
    static_gate = data.get("staticGate") or {}
    expected_min = _as_float(static_gate.get("minWallPsnr"))
    expected_max = _as_float(static_gate.get("maxWallMae"))
    if expected_min is None or expected_max is None:
        errors.append("staticGate is missing minWallPsnr/maxWallMae")

    tool_text = tool_path.read_text(encoding="utf-8")
    try:
        compile(tool_text, str(tool_path), "exec")
    except SyntaxError as exc:
        errors.append(f"parity_compare.py does not compile: {exc}")
    min_match = re.search(r'"--min-wall-psnr".*?default=([0-9.]+)', tool_text, re.S)
    max_match = re.search(r'"--max-wall-mae".*?default=([0-9.]+)', tool_text, re.S)
    if expected_min is not None:
        if not min_match or abs(float(min_match.group(1)) - expected_min) > 1e-9:
            errors.append("evidence staticGate.minWallPsnr != parity_compare.py default")
    if expected_max is not None:
        if not max_match or abs(float(max_match.group(1)) - expected_max) > 1e-9:
            errors.append("evidence staticGate.maxWallMae != parity_compare.py default")

    doc_text = doc_path.read_text(encoding="utf-8")
    for token in ("50 dB", "--min-wall-psnr 49", "parity-static.json"):
        if token not in doc_text:
            errors.append(f"PARITY.md is missing gate documentation token {token!r}")
    for scenario in ("bench/scenarios/parity-static.json",
                     "bench/scenarios/parity-dynamic.json",
                     "bench/scenarios/parity-dynamic-frozen.json",
                     "bench/scenarios/parity-dynamic-long.json"):
        if not (repo / scenario).is_file():
            errors.append(f"missing parity scenario {scenario}")

    records = {str(row.get("id")): row for row in (data.get("records") or [])
               if isinstance(row, dict)}
    max_days = int(data.get("maxAgeDays") or _w6_contract(repo)["evidenceMaxAgeDays"])
    required = ("static-wall", "allon-wall", "allon-hdrfg")
    rows = []
    newest_age: float | None = None
    for record_id in required:
        record = records.get(record_id)
        if not record:
            errors.append(f"missing parity record {record_id}")
            continue
        if not record.get("gated"):
            errors.append(f"{record_id}: record is not gated")
            continue
        min_psnr = _as_float(record.get("minWallPsnr"))
        max_mae = _as_float(record.get("maxWallMae"))
        wall_psnr = _as_float(record.get("wallPsnr"))
        wall_mae = _as_float(record.get("wallMae"))
        whole_pct = _as_float(record.get("wholePctGt005"))
        if min_psnr is None or wall_psnr is None:
            errors.append(f"{record_id}: missing numeric wall PSNR")
            continue
        if max_mae is not None and wall_mae is None:
            errors.append(f"{record_id}: has maxWallMae but no wallMae")
        computed = wall_psnr >= min_psnr and (max_mae is None or
                                             (wall_mae is not None and wall_mae <= max_mae))
        if record.get("pass") is not True or not computed:
            errors.append(
                f"{record_id}: gate is {'pass' if computed else 'fail'} "
                f"(wall {wall_psnr:.2f} dB, min {min_psnr:.2f}; "
                f"MAE {wall_mae if wall_mae is not None else 'n/a'}, max {max_mae})"
            )
        if whole_pct is not None and whole_pct > 1.0:
            errors.append(f"{record_id}: {whole_pct:.2f}% pixels differ by >0.05 (max 1.0%)")
        fresh, age, reason = _freshness(record.get("recordedAt"), max_days)
        if not fresh:
            errors.append(f"{record_id}: {reason}")
        elif age is not None and (newest_age is None or age < newest_age):
            newest_age = age
        captures = record.get("evidence") or []
        if not captures:
            errors.append(f"{record_id}: no capture evidence")
        for capture in captures:
            path = repo / str(capture)
            size = _png_size(path) if path.is_file() else None
            if not size:
                errors.append(f"{record_id}: missing/invalid PNG {capture}")
            elif size[0] < 1280 or size[1] < 720:
                errors.append(f"{record_id}: capture {capture} is {size[0]}x{size[1]}")
        rows.append({
            "id": record_id, "wallPsnr": wall_psnr, "minWallPsnr": min_psnr,
            "wallMae": wall_mae, "maxWallMae": max_mae, "pass": computed,
            "recordedAt": record.get("recordedAt"), "evidence": captures,
        })

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        detail = ("; ".join(f"{row['id']} {row['wallPsnr']:.2f} dB"
                            for row in rows)
                  + f"; {len(rows)}/{len(required)} static gates pass; "
                  f"newest {newest_age:.1f}d old")
    return {
        "id": check_id,
        "name": "W6 parity evidence is fresh and gated",
        "status": status,
        "detail": detail,
        "data": {"errors": errors, "records": rows,
                 "required": list(required), "maxAgeDays": max_days},
    }


def check_lod_floor(repo: Path) -> dict:
    """LOD is live but its perf residual must stay above the regression floor."""
    check_id = "static.lod_floor"
    errors: list[str] = []
    path = repo / "renderer" / "tools" / "status" / "features.json"
    status_doc = repo / "docs" / "STATUS.md"
    for candidate in (path, status_doc):
        if not candidate.exists():
            errors.append(f"missing {rel(repo, candidate)}")
    if errors:
        return {"id": check_id, "name": "LOD regression floor",
                "status": "fail", "detail": "; ".join(errors),
                "data": {"errors": errors}}
    try:
        data = read_json(path)
        features = {str(row.get("id")): row for row in (data.get("features") or [])
                    if isinstance(row, dict)}
    except Exception as exc:
        return {"id": check_id, "name": "LOD regression floor",
                "status": "fail", "detail": f"invalid feature status: {exc}",
                "data": {"errors": [str(exc)]}}
    lod = features.get("lod")
    if not lod:
        errors.append("feature status has no lod row")
        floor = {}
    else:
        floor = lod.get("floor") or {}
        if lod.get("status") != "live":
            errors.append(f"lod status is {lod.get('status')!r}, expected 'live'")
    min_fps = _as_float(floor.get("minFps"))
    min_ratio = _as_float(floor.get("minOracleRatio"))
    measured = _as_float(floor.get("measuredFps"))
    oracle = _as_float(floor.get("oracleFps"))
    if min_fps is None or min_ratio is None or measured is None or oracle is None:
        errors.append("lod floor is missing minFps/minOracleRatio/measuredFps/oracleFps")
        ratio = None
    else:
        ratio = measured / oracle if oracle > 0 else None
        if oracle <= 0:
            errors.append("lod floor oracleFps must be positive")
        if measured < min_fps:
            errors.append(f"LOD measured {measured:.1f} fps < floor {min_fps:.1f} fps")
        if ratio is None or ratio < min_ratio:
            errors.append(
                f"LOD measured {measured:.1f} fps / oracle {oracle:.1f} fps "
                f"= {ratio if ratio is not None else 'n/a'} < floor {min_ratio:.2f}"
            )
    max_days = int(data.get("maxAgeDays") or _w6_contract(repo)["evidenceMaxAgeDays"])
    fresh, age, reason = _freshness(
        floor.get("recordedAt") or data.get("recordedAt"), max_days
    )
    if not fresh:
        errors.append(reason)
    if "LOD performance target is **not met**" not in status_doc.read_text(encoding="utf-8"):
        errors.append("STATUS.md no longer documents the LOD perf residual")
    evidence = lod.get("evidence") if lod else None
    if evidence and not (repo / str(evidence)).exists():
        errors.append(f"lod evidence is missing: {evidence}")

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        detail = (f"LOD floor {min_fps:.1f} fps / {min_ratio:.2f}x oracle held: "
                  f"{measured:.1f} fps = {ratio:.2f}x of {oracle:.1f}; "
                  f"evidence {age:.1f}d old; optimization target still open")
    return {
        "id": check_id,
        "name": "LOD regression floor",
        "status": status,
        "detail": detail,
        "data": {"errors": errors, "minFps": min_fps, "minOracleRatio": min_ratio,
                 "measuredFps": measured, "oracleFps": oracle,
                 "oracleRatio": round(ratio, 3) if ratio is not None else None,
                 "ageDays": round(age, 2) if age is not None else None},
    }


def check_feature_status(repo: Path) -> dict:
    """Every shipped feature is live/opt-in, evidenced, and corroborated by STATUS.md."""
    check_id = "static.feature_status"
    errors: list[str] = []
    path = repo / "renderer" / "tools" / "status" / "features.json"
    status_doc = repo / "docs" / "STATUS.md"
    for candidate in (path, status_doc):
        if not candidate.exists():
            errors.append(f"missing {rel(repo, candidate)}")
    if errors:
        return {"id": check_id, "name": "W6 feature status matrix",
                "status": "fail", "detail": "; ".join(errors),
                "data": {"errors": errors}}
    try:
        data = read_json(path)
    except Exception as exc:
        return {"id": check_id, "name": "W6 feature status matrix",
                "status": "fail", "detail": f"invalid feature status: {exc}",
                "data": {"errors": [str(exc)]}}
    if data.get("schema") != "factory/feature-status/1":
        errors.append(f"unexpected schema {data.get('schema')!r}")
    allowed = {str(x) for x in (data.get("allowedStatuses") or
                                ["live", "opt-in", "experimental", "residual", "disabled"])}
    rows = [row for row in (data.get("features") or []) if isinstance(row, dict)]
    by_id: dict[str, dict] = {}
    for row in rows:
        feature_id = str(row.get("id") or "")
        if not feature_id:
            errors.append("feature row has no id")
            continue
        if feature_id in by_id:
            errors.append(f"duplicate feature id {feature_id}")
        by_id[feature_id] = row
        for key in ("label", "status", "config", "evidence"):
            if not row.get(key):
                errors.append(f"{feature_id}: missing {key}")
        if row.get("status") not in allowed:
            errors.append(f"{feature_id}: invalid status {row.get('status')!r}")
        evidence = row.get("evidence")
        if evidence and not (repo / str(evidence)).is_file():
            errors.append(f"{feature_id}: evidence missing: {evidence}")
    shipped = [str(x) for x in (data.get("shippedProfile") or [])]
    if not shipped:
        errors.append("shippedProfile is empty")
    for feature_id in shipped:
        row = by_id.get(feature_id)
        if not row:
            errors.append(f"shipped feature {feature_id} has no status row")
        elif row.get("status") not in ("live", "opt-in"):
            errors.append(f"shipped feature {feature_id} is {row.get('status')!r}")
    status_text = status_doc.read_text(encoding="utf-8")
    for claim in data.get("docClaims") or []:
        if str(claim) not in status_text:
            errors.append(f"STATUS.md does not corroborate claim {claim!r}")
    max_days = int(data.get("maxAgeDays") or _w6_contract(repo)["evidenceMaxAgeDays"])
    fresh, age, reason = _freshness(data.get("recordedAt"), max_days)
    if not fresh:
        errors.append(reason)

    status = "fail" if errors else "pass"
    if errors:
        detail = "; ".join(errors[:5])
    else:
        live = sum(1 for row in rows if row.get("status") == "live")
        detail = (f"{len(rows)} features ({live} live, {len(shipped)} shipped); "
                  f"{len(data.get('docClaims') or [])} STATUS claims corroborated; "
                  f"evidence {age:.1f}d old")
    return {
        "id": check_id,
        "name": "W6 feature status matrix",
        "status": status,
        "detail": detail,
        "data": {"errors": errors, "features": len(rows),
                 "shipped": len(shipped), "ageDays": round(age, 2) if age is not None else None},
    }


def static_checks(repo: Path) -> list[dict]:
    checks = []
    for fn in (check_shader_sources, check_scenarios, check_scripts, check_factory_state,
               check_context_budget, check_factory_instance, check_client_kill_scope,
               check_sensors, check_gpu_probes, check_gfx_scenes, check_offline_launch,
               check_world_template, check_spec_pins, check_abi_stub_audit,
               check_abi_contract,
               check_release_hygiene,
               check_validation_log_policy, check_parity_evidence,
               check_lod_floor, check_feature_status):
        try:
            checks.append(fn(repo))
        except Exception as exc:
            checks.append({"id": fn.__name__, "name": fn.__name__, "status": "error",
                           "detail": str(exc)})
    return checks


# ---------------------------------------------------------------------------
# run executor
# ---------------------------------------------------------------------------

def runs_dir(repo: Path) -> Path:
    d = repo / "factory" / "runs"
    d.mkdir(parents=True, exist_ok=True)
    return d


def run_dir(repo: Path, run_id: str) -> Path:
    return runs_dir(repo) / run_id


def load_run(repo: Path, run_id: str) -> dict:
    path = run_dir(repo, run_id) / "run.json"
    if not path.exists():
        raise FactoryError(EXIT_REFUSED, f"run not found: {run_id}")
    return read_json(path)


def save_run(repo: Path, run_id: str, run: dict) -> None:
    run["updatedAt"] = now_ts()
    atomic_write_json(run_dir(repo, run_id) / "run.json", run)


def classify_renderer_tests(res: dict) -> tuple[str, str]:
    """Classify `scripts/test-renderer.ps1` (CPU-only `cargo test --workspace`)."""
    if res.get("timedOut"):
        return "error", "timeout"
    out = res.get("stdoutTail", "") + "\n" + res.get("stderrTail", "")
    if "cargo test exit: 0" in out and "test result: FAILED" not in out:
        return "pass", "cargo test --workspace green"
    fails = [line.strip() for line in out.splitlines()
             if line.strip().startswith(("FAILED", "error[", "error:"))][:4]
    return "fail", "; ".join(fails) or f"cargo test exit {res.get('exitCode')}"


def classify_check(res: dict) -> tuple[str, str]:
    if res.get("timedOut"):
        return "error", "timeout"
    out = res.get("stdoutTail", "")
    if "CHECK RESULT: PASS" in out and res.get("exitCode") == 0:
        return "pass", "CHECK RESULT: PASS"
    fails = [line.strip() for line in out.splitlines() if line.strip().startswith("FAIL:")]
    if fails:
        return "fail", "; ".join(fails[:6])
    return "fail", f"check.ps1 exit {res.get('exitCode')}"


def classify_bench(res: dict) -> tuple[str, str]:
    """Classify a direct `bench.ps1` soak run (not wrapped by check.ps1)."""
    if res.get("timedOut"):
        return "error", "timeout"
    out = res.get("stdoutTail", "")
    if "BENCH RESULT: PASS" in out and res.get("exitCode") == 0:
        return "pass", "BENCH RESULT: PASS"
    fails = [line.strip() for line in out.splitlines()
             if "BENCH RESULT: FAIL" in line or line.strip().startswith("FAIL:")]
    return "fail", "; ".join(fails[:4]) or f"bench exit {res.get('exitCode')}"


def classify_build(res: dict) -> tuple[str, str]:
    """Classify a build/deploy/suite script that only promises exit-code 0."""
    if res.get("timedOut"):
        return "error", "timeout"
    if res.get("exitCode") == 0:
        return "pass", "exit 0"
    lines = [line.strip() for line in ((res.get("stderrTail") or "")
                                       + (res.get("stdoutTail") or "")).splitlines() if line.strip()]
    return "fail", ("; ".join(lines[-2:])[:300] or f"exit {res.get('exitCode')}")


# ---------------------------------------------------------------------------
# Rust GPU probe runner (factory shader/gpu tiers)
# ---------------------------------------------------------------------------

def gpu_probes_for_set(repo: Path, mode: str) -> list[dict]:
    data = load_gpu_probes(repo)
    probes = [p for p in (data.get("probes") or []) if isinstance(p, dict)]
    if mode == "gpu":
        return probes
    if mode == "shader":
        return [p for p in probes if "shader" in (p.get("sets") or [])]
    raise FactoryError(EXIT_REFUSED, f"unknown GPU probe set: {mode!r}")


def _first_existing_file(paths) -> str | None:
    for path in paths:
        if not path:
            continue
        candidate = Path(path)
        if candidate.is_file():
            return str(candidate)
    return None


def _windows_kits_dxc() -> list[str]:
    out = []
    for variable in ("ProgramFiles", "ProgramFiles(x86)"):
        root = os.environ.get(variable)
        if not root:
            continue
        bin_dir = Path(root) / "Windows Kits" / "10" / "bin"
        if not bin_dir.is_dir():
            continue
        try:
            versions = sorted((p for p in bin_dir.iterdir() if p.is_dir()),
                              key=lambda p: p.name, reverse=True)
        except OSError:
            continue
        for version in versions:
            out.append(str(version / "x64" / "dxc.exe"))
    return out


def _ffx_dir(repo: Path) -> tuple[str | None, list[str]]:
    candidates = []
    env_dir = os.environ.get("DX12_FSR4_DLL_DIR")
    if env_dir:
        candidates.append(env_dir)
    try:
        candidates.append(str(instance_dir(repo, factory_instance(repo))
                              / ".minecraft" / "dx12mod"))
    except Exception:
        pass
    candidates.append(str(repo / "renderer" / "out"))
    best_missing: list[str] | None = None
    for raw in candidates:
        directory = Path(raw)
        if not directory.is_dir():
            continue
        missing = [name for name in FFX_REQUIRED_DLLS
                   if not (directory / name).is_file()]
        if not missing:
            return str(directory.resolve()), []
        if best_missing is None:
            best_missing = missing
    return None, best_missing if best_missing is not None else list(FFX_REQUIRED_DLLS)


def gpu_environment(repo: Path) -> dict:
    """Resolve the tools a Rust GPU probe needs, without touching the GPU."""
    repo = repo.resolve()
    dxc_candidates = []
    if os.environ.get("DX12_DXC_EXE"):
        dxc_candidates.append(os.environ["DX12_DXC_EXE"])
    if os.environ.get("DX12_DXC_DIR"):
        dxc_candidates.append(str(Path(os.environ["DX12_DXC_DIR"]) / "dxc.exe"))
    dxc_candidates += [
        str(repo / "tools" / "dxc" / "bin" / "x64" / "dxc.exe"),
        str(repo.parent / "tools" / "dxc" / "bin" / "x64" / "dxc.exe"),
        str(repo.parent.parent / "tools" / "dxc" / "bin" / "x64" / "dxc.exe"),
    ]
    dxc_candidates += _windows_kits_dxc()
    dxc_exe = _first_existing_file(dxc_candidates) or shutil.which("dxc.exe")
    dxc_dir = None
    if dxc_exe:
        beside = Path(dxc_exe).parent
        if (beside / "dxcompiler.dll").is_file():
            dxc_dir = str(beside)
    if not dxc_dir:
        dll_candidates = []
        if os.environ.get("DX12_DXC_DIR"):
            dll_candidates.append(Path(os.environ["DX12_DXC_DIR"]) / "dxcompiler.dll")
        if dxc_exe:
            dll_candidates.append(Path(dxc_exe).parent / "dxcompiler.dll")
        for path in dxc_candidates:
            dll_candidates.append(Path(path).parent / "dxcompiler.dll")
        found_dll = _first_existing_file(dll_candidates)
        if found_dll:
            dxc_dir = str(Path(found_dll).parent)
    ffx, ffx_missing = _ffx_dir(repo)
    system_root = Path(os.environ.get("SystemRoot", r"C:\Windows"))
    debug_layer = (system_root / "System32" / "d3d12sdklayers.dll").is_file()
    cargo = shutil.which("cargo.exe") or shutil.which("cargo")
    pass_env = {}
    if dxc_exe:
        pass_env["DX12_DXC_EXE"] = dxc_exe
    if dxc_dir:
        pass_env["DX12_DXC_DIR"] = dxc_dir
    if ffx:
        pass_env["DX12_FSR4_DLL_DIR"] = ffx
    return {
        "cargo": cargo,
        "dxcExe": dxc_exe,
        "dxcDir": dxc_dir,
        "dxcAvailable": bool(dxc_exe or dxc_dir),
        "ffxDir": ffx,
        "ffxMissing": ffx_missing,
        "debugLayer": debug_layer,
        "passEnv": pass_env,
    }


def gpu_probe_command(repo: Path, probe: dict) -> list[str]:
    command = [
        powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass",
        "-File", str(repo / "scripts" / "gpu-probes.ps1"),
        "-Action", "probe", "-RepoRoot", str(repo),
        "-Package", str(probe["package"]), "-TestName", str(probe["test"]),
    ]
    target = str(probe.get("target") or "")
    if target.startswith("test:"):
        command += ["-TestTarget", target.split(":", 1)[1]]
    return command


def _gpu_validation_evidence(repo: Path, workspace: Path) -> dict:
    """Classify one probe's validation sink with the committed W6 policy."""
    log_path = workspace / "dll-diag-validation.log"
    policy_path = repo / "renderer" / "tools" / "validation" / "policy.json"
    tool_path = repo / "renderer" / "tools" / "validation" / "audit_log.py"
    if not log_path.is_file():
        return {"status": "missing", "sessions": 0, "errors": 0, "corruption": 0,
                "warnings": {}, "violations": [f"validation sink missing: {log_path}"]}
    try:
        policy = read_json(policy_path)
        tool = _load_python_tool(tool_path, "factory_gpu_probe_validation")
        result = tool.classify_text(log_path.read_text(encoding="utf-8", errors="replace"),
                                    policy)
    except Exception as exc:
        return {"status": "error", "sessions": 0, "errors": 0, "corruption": 0,
                "warnings": {}, "violations": [f"validation sink unreadable: {exc}"]}
    return {
        "status": result.get("classification", "error"),
        "sessions": int(result.get("sessionCount") or 0),
        "errors": int(result.get("errors") or 0),
        "corruption": int(result.get("corruption") or 0),
        "warnings": result.get("warnings") or {},
        "violations": result.get("violations") or [],
    }


def _gpu_dred_evidence(workspace: Path) -> dict:
    log_path = workspace / "dll-diag.log"
    if not log_path.is_file():
        return {"status": "missing", "armed": False, "deviceLost": [],
                "detail": f"diagnostic sink missing: {log_path}"}
    text = log_path.read_text(encoding="utf-8", errors="replace")
    armed = "[dx12-dred] DRED enabled" in text
    unavailable = "DRED unavailable" in text
    device_lost = [line.strip() for line in text.splitlines()
                   if "[dx12-device] DEVICE LOST" in line][:4]
    return {"status": "armed" if armed and not unavailable and not device_lost else "fail",
            "armed": armed, "unavailable": unavailable, "deviceLost": device_lost,
            "detail": ("DRED armed; no device-lost line" if armed and not unavailable
                       and not device_lost else
                       ("DRED unavailable" if unavailable else
                        ("device lost" if device_lost else "no DRED armed evidence")))}


def classify_gpu_probe(res: dict, probe: dict, repo: Path,
                       workspace: Path) -> tuple[str, str, dict]:
    """Classify one probe: cargo result + validation sink + DRED evidence."""
    probe_id = str(probe.get("id"))
    timeout = int(probe.get("timeoutSec") or GPU_PROBE_DEFAULT_TIMEOUT)
    out = (res.get("stdoutTail") or "") + "\n" + (res.get("stderrTail") or "")
    if res.get("timedOut"):
        return ("error", f"timeout after {timeout}s; process tree killed", {})
    build_errors = [line.strip() for line in out.splitlines()
                    if "error: could not compile" in line or re.search(r"error\[E\d+\]", line)]
    if build_errors:
        return ("fail", "cargo build failed: " + "; ".join(build_errors[:3]), {})
    passed_line = re.search(r"test result: ok\. 1 passed; 0 failed", out)
    if res.get("exitCode") != 0:
        failures = [line.strip() for line in out.splitlines()
                    if re.search(r"panicked at|assertion|test result: FAILED|"
                                 r"FAILED", line)][:4]
        return ("fail", ("; ".join(failures) if failures
                         else f"cargo test exit {res.get('exitCode')}")[:400], {})
    if not passed_line:
        tail = [line.strip() for line in out.splitlines() if line.strip()][-3:]
        return ("fail", ("cargo test did not report '1 passed; 0 failed': "
                         + " / ".join(tail))[:400], {})

    validation = _gpu_validation_evidence(repo, workspace)
    if validation["status"] != "pass":
        first = (validation.get("violations") or ["validation evidence unavailable"])[0]
        return ("fail", f"validation: {first}"[:400],
                {"probe": probe_id, "validation": validation})
    dred = _gpu_dred_evidence(workspace)
    if dred["status"] != "armed":
        return ("fail", f"DRED: {dred['detail']}"[:400],
                {"probe": probe_id, "validation": validation, "dred": dred["status"]})
    data = {
        "probe": probe_id,
        "package": probe.get("package"),
        "test": probe.get("test"),
        "workspace": rel(repo, workspace),
        "validation": validation,
        "dred": "armed",
    }
    warnings = validation.get("warnings") or {}
    detail = (f"1 passed; validation sessions={validation['sessions']} "
              f"errors={validation['errors']} warnings={warnings or '{}'}; DRED armed")
    return "pass", detail, data


def _gpu_skip_reason(probe: dict, environment: dict) -> str:
    if not environment.get("debugLayer"):
        return ("skipped: D3D12 debug layer unavailable "
                "(install the Graphics Tools capability); validation cannot be captured")
    requires = probe.get("requires") or []
    if "fsr4" in requires and not environment.get("ffxDir"):
        missing = environment.get("ffxMissing") or FFX_REQUIRED_DLLS
        return ("skipped: signed AMD FidelityFX DLLs not found (set DX12_FSR4_DLL_DIR, "
                "deploy to the factory instance, or stage renderer/out); missing: "
                + ", ".join(missing))
    if "dxc" in requires and not environment.get("dxcAvailable"):
        return ("skipped: dxc.exe/dxcompiler.dll not found (set DX12_DXC_EXE or "
                "DX12_DXC_DIR); RT probes need the shader compiler")
    return ""


def _gpu_probe_env(environment: dict, workspace: Path) -> dict:
    env = dict(os.environ)
    env.update({str(k): str(v) for k, v in (environment.get("passEnv") or {}).items()})
    env.update({
        "DX12_DEBUG_LAYER": "1",
        "DX12_DRED": "1",
        "DX12_WORKSPACE": str(workspace),
        "CARGO_TERM_COLOR": "never",
    })
    return env


def make_gpu_build_step(mode: str):
    """Build all Rust test binaries once, under the lease, before any probe."""
    def step(repo: Path, ctx: dict) -> dict:
        manifest = load_gpu_probes(repo)
        probes = gpu_probes_for_set(repo, mode)
        environment = gpu_environment(repo)
        root = Path(ctx["runDir"]) / "gpu-probes"
        root.mkdir(parents=True, exist_ok=True)
        build_timeout = int((manifest.get("build") or {}).get("timeoutSec")
                            or GPU_PROBE_MAX_TIMEOUT)
        atomic_write_json(root / "environment.json", {
            "schema": "factory/gpu-probe-env/1",
            "mode": mode,
            "probes": [p.get("id") for p in probes],
            "environment": environment,
            "buildTimeoutSec": build_timeout,
        })
        if not environment.get("cargo"):
            return {"id": "gpu.build", "name": "build Rust GPU probe binaries",
                    "status": "error",
                    "detail": "cargo.exe not found; install Rust 1.100.0",
                    "data": {"environment": environment}}
        if not environment.get("debugLayer"):
            return {"id": "gpu.build", "name": "build Rust GPU probe binaries",
                    "status": "error",
                    "detail": ("D3D12 debug layer unavailable (d3d12sdklayers.dll missing); "
                               "install the Windows Graphics Tools capability"),
                    "data": {"environment": environment}}
        logs = Path(ctx["runDir"]) / "logs"
        cmd = [powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass",
               "-File", str(repo / "scripts" / "gpu-probes.ps1"),
               "-Action", "build", "-RepoRoot", str(repo)]
        res = run_process(cmd, repo, build_timeout,
                          logs / "gpu_build.stdout.log",
                          logs / "gpu_build.stderr.log",
                          env=_gpu_probe_env(environment, root))
        if res.get("timedOut"):
            status, detail = "error", f"build timeout after {build_timeout}s"
        elif res.get("exitCode") != 0:
            lines = [line.strip() for line in
                     ((res.get("stderrTail") or "") + (res.get("stdoutTail") or "")).splitlines()
                     if line.strip()]
            status, detail = "fail", ("; ".join(lines[-3:])[:400]
                                      or f"build exit {res.get('exitCode')}")
        elif "GPU-PROBES BUILD: PASS" not in (res.get("stdoutTail") or ""):
            status, detail = "fail", "build did not print GPU-PROBES BUILD: PASS"
        else:
            status, detail = "pass", f"{len(probes)} probe binary target(s) built"
        return {"id": "gpu.build", "name": "build Rust GPU probe binaries",
                "status": status, "detail": detail,
                "exitCode": res.get("exitCode"), "timedOut": res.get("timedOut"),
                "stdoutPath": res.get("stdoutPath"), "stderrPath": res.get("stderrPath"),
                "data": {"mode": mode, "probes": len(probes),
                         "environment": {k: environment.get(k) for k in
                                         ("cargo", "dxcExe", "dxcDir", "ffxDir",
                                          "debugLayer")}}}
    return step


def make_gpu_probe_step(repo: Path, probe: dict):
    """Run one `#[ignore]` probe in its own cargo process and workspace."""
    def step(repo: Path, ctx: dict) -> dict:
        step_id = f"gpu.probe.{probe['id']}"
        env_path = Path(ctx["runDir"]) / "gpu-probes" / "environment.json"
        try:
            env_data = read_json(env_path)
        except Exception as exc:
            return {"id": step_id, "name": str(probe["id"]), "status": "error",
                    "detail": f"probe environment missing: {exc}"}
        environment = env_data.get("environment") or {}
        skip = _gpu_skip_reason(probe, environment)
        if skip:
            return {"id": step_id, "name": str(probe["id"]), "status": "skipped",
                    "detail": skip,
                    "data": {"probe": probe["id"], "requires": probe.get("requires") or []}}
        workspace = Path(ctx["runDir"]) / "gpu-probes" / str(probe["id"])
        workspace.mkdir(parents=True, exist_ok=True)
        for name in ("dll-diag.log", "dll-diag-validation.log"):
            (workspace / name).unlink(missing_ok=True)
        timeout = int(probe.get("timeoutSec") or GPU_PROBE_DEFAULT_TIMEOUT)
        logs = Path(ctx["runDir"]) / "logs"
        res = run_process(gpu_probe_command(repo, probe), repo, timeout,
                          logs / f"gpu_probe_{probe['id']}.stdout.log",
                          logs / f"gpu_probe_{probe['id']}.stderr.log",
                          env=_gpu_probe_env(environment, workspace))
        status, detail, data = classify_gpu_probe(res, probe, repo, workspace)
        return {"id": step_id, "name": str(probe["id"]), "status": status,
                "detail": detail, "durationSec": res.get("durationSec"),
                "exitCode": res.get("exitCode"), "timedOut": res.get("timedOut"),
                "stdoutPath": res.get("stdoutPath"), "stderrPath": res.get("stderrPath"),
                "data": data}
    return step


def make_gpu_evidence_step(mode: str):
    """Coverage/aggregate gate after all probes: every expected probe ran, one passed."""
    def step(repo: Path, ctx: dict) -> dict:
        run = load_run(repo, ctx["runId"])
        expected = [p["id"] for p in gpu_probes_for_set(repo, mode)]
        by_id = {s.get("id"): s for s in run.get("steps", [])}
        passed, skipped, failed, missing = [], [], [], []
        sessions = errors = corruption = dred_armed = 0
        warnings: dict[str, int] = {}
        for probe_id in expected:
            result = by_id.get(f"gpu.probe.{probe_id}")
            if result is None:
                missing.append(probe_id)
                continue
            status = result.get("status")
            if status == "pass":
                passed.append(probe_id)
                data = result.get("data") or {}
                validation = data.get("validation") or {}
                sessions += int(validation.get("sessions") or 0)
                errors += int(validation.get("errors") or 0)
                corruption += int(validation.get("corruption") or 0)
                for key, value in (validation.get("warnings") or {}).items():
                    warnings[str(key)] = warnings.get(str(key), 0) + int(value)
                if data.get("dred") == "armed":
                    dred_armed += 1
            elif status == "skipped":
                skipped.append({"id": probe_id, "reason": result.get("detail")})
            else:
                failed.append({"id": probe_id, "detail": result.get("detail")})
        if missing:
            status = "fail"
            detail = "probe step missing from the run: " + ", ".join(missing[:6])
        elif failed:
            status = "fail"
            detail = (f"{len(failed)}/{len(expected)} probe(s) failed: "
                      + "; ".join(f"{x['id']}: {x['detail']}" for x in failed[:4]))
        elif not passed:
            status = "fail"
            detail = (f"no GPU probe passed ({len(skipped)} skipped); "
                      "the tier has no execution evidence")
        else:
            status = "pass"
            detail = (f"{len(passed)}/{len(expected)} probe(s) passed, {len(skipped)} skipped; "
                      f"validation sessions={sessions} errors={errors} corruption={corruption} "
                      f"warnings={warnings or '{}'}; DRED armed={dred_armed}/{len(passed)}")
        return {"id": "gpu.evidence", "name": "Rust GPU probe coverage/evidence",
                "status": status, "detail": detail,
                "data": {"mode": mode, "expected": len(expected), "passed": passed,
                         "skipped": skipped, "failed": failed, "missing": missing,
                         "validation": {"sessions": sessions, "errors": errors,
                                        "corruption": corruption, "warnings": warnings},
                         "dredArmed": dred_armed}}
    return step


def _opt_report(repo: Path) -> dict | None:
    path = repo / "bench" / "opt-report.json"
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def run_opt_ab(repo: Path, ctx: dict) -> dict:
    """Run the safe NRC A/B matrix on the factory instance and analyze it."""
    logs = Path(ctx["runDir"]) / "logs"
    env = dict(os.environ)
    env.update({"DX12_DRED": "1", "DX12_WORKSPACE": str(repo),
                "DX12_INSTANCE": factory_instance(repo)})
    tag = "opt-nrc"
    res = run_process(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
         "-File", str(repo / "scripts" / "bench.ps1"),
         "-Mode", "matrix", "-Scenarios", str(repo / "bench" / "scenarios" / "opt-nrc-ab.json"),
         "-Tag", tag, "-PidScoped", "-NoBuild", "-NoReport",
         "-InstanceId", factory_instance(repo), "-MaxFps", "120"],
        repo, 900, logs / "opt_nrc.stdout.log", logs / "opt_nrc.stderr.log", env=env)
    jsonl = repo / "bench" / f"matrix-{tag}.jsonl"
    if res.get("timedOut"):
        return {"id": "opt.ab", "status": "error", "detail": "NRC A/B timed out", "data": res}
    if res.get("exitCode") != 0 or not jsonl.exists():
        tail = (res.get("stdoutTail") or "").strip().splitlines()
        return {"id": "opt.ab", "status": "fail",
                "detail": (tail[-1][:300] if tail else f"NRC A/B failed (exit {res.get('exitCode')})"),
                "data": res}
    out = repo / "bench" / "opt-report.json"
    ana = run_process([sys.executable, str(repo / "scripts" / "opt-ab.py"),
                       "--nrc-jsonl", str(jsonl), "--out", str(out)],
                      repo, 120, logs / "opt_analyze.stdout.log",
                      logs / "opt_analyze.stderr.log", env=env)
    report = _opt_report(repo)
    if report is None:
        return {"id": "opt.ab", "status": "error", "detail": "analyzer produced no report"}
    nrc = report.get("nrc") or {}
    return {"id": "opt.ab", "status": "pass" if nrc else "fail",
            "detail": f"NRC A/B analyzed ({nrc.get('status', 'missing')})",
            "data": {"analyzerExit": ana.get("exitCode"), "report": report}}


def check_opt_nrc_sky(repo: Path, ctx: dict) -> dict:
    report = _opt_report(repo) or {}
    sky = (report.get("nrc") or {}).get("sky") or {}
    delta = sky.get("delta")
    ok = isinstance(delta, float) and delta <= 1e-3
    return {"id": "opt.nrc.sky.identity", "name": "NRC-on sky matches NRC-off",
            "status": "pass" if ok else "fail",
            "detail": f"sky mean delta={delta} (bound 1e-3)",
            "data": sky}


def check_opt_nrc_veil(repo: Path, ctx: dict) -> dict:
    report = _opt_report(repo) or {}
    veil = (report.get("nrc") or {}).get("veil") or {}
    bounds = {"dc": 0.005, "ac": 0.005, "coverage": 0.05, "p99": 0.02}
    vals = {k: veil.get(k) for k in bounds}
    ok = all(isinstance(vals[k], (int, float)) and abs(vals[k]) <= bounds[k] for k in bounds)
    return {"id": "opt.nrc.veil.metric", "name": "NRC veil stays below research bounds",
            "status": "pass" if ok else "fail",
            "detail": "; ".join(f"{k}={vals[k]}<={bounds[k]}" for k in bounds),
            "data": {"values": vals, "bounds": bounds}}


def offline_client_env(repo: Path, factory: str) -> dict:
    """Factory client environment: always use the offline replay lane.

    There is no online/Prism fallback: factory evaluation never needs an account,
    and a missing template is a refusal (provision one with `client template`).
    Clean checkouts may set DX12_OFFLINE_TEMPLATE to the machine-local template.
    """
    env = {"DX12_INSTANCE": factory, "DX12_WORKSPACE": str(repo), "DX12_DRED": "1"}
    template = os.environ.get("DX12_OFFLINE_TEMPLATE") or str(repo / "factory" / "offline-launch.json")
    env["DX12_OFFLINE"] = "1"
    env["DX12_OFFLINE_TEMPLATE"] = str(template)
    return env


def build_steps(repo: Path, tier: str, include_gpu: bool) -> list[dict]:
    ps = powershell_exe()

    def ps_step(sid, script, args, timeout, classify, report_only=False, env=None, retries=0):
        return {"kind": "ps", "id": sid, "script": script, "args": args,
                "timeout": timeout, "classify": classify, "reportOnly": report_only,
                "exe": ps, "env": env or {}, "retries": int(retries)}

    def static_steps(tier_prefix: bool = False):
        out = []
        for sid, fn in (("static.shader_sources", check_shader_sources),
                        ("static.scenario_schema", check_scenarios),
                        ("static.scripts_present", check_scripts),
                        ("static.factory_state", check_factory_state),
                        ("static.context_budget", check_context_budget),
                        ("static.factory_instance", check_factory_instance),
                        ("static.client_kill_scope", check_client_kill_scope),
                        ("static.sensors", check_sensors),
                        ("static.gpu_probes", check_gpu_probes),
                        ("static.gfx_scenes", check_gfx_scenes),
                        ("static.offline_launch", check_offline_launch),
                        ("static.world_template", check_world_template),
                        ("static.spec_pins", check_spec_pins),
                        ("static.abi_stub_audit", check_abi_stub_audit),
                        ("static.abi_contract", check_abi_contract),
                        ("static.release_hygiene", check_release_hygiene),
                        ("static.validation_log_policy", check_validation_log_policy),
                        ("static.parity_evidence", check_parity_evidence),
                        ("static.lod_floor", check_lod_floor),
                        ("static.feature_status", check_feature_status)):
            out.append({"kind": "py", "id": sid, "fn": fn})
        return out

    def gpu_steps(mode: str) -> list[dict]:
        """Build once, then one isolated cargo-test process per Rust GPU probe."""
        out = [{"kind": "py", "id": "gpu.build", "fn": make_gpu_build_step(mode)}]
        for probe in gpu_probes_for_set(repo, mode):
            probe_id = str(probe["id"])
            out.append({"kind": "py", "id": f"gpu.probe.{probe_id}",
                        "fn": make_gpu_probe_step(repo, probe),
                        "skipIfPriorFail": ["gpu.build"]})
        out.append({"kind": "py", "id": "gpu.evidence",
                    "fn": make_gpu_evidence_step(mode),
                    "skipIfPriorFail": ["gpu.build"]})
        return out

    def client_steps(tier_name: str, fast: bool, timeout: int, soak: bool = False) -> list[dict]:
        factory = factory_instance(repo)
        state = "factory/runs/{RUN}/client-state.json"
        args = ["-Fast"] if fast else []
        args += ["-Tag", f"factory-{tier_name}-{'-'.join([]) or ''}{{RUN}}".replace("--", "-"),
                 "-InstanceId", factory, "-PidScoped", "-ClientStateFile", state]
        # DRED must be armed before device creation (the Rust device layer reads
        # DX12_DRED at CreateDevice), otherwise a removal leaves no breadcrumbs and
        # CASE-0003's runtime.dred.breadcrumbs gate can never be satisfied.
        env = offline_client_env(repo, factory)
        steps = [
            {"kind": "py", "id": "runtime.channels_start",
             "fn": record_runtime_channels_start},
            {"kind": "py", "id": "guard.world_install", "fn": install_world_template},
            {"kind": "py", "id": "guard.client_watch_start",
             "fn": start_client_watch},
            {"kind": "py", "id": "guard.save_before",
             "fn": make_save_guard_before("guard.save_before")},
            ps_step(f"{tier_name}.check", "scripts/check.ps1", args, timeout,
                    classify_check, env=env, retries=1),
        ]
        if soak:
            # CASE-0003 acceptance is "0 removals across a core gate + 10-minute
            # soak"; s5-soak.json is the committed 80-row soak matrix.
            soak_args = ["-Mode", "matrix",
                         "-Scenarios", str(repo / "bench" / "scenarios" / "case-0003-soak.json"),
                         "-Tag", "factory-soak-{RUN}", "-NoBuild", "-RepoRoot", str(repo),
                         "-InstanceId", factory, "-PidScoped",
                         "-ClientStateFile", "factory/runs/{RUN}/client-state-soak.json",
                         "-TimeoutSec", "2400"]
            soak_step = ps_step(f"{tier_name}.soak", "scripts/bench.ps1", soak_args,
                                2700, classify_bench, env=env)
            soak_step["skipIfPriorFail"] = [f"{tier_name}.check"]
            steps.append(soak_step)
        steps.extend([
            {"kind": "py", "id": "guard.client_watch", "fn": stop_client_watch},
            {"kind": "py", "id": "guard.device_hung", "fn": check_device_hung},
            {"kind": "py", "id": "runtime.device_removed",
             "fn": check_runtime_device_removed},
            {"kind": "py", "id": "runtime.dred.breadcrumbs", "fn": check_runtime_dred},
            {"kind": "py", "id": "guard.save_after",
             "fn": make_save_guard_after("guard.save_after")},
        ])
        return steps

    steps: list[dict] = []
    if tier in ("unit", "shader"):
        if tier == "unit":
            steps.extend([
                ps_step("unit.renderer_tests", "scripts/test-renderer.ps1",
                        ["-RepoRoot", str(repo)], 600, classify_renderer_tests),
                {"kind": "py", "id": "unit.abi_contract", "fn": check_abi_contract},
                {"kind": "py", "id": "unit.controller_selftest", "fn": check_controller_selftest},
            ])
            steps.extend(static_steps())
        if tier == "shader":
            # The shader tier carries the same static contracts as the other
            # tiers so a sensor case can be accepted from its own report, plus the
            # CPU shader-catalog suite and the Rust GPU probes (see below).
            steps.extend(static_steps())
        if tier == "shader":
            # The shader tier carries the same static contracts as the other
            # tiers so a sensor case can be accepted from its own report, plus the
            # CPU shader-catalog suite and the shader-set Rust GPU probes.
            steps.extend(static_steps())
            steps.append(ps_step("shader.renderer_catalog", "scripts/test-renderer.ps1",
                                 ["-RepoRoot", str(repo), "-Package", "redstone-shaders"],
                                 300, classify_renderer_tests))
        if tier == "shader" or include_gpu:
            # W7 deleted the C++ dx12host/PIX/sun-cone sensor scripts with the frozen
            # tree. The Rust #[ignore] probes from factory/gpu-probes.json are the
            # replacement GPU lane: `scripts/gpu-probes.ps1` builds the test binaries
            # once and runs one probe per cargo-test process under the GPU lease.
            steps.extend(gpu_steps("shader"))
        return steps
    if tier == "gpu":
        # Complete offscreen Rust GPU-probe suite: no Minecraft, no client
        # instance, no deploy; the run_exec GPU lease is the only shared resource.
        steps.extend(static_steps())
        steps.extend(gpu_steps("gpu"))
        return steps
    if tier == "integration":
        # Deterministic proof bundle for the integration lane itself: static
        # contracts, refusal paths, then one smoke-tier client run guarded by a
        # user-save fingerprint before/after.
        steps.extend(static_steps())
        steps.append({"kind": "py", "id": "integration.user_hold_refusal",
                      "fn": check_user_hold_refusal})
        steps.append({"kind": "py", "id": "integration.pid_scoped_refusal",
                      "fn": check_pid_scoped_refusal})
        steps.extend(client_steps("integration", True, 2400))
        return steps
    if tier == "gfx":
        # Safe, self-contained graphics benchmark: static scene contract -> build
        # renderer/java -> deploy -> run scripts/gfx-suite.py -> gate the suite's
        # safety/mask checks and the run-wide device-removal/DRED checks.
        steps.extend(static_steps())
        factory = factory_instance(repo)
        env = offline_client_env(repo, factory)
        steps.append(ps_step("gfx.build_renderer", "scripts/build-renderer.ps1",
                             ["-RepoRoot", str(repo)], 900, classify_build))
        steps.append(ps_step("gfx.deploy", "scripts/deploy-dx12-26.4.ps1",
                             ["-NoLaunch", "-RepoRoot", str(repo), "-InstanceId", factory],
                             900, classify_build, env=env))
        steps.append({"kind": "py", "id": "runtime.channels_start",
                      "fn": record_runtime_channels_start})
        steps.append({"kind": "py", "id": "guard.world_install", "fn": install_world_template})
        steps.append({"kind": "py", "id": "guard.client_watch_start",
                      "fn": start_client_watch})
        steps.append({"kind": "py", "id": "guard.save_before",
                      "fn": make_save_guard_before("guard.save_before")})
        steps.append({"kind": "py", "id": "gfx.suite", "fn": run_gfx_suite})
        steps.append({"kind": "py", "id": "guard.client_watch", "fn": stop_client_watch})
        steps.append({"kind": "py", "id": "guard.device_hung", "fn": check_device_hung})
        steps.append({"kind": "py", "id": "runtime.device_removed",
                      "fn": check_runtime_device_removed})
        steps.append({"kind": "py", "id": "runtime.dred.breadcrumbs", "fn": check_runtime_dred})
        steps.append({"kind": "py", "id": "gfx.safety", "fn": check_gfx_safety})
        steps.append({"kind": "py", "id": "gfx.masks", "fn": check_gfx_masks})
        steps.append({"kind": "py", "id": "guard.save_after",
                      "fn": make_save_guard_after("guard.save_after")})
        return steps
    if tier == "opt":
        # Opt-lane measurement: build/deploy, run the safe NRC A/B matrix on the
        # factory instance under the watchdog, analyze it with the accepted
        # research-backed bounds, then gate opt.nrc.* checks.
        steps.extend(static_steps())
        factory = factory_instance(repo)
        env = offline_client_env(repo, factory)
        steps.append(ps_step("opt.build_renderer", "scripts/build-renderer.ps1",
                             ["-RepoRoot", str(repo)], 900, classify_build))
        steps.append(ps_step("opt.deploy", "scripts/deploy-dx12-26.4.ps1",
                             ["-NoLaunch", "-RepoRoot", str(repo), "-InstanceId", factory],
                             900, classify_build, env=env))
        steps.append({"kind": "py", "id": "runtime.channels_start",
                      "fn": record_runtime_channels_start})
        steps.append({"kind": "py", "id": "guard.world_install", "fn": install_world_template})
        steps.append({"kind": "py", "id": "guard.client_watch_start",
                      "fn": start_client_watch})
        steps.append({"kind": "py", "id": "guard.save_before",
                      "fn": make_save_guard_before("guard.save_before")})
        steps.append({"kind": "py", "id": "opt.ab", "fn": run_opt_ab})
        steps.append({"kind": "py", "id": "guard.client_watch", "fn": stop_client_watch})
        steps.append({"kind": "py", "id": "guard.device_hung", "fn": check_device_hung})
        steps.append({"kind": "py", "id": "runtime.device_removed",
                      "fn": check_runtime_device_removed})
        steps.append({"kind": "py", "id": "runtime.dred.breadcrumbs", "fn": check_runtime_dred})
        steps.append({"kind": "py", "id": "opt.nrc.sky.identity", "fn": check_opt_nrc_sky})
        steps.append({"kind": "py", "id": "opt.nrc.veil.metric", "fn": check_opt_nrc_veil})
        steps.append({"kind": "py", "id": "guard.save_after",
                      "fn": make_save_guard_after("guard.save_after")})
        return steps
    if tier == "smoke":
        return client_steps("smoke", True, 1800)
    if tier in ("core", "full"):
        return client_steps(tier, False, 3600, soak=(tier == "core"))
    raise FactoryError(EXIT_REFUSED, f"unknown tier: {tier}")


def preflight_client(repo: Path) -> dict:
    hold = hold_view(repo)
    if hold.get("held"):
        return {"ok": False, "reason": "user hold is set", "hold": hold}
    pids = process_pids({"javaw.exe", "prismlauncher.exe"})
    if pids:
        return {"ok": False, "reason": "a client/launcher is already running", "pids": pids}
    return {"ok": True}


def write_report(repo: Path, run: dict) -> dict:
    run_id = run["runId"]
    rdir = run_dir(repo, run_id)
    checks = run.get("steps", [])
    gate = [c for c in checks if c.get("status") in ("fail", "error", "refused") and not c.get("reportOnly")]
    report_only = [c for c in checks if c.get("status") in ("fail", "error", "refused") and c.get("reportOnly")]
    verdict = "pass" if not gate else "fail"
    report = {
        "schema": "factory/eval/1",
        "factoryVersion": VERSION,
        "runId": run_id,
        "tier": run.get("tier"),
        "caseId": run.get("caseId"),
        "verdict": verdict,
        "startedAt": run.get("startedAt"),
        "finishedAt": now_ts(),
        "durationSec": run.get("durationSec"),
        "provenance": {"git": git_provenance(repo), "python": sys.version.split()[0],
                        "platform": platform.platform(), "host": platform.node()},
        "checks": checks,
        "gateFailures": [c.get("id") for c in gate],
        "reportOnlyFailures": [c.get("id") for c in report_only],
        "artifacts": [rel(repo, p) for p in sorted(rdir.rglob("*")) if p.is_file()][:200],
        "reportPath": rel(repo, rdir / "report.json"),
        "logPath": rel(repo, rdir / "runner.log"),
    }
    atomic_write_json(rdir / "report.json", report)
    lines = [
        f"# factory report - {run_id}",
        "",
        f"- tier: `{run.get('tier')}`",
        f"- case: `{run.get('caseId') or '-'}`",
        f"- verdict: **{verdict}**",
        f"- started: {report['startedAt']}",
        f"- finished: {report['finishedAt']}",
        f"- git: {report['provenance']['git'].get('branch')} @ {str(report['provenance']['git'].get('head'))[:12]} (dirty {report['provenance']['git'].get('dirty')})",
        "",
        "| check | status | duration | detail |",
        "|---|---|---|---|",
    ]
    for c in checks:
        detail = str(c.get("detail") or "").replace("|", "/").replace("\n", " ")[:200]
        lines.append(f"| `{c.get('id')}` | {c.get('status')} | {c.get('durationSec', 0)}s | {detail} |")
    if report["gateFailures"]:
        lines += ["", "## Gate failures", ""] + [f"- `{x}`" for x in report["gateFailures"]]
    if report["reportOnlyFailures"]:
        lines += ["", "## Report-only failures", ""] + [f"- `{x}`" for x in report["reportOnlyFailures"]]
    lines += ["", f"Artifacts: `{rel(repo, rdir)}`", ""]
    atomic_write_text(rdir / "report.md", "\n".join(lines))
    return report


def run_exec(args) -> int:
    repo = repo_from_args(args)
    run_id = args.run_id
    run = load_run(repo, run_id)
    rdir = run_dir(repo, run_id)
    lock = threading.Lock()
    stop = threading.Event()
    lease_holder = {"lease": None, "kind": None}

    def save():
        with lock:
            save_run(repo, run_id, run)

    def heartbeat():
        while not stop.wait(5.0):
            with lock:
                run["heartbeat"] = epoch()
                try:
                    save_run(repo, run_id, run)
                except Exception:
                    pass
            # A GPU probe run can outlive a short lease. The heartbeat is the
            # liveness proof other worktrees read, so renew it with the run.
            held = lease_holder.get("lease")
            if held:
                try:
                    renew_lease(repo, lease_holder["kind"], held["leaseId"])
                except Exception:
                    pass

    hb = threading.Thread(target=heartbeat, daemon=True)
    hb.start()
    lease = None
    lease_kind = None
    try:
        run["status"] = "running"
        run["startedAt"] = now_ts()
        run["heartbeat"] = epoch()
        run["pid"] = os.getpid()
        save()
        tier = run["tier"]
        include_gpu = bool(run.get("includeGpu"))
        needs_client = tier in ("smoke", "core", "full", "integration", "gfx")
        needs_gpu = tier in ("shader", "gpu") or include_gpu or needs_client
        if needs_gpu:
            hold = hold_view(repo)
            if hold.get("held"):
                run["status"] = "refused"
                run["error"] = "user hold is set: " + str(hold.get("reason"))
                run.setdefault("steps", []).append({
                    "id": "preflight", "name": "client precondition", "status": "refused",
                    "detail": run["error"], "durationSec": 0.0, "reportOnly": False,
                })
                run["finishedAt"] = now_ts()
                write_report(repo, run)
                save()
                return EXIT_REFUSED
            pids = process_pids({"javaw.exe", "prismlauncher.exe"})
            if pids:
                run["status"] = "refused"
                run["error"] = f"client/launcher already running (pids {pids}); refusing to kill it"
                run.setdefault("steps", []).append({
                    "id": "preflight", "name": "client precondition", "status": "refused",
                    "detail": run["error"], "durationSec": 0.0, "reportOnly": False,
                })
                run["finishedAt"] = now_ts()
                write_report(repo, run)
                save()
                return EXIT_REFUSED
            lease_kind = "client" if needs_client else "gpu"
            if needs_client:
                fdir = instance_dir(repo, factory_instance(repo))
                if not (fdir / ".minecraft").is_dir():
                    run["status"] = "refused"
                    run["error"] = (f"dedicated factory instance {factory_instance(repo)!r} is not provisioned "
                                    f"at {fdir}; run `python factory/cli.py instance provision --json`")
                    run.setdefault("steps", []).append({
                        "id": "preflight", "name": "factory instance precondition", "status": "refused",
                        "detail": run["error"], "durationSec": 0.0, "reportOnly": False,
                    })
                    run["finishedAt"] = now_ts()
                    write_report(repo, run)
                    save()
                    return EXIT_REFUSED
            lease = acquire_lease(repo, lease_kind, f"factory:{run_id}", 7200,
                                  note=f"tier={tier} run={run_id}")
            lease_holder["lease"] = lease
            lease_holder["kind"] = lease_kind
            run["lease"] = {"kind": lease_kind, "leaseId": lease["leaseId"]}
            save()
        run_ctx = {"runId": run_id, "runDir": rdir, "tier": tier}
        steps = build_steps(repo, tier, include_gpu)
        for step in steps:
            sid = step["id"]
            run["currentStep"] = sid
            save()
            # If the gate step already failed, do not burn the soak duration: the
            # report is already a fail, and a 13-minute client session on a failing
            # gate only delays the fix loop.
            skip_ids = step.get("skipIfPriorFail") or []
            failed_ids = {s.get("id") for s in run.get("steps", [])
                          if s.get("status") in ("fail", "error", "refused")}
            blocked = [sid2 for sid2 in skip_ids if sid2 in failed_ids]
            if blocked:
                run["steps"].append({
                    "id": sid, "name": sid, "status": "skipped",
                    "detail": f"skipped: prerequisite failed ({', '.join(blocked)})",
                    "durationSec": 0.0, "reportOnly": False, "skipped": True,
                })
                save()
                continue
            started = time.monotonic()
            attempts = 1 + int(step.get("retries") or 0)
            attempt_logs = []
            result = None
            for attempt in range(attempts):
                attempt_started = time.monotonic()
                if step["kind"] == "py":
                    try:
                        fn = step["fn"]
                        param_count = len(inspect.signature(fn).parameters)
                        result = fn(repo, run_ctx) if param_count >= 2 else fn(repo)
                        result.setdefault("id", sid)
                        result.setdefault("name", sid)
                        result.setdefault("durationSec", round(time.monotonic() - attempt_started, 2))
                        result.setdefault("reportOnly", False)
                    except Exception as exc:
                        result = {"id": sid, "name": sid, "status": "error", "detail": str(exc),
                                  "durationSec": round(time.monotonic() - attempt_started, 2),
                                  "reportOnly": False}
                else:
                    log_base = rdir / "logs" / sid.replace(".", "_")
                    if attempts > 1:
                        log_base = Path(str(log_base) + f"-a{attempt + 1}")
                    step_args = [a.replace("{RUN}", run_id) for a in step["args"]]
                    cmd = [step["exe"], "-NoProfile", "-ExecutionPolicy", "Bypass",
                           "-File", str(repo / step["script"]), *step_args]
                    step_env = dict(os.environ)
                    step_env.update({str(k): str(v) for k, v in (step.get("env") or {}).items()})
                    res = run_process(cmd, repo, step["timeout"],
                                      Path(str(log_base) + ".stdout.log"),
                                      Path(str(log_base) + ".stderr.log"),
                                      env=step_env)
                    status, detail = step["classify"](res)
                    result = {"id": sid, "name": sid, "status": status, "detail": detail,
                              "durationSec": res["durationSec"], "exitCode": res["exitCode"],
                              "timedOut": res["timedOut"], "stdoutPath": res["stdoutPath"],
                              "stderrPath": res["stderrPath"],
                              "stdoutTail": res["stdoutTail"], "stderrTail": res["stderrTail"],
                              "reportOnly": bool(step.get("reportOnly"))}
                attempt_logs.append({
                    "attempt": attempt + 1,
                    "status": result.get("status"),
                    "detail": str(result.get("detail") or "")[:400],
                    "stdoutPath": result.get("stdoutPath"),
                    "stderrPath": result.get("stderrPath"),
                })
                if result.get("status") not in ("fail", "error") or attempt == attempts - 1:
                    break
                time.sleep(1)
            if len(attempt_logs) > 1:
                result["attempts"] = attempt_logs
                result["retried"] = True
                result["detail"] = (f"attempt {len(attempt_logs)}/{attempts}: "
                                    f"{result.get('detail')}")
            result["durationSec"] = round(time.monotonic() - started, 2)
            result.setdefault("reportOnly", False)
            run["steps"].append(result)
            run["durationSec"] = round((run.get("durationSec") or 0) + float(result.get("durationSec") or 0), 2)
            save()
        report = write_report(repo, run)
        run["verdict"] = report["verdict"]
        run["status"] = report["verdict"]
        run["finishedAt"] = now_ts()
        save()
        return EXIT_OK if report["verdict"] == "pass" else EXIT_FAIL
    except FactoryError as exc:
        run["status"] = "refused" if exc.code == EXIT_REFUSED else "error"
        run["error"] = exc.message
        run["finishedAt"] = now_ts()
        run.setdefault("steps", []).append({
            "id": "preflight", "name": "run precondition", "status":
                "refused" if exc.code == EXIT_REFUSED else "error",
            "detail": exc.message, "durationSec": 0.0, "reportOnly": False,
        })
        run["finishedAt"] = now_ts()
        try:
            write_report(repo, run)
        except Exception:
            pass
        save()
        return exc.code
    except Exception as exc:
        run["status"] = "error"
        run["error"] = f"{type(exc).__name__}: {exc}"
        run["finishedAt"] = now_ts()
        run.setdefault("steps", []).append({
            "id": "internal", "name": "runner internal", "status": "error",
            "detail": run["error"], "durationSec": 0.0, "reportOnly": False,
        })
        try:
            write_report(repo, run)
        except Exception:
            pass
        save()
        return EXIT_INTERNAL
    finally:
        stop.set()
        if run.get("tier") in ("smoke", "core", "full", "integration"):
            # Best-effort PID-scoped cleanup: if the harness died before its own
            # stop path, only state-recorded PIDs are stopped. The state file is
            # the sole proof of ownership; unowned processes are never touched.
            try:
                state = client_state_path(repo, factory_instance(repo), run_id)
                if state.exists():
                    run_factory_client(repo, "stop", factory_instance(repo), state, timeout=90)
            except Exception:
                pass
        if lease and lease_kind:
            try:
                release_lease(repo, lease_kind, lease["leaseId"])
            except Exception:
                pass
            lease_holder["lease"] = None
            lease_holder["kind"] = None


def start_run(repo: Path, tier: str, case_id: str | None, include_gpu: bool) -> dict:
    run_id = "RUN-" + datetime.now().strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
    rdir = run_dir(repo, run_id)
    rdir.mkdir(parents=True, exist_ok=False)
    (rdir / "logs").mkdir()
    run = {
        "schema": "factory/run/1", "runId": run_id, "tier": tier, "caseId": case_id,
        "includeGpu": bool(include_gpu), "status": "queued", "verdict": None,
        "createdAt": now_ts(), "updatedAt": now_ts(), "heartbeat": epoch(),
        "pid": None, "steps": [], "durationSec": 0.0,
        "reportPath": rel(repo, rdir / "report.json"),
        "logPath": rel(repo, rdir / "runner.log"),
    }
    save_run(repo, run_id, run)
    cmd = [sys.executable, str(Path(__file__).resolve()), "--repo", str(repo),
           "__run_exec", "--run-id", run_id]
    flags = 0
    if os.name == "nt":
        flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
    log_path = rdir / "runner.log"
    with open(log_path, "ab") as log:
        try:
            proc = subprocess.Popen(cmd, cwd=str(repo), stdin=subprocess.DEVNULL,
                                    stdout=log, stderr=subprocess.STDOUT,
                                    creationflags=flags, close_fds=True)
        except OSError as exc:
            run["status"] = "error"
            run["error"] = f"spawn failed: {exc}"
            save_run(repo, run_id, run)
            raise FactoryError(EXIT_INTERNAL, "failed to spawn runner", str(exc))
    atomic_write_text(rdir / "pid", str(proc.pid))
    time.sleep(0.2)
    return {"runId": run_id, "pid": proc.pid, "runDir": rel(repo, rdir),
            "status": load_run(repo, run_id).get("status"),
            "summary": f"started {run_id} tier={tier} pid={proc.pid}"}


def wait_run(repo: Path, run_id: str, timeout: float) -> dict:
    deadline = time.monotonic() + timeout
    while True:
        run = load_run(repo, run_id)
        if run.get("status") in RUN_TERMINAL:
            # the runner writes report.json just before publishing the terminal state;
            # give the filesystem a bounded moment so callers never read a stale report path
            report_path = repo / str(run.get("reportPath") or "")
            grace = time.monotonic() + 5.0
            while not report_path.exists() and time.monotonic() < grace:
                time.sleep(0.1)
                try:
                    run = load_run(repo, run_id)
                except FactoryError:
                    pass
            return run
        if time.monotonic() > deadline:
            return run
        time.sleep(0.5)


# ---------------------------------------------------------------------------
# status rendering
# ---------------------------------------------------------------------------

def status_data(repo: Path) -> dict:
    cases = load_cases(repo)
    counts = {state: 0 for state in CASE_STATES}
    for c in cases:
        if c.get("status") in counts:
            counts[c["status"]] += 1
    owner_queue = [c for c in cases if c.get("needsOwner") or c.get("status") == "blocked"]
    runs = []
    rd = runs_dir(repo)
    for p in sorted(rd.glob("RUN-*/run.json"))[-10:]:
        try:
            r = read_json(p)
        except FactoryError:
            continue
        runs.append({"runId": r.get("runId"), "tier": r.get("tier"),
                     "status": r.get("status"), "verdict": r.get("verdict"),
                     "startedAt": r.get("startedAt"), "finishedAt": r.get("finishedAt"),
                     "report": r.get("reportPath")})
    leases = {k: lease_view(repo, k) for k in ("gpu", "client")}
    return {
        "schema": "factory/status/1", "generatedAt": now_ts(),
        "repo": str(repo), "git": git_provenance(repo),
        "cases": {"total": len(cases), "counts": counts,
                  "ownerQueue": [{"id": c.get("id"), "title": c.get("title"),
                                   "status": c.get("status"), "severity": c.get("severity")}
                                  for c in owner_queue]},
        "runs": runs,
        "leases": leases,
        "hold": hold_view(repo),
        "context": context_footprint(repo),
        "policy": load_policy(repo),
        "factoryVersion": VERSION,
    }


def status_markdown(data: dict) -> str:
    git = data["git"]
    lines = [
        "# Factory status",
        "",
        f"Generated: {data['generatedAt']}",
        f"Repo: {data['repo']}",
        f"Git: `{git.get('branch')}` @ {str(git.get('head'))[:12]} (dirty {git.get('dirty')})",
        "",
        "## Cases",
        "",
        "| state | count |",
        "|---|---|",
    ]
    for state, count in data["cases"]["counts"].items():
        lines.append(f"| {state} | {count} |")
    if data["cases"]["ownerQueue"]:
        lines += ["", "## Owner queue", ""]
        for c in data["cases"]["ownerQueue"]:
            lines.append(f"- `{c['id']}` [{c['severity']}] {c['title']} ({c['status']})")
    lines += ["", "## Leases", "", "| kind | held | owner | pid | stale |", "|---|---|---|---|---|"]
    for kind, lease in data["leases"].items():
        lines.append(f"| {kind} | {lease.get('held')} | {lease.get('owner') or '-'} | {lease.get('pid') or '-'} | {lease.get('stale', '-')} |")
    hold = data["hold"]
    lines += ["", f"User hold: {'YES - ' + str(hold.get('reason')) if hold.get('held') else 'no'}",
              "", "## Recent runs", ""]
    if data["runs"]:
        lines += ["| run | tier | status | started | report |", "|---|---|---|---|---|"]
        for r in data["runs"]:
            lines.append(f"| {r['runId']} | {r['tier']} | {r['status']} | {r.get('startedAt') or '-'} | {r.get('report') or '-'} |")
    else:
        lines.append("No runs yet. Start one with `python factory/cli.py run start --tier unit`.")
    lines += ["", "## Owner gates", ""] + [f"- {g}" for g in data["policy"].get("ownerGates", [])]
    lines.append("")
    return "\n".join(lines)


def write_status(repo: Path) -> dict:
    data = status_data(repo)
    atomic_write_text(repo / "factory" / "STATUS.md", status_markdown(data))
    return data


# ---------------------------------------------------------------------------
# commands
# ---------------------------------------------------------------------------

def cmd_doctor(args) -> int:
    repo = repo_from_args(args)
    checks = []

    def add(name, ok, detail, hint="", kind="pass"):
        status = "pass" if ok else ("warn" if kind == "warn" else "fail")
        checks.append({"name": name, "status": status, "detail": detail, "hint": hint})

    add("repo", True, str(repo))
    for name, path in (("factory", repo / "factory"), ("cases", cases_dir(repo)),
                       ("runs", runs_dir(repo)), ("tests", repo / "factory" / "tests")):
        add(f"path:{name}", path.exists(), str(path), "create it with factory init")
    add("python", sys.version_info >= (3, 10), platform.python_version(), "Python >= 3.10 required")
    ps = powershell_exe()
    ps_probe = probe([ps, "-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"], repo)
    add("powershell", ps_probe["ok"] and ps_probe["stdout"].startswith("5.1"),
        f"{ps} -> {ps_probe['stdout'] or ps_probe['stderr'][:120]}",
        "Windows PowerShell 5.1 is expected; new logic lives in Python.")
    add("git", probe(["git", "--version"], repo)["ok"], probe(["git", "--version"], repo)["stdout"],
        "install git")
    try:
        common = git_common_dir(repo)
        add("git-common-dir", common.exists(), str(common), "run from a git checkout")
    except FactoryError as exc:
        add("git-common-dir", False, exc.message, "run from a git checkout")
    missing = [s for s in REQUIRED_SCRIPTS if not (repo / s).exists()]
    add("scripts", not missing, "missing: " + ", ".join(missing) if missing else f"{len(REQUIRED_SCRIPTS)} present",
        "restore scripts from the repo")
    renderer = repo / "renderer"
    add("renderer", (renderer / "Cargo.toml").is_file(), str(renderer),
        "the Rust renderer is the only native tree after W7")
    cargo_probe = probe(["cargo", "--version"], repo)
    add("cargo", cargo_probe["ok"], cargo_probe["stdout"] or cargo_probe["stderr"][:120],
        "install the Rust 1.100 toolchain (renderer/rust-toolchain.toml)", kind="warn")
    policy_path = repo / "factory" / "policy.json"
    try:
        read_json(policy_path)
        add("policy", True, str(policy_path))
    except Exception as exc:
        add("policy", False, str(exc), "create factory/policy.json")
    try:
        cases = load_cases(repo)
        add("cases", True, f"{len(cases)} case file(s)")
    except Exception as exc:
        add("cases", False, str(exc), "check factory/cases/*.json")
    # optional tooling: warnings only
    pix = sorted(Path(r"C:\Program Files\Microsoft PIX").glob("*")) if Path(r"C:\Program Files\Microsoft PIX").exists() else []
    pixtool = next((p / "pixtool.exe" for p in reversed(pix) if (p / "pixtool.exe").exists()), None)
    add("pix/pixtool", bool(pixtool), str(pixtool) if pixtool else "not found",
        "install PIX; used for automated GPU captures", kind="warn")
    rdts = Path(r"C:\Program Files\AMD")
    rgd = None
    if rdts.exists():
        for p in rdts.rglob("RadeonDeveloperPanelCLI.exe"):
            rgd = p
            break
    add("RDTS (RGP/RGD)", bool(rgd), str(rgd) if rgd else "not found",
        "install Radeon Developer Tool Suite; enables crash analysis and RGP capture", kind="warn")
    presentmon = shutil.which("PresentMon.exe") or shutil.which("presentmon")
    add("PresentMon", bool(presentmon), presentmon or "not found",
        "winget install Intel.PresentMon.Console; independent frame timing", kind="warn")
    instances = prism_instances_dir(repo)
    add("Prism instances", instances.is_dir(), str(instances), "install Prism / set PRISM_INSTANCES", kind="warn")
    if instances.is_dir():
        names = {p.name for p in instances.iterdir() if p.is_dir()}
        add("Prism user instance", user_instance(repo) in names,
            ", ".join(sorted(n for n in names if n.startswith("DX12"))) or "none",
            "create/install the user instance", kind="warn")
    inst_check = check_factory_instance(repo)
    add("Prism factory instance", inst_check["status"] == "pass", inst_check["detail"],
        "python factory/cli.py instance provision --json", kind="warn")
    save_tree = tree_digest(user_save_dir(repo))
    add("user save", save_tree["exists"],
        (f"{user_save_name(repo)}: {save_tree['files']} file(s), sha256={save_tree['sha256'][:16]}"
         if save_tree["exists"] else f"missing: {user_save_dir(repo)}"),
        "the factory fingerprints this save before/after every client run", kind="warn")
    kill_scope = check_client_kill_scope(repo)
    add("client kill scope", kill_scope["status"] == "pass", kill_scope["detail"],
        "restore scripts/factory-client.ps1", kind="warn")
    if (instance_dir(repo, factory_instance(repo)) / ".minecraft").is_dir():
        try:
            res = run_factory_client(repo, "status", factory_instance(repo),
                                     client_state_path(repo), timeout=60)
            payload = res["result"] or {}
            procs = payload.get("processes") or {}
            unowned = ((procs.get("targetUnowned") or []) + (procs.get("otherInstance") or [])
                       + (procs.get("unrelatedLauncher") or []))
            owned = procs.get("owned") or []
            add("factory client ownership", not unowned,
                f"owned={len(owned)} unowned={len(unowned)} "
                f"state={'yes' if client_state_path(repo).exists() else 'no'}",
                "`client stop` only stops state-recorded PIDs; unowned processes are never killed",
                kind="warn")
        except FactoryError as exc:
            add("factory client ownership", False, exc.message,
                "check scripts/factory-client.ps1", kind="warn")
    vcvars = Path(r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat")
    add("vcvars64", vcvars.exists(), str(vcvars), "install MSVC 2022 Build Tools", kind="warn")
    dxc = next((p for p in (repo / "tools" / "dxc" / "bin" / "x64" / "dxcompiler.dll",
                            repo.parent / "tools" / "dxc" / "bin" / "x64" / "dxcompiler.dll")
                if p.exists()), repo.parent / "tools" / "dxc" / "bin" / "x64" / "dxcompiler.dll")
    add("dxc", dxc.exists(), str(dxc),
        "renderer/crates/shaders/build.rs needs dxc.exe for build-time DXIL", kind="warn")
    try:
        gpu_env = gpu_environment(repo)
        gpu_manifest = load_gpu_probes(repo)
        gpu_probes = gpu_manifest.get("probes") or []
        add("rust gpu probes", bool(gpu_probes),
            f"{len(gpu_probes)} probes in factory/gpu-probes.json "
            f"({sum(1 for p in gpu_probes if 'shader' in (p.get('sets') or []))} in the shader set)",
            "the shader/gpu tiers need the committed manifest", kind="warn")
        add("gpu cargo", bool(gpu_env.get("cargo")),
            gpu_env.get("cargo") or "cargo.exe not found on PATH",
            "install Rust 1.100.0 for `run start --tier gpu`", kind="warn")
        add("gpu debug layer", bool(gpu_env.get("debugLayer")),
            "d3d12sdklayers.dll present" if gpu_env.get("debugLayer")
            else "not installed; the gpu tier cannot capture validation",
            "install the Windows Graphics Tools capability", kind="warn")
        add("gpu dxc", bool(gpu_env.get("dxcAvailable")),
            gpu_env.get("dxcExe") or gpu_env.get("dxcDir") or "dxc/dxcompiler not found",
            "RT probes need dxc; set DX12_DXC_EXE or DX12_DXC_DIR", kind="warn")
        add("gpu signed DLLs", bool(gpu_env.get("ffxDir")),
            gpu_env.get("ffxDir") or ("missing: " + ", ".join(gpu_env.get("ffxMissing") or [])),
            "FFX probes need the five signed AMD DLLs (deploy or set DX12_FSR4_DLL_DIR)",
            kind="warn")
    except Exception as exc:
        add("rust gpu probes", False, f"probe environment/manifest error: {exc}",
            "fix factory/gpu-probes.json", kind="warn")
    dll = repo / "renderer" / "out" / "dx12_mc.dll"
    add("built DLL", dll.exists(), str(dll), "run scripts/build-renderer.ps1", kind="warn")
    hold = hold_view(repo)
    add("user hold", not hold.get("held"), hold.get("reason") or "not held",
        "use `client release` after playing", kind="warn")
    fails = [c for c in checks if c["status"] == "fail"]
    warns = [c for c in checks if c["status"] == "warn"]
    data = {"schema": "factory/doctor/1", "generatedAt": now_ts(), "repo": str(repo),
            "checks": checks, "fail": len(fails), "warn": len(warns),
            "ok": not fails,
            "summary": f"doctor: {len(checks)} checks, {len(fails)} fail, {len(warns)} warn"}
    emit(args, data)
    return EXIT_OK if not fails else EXIT_FAIL


def cmd_status(args) -> int:
    repo = repo_from_args(args)
    data = status_data(repo)
    if getattr(args, "write", False):
        atomic_write_text(repo / "factory" / "STATUS.md", status_markdown(data))
        data["statusPath"] = rel(repo, repo / "factory" / "STATUS.md")
    data["summary"] = (f"cases={data['cases']['total']} open={sum(v for k, v in data['cases']['counts'].items() if k not in TERMINAL_CASE_STATES)} "
                       f"ownerQueue={len(data['cases']['ownerQueue'])} "
                       f"gpuLease={data['leases']['gpu'].get('held')} clientLease={data['leases']['client'].get('held')} "
                       f"userHold={data['hold'].get('held')} runs={len(data['runs'])} injectedContext=~{data['context']['injectedTokens']}tok")
    emit(args, data)
    return EXIT_OK


def cmd_case_new(args) -> int:
    repo = repo_from_args(args)
    result = create_case(repo, args.title, severity=args.severity, lane=args.lane,
                         risk=args.risk, scope=args.scope or [], checks=args.check or [],
                         fingerprint=args.fingerprint or "", note=args.note or "",
                         needs_owner=args.needs_owner,
                         source={"kind": "manual", "by": os.environ.get("DSH_SESSION_ID", "cli")})
    case = result["case"]
    write_status(repo)
    emit(args, {"ok": True, "created": result["created"], "case": public_case(case),
                "summary": f"{'created' if result['created'] else 'deduped'} {case['id']} - {case['title']}"})
    return EXIT_OK


def public_case(case: dict) -> dict:
    return {k: v for k, v in case.items() if not k.startswith("_")}


def cmd_case_list(args) -> int:
    repo = repo_from_args(args)
    cases = load_cases(repo)
    if args.state:
        cases = [c for c in cases if c.get("status") == args.state]
    if args.lane:
        cases = [c for c in cases if c.get("lane") == args.lane]
    rows = [{"id": c.get("id"), "status": c.get("status"), "severity": c.get("severity"),
             "lane": c.get("lane"), "risk": c.get("risk"), "title": c.get("title"),
             "fingerprint": c.get("fingerprint")} for c in cases]
    emit(args, {"ok": True, "count": len(rows), "cases": rows,
                "summary": "\n".join(f"{r['id']} [{r['status']}] {r['title']}" for r in rows) or "no cases"})
    return EXIT_OK


def cmd_case_show(args) -> int:
    repo = repo_from_args(args)
    case = case_by_id(repo, args.id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.id}")
    emit(args, {"ok": True, "case": public_case(case)})
    return EXIT_OK


def cmd_case_update(args) -> int:
    repo = repo_from_args(args)
    case = case_by_id(repo, args.id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.id}")
    needs = True if args.needs_owner else (False if args.clear_needs_owner else None)
    updated = update_case(repo, case, state=args.state, note=args.note, owner=args.owner,
                          severity=args.severity, needs_owner=needs)
    write_status(repo)
    emit(args, {"ok": True, "case": public_case(updated),
                "summary": f"{updated['id']} -> {updated['status']}"})
    return EXIT_OK


def _safe_label(text: str) -> str:
    label = re.sub(r"[^a-zA-Z0-9._-]+", "-", str(text)).strip("-")
    return label[:64] or "artifact"


def cmd_case_attach(args) -> int:
    repo = repo_from_args(args)
    case = case_by_id(repo, args.id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.id}")
    src = Path(args.file)
    if not src.is_absolute():
        src = repo / src
    if not src.exists():
        raise FactoryError(EXIT_REFUSED, f"evidence file not found: {src}")
    if not src.is_file():
        raise FactoryError(EXIT_REFUSED, f"evidence must be a file: {src}")
    suffix = src.suffix.lower()
    kind = args.kind or ("pix" if suffix in (".wpix", ".png") else
                         "log" if suffix in (".log", ".txt") else
                         "json" if suffix == ".json" else "file")
    size = src.stat().st_size
    sha = _hash_file(src)
    dest_dir = repo / "factory" / "evidence" / str(case["id"])
    dest_dir.mkdir(parents=True, exist_ok=True)
    label = _safe_label(args.label or src.stem)
    dest = dest_dir / f"{label}-{sha[:12]}{suffix}"
    if src.resolve() != dest.resolve():
        shutil.copy2(src, dest)
    evidence = {"kind": kind, "artifact": rel(repo, dest), "sha256": sha, "bytes": size,
                "attachedAt": now_ts(), "note": args.note or "",
                "runId": args.run or None, "source": rel(repo, src)}
    updated = update_case(repo, case, evidence=evidence)
    write_status(repo)
    emit(args, {"ok": True, "case": public_case(updated), "evidence": evidence,
                "summary": f"attached {kind} {size}B sha256={sha[:16]} to {updated['id']}"})
    return EXIT_OK


def cmd_case_accept(args) -> int:
    repo = repo_from_args(args)
    case = case_by_id(repo, args.id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.id}")
    rdir = run_dir(repo, args.run)
    report_path = rdir / "report.json"
    if not report_path.exists():
        raise FactoryError(EXIT_REFUSED, f"no report for run {args.run}")
    report = read_json(report_path)
    if report.get("verdict") != "pass":
        raise FactoryError(EXIT_FAIL, "acceptance run verdict is not pass",
                           {"run": args.run, "verdict": report.get("verdict"),
                            "gateFailures": report.get("gateFailures"),
                            "reportOnlyFailures": report.get("reportOnlyFailures")})
    if str(report.get("caseId") or "") != str(case.get("id")):
        raise FactoryError(EXIT_REFUSED,
                           f"run {args.run} is not tied to {case.get('id')} (caseId={report.get('caseId')!r}); "
                           "start acceptance runs with `run start --case <id>`",
                           {"runCaseId": report.get("caseId"), "caseId": case.get("id")})
    provenance = report.get("provenance") or {}
    prov_git = provenance.get("git") or {}
    if int(prov_git.get("dirty") or 0) != 0:
        raise FactoryError(EXIT_REFUSED,
                           "acceptance run came from a dirty checkout; verification must run from a clean "
                           "candidate worktree",
                           {"dirty": prov_git.get("dirty"), "dirtySample": prov_git.get("dirtySample")})
    candidate = str(getattr(args, "candidate", "") or "")
    head = str(prov_git.get("head") or "")
    if candidate and not head.startswith(candidate):
        raise FactoryError(EXIT_FAIL,
                           f"acceptance run head {head[:12]} does not match candidate {candidate}",
                           {"head": head, "candidate": candidate})
    by_id = {str(c.get("id")): c for c in report.get("checks", [])}
    required = [str(a.get("id")) for a in case.get("acceptance", []) if a.get("kind") == "check"]
    if not required:
        raise FactoryError(EXIT_REFUSED, "case has no machine-checkable acceptance checks")
    missing = [c for c in required if c not in by_id]
    failed = [c for c in required if c in by_id and by_id[c].get("status") != "pass"]
    if missing or failed:
        raise FactoryError(EXIT_FAIL, "acceptance checks are not met",
                           {"required": required, "missing": missing, "failed": failed,
                            "report": rel(repo, report_path),
                            "verdict": report.get("verdict")})
    evidence = {"runId": args.run, "report": rel(repo, report_path),
                "checks": required, "candidate": head, "acceptedAt": now_ts()}
    if case.get("status") == "working":
        case = update_case(repo, case, state="review", note=f"acceptance run {args.run}", evidence=evidence)
    if case.get("status") not in ("triaged", "review"):
        raise FactoryError(EXIT_REFUSED,
                           f"case state {case.get('status')} cannot be accepted; move it to review first")
    updated = update_case(repo, case, state="done",
                          note=args.note or f"accepted on {args.run}",
                          evidence=evidence)
    write_status(repo)
    emit(args, {"ok": True, "case": public_case(updated), "run": args.run,
                "summary": f"accepted {updated['id']} with {args.run}"})
    return EXIT_OK


def cmd_next(args) -> int:
    repo = repo_from_args(args)
    severity_order = {"P0": 0, "P1": 1, "P2": 2, "P3": 3}
    cases = load_cases(repo)
    workable = [c for c in cases if c.get("status") in ("new", "triaged")
                and not c.get("needsOwner")]
    workable.sort(key=lambda c: (severity_order.get(c.get("severity"), 9),
                                 str(c.get("createdAt") or "")))
    owner = [c for c in cases if c.get("needsOwner") or c.get("status") == "blocked"]
    chosen = workable[0] if workable else None
    result = {"ok": True, "case": public_case(chosen) if chosen else None,
              "ownerQueue": [{"id": c.get("id"), "title": c.get("title"),
                               "severity": c.get("severity"), "status": c.get("status")}
                              for c in owner],
              "counts": {"workable": len(workable), "ownerQueue": len(owner)}}
    if chosen:
        slug = re.sub(r"[^a-z0-9]+", "-", str(chosen.get("title", "case")).lower()).strip("-")[:48]
        result["suggestedBranch"] = f"factory/{str(chosen.get('id')).lower()}-{slug or 'case'}"
    result["summary"] = (f"next: {chosen.get('id')} [{chosen.get('severity')}] {chosen.get('title')}"
                         if chosen else "no workable cases; owner queue only")
    emit(args, result)
    return EXIT_OK


TIER_BY_LANE = {"unit": "unit", "shader": "shader", "smoke": "smoke", "core": "core",
                "full": "full", "integration": "integration", "gfx": "gfx",
                "opt": "opt", "gpu": "gpu", "refactor": "unit"}


def case_tier(case: dict) -> str:
    return TIER_BY_LANE.get(str(case.get("lane") or "unit"), "unit")


def cmd_dispatch(args) -> int:
    """Build a bounded fixer/verifier dispatch packet for a case.

    The controller (DSH session) is the dispatcher; this command is the
    deterministic part: it validates the case state, claims it for a fixer,
    maps the lane to the acceptance tier, and prints the exact commands and
    evidence contract. It never spawns agents and never merges.
    """
    repo = repo_from_args(args)
    case = case_by_id(repo, args.case_id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.case_id}")
    role = args.role
    tier = case_tier(case)
    acceptance = [str(a.get("id")) for a in case.get("acceptance", [])
                  if a.get("kind") == "check"]
    scope = list(case.get("scope") or [])
    owner = args.owner or role
    slug = re.sub(r"[^a-z0-9]+", "-", str(case.get("title", "case")).lower()).strip("-")[:40]
    branch = args.branch or f"factory/{str(case['id']).lower()}-{slug or 'case'}"
    base = args.candidate or "HEAD"

    if role == "fixer":
        if case.get("status") not in ("new", "triaged"):
            raise FactoryError(EXIT_REFUSED,
                               f"fixer dispatch requires case state new/triaged (is {case.get('status')})")
        status = case.get("status")
        if status == "new":
            case = update_case(repo, case, state="triaged", owner=owner,
                               note="dispatch: triaged for a fixer")
        claimed = update_case(repo, case, state="working", owner=owner,
                              note=f"dispatched fixer branch={branch} tier={tier}")
        brief = "\n".join([
            f"CASE {claimed['id']} [{claimed.get('severity')}] {claimed.get('title')}",
            f"Lane/tier: {claimed.get('lane')} -> {tier}; risk={claimed.get('risk')}",
            f"Branch: {branch} (from {base}); work in a worktree, produce a case-scoped diff.",
            f"Write scope (do not touch outside): {', '.join(scope) or '(unset)'}",
            f"Acceptance checks (must pass in the acceptance run report): {', '.join(acceptance) or '(none)'}",
            "Evidence required: mechanism log line, effect number, no-regression result, provenance (clean commit).",
            "Use `python factory/cli.py` for factory operations; never compose PowerShell for them.",
            "Never merge main; never kill an unowned javaw/PrismLauncher; owner gates still apply.",
        ])
        emit(args, {
            "ok": True, "role": "fixer", "tier": tier, "case": public_case(claimed),
            "branch": branch, "base": base,
            "worktreeHint": str(repo / ".agents" / "worktrees" / f"{str(claimed['id']).lower()}-fixer"),
            "brief": brief,
            "commands": {
                "worktree": f"git -C {repo} worktree add -b {branch} <path> {base}",
                "fixer_run": f"python factory/cli.py run start --tier {tier} --case {claimed['id']}",
                "verify_later": f"python factory/cli.py dispatch --case {claimed['id']} --role verifier --candidate <commit>",
            },
            "summary": f"dispatched fixer for {claimed['id']} tier={tier} branch={branch}",
        })
        return EXIT_OK

    # verifier
    if case.get("status") not in ("working", "review"):
        raise FactoryError(EXIT_REFUSED,
                           f"verifier dispatch requires case state working/review (is {case.get('status')})")
    if not args.candidate:
        raise FactoryError(EXIT_REFUSED, "verifier dispatch requires --candidate <commit>")
    if not acceptance:
        raise FactoryError(EXIT_REFUSED, "case has no machine-checkable acceptance checks")
    verify_dir = repo / ".agents" / "verify" / f"{str(case['id']).lower()}-{args.candidate[:8]}"
    brief = "\n".join([
        f"VERIFY CASE {case['id']} from a CLEAN checkout of candidate {args.candidate} (you are not the fixer).",
        f"Acceptance tier: {tier}. Checks that must be pass in the run report: {', '.join(acceptance)}.",
        f"1) git -C {repo} worktree add --detach {verify_dir} {args.candidate}",
        f"2) in that worktree run: python factory/cli.py run start --tier {tier} --case {case['id']}",
        "3) run wait --id <runId>, then run report --id <runId>; report head must equal the candidate and dirty=0.",
        "4) report verdict + per-check status to the controller; the controller closes with case accept.",
        "Do not edit tracked files, do not merge, do not kill processes outside the factory CLI.",
    ])
    emit(args, {
        "ok": True, "role": "verifier", "tier": tier, "case": public_case(case),
        "candidate": args.candidate, "verifyDir": str(verify_dir),
        "brief": brief,
        "commands": {
            "checkout": f"git -C {repo} worktree add --detach {verify_dir} {args.candidate}",
            "run": f"python factory/cli.py run start --tier {tier} --case {case['id']}",
            "accept": f"python factory/cli.py case accept --id {case['id']} --run <runId> --candidate {args.candidate}",
        },
        "summary": f"verifier packet for {case['id']} candidate={args.candidate[:12]} tier={tier}",
    })
    return EXIT_OK


def cmd_case_close(args) -> int:
    """Cancel a case. `case accept` is the only path to state=done."""
    repo = repo_from_args(args)
    case = case_by_id(repo, args.id)
    if not case:
        raise FactoryError(EXIT_REFUSED, f"case not found: {args.id}")
    if case.get("status") in TERMINAL_CASE_STATES:
        raise FactoryError(EXIT_REFUSED, f"case {args.id} is already {case.get('status')}")
    updated = update_case(repo, case, state="cancelled",
                          note=args.note or "cancelled by owner (accept is the only path to done)",
                          owner=args.owner)
    write_status(repo)
    emit(args, {"ok": True, "case": public_case(updated),
                "summary": f"cancelled {updated['id']} (done requires case accept with a passing run)"})
    return EXIT_OK


def cmd_lease_acquire(args) -> int:
    repo = repo_from_args(args)
    payload = acquire_lease(repo, args.kind, args.owner, args.ttl, note=args.note or "")
    emit(args, {"ok": True, "lease": lease_view(repo, args.kind),
                "summary": f"{args.kind} lease {payload['leaseId'][:8]} acquired by {args.owner}"})
    return EXIT_OK


def cmd_lease_renew(args) -> int:
    repo = repo_from_args(args)
    payload = renew_lease(repo, args.kind, args.id)
    emit(args, {"ok": True, "leaseId": payload["leaseId"], "heartbeat": payload["heartbeat"],
                "summary": f"renewed {args.kind} lease {args.id[:8]}"})
    return EXIT_OK


def cmd_lease_release(args) -> int:
    repo = repo_from_args(args)
    result = release_lease(repo, args.kind, args.id)
    emit(args, {"ok": True, **result, "summary": f"released {args.kind} lease"})
    return EXIT_OK


def cmd_lease_status(args) -> int:
    repo = repo_from_args(args)
    kinds = [args.kind] if args.kind else ["gpu", "client"]
    data = {k: lease_view(repo, k) for k in kinds}
    emit(args, {"ok": True, "leases": data,
                "summary": "\n".join(f"{k}: held={v.get('held')} owner={v.get('owner')}" for k, v in data.items())})
    return EXIT_OK


def cmd_client_hold(args) -> int:
    repo = repo_from_args(args)
    data = set_hold(repo, args.reason)
    emit(args, {"ok": True, "hold": data, "summary": f"user hold set: {args.reason}"})
    return EXIT_OK


def cmd_client_release(args) -> int:
    repo = repo_from_args(args)
    emit(args, {"ok": True, "hold": clear_hold(repo), "summary": "user hold released"})
    return EXIT_OK


def client_status_data(repo: Path) -> dict:
    factory = factory_instance(repo)
    state = client_state_path(repo, factory)
    pids = process_pids({"javaw.exe", "prismlauncher.exe"})
    data = {
        "hold": hold_view(repo),
        "pids": pids,
        "leases": {k: lease_view(repo, k) for k in ("gpu", "client")},
        "factoryInstance": factory,
        "userInstance": user_instance(repo),
        "factoryInstanceDir": str(instance_dir(repo, factory)),
        "factoryInstanceProvisioned": (instance_dir(repo, factory) / ".minecraft").is_dir(),
        "stateFile": str(state),
        "state": read_json(state, None) if state.exists() else None,
    }
    script = client_script(repo)
    if script.exists() and (instance_dir(repo, factory) / ".minecraft").is_dir():
        try:
            res = run_factory_client(repo, "status", factory, state, timeout=60)
            data["client"] = res["result"]
            data["clientExit"] = res["exitCode"]
        except FactoryError as exc:
            data["client"] = {"ok": False, "error": exc.message}
    else:
        data["client"] = {"ok": False, "error": "factory client script or instance missing"}
    client = data.get("client") or {}
    owned = (client.get("processes") or {}).get("owned") or []
    data["summary"] = (f"hold={data['hold'].get('held')} pids={pids or 'none'} "
                       f"factoryInstance={factory} provisioned={data['factoryInstanceProvisioned']} "
                       f"owned={len(owned)} clientLease={data['leases']['client'].get('held')}")
    return data


def cmd_client_status(args) -> int:
    repo = repo_from_args(args)
    data = client_status_data(repo)
    emit(args, {"ok": True, **data})
    return EXIT_OK


def cmd_client_launch(args) -> int:
    repo = repo_from_args(args)
    factory = factory_instance(repo)
    instance = args.instance or factory
    if instance != factory:
        raise FactoryError(EXIT_REFUSED,
                           f"refusing to launch non-factory instance {instance!r}; the factory lane only targets {factory!r}")
    hold = hold_view(repo)
    if hold.get("held"):
        raise FactoryError(EXIT_REFUSED, "user hold is set: " + str(hold.get("reason")))
    lease = lease_view(repo, "client")
    if not lease.get("held") and not getattr(args, "allow_unleased", False):
        raise FactoryError(EXIT_REFUSED,
                           "client lease is not held; acquire one with `python factory/cli.py lease acquire --kind client --owner <name>`")
    if not (instance_dir(repo, instance) / ".minecraft").is_dir():
        raise FactoryError(EXIT_REFUSED, f"factory instance not provisioned: {instance_dir(repo, instance)}")
    state = Path(args.state) if args.state else client_state_path(repo, instance)
    res = run_factory_client(repo, "launch", instance, state, timeout=args.timeout)
    data = {"ok": res["exitCode"] == 0, "exitCode": res["exitCode"],
            "instance": instance, "stateFile": str(state), "client": res["result"],
            "stdout": res["stdout"], "stderr": res["stderr"],
            "summary": (f"{'launched' if res['exitCode'] == 0 else 'launch failed'} {instance} "
                        f"(exit {res['exitCode']}) state={state}")}
    emit(args, data)
    return EXIT_OK if res["exitCode"] == 0 else (EXIT_REFUSED if res["exitCode"] == 2 else EXIT_FAIL)


def cmd_client_template(args) -> int:
    """Capture a sanitized offline-launch template from the running factory client.

    Replays the Prism-generated javaw command with dummy credentials later, so
    client runs need no Microsoft sign-in and never touch the user's account.
    """
    repo = repo_from_args(args)
    factory = factory_instance(repo)
    instance = args.instance or factory
    if instance != factory:
        raise FactoryError(EXIT_REFUSED,
                           f"refusing to template non-factory instance {instance!r}; the factory lane only targets {factory!r}")
    script = repo / "scripts" / "offline-template.ps1"
    if not script.exists():
        raise FactoryError(EXIT_REFUSED, f"missing {rel(repo, script)}")
    out = Path(args.out) if args.out else (repo / "factory" / "offline-launch.json")
    if not out.is_absolute():
        out = repo / out
    cmd = [powershell_exe(), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
           "-InstanceId", instance, "-RepoRoot", str(repo), "-OutFile", str(out)]
    try:
        proc = subprocess.run(cmd, cwd=str(repo), capture_output=True, text=True,
                              timeout=90, errors="replace")
    except subprocess.TimeoutExpired:
        raise FactoryError(EXIT_PARTIAL, "offline template capture timed out")
    lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    ok = proc.returncode == 0 and any(line.startswith("TEMPLATE-OK") for line in lines)
    detail = next((line for line in lines if line.startswith(("TEMPLATE-OK", "TEMPLATE-ERROR"))),
                  (proc.stderr or "").strip()[:300] or f"exit {proc.returncode}")
    data = {
        "ok": ok, "exitCode": proc.returncode, "instance": instance,
        "templatePath": rel(repo, out) if out.exists() else str(out),
        "detail": detail,
        "summary": (f"offline launch template captured ({detail.split(' args=')[-1]})"
                    if ok else f"offline template capture failed: {detail}"),
    }
    emit(args, data)
    return EXIT_OK if ok else EXIT_FAIL


def cmd_client_stop(args) -> int:
    repo = repo_from_args(args)
    factory = factory_instance(repo)
    instance = args.instance or factory
    if instance != factory:
        raise FactoryError(EXIT_REFUSED,
                           f"refusing to stop non-factory instance {instance!r}; the factory lane only owns {factory!r}")
    state = Path(args.state) if args.state else client_state_path(repo, instance)
    if not (client_script(repo)).exists():
        raise FactoryError(EXIT_REFUSED, f"missing {rel(repo, client_script(repo))}")
    res = run_factory_client(repo, "stop", instance, state, timeout=args.timeout)
    data = {"ok": res["exitCode"] == 0, "exitCode": res["exitCode"],
            "instance": instance, "stateFile": str(state), "client": res["result"],
            "stdout": res["stdout"], "stderr": res["stderr"],
            "summary": (f"stopped {instance} (exit {res['exitCode']})" if res["exitCode"] == 0
                        else f"stop refused/failed for {instance} (exit {res['exitCode']})")}
    emit(args, data)
    return EXIT_OK if res["exitCode"] == 0 else (EXIT_REFUSED if res["exitCode"] == 2 else EXIT_FAIL)


# ---------------------------------------------------------------------------
# instance provisioning (dedicated factory Prism instance)
# ---------------------------------------------------------------------------

def atomic_write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + f".tmp.{os.getpid()}.{uuid.uuid4().hex[:6]}")
    with open(tmp, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def _set_ini_name(cfg: Path, name: str) -> None:
    text = cfg.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
    text = re.sub(r"(?m)^name=.*$", f"name={name}", text)
    if re.search(r"(?m)^JoinWorldOnLaunch=", text):
        text = re.sub(r"(?m)^JoinWorldOnLaunch=.*$", "JoinWorldOnLaunch=", text)
    elif "[UI]" in text:
        text = text.replace("[UI]", "JoinWorldOnLaunch=\n[UI]", 1)
    else:
        text = text.rstrip("\n") + "\nJoinWorldOnLaunch=\n"
    atomic_write_bytes(cfg, text.replace("\n", "\r\n").encode("utf-8"))


def _copy_instance_tree(src: Path, dst: Path, *, user_save: str) -> dict:
    skip_dirs = {"logs", "crash-reports", "screenshots"}
    copied = skipped = total = 0
    for dirpath, dirnames, filenames in os.walk(src):
        relp = Path(dirpath).relative_to(src)
        parts = relp.parts
        keep = []
        for d in sorted(dirnames):
            if parts == (".minecraft",) and d in skip_dirs:
                skipped += 1
                continue
            if parts == (".minecraft", "saves") and d == user_save:
                skipped += 1
                continue
            keep.append(d)
        dirnames[:] = keep
        target_dir = dst / relp
        target_dir.mkdir(parents=True, exist_ok=True)
        for name in sorted(filenames):
            if parts == (".minecraft", "saves", user_save):
                skipped += 1
                continue
            sp = Path(dirpath) / name
            if sp.is_symlink() or not sp.is_file():
                continue
            tp = target_dir / name
            shutil.copy2(sp, tp)
            copied += 1
            try:
                total += tp.stat().st_size
            except OSError:
                pass
    return {"copied": copied, "skipped": skipped, "bytes": total}


def cmd_instance_status(args) -> int:
    repo = repo_from_args(args)
    root = prism_instances_dir(repo)
    factory = factory_instance(repo)
    user = user_instance(repo)
    names = sorted(p.name for p in root.iterdir() if p.is_dir()) if root.is_dir() else []
    fdir = root / factory
    marker = read_json(fdir / "factory-instance.json", None) if (fdir / "factory-instance.json").exists() else None
    mods = sorted(p.name for p in (fdir / ".minecraft" / "mods").glob("*")) if (fdir / ".minecraft" / "mods").is_dir() else []
    dll = fdir / ".minecraft" / "dx12mod" / "dx12_mc.dll"
    data = {
        "instancesDir": str(root), "instances": names,
        "factoryInstance": factory, "factoryInstanceDir": str(fdir),
        "factoryExists": fdir.is_dir(),
        "factoryProvisioned": bool(marker),
        "marker": marker,
        "factoryMods": mods,
        "factoryDll": {"path": str(dll), "exists": dll.exists(),
                       "sha256": _hash_file(dll)[:16] if dll.exists() else ""},
        "userInstance": user, "userSave": str(user_save_dir(repo)),
        "userSaveSha256": tree_digest(user_save_dir(repo)).get("sha256", "")[:16],
    }
    data["summary"] = (f"instances={len(names)} factory={factory} provisioned={data['factoryProvisioned']} "
                       f"userSave={user_save_name(repo)} sha={data['userSaveSha256']}")
    emit(args, {"ok": True, **data})
    return EXIT_OK


def cmd_instance_provision(args) -> int:
    repo = repo_from_args(args)
    root = prism_instances_dir(repo)
    src_name = args.from_instance or user_instance(repo)
    dst_name = args.to_instance or factory_instance(repo)
    if src_name == dst_name:
        raise FactoryError(EXIT_REFUSED, "source and target are the same instance")
    src = root / src_name
    dst = root / dst_name
    if not (src / ".minecraft").is_dir():
        raise FactoryError(EXIT_REFUSED, f"source instance missing: {src}")
    marker = dst / "factory-instance.json"
    if dst.exists():
        if not args.force:
            raise FactoryError(EXIT_REFUSED,
                               f"target instance already exists: {dst} (rerun with --force to replace a factory-provisioned instance)")
        if not marker.exists():
            raise FactoryError(EXIT_REFUSED,
                               f"refusing to delete {dst}: no factory-instance.json marker, so the factory did not create it")
        shutil.rmtree(dst)
    user_save = user_save_name(repo)
    harness = harness_save_name(repo)
    user_dir = src / ".minecraft" / "saves" / user_save
    before = tree_digest(user_dir)
    copy = _copy_instance_tree(src, dst, user_save=user_save)
    cfg = dst / "instance.cfg"
    if cfg.exists():
        _set_ini_name(cfg, dst_name)
    saves = dst / ".minecraft" / "saves"
    for lock in saves.glob("*/session.lock"):
        lock.unlink(missing_ok=True)
    after = tree_digest(user_dir)
    checks = {
        "harnessSavePresent": (saves / harness).is_dir(),
        "userSaveExcluded": not (saves / user_save).exists(),
        "userSaveUnchanged": before.get("sha256") == after.get("sha256"),
        "minecraftPresent": (dst / ".minecraft").is_dir(),
    }
    failed = [k for k, v in checks.items() if not v]
    marker_data = {
        "schema": "factory/instance/1", "factoryVersion": VERSION,
        "createdAt": now_ts(), "sourceInstance": src_name, "instance": dst_name,
        "userSaveExcluded": user_save, "harnessSave": harness,
        "copy": copy, "sourceUserSaveSha256": before.get("sha256"),
        "checks": checks,
    }
    if failed:
        atomic_write_json(marker, {**marker_data, "checks": checks, "ok": False})
        raise FactoryError(EXIT_FAIL, f"instance provisioning verification failed: {failed}",
                           {"target": str(dst), "checks": checks})
    atomic_write_json(marker, {**marker_data, "ok": True})
    emit(args, {"ok": True, "instance": dst_name, "dir": str(dst),
                "source": src_name, "copy": copy, "checks": checks,
                "userSave": {"path": str(user_dir), "sha256": before.get("sha256"),
                             "unchanged": checks["userSaveUnchanged"]},
                "harnessSave": str(saves / harness),
                "summary": (f"provisioned {dst_name} from {src_name}: {copy['copied']} files, "
                            f"{copy['bytes']} bytes, user save excluded and unchanged")})
    return EXIT_OK


def cmd_run_start(args) -> int:
    repo = repo_from_args(args)
    result = start_run(repo, args.tier, args.case, args.include_gpu)
    write_status(repo)
    emit(args, {"ok": True, **result})
    return EXIT_OK


def run_summary(run: dict) -> str:
    return (f"{run.get('runId')} tier={run.get('tier')} status={run.get('status')} "
            f"verdict={run.get('verdict')} steps={len(run.get('steps') or [])} "
            f"report={run.get('reportPath')}")


def cmd_run_status(args) -> int:
    repo = repo_from_args(args)
    run = load_run(repo, args.id)
    emit(args, {"ok": True, "run": run, "summary": run_summary(run)})
    return EXIT_OK


def cmd_run_wait(args) -> int:
    repo = repo_from_args(args)
    run = wait_run(repo, args.id, args.timeout)
    if run.get("status") not in RUN_TERMINAL:
        emit(args, {"ok": False, "run": run, "summary": f"timeout waiting for {args.id}"})
        return EXIT_PARTIAL
    write_status(repo)
    emit(args, {"ok": run.get("status") == "pass", "run": run, "summary": run_summary(run)})
    mapping = {"pass": EXIT_OK, "fail": EXIT_FAIL, "refused": EXIT_REFUSED,
               "error": EXIT_INTERNAL, "cancelled": EXIT_REFUSED, "partial": EXIT_PARTIAL}
    return mapping.get(run.get("status"), EXIT_INTERNAL)


def cmd_run_list(args) -> int:
    repo = repo_from_args(args)
    rows = []
    for p in sorted(runs_dir(repo).glob("RUN-*/run.json")):
        try:
            rows.append(load_run(repo, p.parent.name))
        except FactoryError:
            continue
    emit(args, {"ok": True, "count": len(rows), "runs": rows,
                "summary": "\n".join(run_summary(r) for r in rows) or "no runs"})
    return EXIT_OK


def cmd_run_logs(args) -> int:
    repo = repo_from_args(args)
    rdir = run_dir(repo, args.id)
    if not rdir.exists():
        raise FactoryError(EXIT_REFUSED, f"run not found: {args.id}")
    if args.step:
        base = rdir / "logs" / args.step.replace(".", "_")
        text = tail_text(Path(str(base) + ".stdout.log"), args.tail)
        err = tail_text(Path(str(base) + ".stderr.log"), args.tail)
        emit(args, {"ok": True, "runId": args.id, "step": args.step,
                    "stdout": text, "stderr": err, "summary": f"logs for {args.step}"})
        return EXIT_OK
    entries = []
    logs_dir = rdir / "logs"
    if logs_dir.is_dir():
        for p in sorted(logs_dir.glob("*.log")):
            entries.append({"path": rel(repo, p), "tail": tail_text(p, args.tail)})
    emit(args, {"ok": True, "runId": args.id, "logs": entries,
                "summary": f"{len(entries)} log file(s) for {args.id}"})
    return EXIT_OK


def cmd_run_report(args) -> int:
    repo = repo_from_args(args)
    rdir = run_dir(repo, args.id)
    report_json = rdir / "report.json"
    if not report_json.exists():
        raise FactoryError(EXIT_REFUSED, f"no report for {args.id}")
    if args.markdown:
        emit(args, {"ok": True, "runId": args.id,
                    "markdown": (rdir / "report.md").read_text(encoding="utf-8"),
                    "summary": f"report {args.id}"})
        return EXIT_OK
    report = read_json(report_json)
    emit(args, {"ok": report.get("verdict") == "pass", "report": report,
                "summary": f"{args.id}: verdict={report.get('verdict')} "
                           f"gateFailures={report.get('gateFailures')} "
                           f"reportOnly={report.get('reportOnlyFailures')}"})
    return EXIT_OK


def cmd_run_cancel(args) -> int:
    repo = repo_from_args(args)
    run = load_run(repo, args.id)
    if run.get("status") in RUN_TERMINAL:
        emit(args, {"ok": True, "run": run, "summary": f"{args.id} already {run.get('status')}"})
        return EXIT_OK
    pid = int(run.get("pid") or 0)
    pid_file = run_dir(repo, args.id) / "pid"
    if not pid and pid_file.exists():
        try:
            pid = int(pid_file.read_text(encoding="utf-8").strip())
        except ValueError:
            pid = 0
    if pid:
        kill_tree(pid)
    run["status"] = "cancelled"
    run["error"] = "cancelled by user"
    run["finishedAt"] = now_ts()
    save_run(repo, args.id, run)
    emit(args, {"ok": True, "run": run, "summary": f"cancelled {args.id}"})
    return EXIT_OK


def cmd_check_static(args) -> int:
    repo = repo_from_args(args)
    checks = static_checks(repo)
    fails = [c for c in checks if c.get("status") == "fail"]
    emit(args, {"ok": not fails, "checks": checks, "fail": len(fails),
                "summary": "; ".join(f"{c['id']}={c['status']}" for c in checks)})
    return EXIT_OK if not fails else EXIT_FAIL


def cmd_tick(args) -> int:
    repo = repo_from_args(args)
    tick_lock = repo / "factory" / "tmp" / "tick.lock"
    tick_lock.parent.mkdir(parents=True, exist_ok=True)
    with file_lock(tick_lock, timeout=0.1):
        started = start_run(repo, args.tier, args.case, args.include_gpu)
        run = wait_run(repo, started["runId"], args.timeout)
        if run.get("status") not in RUN_TERMINAL:
            emit(args, {"ok": False, "run": run, "cases": [],
                        "summary": f"tick timeout; {started['runId']} still {run.get('status')}"})
            return EXIT_PARTIAL
        report = {}
        report_path = run_dir(repo, started["runId"]) / "report.json"
        if report_path.exists():
            report = read_json(report_path)
        changes = []
        for check in report.get("checks", []):
            if check.get("status") not in ("fail", "error", "refused"):
                continue
            if check.get("id") in ("preflight", "internal"):
                continue
            try:
                changes.append(upsert_case_from_check(repo, report, check))
            except Exception as exc:
                changes.append({"error": str(exc), "check": check.get("id")})
        status = write_status(repo)
        created = [c for c in changes if c.get("created")]
        updated = [c for c in changes if c.get("created") is False and c.get("case")]
        emit(args, {
            "ok": report.get("verdict") == "pass",
            "run": run,
            "report": report,
            "cases": {"created": [public_case(c["case"]) for c in created],
                      "updated": [public_case(c["case"]) for c in updated],
                      "errors": [c for c in changes if c.get("error")]},
            "status": status,
            "summary": f"{run.get('runId')}: {report.get('verdict')} "
                       f"gate={report.get('gateFailures')} reportOnly={report.get('reportOnlyFailures')} "
                       f"casesCreated={len(created)} casesUpdated={len(updated)}",
        })
        mapping = {"pass": EXIT_OK, "fail": EXIT_FAIL, "refused": EXIT_REFUSED,
                   "error": EXIT_INTERNAL, "cancelled": EXIT_REFUSED}
        if run.get("status") == "refused":
            return EXIT_REFUSED
        return mapping.get(report.get("verdict"), EXIT_FAIL)


def cmd_selftest(args) -> int:
    repo = repo_from_args(args)
    proc = subprocess.run([sys.executable, "-m", "unittest", "discover", "-s",
                           str(repo / "factory" / "tests"), "-v"],
                          cwd=str(repo), capture_output=True, text=True, timeout=300)
    passed = proc.returncode == 0
    emit(args, {"ok": passed, "exitCode": proc.returncode,
                "stdout": proc.stdout[-20000:], "stderr": proc.stderr[-8000:],
                "summary": f"selftest {'PASS' if passed else 'FAIL'} (exit {proc.returncode})"})
    return EXIT_OK if passed else EXIT_FAIL


def cmd_gc(args) -> int:
    repo = repo_from_args(args)
    policy = load_policy(repo)
    retention = int(args.days or policy.get("limits", {}).get("retentionDays", 14))
    cutoff = time.time() - retention * 86400
    deleted = []
    kept = 0
    for p in sorted(runs_dir(repo).glob("RUN-*")):
        try:
            mtime = p.stat().st_mtime
        except FileNotFoundError:
            continue
        if mtime < cutoff:
            if args.apply:
                shutil.rmtree(p, ignore_errors=True)
                deleted.append(p.name)
            else:
                deleted.append(p.name)
        else:
            kept += 1
    emit(args, {"ok": True, "days": retention, "apply": args.apply,
                "deleted": deleted, "kept": kept,
                "summary": f"{'deleted' if args.apply else 'would delete'} {len(deleted)} run(s), kept {kept}"})
    return EXIT_OK


def cmd_context(args) -> int:
    repo = repo_from_args(args)
    ctx = context_footprint(repo)
    emit(args, {"ok": True, "context": ctx, "summary": ctx["summary"]})
    return EXIT_OK


def cmd_policy(args) -> int:
    repo = repo_from_args(args)
    emit(args, {"ok": True, "policy": load_policy(repo), "summary": "policy loaded"})
    return EXIT_OK


def emit(args, data: dict) -> None:
    if getattr(args, "json", False):
        print(json.dumps(data, indent=2, ensure_ascii=True))
    else:
        summary = data.get("summary")
        if summary:
            print(summary)
        else:
            print(json.dumps(data, indent=2, ensure_ascii=False))


# ---------------------------------------------------------------------------
# argparse
# ---------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--repo", default=argparse.SUPPRESS, help="repo root (default: discovered from this file)")
    common.add_argument("--json", action="store_true", default=argparse.SUPPRESS, help="emit one JSON object on stdout")

    parser = argparse.ArgumentParser(prog="factory", description="Repo-local software factory CLI.",
                                     parents=[common])
    parser.add_argument("--version", action="version", version=f"factory {VERSION}")
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("doctor", parents=[common], help="check environment and prerequisites")
    p.set_defaults(func=cmd_doctor)

    p = sub.add_parser("status", parents=[common], help="show cases, runs, leases, hold")
    p.add_argument("--write", action="store_true", help="also write factory/STATUS.md")
    p.set_defaults(func=cmd_status)

    case = sub.add_parser("case", parents=[common], help="case ledger")
    csub = case.add_subparsers(dest="case_command", required=True)
    p = csub.add_parser("new", parents=[common], help="create a case")
    p.add_argument("--title", required=True)
    p.add_argument("--severity", default="P2", choices=["P0", "P1", "P2", "P3"])
    p.add_argument("--lane", default="unit", choices=["unit", "shader", "smoke", "core", "full", "integration", "gfx", "opt", "gpu", "refactor"])
    p.add_argument("--risk", default="low", choices=["low", "high"])
    p.add_argument("--scope", action="append", default=[])
    p.add_argument("--check", action="append", default=[])
    p.add_argument("--fingerprint", default="")
    p.add_argument("--note", default="")
    p.add_argument("--needs-owner", action="store_true")
    p.set_defaults(func=cmd_case_new)
    p = csub.add_parser("list", parents=[common])
    p.add_argument("--state", default="")
    p.add_argument("--lane", default="")
    p.set_defaults(func=cmd_case_list)
    p = csub.add_parser("show", parents=[common])
    p.add_argument("--id", required=True, dest="id")
    p.set_defaults(func=cmd_case_show)
    p = csub.add_parser("update", parents=[common])
    p.add_argument("--id", required=True, dest="id")
    p.add_argument("--state", default="", choices=[""] + CASE_STATES)
    p.add_argument("--note", default="")
    p.add_argument("--owner", default="")
    p.add_argument("--severity", default="", choices=["", "P0", "P1", "P2", "P3"])
    p.add_argument("--needs-owner", action="store_true")
    p.add_argument("--clear-needs-owner", action="store_true")
    p.set_defaults(func=cmd_case_update)
    p = csub.add_parser("close", parents=[common],
                        help="cancel a case (accept is the only path to done)")
    p.add_argument("--id", required=True, dest="id")
    p.add_argument("--note", default="")
    p.add_argument("--owner", default="owner")
    p.set_defaults(func=cmd_case_close)
    p = csub.add_parser("attach", parents=[common], help="attach evidence (capture/log/json) to a case")
    p.add_argument("--id", required=True, dest="id")
    p.add_argument("--file", required=True, help="artifact path (copied to factory/evidence/<case>/)")
    p.add_argument("--kind", default="", choices=["", "pix", "log", "json", "file"])
    p.add_argument("--label", default="")
    p.add_argument("--run", default="")
    p.add_argument("--note", default="")
    p.set_defaults(func=cmd_case_attach)
    p = csub.add_parser("accept", parents=[common], help="accept a case only with a passing evidence run")
    p.add_argument("--id", required=True, dest="id")
    p.add_argument("--run", required=True)
    p.add_argument("--candidate", default="", help="require the run provenance head to match this commit")
    p.add_argument("--note", default="")
    p.set_defaults(func=cmd_case_accept)

    p = sub.add_parser("next", parents=[common], help="pick the next workable case, owner queue excluded")
    p.set_defaults(func=cmd_next)

    p = sub.add_parser("dispatch", parents=[common],
                       help="build a bounded fixer/verifier packet for a case (controller dispatcher)")
    p.add_argument("--case", required=True, dest="case_id")
    p.add_argument("--role", required=True, choices=["fixer", "verifier"])
    p.add_argument("--owner", default="")
    p.add_argument("--branch", default="")
    p.add_argument("--candidate", default="")
    p.set_defaults(func=cmd_dispatch)

    lease = sub.add_parser("lease", parents=[common], help="GPU/client leases shared by worktrees")
    lsub = lease.add_subparsers(dest="lease_command", required=True)
    p = lsub.add_parser("acquire", parents=[common])
    p.add_argument("--kind", required=True, choices=["gpu", "client"])
    p.add_argument("--owner", default="factory")
    p.add_argument("--ttl", type=int, default=7200)
    p.add_argument("--note", default="")
    p.set_defaults(func=cmd_lease_acquire)
    p = lsub.add_parser("renew", parents=[common])
    p.add_argument("--kind", required=True, choices=["gpu", "client"])
    p.add_argument("--id", required=True)
    p.set_defaults(func=cmd_lease_renew)
    p = lsub.add_parser("release", parents=[common])
    p.add_argument("--kind", required=True, choices=["gpu", "client"])
    p.add_argument("--id", required=True)
    p.set_defaults(func=cmd_lease_release)
    p = lsub.add_parser("status", parents=[common])
    p.add_argument("--kind", default="", choices=["", "gpu", "client"])
    p.set_defaults(func=cmd_lease_status)

    client = sub.add_parser("client", parents=[common],
                            help="user hold, PID-scoped factory client, client state")
    clsub = client.add_subparsers(dest="client_command", required=True)
    p = clsub.add_parser("hold", parents=[common])
    p.add_argument("--reason", default="user is playing")
    p.set_defaults(func=cmd_client_hold)
    p = clsub.add_parser("release", parents=[common])
    p.set_defaults(func=cmd_client_release)
    p = clsub.add_parser("status", parents=[common])
    p.set_defaults(func=cmd_client_status)
    p = clsub.add_parser("launch", parents=[common], help="launch the dedicated factory client (PID-scoped)")
    p.add_argument("--instance", default="", help="must be the policy factory instance")
    p.add_argument("--state", default="", help="client ownership state file")
    p.add_argument("--timeout", type=int, default=300)
    p.add_argument("--allow-unleased", action="store_true",
                   help="diagnostic only: bypass the client lease requirement")
    p.set_defaults(func=cmd_client_launch)
    p = clsub.add_parser("template", parents=[common],
                         help="capture a sanitized offline-launch template from the running factory client")
    p.add_argument("--instance", default="", help="must be the policy factory instance")
    p.add_argument("--out", default="", help="template path (default factory/offline-launch.json)")
    p.set_defaults(func=cmd_client_template)
    p = clsub.add_parser("stop", parents=[common], help="stop only PIDs recorded by the factory client state")
    p.add_argument("--instance", default="", help="must be the policy factory instance")
    p.add_argument("--state", default="")
    p.add_argument("--timeout", type=int, default=120)
    p.set_defaults(func=cmd_client_stop)

    world = sub.add_parser("world", parents=[common],
                           help="resettable benchmark world template (snapshot/install/status)")
    wsub = world.add_subparsers(dest="world_command", required=True)
    for wname in ("status", "install", "snapshot"):
        p = wsub.add_parser(wname, parents=[common])
        p.add_argument("--world", default="FrozenAB2")
        p.set_defaults(func=cmd_world)

    instance = sub.add_parser("instance", parents=[common],
                              help="dedicated factory Prism instance")
    isub = instance.add_subparsers(dest="instance_command", required=True)
    p = isub.add_parser("status", parents=[common])
    p.set_defaults(func=cmd_instance_status)
    p = isub.add_parser("provision", parents=[common],
                        help="copy the user instance into the dedicated factory instance, excluding the user save")
    p.add_argument("--from", dest="from_instance", default="")
    p.add_argument("--to", dest="to_instance", default="")
    p.add_argument("--force", action="store_true")
    p.set_defaults(func=cmd_instance_provision)

    run = sub.add_parser("run", parents=[common], help="detached evaluation runs")
    rsub = run.add_subparsers(dest="run_command", required=True)
    p = rsub.add_parser("start", parents=[common])
    p.add_argument("--tier", required=True, choices=["unit", "shader", "smoke", "core", "full", "integration", "gfx", "opt", "gpu"])
    p.add_argument("--case", default=None)
    p.add_argument("--include-gpu", action="store_true")
    p.set_defaults(func=cmd_run_start)
    p = rsub.add_parser("status", parents=[common])
    p.add_argument("--id", required=True)
    p.set_defaults(func=cmd_run_status)
    p = rsub.add_parser("wait", parents=[common])
    p.add_argument("--id", required=True)
    p.add_argument("--timeout", type=float, default=1800)
    p.set_defaults(func=cmd_run_wait)
    p = rsub.add_parser("list", parents=[common])
    p.set_defaults(func=cmd_run_list)
    p = rsub.add_parser("logs", parents=[common])
    p.add_argument("--id", required=True)
    p.add_argument("--step", default="")
    p.add_argument("--tail", type=int, default=8000)
    p.set_defaults(func=cmd_run_logs)
    p = rsub.add_parser("report", parents=[common])
    p.add_argument("--id", required=True)
    p.add_argument("--markdown", action="store_true")
    p.set_defaults(func=cmd_run_report)
    p = rsub.add_parser("cancel", parents=[common])
    p.add_argument("--id", required=True)
    p.set_defaults(func=cmd_run_cancel)

    p = sub.add_parser("tick", parents=[common], help="run the unit sensor, then create/update cases")
    p.add_argument("--tier", default="unit", choices=["unit", "shader", "smoke", "core", "full", "integration", "gfx", "opt", "gpu"])
    p.add_argument("--case", default=None)
    p.add_argument("--include-gpu", action="store_true")
    p.add_argument("--timeout", type=float, default=1800)
    p.set_defaults(func=cmd_tick)

    p = sub.add_parser("check-static", parents=[common], help="run static checks only")
    p.set_defaults(func=cmd_check_static)

    p = sub.add_parser("selftest", parents=[common], help="run factory CLI tests")
    p.set_defaults(func=cmd_selftest)

    p = sub.add_parser("gc", parents=[common], help="prune old run artifacts")
    p.add_argument("--days", type=int, default=0)
    p.add_argument("--apply", action="store_true")
    p.set_defaults(func=cmd_gc)

    p = sub.add_parser("context", parents=[common], help="measure the agent context footprint")
    p.set_defaults(func=cmd_context)

    p = sub.add_parser("policy", parents=[common], help="print factory policy")
    p.set_defaults(func=cmd_policy)

    # internal detached runner
    p = sub.add_parser("__run_exec", parents=[common])
    p.add_argument("--run-id", required=True)
    p.set_defaults(func=run_exec)

    return parser


def normalize_windows_powershell_env() -> None:
    """Keep PowerShell 5.1 module discovery working when the CLI is launched from pwsh 7.

    A pwsh 7 parent exports its own module directories ahead of the Windows PowerShell
    5.1 ones.  Child ``powershell.exe`` processes then try to autoload cmdlets such as
    ``Get-FileHash`` from the PowerShell 7 module set and fail with
    ``CommandNotFoundException``.  The factory always drives Windows PowerShell 5.1, so
    strip the PowerShell 7 roots and make sure the two 5.1 roots remain present.
    """
    if os.name != "nt":
        return
    raw = os.environ.get("PSModulePath", "")
    kept: list[str] = []
    for part in raw.split(os.pathsep):
        if not part:
            continue
        lowered = part.replace("/", "\\").lower()
        if "\\powershell\\7\\" in lowered or "microsoft.powershell_7" in lowered:
            continue
        if part.lower() not in {item.lower() for item in kept}:
            kept.append(part)
    program_files = os.environ.get("ProgramFiles", r"C:\Program Files")
    system_root = os.environ.get("SystemRoot", r"C:\Windows")
    for fallback in (
        os.path.join(program_files, "WindowsPowerShell", "Modules"),
        os.path.join(system_root, "System32", "WindowsPowerShell", "v1.0", "Modules"),
    ):
        if fallback.lower() not in {item.lower() for item in kept}:
            kept.append(fallback)
    os.environ["PSModulePath"] = os.pathsep.join(kept)


def main(argv=None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass
    normalize_windows_powershell_env()
    parser = build_parser()
    args = parser.parse_args(argv)
    if not hasattr(args, "repo"):
        args.repo = ""
    if not hasattr(args, "json"):
        args.json = False
    env_repo = Path(args.repo).resolve() if getattr(args, "repo", None) else ROOT
    if (env_repo / "factory").is_dir():
        try:
            load_local_env(env_repo)
        except FactoryError:
            pass
    try:
        return int(args.func(args) or 0)
    except FactoryError as exc:
        payload = {"ok": False, "error": exc.message, "code": exc.code, "detail": exc.detail}
        print(json.dumps(payload, indent=2, ensure_ascii=True) if args.json else f"factory: {exc.message}", file=sys.stdout if args.json else sys.stderr)
        return exc.code
    except KeyboardInterrupt:
        return EXIT_REFUSED
    except Exception as exc:
        payload = {"ok": False, "error": f"{type(exc).__name__}: {exc}", "code": EXIT_INTERNAL}
        print(json.dumps(payload, indent=2, ensure_ascii=True) if args.json else f"factory: {exc}", file=sys.stdout if args.json else sys.stderr)
        return EXIT_INTERNAL


if __name__ == "__main__":
    raise SystemExit(main())
