# PBR pack renderer consumption audit

## RedstonePBR 1.1.0 update (current; merged-main state)

Update date: **2026-12-22 (Asia/Bangkok)**. Branch `feat/redstone-pbr-1.1` is based on
`origin/main` at **`3b3fb6c`** plus merge commit **`08b94e6`**. This block and the sections
explicitly marked current below describe the merged state and supersede the original 1.0
audit. Everything labelled historical is retained for provenance only. No live client, GPU,
Prism instance, save, deploy or final-production runtime test was performed for the rebuilt
1.1.0 archive; the client was untouched and the pack was not installed/deployed. Main's
runtime evidence for the relocated layout/loader (commit `5ae536f`,
[`docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`](../../docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md))
was recorded with a relocated calibrated candidate; it is **not** a live run of this final
1.1.0 zip. All 1.1.0 evidence in this worktree is CPU-side (Python, Java helpers/codecs, Rust
tests, DXC).

**Final artifact and identity.** [`dist/RedstonePBR-1.1.0.zip`](../../dist/RedstonePBR-1.1.0.zip)
is **8,202,794 bytes**, SHA-256 `a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1`;
[`dist/RedstonePBR-1.1.0.manifest.json`](../../dist/RedstonePBR-1.1.0.manifest.json) is
**2,352,854 bytes**, SHA-256 `86ba788ed118c76616c1fd79c2f30e99d413ecc815ee7f22ca34279ca1c0aac7`.
`pack_format=104`, min/max `[104,0]`. The source jar is the canonical
`minecraft-client-deobf-26.4.jar`, SHA-256
`289f65f595dfa278e514d9fdba8425d3f47f98149f2d5a4005aec469c06470df`, 40,341,056 bytes. The
archive has **14,433 entries**: all **11,786 jar-derived assets are byte-identical** (all
4,010 vanilla PNGs, the 456-byte vanilla `assets/minecraft/atlases/blocks.json`, and all other
art/data), **2,644 relocated LabPBR sidecars** (1,322 `_s` + 1,322 `_n`), plus
`pack.mcmeta`/`pack.png`/`manifest.json`. There are **0 sidecars under
`assets/minecraft/textures/block/`**; `pack.mcmeta` is plain `{pack:...}`. It has 1,322 base
block textures, 54 animated strips, 38 used profiles (new
`emitter_warm` for 17 lit candles), and 81 lead-reviewed overrides (32 prior + 49 new; raw
cache SHA-256 `d5372271…95211`, receipt SHA-256 `2111a575…37242`, manifest canonical
`ai_cache.sha256` `08133928…25aa9e`). The preview is
[`resourcepack/branding/preview.png`](../../resourcepack/branding/preview.png), **401,263 bytes**,
SHA-256 `220cf6b277969e083f5132957ac13b6d0ed4ec58da30cfb2220595c27342aeed`, header **V1.1.0**.

### Relocated sidecar tree: atlas stays vanilla-size (resolves H1)

Main's `5ae536f` relocation and its runtime evidence are the current design. The generated
maps are at `assets/minecraft/textures/labpbr/block/<name>_s.png` and `_n.png` for the 1,322
base block textures under `assets/minecraft/textures/block/`. `LabPbrAtlasLoader` resolves a
sprite path first at `textures/labpbr/<sprite-path>_s.png|_n.png` (for blocks,
`textures/labpbr/block/<name>_…`) and falls back to the legacy co-located
`textures/<sprite-path>_…` path for older packs. The final pack emits nothing into the
legacy block directory; its `assets/minecraft/atlases/blocks.json` is the jar's own 456-byte
definition and `pack.mcmeta` is plain `{pack}` metadata. The pack works in any
resource-pack order.

Why relocation: Minecraft 26.4's `minecraft:blocks` directory source scans `textures/block/`.
In the pre-fix layout, co-located `_s`/`_n` PNGs were stitched as ordinary sprites (1,332 →
3,976 sprites, atlas 2048² → 4096²) and their green/purple data could appear as base
albedo. Moving them outside the directory source keeps the relocated maps out of the atlas
while `LabPbrAtlasLoader` still loads them for per-texel PBR. Main's runtime log with the
relocated calibrated candidate:

```text
[rt-shadow] path-trace LabPBR sidecar atlases: sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=60851 _s.alpha255=0 uvOriginPadded=1332 uvOriginPadMax=16px uvPadExtruded=5517312
```

Cavern/Vista captures passed; static-shot MAE vs no-pack control was 0.65–1.06/255
(Cavern hero 1.06, reflection-low 0.70, tunnel-exposure 0.77, Vista colossal-rings 1.06,
Vista wing-waterfall 0.65), with moving shots timing/pose confounded. That candidate has
the same layout/loader path as this final pack but is not this rebuilt archive. The final
zip adds the calibrated 1.1.0 PBR values; **no live run of it is claimed**.

CPU evidence on the final zip: independent verifier **28/28 PASS**, including
`sidecars.relocated` (0 legacy sidecars, 2,644 relocated, stems match 1,322 bases, collisions
0) and `vanilla.assets` (11,786/11,786 byte-identical, atlas untouched). Built-in verify
prints `relocated sidecar tree OK: 0 under textures/block; 2644 under textures/labpbr/block
(never stitched)`. `PackRelocationContractTest` has **3** tests and
`ProductionPackConsumptionTest` **5** tests on the relocated paths; the old
`PackAtlasContractTest` was deleted. The expected blocks atlas is **2048×2048 / 1,332
sprites** (1,331 enumerated vanilla block/entity sprites plus the missing-sprite placeholder),
with no base-atlas growth.

Memory is an estimate at 2048²: roughly **128 MiB persistent** (32 MiB JNI copies + 48 MiB
GPU textures t12/t13/t14 + 48 MiB retained upload buffers) + **~16 MiB upload transient** +
~33 MiB GC-able Java build arrays, with **no base-atlas 4096 growth** (the older co-located
4096² layout would be roughly ~512 MiB persistent + 64 MiB transient). These are derived from
allocation code, not runtime-measured. The native setter still rejects non-empty atlases
>64 MiB; one 2048² RGBA8 atlas is 16 MiB, but other packs can still grow an atlas past the
cap and leave the block-average fallback active.

### Shading on merged main (resolves H2; closes M7 follow-through)

Our AO/height/SSS/porosity shading extension was re-applied on top of main's newer shader,
including main's NRC-only signal mode (`DX12_PT_SIGNAL_MODE`; its `auto`/`nrc` values select
the NRC-only fast path only for the default guided passthrough when guided modulation,
full-primary, debug views, the raw LabPBR probe and `DX12_PT_RR_ALLOW` are all off). No
ABI/descriptors/default flags changed. Exact current behavior:

* **Decode.** `_s.B <= 64/255`: porosity `saturate(B*255/64)`; `_s.B > 64/255`: SSS
  `saturate((B*255 - 65)/190)`. `_n.B` gives AO and `_n.A` gives height only when `_n` is
  valid. Unbound/invalid sidecars keep defaults **AO=1, SSS=0, porosity=0, height=1**.
* **Porosity roughness nudge** (in `ApplyLabPbrTextures`):
  `roughness = saturate(roughness + 0.08 * porosity * (1 - roughness))`. It is an exact
  no-op at porosity=0 and never lowers roughness.
* **Height-gated AO**:
  `extras.ao = texel.validNormal ? saturate(texel.ao + 0.10 * texel.height * (1.0 - texel.ao)) : 1.0`.
  This is cavity AO with at most a 10% recovery from existing darkening; it is **not** a
  global darkening (`ao=1` stays exactly 1 at every height). AO attenuates local block-light
  diffuse in `AddDirect` and `AddDirectPrimary` and the primary **diffuse** indirect lobe only
  (`indirectDiffuse *= primaryAO` after the loop). It does not attenuate direct sun, indirect
  specular/reflection/transmission, or emission. Continuation vertices apply their own AO
  through `ResolveHitSurface`/`AddDirect`.
* **SSS sun-diffuse wrap** (`SubsurfaceWrappedNdotL`): `wrap = 0.10 * sss`,
  `ndlDiffuse = saturate((dot(N,L) + wrap) / (1 + wrap))`. It is used only for the sun direct
  diffuse term in `AddDirect`/`AddDirectPrimary`; specular keeps `saturate(dot(N,L))`, and
  shadowing gates any sun contribution. `sss=0` reduces exactly to the old path. The wrap is
  a bounded artistic approximation and is **not energy-preserving** (sphere-average sun
  diffuse rises from `1/4` to `(1+w)/4`, up to +10% at sss=1); it is not photometrically
  calibrated.
* **Normal mapping is main's helper, not our old branch fix.** Main commit **`3fdc0d3`**
  introduced `LabPbrFaceUVTangentBasis` in `rt_path_trace.hlsl`: sign-correct Minecraft
  default-cube T/B axes for the six faces, with Gram-Schmidt projection for tilted normals;
  bounded **35%** lerp, hemisphere guard `dot > 0.05`. The CPU mirror is
  `labpbr_default_face_tangent_basis` in `path_trace.rs` (main tests cover all six faces,
  tilted orthonormality and shader tokens). The duplicate branch-local tangent implementation
  was dropped in the merge. Rotated/mirrored custom UVs remain approximated; there is **no
  parallax or true height shading** (height only feeds AO recovery).
* The shading mirrors (`labpbr_blue`, `labpbr_porosity_roughness`,
  `labpbr_height_weighted_ao`, `labpbr_subsurface_wrapped_ndotl`) are pinned by Rust and
  shader-token tests. The default preview remains the raster carrier plus additive emission
  only; full per-texel material shading still requires the experimental
  `DX12_PT_FULL_PRIMARY=1` or guided mode described below.

Analyzer/cache inputs changed to make these channels coherent: all 17 lit candles →
`emitter_warm` (soft uniform `all`-mode emission, unlit stay `wax_slime`); `glow_lichen` →
`emitter_bright` (105/105 opaque texels emit); `vault_top_ejecting{,_ominous}` →
non-emissive `generic_decor`; nine mislabelled `metal_iron` composites moved to wood/stone/
decor (stonecutter saw stays metal); rail now uses the cool-grey `rail_steel` mask (opaque
metal 37.21%–51.28% across the eight rails, warm ties/accents dielectric); copper emission
is computed before metal so all 10 measured lit copper fixtures have emissive∩metal=0, and
weathered/oxidized lit bulbs drop to 0% metal (powered 1.2%) from the old 42–44%; B regimes
are exclusive (`fabric` 137 and `porous` 2 carry porosity, `grass`/`snow`/`wax_slime` etc.
carry SSS; import-time assertion forbids both). Taxonomy descriptions were aligned with the
reviewed cache.

### Lifecycle and log fixes (merged state)

* `BlockMaterialLibrary` owns the push lifecycle: a resource generation, `pushed`
  generation, single active worker id and retry deadline. `Dx12RtShadowDriver` no longer has
  a `materialsPushed` latch; each frame compares the `ResourceManager` identity and calls
  `invalidate()` + `requestPush()` on a new non-null manager. A daemon worker named
  `dx12-block-materials` is single-flight; invalidation during a build makes stale
  completion a no-op (generation token) and requeues; a failed Java build/upload leaves
  `pushed` false and retries after a bounded **5 s** cooldown; stale failures cannot start a
  cooldown for a fresh generation and old worker exit cannot clobber a new worker. The merge
  combined `syncMaterialTable`/`resourceManagerChanged`/`invalidate`/`requestPush` on top of
  main's NRC-only doc comments and signal work without dropping them.
* `BlockMaterialLibrary.ensureScanned()` now also scans `textures/labpbr/block/` and merges
  relocated sidecars with `textures/block/` entries, preferring relocated copies on duplicate
  keys. `summary()` keeps `textures=` and appends `base_blocks=1322`; this pack is expected
  to report `textures=3966 labpbr_n=1322 labpbr_s=1322 decoded_fail=0 base_blocks=1322` from
  both the block-average table and the per-texel loader. Three pure merge tests
  (`BlockMaterialLibraryRelocationTest`) pin this on CPU; no live reload was run. See
  [`docs/PBR-LIFECYCLE-LOG-FIXES.md`](../../docs/PBR-LIFECYCLE-LOG-FIXES.md).
* `rtpso.rs` computes the t14 upload log byte count with a checked `u64` helper from the
  actual width/height: 2048² → **16,777,216 bytes**, 4096² → **67,108,864 bytes**. The old
  fixed 16 MiB log constant is gone; main's NRC-only signal flag/comments are retained.
* Merged tests: Python PBR **110** (39 pack/builder + 25 AI + 5 refinements + 41 verifier)
  plus 17 pre-existing synthetic tool tests = **127**; Java **215 tests / 36 suites**, 0
  failures/errors/skipped (includes `ProductionPackConsumptionTest` 5, relocation 3,
  `BlockMaterialLibraryLifecycleTest` 8, `BlockMaterialLibraryRelocationTest` 3;
  `PackAtlasContractTest` deleted); Rust
  `redstone-rt --lib` **230 passed, 1 ignored** GPU probe, `labpbr_log_bytes_cpu` **2
  passed**, `redstone-shaders` **27 + 12 + 8 + 1 doctest = 48 passed** with DXC; explicit
  DXC DXIL **328,152 bytes**, SHA-256
  `da36da6f07c4280e3e6c9da0f8edaf0843948d3c91080f2dd335a7e9d154f902`; `cargo fmt --check`
  exit 0; `cargo check -p redstone-native` exit 0. Independent verifier **28/28 PASS** on
  the final zip; built-in verifier `verify OK`.
* Residual: `dx12RtxMaterialsSet` is Java `void`, so a native-side rejection logged by Rust
  is not observable to Java; retry covers Java build/decode/JNI exceptions or thread-start
  failure only. An empty scan is still treated as success, and no live reload was run. Early
  path-traced frames may still use block-average defaults until the table upload line appears.

### Historical 1.0 audit follows

---

Audit date: 2026-12-21 (Asia/Bangkok). Worktree HEAD: `683642a`.

**How to read the retained 1.0 audit below.** The original 1.0 audit date was 2026-12-21 and
its worktree HEAD was `683642a`. The top update above is the current merged-main state.
Sections below that explicitly describe 1.1.0 current behavior have been reconciled to that
state; passages and whole sections explicitly labelled historical 1.0 are provenance only.
No Minecraft client was launched, stopped, deployed or rendered with by the original audit;
no Prism instance, `options.txt` or save was touched; no GPU probe was run for 1.1.0 either.

**Post-audit correction (lead, after adversarial review).** The original 1.0 conclusion that
no code change was required was wrong for the normal-map tangent basis: the original box
frame used `abs(N)`, which inverted green/V on 5 of 6 default cube faces and red/U on 2 of 6.
Main later adopted the sign-aware Minecraft tangent helper in commit **`3fdc0d3`**; the
merged 1.1.0 tree uses `LabPbrFaceUVTangentBasis` (six sign-correct axes plus Gram-Schmidt
projection for tilted normals) and its CPU mirror/tests described in the top update. The
branch-local duplicate implementation was dropped. See the historical §9 note for the
original 1.0 fix provenance.

## 1. Bottom line

**Current 1.1.0 bottom line (see the update section at the top for evidence and formulas):**

* A full pack (1,322 base block PNGs + 2,644 `_s`/`_n` sidecars, same dimensions as the
  base) is consumed **only** by the opt-in DXR path tracer: `rt_path_trace=1` with
  `rt_shadows=1` (shipped default), the native renderer loaded and **no shader pack active**.
* `rtx_lights=1` and `rt_lighting=1` do **not** turn on per-texel maps. They populate the
  block-average material table and section grids but no hybrid/raster shader samples the
  `_s`/`_n` atlases or even reads the packed block-average PBR bits.
* `rt_path_trace=1` alone does populate the material table and section grids (no
  `rtx_lights`/`rt_lighting` needed). The table upload is asynchronous, so the first
  path-traced frames can use defaults until the `[rt-materials] table` line appears. In
  1.1.0 the material table is reload-aware and retries after a Java-visible failure with a
  bounded 5 s cooldown (native-void and live-run caveats in the top update).
* With **relocated sidecars**, every generated map is under
  `assets/minecraft/textures/labpbr/block/`; **0** stay under `textures/block/`, all 11,786
  vanilla assets (including the vanilla atlas definition) are byte-identical, and
  `pack.mcmeta` is plain `{pack}` metadata. The blocks atlas stays **2048x2048 /
  1,332 sprites** (1,331 enumerated vanilla block/entity sprites + missing placeholder), so
  moving the maps out of the directory source resolves the contamination and atlas growth.
  `LabPbrAtlasLoader` prefers the relocated path (legacy fallback for older packs) and
  resolved all **1,322** base sprites to both sidecars
  (`labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048`) in main's runtime
  evidence for the relocated calibrated candidate; no live run of the final 1.1.0 zip exists.
* Per hit, `rt_path_trace.hlsl` applies per-texel roughness, dielectric/metal F0, emission
  and a bounded normal perturbation. 1.1.0 now also uses the other channels conservatively:
  porosity nudges roughness; height-gated AO (`saturate(ao + 0.10*height*(1-ao))`) scales
  local block-light diffuse and the primary diffuse indirect lobe only; SSS adds a
  `0.10*sss` sun-direct-diffuse wrap only. Normal mapping uses main's
  `LabPbrFaceUVTangentBasis` (sign-correct six face axes, Gram-Schmidt for tilted normals,
  35% blend); there is no parallax or true per-face custom-UV tangent basis. Sidecars are
  mip-0 only and animated textures use frame 0 only.
* With only `rt_path_trace=1`, the default preview keeps the raster carrier and adds only
  primary emission. Roughness/F0/metal/normal shading is present in the path signals and
  guides, but is visibly expressed only in the opt-in preview modes
  (`DX12_PT_FULL_PRIMARY=1`, or the experimental `DX12_PT_GUIDED_MODULATION=1`).

**Historical 1.0 bottom line, preserved for provenance:** the original 1.0 audit reported
that the 2,644 sidecars were stitched as sprites (growing the blocks atlas to
4096x4096 / 3,976) and that porosity, SSS, AO and height were decoded-but-unshaded or not
sampled. Those were the 1.0 results and **do not describe the current 1.1.0 code/package**,
which is summarized above and at the top update.

## 2. When per-texel `_s`/`_n` are consumed, and what gets populated

### 2.1 Required switches and gates

| Condition | Where | Effect |
|---|---|---|
| `rt_shadows=1` | default, `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java:248`, `:608-609`; gate at `Dx12RtShadowDriver.java:872-875, 927-931` | Master gate. With `rt_shadows=0` the driver returns before `execute`; no table push, no atlas build, no dispatch. |
| no active shader pack | `Dx12RtShadowDriver.java:876-889`; also `:840-843` | The built-in driver stands down when a shader pack is active. The pack's own chain then owns rendering and this audit does not describe it. |
| native loaded + D3D12 device initialized | `Dx12RtShadowDriver.java:891-893` | Otherwise the frame returns before any push/build. |
| `rt_path_trace=1` | key `Dx12Config.java:99-103, 275`; read at `Dx12RtShadowDriver.java:965`; dispatch gate `:1141-1195` | Only this makes `LabPbrAtlasLoader.build` run and queues the `_s`/`_n` atlases. Shipped default is `0`; changing it is a user opt-in, not a shipped default change. |
| `rt_lighting=1` / `rtx_lights=1` | `Dx12Config.java:78-84, 267-269` | Not required for per-texel maps. They do trigger the material table push (`BlockMaterialLibrary.java:674-683`; `Dx12RtShadowDriver.java:972-980`) and grid uploads (`Dx12RtScene.java:107-109`) but hybrid shaders do not sample sidecars (Section 4). |
| `rtx_reflections` / `rtx_sky` | `Dx12RtShadowDriver.java:1050-1056, 1081-1087` | Explicitly skipped on path-traced frames; irrelevant to LabPBR consumption. |

`Dx12Config` defaults are unchanged (`rt_shadows=1`, `rt_denoise=1`, `rt_hand_denoise=1`,
`rt_nrc=1`, `amd_fg=1`, `rtx_lights=0`, `rt_lighting=0`, `rt_path_trace=0`;
`Dx12Config.java:248, 265, 267-275, 313, 334`). The keys are loaded once from
`config/redstonerender.properties` (`Dx12Config.java:47, 1128-1137`). `rt_path_trace` is not
one of the live-polled RT keys, so change it with the game closed and restart.

### 2.2 What `rt_path_trace=1` populates by itself

* **Material table.** `execute` calls `syncMaterialTable` with
  `BlockMaterialLibrary.materialsWanted(rtxLights, rtLighting, pathTrace)`; a new non-null
  `ResourceManager` invalidates and requeues, and `requestPush()` starts the single daemon
  worker `dx12-block-materials` when wanted. `BlockMaterialLibrary.ensureScanned()` scans
  `textures/block/*.png`, resolves each registered block's base texture, averages its first
  frame and any **co-located** `_s` sidecar, then calls `dx12RtxMaterialsSet`. The relocated
  `textures/labpbr/block/` tree is resolved by `LabPbrAtlasLoader`, not by this block-average
  scanner. The unit test
  `BlockMaterialLibraryTest.materialTableIsWantedByAnyLegacyLightKeyOrPathTrace` pins
  `materialsWanted(0,0,1) == true`.
* **Section grids.** `Dx12RtScene.materialGridWanted(rtxLights, rtLighting, pathTrace)` is
  true for `rt_path_trace=1` (`Dx12RtScene.java:102-109`). Every accepted SOLID/CUTOUT
  section adds its node to `materialGridsActive` and calls `uploadMaterialGrid`
  (`Dx12RtScene.java:337-343`), which re-checks the gate including `rtPathTrace` and sends
  the 16^3 block-id grid (`Dx12RtScene.java:421-488`). The driver calls
  `setWaterSceneEnabled(rtxReflections==1 || pathTraceOn)` every frame
  (`Dx12RtShadowDriver.java:965-969`); that function backfills grids for sections uploaded
  before the gate turned on (`Dx12RtScene.java:84-96, 115-128`). So `rt_path_trace=1` alone
  is sufficient for both table and grids.
* **Unbinding / rebuild rules.** Per-texel atlases are rebuilt on
  `(TextureAtlas identity, Dx12 view handle, ResourceManager identity)` change
  (`Dx12RtShadowDriver.java:1869-1899`); a `spriteCount==0` result is retried next frame
  (`:1886-1889`). An unavailable atlas view sends two empty arrays and keeps the
  block-average fallback (`:1874-1882`; `LabPbrAtlasLoader.java:129-237`).
* **Lifecycle (historical 1.0 gap; fixed in 1.1.0, see the top update).** In the 1.0 audit,
  `BlockMaterialLibrary.invalidate()` had no production call site and `materialsPushed` was
  one-shot per driver instance, so the block-average table and grids were not refreshed on
  a resource reload and a failed push was never retried. That is no longer current code:
  1.1.0 replaces the latch with a library-owned generation/worker/retry lifecycle, detects
  `ResourceManager` identity changes in `syncMaterialTable`, invalidates and requeues, and
  retries Java-visible failures after a bounded 5 s cooldown. Residual: native
  `dx12RtxMaterialsSet` is `void` (native-side rejection is unobservable to Java), an empty
  scan is treated as success, early frames can still use fallback defaults until the table
  upload line appears, and no live reload has been tested.
* **Sections mapping while a section is compiled with the gate off.** The table/grid gate
  is read from the same config singleton, so a fresh launch with `rt_path_trace=1` has the
  gate on from the first section upload. A live toggle is not supported by `Dx12Config`;
  `refreshPendingMaterialGrids` covers the code-level rising-edge case.

### 2.3 What must be set in the environment to actually see material shading (roughness/F0/metal/normal and 1.1.0 AO/SSS/porosity)

`Dx12PathTracePass` keeps its default guided composite as a **passthrough of the raster
carrier plus additive primary emission** unless an experimental env switch is set
(`java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java:101-126, 340-378`).
The switches are read once at JVM class initialization (`:152-179`), so they must be set
before launch (e.g. Prism's JVM/environment settings). They are not config keys and are not
required for binding.

| Environment variable | Meaning | Status in current tree |
|---|---|---|
| `DX12_PT_FULL_PRIMARY=1` | Path-only preview: reconstructs diffuse+specular from the RR/path signals and the per-primary guide (albedo, scalar/coloured F0, normal, roughness); auto exposure/denoise on by default for this mode. | Opt-in experimental; the only mode where full per-texel material shading is the displayed image. Heavier and noisier than the default carrier (`docs/STATUS.md:417-433`). |
| `DX12_PT_GUIDED_MODULATION=1` | Re-enables diffuse gain/tint/ambient/specular modulation of the raster carrier; runs on raw path signals by default (`DX12_PT_RR_ALLOW=1` re-enables RR-denoised buckets). | Experimental opt-in; disabled by default after ghost-overlay findings (`docs/STATUS.md:553-564`; `Dx12PathTracePass.java:110-121`). |
| `DX12_PT_LABPBR_DEBUG=rgb` / `alpha` / `metal` | Routes the exact shading `_s` sample into the raw emission debug view; optional diagnosis. | Opt-in diagnostic (`renderer/crates/shaders/hlsl/rt_path_trace.hlsl:890-904`; `renderer/crates/native/src/state.rs:4497-4519`). |
| `DX12_PT_SIGNAL_MODE=auto` / `nrc` | Selects main's NRC-only fast path only when guided modulation, full-primary, debug views, the raw LabPBR probe and `DX12_PT_RR_ALLOW` are all off; otherwise keeps the full signal work. | Merged-main behavior; not a LabPBR enable and not a config key. `full`/other values disable NRC-only. |

Consequently, without `DX12_PT_FULL_PRIMARY=1` a user with just `rt_path_trace=1` sees the
vanilla raster look plus emissive blocks glowing; per-texel roughness/metal/normal and the
1.1.0 AO/SSS/porosity contributions are computed in path signals/guides but not visibly
expressed by the default composite. The user guide should say this
explicitly rather than promise a full PBR look from the config key alone.

## 3. Loader coverage, atlas size, animated strips, unknown assets, cost

### 3.1 Sprite discovery and sidecar resolution

`LabPbrAtlasLoader.build` (`java-mod/src/main/java/com/xgdt/dx12/dx12/LabPbrAtlasLoader.java`):

1. Lists every resource whose path ends in `_s.png` or `_n.png` under `textures/` through
   `ResourceManager.listResources("textures", ...)`. The resource manager already merges
   active packs with the top pack winning, exactly like base textures. This includes the
   relocated `textures/labpbr/block/` tree.
2. Iterates the stitched `minecraft:blocks` atlas sprite list via reflection on
   `TextureAtlas.sprites` (`:160, 306-330`), with a fallback that enumerates
   `textures/block/*.png`, skips `_s`/`_n`, and resolves `atlas.getSprite(...)`
   (`:333-362`). The historical 1.0 runtime `sprites=3976` line below proves the reflective
   list was available in the tested 26.4 build; 1.1.0 expects `sprites=1332` with the
   relocated sidecars (main's relocated-candidate runtime observed it; see the top update).
3. For each sprite, uses `sprite.getU0()/getV0()` rounded to the atlas texel origin
   (`:106-112, 172-177`), `SpriteContents.width()/height()` as destination size (`:176-180`),
   and derives sidecar ids from `contents.name()` (`:188-219`): the relocated
   `namespace:textures/labpbr/<spritePath>_s.png|_n.png` is preferred via
   `sidecarResource(...)`, with legacy `namespace:textures/<spritePath>_s.png|_n.png` as
   fallback for older packs.
4. Pads: `uvPadding = |UV-basis origin - raw getX()/getY()|` (`:120-122, 182-187`). After
   all content blits it extrudes each painted sprite's clamped edge into that padding ring
   (`:224-232`; `LabPbrAtlas.java:200-276`). This is needed because 26.4 stitcher padding is
   non-zero (historical 1.0 runtime `uvOriginPadded=3976 uvOriginPadMax=16px`; main's
   relocated-candidate runtime observed `uvOriginPadded=1332 uvOriginPadMax=16px`; the final
   1.1.0 zip was not separately runtime-measured).

For the full pack this resolves **all 1,322** top-level block sprites to relocated sidecar
pairs: the pack provides both relocated `_s`/`_n` files for every base
`assets/minecraft/textures/block/<name>.png`, and the vanilla `minecraft:directory` source
for `block/` stitches only the base textures. `labpbr_s=1322 labpbr_n=1322 decodeFail=0
flags=3 size=2048x2048` in main's relocated-candidate runtime evidence confirms every one
was decoded and blitted; the final 1.1.0 zip is CPU-verified only.

### 3.2 Relocated sidecars never enter the block atlas (current); historical 1.0 co-located growth

**Current 1.1.0 (see the top update):** the final pack uses main's relocated tree: all 2,644
generated sidecars are under `assets/minecraft/textures/labpbr/block/`, none under
`assets/minecraft/textures/block/`, and the vanilla 456-byte
`assets/minecraft/atlases/blocks.json` is present byte-identically. `pack.mcmeta` is plain
`{pack}` metadata. Directory enumeration therefore sees only vanilla base block textures, so the
blocks atlas stays **2048x2048 / 1,332 sprites** (1,331 base sprites + missing placeholder),
not 4096x4096 / 3,976. `LabPbrAtlasLoader.sidecarResource(...)` prefers the relocated tree
and keeps the legacy path as fallback; main's runtime evidence recorded the vanilla-size
atlas plus all 1,322 pairs decoded. CPU evidence: `PackRelocationContractTest` 3,
`ProductionPackConsumptionTest` 5 on relocated paths, independent verifier
`sidecars.relocated` / 28-of-28 PASS, built-in `relocated sidecar tree OK`; no live stitch of
the final zip was run.

**Historical 1.0 evidence (retained for provenance, not current behavior):**

`assets/minecraft/atlases/blocks.json` in the 26.4 jar uses a `minecraft:directory` source
for `block/`. In the 1.0 layout, because LabPBR sidecars live beside the base as
`textures/block/<name>_s.png` and `_n.png`, Minecraft stitches the **2644 sidecar PNGs as
additional sprites** too (they have no models pointing at them, so they only consume atlas
space). This is vanilla atlas behaviour, not a load-path bug. The 1.0 audit observed, with an
identically laid-out synthetic all-1322-block pack was:

```
sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=4096x4096
```

(`docs/FLEET-WAVE-2026-12-20.md:793-799`, and `:1267-1272` with
`uvOriginPadded=3976 uvOriginPadMax=16px uvPadExtruded=6117376 (2164 ms)`).

Those 3976 = 1322 base block sprites + 2644 sidecar sprites + the remaining non-block
sprites from the atlas sources. The loader visits all of them; sidecar sprites find no
`<name>_s_s.png`/`_n` sidecar and stay neutral, while every base block sprite finds its
two sidecars. With the vanilla `resourcePacks:[]` the same atlas was logged at
`2048x2048 mips=5` (`renderer/docs/GARDEN-SPLOTCH-DIAGNOSIS-2026-12-21.md:60-61`), so the
1.0 all-block pack **doubled the base atlas dimensions** (an extra renderer-independent VRAM
and atlas-build cost of the pack itself). The 1.1.0 relocated tree avoids this growth.

The atlases follow the atlas dimensions dynamically: `LabPbrAtlasLoader.build` reads
`atlas.getTexture().texture().getWidth(0)/getHeight(0)` and uses them when positive and
`<= 8192`, otherwise falls back to the 2048x2048 defaults
(`LabPbrAtlasLoader.java:131-145`; defaults `LabPbrAtlas.java:38-41`). The 1.0 dynamic path
was exercised by the prior 4096x4096 runtime evidence; at the 1.1.0 expected 2048x2048 it
uses the same dynamic code path.

### 3.3 Animated vertical strips

All animated block textures keep their full strip dimensions in both sidecars (contract
`docs/PBR-PACK-CONTRACT.md:82-84`). `LabPbrAtlas.blit` selects the first frame when
`srcH > srcW*3/2 && srcH % srcW == 0` (`LabPbrAtlas.java:155-186`, especially `:161-170`)
and copies it nearest-scaled into the sprite's `SpriteContents.width() x height()` rectangle.
`LabPbrSidecar.average` does the same for block averages (`LabPbrSidecar.java:54-84`, `:58`).

This unit inspected the 26.4 client jar and counted **54** top-level block PNGs matching
that strip rule (e.g. `water_still` 16x512, `water_flow` 32x1024, lava/fire/lantern strips,
16x48/64/80/128/160/256/304/320 variants; largest 32x1024). All 54 decode as full strips
and contribute only frame 0 to the sidecar atlas. **Limitation:** the sidecar atlases are
static; Minecraft animates the base `blocks` atlas frames in place, but the `_s`/`_n`
sample for an animated block remains frame 0 forever. This was already noted in
`renderer/docs/P-020c-LABPBR.md:360-365`. There is no per-frame sidecar upload or atlas
sub-rect update.

### 3.4 Unknown / extra full-pack assets and namespaces

* The sidecar list is gathered for all namespaces and all `textures/**` paths, but a
  sidecar is only decoded when a stitched sprite's `contents.name()` resolves to exactly
  that path (`LabPbrAtlasLoader.java:156-159, 188-219`). Items, GUI, entity textures,
  particle sheets and other non-block assets are ignored by this loader; nothing is
  rejected and no error is logged for them.
* A non-block or modded sprite that is stitched into `minecraft:blocks` (e.g.
  `entity/conduit/...`, `entity/bell/bell_body`, `entity/enchantment/enchanting_table_book`)
  is visited; if the pack ships matching `<name>_s.png`/`_n.png` under its namespace, it is
  consumed like any other sprite. Otherwise it stays at the neutral fill.
* Pack base assets (all vanilla files) are not inspected by `LabPbrAtlasLoader`; it only
  looks up sidecar resource ids. A pack with missing/sparse sidecars simply leaves those
  sprites neutral (`flags` reflect only successful blits). `BlockMaterialLibrary` restricts
  its scan to `minecraft:textures/block/` (`BlockMaterialLibrary.java:443-451`), so sidecars
  in other namespaces do not affect block averages.
* The vanilla jar contains two unrelated textures ending `_s`/`_n`
  (`textures/particle/sga_s.png`, `sga_n.png`); they are listed in the sidecar map but never
  match a block-atlas sprite name. No block PNG in the 26.4 jar ends `_s` or `_n`, so there
  is no sidecar-path collision for this pack (jar inspection, this unit).

### 3.5 Memory, time, and dimensional limits

**Current 1.1.0 estimate at the expected 2048x2048 atlas** (derived from the allocation
code by the same byte arithmetic as below; **not runtime-measured**, no production memory or
timing profile exists):

| Allocation | Size at 2048² | Lifetime |
|---|---:|---|
| `LabPbrAtlas` `specular` + `normal` byte arrays + two painted `BitSet`s | 2 x 16 MiB + 2 x 0.5 MiB = **33 MiB** | Build; GC-able after the JNI call |
| JNI `byte[]` copies held as pending atlas vectors | 2 x 16 MiB = **32 MiB** | Retained for the session |
| RGBA8_UNORM textures t12 `_s`, t13 `_n`, t14 derived emissive | 3 x 16 MiB = **48 MiB** | GPU VRAM |
| Upload buffers retained per texture | 3 x 16 MiB = **48 MiB** | Retained until rebuild/session end |
| Transient derived emissive byte vector | **16 MiB** | One dispatch during upload |
| Base blocks atlas | **no 4096 growth** (stays 2048²) | Minecraft's base atlas lifetime |

That is roughly **128 MiB persistent** (32 JNI + 48 GPU textures + 48 retained upload
buffers) + a **~16 MiB upload transient** and ~33 MiB GC-able build-side Java arrays. The
expected compact blocks atlas is 2048x2048 / 1,332 sprites; a 2048² RGBA8 atlas is 16 MiB
per atlas, well below the 64 MiB native cap. The sidecar textures remain single-mip
(`mip_levels: 1`), so the footprint-derived LOD always resolves to mip 0. No 1.1.0 atlas
build timing has been measured: the ~2 s figures below belong to the historical 4096²
synthetic layout and must not be quoted as a 1.1.0 expectation.

**Historical 1.0 measurements on the prior synthetic all-1322-block pack with the identical
sidecar layout** (not re-run by this unit; not the production zip; superseded by the compact
atlas):

* Atlas build on the render thread: **2049 ms** on an earlier loader revision before the
  UV-basis-origin fix and padding extrusion (same full-pack layout;
  `docs/FLEET-WAVE-2026-12-20.md:793-799`), and **2164 ms** with the current UV-basis
  padding + edge extrusion (`:1267-1272`). The build runs once per atlas/resource-manager
  change (`Dx12RtShadowDriver.java:1869-1899`), so expect a roughly 2 s first-use hitch at
  world join/resource reload, not per-frame cost.
* Result: `size=4096x4096`, `sprites=3976`, `labpbr_s=1322`, `labpbr_n=1322`,
  `decodeFail=0`, `flags=3`, `uvPadExtruded=6117376`.
* Per-texel content actually copied: the sum of the 1322 base PNG pixel counts is
  **551,936** (this unit's jar scan); the pre-extrusion all-A=100 synthetic run reported
  `_s.emissiveTexels=551936` (`docs/FLEET-WAVE-2026-12-20.md:909-912`), confirming every
  content texel of all 1322 sprites was blitted. The post-extrusion counter
  `_s.emissiveTexels=3610624` (`:1267-1272`) additionally counts replicated padding-ring
  texels, so it is not a coverage count.
* Sidecar payload size: 551,936 RGBA8 texels = 2.11 MiB per map, 4.21 MiB for both, before
  the atlas expansion. The memory below is dominated by the 4096x4096 layout, not the PNGs.

**Historical 1.0 calculation at 4096x4096** (not separately profiled; bytes are exact
array/texture sizes, residency followed the 1.0 code paths):

| Allocation | Size | Lifetime |
|---|---|---|
| `LabPbrAtlas` `specular` + `normal` byte arrays (`LabPbrAtlas.java:64-76`) | 2 x 64 MiB = 128 MiB | Build; unreferenced after the JNI call returns (GC-able) |
| Two painted `BitSet`s (`LabPbrAtlas.java:72-73`) | 2 x 2 MiB = 4 MiB | Build (GC-able with the atlas) |
| JNI `byte[]` copies held as pending atlas vectors (`renderer/crates/native/src/bridge.rs:2587-2615`; `state.rs:4225-4264`) | 2 x 64 MiB = 128 MiB | Retained in session state for the session (used for texture re-creation) |
| RGBA8_UNORM textures t12 `_s`, t13 `_n`, t14 derived emissive (`renderer/crates/rt/src/rtpso.rs:2015-2054, 2073-2151`) | 3 x 64 MiB = 192 MiB | GPU VRAM, replaced on resource reload |
| Upload buffers retained per texture (`rtpso.rs:2029-2054, 1581-1595`) | 3 x 64 MiB = 192 MiB | Retained until next rebuild/session end |
| Transient derived emissive byte vector (`rtpso.rs:2139-2143`) | 64 MiB | One dispatch during upload |
| Block atlas growth 2048 -> 4096 (vanilla log shows 5 mips at 2048, `GARDEN-SPLOTCH-DIAGNOSIS-2026-12-21.md:60-61`; assuming the same mipmap setting gives 6 levels at 4096) | about +64 MiB VRAM (21.3 -> 85.3 MiB at RGBA8 with 5/6 mips) | Minecraft's base atlas lifetime |

In the historical 1.0 layout the LabPBR path cost roughly **512 MiB of persistent native/GPU
memory plus a 64 MiB upload transient** at 4096x4096 on top of the also-grown base atlas,
and about 132 MiB of Java heap transient during build. The 1.1.0 relocated tree avoids the
4096 growth and scales these to the 2048² estimate above. The sidecar textures are
intentionally single-mip
(`TextureDescription::texture_2d` sets `mip_levels: 1`, `renderer/crates/gpu/src/resource.rs:928-941`;
used at `rtpso.rs:2026`), so the shader's footprint-derived LOD always resolves to mip 0;
there is no sidecar mipmapping/minification trilinear filtering.

**Limits/edge failures.** Java accepts atlas dimensions up to 8192
(`LabPbrAtlasLoader.java:137`), but the native setter rejects any non-empty atlas larger
than **64 MiB** (`renderer/crates/native/src/state.rs:4240-4248`). At the 1.1.0 expected
2048² each RGBA8 atlas is 16 MiB, so the compact target fits comfortably (historically
4096x4096x4 was exactly 64 MiB and also fit). A 4096x8192, 8192x8192 or other >64 MiB
atlas (for example from other large packs) is rejected and the per-texel upload warning is
logged while the previous binding/fallback remains. This is not a target-pack blocker, but
it is why extra atlas-defining/growing packs remain a risk.

## 4. What the pack's maps actually do in the renderer

### 4.1 Per-texel path (current 1.1.0 code; the old decode/unshaded rows are superseded)

`SampleLabPbrSidecars` (`renderer/crates/shaders/hlsl/rt_path_trace.hlsl:1034-1122`) and
`ApplyLabPbrTextures` (`:1131-1229`) run after `LoadMaterial` + the base-atlas albedo sample
inside `ResolveHitSurface`. That is used for primary hits, reflection hits, dielectric
transmission exits and secondary bounces. Dynamic proxy cubes take `ResolveProxySurface`
instead and never sample the sidecars. The table below reflects the 1.1.0 shader: porosity,
SSS, AO and height are now consumed conservatively (old 1.0 text calling them unshaded is
historical and superseded by the top update and these rows).

| Map channel | Contract / decode in shader | Effective result | Limits |
|---|---|---|---|
| `_s.R` | `s = saturate(s.r)`, `roughness = clamp((1-s)^2, 0.04, 1)` (`:1056-1058`), then `clamp(texel.roughness, SurfaceParams.y, 1)` (`:1148`) and the porosity nudge (`:1151`) | Per-texel GGX roughness. Default `SurfaceParams.y = 0.02` (`renderer/crates/rt/src/path_trace.rs:94, 511-522`), so the 0.04 clamp is the effective floor. | Interpolated bilinearly from mip 0 only; default preview hides it unless `DX12_PT_FULL_PRIMARY=1`. |
| `_s.G` < 230 | `gByte < 229.5` -> dielectric `f0 = saturate(s.g * 0.08)`, `metalness = 0` (`:1061-1066`) | Per-texel dielectric F0 from `G/255*0.08`. | 8-bit quantised, bilinear; no material-table F0 in block-average fallback. |
| `_s.G` >= 230 | `gByte >= 229.5` -> `metalness = 1`, `f0 = 1` then in apply `f0 = saturate(baseAlbedo)`, `albedo *= 0` (`:1067-1071, 1152-1160`) | Binary per-texel metal; every predefined id 230..255 uses the same **albedo-tinted custom-metal** approximation (F0 = base albedo, no diffuse). | No N/K tables for specific LabPBR metal ids; no continuous metalness between dielectric/metal texels. |
| `_s.B` 0..64 | `result.porosity = saturate(s.b * 255/64); result.sss = 0` (`:1087-1091`) | **Porosity roughness nudge:** `roughness = saturate(roughness + 0.08 * porosity * (1 - roughness))` (`:1151`); exact no-op at porosity=0, never lowers roughness. | Only when `_s` is valid; bilinear mip 0; artistic prior, not photometrically calibrated. |
| `_s.B` 65..255 | `result.sss = saturate((s.b * 255 - 65)/190); result.porosity = 0` (`:1092-1096`) | **SSS sun-direct-diffuse wrap:** `wrap = 0.10 * saturate(sss)`, `ndlDiffuse = saturate((dot(N,L) + wrap)/(1 + wrap))` (`:1860-1864`), used in `AddDirect`/`AddDirectPrimary` sun diffuse (`:1969, 1976, 2008, 2015`); specular keeps plain `saturate(dot(N,L))` (`:1968, 1978, 2007, 2016`). Shadowing gates all sun terms. `sss=0` reproduces the old path. | Diffuse-only, sun-only, bounded wrap; **not energy-preserving** (sphere-average sun diffuse rises by up to 10%); not photometrically calibrated. |
| `_s.A` | Reads t14 derived emissive atlas `.r` when bound (flag bit 2, `:1076-1084`); falls back to sampled `_s.a`; `>= 0.9995` -> 0. Apply: `emission = saturate(baseAlbedo) * texel.emissive * 4.0` (`:1163`). Pack analyzer caps emission at 254 (`tools/pbr_pack/profiles.py:197-199`), so 255/ignore never collides with production data. | Additive primary emission scaled x4 by base albedo; default guided preview adds it after an ACES fit (`Dx12PathTracePass.java:372-378`). | Alpha is emission, not opacity (correct); an emission texel is still an opaque blitted texel. Mip 0 only; first frame only. |
| `_n.RG` | `xy = n.rg*2 - 1`; `z = sqrt(saturate(1 - dot(xy,xy)))` (`:1113-1116`) | Tangent-space normal XY (DirectX Y-down) with reconstructed Z. | Bilinear RG then Z reconstructed (no renormalise of RG before reconstruct; mapping `normalize`d at `:1224-1227`). |
| `_n.B` | `result.ao = saturate(n.b)` (`:1117`) | **Height-gated material AO** (valid `_n` only): `saturate(texel.ao + 0.10 * texel.height * (1.0 - texel.ao))` (`:1139-1141`). It is cavity AO with at most 10% recovery, **not** a global darkening (`ao=1` stays 1 at any height). AO attenuates local block-light diffuse in `AddDirect` (`:1984-1986`) and `AddDirectPrimary` (`:2022`) and the primary **diffuse** indirect lobe only (`indirectDiffuse *= primaryAO` after the loop, `:2689-2693, 2812-2815`). It does not affect direct sun, indirect specular/reflection/transmission, or emission. | No AO when `_n` is invalid/unbound (default 1); not photometrically calibrated. Continuation vertices apply their own AO through `ResolveHitSurface`/`AddDirect`. |
| `_n.A` | `result.height = saturate(n.a)` (`:1118`) | Height is read only as the recovery input to the AO formula above (`:1140`). | **No parallax** and no true height/displacement shading; neutral default height=1. |

**Normal mapping (main's `LabPbrFaceUVTangentBasis`, commit `3fdc0d3`).** The helper
selects the sign-aware `FaceBakery.defaultFaceUV` axes by dominant normal component:
UP `(T=+X,B=+Z)`, DOWN `(+X,-Z)`, SOUTH `(+X,-Y)`, NORTH `(-X,-Y)`, WEST `(+Z,-Y)`,
EAST `(-Z,-Y)`. That fixes green/V on all six default cube faces and red/U on
north/east. For tilted normals it projects the chosen axes into the shading plane with
Gram-Schmidt, normalising `T = normalize(t0 - N*dot(N,t0))` and then `B` against `T`;
on the six axis-aligned faces the projection is a no-op. Then
`mapped = normalize(T*x + B*y + N*z)`; the result is `normalize(lerp(N, mapped, 0.35))`
and is accepted only if `dot(perturbed, N) > 0.05`. The map remains a deliberately
bounded **35% blend** and never flips the surface away from the visible hemisphere;
per-face UV rotation/mirroring on custom models, stairs, grass-top/side rotations and back
faces is still approximated. It is a subtle detail-normal perturbation for path-traced
shading/continuation and RR/path guides, not a full tangent-basis normal map. No true
per-face tangent basis or parallax is carried. The duplicate branch-local helper was
dropped in the merge; main's CPU mirror/tests (`labpbr_default_face_tangent_basis`) cover
all six faces, tilted orthonormality and shader tokens.

**Block-average fallback (`LoadMaterial`, `:1224-1282`).** `BlockMaterialLibrary` averages
the first frame of `_s` per block with up-to-64-strided equal-weight sampling
(`LabPbrSidecar.java:54-84`; `BlockMaterialLibrary.java:535-554`): R -> mean linear
roughness (8-bit code, clamp `[0.04, 0.97]`), G>=230 -> metal fraction (4-bit code), A ->
mean emissive (8-bit), B ignored (`LabPbrSidecar.java:87-104`). Those bits 8..27 of
`MaterialFlags` are read only by `rt_path_trace.hlsl` `LoadMaterial`
(`:1251-1266`). The block-average path has **no dielectric F0 field** (uses existing
specular/glass heuristic: 0.04, raised to 0.055/0.07 at `:1238-1250`), a 4-bit metal
fraction blended into F0 rather than per-texel binary metal, and emission is a spatial mean
(so localized glow is dimmer than the per-texel atlas). When a per-texel `_s` atlas is
bound, `ApplyLabPbrTextures` overwrites roughness/F0/diffuse/emission from the texel, but
when any `_s` atlas is bound every sprite—including sprites missing sidecars—uses the
neutral-fill default rather than the block-average heuristic. The production pack has
both sidecars for all 1322 blocks, so this fallback only covers the brief table-push race
and proxies.

### 4.2 Hybrid and raster modes

Per-texel atlases are **not built or bound** unless `rt_path_trace=1`; `Dx12RtShadowDriver`
never calls `LabPbrAtlasLoader` on any other path
(`Dx12RtShadowDriver.java:965-980, 1770-1777, 1859-1909`). No HLSL file other than `rt_path_trace.hlsl` references
`BlockSpecularAtlas`, `BlockNormalAtlas` or `BlockEmissiveAtlas` (source grep; registers
t12..t14 exist only in the path-trace shader).

* **Raster / legacy hybrid (default `rt_path_trace=0`)**: Minecraft's terrain renderer uses
  the vanilla base textures. Since the pack's base assets are byte-identical to vanilla,
  raster look is unchanged. No `_s`/`_n` effect.
* **`rtx_lights=1`**: `RtxLightCollector` calls `BlockMaterialLibrary.material(state)` for
  block light colour (`RtxLightCollector.java:62, 193-197`). That decodes the base texture
  average (same colour as vanilla) and computes block-average `_s` values, but the
  resulting roughness/metal/emissive flag bits are not consumed by any hybrid shader.
* **`rt_lighting=1`**: `rt_lighting.hlsl` is an **albedo-free** radiance pass: it binds only
  depth, TLAS, light list and light grid
  (`renderer/crates/shaders/hlsl/rt_lighting.hlsl:88-93`) and integrates sun/sky/block lights (`:236-263`). It never reads the material
  table or sidecars. It does cause the table/grid uploads via the Java gate, but that does
  not produce a PBR effect here.
* **`rt_denoise=1` G-buffer (`rt_gbuffer.hlsl`)**: binds the material structured buffers
  (`renderer/crates/shaders/hlsl/rt_gbuffer.hlsl:85-91`), uses the section grid only to
  replace albedo with the per-row block albedo and, under `DX12_RT_COMPOSITE=1`, the
  foliage bit 3 (`:298-353`). Roughness is the fixed constant 0.70 (water 0.05) and F0 is
  derived as `0.04*(1-0.5*roughness)` (`:277, 378-381`). It never reads `_s` high-bit PBR
  values or any sidecar texture; the foliage bit comes from the Java block-key leaves flag
  (`blockKey.contains("leaves")`, gated by `DX12_RT_COMPOSITE=1`;
  `BlockMaterialLibrary.java:315-327`), not from a sidecar. This is what Ray Regeneration
  sees on hybrid frames.
* **NRC** (`tryNrc` / `nrc_gi.hlsl`): hybrid NRC reads depth, colour and camera
  (`Dx12RtShadowDriver.java:3440-3442`); it has no LabPBR material inputs. Only its
  opt-in path-trace bridge, which receives the path-traced primary guide, sees per-texel
  albedo/roughness.
* **`rtx_reflections`, `rtx_sky`, hand denoisers, sun-cone mask**: no material/sidecar
  sampling (no references to the LabPBR buffers/atlases).

In short: a hybrid/raster-only user gets **no visible or shading effect from `_s`/`_n` at
all**; the sidecars only matter once `rt_path_trace=1` drives the DXR path tracer.

## 5. Install and launch guidance (copy-ready for the user guide)

### 5.1 Pack install (updated to 1.1.0)

1. Build/obtain the pack at `dist/RedstonePBR-1.1.0.zip` (identity/path constants:
   `tools/pbr_pack/profiles.py:36-54`; the historical 1.0 audit used the 1.0.0 name).
2. Copy it into the instance's `resourcepacks` directory (Prism:
   `<instance>/minecraft/resourcepacks/RedstonePBR-1.1.0.zip`), or drop it there from the
   in-game Resource Packs screen.
3. Select **Redstone PBR** in Options -> Resource Packs and apply. A typical list is
   `vanilla` first and the file pack above it; the relocated layout works in any order.
   With the game closed, the corresponding line in
   `<instance>/minecraft/options.txt` is:
   ```
   resourcePacks:["vanilla","file/RedstonePBR-1.1.0.zip"]
   ```
   Do not add it to `incompatibleResourcePacks`. The pack is `pack_format` 104,
   `min_format`/`max_format` `[104,0]`; a loose folder is not the distributed form. Only
   this pack's zip is needed: all 11,786 vanilla assets (including the vanilla atlas
   definition) are present byte-identically, and the generated maps live under
   `textures/labpbr/block/`. `pack.mcmeta` is plain `{pack}` metadata.
4. Restarting after changing the pack/config remains the conservative path. In 1.1.0 the
   block-average table is reload-aware/retryable (Section 2.2 update), but no live reload
   has been verified; eager enable before launch avoids fallback first frames.

### 5.2 Config keys (`<instance>/minecraft/config/redstonerender.properties`)

Change inside the file with the game closed (the file is loaded once,
`Dx12Config.java:47, 1128-1137`), then launch:

```properties
# Required for the built-in DXR path tracer and the per-texel LabPBR atlases
rt_shadows=1
rt_path_trace=1

# Keep/choose as needed; none of these enables per-texel maps on its own
rt_denoise=1          # default 1; Ray Regeneration uses the path guides
rt_hand_denoise=1     # default 1
rt_nrc=1              # default 1; path-trace NRC bridge
amd_fg=1              # default 1; unrelated to LabPBR
rtx_lights=1          # optional: local block lights for the path tracer; 0 is fine
rt_lighting=0         # not needed; hybrid radiance mode is skipped on a successful path-trace frame
```

There is no extra LabPBR "enable" key. Do not set `rt_shadows=0`; with it the driver
returns before any LabPBR setup. Do not run an external shader pack simultaneously (the
built-in RT driver stands down, `Dx12RtShadowDriver.java:876-889`).

### 5.3 To actually see the material response (environment, not config keys)

For a launch from Prism, set the environment variable on the instance/JVM before starting:

* `DX12_PT_FULL_PRIMARY=1` - opt-in full path-primary preview (the path tracer's own
  diffuse+specular reconstruction with per-texel LabPBR shading). Auto exposure and the
  full-primary denoise are on by default for this mode; it is heavier than the default
  guided carrier and still experimental (see `docs/STATUS.md:417-433`).
* Or `DX12_PT_GUIDED_MODULATION=1` - experimental carrier modulation on raw path signals
  (smoother/ghost-prone; disabled by default; do not present as the recommended path).
* Leave the defaults alone for the plain experience: `rt_path_trace=1` without either
  variable shows vanilla raster textures plus additive emissive glow only.

Optional diagnostics (not needed to use the pack): launch with
`DX12_PT_LABPBR_DEBUG=rgb|alpha|metal` and `DX12_PT_EMISSION_DEBUG=1` to route the exact
shading-sidecar sample into the raw emission debug view; the diag log then also contains
the line `[rt-path-trace] LabPBR raw _s sample probe active: env=DX12_PT_LABPBR_DEBUG ...`
(`renderer/crates/native/src/state.rs:4497-4519`).

### 5.4 Evidence lines that prove the production pack was consumed (updated to 1.1.0)

Expected **on the first successful path-traced frame with the relocated 1.1.0 pack** on a
clean 26.4 instance (other packs/sprites can change counts/sizes; the `<...>` fields are
session/content-dependent and have not been observed with the final production zip in a
live client; they are code-derived expectations unless marked as main's relocated-candidate
runtime evidence above):

In `logs/latest.log` (Java `System.err`; lines are emitted once per atlas/resource-manager
identity or once per session):

```text
[rt-shadow] path-trace LabPBR sidecar atlases: sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=<n> _s.alpha255=0 uvOriginPadded=<n> uvOriginPadMax=<n>px uvPadExtruded=<n> (<ms> ms)
[rt-shadow] path-trace block atlas SRV bound: 2048x2048 mips=<n> format=RGBA8_UNORM handle=0x<hex>
[rt-materials] table: java=<rows> native=<rows> (<ms> ms) pbrSmooth=<n> pbrMetal=<n> pbrEmissive=<n> optical[water=<n> flowing=<n> glass=<n> stained=<n> ice=<n> leavesCutout=<n> opaque=<n> unknown=<n>] | textures=<block-tree entries> labpbr_n=<n> labpbr_s=<n> decoded_fail=<n> base_blocks=1322
```

(With `DX12_RT_COMPOSITE=1`, `glassRows=<n> foliageRows=<n>` is inserted between
`pbrEmissive=<n>` and `optical[...]`; `BlockMaterialLibrary.java:375-389`.)

How to read them (`LabPbrAtlasLoader.java:81-91, 1898`; `Dx12RtShadowDriver.java:1828-1838`;
`BlockMaterialLibrary.java:386-409, 460-468`):

* `labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3` is the expected proof that every block
  sprite resolved and blitted both relocated sidecar types and that both texture bound bits
  are set. `sprites=1332` is the expected vanilla-size atlas: 1,331 enumerated vanilla
  block/entity sprites plus the missing-sprite placeholder; the 2,644 sidecars live under
  `textures/labpbr/block/` and are never stitched. The loader still reads them from disk via
  the resource manager (relocated preferred, legacy fallback). Check the `1322` pair.
* `size=2048x2048` is the expected vanilla-size atlas (no growth). If it shows `4096x4096`
  with no other packs adding sprites, look for a stale co-located/legacy pack; this pack
  keeps all generated maps in `textures/labpbr/block/`. Other packs can legitimately change
  sprite counts and atlas dimensions.
* Padding counters (`uvOriginPadded`, `uvOriginPadMax`, `uvPadExtruded`) and `<ms>` are
  placeholders for this final zip: main's relocated-candidate runtime observed
  `uvOriginPadded=1332 uvOriginPadMax=16px uvPadExtruded=5517312`, but those are not a
  measurement of the rebuilt 1.1.0 archive. The historical 4096² synthetic values (e.g.
  `uvPadExtruded=6117376` / ~2050–2165 ms) must not be copied as 1.1.0 expectations.
  `_s.emissiveTexels` varies with the pack's emission pixels and includes replicated padding
  texels, so it is not a coverage count. `_s.alpha255=0` is expected for this builder
  (emission capped at 254).
* `textures=3966` in the material summary counts the unique scanned entries: 1,322 base
  PNGs plus 2,644 relocated sidecars, and 1.1.0 appends `base_blocks=1322`.
  `BlockMaterialLibrary.ensureScanned()` scans `textures/labpbr/block/` as well as
  `textures/block/` and merges them with relocated-over-legacy precedence, so both the
  block-average scanner and `LabPbrAtlasLoader` see the relocated maps. The expected
  CPU-derived line for this pack is `textures=3966 labpbr_n=1322 labpbr_s=1322
  decoded_fail=0 base_blocks=1322`; no live scan was run. The
  `[dx12-materials] block textures: ...` variant is additionally printed only when
  `rtx_lights=1` drives `RtxLightCollector.logSummaryOnce`.
* The 1.1.0 table lifecycle is reload-aware/retryable (see the top update and
  [`docs/PBR-LIFECYCLE-LOG-FIXES.md`](../../docs/PBR-LIFECYCLE-LOG-FIXES.md)). Early frames
  can still use block-average defaults until the table upload line appears. Rows vary with
  how many block ids resolve.

In the native diagnostic sink `dll-diag.log` (workspace chosen by `$DX12_WORKSPACE`, else
the directory containing `dx12_mc.dll`, else process CWD;
`renderer/crates/diag/src/workspace.rs:6-10, 46-54`):

```text
[rt-materials] table uploaded: entries=<rows> labpbr_n=1322 labpbr_s=1322 glass=<n>
[rt-materials] section grids: <sections> (node=<node>)
[rt-path-trace] LabPBR _s atlas uploaded: 2048x2048 alpha0=<n> emissive(1..254)=<n> sentinel255=0 (LabPBR A = emissive; 255 = ignored)
[rt-path-trace] LabPBR emissive atlas uploaded: 2048x2048 RGBA8_UNORM t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, 16777216 bytes)
[dx12-native] path-trace LabPBR sidecar atlases bound: generation=<n> size=2048x2048 specular=bound normal=bound emissive=bound (t12/t13/t14, RGBA8_UNORM uploaded once; block-average fallback when absent)
[dx12-native] LabPBR emissive atlas checked: t14 bound=true (separate RGBA8_UNORM atlas, R=G=B=_s alpha, A=255; shader reads .r; falls back to _s alpha when absent)
```

These are emitted by the Java driver/loader, `scene.rs`, `state.rs`, and `rtpso.rs` (line
numbers shifted in 1.1.0; see the top update for the code locations). Two reading notes:

* The `16777216 bytes` in the 2048² t14 upload line is no longer a stale constant. 1.1.0
  computes it from actual width × height × 4 in checked `u64` arithmetic
  (`labpbr_rgba8_atlas_bytes`: 2048² → 16,777,216; 4096² → 67,108,864). Trust the
  displayed dimensions, computed byte count and `bound=true` line.
* If `rt_path_trace=1` is launched but the lines above are absent, check in order: no
  shader pack active, `rt_shadows=1`, `rt_path_trace=1` actually saved in
  `config/redstonerender.properties`, the native `dx12_mc.dll` for this build loaded, and
  the Java log for `path-trace LabPBR sidecar atlas unavailable` or
  `path-trace block atlas unavailable`.

## 6. Historical 1.0 tests and evidence run by this unit (2026-12-21)

> **Historical 1.0 run.** The test counts and artifact identity below are from the original
> 1.0 audit. Current merged-main 1.1.0 evidence is in the top update: independent verifier
> 28/28 PASS, 215 Java tests/36 suites, 230+2 Rust lib/integration tests, 48 shader tests,
> DXC 328,152-byte DXIL, 110 PBR Python tests + 17 synthetic tool tests. No live client/GPU.

Environment: Windows, Python 3.12 + Pillow; Java 25 was supplied by
`C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2`
as the Gradle toolchain and Prism's
`C:\Users\ShibbityShwab\AppData\Roaming\PrismLauncher\java\temurin25\jdk-25.0.5.1+2-jre`
as the Gradle runtime, with `GRADLE_USER_HOME` set to
`C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12\.gradle`.
Rust/Cargo 1.100; DXC present in the Windows Kits; the main repo's `renderer/target` was
used as `CARGO_TARGET_DIR` for the offline Rust tests. Scratch logs are under
`temp/pbr-renderer/` (not committed).

### Java (Gradle offline, no daemon)

Targeted PBR contract tests:

```powershell
java-mod\gradlew.bat test --offline --no-daemon --console=plain `
  "-Porg.gradle.java.installations.paths=C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2" `
  --tests 'com.xgdt.dx12.dx12.LabPbrAtlasTest' `
  --tests 'com.xgdt.dx12.dx12.LabPbrAtlasLoaderTest' `
  --tests 'com.xgdt.dx12.dx12.LabPbrSidecarTest' `
  --tests 'com.xgdt.dx12.dx12.BlockMaterialLibraryTest'
```

Result: **BUILD SUCCESSFUL**, exit 0. JUnit XML: `BlockMaterialLibraryTest` 1,
`LabPbrAtlasLoaderTest` 5, `LabPbrAtlasTest` 13, `LabPbrSidecarTest` 13 = **32 tests, 0
failures/errors/skipped**.

Full Java CPU suite (`java-mod\gradlew.bat test --offline --no-daemon --console=plain`):
**BUILD SUCCESSFUL**, exit 0; 27 suites, **167 tests, 0 failures, 0 errors, 0 skipped**.

### Rust (offline)

```powershell
# cwd = renderer
# CARGO_TARGET_DIR = C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12\renderer\target
cargo test -p redstone-rt --lib --offline labpbr          # 6 passed; 0 failed; 218 filtered out
cargo test -p redstone-rt --lib --offline _pinned         # 13 passed; 0 failed; 211 filtered out
cargo test -p redstone-rt --lib --offline                 # 223 passed; 0 failed; 1 ignored
cargo test -p redstone-shaders --offline                  # 27 + 12 + 8 + 1 doctest passed; 0 failed
cargo test -p redstone-native --lib --offline labpbr      # 0 matched (110 filtered)
```

`labpbr` filter covers the decode mirror, emissive-atlas derivation and raw-probe pins;
`_pinned` covers the hit-attribute SRV/root-constant, descriptor, guide, optical-class and
emission source contracts. A native filtered run selected
`state::tests::the_gbuffer_and_hand_export_paths_record_the_compute_passes`, which is
`#[ignore = "GPU lease required ..."]` and therefore reported `0 passed; 0 failed; 1
ignored` — it is **not** counted as passed and no GPU test was run. (`redstone-native` has
no test with `labpbr` in its name.)

### Jar inspection (this unit, CPU)

Script `temp/pbr-renderer/analyze_jar.py` over the 26.4 Fabric client jar
`.../minecraft-client-deobf-26.4.jar`:

* 1322 top-level `assets/minecraft/textures/block/*.png`; sum of base pixel counts
  **551,936**; total base PNG bytes 349,173.
* Dimension histogram: 1222 x 16x16, 45 x 32x32, 17 x 16x64, 9 x 16x48, 7 x 16x512,
  4 x 16x128, 3 x 16x80, 3 x 16x160, 3 x 16x320, 2 x 16x304, 2 x 16x256, 1 x 32x1024, plus
  small remaining sizes.
* **54** animated vertical strips under the loader rule
  (`h > w && h % w == 0 && h > 3w/2`), max strip 32x1024.
* `assets/minecraft/atlases/blocks.json` sources: `minecraft:directory` `block/` ->
  `prefix block/`, `minecraft:directory` `entity/conduit/`, single
  `entity/bell/bell_body`, single `entity/enchantment/enchanting_table_book`.
* No top-level block name ends `_s` or `_n`, and no base name collides with another base's
  `_s`/`_n` sidecar path.

### Prior runtime evidence (repo docs, NOT re-run by this unit, NOT the production zip)

An identically shaped synthetic pack (all 1322 base block textures with all 2644 sidecars,
including animation strips) was run earlier in this repo. Quoting the repo docs:

* Round 15 (`docs/FLEET-WAVE-2026-12-20.md:793-799`): Java
  `[rt-shadow] path-trace LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=4096x4096 (2049 ms)`; native t12/t13 `specular=bound
  normal=bound`; material summary `textures=3966 labpbr_n=1322 ...`.
* Round 31 (`docs/FLEET-WAVE-2026-12-20.md:1267-1272`): `... flags=3 size=4096x4096
  _s.emissiveTexels=3610624 _s.alpha255=0 uvOriginPadded=3976 uvOriginPadMax=16px
  uvPadExtruded=6117376 (2164 ms)`; alpha probe wall mean 79.11/255 max 99.
* Rounds 24-26 notes (`renderer/docs/P-020c-LABPBR.md:271-369, 441-532`): UV-basis fix
  (`uvOriginPadded=3976`, `uvOriginPadMax=16px`) and extrusion; the doc's own status says
  these probes were run by the lead, not by the documented CPU-only unit.
* Realistic synthetic subset (117 base textures + 234 sidecars in the pack, vanilla supplies
  the other base sprites): `docs/STATUS.md:439-446` logs `sprites=1566 labpbr_s=117
  labpbr_n=117 decodeFail=0 flags=3 size=4096x2048 ... uvPadExtruded=584704` — shows the
  loader also handles a sparser pack (it matches only the sidecars present).
* The repo explicitly records that the default guided preview was changed to passthrough
  after ghosting (`docs/STATUS.md:553-564`) and that a realistic *production* LabPBR pack
  had not been run at the time of the final snapshot
  (`docs/FINAL-SNAPSHOT-2026-12-21.md:100-103`). No production-pack runtime evidence exists in this worktree.

No client launch, deploy, `options.txt` edit, world-save access, or GPU probe was performed
by this unit.

## 7. Residual risks / open items (current 1.1.0 update)

1. **Final 1.1.0 production pack not runtime-tested.** The relocated layout and
   `LabPbrAtlasLoader` preference were runtime-validated on main with a relocated calibrated
   candidate (`5ae536f`; `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
   size=2048x2048`, Cavern/Vista capture/MAE evidence in
   [`docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`](../../docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md)).
   That candidate is not this rebuilt final archive. The first run of the final zip should
   capture the evidence lines in Section 5.4 and an A/B image; no GPU/client run of it exists.
2. **Most PBR response is hidden by the default preview.** `rt_path_trace=1` alone shows the
   raster carrier plus additive emission; roughness/metal/F0/normal and the new
   AO/SSS/porosity contributions are computed in path signals/guides but only visibly
   replace the image under the opt-in `DX12_PT_FULL_PRIMARY=1` (experimental, heavier/
   noisier) or the experimental guided modulation. Do not promise a full PBR visual
   transformation from the config key alone.
3. **Memory/time are estimates, not measurements.** At the expected 2048² atlas the
   calculated cost is ~128 MiB persistent (32 JNI + 48 GPU textures + 48 retained upload
   buffers) + ~16 MiB upload transient + ~33 MiB GC-able Java build arrays, with no
   base-atlas 4096 growth. No 1.1.0 runtime timing/memory/FPS measurement exists; the old
   ~2.05–2.16 s 4096² synthetic timing is historical only and does not apply.
4. **Shading channels are approximations.** Porosity only nudges roughness
   (`0.08·porosity·(1−roughness)`). Height-gated AO (`saturate(ao+0.10·height·(1−ao))`) is
   restricted to local block-light diffuse and the primary diffuse indirect lobe; `ao=1`
   is neutral. SSS adds only a `0.10·sss` sun-direct-diffuse wrap; it is not
   energy-preserving (sphere-average sun diffuse rises up to 10%) and not photometrically
   calibrated. There is no parallax or true height shading; height only feeds AO recovery.
5. **Normal mapping is a bounded detail perturbation using main's helper.** Commit `3fdc0d3`
   supplies `LabPbrFaceUVTangentBasis` with the six sign-correct default cube T/B axes and
   Gram-Schmidt projection for tilted normals (35% `lerp`, hemisphere guard `dot > 0.05`).
   Rotated/mirrored custom UVs are still approximated, and no true per-face tangent basis is
   carried. The duplicate branch-local tangent implementation was dropped during the merge.
6. **Metal model.** Every LabPBR metal id >= 230 uses F0 = albedo/no-diffuse; predefined
   metal N/K tables are not evaluated and the dielectric/metal switch is binary per texel
   with bilinear RG filtering. Block-average fallback carries only a 4-bit metal fraction
   and no exact dielectric F0, and reads emission as a spatial mean. The analyzer's copper/
   rail masks are artistic heuristics (emission excluded from copper metal; steel-only rail
   mask), not measured BRDF.
7. **Sidecars are static mip-0 maps.** No mip chain is uploaded for t12/t13/t14, so the
   footprint LOD clamps to 0 (possible distant shimmering/aliasing). The 54 animated
   vertical-strip textures use sidecar frame 0 forever while the base texture animates. In
   1.1.0 relocated sidecars under `textures/labpbr/block/` are never block sprites, but they
   remain static in the sidecar atlases.
8. **Lifecycle is fixed but not live-verified.** 1.1.0 makes the block-average table
   reload-aware/retryable: `ResourceManager` identity changes invalidate and requeue,
   single daemon worker `dx12-block-materials`, generation/worker guards, and a bounded
   5 s retry cooldown after a Java-visible failure. Residual: `dx12RtxMaterialsSet` is Java
   `void`, so native-side rejection logged by Rust is unobservable to Java; an empty scan
   is treated as success; early frames can use fallback defaults; no live reload was run.
   Enable the pack before launch and restart after changes as the safe path.
9. **Atlas-size cap mismatch.** Java accepts <=8192 dimensions but native rejects atlases
   >64 MiB. At the expected 2048² each RGBA8 atlas is 16 MiB, so the relocated target fits
   comfortably; adding other packs that grow an atlas above 4096x4096 (or >64 MiB) can still
   make sidecar upload fail (with an `[dx12-native] ... upload failed; block-average
   material fallback kept` warning). Sidecar relocation removes the old atlas-growth cause;
   the current layout has no special ordering constraint.
10. **Log counters.** `BlockMaterialLibrary.textures=3966` counts unique scanned entries
    (1,322 base PNGs + 2,644 relocated sidecars) and appends `base_blocks=1322`.
    `ensureScanned()` now merges `textures/labpbr/block/` with `textures/block/` and prefers
    relocated copies on duplicate keys, so the block-average counters are expected to report
    `labpbr_n=1322 labpbr_s=1322 decoded_fail=0` for this relocated pack as well as the
    per-texel loader. This is covered by CPU merge tests only, not a live reload.
    `_s.emissiveTexels` includes padding. The t14 byte field is computed from actual
    dimensions (`labpbr_rgba8_atlas_bytes`); the old stale 16777216-at-4096² log constant is
    fixed.
11. **AI labels remain artistic priors.** 81 lead-reviewed overrides corrected known
    semantic errors; `low_confidence=56`, `suspicious=0` remain. No spectroscopy or
    measured BRDF exists; some low-confidence class-fit choices were deliberately left
    (azalea sides/top, furnace/observer faces, ancient_debris_top, destroy-stage overlays).

For the original 1.0 audit, no shipped defaults, config flags, production source or tests
were modified by that unit. The 1.1.0 update above records the subsequent renderer, Java
test and log changes; no shipped defaults or config flags were changed by them either.

## 8. Historical 1.0 production pack Java consumption test (2026-12-21)

> **Historical 1.0 evidence.** The artifact, hash and numbers in this section are the
> original 1.0 production-pack consumption proof. For 1.1.0,
> `ProductionPackConsumptionTest` (5 tests) reads the relocated sidecars from
> `dist/RedstonePBR-1.1.0.zip` (8,202,794 bytes, SHA-256
> `a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1`) and passes in the
> 215-test/36-suite full Java run; see the top update. No live client/GPU was run then or
> now.

Status: **production pack consumed by the real Java helpers on CPU; still no GPU/client run.**
After the initial audit above, the production pack landed at `dist/RedstonePBR-1.0.0.zip`.
The archive was subsequently rebuilt with the reviewed luminous-family assignments; the
final artifact is 8,165,166 bytes, SHA-256
`7d3f56e2dc5a4b68461af368cda296bea3ed270a534c990070209143baac7b26`.
Added `java-mod/src/test/java/com/xgdt/dx12/dx12/ProductionPackConsumptionTest.java` (5 JUnit
Jupiter tests; no assumption or skip guard, so a missing or wrong artifact fails).

`ProductionPackConsumptionTest` locates `dist/RedstonePBR-1.0.0.zip` by walking up from the
Gradle working directory (`Path.of("").toAbsolutePath()` / `user.dir`; no machine path in the
test), asserts byte size + SHA-256, opens that zip and reads its production PNG entries through
the renderer's helpers. It proves:

* `LabPbrAtlasLoader.decodePng` decodes production `_s`/`_n` PNGs for stone, iron_block,
  gold_block, copper_block, oxidized_copper, glowstone, lantern, water_still and oak_leaves; all
  match their base dimensions (including full 16x512 water_still and 16x48 lantern strips) and
  preserve RGBA bytes (glowstone emission alpha 96..235 in 8 distinct values, e.g. 206 at
  (0,0); stone `_n` height alpha 233/129; water frame 1 differs from frame 0).
* `LabPbrAtlas.blitSpecular`/`blitNormal` copy all nine decoded first frames byte-exact into
  tiles of a 64x64 `LabPbrAtlas` (same call shape as the loader). Alpha/emission survives:
  276 emissive texels in the atlas (256 glowstone + 20 from lantern frame 0), 0 alpha-255
  sentinels, glowstone alpha 206/106 readable back and stone `_n` alpha 129 intact. Unpainted
  tiles stay neutral; animated strips paint only their first 16x16 frame.
* `LabPbrSidecar.average` reproduces the production measured `{roughness, metalness, emissive}`
  values (delta <= 1e-5): stone `{0.81837, 0, 0}`, iron_block `{0.27841, 1, 0}`, gold_block
  `{0.21931, 1, 0}`, copper_block `{0.31842, 1, 0}`, oxidized_copper `{0.83854, 0, 0}`,
  glowstone `{0.60379, 0, 0.56146}`, lantern `{0.38865, 0, 0.06146}`, water_still
  `{0.04259, 0, 0}`, oak_leaves `{0.57870, 0, 0}`. For the differing 3-frame lantern strip the
  first-frame average differs from an all-frames mean by >5e-4, so first-frame sampling is
  observable.
* Decode helpers on the production texels: iron_block/gold_block/copper_block use metal ids
  230/231/234 (metal, dielectric F0 0); oxidized_copper G=128 is dielectric patina with high
  roughness (~0.8135 at R=25, average 0.83854) and no emission; glowstone has alpha 96..235 on
  all 256 texels, lantern only 20/256 emitting first-frame texels (236 dark, peak alpha 229 at
  `(2,5)`); water_still R 199..204 decodes to roughness 0.04000..0.04823 (average 0.04259), G=64
  to F0 ~0.02008 and B=103 to SSS 0.2; oak_leaves's 84 base-alpha-0 cutout texels have `_s`
  `(128,128,0,0)` and `_n` `(128,128,255,0)` - dielectric, non-metal, A=0 (no emission), flat
  normal RG=128,128, AO=255, height=0 - while its 172 opaque texels are dielectric leaves with
  SSS B=170.

Exact targeted run (from the worktree root; same JDK-25 toolchain/runtime and offline cache as
Section 6):

```powershell
$env:GRADLE_USER_HOME = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12\.gradle'
$env:JAVA_HOME = 'C:\Users\ShibbityShwab\AppData\Roaming\PrismLauncher\java\temurin25\jdk-25.0.5.1+2-jre'
java-mod\gradlew.bat -p java-mod test --offline --no-daemon --console=plain `
  "-Porg.gradle.java.installations.paths=C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2" `
  --tests 'com.xgdt.dx12.dx12.ProductionPackConsumptionTest'
```

Result: **BUILD SUCCESSFUL**, exit 0; `ProductionPackConsumptionTest` **5 tests, 0 failures,
0 errors, 0 skipped**. A combined offline run adding the existing `LabPbrAtlasTest`,
`LabPbrAtlasLoaderTest`, `LabPbrSidecarTest` and `BlockMaterialLibraryTest` filters was also
**BUILD SUCCESSFUL**, exit 0: **37 tests, 0 failures, 0 errors, 0 skipped**
(5 + 13 + 5 + 13 + 1). The test's JUnit `system-out` records the production zip it located under
the worktree `dist/` and asserted its final byte size and SHA-256 above. Initial measurement
scratch is in `temp/pbr-renderer/` (`production_pack_measure.py`,
`production_pack_measure.txt`); the lead's final rerun against the rebuilt artifact is
`temp/pbr-fix/java-pbr-tests.log` (5/5 tests, 37 combined, 0 failures/errors/skipped).

Residual limits: this is a CPU Java-helper consumption proof only. It does not run Minecraft,
ResourceManager/atlas stitching, the material-table scan, shader sampling, upload, GPU or
client, and produces no visual/fps evidence. Section 7 item 1 (first real production-pack
runtime run) remains open, as do the prior static findings and limits above (which describe
the initial audit before the production zip existed).

## 9. Historical 1.0 post-audit resolution — sign-aware default-cube tangent frame

An independent adversarial review (`docs/PBR-PACK-REVIEW.md` F1) compared the original
`abs(N)` box frame against `FaceBakery.defaultFaceUV` bytecode for an unrotated full cube.
Only UP matched; green/V was inverted on 5/6 faces and red/U on 2/6. The analyzer/pack were
correct (LabPBR DirectX Y-down), so the renderer consumer was fixed rather than changing the
pack normals:

> **Historical branch-local fix, superseded by main in PR integration.** This section records
> the 1.0-era fix and its test names. Main independently landed commit `3fdc0d3` with
> `LabPbrFaceUVTangentBasis` (six sign-correct axes plus Gram-Schmidt projection for tilted
> normals) and its own CPU mirror/tests. The merge kept main's newer helper/test and dropped
> this branch's duplicate implementation. Use the top update for current behavior.

* `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:1116-1180` selects the sign-aware T/B
  axis table for axis-aligned faces (`|N| > 0.999` on Y, Z or X) and keeps the old dominant
  axis box fallback only for non-axis faces.
* `renderer/crates/rt/src/path_trace.rs:2467` adds the CPU mirror
  `labpbr_default_face_tangent_frame`; test
  `path_trace::tests::labpbr_default_cube_tangent_frame_matches_face_bakery_uv_axes` pins
  all six faces, orthogonality and shader tokens.
* Evidence (CPU/DXC compile only): the new Rust test passes; `redstone-rt --lib` and
  `redstone-shaders` suites pass with the rebuilt shader; see final test log. No GPU or
  client run was performed, and a rebuilt native DLL has not been deployed to the live
  instance. The new DLL must be built/deployed before a live check can exercise this fix.
