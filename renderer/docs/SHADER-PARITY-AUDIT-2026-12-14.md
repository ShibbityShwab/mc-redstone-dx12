# Shader parity audit — frozen C++ oracle vs Rust catalog/artifacts

Date: 2026-12-14. W6 audit on branch `swarm/shader-audit`; extended the same day by the
`swarm/shader-followup` extraction (§4.5) that retired the last nine inline literals.
Scope: `native/` (frozen C++ reference) ↔ `renderer/crates/shaders` (catalog + build-time DXIL)
Constraint: CPU DXC only; no client, GPU, lease, or `native/`/Java edits.

This audit answers one question: **can the Rust tree silently run a different shader than the
frozen C++ tree?** It maps every C++ HLSL source/literal/blob to a catalog tier, re-derives every
recorded hash, and checks the build-time DXIL artifacts against the catalog's profile/entry/define
contract. The drift it cannot eliminate is listed as an explicit, tested follow-up rather than an
unknown.

The follow-up at the end of the same day closed the largest remaining gap: the nine
blit/HUD/HDR10/CAS/custom-frame-generation rows moved from `PENDING_SHADERS` into authored
`.hlsl` files under `renderer/crates/shaders/hlsl/`, so **W7 can delete `native/` without losing a
shader source**. `PENDING_SHADERS` is 15 → 6, and the six that remain are deliberately not
extractable (three Rust-rewrite oracle references, three DXIL blobs to replace or drop).

Machine: DXC `dxcompiler.dll: 1.9(5184-21d28f72)(1.9.2602.17) - 1.9.2602.17 (21d28f727)`,
Rust 1.100.0, Windows Kits 10.0.26100.0 x64 `dxc.exe`. All compiles are CPU-only.

---

## 1. Verdict

| Question | Result |
|---|---|
| Every authored `.hlsl` in `native/shaders/` has a Rust catalog row | **Yes** — 4/4 (3 embedded directly, NRC as the pinned byte-identical copy) |
| Every generated C++ `*_hlsl.h` recording matches the body it embeds | **Yes** — 4/4 (the NRC header is stale vs the current source but self-consistent) |
| Every C++ inline shader literal has a Rust catalog counterpart | **Yes** — 18 literals in 16 authored rows: 3 RR verbatim, MV code-identical, 9 extracted present/HDR/CAS/frame-gen rows (10 literals incl. the shared HDR prelude) byte-identical except the intentional fullscreen-triangle VS, 3 compute rewrites pinned as oracle references |
| Every checked-in DXIL blob is accounted for | **Yes, unported** — 3 `EmbeddedDxil` pending rows, each with a decoded-byte pin and a replace-or-drop disposition; no generator |
| `CompilePath::SourceOnly` still in use | **No** — zero authored/pending rows |
| Build-time DXC profile/entry/defines/source identity match the catalog | **Yes** — 20/20 artifacts, asserted by `tests/parity.rs` |
| Drift is detectable without a GPU | **Yes** — `cargo test -p redstone-shaders` (26 unit + 12 catalog + 8 parity + 1 doctest = 47) |
| `PENDING_SHADERS` after the follow-up | **6** (was 15): 3 authored-rewrite oracle references + 3 DXIL blobs; nothing left that W7 must extract |

Two real defects were found and fixed: **the NRC header-body hash in the catalog was a
test-parser artifact**, and **the capture MV shader was compiled outside the catalog entirely**.
The follow-up then retired the blit-family pending rows. The remaining gaps are unported
*behaviour* (two frame-generation stages, manifest-core C14) and three diagnostic DXIL blobs with
no generator — not silent divergence and not lost text.

---

## 2. Inventory (C++ source of truth → Rust representation)

### 2.1 Authored `.hlsl` (embedded with `include_str!`)

| Shader | Source | SHA-256 (LF) | Bytes / lines | C++ header | Catalog header state |
|---|---|---|---|---|---|
| `rt_sun_cone_shadow` | `native/shaders/rt_sun_cone_shadow.hlsl` | `bf0ea4ec027aed5a5b2277df2adde71af80efa8f497e2d511994e9d3482bd58d` | 15,044 / 349 | `native/src/rt_sun_cone_hlsl.h` | in sync |
| `rt_lighting` | `native/shaders/rt_lighting.hlsl` | `93a61e95f8a7fc56d397c99daab462bf5e7775e52fe44fed82bcfe9cf1677385` | 12,060 / 276 | `native/src/rt_lighting_hlsl.h` | in sync |
| `rt_reflections` | `native/shaders/rt_reflections.hlsl` | `a97c110555e21d9097f8ce5211581798f184cfd381076109a1835c65c1845496` | 4,993 / 144 | `native/src/rt_reflections_hlsl.h` | in sync |
| `nrc_gi` | `renderer/crates/shaders/hlsl/nrc_gi.hlsl` (= frozen `native/shaders/nrc_gi.hlsl`) | `ba30a88076ae4fbf234bef57f4511a3df9d75b155e8537f748b1225f513c6b48` | 51,530 / 1,303 | `native/src/nrc_gi_hlsl.h` | **stale, self-consistent** (see §4.1) |

For the three RT libraries the generated header's exact C++ literal body is the authored source
plus one generator-layout leading newline; stripping that one byte reproduces the source SHA-256
and the recorded hash. The NRC header's recorded hash equals the SHA-256 of the exact literal body
it embeds (1,281 lines), which is *older* than the current 1,303-line source.

### 2.2 Rust-owned authored sources

| Shader | Source | SHA-256 (LF) | Bytes / lines | Provenance |
|---|---|---|---|---|
| `rr_prepare` | `renderer/crates/shaders/hlsl/rr_prepare.hlsl` | `8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8` | 6,624 / 137 | verbatim `kPrepareShader`, `main`→`CSMain` |
| `rr_gbuffer_prepare` | `.../rr_gbuffer_prepare.hlsl` | `ee21a7ef733092020291945f3b33627c8fe6857a1e642cd19d6ac6123fa67d76` | 2,865 / 74 | **deliberate gated rewrite** of `kGbPrepareShader`: default branch = oracle albedo-modulated, `DX12_RT_COMPOSITE=1` (`gPad.x=1`) = unmodulated DIRECT_DIFFUSE |
| `rr_gbuffer_resolve` | `.../rr_gbuffer_resolve.hlsl` | `6db26a42567a1108ceaef048bf4af8f401dfbd060aef6aad722da0c06ded8243` | 4,500 / 103 | **deliberate gated rewrite** of `kGbResolveShader`: default branch = oracle albedo-modulated expected model, opt-in = albedo-free (`3·N.L·sun` / channel sum) |
| `dxr_smoke` | `.../dxr_smoke.hlsl` | `ac12249aa5d171f9c40076dec466edfc9fc709cede2079045071ea21c14d4346` | 2,192 / 64 | moved out of `redstone-rt` in W4.2; no C++ `.hlsl` |
| `sun_mask_probe` | `.../sun_mask_probe.hlsl` | `a0c77e759dd7be3c89d52b8de37519f733da90c36e59bce8e275c44958bc51e3` | 2,018 / 62 | diagnostic self-test; no C++ `.hlsl` |
| `rt_gbuffer` | `.../rt_gbuffer.hlsl` | `8a257c380389120923878c8d159c01b11c358eb13e45eaab93a9dc88951393b7` | 20,057 / 385 | **deliberate rewrite** of `kGbufShader` (W4.7; fixes merged-table UAV base; 2026-12-14: `t10` surface-class mask (opt-in, default off), true view-space guide depth, opt-in previous W row + camera delta for motion-z, 60-DWORD block; word 51 `rtComposite` gates AMD material id/3 + foliage class, default raw water id 2.0) |
| `rt_surface_class` | `.../rt_surface_class.hlsl` | `82af58b687dc713eab72c82288ca4d5ae0daffb18d5936405eaa76b1fa3b2d9a` | 6,909 / 156 | **Rust-owned**, no C++ source of truth: one primary-coverage ray per ambiguous (`depth <= 3e-4`) texel; `0/1/2` = none/opaque/water |
| `rt_hand_denoise_spatial` | `.../rt_hand_denoise_spatial.hlsl` | `dda5c43e90849105a5cd02f6f7c49b0260c83037c256ff2763fe3fd9e4cba946` | 4,618 / 106 | **deliberate rewrite** of `kCbuffer+kSpatialShader` (W4.8) |
| `rt_hand_denoise_temporal` | `.../rt_hand_denoise_temporal.hlsl` | `41ff80f34a8f1b3f5244e075f12fc24b8178af50722727b2b59b32ed6bcf1952` | 4,487 / 103 | **deliberate rewrite** of `kCbuffer+kTemporalShader` (W4.8) |
| `mv_cs` | `.../hlsl/ffx/mv_cs.hlsl` | `f990af68f267ee9d1ffb909d094afc0883036d0ef17976331006536072f7023a` | 1,535 / 49 | **code-identical** port of `kMvShader`; comments translated, `uint2` warning comment dropped |

The two guide/denoise rewrites, the two gated RR G-buffer rewrites and the `rr_prepare` verbatim
extraction are distinct on purpose: `rr_prepare` is the oracle's text (only the entry name
changed), the RR G-buffer pair keeps the oracle branch as its default-off path and adds the
`DX12_RT_COMPOSITE=1` unmodulated branch, the guide/denoise ports fix the
oracle's descriptor-table bug and are documented as such in the catalog notes and `RT.md`.

### 2.3 Inline C++ literals (Path C/D) — all accounted for

| C++ file / symbol | Rust counterpart | Test |
|---|---|---|
| `fsr_ray_regeneration.cpp`: `kPrepareShader`, `kGbPrepareShader`, `kGbResolveShader` | `RrPrepare`, `RrGbufferPrepare`, `RrGbufferResolve` | `rr_prepare`: exact equality after `main`→`CSMain`, both SHA-256s pinned. The two G-buffer passes are deliberate gated rewrites (`DX12_RT_COMPOSITE=1` opt-in branch; default branch = old model), with frozen C++ literal SHA and authored SHA pinned separately and asserted distinct |
| `ngx_dlss_render.cpp`: `kMvShader` | `MvCs` (catalog) | code lines equal; C++ vs Rust SHA-256 pinned |
| `rt_gbuffer.cpp`: `kGbufShader` | `RtGbuffer` (catalog) + `rt_gbuffer_cs` pending oracle ref | the pending row's `PendingPin::CppText` is re-derived from the frozen literal; the authored SHA-256 is pinned; sources deliberately differ |
| `rt_hand_denoise.cpp`: `kCbuffer`, `kSpatialShader`, `kTemporalShader` | `HandDenoiseSpatial`, `HandDenoiseTemporal` (catalog) + two pending oracle refs | each pin is the SHA-256 of `kCbuffer + <body>`; authored hashes pinned; sources deliberately differ |

### 2.4 Blit / HUD / HDR10 / CAS / custom frame generation — 10 literals, 9 authored rows

The W6 audit found these nine rows still pending with the text duplicated inline in
`renderer/crates/native/src/blit.rs`. The follow-up (§4.5) extracted them into the catalog. Every
row is `RuntimeD3DCompile` (`vs_5_1`/`ps_5_1`, entry `main`), because the oracle compiles them at
lazy PSO init and DXC has no SM 5.1 target.

| Authored file | Oracle literal(s) | Bytes | SHA-256 (LF) | Text relation |
|---|---|---|---|---|
| `hlsl/blit_vs.hlsl` | `kBlitVS` | 269 | `b71c06383eb35111ae28b44de19bc68fd9caa2494a173d35f69272cc9f41a78c` | **intentional difference**: fullscreen triangle from `SV_VertexID` instead of a POSITION/TEXCOORD quad |
| `hlsl/blit_ps.hlsl` | `kBlitPS` | 251 | `14ce32f0630db6e6f7dcf65ec5274b9e980d6719bab144b95abd44dbc4e8ec5d` | byte-identical |
| `hlsl/blit_hud_ps.hlsl` | `kBlitHudPS` | 251 | `14ce32f0…` (same) | byte-identical; `kBlitHudPS` is character-identical to `kBlitPS` |
| `hlsl/blit_sharpen_ps.hlsl` | `kBlitSharpenPS` | 844 | `ca32784f83444d911e3afd310a631f2d9e0b88927079aba21ce7a3d2081e665f` | byte-identical |
| `hlsl/blit_hdr_ps.hlsl` | `kHdrPrelude` + `kBlitHdrBody` | 1,445 | `5eb6fa5eb85aae79b3fcbbc05b8fd60dedef1260d060d5e15369e6e88c415dd5` | byte-identical to the compiled translation unit (prelude inlined) |
| `hlsl/blit_hdr_sharpen_ps.hlsl` | `kHdrPrelude` + `kBlitHdrSharpenBody` | 2,029 | `46e398735da41ff61fe73a2955871bcc304afdbf012317b685e06db0a5db24dd` | byte-identical to the compiled translation unit |
| `hlsl/blit_hdr_hud_ps.hlsl` | `kHdrPrelude` + `kBlitHdrHudBody` | 1,571 | `3619fcda5724d0e8d2ca3a67224ea12dac133eff8aaf0ee755ecbcccb916bec6` | byte-identical to the compiled translation unit |
| `hlsl/framegen_ps.hlsl` | `kFrameGenPS` | 488 | `706fc287d2fe3b43ae4d88bcf2c389efb4043b27ececc6f9f924699377ddbe75` | byte-identical; **no Rust consumer yet** (manifest-core C14) |
| `hlsl/framegen_hdr_ps.hlsl` | `kFrameGenHdrPS` | 1,377 | `ee419c14705210e78250ff101f588257950f37a8a0d50d54f78c3add259a17e8` | byte-identical; **no Rust consumer yet** (C14) |

The two custom frame-generation pixel shaders are preserved text-for-text even though their stage
is unported. `renderer/crates/native/src/blit.rs` no longer holds any HLSL: it maps a
`BlitVariant` to a `ShaderId` and compiles the catalog text with `D3DCompile`, exactly as before
(same bytes to the compiler). The shared HDR prelude is **not** a separate catalog row: the
oracle's `kHdrPrelude + body` concatenation is the translation unit it compiles, and embedding that
whole text per HDR row means the catalog's bytes are the compiled bytes. `tests/parity.rs`
re-derives the split and checks it.

### 2.5 Checked-in DXIL blobs (unported, no generator, pinned)

| Pending row | C++ array | Bytes | SHA-256 of array bytes | Disposition |
|---|---|---|---|---|
| `rt_shadow_fallback_lib` | `g_rtShadowLib` (`rt_shadow_bytes.h`) | 8,640 | `9d938801238f9de7b72d8d5fc16ef3e14dcaf9c0b63a0618c02bf9435393153f` | `Dropped` → superseded by `rt_sun_cone_shadow` |
| `dxr_smoke_lib` | `g_dxrSmokeLib` (`dxr_shader_bytes.h`) | 5,188 | `67f8494e2a7fc2234d72b524a44851c07fdee091d6b66a8da969fe7031ada607` | `ReplaceOrDrop` |
| `dxr_demo_lib` | `g_dxrDemoLib` (`dxr_demo_bytes.h`) | 8,440 | `5f30430787c1756ab7e3d170d043532f01f44ca2226fb3a0ce63f36ebd4352c6` | `ReplaceOrDrop` (has an `AnyHit` export) |

These are **pins**, not copies: `PendingPin::DxilBytes` records the decoded-byte length and
SHA-256, and `tests/parity.rs` re-parses the committed `0x..` array and re-computes both. Each
header is compiler output — it opens with the captured FXC dump (`#if 0` + `; shader hash:`) — and
neither `embed-hlsl.ps1` nor `embed-nrc.ps1` names a blob symbol, so no committed generator exists.
The rule is **replace** (compile the equivalent from authored HLSL in `dx12host`) **or drop**;
hand-editing a `*_bytes.h` is exactly the unreproducible-source failure the catalog exists to
detect. `rt_shadow_fallback_lib` is to be dropped (the Rust mask compiles the authored library and
skips the dispatch with a WARN on failure; the degraded hard-shadow path does not survive). The
four `native/shaders/{fixed,mine,new,sun_cone_test}.{asm,dxil}` files are scratch artifacts and
remain deliberately uncatalogued.

### 2.6 Not catalogued by design

* `native/tests/debug_probe.hlsl` — harness-only diagnostic raygen.
* Paths A/B (vanilla `RenderPipeline` and shader packs) — HLSL text is produced by Java at run
  time; the W3 bridge hashes it per compiled variant.
* `native/shaders/*.asm|*.dxil` scratch artifacts.

---

## 3. Pending / SourceOnly / unported summary

`PENDING_SHADERS` is **6** (was 15 before the follow-up); `ALL_SHADERS` is **22** (was 13).
`CompilePath::SourceOnly` is **unused** (0 rows). Each pending row now carries a
`PendingDisposition` and a re-derivable `PendingPin`, so "pending" no longer hides two very
different states.

| Category | Count | Status |
|---|---|---|
| Blit/HUD/HDR/CAS/custom-FG literals | 9 | **retired** — authored `.hlsl` rows, byte-identical to the oracle (VS intentionally different); extracted by the follow-up (§4.5) |
| Inline compute oracle references | 3 | `rt_gbuffer_cs`, `rt_hand_denoise_spatial_cs`, `rt_hand_denoise_temporal_cs`; `PendingDisposition::AuthoredRewrite` — the stages are ported as documented rewrites (`RtGbuffer`, `HandDenoiseSpatial`, `HandDenoiseTemporal`), the C++ literals are pinned oracle references and are never copied |
| Embedded DXIL blobs | 3 | `ReplaceOrDrop`/`Dropped`, each pinned by decoded bytes; no generator |

No catalogued stage is missing a Rust implementation. The pending list is now exactly "text the
catalog must never own" (a second copy of an already-ported oracle literal) plus "binary blobs with
no generator" — not "feature not ported" and not "source W7 would lose".

---

## 4. Drift found and fixed

### 4.1 NRC generated-header body hash was wrong (catalog/test/docs)

The previous test parser dropped every line that was exactly `)NzRcGi"`; because three chunk
openers put the delimiter on its own line, it also silently dropped the newline after those
openers. That produced a body of 1,278 lines hashing to `a3d64df8…`, which was recorded in
`ShaderDesc::cpp_body_sha256` and repeated in `SHADERS.md` as a 25-line stale delta.

The exact C++ literal body is **1,281 lines** and hashes to **`eba62f2b…`** — i.e. the header's
recorded `source sha256` is correct for the body it embeds. The header is a *self-consistent older
revision*, 22 lines short of the current 1,303-line source (24 lines removed, 2 one-line
`pred = max(...)` replacements added; the three 2026-12-11 sanitize/clamp blocks). Fixes:

* `tests/catalog.rs`: exact raw-literal extraction; pinned `1281` lines, `22`-line delta, body
  hash `eba62f2b…`, and `sha(body) == recorded`.
* `catalog.rs`: `NrcGi::cpp_body_sha256 = None` (recording and body agree), notes corrected.
* `SHADERS.md` §7/§8/§10 corrected.

`tests/parity.rs` now enforces for every generated header that its recorded hash equals the
SHA-256 of the exact body it embeds, and that an in-sync header's body (minus the generator's one
leading formatting newline) equals the authored source.

### 4.2 Capture MV shader was outside the catalog

`renderer/crates/ffx/shaders/mv_cs.hlsl` was a code-identical port of `kMvShader`, compiled
separately by `redstone-ffx/build.rs` with `cs_6_0 -E main`, while the catalog still listed
`mv_cs` as a pending C++-only shader. That is exactly the "two sources of truth" the catalog
exists to prevent. Fixes:

* moved the source to `renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl` (the path
  `PORTING-MANIFEST-ffx.md` §10 already named);
* added `ShaderId::MvCs` (`cs_6_0`, `-E main`, BuildTimeDxc) and a `build.rs` spec;
* `redstone-ffx` no longer compiles a shader: `capture.rs` looks the artifact up with
  `find_shader_entry(ShaderId::MvCs, "main")`, preserving the typed `ShaderUnavailable` path;
* removed the `mv_cs` pending row (15 pending).

The C++ oracle compiles this shader as `cs_5_1` with `D3DCompile`; the Rust port compiles
`cs_6_0` DXIL, as the FFX capture pipeline already did. That profile choice is now recorded in the
catalog row and tested.

### 4.3 Dead duplicate HLSL snapshots

`renderer/crates/rt/src/dxr/smoke.hlsl` and `renderer/crates/rt/src/sun_mask.hlsl` were exact
copies of the catalog sources, unreferenced by any Rust code after W4.2. They were deleted;
`RT.md` now points at the catalog path. `tests/parity.rs` fails if any `.hlsl` under `renderer/`
has no `ALL_SHADERS` row.

### 4.4 Documentation counts

`SHADERS.md` said "PENDING_SHADERS, 19" in the §3 heading while the body and tests said 16, and
its §2 table omitted the four post-W4.7 authored rows. Counts, rows, NRC numbers and test counts
are now consistent with the catalog.

### 4.5 Follow-up: the present family moved into the catalog (`swarm/shader-followup`)

The W6 audit left the nine blit/HUD/HDR10/CAS/custom-FG rows pending because their text lived in
two places at once: the frozen C++ literals in `native/src/dx12_blit_shaders.h` and inline Rust
`concat!` constants in `redstone-native::blit`. That is the same two-sources defect §4.2 fixed for
the capture MV shader, and it meant deleting `native/` would lose the frame-generation texts
entirely. Fixes:

* **Nine authored `.hlsl` files** under `renderer/crates/shaders/hlsl/`: `blit_vs`, `blit_ps`,
  `blit_hud_ps`, `blit_sharpen_ps`, `blit_hdr_ps`, `blit_hdr_sharpen_ps`, `blit_hdr_hud_ps`,
  `framegen_ps`, `framegen_hdr_ps`. The eight pixel bodies are **byte-identical** to the oracle
  translation unit (the three HDR files inline `kHdrPrelude`, matching what `initBlitPipeline`
  compiles); `blit_vs` keeps the port's intentional fullscreen-triangle VS. Byte equality was
  verified both ways: each file's SHA-256 was compared against a parse of the C++ literal, and
  `tests/parity.rs` now re-derives it from the frozen header on every run.
* **Nine `ShaderDesc` rows** (`BlitVs`, `BlitPs`, `BlitHudPs`, `BlitSharpenPs`, `BlitHdrPs`,
  `BlitHdrSharpenPs`, `BlitHdrHudPs`, `FrameGenPs`, `FrameGenHdrPs`), all
  `CompilePath::RuntimeD3DCompile` with `vs_5_1`/`ps_5_1`, entry `main`. They are deliberately
  **not** build specs: DXC has no SM 5.1 target, and re-targeting them to `ps_6_0` would change
  the compiled bytes relative to the oracle. `tests/parity.rs` proves no DXBC row ever appears in
  the build-time artifact table (which stays at 20 artifacts over 14 sources).
* **`blit.rs` now consumes the catalog**: the seven inline constants and
  `compose_pixel_shader` are gone; `pixel_shader_id(variant)` maps the six PSO variants to
  `BlitPs`/`BlitHudPs`/`BlitSharpenPs`/`BlitHdrPs`/`BlitHdrSharpenPs`/`BlitHdrHudPs` and the VS is
  `source(ShaderId::BlitVs)`. The bytes handed to `D3DCompile` are unchanged; `redstone-native`
  gained a `redstone-shaders` dependency (path-only, no new external crates).
* **Nine pending rows deleted**, and the six that remain gained a `PendingDisposition` plus a
  content pin (`PendingPin::CppText` / `PendingPin::DxilBytes`). `PendingShader::todo` became
  `follow_up` because three rows are permanent oracle references, not work items.
* **Tests updated**: `blit_family_is_extracted_byte_for_byte` (new),
  `embedded_dxil_blobs_are_catalogued_and_pinned` (bytes pinned and parsed),
  `pending_categories_and_source_only_are_pinned` (22/6, 3+3 split), plus the catalog contract
  tests (`authored_sources_split_between_dxil_and_dxbc`, size floors, duplicate-hash allowance for
  the legitimately identical `blit_ps`/`blit_hud_ps` pair).

Net effect for W7: no `PENDING_SHADERS` row names a text that exists only in `native/`. The three
`.hlsl` files still read from `native/shaders/` (`include_str!`) are moved by W7's documented
partial-cutover step; the present/RT/NRC sources are already inside `renderer/`.

---

## 5. Build-time DXC artifacts (CPU only)

`redstone-shaders/build.rs` compiled 20 artifacts from 14 sources. Every `BakedArtifact` now
records `target`, the exact `-D` set, the FNV-1a 64 source hash and the compiler version;
`tests/parity.rs` asserts:

* `target == catalog target`: `lib_6_3` for the RT libraries, `cs_6_0` for the compute passes,
  `cs_6_5` for NRC;
* `entry`: empty for library compiles; a catalog entry name for every per-entry compile
  (`CSMain` for RR/G-buffer/hand, `main` for MV, the seven `Nrc*` names for NRC);
* `defines == runtime_defines(id, sun_cone)` (shipped sun-cone `(4, 0.2670°, dynamic)`,
  `RT_LIGHT_MAX=8`, `RT_SKY_DEPTH_EPS=3e-4` for radiance, empty elsewhere);
* `source_fnv1a64 == hash(id)`, so the compiler read the same text the catalog embeds;
* the artifact table's `(ShaderId, entry)` set equals the catalog plan, exactly 20 rows.

| Artifact | Target | Entry | Bytes | SHA-256 (artifact; DXC 1.9.2602.17) |
|---|---|---|---|---|
| `dxr_smoke` | lib_6_3 | — | 5,452 | `f0050cc80d312a8cc2f45039feccad837cd824294350ee26920b50cca7a59de1` |
| `sun_mask_probe` | lib_6_3 | — | 5,808 | `9f5aa45c0c7a01bcff575a5875eed6c58d2d4c69780acbd9e9fe270e003e3184` |
| `rt_sun_cone_shadow_shipped` | lib_6_3 | — | 10,348 | `10eb6d5d00425a085edc6ec3b448e8d8432367adb2ac2b9c87cf3e42dbe877ef` |
| `rt_lighting_shipped` | lib_6_3 | — | 13,144 | `8d224904b95d6c1c0be72d4533a6a3e00277ae89be999b24934dc06b792a1c91` |
| `rt_reflections_shipped` | lib_6_3 | — | 9,412 | `f4436189ea527208eba8032df0cc93af4f7cb18974012341142d41efe87af302` |
| `rt_gbuffer` | cs_6_0 | CSMain | 11,688 | `14dcb44ae1397a52d8af4a74dfe2804dd5501fe9087e0a661dcc5a964529c509` |
| `rt_surface_class` | lib_6_3 | — | 7,932 | `812887f7207d2aa4e527c099e9d774d59965991ec3da413aed7802836035fe18` |
| `rr_prepare` | cs_6_0 | CSMain | 8,588 | `cd1a4b8bac9726f348719c5c10a0b491efe17823328bfab147880c90bade4e74` |
| `rr_gbuffer_prepare` | cs_6_0 | CSMain | 4,828 | `5749dbc54795e3c03d69b88f1b3637ce89b3848f6de729cffc19100c57ad4d36` |
| `rr_gbuffer_resolve` | cs_6_0 | CSMain | 5,372 | `ad10d7bb4718d98f914240ea15284ac3331324ff740b60c31f66ea84f28a4e7a` |
| `rt_hand_denoise_spatial` | cs_6_0 | CSMain | 5,688 | `f9de14a4b282d6ca3d797e96f5076768b0e2189ec2ee301f14c3a480092b5e56` |
| `rt_hand_denoise_temporal` | cs_6_0 | CSMain | 5,976 | `70ee59aa579601fd9ce5d2df67838f341cbe7e0420c42c1e1766bf5254e39685` |
| `mv_cs` | cs_6_0 | main | 5,084 | `17007291f388776766c92a917e6b4cae98f33e78c47ba0692e64da694168e12a` |
| `nrc_gi_clear_counters` | cs_6_5 | NrcClearCounters | 4,396 | `ecb3ef08df9ea5c87f2d0621870d966feaa86b4895a0ee30e2edc5a8408619e9` |
| `nrc_gi_emit_grid` | cs_6_5 | NrcEmitGrid | 9,852 | `a3b6c84f32045d961bc9800abf41c5a87e642798023cf6631a74b818768e6da2` |
| `nrc_gi_trace_samples` | cs_6_5 | NrcTraceSamples | 13,356 | `bb912c15d2e156a22b7af393bf157df3fa00de9b82d78ffa6782b479bd74d1bb` |
| `nrc_gi_metric` | cs_6_5 | NrcMetric | 7,828 | `8ce3650d921895acc9f37ba754a6ac56273af88fc20de5dde861e967dc2af46b` |
| `nrc_gi_copy_predictions` | cs_6_5 | NrcCopyPredictions | 4,932 | `2fa05714a0d663ed312226020af3b7b026427386c1b7c2dc2574ce177becabb3` |
| `nrc_gi_gi_calib` | cs_6_5 | NrcGiCalib | 9,336 | `7176a27e46667a19e2b36e2ca84018c465f472c8cfc49a0944ecc59d8ed3fb80` |
| `nrc_gi_gi_modulate` | cs_6_5 | NrcGiModulate | 13,448 | `572b73656855dcb9c72d208ffba099809ecb4458cae3e5813e620f8432259aba` |

Total 152,932 B. `dxc.exe -dumpbin` confirms the entry function of every compute artifact
(`NrcClearCounters`, …, `CSMain`, `main`) and the library exports (`RayGen`/`RadianceRayGen`/
`ReflectionRayGen`, `ClosestHit`, `Miss`). The NRC artifact sizes match the oracle's runtime
compiles for five of seven entries; `NrcGiCalib`/`NrcGiModulate` differ by +44/+236 B with this
DXC version, inside the test's ±10 % band.

**Determinism:** a `cargo clean -p redstone-shaders` + rebuild produced byte-identical artifacts
(all 19 SHA-256 values unchanged), so the recorded hashes are reproducible on this toolchain.

**The follow-up added no artifact.** The nine new catalog rows are SM 5.1 DXBC compiled at run
time by `D3DCompile` (§4.5), so the build-time table is still 20 artifacts over 14 sources. The
parity test asserts that no `RuntimeD3DCompile` row appears in `baked_artifacts()` in either the
DXC-present or DXC-absent build, which is what makes "the blit family is not silently re-targeted
to SM 6.0" a checked fact rather than a comment.

---

## 6. Verification run

W6 audit run (branch `swarm/shader-audit`) and the follow-up re-run on `swarm/shader-followup`.
CPU only: no client, no GPU, no lease, no GPU test executed (`redstone-native`'s two device tests are
`#[ignore]`d).

```text
cargo fmt --all -- --check                                       clean
cargo test -p redstone-shaders
  26 unit + 12 catalog integration + 8 parity integration + 1 doctest = 47 passed, 0 failed
cargo clippy -p redstone-shaders --all-targets -- -D warnings    clean
cargo clippy -p redstone-native --all-targets -- -D warnings     clean
cargo check --workspace                                          clean
cargo test -p redstone-native --lib blit                         14 passed, 2 ignored (GPU lease)
```

The follow-up's extraction evidence: the nine `.hlsl` files were written from the parsed C++
literals and SHA-256-compared before the tests changed (8/8 pixel bodies byte-identical; `blit_vs`
differs by exactly the intentional fullscreen-triangle body), and `tests/parity.rs` now re-derives
the same comparison from `native/src/dx12_blit_shaders.h` on every run. `PENDING_SHADERS` went
**15 → 6** (nine blit/HUD/HDR/CAS/custom-FG rows retired; three authored-rewrite oracle references
and three DXIL blobs remain, each with a disposition and a re-derived pin).

The parity tests need no GPU, no `dxcompiler.dll` at test time (the build script already ran) and
no Minecraft. A machine without DXC still passes: the artifact table is empty and the parity test
asserts the catalog contract without artifacts (the existing `redstone-ffx` typed-error path
covers the runtime).

---

## 7. Remaining work (explicit, not hidden)

1. **Blit family catalog extraction — done (§4.5).** Nine authored rows, byte-checked against the
   frozen literals, zero blit-family pending rows.
2. **Custom frame-generation behaviour.** `framegen_ps`/`framegen_hdr_ps` are catalogued and
   byte-pinned but have **no Rust consumer**: the legacy linear interpolator is manifest-core C14
   and unscheduled. Text is safe for W7; the behaviour is not ported.
3. **Drop/replace embedded DXIL.** `rt_shadow_bytes.h` is to be deleted; the DXR smoke/demo blobs
   need a `dx12host` compile from authored HLSL or removal. They are catalogued, pinned by decoded
   bytes, never embedded, and never hand-edited (§2.5).
4. **Regenerate `native/src/nrc_gi_hlsl.h`** from the current `native/shaders/nrc_gi.hlsl`
   (C++-owner action; `native/` is frozen for port work). This audit pins the current stale body so
   the regeneration is visible: `cpp_sha256`/recorded and body will both move to `ba30a880…`.
5. **Artifact provenance logging** (optional): the `BakedArtifact` fields make it cheap to log
   `target`/`entry`/`source_fnv1a64` alongside the existing `dxc` version when a baked artifact is
   bound; no runtime change was made in this audit.
6. **W7 must extend its provenance guard.** `tests/parity.rs` and `tests/catalog.rs` read
   `native/` directly to re-derive the pins (including the new blit/DXIL ones). The W7 dry-run
   already skips the C++-dependent assertions when `REDSTONE_CPP_ORACLE_ROOT` points at a tag
   worktree; the new `blit_family_is_extracted_byte_for_byte` and
   `embedded_dxil_blobs_are_catalogued_and_pinned` tests must join that guard (or the blast-radius
   fixture) so the Rust-only tree stays green without leaving the provenance checks silently
   disabled.

---

## 8. Cherry-pick readiness

The W6 audit landed on `swarm/shader-audit` (catalog/parity fix + this report). The follow-up is one
additional commit on `swarm/shader-followup` (base `c8d59a7`): present-family extraction,
`PENDING_SHADERS` 15 → 6, catalog pins/dispositions, and this report's §2.4/§3/§4.5/§5/§7 updates.

Files touched by the follow-up (all under `renderer/`; **no** `native/` or Java changes):

* `renderer/crates/shaders/hlsl/{blit_vs,blit_ps,blit_hud_ps,blit_sharpen_ps,blit_hdr_ps,blit_hdr_sharpen_ps,blit_hdr_hud_ps,framegen_ps,framegen_hdr_ps}.hlsl`
  (new; byte-identical to the frozen literals except the intentional fullscreen-triangle VS)
* `renderer/crates/shaders/src/{catalog.rs,lib.rs}` (9 `ShaderDesc` rows, `PendingDisposition`,
  `PendingPin`, `follow_up`)
* `renderer/crates/shaders/tests/{catalog.rs,parity.rs}` (re-derived pins, extracted-family and
  DXIL-byte tests)
* `renderer/crates/native/{Cargo.toml,src/blit.rs}` (consume the catalog instead of inline text)
* `renderer/Cargo.lock` (one path-dependency edge: `redstone-native → redstone-shaders`)
* `renderer/docs/{SHADERS.md,JNI-BRIDGE.md,SHADER-PARITY-AUDIT-2026-12-14.md}`

Expected conflicts: low on the catalog/tests (additive plus the pending-row deletion). The only
runtime-file edit is `redstone-native::blit`, where the seven constants disappear and
`pixel_shader_id` is introduced: behavior-preserving (the same bytes reach `D3DCompile`), verified
by the native `blit::tests` and `tests/parity.rs`, not by a GPU run. `catalog.rs` conflicts should
be resolved by re-running the tests: every count and pin is asserted.
