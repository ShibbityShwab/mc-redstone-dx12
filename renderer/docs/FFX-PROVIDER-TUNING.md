# FidelityFX provider tuning (F-010 / F-011 / F-014)

This document describes the Java-configurable tuning surface for the two FidelityFX providers the
renderer owns: the **FSR 4.1.2 upscaler** and the **FSR Ray Regeneration 1.2.1 denoiser**. It covers
the same key/value API the environment variables use (`DX12_FSR4_*`, `DX12_RR_*`), now reachable
from `config/redstonerender.properties` and the in-game **Provider Tuning** section.

The pure request builders, clamps, SDK key IDs and the default-preserving apply loops live in
`renderer/crates/ffx/src/provider_tuning.rs`. `upscale.rs` and `rayregen.rs` own the runtimes.

## Key/value controls

Each key is stored as a **slider position** integer in `config/redstonerender.properties`:

* `0` (the shipped default) means **provider default**: native stores *no override* for that key,
  and no `ffxConfigure` call is made for it. The provider's own defaults remain in force.
* `1..=101` maps linearly to the wrapper's finite bounds: position `1` is the lower bound, position
  `101` is the upper bound. This matches the existing slider style (integer positions in config;
  float values are computed at push time).

All 11 single-float keys are exposed. The two-float Ray Regeneration debug-view depth-bounds key
(`DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MIN/MAX` in the environment) is deliberately **not** exposed
through this single-float path.

| Effect | Key | Property | Range | Wrapper source |
|---|---|---|---|---|
| FSR4 `0` | `0` velocity-factor | `fsr4_velocity_factor` | 0..1 | `ffx_upscale.h` |
| FSR4 `0` | `1` reactiveness-scale | `fsr4_reactiveness_scale` | 0..1,000,000 | wrapper cap for `+inf` |
| FSR4 `0` | `2` shading-change-scale | `fsr4_shading_change_scale` | 0..1,000,000 | wrapper cap for `+inf` |
| FSR4 `0` | `3` accumulation-added-per-frame | `fsr4_accumulation_added_per_frame` | 0..1 | `ffx_upscale.h` |
| FSR4 `0` | `4` min-disocclusion-accumulation | `fsr4_min_disocclusion_accumulation` | -1..1 | `ffx_upscale.h` |
| RR `1` | `0` cross-bilateral-normal-strength | `rr_cross_bilateral_normal_strength` | 0..1 | wrapper policy |
| RR `1` | `1` stability-bias | `rr_stability_bias` | 0..1 | wrapper policy |
| RR `1` | `2` max-radiance | `rr_max_radiance` | 0..1,000,000 | wrapper policy |
| RR `1` | `3` radiance-clip-std-k | `rr_radiance_clip_std_k` | 0..100 | wrapper policy |
| RR `1` | `4` gaussian-kernel-relaxation | `rr_gaussian_kernel_relaxation` | 0..1 | wrapper policy |
| RR `1` | `5` disocclusion-threshold | `rr_disocclusion_threshold` | 0..1 | wrapper policy |

The SDK does not publish per-key denoiser ranges beyond the element type; the RR bounds above are
the wrapper's broad finite policy clamps already used by the environment path (see
`provider_tuning.rs`). Finite out-of-range values are clamped by the native request builder. NaN is
reserved by the JNI protocol for "clear this override" and is never passed to `ffxConfigure`.

## JNI / native protocol

New additive ABI v2 export (201st Java native):

```java
public static native void dx12FfxSetProviderTuning(int effect, int key, float value);
```

* `effect`: `0` = FSR 4 upscaler, `1` = Ray Regeneration. Any other value is rejected (logged to the
  diagnostic sink, no state change, no throw across JNI).
* `key`: zero-based ordinal in the SDK enum order (mapping is pinned by
  `provider_tuning_key_ordinals_match_the_sdk_enum_order` in `provider_tuning.rs`). Unknown keys
  and the two-float RR bounds key are rejected.
* `value`: a finite override, validated/clamped exactly like an environment override; `Float.NaN`
  clears the override (identical to the key never having been set). `+/-inf` is rejected.

`Dx12Backend.pushFfxProviderTuning()` runs at backend init and after every tuning slider change. It
pushes all 11 keys, sending `NaN` for keys at position `0`; native treats an unchanged value as a
no-op (no log, no state churn), so the default configuration produces only clear operations on
already-unset keys and **never** calls `ffxConfigure`.

The Ray Regeneration effect is stored on **both** the live direct-diffuse runtime and the path-trace
four-signal runtime (`rayregen` and `rayregen_path_trace`), so either context honours the same
settings.

## When overrides take effect

Overrides are stored on the runtime immediately and are applied with `ffxConfigure` inside
`apply_tuning_to_context` / `tune_new_context` **when the next provider context is created** — for
example on a game restart, a render-resolution change, or a signal change. The currently running
context is intentionally not reconfigured in place: FFX contexts may have GPU work in flight, and
destroying/recreating them from a settings change would race the render thread. The settings-screen
tooltips state this explicitly instead of claiming the change is live. This is the deferred-apply
option allowed by the task; it is not a live `ffxConfigure` claim.

Sharpening is not one of these key/value overrides: FFX 4.1.2 has no `ffxConfigure` sharpening
key, and `enableSharpening`/`sharpness` travel in `ffxDispatchDescUpscale`. The shared Java
Sharpness slider is wired to those dispatch fields (applied on the next FSR 4 dispatch, no
context recreate) while keeping the CAS fallback predicate; see
[FSR4-SHARPNESS.md](FSR4-SHARPNESS.md).

When a context is created, the runtime logs:

* FSR4: `[dx12-fsr] tuning applied: attempted=... applied=... failed=... | ...` (or the default
  "off" line when no override is stored / no `ffxConfigure` call is made).
* Ray Regeneration: `[rt-denoise] provider defaults (ffxQuery GetDefaultKeyValue): ...` (all seven
  provider defaults queried and logged once per context, unchanged from before), then either the
  applied report or `tuning: off (no ... key overrides; provider defaults kept)`.

An `ffxConfigure` failure for one key is recorded per key in the report (`<key>=FAILED(...)`) and
leaves the provider running with the other defaults/overrides; it is not reported as success.

## Honest status

Both runtime status lines (`dx12GetFsr4Status`, `dx12RtDenoiseStatus`) append three fields:

```
tuning_requested=<override summary or off>
pending_next_context=<0|1>
applied_to_current_context=<summary applied at creation, or (no context)>
```

* `tuning_requested` is what Java/environment has asked for right now.
* `applied_to_current_context` is what the current context actually received (or `(no context)`).
* `pending_next_context=1` means the requested overrides differ from the current context and will
  be applied when the next context is created. This makes the deferred-apply behavior visible
  rather than hiding it behind a success-looking log.

Ray Regeneration provider defaults are never hard-coded: they are queried via
`ffxQueryDescDenoiserGetDefaultKeyValue` for each created context and logged in the status/report.
When a key is overridden, the queried default is still shown in that log line alongside the
requested override summary, so default-versus-overridden is explicit. (The status line shown in the
log is the wrapped runtime line; there is no separate on-screen status widget in this slice.)

## Precedence and environment

* Environment variables are read once at runtime construction, as before.
* Java config pushes each key on backend init and on every slider change. A finite Java override
  replaces that key's stored override (including an environment-derived one); a Java position of
  `0` clears it, returning that key to the provider default. Other keys untouched by Java keep any
  environment override. With no environment variables and all sliders at `Provider default`, no
  override exists and no `ffxConfigure` call is made.
* Shipped defaults write all 11 keys as `0` in a fresh config, so the default profile is unchanged
  from the pre-tuning behavior.

## Verification (CPU-only)

* `cargo test -p redstone-ffx --lib --offline` — key ordinals, setter clamping/clear,
  default-neutral apply (zero `ffxConfigure` calls), request layout/value tests, runtime setter and
  status tests.
* `cargo test -p redstone-native --lib --offline` — Bridge/JNI protocol test: default has nothing
  pending, finite override clamps and stores on both RR runtimes, repeated clamped value is a
  no-op, NaN clears, invalid effect/key/infinity rejected, no device/context created.
* `python renderer/tools/abi/gen_abi.py --check` — ABI manifest/signature/doc consistency.
* Java `Dx12ProviderTuningConfigTest` — fresh-install persistence, load/clamp, setter save and
  reload round-trip, range mapping, translation keys.

No GPU/client run is part of this slice: the real provider call path at context creation was
already covered by the existing env-tuning tests; this change only adds the Java/JNI store-and-push
path and was verified by unit/ABI gates. A live in-world A/B and provider validation-log check is
still required to claim measured visual effect (see residual caveats in the task report).
