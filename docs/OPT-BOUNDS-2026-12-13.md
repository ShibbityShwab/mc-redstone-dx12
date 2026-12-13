# Opt-lane acceptance bounds (2026-12-13)

Research basis for the two open `opt` cases. These are measurement bounds, not
shipped defaults. Sources are external and are guidance only; the repo's measured
noise floors are authoritative for this machine.

## Sources

- AMD GPUOpen, **FSR Ray Regeneration denoising best practices** (radiance caching
  section): caching "may introduce artifacts"; watch specifically for
  **low-frequency noise or temporal inconsistencies**, because a denoiser can amplify
  them; keep a disable switch for debugging.
  https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v2.1.0/Kits/FidelityFX/docs/techniques/denoising.md
- ROCm **measurement protocol** (portable methodology): warm runs, ≥3 repeats
  (prefer 7), report median + spread, treat sub-~0.5 % deltas as unproven until a
  noise floor is measured, interleaved same-session A/B, and reject A/Bs with clock
  drift. https://github.com/uw-syfi/vibesys/blob/0bb9fdc4568292a86132342536949c1551251c8f/resources/skills/serving-systems/references/platforms/rocm/measurement-protocol.md
- AMD FSR Redstone guidance on radiance-cache artifacts (spike noise/fireflies,
  convergence lag) — community summary, used only as corroboration:
  https://gaming-st.com/news/amd-fsr-redstone-complete-guide-radiance-caching-rdna4/

## CASE-0002 — NRC veil / sky

Measured on the factory world at the committed pose (4-row on/on/off/off A/B,
watchdog-clean): sky delta **0.0**, veil DC **0.00188**, AC **0.00456**,
coverage **0.0020** (0.20 %), p99 **0.0166**.

Why the recommended bounds:

| metric | bound | rationale |
|---|---|---|
| sky identity | ≤ 0.001 | exact regression contract (measured 0.0; historical defect 0.053) |
| veil DC | ≤ 0.005 | 0.5 % of full-range luma; below a 1 % smooth-field JND and ~2.6× the measured value; also below the owner-accepted `nrc_gain=25` mean (+0.0055) |
| veil AC | ≤ 0.005 | low-frequency ripple bound; measured 0.00456, so leaves ~10 % headroom; one run above this is a fail, not noise |
| coverage | ≤ 5 % | area with >+0.02 additive lift; measured 0.2 %, owner-accepted value was 17.7 % |
| p99 | ≤ 0.02 | 2 % outlier bound (≈5/255); measured 0.0166 |

GDENOISER itself recommends low-frequency/temporal stability for cache inputs,
so the AC term is gated rather than only the frame mean.

## CASE-0004 — RR/FG pair

Protocol: interleaved same-session launches, 3+ repeats per FG state (5 used),
RR cost measured **inside each launch**, median + spread reported, no cross-session
comparisons. 1920×1080 Native AA, NRC off, safe factory pose.

Measured: FG-off RR cost ~50 %, FG-on RR cost ~35 %, interaction ≈ −17 %,
all-on/off pair ≈ 67 %. The documented 31 % was a 1280×720 / 120-fps-cap artifact.
`DX12_FG_ASYNC=1` (opt-in env) improves FG-on fps +19–29 %, image mean diff
0.1–0.2 %, no device loss — candidate only, not a shipped default.

No "accept" bound exists yet: the case's original premise is refuted, and the
remaining decision is whether to re-scope CASE-0004 as a known GPU-bound cost with
an optional async-FG candidate, rather than a defect.
