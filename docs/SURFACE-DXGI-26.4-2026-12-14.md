# Surface / DXGI semantics for Minecraft 26.4

**Date:** 2026-12-14
**Branch:** `swarm/mc-surface` (worktree `mc-surface`)
**Scope:** Java `GpuSurface` adapter semantics, the Rust product's DXGI present contract, and the
frozen C++ oracle boundary. **No client, GPU, build-and-deploy or benchmark run was performed.**

Machine authority: `C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\26.4\minecraft-CLIENT-only.jar`,
inspected with `javap -p -c`. The exact facts below are re-checked by
`scripts/verify-surface-26.4.ps1` (36/36 checks pass on the jar above).

---

## 0. Bottom line

1. **`createSurface`'s third argument is `preferDXGI`, not vsync.** `Minecraft` passes
   `options.preferDXGIPresent().get() && deviceInfo.features().dxgiSurface()`. The boolean we
   called `vsync` since the 26.3 port was a semantic misread: it never controlled presentation.
   `preferDXGIPresent` defaults to **false**, so a default launch deliberately passes `false`.
2. **A native D3D12 backend cannot honour `preferDXGI=false` with a non-DXGI surface.** Its only
   present path is an `IDXGISwapChain3` owned by our command queue. Both values therefore create
   the same DXGI surface; `isDXGI()` reports the *actual* surface (`true`), and the requested
   preference is recorded in one diagnostic line. This is not a lie: the game's `isDXGI()` branch
   is exactly what tells `Window` that borderless-fullscreen padding is unnecessary.
3. **`DeviceFeatures.dxgiSurface` is a capability, not a copy of the option.** It gates whether
   `Minecraft` is allowed to pass `preferDXGIPresent` through at all. A D3D12 backend always
   answers `true`; its default value for the option remains `false`.
4. **vsync stays in `GpuSurface.Configuration.presentMode()`.** `Minecraft` derives it with
   `PresentMode.getSupportedVsyncMode(surface.supportedPresentModes(), enableVsync)`, separately
   from the `createSurface` boolean. The adapter now validates the configured mode and never
   feeds the preference into the native present-mode ordinal.
5. **Our advertised present modes did not match the 26.4 DXGI contract.** The frozen C++ oracle
   reports `{IMMEDIATE, FIFO, FIFO_RELAXED}`; Mojang's `D3D12GpuSurface` reports
   `{IMMEDIATE, MAILBOX, FIFO}` only with tearing and `{MAILBOX, FIFO}` without, and *throws* for
   `FIFO_RELAXED`. The Java adapter now filters the native list to the contract (dropping
   `FIFO_RELAXED`, keeping `FIFO` mandatory), and the Rust product implements the full mapping,
   including `MAILBOX -> Present(1, DXGI_PRESENT_DO_NOT_WAIT)` with a safe dropped-frame result.

---

## 1. Exact 26.4 API assumptions (jar)

| Assumption | `javap` evidence |
|---|---|
| `GpuDevice.createSurface(long, BooleanSupplier, boolean)` returns `GpuSurface` | `public abstract com.mojang.renderpearl.api.device.GpuSurface createSurface(long, java.util.function.BooleanSupplier, boolean);` |
| `GpuDeviceBackend.createSurface(...)` has the same arity and returns `GpuSurfaceBackend` | `GpuSurfaceBackend createSurface(long, java.util.function.BooleanSupplier, boolean);` |
| `GpuSurface.isDXGI()` / `GpuSurfaceBackend.isDXGI()` exist | `public abstract boolean isDXGI();` on both interfaces |
| `DeviceFeatures` leads with `dxgiSurface` and has nine booleans | `private final boolean dxgiSurface;`, `public boolean dxgiSurface();`, constructor `(ZZZZZZZZZ)V` |
| `GpuSurface.Configuration` is `(width, height, presentMode)` | record components in that order; `presentMode()` is the vsync carrier |
| `PresentMode` ordinals are fixed | declaration order `IMMEDIATE, MAILBOX, FIFO, FIFO_RELAXED` = 0,1,2,3 |
| `Minecraft` passes `preferDXGIPresent && dxgiSurface` | in `Minecraft(GameConfig)`: `Options.preferDXGIPresent()` -> `Boolean.booleanValue()` -> `ifeq`; `DeviceFeatures.dxgiSurface()` -> `ifeq`; then `GpuDevice.createSurface(hwnd, window::isValid, boolean)` |
| `isDXGI()` is behaviourally significant | after creation: `platform==WINDOWS && !windowSurface.isDXGI()` -> `Window.setNeedsBorderlessFullscreenPadding(Z)V`; it is also appended to the F3 system report (`DXGI, acquired, suboptimal, …`) |
| `preferDXGIPresent` is not read anywhere else in the frame | the only `Minecraft` reference to `Options.preferDXGIPresent` is the `createSurface` argument; `enableVsync` is read later in `renderFrame` for `getSupportedVsyncMode` only |
| `D3D12GpuSurface` is a Vulkan-backend interop surface | class lives in `com.mojang.renderpearl.backend.vulkan`; constructor takes `VulkanDevice`; fields include `vkImportedSemaphore`, `vkImportedImages`, `vkImportedImageMemories`, `fenceSharedHandle`, `d3dBlitTargets`; `available(VkPhysicalDevice, FeatureSet)` gates it on import capabilities. Its swapchain is created for a private D3D12 queue, blitted from a Vulkan image, then copied into the DXGI swapchain image. |

### 1.1 The gate, verbatim from bytecode

```
Options.preferDXGIPresent().get()
  && DeviceInfo.features().dxgiSurface()
  ? true : false
-> GpuDevice.createSurface(window.handle(), window::isValid, boolean)
-> windowSurface.isDXGI()
-> window.setNeedsBorderlessFullscreenPadding(platform == WINDOWS && !isDXGI)
```

`Options` constructs `preferDXGIPresent` with `OptionInstance.createBoolean(..., false)`: the
default is false. That is why the adapter's self-test must not interpret false as "vsync off" or
"no DXGI"; it must exercise the value the game passes (`true` when the option and capability are
both on).

---

## 2. Mojang's DXGI surface contract (behavioural oracle, no code copied)

`com.mojang.renderpearl.backend.vulkan.D3D12GpuSurface` implements:

| Member | Behaviour |
|---|---|
| `isDXGI()` | `return true` |
| `acquireNextTexture()` | no-op (`return`): a DXGI flip-model surface implicitly acquires; `blitFromTexture` reads `currentBackBufferIndex()` |
| `isSuboptimal()` | `return false`; its private queue/fence makes presentation synchronous with its own blit |
| `configure(Configuration)` | sets the present mode, recreates the swapchain when width/height change; `FLIP_DISCARD`, buffer count 3, `ALLOW_TEARING` if `DXGIFactory5.checkTearingSupport()`, format `R8G8B8A8_UNORM`, `SetMaximumFrameLatency(2)`, `MakeWindowAssociation(hwnd, 3)` |
| `present()` | `IMMEDIATE -> Present(0, 512 /* ALLOW_TEARING */)`; `MAILBOX -> Present(1, 4 /* DO_NOT_WAIT */)`; `FIFO -> Present(1, 0)`; `FIFO_RELAXED -> throw IllegalStateException` |
| `supportedPresentModes()` | tearing ? `{IMMEDIATE, MAILBOX, FIFO}` : `{MAILBOX, FIFO}` |

The contract our adapter must satisfy is **the interface semantics above**, not the
Vulkan↔D3D12 image-import machinery that implements it for the Vulkan backend.

---

## 3. What changed in this tree

### 3.1 Java adapter

| File | Change |
|---|---|
| `java-mod/.../dx12/Dx12SurfaceContract.java` | New pure mapping (no Minecraft types): ordinals, DXGI mode filter, `actualIsDXGI`, `DXGI_SURFACE_FEATURE`, preference diagnostic. This is the single source for the adapter's contract translation and is unit-tested without a DLL. |
| `Dx12Device.createSurface` | `boolean vsync` -> `boolean preferDXGI`; Javadoc records that `Minecraft` passes `preferDXGIPresent && dxgiSurface`; passes the value to the surface; `DeviceFeatures` uses `Dx12SurfaceContract.DXGI_SURFACE_FEATURE` (true) with an explicit comment that this is the capability gate. |
| `Dx12GpuSurface` | Constructor takes `(hwnd, preferDXGI)`; records it; logs `preferDXGI=… -> DXGI flip-model swapchain … vsync is selected separately via PresentMode`; `isDXGI()` returns the actual surface via the contract helper; `configure` validates against the advertised mode list and logs the mode ordinal plus derived vsync; advertises only the contract mode subset; `clearToRed` renamed `clearBackBuffer` because the native null-source branch clears black. |
| `Dx12Backend.selfTestSurface` | Passes `preferDXGI=true` (the game's value when the option is on), asserts `DeviceFeatures.dxgiSurface`, `isDXGI()`, `FIFO` present and `FIFO_RELAXED` absent, and logs the selected mode. |
| `Dx12SurfaceContractTest` | 8 unit tests: ordinals, tearing/non-tearing lists, `FIFO_RELAXED` rejection, FIFO fallback, dedupe/unknown ordinals, both preference values resolving to DXGI, diagnostic wording. |
| `scripts/verify-surface-26.4.ps1` | 36 bytecode checks covering the API shape, `Minecraft` gate/order, `PresentMode` ordinals, Mojang's present table and mode advertisement, plus compiled-adapter shape. |

### 3.2 Rust product (`renderer/crates/gpu`)

`PresentMode` now implements the 26.4 DXGI table:

* `supported(allow_tearing)` / `supported_ordinals(allow_tearing)`:
  `{IMMEDIATE, MAILBOX, FIFO}` / `{0,1,2}` with tearing, `{MAILBOX, FIFO}` / `{1,2}` without.
* `present_params`: `IMMEDIATE -> (0, ALLOW_TEARING iff allowed)`,
  `MAILBOX -> (1, DXGI_PRESENT_DO_NOT_WAIT)`, `FIFO -> (1,0)`, `FIFO_RELAXED` never advertised.
* `Surface::present(vsync=true)` now uses the configured mode's 26.4 parameters instead of
  collapsing every vsync mode to `(1,0)`; `vsync=false` remains the explicit immediate override
  for interpolated frames.
* `DXGI_ERROR_WAS_STILL_DRAWING` classifies as `PresentHr::StillDrawing` ->
  `PresentStatus::Skipped`, not a failure and not `suboptimal`: a mailbox frame was dropped
  because the previous one still owns the flip queue.
* `dx12SurfacePresentModes()` is tear-aware: `Bridge` remembers the newest surface so the
  no-argument JNI call answers for the swapchain Java just created.

Tests updated/added in `swapchain::tests` and `surface::tests`; the whole `redstone-gpu` suite
passes (see §5).

### 3.3 Frozen C++ oracle boundary

`native/` is the frozen reference and was **not modified** (AGENTS §1: no new C++ features). It
still reports `{0, 2, 3}` from `surfacePresentModes()`. The Java adapter filters that to `{0, 2}`
at the boundary, so:

* a vsync-enabled client selects `FIFO(2)` and presents `(1,0)` — correct;
* a vsync-disabled client selects `IMMEDIATE(0)` and presents `(0, tearing-if-created)` — correct;
* `FIFO_RELAXED(3)` can no longer be selected, so the C++ "present it as FIFO" fallback is
  unreachable through the game.

The Rust product reports the full contract list. If the oracle ever needs to match it at the
source, that is a separate owner decision about unfreezing `native/`.

---

## 4. What was deliberately not adopted

Mojang's `D3D12GpuSurface` is a **Vulkan-backend present interop**, not a D3D12 backend surface:

* it creates a private `ID3D12Device`/`ID3D12CommandQueue` and imports the rendered Vulkan image
  into a D3D blit target, then copies the blit target into the DXGI swapchain image;
* it shares a D3D12 fence to a Vulkan timeline semaphore and imports the swapchain/blit resources
  into Vulkan memory (`VkImportMemoryWin32HandleInfoKHR`, `vkImportSemaphoreWin32HandleKHR`);
* `available(VkPhysicalDevice, FeatureSet)` refuses to run without external-memory/semaphore
  import capabilities.

Our product is a **native D3D12** backend: the swapchain is created for the same command queue
that records the frame, and `blitFromTexture` copies/scales directly into the acquired back
buffer. Adopting the interop path would add Vulkan objects, a second device and a fence/semaphore
handoff to a backend that has none of those. The shared behaviour we do adopt is the interface
contract in §2: mode advertisement, present table, no-op acquire, truthful `isDXGI()`, and
reconfigure-on-suboptimal.

---

## 5. Verification (CPU only)

```powershell
# Java
$env:JAVA_HOME = '<jdk-25>'
cd java-mod
.\gradlew.bat test --no-daemon --offline
# BUILD SUCCESSFUL; 30 tests, 0 failures:
#   Dx12ConfigDefaultsTest 5, AdapterGateTest 9, Dx12SurfaceContractTest 8,
#   ProductBackendsTest 3, ProductSupportTextTest 5

# Contract verifier (36/36)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-surface-26.4.ps1
# checks: 36 passed: 36 failed: 0

# Rust product
cd renderer
cargo fmt --all -- --check
cargo test -p redstone-gpu --lib
# 237 passed, 0 failed, 6 ignored (the GPU probe)
cargo test -p redstone-native --lib
# 85 passed, 0 failed, 23 ignored (device/GPU probes)
cargo clippy -p redstone-gpu -p redstone-native --all-targets -- -D warnings
# clean
cargo build --workspace --release --locked
# Finished `release` profile

# ABI drift
python renderer/tools/abi/gen_abi.py --check
# OK java=197 exports=199 ... doc=fresh regen=safe
```

The verifier output includes the decisive lines:

```
PASS  Minecraft.createSurface source is Options.preferDXGIPresent()
PASS  Minecraft.createSurface gate includes DeviceFeatures.dxgiSurface()
PASS  Minecraft order is preferDXGI && dxgiSurface -> createSurface -> isDXGI -> padding
PASS  Minecraft.createSurface does not read enableVsync
PASS  IMMEDIATE -> Present(0, 512 = ALLOW_TEARING)
PASS  MAILBOX -> Present(1, 4 = DO_NOT_WAIT)
PASS  FIFO -> Present(1, 0)
PASS  FIFO_RELAXED is rejected (IllegalStateException), not silently presented as FIFO
PASS  Mojang DXGI surface advertises IMMEDIATE, MAILBOX, FIFO when tearing is allowed
```

No in-client run was performed (the assignment forbids client/GPU work). The in-client check is
listed in §6.

---

## 6. In-client check (deferred; needs a client window)

After building and deploying this branch, the expected lines are:

```text
[dx12-java] surface: preferDXGI=<true|false> -> DXGI flip-model swapchain (D3D12 backend has no
  non-DXGI present path; actual isDXGI=true); vsync is selected separately via PresentMode modes=[...]
[dx12-java] selfTestSurface: preferDXGI=true actual isDXGI=true dxgiSurface=true modes=[...] selected=...
[dx12-java] configureSurface: <w>x<h> mode=<PresentMode> ordinal=<0|1|2> vsync=<true|false> preferDXGI=<...> ok=true
[dx12-java] selfTestSurface: presented BLACK to real window — a black frame proves the DXGI present path is alive
[dx12] Surface self-test OK (black null-source clear + present via JNI on real window)
```

The self-test must not throw `presented GREEN` or `isDXGI=false`. In-world:

1. Open the F3 system report: the surface entry must contain `DXGI,` and list the configured
   `PresentMode,<w> x <h>`.
2. Toggle `preferDXGIPresent` in Video Settings (it requires a restart): both settings must still
   produce a window and present frames; the log preference value changes while
   `isDXGI=true` and the mode selection do not. This is the exact regression the old `vsync`
   naming could have hidden.
3. Toggle vsync on/off: the log's `mode=` must be `FIFO` with vsync on and `IMMEDIATE`
   (tearing-capable) or `MAILBOX` (no tearing) with vsync off; the `createSurface` preference
   must not change.
4. Expected harness lines remain: `[dx12-fsr] blit-path dispatch ok`, `[dx12-hud] composite ok`,
   `[rt-shadow] ok`, `[rt-hand] ok`, `[rt-denoise] ok`, `[dx12-fg] stats … prepareFail=0`.

---

## 7. Prior-art shape only (MMetal / VulkanMod)

| Project | Shape used | Why |
|---|---|---|
| MMetal (MIT) | one present per frame; the present hook must not double-present; render-scale only affects render-target size, never `Window`; reset temporal history on GUI transitions | Our `blitRanThisFrame`/FSR fallback already encodes the single-present rule; the surface flag is not a presentation hook. No code copied. |
| VulkanMod (LGPL-3.0) | present-result state machine: success clears suboptimal, occluded/mode-changed sets it, out-of-date triggers reconfigure; zero-sized window skips rendering | Our DXGI surface already maps `DXGI_STATUS_OCCLUDED`/`MODE_CHANGED`/failure to `suboptimal`; the 26.4 `FIFO_RELAXED` throw is the analogue of "unsupported mode must be refused, not silently approximated". No code copied. |

Neither project ships a RenderPearl D3D12 `GpuBackend`, so there is no surface implementation to
adapt; the contract oracle is Mojang's class, and the code remains ours.

---

## 8. Open items

1. **`MakeWindowAssociation` / `SetMaximumFrameLatency`.** Mojang's DXGI surface sets
   `DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER` and `SetMaximumFrameLatency(2)`; our
   native swapchain relies on SDL/Minecraft for fullscreen and its own fence pacing. Adding them
   is a windowing/performance behaviour change that cannot be validated without a client run.
   Recorded here rather than changed speculatively.
2. **Back-buffer count.** Mojang uses 3; we use 4 because AMD Frame Generation can present up to
   four frames per rendered frame (documented in `renderer/docs/SURFACE.md` §3.2). Not part of the
   `GpuSurface` API contract.
3. **C++ oracle source parity.** The frozen oracle still reports `{0,2,3}`; the Java boundary
   filter makes it selectable-mode-conformant, but a direct native caller could still pass
   `FIFO_RELAXED(3)`. The Rust product rejects it from the advertised list; the C++ path treats it
   as FIFO with a warning. Unfreezing `native/` is the owner's call.
4. **`isSuboptimal` on a mailbox drop.** Mojang never has to handle
   `DXGI_ERROR_WAS_STILL_DRAWING` (its `crashIfFailure` would treat it as an error); the Rust
   product classifies it as `Skipped` and keeps the surface healthy. This is a deliberate
   improvement, not an oracle match.
