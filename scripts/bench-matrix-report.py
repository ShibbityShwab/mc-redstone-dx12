#!/usr/bin/env python3
"""bench-matrix-report.py - turn harness-v2 JSONL rows into a markdown report.

Why this exists: the scenario matrix writes one JSONL row per scenario, and the
comparison rules are the part that must not be left to memory:

  * matrix mode may compare fps and images; parallel mode may compare images
    only, never timing (N clients share one GPU, so a delta is contention).
  * every row carries the effective config read back from the file after the
    setters ran, plus DLL/jar hashes and the adapter name. If any of that
    differs from the baseline, the comparison is CHECK, not PASS: a number
    produced by a different config must never be read as a regression of the
    current one.
  * determinism: the same scenario id must produce identical mask statistics
    within one session and across launches. If it does not, the harness is not
    deterministic and every A/B it produced is suspect - so this script fails
    with a non-zero exit instead of printing a polite note.

Usage:
  bench-matrix-report.py --current bench/matrix-sun1.jsonl
  bench-matrix-report.py --current bench/matrix-sun1.jsonl --baseline bench/baseline-matrix.jsonl
  bench-matrix-report.py --current run-b.jsonl --baseline run-a.jsonl --out report.md
"""
import argparse
import json
import os
import sys
import warnings
from pathlib import Path

# image_mean uses Pillow only to summarise a capture; on Pillow 12+ getdata() emits a
# DeprecationWarning on stderr. Harmless, and stderr noise breaks naive PowerShell
# wrappers, so keep it quiet.
warnings.filterwarnings("ignore", message=".*getdata.*")

# Tolerances, same intent as the single-pass harness: fps is noisy, image
# brightness is not, masks sit in between (the resolved one is denoiser output
# and gets the widest band).
TOL = {
    "fps": 5.0,          # percent
    "imageMean": 3.0,    # percent
    "maskRaw": 10.0,     # percent of the metric
    "maskHand": 10.0,
    "maskResolved": 20.0,
}
DET_TOL_ABS = 2.0e-3      # absolute, mask values are 0..1
# Why 2e-3 and not 0: the RT dispatch jitters the ray origin per frame, so even
# with frozen time/pose the 5-sample mean of the same scenario moves by ~1e-3
# between repeats. 2e-3 is above that noise floor and far below any real A/B
# difference (the denoiser A/B moves the mask by ~0.16).
CONFIG_KEYS = [
    "render_scale", "hud_native", "rt_shadows", "rt_samples", "rt_sun_angle",
    "rt_denoise", "rt_hand_denoise", "rt_shadow_strength", "gbuffer", "amd_fg",
    "rt_nrc", "dx12_fog", "rt_sun_cone_live",
]


def warn(msg):
    print("WARN: " + msg, file=sys.stderr)


def series_pairs(text):
    """'120=0.351 180=0.352' -> [(120, 0.351), ...]"""
    out = []
    if not text:
        return out
    for tok in str(text).split():
        if "=" not in tok:
            continue
        k, _, v = tok.partition("=")
        try:
            out.append((int(k), float(v)))
        except ValueError:
            continue
    return out


def series_mean(text):
    vals = [v for _, v in series_pairs(text)]
    return sum(vals) / len(vals) if vals else None


def pct_delta(cur, ref):
    if cur is None or ref is None or ref == 0:
        return None
    return 100.0 * (cur - ref) / ref


def image_mean(path):
    """Mean luminance of a screenshot. The engine writes the PNG bottom-up;
    vertical flip does not change the mean, so it is not needed here."""
    if not path or not os.path.isfile(path):
        return None
    try:
        from PIL import Image  # bundled with the DSH python
    except Exception:
        return None
    try:
        with Image.open(path) as im:
            im = im.convert("RGB")
            px = list(im.getdata())
        n = len(px)
        if n == 0:
            return None
        return sum((r + g + b) / (3.0 * 255.0) for r, g, b in px) / n
    except Exception:
        return None


def load_rows(path):
    rows = []
    with open(path, "r", encoding="utf-8") as f:
        for lineno, line in enumerate(f, 1):
            line = line.strip()
            if not line:
                continue
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError as e:
                warn("skipping malformed line %d in %s: %s" % (lineno, path, e))
    return rows


def config_of(row):
    """The renderer config actually applied, from the row (not the profile name)."""
    cfg = row.get("effectiveConfig") or {}
    out = {}
    for k in CONFIG_KEYS:
        if k in cfg:
            out[k] = str(cfg[k])
    return out


def build_of(row):
    b = row.get("build") or {}
    return {
        "dll": b.get("dllSha256"),
        "jar": b.get("jarSha256") or b.get("jarName"),
        "adapter": b.get("adapter"),
    }


def baseline_differences(cur_rows, base_rows):
    """Reasons the baseline must not be compared against, strongest first."""
    if not cur_rows or not base_rows:
        return ["no rows on one side"]
    reasons = []
    cb, bb = build_of(cur_rows[0]), build_of(base_rows[0])
    for key, label in (("dll", "renderer DLL hash"), ("jar", "mod jar hash"),
                       ("adapter", "adapter")):
        c, b = cb.get(key), bb.get(key)
        if c and b and c != b:
            reasons.append("%s: current=%s baseline=%s" % (label, str(c)[:16], str(b)[:16]))
    cc, bc = config_of(cur_rows[0]), config_of(base_rows[0])
    for k in CONFIG_KEYS:
        if k in cc and k in bc and cc[k] != bc[k]:
            reasons.append("config %s: current=%s baseline=%s" % (k, cc[k], bc[k]))
    return reasons


def group_by_id(rows):
    groups = {}
    for r in rows:
        groups.setdefault(r.get("id"), []).append(r)
    return groups


def det_delta(rows, field):
    """Max absolute sample-to-sample delta across rows for one mask field."""
    series = [series_pairs(r.get(field)) for r in rows]
    series = [s for s in series if s]
    if len(series) < 2:
        return None
    # Compare by sample index so runs with different frame counters still match.
    worst = 0.0
    n = min(len(s) for s in series)
    for i in range(n):
        vals = [s[i][1] for s in series]
        worst = max(worst, max(vals) - min(vals))
    return worst


def fmt(v, nd=4):
    if v is None:
        return "-"
    if isinstance(v, bool):
        return "yes" if v else "no"
    return ("%%.%df" % nd) % v


def fmt_pct(v, nd=1):
    if v is None:
        return "-"
    return ("%%+.%df%%%%" % nd) % v


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--current", required=True, help="JSONL from this run")
    ap.add_argument("--baseline", default="", help="JSONL to compare against")
    ap.add_argument("--out", default="", help="also write the markdown here")
    ap.add_argument("--no-images", action="store_true", help="skip PNG means")
    args = ap.parse_args()

    cur = load_rows(args.current)
    if not cur:
        print("ERROR: no rows in %s" % args.current, file=sys.stderr)
        return 4
    base = load_rows(args.baseline) if args.baseline else []
    parallel = str(cur[0].get("mode")) == "parallel"
    mode = "parallel" if parallel else "matrix"

    lines = []
    lines.append("### harness-v2 report - `%s` (%s mode)" % (args.current, mode))
    lines.append("")
    b0 = build_of(cur[0])
    cfg0 = config_of(cur[0])
    lines.append("- adapter: `%s`" % (b0.get("adapter") or "?"))
    lines.append("- renderer DLL sha256: `%s`" % (str(b0.get("dll") or "?")[:16]))
    lines.append("- mod jar: `%s` / `%s`" % (b0.get("jar"), str(b0.get("jar") or "?")[:16]))
    shown = ", ".join("%s=%s" % (k, cfg0[k]) for k in CONFIG_KEYS if k in cfg0)
    lines.append("- effective config of row 0: %s" % (shown or "(none recorded)"))
    if parallel:
        lines.append("")
        lines.append("> **Parallel mode: images and masks only.** fps is not measured and "
                     "timing must not be compared between instances - they share one GPU, "
                     "so any wall-time or fps delta is contention, not the build.")
    lines.append("")

    # ---- baseline validity ------------------------------------------------
    invalid = []
    if base:
        invalid = baseline_differences(cur, base)
        if invalid:
            lines.append("> **BASELINE INVALIDATED - every verdict below is CHECK, not PASS.**")
            for r in invalid:
                lines.append("> - %s" % r)
            lines.append("")

    base_by_id = {}
    for r in base:
        base_by_id.setdefault(r.get("id"), r)

    # ---- table ------------------------------------------------------------
    headers = ["scenario", "idx"]
    if not parallel:
        headers += ["wall s", "fps"]
    headers += ["img mean", "mask raw", "mask hand", "mask res", "capture", "verdict"]
    lines.append("| " + " | ".join(headers) + " |")
    lines.append("|" + "|".join(["---"] * len(headers)) + "|")

    checks = []
    walls = []
    for r in cur:
        rid = r.get("id")
        b = base_by_id.get(rid)
        cells = ["`%s`" % rid, str(r.get("index", "-"))]
        verdict_bits = []

        wall = r.get("wallSec")
        if isinstance(wall, (int, float)):
            walls.append(wall)
        if not parallel:
            cells.append(fmt(wall, 2))
            fps = r.get("fps")
            d = pct_delta(fps, b.get("fps") if b else None)
            cells.append("%s (%s)" % (fmt(fps, 1), fmt_pct(d)))
            if b is not None and fps is not None and d is not None and abs(d) > TOL["fps"]:
                verdict_bits.append("fps %s" % fmt_pct(d))

        img = None if args.no_images else image_mean((r.get("capture") or {}).get("png"))
        dimg = pct_delta(img, (b.get("imageMean") if b else None))
        if b is not None and "imageMean" in b and img is not None:
            d = pct_delta(img, b.get("imageMean"))
            dimg = d
            if d is not None and abs(d) > TOL["imageMean"]:
                verdict_bits.append("image %s" % fmt_pct(d))
        cells.append(fmt(img, 4) if img is not None else "-")

        for field, tolkey in (("maskRaw", "maskRaw"), ("maskHand", "maskHand"),
                              ("maskResolved", "maskResolved")):
            m = series_mean(r.get(field))
            if m is None:
                cells.append("-")
                continue
            if b is not None:
                mb = series_mean(b.get(field))
                d = pct_delta(m, mb)
                cells.append("%s (%s)" % (fmt(m), fmt_pct(d)))
                if d is not None and abs(d) > TOL[tolkey]:
                    verdict_bits.append("%s %s" % (field.replace("mask", "").lower(),
                                                   fmt_pct(d)))
            else:
                cells.append(fmt(m))

        cap = r.get("capture") or {}
        cells.append(fmt(bool(cap.get("ok"))))
        if not cap.get("ok"):
            verdict_bits.append("no capture")
        if r.get("warnings"):
            verdict_bits.append("%d warning(s)" % len(r["warnings"]))

        if invalid:
            verdict = "CHECK (baseline)"
            checks.append(rid)
        elif b is None and base:
            verdict = "CHECK (new)"
            checks.append(rid)
        elif not verdict_bits:
            verdict = "PASS"
        else:
            verdict = "CHECK -> " + ", ".join(verdict_bits)
            checks.append(rid)
        cells.append(verdict)
        lines.append("| " + " | ".join(cells) + " |")

    if walls and not parallel:
        lines.append("")
        lines.append("per-scenario wall time: mean %.2f s, min %.2f s, max %.2f s, total %.1f s "
                     "(%d scenarios)" % (sum(walls) / len(walls), min(walls), max(walls),
                                         sum(walls), len(walls)))

    # ---- determinism ------------------------------------------------------
    cur_groups = group_by_id(cur)
    det_rows = [(rid, rs) for rid, rs in cur_groups.items() if len(rs) > 1]
    det_failed = False
    if det_rows or base:
        lines.append("")
        lines.append("#### determinism (same scenario id, mask statistics)")
        lines.append("")
        lines.append("Tolerance: max absolute sample delta <= %.0e on raw / hand / resolved. "
                     "Deltas are per sample position across rows, so frame counters may differ."
                     % DET_TOL_ABS)
        lines.append("")
        lines.append("| scenario | repeats | where | max d raw | max d hand | max d res | verdict |")
        lines.append("|---|---|---|---|---|---|---|")

        for rid, rs in det_rows:
            worst = [det_delta(rs, f) for f in ("maskRaw", "maskHand", "maskResolved")]
            ok = all(w is None or w <= DET_TOL_ABS for w in worst)
            if not ok:
                det_failed = True
            lines.append("| `%s` | %d | same session | %s | %s | %s | %s |" % (
                rid, len(rs), fmt(worst[0], 6), fmt(worst[1], 6), fmt(worst[2], 6),
                "PASS" if ok else "**FAIL**"))

        if base and not invalid:
            for rid, rs in sorted(cur_groups.items()):
                if rid not in base_by_id:
                    continue
                pair = [rs[0], base_by_id[rid]]
                worst = [det_delta(pair, f) for f in ("maskRaw", "maskHand", "maskResolved")]
                ok = all(w is None or w <= DET_TOL_ABS for w in worst)
                if not ok:
                    det_failed = True
                lines.append("| `%s` | 2 | across launches | %s | %s | %s | %s |" % (
                    rid, fmt(worst[0], 6), fmt(worst[1], 6), fmt(worst[2], 6),
                    "PASS" if ok else "**FAIL**"))
        elif base and invalid:
            lines.append("")
            lines.append("Cross-launch determinism is not evaluated: the baseline was produced "
                         "by a different build/config, so agreement is not expected.")

        if det_failed:
            lines.append("")
            lines.append("> **NON-DETERMINISTIC HARNESS.** The rows above disagree on mask "
                         "statistics beyond tolerance; any A/B produced by this configuration "
                         "must not be trusted. Re-run before drawing conclusions.")

    lines.append("")
    if det_failed:
        lines.append("**Verdict: CHECK - determinism failed**")
    elif invalid:
        lines.append("**Verdict: CHECK - baseline invalidated** (%s)" % "; ".join(invalid))
    elif checks:
        lines.append("**Verdict: CHECK** - %s" % ", ".join(sorted(set(checks))))
    else:
        lines.append("**Verdict: PASS**")

    text = "\n".join(lines) + "\n"
    print(text)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    if det_failed:
        return 3
    return 0


if __name__ == "__main__":
    sys.exit(main())
