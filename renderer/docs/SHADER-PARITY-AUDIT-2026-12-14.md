# Shader parity audit — frozen C++ oracle vs Rust catalog/artifacts

Date: 2026-12-14
Branch: `swarm/shader-audit` (worktree `mc-redstone-dx12-swarm/shader-audit`)
Scope: `native/` (frozen C++ reference) ↔ `renderer/crates/shaders` (catalog + build-time DXIL)
Constraint: CPU DXC only; no client, GPU, lease, or `native/`/Java edits.

This audit answers one question: **can the Rust tree silently run a different shader than the
frozen C++ tree?** It maps every C++ HLSL source/literal/blob to a catalog tier, re-derives every
recorded hash, and checks the build-time DXIL artifacts against the catalog's profile/entry/define
contract. The drift it cannot eliminate is listed as an explicit, tested follow-up rather than an
unknown.

Machine: DXC `dxcompiler.dll: 1.9(5184-21d28f72)(1.9.2602.17) - 1.9.2602.17 (21d28f727)`,
Rust 1.100.0, Windows Kits 10.0.26100.0 x64 `dxc.exe`. All compiles are CPU-only.

---

## 1. Verdict

| Question | Result |
|---|---|
| Every authored `.hlsl` in `native/shaders/` has a Rust catalog row | **Yes** — 4/4 (3 embedded directly, NRC as the pinned byte-identical copy) |
| Every generated C++ `*_hlsl.h` recording matches the body it embeds | **Yes** — 4/4 (the NRC header is stale vs the current source but self-consistent) |
| Every C++ inline shader literal has a Rust counterpart | **Yes, with 4 documented states** — 3 RR verbatim, MV code-identical, 2 guide/denoise deliberate rewrites, 9 blit-family pending rows (10 literals incl. the shared HDR prelude) implemented as inline Rust (6 byte-identical bodies + 1 intentional VS) |
| Every checked-in DXIL blob is accounted for | **Yes, unported** — 3 `EmbeddedDxil` pending rows, no generator |
| `CompilePath::SourceOnly` still in use | **No** — zero authored/pending rows |
| Build-time DXC profile/entry/defines/source identity match the catalog | **Yes** — 19/19 artifacts, asserted by `tests/parity.rs` |
| Drift is detectable without a GPU | **Yes** — `cargo test -p redstone-shaders` (25 unit + 12 catalog + 8 parity + 1 doctest) |

Two real defects were found and fixed: **the NRC header-body hash in the catalog was a
test-parser artifact**, and **the capture MV shader was compiled outside the catalog entirely**.
The remaining gaps are unported work (blit catalog extraction, two frame-generation shaders,
three diagnostic DXIL blobs), not silent divergence.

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
| `rr_gbuffer_prepare` | `.../rr_gbuffer_prepare.hlsl` | `44eb7d598cea710202b1a261cd0bdda6a7f31c84ad1a04db6b366d12a2c4fc26` | 2,446 / 65 | verbatim `kGbPrepareShader`, `main`→`CSMain` |
| `rr_gbuffer_resolve` | `.../rr_gbuffer_resolve.hlsl` | `3a8301e601865f960403bb75b36a0288cdebc8f7e967fee3538e68b3fa86633d` | 3,732 / 83 | verbatim `kGbResolveShader`, `main`→`CSMain` |
| `dxr_smoke` | `.../dxr_smoke.hlsl` | `ac12249aa5d171f9c40076dec466edfc9fc709cede2079045071ea21c14d4346` | 2,192 / 64 | moved out of `redstone-rt` in W4.2; no C++ `.hlsl` |
| `sun_mask_probe` | `.../sun_mask_probe.hlsl` | `a0c77e759dd7be3c89d52b8de37519f733da90c36e59bce8e275c44958bc51e3` | 2,018 / 62 | diagnostic self-test; no C++ `.hlsl` |
| `rt_gbuffer` | `.../rt_gbuffer.hlsl` | `14c2dd5d9cce14e747e78c12431e6e5e705cef8ef30c0eb62192f856af29e62b` | 11,760 / 243 | **deliberate rewrite** of `kGbufShader` (W4.7; fixes merged-table UAV base) |
| `rt_hand_denoise_spatial` | `.../rt_hand_denoise_spatial.hlsl` | `dda5c43e90849105a5cd02f6f7c49b0260c83037c256ff2763fe3fd9e4cba946` | 4,618 / 106 | **deliberate rewrite** of `kCbuffer+kSpatialShader` (W4.8) |
| `rt_hand_denoise_temporal` | `.../rt_hand_denoise_temporal.hlsl` | `41ff80f34a8f1b3f5244e075f12fc24b8178af50722727b2b59b32ed6bcf1952` | 4,487 / 103 | **deliberate rewrite** of `kCbuffer+kTemporalShader` (W4.8) |
| `mv_cs` | `.../hlsl/ffx/mv_cs.hlsl` | `f990af68f267ee9d1ffb909d094afc0883036d0ef17976331006536072f7023a` | 1,535 / 49 | **code-identical** port of `kMvShader`; comments translated, `uint2` warning comment dropped |

The two guide/denoise rewrites and the three RR verbatim extractions are distinct on purpose:
the RR text is the oracle's (only the entry name changed), the guide/denoise ports fix the
oracle's descriptor-table bug and are documented as such in the catalog notes and `RT.md`.

### 2.3 Inline C++ literals (`const char* k... = R"(...)`) — all 8 accounted for

| C++ file / symbol | Rust counterpart | Test |
|---|---|---|
| `fsr_ray_regeneration.cpp`: `kPrepareShader`, `kGbPrepareShader`, `kGbResolveShader` | `RrPrepare`, `RrGbufferPrepare`, `RrGbufferResolve` | exact equality after `main`→`CSMain`; both SHA-256s pinned |
| `ngx_dlss_render.cpp`: `kMvShader` | `MvCs` (catalog) | code lines equal; C++ vs Rust SHA-256 pinned |
| `rt_gbuffer.cpp`: `kGbufShader` | `RtGbuffer` (catalog) + `rt_gbuffer_cs` (pending oracle ref) | both hashes pinned; sources deliberately differ |
| `rt_hand_denoise.cpp`: `kCbuffer`, `kSpatialShader`, `kTemporalShader` | `HandDenoiseSpatial`, `HandDenoiseTemporal` (catalog) + two pending oracle refs | both sides' hashes pinned; sources deliberately differ |

### 2.4 Blit / HUD / HDR10 / CAS / custom frame generation — 10 literals in `dx12_blit_shaders.h`

Six ported bodies are **byte-identical** to the Rust `native/src/blit.rs` constants:

| Rust constant | Oracle symbol |
|---|---|
| `FULLSCREEN_PS` | `kBlitPS` (also identical to `kBlitHudPS`) |
| `SHARPEN_PS` | `kBlitSharpenPS` |
| `HDR_PRELUDE` | `kHdrPrelude` |
| `HDR_PS` | `kBlitHdrBody` |
| `HDR_SHARPEN_PS` | `kBlitHdrSharpenBody` |
| `HDR_HUD_PS` | `kBlitHdrHudBody` |

`FULLSCREEN_VS` is the one intentional difference: the port draws a fullscreen triangle from
`SV_VertexID` instead of consuming the oracle's POSITION/TEXCOORD quad. The two custom
frame-generation pixel shaders (`kFrameGenPS`, `kFrameGenHdrPS`) have **no** Rust implementation
(the legacy CPU interpolator is manifest-core C14); their pending rows remain.

### 2.5 Checked-in DXIL blobs (unported, no generator)

| Pending row | C++ array | Bytes | SHA-256 of array bytes |
|---|---|---|---|
| `rt_shadow_fallback_lib` | `g_rtShadowLib` (`rt_shadow_bytes.h`) | 8,640 | `9d938801238f9de7b72d8d5fc16ef3e14dcaf9c0b63a0618c02bf9435393153f` |
| `dxr_smoke_lib` | `g_dxrSmokeLib` (`dxr_shader_bytes.h`) | 5,188 | `67f8494e2a7fc2234d72b524a44851c07fdee091d6b66a8da969fe7031ada607` |
| `dxr_demo_lib` | `g_dxrDemoLib` (`dxr_demo_bytes.h`) | 8,440 | `5f30430787c1756ab7e3d170d043532f01f44ca2226fb3a0ce63f36ebd4352c6` |

`rt_shadow_fallback_lib` is to be dropped (the Rust mask compiles the authored library);
`dxr_smoke_lib`/`dxr_demo_lib` are diagnostic-only with an `#if 0` asm dump and no committed
generator. The four `native/shaders/{fixed,mine,new,sun_cone_test}.{asm,dxil}` files are scratch
artifacts and remain deliberately uncatalogued.

### 2.6 Not catalogued by design

* `native/tests/debug_probe.hlsl` — harness-only diagnostic raygen.
* Paths A/B (vanilla `RenderPipeline` and shader packs) — HLSL text is produced by Java at run
  time; the W3 bridge hashes it per compiled variant.
* `native/shaders/*.asm|*.dxil` scratch artifacts.

---

## 3. Pending / SourceOnly / unported summary

`PENDING_SHADERS` is **15** after retiring `mv_cs`; `ALL_SHADERS` is **13**.
`CompilePath::SourceOnly` is **unused** (0 rows).

| Category | Count | Status |
|---|---|---|
| Blit/HUD/HDR/CAS/custom-FG literals | 9 | 6 bodies byte-identical inline; VS intentionally different; 2 frame-gen shaders unported; `.hlsl` extraction still W6 |
| Inline compute oracle references | 3 | `rt_gbuffer_cs`, `rt_hand_denoise_spatial_cs`, `rt_hand_denoise_temporal_cs`; the stages are ported (rewrites), the C++ literals remain the oracle reference |
| Embedded DXIL blobs | 3 | unported; `rt_shadow` drop, DXR diagnostics replace-or-drop |

No catalogued stage is missing a Rust implementation. The pending list is now "text not owned by
the catalog", not "feature not ported".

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

---

## 5. Build-time DXC artifacts (CPU only)

`redstone-shaders/build.rs` compiled 19 artifacts from 13 sources. Every `BakedArtifact` now
records `target`, the exact `-D` set, the FNV-1a 64 source hash and the compiler version;
`tests/parity.rs` asserts:

* `target == catalog target`: `lib_6_3` for the RT libraries, `cs_6_0` for the compute passes,
  `cs_6_5` for NRC;
* `entry`: empty for library compiles; a catalog entry name for every per-entry compile
  (`CSMain` for RR/G-buffer/hand, `main` for MV, the seven `Nrc*` names for NRC);
* `defines == runtime_defines(id, sun_cone)` (shipped sun-cone `(4, 0.2670°, dynamic)`,
  `RT_LIGHT_MAX=8`, `RT_SKY_DEPTH_EPS=3e-4` for radiance, empty elsewhere);
* `source_fnv1a64 == hash(id)`, so the compiler read the same text the catalog embeds;
* the artifact table's `(ShaderId, entry)` set equals the catalog plan, exactly 19 rows.

| Artifact | Target | Entry | Bytes | SHA-256 (artifact; DXC 1.9.2602.17) |
|---|---|---|---|---|
| `dxr_smoke` | lib_6_3 | — | 5,452 | `f0050cc80d312a8cc2f45039feccad837cd824294350ee26920b50cca7a59de1` |
| `sun_mask_probe` | lib_6_3 | — | 5,808 | `9f5aa45c0c7a01bcff575a5875eed6c58d2d4c69780acbd9e9fe270e003e3184` |
| `rt_sun_cone_shadow_shipped` | lib_6_3 | — | 10,348 | `10eb6d5d00425a085edc6ec3b448e8d8432367adb2ac2b9c87cf3e42dbe877ef` |
| `rt_lighting_shipped` | lib_6_3 | — | 13,144 | `8d224904b95d6c1c0be72d4533a6a3e00277ae89be999b24934dc06b792a1c91` |
| `rt_reflections_shipped` | lib_6_3 | — | 9,412 | `f4436189ea527208eba8032df0cc93af4f7cb18974012341142d41efe87af302` |
| `rt_gbuffer` | cs_6_0 | CSMain | 10,272 | `eb939378e0f1611852f49c1a0d47f2825348664a00dbf69ecb2d6c2dd09619e4` |
| `rr_prepare` | cs_6_0 | CSMain | 8,588 | `cd1a4b8bac9726f348719c5c10a0b491efe17823328bfab147880c90bade4e74` |
| `rr_gbuffer_prepare` | cs_6_0 | CSMain | 4,780 | `c20c7fb0978da60ebd1e5383c82dea05872662d16141bef1caeda17dba542c29` |
| `rr_gbuffer_resolve` | cs_6_0 | CSMain | 5,232 | `f0ff2391425eea8776a13798867d220363c2641dcb54061226db8b466d946203` |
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

---

## 6. Verification run

```text
cargo test -p redstone-shaders
  25 unit + 12 catalog integration + 8 parity integration + 1 doctest = 46 passed, 0 failed
cargo clippy -p redstone-shaders --all-targets -- -D warnings   clean
cargo clippy -p redstone-ffx --all-targets -- -D warnings       clean
cargo check -p redstone-ffx                                     clean
cargo check --workspace                                         clean
cargo test -p redstone-ffx --no-run                             clean (all test targets compile)
cargo fmt -p redstone-shaders / -p redstone-ffx --check         clean
```

The parity tests need no GPU, no `dxcompiler.dll` at test time (the build script already ran) and
no Minecraft. A machine without DXC still passes: the artifact table is empty and the parity test
asserts the catalog contract without artifacts (the existing `redstone-ffx` typed-error path
covers the runtime).

---

## 7. Remaining work (explicit, not hidden)

1. **Blit family catalog extraction.** Move the six ported bodies + the fullscreen VS from
   `native/src/blit.rs` into `renderer/crates/shaders/hlsl/blit*.hlsl`, add `ShaderDesc` rows with
   `vs_5_1`/`ps_5_1`, and delete the nine pending rows. `tests/parity.rs` already pins the text, so
   the extraction can be mechanical; the current pending rows are accurate about the state.
2. **Custom frame-generation shaders.** `framegen_ps`/`framegen_hdr_ps` are unported (legacy CPU
   interpolator); they stay pending until that stage is scheduled.
3. **Drop/replace embedded DXIL.** `rt_shadow_bytes.h` is to be deleted; the DXR smoke/demo blobs
   need a `dx12host` compile or removal. They are catalogued, never embedded.
4. **Regenerate `native/src/nrc_gi_hlsl.h`** from the current `native/shaders/nrc_gi.hlsl`
   (C++-owner action; `native/` is frozen for port work). This audit pins the current stale body so
   the regeneration is visible: `cpp_sha256`/recorded and body will both move to `ba30a880…`.
5. **Artifact provenance logging** (optional): the new `BakedArtifact` fields make it cheap to log
   `target`/`entry`/`source_fnv1a64` alongside the existing `dxc` version when a baked artifact is
   bound; no runtime change was made in this audit.

---

## 8. Cherry-pick readiness

Branch `swarm/shader-audit`, one commit on `ea3c773`: catalog/parity fix + audit report
(`git log`; amend the report into this commit if you cherry-pick).
Files touched (all under `renderer/`; **no** `native/` or Java changes):

* `renderer/crates/shaders/{build.rs,src/artifacts.rs,src/catalog.rs,tests/catalog.rs,tests/parity.rs}`
* `renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl` (moved from `renderer/crates/ffx/shaders/mv_cs.hlsl`)
* `renderer/crates/ffx/{build.rs,src/capture.rs}`
* `renderer/crates/rt/src/{dxr/smoke.hlsl,sun_mask.hlsl}` (deleted dead duplicates)
* `renderer/docs/{SHADERS.md,RT.md,SHADER-PARITY-AUDIT-2026-12-14.md}`

Expected conflicts: low. The only cross-crate runtime edit is `redstone-ffx::capture` switching
from `include_bytes!` to `find_shader_entry`; it is a 4-line behavior-preserving change (same
artifact, same `ShaderUnavailable` fallback). `catalog.rs`/`tests/catalog.rs` are additive except
for the NRC correction and the `mv_cs` pending-row removal. The dead `.hlsl` deletions are files
no code references.
