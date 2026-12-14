# Shader catalog and embedding (`redstone-shaders`)

Status: **W1 deliverable, extended by W4.2, the W5.4 NRC resync, the W5.6 RR shader
extraction, the W6 shader-parity audit, its same-day follow-up extraction and the W7
cutover** (2026-12-14, `swarm/w7-merge`, refreshed as `swarm/w7-refresh`, final candidate
`swarm/w7-final`). This document is the
contract for
`renderer/crates/shaders`; the C++ tree at tag `cpp-reference-2026-12-13` is the
behavioural oracle and is read-only — W7 deleted it from the working tree, so its files
are reached only through a tag checkout (`REDSTONE_CPP_ORACLE_ROOT`). Read alongside
`renderer/README.md`, `renderer/docs/PORTING-MANIFEST-support.md` §4,
`renderer/docs/PORTING-MANIFEST-rt.md` §6 and `renderer/docs/PORTING-MANIFEST-ffx.md` §10.

The W6 parity audit (`renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md`) re-derived every recorded
hash and the C++ literal inventory; `tests/parity.rs` is the executable form of that audit. The
follow-up (§4.5 of the audit) moved the nine blit/HUD/HDR10/CAS/custom-frame-generation rows into
authored `.hlsl`; W7 moved the last three RT libraries out of `native/shaders/`. Every authored
source now lives under `renderer/crates/shaders/hlsl/`, so **no pending row names a text that
exists only in `native/`**, and the oracle-dependent assertions print a skip note instead of
passing silently when no tag checkout is available.

The crate knows **which shaders exist, where their source lives, how each is compiled, and what content
hash it**. It embeds the authored HLSL and hashes it. **W4.2 added `build.rs`**: the DXIL libraries are
compiled at build time by `dxc.exe` (`-T lib_6_3`/`cs_6_0`/`cs_6_5`, one artifact per define set) when
the machine has one, and the runtime DXC loader stays as the diagnostic/live-tuning fallback (§5).

Counts: **22 authored** shaders embedded (3 RT libraries + NRC + 3 Ray Regeneration compute passes
+ the capture MV pass + 2 renderer-owned RT snapshots + 3 compute guide/denoise passes + the
**9 present/HUD/HDR/CAS/custom-frame-generation rows** extracted on 2026-12-14), **6 pending**
shaders catalogued (3 authored-rewrite oracle references + 3 embedded DXIL blobs), and **3
C++-oracle `lib_6_3` RT libraries**, matching the C++ oracle's three `CreateStateObject` calls.
**Thirteen of the twenty-two are baked at build time** (the three RT libraries + the two snapshots
+ the three guide/denoise `cs_6_0` passes + the three RR `cs_6_0` passes + the capture MV `cs_6_0`
pass + **NRC as seven per-entry `cs_6_5` artifacts** since W5.7); the nine present-family rows are
`vs_5_1`/`ps_5_1` DXBC compiled by `D3DCompile` at lazy PSO init, exactly as the oracle does
(DXC has no SM 5.1 target). The NRC source is the one
`PerEntry` source with several artifacts per `ShaderId`; the build keys each by
`BakedArtifact::entry` and the frame path looks it up with `find_shader_entry`.

---

## 1. Source-of-truth map

| Kind | Authoritative source | Generated consumer | Rust representation |
|---|---|---|---|
| Authored RT/NRC HLSL | `native/shaders/rt_sun_cone_shadow.hlsl`, `rt_lighting.hlsl`, `rt_reflections.hlsl`; NRC is pinned at `renderer/crates/shaders/hlsl/nrc_gi.hlsl` (= the frozen `native/shaders/nrc_gi.hlsl`) | `native/src/rt_*_hlsl.h`, `nrc_gi_hlsl.h` via `embed-hlsl.ps1` / `embed-nrc.ps1` (the NRC header is stale; the Rust copy is not generated from it) | **embedded** (`include_str!`) in `ALL_SHADERS`, hashed, entry/profile typed |
| Blit / HUD / HDR10 / CAS / custom frame-gen | **`renderer/crates/shaders/hlsl/blit*.hlsl` + `framegen*.hlsl`** (extracted 2026-12-14 from `native/src/dx12_blit_shaders.h`) | `D3DCompile` at lazy pipeline init (`dx12_device.cpp:6293-6312`, `:6707-6708`); the C++ literals remain the parity oracle | **`ALL_SHADERS`** (9 rows, `RuntimeD3DCompile`, `vs_5_1`/`ps_5_1`), consumed by `redstone-native::blit` via `descriptor`/`source` |
| Inline compute shaders | C++ string literals in `rt_gbuffer.cpp`, `rt_hand_denoise.cpp`, `fsr_ray_regeneration.cpp`, `ngx_dlss_render.cpp` | `D3DCompile … cs_5_1` from those files | `rr_prepare` + MV are **embedded verbatim**; `rr_gbuffer_prepare`/`rr_gbuffer_resolve` are a documented gated rewrite (default branch = old albedo-modulated model, `DX12_RT_COMPOSITE=1` = unmodulated contract), and the G-buffer/hand-denoiser stages are authored **rewrites** (`RtGbuffer`, `HandDenoiseSpatial`, `HandDenoiseTemporal`). Their C++ literals stay in `PENDING_SHADERS` as pinned oracle references (`PendingDisposition::AuthoredRewrite`) |
| Fallback DXIL blobs | `native/src/rt_shadow_bytes.h`, `dxr_shader_bytes.h`, `dxr_demo_bytes.h` | bound as `D3D12_DXIL_LIBRARY_DESC` | **`PENDING_SHADERS`** (`EmbeddedDxil`) — pinned by decoded bytes, never embedded/edited; `Dropped` (shadow fallback) or `ReplaceOrDrop` (DXR diagnostics) |
| Vanilla `RenderPipeline` HLSL | Java `Dx12ShaderCompiler` (SPIR-V → spvc → HLSL text) at run time | `D3DCompile` (`dx12_device.cpp:4097-4100`) | **not catalogued**: source is generated per pipeline at run time; W3's bridge hashes the incoming text |
| Shader-pack HLSL | Java `Dx12ShaderPackRenderer` (+ injected `b0` header) at run time | `D3DCompile` (`dx12_device.cpp:4924`) | **not catalogued**: user content, generated per pack |

The last two rows are path A/B of the support manifest. They cannot be embedded here because their text
does not exist until the game or a shader pack supplies it; cataloguing them would imply a fixed text that
does not exist. The W3 shader-pack bridge must hash each incoming source instead.

`native/shaders/{fixed,mine,new,sun_cone_test}.asm` and the four `.dxil` files are scratch artifacts
(`PORTING-MANIFEST-support.md` §9) and are intentionally **not** catalogued.

`native/tests/debug_probe.hlsl` is a harness-only diagnostic raygen compiled by
`native/tests/rt_sun_cone_harness.cpp`; it is not part of the shipped renderer and is not catalogued
(the Rust equivalent belongs to the off-box `dx12host` harness).

---

## 2. Authored catalog (`ALL_SHADERS`)

Each row is a `ShaderDesc` with `id`, `display_name`, `source_path`, embedded `source`, `entry`, `target`,
`compile_path`, `defines`, `flags`, `cpp_header`, `cpp_sha256`, `cpp_body_sha256`, `generator`, `wave`,
`owner` and `notes`.

| `ShaderId` | Source | Entry points (`EntryKind`) | Target | Compile | Rust owner |
|---|---|---|---|---|---|
| `RtSunConeShadow` | `native/shaders/rt_sun_cone_shadow.hlsl` (15,044 B) | `RayGen`, `ClosestHit`, `Miss` (Library) | `lib_6_3` | build-time DXC (shipped profile) + runtime fallback | `redstone-rt::rtpso` / `sun_mask` (W4.2/W4.3) |
| `RtLighting` | `native/shaders/rt_lighting.hlsl` (12,060 B) | `RadianceRayGen`, `ClosestHit`, `Miss` (Library) | `lib_6_3` | build-time DXC (shipped profile + `RT_LIGHT_MAX`/`RT_SKY_DEPTH_EPS`) + runtime fallback | `redstone-rt::radiance` (W4.4) |
| `RtReflections` | `native/shaders/rt_reflections.hlsl` (4,993 B) | `ReflectionRayGen`, `ClosestHit`, `Miss` (Library) | `lib_6_3` | build-time DXC (define-free) + runtime fallback | `redstone-rt::reflections` (W4.5) |
| `NrcGi` | `renderer/crates/shaders/hlsl/nrc_gi.hlsl` (51,530 B, pinned copy of the frozen source; SHA-256 `ba30a880…`) | 7 compute entries, one compile each (PerEntry): `NrcClearCounters`, `NrcEmitGrid`, `NrcTraceSamples`, `NrcMetric`, `NrcCopyPredictions`, `NrcGiCalib`, `NrcGiModulate` | `cs_6_5` | **build-time DXC**, one `-E <entry>` artifact per kernel | `redstone-ffx::radiance_cache` (W5.5/W5.7) |
| `RrPrepare` | `renderer/crates/shaders/hlsl/rr_prepare.hlsl` (6,624 B, verbatim `kPrepareShader`) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-ffx::rayregen` (W5.6) |
| `RrGbufferPrepare` | `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl` (2,865 B, gated rewrite of `kGbPrepareShader`: default albedo-modulated, `DX12_RT_COMPOSITE=1` unmodulated) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-ffx::rayregen` (W5.6) |
| `RrGbufferResolve` | `renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl` (4,500 B, gated rewrite of `kGbResolveShader`: default albedo-modulated, opt-in albedo-free) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-ffx::rayregen` (W5.6) |
| `DxrSmoke` | `renderer/crates/shaders/hlsl/dxr_smoke.hlsl` (2,195 B, moved from `redstone-rt` in W4.2) | `RayGen`, `ClosestHit`, `Miss` (Library) | `lib_6_3` | build-time DXC (define-free) + runtime fallback | `redstone-rt::dxr` (W4.0) |
| `SunMaskProbe` | `renderer/crates/shaders/hlsl/sun_mask_probe.hlsl` (2,020 B, moved from `redstone-rt` in W4.2) | `RayGen`, `ClosestHit`, `Miss` (Library) | `lib_6_3` | build-time DXC (define-free) + runtime fallback | `redstone-rt::sun_mask::probe` (W4.1 numeric test) |
| `RtGbuffer` | `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl` (20,057 B, W4.7 rewrite of `kGbufShader`; 60-DWORD block incl. opt-in surface class and gated material id/3) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-rt::gbuffer` (W4.7) |
| `HandDenoiseSpatial` | `renderer/crates/shaders/hlsl/rt_hand_denoise_spatial.hlsl` (4,618 B, W4.8 port) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-rt::hand_denoise` (W4.8) |
| `HandDenoiseTemporal` | `renderer/crates/shaders/hlsl/rt_hand_denoise_temporal.hlsl` (4,487 B, W4.8 port) | `CSMain` (PerEntry) | `cs_6_0` | build-time DXC (`-E CSMain`) | `redstone-rt::hand_denoise` (W4.8) |
| `MvCs` | `renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl` (W5.2 port of `kMvShader`; moved from `crates/ffx/shaders` in the W6 audit) | `main` (PerEntry) | `cs_6_0` | build-time DXC (`-E main`) | `redstone-ffx::capture` (W5.2) |
| `BlitVs` | `hlsl/blit_vs.hlsl` (269 B; fullscreen triangle from `SV_VertexID`, the one intentional difference from `kBlitVS`) | `main` (PerEntry) | `vs_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W3) |
| `BlitPs` | `hlsl/blit_ps.hlsl` (251 B, byte-identical `kBlitPS`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W3/W5.8) |
| `BlitHudPs` | `hlsl/blit_hud_ps.hlsl` (251 B, byte-identical `kBlitHudPS`; same text as `BlitPs`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W5.8) |
| `BlitSharpenPs` | `hlsl/blit_sharpen_ps.hlsl` (844 B, byte-identical `kBlitSharpenPS`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W5.8) |
| `BlitHdrPs` | `hlsl/blit_hdr_ps.hlsl` (1,445 B, `kHdrPrelude`+`kBlitHdrBody`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W5.8) |
| `BlitHdrSharpenPs` | `hlsl/blit_hdr_sharpen_ps.hlsl` (2,029 B, `kHdrPrelude`+`kBlitHdrSharpenBody`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W5.8) |
| `BlitHdrHudPs` | `hlsl/blit_hdr_hud_ps.hlsl` (1,571 B, `kHdrPrelude`+`kBlitHdrHudBody`) | `main` | `ps_5_1` | runtime `D3DCompile` | `redstone-native::blit` (W5.8) |
| `FrameGenPs` | `hlsl/framegen_ps.hlsl` (488 B, byte-identical `kFrameGenPS`) | `main` | `ps_5_1` | runtime `D3DCompile` | none yet (manifest-core C14) |
| `FrameGenHdrPs` | `hlsl/framegen_hdr_ps.hlsl` (1,377 B, byte-identical `kFrameGenHdrPS`) | `main` | `ps_5_1` | runtime `D3DCompile` | none yet (C14) |

`EntryKind::Library` means one DXIL library compile; the names are HLSL functions exported from the
container. `HitGroup` is **not** an HLSL function: the C++ composes it from `ClosestHit` in
`D3D12_HIT_GROUP_DESC` (`dx12_rt_scene.cpp:729-734`), so it is not listed as an entry point.

The NRC entries are `NrcClearCounters`, `NrcEmitGrid`, `NrcTraceSamples`, `NrcMetric`,
`NrcCopyPredictions`, `NrcGiCalib`, `NrcGiModulate` — exactly `kShaderEntries[]`
(`nrc_gi.cpp:413-416`), compiled one PSO per entry (`nrc_gi.cpp:268-311, 869`).

### Probe output

`manifest()` is the diagnostic inventory (deterministic; call it at startup and log it once). At
the follow-up it prints the following (abridged: the 6 pending rows are elided and the NOTES line is
wrapped here):

```text
redstone-shaders catalog v1
authored=22 pending=6 rt_libraries=3 (C++ oracle builds 3)

AUTHORED (include_str!; native/shaders/*.hlsl stay read-only)
id                     target   compile      entries                          fnv1a64            sha256[:16]      header
rt_sun_cone_shadow     lib_6_3  build-time-dxc RayGen,ClosestHit,Miss         0x97a7a89cdcc0e0ca bf0ea4ec027aed5a in-sync
rt_lighting            lib_6_3  build-time-dxc RadianceRayGen,ClosestHit,Miss 0x2c6c0ea6f925e54b 93a61e95f8a7fc56 in-sync
rt_reflections         lib_6_3  build-time-dxc ReflectionRayGen,ClosestHit,Miss 0xc5331fbec39feb4b a97c110555e21d90 in-sync
nrc_gi                 cs_6_5   build-time-dxc NrcClearCounters,+6 more      0xdabfb5285297405d ba30a88076ae4fbf STALE
rr_prepare             cs_6_0   build-time-dxc CSMain                          0x…                8ea9474497eeab08 n/a
rr_gbuffer_prepare     cs_6_0   build-time-dxc CSMain                          0x…                ee21a7ef73309202 n/a
rr_gbuffer_resolve     cs_6_0   build-time-dxc CSMain                          0x…                6db26a42567a1108 n/a
dxr_smoke              lib_6_3  build-time-dxc RayGen,ClosestHit,Miss          ...                ...              n/a
sun_mask_probe         lib_6_3  build-time-dxc RayGen,ClosestHit,Miss          ...                ...              n/a
rt_gbuffer             cs_6_0   build-time-dxc CSMain                           ...                ...              n/a
rt_hand_denoise_spatial cs_6_0  build-time-dxc CSMain                           ...                ...              n/a
rt_hand_denoise_temporal cs_6_0 build-time-dxc CSMain                           ...                ...              n/a
mv_cs                  cs_6_0   build-time-dxc main                             ...                ...              n/a
blit_vs                vs_5_1   d3dcompile     main                             0x…                b71c06383eb35111 n/a
blit_ps                ps_5_1   d3dcompile     main                             0x…                14ce32f0630db6e6 n/a
blit_hud_ps            ps_5_1   d3dcompile     main                             0x…                14ce32f0630db6e6 n/a
blit_sharpen_ps        ps_5_1   d3dcompile     main                             0x…                ca32784f83444d91 n/a
blit_hdr_ps            ps_5_1   d3dcompile     main                             0x…                5eb6fa5eb85aae79 n/a
blit_hdr_sharpen_ps    ps_5_1   d3dcompile     main                             0x…                46e398735da41ff6 n/a
blit_hdr_hud_ps        ps_5_1   d3dcompile     main                             0x…                3619fcda5724d0e8 n/a
framegen_ps            ps_5_1   d3dcompile     main                             0x…                706fc287d2fe3b43 n/a
framegen_hdr_ps        ps_5_1   d3dcompile     main                             0x…                ee419c14705210e7 n/a

PENDING (no authored .hlsl; disposition + pinned oracle reference)
... (6 rows: 3 `authored-rewrite` oracle references + 3 `replace-or-drop`/`dropped` DXIL blobs)

NOTES
- nrc_gi: generated header native/src/nrc_gi_hlsl.h is STALE (recorded eba62f2b96d16632,
  source ba30a88076ae4fbf; embedded body hashes to the same eba62f2b96d16632 and is 1281 vs
  1303 lines, delta 22); the pinned renderer copy is the source of truth; re-running
  embed-nrc.ps1 is a C++-owner action
- nrc_gi is one PerEntry source compiled seven times (`-T cs_6_5 -E <entry>`): artifact sizes
  4,396 / 9,852 / 13,356 / 7,828 / 4,932 / 9,336 / 13,448 B on DXC 1.9.2602.17 vs the oracle's
  runtime compiles 4,396 / 9,852 / 13,356 / 7,828 / 4,932 / 9,292 / 13,212 B (the last two differ
  with the compiler version; the test bounds them at ±10%)
```

`provenance_line(id)` is the per-shader log record (the Rust equivalent of the C++ RT "authored HLSL
compiled by DXC … sha256=" line):

```text
redstone-shaders: id=rt_sun_cone_shadow authored HLSL path=native/shaders/rt_sun_cone_shadow.hlsl
bytes=15044 entries=RayGen,ClosestHit,Miss target=lib_6_3 compile=build-time-dxc
sha256=bf0ea4ec027aed5a5b2277df2adde71af80efa8f497e2d511994e9d3482bd58d
fnv1a64=0x97a7a89cdcc0e0ca header=in-sync
```

(line wrapped here; the function emits one line).

---

## 3. Pending catalog (`PENDING_SHADERS`, 6)

No embedded text: every row is either a stage **already implemented** as a documented Rust rewrite
(the C++ literal is the pinned oracle comparison) or a checked-in DXIL blob with no committed
generator. Each row records a `PendingDisposition`, a re-derivable `PendingPin` and a `follow_up`;
the integration tests assert the C++ path/symbol still exists, the pin still re-derives from the
frozen tree, and the disposition matches the compile path.

| Slug | Source of truth (symbol) | Target | Disposition | Pin | Follow-up |
|---|---|---|---|---|---|
| `rt_gbuffer_cs` | `rt_gbuffer.cpp:194` (`kGbufShader`) | `cs_5_1` | `AuthoredRewrite` → `RtGbuffer` | text SHA-256 `271b29b1…` | none: the W4.7 rewrite owns the stage; the literal is the oracle reference |
| `rt_hand_denoise_spatial_cs` | `rt_hand_denoise.cpp:224` (`kSpatialShader`+`kCbuffer`) | `cs_5_1` | `AuthoredRewrite` → `HandDenoiseSpatial` | text SHA-256 `01eef108…` (prefix+body) | none: W4.8 owns the stage |
| `rt_hand_denoise_temporal_cs` | `rt_hand_denoise.cpp:293` (`kTemporalShader`+`kCbuffer`) | `cs_5_1` | `AuthoredRewrite` → `HandDenoiseTemporal` | text SHA-256 `7f9ad7da…` (prefix+body) | none: W4.8 owns the stage |
| `rt_shadow_fallback_lib` | `rt_shadow_bytes.h:444` (`g_rtShadowLib`) | `lib_6_3` | `Dropped` → `RtSunConeShadow` | 8,640 B, SHA-256 `9d938801…` | delete with `native/`; the Rust mask compiles the authored library |
| `dxr_smoke_lib` | `dxr_shader_bytes.h:141` (`g_dxrSmokeLib`) | `lib_6_3` | `ReplaceOrDrop` | 5,188 B, SHA-256 `67f8494e…` | compile from authored HLSL in `dx12host`, or drop |
| `dxr_demo_lib` | `dxr_demo_bytes.h:417` (`g_dxrDemoLib`) | `lib_6_3` | `ReplaceOrDrop` (has `AnyHit`) | 8,440 B, SHA-256 `5f304307…` | compile from authored HLSL in `dx12host`, or drop |

**Convention.** A `PendingShader.follow_up` names the owning wave and crate plus the required
follow-up, or says why the row is permanent. When a shader's text becomes authored, delete its
pending row, add a `ShaderDesc` row, and update the counts pinned by `tests/catalog.rs`. Never paste
C++ literal text into Rust as an intermediate step: move it to a real `.hlsl` (as the blit family
did) or leave it as an oracle reference with a pin. The three compute rows are deliberately the
latter — copying them would re-create the two-sources defect the catalog exists to prevent.

### 3.1 Present family (extracted 2026-12-14; no longer pending)

The fullscreen present family needs the oracle's exact text at record time (it is compiled lazily
with `D3DCompile` from `renderer/crates/native/src/blit.rs`, like the oracle). W5.8 added the three
HDR10 bodies and the CAS body; the 2026-12-14 follow-up moved all of them into authored `.hlsl` and
left `blit.rs` with no HLSL at all — it maps a `BlitVariant` to a `ShaderId` and compiles
`source(id)`:

| Variant (`BlitVariant`) | Catalog row | Oracle literal(s) | Used by |
|---|---|---|---|
| `Present` | `BlitPs` | `kBlitPS` | `pso` |
| `PresentSharpen` | `BlitSharpenPs` | `kBlitSharpenPS` | `psoSharpen` |
| `PresentHdr` | `BlitHdrPs` | `kHdrPrelude` + `kBlitHdrBody` | `psoHdr` |
| `PresentHdrSharpen` | `BlitHdrSharpenPs` | `kHdrPrelude` + `kBlitHdrSharpenBody` | `psoHdrSharpen` |
| `Hud` | `BlitHudPs` | `kBlitHudPS` (character-identical to `kBlitPS`) | `psoHud` |
| `HudHdr` | `BlitHdrHudPs` | `kHdrPrelude` + `kBlitHdrHudBody` | `psoHdrHud` |
| (vertex stage) | `BlitVs` | `kBlitVS` — **intentional difference**: fullscreen triangle from `SV_VertexID` instead of the oracle's POSITION/TEXCOORD quad | all six |

The three HDR rows embed `kHdrPrelude` + body as one text: that concatenation is the translation
unit `initBlitPipeline` compiles, and `tests/parity.rs` re-derives the split from the frozen header.
The two root-constant payloads are bound as **root CBVs** in this port (`b0` sharpen/texel size,
`b1` paper white/peak/hdrEnabled); the cbuffer declarations and the float order are the oracle's,
so the shader text is unchanged. `blit::tests` pin each body's transfer shape (one `SdrToPq2020`
definition plus one call, the sRGB decode step, the ±0.15 ring clamp) and the six `CreateInfo`
identities.

The custom frame-generation pair (`FrameGenPs`, `FrameGenHdrPs`) is catalogued and byte-identical
to `kFrameGenPS`/`kFrameGenHdrPS` but has **no Rust consumer**: the legacy linear interpolator is
manifest-core C14 and unscheduled. It is text-preserved so deleting `native/` cannot lose it.

---

## 4. C++ → Rust mapping (compile paths A–E)

From `PORTING-MANIFEST-support.md` §4; do not collapse the paths.

| # | Path | C++ oracle | Target | Rust representation / owner |
|---|---|---|---|---|
| A | Vanilla `RenderPipeline` | Java shaderc → SPIR-V → spvc HLSL → `D3DCompile` (`dx12_device.cpp:3923-3939, 4097-4100`) | `vs_5_1`/`ps_5_1` | not catalogued (runtime text); W3 shader bridge hashes the HLSL it receives |
| B | Shader-pack HLSL | Java injects `b0` header, native `D3DCompile` (`dx12_device.cpp:4924`) | `vs_5_1`/`ps_5_1`/`cs_5_1` | not catalogued (user content); W3 |
| C | Blit / HUD / HDR10 / custom FG | C++ literals `dx12_blit_shaders.h` → lazy `D3DCompile` | `vs_5_1`/`ps_5_1` | **`ALL_SHADERS` (9 rows)** under `hlsl/`, byte-identical to the oracle (the VS is the intentional fullscreen-triangle port), consumed by `redstone-native::blit` (W3 + W5.8 + 2026-12-14 extraction) |
| D | RT mask / radiance / reflections | `embed-hlsl.ps1` headers → runtime DXC `lib_6_3` | `lib_6_3` | `ALL_SHADERS` (3) → W4 `redstone-rt` |
| D | NRC GI | `embed-nrc.ps1` header → runtime DXC `cs_6_5 -E` | `cs_6_5` | `ALL_SHADERS` (1) → W5 `redstone-ffx` |
| E | Fallback DXIL | `rt_shadow_bytes.h`, `dxr_shader_bytes.h`, `dxr_demo_bytes.h` | `lib_6_3` | `PENDING_SHADERS` (3), pinned by decoded bytes; no generator committed → drop/replace |

Compiler loaders (do not link either compiler):

* DXC: `LoadLibraryExW` + `DxcCreateInstance`; search = DLL dir → system → highest Windows Kits
  `bin\<ver>\x64` → `$DX12_DXC_DIR` / `<workspace>\tools\dxc\bin\x64` (`dx12_rt_scene.cpp:334-505`,
  `nrc_gi.cpp:204-260`).
* `D3DCompile`: `dx12_device.cpp:3923-3939` (entry `main`, flags `0`); the inline compute shaders add
  `D3DCOMPILE_OPTIMIZATION_LEVEL3` (`rt_gbuffer.cpp:556-558`, `rt_hand_denoise.cpp:500-502`,
  `fsr_ray_regeneration.cpp:1161-1163, 1268-1270`).

Oracle compile flags for the authored shaders: `-T <target> -O3 -HV 2018` (RT libraries,
`dx12_rt_scene.cpp:558-565, 2491-2499, 3250`), `-T cs_6_5 -O3 -HV 2018 -E <entry>` (NRC,
`nrc_gi.cpp:282`). No `-Zi` and no skip-validation anywhere: **keep the flags identical** until a
differential capture passes (`PORTING-MANIFEST-support.md` §4).

### Artifact key (defines)

The define set is part of the artifact identity, not a comment. The catalog records it per shader:

| Shader | Defines |
|---|---|
| sun cone | `RT_SUN_CONE_SAMPLES`, `RT_SUN_ANGLE_DEG`, exactly one of `RT_SUN_STATIC_PATTERN` / `RT_SUN_DYNAMIC_PATTERN` |
| lighting | the above **plus** `RT_LIGHT_MAX=8`, `RT_SKY_DEPTH_EPS=3e-4` |
| reflections | none |
| NRC | none passed; `NRC_METRIC_THREADS` / `NRC_CAL_THREADS` are source-level `#define`s |

`RT_SUN_DYNAMIC_PATTERN` is passed by the oracle but never referenced by the HLSL (only
`#ifdef RT_SUN_STATIC_PATTERN` exists at `rt_sun_cone_shadow.hlsl:265`), so it is semantically inert.
Keep it for byte-parity until a differential run can prove dropping it changes nothing.

---

## 5. Compile policy: runtime vs build time

**W1 (this crate).** Catalog + embed + hash only. No compiler call, no `build.rs`, no generated bytes.
`include_str!` makes Cargo track the `.hlsl` files (a shader edit rebuilds the crate and changes `hash(id)`).

**W4.2/W4.4/W4.5 (landed).** `crates/shaders/build.rs` finds `dxc.exe`, compiles the RT libraries at build time
(`-T lib_6_3 -O3 -HV 2018`) into `$OUT_DIR/*.dxil`, and emits `artifacts.rs` with `include_bytes!` entries,
the compiler's `--version` line and, for the sun-cone library, the define-set key. Discovery order:
`DX12_DXC_EXE` → `DX12_DXC_DIR` → `<repo>/tools/dxc/bin/x64/dxc.exe` → the legacy workspace layout beside
the checkout → the highest `Windows Kits\10\bin\*\x64\dxc.exe` → `dxc.exe` on `PATH`. A machine **without**
DXC still builds (empty artifact table + one `cargo:warning`); every RT consumer then falls back to the
runtime DXC loader. A DXC that is found but fails a compile is a hard build error (broken artifact, not a
missing tool).

**The define-set key is the shipped profile.** `redstone-shaders::SunConeDefines` canonicalises
`(samples, angle_deg, static_pattern)` — angle in ten-thousandths so the `%.4f` oracle formatting is exact,
samples clamped to `1..=8`. The build ships `(4, 0.2670°, dynamic)`; any other `rt_samples`/`rt_sun_angle`
value misses the table and compiles in-process with the same `-D` arguments, so the two paths agree.
`artifacts::find(id, key)` is the lookup; the RTPSO logs which path produced its DXIL.
The same key covers the **radiance** library, whose artifact additionally bakes `RT_LIGHT_MAX=8` and
`RT_SKY_DEPTH_EPS=3e-4` (the runtime fallback adds them through
`artifacts::runtime_defines`); the **reflections** library is define-free and keyed as `None`.
The build-time table is 19 artifacts over 13 sources: `rt_sun_cone_shadow_shipped`,
`rt_lighting_shipped`, `rt_reflections_shipped`, `dxr_smoke`, `sun_mask_probe`, `rt_gbuffer`,
`rt_hand_denoise_spatial`, `rt_hand_denoise_temporal`, `rr_prepare`, `rr_gbuffer_prepare`,
`rr_gbuffer_resolve`, `mv_cs`, and the seven NRC `cs_6_5` per-entry artifacts. The compute
artifacts are compiled with `-T cs_6_0 -E CSMain` (`mv_cs` uses `-E main`, matching the oracle's
entry name). Every `BakedArtifact` records its `target`, exact `-D` set and the FNV-1a 64 source
hash; `tests/parity.rs` asserts those against the catalog row.

**W4.7/W4.8/W4.10 (landed).** The three `cs_6_0` artifacts are consumed by
`rt::gbuffer::GbufferRuntime` and `rt::hand_denoise::HandDenoiseRuntime` through
`rt::compute::ComputePipeline` (per-pipeline root-constant count: the **56-DWORD** guide block and
the 48-DWORD denoiser block, a named 10+6 SRV/UAV table for the guides and a named 5+2 table for the
denoiser, 3-set descriptor ring). The guide table's `t5..t9` are the oracle's LabPBR
`StructuredBuffer`s (table/tableHash/grids/sectionHash/flags), not textures, and the constant block
ends with `uint materialRows, tableHashSlots, sectionHashSlots, materialPad`. The HLSL's constant
declaration order is pinned against the Rust setters in both crates' unit tests, and the octahedral
normal encoder/decoder pair uses the reference `SignNotZero` (not plain HLSL `sign`, which collapses
exactly axis-aligned floor/ceiling normals). Runtime fallback compiles with
`-T cs_6_0 -E CSMain`; a build without DXC therefore still runs the same entry point, not a
`lib_6_3` compile. The C++ inline literals listed under `PENDING_SHADERS` remain the oracle
reference only.

**The uniform block is shared, not duplicated.** `redstone_shaders::FrameUniforms` is the 512-byte
`ShaderPackUniforms` block (Java `Dx12ShaderPackRenderer.UNIFORM_HEADER`): `Viewport@0`, `Time@16`,
`CameraPosition@32`, `SunDirection@48`, `PassParams@64`, `Sky@80`, `SkyColor@96`, `SunsetColor@112`,
`Misc@128`, `InvViewProj@144`, `ViewRotation@208`, `Options[6]@272`, `ViewProj@368`, `PrevViewProj@432`,
`PrevCameraPosition@496`. The authored mask declares the **336-byte prefix** (`Options[4]`); radiance and
reflections will use the full block. `UNIFORM_FRAMES=3` / `UNIFORM_SLOT_BYTES=1024` are the Java ring
constants. Size/offset tests pin every field.

**W5.2 capture MV artifact (catalogued in the W6 audit).** `kMvShader` was ported to
`hlsl/ffx/mv_cs.hlsl` in W5.2 but that port lived in the `redstone-ffx` build script, outside the
catalog, so it was still listed among the pending C++ literals. The W6 audit moved the file into
`redstone-shaders`, added the `ShaderId::MvCs` row and a `cs_6_0 -E main` artifact, and switched
`redstone-ffx::capture` to `find_shader_entry(ShaderId::MvCs, "main")`. One source, one compile
path; `tests/parity.rs` compares the code lines against the frozen literal.

**W5.7 NRC per-entry artifacts (landed).** NRC's seven entry points are `cs_6_5` functions; the
oracle compiles them one per entry at run time (`nrc_gi.cpp:268-311`). `build.rs` now produces the
same seven artifacts at build time with `-T cs_6_5 -O3 -HV 2018 -E <entry>` (4,396 / 9,852 / 13,356
/ 7,828 / 4,932 / 9,336 / 13,448 B on DXC 1.9.2602.17) and tags each with
`BakedArtifact::entry`, so the one `ShaderId::NrcGi` has seven artifacts. `find_shader_entry`
returns the one the frame path asks for; `find_artifact` stays for the define-set libraries. The
catalog test pins the seven entry names and a ±10% size band around the oracle's own compile sizes,
so a wrong entry or an edited shader fails without a GPU. A build without DXC leaves the table
empty and `redstone-ffx` refuses the live path with a typed error (and `ensure` logs it once).
`CompilePath::SourceOnly` remains in the enum for a future pinned-but-uncompiled source; no
catalogued shader uses it now.

**W5.6 RR compute artifacts (landed).** `rr_prepare`, `rr_gbuffer_prepare` and
`rr_gbuffer_resolve` are compiled by the same `build.rs` pipeline with `-T cs_6_0 -O3 -HV 2018 -E
CSMain` (one artifact each, no defines). `rr_prepare` is compared byte-for-byte against the frozen
C++ `R"(...)"` literal after renaming `main` → `CSMain`. Since 2026-12-14 the two G-buffer passes
are a deliberate gated rewrite of their frozen literals (`DX12_RT_COMPOSITE=1`, default off keeps
the oracle-aligned albedo-modulated branch; see `docs/RT-COMPOSITE-2026-12-14.md`), so the tests
pin the frozen literal and the authored text separately and assert they differ on purpose. A
build without DXC leaves the table empty and `redstone-ffx` reports the missing artifact once;
the live RR route then falls back to the raw composite instead of crashing.

**RT/NRC target decision (`PORTING-MANIFEST-rt.md` §6).** Compile at **build time** with
`dxc.exe -T <target> -O3 -HV 2018` plus the define set above, one artifact per define set, instead of the
C++ runtime `dxcompiler.dll` search. Rationale: a missing `dxcompiler.dll` silently degrades the C++ RT
path (hard shadows for the mask, radiance/reflections off) — a failure mode that must not survive the
rewrite. Keep the source SHA-256 and log `sha256=<16 hex>` exactly as the C++ does
(`dx12_rt_scene.cpp:701-705, 2639-2645, 3352`; `nrc_gi.cpp:1280`).

The oracle's runtime DXC behaviour remains the parity reference: same target, same flags, same define
values, same "no fallback" rule for radiance/reflections.

**No embedded-DXIL fallback in Rust.** The C++ mask has a hard-shadow fallback; the Rust contract is
"compile fails → dispatch is skipped with a WARN line", not a silent degradation to different shadows.
`rt_shadow_bytes.h` is listed only so it can be deleted.

**SM 5.1 raster (paths A/B/C).** Keep `D3DCompile` parity in W3 for Java-produced HLSL; that text is
runtime input, so it must be hashed (and logged once) per compiled variant. Do not pre-compile user shader
packs. The blit/HUD/HDR/CAS bodies are catalog rows (`hlsl/blit*_ps.hlsl`), byte-checked against the
oracle by `tests/parity.rs`; `redstone-native::blit` compiles `source(id)` with `D3DCompile`, so the
catalog owns the text and the runtime owns the compile. They are deliberately **not** build-time
specs: DXC has no `vs_5_1`/`ps_5_1` target, and re-targeting them to `ps_6_0` would change the
compiled bytes relative to the oracle. The two custom frame-generation shaders are catalogued but
unported (C14).

**Where the compiler lives.** `crates/shaders/build.rs` (build-time) and `redstone-rt::dxr::dxc`
(runtime fallback). `redstone-passes`/`redstone-rt`/`redstone-ffx`/`redstone-native` must call the
catalog accessors and never hardcode shader text. Unit tests in this crate stay compiler-free (the
build script's presence does not change that: a test binary built without DXC has an empty artifact
table and still runs).

---

## 6. Adding, changing, or extracting a shader

**Change an existing shader** (W7 shape — the Rust crate is the source of truth):

1. Edit `renderer/crates/shaders/hlsl/<name>.hlsl`.
2. Run `cargo test -p redstone-shaders`. A pinned hash change requires updating the catalog
   (`source_sha256`/`cpp_sha256` metadata) in the same commit and saying why in the message. The
   `rt_authored_sources_match_their_generated_headers` test compares the catalog's recorded C++
   hash against the embedded source but no longer reads the deleted headers unless
   `REDSTONE_CPP_ORACLE_ROOT` points at a tag check-out.
3. If the change must stay byte-identical to the frozen text, compare against the tag worktree:
   `git worktree add ..\cpp-oracle cpp-reference-2026-12-13` then set `REDSTONE_CPP_ORACLE_ROOT`.

**Add a new Rust-owned shader** (the post-W1 shape, when a wave stops relying on the oracle tree):

1. Put the source in `renderer/crates/shaders/hlsl/<name>.hlsl`; that directory is the only
   shader source location after W7.
2. Add `const <NAME>_HLSL: &str = include_str!("../hlsl/<name>.hlsl");` (path from `src/catalog.rs`) and a
   `ShaderDesc` row with target/entry/compile path/flags/defines/owner.
3. Extend `expected_entries_and_profiles` and `catalog_sizes_are_pinned`; add a snapshot only if the text
   must not drift silently.
4. Run `cargo fmt --all`, `cargo test -p redstone-shaders`,
   `cargo clippy -p redstone-shaders --all-targets -- -D warnings`.

**Extract a pending shader** (pattern: the 2026-12-14 present-family extraction, audit §4.5):

1. Move the C++ literal (from a `cpp-reference-2026-12-13` checkout; it is no longer in HEAD) into a
   real `.hlsl` under `renderer/crates/shaders/hlsl/` and add a `ShaderDesc` row with
   target/entry/compile path/flags/defines/owner; delete the `PendingShader` row and keep
   `tests/catalog.rs` counts in sync.
2. Add a `tests/parity.rs` assertion that re-derives the C++ literal (or `prefix + body` concatenation)
   and compares it byte-for-byte with `source(id)` before the runtime switches over; it must read the
   oracle through a tag checkout and print a skip note when none is configured. The present family does
   this for all ten literals and pins the one intentional VS deviation; W5.8's `blit::tests` already
   pin the transfer/clamp shape and parameter layout.
3. Switch the consumer to `source(id)`/`descriptor(id)` and delete the inline copy — a second copy is the
   two-sources defect the catalog exists to prevent. Replace `RuntimeD3DCompile` with a build-time path
   only after a differential capture proves the artifact equal.

**Rule of thumb:** a `ShaderDesc` row means "this exact text is embedded and hashable"; a `PendingShader`
row means "no authored text belongs here": either the stage is an authored rewrite (its C++ literal is a
pinned oracle reference) or it is a generated blob to replace or drop. There is no third state.

---

## 7. Generated DXIL/DXBC is never hand-edited

* Authored HLSL is the only hand-edited shader artifact. `.hlsl` → (script or build step) → header/blob/
  DXIL.
* `native/src/*_hlsl.h`, `dxr_*_bytes.h`, `rt_shadow_bytes.h` and the scratch `.asm`/`.dxil` files are
  **outputs**. Editing them by hand creates a source that no generator reproduces — the exact failure this
  catalog is built to detect.
* The Rust crate contains **no** generated shader bytes. If a blob must ship as a temporary crutch it goes
  in `PENDING_SHADERS` with `CompilePath::EmbeddedDxil`, a `PendingPin::DxilBytes` pin and a
  replace-or-drop `follow_up`; it is catalogued, not copied, `tests/parity.rs` re-parses the committed
  byte array to re-derive the pin, and it is deleted as soon as a compile step can replace it.
* Evidence this rule is load-bearing: `native/src/nrc_gi_hlsl.h` is **stale** relative to
  `native/shaders/nrc_gi.hlsl` (recorded SHA-256 `eba62f2b…`, source `ba30a880…`). The header is
  an older *self-consistent* revision: its recorded hash equals the SHA-256 of the exact C++
  literal body it embeds, but that body is 1281 lines while the current source is 1303 lines —
  **22 lines shorter** (24 removed, 2 added), missing the three 2026-12-11 sanitise/clamp blocks
  (calibration, composite prediction, final GI clamp). The earlier `a3d64df8…`/1278-line figure was
  a test-parser artifact: the parser dropped the newline after three chunk openers. The W5
  hand-off's "~311 lines" is not this tree either. The C++ build compiles the stale header; the
  catalog embeds the current source (as its own pinned copy) and reports `STALE` at every
  `manifest()`/`provenance_line()` call. Re-running `embed-nrc.ps1` and porting the `.hlsl` text is
  the C++-owner follow-up; the Rust copy must never be generated from the stale header.

---

## 8. Hashing, provenance and diagnostics

* `hash(id)` — FNV-1a 64 over the **newline-normalised** source (CRLF → LF, matching
  `embed-hlsl.ps1:19`). Stable across checkouts with `core.autocrlf`, with no external dependency.
* `source_sha256(id)` — SHA-256 hex, same input, same algorithm as the generated C++ headers, so
  `oracle_header_sync(id)` can compare them. Implemented in-crate (`src/digest.rs`), tested against FIPS
  180-4 vectors.
* `ShaderDesc::cpp_sha256` is the hash the generated header **records** (a snapshot, so the check works
  without embedding generated headers). `tests/catalog.rs` pins the snapshot to the actual file; when a
  generator is re-run, update the snapshot in the same commit or the test names the shader.
* `ShaderDesc::cpp_body_sha256` records a *recording/body disagreement* only: a header whose
  `source sha256` line names a different text than the literal body it embeds. No row has a value
  today; `nrc_pinned_copy_and_stale_header_are_documented` and `tests/parity.rs` re-extract the
  chunked `R"NzRcGi(...)NzRcGi"` literals, and the parity test requires `sha(body) == recorded`
  for every generated header (including the stale NRC one).
* `manifest()` — deterministic inventory (authored + pending with disposition + stale-header notes).
  Log once at startup.
* `provenance_line(id)` — one line per authored shader with path, bytes, entries, target, compile path,
  `sha256`, `fnv1a64` and header state.
* `PendingShader::pin` — `PendingPin::CppText { sha256 }` (a frozen C++ literal, or the
  `kCbuffer + body` concatenation) or `PendingPin::DxilBytes { sha256, bytes }` (a decoded blob).
  `tests/parity.rs` re-derives both from the frozen tree on every run, so a pending row cannot rot
  into a stale name or a silently changed reference.
* `PendingShader::disposition` — why the row is not authored (`AuthoredRewrite` / `Dropped` /
  `ReplaceOrDrop`); `manifest()` prints it, and `tests/catalog.rs` pins the 3+1+2 split.
* Keep the C++ log prefix contract when the consuming wave logs the compile result: the harness greps
  `sha256=` (first 16 hex) on the RT ready lines. The Rust line must carry the same fields.

FNV-1a is not a cryptographic hash; it is a change detector for the catalog. Provenance proof uses
SHA-256. Neither replaces the compile-and-diff gate in `dx12host` (support manifest §10.3).

---

## 9. Verification (W1 + W4.2 evidence)

No GPU, no Minecraft. Run from `renderer/`:

```text
cargo fmt --all                                                   # clean
cargo test -p redstone-shaders                                    # 26 unit + 12 catalog + 8 parity + 1 doctest, all pass
cargo clippy -p redstone-shaders --all-targets -- -D warnings     # clean
cargo clippy -p redstone-native --all-targets -- -D warnings      # clean (blit.rs now consumes the catalog)
cargo check --workspace                                           # clean
cargo test -p redstone-native --lib blit                           # 14 passed, 2 ignored (GPU lease)
```

The follow-up's evidence (2026-12-14): the nine extracted files were first SHA-256-compared against a
parse of `dx12_blit_shaders.h` (8 byte-identical pixel bodies, 1 intentional VS), then
`tests/parity.rs` re-derives the same comparison from the frozen header; the native `blit::tests` pass
against the catalog text with no GPU.

On a machine with DXC the build emits the RT libraries, the two snapshots, the seven `cs_6_0`
passes (G-buffer, hand spatial/temporal, RR prepare/prepare/resolve, capture MV) and **the seven
NRC per-entry artifacts** (W5.7: `nrc_gi_clear_counters.dxil`,
`nrc_gi_emit_grid.dxil`, `nrc_gi_trace_samples.dxil`, `nrc_gi_metric.dxil`,
`nrc_gi_copy_predictions.dxil`, `nrc_gi_gi_calib.dxil`, `nrc_gi_gi_modulate.dxil`), and the
`artifacts`/catalog tests check that the table is coherent in both the DXC-present and DXC-absent
cases. The nine present-family rows produce **no** artifact (runtime `D3DCompile`, SM 5.1).
`cargo check --workspace` stays clean.

Test coverage: non-empty/mostly-plausible HLSL for every authored shader (a 1 KiB floor for the
generated-header libraries, 200 B for the small SM 5.1 bodies); exact entry/kind/profile/compile
path table (twenty-two rows, including the two renderer-owned snapshots, NRC's seven per-entry row,
the three RR extraction rows, the capture MV and the nine present-family rows); the seven NRC entry
names + artifact sizes; RT library set == the C++ three; no duplicate ids/slugs/paths (the
`blit_ps`/`blit_hud_ps` text duplicate is intentional and pinned); pending entries complete with
disposition/pin-kind checks and their C++ symbols still present; `defines` still carry the
artifact-key values; recorded C++ SHA-256 length and hex; the catalog's C++ hash snapshot equals the
generated header's recorded hash; RT trio headers in sync; FNV/SHA known-answer vectors; a pinned
FNV snapshot for `rt_sun_cone_shadow`; manifest determinism and coverage; the `(samples, angle,
pattern)` define-key canonicalisation/clamping; and the 512-byte `FrameUniforms` layout (336-byte
mask prefix, every byte offset, ring constants). `tests/parity.rs` additionally pins the
C++-literal/header inventory, the extracted present-family byte parity (9 rows / 10 literals plus
the intentional VS deviation), the inline-literal mappings and their re-derived pins, the
decoded-byte pins of the embedded DXIL blobs and their dispositions, and the artifact
profile/entry/defines/source-hash identity. The tests construct no compiler and do not need
`dxcompiler.dll`.

---

## 10. Open items and source-of-truth ambiguities

1. **`nrc_gi` header is a stale, self-consistent revision** (see §7). Source of truth =
   `native/shaders/nrc_gi.hlsl`, mirrored byte-for-byte at
   `renderer/crates/shaders/hlsl/nrc_gi.hlsl`. The header records `eba62f2b…` and embeds a body
   with the same hash, but the body is 1281 lines / 22 lines short of the current 1303-line source.
   The old `a3d64df8…`/1278 figure was a parser artifact. Regenerating `native/src/nrc_gi_hlsl.h` is a
   C++-owner action; the Rust tree does not consume the stale header. W5.5 landed the NRC context,
   the 44-12-4 buffer contract and the synthetic inference dispatch; **W5.7 landed the seven
   per-entry `cs_6_5` artifacts and the live A–D frame path** (`FFX.md` §8.7). The stale header
   only affects the C++ tree.
2. **No inline shader literal is left unowned.** The nine blit/HUD/HDR/CAS/frame-generation rows
   were extracted on 2026-12-14 (byte-identical to the oracle but for the vertex shader's
   fullscreen-triangle port), and `blit.rs` no longer carries HLSL. The three inline compute rows in
   `PENDING_SHADERS` are **permanent oracle references** for stages that are authored Rust rewrites
   (`RtGbuffer`, `HandDenoiseSpatial`, `HandDenoiseTemporal`) — copying them would create a second
   source of truth, so they stay pinned by `PendingPin::CppText`. The two custom frame-generation
   shaders are catalogued text-first but their stage is unported (C14).
3. **Fallback DXIL blobs have no committed generator.** `rt_shadow_bytes.h` is to be dropped; the DXR
   smoke/demo blobs are diagnostic-only and are `ReplaceOrDrop`. Their provenance cannot be
   reproduced, which is why they are pinned by decoded bytes and not embedded.
4. **Paths A/B are runtime HLSL** produced by Java. They are not catalogued by design; the W3 bridge must
   hash and log the text it compiles.
5. **`RT_SUN_DYNAMIC_PATTERN` is inert** (passed, never referenced). Keep for parity or remove with an
   A/B; do not assume it selects a pattern.
6. **Reflections descriptor naming drift.** `dx12_rt_scene.cpp:3210` calls t2 “water mask”, but
   `rt_reflections.hlsl` declares `WaterScene` (a TLAS) at t2 and `SceneColor` at t3. The HLSL is
   authoritative; the catalog note records it.
7. **Build-time DXC exists for the thirteen DXIL authored shaders** (W4.2's eight + W5.6's
   three RR passes + W5.2's capture MV + W5.7's seven NRC per-entry artifacts). The nine
   present-family rows are deliberately runtime `D3DCompile` DXBC (SM 5.1 has no DXC target). The
   runtime-DXC path remains the parity/fallback reference; no catalogued shader is `SourceOnly` any
   more. The build-time decision is recorded in §5 and `PORTING-MANIFEST-rt.md` §6.
