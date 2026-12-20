# FSR 4 sharpening wiring (F-010-A)

This document describes how the existing Java **Sharpness** slider (`upscale_sharpness`,
0..100) now reaches the FidelityFX FSR 4.1.2 upscaler as well as the legacy CAS fallback.
It is deliberately separate from [FFX-PROVIDER-TUNING.md](FFX-PROVIDER-TUNING.md): sharpening
is **not** one of the `ffxConfigureDescUpscaleKeyValue` tuning keys (see "Why no ffxConfigure"
below), so it has different apply semantics from the five key/value overrides.

## Provider contract and units

Source inspected: `dx12native/native/third_party/fsr4/upscalers/include/ffx_upscale.h`
(FidelityFX SDK 2.4.0, `FFX_UPSCALER_VERSION_MAJOR/MINOR/PATCH` = `4/1/2` in the same header):

* `ffxDispatchDescUpscale::enableSharpening` — `bool`, "Enable an additional sharpening pass."
* `ffxDispatchDescUpscale::sharpness` — `float`, "The sharpness value between 0 and 1, where 0
  is no additional sharpness and 1 is maximum additional sharpness."

The same fields are already laid out in `renderer/crates/ffx/src/api.rs`
(`DispatchDescUpscale::enable_sharpening` at offset 392, `sharpness` at 396) and were already
copied into the dispatch descriptor; they simply had no setter before this change.

## Mapping

| Java `upscale_sharpness` | Native normalized fraction | `enableSharpen` | `sharpness` | Effect |
|---:|---:|---:|---:|---|
| 0 | 0.0 | 0 | 0.0 | FSR 4 sharpening off (provider-neutral) |
| 1..99 | 0.01..0.99 | 1 | same fraction | FSR 4 sharpening on, scaled |
| 100 | 1.0 | 1 | 1.0 | FSR 4 sharpening maximum |
| < 0 / > 100 | clamped to 0..1 (Java already clamps the slider) | > 0 | 0.0 / 1.0 | clamp |
| NaN (not produced by Java) | 0.0 | 0 | 0.0 | neutral, never forwarded |

`Fsr4Runtime::set_sharpness(fraction)` uses `fsr4_sharpening_from_fraction` for that mapping;
`fsr4_sharpening_from_slider(percent)` pins the Java `slider / 100.0` conversion for tests.
The resolved fields are clamped again inside `Fsr4Config::sharpening()` before they are put in
`ffxDispatchDescUpscale`, so the provider never sees a value outside `0..=1`.

The shared slider has two consumers, chosen by which path owns the output:

* **FSR 4 owns the output** (the default when the FSR 4 context is active): the sharpness portion
  is carried in every `ffxDispatchDescUpscale` (`enable_sharpening = fraction > 0`,
  `sharpness = clamped fraction`). The FSR 4 output is still copied/blitted without CAS; it is
  not sharpened twice.
* **FSR 4 does not own the output** (no context, disabled, or the FSR 4 dispatch failed and the
  frame fell back to the sampled present): the pre-existing CAS predicate
  `upscale_mode == 1 && sharpness > 0` is unchanged, and the same sharpness value drives the CAS
  filter only when `upscale_mode` is CAS. `upscale_mode` is still fallback-only; it does not
  gate FSR 4 sharpening.

Sharpness 0 is neutral for both consumers: `enable_sharpening=false`/`sharpness=0.0` in the
FSR 4 descriptor (identical to the pre-change hard-coded values) and `sharpen_requested == false`
on the CAS side. The shipped-profile claim is therefore preserved for any config with
`upscale_sharpness=0`.

## Apply mechanism: next FSR 4 dispatch, no context recreate

`ffxConfigure` is not used for sharpening. In FFX 4.1.2 the upscale key/value enum has exactly
five keys (`FVELOCITYFACTOR`, `FREACTIVENESSSCALE`, `FSHADINGCHANGESCALE`,
`FACCUMULATIONADDEDPERFRAME`, `FMINDISOCCLUSIONACCUMULATION`); there is no sharpening key.
`enableSharpening` and `sharpness` are inputs of `ffxDispatchDescUpscale`, read by the provider on
each `ffxDispatch` call. Therefore:

* a changed slider value updates `Fsr4Config` immediately and is carried by the **next FSR 4
  dispatch** — no restart, no deferred provider tuning, no `ffxConfigure` call;
* no context is destroyed or recreated, no `deviceWaitIdle` is added, and no new FFX call is
  inserted into the frame. The existing dispatch site, its `rebindOwnDrawState`/barrier handling,
  and the Frame Generation / Ray Regeneration ordering are unchanged;
* when no context exists yet (before the first FSR 4 frame or before a render-size/flags
  recreate), the same value is already stored and used by the context's first dispatch, and it is
  logged in the context-creation line;
* `dx12Fsr4SetConfig(enabled, quality)` keeps its existing two-argument ABI and only changes
  enable/quality; it does not overwrite the sharpening fields.

`sharpening_apply_decision` returns `Unchanged` for an equal resolved config and `NextDispatch`
for a differing one; there is intentionally no recreate branch.

## Transport / ABI

No new JNI export or ABI change is needed. The existing path already carries both values:

```
Dx12Backend.pushUpscaleParams()
  -> Dx12Native.dx12SetUpscaleParams(upscale_mode, upscale_sharpness / 100.0f)   // existing ABI
  -> state::Bridge::set_upscale_params(mode, sharpness)                          // native
       -> upscale_params = { mode, clamp(sharpness, 0, 1) }                      // CAS predicate
       -> fsr4.set_sharpness(clamp(sharpness, 0, 1))                             // FSR 4 config
```

Java calls `pushUpscaleParams()` at backend init and from the Sharpness and Upscaling Filter
slider callbacks (`Dx12SettingsScreen`), so both initial state and interactive changes reach the
native runtime. `pushFsr4Config()` remains responsible for `enabled`/`quality` only.

## Logs and status

All lines go to the Rust diagnostic sink (`dll-diag.log`), not Minecraft's log:

* on a resolved sharpening change (`set_sharpness` returns `true`):
  ```
  [dx12-fsr] sharpness changed: sharpen=1 sharpness=0.60 (source=dx12SetUpscaleParams; ffxDispatchDescUpscale fields; applies=next FSR4 dispatch; context_recreate=0; legacy CAS fallback predicate unchanged)
  ```
  Unchanged pushes do not log, so dragging the slider does not flood the sink.
* at FSR 4 context creation, the resolved provider config is part of the creation line:
  ```
  [dx12-fsr] creating context maxRender=857x482 maxUpscale=1280x720 quality=Quality(1) sharpen=1 sharpness=0.60 flags=0x1a9 (auto-exposure|depth-inverted|non-linear)
  ```
* at FSR 4 dispatch evidence (first three and every 600th successful dispatch), the descriptor
  fields actually sent are logged:
  ```
  [dx12-fsr] blit-path dispatch ok #1: src=857x482 out=1280x720 ... reset=1 sharpen=1 sharpness=0.60 (0.42 ms)
  ```
* the existing `[dx12-fsr] config enabled=… quality=… sharpen=… sharpness=…` line keeps showing
  the resolved values, and `dx12GetFsr4Status` now appends
  `| sharpening: sharpen=<0|1> sharpness=<0.00..1.00> apply=next-fsr4-dispatch`.
* the existing `[dx12-blit] upscale params:` line still reports the CAS-side `mode`/`sharpness`
  and now states that the FSR 4 output bypasses CAS and receives the same sharpness in its
  dispatch.

## Defaults and the shipped profile

`Fsr4Config::default()` stays `enabled=false`, `enable_sharpening=false`, `sharpness=0.0`;
`Fsr4Runtime::set_sharpness(0.0)` is a no-op on a fresh runtime. A config file with
`upscale_sharpness=0` therefore produces the exact pre-change FSR 4 descriptor and no CAS, and
the legacy non-FSR path is byte-for-byte unchanged.

**Observed discrepancy in this tree:** `Dx12Config`'s field initializer and literal load
fallback for `upscale_sharpness` are both `60` (`java-mod/.../config/Dx12Config.java:217,1109`),
not `0`. This change deliberately does **not** alter config defaults (they are owner-gated and
outside this slice's ABI/semantics change). Consequently, a fresh install or a properties file
that omits `upscale_sharpness` will now feed `0.60` into both FSR 4 sharpening (and CAS only if
`upscale_mode=1`). If the owner intends the shipped default to be `0`, that is a one-line config
default/migration change in `Dx12Config` (field + `load` fallback), not a provider-side change.

## Java UI text

`en_us.json` and `zh_cn.json` for `options.redstonerender.upscale_sharpness.tip` now state that
the slider drives FSR 4 sharpening when FSR 4 owns the output (applied from the next frame) and
drives the CAS fallback only on the non-FSR present when the fallback filter is CAS; 0% disables
both. The `upscale_mode` tooltip already said it is fallback-only and is unchanged.

## Verification (CPU-only)

Commands and results are in the change report. Tests added:

* `redstone_ffx::upscale::tests::sharpening_mapping_matches_the_ffx_412_dispatch_units_and_clamps`
  — 0..100 -> 0..1 mapping, enable threshold (`> 0`), clamps, NaN/inf neutrality.
* `redstone_ffx::upscale::tests::sharpening_changes_apply_on_the_next_dispatch_without_recreating_the_context`
  — default neutral, no-op on equal value, `NextDispatch` decision, status fields, clamp/disable,
  no context created or error reported.
* `redstone_ffx::upscale::tests::creation_and_change_logs_name_the_resolved_sharpening_fields`
  — the context-creation and change log formatters carry `sharpen=… sharpness=…`, and the change
  line says `context_recreate=0`.
* `redstone_native::state::tests::the_upscale_param_push_is_recorded_clamped_and_drives_the_cas_predicate`
  (extended) — `dx12SetUpscaleParams` mirror into `Fsr4Config`, default neutrality, mode-0
  FSR 4 sharpening independent of CAS mode, `pending_next_context=0`, no device/session created,
  and `dx12Fsr4SetConfig` not clobbering sharpening.

No live/GPU run was performed in this slice (client left untouched). The provider's acceptance
of the descriptor fields and any visual edge-energy change at 0 -> 1 remains to be measured
in-world; the SDK header contract and the `ffxDispatchDescUpscale` offsets are the static
evidence here. Residual risk is listed in the change report.

## Provenance

* `ffx_upscale.h` (FidelityFX SDK 2.4.0, FSR Upscaler 4.1.2), AMD FidelityFX SDK; inspected from
  the local SDK source mirror at `dx12native/native/third_party/fsr4/upscalers/include/`.
* Existing dispatch layout and `ffxDispatchDescUpscale` offsets: `renderer/crates/ffx/src/api.rs`
  (already pinned by `dispatch_desc_layout_matches_the_sdk`).
* Prior tuning slice: `renderer/docs/FFX-PROVIDER-TUNING.md`.
