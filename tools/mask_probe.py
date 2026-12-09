#!/usr/bin/env python3
"""Decode rt-shadow-mask*.pgm dumps and describe their structure.

Answers: is the mask binary?  Where are the zeros (sky or terrain)?  Is the
lit set exactly the sky set?  Row/column marginal profiles expose a
screen-space pattern (which is the signature of a uniform shading bug rather
than real geometry).
"""
import sys, os, struct
import numpy as np

def read_pgm(path):
    with open(path, "rb") as f:
        data = f.read()
    # P5\n<w> <h>\n<max>\n
    assert data[:2] == b"P5", data[:8]
    i = 2
    toks = []
    while len(toks) < 3:
        while data[i:i+1].isspace():
            i += 1
        if data[i:i+1] == b"#":
            while data[i:i+1] not in (b"\n", b"\r"):
                i += 1
            continue
        j = i
        while not data[j:j+1].isspace():
            j += 1
        toks.append(int(data[i:j]))
        i = j
    i += 1
    w, h, mx = toks
    buf = np.frombuffer(data[i:i + w * h], dtype=np.uint8).reshape(h, w)
    return buf

def describe(path):
    a = read_pgm(path)
    h, w = a.shape
    v = a.astype(np.float64) / 255.0
    n = v.size
    print(f"\n=== {os.path.basename(path)}  {w}x{h}")
    print(f"mean={v.mean():.4f} min={v.min():.3f} max={v.max():.3f} std={v.std():.4f}")
    hist, edges = np.histogram(v, bins=8, range=(0, 1))
    print("hist:", " ".join(f"[{edges[i]:.2f}-{edges[i+1]:.2f}]={hist[i]*100.0/n:5.1f}%" for i in range(8)))
    for thr, nm in ((0.001, "==0"), (0.999, "==1")):
        if nm == "==0":
            frac = (v <= thr).sum() * 100.0 / n
        else:
            frac = (v >= thr).sum() * 100.0 / n
        print(f"{nm}: {frac:.2f}%")
    mid = ((v > 0.001) & (v < 0.999)).sum() * 100.0 / n
    print(f"penumbra: {mid:.2f}%   distinct byte values: {len(np.unique(a))}")

    # Row / column profiles of the zero fraction: a real shadow pattern moves
    # with geometry; a bug is usually flat or follows screen rows.
    zer = (v <= 0.001).astype(np.float64)
    rp = zer.mean(axis=1)
    cp = zer.mean(axis=0)
    print("zero-frac by row (12 bands):", " ".join(
        f"{np.array_split(rp, 12)[k].mean():.2f}" for k in range(12)))
    print("zero-frac by col (12 bands):", " ".join(
        f"{np.array_split(cp, 12)[k].mean():.2f}" for k in range(12)))
    # Coherent regions of exact 0 vs exact 1
    print(f"top rows all-zero? {np.all(v[:8] <= 0.001)}   bottom 8 rows all-zero? {np.all(v[-8:] <= 0.001)}")
    print(f"top rows all-one?  {np.all(v[:8] >= 0.999)}   bottom 8 rows all-one?  {np.all(v[-8:] >= 0.999)}")
    return v

if __name__ == "__main__":
    for p in sys.argv[1:]:
        describe(p)
