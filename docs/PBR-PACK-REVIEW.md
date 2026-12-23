# Redstone PBR pack — adversarial review and independent audit

Audit time: 2026-12-21 17:12 +07:00 (Asia/Bangkok); worktree HEAD `683642a` plus untracked task files.
Production artifact reviewed: `dist/RedstonePBR-1.0.0.zip`, **8,164,204 bytes**,
SHA-256 `9cb51470a9ea51b15f0f79e595816d40df6cbe7729c142a0aa046c59e71dfdda`;
external manifest SHA-256 `c5ace08689a3a325efb5da57e658c4ffef6e579d625fa9d478ab68cd0028d593`.

## Scope

Read-only adversarial review of the delivered pipeline and production artifact. I inspected
`docs/PBR-PACK-CONTRACT.md`, `docs/PBR-RESOURCE-PACK.md`,
`renderer/docs/PBR-PACK-RENDERER-AUDIT.md` (including appended §8),
`tools/pbr_pack/{profiles,analyzer,optimizer,pack,ai_materials}.py`,
`scripts/redstone_pbr_pack.py`, `scripts/verify_redstone_pbr_pack.py`, the three PBR unit
test files, `resourcepack/ai/{material_proposals,generation_receipt}.json`, the production
zip/manifest, the 26.4 Minecraft client jar, the renderer's LabPBR shader/Java loaders, and
the new `ProductionPackConsumptionTest.java`.

No implementation, cache, pack or branding file was edited by this review. Writes were
limited to `docs/PBR-PACK-REVIEW.md` and scratch under `temp/pbr-review/`. No Minecraft
client, Prism instance, `options.txt`, save, GPU probe or network request was touched.
The credentials file was not read and no matched secret text was printed by the redacted scan.

## Verdict

**The production artifact and offline packaging pipeline pass their stated contract checks:
no functional defect found in vanilla preservation, LabPBR byte encoding (the pack's side),
cutout/animation handling, manifest/hash consistency or deterministic rebuild.**

**The delivery is not clean overall.** I found one High renderer/documentation defect and
three concrete semantic-emission omissions (10 texture names), plus a review/verifier blind
spot and one Low provenance gap:

1. **High** — the renderer's normal-map frame is inconsistent with Minecraft's default cube UV
   axes on **5 of 6 faces**; the pack's DirectX Y-down encoding is correct, but the audit,
   contract and guide overstate the renderer's correctness.
2. **Medium** — four copper-lantern textures are assigned non-emissive `metal_copper` and emit
   nothing, although they are level-15 light sources with a bright animated core.
3. **Medium** — `amethyst_cluster` and the three amethyst buds are non-emissive `crystal`,
   although those four blocks emit light 5/4/2/1 and the textures are dominated by bright
   crystal highlights.
4. **Medium** — the two awake creaking-heart textures are non-emissive `plant_flesh` despite
   their incandescent orange active state (the dormant faces are dark).
5. **Medium (test gap)** — the AI review helper, independent verifier and test suites all pass
   these ten names with zero emission; the review helper even enforces the wrong copper-lantern
   class and no test pins the renderer's per-face tangent basis.
6. **Low (provenance)** — the receipt's `cache_sha256_before` cannot be re-derived from any
   retained pre-review snapshot; the after-hash and all 22 overrides are consistent.

Security, deterministic packaging/manifest consistency, cutout/animation handling and
LabPBR 1.3 channel encoding found **None found** issues.

## Findings (ordered by severity)

### F1 — High — Normal frame does not match Minecraft face UVs; docs claim it does

**The pack encoding is correct.** `tools/pbr_pack/analyzer.py:280-291` computes
`n = normalize(-dH/du * strength, -dH/dv * strength, 1)` and encodes DirectX Y-down.
My probe (`temp/pbr-review/probe_normals.py`, log `probe_normals.log`) on a vertical ramp
whose height rises toward image bottom (+v) produced interior `_n.G = 120` (< 128) for all
eight interior rows — i.e. normals tilt toward +v, as DirectX Y-down / LabPBR 1.3 requires.

**The consumer frame is wrong for default cube faces.** `renderer/crates/shaders/hlsl/rt_path_trace.hlsl:1116-1142`
builds the box frame from `abs(N)`; the atlas copy (`java-mod/src/main/java/com/xgdt/dx12/dx12/LabPbrAtlas.java:155-185`)
copies sidecar pixels unchanged, so there is no compensating flip/rotation:

- `|N.y|` dominant → `T=+X, B=+Z` (both UP and DOWN)
- `|N.x|` dominant → `T=+Z, B=+Y` (both WEST and EAST)
- else → `T=+X, B=+Y` (both NORTH and SOUTH)

Using `javap -p -c` on the 26.4 jar's `net.minecraft.client.resources.model.cuboid.FaceBakery.defaultFaceUV`
(`FaceBakery$1` switch map: 1 DOWN, 2 UP, 3 NORTH, 4 SOUTH, 5 WEST, 6 EAST) for the
unrotated default `block/cube` face (full cube `(0,0,0)..(16,16,16)`, default UVs; the
`cube.json` model has no explicit UVs):

| Face | Minecraft default T / B (u / v axes) | Renderer T / B | Match |
|---|---|---|---|
| DOWN  | T=+X, B=−Z | T=+X, B=+Z | B **inverted** |
| UP    | T=+X, B=+Z | T=+X, B=+Z | OK |
| NORTH | T=−X, B=−Y | T=+X, B=+Y | T and B **inverted** |
| SOUTH | T=+X, B=−Y | T=+X, B=+Y | B **inverted** |
| WEST  | T=+Z, B=−Y | T=+Z, B=+Y | B **inverted** |
| EAST  | T=−Z, B=−Y | T=+Z, B=+Y | T and B **inverted** |

Probe summary: **full basis match 1/6; green/V inverted 5/6; red/U inverted 2/6.**
All four vertical faces have texture +v = world −Y (world is Y-up), but the shader uses
B=+Y. `abs(N)` necessarily collapses opposite faces whose default UV handedness differs.
Therefore on ordinary stone/planks/etc. cubes, whenever normals become visible
(`DX12_PT_FULL_PRIMARY=1` or the guided-modulation mode), bottom-of-bump tilts point the
wrong vertical way (relief looks inverted) and north/east faces are also horizontally
mirrored. Rotated/mirrored custom models add further errors on top of this.

**Documentation overstatement.** `renderer/docs/PBR-PACK-RENDERER-AUDIT.md:12-15` says the
current renderer "already consumes a full all-block LabPBR pack correctly in the
path-trace path". Lines `286-294` and `598-601` describe the issue as ignoring per-face
UV rotation/mirroring and "can be wrong on rotated/mirrored faces", omitting that **default,
axis-aligned cube side/bottom faces are wrong**. `docs/PBR-PACK-CONTRACT.md:92` asserts the
analyzer's DirectX Y-down sign matches the renderer box frame (it does not for 5/6 faces),
and `docs/PBR-RESOURCE-PACK.md:494-496` repeats the narrowed limitation. The appended
renderer audit §8 CPU test only proves decode/average/atlas copy for sample textures; it
does not test the shader tangent frame.

Suggested fix (not made by this review): derive the basis from face sign and/or the baked
quad UVs (or carry real tangents), then add a six-face sign test; until then, correct the
audit/contract/guide claims. This is a renderer consumption defect, not a reason to change
the pack's correct LabPBR normal encoding.

### F2 — Medium — Copper lanterns are classified non-emissive

The four animated copper lanterns (`copper_lantern`, `exposed_copper_lantern`,
`weathered_copper_lantern`, `oxidized_copper_lantern`) are all `metal_copper` in
`resourcepack/ai/material_proposals.json:1408-1411, 2418-2421, 6353-6356, 4033-4036`.
Their manifest records (`dist/RedstonePBR-1.0.0.manifest.json:15427` onward for
`copper_lantern`; e.g. `emissive_texels: 0`, `emissive_max: 0` at `:15438-15439, 15463-15464`)
show **zero emission** for all 318 opaque pixels in each 16×48, 3-frame strip. By contrast,
`lantern` is `emitter_glow` with `emissive_texels: 60`, `emissive_max: 229`
(`dist/RedstonePBR-1.0.0.manifest.json:33962-33999`).

The base copper-lantern textures contain the same bright white-green glowing core as the
regular lantern: 11.3% of opaque pixels have value > 0.75 and max luminance 1.0 (lantern:
11.3%, max 0.988); the contact sheet `temp/pbr-review/suspect_textures.png` shows the bright
core in all three frames. Minecraft's copper lantern is a light level 15 block
(<https://minecraft.wiki/w/Copper_Lantern>).

This is a taxonomy/prompt/review problem, not one stray model pick:

- `tools/pbr_pack/profiles.py:282-289` lists "copper lantern/sign/chain" under the
  non-emissive `metal_copper` profile.
- `tools/pbr_pack/ai_materials.py:1008` explicitly tells the model that copper lantern
  variants follow `metal_copper`.
- `tools/pbr_pack/ai_materials.py:622-632` would flag a move to `emitter_glow` as
  "copper surface expected metal_copper/metal_copper_lit" (verified in
  `temp/pbr-review/review_probe.log`).

Fix direction: a lit copper-lantern profile/emission variant (or extend the copper profile
with an emission mode), update the taxonomy/prompt/heuristic, and add a regression fixture.

### F3 — Medium — Amethyst buds and cluster are classified non-emissive

`amethyst_cluster`, `large_amethyst_bud`, `medium_amethyst_bud`, `small_amethyst_bud` are
all `crystal` in `resourcepack/ai/material_proposals.json:88-91, 3108-3111, 3638-3641,
5253-5256`; their manifest entries (`dist/RedstonePBR-1.0.0.manifest.json:907, 34127,
39957, 57722` onward) all have `emissive_texels: 0`, `emissive_max: 0`. Their base textures
are bright purple crystals: 62.9%, 61.5%, 52.9% and 43.8% of opaque pixels respectively have
value > 0.75 (mean RGB e.g. cluster 0.64/0.50/0.81); see
`temp/pbr-review/luminous_suspects.png`. In Java these blocks are light sources: cluster 5,
large bud 4, medium bud 2, small bud 1
(<https://minecraft.wiki/w/Amethyst_Cluster>). `budding_amethyst` and `amethyst_block` are
not luminous and are correctly not included here.

`tools/pbr_pack/profiles.py:306-311` describes `crystal` as covering amethyst clusters/buds
with no emission field; `review_assignments` has no amethyst rule. Fix direction: a lit
crystal profile or an emissive variant for the buds/cluster, plus a review/test rule.

### F4 — Medium — Awake creaking-heart faces are classified non-emissive

`creaking_heart_awake` and `creaking_heart_top_awake` are `plant_flesh` in
`resourcepack/ai/material_proposals.json:1548-1551, 1563-1566`; their manifest stats
(`dist/RedstonePBR-1.0.0.manifest.json:16967-17004, 17132-17169`) show zero emission.
The awake textures are visibly incandescent orange (see `temp/pbr-review/creaking_glow.png`):
mean opaque luminance 0.375 / 0.376 and 16.8% / 39.1% of opaque pixels have value > 0.75,
versus the dark dormant/neutral faces at mean 0.284 / 0.280 / 0.278 / 0.244 and 0% above
value 0.6. This is the same active-state visual glow that the lead review already used to
move `magma` and `sculk_shrieker_inner_top` to `emitter_glow`. Note: the creaking heart's
gameplay block luminance is **No** (<https://minecraft.wiki/w/Creaking_Heart>), so this is
a visual-emission consistency issue rather than a missed gameplay light source; that is why
it is Medium, not High. Fix direction: an awake-only emitter profile (or selective
emission mask) and a regression rule.

### F5 — Medium — Review/verifier/test blind spots let F1–F4 pass

- `ai_materials.review_assignments` returns **0 suspicious** on the final 1322-name cache
  (`temp/pbr-review/review_probe.log`). Individually it also returns no flags for the four
  amethyst names, the four copper lanterns, or the two awake heart faces. Changing
  `copper_lantern` to `emitter_glow` makes it report `copper surface expected
  metal_copper/metal_copper_lit` — the heuristic enforces F2's wrong class. `_ALWAYS_LIT_FIXTURES`
  (`tools/pbr_pack/ai_materials.py:547-565`) does not include these families.
- `scripts/verify_redstone_pbr_pack.py:81-98` `REPRESENTATIVE_NAMES` excludes all ten
  names; `:2082-2121` only checks that profiles which *declare* emission have nonzero
  emission, not that luminous texture names are assigned an emitter profile. Consequently
  the acceptance run is **27/27 PASS** despite these omissions.
- All 86 unit tests pass (33 core + 23 AI + 30 verifier); none asserts an emission
  expectation for these families. For normals, `scripts/tests/test_pbr_pack.py:380-407`
  verifies only the analyzer's DirectX Y-down sign, and the independent verifier only checks
  the unit-disk bound; `renderer/crates/rt/src/path_trace.rs:3266-3277` only asserts that
  shader tokens exist. No test compares the renderer's T/B frame with `FaceBakery` UV axes.

Suggested regression coverage: name-based emitter expectations for copper lanterns,
amethyst buds/cluster and awake creaking-heart faces; a renderer-face UV table test; and a
review heuristic that does not treat all copper-name surfaces as non-emissive.

### F6 — Low — Receipt pre-review cache hash cannot be independently rehashed

`resourcepack/ai/generation_receipt.json:163` records
`cache_sha256_before = 95427399613fdff422da7a586ce3e51655f7db78d898586bdd7c0e6ff9bb262b`.
No retained scratch file has that SHA-256. `temp/pbr-ai/material_proposals.run1.json` is an
earlier AI run (SHA-256 `21b9b95b…cadf`, 98 profile differences from final), not the
immediate pre-review snapshot; the second-run file was overwritten by the reviewed cache.
What I could verify: `cache_sha256_after` and top-level `cache_sha256` both equal the final
raw cache hash `df504f3f…d190` (`generation_receipt.json:121,162`); all 22 overrides match
cache profile changes; reconstructing the pre-override mapping reproduces
`lead_review.ai_profile_histogram`; `cache_sha256_before != after`. Retaining the pre-review
snapshot (or its hash input) would close this provenance gap. Not a pack blocker.

## Checks run (commands and results)

All commands ran from the worktree root, offline, with `PYTHONDONTWRITEBYTECODE=1`; temp
outputs went to `temp/pbr-review/`. `<jar>` below is the actual path:

```powershell
$jar = 'C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\minecraftMaven\net\minecraft\minecraft-client-deobf\26.4\minecraft-client-deobf-26.4.jar'
```

| Command | Result |
|---|---|
| `python scripts/verify_redstone_pbr_pack.py --zip dist/RedstonePBR-1.0.0.zip --jar $jar --expected-sha256 9cb51470a9ea51b15f0f79e595816d40df6cbe7729c142a0aa046c59e71dfdda` | exit 0; **VERDICT: PASS (27/27 checks passed; sha256=9cb51470a9ea51b15f0f79e595816d40df6cbe7729c142a0aa046c59e71dfdda bytes=8164204)**. Highlights: 11,786/11,786 jar assets byte-identical; 1,322 `_s` + 1,322 `_n` RGBA8 same dimensions; 128,609 transparent texels across 552 textures neutral; 1,218 no-emission profiles all `_s.A=0`; 104/104 declared emissive-profile textures nonzero; 36/36 profiles; 54 strips. Log `temp/pbr-review/verifier.log`. |
| `python scripts/redstone_pbr_pack.py verify --zip dist/RedstonePBR-1.0.0.zip --jar $jar` | exit 0; `verify OK`, 14,433 entries, `block_textures=1322`, `textures_checked=1322`, `source jar cross-check: OK` (`builtin_verify_dist.log`). |
| `python scripts/redstone_pbr_pack.py inspect --zip dist/RedstonePBR-1.0.0.zip` | exit 0; bytes/sha/entries counts match; 36-profile histogram matches cache (`inspect_dist.log`). |
| `python scripts/redstone_pbr_pack.py build --jar $jar --output temp/pbr-review/repro8.zip --manifest temp/pbr-review/repro8.manifest.json --workers 8` | exit 0; bytes 8,164,204; **zip SHA-256 = 9cb51470…dfdda** (equals dist); manifest SHA-256 = `c5ace086…d593` (equals dist); reported elapsed 2.95 s. |
| `python scripts/redstone_pbr_pack.py build --jar $jar --output temp/pbr-review/repro1.zip --manifest temp/pbr-review/repro1.manifest.json --workers 1` | exit 0; **zip SHA-256 = 9cb51470…dfdda**, manifest byte-identical to dist. Deterministic across worker counts 1 vs 8. |
| `python -m unittest discover -s scripts/tests -p "test_pbr_pack.py" -v` → 33 tests; `... -p "test_pbr_ai_materials.py" -v` → 23; `... -p "test_verify_redstone_pbr_pack.py" -v` → 30 | exit 0 each; **86 tests OK** (33 + 23 + 30), 0 failures/errors/skips; logs `temp/pbr-review/test_pbr*.log`. Also the guide's combined command `python -m unittest scripts.tests.test_pbr_pack scripts.tests.test_pbr_ai_materials` → 56 tests OK. |
| `python temp/pbr-review/audit_artifact.py` (independent; does not import builder/analyzer/optimizer/verifier) | exit 0; **RESULT: PASS (0 failures; 69 PASS lines)**. Confirms: zip 14,433 sorted unique entries, 3,985 stored/10,448 deflated, timestamps/0644/metadata/flag_bits clean; embedded manifest bytes == external manifest; 11,786 vanilla assets byte-identical to jar; 1,322 base + `_s` + `_n` stems exact; all manifest base/sidecar SHA/size/dim/frame fields match zip; 2,644 sidecars have only IHDR/IDAT/IEND chunks; manifest `ai_cache.sha256` = canonical mapping digest `2ea7f46e…d86a`; raw cache = `df504f3f…d190`; receipt after-hash matches; 22/22 overrides applied and reconstructed pre-review histogram matches receipt; no host paths in cache/receipt/manifest. Log `audit_artifact.log`. |
| `python temp/pbr-review/probe_normals.py` | exit 0; analyzer probe `_n.G` rows `[120,120,120,120,120,120,120,120]` (<128) for height rising down; six-face table: **full basis match 1/6, red/U inverted 2/6, green/V inverted 5/6**. |
| `javap -p -c -classpath $jar net.minecraft.client.resources.model.cuboid.FaceBakery` (plus `'FaceBakery$1'`) | Used to read `defaultFaceUV` bytecode; saved in `temp/pbr-review/FaceBakery.txt`; switch map confirms DOWN/UP/NORTH/SOUTH/WEST/EAST = cases 1..6; default UVs give the table in F1. |
| `python temp/pbr-review/check_animation.py` | exit 0; block textures 1322; dimension histogram matches audit; **strip-rule textures = 54 == `.png.mcmeta` animated = 54 == manifest `frames>1` = 54**. |
| Review-helper probe (`review_probe.log`) | exit 0; final `review_assignments`: 56 low-confidence, **0 suspicious**; no flags for the ten F2–F4 names; `copper_lantern`→`emitter_glow` triggers the copper-metal flag. |
| `python temp/pbr-review/secret_scan.py` (redacted; prints paths/lines only) | exit 0; scanned 82 task text files (including this review) + raw dist zip + embedded manifest/mcmeta: **0** Google-key, private-key, GitHub/OpenAI/AWS-token, Bearer-token, URL-key patterns. Only benign occurrences of the header name `x-goog-api-key` (`tools/pbr_pack/ai_materials.py:798`, `scripts/tests/test_pbr_ai_materials.py:473`, this review), the Google API base URL, and a synthetic YAML test literal (`test_pbr_ai_materials.py:203`). Cache entry keys only profile/confidence/reason; receipt/manifest have no prompt/API-key fields and no host-path patterns. Log `secret_scan.log`. |

Additional direct evidence recorded in scratch: `audit_artifact.log`, `verifier.log`,
`builtin_verify_dist.log`, `inspect_dist.log`, `rebuild1.log`, `rebuild8.log`,
`probe_normals.log`, `check_animation.log`, `review_probe.log`, `secret_scan.log`,
assigned-name listing `assignments.tsv`, emitter/metal summary `emission_metal_summary.txt`,
`bright_none_scan.txt`, and contact sheets `suspect_textures.png`,
`creaking_glow.png`, `luminous_suspects.png`, `copper_bulbs.png`.

## Security — None found

The redacted scan above found no API key, private key, bearer token, or unrelated secret in
task-authored sources, docs, generated JSON, scratch logs, or the decompressed production
manifest/mcmeta. `resourcepack/ai/generation_receipt.json` has only batch/review/usage
summary fields — no prompts or request bodies; the cache entries contain only
profile/confidence/reason. `ai_materials.py` sends the key via the `x-goog-api-key` header
(not URL), redacts it in `__str__`/`_safe`, and `_run_rebuild` refuses to write cache/receipt
if the key string appears. No host paths are embedded in cache, receipt or manifest. I did
not access the credentials store or print any matched value.

## Other contract areas — None found

- **LabPBR channel/texel handling (pack side):** direct float `_s.R` smoothness decode,
  dielectric F0 mapping, metal IDs (iron 230 / gold 231 / copper 234 / custom 255),
  `_s.B` porosity/SSS semantics, emission 0..254 with no 255 sentinel, unit-disk normals,
  cutout neutral texels and per-frame independent height/normal generation all match the
  contract; independent verifier passed 27/27 and re-measured all 1,322 textures.
- **Cutout / animation / full strip:** 54 strip-rule textures exactly equal the jar's 54
  animated `.png.mcmeta` textures and the manifest's 54 `frames>1`; full heights preserved
  (16x512 water/lava/fire, 16x48 lanterns, ...); 552 textures with cutouts have all 128,609
  transparent texels neutral (`_s=(128,128,0,0)`, `_n=(128,128,255,0)`), no metal/emission;
  the single fully transparent `redstone_dust_overlay` is neutral via `generic_decor`.
- **Deterministic packaging / manifest:** byte-identical zip and manifest rebuild at
  workers 1 and 8; sorted entries, fixed timestamps/permissions, minimal PNG chunks, exact
  counts/histograms/hashes, in-zip manifest == external manifest, external manifest hash
  agrees; cache canonical digest and raw hash both consistent.
- **Stats note (not a defect):** `analyzer.py:20-22` explicitly defines stats over the
  whole strip including neutral cutout texels; `metal_fraction` is `metal_texels/total`
  (e.g. `anvil_top` reports 0.625 because only 160/256 texels are opaque, while 100% of its
  opaque texels are metal). `opaque_fraction`, `opaque_texels` and `metal_texels` are
  present, so the value is derivable and not fabricated; consumers must read it as
  all-texel fraction. The contract does not spell this denominator out — worth a clarifying
  sentence in the user guide/contract.

## Remaining risks

- **No production runtime evidence was produced or reviewed.** Audit §8 and the guide are
  explicit that only Java CPU helper/consumption tests ran; no Minecraft client, GPU shader,
  atlas stitch/sample, visual A/B or FPS measurement exists for this zip. Prior all-block
  runtime evidence is from a synthetic pack. The next run should capture the §5.4 log lines
  and an A/B image.
- **Visual effect is hidden by default.** `rt_path_trace=1` alone keeps the raster carrier
  plus primary emission; roughness/F0/metal/normal shading requires experimental
  `DX12_PT_FULL_PRIMARY=1` or guided modulation. F1 only manifests when those are enabled.
- **Other low-level luminous blocks** (`enchanting_table` light 7, `end_portal_frame` light 1)
  also have no emissive profile in the taxonomy. Their visible texture glow is less clear
  than the copper-lantern/amethyst cases, so I did not raise them to a defect; a follow-up
  semantic pass should decide whether the taxonomy wants emissive variants for them.
- **AI labels are artistic priors, not photometry**, as the guide states. The 22 manual
  overrides are a good-faith review but not exhaustive; the three omitted families above
  show name-based heuristics alone are insufficient.
- **F1 test coverage gap** means a future normal-map or shader change will not catch
  face-axis regressions until a six-face sign test is added.
- The receipt's pre-review snapshot is not retained (F6); only its hash is recorded.

## Resolution addendum (lead, 2026-12-21)

The findings above are preserved as the independent review of artifact `9cb51470…dfdda`.
The delivery was revised in response; the final production artifact is
`dist/RedstonePBR-1.0.0.zip`, **8,165,166 bytes, SHA-256
`7d3f56e2dc5a4b68461af368cda296bea3ed270a534c990070209143baac7b26`**.

* **F1 (High) — fixed in the renderer consumer.** `rt_path_trace.hlsl` now selects the
  sign-aware default-cube T/B frame from `FaceBakery.defaultFaceUV` for all six
  axis-aligned faces and keeps the old dominant-axis box fallback only for non-axis
  normals. A CPU mirror and six-face unit test are in `path_trace.rs`
  (`labpbr_default_face_tangent_frame`, `labpbr_default_cube_tangent_frame_matches_face_bakery_uv_axes`).
  `redstone-rt --lib`: 224 passed, 1 ignored; `redstone-shaders`: 27 + 12 + 8 + 1 doctest
  passed with DXC compiling the modified HLSL. The audit, contract and guide were corrected
  to state what remains approximated (custom rotated/mirrored UVs, 35% blend). No GPU or
  live client run of the rebuilt DLL was performed.
* **F2 (Medium) — fixed.** `copper_lantern`, `exposed_copper_lantern`,
  `weathered_copper_lantern`, `oxidized_copper_lantern` now use `metal_copper_lit`; the
  first two measured metal fractions 0.336/0.258 and all four emit on a localized bright
  core (102/90/36/36 of 318 opaque texels). Review heuristic, cache and receipt updated
  (override count 32).
* **F3 (Medium) — fixed.** Added `crystal_lit` (glossy crystal plus localized bright
  emission) and assigned `amethyst_cluster` and small/medium/large amethyst buds to it.
  Measured emissive fractions 0.864/0.795/0.765/0.688, roughness 0.21–0.24; solid
  `amethyst_block`/`budding_amethyst` remain non-emissive `crystal`.
* **F4 (Medium) — fixed.** `creaking_heart_awake` and `creaking_heart_top_awake` now use
  `emitter_glow`; measured 63/100 of 256 opaque texels emit with peak alpha 216.
* **F5 (Medium) — fixed.** `ai_materials.review_assignments` now flags missing copper
  lantern, luminous amethyst and awake-heart emitters; `REPRESENTATIVE_NAMES` and the
  independent verifier now include all ten names with explicit profile/emission/metal/
  gloss assertions, and its synthetic fixture covers them. Unit suites: 23 AI + 33
  pack/builder + 30 verifier = **86 Python tests** passed. Independent production verifier:
  **27/27 PASS**, 37/37 profiles, 114/114 emissive-profile textures nonzero, 26/26
  representatives checked. Java renderer helpers on the rebuilt zip: **37 tests** passed,
  including 5 `ProductionPackConsumptionTest`. The new six-face normal test covers F1.
* **F6 (Low) — documented, not fabricated.** The raw pre-review cache snapshot was
  overwritten in place. The receipt now states `pre_review_snapshot_retained: false` and
  explains that its recorded before/after hashes cannot be re-derived from a retained
  snapshot; the final cache hash `79323a93…d952`, all 32 override rows and the reviewed
  histogram are independently checkable. Original review calculations referencing the
  old artifact hash remain historical.

## PR integration note (2026-12-22)

The 1.0 review findings F1–F6 remain resolved for the merged 1.1.0 tree. F1's normal-map
fix now follows main's later helper commit `3fdc0d3` (`LabPbrFaceUVTangentBasis`: six
sign-correct default-cube axes plus Gram-Schmidt projection for tilted normals, bounded 35%
blend); the branch-local duplicate tangent helper was dropped. The separate 1.1.0
adversarial atlas-filter-overlay attempt was superseded in PR integration by main's
relocated-sidecar design (`5ae536f`): generated maps live under
`assets/minecraft/textures/labpbr/block/`, all 11,786 vanilla assets are byte-identical,
and `pack.mcmeta` is plain metadata with no filter. See
[`docs/PBR-PACK-ADVERSARIAL-2.md`](PBR-PACK-ADVERSARIAL-2.md) for the current resolution
addendum and [`docs/PBR-RESOURCE-PACK.md`](PBR-RESOURCE-PACK.md) for final artifact identities.
The original 1.0 review above is preserved unchanged.
