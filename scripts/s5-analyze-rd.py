#!/usr/bin/env python
"""Analyse the S5 render-distance leg (task-5 leg 3).

Input: bench/s5-rd-results.json (written by scripts/s5-render-distance.ps1), which
points at a per-leg copy of latest.log. The draw counter is the Java-side
`[dx12-diag] draws=<cumulative>` line emitted at most every 5 s; a pair of such
lines inside the steady window gives draws/second, and dividing by that leg's
measured fps gives draws/frame. That, with fps and the GPU 3D engine utilisation
sampled from the WDDM counters, is the GPU-vs-CPU evidence.

Output: bench/s5-rd-analysis.json + a markdown table on stdout.
"""
import argparse
import json
import math
import re
from pathlib import Path

DRAW_RE = re.compile(r'\[(\d\d):(\d\d):(\d\d)\].*\[STDERR\]: \[dx12-diag\] draws=(\d+)')
SESSION_RE = re.compile(r'\[(\d\d):(\d\d):(\d\d)\].*\[bench(?:-v2)?\] session start:')


def clk_s(h, m, s):
    return int(h) * 3600 + int(m) * 60 + int(s)


def parse_draws(log_path: Path):
    if not log_path.exists():
        return dict(pairs=[], session_start=None, first=None, last=None)
    text = log_path.read_text(encoding='utf-8', errors='replace')
    sm = SESSION_RE.search(text)
    session_start = clk_s(*sm.groups()) if sm else None
    lines = []
    for m in DRAW_RE.finditer(text):
        t = clk_s(m.group(1), m.group(2), m.group(3))
        lines.append((t, int(m.group(4))))
    if not lines:
        return dict(pairs=[], session_start=session_start, first=None, last=None)
    # keep lines at/after the scenario session start (title-screen counters excluded)
    if session_start is not None:
        sel = [ln for ln in lines if ln[0] >= session_start]
        if len(sel) < 2:
            sel = lines[-3:]
    else:
        sel = lines
    pairs = []
    for (t1, d1), (t2, d2) in zip(sel, sel[1:]):
        dt = t2 - t1
        if dt <= 0:
            dt += 24 * 3600
        dd = d2 - d1
        if dt >= 2 and dd > 0:
            pairs.append(dict(t1=t1, t2=t2, dt=dt, dd=dd, draws_per_s=round(dd / dt, 1)))
    return dict(pairs=pairs, session_start=session_start,
                first=sel[0], last=sel[-1], lines=len(sel))


def median(vals):
    if not vals:
        return None
    s = sorted(vals)
    return s[len(s) // 2]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--results', required=True)
    ap.add_argument('--out', required=True)
    args = ap.parse_args()

    res = json.loads(Path(args.results).read_text(encoding='utf-8'))
    legs_out = []
    for leg in res.get('legs', []):
        rd = leg.get('rd')
        draws = parse_draws(Path(leg.get('latestLogCopy', '')))
        fps = leg.get('fps') or {}
        fps_mean = fps.get('mean')
        pairs = draws.get('pairs', [])
        dpf_vals = []
        for p in pairs:
            if fps_mean and fps_mean > 0:
                dpf_vals.append(p['draws_per_s'] / fps_mean)
        dpf_med = round(median(dpf_vals), 1) if dpf_vals else None
        # cumulative rate across the whole selected window (more robust than one pair)
        first = draws.get('first')
        last = draws.get('last')
        dd_total = None
        dt_total = None
        dpf_total = None
        if first and last:
            dd_total = last[1] - first[1]
            dt_total = last[0] - first[0]
            if dt_total <= 0:
                dt_total += 24 * 3600
            if dt_total > 0 and fps_mean:
                dpf_total = round((dd_total / dt_total) / fps_mean, 1)
        gpu = leg.get('gpu3dUtil') or {}
        out = dict(
            rd=rd, ok=leg.get('ok'), fps=fps, fpsRows=[r.get('fps') for r in (leg.get('rows') or [])],
            sceneBuilt=leg.get('sceneBuilt'), sceneSections=leg.get('sceneSections'),
            sceneTris=leg.get('sceneTris'), sceneTlasFail=leg.get('sceneTlasFail'),
            gpu3dUtilMean=gpu.get('mean'), gpu3dUtilMax=gpu.get('max'),
            cpuOneCorePct=leg.get('cpuOneCorePct'),
            drawPairs=pairs, drawPairsCount=len(pairs),
            drawsPerFrameMedian=dpf_med, drawsPerFrameTotal=dpf_total,
            drawsWindow=dict(first=first, last=last, dd=dd_total, dt=dt_total),
            sampleCount=draws.get('lines', 0),
            deviceRemoved=leg.get('deviceRemoved'), deviceHung=leg.get('deviceHung'),
            optionsMaxFps=leg.get('optionsMaxFps'),
            builtRows=leg.get('builtRows'),
        )
        legs_out.append(out)
        print(f"rd={rd}: fps_mean={fps_mean} fps_rows={out['fpsRows']} "
              f"draw_pairs={len(pairs)} draws/frame(median)={dpf_med} (total)={dpf_total} "
              f"gpu3d={gpu.get('mean')}% cpu1core={leg.get('cpuOneCorePct')}% "
              f"built={leg.get('sceneBuilt')} sections={leg.get('sceneSections')}")

    # ---- markdown table
    md = ['| renderDistance | fps mean | fps min..max | fps rows | draws/frame | draw pairs | '
          'gpu 3D util | cpu 1-core | sections | built |',
          '|---|---|---|---|---|---|---|---|---|---|']
    for o in legs_out:
        fps = o.get('fps') or {}
        fr = ','.join(str(round(v, 1)) for v in o.get('fpsRows') or [] if v is not None)
        md.append('| {rd} | {mean} | {mn}..{mx} | {rows} | {dpf} | {n} | {gpu}% | {cpu}% | {sec} | {built} |'.format(
            rd=o['rd'], mean=fps.get('mean'), mn=fps.get('min'), mx=fps.get('max'), rows=fr,
            dpf=o['drawsPerFrameMedian'], n=o['drawPairsCount'],
            gpu=o['gpu3dUtilMean'], cpu=o['cpuOneCorePct'],
            sec=o['sceneSections'], built=o['sceneBuilt']))
    table = '\n'.join(md)
    print()
    print(table)

    # ---- verdict evidence, computed not asserted
    fps_series = [(o['rd'], (o.get('fps') or {}).get('mean')) for o in legs_out]
    fps_series = [(rd, f) for rd, f in fps_series if f is not None]
    verdict = dict()
    if len(fps_series) >= 2:
        f0 = fps_series[0][1]
        f_last = fps_series[-1][1]
        verdict['fps_first_rd'] = fps_series[0]
        verdict['fps_last_rd'] = fps_series[-1]
        verdict['fps_ratio_last_over_first'] = round(f_last / f0, 3) if f0 else None
        verdict['fps_limited_by_120_cap_at_low_rd'] = [
            rd for rd, f in fps_series if f > 118.0]
        dpf = [(o['rd'], o['drawsPerFrameMedian']) for o in legs_out if o['drawsPerFrameMedian']]
        if len(dpf) >= 2:
            verdict['draws_per_frame_first'] = dpf[0]
            verdict['draws_per_frame_last'] = dpf[-1]
            verdict['draws_per_frame_ratio'] = round(dpf[-1][1] / dpf[0][1], 3) if dpf[0][1] else None
        utils = [(o['rd'], o['gpu3dUtilMean']) for o in legs_out if o['gpu3dUtilMean'] is not None]
        if utils:
            verdict['gpu_util_by_rd'] = utils
    out = dict(schema='s5-rd-analysis/1', results=args.results, legs=legs_out,
               verdict=verdict, markdown=table)
    Path(args.out).write_text(json.dumps(out, indent=2), encoding='utf-8')
    print()
    print('verdict evidence: ' + json.dumps(verdict))
    print(f'wrote {args.out}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
