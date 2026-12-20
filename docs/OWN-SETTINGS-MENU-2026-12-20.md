# Own settings menu instead of the copied video-settings UI (2026-12-20)

The owner noticed the Video Settings screen still used the copied "Reese's Sodium Options"-style
screen (`Dx12VideoSettingsScreen.java`). That screen, its theme, and the three mixins that existed
only to drive it are gone. Minecraft's own Video Settings screen is now shown untouched, with one
Redstone Renderer button appended at the end of its regular option list.

## What changed

- **Deleted** `gui/Dx12VideoSettingsScreen.java` (the copied full-screen dark UI, left-pane
  navigation, search and custom rows) and the three mixins that supported it:
  `GuiSetScreenMixin` (replaced vanilla Video Settings), `OptionsListRowMixin` and
  `OptionsListHeaderMixin` (only needed for the copied half-width list).
- **Added `mixin/VideoSettingsEntryMixin`**: injects at the tail of vanilla `OptionsSubScreen`
  `addContents()` only when the screen is exactly `VideoSettingsScreen`, and calls vanilla
  `OptionsList.addBig(Button)` with the existing label `Redstone Renderer Settings...`. The button
  opens our own `Dx12SettingsScreen`. No vanilla row, layout, colour, widget or title is replaced.
- **Expanded our own `gui/Dx12SettingsScreen`** (still vanilla `OptionsSubScreen` + `OptionsList`,
  its own simple Redstone categories) so it covers the Redstone-only fields that used to live only
  in the deleted screen:
  - **Rendering**: render scale, upscaling filter (bilinear/CAS fallback), fallback sharpness,
    native HUD.
  - **Display Output**: HDR10 output mode (off/auto/force) and HDR paper-white nits.
  - **Distant LOD**: enable, distance and mesh quality.
  - **Ray-Traced Sun Shadows**: existing shadow, sun angle, sample count, RR denoiser, penumbra,
    hand denoiser and strength fields.
  - **Path Tracing & Reflections**: path-traced lighting, block lights in path tracer, ray-traced
    sky, ray-traced reflections probe.
  - **Neural Radiance Cache**: existing NRC fields.
  - **Frame Generation**: only the real AMD FFX toggle and the motion gate. The dead built-in
    frame-generation/interpolation-weight controls are not exposed.
- The old copied `choice` helper wrapped Enum value labels in `Options.genericValueLabel`, which
  duplicated captions for all cycle buttons. It now returns the value label only, so labels read
  `Upscaling Filter: Bilinear`, `HDR10 Output: Auto (Windows HDR on)` and
  `Debug View: 0 · Composite`.
- Added English/Chinese translations and tooltips for every new field in this menu. F9 remains a
  second shortcut to the same own settings screen.
- Added an optional bench UI probe (`uiProbe` / `uiProbeKeep` scenario fields, `openUiProbe`) used
  only to open real screens during a run and leave them open for a real-window screenshot. Normal
  benchmark rows without `uiProbe` take the exact same path as before.

## Runtime evidence (real Minecraft 26.4 client, 2560×1440 window)

The packaged jar was installed on `DX12-26.4-factory` and launched through the existing bench
harness. The screens were opened in-process, then captured from the real window (the normal bench
swapchain dump is world-only by design):

- Vanilla Video Settings scrolled to the bottom, showing the normal vanilla rows plus the appended
  `Redstone Renderer Settings...` button:
  [video-settings-own-entry-20261220.webp](evidence/video-settings-own-entry-20261220.webp).
- Own `Redstone Renderer Settings` submenu at the top, showing Rendering and Display Output:
  [own-settings-submenu-top-20261220.webp](evidence/own-settings-submenu-top-20261220.webp).
- Own submenu scrolled to the bottom, showing NRC and Frame Generation fields:
  [own-settings-submenu-bottom-20261220.webp](evidence/own-settings-submenu-bottom-20261220.webp).

Reproduction scenarios (all under `bench/scenarios/`):
`ui-probe-vanilla-end.json`, `ui-probe-own-top.json`, `ui-probe-own-end.json`. They are not
benchmark baseline rows; they are UI smoke probes. The final normal path-trace build was left
running in-world after the probe runs (`path-trace-smoke` tag `own-menu-final-live`).

## Verification

- `java-mod/gradlew.bat -p java-mod build --no-daemon --offline` passes (tests included).
- Mixin config is now smaller: one entry injection instead of three UI-replacement/layout mixins.
- Final path-trace smoke on this build: 118.5 fps at 1715×964 render / 2560×1440 window, normal
  capture, no startup crash or missing-mixin error.
- Repo shipped defaults are unchanged; the factory instance was left aligned with the live opt-in
  path-trace profile (`rt_path_trace=1`, `rtx_lights=1`, `fg_interp_gate_px=48`).

## Remaining UI work

This change makes the menu ours and restores vanilla Video Settings; it does not finish UI truth
for every native setting. Provider key-value tuning for FSR4/RR, real sharpness/reactive inputs
(F-010/F-011) and any future path-trace slices still need native plumbing before they should get
controls in this submenu. Historical audits/status docs that mention `Dx12VideoSettingsScreen` are
records of the previous state and were intentionally not rewritten.
