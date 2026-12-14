#!/usr/bin/env python3
"""showroom.py - reproducible 1440p all-on showroom for Redstone Renderer.

Subcommands
  plan         print launch groups, rows and exact bench.ps1 commands; launches nothing
  materialize  write the per-launch scenario JSONs from the showroom manifest
  run          materialize into a run dir, call scripts/bench.ps1 once per launch, write the report
  report       rebuild report.md / run.json / contact sheets offline from a run dir
  selftest     offline unit test with synthetic rows/images and synthetic diag logs (no client)

The showroom never edits renderer defaults and never claims visual superiority.  It
measures the shipped all-on profile at 2560x1440 against explicit ablations and
produces a labeled + blind contact sheet for the user review described in
docs/SHOWROOM-AMD-REDSTONE.md.

Latched axes (amd_fg, hdr, render_scale) are set through bench.ps1 -Overrides at
launch; the scenario rows only toggle live keys (rt_shadows, rt_denoise,
rt_hand_denoise, rt_nrc, and the pinned experimental switches kept at 0).

Only Pillow is needed for the report; run/plan work with the standard library.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import math
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "bench" / "showroom" / "showroom-1440p.json"
BENCH = ROOT / "bench"
REFERENCES = ROOT / "bench" / "showroom" / "references.json"
RUBRIC = ROOT / "bench" / "showroom" / "rubric.json"
REPORT_SCHEMA = "redstone-showroom-report/1"


# ---------------------------------------------------------------------------
# small helpers
# ---------------------------------------------------------------------------

def now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def read_json(path: Path):
    with Path(path).open(encoding="utf-8") as fh:
        return json.load(fh)


def write_json(path: Path, obj) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def sanitize(s: str) -> str:
    return re.sub(r"[^A-Za-z0-9._-]", "-", s or "s") or "s"


def r6(x):
    if x is None:
        return None
    try:
        if math.isnan(x) or math.isinf(x):
            return None
    except TypeError:
        return x
    return round(float(x), 6)


def fmt_num(x, nd=3, dash="-"):
    if x is None:
        return dash
    try:
        return f"{float(x):.{nd}f}"
    except (TypeError, ValueError):
        return str(x)


def fmt_pct(x, nd=1, sign=True):
    if x is None:
        return "-"
    return (f"{float(x):+.{nd}f}%" if sign else f"{float(x):.{nd}f}%")


def fmt_pp(x, nd=2):
    if x is None:
        return "-"
    return f"{float(x):+.{nd}f} pp"


def parse_list(spec: str | None, all_names: list[str], what: str) -> list[str]:
    if not spec:
        return list(all_names)
    wanted = [s.strip() for s in spec.split(",") if s.strip()]
    unknown = [s for s in wanted if s not in all_names]
    if unknown:
        raise SystemExit(f"unknown {what}: {', '.join(unknown)} (valid: {', '.join(all_names)})")
    seen = []
    for s in wanted:
        if s not in seen:
            seen.append(s)
    return seen


def parse_overrides(s: str | None) -> dict[str, str]:
    out: dict[str, str] = {}
    for part in (s or "").split(";"):
        part = part.strip()
        if not part:
            continue
        k, _, v = part.partition("=")
        out[k.strip()] = v.strip()
    return out


def git_commit() -> str:
    try:
        p = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(ROOT),
                           capture_output=True, text=True, timeout=15)
        return p.stdout.strip() if p.returncode == 0 else ""
    except Exception:
        return ""


def load_manifest(path: str | Path) -> dict:
    m = read_json(Path(path))
    validate_manifest(m)
    return m


def validate_manifest(m: dict) -> None:
    if m.get("schema") != "redstone-showroom/1":
        raise SystemExit(f"unsupported manifest schema: {m.get('schema')!r}")
    for k in ("target", "defaults", "profile_pins", "poses", "states", "launches"):
        if k not in m:
            raise SystemExit(f"manifest missing {k}")
    names = list(m["launches"][i]["name"] for i in range(len(m["launches"])))
    if len(names) != len(set(names)):
        raise SystemExit("duplicate launch name")
    for pname, p in m["poses"].items():
        pose = p.get("pose")
        if not isinstance(pose, list) or len(pose) < 3:
            raise SystemExit(f"pose {pname}: pose must be [x,y,z(,yaw(,pitch))]")
        if "time" not in p:
            raise SystemExit(f"pose {pname}: missing time")
        if "commands" in p and not (isinstance(p["commands"], list)
                                    and all(isinstance(c, str) for c in p["commands"])):
            raise SystemExit(f"pose {pname}: commands must be a list of strings")
        for rname, roi in (p.get("rois") or {}).items():
            box = roi.get("box")
            if not (isinstance(box, list) and len(box) == 4 and
                    all(0.0 <= float(v) <= 1.0 for v in box) and
                    box[2] > box[0] and box[3] > box[1]):
                raise SystemExit(f"pose {pname} roi {rname}: bad normalized box {box!r}")
    for launch in m["launches"]:
        if not launch.get("states"):
            raise SystemExit(f"launch {launch.get('name')}: no states")
        for s in launch["states"]:
            if s not in m["states"]:
                raise SystemExit(f"launch {launch['name']}: unknown state {s}")
        for part in parse_overrides(launch.get("overrides", "")):
            if part not in ("amd_fg", "hdr", "render_scale", "hud_native"):
                raise SystemExit(f"launch {launch['name']}: unsupported latched override {part}")
    for s, st in m["states"].items():
        for k in st.get("profile", {}):
            if k in ("amd_fg", "hdr", "render_scale"):
                raise SystemExit(
                    f"state {s}: {k} is launch-latched and must not appear in a row profile")
    for s in m.get("pairs", []):
        if s not in m["states"]:
            raise SystemExit(f"pairs: unknown state {s}")
    for s in m.get("canonicalStateOrder", []):
        if s not in m["states"]:
            raise SystemExit(f"canonicalStateOrder: unknown state {s}")
    for rd in m.get("required_diag", []):
        if not rd.get("pattern"):
            raise SystemExit("required_diag entry missing pattern")
        try:
            re.compile(rd["pattern"])
        except re.error as exc:
            raise SystemExit(f"required_diag bad regex: {exc}")
    if not all((m["target"].get("width"), m["target"].get("height"))):
        raise SystemExit("manifest target width/height missing")


def harness_live_keys() -> set[str]:
    """Live per-row profile keys the bench entrypoint actually applies in this checkout."""
    src = ROOT / "java-mod" / "src" / "main" / "java" / "com" / "xgdt" / "dx12" / "bench" / "Dx12BenchEntrypoint.java"
    if not src.is_file():
        return set()
    text = src.read_text(encoding="utf-8", errors="replace")
    return set(re.findall(r'case\s+"([a-z0-9_]+)"\s*->\s*cfg\.set', text))


def harness_override_keys() -> set[str]:
    """Launch-latched keys bench.ps1 accepts through -Overrides."""
    src = ROOT / "scripts" / "bench.ps1"
    if not src.is_file():
        return set()
    text = src.read_text(encoding="utf-8", errors="replace")
    mm = re.search(r"\$profileKeys\s*=\s*\[ordered\]@\{(.*?)\n\}", text, re.S)
    if not mm:
        return set()
    return set(re.findall(r"'([a-z0-9_]+)'\s*=", mm.group(1)))


def manifest_live_keys(m: dict) -> list[str]:
    keys = list(m.get("profile_pins", {}).keys())
    for st in m.get("states", {}).values():
        for k in st.get("profile", {}).keys():
            if k not in keys:
                keys.append(k)
    return keys


def manifest_override_keys(m: dict) -> list[str]:
    keys: list[str] = []
    for launch in m.get("launches", []):
        for k in parse_overrides(launch.get("overrides", "")):
            if k not in keys:
                keys.append(k)
    return keys


def unavailable_reasons(m: dict) -> list[str]:
    """Why this manifest cannot be run by the current checkout (empty = runnable)."""
    reasons: list[str] = []
    live = harness_live_keys()
    if not live:
        return ["cannot read live profile keys from Dx12BenchEntrypoint.java"]
    for k in manifest_live_keys(m):
        if k == "gbuffer":
            continue  # inert, tolerated
        if k not in live:
            reasons.append(f"live profile key '{k}' is not accepted by Dx12BenchEntrypoint.java")
    ov = harness_override_keys()
    if not ov:
        return reasons + ["cannot read -Overrides keys from scripts/bench.ps1"]
    for k in manifest_override_keys(m):
        if k not in ov:
            reasons.append(f"latched override '{k}' is not accepted by scripts/bench.ps1 -Overrides")
    return reasons


# ---------------------------------------------------------------------------
# planning / materializing
# ---------------------------------------------------------------------------

def launch_by_name(m: dict, name: str) -> dict:
    for launch in m["launches"]:
        if launch["name"] == name:
            return launch
    raise SystemExit(f"unknown launch: {name}")


def build_launch_rows(m: dict, launch: dict, poses: list[str],
                      warmup: int | None = None, samples: int | None = None) -> list[dict]:
    rows = []
    for state_name in launch["states"]:
        st = m["states"][state_name]
        for pose_name in poses:
            p = m["poses"][pose_name]
            row = {
                "id": f"{pose_name}-{state_name}",
                "pose": p["pose"],
                "time": p["time"],
                "samples": int(samples if samples is not None else m["defaults"]["samples"]),
                "warmup": int(warmup if warmup is not None else m["defaults"]["warmup"]),
                "capture": True,
                "profile": {**m["profile_pins"], **st.get("profile", {})},
            }
            cmds = list(p.get("commands") or [])
            if m["defaults"].get("freezeTicks", True):
                cmds.append("tick freeze")
            if cmds:
                row["commands"] = cmds
            rows.append(row)
    return rows


def scenario_doc(m: dict, launch: dict, poses: list[str],
                 warmup: int | None = None, samples: int | None = None) -> dict:
    rows = build_launch_rows(m, launch, poses, warmup, samples)
    return {
        "_comment": (
            f"GENERATED by scripts/showroom.py from bench/showroom/showroom-1440p.json; "
            f"launch={launch['name']} latched-overrides={launch.get('overrides') or '(none)'}. "
            "Do not hand-edit: change the manifest and re-run `python scripts/showroom.py materialize`. "
            "Rows toggle only live keys; amd_fg/hdr/render_scale come from bench.ps1 -Overrides at launch."),
        "settle": "stable",
        "pose": rows[0]["pose"],
        "profile": m["profile_pins"],
        "scenarios": rows,
    }


def plan_rows(m: dict, launches: list[str], poses: list[str]) -> list[dict]:
    out = []
    for name in launches:
        launch = launch_by_name(m, name)
        for state in launch["states"]:
            for pose in poses:
                out.append({"id": f"{pose}-{state}", "pose": pose, "state": state,
                            "launch": name, "time": m["poses"][pose]["time"]})
    return out


def bench_command(m: dict, run_dir: Path, run_id: str, launch: dict,
                  args, build_this: bool) -> tuple[list[str], str]:
    tag = sanitize(f"{run_id}-{launch['name']}")
    scen = run_dir / "scenarios" / f"{launch['name']}.json"
    max_fps = int(args.max_fps if getattr(args, "max_fps", None) else m["target"]["maxFps"])
    cmd = [
        "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
        "-File", str(ROOT / "scripts" / "bench.ps1"),
        "-Mode", "matrix",
        "-Scenarios", str(scen),
        "-Tag", tag,
        "-WinWidth", str(m["target"]["width"]),
        "-WinHeight", str(m["target"]["height"]),
        "-MaxFps", str(max_fps),
        "-NoReport",
        "-TimeoutSec", str(getattr(args, "timeout_sec", 900)),
    ]
    if not build_this:
        cmd.append("-NoBuild")
    dll_path = getattr(args, "dll_path", "") or ""
    if dll_path:
        cmd += ["-DllPath", str(Path(dll_path))]
    if launch.get("overrides"):
        cmd += ["-Overrides", launch["overrides"]]
    instance_id = getattr(args, "instance_id", "") or ""
    if instance_id:
        cmd += ["-InstanceId", instance_id]
    if getattr(args, "pid_scoped", False):
        state_file = ROOT / "factory" / "tmp" / f"{tag}-state.json"
        state_file.parent.mkdir(parents=True, exist_ok=True)
        cmd += ["-PidScoped", "-ClientStateFile", str(state_file)]
    for extra in (getattr(args, "bench_arg", None) or []):
        cmd.append(extra)
    return cmd, tag


def cmd_plan(args) -> int:
    m = load_manifest(args.manifest)
    launch_names = parse_list(args.launches, [l["name"] for l in m["launches"]], "launches")
    pose_names = parse_list(args.poses, list(m["poses"].keys()), "poses")
    print(f"showroom: {m['title']}  ({m['target']['width']}x{m['target']['height']} "
          f"render_scale={m['target']['renderScale']} maxFps={m['target']['maxFps']} world={m['world']})")
    print(f"suite   : {m.get('suite', '?')}  maturity={m.get('maturity', '?')}")
    unavail = unavailable_reasons(m)
    if unavail:
        print("AVAILABILITY: UNAVAILABLE on this build (run will refuse unless --allow-unavailable):")
        for r in unavail:
            print(f"  - {r}")
    else:
        print("AVAILABILITY: all manifest keys are accepted by this checkout")
    total = 0
    for name in launch_names:
        launch = launch_by_name(m, name)
        rows = build_launch_rows(m, launch, pose_names, args.warmup, args.samples)
        total += len(rows)
        over = launch.get("overrides") or "(none)"
        print(f"\n== launch {name}: {len(rows)} rows, overrides '{over}' ==")
        print(f"   states: {', '.join(launch['states'])}")
        print("   rows  : " + ", ".join(r["id"] for r in rows))
        # exact command shape (tag placeholder is the run id + launch name)
        dummy = argparse.Namespace(max_fps=getattr(args, "max_fps", None), timeout_sec=900,
                                   dll_path="", instance_id="DX12-26.4-factory",
                                   pid_scoped=True, bench_arg=None)
        cmd, tag = bench_command(m, ROOT / "bench" / "showroom" / "runs" / "RUNID", "RUNID", launch, dummy, True)
        print("   cmd   : " + " ".join(f'"{c}"' if " " in c else c for c in cmd))
    print(f"\nrows per full run: {total}; launches: {len(launch_names)}")
    return 0


def cmd_materialize(args) -> int:
    m = load_manifest(args.manifest)
    launch_names = parse_list(args.launches, [l["name"] for l in m["launches"]], "launches")
    pose_names = parse_list(args.poses, list(m["poses"].keys()), "poses")
    out = Path(args.out) if args.out else (ROOT / "bench" / "showroom" / "scenarios" / str(m.get("suite") or "default"))
    out.mkdir(parents=True, exist_ok=True)
    for name in launch_names:
        launch = launch_by_name(m, name)
        doc = scenario_doc(m, launch, pose_names, args.warmup, args.samples)
        path = out / f"{name}.json"
        write_json(path, doc)
        print(f"wrote {path} ({len(doc['scenarios'])} rows)")
    return 0


# ---------------------------------------------------------------------------
# diag log analysis
# ---------------------------------------------------------------------------

RE_FSR4 = re.compile(r"\[dx12-fsr\]\s+blit-path dispatch ok #\d+:\s+src=(\d+)x(\d+)\s+out=(\d+)x(\d+)")
RE_RT_SHADOW = re.compile(r"(?:rt-shadow ok #\d+|rt-shadow first dispatch):\s*(\d+)x(\d+).*?spp=(\d+)")
RE_RR = re.compile(r"\[rt-denoise\]\s+dispatch ok:\s*(\d+)x(\d+)\s+route=([^\s]+).*?provider='([^']+)'")
RE_FG = re.compile(r"\[dx12-fg\]\s+stats:.*?rendered=(\d+)\s+generated=(\d+)\s+presented=(\d+).*?"
                   r"prepareFail=(\d+)\s+uplift=([0-9.]+)x")
RE_FG_INTERP = re.compile(r"\[dx12-fg\]\s+stats:.*?interpolation=(\w+)")
RE_NRC_METRIC = re.compile(r"\[dx12-nrc-gi\]\s+metric\b")
RE_HDR_PRESENT = re.compile(r"\[dx12-blit\]\s+present mode:\s+hdr=(\d+)\s+paperWhite=(\d+).*?variant=(\S+)")
RE_SURFACE_CREATE = re.compile(r"\[dx12-native\]\s+createSurface ok[^\n]*?initial=(\d+)x(\d+)[^\n]*?fmt=(\d+)\s+hdr=(\d+)")
RE_SURFACE_CONFIGURE = re.compile(r"\[dx12-native\]\s+configureSurface ok[^\n]*?\s(\d+)x(\d+)\s+mode=")
RE_FI_HDR = re.compile(r"\[dx12-hdr\]\s+FI swapchain:\s+([^\n]+)")
RE_PRESENT = re.compile(r"presentSurface:\s+idx=\d+\s+sync=(\d+)\s+flags=(\d+)")
RE_FATAL = re.compile(
    r"DEVICE_REMOVED|DEVICE_HUNG|DXGI_ERROR_DEVICE|OutOfMemory|E_OUTOFMEMORY|device removed|"
    r"device lost|panicked at|Access violation|STATUS_ACCESS_VIOLATION", re.I)
RE_WARN = re.compile(r"\[dx12-native\][^\n]*\bOCCLUDED\b|\bWARN\b|\bERROR\b")


def analyze_diag(text: str) -> dict:
    out: dict = {}
    m_fsr = RE_FSR4.findall(text)
    out["fsr4_blit"] = {
        "count": len(m_fsr),
        "last": ({"src": f"{m_fsr[-1][0]}x{m_fsr[-1][1]}",
                  "out": f"{m_fsr[-1][2]}x{m_fsr[-1][3]}"} if m_fsr else None),
    }
    m_rt = RE_RT_SHADOW.findall(text)
    out["rt_shadow"] = {"count": len(m_rt),
                        "last": ({"size": f"{m_rt[-1][0]}x{m_rt[-1][1]}",
                                  "spp": int(m_rt[-1][2])} if m_rt else None)}
    m_rr = RE_RR.findall(text)
    out["rr_dispatch"] = {"count": len(m_rr),
                          "last": ({"size": f"{m_rr[-1][0]}x{m_rr[-1][1]}",
                                    "route": m_rr[-1][2], "provider": m_rr[-1][3]} if m_rr else None)}
    m_fg = RE_FG.findall(text)
    interp = RE_FG_INTERP.findall(text)
    out["fg_stats"] = {
        "count": len(m_fg),
        "last": ({"rendered": int(m_fg[-1][0]), "generated": int(m_fg[-1][1]),
                  "presented": int(m_fg[-1][2]), "prepareFail": int(m_fg[-1][3]),
                  "uplift": m_fg[-1][4], "interpolation": (interp[-1] if interp else None)}
                 if m_fg else None),
    }
    out["nrc_metric"] = {"count": len(RE_NRC_METRIC.findall(text))}
    m_hdr = RE_HDR_PRESENT.findall(text)
    out["hdr_present"] = {"count": len(m_hdr),
                          "last": ({"hdr": int(m_hdr[-1][0]), "paperWhite": int(m_hdr[-1][1]),
                                    "variant": m_hdr[-1][2]} if m_hdr else None)}
    m_surf = RE_SURFACE_CREATE.findall(text)
    out["surface_create"] = {"count": len(m_surf),
                             "last": ({"initial": f"{m_surf[-1][0]}x{m_surf[-1][1]}",
                                       "fmt": int(m_surf[-1][2]), "hdr": int(m_surf[-1][3])}
                                      if m_surf else None)}
    m_conf = RE_SURFACE_CONFIGURE.findall(text)
    out["surface_configure"] = {"count": len(m_conf),
                                "last": ({"size": f"{m_conf[-1][0]}x{m_conf[-1][1]}"} if m_conf else None)}
    m_fi = RE_FI_HDR.findall(text)
    out["fi_hdr"] = {"count": len(m_fi), "last": (m_fi[-1] if m_fi else None)}
    pres = RE_PRESENT.findall(text)
    out["present"] = {"count": len(pres),
                      "last_sync": (int(pres[-1][0]) if pres else None)}
    # Experimental / path-traced selectors (informational evidence; not required by the
    # hybrid suite). The ultimate suite's required_diag entry is evaluated separately.
    out["rt_lighting"] = {"count": len(re.findall(r"\[rt-lighting\]\s+(?:radiance ok|first dispatch)", text))}
    out["rt_reflection"] = {"count": len(re.findall(r"\[rt-reflection\]\s+(?:ok|first dispatch ok)", text))}
    out["rt_water"] = {"count": len(re.findall(r"\[rt-water\]\s+TLAS rebuild", text))}
    out["rtx_sky"] = {"count": len(re.findall(r"rtx_sky first pass ok", text))}
    out["path_trace_lines"] = len(re.findall(r"(?i)path[ _-]?trac", text))
    fatals = [ln.strip() for ln in text.splitlines() if RE_FATAL.search(ln)]
    out["fatal_hits"] = {"count": len(fatals), "samples": fatals[:5]}
    out["lines"] = len(text.splitlines())
    return out


def diag_snapshot(offset: int | None) -> tuple[int, str]:
    """Return (offset_before, appended_text) for the workspace diag sink."""
    path = ROOT / "dll-diag.log"
    if not path.exists():
        return 0, ""
    try:
        size = path.stat().st_size
        start = offset if (offset is not None and 0 <= offset <= size) else 0
        with path.open("rb") as fh:
            fh.seek(start)
            data = fh.read()
        return start, data.decode("utf-8", "replace")
    except Exception as exc:  # noqa: BLE001
        return 0, f"[showroom] diag read failed: {exc!r}\n"


# ---------------------------------------------------------------------------
# image metrics (Pillow only; no numpy dependency)
# ---------------------------------------------------------------------------

def _pil():
    from PIL import Image, ImageChops, ImageFilter, ImageStat, ImageDraw, ImageFont  # noqa: F401
    return (Image, ImageChops, ImageFilter, ImageStat, ImageDraw, ImageFont)


def _pct(hist: list[int], q: float) -> float:
    total = sum(hist)
    if total <= 0:
        return 0.0
    target = q * total
    acc = 0
    for i, c in enumerate(hist):
        acc += c
        if acc >= target:
            return float(i)
    return 255.0


def _metrics_from_images(pil, rgb, luma) -> dict:
    Image, ImageChops, ImageFilter, ImageStat = pil[0], pil[1], pil[2], pil[3]
    w, h = rgb.size
    ls = ImageStat.Stat(luma)
    hist = luma.histogram()
    n = max(1, w * h)
    r, g, b = rgb.split()
    sat = rgb.convert("HSV").getchannel("S")
    dx = ImageChops.difference(luma, ImageChops.offset(luma, 1, 0))
    dy = ImageChops.difference(luma, ImageChops.offset(luma, 0, 1))
    hf = ImageChops.difference(luma, luma.filter(ImageFilter.GaussianBlur(1.5)))
    return {
        "width": w, "height": h,
        "luma_mean": r6(ls.mean[0] / 255.0),
        "luma_std": r6(ls.stddev[0] / 255.0),
        "luma_p01": r6(_pct(hist, 0.01) / 255.0),
        "luma_p50": r6(_pct(hist, 0.50) / 255.0),
        "luma_p99": r6(_pct(hist, 0.99) / 255.0),
        "clipped_dark": r6(sum(hist[:6]) / n),
        "clipped_bright": r6(sum(hist[250:]) / n),
        "sat_mean": r6(ImageStat.Stat(sat).mean[0] / 255.0),
        "r_mean": r6(ImageStat.Stat(r).mean[0] / 255.0),
        "g_mean": r6(ImageStat.Stat(g).mean[0] / 255.0),
        "b_mean": r6(ImageStat.Stat(b).mean[0] / 255.0),
        "grad_mean": r6((ImageStat.Stat(dx).mean[0] + ImageStat.Stat(dy).mean[0]) / 2.0 / 255.0),
        "hf_rms": r6(ImageStat.Stat(hf).rms[0] / 255.0),
    }


def _box_px(box, w, h):
    x0 = max(0, min(w - 1, int(round(float(box[0]) * w))))
    y0 = max(0, min(h - 1, int(round(float(box[1]) * h))))
    x1 = max(x0 + 1, min(w, int(round(float(box[2]) * w))))
    y1 = max(y0 + 1, min(h, int(round(float(box[3]) * h))))
    return (x0, y0, x1, y1)


def image_metrics(path: str | Path, rois: dict | None = None) -> dict:
    pil = _pil()
    Image = pil[0]
    with Image.open(path) as im:
        rgb = im.convert("RGB")
        luma = rgb.convert("L")
        out = _metrics_from_images(pil, rgb, luma)
        out["rois"] = {}
        for name, roi in (rois or {}).items():
            box = _box_px(roi["box"], rgb.width, rgb.height)
            crop = rgb.crop(box)
            cl = luma.crop(box)
            m = _metrics_from_images(pil, crop, cl)
            for k in ("width", "height"):
                m.pop(k, None)
            out["rois"][name] = m
    return out


def _diff_metrics(pil, pa, pb, box=None) -> dict:
    Image, ImageChops, _, ImageStat = pil[0], pil[1], pil[2], pil[3]
    with Image.open(pa) as ia, Image.open(pb) as ib:
        a = ia.convert("RGB")
        b = ib.convert("RGB")
        if a.size != b.size:
            return {"error": f"size mismatch {a.size} vs {b.size}"}
        if box is not None:
            a = a.crop(box)
            b = b.crop(box)
        la = a.convert("L")
        lb = b.convert("L")
        d = ImageChops.difference(la, lb)
        st = ImageStat.Stat(d)
        hist = d.histogram()
        n = max(1, d.width * d.height)
        return {"mae": r6(st.mean[0] / 255.0), "rms": r6(st.rms[0] / 255.0),
                "p95": r6(_pct(hist, 0.95) / 255.0), "p99": r6(_pct(hist, 0.99) / 255.0)}


def pair_image_delta(ma: dict, mb: dict, pa, pb, rois: dict) -> dict:
    """Delta from A (reference) to B (ablation), all in [0,1] units unless *_pct/pp."""
    pil = _pil()
    out: dict = {
        "luma_delta_pp": r6((mb["luma_mean"] - ma["luma_mean"]) * 100.0),
        "sat_delta_pp": r6((mb["sat_mean"] - ma["sat_mean"]) * 100.0),
        "grad_delta_pct": (r6(100.0 * (mb["grad_mean"] - ma["grad_mean"]) / ma["grad_mean"])
                           if ma["grad_mean"] else None),
        "hf_delta_pct": (r6(100.0 * (mb["hf_rms"] - ma["hf_rms"]) / ma["hf_rms"])
                         if ma["hf_rms"] else None),
        "full": _diff_metrics(pil, pa, pb),
        "rois": {},
    }
    for name, roi in (rois or {}).items():
        ra = ma.get("rois", {}).get(name)
        rb = mb.get("rois", {}).get(name)
        if not ra or not rb:
            continue
        w, h = ma["width"], ma["height"]
        box = _box_px(roi["box"], w, h)
        d = _diff_metrics(pil, pa, pb, box)
        d.update({
            "luma_delta_pp": r6((rb["luma_mean"] - ra["luma_mean"]) * 100.0),
            "luma_a": ra["luma_mean"], "luma_b": rb["luma_mean"],
            "hf_delta_pct": (r6(100.0 * (rb["hf_rms"] - ra["hf_rms"]) / ra["hf_rms"])
                             if ra["hf_rms"] else None),
            "grad_delta_pct": (r6(100.0 * (rb["grad_mean"] - ra["grad_mean"]) / ra["grad_mean"])
                               if ra["grad_mean"] else None),
            "sat_delta_pp": r6((rb["sat_mean"] - ra["sat_mean"]) * 100.0),
        })
        out["rois"][name] = d
    return out


# ---------------------------------------------------------------------------
# row annotations / validation
# ---------------------------------------------------------------------------

def series_mean_spread(text) -> tuple[float | None, float | None]:
    vals = []
    for tok in str(text or "").split():
        if "=" in tok:
            _, _, v = tok.partition("=")
            try:
                vals.append(float(v))
            except ValueError:
                pass
    if not vals:
        return None, None
    return r6(sum(vals) / len(vals)), r6(max(vals) - min(vals))


def expected_effective(m: dict, launch: dict, state: str) -> dict[str, str]:
    exp = {k: str(v) for k, v in m["profile_pins"].items()}
    exp.update({k: str(v) for k, v in m["states"][state].get("profile", {}).items()})
    exp.update(parse_overrides(launch.get("overrides", "")))
    exp.setdefault("render_scale", str(m["target"].get("renderScale", 67)))
    exp.setdefault("amd_fg", "1")
    exp.setdefault("hdr", "1")
    return exp


def resolve_capture(row: dict) -> Path | None:
    cap = row.get("capture") or {}
    p = cap.get("png") or ""
    if p and Path(p).is_file():
        return Path(p)
    if p:
        alt = BENCH / Path(p).name
        if alt.is_file():
            return alt
    tag = row.get("runTag") or ""
    rid = sanitize(str(row.get("id") or ""))
    if tag:
        alt = BENCH / f"matrix-{tag}-{rid}.png"
        if alt.is_file():
            return alt
    return None


def _num_eq(got: str, exp: str) -> bool:
    try:
        gf, ef = float(got), float(exp)
        if abs(ef) < 1.0 and abs(ef) not in (0.0, 1.0):
            return abs(gf - ef) <= 1e-3
        return abs(gf - ef) <= 1e-6
    except (TypeError, ValueError):
        return str(got) == str(exp)


def annotate_row(row: dict, exp: dict, m: dict, launch: dict, launch_meta: dict,
                 analysis: dict, metrics: dict | None, cap_path: Path | None) -> dict:
    state = exp["state"]
    pose = exp["pose"]
    p = m["poses"][pose]
    launch_info = launch_meta.get(launch["name"], {})
    max_fps = launch_info.get("maxFps") or m["target"]["maxFps"]
    gaps: list[dict] = []
    caveats: list[dict] = []

    def gap(kind, detail):
        gaps.append({"kind": kind, "detail": detail})

    def caveat(kind, detail):
        caveats.append({"kind": kind, "detail": detail})

    raw_mean, raw_spread = series_mean_spread(row.get("maskRaw"))
    hand_mean, hand_spread = series_mean_spread(row.get("maskHand"))
    den_mean, den_spread = series_mean_spread(row.get("maskResolved"))
    out = {
        "id": exp["id"], "launch": launch["name"], "pose": pose, "state": state,
        "time": exp["time"], "fps": row.get("fps"), "fpsValid": row.get("fpsValid"),
        "wallSec": row.get("wallSec"), "frames": row.get("frames"),
        "warmupFrames": row.get("warmupFrames"), "sampleCount": row.get("sampleCount"),
        "built": row.get("built"),
        "mask_raw_mean": raw_mean, "mask_raw_spread": raw_spread,
        "mask_hand_mean": hand_mean, "mask_hand_spread": hand_spread,
        "mask_resolved_mean": den_mean, "mask_resolved_spread": den_spread,
        "camPose": row.get("camPose"), "yaw": row.get("yaw"), "pitch": row.get("pitch"),
        "sunDeg": row.get("sunDeg"), "worldTime": row.get("worldTime"),
        "playerHealth": row.get("playerHealth"), "playerAlive": row.get("playerAlive"),
        "warnings": list(row.get("warnings") or []),
        "settle": {"mode": (row.get("settle") or {}).get("mode"),
                   "settled": (row.get("settle") or {}).get("settled"),
                   "timedOut": (row.get("settle") or {}).get("timedOut")},
        "effectiveConfig": row.get("effectiveConfig") or {},
        "build": row.get("build") or {},
        "capture": {"ok": (row.get("capture") or {}).get("ok"),
                    "png": str(cap_path) if cap_path else None,
                    "source": (row.get("capture") or {}).get("png")},
        "image": metrics,
        "gaps": gaps, "caveats": caveats,
    }

    # ---- capture chain ----
    if (row.get("capture") or {}).get("ok") is not True:
        gap("capture_not_ok", f"capture.ok={((row.get('capture') or {}).get('ok'))!r}")
    if cap_path is None:
        gap("capture_missing", f"no PNG found (row capture.png={(row.get('capture') or {}).get('png')!r})")
    elif metrics is not None:
        tw, th = int(m["target"]["width"]), int(m["target"]["height"])
        if (metrics["width"], metrics["height"]) != (tw, th):
            gap("capture_resolution",
                f"{metrics['width']}x{metrics['height']} != {tw}x{th}")
    # ---- fps / settle ----
    if row.get("fpsValid") is not True:
        gap("fps_invalid", f"fpsValid={row.get('fpsValid')!r}")
    else:
        try:
            fv = float(row.get("fps"))
            if max_fps and fv >= 0.98 * float(max_fps):
                caveat("near_fps_cap",
                       f"fps={fv:.1f} is >=98% of MaxFps={max_fps}: rendered throughput is at/near the option cap")
        except (TypeError, ValueError):
            pass
    settle = row.get("settle") or {}
    if settle.get("mode") == "stable" and (settle.get("settled") is False or settle.get("timedOut")):
        caveat("settle_not_converged",
               f"settle={settle.get('mode')} settled={settle.get('settled')} timedOut={settle.get('timedOut')}")
    # ---- config ----
    eff = row.get("effectiveConfig") or {}
    expected = expected_effective(m, launch, state)
    mismatches = []
    for k, ev in expected.items():
        gv = eff.get(k)
        if gv is None:
            mismatches.append(f"{k}: missing (expected {ev})")
        elif not _num_eq(str(gv), str(ev)):
            mismatches.append(f"{k}={gv} (expected {ev})")
    for mm in mismatches:
        gap("config_mismatch", mm)
    # ---- pose / time ----
    if row.get("worldTime") is not None and exp["time"] is not None:
        if int(row.get("worldTime")) != int(exp["time"]):
            gap("world_time_mismatch", f"worldTime={row.get('worldTime')} expected {exp['time']}")
    pp = p["pose"]
    exp_yaw = float(pp[3]) if len(pp) > 3 else 0.0
    exp_pitch = float(pp[4]) if len(pp) > 4 else 0.0
    try:
        if row.get("yaw") is not None and abs(float(row["yaw"]) - exp_yaw) > 1.0:
            gap("pose_yaw_drift", f"yaw={row.get('yaw')} expected {exp_yaw}")
        if row.get("pitch") is not None and abs(float(row["pitch"]) - exp_pitch) > 1.0:
            gap("pose_pitch_drift", f"pitch={row.get('pitch')} expected {exp_pitch}")
        cp = row.get("camPose") or ""
        parts = [float(x) for x in str(cp).split(",") if x.strip()]
        if len(parts) >= 3:
            if abs(parts[0] - float(pp[0])) > 0.5 or abs(parts[2] - float(pp[2])) > 0.5:
                gap("pose_xz_drift", f"camPose={cp} expected x/z={pp[0]}/{pp[2]}")
            if abs(parts[1] - float(pp[1])) > 0.5:
                caveat("feet_y_adjusted",
                       f"camPose y={parts[1]} differs from requested feet y={pp[1]} (standing surface)")
    except (TypeError, ValueError):
        caveat("pose_unparsed", f"camPose={row.get('camPose')!r}")
    # ---- player / masks / warnings ----
    if row.get("playerAlive") is False:
        gap("player_dead", "playerAlive=false")
    try:
        if row.get("playerHealth") is not None and float(row["playerHealth"]) < 20.0:
            caveat("player_low_health", f"playerHealth={row.get('playerHealth')}")
    except (TypeError, ValueError):
        pass
    rt_expected = int(str(expected.get("rt_shadows", "1")))
    if rt_expected and raw_mean is None and den_mean is None:
        gap("mask_stats_missing", "rt_shadows expected on but maskRaw/maskResolved series are empty")
    for w in (row.get("warnings") or []):
        caveat("harness_warning", str(w))
    # ---- build fingerprint ----
    b = row.get("build") or {}
    out["buildShort"] = {
        "dll": str(b.get("dllSha256") or "")[:12],
        "jar": str(b.get("jarSha256") or "")[:12],
        "adapter": b.get("adapter"),
        "java": b.get("java"),
    }
    return out


# ---------------------------------------------------------------------------
# contact sheets
# ---------------------------------------------------------------------------

def _font(pil, size=14):
    ImageFont = pil[5]
    for name in ("arial.ttf", "segoeui.ttf", "DejaVuSans.ttf"):
        try:
            return ImageFont.truetype(name, size=size)
        except Exception:
            continue
    try:
        return ImageFont.load_default(size=size)
    except Exception:
        return ImageFont.load_default()


def _draw_cell(sheet, draw, pil, x, y, w, h, label_h, captions, image=None, bg=(27, 28, 33)):
    Image = pil[0]
    draw.rectangle([x, y, x + w - 1, y + h + label_h - 1], fill=bg)
    if image is not None and Path(image).is_file():
        try:
            with Image.open(image) as im:
                tile = im.convert("RGB").resize((w, h), Image.Resampling.LANCZOS)
                sheet.paste(tile, (x, y))
        except Exception:
            draw.rectangle([x, y, x + w - 1, y + h - 1], fill=(48, 26, 26))
            draw.text((x + 10, y + 10), "image failed to load", fill=(240, 160, 160), font=_font(pil, 14))
    else:
        draw.rectangle([x, y, x + w - 1, y + h - 1], fill=(42, 30, 30))
        draw.text((x + 10, y + 10), "MISSING CAPTURE", fill=(240, 160, 160), font=_font(pil, 15))
    ty = y + h + 3
    for i, (text, color, size) in enumerate(captions):
        draw.text((x + 6, ty), text[:int(w / max(5, size * 0.54))], fill=color, font=_font(pil, size))
        ty += size + 3


def make_contact_sheet(path: Path, m: dict, row_by_id: dict, pairs: dict, repeat: dict,
                       poses: list[str], states: list[str], cols: int,
                       cell_w: int, cell_h: int, label_h: int, title: str) -> bool:
    try:
        pil = _pil()
    except Exception as exc:  # noqa: BLE001
        print(f"WARN: Pillow unavailable, contact sheet skipped: {exc}", file=sys.stderr)
        return False
    Image, ImageDraw = pil[0], pil[4]
    margin, gap, title_h = 14, 10, 34
    grid_rows = (len(states) + cols - 1) // cols if cols < len(states) else len(states)
    if cols < len(states):
        # wrapping grid: poses are not kept contiguous; fall back to explicit (pose,state) list
        pass
    cells = []
    for pose in poses:
        for state in states:
            cells.append((pose, state))
    n_rows = (len(cells) + cols - 1) // cols
    width = margin * 2 + cols * cell_w + (cols - 1) * gap
    height = title_h + margin + n_rows * (cell_h + label_h + gap) + margin
    sheet = Image.new("RGB", (width, height), (15, 16, 19))
    draw = ImageDraw.Draw(sheet)
    draw.text((margin, 9), title, fill=(238, 240, 245), font=_font(pil, 16))
    for i, (pose, state) in enumerate(cells):
        r = row_by_id.get(f"{pose}-{state}")
        x = margin + (i % cols) * (cell_w + gap)
        y = title_h + margin + (i // cols) * (cell_h + label_h + gap)
        if r is None:
            _draw_cell(sheet, draw, pil, x, y, cell_w, cell_h, label_h,
                       [(f"{pose} / {state}", (238, 240, 245), 14),
                        ("not captured", (235, 150, 150), 13)], None)
            continue
        im = r.get("image") or {}
        img = r["capture"].get("png")
        fps = fmt_num(r.get("fps"), 1) if r.get("fpsValid") else "n/a"
        if cols >= len(states):
            line1 = f"{pose} / {state}  fps {fps}"
        else:
            line1 = f"{pose} / {state}  fps {fps}"
        wall = None
        floor = None
        if state != "on" and state != "on-b":
            p = (pairs.get(pose) or {}).get(state) or {}
            wall = ((p.get("rois") or {}).get("wall") or {}).get("mae")
        if state in ("on", "on-b"):
            rp = (repeat.get(pose) or {}).get("full") or {}
            wall = (rp.get("rois") or {}).get("wall", {}).get("mae") if isinstance(rp.get("rois"), dict) else None
            # repeat structure stores rois at top level
            wall = (repeat.get(pose) or {}).get("rois", {}).get("wall", {}).get("mae") if not wall else wall
        rp0 = repeat.get(pose) or {}
        floor = ((rp0.get("rois") or {}).get("wall") or {}).get("mae")
        if wall is not None and floor is not None and state not in ("on", "on-b"):
            line2 = f"luma {fmt_num(im.get('luma_mean'), 3)}  hf {fmt_num(im.get('hf_rms'), 4)}  wall MAE {fmt_num(wall, 4)} (A/A {fmt_num(floor, 4)})"
        else:
            line2 = f"luma {fmt_num(im.get('luma_mean'), 3)}  hf {fmt_num(im.get('hf_rms'), 4)}  grad {fmt_num(im.get('grad_mean'), 4)}"
        cap = fmt_num(r.get("mask_raw_mean"), 2) + "/" + fmt_num(r.get("mask_hand_mean"), 2) + "/" + fmt_num(r.get("mask_resolved_mean"), 2)
        line3 = f"mask {cap}  flags g{len(r.get('gaps') or [])}/c{len(r.get('caveats') or [])}"
        _draw_cell(sheet, draw, pil, x, y, cell_w, cell_h, label_h, [
            (line1, (238, 240, 245), 14 if cols >= len(states) else 13),
            (line2, (180, 188, 200), 12),
            (line3, (145, 155, 170), 11),
        ], img)
    path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(path)
    return True


def make_blind_sheet(path: Path, run_id: str, pose: str, pairs_for_pose: dict, row_by_id: dict,
                     pairs_per_row: int = 2, cell_w: int = 512, cell_h: int = 288) -> dict:
    """Blind A/B sheet for one pose; returns the key {pairN: {A: state, B: state}}."""
    key: dict = {}
    try:
        pil = _pil()
    except Exception as exc:  # noqa: BLE001
        print(f"WARN: Pillow unavailable, blind sheet skipped: {exc}", file=sys.stderr)
        return key
    Image, ImageDraw = pil[0], pil[4]
    on_row = row_by_id.get(f"{pose}-on")
    if on_row is None:
        return key
    pairs_list = []
    for state, pdata in pairs_for_pose.items():
        other = row_by_id.get(f"{pose}-{state}")
        if other is None:
            continue
        seed = int(hashlib.sha256(f"{run_id}|{pose}|{state}".encode()).hexdigest()[:8], 16)
        rng = random.Random(seed)
        flip = rng.random() < 0.5
        a_state, b_state = (state, "on") if flip else ("on", state)
        pairs_list.append((state, a_state, b_state, other if a_state != "on" else on_row,
                           on_row if b_state == "on" else other))
    if not pairs_list:
        return key
    margin, gap, header_h, label_h, title_h = 14, 12, 26, 34, 34
    n_rows = (len(pairs_list) + pairs_per_row - 1) // pairs_per_row
    group_w = cell_w * 2 + gap
    width = margin * 2 + pairs_per_row * group_w + (pairs_per_row - 1) * 24
    height = title_h + margin + n_rows * (header_h + cell_h + label_h + 20) + margin
    sheet = Image.new("RGB", (width, height), (15, 16, 19))
    draw = ImageDraw.Draw(sheet)
    draw.text((margin, 8),
              f"BLIND A/B - {pose} - state labels hidden. Which is all-on? (key in report.md)",
              fill=(238, 240, 245), font=_font(pil, 15))
    for i, (state, a_state, b_state, a_row, b_row) in enumerate(pairs_list):
        r = i // pairs_per_row
        c = i % pairs_per_row
        x = margin + c * (group_w + 24)
        y = title_h + margin + r * (header_h + cell_h + label_h + 20)
        draw.text((x, y), f"Pair {i + 1}", fill=(245, 215, 140), font=_font(pil, 16))
        yy = y + header_h
        for j, (lab, row_) in enumerate((("A", a_row), ("B", b_row))):
            xx = x + j * (cell_w + gap)
            _draw_cell(sheet, draw, pil, xx, yy, cell_w, cell_h, label_h,
                       [(lab, (255, 255, 255), 20)], row_["capture"].get("png"))
        key[f"pair{i + 1}"] = {"pose": pose, "A": a_state, "B": b_state}
    path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(path)
    return key


# ---------------------------------------------------------------------------
# report builder
# ---------------------------------------------------------------------------

def md_table(headers: list, rows: list[list]) -> str:
    out = ["| " + " | ".join(str(h) for h in headers) + " |",
           "|" + "|".join(["---"] * len(headers)) + "|"]
    for r in rows:
        out.append("| " + " | ".join(str(c).replace("|", "\\|").replace("\n", " ") for c in r) + " |")
    return "\n".join(out)


def _load_rows_jsonl(path: Path) -> list[dict]:
    rows = []
    if not path.is_file():
        return rows
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line:
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError:
                continue
    return rows


def build_report(run_dir: str | Path) -> dict:
    run_dir = Path(run_dir)
    manifest = read_json(run_dir / "manifest.json")
    validate_manifest(manifest)
    plan = read_json(run_dir / "plan.json")
    launch_state = read_json(run_dir / "launches.json")
    launches = launch_state.get("launches", [])
    run_id = launch_state.get("runId") or run_dir.name
    run_started = launch_state.get("createdAt")
    reasons: list[dict] = []  # mechanical gaps

    # ---- load actual rows per launch ----
    actual_rows: dict[str, dict] = {}
    launch_meta: dict[str, dict] = {}
    for L in launches:
        name = L["name"]
        lp = run_dir / f"rows-{name}.jsonl"
        if not lp.is_file() and L.get("benchJsonl"):
            lp = Path(L["benchJsonl"])
        rows = _load_rows_jsonl(lp) if lp.is_file() else []
        seen_ids = set()
        for row in rows:
            rid = str(row.get("id") or "")
            if rid in seen_ids:
                reasons.append({"kind": "duplicate_row", "launch": name,
                                "detail": f"row id {rid!r} appears twice in launch {name}"})
            seen_ids.add(rid)
            if rid in actual_rows:
                reasons.append({"kind": "duplicate_row", "launch": name,
                                "detail": f"row id {rid!r} appears in multiple launches"})
            actual_rows[rid] = row
        L = dict(L)
        L["rowsFound"] = len(rows)
        L["rowsPlanned"] = sum(1 for e in plan["rows"] if e["launch"] == name)
        if L.get("exitCode") not in (0, None) and not L.get("skipped"):
            reasons.append({"kind": "launch_failed", "launch": name,
                            "detail": f"exit={L.get('exitCode')} timedOut={L.get('timedOut')}"})
        if L.get("timedOut"):
            reasons.append({"kind": "launch_timeout", "launch": name,
                            "detail": "subprocess timed out"})
        launch_meta[name] = L
    launches_by_name = {l["name"]: l for l in manifest["launches"]}
    plan_by_id = {e["id"]: e for e in plan["rows"]}
    plan_launch_by_name = {e["launch"] for e in plan["rows"]}

    # ---- annotate rows, resolve images ----
    annotated: list[dict] = []
    metrics_cache: dict[str, dict] = {}
    row_by_id: dict[str, dict] = {}
    for exp in plan["rows"]:
        rid = exp["id"]
        row = actual_rows.get(rid)
        if row is None:
            reasons.append({"kind": "missing_row", "launch": exp["launch"], "id": rid,
                            "detail": f"expected {rid} in launch {exp['launch']} but no row was written"})
            continue
        launch = launch_by_name(manifest, exp["launch"])
        cap_path = resolve_capture(row)
        metrics = None
        if cap_path is not None:
            key = str(cap_path)
            if key not in metrics_cache:
                try:
                    metrics_cache[key] = image_metrics(
                        cap_path, manifest["poses"][exp["pose"]].get("rois") or {})
                except Exception as exc:  # noqa: BLE001
                    metrics_cache[key] = None
                    metrics_note = f"image metrics failed: {exc!r}"
                else:
                    metrics_note = None
            metrics = metrics_cache.get(key)
            if metrics is None:
                reasons.append({"kind": "image_metrics_failed", "id": rid,
                                "detail": "PNG exists but Pillow could not decode/measure it"})
        ann = annotate_row(row, exp, manifest, launch,
                           {k: {**v, "maxFps": v.get("maxFps", manifest["target"]["maxFps"])}
                            for k, v in launch_meta.items()},
                           None, metrics, cap_path)
        # attach build fingerprint here (annotate_row returned early data too)
        for g in ann["gaps"]:
            reasons.append({"kind": g["kind"], "launch": ann["launch"], "id": rid,
                            "detail": g["detail"]})
        # any extra rows not in plan
        annotated.append(ann)
        row_by_id[rid] = ann
    for rid in actual_rows:
        if rid not in plan_by_id:
            reasons.append({"kind": "unexpected_row", "id": rid,
                            "detail": "row id is not in the materialized plan"})

    # build fingerprint consistency
    builds = {}
    for ann in annotated:
        b = ann.get("build") or {}
        # The mod jar embeds a per-packaging generatedAtUtc stamp, so its archive hash
        # changes on every deploy. Compare the renderer artifact + adapter for build
        # consistency; the jar hash remains informational in the report.
        builds[(b.get("dllSha256"), b.get("adapter"))] = \
            {"dll": b.get("dllSha256"), "jar": b.get("jarSha256"), "adapter": b.get("adapter")}
    if len(builds) > 1:
        reasons.append({"kind": "build_mismatch", "detail":
                        f"{len(builds)} distinct (dll,adapter) fingerprints across rows "
                        "(jar generatedAtUtc is informational)"})

    # ---- pairs vs on ----
    pairs: dict[str, dict] = {}
    repeat: dict[str, dict] = {}
    for pose in manifest["poses"]:
        on = row_by_id.get(f"{pose}-on")
        if on is None or on.get("image") is None:
            continue
        pose_rois = manifest["poses"][pose].get("rois") or {}
        pose_pairs: dict[str, dict] = {}
        for state in manifest.get("pairs", []):
            other = row_by_id.get(f"{pose}-{state}")
            if other is None or other.get("image") is None:
                continue
            try:
                pd = pair_image_delta(on["image"], other["image"],
                                      on["capture"]["png"], other["capture"]["png"], pose_rois)
            except Exception as exc:  # noqa: BLE001
                reasons.append({"kind": "pair_failed", "id": f"{pose}-{state}",
                                "detail": f"{exc!r}"})
                continue
            pd["pose"] = pose
            pd["state"] = state
            pd["fps_a"] = on.get("fps") if on.get("fpsValid") else None
            pd["fps_b"] = other.get("fps") if other.get("fpsValid") else None
            try:
                if pd["fps_a"] and pd["fps_b"]:
                    pd["fps_delta_pct"] = r6(100.0 * (pd["fps_b"] - pd["fps_a"]) / pd["fps_a"])
                else:
                    pd["fps_delta_pct"] = None
            except Exception:  # noqa: BLE001
                pd["fps_delta_pct"] = None
            pd["cross_launch"] = other["launch"] != on["launch"]
            pose_pairs[state] = pd
        pairs[pose] = pose_pairs
        onb = row_by_id.get(f"{pose}-on-b")
        if onb is not None and onb.get("image") is not None:
            try:
                rd = pair_image_delta(on["image"], onb["image"],
                                      on["capture"]["png"], onb["capture"]["png"], pose_rois)
                rd["pose"] = pose
                rd["state"] = "on-b"
                rd["fps_a"] = on.get("fps") if on.get("fpsValid") else None
                rd["fps_b"] = onb.get("fps") if onb.get("fpsValid") else None
                repeat[pose] = rd
            except Exception as exc:  # noqa: BLE001
                reasons.append({"kind": "repeat_failed", "id": f"{pose}-on-b", "detail": f"{exc!r}"})

    # ---- state summary ----
    state_order = list(manifest.get("canonicalStateOrder") or [])
    for st in manifest["states"]:
        if st not in state_order and st != "on-b":
            state_order.append(st)
    states_summary: dict[str, dict] = {}
    for state in state_order:
        vals = [float(r["fps"]) for r in annotated
                if r["state"] == state and r.get("fpsValid") and r.get("fps") is not None]
        n = len([r for r in annotated if r["state"] == state])
        if not vals:
            states_summary[state] = {"rows": n, "fps_n": 0, "fps_median": None,
                                     "fps_min": None, "fps_max": None}
            continue
        vals_sorted = sorted(vals)
        mid = len(vals_sorted) // 2
        median = (vals_sorted[mid] if len(vals_sorted) % 2 else
                  (vals_sorted[mid - 1] + vals_sorted[mid]) / 2.0)
        states_summary[state] = {"rows": n, "fps_n": len(vals), "fps_median": r6(median),
                                 "fps_min": r6(min(vals)), "fps_max": r6(max(vals))}

    # ---- diag ----
    launch_diag: dict[str, dict] = {}
    diag_texts: dict[str, str] = {}
    for L in launches:
        name = L["name"]
        df = run_dir / "diag" / f"{name}.log"
        text = ""
        if df.is_file():
            text = df.read_text(encoding="utf-8", errors="replace")
            analysis = analyze_diag(text)
        else:
            analysis = analyze_diag("")
            analysis["diag_file_missing"] = True
        launch_diag[name] = analysis
        diag_texts[name] = text
        launch_man = launches_by_name.get(name)
        if launch_man is not None:
            ov = parse_overrides(launch_man.get("overrides", ""))
            exp_hdr = int(ov.get("hdr", "1"))
            exp_fg = int(ov.get("amd_fg", "1"))
            obs_hdr = (analysis.get("hdr_present", {}).get("last") or {}).get("hdr")
            surf = analysis.get("surface_create", {}).get("last") or {}
            if exp_hdr == 1 and (obs_hdr == 0 or surf.get("hdr") == 0):
                reasons.append({"kind": "hdr_not_active", "launch": name,
                                "detail": "launch requested hdr=1 (auto) but diag shows an SDR surface; "
                                          "enable Windows HDR/use an HDR display before judging HDR"})
            if exp_hdr == 0 and (obs_hdr == 1 or surf.get("hdr") == 1):
                reasons.append({"kind": "hdr_off_violated", "launch": name,
                                "detail": "hdr-off launch produced an HDR surface in diag"})
            fg_count = analysis.get("fg_stats", {}).get("count", 0)
            if exp_fg == 1 and fg_count == 0:
                reasons.append({"kind": "fg_not_observed", "launch": name,
                                "detail": "amd_fg=1 launch has no [dx12-fg] stats line in the captured diag tail"})
            if exp_fg == 0 and fg_count > 0:
                lastfg = analysis.get("fg_stats", {}).get("last") or {}
                if str(lastfg.get("interpolation")) != "off":
                    reasons.append({"kind": "fg_off_violated", "launch": name,
                                    "detail": f"amd_fg=0 launch still logs [dx12-fg] stats "
                                              f"(interpolation={lastfg.get('interpolation')!r})"})
            if analysis.get("fatal_hits", {}).get("count", 0) > 0:
                reasons.append({"kind": "diag_fatal", "launch": name,
                                "detail": "; ".join(analysis["fatal_hits"].get("samples", [])[:2])})
            if analysis.get("diag_file_missing"):
                reasons.append({"kind": "diag_missing", "launch": name,
                                "detail": "no diag log was captured for this launch"})
            fsr = analysis.get("fsr4_blit", {})
            if fsr.get("count", 0) == 0:
                reasons.append({"kind": "fsr4_not_observed", "launch": name,
                                "detail": "no [dx12-fsr] blit-path dispatch line in the diag tail"})
            rt_count = analysis.get("rt_shadow", {}).get("count", 0)
            nrc_count = analysis.get("nrc_metric", {}).get("count", 0)
            rr_count = analysis.get("rr_dispatch", {}).get("count", 0)
            if name == "allon":
                if rt_count == 0:
                    reasons.append({"kind": "rt_not_observed", "launch": name,
                                    "detail": "no rt-shadow dispatch line in diag"})
                if nrc_count == 0:
                    reasons.append({"kind": "nrc_not_observed", "launch": name,
                                    "detail": "no [dx12-nrc-gi] metric line in diag"})
                if rr_count == 0:
                    reasons.append({"kind": "rr_not_observed", "launch": name,
                                    "detail": "no [rt-denoise] dispatch ok line in diag"})
            if name == "all-off":
                # The all-off state is toggled inside the launch, so startup RT setup lines are
                # expected in the diag tail. Judge the actual effective config of the all-off rows.
                off_rows = [a for a in annotated if a.get("launch") == name]
                bad = []
                for a in off_rows:
                    eff = a.get("effectiveConfig") or {}
                    for key in ("rt_shadows", "rt_denoise", "rt_hand_denoise", "rt_nrc", "amd_fg", "hdr"):
                        if str(eff.get(key, "")).strip().lower() not in ("0", "false", "off"):
                            bad.append(f"{key}={eff.get(key)!r}")
                    if str(eff.get("render_scale", "")).strip() != "100":
                        bad.append(f"render_scale={eff.get('render_scale')!r}")
                if not off_rows or bad:
                    reasons.append({"kind": "all_off_violated", "launch": name,
                                    "detail": ("all-off rows missing" if not off_rows
                                               else "all-off effectiveConfig not fully disabled: " + ", ".join(sorted(set(bad))))})

    # ---- manifest-required mechanisms (ultimate path trace, etc.) ----
    required_results: list[dict] = []
    for rd in manifest.get("required_diag", []):
        rx = re.compile(rd["pattern"])
        for lname in (rd.get("launches") or [l["name"] for l in launches]):
            text = diag_texts.get(lname, "")
            ok = bool(rx.search(text))
            required_results.append({
                "id": rd.get("id"), "label": rd.get("label"), "launch": lname,
                "pattern": rd["pattern"], "observed": ok, "note": rd.get("note"),
            })
            if not ok:
                reasons.append({
                    "kind": "required_feature_not_observed", "launch": lname,
                    "detail": f"{rd.get('label') or rd.get('id')}: pattern {rd['pattern']!r} "
                              f"not found in diag/{lname}.log",
                })

    # ---- target checks (e.g. ultimate >= 60 median rendered fps at 1440p) ----
    target_checks: list[dict] = []
    min_fps = manifest["target"].get("minMedianRenderedFps")
    if min_fps is not None:
        med = (states_summary.get("on") or {}).get("fps_median")
        met = med is not None and float(med) >= float(min_fps)
        target_checks.append({
            "id": "performance_rendered_fps",
            "label": f"all-on median rendered fps >= {min_fps}",
            "measured": med, "threshold": min_fps, "met": bool(met),
            "note": "harness row fps = rendered frames/s (75-frame window), not presented fps; "
                    "MaxFps must be high enough not to bind",
        })
        if med is not None and not met:
            reasons.append({
                "kind": "performance_target_missed",
                "detail": f"all-on median rendered fps {med} < {min_fps} at "
                          f"{manifest['target']['width']}x{manifest['target']['height']}",
            })
    # Preflight recorded at run time: unavailable manifests stay INCOMPLETE even if a
    # hand-edited rows file somehow looks complete.
    preflight = launch_state.get("preflight") or {}
    if preflight.get("unavailable"):
        for u in preflight["unavailable"]:
            reasons.append({"kind": "suite_unavailable", "detail": str(u)})

    # ---- mechanical status ----
    all_done = all(
        (L.get("exitCode") == 0) and not L.get("timedOut") and not L.get("skipped")
        for L in launches
    )
    if any(L.get("skipped") for L in launches):
        reasons.append({"kind": "launch_skipped", "detail": "one or more launches were not executed"})
    mechanical_ok = (len(reasons) == 0) and all_done and len(annotated) == len(plan["rows"])
    if not launches:
        reasons.append({"kind": "no_launches", "detail": "launches.json contains no launches"})
        mechanical_ok = False

    # ---- caveat aggregation ----
    caveats: list[dict] = []
    for ann in annotated:
        for c in ann.get("caveats", []):
            caveats.append({"launch": ann["launch"], "id": ann["id"], **c})
    # neutral observations derived from numbers (never a quality verdict)
    observations: list[str] = []
    for pose in manifest["poses"]:
        rp = repeat.get(pose) or {}
        floor = ((rp.get("rois") or {}).get("wall") or {}).get("mae")
        for state, pd in (pairs.get(pose) or {}).items():
            w = ((pd.get("rois") or {}).get("wall") or {})
            if "mae" in w:
                ratio = (w["mae"] / floor) if floor and floor > 0 else None
                observations.append(
                    f"{pose} / {state}: wall ROI MAE {w['mae']:.4f}, luma {w.get('luma_delta_pp', 0):+.2f} pp, "
                    f"HF {fmt_pct(w.get('hf_delta_pct'), 1)}"
                    + (f", ratio to A/A floor {ratio:.1f}x" if ratio is not None else ""))
            else:
                observations.append(
                    f"{pose} / {state}: full-frame MAE {pd['full'].get('mae', 0):.4f}, "
                    f"luma {pd.get('luma_delta_pp', 0):+.2f} pp, HF {fmt_pct(pd.get('hf_delta_pct'), 1)}")
        # NRC lift warning heuristic (neutral wording)
        nrc = (pairs.get(pose) or {}).get("nrc-off") or {}
        w = ((nrc.get("rois") or {}).get("wall") or {})
        if "luma_delta_pp" in w and abs(w["luma_delta_pp"]) >= 3.0:
            observations.append(
                f"{pose} / nrc-off: wall ROI luma differs by {w['luma_delta_pp']:+.2f} pp from all-on "
                f"(>=3 pp heuristic): inspect for NRC black lift/darkening/veil before crediting it.")

    # ---- blind A/B key for primary pose ----
    primary_pose = manifest.get("primaryPose") or next(iter(manifest["poses"]))
    blind_key: dict = {}
    blind_file = None
    if primary_pose in pairs and pairs[primary_pose]:
        blind_file = f"blind-{primary_pose}.png"
        blind_key = make_blind_sheet(run_dir / blind_file, run_id, primary_pose,
                                     pairs[primary_pose], row_by_id)

    # ---- contact sheets ----
    contact_files: list[str] = []
    existing_states = [s for s in state_order
                       if any(r["state"] == s for r in annotated)] or state_order[:1]
    poses_present = [p for p in manifest["poses"]
                     if any(r["pose"] == p for r in annotated)] or list(manifest["poses"])[:1]
    if make_contact_sheet(run_dir / "contact.png", manifest, row_by_id, pairs, repeat,
                          poses_present, existing_states,
                          cols=max(1, len(existing_states)),
                          cell_w=512, cell_h=288, label_h=52,
                          title=f"Redstone Renderer showroom {run_id} - {manifest['target']['width']}x{manifest['target']['height']} "
                                f"- all-on vs ablations (fps = rendered fps)"):
        contact_files.append("contact.png")
    for pose in poses_present:
        st_present = [s for s in existing_states if any(r["pose"] == pose and r["state"] == s for r in annotated)]
        if not st_present:
            continue
        make_contact_sheet(run_dir / f"contact-{pose}.png", manifest, row_by_id, pairs, repeat,
                           [pose], st_present,
                           cols=min(4, len(st_present)), cell_w=640, cell_h=360, label_h=54,
                           title=f"{run_id} - {pose} - {manifest['target']['width']}x{manifest['target']['height']}")
    for p in run_dir.glob("contact-*.png"):
        contact_files.append(p.name)

    # ---- build the machine-readable report ----
    first_build = annotated[0]["build"] if annotated else {}
    report = {
        "schema": REPORT_SCHEMA,
        "runId": run_id,
        "generatedAt": now_iso(),
        "runStarted": run_started,
        "manifest": {
            "title": manifest.get("title"), "world": manifest.get("world"),
            "target": manifest.get("target"), "defaults": manifest.get("defaults"),
            "profile_pins": manifest.get("profile_pins"),
            "primaryPose": primary_pose,
        },
        "suite": manifest.get("suite"),
        "maturity": manifest.get("maturity"),
        "mechanical_ok": mechanical_ok,
        "gaps": reasons,
        "caveats": caveats,
        "observations": observations,
        "targetChecks": target_checks,
        "requiredDiag": required_results,
        "preflight": preflight or None,
        "launches": [
            {**{k: v for k, v in L.items() if k not in ("command",)},
             "command": L.get("command"),
             "mechanism": launch_diag.get(L["name"])} for L in launches
        ],
        "build": {"dllSha256": first_build.get("dllSha256"), "jarSha256": first_build.get("jarSha256"),
                  "adapter": first_build.get("adapter"), "java": first_build.get("java")},
        "rows": annotated,
        "pairs": pairs,
        "repeat": repeat,
        "stateSummary": states_summary,
        "blind_ab": blind_key,
        "artifacts": {"report": "report.md", "run": "run.json",
                      "contacts": contact_files, "blind": blind_file},
        "verdict": {
            "claim": "none",
            "status": "awaiting_user_review" if mechanical_ok else "incomplete",
            "reason": "Automatic metrics are evidence inputs, not a verdict. No visual superiority "
                      "claim is made; complete the User review block in report.md first.",
        },
    }
    write_json(run_dir / "run.json", report)

    # ---- markdown report ----
    report_md = render_markdown(report, manifest, run_id, launch_state, plan, run_dir)
    (run_dir / "report.md").write_text(report_md, encoding="utf-8")
    return report


def render_markdown(report: dict, manifest: dict, run_id: str, launch_state: dict,
                    plan: dict, run_dir: Path) -> str:
    target = manifest["target"]
    build = report.get("build") or {}
    L: list[str] = []
    add = L.append
    add(f"# Redstone Renderer showroom - {run_id}")
    add("")
    add(f"Generated {report['generatedAt']} by `scripts/showroom.py report`. "
        f"World `{manifest.get('world')}`, target **{target['width']}x{target['height']}**, "
        f"render_scale {target.get('renderScale')}, MaxFps {target.get('maxFps')}.  ")
    add(f"**Suite:** `{report.get('suite') or '?'}` / maturity `{report.get('maturity') or '?'}`  ")
    if manifest.get("requires"):
        add(f"**Suite requires:** live keys `{', '.join(manifest['requires'].get('live_keys', []))}`; "
            f"optional env `{', '.join(manifest['requires'].get('optional_env', []))}`. "
            f"{manifest['requires'].get('note', '')}")
    add("")
    add(f"**Mechanical gates: {'COMPLETE - 0 gaps' if report['mechanical_ok'] else 'INCOMPLETE - ' + str(len(report['gaps'])) + ' gap(s)'}**  ")
    add(f"**Verdict: {report['verdict']['claim'].upper()} ({report['verdict']['status']})** - "
        f"{report['verdict']['reason']}")
    add("")
    add(f"Build: adapter `{build.get('adapter')}`, Java `{build.get('java')}`, "
        f"DLL `{str(build.get('dllSha256') or '?')[:16]}...`, jar `{str(build.get('jarSha256') or '?')[:16]}...`  ")
    add(f"Git commit: `{launch_state.get('gitCommit') or '?'}`  ")
    add(f"Warm-up / samples: {manifest['defaults'].get('warmup')} frames / "
        f"{manifest['defaults'].get('samples')} samples (ticks frozen: {manifest['defaults'].get('freezeTicks')})")
    add("")
    add("> This report never declares visual superiority. \"Better than RTX Remix\" is a scoped "
        "user judgment governed by the rubric below; a general \"better looking than path tracing\" "
        "claim is unsupported by this test. See `docs/SHOWROOM-AMD-REDSTONE.md`.")
    add("")

    # ---- 1. launches ----
    add("## 1. Launches actually executed")
    add("")
    rows = []
    for l in report["launches"]:
        mech = l.get("mechanism") or {}
        hdr = ((mech.get("hdr_present") or {}).get("last") or {})
        surf = ((mech.get("surface_create") or {}).get("last") or {})
        rows.append([
            l["name"], f"`{l.get('overrides') or ''}`", ", ".join(l.get("states") or []),
            str(l.get("exitCode")), str(l.get("rowsFound", 0)), str(l.get("rowsPlanned", 0)),
            f"fmt={surf.get('fmt', '?')} hdr={surf.get('hdr', '?')} ({surf.get('initial', '?')})",
        ])
    add(md_table(["launch", "latched overrides", "states", "exit", "rows found", "rows planned",
                  "surface in diag"], rows))
    add("")
    add("Reproduce the launch commands from `plan.json` / `launches.json`; `python scripts/showroom.py plan` "
        "prints them without launching a client.")
    add("")
    if report.get("targetChecks"):
        add("### Suite target checks")
        add("")
        rows = []
        for tc in report["targetChecks"]:
            rows.append([tc.get("label"), fmt_num(tc.get("measured"), 2), str(tc.get("threshold")),
                         "MET" if tc.get("met") else "NOT MET", tc.get("note", "")])
        add(md_table(["target", "measured", "threshold", "status", "basis"], rows))
        add("")
    if report.get("requiredDiag"):
        add("### Required mechanisms")
        add("")
        rows = []
        for rq in report["requiredDiag"]:
            rows.append([rq.get("id"), rq.get("label"), rq.get("launch"),
                         "observed" if rq.get("observed") else "NOT OBSERVED", f"`{rq.get('pattern')}`"])
        add(md_table(["id", "label", "launch", "status", "pattern"], rows))
        add("")

    # ---- 2. mechanism ----
    add("## 2. Mechanism evidence (dll-diag.log tail captured per launch; launch-level)")
    add("")
    rows = []
    for l in report["launches"]:
        mech = l.get("mechanism") or {}
        fsr = mech.get("fsr4_blit") or {}
        fsr_last = fsr.get("last") or {}
        rt = mech.get("rt_shadow") or {}
        rr = mech.get("rr_dispatch") or {}
        rr_last = rr.get("last") or {}
        fg = mech.get("fg_stats") or {}
        fg_last = fg.get("last") or {}
        nrc = mech.get("nrc_metric") or {}
        hdr = mech.get("hdr_present") or {}
        hdr_last = hdr.get("last") or {}
        rows.append([
            l["name"],
            f"{fsr.get('count', 0)}" + (f" (src {fsr_last.get('src')} -> {fsr_last.get('out')})" if fsr_last else ""),
            f"{rt.get('count', 0)}" + (f" spp={rt.get('last', {}).get('spp')}" if rt.get("last") else ""),
            f"{rr.get('count', 0)}" + (f" {rr_last.get('provider')}" if rr_last else ""),
            f"{fg.get('count', 0)}" + (f" uplift={fg_last.get('uplift')} interp={fg_last.get('interpolation')}" if fg_last else ""),
            f"{nrc.get('count', 0)}",
            (f"hdr={hdr_last.get('hdr')} paperWhite={hdr_last.get('paperWhite')} {hdr_last.get('variant')}"
             if hdr_last else "no present-mode line"),
            f"{mech.get('fatal_hits', {}).get('count', 0)}",
        ])
    add(md_table(["launch", "FSR4 blit", "rt-shadow", "RR dispatch", "FG stats", "NRC metric",
                  "HDR10 present-mode", "fatal hits"], rows))
    add("")
    add("Per-row mechanism lines are also in `diag/<launch>.log`. A feature being *active* is not "
        "the same as its effect being visible or good - see the image deltas and the user review.")
    add("")
    ex_rows = []
    for l in report["launches"]:
        mech = l.get("mechanism") or {}
        ex_rows.append([l["name"],
                        str((mech.get("rt_lighting") or {}).get("count", 0)),
                        str((mech.get("rt_reflection") or {}).get("count", 0)),
                        str((mech.get("rt_water") or {}).get("count", 0)),
                        str((mech.get("rtx_sky") or {}).get("count", 0)),
                        str(mech.get("path_trace_lines", 0))])
    add("Experimental / path-traced selector evidence (diag line counts; 0 can mean selector off, "
        "unsupported, or not yet wired):")
    add("")
    add(md_table(["launch", "[rt-lighting] pass", "[rt-reflection] pass", "[rt-water] TLAS",
                  "rtx_sky pass", "lines matching 'path trac*'"], ex_rows))
    add("")

    # ---- 3. rows ----
    add("## 3. Captured rows")
    add("")
    rows = []
    for r in report["rows"]:
        im = r.get("image") or {}
        cap = fmt_num(im.get("width"), 0) + "x" + fmt_num(im.get("height"), 0) if im else "-"
        rows.append([
            r["pose"], r["state"], r["launch"],
            fmt_num(r.get("fps"), 1) if r.get("fpsValid") else "n/a",
            fmt_num(r.get("mask_raw_mean"), 3), fmt_num(r.get("mask_hand_mean"), 3),
            fmt_num(r.get("mask_resolved_mean"), 3),
            fmt_num(im.get("luma_mean"), 3), fmt_num(im.get("hf_rms"), 4),
            fmt_num(im.get("sat_mean"), 3), cap,
            f"g{len(r.get('gaps') or [])}/c{len(r.get('caveats') or [])}",
        ])
    add(md_table(["pose", "state", "launch", "fps (rendered)", "mask raw", "mask hand",
                  "mask resolved", "luma", "HF rms", "sat", "capture", "flags"], rows))
    add("")
    add("`fps` is the harness's **rendered** frame rate over its 75-frame window - not presented "
        "frames and not a 1% low. `MaxFps` is recorded per launch in `launches.json`. `flags` = "
        "hard gaps / caveats; details in sections 6-7.")
    add("")

    # ---- 4. ablations ----
    add("## 4. Objective deltas vs all-on (per pose)")
    add("")
    add("`Δluma` is signed (B minus all-on) in percentage points of 0-1 luma; `MAE` is the mean |Δluma| "
        "in 0-1 units; `HF`/`grad` are relative changes of high-frequency RMS / mean gradient; "
        "`wall MAE` is the committed wall-ROI difference. Negative HF/grad means softer; positive can "
        "mean sharper **or** noisier - read with the A/A repeat floor and the images.")
    add("")
    for pose in manifest["poses"]:
        pdict = report["pairs"].get(pose) or {}
        if not pdict:
            continue
        add(f"### {pose}")
        add("")
        rows = []
        for state in manifest.get("pairs", []):
            pd = pdict.get(state)
            if not pd:
                continue
            w = ((pd.get("rois") or {}).get("wall") or {})
            rows.append([
                state, fmt_pp(pd.get("luma_delta_pp")), fmt_num((pd.get("full") or {}).get("mae"), 4),
                fmt_num((pd.get("full") or {}).get("rms"), 4),
                (fmt_num(w.get("mae"), 4) + ("*" if pd.get("cross_launch") else "")) if w else "-",
                fmt_pct(w.get("hf_delta_pct")) if w else "-",
                fmt_pct(pd.get("hf_delta_pct")), fmt_pct(pd.get("grad_delta_pct")),
                fmt_pct(pd.get("fps_delta_pct")),
            ])
        add(md_table(["state (B)", "Δluma", "MAE full", "RMS full", "wall MAE",
                      "wall HF Δ", "HF Δ full", "grad Δ full", "fps Δ"], rows))
        add("")
        add("`*` = cross-launch comparison (latched axis); in-session ablations are relative to the "
            "same launch's all-on row. fps deltas are indicative only (single short window; see caveats).")
        add("")

    # ---- 5. A/A repeat ----
    add("## 5. A/A repeat (all-on vs on-b, same session, ticks frozen)")
    add("")
    if report["repeat"]:
        rows = []
        for pose, rd in report["repeat"].items():
            ro = rd.get("rois") or {}
            rows.append([pose, fmt_num((rd.get("full") or {}).get("mae"), 4),
                         fmt_num((rd.get("full") or {}).get("rms"), 4),
                         fmt_num((ro.get("wall") or {}).get("mae"), 4),
                         fmt_num((ro.get("foliage") or {}).get("mae"), 4),
                         fmt_num((ro.get("water") or {}).get("mae"), 4),
                         fmt_num((ro.get("sky_clouds") or {}).get("mae"), 4),
                         fmt_pp(rd.get("luma_delta_pp"))])
        add(md_table(["pose", "MAE full", "RMS full", "wall MAE", "foliage MAE", "water MAE",
                      "sky/cloud MAE", "Δluma"], rows))
        add("")
        add("This is the in-session noise/ghosting floor for a still camera. An ablation whose ROI "
            "difference is not clearly above this floor is not credibly visible on this pose. "
            "Cross-launch pairs (fg-off, hdr-off, native-aa, all-off) have no same-launch A/A floor.")
    else:
        add("_No on/on-b pair was available (rows missing or captures absent)._")
    add("")

    # ---- 6. gaps ----
    add("## 6. Mechanical gaps (must be zero for a valid showroom)")
    add("")
    if report["gaps"]:
        rows = [[g.get("launch", "-"), g.get("id", "-"), g.get("kind"), g.get("detail")] for g in report["gaps"]]
        add(md_table(["launch", "row", "kind", "detail"], rows))
    else:
        add("None. Every expected row exists with the expected effectiveConfig and a 2560x1440 PNG, "
            "and the launch-level diag mechanism expectations were met.")
    add("")

    # ---- 7. caveats ----
    add("## 7. Caveats and observations")
    add("")
    if report.get("caveats"):
        add(md_table(["launch", "row", "kind", "detail"],
                     [[c.get("launch", "-"), c.get("id", "-"), c.get("kind"), c.get("detail")]
                      for c in report["caveats"][:120]]))
        if len(report["caveats"]) > 120:
            add(f"\n_({len(report['caveats']) - 120} more caveats in run.json)_")
    else:
        add("No per-row caveats.")
    add("")
    if report.get("observations"):
        add("Neutral numeric observations (not a verdict):")
        add("")
        for o in report["observations"]:
            add(f"- {o}")
        add("")
    add("Standing caveats for this showroom:")
    add("")
    if manifest.get("suite") == "ultimate":
        add("- **This is the ULTIMATE TARGET suite** (full path-traced GI/reflections + RR/NRC/FSR4/FG/HDR "
            "all-on, 1440p, >=60 target). It requires `rt_path_trace=1` + a path-trace mechanism line. If "
            "either is missing, or median rendered fps is below 60, the report is INCOMPLETE and no "
            "path-traced claim may be made. The hybrid fallback lives in showroom-1440p.json.")
    else:
        add("- **This is the HYBRID FALLBACK / ablation suite** (shipped all-on: RT sun shadows + RR + NRC + "
            "FSR4 + FG + HDR10). It is not full path tracing and must not be presented as the ultimate "
            "path-traced target. The primary ultimate target lives in showroom-1440p-ultimate.json.")
    add("- Mesh shaders and VRS are capability-probed only (RX 9070 XT reports mesh=1, vrs=1) and are NOT "
        "used by the renderer today; they are N/A, not wins. DXR is used and must show a dispatch line.")
    add("- The ultimate suit's `stage` pose is a NEW documented pose built by scenario commands far from "
        "the FrozenAB2 benchmark poses; its first capture validates command/block-id correctness. Do not "
        "hide a rejected command.")
    add("- `fps` is rendered frames/s over a short window; FG doubles presented frames in the native "
        "stats, which the row does not carry. A single run is not a throughput gate; use "
        "`docs/PERFORMANCE-GUARDRAILS-2026-12-14.md` lanes for performance verdicts.")
    add("- HDR10 quality cannot be judged from a PNG: the present dump decodes PQ back to SDR. "
        "The diag `fmt=24 hdr=1` and PQ/P2020 line prove the HDR10 surface; the user must look at "
        "the real HDR display.")
    add("- External RTX Remix / Minecraft RTX references come from different engines, Minecraft "
        "versions, worlds, materials and GPUs; no pixel-wise comparison is valid. Remix is a full "
        "path tracer; our shipped all-on profile is hybrid (RT sun shadows + RR + hand denoise + NRC + "
        "FSR4 + FG + HDR10). RT lighting, block lights, physical sky and RT reflections are "
        "experimental, default off, and not part of this all-on test.")
    add("- A general \"better looking than RTX Remix\" claim is not supported by this test. Only a "
        "scoped user-reviewed claim (for example \"better for my AMD Java 26.4 / Realms play\") may "
        "follow a completed review.")
    add("")

    # ---- 8. external references ----
    add("## 8. External reference landscape (verified 2026-12-14; not a head-to-head)")
    add("")
    try:
        refs = read_json(REFERENCES) if (run_dir / "references.json").is_file() is False else read_json(run_dir / "references.json")
    except Exception:  # noqa: BLE001
        refs = {"entries": []}
    rows = []
    for e in refs.get("entries", []):
        rows.append([e.get("title"), e.get("kind"), e.get("url"), e.get("caveats")])
    add(md_table(["reference", "kind", "URL", "why it is not a controlled A/B"], rows))
    add("")
    add("Use the references to judge *capability expectations* (path-traced GI/reflections, LabPBR "
        "materials, volumetric effects) and to spot what our hybrid stack lacks; do not compute "
        "pixel metrics across them.")
    add("")

    # ---- 9. rubric & user review ----
    add("## 9. Candid rubric and user review")
    add("")
    try:
        rubric = read_json(RUBRIC) if not (run_dir / "rubric.json").is_file() else read_json(run_dir / "rubric.json")
    except Exception:  # noqa: BLE001
        rubric = {}
    if rubric:
        add(f"**Scope.** {rubric.get('scope_statement', '')}")
        add("")
        add("**Default verdict.** " + str(rubric.get("default_verdict", "NO CLAIM.")))
        add("")
        add("**DX12 Ultimate feature visibility (where used):**")
        add("")
        add(md_table(["feature", "status", "how to verify", "claim rule"],
                     [[d.get("feature"), d.get("status"), d.get("how_to_verify"), d.get("claim_rule")]
                      for d in rubric.get("dx12_ultimate_features", [])]))
        add("")
        add("**Gates.**")
        add("")
        add(md_table(["gate", "name", "rule"],
                     [[g.get("id"), g.get("name"), g.get("rule")] for g in rubric.get("gates", [])]))
        add("")
        add("**Scoring axes** (score all-on and the external reference separately 1-5 after viewing):")
        add("")
        add(md_table(["weight %", "axis", "key question", "what counts as pass", "Remix reference"],
                     [[a.get("weight"), a.get("name"), a.get("question"), a.get("pass_look"),
                       a.get("remix_reference")] for a in rubric.get("axes", [])]))
        add("")
        add("**Verdict rules.**")
        add("")
        for vr in rubric.get("verdict_rules", []):
            add(f"- {vr}")
        add("")
        add("**User review steps.**")
        add("")
        for st in rubric.get("user_review_steps", []):
            add(f"- {st}")
        add("")
    add("### Blind A/B key - do not read until after choosing on the blind sheet")
    add("")
    if report.get("blind_ab"):
        add(f"Blind sheet: [{report['artifacts'].get('blind')}]({report['artifacts'].get('blind')}) "
            f"(primary pose `{report['manifest'].get('primaryPose')}`)")
        add("")
        add(md_table(["pair", "A", "B"],
                     [[k, v.get("A"), v.get("B")] for k, v in report["blind_ab"].items()]))
    else:
        add("_No blind sheet was generated (primary-pose captures unavailable)._")
    add("")
    add("### User review block (to be completed BY THE USER - not by an agent)")
    add("")
    add("```text")
    add("Reviewer:                         Date:")
    add("Display / Windows HDR on:         (yes/no)   HDR diag fmt/hdr:        ")
    add("Blind A/B choices (pair: A/B/tie):")
    add("Artifacts seen (ghosting, smear, grain, ringing, shadow acne, lifted blacks, clipped highlights,")
    add("water/cloud/foliage problems, HUD legibility):")
    add("")
    add("Axis scores 1-5 (Redstone all-on | external reference | notes):")
    for a in (rubric.get("axes", []) if rubric else []):
        add(f"  {a.get('name')}:   Redstone ___ | Reference ___ | ")
    add("")
    add("Scoped preference question - 'Would you choose Redstone Renderer all-on for your actual")
    add("AMD + Java 26.4 + Realms use over the available Remix alternative?':   YES / NO / UNDECIDED")
    add("Reason (must name scope, build, resolution and comparison target):")
    add("")
    add("Verdict: [ ] NO CLAIM   [ ] SCOPED CLAIM (write it):")
    add("         [ ] general 'better looking than RTX Remix' (NOT ALLOWED by this rubric)")
    add("```")
    add("")
    add(f"## 10. Artifacts")
    add("")
    for a in report["artifacts"].get("contacts", []):
        add(f"- [{a}]({a})")
    if report["artifacts"].get("blind"):
        add(f"- [{report['artifacts']['blind']}]({report['artifacts']['blind']})")
    add("- [run.json](run.json) - all numeric metrics, pair deltas, blind key, gaps")
    add("- [manifest.json](manifest.json) - the exact showroom manifest used")
    add("- [plan.json](plan.json) - expected row -> pose/state/launch mapping")
    add("- [launches.json](launches.json) - exact commands, overrides, exit codes, tags")
    add("- `rows-<launch>.jsonl` - raw harness rows copied from the bench output")
    add("- `diag/<launch>.log` - dll-diag.log text appended during that launch")
    add("")
    add("---")
    add("Generated by `scripts/showroom.py`; automatic metrics are evidence inputs, never a visual verdict.")
    add("")
    return "\n".join(L)


# ---------------------------------------------------------------------------
# run / report commands
# ---------------------------------------------------------------------------

def _copy_if_exists(src: Path, dst: Path) -> None:
    if src.is_file():
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)


def cmd_run(args) -> int:
    m = load_manifest(args.manifest)
    launch_names = parse_list(args.launches, [l["name"] for l in m["launches"]], "launches")
    pose_names = parse_list(args.poses, list(m["poses"].keys()), "poses")
    unavail = unavailable_reasons(m)
    if unavail and not args.allow_unavailable:
        print(f"UNAVAILABLE: the {m.get('suite', '?')} showroom suite cannot run on this build. "
              f"No client was launched; no report was written.", flush=True)
        for r in unavail:
            print(f"  - {r}", flush=True)
        fallback = ROOT / "bench" / "showroom" / "showroom-1440p.json"
        print(f"  Fallback (if this is the ultimate manifest): --manifest \"{fallback}\"", flush=True)
        print("  A probe run is possible with --allow-unavailable; its report will be INCOMPLETE "
              "with explicit config / required-mechanism gaps.", flush=True)
        return 2
    run_id = args.run_id or ("showroom-" + dt.datetime.now().strftime("%Y%m%d-%H%M%S"))
    run_id = sanitize(run_id)
    runs_root = Path(args.out_dir) if args.out_dir else (ROOT / "bench" / "showroom" / "runs")
    run_dir = runs_root / run_id
    if run_dir.exists() and any(run_dir.iterdir()):
        raise SystemExit(f"run dir already exists and is not empty: {run_dir}")
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "scenarios").mkdir(exist_ok=True)
    (run_dir / "logs").mkdir(exist_ok=True)
    (run_dir / "diag").mkdir(exist_ok=True)

    # materialize scenarios and save exact inputs
    write_json(run_dir / "manifest.json", m)
    _copy_if_exists(REFERENCES, run_dir / "references.json")
    _copy_if_exists(RUBRIC, run_dir / "rubric.json")
    for name in launch_names:
        launch = launch_by_name(m, name)
        write_json(run_dir / "scenarios" / f"{name}.json",
                   scenario_doc(m, launch, pose_names, args.warmup, args.samples))
    plan = {"rows": plan_rows(m, launch_names, pose_names)}
    write_json(run_dir / "plan.json", plan)
    launch_state = {
        "runId": run_id, "createdAt": now_iso(), "repo": str(ROOT),
        "gitCommit": git_commit(),
        "args": {k: v for k, v in vars(args).items() if not callable(v)},
        "suite": m.get("suite"), "maturity": m.get("maturity"),
        "preflight": {"unavailable": unavail, "allowUnavailable": bool(args.allow_unavailable),
                      "liveKeys": manifest_live_keys(m),
                      "overrideKeys": manifest_override_keys(m)},
        "launches": [],
    }
    write_json(run_dir / "launches.json", launch_state)

    max_fps = int(args.max_fps if args.max_fps else m["target"]["maxFps"])
    any_failed = False
    print(f"showroom run {run_id}")
    print(f"  manifest : {args.manifest}")
    print(f"  out      : {run_dir}")
    print(f"  target   : {m['target']['width']}x{m['target']['height']}  render_scale={m['target']['renderScale']}  MaxFps={max_fps}")
    print(f"  launches : {', '.join(launch_names)}")
    for i, name in enumerate(launch_names):
        if any_failed and not args.keep_going:
            launch_state["launches"].append({"name": name, "overrides": launch_by_name(m, name).get("overrides", ""),
                                             "states": launch_by_name(m, name)["states"], "skipped": True,
                                             "exitCode": None, "timedOut": False})
            write_json(run_dir / "launches.json", launch_state)
            continue
        launch = launch_by_name(m, name)
        build_this = ((i == 0 and not args.no_build) or args.build_every_launch)
        cmd, tag = bench_command(m, run_dir, run_id, launch, args, build_this)
        offset = None
        diag_path = ROOT / "dll-diag.log"
        if diag_path.exists():
            offset = diag_path.stat().st_size
        started = time.time()
        print(f"\n== [{i + 1}/{len(launch_names)}] launch {name} (tag {tag}) ==", flush=True)
        print("   " + " ".join(f'"{c}"' if " " in c else c for c in cmd), flush=True)
        timed_out = False
        stdout = stderr = ""
        try:
            proc = subprocess.run(cmd, cwd=str(ROOT), capture_output=True, text=True,
                                  timeout=int(args.timeout_sec) + 300)
            exit_code = proc.returncode
            stdout, stderr = proc.stdout or "", proc.stderr or ""
        except subprocess.TimeoutExpired as exc:
            timed_out = True
            exit_code = -1
            stdout = (exc.stdout or "") if isinstance(exc.stdout, str) else ""
            stderr = (exc.stderr or "") if isinstance(exc.stderr, str) else ""
        elapsed = time.time() - started
        log_path = run_dir / "logs" / f"{name}.log"
        log_path.write_text(stdout + ("\n--- STDERR ---\n" + stderr if stderr else ""), encoding="utf-8")
        # diag appended during this launch
        _, appended = diag_snapshot(offset)
        diag_out = run_dir / "diag" / f"{name}.log"
        diag_out.write_text(appended, encoding="utf-8")
        # bench outputs
        bench_jsonl = BENCH / f"matrix-{tag}.jsonl"
        bench_done = BENCH / f"matrix-{tag}.done"
        rows_copy = run_dir / f"rows-{name}.jsonl"
        if bench_jsonl.is_file():
            shutil.copyfile(bench_jsonl, rows_copy)
        done = None
        if bench_done.is_file():
            try:
                done = read_json(bench_done)
            except Exception:  # noqa: BLE001
                done = None
        rec = {
            "name": name, "tag": tag, "overrides": launch.get("overrides", ""),
            "states": launch["states"], "poses": pose_names,
            "winWidth": m["target"]["width"], "winHeight": m["target"]["height"],
            "maxFps": max_fps, "warmup": args.warmup or m["defaults"]["warmup"],
            "samples": args.samples or m["defaults"]["samples"],
            "scenario": str(run_dir / "scenarios" / f"{name}.json"),
            "command": cmd, "log": str(log_path), "diagFile": str(diag_out),
            "benchJsonl": str(bench_jsonl), "rowsFile": str(rows_copy) if rows_copy.is_file() else None,
            "done": done, "exitCode": exit_code, "timedOut": timed_out,
            "elapsedSec": round(elapsed, 2), "rowsFound": None, "rowsPlanned": None,
            "build": build_this,
        }
        launch_state["launches"].append(rec)
        write_json(run_dir / "launches.json", launch_state)
        print(f"   exit={exit_code} elapsed={elapsed:.1f}s rows={len(_load_rows_jsonl(rows_copy)) if rows_copy.is_file() else 0}"
              f" diagLines={appended.count(chr(10))} log={log_path}", flush=True)
        if exit_code != 0 or timed_out:
            any_failed = True
            tail = (stdout or "").splitlines()[-25:]
            print("   --- bench log tail ---")
            for line in tail:
                print("   " + line)
            if stderr.strip():
                print("   --- stderr tail ---")
                for line in stderr.splitlines()[-15:]:
                    print("   " + line)

    # always produce a report (gaps make incompleteness explicit)
    report = build_report(run_dir)
    status = "COMPLETE" if report["mechanical_ok"] else "INCOMPLETE"
    print(f"\nshowroom {run_id}: mechanical gates {status}; gaps={len(report['gaps'])}; "
          f"report={run_dir / 'report.md'}")
    if report["gaps"]:
        for g in report["gaps"][:20]:
            print(f"  GAP [{g.get('kind')}] {g.get('id') or g.get('launch') or ''}: {g.get('detail')}")
    # restore options.txt maxFps? bench.ps1 does not restore maxFps; do it explicitly.
    restore = getattr(args, "restore_max_fps", None)
    if restore is not None:
        print(f"note: bench.ps1 leaves maxFps at {max_fps}; pass -MaxFps on the next run or restore options.txt if needed.")
    return 0 if report["mechanical_ok"] else 1


def cmd_report(args) -> int:
    run_dir = Path(args.run_dir)
    if not (run_dir / "manifest.json").is_file():
        raise SystemExit(f"not a showroom run dir (manifest.json missing): {run_dir}")
    report = build_report(run_dir)
    status = "COMPLETE" if report["mechanical_ok"] else "INCOMPLETE"
    print(f"report rebuilt for {run_dir}")
    print(f"  mechanical gates: {status}; gaps={len(report['gaps'])}; caveats={len(report['caveats'])}")
    for g in report["gaps"][:30]:
        print(f"  GAP [{g.get('kind')}] {g.get('id') or g.get('launch') or ''}: {g.get('detail')}")
    print(f"  report.md : {run_dir / 'report.md'}")
    print(f"  contact   : {run_dir / 'contact.png'} ({'ok' if (run_dir / 'contact.png').is_file() else 'not written'})")
    print(f"  blind     : {run_dir / report['artifacts'].get('blind', '')}"
          if report["artifacts"].get("blind") else "  blind     : not written")
    return 0 if report["mechanical_ok"] else 1


# ---------------------------------------------------------------------------
# selftest (no client, no GPU, synthetic rows + images + diag)
# ---------------------------------------------------------------------------

def _selftest_image(path: Path, seed: int, base=(0.45, 0.55, 0.62), tweak=0.0, w=480, h=270):
    pil = _pil()
    Image, ImageDraw = pil[0], pil[4]
    rng = random.Random(seed)
    im = Image.new("RGB", (w, h), (int(base[0] * 255), int(base[1] * 255), int(base[2] * 255)))
    d = ImageDraw.Draw(im)
    # four rough composition boxes: sky top-left, foliage mid-left, water low-left, wall right
    d.rectangle([0, 0, int(w * 0.42), int(h * 0.34)], fill=(150, 185, 235))          # sky
    d.rectangle([0, int(h * 0.36), int(w * 0.42), int(h * 0.60)], fill=(40, 95, 50))  # foliage
    d.rectangle([0, int(h * 0.60), int(w * 0.23), int(h * 0.87)], fill=(50, 80, 150))  # water
    wt = int(255 * tweak)
    d.rectangle([int(w * 0.5), int(h * 0.12), int(w * 0.97), int(h * 0.68)],
                fill=(90 + wt, 70 + wt, 50 + wt))  # wall
    # deterministic pixel noise (so A/A difference is non-zero but small)
    px = im.load()
    for y in range(h):
        for x in range(w):
            r, g, b = px[x, y]
            n = rng.randint(-4, 4)
            px[x, y] = (max(0, min(255, r + n)), max(0, min(255, g + n)), max(0, min(255, b + n)))
    im.save(path)


def cmd_selftest(args) -> int:
    base = ROOT / "bench" / "showroom"
    tmp = Path(tempfile.mkdtemp(prefix="selftest-", dir=str(base)))
    try:
        run_dir = tmp / "run"
        (run_dir / "diag").mkdir(parents=True)
        (run_dir / "scenarios").mkdir(parents=True)
        w, h = 480, 270
        m = {
            "schema": "redstone-showroom/1", "title": "selftest",
            "world": "Synthetic", "primaryPose": "courtyard", "target": {"width": w, "height": h, "renderScale": 67, "maxFps": 240},
            "defaults": {"warmup": 600, "samples": 5, "freezeTicks": True},
            "profile_pins": {"hud_native": 1, "rt_shadows": 1, "rt_samples": 4, "rt_sun_angle": 0.267,
                             "rt_denoise": 1, "rt_hand_denoise": 1, "rt_shadow_strength": 55,
                             "rt_nrc": 1, "rt_lighting": 0, "rtx_lights": 0, "rtx_sky": 0, "rtx_reflections": 0},
            "poses": {"courtyard": {"pose": [20.17, 68.62, -381.82, 45.0], "time": 9000, "role": "selftest",
                                     "rois": {"sky_clouds": {"box": [0.01, 0.01, 0.42, 0.34]},
                                              "foliage": {"box": [0.0, 0.36, 0.42, 0.60]},
                                              "water": {"box": [0.0, 0.60, 0.23, 0.87]},
                                              "wall": {"box": [0.50, 0.12, 0.97, 0.68]}}}},
            "states": {
                "on": {"label": "all-on", "profile": {}},
                "on-b": {"label": "all-on repeat", "profile": {}, "repeat_of": "on"},
                "rr-off": {"label": "RR off", "profile": {"rt_denoise": 0}},
                "nrc-off": {"label": "NRC off", "profile": {"rt_nrc": 0}},
                "rt-off": {"label": "RT off", "profile": {"rt_shadows": 0, "rt_denoise": 0, "rt_hand_denoise": 0, "rt_nrc": 0}},
                "fg-off": {"label": "FG off", "profile": {}},
            },
            "canonicalStateOrder": ["on", "rr-off", "nrc-off", "rt-off", "fg-off"],
            "pairs": ["rr-off", "nrc-off", "rt-off", "fg-off"],
            "launches": [
                {"name": "allon", "overrides": "amd_fg=1;hdr=1", "states": ["on", "on-b", "rr-off", "nrc-off", "rt-off"]},
                {"name": "fg-off", "overrides": "amd_fg=0;hdr=1", "states": ["fg-off"]},
            ],
        }
        validate_manifest(m)
        write_json(run_dir / "manifest.json", m)
        plan_rows_list = []
        for lname in ("allon", "fg-off"):
            launch = launch_by_name(m, lname)
            for s in launch["states"]:
                plan_rows_list.append({"id": f"courtyard-{s}", "pose": "courtyard", "state": s,
                                       "launch": lname, "time": 9000})
        write_json(run_dir / "plan.json", {"rows": plan_rows_list})
        _copy_if_exists(REFERENCES, run_dir / "references.json")
        _copy_if_exists(RUBRIC, run_dir / "rubric.json")
        (run_dir / "scenarios" / "allon.json").write_text("{}\n", encoding="utf-8")

        launches = []
        for li, lname in enumerate(("allon", "fg-off")):
            launch = launch_by_name(m, lname)
            tag = f"selftest-{lname}"
            rows = []
            states = launch["states"]
            for si, state in enumerate(states):
                rid = f"courtyard-{state}"
                png = run_dir / f"matrix-{tag}-{rid}.png"
                if state == "on":
                    _selftest_image(png, 100, tweak=0.0)
                    fps = 95.0
                elif state == "on-b":
                    _selftest_image(png, 101, tweak=0.0)
                    fps = 94.0
                elif state == "rr-off":
                    _selftest_image(png, 102, tweak=0.03)
                    fps = 100.0
                elif state == "nrc-off":
                    _selftest_image(png, 103, tweak=0.08)
                    fps = 90.0
                elif state == "rt-off":
                    _selftest_image(png, 104, tweak=-0.05)
                    fps = 128.0
                else:  # fg-off
                    _selftest_image(png, 105, tweak=0.0)
                    fps = 80.0
                eff = expected_effective(m, launch, state)
                eff.update({"dx12_bench": "0", "upscale_mode": "0", "nrc_gain": "25", "fg_interp_gate_px": "0",
                            "hdr_paper_white_nits": "203", "nrc_res_div": "2", "rt_mask_arm": "0",
                            "rt_sun_cone_live": "0"})
                row = {
                    "schema": "harness/1", "mode": "matrix", "runTag": tag, "id": rid,
                    "fps": fps, "fpsValid": True, "wallSec": 2.0, "frames": 300,
                    "warmupFrames": 600, "sampleCount": 5, "sampleStride": 14, "built": 1200,
                    "maskRaw": "100=0.70 114=0.71 128=0.70 142=0.72 156=0.71",
                    "maskHand": "100=0.69 114=0.70 128=0.69 142=0.71 156=0.70",
                    "maskResolved": "100=0.64 114=0.65 128=0.64 142=0.66 156=0.65" if state not in ("rt-off",) else "",
                    "camPose": "20.17,70.24,-381.82", "yaw": 45.0, "pitch": 0.0,
                    "sunDeg": 34.6, "worldTime": 9000, "playerHealth": 20.0, "playerAlive": True,
                    "warnings": [], "settle": {"mode": "stable", "settled": True, "timedOut": False},
                    "effectiveConfig": eff, "capture": {"png": str(png), "ok": True},
                    "build": {"dllSha256": "a" * 64, "jarSha256": "b" * 64, "adapter": "SELFTEST",
                              "java": "25"},
                }
                rows.append(row)
            with (run_dir / f"rows-{lname}.jsonl").open("w", encoding="utf-8") as fh:
                for r in rows:
                    fh.write(json.dumps(r) + "\n")
            diag_lines = [
                "[dx12-native] createSurface ok handle=0x1 hwnd=0x2 initial=480x270 tier=FLIP_DISCARD+TEARING fmt=24 hdr=1",
                "[dx12-fsr] blit-path dispatch ok #3: src=321x180 out=480x270",
                "[rt-shadow] rt-shadow ok #60: 321x180 tlasSlot=0 built=100 tris=1000 shader=authored spp=4 sunAngle=0.27deg",
                "[rt-denoise] dispatch ok: 321x180 route=direct-diffuse signal=RGBA16F(radiance) frame=10 reset=0 provider='FSR Ray Regeneration - 1.2.1'",
                "[dx12-nrc-gi] metric f=frame=10 counters=1/1 canary=0x00C0FFEE lr=0.002000 resets=0",
                "[dx12-blit] present mode: hdr=1 paperWhite=203 nits cas=0 sharpness=0.60 variant=dx12BlitHdr",
            ]
            if lname == "allon":
                diag_lines.append("[dx12-fg] stats: rendered=100 generated=100 presented=200 appPresents=101 frameID=100 "
                                  "prepareOk=100 prepareFail=0 uplift=2.00x hudRouteCfg=callback gatePx=0.0 interpolation=on hudRoute=callback")
            (run_dir / "diag" / f"{lname}.log").write_text("\n".join(diag_lines) + "\n", encoding="utf-8")
            cmd = ["powershell.exe", "-File", "scripts/bench.ps1", "-Mode", "matrix", "-Tag", tag]
            launches.append({"name": lname, "tag": tag, "overrides": launch["overrides"], "states": states,
                             "maxFps": 240, "exitCode": 0, "timedOut": False, "command": cmd,
                             "benchJsonl": str(run_dir / f"rows-{lname}.jsonl"), "diagFile": str(run_dir / "diag" / f"{lname}.log"),
                             "rowsFound": len(rows), "rowsPlanned": len(rows)})
        write_json(run_dir / "launches.json", {"runId": "selftest-run", "createdAt": now_iso(),
                                               "gitCommit": "selftest", "launches": launches})
        report = build_report(run_dir)
        assert report["mechanical_ok"], f"selftest mechanical gaps: {report['gaps']}"
        assert (run_dir / "contact.png").is_file(), "contact.png not written"
        assert (run_dir / "blind-courtyard.png").is_file(), "blind sheet not written"
        assert (run_dir / "report.md").is_file(), "report.md not written"
        assert "NO CLAIM" in (run_dir / "report.md").read_text(encoding="utf-8")
        assert "rr-off" in report["pairs"]["courtyard"], "rr-off pair missing"
        assert report["repeat"]["courtyard"]["rois"]["wall"]["mae"] >= 0.0
        # NRC-off tweak must register as a positive wall luminance shift
        assert report["pairs"]["courtyard"]["nrc-off"]["rois"]["wall"]["luma_delta_pp"] > 1.0
        # negative control: remove one capture -> hard gap, not silently accepted
        (run_dir / "matrix-selftest-allon-courtyard-nrc-off.png").unlink()
        bad_rows = _load_rows_jsonl(run_dir / "rows-allon.jsonl")
        for r in bad_rows:
            if r["id"] == "courtyard-nrc-off":
                r["capture"]["ok"] = False
        with (run_dir / "rows-allon.jsonl").open("w", encoding="utf-8") as fh:
            for r in bad_rows:
                fh.write(json.dumps(r) + "\n")
        report2 = build_report(run_dir)
        kinds = {g["kind"] for g in report2["gaps"]}
        assert not report2["mechanical_ok"], "missing capture was not flagged"
        assert "capture_missing" in kinds and "capture_not_ok" in kinds, f"expected capture gaps, got {kinds}"
        # diag parser unit checks
        d = analyze_diag("\n".join([
            "[dx12-fsr] blit-path dispatch ok #7: src=1715x964 out=2560x1440",
            "[rt-shadow] rt-shadow ok #123: 1715x964 tlasSlot=0 built=900 tris=1 shader=authored spp=4 sunAngle=0.27deg",
            "[rt-denoise] dispatch ok: 1715x964 route=direct-diffuse signal=RGBA16F(radiance) frame=1 reset=0 provider='FSR Ray Regeneration - 1.2.1'",
            "[dx12-fg] stats: rendered=10 generated=11 presented=21 appPresents=11 frameID=10 prepareOk=10 prepareFail=0 uplift=2.10x gatePx=0.0 interpolation=on hudRoute=callback",
            "[dx12-nrc-gi] metric f=frame=10 x",
            "[dx12-blit] present mode: hdr=1 paperWhite=203 nits cas=0 sharpness=0.60 variant=dx12BlitHdr",
            "[dx12-native] createSurface ok handle=0x1 hwnd=0x2 initial=2560x1440 tier=FLIP_DISCARD+TEARING fmt=24 hdr=1 buffers=0",
        ]))
        assert d["fsr4_blit"]["count"] == 1 and d["fsr4_blit"]["last"]["out"] == "2560x1440"
        assert d["rt_shadow"]["count"] == 1 and d["rt_shadow"]["last"]["spp"] == 4
        assert d["rr_dispatch"]["count"] == 1 and "Ray Regeneration" in d["rr_dispatch"]["last"]["provider"]
        assert d["fg_stats"]["count"] == 1 and d["fg_stats"]["last"]["uplift"] == "2.10"
        assert d["nrc_metric"]["count"] == 1
        assert d["hdr_present"]["last"]["hdr"] == 1 and d["surface_create"]["last"]["fmt"] == 24
        assert d["fatal_hits"]["count"] == 0
        # preflight: the shipped hybrid manifest must be accepted by this checkout; report
        # the ultimate manifest's availability without asserting it is always unavailable
        # (the ultimate suite becomes runnable once rt_path_trace is wired).
        hybrid = load_manifest(DEFAULT_MANIFEST)
        assert unavailable_reasons(hybrid) == [], f"hybrid manifest not accepted: {unavailable_reasons(hybrid)}"
        ult_path = ROOT / "bench" / "showroom" / "showroom-1440p-ultimate.json"
        if ult_path.is_file():
            ult = load_manifest(ult_path)
            print("preflight: hybrid accepted; ultimate: " + ("; ".join(unavailable_reasons(ult)) or "accepted"))
        print("SELFTEST OK: synthetic run + report + contact + blind + negative control + diag parser")
        if args.keep:
            print(f"kept: {tmp}")
        return 0
    finally:
        if not args.keep:
            shutil.rmtree(tmp, ignore_errors=True)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def add_common(p, with_launch_args: bool = True):
    p.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    if with_launch_args:
        p.add_argument("--launches", default="", help="comma list; default all")
        p.add_argument("--poses", default="", help="comma list; default all")
        p.add_argument("--warmup", type=int, default=None, help="override warm-up frames for all rows")
        p.add_argument("--samples", type=int, default=None, help="override sample count")


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="Redstone Renderer 1440p showroom: plan / run / report / selftest")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("plan", help="print launch groups and exact bench commands; launches nothing")
    add_common(p)
    p.add_argument("--max-fps", type=int, default=None)
    p.set_defaults(func=cmd_plan)

    p = sub.add_parser("materialize", help="write per-launch scenario JSONs from the manifest")
    add_common(p)
    p.add_argument("--out", default=None,
                   help="output dir (default: bench/showroom/scenarios/<suite>/ from the manifest)")
    p.set_defaults(func=cmd_materialize)

    p = sub.add_parser("run", help="run every launch through scripts/bench.ps1, then build the report")
    add_common(p)
    p.add_argument("--run-id", default="")
    p.add_argument("--out-dir", default="")
    p.add_argument("--instance-id", default="")
    p.add_argument("--pid-scoped", action="store_true")
    p.add_argument("--no-build", action="store_true")
    p.add_argument("--build-every-launch", action="store_true")
    p.add_argument("--dll-path", default="")
    p.add_argument("--max-fps", type=int, default=None)
    p.add_argument("--timeout-sec", type=int, default=900)
    p.add_argument("--keep-going", action="store_true")
    p.add_argument("--allow-unavailable", action="store_true",
                   help="launch even when manifest keys are not accepted (probe only; report stays INCOMPLETE)")
    p.add_argument("--bench-arg", action="append", default=[])
    p.set_defaults(func=cmd_run)

    p = sub.add_parser("report", help="rebuild report.md/run.json/contact sheets offline from a run dir")
    p.add_argument("--run-dir", required=True)
    p.set_defaults(func=cmd_report)

    p = sub.add_parser("selftest", help="offline synthetic self-test (no client/GPU)")
    p.add_argument("--keep", action="store_true")
    p.set_defaults(func=cmd_selftest)
    return ap


def main(argv=None) -> int:
    ap = build_parser()
    args = ap.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    sys.exit(main())
