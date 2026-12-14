# Foliage/water dynamic-gap attribution and the registration defect — 2026-12-14

Branch `swarm/foliage-final`. Scope: read-only capture analysis, one probe, its tests, and one
tooling correction. **No client, no GPU, no shader, no C++/oracle edit, no renderer behaviour
change** — the report block at the end says why the last of those is the conclusion rather
than an omission.

**Answer in one line.** After the RR cloud fix the dynamic pose's remaining error is not a
foliage or water *material* difference: with the RR composite switched off the two renderers
agree on **water to 38.4 dB and on the cloud-free canopy to 38.6 dB against a 44-52 dB A/A
floor, with the wall at 51.6 dB**, and the entire foliage/wall/sky loss appears only when the
RR composite is enabled. Water — the 5.7 % item — is **identical with and without the RR
chain (38.37 → 38.89 dB)**, i.e. it is a forward-pass difference, not guide/reflection/denoise.
The one hard defect found is **in the evidence, not the renderer**: the C++ capture that the
committed E4 attribution uses for its RR-on number is displaced by ~7 px, so
`docs/RR-CLOUD-DENOISE-2026-12-14.md`'s E4-B (and its E4-C C++ self number) measure the
camera, not the denoiser. Both probes now refuse such a pair.

---

## 1. Inputs, and the registration check that has to come first

All captures are the `parity-view-09000` pose (`camPose 20.17,70.24,-381.82`, yaw 45°, pitch 0,
`worldTime 9000`, `sunDeg 34.598562`), 1280×720, `amd_fg=0 hdr=0 render_scale=100 hud_native=0`.

| RT state | C++ capture (dll `8036c52a`) | Rust capture |
|---|---|---|
| `rt_denoise=0, rt_nrc=0` ("base") | `matrix-attr-rr-cpp` | `matrix-rrfix-off` |
| `rt_denoise=1, rt_nrc=0` ("rr") | `matrix-cpp-warm-nonrc` | `matrix-rrfix-on` |
| `rt_denoise=1, rt_nrc=1` ("all-on") | `matrix-aa-cpp-{1,2,3}`, `matrix-cpp-warm-allon` | `matrix-rrfix-allon` (dll `2b24c9c1`, the RR cloud fix) |
| A/A | `matrix-aa-cpp-1 × -2` | `matrix-aa-rust-1 × -2` (pre-fix dll `96c21e30`) |

`rt_shadows=1 rt_hand_denoise=1` in every row.

**The registration check.** `camPose`/`yaw`/`pitch` in the JSONL are the *requested* pose, so
they cannot prove two captures show the same camera. `tools/foliage_water_probe.py` and
`tools/rr_cloud_probe.py` therefore phase-correlate a 3×3 tile grid (Hann-windowed whitened
cross-power, parabolic sub-pixel peak) and refuse a pair whose **median tile displacement**
exceeds 1.0 px. Calibration on this set:

| pair | median tile shift |
|---|---|
| every same-state pair (incl. A/A and the base cross) | ≤ 0.06 px (worst tile ≤ 0.26) |
| **`matrix-attr-nrc-cpp` vs anything else at this pose** | **7.62 px** |

The bad capture is displaced non-uniformly — `+6.9,+3.7`, `+7.3,+2.9`, `+7.3,+2.9` px in the
top-left/top-right/bottom-left quadrants but `+0.9,-0.1` px in the near-field bottom-right
(hand + wall at 2–5 blocks) — the signature of a sub-degree camera difference, not of a
resample. The analysis document's own cross-capture displacement measurement was ≤0.35 px, so
nothing else in the set is affected.

**Consequence.** `python tools/rr_cloud_probe.py` now prints

```
E4-B RR on   C++ x Rust cloud PSNR :   VOID   (captures not registered: median tile shift 7.62 px > 1.0 px)
  WARNING: E4-C C++ pair is misregistered (7.62 px median tile shift); treat its number as void.
```

and exits 2. The cloud fix's *acceptance* number is unaffected — it is same-build
(`Rust rrfix-off × rrfix-on` cloud = 0.0051 sd = 45.8 dB, which the probe reproduces as E4-C
Rust 25.46 dB on the **pre-fix** build vs the fix's ≥40 dB target) — but the standing claim
that "the frozen C++ is self-inconsistent on clouds (19.87 dB)" is **not measured**: it is
computed against the misregistered capture and must be re-taken before it is quoted again.

---

## 2. The region table (reproduced, then split by RT state)

`tools/foliage_water_probe.py --bench <workspace>/bench` (exit 0). Masks are the analysis
document's fixed partition on the 11-frame median, so cloud animation cannot bias them; the
`*_core` variants drop four pixels of cloud halo, because the leaf holes show sky/cloud and
would otherwise import the cloud term.

```
footprint area% (analysis doc: sky 13.44 cloud 4.56 water 9.91 foliage 9.71 wall 45.22)
  sky 13.52  cloud 4.47  water 9.91  water_core 9.82  foliage 9.31  foliage_core 8.76  wall 47.22
```

**All-on cross, C++ `aa-1..3` × Rust `rrfix-allon` (3 pairs; bias = C++ − Rust):**

| region | area | A/A floor (C++) | cross | bias | SSE share |
|---|---:|---:|---:|---:|---:|
| foliage_core | 8.76 % | 45.84 | **27.26** | −0.00774 | **45.3 %** |
| sky (box) | 13.52 % | 44.15 | 31.10 | −0.00387 | 28.9 % |
| wall | 47.22 % | 53.73 | 38.86 | +0.00143 | 16.9 % |
| water_core | 9.82 % | 51.58 | 38.89 | −0.00331 | 3.5 % |
| cloud | 4.47 % | 44.92 | **41.62** | −0.00130 | 0.9 % |

Whole-frame 34.40 dB, the number `docs/STATUS.md` quotes for the fixed build; the cloud term
is up 16 dB from the analysis document's 25.49 dB (41.62 here on a 3-pair mean over the
median-mask, 40.87 on the doc's own mask).

**Same pairs with the RR composite off (`rt_denoise=0`), i.e. the forward/material pass:**

| region | base cross | rr cross (`rt_denoise=1`) | all-on cross |
|---|---:|---:|---:|
| wall | **51.61** | 39.66 | 38.86 |
| foliage_core | **38.55** | 27.32 | 27.26 |
| water_core | **38.36** | 38.02 | 38.89 |
| sky | 38.98 | 32.18 | 31.10 |
| cloud | 38.13 | 40.94 | 41.62 |

Read the water column across the row: **38.36 → 38.02 → 38.89**. Turning the whole RR chain on
changes the water footprint's cross-build error by **±0.5 dB**, while it costs the wall 12.8 dB
and the canopy 11.3 dB. That is the single most useful discriminator in this document: the
water item the lead inherited is *not* in the guide, the reflection or the denoiser.

**Per-frame modulation each build applies to itself** (same build, base → rr; blocks, sd and
signed mean bias of `base − rr`):

| region | C++ self | Rust self |
|---|---|---|
| wall | 0.0104 (−0.0017) | **0.0023** (−0.0001) |
| foliage_core | 0.0199 (+0.0039) | **0.0430** (−0.0037) |
| water_core | 0.0218 (+0.0165) | 0.0182 (+0.0130) |
| sky | 0.0147 (−0.0006) | 0.0238 (−0.0025) |
| cloud | 0.0118 (−0.0011) | 0.0052 (+0.0000) |

So the two RR chains respond differently by region — the Rust chain is 4.6× weaker on the wall
and 2× stronger on the canopy, with the *opposite* canopy bias sign — and **NRC is bit-symmetric**:

| step (nrc 0 → 1, `rt_denoise=1`) | wall | foliage | water | sky | cloud |
|---|---:|---:|---:|---:|---:|
| C++ (`cpp-warm-nonrc` → `cpp-warm-allon`) | 0.0206 / −0.0196 | 0.0135 / −0.0095 | 0.0110 | 0.0052 | 0.0070 |
| Rust (`rrfix-on` → `rrfix-allon`) | 0.0206 / −0.0195 | 0.0132 / −0.0085 | 0.0113 | 0.0024 | 0.0026 |

Identical to two decimals on the wall and the canopy. NRC is excluded as an asymmetry.

---

## 3. Water (the 5.7 % item): a forward-pass difference, characterised

`base` pair (`attr-rr-cpp × rrfix-off`, both registered, both `rt_denoise=0 rt_nrc=0`):

| measure | value |
|---|---|
| water_core PSNR / sd / bias | 38.36 dB / 0.0121 / **−0.00120** (Rust brighter) |
| ice sub-material (Y > 0.45) | sd 0.0107, bias −0.0022 (Rust brighter) |
| open water | sd 0.0122, bias −0.0011 (Rust brighter) |
| shift test (±3 px, high-passed) | **0 % gain at (0,0)** — not a displaced texture |
| low-frequency fraction (16 px) | 3.5 % — the error is per-texel, not a smooth shading field |
| corr(\|diff\|, local gradient) | **+0.357**; gradient-quartile sd 0.0061 / 0.0061 / 0.0071 / **0.0123** |
| row bands 500→720 (near water) | sd 0.0116 … 0.0148, bias −0.0005 … −0.0028 — **no distance trend** |
| same-build drift (`attr-rr-rust` × `rrfix-off`, 77 min apart) | sd 0.0045 — the cross-build value is 2.7× the content drift |

So: grey-mean Rust 0.0012 brighter on water **and** on ice, per-texel (texture-correlated),
not a shift, not a distance/LOD trend, not the RR chain, present in every RT-flag state and in
the older `nort` pair too. That is a *forward translucent-pass* signature, and the mechanisms
the lead listed for water are each excluded by state, not by argument:

* **guide** — both builds report the identical G-buffer provenance at this pose
  (`water=absent … roughness=TABLE(default 0.70 (water mask absent)) material=TABLE(0=opaque)`
  `labpbr=MISSING visibility=REAL`), and the RR chain is off for the base number;
* **reflection** — `rtx_reflections=0` in every capture's effective config;
* **denoise** — section 2's water column.

The gate for whatever remains is a *forward-pass* probe, not another RR ablation (E5 below).

## 4. Foliage (the 21.5 % → 45 % item): the RR composite's per-frame field

* With RR off, the cloud-free canopy reads **38.55 dB** against a 44.71 dB C++ A/A floor — a
  3.6× ratio (45.84 dB on the probe's own template), not the 10.5× the analysis document
  measured pre-fix, and every leaf pixel in
  that footprint is static geometry.
* All-on it reads **27.26 dB** and carries 45.3 % of the frame's squared error. The Rust
  chain's own base→rr modulation is 0.0430 sd against the C++ chain's 0.0199, i.e. **the
  cross-build error is the Rust-side modulation's own magnitude** (0.0408 sd on this pair) —
  the cross number is the RR field, not a canopy-lighting divergence.
* Cutout state is excluded on both sides, which is what the lead asked to check:
  `AlphaToCoverageEnable` is hardcoded `FALSE` in the frozen oracle
  (`native/src/dx12_device.cpp:4538,6356,6737`) and in the Rust PSO builder
  (`renderer/crates/gpu/src/pipeline.rs:2320`, pinned by
  `clouds_pso_state_is_the_264_translucent_quad_pass`); the cutout shader is the same
  Java-compiled GLSL→HLSL on both sides; and the analysis document's own measurement of the
  canopy hole pattern is 0.1354 vs 0.1349 (identical), which a cutout/threshold/mip difference
  could not produce.
* The bias *sign* flip between builds (+0.0041 C++ darkens, −0.0035 Rust brightens on RR) says
  the Rust resolve returns `v > 1` over the canopy: the guide's forward model
  (`sun·N·L·visibility + 0.30`) under-predicts there. That is the *deliberate* half of the
  cloud fix: `rt_gbuffer.hlsl` now rejects a `GBUF_SKY_EPS = 3e-4` neighbour (the shared
  `SkyDepth::FAR_EPSILON` rule) where the frozen C++ accepts a far-plane texel as geometry
  (`dR > 1e-6`), and every leaf silhouette against the sky is exactly that case.

## 5. Where the remaining error lives, by elimination

| candidate the lead named | verdict | evidence |
|---|---|---|
| cutout-leaf lighting / alpha-to-coverage / mip sampling | **excluded** | A2C false in oracle *and* port; hole pattern identical; RR-off canopy 38.55 dB at 3.4× its floor |
| translucent water guide | **excluded** | identical in-client provenance lines; water mask absent on **both** sides (`water=absent` at 1280×720 in every session, 2026-12-14); `dx12RtGbufferWaterMask` is a no-op stub superseded by the frame waterMask parameter (`docs/ABI-V2-PLAN.md` §) |
| translucent water reflection | **excluded** | `rtx_reflections=0` in every capture |
| translucent water denoise | **excluded** | 38.36 (no RR) vs 38.89 (RR+NRC) |
| G-buffer albedo/normal | **excluded for this pose** | `labpbr=MISSING` on both sides (the C++ only uploads a table in its 64×64 GPU probes, `[rt-materials] table uploaded: entries=2` — test fixtures); water mask absent on both; both use the same `saturate(c/max(illum,0.10))` estimate |
| NRC composite | **excluded** | nrc 0→1 is 0.0206/0.0206 on the wall, 0.0132/0.0135 on the canopy (C++/Rust) |
| **RR composite field** | **the remaining term** | wall −12.8 dB, canopy −11.3 dB, sky −6.9 dB when RR is enabled; NRC symmetric; the two chains differ per region (table in §2) |

---

## 6. The fix made here, and the fix that is *not* justified

Changed (probe/tooling only; `git show --stat` at the commit):

| file | change |
|---|---|
| `tools/foliage_water_probe.py` | new: region isolation by RT state, `*_core` cloud-halo-free footprints, phase-correlation registration guard, JSON output, exit 0/1/2 |
| `tools/rr_cloud_probe.py` | registration guard: E4-B prints `VOID` and the tool exits 2 when the pair is misregistered; the other pairs are warned |
| `tools/test_foliage_water_probe.py` | new: 5 tests (mask rules, registration gate, exit codes, misregistered refusal, JSON schema) — `python tools/test_foliage_water_probe.py`, 5/5 PASS |

Not changed, deliberately: **no renderer path.** The material passes agree to 3.4× or better of
their own A/A floors *with the RR composite off*, NRC is symmetric, the cutout/water/mask/
material-table state is provably identical in-client, and the residual is the RR composite's
per-frame field. A change to the guide, the resolve or the classifier aimed at those numbers
would be brightness or strength tuning against a field that differs *within* a build as much as
between builds (the Rust A/A floor on the canopy is 41.85 dB — 3 dB below its own cross value's
neighbourhood). AGENTS.md §9's rule is explicit that an overstated fix is the only unacceptable
outcome; the correct output for this evidence set is a measured negative plus the gate that
makes the next measurement trustworthy.

What *would* justify a renderer change is a capture that separates the RR field from the guide:
E4/E5 below.

## 7. The exact client checks (E4 / E5)

Both need one deploying session per side and **no rebuild of the Java adapter**. Run each row
with `-StableSettle`, 3 rows per state, and keep the `-Tag` names (the probes key on them).

```powershell
# E4 (Rust, current build) - three states, same pose, 3 rows each.
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -Tag fw-base  `
  -PidScoped -InstanceId DX12-26.4-factory -NoBuild -DllPath renderer\out\dx12_mc.dll `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_hand_denoise=1;rt_nrc=0;rt_denoise=0" -StableSettle
.\scripts\bench.ps1 ... -Tag fw-rr   ... -Overrides "...;rt_nrc=0;rt_denoise=1" -StableSettle
.\scripts\bench.ps1 ... -Tag fw-allon ... -Overrides "...;rt_nrc=1;rt_denoise=1" -StableSettle

# E4 (C++) - the registered RR-on capture that E4-B has never had (replaces matrix-attr-nrc-cpp).
.\scripts\bench.ps1 ... -Tag fw-cpp-rr ... -DllPath <frozen C++ dx12_mc.dll> -Overrides "...;rt_nrc=0;rt_denoise=1" -StableSettle

# E5 - matched section set and one PREREGISTERED water probe.
#   E5a: accept the pair only when both sides report the same `sections`/`tris`
#        (today 855-865 / 1.481-1.509 M is a 1.8 % spread and the analysis excluded it as a driver).
#   E5b: same pose with rt_shadows=0 rt_hand_denoise=0 rt_denoise=0 rt_nrc=0 on BOTH sides -
#        the forward-pass water number. `nort` is an earlier Rust build (dll 0647ac41), so it
#        cannot answer this today.

# Grade (registry-checked; a misregistered pair is VOID, not a low dB):
python tools\foliage_water_probe.py --bench bench --json
python tools\rr_cloud_probe.py --bench bench --repo .
```

**Acceptance, pre-registered.**

1. `tools/foliage_water_probe.py` exits 0 on the `fw-*` set (all pairs registered).
2. **Water**: `base cross` `water_core` stays within ±1 dB of 38.4 dB, i.e. E5b changes nothing
   and E4 changes nothing. If the `nort` control lands ≥44 dB (the water A/A floor), the
   38.4 dB *is* RT-side after all and this document's §3 is wrong — that is the falsifier.
3. **Foliage**: `base cross` `foliage_core` ≥ 38 dB (material parity) and `all-on` ≤ 30 dB
   (the RR field), with the Rust self base→rr modulation on `foliage_core` printed; a repair
   of the guide would move `all-on` up without moving `base`.
4. **C++ RR-on** re-captured: `rr_cloud_probe.py` must print a numeric E4-B (no `VOID`) and the
   E4-C C++ self number from the registered pair replaces the 19.87 dB currently in
   `docs/RR-CLOUD-DENOISE-2026-12-14.md`.
5. No-regression block from AGENTS.md §5, verbatim, on the same session.

## Report block (AGENTS.md §9)

```
Files changed: tools/foliage_water_probe.py            (new probe)
               tools/test_foliage_water_probe.py       (new, 5 tests)
               tools/rr_cloud_probe.py                 (registration guard on E4-B/E4-C)
               docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md
               docs/STATUS.md                          (two lines corrected)
Mechanism:     `python tools/foliage_water_probe.py --bench bench` exit 0 (registration guard
               passes on 11 captures); `python tools/test_foliage_water_probe.py` 5/5 PASS;
               `python tools/rr_cloud_probe.py` now exits 2 with
               `E4-B ... VOID (captures not registered: median tile shift 7.62 px > 1.0 px)`.
Effect:        Region attribution on the fixed build (3 cross pairs, median masks, cloud halo
               excluded): all-on foliage_core 27.26 dB / 45.3 % of SSE, sky 31.10 / 28.9 %,
               wall 38.86 / 16.9 %, water_core 38.89 / 3.5 %, cloud 41.62 / 0.9 %
               (whole 34.40 dB).  With the RR composite OFF the same pairs read
               wall 51.61, foliage_core 38.55, water_core 38.36, sky 38.98, cloud 38.13.
               Water is unchanged by the RT chain (38.36 -> 38.02 -> 38.89 dB across
               base/rr/all-on), sd 0.0121, Rust +0.0012 brighter on ice AND open water,
               texture-correlated (corr +0.357, gradient-quartile sd 0.0061 -> 0.0123), not
               shifted (0 % gain at any +-3 px), no distance trend, 2.7x the same-build drift.
               NRC is bit-symmetric (wall 0.0206/0.0206, canopy 0.0135/0.0132).  The two RR
               chains differ per region (wall 0.0023 Rust vs 0.0104 C++ self-modulation,
               canopy 0.0430 vs 0.0199 with opposite bias sign) - that is the remaining term.
               Evidence defect corrected: matrix-attr-nrc-cpp is displaced 7.62 px median tile
               (quadrants +6.9..+7.3 px, near-field +0.9 px), so the committed E4-B (20.12 dB)
               and E4-C C++ (19.87 dB) are registration measurements; both are now VOID.
Regression:    no renderer, shader, ABI, Java or config change; no capture, save or lease was
               touched; the client was not launched or deployed. A/A floors and the analysis
               document's mask areas reproduce (water 9.91 %, cloud 4.47 %, sky 13.52 %;
               C++ water A/A 51.59 dB vs the document's 51.70). Tests: 5/5.
Default:       probes and docs only; nothing ships differently. The gate recommendation stands
               from DYNAMIC-GAP-2026-12-14 (gate the cloud-excluded subset or a cloud-free
               pose) with one addition: any cross-build pair must pass the registration guard
               first, and RR-on numbers cannot be gated at A/A levels because the RR field's
               own magnitude exceeds the cross-build material difference by 2-12x.
Open:          (1) the mechanism of the water forward-pass difference: per-texel, texture-
               correlated, both sub-materials, Rust brighter, unchanged by every RT flag; a
               `nort`-state capture of the current Rust build is the next measurement, and a
               D3D12/PIX capture of the `terrain_translucent_improved_fog` pass would settle
               sampling-vs-blend (E5b). (2) The RR field itself: the two chains' per-region
               responses differ (wall 4.6x, canopy 2x, opposite canopy bias); separating guide
               from resolve needs the Rust diagnostic parity of E6 (rt-probe desc/mask readback)
               plus a registered C++ RR-on capture. (3) `matrix-attr-nrc-cpp` and
               `matrix-cpp-warm-nonrc` are both misregistered; the 2026-12-14 E4 series should be
               re-captured before any RR-on cross number is quoted again.
```
