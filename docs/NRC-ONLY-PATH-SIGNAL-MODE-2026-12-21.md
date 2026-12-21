# NRC-only path-trace signal work mode (2026-12-21)

## Scope and consumer audit

After the default path-trace RR bypass (`7a0e6c4`), the default `rt_path_trace=1` guided preview is
a passthrough. With `DX12_PT_GUIDED_MODULATION` unset, `PT_GUIDED_MODULATION` is compiled as `0`;
the guided composite returns `sceneLinear` plus the additive `u10` primary emission term. The
four RR buckets are not displayed and the RR dispatch is skipped. In that state the live consumers
are:

- **NRC path bridge** (`renderer/crates/native/src/state.rs` → `dx12NrcFrame`):
  - raw `IndirectDiffuse` (`u1`) as its training target / correction source;
  - the path-primary guide pair (`u4` normal + coverage alpha, `u5` diffuse albedo + roughness).
- **Preview passthrough** (`Dx12PathTracePass.COMPOSITE_PS`, `PT_GUIDED_MODULATION == 0`):
  - additive primary emission (`u10`), ACES-fitted then added;
  - the dedicated first-bounce guide (`u6`) copied by `dx12RtPathTraceGuideCopy`, which supplies
    coverage and the legacy-guide fallback. The legacy guide alphas in `u0`/`u2` are kept for the
    fallback when that copy fails.
- No default passthrough consumer reads `DirectDiffuse.rgb`, `DirectSpecular.rgb`,
  `IndirectSpecular`, or the path-primary RR guide trio (`u7..u9`).

Run `cargo test -p redstone-rt nrc_only` for the source pins that keep these contracts aligned.

## Mode selection

Environment switch: **`DX12_PT_SIGNAL_MODE`** (read once per process by native and mirrored in
`Dx12PathTracePass` for logging and the Java tests).

| Request | Effective mode when eligible | Effective mode when a consumer guard is active |
|---|---|---|
| unset / blank / `auto` | `nrc-only` | `full` |
| `nrc` / `nrc-only` / `nrc_only` / `fast` | `nrc-only` | `full` |
| `full` / `all` / `off` / `0` / `false` / `no` | `full` | `full` |
| anything else | `full` (fail closed) | `full` |

Eligibility is the exact default-passthrough condition:

```text
guided modulation off
AND full-primary off
AND DX12_PT_RR_ALLOW off/unset
AND no material or emission debug view requested
AND no DX12_PT_LABPBR_DEBUG probe requested
```

`DX12_PT_RR_BYPASS` does not need a separate guard: `full` keeps all four buckets for any
diagnostic, and `nrc-only` does not depend on RR outputs. `DX12_PT_RR_ALLOW=1` explicitly asks for
RR-denoised buckets and therefore always selects `full` even with modulation off. Full-primary,
guided-modulation opt-in and every debug view also always select `full`, preserving the previous
four-signal work and RR behavior. `DX12_PT_SIGNAL_MODE=full` is the runtime A/B switch back to the
previous shader behavior.

## Mechanism (no ABI or layout change)

The existing `b2` root constant (`PathTraceLabPbrFlags.x`) had bits 0..2 for LabPBR atlas presence
and bits 8..15 for the raw `_s` sample probe. Bit **16** (`0x00010000`) is now
`PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL` in `rtpso.rs`, mirrored by
`RT_PATH_SIGNAL_MODE_NRC_ONLY_BIT` and `NrcOnlySignalMode()` in `rt_path_trace.hlsl`. It is the
only new uniform state. No buffer/root-constant/texture descriptor layout, shader export, native
JNI signature, or Java/native ABI changes. All four signal textures and all guide textures keep the
same formats, dimensions, and descriptor slots. `PathTracePipeline::set_signal_mode_nrc_only`
receives the decision in `state.rs`; `dispatch` sends it through the existing `b2` flags write and
logs the one-shot native evidence line `[rt-path-trace] path signal mode=...`.

### What `nrc-only` computes and what it skips

Kept, with the full path's formulas and ordering:

- primary opaque/terrain, proxy and water TLAS intersection;
- material resolution, NRC guides `u4`/`u5`, dedicated guide `u6`, legacy guide alpha encoding and
  additive primary emission `u10` (including sky/dielectric covered-alpha sentinels);
- the raw **`IndirectDiffuse`** (`u1`) estimator for diffuse-first paths: same primary lobe
  probability, cosine/GGX sampling, bounce throughput, secondary dielectric handling and later
  bounce NEE/local light/emission;
- `IndirectDiffuse.a` (first-continuation hit distance with the FP16 miss sentinel).

Skipped, because only the full-mode buckets or RR guides consume them:

1. **Primary opaque NEE/direct shading.** `AddDirectPrimary` is replaced by
   `SkipDirectPrimaryRng`, which performs exactly the two PCG draws that primary call consumes for
   its sun-cone sample (`LocalBlockLight` consumes none). This removes the primary sun shadow ray,
   primary local-light shadow rays, and direct BRDF evaluation while keeping the random stream for
   the indirect path identical. `DirectDiffuse`/`DirectSpecular` RGB are written as zero with their
   legacy guide alphas; `IndirectDiffuse` is bit-for-bit the same estimator for pixels whose first
   lobe is diffuse.
2. **First-lobe-specular continuations.** The bounce-0 lobe draw (`Rand(rng) < pSpec`) is still
   consumed, so diffuse-first paths keep the identical RNG stream. If that draw selects specular,
   the path can only contribute to `IndirectSpecular` under the existing estimator; `nrc-only`
   breaks before its GGX half-vector sample, ray, and later shading.
3. **Primary water/glass/ice secondary transport.** In this slice those primary direct
   reflection/transmission rays feed only the direct buckets; `IndirectDiffuse` is already zero
   with the miss alpha. The `!nrcOnly` guard skips both transport blocks while the shared exit
   keeps guides/emission/covered alpha.
4. **`IndirectSpecular` and RR-guide writes.** `u3` and `u7..u9` are not written in `nrc-only`.
   `u0`/`u2` are still written with zero RGB and the guide alphas so the Java preview's fallback
   guide path remains valid if the dedicated `u6` copy fails. `u1`, `u4`, `u5`, `u6`, `u10` are
   always written for every pixel (sky included).

What is **not** skipped: indirect paths still perform bounce continuation and their later-vertex
NEE/local-light work because those contributions are part of raw `IndirectDiffuse`; preserving the
raw signal requires keeping them. This mode does not change lighting, NRC training/inference,
temporal composition, the RR bypass policy, emission math, or the composite shaders.

## Expected savings (not GPU-measured here)

These are source-level expectations only; no client/GPU benchmark was run in this task per the
lease/live-client constraint.

- Per opaque primary pixel, the primary NEE block is removed: one sun shadow ray plus up to the
  local-light cap shadow rays (grid lights, at most 8), plus direct BRDF/local-light evaluation.
- A fraction of primary paths equal to the bounce-0 specular choice probability (`pSpec`, Fresnel
  clamped to `[SurfaceParams.z, SurfaceParams.w]`) stops before its GGX sample and continuation.
  For dielectrics this is typically single-digit to low-tens of percent; metals approach one.
- Primary water/glass/ice pixels no longer run reflection/transmission secondary transport.
- Four RGBA16F writes (`u3` plus the `u7..u9` trio) are skipped per pixel.
- Remaining dominant work is the diffuse-first indirect path (one primary pair, at least one
  continuation trace, later-vertex lighting), so this is a partial reduction of `path_trace`
  (~8.05 ms in the forest profile), not elimination of the pass. It cannot reach NRC-only's
  `nrc_update` or below. The actual path-trace ms delta must come from runtime GPU timings; expect
  impact dominated by scenes/pixels with many opaque primary hits and local lights, weaker on
  water-heavy views where the same primary hit already skipped much transport in cheap ways.

## Tests and source pins

- `renderer/crates/rt/src/path_trace.rs` pure tests:
  - `nrc_only_signal_mode_is_default_safe_and_explicitly_opt_out` covers default/auto/nrc, explicit
    full/all/off/unknown, and each consumer guard individually.
  - `nrc_only_shader_preserves_indirect_guides_emission_and_rng_stream` pins the HLSL bit, the
    exact two-draw `SkipDirectPrimaryRng`, the guarded bounce-0 specular early break, kept guide /
    emission / raw `IndirectDiffuse` writes, and the unchanged full-mode writes.
  - `nrc_only_mode_is_wired_across_shader_native_java_and_b2_flag` pins the bit's non-overlap in
    `b2.x`, the `rtpso.rs` flag plumbing, the `state.rs` decision/log wiring, and the Java parser /
    gate / evidence tokens.
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceSignalModeTest.java` pins the Java parser,
  eligibility matrix, log strings, and corrected default raw-signal RR-bypass mirror.
- Existing full-mode shader/pin tests remain in place and pass; `redstone-shaders` compiles the
  authored HLSL through DXC at build time.

## Runtime A/B plan (owner/bench window)

1. Deploy the build with the shipped/forest scene and `rt_path_trace=1` plus the live profile's
   NRC settings; keep `DX12_PT_GUIDED_MODULATION`, `DX12_PT_FULL_PRIMARY`, `DX12_PT_RR_ALLOW`, and
   all debug switches unset.
2. Confirm both evidence lines: native file sink `[rt-path-trace] path signal mode=nrc-only ...`
   and Java `latest.log` `[rt-path-trace] path signal mode=nrc-only env=DX12_PT_SIGNAL_MODE
   request=auto ...`; also confirm the existing default RR-bypass line.
3. Capture steady-state GPU timings for `PathTrace`, `NrcUpdate`, and frame time (harness JSONL).
4. Relaunch the same pose/build with `DX12_PT_SIGNAL_MODE=full` (or alias `all`), verify native/Java
   `mode=full`, and capture the same series. Use a fresh process for the switch because both sides
   cache environment at init.
5. Acceptance: image diff is limited to the skipped consumers (default passthrough should preserve
   NRC correction + emission; inspect emissive areas and NRC-on/off frames), path-trace timing
   improves with `nrc-only`, and no device-removal/validation errors occur.
6. Optional guard A/Bs: `DX12_PT_FULL_PRIMARY=1`, `DX12_PT_GUIDED_MODULATION=1`,
   `DX12_PT_RR_ALLOW=1`, `DX12_PT_EMISSION_DEBUG=1`, and `DX12_PT_LABPBR_DEBUG=1` must each log
   `mode=full` and reproduce the pre-change path.

## Residual risk and limits

- **No GPU runtime verification in this change.** Only CPU/source tests and DXC shader compilation
  ran; actual image equivalence and ms savings need the A/B above.
- The raw `IndirectDiffuse` invariance is established by reasoning/source pins (two PCG draws
  replacing the primary NEE draws, unchanged diffuse-first control flow). A GPU readback/diff of
  `u1` between `nrc-only` and `full` would be the final empirical proof.
- `full` mode is kept as the safety/A-B path; no config/UI switch was added (out of scope).
  Unknown `DX12_PT_SIGNAL_MODE` values fail closed to `full`.
- Water/glass/ice primary pixels keep zero indirect diffuse by the existing estimator; if a future
  change starts contributing primary dielectric indirect radiance, the transport skip and zero
  writes must be revisited together.
- The Java mirror of the default RR bypass was stale (`guidedRrBypass` returned false for the
  default passthrough while native already skipped RR). This change updates the display-only mirror
  and its test expectations; the native policy remains in `redstone_ffx::rayregen` and is
  authoritative.
