# Opt-in full-primary history validity + look-dev knobs (2026-12-21)

Status: **Java-only slice implemented, built and unit-tested offline; not runtime-tested on a
GPU/client** (no client launch, deploy, or benchmark by this unit; owner/lead GPU window owns the
runtime A/B). Branch `swarm/fp-history`, worktree `.agents/worktrees/fp-history`, based on
`main` `2836777`. No default behaviour, shipped config, native/Rust/HLSL file, ABI pin or asset
was changed. No commit was pushed or merged.

Files changed:

- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceHistoryKnobsTest.java` (new, 6 tests)
- `docs/FULL-PRIMARY-HISTORY-KNOBS-2026-12-21.md` (this file)
- `docs/EXPOSURE-ATRIUM-ROOTCAUSE-2026-12-21.md` (companion exposure audit/A-B proposal)

Existing `PathTrace*Test.java` files were not modified; all 187 Java tests pass.

## 1. Environment knobs

All are read once at JVM class initialization (same pattern as the existing switches) and are
**off / neutral by default**. Unset values generate the previous shader source byte-for-byte
(verified by tests; the default history template is still `FULL_PRIMARY_PS` + the two previous
replacements, and the default guided/full-primary emission statements are the exact prior
literals).

| env var | default | values / clamp | effect |
|---|---:|---|---|
| `DX12_PT_FULL_HISTORY_VALIDATE` | `0` (off) | existing `flag()` vocabulary (`1/on/true/yes`) | Enables the per-pixel history validity tag in the full-primary history shader: bit 10 of the tag is first-bounce coverage, low 10 bits are a hash of the decoded diffuseAlbedo/F0 guide. A history sample whose tag disagrees with the current pixel is rejected (weight = mismatch weight). |
| `DX12_PT_FULL_HISTORY_CLAMP` | `0.25` | finite float clamped to `[0, 2]`; blank/invalid/non-finite -> 0.25 | Relative history clamp half-window: `lo = max(0, current*(1-window) - 0.02)`, `hi = current*(1+window) + 0.02`. Default 0.25 reproduces `current*0.75 - 0.02` / `current*1.25 + 0.02`. The +/-0.02 bias stays fixed. |
| `DX12_PT_FULL_HISTORY_WEIGHT` | `0.65` | finite float clamped to `[0, 1]`; invalid -> 0.65 | History mix weight for accepted/tag-matching pixels: `lerp(current, clamp(hist, lo, hi), weight)`. |
| `DX12_PT_FULL_HISTORY_MISMATCH_WEIGHT` | `0.0` (reject) | finite float clamped to `[0, 1]`; invalid -> 0.0 | History mix weight when a present per-pixel tag mismatches. Only used when validation is on; default 0 keeps only the current sample on a mismatch. Values >0 give partial history (soft reject). |
| `DX12_PT_PRIMARY_EMISSION_SCALE` | `1.0` | `off/false/no` -> 0, `on/true/yes` -> 1, finite numeric clamped to `[0, 4]`; invalid/non-finite -> 1.0; negative numeric -> 0 | Multiplies the additive primary-emission term. Guided composite: linear-HDR emission is multiplied before `AcesFitted` (`outColor += AcesFitted(NonNeg(E.rgb) * scale)`); full-primary: `radiance += NonNeg(E.rgb) * scale` before exposure/ACES. `0` disables the additive term for A/B. 1.0 emits the exact previous source strings. |

Mechanism logging: when `DX12_PT_PRIMARY_EMISSION_SCALE != 1.0` and the first emission copy
succeeds, one line is written to stderr (`latest.log`):

```
[rt-path-trace] primary emission scale=<value> env=DX12_PT_PRIMARY_EMISSION_SCALE (default 1.0; linear-HDR emission scaled before the ACES fit/add; 0 disables the additive term)
```

At scale 1.0 no new line is emitted, so default logs are unchanged. The history knobs are
compiled into the full-primary pipelines only (the guided/default and debug shader sources never
see them), and are logged implicitly by the existing full-primary mechanism line (`history=Stage-C`)
— no new history log was added, so the default guided log surface stays unchanged.

## 2. Per-pixel history tag mechanism

Only the full-primary history shader is affected (the guided/default `COMPOSITE_HISTORY_PS` is
untouched; it already uses alpha 1.0). In the baseline `FULL_PRIMARY_HISTORY_PS`, after the clamp
and mix the history alpha was always written as 1.0 and never read. With
`DX12_PT_FULL_HISTORY_VALIDATE=1`:

1. **Tag code** (`FullPrimaryHistoryTagCode`, in the generated full-primary history shader):
   - uncovered pixel (`covered == false`): code `1`;
   - covered pixel: `1025 + (h & 1023)`, where `h` is a 32-bit xor-multiply hash of the decoded
     guide quantized to the same precision the decoders use: `r,g,b` = `round(saturate(diffuseAlbedo) * 255)`,
     `fr,fg,fb` = `round(saturate(specularF0) * 127)`. Constants:
     `r*73856093 ^ g*19349663 ^ b*83492791 ^ fr*2654435761 ^ fg*40503 ^ fb*977`.
   - The code range is `1..2048`; `1024` is reserved for the untagged 1.0 alpha sentinel.
2. **Alpha encoding:** `alpha = code / 1024.0`, which is exactly representable in FP16 for every
   code `1..2048` (step 1/1024 in `[0,2]`), so the tag survives the RGBA16F ping-pong target
   exactly. The current frame's history-mode pixel writes `current.a = tag alpha` alongside RGB.
3. **Check on the next frame:** `FullPrimaryHistoryStoredCode(alpha) = round(clamp(alpha,0,2)*1024)`.
   A stored alpha that is not the untagged seed (`1.0`) and decodes to a different code is a
   mismatch; `histWeight` becomes `DX12_PT_FULL_HISTORY_MISMATCH_WEIGHT` (default 0 = reject the
   history RGB on that pixel). Otherwise `histWeight = DX12_PT_FULL_HISTORY_WEIGHT`. Alpha outside
   `[0,2]` is treated as a mismatch.
4. **Seed / first frame:** a history-less frame is computed with the base `FULL_PRIMARY_PS` (no
   history read; alpha stays 1.0 as before). The next frame's history sample therefore has
   alpha `1.0`, which is treated as an **untagged wildcard for that single frame**; the frame writes
   proper tags again, and from then on mismatches are enforced. No valid covered/uncovered tag
   ever produces alpha 1.0 (covered codes are `1025..2048` -> alpha `1.00098..2.0`; uncovered is
   code 1 -> alpha `0.000977`), so the sentinel cannot collide with a real tag.
5. **Ping-pong / reseed / format safety:** unchanged from the existing `historyContinuous()` gate:
   same preview mode, size, `RGBA16F` target format, exact frame-index sequence and exact camera
   position/basis/tan-half-FOV; `closeHistory`/`ensureHistory` reset indices/validity on resize or
   format change; debug views never use history. The tag is only an extra per-pixel acceptance test
   inside the history shader, so every existing discontinuity path still seeds with alpha 1.0.
   Hash collisions: two different guides colliding in the 10-bit hash is possible (1/1024) and
   would accept a mismatched history sample; the coverage bit is exact and separate. This is a
   heuristic gate, not a cryptographic identity.
6. **Cost:** the tag adds a handful of integer ops per history pixel in the full-primary history
   shader only; the emitted default and guided shaders are unchanged. No new resource, pass, ABI or
   Rust/HLSL source. The existing `PT_FULL_*` defines and pipeline cache keys are unchanged
   (the knobs are static per process, so one source per process).

The CPU mirror helpers (`historyGuideHash`, `historyTagCode`, `historyTagAlpha`,
`historyTagCodeFromAlpha`, `historyTagAccepted`, `fullPrimaryHistoryBlock`,
`fullPrimaryHistoryHelpersSource`) are pure and unit-tested; pinned CPU values for
`(255,128,64,127,100,50)` are `hash 898 -> covered code 1923`, etc.

## 3. Default-off / source contract evidence (tests)

`PathTraceHistoryKnobsTest` (6 tests) covers:

- env names, defaults, parsers (flag vocabulary; `boundedFinite` fallbacks/clamps;
  `emissionScale` off/on/numeric/clamp/fallback), and the static-final env-read wiring;
- bit-for-bit default source: `fullPrimaryHistoryBlock(false, 0.25, 0.65, *)` equals the exact old
  literal block; `fullPrimaryHistorySource()` equals `fullPrimarySource()` with exactly the old
  history declaration and clamp/mix; the guided source equals its text block with only the existing
  specular-scale replacement; both base templates still contain the original unscaled emission
  statements; helper text is empty while validation is off;
- emission helpers: scale 1.0 returns the exact original literals, 0.5/0/2.5 produce the expected
  scaled statements (`hlsf` 6 decimals);
- tuned history blocks: window/weight changes, clamp at 0, tag gate statements, mismatch-weight
  paths, helper source tokens;
- tag pure logic: pinned hash values, input clamps, `code -> alpha -> code` round-trip for all
  2048 codes, seed sentinel behavior, invalid stored alphas;
- source wiring: existing history reseed conditions retained, helpers/block/scale hooks present,
  scale mechanism log present and guarded by `PRIMARY_EMISSION_SCALE != 1.0f`, `emissionScaleLogged`
  set/reset, default unconditional emission log unchanged.

Command run (from the worktree, main checkout workdir per worker-isolation contract):

```
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/worker-isolation.ps1 -Action test-java -Worker fp-history -Worktree .agents/worktrees/fp-history
```

Result: `exitCode : 0`, `BUILD SUCCESSFUL`; `java-mod/build/test-results/test` totals from that
run: **31 suites, 187 tests, 0 failures, 0 errors, 0 skipped** (new file: 6 tests). Full log:
`.agents/workers/fp-history/logs/test-java-20261221-141629-340.log` (worktree-relative path is
under the main checkout's `.agents/workers`; the last successful run is the evidence).

Additional offline compile check (not part of the repo build): the generated full-primary history
shader was dumped from the compiled Java classes and compiled with DXC
`-T ps_5_1 -E main -WX` for (a) the default untagged history source, (b) tagged history with
window 0.5 / weight 0.8 / mismatch weight 0.3 and emission scale 2.0, (c) the default seed source
and (d) the seed source with emission scale 0.5; the guided composite was also compiled at emission
scale 1.0, 0.5 and 0.0. All returned exit 0. (DXC: Windows Kits 10.0.26100.0 x64.) The dump used
temporary classes under `java-mod/build/ptcheck` (build output only, not source).

A DXC compile during development caught one syntax error in the tuned (non-default) history block
(`hi = ... + 0.02);`); it was fixed to `... + 0.02;` and the tests/DXC check were re-run. This is
why the opt-in path was compiled even though the Java unit tests do not invoke DXC.

## 4. Not done / open items

- No runtime GPU capture with `DX12_PT_FULL_PRIMARY=1` + `DX12_PT_FULL_HISTORY_VALIDATE=1` was
  run by this unit (lease/worker constraint). The opt-in path is therefore **source/DXC-validated,
  not visually validated**. Acceptance for visual use: same-pose full-primary captures at
  default vs validate=1, edge-band/silhouette crop review, motion/ghost test (flatbox strafe/pan
  and max-quality motion), and a geometry-matched noise metric; any ghosting is an immediate
  reject. Keep off by default until then.
- Auto-exposure gain logging was deliberately **not added**. The full-primary auto exposure is
  evaluated per tone-map pixel and writes no scalar; logging the actual shader gain requires a new
  1x1/readback target or a once-per-frame gain pass, and the previously rejected `f75da2b` slice
  did exactly that (see `docs/FP-GAIN-PASS-DIAGNOSIS-2026-12-21.md`). A CPU-side estimate from
  textures without that pass is not available in this Java class, and faking one from the PNG
  would be misleading. Therefore the existing per-pixel auto exposure is left untouched and no
  gain log is emitted. If desired later, the minimum honest implementation is a separate owner-
  approved slice with a readback and periodic (e.g. every 60 frames) log, not a per-frame pass.
- The emission scale is default 1.0 and is not a look recommendation; the Atrium paired A/B in
  `docs/EXPOSURE-ATRIUM-ROOTCAUSE-2026-12-21.md` §5 is the acceptance test for any future
  calibration.
