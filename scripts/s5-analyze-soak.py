#!/usr/bin/env python
"""Analyse the S5 soak leg (task-5 leg 1).

Inputs:
  --csv         the 15 s sampler CSV written by scripts/s5-run-soak.ps1
  --meta        bench/s5-soak-meta.json (offsets, restored state, bench done)
  --diag        <repo>/dll-diag.log (native diag, append-only)
  --diag-offset byte offset where this soak started
  --jsonl       per-scenario rows written by the harness
  --latest-log  copy of latest.log for the leg
  --out         JSON output

Reports, with numbers, what the acceptance asks for:
  * VRAM (per-process WDDM dedicated) slope + plateau over the >=10 min soak
  * working-set slope + plateau
  * TLAS/BLAS census (sections/built/tris) over time and per pose; tlasFail
  * rt-shadow ok / rt-hand ok dispatch counters
  * fps series (mean/min/max, first half vs second half, per pose)
  * device-removal / crash evidence
"""
import argparse
import csv
import json
import math
import re
from pathlib import Path


def parse_diag(path: Path, offset: int):
    out = dict(scenes=[], shadow_ok=0, hand_ok=0, tlas_failed=0,
               device_removed=0, device_hung=0, mask_series=0, blit_max=0)
    if not path.exists():
        return out
    with path.open('rb') as f:
        if offset < 0:
            offset = 0
        f.seek(offset)
        data = f.read()
    text = data.decode('utf-8', 'replace')
    for m in re.finditer(
            r'rt-shadow scene: sections=(\d+) built=(\d+) tris=(\d+) tlasSlot=(-?\d+) tlasFail=(\d+)',
            text):
        out['scenes'].append(dict(sections=int(m.group(1)), built=int(m.group(2)),
                                  tris=int(m.group(3)), tlasfail=int(m.group(5))))
    out['shadow_ok'] = len(re.findall(r'rt-shadow ok #', text))
    out['hand_ok'] = len(re.findall(r'rt-hand ok #', text))
    out['tlas_failed'] = len(re.findall(r'TLAS rebuild FAILED', text))
    out['device_removed'] = len(re.findall(r'DEVICE_REMOVED|DXGI_ERROR_DEVICE_REMOVED', text))
    out['device_hung'] = len(re.findall(r'DEVICE_HUNG|DXGI_ERROR_DEVICE_HUNG', text))
    out['mask_series'] = len(re.findall(r'rt-shadow mask stats: bench', text))
    blits = re.findall(r'blit-path dispatch ok #(\d+)', text)
    out['blit_max'] = int(blits[-1]) if blits else 0
    return out


def load_jsonl(path: Path):
    rows = []
    if not path.exists():
        return rows
    for line in path.read_text(encoding='utf-8', errors='replace').splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            rows.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return rows


def stats(values):
    if not values:
        return None
    n = len(values)
    s = sorted(values)
    mean = sum(values) / n
    return dict(count=n, mean=round(mean, 3), min=round(s[0], 3), max=round(s[-1], 3),
                median=round(s[n // 2], 3),
                std=round(math.sqrt(sum((v - mean) ** 2 for v in values) / n), 3))


def slope(points):
    """Least-squares slope of (x, y) in y-units per x-unit."""
    n = len(points)
    if n < 2:
        return 0.0
    sx = sum(p[0] for p in points)
    sy = sum(p[1] for p in points)
    sxx = sum(p[0] * p[0] for p in points)
    sxy = sum(p[0] * p[1] for p in points)
    den = n * sxx - sx * sx
    if abs(den) < 1e-12:
        return 0.0
    return (n * sxy - sx * sy) / den


def series_report(rows, key, label, t_key='in_world_s'):
    pts = []
    for r in rows:
        try:
            t = float(str(r[t_key]).strip())
            v = float(str(r[key]).strip())
        except (KeyError, TypeError, ValueError):
            continue
        if v <= 0:
            continue
        pts.append((t, v))
    if not pts:
        return dict(label=label, ok=False, reason='no positive samples')
    vals = [p[1] for p in pts]
    tmax = max(p[0] for p in pts)
    tmin = min(p[0] for p in pts)
    first = pts[0][1]
    peak = max(vals)
    last = pts[-1][1]
    window = min(120.0, max(30.0, (tmax - tmin) / 4.0))
    tail = [p[1] for p in pts if p[0] >= tmax - window]
    prev = [p[1] for p in pts if tmax - 2 * window <= p[0] < tmax - window]
    early = [p[1] for p in pts if p[0] <= tmin + window]
    report = dict(
        label=label, ok=True, count=len(pts), first=round(first, 3), last=round(last, 3),
        peak=round(peak, 3), min=round(min(vals), 3),
        series=dict(t=[round(p[0], 1) for p in pts], v=[round(p[1], 3) for p in pts]),
        window_s=round(window, 1),
        first_window_mean=round(sum(early) / len(early), 3) if early else None,
        tail_mean=round(sum(tail) / len(tail), 3) if tail else None,
        prev_window_mean=round(sum(prev) / len(prev), 3) if prev else None,
        tail_minus_prev=round((sum(tail) / len(tail)) - (sum(prev) / len(prev)), 3)
        if tail and prev else None,
        overall_slope_per_min=round(slope(pts) * 60.0, 3),
        slope_after_120s_per_min=round(slope([p for p in pts if p[0] >= tmin + 120.0]) * 60.0, 3)
        if len([p for p in pts if p[0] >= tmin + 120.0]) >= 2 else None,
        late_slope_per_min=round(slope([p for p in pts if p[0] >= tmax - 300.0]) * 60.0, 3)
        if len([p for p in pts if p[0] >= tmax - 300.0]) >= 2 else None,
    )
    return report


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--csv', required=True)
    ap.add_argument('--meta', required=True)
    ap.add_argument('--diag', required=True)
    ap.add_argument('--diag-offset', type=int, default=0)
    ap.add_argument('--jsonl', required=True)
    ap.add_argument('--latest-log', default='')
    ap.add_argument('--out', required=True)
    args = ap.parse_args()

    meta = json.loads(Path(args.meta).read_text(encoding='utf-8'))
    raw_rows = list(csv.DictReader(Path(args.csv).open(encoding='utf-8', errors='replace')))
    # elapsed_s is measured from the bench child start; put the series on an
    # in-world clock (t=0 at the first sample whose phase is in-world).
    in_world = []
    for r in raw_rows:
        try:
            if str(r.get('phase', '')).strip() == 'in-world' and float(str(r.get('elapsed_s') or '0').strip()) > 0:
                in_world.append(r)
        except (TypeError, ValueError):
            continue
    t0 = None
    for r in in_world:
        try:
            t0 = float(str(r['elapsed_s']).strip())
            break
        except (TypeError, ValueError):
            continue
    for r in in_world:
        try:
            r['in_world_s'] = float(str(r['elapsed_s']).strip()) - (t0 or 0.0)
        except (TypeError, ValueError):
            r['in_world_s'] = ''
    all_rows = raw_rows
    for r in all_rows:
        try:
            r['in_world_s'] = float(str(r['elapsed_s']).strip()) - (t0 or 0.0)
        except (TypeError, ValueError):
            r['in_world_s'] = ''

    diag = parse_diag(Path(args.diag), args.diag_offset or 0)
    jsonl = load_jsonl(Path(args.jsonl))

    # ---- VRAM / working set (in-world only)
    vram = series_report(in_world, 'gpu_ded_mb', 'per-process dedicated VRAM (MB)')
    vram_local = series_report(in_world, 'gpu_local_mb', 'per-process local VRAM (MB)')
    ws = series_report(in_world, 'ws_mb', 'process working set (MB)')
    gpu_util = series_report(in_world, 'gpu3d_util_pct', 'GPU 3D engine utilization (%)')

    # ---- fps across rows
    fps_vals = [r.get('fps') for r in jsonl if r.get('fpsValid') and r.get('fps') is not None]
    fps_vals = [float(v) for v in fps_vals]
    half = len(fps_vals) // 2
    fps_report = stats(fps_vals)
    if fps_report:
        fps_report['first_half_mean'] = round(sum(fps_vals[:half]) / max(1, half), 2)
        fps_report['second_half_mean'] = round(sum(fps_vals[half:]) / max(1, len(fps_vals) - half), 2)

    # ---- per-pose census from JSONL (+ per-pose fps)
    per_pose = {}
    for r in jsonl:
        pose = str(r.get('poseRequested', 'n/a'))
        built = r.get('built')
        rt = str(r.get('rt', '') or '')
        sections = None
        m = re.search(r'sections=(\d+)', rt)
        if m:
            sections = int(m.group(1))
        p = per_pose.setdefault(pose, dict(rows=0, built=[], sections=[], fps=[], sun=[]))
        p['rows'] += 1
        if isinstance(built, int) and built >= 0:
            p['built'].append(built)
        if sections is not None:
            p['sections'].append(sections)
        if r.get('fpsValid') and r.get('fps') is not None:
            p['fps'].append(float(r['fps']))
        if r.get('sunDeg') is not None:
            p['sun'].append(float(r['sunDeg']))
    pose_report = {}
    for pose, p in per_pose.items():
        pose_report[pose] = dict(
            rows=p['rows'],
            built_min=min(p['built']) if p['built'] else None,
            built_max=max(p['built']) if p['built'] else None,
            built_last=p['built'][-1] if p['built'] else None,
            built_stable=(len(set(p['built'])) <= 2) if p['built'] else None,
            sections_min=min(p['sections']) if p['sections'] else None,
            sections_max=max(p['sections']) if p['sections'] else None,
            fps_mean=round(sum(p['fps']) / len(p['fps']), 2) if p['fps'] else None,
            fps_min=round(min(p['fps']), 2) if p['fps'] else None,
            fps_max=round(max(p['fps']), 2) if p['fps'] else None,
            sun_deg=round(sum(p['sun']) / len(p['sun']), 3) if p['sun'] else None,
        )

    # ---- diag scene time-series summary
    scene = dict(count=len(diag['scenes']))
    if diag['scenes']:
        s0 = diag['scenes'][0]
        sl = diag['scenes'][-1]
        scene.update(first=s0, last=sl,
                     sections_min=min(s['sections'] for s in diag['scenes']),
                     sections_max=max(s['sections'] for s in diag['scenes']),
                     built_min=min(s['built'] for s in diag['scenes']),
                     built_max=max(s['built'] for s in diag['scenes']),
                     tris_min=min(s['tris'] for s in diag['scenes']),
                     tris_max=max(s['tris'] for s in diag['scenes']),
                     tlasfail_max=max(s['tlasfail'] for s in diag['scenes']))

    # ---- sampling cadence / gaps
    gaps = []
    prev = None
    for r in in_world:
        try:
            t = float(str(r['elapsed_s']).strip())
        except (TypeError, ValueError):
            continue
        if prev is not None:
            gaps.append(t - prev)
        prev = t

    # ---- verdict flags
    verdict = {}
    if vram.get('ok'):
        verdict['vram_bounded'] = (abs(vram.get('late_slope_per_min') or 0) < 30.0 and
                                   (vram.get('tail_minus_prev') is None or
                                    abs(vram['tail_minus_prev']) < 100.0))
        verdict['vram_late_slope_per_min'] = vram.get('late_slope_per_min')
        verdict['vram_plateau_delta_mb'] = vram.get('tail_minus_prev')
    if ws.get('ok'):
        verdict['ws_bounded'] = (abs(ws.get('late_slope_per_min') or 0) < 30.0)
        verdict['ws_late_slope_per_min'] = ws.get('late_slope_per_min')
    verdict['fps_stable'] = bool(fps_report and
                                 abs(fps_report['first_half_mean'] - fps_report['second_half_mean']) <=
                                 max(5.0, 0.05 * fps_report['mean']))
    verdict['fps_first_half'] = fps_report['first_half_mean'] if fps_report else None
    verdict['fps_second_half'] = fps_report['second_half_mean'] if fps_report else None
    verdict['device_removed'] = diag['device_removed']
    verdict['device_hung'] = diag['device_hung']
    verdict['tlas_rebuild_failures'] = diag['tlas_failed']
    verdict['no_crash'] = diag['device_removed'] == 0 and diag['device_hung'] == 0
    verdict['all_poses_built_stable'] = all(
        (v['built_stable'] is not False) for v in pose_report.values())

    out = dict(
        schema='s5-soak-analysis/1',
        meta=meta,
        duration=dict(total_s=meta.get('totalSec'), in_world_s=meta.get('inWorldSec'),
                      rows=len(jsonl), samples=len(raw_rows), in_world_samples=len(in_world),
                      sample_gap_mean_s=round(sum(gaps) / len(gaps), 2) if gaps else None,
                      sample_gap_max_s=round(max(gaps), 2) if gaps else None),
        vram=vram, vram_local=vram_local, working_set=ws, gpu_utilization=gpu_util,
        fps=fps_report, per_pose=pose_report,
        diag=dict(scene=scene, shadow_ok_lines=diag['shadow_ok'], hand_ok_lines=diag['hand_ok'],
                  tlas_rebuild_failed=diag['tlas_failed'], mask_series=diag['mask_series'],
                  device_removed=diag['device_removed'], device_hung=diag['device_hung'],
                  blit_max=diag['blit_max']),
        verdict=verdict,
    )
    Path(args.out).write_text(json.dumps(out, indent=2), encoding='utf-8')

    # ---- human summary
    gap_mean = out['duration']['sample_gap_mean_s']
    gap_max = out['duration']['sample_gap_max_s']
    print('=== S5 SOAK ANALYSIS ===')
    print(f"duration: total={meta.get('totalSec')}s in-world={meta.get('inWorldSec')}s "
          f"rows={len(jsonl)} in-world-samples={len(in_world)} "
          f"sample-gap mean={gap_mean if gap_mean is not None else 'n/a'}s "
          f"max={gap_max if gap_max is not None else 'n/a'}s")
    for rep in (vram, vram_local, ws, gpu_util):
        if rep.get('ok'):
            print(f"{rep['label']}: first={rep['first']} last={rep['last']} peak={rep['peak']} "
                  f"tail_mean={rep['tail_mean']} prev_window={rep['prev_window_mean']} "
                  f"late_slope={rep['late_slope_per_min']} /min")
    if fps_report:
        print(f"fps: mean={fps_report['mean']} min={fps_report['min']} max={fps_report['max']} "
              f"first_half={fps_report.get('first_half_mean')} second_half={fps_report.get('second_half_mean')}")
    print(f"diag scenes={scene.get('count')} sections={scene.get('sections_min')}..{scene.get('sections_max')} "
          f"built={scene.get('built_min')}..{scene.get('built_max')} tris={scene.get('tris_min')}..{scene.get('tris_max')} "
          f"tlasFail_max={scene.get('tlasfail_max')}")
    print(f"counters: shadow_ok_lines={diag['shadow_ok']} hand_ok_lines={diag['hand_ok']} "
          f"tlas_rebuild_failed={diag['tlas_failed']} device_removed={diag['device_removed']} "
          f"device_hung={diag['device_hung']}")
    for pose, v in pose_report.items():
        print(f"pose {pose}: rows={v['rows']} built={v['built_min']}..{v['built_max']} stable={v['built_stable']} "
              f"fps={v['fps_mean']} ({v['fps_min']}..{v['fps_max']})")
    print(f"verdict: {json.dumps(verdict, indent=None)}")
    print(f"wrote {args.out}")
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
