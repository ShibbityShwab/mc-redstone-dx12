# LabPBR tangent-frame fix and production pack runtime validation (2026-12-21)

Status: **tangent-frame correctness fix integrated on main (`3fdc0d3`); production
RedstonePBR-1.0.0.zip was loaded and consumed in-world for the first time on main. Full-primary
material response changes strongly; the default guided profile shows new bright white streaks/
clipping with the pack, so the pack is not yet promoted as a default.**

## 1. Tangent-frame fix (F1 from the branch PBR review)

The current shader used an `abs(N)` box frame that matched only Minecraft's UP face. For the
six default cube faces the correct world-space UV axes (DirectX Y-down normal map, `T x B = -N`)
are:

| Face | T (+u) | B (+v) |
|---|---|---|
| UP (+Y) | +X | +Z |
| DOWN (-Y) | +X | -Z |
| WEST (-X) | +Z | -Y |
| EAST (+X) | -Z | -Y |
| NORTH (-Z) | -X | -Y |
| SOUTH (+Z) | +X | -Y |

`rt_path_trace.hlsl` now has `LabPbrFaceUVTangentBasis(N, T, B)`: sign-correct axes by dominant
face normal, projected into the shading plane and Gram-Schmidt-orthonormalised for tilted
normals. The old `abs(N)` frame was wrong on 5/6 default faces (B inverted on DOWN and all four
vertical faces; T also inverted on NORTH/EAST). Custom per-face UV rotations/mirrored custom
models remain outside this first fix; perturbation remains bounded to 35%.

Files: `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`,
`renderer/crates/rt/src/path_trace.rs` (CPU mirror + six-face/handedness/shader-source test),
`renderer/docs/P-020c-LABPBR.md`. Worktree `swarm/labpbr-tangent` commit `7659a60`, cherry-picked
to main as `3fdc0d3`.

Verification (isolated worker `labpbr-tangent`, private caches/target):

```text
cargo fmt --all -- --check                          exit 0
cargo test -p redstone-rt --lib --offline           227 passed; 0 failed; 1 ignored
  (new test labpbr_default_face_tangent_basis_matches_minecraft_face_uvs)
cargo test -p redstone-shaders --offline            27 + 12 + 8 + 1 doctest passed
worker-isolation build-rust release                  exit 0, 18.26 s
new DLL renderer/out/dx12_mc.dll (staged)            3868160 B
sha256                                               6f4adbd2245f4be2c5779febcfbdcfe1db47e5148ec98680b51afee5db0187b7
final factory smoke-rebuilt installed DLL            02877688ed83ea3b776b537ea0f3b1a43a1cb2d757e3fa7a376f38a7d5160d7c
```

No ABI/config/default change. Native rebuild was staged through the isolated worker target.

## 2. Production pack loaded on main (first in-world run)

Source: branch `dsh-95668fda-c3de` `dist/RedstonePBR-1.0.0.zip`, 8,165,166 B, SHA-256
`7d3f56e2dc5a4b68461af368cda296bea3ed270a534c990070209143baac7b26`, 14,433 entries, 1,323 `_s`
and 1,323 `_n` names. The pack was copied into the factory instance resourcepacks and
`options.txt` set to `resourcePacks:["file/RedstonePBR-1.0.0.zip"]` for the test; after the runs
`options.txt` was restored to `resourcePacks:[]` and the zip removed. Evidence archived under
`docs/evidence/labpbr-production-pack-20261221/` (contact sheet + JSONL + PNGs).

Java/native mechanism logs (default and full-primary runs both):

```text
[rt-materials] table: java=738 native=738 ... pbrSmooth=728 pbrMetal=36 pbrEmissive=27
  optical[water=1 flowing=0 glass=2 stained=33 ice=8 leavesCutout=107 opaque=586 unknown=1]
  | textures=3966 labpbr_n=1322 labpbr_s=1322 decoded_fail=0
[rt-shadow] path-trace LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=4096x4096 _s.emissiveTexels=65426 _s.alpha255=0
  uvOriginPadded=3976 uvOriginPadMax=16px uvPadExtruded=5517312
```

### Full-primary A/B (opt-in `DX12_PT_FULL_PRIMARY=1`), same DLL/jar/scene geometry

Atrium hero, 2560×1440, all-on other settings, both rows `202 sections / 422 built /
323,976 tris / tlas=yes`, `warnings=[]`, capture ok:

| Arm | fps | GPU mean ms | Mean RGB | Luma mean | p99 |
|---|---:|---:|---|---:|---:|
| No pack | 37.99 | 25.94 | 61.85, 72.49, 75.33 | 70.44 | 252.21 |
| Pack | 37.18 | 26.65 | 80.74, 93.18, 94.51 | **90.63** | 254.0 |

Pairwise no-pack vs pack: **MAE 45.24/255**, p99 249, max 253, **94.8% pixels differ >2**. The
full-primary images visibly contain the pack's per-texel response (much brighter coloured/emissive
content). They are still full-primary's known noisy/ragged look with black holes/splotches; that
is not a new regression from the pack. A first-frame path-trace dispatch fallback line appears
during shader warm-up (also present in prior runs); subsequent frames log preview mode
FULL_PRIMARY and the material logs above.

### Default guided profile with pack

| Arm | fps | GPU mean ms | Mean RGB | Luma mean | p99 | masks |
|---|---:|---:|---|---:|---:|---|
| Pre-pack control (prior DLL, 203/422/325,478) | 56.93 | 16.71 | 121.89, 126.96, 122.30 | 126.22 | 234.14 | 1.0/1.0 |
| Same main DLL + pack (202/422/323,976) | 55.52 | 16.89 | 125.47, 131.30, 126.59 | 130.40 | **254.0** | 1.0/1.0 |

The geometry differs by one section (not a matched pair); both capture/warnings clean. With the
pack the default image shows **new bright white streaks on the floor/left and clipped chandelier
highlights**. The production pack marks 65,426 emissive texels in its `_s` atlases and reports 27
emissive block materials; the default guided composite adds `AcesFitted(PrimaryEmission)` over
the raster carrier. Suspected causes are emission calibration (`albedo * emissive * 4` is very
strong with many `_s.A` emissive texels) and/or atlas/UV alignment for padded sidecars/animated
strips — not yet isolated. This is a real material-pipeline/ pack-compatibility finding and a
reason not to ship the pack/default emission as-is.

### Emission isolation completed

Ran the same pack/default arm with the existing opt-in `DX12_PT_PRIMARY_EMISSION_SCALE=0`
(mechanism log `primary emission scale=0.0 ...` confirmed; pack removed afterwards). Evidence:
`docs/evidence/labpbr-production-pack-20261221/default-guided-pack-emission0.{png,jsonl}`.

| Pack default arm | fps | GPU mean ms | Mean RGB | Luma mean | p99 | Luma≥220 | all channels≥245 |
|---|---:|---:|---|---:|---:|---:|---:|
| Pack, emission scale 1.0 | 55.52 | 16.89 | 126.55, 131.92, 126.66 | 130.40 | 254.0 | 14.23% | **1.343%** |
| Pack, emission scale 0.0 | 54.06 | 16.63 | 123.20, 128.02, 122.79 | 126.62 | 234.14 | 11.69% | **0.0%** |

Pack-on vs pack-off with emission disabled: MAE **4.92/255**, p99 134, max 245, 10.94% pixels
>2 (geometry near-identical 202/422/323,976 vs 203/422/325,734, warnings empty). The white
streaks and all-white clipping disappear completely in the emission-0 image and the chandelier
keeps its texture detail. **Root cause isolated: additive primary emission from the pack's
`_s.A` maps (`albedo * emissive * 4`, 65,426 emissive texels) over-brightens/clips over the
already-lit raster carrier.** It is not an atlas-alignment artifact. A considered fix is an
emission calibration/composite policy (or lower/disable additive emission when carrying an
emissive LabPBR pack, guarded per-emitter), not shipping `emissive*4` on top of the carrier.

## 3. Verdict / next steps

- Tangent fix is a correct, tested material-consumption improvement; keep integrated.
- Production pack **loads and is consumed** (1,322 `_s` + 1,322 `_n`, 4096×4096, 0 decode fails)
  and strongly affects full-primary output. No crash/device loss observed; 55–56 fps default.
- Do **not** promote the pack or tune emission defaults yet: default guided white streaks/
  clipping must be root-caused (emissive calibration vs atlas alignment/animation), F2–F4
  missing-emission textures remain unfixed in the branch artifact, and the tangent fix has
  only CPU/shader tests + a pack-consumption run, not a pixel-oracle visual review.
- Next bounded slice: add an emission debug view or raw `_s.A` atlas alignment check for the
  padded 4096 atlas, isolate whether streaks are emission texel mapping or over-bright
  `emissive*4`, then validate with owner/default approval.
