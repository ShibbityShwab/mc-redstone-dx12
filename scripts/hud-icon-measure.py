#!/usr/bin/env python3
"""Measure GUI item-icon size in a PrintWindow capture of Minecraft (26.4 DX12 client).

The bug under test: item icons drawn from the GUI item atlas come out ~1/8 size
("super super small, you can barely see them") while text/backgrounds are fine.

Two independent measurements, both anchored on the hotbar:

  diff mode (preferred, needs before+after captures of the same pose):
      the only pixels that change between the two builds are the item icons, so the
      connected components of |after-before| inside the hotbar strip ARE the icons.
      Their horizontal pitch gives guiScale (slot pitch = 20 logical px), which in turn
      gives the expected icon size (16 logical px * guiScale).

  solo mode (single capture):
      inside each slot's 16x16-logical inner rect, item art has high local gradient
      while the translucent slot panel is smooth, so a Sobel threshold isolates the icon.

Usage:
  python hud-icon-measure.py before.png after.png [--scale N] [--json before.json]
  python hud-icon-measure.py shot.png --scale 3
Outputs a per-slot table, writes <stem>-zoom.png crops, exits non-zero if the after
icon is smaller than 70% of 16*guiScale px (i.e. the bug is still present).
"""
import json
import os
import sys

import numpy as np
from PIL import Image

HOTBAR_LOGICAL_W = 182.0
SLOT_PITCH_LOGICAL = 20.0
ICON_LOGICAL = 16.0
HOTBAR_LOGICAL_H = 22.0
ICON_INSET_LOGICAL = 3.0       # icon x offset inside the hotbar (1px border + 2px pad)


def load_rgb(path):
    return np.asarray(Image.open(path).convert("RGB"), dtype=np.float32)


def load_meta(png):
    js = os.path.splitext(png)[0] + ".json"
    if os.path.exists(js):
        with open(js, "r", encoding="utf-8-sig") as f:
            m = json.load(f)
        off = m.get("clientOffset") or {}
        size = m.get("clientSize") or {}
        return (int(off.get("x", 0)), int(off.get("y", 0)),
                int(size.get("width", 0)), int(size.get("height", 0)))
    return (0, 0, 0, 0)


def components(mask, min_px=6):
    """Tiny 4-connected component labeller (no scipy in this runtime)."""
    h, w = mask.shape
    seen = np.zeros((h, w), dtype=bool)
    out = []
    ys, xs = np.nonzero(mask)
    for y0, x0 in zip(ys, xs):
        if seen[y0, x0]:
            continue
        stack = [(y0, x0)]
        seen[y0, x0] = True
        ymin = ymax = y0
        xmin = xmax = x0
        n = 0
        while stack:
            y, x = stack.pop()
            n += 1
            if y < ymin: ymin = y
            if y > ymax: ymax = y
            if x < xmin: xmin = x
            if x > xmax: xmax = x
            for dy, dx in ((1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)):
                ny, nx = y + dy, x + dx
                if 0 <= ny < h and 0 <= nx < w and mask[ny, nx] and not seen[ny, nx]:
                    seen[ny, nx] = True
                    stack.append((ny, nx))
        if n >= min_px:
            out.append((xmin, ymin, xmax, ymax, n))
    return out


def sobel_mag(gray):
    gx = np.zeros_like(gray)
    gy = np.zeros_like(gray)
    gx[:, 1:-1] = gray[:, 2:] - gray[:, :-2]
    gy[1:-1, :] = gray[2:, :] - gray[:-2, :]
    return np.sqrt(gx * gx + gy * gy)


def hotbar_origin(client_w, client_h, scale):
    """Top-left of the 182x22 logical hotbar, in bitmap pixels."""
    cw = client_w / scale
    ch = client_h / scale
    x = cw / 2.0 - HOTBAR_LOGICAL_W / 2.0
    y = ch - HOTBAR_LOGICAL_H
    return x * scale, y * scale


def slot_rects(client_w, client_h, scale, ox, oy):
    """(x0,y0,x1,y1) bitmap rect of each slot's 16x16-logical icon area."""
    rects = []
    for k in range(9):
        x0 = ox + (k * SLOT_PITCH_LOGICAL + ICON_INSET_LOGICAL) * scale
        y0 = oy + ICON_INSET_LOGICAL * scale
        rects.append((int(round(x0)), int(round(y0)),
                      int(round(x0 + ICON_LOGICAL * scale)), int(round(y0 + ICON_LOGICAL * scale))))
    return rects


def detect_scale_from_row(blobs):
    """guiScale from the horizontal pitch of the icon blobs (slot pitch = 20 logical px)."""
    if len(blobs) < 3:
        return None, None
    blobs = sorted(blobs, key=lambda b: b[0])
    cx = [(b[0] + b[2]) / 2.0 for b in blobs]
    d = np.diff(cx)
    d = d[d > 2]
    if d.size == 0:
        return None, None
    pitch = float(np.median(d))
    s = int(round(pitch / SLOT_PITCH_LOGICAL))
    return (s if s >= 1 else None), pitch


def zoom_crop(img, rects, out_path, scale, pad=6):
    """Side-by-side zoom of the 9 slot icon rects, for eyeballing / evidence."""
    if scale is None or scale < 1:
        scale = 1
    tiles = []
    f = max(2, int(round(96.0 / (ICON_LOGICAL * scale))))
    for (x0, y0, x1, y1) in rects:
        a = max(0, x0 - pad)
        b = max(0, y0 - pad)
        c = min(img.shape[1], x1 + pad)
        d = min(img.shape[0], y1 + pad)
        if c <= a or d <= b:
            continue
        t = img[b:d, a:c]
        t = np.asarray(Image.fromarray(t.astype(np.uint8)).resize(
            (t.shape[1] * f, t.shape[0] * f), Image.NEAREST), dtype=np.float32)
        tiles.append(t)
    if not tiles:
        return None
    h = max(t.shape[0] for t in tiles)
    w = sum(t.shape[1] for t in tiles)
    out = np.zeros((h, w, 3), dtype=np.float32)
    x = 0
    for t in tiles:
        out[:t.shape[0], x:x + t.shape[1]] = t
        x += t.shape[1]
    Image.fromarray(out.astype(np.uint8)).save(out_path)
    return out_path


def report(rows, scale, pitch, label):
    print(f"\n== {label} ==")
    if scale:
        extra = f"  slot pitch={pitch:.1f}px" if pitch else ""
        print(f"guiScale={scale}{extra}  expected icon = 16*{scale} = {16*scale}px")
    else:
        print("guiScale: undetermined")
    print(f"{'slot':>4} {'bbox':>22} {'w':>4} {'h':>4} {'px':>6}")
    sizes = []
    for r in rows:
        k, (x0, y0, x1, y1, n) = r
        w = x1 - x0 + 1
        h = y1 - y0 + 1
        sizes.append(max(w, h))
        print(f"{k:>4} ({x0:>4},{y0:>4})-({x1:>4},{y1:>4}) {w:>4} {h:>4} {n:>6}")
    if sizes:
        print(f"median icon extent = {np.median(sizes):.1f}px"
              + (f"  ({100.0*np.median(sizes)/(16*scale):.0f}% of 16*guiScale)" if scale else ""))
    return sizes


def main(argv):
    args = [a for a in argv[1:]]
    scale = None
    meta_png = None
    if "--scale" in args:
        i = args.index("--scale")
        scale = int(args[i + 1])
        del args[i:i + 2]
    if "--json" in args:
        i = args.index("--json")
        meta_png = args[i + 1]
        del args[i:i + 2]
    pngs = [a for a in args if a.lower().endswith(".png")]
    if not pngs:
        print(__doc__)
        return 2

    ox, oy, cw, ch = load_meta(meta_png or pngs[0])
    base = load_rgb(pngs[0])
    if cw <= 0 or ch <= 0:
        cw, ch = base.shape[1], base.shape[0]
    print(f"bitmap {base.shape[1]}x{base.shape[0]}  client offset=({ox},{oy}) client={cw}x{ch}")

    if len(pngs) >= 2:
        after = load_rgb(pngs[1])
        if after.shape != base.shape:
            print(f"WARN: image sizes differ ({base.shape} vs {after.shape}); bring both captures "
                  "from the same window size")
            return 2
        diff = np.abs(after - base).max(axis=2)
        # search the bottom 45% of the client area only
        y_start = oy + int(ch * 0.55)
        region = np.zeros_like(diff, dtype=bool)
        region[y_start:, ox:ox + cw] = diff[y_start:, ox:ox + cw] > 12.0
        blobs = components(region, min_px=8)
        # keep icon-like blobs (not whole-screen noise)
        blobs = [b for b in blobs if (b[2] - b[0]) <= 0.35 * cw and (b[3] - b[1]) <= 0.35 * ch]
        blobs.sort(key=lambda b: -b[4])
        blobs = blobs[:9]
        s_meas, pitch = detect_scale_from_row(blobs)
        if scale is None:
            scale = s_meas
        if scale:
            hx, hy = hotbar_origin(cw, ch, scale)
            rects = slot_rects(cw, ch, scale, ox + hx, oy + hy)
            rows = []
            for k, (x0, y0, x1, y1) in enumerate(rects):
                inside = [b for b in blobs
                          if x0 <= (b[0] + b[2]) / 2 <= x1 and y0 - 8 <= (b[1] + b[3]) / 2 <= y1 + 8]
                if not inside:
                    rows.append((k, (x0, y0, x0, y0, 0)))
                    continue
                b = max(inside, key=lambda t: t[4])
                rows.append((k, b))
            sizes = report(rows, scale, pitch, f"diff {os.path.basename(pngs[0])} -> {os.path.basename(pngs[1])}")
            zoom_crop(after, rects, os.path.splitext(pngs[1])[0] + "-zoom.png", scale)
            good = sizes and np.median(sizes) >= 0.7 * 16 * scale
            print("VERDICT:", "icons are full size" if good else "ICONS STILL TINY")
            return 0 if good else 1
        report([(i, b) for i, b in enumerate(blobs)], None, pitch, "diff (scale unknown)")
        return 0
    # solo mode: gradient inside each slot rect
    if not scale:
        print("solo mode needs --scale N (read it from the atlas log line or 182px/20px pitch)")
        return 2
    hx, hy = hotbar_origin(cw, ch, scale)
    rects = slot_rects(cw, ch, scale, ox + hx, oy + hy)
    gray = base.mean(axis=2)
    rows = []
    for k, (x0, y0, x1, y1) in enumerate(rects):
        sub = gray[max(0, y0):y1, max(0, x0):x1]
        if sub.size == 0:
            continue
        mag = sobel_mag(sub)
        thr = max(16.0, float(np.percentile(mag, 92)))
        m = mag > thr
        if m.sum() < 8:
            rows.append((k, (x0, y0, x0, y0, int(m.sum()))))
            continue
        ys, xs = np.nonzero(m)
        rows.append((k, (int(x0 + xs.min()), int(y0 + ys.min()), int(x0 + xs.max()), int(y0 + ys.max()), int(m.sum()))))
    sizes = report(rows, scale, None, f"solo {os.path.basename(pngs[0])} (gradient)")
    zoom_crop(base, rects, os.path.splitext(pngs[0])[0] + "-zoom.png", scale)
    good = sizes and np.median(sizes) >= 0.7 * 16 * scale
    print("VERDICT:", "icons are full size" if good else "ICONS TINY (gradient measure)")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
