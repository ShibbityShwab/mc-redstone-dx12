#!/usr/bin/env python
"""Exposure A/B analysis for task-5 leg 2: DX12 vs OpenGL on the same world/pose/time.

Inputs (all optional except --out):
  --dx12-harness   bench/matrix-<tag>-s5exp-capture.png   DX12 render target BEFORE the
                   FSR upscale (857x482, stored bottom-up - flipped here)
  --dx12-desktop   bench/s5-dx12-desktop.png              DX12 presented window (1280x720
                   after FSR + HUD composite)
  --ogl-desktop    bench/s5-ogl-desktop.png               OpenGL presented window (1280x720)
  --dx12-rect / --ogl-rect  the .rect.json sidecars (provenance: foreground state, size)
  --out            JSON output
  --montage        optional side-by-side PNG of the two presented frames

The comparison is on a fixed central crop (rows 8-78 %, cols 10-90 %), the same crop
scripts/bench-image-stats.py uses for the harness images, so HUD elements (hotbar,
chat) cannot bias the brightness number. Both presented frames should be 1280x720;
a mismatch is reported, not hidden.
"""
import argparse
import json
from pathlib import Path

from PIL import Image
import numpy as np

CROP = (0.10, 0.90, 0.08, 0.78)   # x0, x1, y0, y1 fractions (same as bench-image-stats.py)


def load_rgb(path):
    if not path:
        return None
    p = Path(path)
    if not p.exists():
        return None
    return Image.open(p).convert('RGB')


def luma_stats(img, crop=CROP, bins=16):
    a = np.asarray(img, dtype=np.float32) / 255.0
    h, w, _ = a.shape
    x0, x1 = int(crop[0] * w), int(crop[1] * w)
    y0, y1 = int(crop[2] * h), int(crop[3] * h)
    c = a[y0:y1, x0:x1, :]
    luma = 0.2126 * c[..., 0] + 0.7152 * c[..., 1] + 0.0722 * c[..., 2]
    hist, edges = np.histogram(luma, bins=bins, range=(0.0, 1.0))
    hist = hist.astype(np.float64) / max(1, luma.size)
    rgb = [float(c[..., i].mean()) for i in range(3)]
    return dict(
        size=[w, h], crop=[x0, y0, x1 - x0, y1 - y0], crop_pixels=int(luma.size),
        luma_mean=round(float(luma.mean()), 5),
        luma_median=round(float(np.median(luma)), 5),
        luma_p10=round(float(np.percentile(luma, 10)), 5),
        luma_p50=round(float(np.percentile(luma, 50)), 5),
        luma_p90=round(float(np.percentile(luma, 90)), 5),
        luma_p99=round(float(np.percentile(luma, 99)), 5),
        luma_std=round(float(luma.std()), 5),
        rgb_mean=[round(v, 5) for v in rgb],
        hist=[round(float(v), 6) for v in hist],
        hist_edges=[round(float(e), 3) for e in edges],
    )


def compare(a_img, b_img, label):
    """Same-size comparison: mean absolute luma difference + correlation."""
    if a_img is None or b_img is None:
        return None
    if a_img.size != b_img.size:
        b_img = b_img.resize(a_img.size, Image.BILINEAR)
    aa = np.asarray(a_img, dtype=np.float32) / 255.0
    bb = np.asarray(b_img, dtype=np.float32) / 255.0
    al = 0.2126 * aa[..., 0] + 0.7152 * aa[..., 1] + 0.0722 * aa[..., 2]
    bl = 0.2126 * bb[..., 0] + 0.7152 * bb[..., 1] + 0.0722 * bb[..., 2]
    a = al.ravel()
    b = bl.ravel()
    a_std = float(a.std())
    b_std = float(b.std())
    if a_std > 1e-6 and b_std > 1e-6:
        corr = float(np.corrcoef(a, b)[0, 1])
    else:
        corr = None
    return dict(label=label, mean_abs_luma_diff=round(float(np.abs(a - b).mean()), 5),
                correlation=round(corr, 5) if corr is not None else None,
                luma_ratio_b_over_a=round(float(bl.mean() / al.mean()), 5) if al.mean() > 1e-9 else None)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dx12-harness', default='')
    ap.add_argument('--dx12-desktop', default='')
    ap.add_argument('--ogl-desktop', default='')
    ap.add_argument('--dx12-rect', default='')
    ap.add_argument('--ogl-rect', default='')
    ap.add_argument('--out', required=True)
    ap.add_argument('--montage', default='')
    args = ap.parse_args()

    harness = load_rgb(args.dx12_harness)
    harness_flipped = harness.transpose(Image.FLIP_TOP_BOTTOM) if harness is not None else None
    dx12_desk = load_rgb(args.dx12_desktop)
    ogl_desk = load_rgb(args.ogl_desktop)

    out = dict(schema='s5-exposure-analysis/1')
    if harness is not None:
        out['dx12_harness_raw'] = luma_stats(harness)
        out['dx12_harness_flipped'] = luma_stats(harness_flipped)
    if dx12_desk is not None:
        out['dx12_desktop'] = luma_stats(dx12_desk)
    if ogl_desk is not None:
        out['ogl_desktop'] = luma_stats(ogl_desk)

    if harness_flipped is not None and ogl_desk is not None:
        out['harness_vs_ogl'] = compare(harness_flipped, ogl_desk, 'DX12 harness(before FSR, flipped) vs OGL presented')
    if dx12_desk is not None and ogl_desk is not None:
        out['presented_ab'] = compare(dx12_desk, ogl_desk, 'DX12 presented vs OGL presented')

    # brightness ratios, the headline number
    ratios = {}
    if harness_flipped is not None and ogl_desk is not None:
        ratios['harness_over_ogl'] = round(
            out['dx12_harness_flipped']['luma_mean'] / out['ogl_desktop']['luma_mean'], 4)
    if dx12_desk is not None and ogl_desk is not None:
        ratios['presented_dx12_over_ogl'] = round(
            out['dx12_desktop']['luma_mean'] / out['ogl_desktop']['luma_mean'], 4)
    out['brightness_ratios'] = ratios

    for rect_key, path in (('dx12_rect', args.dx12_rect), ('ogl_rect', args.ogl_rect)):
        if path and Path(path).exists():
            out[rect_key] = json.loads(Path(path).read_text(encoding='utf-8'))

    # side-by-side montage for the doc (presented frames only)
    if args.montage and dx12_desk is not None and ogl_desk is not None:
        h = min(dx12_desk.size[1], ogl_desk.size[1])
        a = dx12_desk.resize((int(dx12_desk.size[0] * h / dx12_desk.size[1]), h), Image.BILINEAR)
        b = ogl_desk.resize((int(ogl_desk.size[0] * h / ogl_desk.size[1]), h), Image.BILINEAR)
        montage = Image.new('RGB', (a.size[0] + b.size[0] + 4, h), (32, 32, 32))
        montage.paste(a, (0, 0))
        montage.paste(b, (a.size[0] + 4, 0))
        montage.save(args.montage)
        out['montage'] = args.montage

    Path(args.out).write_text(json.dumps(out, indent=2), encoding='utf-8')

    print('=== S5 EXPOSURE A/B ===')
    if 'dx12_harness_flipped' in out:
        s = out['dx12_harness_flipped']
        print(f"DX12 harness (before FSR, flipped): size={s['size']} crop={s['crop']} "
              f"luma mean={s['luma_mean']} median={s['luma_median']} p10={s['luma_p10']} p90={s['luma_p90']} rgb={s['rgb_mean']}")
    if 'dx12_desktop' in out:
        s = out['dx12_desktop']
        print(f"DX12 presented desktop:           size={s['size']} crop={s['crop']} "
              f"luma mean={s['luma_mean']} median={s['luma_median']} p10={s['luma_p10']} p90={s['luma_p90']} rgb={s['rgb_mean']}")
    if 'ogl_desktop' in out:
        s = out['ogl_desktop']
        print(f"OpenGL presented desktop:         size={s['size']} crop={s['crop']} "
              f"luma mean={s['luma_mean']} median={s['luma_median']} p10={s['luma_p10']} p90={s['luma_p90']} rgb={s['rgb_mean']}")
    if out.get('presented_ab'):
        c = out['presented_ab']
        print(f"presented A/B: meanAbsDiff={c['mean_abs_luma_diff']} correlation={c['correlation']} "
              f"luma_ratio(ogl/dx12)={c['luma_ratio_b_over_a']}")
    if out.get('harness_vs_ogl'):
        c = out['harness_vs_ogl']
        print(f"harness vs OGL: meanAbsDiff={c['mean_abs_luma_diff']} correlation={c['correlation']} "
              f"luma_ratio(ogl/dx12)={c['luma_ratio_b_over_a']}")
    print('brightness ratios: ' + json.dumps(ratios))
    print(f"wrote {args.out}")
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
