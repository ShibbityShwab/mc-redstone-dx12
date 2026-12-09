#!/usr/bin/env python3
"""Measure hotbar item-icon extent on a PrintWindow capture.

Segments the item art inside each slot's 16x16-logical rect against the slot's own
median colour (works on the translucent hotbar panel because the item art is far from
the panel median). Prints per-slot bbox + a 4x zoom crop of the whole hotbar.

Usage: python hud-icon-hotbar.py <png> [--scale 3] [--ox 8] [--oy 31] [--cw 1280] [--ch 720]
"""
import os
import sys

import numpy as np
from PIL import Image

WS = r"C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace"


def main(argv):
    png = argv[1]
    s, ox, oy, cw, ch = 3, 8, 31, 1280, 720
    a = argv[2:]
    for i in range(0, len(a) - 1, 2):
        k = a[i].lstrip("-")
        v = int(a[i + 1])
        if k == "scale": s = v
        elif k == "ox": ox = v
        elif k == "oy": oy = v
        elif k == "cw": cw = v
        elif k == "ch": ch = v
    img = np.asarray(Image.open(png).convert("RGB"), dtype=np.float32)
    x0 = (cw / s / 2.0 - 91.0) * s + ox
    y0 = (ch / s - 22.0) * s + oy
    print(f"scale={s} hotbar origin=({x0:.1f},{y0:.1f}) size={182*s}x{22*s}")
    print(f"{'slot':>4} {'content bbox':>26} {'w':>4} {'h':>4}")
    sizes = []
    for k in range(9):
        ix0 = int(round(x0 + (3 + 20 * k) * s))
        iy0 = int(round(y0 + 3 * s))
        ix1, iy1 = ix0 + 16 * s, iy0 + 16 * s
        sub = img[iy0:iy1, ix0:ix1]
        if sub.size == 0:
            continue
        med = np.median(sub.reshape(-1, 3), axis=0)
        d = np.abs(sub - med).max(axis=2)
        m = d > 45.0
        if m.sum() < 12:
            print(f"{k:>4} {'(none)':>26}")
            continue
        ys, xs = np.nonzero(m)
        w = int(xs.max() - xs.min() + 1)
        h = int(ys.max() - ys.min() + 1)
        sizes.append(max(w, h))
        print(f"{k:>4} ({ix0+xs.min():>4d},{iy0+ys.min():>4d})-({ix0+xs.max():>4d},{iy0+ys.max():>4d})"
              f" {w:>4} {h:>4}   ({int(m.sum())} px)")
    if sizes:
        med = float(np.median(sizes))
        print(f"\nmedian icon extent = {med:.1f} px   (16*guiScale = {16*s} px -> {100*med/(16*s):.0f}%)")
    crop = img[int(y0) - 4:int(y0 + 22 * s) + 4, int(x0) - 4:int(x0 + 182 * s) + 4]
    z = np.asarray(Image.fromarray(crop.astype(np.uint8)).resize(
        (crop.shape[1] * 4, crop.shape[0] * 4), Image.NEAREST))
    out = os.path.splitext(png)[0] + "-hotbarzoom.png"
    Image.fromarray(z).save(out)
    print("wrote", out, z.shape)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
