# OWNER-DECISIONS — Redstone Render

Decision brief for the owner, 2026-12-14 (Asia/Bangkok), branch `redstone-render`.
Sources: [PRODUCT.md](PRODUCT.md), [STATUS.md](STATUS.md),
[PARITY.md](../renderer/docs/PARITY.md), [FFX.md](../renderer/docs/FFX.md),
`bench/baseline-matrix.jsonl`, `factory` board, and the code itself. Numbers are
measured unless marked *quoted*. Recommendations are mine; every decision is yours.
Nothing here is legal advice.

**Why now:** W7 deletes the C++ oracle. Four decisions (name, v1 profile, AMD DLL
distribution, and whether the known artifacts ship) are inputs to what the W7 build
*is*. Deciding them after cutover means re-recording the baseline and re-packaging
the install twice.

---

## 0. Summary

| # | Decision | Recommended | Blocks |
|---|---|---|---|
| D1 | Public name | Keep working name for closed v1; pick neutral name before the first public release | Packaging, press |
| D2 | Default profile | **All-on by default** (owner decision 2026-12-14); clean profile may return as a preset | W7 baseline, presets UI |
| D3 | NRC | **Enabled in the all-on default**; dynamic residual accepted by owner and tracked | D2 |
| D4 | LOD | **Java/JNI batching authorized**; prefer the `maxDrawIndirectDrawCount` lever; `lod_enabled=0` until it lands | W6 batching |
| D5 | Async | No user-facing async switch in v1 (sync wins on every measured scene) | Nothing |
| D6 | HDR | `hdr=1` auto + 203 nits; never default `hdr=2` | Nothing |
| D7 | Frame Generation | `amd_fg=1` on | D2 |
| D8 | AMD signed DLLs | **Owner approved release-bundle** (not in git) with AMD notices; legal/notice caveat still recorded in the provenance brief | Install, NOTICE, jar |
| D9 | W7 gates | §4 list (AC1–AC9), with AC3b/AC5b fixed and AC6/AC7 run before cutover | Cutover |

---

## 1. D1 — Public name

Working name **Redstone Render** is already the product identity in code and metadata:
mod id `redstonerender`, jar `redstonerender-<version>.jar`, config
`config/redstonerender.properties`, assets/mixin namespaces, and
`NOTICE` line 3. `fabric.mod.json` already says "not affiliated with Mojang,
Microsoft or AMD".

There are two collisions of different kinds, and they carry different risks:

1. **Minecraft's redstone** — a generic game term. Risk is discoverability, not
   confusion about origin: the name reads as "a redstone-themed renderer", which is
   close enough to what it is. Low risk, weak distinctiveness.
2. **AMD FidelityFX "Redstone"** — the SDK/stack codename that our headline features
   (FSR 4, FG, Ray Regeneration, Radiance Caching) are named after. Risk is *implied
   endorsement*: a name identical to the vendor stack makes "AMD builds this" a
   plausible misreading, and our own README then has to argue the opposite.

**Options**

- **A. Keep "Redstone Render"** with the existing disclaimers. Zero rename cost.
  Accepts repeated "is this AMD's?" questions and makes the mark hard to protect.
- **B. Neutral public name**, working name stays internal in git/docs. Cost is a
  bounded one-time rename: 37 non-doc files reference the identity, plus a second
  config-migration hop (`gl4dx12.properties` → `redstonerender.properties` → new),
  jar/asset/mixin/lang names, and `NOTICE` line 3.

**Recommendation:** A for the closed/private v1 (Realms-with-friends scale), B before
any public post, release page or trailer — and decide B's trigger date now, because
the rename cost only grows after users hold configs. Trademark clearance is outside
this repo; if you want a neutral name, it needs a search we cannot run.

---

## 2. D2–D7 — v1 scope and defaults

### 2.0 The fact that makes this a decision, not a preference

**A fresh install today gets the owner-approved all-on profile.** The Java field
defaults are `render_scale=67`, `hud_native=1`, `rt_shadows=1`, `rt_denoise=1`,
`rt_hand_denoise=1`, `rt_nrc=1`, `amd_fg=1`, `hdr=1` (auto), `lod_enabled=0`
([Dx12Config.java](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java));
the all-on default landed in `632e38b` and is tested by `Dx12ConfigDefaultsTest`.
LOD remains off pending the batching/correctness work.
The historical compatibility profile was `render_scale=100`,
`rt_shadows=0`, `rt_denoise=0`, `rt_hand_denoise=0`, `rt_nrc=0`, `amd_fg=0`,
`lod_enabled=0`, `hud_native=0`
([Dx12Config.java:142](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L142),
[:179](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L179),
[:191](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L191),
[:200](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L200),
[:217](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L217),
[:263](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L263),
[:284](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L284),
[:404](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java#L404)).
The "shipped all-on profile" is now also enforced by the harness/owner instance
([bench.ps1](../scripts/bench.ps1), "Shipped profile" block).

There is still **no preset mechanism** in the Java UI (grep: no product preset code;
`PRODUCT.md` §4 item 1 promises Quality/Balanced/Performance/Compatibility). The
owner chose all-on directly in the field defaults; a clean preset remains post-v1
UI work, not a W7 dependency.

### D2 — All-on vs clean profile

| Option | Config | What the user sees | Measured cost/risk |
|---|---|---|---|
| All-on (status quo) | `render_scale=67 hud_native=1 rt_shadows=1 rt_denoise=1 rt_hand_denoise=1 amd_fg=1 rt_nrc=1 hdr=1` | Every differentiator on: RR-denoised RT shadows, NRC GI composite, FG, HDR | **79.1 fps** 9-row mean (75.2–85.5), 1280x720, HDR10, C++ DLL `8036c52a…`. RR pop-in is **unresolved** (owner-observed, never re-tested on the Rust build); NRC veil is factory-accepted within bounds but **your visual sign-off is still pending**; warm dynamic parity is 37.0–37.5 dB |
| Clean (owner-observed 2026-12-10) | `render_scale=100 rt_shadows=1 rt_denoise=0 rt_hand_denoise=1 rt_nrc=0 amd_fg=1 hdr=1 hud_native=1` | RT sun shadows through the hand denoiser, FSR 4 Native AA 1:1, FG, HDR | No committed multi-row measurement (open Q1). Costs 2.25× the pixels of scale 67; the owner called it playable in-world |

`PRODUCT.md` §4 item 2 says the default preset **must not ship known artifacts**. With RR
pop-in open, all-on fails that rule today.

**Owner decision (2026-12-14): all-on by default.** First-run config writes the
all-on block; the clean profile is no longer the v1 default. The owner explicitly
accepted the RR pop-in and dynamic-NRC residuals in exchange for shipping every
Redstone differentiator on. `PRODUCT.md` §4 item 2 now needs an owner waiver recorded,
because all-on still contains the known RR/dynamic-NRC artifacts.

**Exact consequences:** (a) the committed 9-row baseline must be re-recorded on
all-on and the Rust DLL; (b) the AGENTS §5 no-regression block stays all-on; (c) a
clean preset can be added later without changing the default; (d) this is a deliberate
deviation from the earlier "clean by default" recommendation and must be cited in W7
acceptance.

### D3 — NRC

NRC is the one feature whose gap is measured and still open: static all-on parity
passes (**51.01 dB whole / 50.30 wall**), but warm dynamic all-on is **37.50 dB**
(37.02 long-warm), wall 46.87, sky/water 33.27, with RT radiance means **0.3654 vs
0.3439 (~6% low)**; the NRC-off control is *worse* (22.37 dB), so switching it off is
not a parity fix. CASE-0002's veil is bounded (sky delta 0.0, DC 0.00136, AC 0.00464,
0.083% coverage, p99 0.0161) but your sign-off is outstanding.

**Owner decision (2026-12-14): NRC is on in the all-on default.** The owner chose to
ship all-on despite the dynamic residual; `w5-rtgi` continues to align the ~6%
radiance and NRC dynamic state. This is a recorded waiver, not an assertion that the
dynamic gap is closed; the static all-on wall gate still passes.

### D4 — LOD: serial vs Java/JNI batching

`drawMultipleIndexed` is a serial shim; 26.4 has no LOD bundle consumer, so bundles are
not the win they were in C++. Measured: **C++ 91.1 fps vs Rust 66.1 sync / 62.6 async**
(`lod_enabled=1`, rs 100); per-draw microbench improved 374→127 ns but in-client
`drawIndexed` only 2.53→2.22 ms vs C++ 1.24 ms, and the remaining ~1 ms is Java/JNI
marshalling, not native descriptors.

**Owner decision (2026-12-14): Java/JNI batching is authorized now.** The LOD
investigation proved ABI-v1 bundle batching cannot express the vanilla terrain batch;
the preferred lever is `maxDrawIndirectDrawCount > 0`, enabling Minecraft's existing
MULTIDRAW_TERRAIN path with the already-implemented native indirect draw. Keep
`lod_enabled=0` until that lever is measured; ABI v2 is only a fallback.

### D5 — Async opt-in

The async submitter is retired by measurement: the Java sync fallback was ≥ the C++
async path and LOD async (62.6) is inside noise of sync (61.8/66.1). Do not ship a
user-facing async switch in v1.

Note the different async that *is* on: FFX async workloads (`DX12_FG_ASYNC`, default
on) cut the RR+FG pair cost (+16–48% at 1080p, CASE-0004 accepted) and its kill switch
stays. Consequence: no new work; the retired submitter exports stay intentional stubs.

### D6 — HDR

`hdr=1` (auto) + `hdr_paper_white_nits=203` is correct: HDR10 only when Windows HDR is
on for that monitor, SDR otherwise — no washed-out SDR. `hdr=2` (force) exists for
probes; the PQ/CAS path is implemented and measured (PQ codes within one code,
CAS 1.713×/1.833× edge energy) but the remaining validation debt is 3,678 WARNING-820
clear-value advisories, and forced HDR on an SDR panel is not a user state.

**Recommendation:** keep `hdr=1` auto; do not expose `hdr=2` in the UI. Consequence:
an SDR-panel user gets SDR; HDR users get HDR10 with no setting.

### D7 — Frame Generation

`amd_fg=1`: FI swapchain adopted at surface configure, **2.00× presented** in the
140 s soak (`rendered=10,060 generated=10,060 presented=20,120 prepareFail=0`,
HUD callback `hudCbPresents == hudCbCopies == hudCbDraws`, `hudMismatch=0.00%`).

**Recommendation:** on by default. Consequence: the FI context creates once at surface
configure (4.6 s cold / 0.31 s warm) — a startup hitch, not a frame-1 hitch; turning
it off returns to the plain present path with identical rendering.

---

## 3. D8 — AMD signed-DLL distribution

Payload measured beside `dx12_mc.dll` in the 26.4 instance: **5 files, 97,176,912 B
(92.7 MiB)** — upscaler 57.66 MB, framegeneration 29.68 MB, denoiser 8.99 MB,
radiancecache 0.80 MB, loader 0.04 MB. They are never committed; the loader searches
`DX12_*_DLL_DIR` → the `dx12_mc.dll` directory → `PATH` and fails with a typed
`FfxError::DllNotFound` naming every candidate, so a user-supplied install degrades
into a readable line rather than a crash.

What the vendored licence actually says (read it, don't quote PRODUCT §2 from memory):
the top AMD grant is binary-only redistribution with notices; the exception list
(lines 37–982) **includes the five signed DX12 DLLs** — the
`signedbin/amd_fidelityfx_*_dx12.dll` entries for denoiser, framegeneration, loader,
radiancecache and upscaler — and lines **983–992** put that list under an MIT-style
grant requiring the AMD copyright and permission notice
([LICENSE-FidelityFX-SDK.md:983-992](../native/third_party/fsr4/LICENSE-FidelityFX-SDK.md#L983)).
So bundling is supportable on the vendored text; the open question is *which* notice
conditions apply, not whether redistribution is allowed. What is **not** supportable is
the current text: `NOTICE:84-88` says "Nothing in this repository grants rights to those
binaries", which contradicts the exception grant and is what
[LICENSE:67-72](../LICENSE#L67) repeats ("obtained and loaded at runtime by the user").
"Not committed" stays true if we ship the DLLs in the *release artifact*; "obtained by
the user" becomes false. Either choice needs that sentence corrected.

Companion briefs (working tree, uncommitted, link them, do not treat this section as
the full analysis): [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) — five-DLL version/size/
SHA-256/Authenticode table, licence-text analysis, release manifest; and
[PROVENANCE.md](PROVENANCE.md) — mixed-licence inventory and its own open gaps Q1–Q12.

**Options**

- **Bundle (release-bundled, not in git)** — the one-install promise (PRODUCT §4 item 1):
  92.7 MiB payload pinned to SDK 2.4.0, one AMD notice file in the jar, Authenticode +
  SHA-256 verification at load, version pin so a mixed SDK cannot be loaded. Needs the
  `NOTICE`/`LICENSE` edits and **owner/legal sign-off on the licence reading**.
- **User-supplied (verified fetch/stage)** — install is two steps: a staging helper
  copies from the SDK 2.4.0 archive, checks signer and SHA-256, fails closed. No
  redistribution question, but "one install" becomes "read the install page".

These are the distribution brief's Option B and Option A respectively — use the words,
not the letters, when deciding; the brief numbers them the other way round.

**Owner decision (2026-12-14): bundle.** The vendored exception grant plus the notice
edits is the chosen position; `w6-notices` is implementing the notice/package changes,
with the legal-text caveat recorded in `docs/DLL-DISTRIBUTION.md`. The "nothing grants
rights" sentence still gets fixed. Not legal advice; AMD/legal confirmation remains a
provenance risk, not a reason to defer the release packaging.

---

## 4. D9 — W7 acceptance criteria

Gate before `git rm native/`. Each item names the evidence it produces. These are the
brief's own acceptance criteria (AC1–AC9); the operational
[W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md) numbers its gates G1–G8 for a different list —
cross-reference by name, not number.

| Gate | Pass condition | Today |
|---|---|---|
| AC1 ABI | 199/199 exports, 197/197 Java natives resolve in a temp JVM, `gen_abi.py --check` clean, 2 orphans documented | **Pass** (`missing=0 extra=0`) |
| AC2 Stub audit | `stub_audit.py --json` → 0 unaccounted; all 17 stubs justified (12 DLSS/XeSS/NGX/orphan + 1 denoise-measure + 2 hidden-window + 2 texture dump/readback) | **Pass** (182 implemented / 17 intentional) |
| AC3 Static parity | Wall ROI PSNR ≥ 50 dB, MAE ≤ 0.002, 0.00% pixels > 0.05 | **Pass** — RT-off 53.45/58.75; all-on 51.01/50.30; HDR+FG 50.15–50.64 / 49.59–49.82 at the 49 dB variant |
| AC3b Gate validity | Add a C++↔C++ *static* repeat measurement before trusting 50 dB (nearest self-repeat measured is 49.8 dB on the animated view); treat 49–50 dB as inconclusive, not pass | **Missing** |
| AC4 Dynamic all-on | Either a gate or a recorded owner waiver (currently informational: 37.50 warm / 37.02 long-warm, radiance ~6% low) | **No gate** |
| AC5 Validation | 527 = 538 = 654 = 0, DRED clean, 0 device removals; 820 count recorded under a written perf-only policy | **Pass on SDR** (3,678 WARNING-820 perf advisories are the only debt); forced-HDR path needs one re-validation after the 654 fix |
| AC5b Gate harness | `check.ps1` mask comparison silently skips empty Rust mask rows ([check.ps1:162-169](../scripts/check.ps1#L162)), and its log patterns are C++-era `rt-hand ok #N` / `presentCallback stats … fails=0` ([check.ps1:209](../scripts/check.ps1#L209), [:212](../scripts/check.ps1#L212), [:214](../scripts/check.ps1#L214)) while Rust emits `[rt-hand] ok #N` and `hudFailures=0` | **Broken for Rust** — retarget on one verified Rust `dll-diag` run |
| AC6 Performance | 9-row `sun-times` matrix, shipped profile, Rust DLL, same factory world; per-row within the harness band **and** 9-row mean ≥ 95% of the C++ baseline 79.1 fps | **Unmeasured** — every one of the 32 Rust capture files in `bench/` is a single-row run (n=1); at the 120 cap Rust ≈ C++ (119.72 vs 119.47 all-on; 118.7 with FSR 4 in world). The existing 15% per-row tolerance ([check.ps1:149](../scripts/check.ps1#L149)) would pass a real 10% regression, hence the mean gate |
| AC7 Stability | 10-minute in-world soak, 0 device removals/TDR/crashes, HUD/FG counter equality, save hash unchanged | **Unrun** — longest recorded is ~3 min and a 140 s FG soak |
| AC8 Oracle preserved | C++ capture set + C++ baseline JSONL + parity PNGs committed under `bench/archive/w7-oracle/` **before** deletion | **Not done** |
| AC9 Rollback | C++ DLL + PDB + a jar containing it archived outside git; swapping `dx12_mc.dll` restores the C++ renderer at the same ABI | **Not done** — `git revert` restores sources, not gitignored binaries, and rebuilding from tag `cpp-reference-2026-12-13` needs the NGX SDK |

Note on AC8: once `native/` is gone there is no oracle. Any later "is Rust right here?"
question is answerable only from archived frames — which is why AC8 exists and why the
dynamic-parity waiver (AC4) is acceptable *only after* AC8.

---

## 5. What remains before deleting C++

1. **RR pop-in** — you re-test on the current Rust build; if it persists, it is a
   preset-label issue (D2), not a cutover blocker. **Owner action.**
2. **Dynamic all-on residual + ~6% radiance** — waive as post-cutover (recommended,
   contingent on AC8) or block. `w5-rtgi` is working the radiance alignment now.
3. **LOD residual** — waived by shipping `lod_enabled=0`; blocked only if v1 claims
   LOD-on parity.
4. **820 clear-value warnings** — waive under a written policy (perf-only W2 clear-hint
   debt) or fix (`w5-clear820` in flight).
5. **Rust 9-row baseline** — record, commit over `bench/baseline-matrix.jsonl`, archive
   the C++ baseline separately; the current file names the C++ DLL sha and would mark
   every Rust row `CHECK` anyway.
6. **Gate harness retarget** — mask readback (the `dx12ReadbackTexturePixels`
   diagnostic stub) or an explicit reduced numeric gate; Rust log patterns for
   `rt-hand` / `rt-denoise` / FG counters.
7. **10-minute soak** — unrun.
8. **Rollback kit + oracle archive** — AC8/AC9.
9. **Java surface cleanup** — the deprecated DLSS/XeSS config fields are still read and
   written, and the declared `ModMenuIntegration` entrypoint is missing (`PRODUCT.md`
   §8 item 5). Not a cutover blocker, but it is the last of the C++-era surface.
10. **D8 + D1** — needed before packaging, not before the renderer gate.

---

## 6. Open questions (yours)

- **Q1 (D2):** **resolved** — all-on is the v1 default. The clean-profile key set is
  deferred to an optional preset, not a release requirement.
- **Q2 (D8):** **resolved** — bundle with AMD notices. AMD/legal confirmation of the
  notice reading remains the provenance caveat, not a packaging blocker.
- **Q3 (D1):** trigger date for the neutral-name decision.
- **Q4 (AC6):** is W7 gated on 720p baseline parity, or on PRODUCT §4 item 4's ≥60 fps at
  1440p all-on? The 1440p number is unmeasured on *both* builds.
- **Q5 (AC4):** **not waived** — the owner chose to continue RTGI parity before cutover;
  the dynamic all-on gate remains open, not accepted.
- **Q6 (D2):** **resolved for v1** — one all-on default; presets/clean profile are
  post-v1 UI work, not a W7 blocker.

---

## 7. Evidence map

- Baseline (measured): `bench/baseline-matrix.jsonl` — 9 rows, mean 79.1 fps
  (75.2–85.5), rs 67, HDR10, all-on, C++ DLL `8036c52a…`, 2026-12-13T04:44Z.
- Rust single-pose (measured): `bench/matrix-rust-allon.jsonl`, `…-long-allon`,
  `…-fsr-world`, `…-rt1`, `…-rt5` (all n=1).
- Parity: [PARITY.md](../renderer/docs/PARITY.md) — static 53.45 dB, all-on 51.01,
  HDR+FG 49.82 wall, dynamic 26.60 informational, frozen-fix 49.12, warm all-on 37.50.
- LOD: `bench/matrix-cpp-lod.jsonl` vs `bench/matrix-rust-lod.jsonl`,
  `…-lod-sync.jsonl`, `…-lod-async.jsonl` (91.1 vs 66.1 / 62.6).
- FFX: [FFX.md](../renderer/docs/FFX.md) — providers 4.1.2 / 4.0.2 / 1.2.1 / 0.9.0,
  FG 2.00×, NRC 44/12/4 contract.
- Validation/ABI: [STATUS.md](STATUS.md) §2 (527/538/654 = 0, 820 = 3,678, 199/199).
- Licences: [NOTICE](../NOTICE) §4,
  [LICENSE-FidelityFX-SDK.md](../native/third_party/fsr4/LICENSE-FidelityFX-SDK.md)
  (lines 37–982 exception list, 983–992 MIT-style grant),
  [DLL-DISTRIBUTION.md](DLL-DISTRIBUTION.md) and [PROVENANCE.md](PROVENANCE.md),
  [W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md) (committed, `5b86924`).

---

## 8. Final W7 decisions (2026-12-14, owner)

- **Cutover:** merge the Rust-only W7 candidate now; the documented dynamic
  cloud/foliage residual and empty Rust mask series are accepted as known residual,
  not claimed as parity.
- **Gate basis:** 1440p, all-on, **≥60 fps**. This is the acceptance target; current
  720p evidence does not establish it, so a 1440p measurement remains required.
- **Public name:** **Redstone Renderer**. Keep the existing `redstonerender` mod id,
  Java package, ABI, config file, and save compatibility; rebrand user-visible
  name/metadata/docs only.
- **Distribution:** private open-source build; unsigned artifacts and bundled AMD
  signed DLLs are accepted. The AMD binary notice and no-reverse-engineering boundary
  still apply. No legal review or code-signing step is required for this private build.
