# RedstonePBR 1.1 — second adversarial review (Unit C)

Audit window: **2026-12-21 23:44–23:58 +07 (16:44–16:58 UTC)**, worktree
`.agents/worktrees/dsh-95668fda-c3de` of the mc-redstone-dx12 repository, base commit
`a4fe2414c272079fe0239b2e797c3289983e3348` plus the uncommitted 1.1 work that landed during the audit
(see snapshot hashes below).

This review is read-only apart from this file and `temp/pbr-adv2/**`. I did not edit the pack, cache,
receipt, analyzer, profiles, tests, contract, guide or renderer. I did not touch the Minecraft client,
Prism instances, `options.txt`, saves, GPU or deploy. No subagent was spawned and no generation API was
called. The authorized Google API was used only for two batched **text-only** second-opinion audits
(`gemini-3.1-pro-preview`); the key was read through `tools.pbr_pack.ai_materials.resolve_api_key()` and
sent only as the `x-goog-api-key` header to `generativelanguage.googleapis.com`; it was never printed or
written to any log or file.

## Scope and method

Read at the current state: `docs/PBR-PACK-CONTRACT.md` (1.1 text),
`tools/pbr_pack/{profiles,analyzer,pack,ai_materials,preview}.py`,
`resourcepack/ai/{material_proposals,generation_receipt}.json`,
`docs/PBR-RESOURCE-PACK.md`, `docs/PBR-PACK-REVIEW.md`, `renderer/docs/PBR-PACK-RENDERER-AUDIT.md`,
`docs/PBR-LIFECYCLE-LOG-FIXES.md`, `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`,
`renderer/crates/rt/src/path_trace.rs`, `java-mod/.../{LabPbrAtlasLoader,LabPbrSidecar,BlockMaterialLibrary}.java`,
`scripts/verify_redstone_pbr_pack.py`, the PBR test files, and the freshly built
`dist/RedstonePBR-1.1.0.zip` / manifest.

Measured, not assumed:

* Decoded all **1,322** vanilla `assets/minecraft/textures/block/*.png` entries from the pinned 26.4
  client jar and ran the real `analyzer.analyze_texture` on every one with its committed profile
  (`temp/pbr-adv2/analyze_all.py` → `texture_stats.json`): opaque/bright/colour statistics plus the
  actual `_s`/`_n` bytes, emission, metal, AO and height.
* Replicated the analyzer's emission-mask expressions from `analyzer.py` to attribute every emissive
  texel to the absolute / frame-relative / cyan-pale / red-neutral/LA fallback branch
  (`emission_attribution.py` → `emission_attribution.json`). No repository code was modified.
* Reconstructed the shader's actual 1.1 AO multiplier over all opaque texels
  (`ao_probe.py` → `ao_probe.json`) and inspected the HLSL at its current hash.
* Decompiled the 26.4 Minecraft classes that decide atlas-source ordering and filter semantics with
  `javap -p -c` (`temp/pbr-adv2/javap_*.txt`), then simulated the real stack/source order against
  the real jar and the real 1.1.0 zip (`atlas_order_probe.py`).
* Independent semantic opinions: `gemini-3.1-pro-preview` on 77 curated suspect textures with their
  measured stats (`second_opinion_targeted.json`) and a name-only audit of all 1,322 assignments
  (`second_opinion_broad.json`). These are advisory; every claim below is also backed by local pixels,
  bytecode or file content.
* Re-ran the 1.1.0 verifier, independent verifier, Python test suites, deterministic rebuilds and a
  redacted secret scan. Logs are under `temp/pbr-adv2/`.

### Snapshot (audited values)

| Input | Bytes | SHA-256 (prefix) | mtime UTC |
|---|---:|---|---|
| `dist/RedstonePBR-1.1.0.zip` | 8,165,215 | `e0dbce67fb14e84d3fb7ba0d250069136940822a06c7e9b42408ff61d56ea7c2` | 16:48:02 |
| `dist/RedstonePBR-1.1.0.manifest.json` | 2,353,051 | `90f7dd8bec8552dacb6fea954f328050a5822a0b2f209925ae7e18a2d0f763c6` | 16:48:02 |
| `resourcepack/ai/material_proposals.json` | 177,215 | `79323a93a5125f7b15c2cef36b89e398775128718f2ec772cdee7cfb9d595d52` | 10:14:23 |
| `resourcepack/ai/generation_receipt.json` | 23,132 | `6c3fcb73ede3110778805deaeec93d22e074d0868898d888abeb4060d8dec16a` | 10:14:23 |
| `tools/pbr_pack/profiles.py` (1.1) | 23,334 | `aa1f8576b0008ba828048687153cbafe4909b42fd02addb24e85f4eb5f402cfc` | 16:43:49 |
| `tools/pbr_pack/analyzer.py` | 22,606 | `dbcaa01136a346e749b1fd37d68cb892b01cf5138d98a4d257952fe8766309b9` | 09:59:56 |
| `tools/pbr_pack/pack.py` (1.1) | 59,563 | `af7d3ddbb94c8e8e56319cca2442fbc1d2e5be64d05573564816520a8564995f` | 16:48:30 |
| `scripts/verify_redstone_pbr_pack.py` (1.1) | 115,338 | `2c09c77fb6b922b4e0d6538584fee16de9e03a97424a29ac93d25baac5d70866` | 16:48:34 |
| `renderer/crates/shaders/hlsl/rt_path_trace.hlsl` (1.1) | 147,418 | `b5e8491ef013ff8118a449eaea36533ef8d2e2e435aefc490b19734eff6bbe88` | 16:46:21 |
| `docs/PBR-PACK-CONTRACT.md` (1.1) | 13,279 | `a32b3525f913b458797a603c460429dedae9c2bbac052e8d2f0e6c4d5b34d611` | 16:43:58 |
| `docs/PBR-RESOURCE-PACK.md` (**still 1.0.0 text**) | 35,529 | `9bbc8fa54a1fa522508d0564cd20ea3babdd39c4370451e3a2da8436ee9f2f7e` | 10:19:05 |
| `renderer/docs/PBR-PACK-RENDERER-AUDIT.md` (1.0 text) | 52,025 | `ef03eec4b859d0be7a805c3827845e46fefe14e3cfa135a4572f422534a248f6` | 10:18:05 |
| 26.4 client jar | 40,341,056 | `289f65f595dfa278e514d9fdba8425d3f47f98149f2d5a4005aec469c06470df` | — |

Hashes of all inputs at the start and end of the audit are in
`temp/pbr-adv2/file_hashes_at_start.txt` and `temp/pbr-adv2/file_hashes_at_end.txt`.
The guide was not updated for 1.1 while this review ran; see M9.

## Verdict

**Packaging is intact; the 1.1 atlas filter does not do what 1.1 claims, and several concrete
material/emission defects remain in the cache/analyzer/shading design.**

No critical defect was found in vanilla-byte preservation, LabPBR encoding, cutout/animation handling,
manifest/hash consistency, deterministic rebuild, or secret handling. The 1.1.0 artifact passes the
built-in verifier, the independent verifier (28/28) and 96 Python tests, and rebuilds byte-identically
at 1 worker and 8 workers.

However:

1. **High — the 1.1 atlas filter is a no-op when the pack is above vanilla.** Minecraft 26.4 evaluates
   the highest-priority pack's atlas definition first. The pack's `blocks.json` contains only the
   filter, so it runs before vanilla's `directory(block/)` source and removes nothing: all 2,644
   sidecars are enumerated again, the blocks atlas still grows to 4096²/3976, and the manifest/guide/
   contract/verifier's "excludes block sidecars from sprite atlas" claim is false. (The regex itself is
   correct: it matches exactly the 2,644 generated sidecar sprite ids and zero base sprites.)
2. **High (design) — the new AO term systematically darkens all sidecar-present surfaces.** It
   combines `_n.B` cavity AO (mean 0.947 of 1) with `lerp(0.90, 1.0, _n.A height)` (mean height 0.438),
   producing a mean material-AO multiplier of **0.895** across 423,327 opaque texels (97.4% below
   0.995; 62.5% below 0.95), including water (0.918), glass (0.946), iron (0.912), gold (0.932),
   stone_rough (0.862), masonry (0.840). It is also multiplied into primary **indirect specular** and
   water/glass transmission (`throughput`), not diffuse only. The contract's "low spots darken up to
   10%" describes only one component and not the measured result.
3. **Medium — emission-mask leaks / misses** on `vault_top_ejecting{,_ominous}` (emission on dim
   non-luminous ring pixels, up to 25% of the surface), pale `*_candle_lit` variants (95% of the candle
   body emits vs 19% for dark candles), and `glow_lichen` (only 6/105 opaque texels emit, although the
   taxonomy assigns it to `emitter_bright`).
4. **Medium — copper lit bulbs classify their warm glowing core as copper metal.** For
   `weathered_copper_bulb_lit{,_powered}` and `oxidized_copper_bulb_lit{,_powered}` the copper oxide
   mask labels 108–112/256 texels (42–44%) metal id 234; **all** of those metal texels are emissive —
   the unlit equivalents have 0–4 metal texels. The emission makes the patina look like metal.
5. **Medium — metal mislabels remain:** 9 `metal_iron` textures are visibly wood/cobblestone/stone yet
   100% opaque metal (piston parts, brewing stand parts, stonecutter side/bottom); the 8 `rail`
   textures mark wood ties/red accents as iron (49–63% of opaque texels are warm/saturated, 37–51%
   steel-like grey).
6. **Medium — porosity is silently discarded on 175 textures in 5 profiles** because SSS wins the
   B-channel encoding: `fabric` 135, `wax_slime` 26, `grass` 9, `snow` 3, `porous` 2. The profile named
   `porous` (sponge, wet_sponge) encodes SSS=0.15 and **not** porosity=0.65, so the 1.1 porosity nudge
   never reaches sponges.
7. **Medium — taxonomy descriptions still contradict the reviewed cache** (`redstone`, `crystal`,
   `sculk`, `emitter_bright`, `lava`, `rail`, overlapping families). An independent model reading only
   those descriptions reproduced the exact classes the lead had to override (inert redstone blocks,
   dust, lamp, torch_off; sculk inactive tendril). The specific copper-lantern example in the task is
   already fixed in `profiles.py` (`metal_copper` says lit fixtures use `metal_copper_lit`).
8. **Medium — guide/audit overclaims / staleness:** `docs/PBR-RESOURCE-PACK.md` still describes 1.0.0
   (old hash/bytes/counts, "only additions", B/AO "unshaded", 3976 sprites, old preview hash);
   `PBR-PACK-RENDERER-AUDIT.md` still says AO/height/porosity/SSS unshaded and 3976 sprites; the
   contract lines on atlas ordering are wrong; the manifest policy string and verifier PASS line claim
   sidecar exclusion without testing it.

Priority order for fixes: **H1 (atlas filter) → H2 (AO) → M3/M1/M2 (emission/metal analyzer masks) →
M4/M5/M8 (cache/taxonomy) → M6/M7 (glow_lichen, porosity/SSS) → M9/Low/docs**.

## Findings

**No Critical findings.** Priorities below: High → Medium → Low.

### High

#### H1 — The additive atlas filter is evaluated before vanilla's directory source and removes nothing

**Where:** `tools/pbr_pack/profiles.py:67-90` (comment + `atlas_filter_bytes()`),
`docs/PBR-PACK-CONTRACT.md:12-16,142-145,153`, `tools/pbr_pack/pack.py:630-635` (overlay replaces
vanilla `blocks.json` in the zip), `pack.py:84` (manifest policy string),
`scripts/verify_redstone_pbr_pack.py:1114-1149` (`atlas.filter` check), and
`dist/RedstonePBR-1.1.0.zip!assets/minecraft/atlases/blocks.json` (103 bytes, filter source only).

**What 1.1 does:** the pack's `blocks.json` is exactly

```json
{"sources":[{"type":"minecraft:filter","pattern":{"namespace":"minecraft","path":"^block/.*_[sn]$"}}]}
```

The pack's `pack.mcmeta` has no `filter` section (`pack_mcmeta_bytes()` emits only `pack`); vanilla's
`blocks.json` is still in the stack (the pack supplies its own definition at the same path; it does
not hide vanilla's lower-priority definition).

**Bytecode evidence (all from the 26.4 jar, saved under `temp/pbr-adv2/javap_*.txt`):**

* `net.minecraft.client.renderer.texture.atlas.SpriteSourceList.load(ResourceManager, Identifier)`
  gets `resourceManager.getResourceStack(atlases/blocks.json)`, iterates the returned `List<Resource>`
  in order and appends each `FILE_CODEC` `sources` list to one flat list
  (`javap_SpriteSourceList.txt:180-188`). `SpriteSourceList.list` then runs `sources.forEach(run)`
  (`list()` bytecode lines 18-29).
* `MultiPackResourceManager` pushes packs in the order received from
  `Minecraft.reloadResourcePacks → PackRepository.openAllSelected()` (the `options.txt` order
  `["vanilla","file/RedstonePBR-1.1.0.zip"]`; PBR last → pushed last). `PackRepository.openAllSelected`
  streams `this.selected` in list order (`javap_PackRepository.txt:295-330`); `Minecraft` passes that
  list straight to `ReloadableResourceManager.createReload` → `new MultiPackResourceManager(...)`.
* `FallbackResourceManager.getResourceStack` loops `fallbacks` from `size()-1` **down to 0**
  (`javap_FallbackResourceManager.txt`, method bytecode 19-34), exactly like `getResource` (which
  returns the first hit at the highest index = highest-priority pack). So the stack is returned
  **highest priority first**, i.e. PBR's filter comes first, then vanilla's four sources.
* `SourceFilter.run` calls `Output.removeAll(predicate)`. `SpriteSourceList$1.removeAll`
  (`javap_SpriteSourceList_1.txt:34-75`) only iterates the current `entrySet()` and removes entries
  already in the map. There is no deferred/tombstone set.

**Executed order as shipped:** `[PBR filter, vanilla directory(block/), vanilla directory(entity/conduit/),
vanilla single(bell_body), vanilla single(enchanting_table_book)]`. The filter sees an empty map,
removes 0; vanilla `directory(block/)` then enumerates all 1,322 base PNGs **and all 2,644 generated
`_s`/`_n` PNGs**. The 4096²/3976-sprite atlas is unchanged.

**Local probe (`temp/pbr-adv2/atlas_order_probe.py`, log `atlas_order_probe.log`):**

```text
vanilla sources: ['minecraft:directory:block/', 'minecraft:directory:entity/conduit/',
                  'minecraft:single:minecraft:entity/bell/bell_body',
                  'minecraft:single:minecraft:entity/enchantment/enchanting_table_book']
pack overlay sources: [{'type': 'minecraft:filter', 'pattern': {'namespace': 'minecraft', 'path': '^block/.*_[sn]$'}}]
AS SHIPPED (pack above vanilla; options.txt pack last): sprites_after_sources=3975, filter_removed=0
IF vanilla ran first then overlay: sprites_after_sources=1331, filter_removed=2644
catalogue=3975 regex_matches=2644 remove_if_run_last_would_remove=2644
base sprites matching: []
matched == generated sidecar sprite ids: True generated: 2644
```

(3,975 = 1,331 vanilla blocks-atlas sprites + 2,644 sidecars. The old runtime line counts 3,976
including the missing sprite; the delta does not change the conclusion.)

**Regex coverage itself is clean — None found.** `^block/.*_[sn]$` matches exactly the 2,644
generated sprite ids (`block/<name>_s`, `block/<name>_n`) and 0 of the 1,331 vanilla blocks-atlas
sprites; no base block PNG name ends `_s`/`_n`; the only other jar PNGs ending that way are
`particle/sga_s.png` and `particle/sga_n.png`, which live in the `particles` atlas and are untouched.
So this is purely an ordering/config defect.

**Fix directions (not applied by this review; needs a 26.4 check when implemented):**

1. Have the pack hide the lower-priority vanilla `blocks.json` via `pack.mcmeta`'s documented `filter`
   section (`"filter": {"block": [{"namespace":"minecraft","path":"atlases/blocks.json"}]}`;
   `ResourceFilterSection` codec = `filter.block: List<IdentifierPattern>`; `MultiPackResourceManager`
   calls `getPackFilterSection`/`pushFilterOnly` for lower packs), and make the pack's `blocks.json`
   contain the full vanilla source list **followed by** the filter. Because `getResourceStack` then
   returns only our definition, evaluating `[directory(block/), directory(entity/conduit/),
   single(bell), single(enchanting_table_book), filter]` removes exactly the 2,644 sidecars. Copying
   vanilla's sources *without* hiding vanilla's own `blocks.json` leaves a second vanilla definition
   that re-adds sidecars after our filter; copying only vanilla sources followed by the filter in the
   overlay is also not enough. This option couples the pack to 26.4's source list.
2. Alternatively, keep the one-source filter only if the PBR pack is placed at genuinely lowest
   priority (below vanilla) — not achievable/expected via the documented "move above vanilla" UI
   instructions — or find another hook that runs after the directory source. If no such hook exists,
   revert the 1.1 claim rather than shipping a no-op.
3. Until fixed: change the contract/policy/guide/audit claims back to the real 3976/4096² behaviour;
   do not describe the pack as compact. The verifier's `atlas.filter` PASS (bytes/structure only) must
   not be worded as proof of sidecar exclusion.

Severity **High**: the headline 1.1 objective (atlas/memory reduction) is not met and multiple
artifacts state it is; there is no vanilla-byte or visual corruption.

#### H2 — New AO formula double-counts height and darkens every texture's indirect energy

**Where:** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:1137-1139` (AO), `:2689` (primary
throughput), `:1981-1985` / `:2017-2021` (local diffuse), `:1149` (porosity nudge), contract
`docs/PBR-PACK-CONTRACT.md:179-189`.

```hlsl
extras.ao = texel.validNormal ? saturate(texel.ao * lerp(0.90, 1.0, texel.height)) : 1.0;  // 1137-1139
float3 throughput = float3(primaryExtras.ao, primaryExtras.ao, primaryExtras.ao);          // 2689
```

**Measured inputs from the actual pack (`temp/pbr-adv2/ao_probe.py`, `ao_probe.json`):**
opaque texels = 423,327 across 1,322 textures; `_n.B` AO-only mean = **0.9473**; `_n.A` height mean =
**0.4379**; combined shader multiplier mean = **0.8953**; fraction below 0.995 = **97.36%**, below
0.95 = **62.53%**.

| profile (textures) | `_n.B` mean | height mean | combined mean | min |
|---|---:|---:|---:|---:|
| masonry (28) | 0.8833 | 0.467 | **0.8398** | 0.459 |
| wood_bark (37) | 0.8984 | 0.472 | 0.8538 | 0.494 |
| soil (21) | 0.9092 | 0.438 | 0.8604 | 0.529 |
| stone_rough (54) | 0.9090 | 0.459 | 0.8622 | 0.515 |
| wood_planks (139) | 0.934 | 0.538 | 0.8926 | 0.589 |
| metal_copper (48) | 0.9459 | 0.547 | 0.9048 | 0.692 |
| metal_iron (30) | 0.9616 | 0.478 | 0.9125 | 0.738 |
| metal_gold (4) | 0.9714 | 0.583 | 0.9321 | 0.752 |
| glass (35) | 0.9964 | 0.495 | 0.9461 | 0.826 |
| water (3) | 0.9953 | 0.223 | **0.9180** | 0.868 |
| lava (2) | 0.9637 | 0.272 | 0.8941 | 0.738 |
| emitter_bright (12) | 0.949 | 0.357 | 0.8893 | 0.642 |

(Per-profile table values are from `ao_probe.log`; individual texture examples are in `ao_probe.json`.)

**Semantic problems:**

1. `_n.A` height is a **per-frame normalized proxy** (0..1, from a luminance-based height field;
   `analyzer.py:249-302`). It is not a cavity depth: the darkest/lowest texel of *every* texture is 0
   and the brightest is 1. `lerp(.90,1,height)` therefore charges a second AO-like penalty for being
   dark/low in absolute terms, on top of `_n.B`, which already encodes cavity depth relative to the
   local mean (`analyzer.py:293-300`). A completely flat uniform texture gets `height=128` →
   factor 0.95. Water loses 8.2% (its `_n.B` AO is already 0.995, so essentially all of its loss is
   the height term); lava 10.6%; ice 9.6%; glass 5.4%; iron 8.75%. This is not "low spots darken up
   to 10%": it is an average **−10.5%** on all indirect/local diffuse, with a wide tail.
2. `throughput` initialized at line 2689 multiplies **all** primary indirect paths by AO — diffuse,
   **specular**, environment/sky and the water/glass dielectric transmission/reflection helper — even
   though AO is a diffuse-visibility approximation. Mirrored metals (`metal_iron`, `metal_gold`),
   glass (`glass`) and water (`water`) all get their indirect/specular energy dimmed by this factor
   (e.g. iron 0.912, gold 0.932, glass 0.946, water 0.918). Local block-light diffuse is multiplied
   by AO at 1984/2020, direct sun is not, so indirect sun/sky is treated inconsistently with direct
   sun.
3. The contract itself (`:187-189`) describes only the 0.90–1.0 height term as "material AO" and
   claims "up to 10%"; the implementation's `extras.ao` also includes the earlier `_n.B` term
   (avg 0.947). The guide/contract language should be corrected regardless.

**Suggested direction:** keep `_n.B` as cavity AO; drop `lerp(.90,1.0,height)` from `extras.ao` (or
replace it with a local relative-cavity measure, not absolute per-frame height). Apply AO only to
diffuse indirect (and local diffuse); do not multiply the specular/transmission primary throughput by
AO (water/glass/metal should stay energy-neutral), or gate it to dielectric diffuse only. Add a CPU
mirror test over the real production sidecars asserting the distribution/mean stays in a declared
bound. Re-derive the contract bound. No GPU/client performance claim was made or measured.

Severity **High (design-level)**: systematic brightness/energy shift on every block with sidecars and
physically wrong AO on specular/transmission; it only manifests when the opt-in shading paths are
enabled, and no live render was run.

### Medium

#### M1 — `vault_top_ejecting` and `vault_top_ejecting_ominous` emit on dim, non-luminous texture pixels

Current: `emitter_glow` (bright, strength 0.90). Suggested: `generic_decor` (non-emissive) unless a
real bright core is present; the underlying mask rule also needs tightening.

| name | opaque | emissive texels | max alpha | meanV(emitting) | maxV | pixels >0.75 | pixels emitting with V<0.40 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `vault_top_ejecting` | 256 | 45 (17.6%) | 209 | 0.476 | 0.60 | 0 | 0 |
| `vault_top_ejecting_ominous` | 256 | 64 (25.0%) | 135 | 0.411 | 0.44 | 0 | 31 |
| `vault_top` (same top, non-ejecting) | 256 | 0 | 0 | — | 0.60 | 0 | 0 |
| `vault_top_ominous` | 256 | 0 | 0 | — | 0.44 | 0 | 0 |

**Evidence:** `temp/pbr-adv2/sheet_vault.png` shows both ejecting tops are dark blue-grey rings with
no bright/hot region; the emission map lights scattered ring-edge pixels (and in the ominous case has
`maxV=0.44`, i.e. the entire texture is dim). `emission_attribution.json` shows both are
**relative-only**: `emit_abs=0`, `emit_rel=45/64`, `pixels_rel_only=45/64`, mean value of relative-only
pixels 0.476 / 0.411. The frame-relative branch of the `bright` mask
(`analyzer.py:349-370`) normalizes brightness to the frame's own min/max and then applies only
`smoothstep(0.28,0.55,value)` — so any dim texture whose brightest third reaches ~0.44–0.6 gets
"emission". The comment at `analyzer.py:349-354` justifies relative brightness partly with "a vault
ejecting face whose highlights top out at V~0.6", but the pictures show no luminous area there.

**Fix direction:** require a stronger absolute floor for relative-only emission (e.g. require
`value >= 0.7` unless the frame has a saturated warm/cyan core of the relevant kind), or special-case
these two names to a non-emissive profile and add a regression assertion. This is the clearest
remaining case of the relative/pale fallback lighting non-luminous pixels.

#### M2 — Pale lit candles emit over their entire wax body

Current profile `emitter_glow` is right; the `bright` mask is wrong for thin bright fixtures.

| texture | opaque | emissive (opaque) | fraction | max alpha | meanV |
|---|---:|---:|---:|---:|---:|
| `candle_lit` | 21 | 20 | 95% | 229 | 0.92 |
| `white_candle_lit` | 21 | 20 | 95% | 228 | 0.88 |
| `pink_candle_lit` | 21 | 20 | 95% | 227 | 0.86 |
| `light_blue_candle_lit` | 21 | 20 | 95% | 227 | 0.80 |
| `yellow_candle_lit` | 21 | 20 | 95% | 228 | 0.85 |
| `orange_candle_lit` | 21 | 20 | 95% | 225 | 0.89 |
| `lime_candle_lit` | 21 | 13 | 62% | 222 | 0.72 |
| `red_candle_lit` / `blue_candle_lit` / `magenta_candle_lit` | 21 | 10 | 48% | 217–219 | 0.70–0.72 |
| `brown_candle_lit` / `cyan_candle_lit` / `purple_candle_lit` / `light_gray_candle_lit` | 21 | 6 | 29% | 203–227 | 0.58–0.63 |
| `black_candle_lit` / `green_candle_lit` / `gray_candle_lit` | 21 | 4 | 19% | 209–222 | 0.34–0.52 |

**Evidence:** `temp/pbr-adv2/sheet_candles.png` shows the emission pane lighting the whole vertical
wax column for the six pale candles, while dark candles emit only the flame/wick tip. The cause is the
absolute term `_smoothstep(0.70, 0.96, value)` in `bright_mask` (`analyzer.py:367-370`): a pale wax
pixel has V ≥ 0.70 and is indistinguishable from the flame by brightness alone. This is inconsistent
across colour variants of the same model and adds sustained emission to non-luminous wax.
**Fix direction:** add a dedicated localized/flame mask (e.g. require strong warm chroma/high
relative contrast or a spatial top-core rule) for lit candles, or remove their absolute brightness
contribution; at minimum document it and pin per-colour coverage tests.

#### M3 — Lit copper bulbs: the warm glowing core is labelled copper metal (id 234)

**Where:** `tools/pbr_pack/analyzer.py:149-165` (`_copper_metal_mask` is colour-only),
`:310-313` (applies mask to the copper profile), `:378-392` (emission mask), `profiles.py:319-326`
(`metal_copper_lit`).

`emission_attribution`/`copper_overlap.txt` from the real analyzer (opaque texels of 256):

| texture | metal texels | emissive texels | emissive ∩ metal | metal not emissive | emissive not metal |
|---|---:|---:|---:|---:|---:|
| `weathered_copper_bulb_lit` | 108 (42.2%) | 136 | **108** | 0 | 28 |
| `weathered_copper_bulb_lit_powered` | 112 (43.8%) | 137 | **109** | 3 | 28 |
| `oxidized_copper_bulb_lit` | 108 (42.2%) | 138 | **108** | 0 | 30 |
| `oxidized_copper_bulb_lit_powered` | 112 (43.8%) | 139 | **109** | 3 | 30 |
| unlit `weathered_copper_bulb` / `oxidized_copper_bulb` | 0 | 0 | — | — | — |
| unlit `..._powered` variants | 4 (1.6%) | 0 | — | — | — |
| `exposed_copper_bulb_lit` | 165 | 157 | 129 | 36 | 28 |
| `copper_bulb_lit` | 220 | 197 | 161 | 59 | 36 |
| `copper_lantern` | 258 | 102 | 66 | 192 | 36 |
| `exposed_copper_lantern` | 198 | 90 | 54 | 144 | 36 |

**Evidence:** unlit weathered/oxidized copper is pure patina (0 metal); lighting the bulb raises its
metal fraction to 42–44%, and in the weathered/oxidized lit variants **every** metal texel (108/108)
is an emitting texel. The yellowish/orange hot core passes the `red >= green*1.12`, `red >= blue*1.30`,
`saturation >= .35`, `brightest >= .35` test of `_copper_metal_mask`. `sheet_copper_bulbs.png` shows
the emission map on the four bright core quadrants — the same region that becomes metal. Exposed lit
bulbs and unoxidized lit bulbs also have large emissive∩metal overlap, but there part of the housing is
legitimately copper metal; weathered/oxidized are unambiguous.
**Fix direction:** subtract the emissive core from the copper metal mask for the `*_lit*` textures
(e.g. require not-strongly-warm/white-hot or exclude pixels above a luminance threshold, or pass the
emission mask into the metal decision for this profile); re-measure metal fractions so
`weathered/oxidized_*_lit*` do not jump from 0% to 42–44%. Keep the patina dielectric.

#### M4 — Nine `metal_iron` textures are wood/cobblestone/stone but 100% opaque metal

All have `metal_fraction_opaque = 1.000` and `G=230` on every opaque texel; visible art (albedo) is
not iron. Evidence: `temp/pbr-adv2/sheet_metal_suspects.png`, `metal_audit.txt`,
`metal_texture_composition.txt`; the independent model flagged all nine as mislabels (`0.95–1.00`).

| texture | current | mean RGB (opaque) | what the texture is | suggested |
|---|---|---|---|---|
| `piston_top` | metal_iron | 0.601, 0.500, 0.334 | oak planks with iron band (sat 0.47) | `wood_planks` |
| `piston_top_sticky` | metal_iron | 0.481, 0.586, 0.359 | slime-covered wooden piston face | `wax_slime` (or wood_planks) |
| `piston_side` | metal_iron | 0.431, 0.411, 0.379 | cobblestone + wood cap + iron band | `stone_rough` |
| `piston_bottom` | metal_iron | 0.381, 0.379, 0.379 | cobblestone | `stone_rough` |
| `piston_inner` | metal_iron | 0.382, 0.381, 0.381 | stone/wood inner plate with ring | `stone_rough` or `wood_planks` |
| `brewing_stand` | metal_iron | 0.479, 0.396, 0.317 | cobble base + blaze rod + bottles (130/256 opaque) | `generic_decor` |
| `brewing_stand_base` | metal_iron | 0.457, 0.415, 0.415 | cobblestone/stone base | `stone_rough` |
| `stonecutter_side` | metal_iron | 0.418, 0.354, 0.306 | wooden/stone base + saw blade (144/256 opaque) | `stone_smooth` or `wood_planks` |
| `stonecutter_bottom` | metal_iron | 0.463, 0.462, 0.463 | stone slab | `stone_smooth` |

`stonecutter_saw` (246/768 opaque, grey 0.872) is correctly `metal_iron` and should stay. Also note
`piston_top*` all-metal forces the slime/wood to lose diffuse and reflect like iron in the full-primary
path; the same applies to the other eight.
**Fix direction:** update the cache for these nine names (and add a review-helper rule/regression);
the names are not listed under `metal_iron` in the taxonomy, so the classifier simply over-generalised
"piston"/"machine" as metal.

#### M5 — `rail` profile marks wooden ties and coloured accents as iron metal

All 8 `rail` textures are 100% opaque-metal (`G=230`) by profile construction
(`profiles.py:451-457`, `metal="iron"`, `metal_mask="opaque"`), yet the texture is a mix of grey steel
rails and brown wooden ties / red accents:

| texture | opaque | steel-like grey* | warm/saturated* |
|---|---:|---:|---:|
| `rail` | 144 | 64 (44%) | 80 (56%) |
| `rail_corner` | 108 | 46 (43%) | 62 (57%) |
| `powered_rail` | 172 | 64 (37%) | 108 (63%) |
| `powered_rail_on` | 172 | 64 (37%) | 108 (63%) |
| `activator_rail` | 156 | 64 (41%) | 92 (59%) |
| `activator_rail_on` | 156 | 64 (41%) | 92 (59%) |
| `detector_rail` | 156 | 80 (51%) | 76 (49%) |
| `detector_rail_on` | 156 | 76 (49%) | 80 (51%) |

(*steel-like = opaque pixel with saturation < 0.18 and V > 0.30; warm/saturated = saturation ≥ 0.18.
`temp/pbr-adv2/rail_color_composition.txt`.) `sheet_metal_suspects.png` shows brown sleepers under
grey rails and red/gold accents on `*_on` variants. Assigning 100% iron makes wood ties conductive and
gives `powered_rail_on` no emission at all (non-emissive is correct for rails, but its warm accents are
also metal instead of dielectric).
**Fix direction:** give `rail` a colour/threshold metal mask like copper (only neutral grey bright
pixels = iron; wood, red/gold and transparent cutouts stay dielectric/neutral) or make rail a mixed
dielectric base with metal ridge texels; update the taxonomy description ("Opaque pixels are iron
metal") accordingly. At minimum do not claim rails are physically correct in the guide.

#### M6 — `glow_lichen` is assigned `emitter_glow` but emits on only 6/105 opaque texels

Current `emitter_glow` (bright, 0.90) → suggested `emitter_bright` (all, like glowstone), consistent
with the taxonomy's own `emitter_bright` description which lists "glow lichen blocks"
(`profiles.py:383-386`). Measured: 105 opaque texels; `emissive_opaque_texels=6` (5.7%); `maxA=216`;
`maxV=0.69`, `frac_bright_075=0`; absolute mask contributes 0; relative mask contributes all 6
(`emission_attribution.json`: `emit_rel=6, emit_abs=0, pixels_rel_only=6`, mean V of those 0.686).
`sheet_glow.png` shows the albedo is pale grey-green lichen covering almost the entire plane, yet only
six isolated pixels emit. In-game glow lichen renders through its full lichen surface (light level 7).
The independent model labels this a mislabel `emitter_glow → emitter_bright` (confidence 0.95).
**Fix direction:** assign `glow_lichen` to `emitter_bright` (or add an `all`-over-opaque emission
mode), so the opaque lichen pixels emit uniformly with luminance variation rather than six specks.

#### M7 — Porosity declared by five profiles is never encoded; `porous` (sponge) gets SSS instead

`material_blue(porosity, sss)` (`profiles.py:154-166`) gives SSS precedence whenever `sss > 0`.
Five profiles declare **both** positive porosity and SSS (`profiles.py:256-262` grass, `:290-295`
fabric, `:363-368` snow, `:424-430` wax_slime, `:458-463` porous); every one of their textures encodes
`B = 65 + round(sss*190)` and porosity 0 at decode:

| profile | declared porosity | declared sss | encoded B (all textures) | decoded by shader | textures |
|---|---:|---:|---:|---|---:|
| `fabric` | 0.40 | 0.25 | 113 | sss=0.253, porosity=0 | 135 |
| `wax_slime` | 0.10 | 0.50 | 160 | sss=0.500, porosity=0 | 26 |
| `grass` | 0.25 | 0.35 | 131 | sss=0.347, porosity=0 | 9 |
| `snow` | 0.30 | 0.30 | 122 | sss=0.300, porosity=0 | 3 |
| `porous` | 0.65 | 0.15 | 93 | **sss=0.147, porosity=0** | 2 (`sponge`, `wet_sponge`) |

Total: **175 textures / 5 profiles** whose declared porosity is dead. Consequence for 1.1: the new
`roughness + 0.08*porosity*(1-roughness)` nudge (`rt_path_trace.hlsl:1149`) never fires for the
profile named `porous` (sponges stay at roughness 0.95), and sponges instead receive the sun-diffuse
SSS wrap (`wrap = 0.20*0.147 = 0.029`) — physically backwards for an opaque sponge. The same channel
cannot carry both values; the profile declarations currently imply both.
**Fix direction:** make the choice explicit per profile: set `porous` `sss=0.0` (keep porosity 0.65);
either drop the unreachable porosity values from grass/fabric/snow/wax_slime or add a per-texture /
second-channel scheme. Document in the taxonomy that SSS overrides porosity, and update any guide text
that describes these as porous.

#### M8 — Taxonomy descriptions still contradict the reviewed cache (regeneration hazard)

The cache is frozen, so these do not change today's pack bytes, but the model prompt is built from
these descriptions: re-running the classifier would reintroduce exactly the classes the lead had to
override. Evidence: `profiles.py` text versus `material_proposals.json`; the independent name-only
audit (`second_opinion_broad.json`) reproduced these from the descriptions alone.

* **`redstone` description (`profiles.py:431-438`)** still lists "redstone dust/dust lines, redstone
  torches, repeaters/comparators, target blocks, redstone lamp base, powered/activator rails' red
  accents ..., observer/hopper redstone faces ... Red or bright red pixels emit". The reviewed cache
  instead has `redstone_dust_dot/line0/line1/overlay=generic_decor`, `redstone_torch_off=generic_decor`,
  `target_side/top=fabric`, `redstone_lamp=stone_smooth`, `comparator/repeater=stone_smooth`, rails
  `rail`, `redstone_block=stone_rough`, and only `redstone_torch`, `comparator_on`, `repeater_on`,
  `observer_back_on` as `redstone`. The independent model flagged `redstone_dust_dot`, `line0`, `line1`,
  `overlay`, `redstone_torch_off`, `redstone_lamp`, `redstone_block` as high-confidence mislabels
  *solely because the description says so* — the same wrong picks the receipt's overrides list
  (`generation_receipt.json` lead_review). This is the largest regeneration hazard.
* **`crystal` (`:337-340`)** still says "amethyst block/clusters/buds", "budding amethyst"; the final
  cache puts clusters/buds on `crystal_lit` (`:344-349`), which owns them in the cache. The overlap
  invites regression.
* **`sculk` (`:411-416`)** says "sculk_sensor and tendrils"; `sculk_sensor_tendril_inactive` is
  non-emissive `plant_flesh` in the cache. The independent model flagged that exact name
  (`plant_flesh → sculk`).
* **`emitter_bright` (`:382-386`)** lists "glow lichen blocks" (cache: `emitter_glow`; see M6),
  "luminous resin" (cache: `resin_block=wax_slime`), and "magma_block" (no such texture; the actual
  `magma` is `emitter_glow`).
* **`lava` (`:376-380`)** includes "magma-like incandescent fluid faces"; `magma` is `emitter_glow`
  in the cache. **`emitter_glow` (`:388-396`)** includes "copper lit cores" (`metal_copper_lit` is the
  actual lit copper profile) and "cakes with lit candles" (no `candle_cake` texture exists in the
  1,322-name set).
* **`rail` (`:451-456`)** names `golden_rail`, which is not a 26.4 block texture (the jar/cache have
  only the 8 names in M5).
* **Overlaps flagged by the independent model:** `hay_bale` under both `fabric` (`:291-295`) and
  `plant_flesh` (`:418-423`); "wart blocks" under both `foliage` (`:263-269`) and `plant_flesh`;
  lily pads under `foliage` and "lily-like pads" under `plant_flesh`; `powder_snow` under
  `stone_granular` (`:229-233`) and `snow` (`:363-368`).
* **Fixed already — None found:** the prompt's example (copper lanterns non-emissive) is corrected at
  HEAD: `metal_copper` (`:311-315`) says "Unlit copper family" and "Lit copper fixtures (copper
  lanterns, lit copper bulbs) use metal_copper_lit instead", and `metal_copper_lit` (`:319-326`) matches
  the cache (12 textures: 4 lanterns + 8 lit bulbs). `crystal_lit` also exists and is used (4).

#### M9 — Documentation, manifest policy and verifier overclaim/stale claims (1.0 text still shipped in tree)

At snapshot time (hashes above; other units may be updating concurrently):

* **`docs/PBR-RESOURCE-PACK.md` still describes RedstonePBR 1.0.0**: title/:3-6, artifact hash/bytes
  :23-31 (1.0.0 8,165,166 / `7d3f56e2…`), "only additions are the 2,644 sidecars…" :106-110 (now false:
  the zip replaces vanilla `assets/minecraft/atlases/blocks.json`; 11,785/11,786 assets byte-identical,
  4,010 PNGs identical), §4 channel table :224-228 says `_s.B` Unshaded / AO "decoded but not applied" /
  height "not sampled or shaded" (contradicts 1.1 shader), §6.4 :353-355 / :372-375 and §9 :487-497
  quote 3,976 sprites / 4,096² growth as current, preview hash :54-56 is the old board (current
  `resourcepack/branding/preview.png` is **400,337 bytes**, SHA-256
  `21ececc5519c2463e1b2cc0d29ef7c9a6f3a361bbe5890a8d7be8097f6cb6664`, not 401,305 / `0c7a35ed…`).
  The guide's evidence table §8 is all 1.0 numbers/tests (86 vs current 96 tests).
* **`docs/PBR-PACK-CONTRACT.md:12-16,142-145,153`** state the wrong stack order ("vanilla first then
  this overlay"), call it "appended to the vanilla atlas sources", and set the policy value
  `"additive; excludes block sidecars from sprite atlas"`.
* **`renderer/docs/PBR-PACK-RENDERER-AUDIT.md:33-40`** still says the 2,644 sidecars become sprites,
  the atlas grows to 4096²/3976, and "Porosity, SSS, AO and height are decoded-but-unshaded (or not
  sampled at all)"; `:554-558` still lists the vanilla sources as current. Those were true for 1.0,
  not for the 1.1 shader/zip.
* **`tools/pbr_pack/pack.py:84`** emits `"atlas_filter": "additive; excludes block sidecars from
  sprite atlas"` in the manifest of the shipped zip; **`scripts/verify_redstone_pbr_pack.py:1141-1149`**
  PASS line says the same; neither tests stack ordering.
* The new doc `docs/PBR-LIFECYCLE-LOG-FIXES.md` (unit D) documents that the `textures=3966` counter,
  the stale 16777216 byte t14 log and the one-shot table push are fixed; the guide's §6.4/§9 still
  describes the old values and old lifecycle as current. Update after the 1.1 doc pass lands.

**Test blind spots (also seen in M9/H1):**

* 96 Python tests pass (`test_pbr_pack.py`, `test_pbr_ai_materials.py`,
  `test_verify_redstone_pbr_pack.py`), but the new atlas tests only assert the 103-byte overlay equals
  `atlas_filter_bytes()`, its JSON shape and the regex against five synthetic strings
  (`scripts/tests/test_pbr_pack.py:907-929,1305-1393`; `test_verify...` `test_wrong_atlas_filter...`).
  None exercises `SpriteSourceList` ordering / priority or checks `pack.mcmeta` for a filter section,
  so 28/28 verifier PASS and all 96 tests are green with the filter being a no-op.
* `semantics.emission` only checks "declared emissive profiles have some nonzero emission" and
  "non-emissive profiles are zero" — it passes the vault-top noise (nonzero) and the weak glow lichen
  (6 texels) and cannot detect over-emission on pale candles.
* `ai_materials.review_assignments` on the final 1,322 entries returns `low_confidence=56,
  suspicious=0` (log `review_helper11.log`); it flags none of M1–M6/M3 (vault tops, candles, lit
  bulbs, piston/brewing/stonecutter/rail metal, glow lichen). The second-opinion model was the only
  automated check that caught the nine `metal_iron` cases plus glow lichen.
* No GPU/live-client test exists for the 1.1 AO/porosity/SSS shader path (contract says so). All
  numbers in H2 are CPU/static from actual sidecar bytes and HLSL, not a rendered image.

### Low

#### L1 — Individual profile misfits found by pixel/visual + second opinion (class-fit, not analyzer corruption)

| texture(s) | current | evidence | suggested |
|---|---|---|---|
| `enchanting_table_bottom` | `wood_planks` | dark purple/black obsidian-like albedo (mean RGB 0.059/0.042/0.096); `sheet_semantic_broad.png`; second opinion 1.00 | `obsidian` |
| `enchanting_table_side` | `generic_decor` | obsidian texture with red cloth/cyan corners | `obsidian` or keep generic |
| `grindstone_pivot` | `stone_smooth` | brown wood grain (mean RGB 0.287/0.180/0.083, 60/256 opaque); second opinion 1.00 | `wood_planks` |
| `kelp`, `kelp_plant` | `plant_flesh` | thin cutout plant strips (967/5120 and 1990/5120 opaque); second opinion | `foliage` |
| `pumpkin_stem` | `plant_flesh` | 35/256 opaque thin stem, while siblings `attached_pumpkin_stem`, `melon_stem`, `attached_melon_stem` are `foliage` | `foliage` |
| `cake_bottom`, `cake_inner`, `cake_side`, `cake_top` | `plant_flesh` | cake/frosting, no plant tissue; second opinion suggested `porous` (debatable) | food/decor class or `generic_decor`; add a `food` profile if desired |
| `bone_block_side`, `bone_block_top` | `plant_flesh` | white bone mineral (mean RGB 0.900/0.886/0.815) | `stone_smooth`/`generic_decor` |
| `turtle_egg*`, `sniffer_egg_very_cracked_{south,top,west}` | `plant_flesh` | eggs; also other sniffer faces are `generic_decor` (inconsistent same-block faces) | `generic_decor` consistently |
| `frogspawn` | `foliage` | translucent egg mass, not a plant | `generic_decor`/new class |
| `azalea_side` / `azalea_top` | `soil` / `grass` | leafy green albedo (mean RGB 0.369/0.463/0.178 and 0.399/0.489/0.187) | `foliage` (optional) |
| `furnace_front/side/top`, `observer_front/side/top` | `stone_smooth` / `generic_decor` | cobblestone-like grey; model suggested `stone_rough` | optional consistency |
| `ancient_debris_top` | `deepslate` | top shows metallic-looking swirl; model suggested `metal_rough` | optional |

These are class-fit/consistency issues, not high-impact emission/metal errors. The reviewer would fix
`enchanting_table_bottom`, `grindstone_pivot`, `pumpkin_stem` and the egg/sniffer face inconsistency
first if a cache edit is already being made (it changes the manifest/cache hashes, so it needs a
deliberate 1.1.1 pass; do not mix silently into an already-built artifact).

#### L2 — SSS wrap adds net energy (+0.20·sss mean sun diffuse) — accepted bound or normalize

`SubsurfaceWrappedNdotL` (`rt_path_trace.hlsl:1855-1862`) maps `max(ndotl+w,0)/(1+w)`, w=0.20·sss.
For a directional sun the sphere-averaged diffuse response goes from 1/4 to (1+w)/4, i.e. **+20·sss
percent** average sunlight on SSS materials: `foliage` (.55) +11%, `wax_slime` (.50) +10%, `ice`,
`grass`, `plant_flesh` (.35) +7%, `snow`/`sculk` (.30) +6%, `fabric`/`crystal` (.25) +5%, `water`
(.20) +4%. Normal-incidence value stays 1 (terminator brightens), so this is bounded and may be
intended artistic wrap, but it is not energy-preserving and the guide/contract call it only "bounded".
Document the increase (or compensate albedo/divide by a derived normalization) and add a numerical test
for the sunlit-sphere integral. **Low.**

#### L3 — Minor: destroy-stage overlays get a physical profile; manifest stats duplicated

* The 20 break-progress overlays (`destroy_stage_0..9`, `destroy_oit_stage_0..9`, partial alpha)
  are `generic_decor` with normal strength 1.3/AO/porosity material in their sidecars. They are decal
  layers, not block surfaces. They have no emission/metal (good) and do not appear to be sampled as
  terrain materials; if the renderer ever feeds decal render layers through LabPBR sampling, give them
  a neutral profile (flat normal, AO=255, no B) instead. **Low.**
* `normal.stats` and `specular.stats` in the manifest are the same `item.stats` dict
  (`pack.py:654-662`), so each map's stats block contains both maps' statistics (roughness/metal/
  emission and normal/AO/height). The contract only requires `stats` per map without forbidding this;
  consumers must not assume `normal.stats` is normal-only. Cosmetic/Low.

### Areas where None found

* **LabPBR channel encoding / cutout / animation (pack side):** independent verifier decoded all 1,322
  textures; every `_s`/`_n` is RGBA8 at base dimensions, 54 strips, 128,609 transparent texels across
  552 textures are neutral (`_s=(128,128,0,0)`, `_n=(128,128,255,0)`), no transparent texel emits or is
  metal, no `_s.A==255`, 1,208 no-emission-profile textures are zero, 114/114 declared emissive
  textures are nonzero. The only fully transparent texture is `redstone_dust_overlay`
  (`opaque_texels=0`, `generic_decor`, neutral).
* **Atlas filter regex coverage:** matches exactly the 2,644 generated sidecars, 0 of 1,331 vanilla
  blocks sprites, 0 collisions; particle `sga_s/n` unaffected (see H1).
* **Deterministic packaging / hashes / counts:** full 1.1.0 rebuild at `--workers 1` and `--workers 8`
  both produce zip SHA-256 `e0dbce67…ea7c2`, size 8,165,215, and manifest SHA-256 `90f7dd8b…763c6`
  (byte-identical to dist). 1,322 block PNGs, 2,644 sidecars, 54 animated strips, 14,433 entries;
  11,785/11,786 vanilla assets byte-identical (only the 103-byte blocks.json overlay differs), all
  4,010 vanilla PNGs identical. Built-in verify OK, independent verifier 28/28 PASS (structure only).
* **Cache/receipt/name consistency:** jar block names = cache names exactly (0 jar-only/0 cache-only);
  raw cache SHA-256 `79323a93…d952` equals receipt `cache_sha256`; 32 lead overrides all applied;
  profile ids all valid; receipt usage/batch data unchanged.
* **Security / secrets / host paths:** redacted scan (`secret_scan.py` → `secret_scan11.log`) over 252
  task-authored files before this report, 255 including it, and 257 on the final re-run after two more
  logs — plus the 1.1.0 zip's text entries — found **0 real secret patterns**; the only two
  regex hits are the known synthetic YAML literal in `scripts/tests/test_pbr_ai_materials.py:185`
  (test fixture, redacted in log) and one host-path hit already present in `docs/PBR-PACK-REVIEW.md:211`.
  No Google key, bearer token, private key or host path in the cache, receipt, 1.1 manifest, zip
  `blocks.json`/`pack.mcmeta`, or any `temp/pbr-adv2` log. The API key was never printed/logged.
* **Overlays / particles / stems / debug-test textures:** no emission or metal leaks found except
  `pumpkin_stem` class-fit (L1). `redstone_dust_overlay` neutral; `grass_block_side_overlay` grass,
  `water_overlay` water, `*_particle` non-metal/non-emissive; `debug`, `debug2`, `test_block_*`,
  `test_instance_block` are non-metal/non-emissive generic_decor/wood_bark; `destroy_stage_*` as L3.
* **Copper lit/unlit state selection:** the four `*_copper_lantern` and eight `*_copper_bulb_lit*`
  are on `metal_copper_lit`; all unlit bulbs (incl. `*_bulb_powered`, which shows only a red power dot)
  are non-emissive `metal_copper` — selection is correct; the remaining problem is the analyzer metal
  mask (M3), not the profile choice.
* **Sculk cyan pale fallback / red neutral fallback:** replicated attribution shows the cyan
  `frame_is_pale` fallback fires on **0 frames** across all 12 sculk-profile textures and the red
  neutral/LA fallback fires on **0 pixels** across the 4 `redstone`-profile textures (`red_px` 22/4/16/16
  all from the red mask). They are dead code for this dataset, not currently lighting anything.
  (Cyan masks do emit tiny counts on non-bloom sculk faces: `sculk_catalyst_side` 3/256,
  `sculk_sensor_side` 3/128, `sculk_shrieker_side` 2/194, `calibrated_sculk_sensor_top` 4/256 — the
  star-mote pixels are visible in `sheet_sculk.png` and are consistent with the profile's "only bright
  cyan pixels emit".)

## Second-opinion (advisory, text-only Gemini 3.1 Pro Preview)

Two batched structured requests (`second_opinion.py`; logs `second_opinion_targeted.log`,
`second_opinion_broad.log`; raw JSON alongside):

* Targeted (77 suspect names + measured stats, temperature 0, JSON schema): usage 10,186 prompt /
  5,969 candidate tokens; 11 `mislabel` verdicts. Confirmed: nine `metal_iron` mislabels
  (`piston_top`, `piston_top_sticky`, `piston_side`, `piston_bottom`, `piston_inner`,
  `brewing_stand`, `brewing_stand_base`, `stonecutter_side`, `stonecutter_bottom`) with suggested
  profiles matching M4, and `glow_lichen emitter_glow → emitter_bright` (0.95, M6). It also flagged
  `sculk_sensor_tendril_inactive plant_flesh → sculk` — that is taxonomy-description-driven (M8), not
  a cache bug (the inactive tendril is correctly non-emissive). It returned "keep" for the emission-mask
  cases M1/M2/M3 because the prompt only showed aggregate stats and the profile name was plausible; it
  did not see the emission maps. Treat it as confirmation of the metal/glow-lichen class errors, not as
  a veto on the pixel-level mask findings.
* Broad (all 1,322 names grouped by profile + taxonomy, name-only): usage 11,646 prompt / 3,577
  candidate tokens; 44 findings. Its top "high" findings were dominated by taxonomy-description
  artifacts: `redstone_dust_dot/line0/line1/overlay`, `redstone_torch_off`, `redstone_lamp`,
  `redstone_block` (all directly contradicted by the reviewed cache; exactly the M8 stale-`redstone`
  description), `sculk_sensor_bottom`, `sculk_shrieker_bottom`, `sculk_catalyst_bottom`,
  `sculk_sensor_tendril_inactive` (M8 `sculk` wording), `glow_lichen` (M6), `stonecutter_bottom/side`
  (M4), `piston_*` (M4). Actionable new names not already caught above: `enchanting_table_bottom →
  obsidian`, `grindstone_pivot → wood_planks`, `kelp`/`kelp_plant`/`pumpkin_stem → foliage` (L1);
  the rest (`furnace_* → stone_rough`, `observer_* → stone_rough`, `azalea_* → foliage`, `magma → lava`,
  `beacon → glass`, `end_portal_frame_* → stone_rough`, `daylight_detector_top → glass`,
  `ancient_debris_top → metal_rough`, `cake_* → porous`) are low-confidence taste/consistency and are
  recorded here without being promoted to defects. Taxonomy issues it listed: hay_bale, wart blocks,
  lily pads, powder snow overlaps (M8).

## Quick wins (ordered, smallest safe edits first)

1. **Fix/withdraw the atlas-filter claim (H1).** Before touching more code, revert the wording in
   `profiles.py` comment, `PBR-PACK-CONTRACT.md`, `PBR-PACK-RESOURCE-PACK.md`, the renderer audit and
   `pack.py`'s policy string; then implement one of the working orderings with a 26.4 unit/bytecode
   check (pack.mcmeta `filter.block` + vanilla sources-then-filter, verified on a real
   `SpriteSourceList` stack, or drop the overlay). Add a test that evaluates source order, not just
   bytes.
2. **Emission mask guard (M1):** add a minimum absolute brightness (e.g. relative branch only when
   `value >= 0.7` or a saturated warm/cyan core) and reclassify `vault_top_ejecting{,_ominous}` away
   from `emitter_glow`; verify `emissive_max==0` for those two.
3. **Copper metal mask (M3):** exclude the bright warm emissive core from `_copper_metal_mask` for lit
   bulbs (or pass emission mask), so `weathered/oxidized_*_bulb_lit*` drop from 42–44% metal to ~0%.
4. **Nine metal mislabels (M4):** edit `material_proposals.json` + receipt
   (`lead_review.overrides` count 32→41, cache hashes), rebuild/verify; add review-helper rules and
   representative assertions. This also fixes `piston_top`/`stonecutter_*` diffuse loss.
5. **`glow_lichen → emitter_bright` (M6).** One cache entry + override; expected coverage ~100% of
   opaque lichen pixels instead of 6.
6. **`porous` profile (M7):** set `sss=0.0` so sponge encodes porosity 0.65; decide/document whether
   grass/fabric/snow/wax_slime keep sss only (drop dead porosity or accept). Update tests for B bytes.
7. **Candle mask (M2):** add localized flame criterion; assert pale and dark lit candles have similar
   emissive coverage (~the flame core only).
8. **Taxonomy wording (M8):** remove inert names from `redstone` description, replace `crystal`'s
   "clusters/buds" with the `crystal_lit` pointer, scope `sculk` to active tendrils, remove
   `magma_block`/`golden_rail`/nonexistent names, move glow lichen to emitter_bright, resolve the four
   overlaps. Cheap and prevents the next regeneration from undoing the lead's 32 overrides.
9. **AO formula (H2):** drop `lerp(.90,1.0,height)` from `extras.ao`, limit AO to diffuse indirect
   (leave primary specular/transmission unattenuated), update contract numbers; add CPU test using
   production sidecars to bound mean AO. Re-run renderer CPU tests.
10. **Docs pass (M9):** update guide to 1.1.0 (hash e0db…, bytes 8,165,215, 11,785/11,786 assets,
   96 tests, 28/28 verifier, new preview hash, actual 3976/4096² status or new numbers after H1),
   update renderer audit's unshaded/3976 paragraphs, update policy string after H1 is really fixed.
11. **Optional low-cost extras:** `rail` metal mask / wording (M5); `enchanting_table_bottom`,
    `grindstone_pivot`, `pumpkin_stem` cache entries and sniffer/cake/bone consistency (L1);
    SSS energy note (L2); neutral profile for destroy overlays (L3).

## Commands run and results

All commands ran from the worktree root with `PYTHONDONTWRITEBYTECODE=1`. `<jar>` is the pinned Fabric
Loom 26.4 client jar (`minecraft-client-deobf-26.4.jar`, SHA-256 `289f65f5…6470df`, 40,341,056
bytes); its resolved absolute path is recorded in `temp/pbr-adv2/file_hashes_at_end.txt` and the
scratch logs.

| Command | Result |
|---|---|
| `python temp/pbr-adv2/analyze_all.py` | exit 0; 1,322/1,322 textures measured with the real analyzer in 1.62 s; `temp/pbr-adv2/texture_stats.json` + `.log` |
| `python temp/pbr-adv2/emission_attribution.py` | exit 0; attribution for 114 emissive-profile textures; bright relative-only pixels only on the listed names (vault tops 45/64); cyan pale fallback 0 frames; red neutral fallback 0 px; `emission_attribution.json`/`.log` |
| `python temp/pbr-adv2/sheet.py` (plus sheet calls for metal/semantic suspects) | exit 0; wrote `sheet_vault.png`, `sheet_candles.png`, `sheet_glow.png`, `sheet_sculk.png`, `sheet_copper_bulbs.png`, `sheet_metal_suspects.png`, `sheet_semantic_broad.png` |
| `python temp/pbr-adv2/ao_probe.py` | exit 0; 1,322 textures / 423,327 opaque texels; `_n.B` mean 0.9473, height mean 0.4379, combined mean 0.8953, <0.995 97.36%, <0.95 62.53%; `ao_probe.json`/`.log` |
| `python temp/pbr-adv2/atlas_order_probe.py` | exit 0; AS SHIPPED sprites 3975, filter_removed 0; vanilla-first-then-overlay sprites 1331, removed 2644; regex matches exactly the 2,644 generated sidecars; 0 base sprites; `atlas_order_probe.log` |
| `javap -p -c -classpath <jar> ...` for `SpriteSourceList`, `SpriteSourceList$1`, `SpriteSources`, `SourceFilter`, `IdentifierPattern`, `MultiPackResourceManager`, `FallbackResourceManager`, `PackRepository`, `Minecraft`, `ResourceFilterSection` | exit 0; bytecode saved in `temp/pbr-adv2/javap_*.txt`; proves H1 ordering and `removeAll` semantics and the `filter.block` codec |
| `python scripts/redstone_pbr_pack.py inspect --zip dist/RedstonePBR-1.1.0.zip` | exit 0; 8,165,215 bytes; sha256 `e0dbce67…ea7c2`; 14,433 entries; vanilla_assets=11786, vanilla_assets_byte_identical=11785, atlas_filter_overlays=1, block=1322, _s=1322, _n=1322, animated_strips=54; 37-profile histogram; `inspect11.log` |
| `python scripts/redstone_pbr_pack.py verify --zip dist/RedstonePBR-1.1.0.zip --jar <jar>` | exit 0; `verify OK`; bytes/sha match; entries=14433; block_textures=1322; textures_checked=1322; `source jar cross-check: OK`; `builtin_verify11.log` |
| `python scripts/verify_redstone_pbr_pack.py --zip dist/RedstonePBR-1.1.0.zip --jar <jar> --expected-sha256 e0dbce67fb14e84d3fb7ba0d250069136940822a06c7e9b42408ff61d56ea7c2` | exit 0; **VERDICT: PASS (28/28 checks passed)** including `atlas.filter` bytes/structure, 11,785/11,786 vanilla assets, 1,322+1,322 RGBA8 sidecars, 128,609 neutral cutout texels, 114/114 declared emitters nonzero, 1,208 none-zero, 26/26 representatives; `verifier11.log` |
| `python -m unittest scripts.tests.test_pbr_pack scripts.tests.test_pbr_ai_materials scripts.tests.test_verify_redstone_pbr_pack` | exit 0; **Ran 96 tests in 9.450s — OK** (no skips); `unit_tests11.log` |
| `python scripts/redstone_pbr_pack.py build --jar <jar> --ai-cache resourcepack/ai/material_proposals.json --icon resourcepack/branding/pack.png --output temp/pbr-adv2/repro1.zip --manifest temp/pbr-adv2/repro1.manifest.json --workers 1` (and same with `repro8` / `--workers 8`) | exit 0 each (elapsed 2.57 s for workers=1); both zips SHA-256 `e0dbce67…ea7c2` (8,165,215 bytes) and manifests SHA-256 `90f7dd8b…763c6` (2,353,051 bytes), identical to dist; `rebuild1.log`, `rebuild8.log` |
| `python -c "from tools.pbr_pack.ai_materials import review_assignments; ..."` on the final 1,322 entries | exit 0; `low_confidence=56`, `suspicious=0`; `review_helper11.log` |
| `python temp/pbr-adv2/secret_scan.py` | exit 0; scanned_items=252 before this report existed, 255 including it, 257 on the final re-run after two more logs; secret_pattern_hits=2 (both the synthetic YAML literal `scripts/tests/test_pbr_ai_materials.py:185`, redacted); host_path_hits=1 (`docs/PBR-PACK-REVIEW.md:211`, pre-existing); 0 in cache/receipt/1.1 manifest/zip metadata/scratch logs; `secret_scan11.log` |
| `python temp/pbr-adv2/list_models.py` | exit 0; key_present=True, HTTP 200, 50 models; `list_models.log` (no key) |
| `python temp/pbr-adv2/second_opinion.py targeted gemini-3.1-pro-preview` | exit 0; 77 names; usage prompt 10,186 / candidates 5,969 / total 26,112; 11 mislabel verdicts (9 metal + glow_lichen + taxonomy-driven inactive tendril); `second_opinion_targeted.json`/`.log` |
| `python temp/pbr-adv2/second_opinion.py broad gemini-3.1-pro-preview` | exit 0; 1,322 names; usage prompt 11,646 / candidates 3,577 / total 28,561; 44 findings + 4 taxonomy overlaps; `second_opinion_broad.json`/`.log` |
| `git diff --stat`, `git show HEAD:tools/pbr_pack/profiles.py`, SHA-256 snapshots (`file_hashes_at_start.txt`, `file_hashes_at_end.txt`) | exit 0; only `docs/PBR-PACK-ADVERSARIAL-2.md` + `temp/pbr-adv2/**` written by this unit |

### Scratch artifacts (`temp/pbr-adv2/`)

`analyze_all.py`, `texture_stats.json`, `analyze_all.log`; `emission_attribution.py`,
`emission_attribution.json`, `emission_attribution.log`; `ao_probe.py`, `ao_probe.json`, `ao_probe.log`;
`atlas_order_probe.py`, `atlas_order_probe.log`, `atlas_regex_audit.txt`; `sheet.py`, `sheet_*.png`,
`sheet.log`; `second_opinion.py`, `list_models.py`, `second_opinion_{targeted,broad}.{json,log}`,
`second_opinion_targeted_selected.txt`; `secret_scan.py`, `secret_scan11.log`; `review_helper11.log`;
`inspect11.log`, `builtin_verify11.log`, `verifier11.log`, `unit_tests11.log`, `rebuild1.log`,
`rebuild8.log`, `repro{1,8}.{zip,manifest.json}`, `zip11_inspect.txt`;
`file_hashes_at_start.txt`, `file_hashes_at_end.txt`; `javap_*.txt`; `assignments_by_profile.txt`,
`assignments_rest.txt`, `family_assignments.txt`, `emitters_table.txt`, `state_suffix_audit.txt`,
`bright_none.txt`, `suspect_stats.txt`, `metal_audit.txt`, `metal_texture_composition.txt`,
`copper_overlap.txt`, `rail_color_composition.txt`, `overlay_debug_audit.txt`, `cache_summary.txt`.

## Resolution addendum (lead/docs unit, 2026-12-22; PR-integrated final state)

Everything above this heading is the original independent review, preserved unchanged. Its
snapshot hashes and measurements belong to the audit window: the artifact then was
`dist/RedstonePBR-1.1.0.zip` with **8,165,215 bytes / SHA-256 `e0dbce67…ea7c2`** and manifest
**2,353,051 bytes / `90f7dd8b…763c6`**. Those are historical. This branch is now based on
latest `origin/main` at `3b3fb6c` plus merge commit `08b94e6`; the earlier branch-local
atlas-filter-overlay draft was superseded during PR integration by main's relocated sidecar
tree. The final artifact is **`dist/RedstonePBR-1.1.0.zip`, 8,202,794 bytes, SHA-256
`a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1`**; the external manifest is
**2,352,854 bytes, SHA-256 `86ba788ed118c76616c1fd79c2f30e99d413ecc815ee7f22ca34279ca1c0aac7`**.
The preview is **401,263 bytes / `220cf6b277969e083f5132957ac13b6d0ed4ec58da30cfb2220595c27342aeed`**,
header V1.1.0. The archive's 14,433 entries contain all **11,786 jar-derived assets
byte-identically** (all 4,010 PNGs and the vanilla 456-byte `assets/minecraft/atlases/blocks.json`),
**2,644 relocated sidecars** (1,322 `_s` + 1,322 `_n` under
`assets/minecraft/textures/labpbr/block/`, **0** under `textures/block/`), plus
`pack.mcmeta`/`pack.png`/`manifest.json`; `pack.mcmeta` is plain `{pack}` metadata with no
filter field. No live client, GPU, Prism instance, save, deploy or production runtime test
was performed for this final artifact. Main-branch runtime evidence for the relocated layout
and loader was recorded with a relocated calibrated candidate
([`docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`](LABPBR-RELOCATED-SIDECARS-FIX-20261221.md));
it is not a live run of this final zip. All resolution evidence below is CPU-side (Python,
Java codecs/helpers, Rust CPU tests, DXC compile) except where main's prior runtime evidence
is explicitly cited.

### High findings

#### H1 — atlas contamination from sidecars: **resolved by main's relocated sidecar tree**

The original review correctly showed that the additive atlas filter ran before vanilla's
directory source and removed nothing. The pre-integration branch attempted a replacement
atlas definition and `pack.mcmeta` filter metadata; that approach is **superseded** here.
The merged final design follows main commit **`5ae536f`** and moves the maps instead:

* All **2,644** generated sidecars live at `assets/minecraft/textures/labpbr/block/<name>_s.png`
  and `_n.png`; **0** remain under `assets/minecraft/textures/block/`. They are outside the
  `minecraft:blocks` directory source and therefore never become sprite ids.
* `LabPbrAtlasLoader.sidecarResource(...)` first resolves the relocated
  `assets/<namespace>/textures/labpbr/<sprite-path>_s.png|_n.png` path and falls back to the
  legacy co-located path for older packs. For blocks the preferred path is the relocated
  `textures/labpbr/block/` tree.
* `pack.mcmeta` is plain `{pack:...}` metadata; the vanilla 456-byte
  `assets/minecraft/atlases/blocks.json` is included **byte-identically**. There is **no**
  `filter.block`, no `ResourceFilterSection` requirement, no generated atlas overlay and no
  pack-ordering caveat. All **11,786 of 11,786** jar assets are byte-identical.
* The expected blocks atlas remains the vanilla **2048×2048 / 1,332 sprites** (1,331
  enumerated vanilla block/entity sprites + missing-sprite placeholder), not 4096×4096 /
  3,976. Main's relocated-candidate runtime observed the mechanism line
  `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048` plus all
  1,322 pairs decoded, with static Cavern/Vista shots at **0.65–1.06/255 MAE** vs the no-pack
  control (moving shots timing/pose confounded). That candidate is not this rebuilt final
  archive; no live run of the final zip is claimed.

Evidence on the final archive:

* Built-in verify passes with `relocated sidecar tree OK: 0 under textures/block; 2644 under
  textures/labpbr/block (never stitched)`.
* Independent verifier **28/28 PASS** on the final artifact, including `sidecars.relocated`
  (0 legacy, 2,644 relocated, stems match 1,322 bases, collisions 0), `vanilla.assets`
  (11,786/11,786, atlas untouched), `pack.mcmeta` plain `{pack}` with no filter override and
  `manifest.policy`/`manifest.counts` for the relocated layout.
* New `PackRelocationContractTest` (**3 tests**) verifies the production archive's relocated
  tree, policy and counts; `ProductionPackConsumptionTest` (**5 tests**) reads the final
  relocated paths and pins the calibrated production values. `PackAtlasContractTest` was
  deleted with the old overlay design.
* Python PBR suites **110 tests** (39 pack/builder + 25 AI + 5 refinements + 41 verifier;
  plus 17 pre-existing synthetic tool tests = 127) pass. Full Java CPU suite **215 tests
  across 36 suites**, 0 failures/errors/skipped. Rust `redstone-rt --lib` **230 passed, 1
  ignored** GPU probe, `labpbr_log_bytes_cpu` **2 passed**, `redstone-shaders` **27 + 12 + 8
  + 1 doctest = 48 passed** with DXC; explicit DXC DXIL **328,152 bytes**, SHA-256
  `da36da6f07c4280e3e6c9da0f8edaf0843948d3c91080f2dd335a7e9d154f902`; `cargo fmt --check`
  exit 0 and `cargo check -p redstone-native` exit 0.

Expected LabPBR cost remains ~**128 MiB persistent** (32 MiB JNI + 48 MiB GPU textures + 48
MiB retained upload buffers) + ~**16 MiB** upload transient + ~33 MiB GC-able Java build
arrays at 2048², with no base-atlas 4096 growth; these are code-derived estimates, not
measured. The older co-located 4096² layout would be ~512 MiB persistent + 64 MiB transient.
Residual: no live run of the final zip; other packs can still grow an atlas past the 64 MiB
native cap and leave the block-average fallback active.

#### H2 — AO double-counting and primary-throughput darkening: **fixed; re-applied on merged main**

The shading fix is ours and remains in the merged tree, re-applied on top of main's newer
shader (including its NRC-only signal mode). Main's 1.1.0 tangent work is separate: commit
**`3fdc0d3`** supplies `LabPbrFaceUVTangentBasis`, and the duplicate branch-local tangent
helper was dropped.

* `extras.ao = texel.validNormal ? saturate(texel.ao + 0.10 * texel.height * (1.0 - texel.ao)) : 1.0`.
  Height now *recovers at most 10% of existing cavity darkening*; it does not add
  `lerp(0.90,1.0,height)` as a second global penalty. `ao=1` remains exactly 1 at every
  height, and no valid `_n` gives AO=1.
* `throughput` for the primary indirect loop is initialized to `(1,1,1)`; `primaryAO` is
  applied after the loop only to the **diffuse** indirect bucket: `indirectDiffuse *= primaryAO`.
  Indirect specular/reflection/transmission and direct sun are untouched. AO still scales
  local block-light diffuse in `AddDirect` and `AddDirectPrimary`; continuation vertices use
  their own AO.
* Porosity only nudges roughness: `roughness = saturate(roughness + 0.08 * porosity * (1 - roughness))`;
  exact no-op at porosity=0 and never lowers roughness.
* SSS was reduced from `0.20·sss` to `wrap = 0.10·sss`, `ndlDiffuse = saturate((ndotl+wrap)/(1+wrap))`,
  and is confined to the sun direct-diffuse term; specular keeps plain `saturate(ndotl)` and
  shadowing gates all sun light. `sss=0` is an exact no-op.
* **Normal mapping uses main's helper, commit `3fdc0d3`:** `LabPbrFaceUVTangentBasis` selects
  the six sign-correct Minecraft default-cube T/B axes and projects tilted-normal axes with
  Gram-Schmidt; the result is a bounded **35%** blend with hemisphere guard `dot > 0.05`.
  Main's CPU mirror is `labpbr_default_face_tangent_basis`, with six-face, tilted
  orthonormality and shader-token tests. Rotated/mirrored custom UVs remain approximated.
* No ABI/descriptor/default flag changes. Vanilla/absent-sidecar defaults remain AO=1,
  SSS=0, porosity=0, height=1. CPU mirrors live in `path_trace.rs` (`labpbr_blue`,
  `labpbr_porosity_roughness`, `labpbr_height_weighted_ao`,
  `labpbr_subsurface_wrapped_ndotl`) and shader-token tests pin the formulas and AO scope.

Evidence: Rust `redstone-rt --lib` **230 passed, 0 failed, 1 pre-existing ignored**;
`labpbr_log_bytes_cpu` **2 passed**; `redstone-shaders` **27 + 12 + 8 + 1 doctest = 48
passed**; explicit DXC compile produced a **328,152-byte DXIL**, SHA-256
`da36da6f07c4280e3e6c9da0f8edaf0843948d3c91080f2dd335a7e9d154f902`. No GPU or live client
image was produced. Residual: AO/SSS/porosity are still artistic approximations, not
photometrically calibrated; the SSS wrap increases net sun diffuse (see L2); there is no
measured runtime brightness bound.

### Medium findings

* **M1 — vault-top emission:** **fixed in the cache.** `vault_top_ejecting` and
  `vault_top_ejecting_ominous` moved `emitter_glow` → `generic_decor`. Manifest stats for
  both now show `emissive_texels=0`, `emissive_max=0`, `emissive_fraction=0`. The final
  independent verifier's `semantics.emission` check passes (1,210 non-emissive textures have
  `_s.A==0` everywhere; 112/112 emissive-profile textures are nonzero). The fix was the
  declared override, not a new relative-threshold rule in `analyzer.py`; the relative
  `bright` branch remains for other fixtures.
* **M2 — pale candles emitted over the body:** **fixed by a new intentional profile.**
  All **17** lit candle textures (`candle_lit` and all coloured `*_candle_lit` variants) were
  moved `emitter_glow` → **`emitter_warm`** (strength 0.55, `emission_mode="all"`): soft
  uniform emission multiplied by the vanilla wax albedo; unlit candles stay `wax_slime`.
  Manifest examples: `candle_lit` 21/21 opaque texels emit, max alpha 140; `white_candle_lit`
  21/21, max 137; `black_candle_lit` 21/21, max 83. All colour variants now share the same
  soft-body behavior. This is a deliberate artistic choice (small wax body glows softly),
  not a photometric claim; the relative brightness branch no longer drives lit candles.
* **M3 — lit copper bulbs classified their hot core as copper metal:** **fixed in the
  analyzer.** Emission is now computed before the metal phase; for copper profiles with
  emission (`metal_copper_lit`), `metal_mask &= (emission_alpha == 0)`, so emitted texels
  never receive copper id 234 and keep the dielectric patina path. Measured on the 10 lit
  copper fixtures: **emissive ∩ metal = 0 on all 10**; weathered/oxidized lit bulbs are
  **0% metal** and their powered variants **1.2%** (previously 42–44% and overlap 108–109
  texels); all four copper lanterns have overlap 0. Non-emissive copper housing remains metal
  where it should (e.g. `copper_lantern` 192/318 opaque = 60.4%, `exposed_copper_lantern`
  45.3%, `copper_bulb_lit` 23.0%, `exposed_copper_bulb_lit` 14.1%). Covered by
  `CopperHotCoreTests` in the 5-test `test_pbr_material_refinements` suite.
* **M4 — nine `metal_iron` composites:** **fixed in the cache.** `piston_top` and
  `piston_top_sticky` → `wood_planks`; `piston_side`, `piston_inner`, `brewing_stand` →
  `generic_decor`; `piston_bottom`, `brewing_stand_base` → `stone_rough`;
  `stonecutter_side`, `stonecutter_bottom` → `stone_smooth`; `stonecutter_saw` remains
  `metal_iron`. All nine are in the receipt's 81-row override ledger; the taxonomy's
  `metal_iron` description now explicitly excludes these composites. The exact profile
  expectations are pinned by `FinalCacheInvariantsTests`, including `stonecutter_saw`
  remaining `metal_iron` with no override row; the final manifest histogram is `metal_iron=21`.
* **M5 — rail marked wood ties/accents as iron:** **fixed in the analyzer and taxonomy.**
  `rail` now uses `metal_mask="rail_steel"`: only cool neutral grey opaque steel is iron id
  230, selected by HSV saturation `< 0.18` and value/brightness `> 0.30`. Measured opaque
  metal fractions across all eight rails span **37.21%–51.28%** (powered/powered_on 37.21%,
  activator/activator_on 41.03%, rail_corner 42.59%, rail 44.44%, detector_rail_on 48.72%,
  detector_rail 51.28%), down from 100%; wooden ties and red/gold accents are dielectric,
  cutouts neutral. Covered by `RailSteelMaskTests` and `RealJarRailTests`; taxonomy describes
  the mask and names the actual eight rails.
* **M6 — `glow_lichen` weak emission:** **fixed.** Moved `emitter_glow` →
  `emitter_bright` (`all` mode); manifest now shows **105/105 opaque texels emitting**,
  `emissive_max=171` (was 6/105). `emitter_bright`'s description includes glow lichen (and
  beacon, not magma).
* **M7 — dead porosity / SSS precedence:** **fixed by explicit exclusive regimes.**
  `profiles.py` asserts at import that no profile declares both porosity and SSS. `fabric`
  (137 textures) and `porous` (2) declare porosity only (0.40 and 0.65); `porous` no longer
  gets SSS. `grass`, `snow`, `wax_slime`, `foliage`, `plant_flesh`, `ice`, `water`, `crystal`,
  `crystal_lit`, `sculk` carry SSS only. `material_blue` encodes porosity in 0..64 when SSS=0
  and SSS in 65..255 otherwise; the shader decodes the two ranges exclusively and applies
  the porosity roughness nudge / SSS sun wrap described above. The committed cache invariant
  is pinned by `test_final_cache_semantics_override_ledger_and_single_material_regime`.
* **M8 — taxonomy descriptions contradicted the cache:** **fixed for the flagged hazards.**
  `redstone` lists only lit/active components (`redstone_torch`, `repeater_on`,
  `comparator_on`, `observer_back_on`) and names inert/unlit cases as non-emissive; `crystal`
  excludes luminous growths and points to `crystal_lit`; `sculk` excludes inactive tendrils
  and non-glowing undersides; `emitter_bright` includes `glow_lichen` and beacon, not magma;
  `lava` covers only lava strips and points magma to `emitter_glow`; `rail` names the eight
  actual rails and the steel mask; `metal_iron` excludes composites. The duplicate mentions
  were removed: hay bale (fabric, with a pointer from `plant_flesh`), lily pads (foliage),
  and "wart blocks" is named only under foliage (cache: `nether_wart_block` is `plant_flesh`,
  `warped_wart_block` is `foliage`). One conditional overlap remains in wording:
  `stone_granular` still mentions powder snow "when predominantly white mineral grains"
  while `snow` also lists it; the cache assigns `powder_snow` to `snow`.
* **M9 — docs/policy/verifier overclaim and staleness:** **fixed for the PR-integrated
  state.** The user guide, contract, renderer audit and lifecycle record now describe the
  relocated loader-preferred tree:
  `assets/minecraft/textures/labpbr/block/<name>_{s,n}.png`, 0 sidecars under
  `textures/block/`, 11,786/11,786 vanilla assets byte-identical, vanilla 456-byte atlas
  untouched, plain `pack.mcmeta` with no filter, and no packing-order caveat. Manifest policy
  is `vanilla_assets='byte-identical'`, `vanilla_art='byte-identical'`,
  `sidecar_layout='relocated textures/labpbr/block (loader-preferred safe tree)'`,
  `pbr_standard='LabPBR 1.3'`; counts use `relocated_sidecars=2644` (no `atlas_filter_*`
  keys), with `vanilla_pngs=4010`, `block_textures=1322`, `specular_maps=1322`,
  `normal_maps=1322`, `animated_strips=54`, `zip_entries=14433`. Final identifiers are the
  8,202,794-byte / `a466b0ea…56cc1` zip, 2,352,854-byte / `86ba788e…aac7` manifest and
  401,263-byte / `220cf6b2…aeed` preview. Evidence is now independent verifier **28/28
  PASS**; built-in `verify OK` with `relocated sidecar tree OK`; Python **110 PBR** + 17
  synthetic = 127; Java **215 tests / 36 suites** (0 failures/errors/skipped, including
  `ProductionPackConsumptionTest` 5 on relocated paths, `PackRelocationContractTest` 3,
  lifecycle 8, `BlockMaterialLibraryRelocationTest` 3; `PackAtlasContractTest` deleted);
  Rust **230 lib + 2 integration**, 1 ignored
  GPU probe; **48** shader tests; DXC **328,152-byte** DXIL.
  Residual: no live run of the final 1.1.0 zip; main's relocated-candidate runtime evidence
  is layout/loader evidence, not this archive. `BlockMaterialLibrary.ensureScanned()` now
  merges relocated sidecars with the block tree (relocated wins on duplicate keys), so both
  the block-average table and `LabPbrAtlasLoader` consume the relocated tree; three pure
  merge/preference tests cover the scanner on CPU, but no live ResourceManager reload ran.

### Low findings

* **L1 — individual profile misfits:** mostly addressed in the 20 enrichment overrides:
  `enchanting_table_bottom` → `obsidian`; `grindstone_pivot` → `wood_planks`;
  `pumpkin_stem`, `kelp`, `kelp_plant` → `foliage`; `bone_block_side/top` → `stone_smooth`;
  `hay_block_side/top` → `fabric`; turtle eggs, `frogspawn`, cake faces and the very-cracked
  sniffer egg faces → `generic_decor`. Deliberately not adopted (still artistic priors):
  `enchanting_table_side` stays `generic_decor`; `azalea_side/top` stay `soil`/`grass`;
  furnace/observer faces keep their stone/generic classes; `ancient_debris_top` stays
  `deepslate`; cake was placed in `generic_decor` rather than `porous`; destroy-stage
  overlays stay `generic_decor`. The full override ledger is the receipt.
* **L2 — SSS wrap adds net energy:** reduced and documented, not normalized. The wrap is now
  `0.10·sss` rather than `0.20·sss` and affects **only the sun direct-diffuse** term
  (`SubsurfaceWrappedNdotL`); specular is unchanged. Sphere-average sun diffuse still rises
  from 1/4 to (1+w)/4, i.e. up to +10% at sss=1 (e.g. foliage 0.55 → +5.5% vs the old +11%).
  The guide, contract and audit state this is a bounded, non-energy-preserving artistic
  approximation; CPU tests pin `sss=0` equivalence, bounds and monotonicity, with no
  photometric/energy calibration or live image.
* **L3 — destroy overlays / duplicated manifest stats:** not changed. The 20 destroy-stage
  overlays remain `generic_decor` (no emission, no metal) and are not normally sampled as
  terrain materials. `normal.stats` and `specular.stats` in the manifest still both point at
  the same `stats` dict; consumers must not assume `normal.stats` is normal-only. Both are
  cosmetic/low-risk residuals, not blockers.

### Remaining limits after resolution

* **No live client or GPU run of the final 1.1.0 zip.** The finalized artifact, 2048² /
  1,332 atlas counts, relocated tree, memory arithmetic and all shading formulas were
  validated on CPU only (Python, Java helpers/codecs, Rust mirrors/token tests, DXC compile).
  Main ran a relocated calibrated candidate and recorded the layout/loader mechanism and
  Cavern/Vista MAE evidence; that is not a run of this rebuilt final archive. No final-zip
  live stitch, upload, image A/B, FPS or steady-state profile exists; the client was not
  touched and no final zip was installed/deployed.
* **Native void rejection remains.** `dx12RtxMaterialsSet` is Java `void`; a native-side
  rejection logged by Rust is not observable to Java, so retry covers only Java build/decode/
  JNI exceptions or thread-start failure. An empty scan is still treated as success, early
  frames can use block-average defaults until upload, and no live resource reload was run.
* **Relocated scanner coverage is CPU-verified only.** `BlockMaterialLibrary.ensureScanned()`
  now scans both `textures/block/` and `textures/labpbr/block/`, merges them with
  relocated-over-legacy precedence, and counts unique entries (`textures=3966`,
  `labpbr_s=labpbr_n=1322`, `base_blocks=1322` expected for this pack). Pure merge/preference
  tests pass; no live in-game scan or resource reload was executed.
* **Residual low candidate aesthetics and AI priors.** 81 lead-reviewed overrides are a
  good-faith review, not exhaustive: `low_confidence=56`, `suspicious=0`; the unfixed L1
  candidates above (and the conditional powder-snow wording) remain. AI labels and all
  profile masks/strengths are artistic priors, not measured BRDF/photometry. The original
  initial Gemini usage (12 requests, 97,272 tokens) and the 81-row ledger are preserved in
  the cache/receipt; the raw pre-review snapshot is still not retained.
* **Approximation limits remain.** AO is only a cavity term with height-gated recovery and
  restricted to local block-light diffuse + primary diffuse indirect; porosity only nudges
  roughness; SSS is a sun-diffuse wrap and not energy-preserving; no parallax, no true
  per-face custom-UV tangent basis, normal mapping bounded to 35% using main's
  `LabPbrFaceUVTangentBasis` with six sign-correct faces and Gram-Schmidt projection for
  tilted normals; binary per-texel metalness uses the albedo-tinted custom-metal
  approximation; block-average fallback has no exact dielectric F0, 4-bit metal fraction and
  spatial-mean emission; sidecars are mip-0 static/frame-0; block textures only; default
  preview remains raster carrier + additive emission only unless experimental full-primary/
  guided modes are enabled.
* **Atlas cap.** The relocated design has no filter/ordering coupling. Other packs can still
  grow an atlas past the 64 MiB native cap and trigger rejection with the block-average
  fallback kept.
* **Historical snapshot values remain in this report only as history.** The original
  review's 8,165,215 / `e0dbce67…` artifact, 2,353,051 / `90f7dd8b…` manifest and earlier
  test counts describe the audited snapshot and have been superseded by the final numbers
  at the top of this addendum.
