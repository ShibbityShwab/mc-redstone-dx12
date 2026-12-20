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

## Guide hand-off (why it is in the signal alphas)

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
