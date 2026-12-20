# Path-trace RR 1.2.1 albedo-free contract (PT-02 / R-002 / F-011-A) — 2026-12-20

Scope: `rt_path_trace.hlsl`, `redstone-rt::path_trace`, `redstone-ffx::rayregen`,
`path_trace_gpu.rs`, `Dx12PathTracePass.java`, `Dx12RtShadowDriver.java`. No client launch,
deploy, GPU test or config change was done here; the GPU probe is code-only and was not run.

## Contract implemented

AMD FSR Ray Regeneration 1.2.1 `denoising.md` §5.1.1 requires the first-bounce albedo to be
**absent** from all four radiance signals (direct/indirect diffuse and specular), passed as a
separate `diffuseAlbedo`/`specularAlbedo` guide, and multiplied back once after denoising.
Subsequent-bounce albedo stays in the indirect signals.

The path shader now:

- **Direct diffuse** (`AddDirectPrimary`): emits `(1/pi) * (sunIrradiance*N.L + localBlockLight)`
  with no diffuse albedo. Secondary vertices keep the full `AddDirect`.
- **Direct specular** (`DirectSpecularWithoutF0`): emits the GGX `D*G/(4*N.V*N.L)` lobe with no
  Fresnel/F0 factor (the current primary BRDF is scalar-F0). Secondary vertices keep
  `DirectSpecular(..., f0.x)`.
- **Indirect diffuse/specular**: bounce 0 no longer multiplies the cosine-sampled throughput by
  first-bounce albedo and the GGX-sampled throughput by first-bounce Fresnel; bounce >= 1 still
  multiplies the bounce-vertex albedo/F0 (`if (bounce > 0) ...`). The first-continuation ray's
  hit distance is written to **both** `IndirectDiffuse.a` and `IndirectSpecular.a`; `0.0` is the
  documented miss/sky and no-continuation sentinel (water/glass primary, `maxBounces == 0`).
- **Water/glass primary**: reflection and transmission radiance are both demodulated; the
  first-interface Fresnel split becomes the guide (`diffuseAlbedo = 1-F`, `specularF0 = F`).
  Re-applying them reproduces `F * reflected + (1-F) * transmitted`.
- **Primary sky**: still the physical `SkyRadiance()` in `DirectDiffuse.rgb` (alpha is the sky
  guide sentinel, not coverage `1.0`/`0.0`), all other RGB/alpha zero. It is never re-modulated.
- **Primary emission**: intentionally not added to any RR signal. Emission is additive and
  cannot be re-modulated by the first-bounce guide; until a separate additive linear-HDR buffer
  exists (PT-08), the carrier supplies emissive appearance. Emission at later bounce vertices is
  still part of the indirect signals (subsequent-bounce radiance).

## Guide hand-off (round-16 design; superseded as the primary route by round 17 below)

`Dx12RtShadowDriver.tryGbuffer` calls the native G-buffer, which owns its guide textures; Java
has no handle to them, and `rtpso.rs`/`state.rs`/`rt_gbuffer.hlsl` (needed to add two path-owned
guide UAVs or expose the native guide handles) are outside this task's write scope. RR's only
in-band, preserved channels are the signal alphas (`ffx_denoiser.h`: direct alpha input
"Undefined", output "Preserved"; indirect alpha input "ray hit distance", output "Preserved").

So the shader packs the first-bounce guide into `DirectDiffuse.a` (low half word) and
`DirectSpecular.a` (high half word):

- 31-bit payload: diffuse `R8 | G8<<8 | B8<<16`, scalar specular `F0` 7 bits at bit 24.
- Payload `0` (both direct alphas `0.0`) is the sky/uncovered sentinel, so primary sky keeps its
  previous output exactly (`DirectDiffuse.rgb = sky`, `DirectDiffuse.a = 0`, direct specular
  zero). Surface payloads are clamped to at least 1; coverage is `decoded payload != 0`.
- Each 16-bit word is either the zero word (code 0) or a **normal** IEEE binary16 bit pattern
  (exponent 1..30; no denormals or NaN/Inf). `GuideHalfValue` writes `f16tof32(word)` into the
  RGBA16F alpha; the Java shader recovers the word with `f32tof16(value)`.
  `GUIDE_CODE_COUNT = 61440 = 1 zero code + 61439 normal codes` (the 61440 possible normal half
  patterns minus the unused all-ones pattern); `payload % 61440` and `payload / 61440` fit the
  code range for a 31-bit payload.
- `Dx12PathTracePass.COMPOSITE_PS` decodes the payload, then re-applies before summing/tinting:
  `diffuse = (DD.rgb + ID.rgb) * diffuseAlbedo`, `specular = (DS.rgb + IS.rgb) * specularF0`.
  This works for RR-denoised and raw (RR-skipped) signals alike, because both are albedo-free.
- `PathTraceDenoiseInputs` / `dispatch_path_trace` still pass the shared G-buffer guides to RR
  sqrt-encoded and do **not** set `FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO`. The in-band guide
  is decoded by Java, never by RR.

CPU mirrors/tests: `path_trace.rs::primary_guide_payload/_words/_from_words` and the
`primary_guide_side_channel_is_a_normal_half_roundtrip`,
`albedo_free_primary_signals_reconstruct_full_radiance_after_guide_reapply`,
`guide_side_channel_source_contract_is_pinned_across_shader_and_java` tests;
`rayregen.rs::the_path_trace_four_signal_dispatch_is_albedo_free_and_pins_the_reapply_contract`.
`path_trace_gpu.rs` was adjusted for guide-encoded coverage, hit-distance alpha (this synthetic
scene's continuations all miss → 0 sentinel), sky sentinel, and guide-based proxy identification;
it remains `#[ignore]` and was not run on a GPU here.

## Remaining gaps (honest)

1. **Guides RR consumes are still raster-derived.** `state.rs` passes the shared G-buffer slot
   (`tryGbuffer`) to the four-signal context; the path shader's own guide is used only for the
   post-RR reapply in the Java composite. Path-owned guide textures (PT-01), the G-buffer
   material-ID normalization, and a native guide hand-off need `rtpso.rs`/`state.rs`/
   `rt_gbuffer.hlsl` edits outside this scope.
2. **Specular guide is scalar F0**, not the full vec3 F0 including coloured metals. The current
   primary BRDF is scalar-F0 (`f0.x`), so the guide matches the factor actually removed; a vec3
   F0 upgrade needs both a vec3 BRDF change and more preserved guide width.
   To make the factor exact, primary direct specular and the bounce-0 GGX throughput use F0
   without the direction-dependent Schlick Fresnel term (which a per-pixel guide cannot carry);
   grazing-angle specular energy is therefore approximated, not conserved.
3. **No separate additive linear-HDR emission/sky buffer.** Primary emission is left to the
   carrier (not albedo-modulated); sky sits in `DirectDiffuse.rgb` with the sky sentinel. A true
   additive buffer and final linear-HDR composite are PT-08 and require native/Java pipeline
   changes not in this scope.
4. **Other approximations unchanged:** block-average LabPBR lookups (no per-texel maps), primary
   AABB entity proxies (no TLAS entities), primary-only dielectric transport, sun/local light
   model.
5. **NRC opt-in bridge:** `NRC_PATH_BRIDGE` default false is preserved. If enabled, the bridge
   still trains on the path indirect-diffuse signal, which is now first-bounce-albedo-free; its
   additive correction is applied over the re-modulated preview and therefore is not in the same
   radiance space. Do not enable the bridge until it is reconciled with the guide reapply.
6. No GPU/client validation was run here; the validation/DRED and image A/B gates in the audit
   remain open.

## Preview modes added 2026-12-21

`Dx12PathTracePass` now has two opt-in preview modes in addition to the default guided-raster
preview, which remains byte-for-byte unchanged: `DX12_PT_FULL_PRIMARY=1` reconstructs full
primary radiance as `diffuseAlbedo*(DirectDiffuse.rgb + IndirectDiffuse.rgb) + specularF0*
(DirectSpecular.rgb + IndirectSpecular.rgb)` (sky sentinel: `DirectDiffuse.rgb` directly) and
tone-maps it with exposure -> ACES -> sRGB; `DX12_PT_MATERIAL_DEBUG=1` (or `albedo`/`f0`/`metal`)
shows the decoded diffuseAlbedo and scalar specularF0 guide with a derived metal-likely mask.
Exact formulas, encoding, history behavior, tests and residual limits are in
[`PATH-TRACE-PREVIEW-MODES.md`](PATH-TRACE-PREVIEW-MODES.md). Primary emission remains absent
from the RR signals, so it is absent from the full-primary reconstruction as well.

---

# Round 17 (2026-12-21): root cause of the sparse guide and dedicated-guide fix

Status: implemented and source/CPU-tested (Rust 209 rt + 87 native lib tests, shader catalog
build with DXC, Java tests, 18 DXC `ps_6_2 -WX` preview variants, `gen_abi.py --check` OK).
**Not run on a GPU or in the live client in this unit**; runtime validation is the lead's.

## Root cause: (a) FFX Ray Regeneration does not carry the in-band guide

Round 16's runtime `DX12_PT_MATERIAL_DEBUG=1` image over terrain was almost entirely the
sky/uncovered sentinel, with only small material patches. `DecodePrimaryGuide` returns `false`
only when both direct alpha half words are exactly zero, so the RR-denoised direct alphas were
zero over most of the image. The three candidates were checked against source:

1. **Not (b) Java texture/alpha/channel mismatch.** Java's `COMPOSITE_PS` reads `t1` =
   `targets[0]` (DirectDiffuse) and `t3` = `targets[2]` (DirectSpecular) in the same order the
   native side writes RR outputs back (`signals_out` `[direct_diffuse, direct_specular,
   indirect_diffuse, indirect_specular]` copied to `raw_targets` `[dd, ds, id, is]`). The decode
   is the exact inverse of the encode: `GuideWordFromCode`/`GuideHalfValue` store
   `f16tof32(word)` and Java recovers `f32tof16`, an identity for all 61,440 normal codes
   (`primary_guide_side_channel_is_a_normal_half_roundtrip`); the 31-bit payload split
   `payload % 61440` / `payload / 61440` and Java's `high*61440 + low` match. The legacy
   encoder/decoder pair itself is sound.
2. **Not (c) the shader failing to pack broad surfaces.** Every covered primary path writes
   `EncodePrimaryGuide` into both direct alphas before RR: the opaque/proxy branch at the end of
   `PathTraceRayGen`, and the water/glass/ice branch before its early return; sky writes both
   zero. So raw (RR-skipped) frames and RR-unavailable fallbacks decode the guide, and the
   shader is not the sparse-coverage cause.
3. **(a) The FFX provider does not preserve/pass through the direct alpha guide.** The only
   stage between packing and decoding is `rayregen::dispatch_path_trace` →
   `ffxDispatch` (FFX denoiser, four signals, separate zero-initialised output textures) → copy
   back over the Java targets. FSDK 2.4 `include/ffx_denoiser.h` documents the direct-signal
   alpha as *input: Undefined* and only says *output: Preserved*: it does not promise that the
   implementation reads the input alpha, so a provider is free to ignore it. The observed
   zeroed direct alphas over most pixels — with only sparse patches retaining a payload — are
   the signature of the provider not writing/carrying that channel across separate in/out
   resources. Relying on the in-band alpha was therefore unsound regardless of the header's
   "output preserved" wording.

## Fix: dedicated full-resolution RGBA8_UNORM primary guide (u6), RR-independent

Layout (`RT_PATH_GUIDE_COVERED_BIT = 128`): `rgb` = linear diffuse albedo (8-bit normalized),
`a = (128 | round(saturate(F0) * 127)) / 255` on a covered primary hit; the all-zero texel is the
sky/uncovered sentinel. Bit 7 of the alpha byte is an explicit coverage flag, so a covered black
guide (`diffuse=0, F0=0`) encodes as `(0,0,0,128)` and can never collide with sky. The diffuse
8-bit width and scalar F0 7-bit width are identical to the legacy payload (no precision
regression); what changes is where the guide lives.

- `rt_path_trace.hlsl`: new `RWTexture2D<float4> OutPrimaryGuide : register(u6)`.
  `PrimaryGuideDedicated` / `WritePrimaryGuide` quantize the guide; both covered primary branches
  call it; the sky branch writes `OutPrimaryGuide[pix] = zero`. The legacy
  `EncodePrimaryGuide` + direct-alpha writes are kept byte-for-byte as the fallback.
- `rtpso.rs`: `PATH_TRACE_GUIDE_PRIMARY_UAV = 6`, `PATH_TRACE_UAV_COUNT = 7`,
  `PATH_TRACE_DESCRIPTORS = 21` (root UAV table `u0..u6`). `PathTracePipeline` owns a persistent
  `guide_primary: Option<Texture>` created in `ensure_path_guides` with the u4/u5 NRC pair and
  recreated only when the render size changes; `primary_guide()` exposes it. Format is
  `GpuFormat` ordinal 6 = `RGBA8_UNORM` with `TEXTURE_BINDING | UAV`.
- `path_trace.rs`: binds u6 as a UAV in every dispatch's descriptor set and transitions it
  `UNORDERED_ACCESS -> SHADER_RESOURCE` with the other guide textures. CPU mirrors
  `primary_guide_texel` / `primary_guide_from_texel` and
  `PRIMARY_GUIDE_COVERED_BIT`; tests cover all 128 F0 codes, black-guide coverage, the sentinel
  for every alpha < 128, and the full shader/Java/native source contract.
- `native/src/state.rs`: `Bridge::rt_path_trace_copy_guide(ctx, guide_texture)` (new JNI
  export `dx12RtPathTraceGuideCopy(ctx, guideTex)`, `exports/w4.rs`) validates the destination
  with `path_trace_guide_copy_extent` (must be same-size RGBA8_UNORM) and records
  `copy_texture_to_texture` from the pipeline guide into the Java preview target on the same
  open command list. Returns `true` only when the guide exists and the copy was recorded; any
  mismatch/error logs and returns `false`, which selects the legacy path for that frame.
  `dx12RtPathTraceGuideCopy` is an ABI v2 addition; manifest `additions` + `methods`,
  `data/java-signatures.txt` (205 descriptors) and `renderer/docs/ABI.md` were regenerated
  (`gen_abi.py --check`: OK, 199 exports, 8 additions).
- `Dx12PathTracePass`: allocates its own `guideTexture`/`guideView` (RGBA8_UNORM, render size)
  with the four signal targets; after the native path-trace/RR dispatch it calls
  `dx12RtPathTraceGuideCopy(ctx, guideTexture.handle())`. On `true`, its composite/preview
  pipelines are compiled with `#define PT_GUIDE_DEDICATED 1`, the guide is bound at `t5`
  (Stage-C history moves to `t6`) and the shaders decode `PrimaryGuide.Load(...)` via
  `DecodeDedicatedGuide`. On `false`/exception, the `PT_GUIDE_DEDICATED 0` pipelines keep the
  exact pre-round-17 5-input layout and `DecodePrimaryGuide(dd.a, ds.a, ...)` legacy decode
  (history stays at `t5`). Pipeline caches include the guide-availability flag in addition to
  mode/format, so dedicated and legacy PSOs can never be reused across each other. First-use
  mechanism log (System.err → latest.log):
  `[rt-path-trace] primary guide=dedicated RGBA8_UNORM <w>x<h> native=u6 copy=dx12RtPathTraceGuideCopy preview=t5 layout=rgb:diffuseAlbedo8,a:128|F0_7; sentinel=0 (RR-independent)`;
  the fallback logs `primary guide=legacy in-band alphas ...` once.

The four-signal RR contract itself is unchanged: RGB buckets stay first-bounce-albedo-free,
the G-buffer guides passed to FFX stay sqrt-encoded, `NON_ENCODED_ALBEDO` stays clear, and u6 is
never read or written by RR, NRC or FSR4/FG. Existing alpha packing, indirect hit-distance
alpha, cutout/atlas/LabPBR/proxy logic are untouched.

## Expected runtime effect (to confirm in the live client)

- Default guided preview: the guide now decodes on every covered primary hit, so
  `diffuseGain`/tint/ambient/specular modulation and the LabPBR/path material response should be
  visible across terrain/entities/water instead of only sparse patches (round-15 wall diff
  0.196/255 should move).
- `DX12_PT_MATERIAL_DEBUG=1`: coverage should fill the image instead of the sentinel; with the
  synthetic all-metallic LabPBR pack the left panel should go dark for metal and the F0/metal
  panels bright warm/green.
- `DX12_PT_FULL_PRIMARY=1`: reconstruction now uses the dedicated guide for all covered pixels,
  not only RR-alpha survivors.
- If the dedicated log line is absent / the legacy line appears, the old sparse behavior is
  expected: check that the rebuilt DLL exports `dx12RtPathTraceGuideCopy` and that the jar calls
  it on the same encoder after `dx12RtDispatchPathTrace`.

## Residual risk (round 17)

1. No GPU/live validation in this unit; correctness of the u6 write → copy → t5 read and the
   exact image effect are unverified on hardware.
2. One render-resolution RGBA8 copy per frame plus one extra SRV descriptor; cost unmeasured
   (expected small).
3. RR still consumes the shared raster G-buffer guides (PT-01 open); its RGB denoising may
   still blur toward raster material edges even though the guide is now exact.
4. Guide is still block-average diffuse + scalar F0 only (no roughness/normal/coloured metal).
5. The legacy alpha fallback is known-broken in-world; it exists only for an older DLL or a
   failed copy, and logs its use.

## PT-01 follow-up (2026-12-21)

The separate PT-01 work item implemented path-primary RR guides in
[`PT-01-RR-PATH-GUIDES.md`](PT-01-RR-PATH-GUIDES.md). The path raygen now writes `u7..u9`
(RGBA16F RR normals/roughness/material, sqrt diffuse albedo, sqrt specular albedo); the native
path-trace RR handoff selects them in place of the shared raster G-buffer's normal/albedo views
when present at the render size and falls back to the raster guides otherwise. `u4/u5` (NRC
bridge), `u6` (dedicated preview guide), the four albedo-free RR signals and the Java preview
reapply are unchanged. Residual item 3 above (RR still consumes raster guides) is therefore
superseded for the path-trace route; GPU/live validation remains open.
