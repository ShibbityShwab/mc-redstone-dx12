#!/usr/bin/env python3
"""Opt-lane A/B analyzer (non-shipping).

Consumes harness-v2 matrix JSONLs and their capture PNGs and reports the two
owner-queue measurements:

  --nrc-jsonl <file>       NRC A/B: rows nrc-on-{a,b} / nrc-off-{a,b}
  --rrfg-fg0 <file>        RR/FG pair: rows rr-on-{a,b} / rr-off-{a,b} with amd_fg=0
  --rrfg-fg1 <file>        same scenario file with amd_fg=1
  --out <file>             optional JSON report path

It is a measurement tool only: it never edits configs, launches a client or
changes a factory gate. Exit code 0 when every requested measurement is within
its bound, 1 otherwise (2 for missing/invalid input).
"""
from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path


def rows(path: Path) -> list[dict]:
    out = []
    with path.open(encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                out.append(json.loads(line))
    return out


def capture(row: dict) -> Path | None:
    cap = row.get("capture") or {}
    path = cap.get("png")
    return Path(path) if path and Path(path).exists() else None


def load_rgb(path: Path):
    from PIL import Image  # local import so --help works without Pillow
    return Image.open(path).convert("RGB")


def luma(im):
    return im.convert("L")


def nrc_metrics(on_rows: list[dict], off_rows: list[dict],
                sky_box: tuple[int, int, int, int],
                veil_dc: float, veil_ac: float, veil_cov: float,
                veil_p99: float = 0.02) -> dict:
    on = [r for r in on_rows if r.get("id", "").startswith("nrc-on")]
    off = [r for r in off_rows if r.get("id", "").startswith("nrc-off")]
    issues: list[str] = []
    if len(on) < 2 or len(off) < 2:
        issues.append(f"need >=2 on/off rows, got {len(on)}/{len(off)}")
    if issues:
        return {"status": "error", "issues": issues}

    def mean_capture(rs):
        ims = [load_rgb(capture(r)) for r in rs if capture(r)]
        if len(ims) != len(rs):
            raise ValueError("missing capture PNG")
        w, h = ims[0].size
        acc = [0.0] * (w * h * 3)
        for im in ims:
            if im.size != (w, h):
                raise ValueError("capture size mismatch")
            px = im.tobytes()
            for i, v in enumerate(px):
                acc[i] += v
        return w, h, [a / len(ims) / 255.0 for a in acc]

    w, h, on_mean = mean_capture(on)
    w2, h2, off_mean = mean_capture(off)
    if (w, h) != (w2, h2):
        return {"status": "error", "issues": ["on/off capture sizes differ"]}
    if (w, h) != (1280, 720):
        return {"status": "error", "issues": [f"expected 1280x720 captures, got {w}x{h}"]}

    def px(mean, x, y, c=0):
        return mean[(y * w + x) * 3 + c]

    x0, y0, x1, y1 = sky_box
    sky_on = [px(on_mean, x, y) for y in range(y0, y1) for x in range(x0, x1)]
    sky_off = [px(off_mean, x, y) for y in range(y0, y1) for x in range(x0, x1)]
    sky_on_mean = sum(sky_on) / len(sky_on)
    sky_off_mean = sum(sky_off) / len(sky_off)
    sky_delta = abs(sky_on_mean - sky_off_mean)

    # Whole-frame luma difference, excluding the validated sky patch and the HUD
    # strip (bottom 10%) because the mask/world is what the veil affects.
    diff = [0.0] * (w * h)
    for y in range(h):
        for x in range(w):
            l_on = 0.2126 * px(on_mean, x, y, 0) + 0.7152 * px(on_mean, x, y, 1) + 0.0722 * px(on_mean, x, y, 2)
            l_off = 0.2126 * px(off_mean, x, y, 0) + 0.7152 * px(off_mean, x, y, 1) + 0.0722 * px(off_mean, x, y, 2)
            diff[y * w + x] = l_on - l_off

    # Box low-pass r=16 (simple separable mean over the valid mask).
    r = 16
    low = [0.0] * (w * h)
    valid = [False] * (w * h)
    for y in range(h):
        for x in range(w):
            in_sky = x0 <= x < x1 and y0 <= y < y1
            valid[y * w + x] = (not in_sky) and y < int(h * 0.9)
    for y in range(h):
        for x in range(w):
            s = n = 0.0
            for yy in range(max(0, y - r), min(h, y + r + 1)):
                base = yy * w
                for xx in range(max(0, x - r), min(w, x + r + 1)):
                    if valid[base + xx]:
                        s += diff[base + xx]
                        n += 1
            low[y * w + x] = s / n if n else 0.0
    vals = [low[y * w + x] for y in range(h) for x in range(w) if valid[y * w + x]]
    dc = sum(vals) / len(vals)
    ac = (sum((v - dc) ** 2 for v in vals) / len(vals)) ** 0.5
    cov = sum(1 for v in vals if v > 0.02) / len(vals)
    svals = sorted(vals)
    p99 = svals[int(0.99 * (len(svals) - 1))]
    ok = (sky_delta <= 1e-3 and abs(dc) <= veil_dc and ac <= veil_ac
          and cov <= veil_cov and p99 <= veil_p99)
    return {
        "status": "pass" if ok else "fail",
        "sky": {"on": round(sky_on_mean, 6), "off": round(sky_off_mean, 6),
                "delta": round(sky_delta, 6), "bound": 1e-3},
        "veil": {"dc": round(dc, 6), "ac": round(ac, 6), "coverage": round(cov, 6),
                 "p99": round(p99, 6),
                 "bounds": {"dc": veil_dc, "ac": veil_ac, "coverage": veil_cov,
                            "p99": veil_p99}},
        "captures": [str(capture(r)) for r in on + off],
        "note": "veil bounds are proposed; owner approval required for the case gate",
    }


def paired_metrics(fg0_rows: list[dict], fg1_rows: list[dict]) -> dict:
    """Per-launch RR cost, then FG-on vs FG-off interaction.

    The FG state is startup-latched, so each launch has one FG state and both RR
    states. Clock/power drift between launches dominates global medians; computing
    the RR cost inside each launch and only then comparing the FG-on/FG-off pairs
    removes that drift.
    """
    def launches(rs):
        out: dict[str, dict[str, list[float]]] = {}
        for r in rs:
            rid = str(r.get("id", ""))
            fps = float(r.get("fps", 0.0))
            if fps <= 0 or not (rid.startswith("rr-on") or rid.startswith("rr-off")):
                continue
            tag = str(r.get("runTag") or f"launch-{len(out)}")
            slot = "on" if rid.startswith("rr-on") else "off"
            out.setdefault(tag, {"on": [], "off": []})[slot].append(fps)
        return out

    def med(v):
        return statistics.median(v) if v else 0.0

    fg0 = launches(fg0_rows)
    fg1 = launches(fg1_rows)
    fg0 = {t: v for t, v in fg0.items() if v["on"] and v["off"]}
    fg1 = {t: v for t, v in fg1.items() if v["on"] and v["off"]}
    if len(fg0) < 1 or len(fg1) < 1:
        return {"status": "error",
                "issues": [f"need >=1 launch with rr-on+rr-off per FG state, got {len(fg0)}/{len(fg1)}"]}
    tags0 = sorted(fg0)
    tags1 = sorted(fg1)
    n = min(len(tags0), len(tags1))
    rows = []
    for i in range(n):
        c0 = 1.0 - med(fg0[tags0[i]]["on"]) / med(fg0[tags0[i]]["off"])
        c1 = 1.0 - med(fg1[tags1[i]]["on"]) / med(fg1[tags1[i]]["off"])
        rows.append({"repeat": i + 1, "tag_fg0": tags0[i], "tag_fg1": tags1[i],
                     "rr_cost_fg0": round(c0, 4), "rr_cost_fg1": round(c1, 4),
                     "interaction": round(c1 - c0, 4),
                     "fg0_on": round(med(fg0[tags0[i]]["on"]), 2),
                     "fg0_off": round(med(fg0[tags0[i]]["off"]), 2),
                     "fg1_on": round(med(fg1[tags1[i]]["on"]), 2),
                     "fg1_off": round(med(fg1[tags1[i]]["off"]), 2)})
    interactions = [r["interaction"] for r in rows]
    med_i = statistics.median(interactions)
    spread = max(interactions) - min(interactions)
    # No claimed interaction if the median is inside the repeat spread.
    status = "pass" if abs(med_i) <= max(spread, 0.02) else "fail"
    return {
        "status": status,
        "per_launch": rows,
        "rr_cost_fg0_median": round(statistics.median([r["rr_cost_fg0"] for r in rows]), 4),
        "rr_cost_fg1_median": round(statistics.median([r["rr_cost_fg1"] for r in rows]), 4),
        "interaction_median": round(med_i, 4),
        "interaction_spread": round(spread, 4),
        "note": ("RR cost is measured inside each launch; interaction = rr_cost(fg1)-rr_cost(fg0). "
                 "Requires both FG states below the fps cap; masks/images compared separately."),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--nrc-jsonl")
    ap.add_argument("--rrfg-fg0")
    ap.add_argument("--rrfg-fg1")
    ap.add_argument("--sky-box", default="112,104,160,152")
    ap.add_argument("--veil-dc", type=float, default=0.005)
    ap.add_argument("--veil-ac", type=float, default=0.005)
    ap.add_argument("--veil-coverage", type=float, default=0.05)
    ap.add_argument("--veil-p99", type=float, default=0.02)
    ap.add_argument("--out")
    args = ap.parse_args()
    report: dict = {}
    ok = True
    try:
        if args.nrc_jsonl:
            rs = rows(Path(args.nrc_jsonl))
            box = tuple(int(v) for v in args.sky_box.split(","))
            report["nrc"] = nrc_metrics(rs, rs, box, args.veil_dc, args.veil_ac,
                                        args.veil_coverage, args.veil_p99)
            ok = ok and report["nrc"]["status"] == "pass"
        if args.rrfg_fg0 and args.rrfg_fg1:
            report["rrfg"] = paired_metrics(rows(Path(args.rrfg_fg0)), rows(Path(args.rrfg_fg1)))
            ok = ok and report["rrfg"]["status"] == "pass"
    except Exception as exc:  # noqa: BLE001 - report the concrete input error
        report["error"] = repr(exc)
        print(json.dumps(report, indent=2))
        return 2
    print(json.dumps(report, indent=2))
    if args.out:
        Path(args.out).write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
