#!/usr/bin/env python3
"""Run every safe graphics scene through the bench harness and build one contact sheet + summary.

This is the "move me through the scenes" driver:
  * each scene file is a self-contained bench scenario (platform, gamerules, spawn,
    time/pose per row, PNG capture);
  * feature profiles that would freeze the client when toggled live are NOT used;
    a scene row only changes camera/time;
  * the script reports per-row mask means, fps, player health/alive and warnings,
    so an unsafe scene or a drifting camera is visible instead of silently saved.

Usage: python scripts/gfx-suite.py [--no-build] [--scenes glob]
Outputs: bench/gfx-suite/summary.json, bench/gfx-suite/contact.png
"""
from __future__ import annotations

import argparse
import glob
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = ROOT / "bench"
OUT = BENCH / "gfx-suite"
INSTANCE = "DX12-26.4-factory"


def load_env() -> dict:
    env = dict(os.environ)
    local = ROOT / "factory" / "env.local.json"
    if local.exists():
        for key, value in json.loads(local.read_text(encoding="utf-8")).items():
            if isinstance(value, str) and key not in env:
                env[key] = value
    return env


def series_mean(text) -> float | None:
    values = []
    for token in str(text or "").split():
        if "=" in token:
            try:
                values.append(float(token.split("=")[1]))
            except ValueError:
                pass
    return round(sum(values) / len(values), 3) if values else None


def run_scene(name: str, scene: Path, env: dict, build: bool) -> dict:
    tag = f"gfx-{name}"
    cmd = [
        "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
        "-File", str(ROOT / "scripts" / "bench.ps1"),
        "-Mode", "matrix", "-Scenarios", str(scene), "-Tag", tag,
        "-InstanceId", INSTANCE, "-PidScoped",
        "-ClientStateFile", f"factory/tmp/{tag}-state.json", "-TimeoutSec", "240",
    ]
    if not build:
        cmd.append("-NoBuild")
    proc = subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, text=True,
                          timeout=420)
    jsonl = BENCH / f"matrix-{tag}.jsonl"
    rows = []
    if jsonl.exists():
        for line in jsonl.read_text(encoding="utf-8").splitlines():
            if line.strip():
                rows.append(json.loads(line))
    tail = [line for line in proc.stdout.splitlines()
            if "rows=" in line or "BENCH RESULT" in line or "REFUSED" in line]
    out = []
    for row in rows:
        capture = row.get("capture") or {}
        out.append({
            "id": row.get("id"),
            "fps": row.get("fps"),
            "maskRaw": series_mean(row.get("maskRaw")),
            "maskHand": series_mean(row.get("maskHand")),
            "maskResolved": series_mean(row.get("maskResolved")),
            "capture": capture.get("png"),
            "camPose": row.get("camPose"),
            "poseRequested": row.get("poseRequested"),
            "playerHealth": row.get("playerHealth"),
            "playerAlive": row.get("playerAlive"),
            "warnings": row.get("warnings") or [],
        })
    return {"scene": name, "file": str(scene.relative_to(ROOT)), "exit": proc.returncode,
            "rows": out, "tail": tail[-2:]}


def contact_sheet(results: list[dict]) -> str | None:
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        print("PIL unavailable; skipping contact sheet")
        return None
    cells = []
    for result in results:
        for row in result["rows"]:
            png = row.get("capture")
            if png and Path(png).is_file():
                cells.append((result["scene"], row))
    if not cells:
        return None
    cell_w, cell_h, pad, label_h = 426, 240, 8, 40
    cols = 3
    rows_n = (len(cells) + cols - 1) // cols
    sheet = Image.new("RGB", (cols * (cell_w + pad) + pad,
                              rows_n * (cell_h + label_h + pad) + pad), (18, 18, 20))
    draw = ImageDraw.Draw(sheet)
    for i, (scene, row) in enumerate(cells):
        image = Image.open(row["capture"]).convert("RGB").resize((cell_w, cell_h))
        x = pad + (i % cols) * (cell_w + pad)
        y = pad + (i // cols) * (cell_h + label_h + pad)
        sheet.paste(image, (x, y))
        draw.rectangle([x, y + cell_h, x + cell_w, y + cell_h + label_h], fill=(30, 30, 34))
        draw.text((x + 5, y + cell_h + 3),
                  f"{scene} / {row['id']}  fps {round(row['fps'] or 0, 1)}", fill=(240, 240, 245))
        draw.text((x + 5, y + cell_h + 16),
                  f"mask r/h/d {row['maskRaw']}/{row['maskHand']}/{row['maskResolved']}"
                  f"  hp {row['playerHealth']} alive {row['playerAlive']}", fill=(175, 180, 190))
        warn = "; ".join(str(w) for w in row["warnings"][:1])[:78]
        draw.text((x + 5, y + cell_h + 28), warn, fill=(210, 160, 120))
    OUT.mkdir(parents=True, exist_ok=True)
    target = OUT / "contact.png"
    sheet.save(target)
    return str(target.relative_to(ROOT))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--scenes", default="bench/scenes/*.json")
    args = parser.parse_args()
    env = load_env()
    scenes = sorted(Path(ROOT).glob(args.scenes))
    if not scenes:
        print(f"no scenes matched {args.scenes}")
        return 2
    results = []
    for scene in scenes:
        name = scene.stem
        print(f"== {name} ==", flush=True)
        result = run_scene(name, scene, env, build=not args.no_build)
        print("  ", result["tail"], flush=True)
        results.append(result)
    OUT.mkdir(parents=True, exist_ok=True)
    summary = {
        "schema": "mc-redstone-dx12/gfx-suite/1",
        "scenes": results,
        "contact": contact_sheet(results),
    }
    (OUT / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    unsafe = 0
    failed_runs = 0
    for result in results:
        if result["exit"] != 0 or not result["rows"]:
            failed_runs += 1
            print(f"  RUN-FAILED {result['scene']} exit={result['exit']} rows={len(result['rows'])}",
                  flush=True)
        for row in result["rows"]:
            flags = []
            if row["playerAlive"] is False or (row["playerHealth"] is not None and row["playerHealth"] < 20):
                flags.append("PLAYER-UNSAFE")
                unsafe += 1
            if any("pose drift" in str(w) for w in row["warnings"]):
                flags.append("POSE-DRIFT")
            print(f"  {result['scene']}/{row['id']}: mask {row['maskRaw']}/{row['maskHand']}/"
                  f"{row['maskResolved']} fps {round(row['fps'] or 0, 1)} hp {row['playerHealth']} "
                  f"{' '.join(flags)}", flush=True)
    print(f"summary: {OUT / 'summary.json'}  contact: {summary['contact']}  "
          f"unsafe_rows={unsafe} failed_runs={failed_runs}")
    return 0 if unsafe == 0 and failed_runs == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
