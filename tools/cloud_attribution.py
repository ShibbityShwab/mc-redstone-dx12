#!/usr/bin/env python3
"""Cloud-region attribution for the C++/Rust dynamic pose (read-only).

Reproduces the measurement that decides *where* the dynamic-pose gap lives:

  * whole-frame and cloud-region PSNR for the 3 C++ x 3 Rust A/A and cross pairs
    (`matrix-aa-{cpp,rust}-{1,2,3}-parity-view-09000.png`), and
  * the **RT-off control pair** (`matrix-{cpp,rust}-nort-parity-view-09000.png`,
    rt_shadows=rt_denoise=rt_hand_denoise=rt_nrc=0).

If the cloud pass (blend/alpha-to-coverage/depth/vertex format/fog/shader) differed
between the renderers, the cloud region would be just as different with the RT chain
off: the control pair is the same scene, pose, cloud geometry and *same cloud PSO*,
with only the post-process chain removed. It is not: the control pair reads at the
A/A floor while the all-on pair reads ~19 dB lower, so the cloud pixels are rendered
equivalently and the residue is introduced by the RT mask/denoise/NRC composite.

The script also fingerprints the all-on residue as a post-process artifact:
temporal noise (per-frame, not a static offset), its horizontal autocorrelation
(a screen-space/streak signature rather than per-pixel stipple) and the Rust-darker
signed bias.

Usage:
    python tools/cloud_attribution.py [--bench DIR] [--min-control-db 40]

Exit status: 0 when the invariant holds, 1 when the control pair is missing or the
clouds are no longer equivalent without RT (i.e. the cloud pass itself regressed).
"""
import argparse
import itertools
import os
import sys

import numpy as np
from PIL import Image

TAGS = [
    ("C1", "cpp-1"),
    ("C2", "cpp-2"),
    ("C3", "cpp-3"),
    ("R1", "rust-1"),
    ("R2", "rust-2"),
    ("R3", "rust-3"),
]
CEIL = 1e-14  # matches the analysis document's psnr(): only guards a zero MSE


def load(bench, name):
    path = os.path.join(bench, name)
    if not os.path.exists(path):
        raise FileNotFoundError(path)
    return np.asarray(Image.open(path).convert("RGB"), np.float32) / 255.0


def cloud_mask(median_frame):
    """The analysis-document footprint: bright, low-chroma, upper 42% of the frame."""
    y = median_frame.mean(2)
    blue_red = median_frame[..., 2] - median_frame[..., 0]
    chroma = median_frame.max(2) - median_frame.min(2)
    rows = np.arange(median_frame.shape[0])[:, None] * np.ones((1, median_frame.shape[1]))
    return (y > 0.55) & (blue_red <= 0.17) & (chroma < 0.13) & (rows < 0.42 * median_frame.shape[0])


def psnr(a, b, mask):
    d = (a - b)[mask]
    return 10.0 * np.log10(1.0 / max(float((d * d).mean()), CEIL))


def laplacian_energy(frame, mask):
    g = frame.mean(2)
    lap = (
        -4.0 * g
        + np.roll(g, 1, 0)
        + np.roll(g, -1, 0)
        + np.roll(g, 1, 1)
        + np.roll(g, -1, 1)
    )
    return float((lap[mask] ** 2).mean())


def temporal_sd(frames, mask):
    return float(np.stack([f.mean(2) for f in frames]).std(0)[mask].mean())


def lag_corr(field, mask, dx):
    a = field[:, :-dx]
    b = field[:, dx:]
    m = mask[:, :-dx] & mask[:, dx:]
    x, y = a[m], b[m]
    if x.size < 100 or x.std() < 1e-12 or y.std() < 1e-12:
        return float("nan")
    return float(np.corrcoef(x, y)[0, 1])


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--bench",
        default=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "bench"),
        help="directory holding the matrix-*.png captures (default: <repo>/bench)",
    )
    parser.add_argument(
        "--min-control-db",
        type=float,
        default=40.0,
        help="cloud PSNR the RT-off control pair must reach to prove pass equivalence",
    )
    args = parser.parse_args()

    frames = {}
    for tag, name in TAGS:
        frames[tag] = load(args.bench, f"matrix-aa-{name}-parity-view-09000.png")
    stack = np.stack([frames[tag] for tag, _ in TAGS])
    mask = cloud_mask(np.median(stack, 0))
    area = 100.0 * mask.sum() / mask.size
    print(f"cloud footprint: {mask.sum()} px ({area:.2f}% of the frame)")

    aa_pairs = [(a, b) for a, b in [("C1", "C2"), ("C1", "C3"), ("C2", "C3"),
                                    ("R1", "R2"), ("R1", "R3"), ("R2", "R3")]]
    cross_pairs = list(itertools.product(("C1", "C2", "C3"), ("R1", "R2", "R3")))

    whole = lambda a, b: psnr(frames[a], frames[b], np.ones(mask.shape, bool))
    aa = [whole(a, b) for a, b in aa_pairs]
    cross = [whole(a, b) for a, b in cross_pairs]
    cross_cloud = [psnr(frames[c], frames[r], mask) for c, r in cross_pairs]
    cross_cloud_mean = float(np.mean(cross_cloud))
    print(f"whole-frame  A/A {min(aa):.2f}..{max(aa):.2f} dB   "
          f"cross {min(cross):.2f}..{max(cross):.2f} dB")
    print(f"cloud region cross {min(cross_cloud):.2f}..{max(cross_cloud):.2f} dB "
          f"(mean {cross_cloud_mean:.2f})")

    lapl_cpp = np.mean([laplacian_energy(frames[t], mask) for t in ("C1", "C2", "C3")])
    lapl_rust = np.mean([laplacian_energy(frames[t], mask) for t in ("R1", "R2", "R3")])
    sd_cpp = temporal_sd([frames[t] for t in ("C1", "C2", "C3")], mask)
    sd_rust = temporal_sd([frames[t] for t in ("R1", "R2", "R3")], mask)
    noise_cpp = np.std(np.stack([frames[t].mean(2) for t in ("C1", "C2", "C3")]), 0)
    noise_rust = np.std(np.stack([frames[t].mean(2) for t in ("R1", "R2", "R3")]), 0)
    streak_cpp = lag_corr(noise_cpp, mask, 2)
    streak_rust = lag_corr(noise_rust, mask, 2)
    bias = float(
        (
            np.mean([frames[t] for t in ("C1", "C2", "C3")], 0)
            - np.mean([frames[t] for t in ("R1", "R2", "R3")], 0)
        ).mean(2)[mask].mean()
    )
    print(f"cloud Laplacian^2 energy: C++ {lapl_cpp:.3e}  Rust {lapl_rust:.3e}  "
          f"ratio {lapl_rust / lapl_cpp:.2f}x")
    print(f"cloud per-frame noise sd : C++ {sd_cpp:.5f}  Rust {sd_rust:.5f}  "
          f"ratio {sd_rust / sd_cpp:.2f}x")
    print(f"cloud noise autocorr dx=2: C++ {streak_cpp:.3f}  Rust {streak_rust:.3f}  "
          f"(Rust horizontally streaked => screen-space composite, not coverage)")
    print(f"cloud signed bias C++-Rust: {bias:+.5f} (Rust darker)")

    control_names = ("matrix-cpp-nort-parity-view-09000.png",
                     "matrix-rust-nort-parity-view-09000.png")
    missing = [n for n in control_names if not os.path.exists(os.path.join(args.bench, n))]
    if missing:
        print("\nRT-off control pair MISSING:", ", ".join(missing))
        print("The cloud-pass-equivalence invariant cannot be checked. Re-run:")
        print("  .\\scripts\\bench.ps1 -Mode matrix -Scenarios bench\\scenarios\\parity-dynamic.json "
              "-Tag aa-<side>-<n> -PidScoped -InstanceId DX12-26.4-factory -NoBuild -DllPath <dll> "
              "-Overrides \"amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;"
              "rt_denoise=0;rt_hand_denoise=0;rt_nrc=0\" -StableSettle")
        return 1

    ctrl = (load(args.bench, control_names[0]), load(args.bench, control_names[1]))
    ctrl_cloud = psnr(ctrl[0], ctrl[1], mask)
    # The control captures come from an earlier Rust build in which water/foliage were still
    # divergent; only the regions this script judges (cloud/sky/wall) are at the A/A floor there.
    y = np.median(stack, 0).mean(2)
    blue_red = np.median(stack, 0)[..., 2] - np.median(stack, 0)[..., 0]
    rows = np.arange(mask.shape[0])[:, None] * np.ones((1, mask.shape[1]))
    sky = (blue_red > 0.17) & (y > 0.45) & (rows < 0.55 * mask.shape[0])
    wall = np.zeros(mask.shape, bool)
    wall[: int(0.86 * mask.shape[0]), int(0.44 * mask.shape[1]):] = True
    wall &= ~sky & ~mask
    ctrl_sky = psnr(ctrl[0], ctrl[1], sky)
    ctrl_wall = psnr(ctrl[0], ctrl[1], wall)
    print("\nRT-off control (rt_shadows/denoise/hand_denoise/nrc = 0):")
    print(f"  cloud {ctrl_cloud:.2f} dB   sky {ctrl_sky:.2f} dB   wall {ctrl_wall:.2f} dB")
    print("  (control captures are an earlier Rust build: water/foliage differ there and are")
    print("   excluded; cloud/sky/wall are the regions this check judges.)")
    print(f"  all-on cloud mean {cross_cloud_mean:.2f} dB -> the RT chain costs "
          f"{ctrl_cloud - cross_cloud_mean:.2f} dB on the cloud footprint")

    print("\nverdict")
    print("  cloud pass (blend/coverage/depth/vertex/fog/shader) equivalent without RT: "
          f"{'PASS' if ctrl_cloud >= args.min_control_db else 'FAIL'} "
          f"({ctrl_cloud:.2f} dB, floor {args.min_control_db:.0f})")
    print("  residue is in the RT mask/denoise/NRC composite: "
          f"{'consistent' if ctrl_cloud - cross_cloud_mean >= 10.0 else 'NOT established'} "
          f"(+{ctrl_cloud - cross_cloud_mean:.2f} dB without it)")
    print("\nclient checks for the lead (same pose, all-on unless stated):")
    print("  E1  vanilla clouds OFF        -> whole-frame ~42 dB if clouds carry the gap")
    print("  E2  pitch +55 sky-only pose   -> isolates the cloud pass with RT on/off")
    print("  E3  rt_nrc=0 at this pose     -> cloud noise collapses if the NRC GiTex is the source")
    print("  E4  rt_denoise=0 (mask path)  -> cloud noise collapses if RR is the source")
    print("  state  grep dll-diag.log for the cloud key 'e7709c7f37ce8774:da28d8953dfa2dc3':")
    print("         topo=QUADS(7) rt=[RGBA8_UNORM/maskF/blend11>9] depth=D32_FLOAT/write=1/cmp5")
    return 0 if (ctrl_cloud >= args.min_control_db and ctrl_cloud - cross_cloud_mean >= 10.0) else 1


if __name__ == "__main__":
    sys.exit(main())
