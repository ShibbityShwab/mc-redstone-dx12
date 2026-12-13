#!/usr/bin/env python
"""Brightness statistics for one benchmark capture.

Usage: python bench-image-stats.py <png> [--flip] [--tag NAME]

Prints `mean=... median=... p10=... p90=...` over a fixed central crop of the
world area (the HUD is excluded), which is the image-mean number the bench reports
between passes.

The in-process screenshot is taken from the render target, which this DX12
backend stores bottom-up (the window blit does the Y flip), so --flip writes a
correctly-oriented viewing copy `<stem>-view.png` and measures that.
"""
import sys
from pathlib import Path

from PIL import Image
import numpy as np


def main() -> int:
    args = [a for a in sys.argv[1:]]
    if not args:
        print("usage: bench-image-stats.py <png> [--flip] [--tag NAME]")
        return 2
    path = Path(args[0])
    do_flip = "--flip" in args
    img = Image.open(path).convert("RGB")
    if do_flip:
        img = img.transpose(Image.FLIP_TOP_BOTTOM)
        view = path.with_name(path.stem + "-view.png")
        img.save(view)
        print(f"view={view.name}", end=" ")
    a = np.asarray(img, dtype=np.float32) / 255.0
    h, w, _ = a.shape
    c = a[int(0.08 * h):int(0.78 * h), int(0.10 * w):int(0.90 * w), :]
    luma = 0.2126 * c[..., 0] + 0.7152 * c[..., 1] + 0.0722 * c[..., 2]
    print(f"mean={luma.mean():.5f} median={np.median(luma):.5f} "
          f"p10={np.percentile(luma, 10):.5f} p90={np.percentile(luma, 90):.5f} "
          f"size={w}x{h}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
