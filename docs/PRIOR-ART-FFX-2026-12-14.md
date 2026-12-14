# Prior art: AMD FidelityFX SDK 2.4 integration (`redstone-ffx`)

Status: research note, 2026-12-14. **This task ran no client, no GPU probe, no deploy and no
benchmark.** It is a source/commit comparison plus a small prioritized patch plan. Nothing in this
document is implemented by this commit; the only change is this file.

Scope: `renderer/crates/ffx/**` (hand-written ABI, loader/trust, resource state, dispatch
scheduling and the FSR / FG / RR / NRC lifecycles) and the native call sites in
`renderer/crates/native/**`. The frozen C++ oracle under `native/` remains the behaviour
reference; this note is about the *generic* FFX problems the oracle itself had to solve, so we do
not re-learn them.

All upstream line numbers below are pinned to a commit immutable by tag; the links use the commit
SHA, not a moving branch.

---

## 0. TL;DR - top 5 changes

| # | Change | Why (evidence) | Risk if not done |
|---|---|---|---|
| 1 | **Merge the file-identity trust gate and delete runtime Authenticode.** Cherry-pick `swarm/ffx-trust` `dfaf8d6` (`trust.rs`, `build.rs` manifest extraction, loader pre-load check, provider-low-word pin); keep `WinVerifyTrust` only in the deploy/release-QA script. | Two in-client Authenticode attempts hung the Rust startup (`6777c58`, `a8ae434`); `DX12_FFX_TRUST=off` passed on the same DLL. AMD's own samples and `ffx-api.md` never verify at load; Microsoft's documented anti-planting mechanism is an explicit path plus `LOAD_LIBRARY_SEARCH_*`, not a signature check. | The hang returns the moment anyone re-enables `enforce` with Authenticode; the pinned bundle is also unverified on this branch. |
| 2 | **Harden `Module::load` to `LoadLibraryExW(path, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR \| LOAD_LIBRARY_SEARCH_SYSTEM32)` (Rust `windows` signature) and confirm `GetModuleFileNameW(handle) == verified path`.** Keep absolute-path-only candidates, provider preload and leaked HMODULEs. Do **not** call `SetDefaultDllDirectories` process-wide from a Minecraft mod. | Microsoft's DLL-security guidance; `fsr-sdk-sys` resolves an explicit path and rejects a bare name; the SDK 2.4 loader lookup order explicitly reuses an already-loaded same-named module "regardless of where it was loaded from". | Dependency planting in the current/exe directory can load code we never hashed; a same-named earlier module can make `ffxCreateContext` use an unverified provider. |
| 3 | **Add `FramegenRuntime::quiesce()`: `ffxConfigure(frameGenerationEnabled=false, callbacks=null, HUDLessColor=null)` -> `ffxDispatch(WaitForPresents)` -> clear callback atomics -> destroy FG context -> destroy swapchain context -> release the COM swapchain.** Call it from `shutdown`, `create_swapchain` and the `ensure_context` recreate path. | AMD `frame-interpolation-api.md` "Shutdown" and "Thread safety": the disable configure **internally waits**, missing the flush is `EXECUTION ERROR #921 OBJECT_DELETED_WHILE_STILL_IN_USE`, and races can produce "infinite waits in the `Dx12CommandPool` destructor". The sample does the same at `fsrapirendermodule.cpp:1422-1456` and flushes queues at `:1549-1569`. | Our `create_swapchain` (`framegen.rs:1238-1239`) and `ensure_context` (`:1523`) destroy FFX contexts with no drain at all; that is the documented #921 / destructor-hang class. |
| 4 | **Give the NRC context a real owner: create it at init (like the AMD NRC sample) or keep the worker but make shutdown join/reap it and serialize `ffxCreateContext`/`ffxDestroyContext` process-wide.** | `RenderManager::InitializeRadianceCache` (`RenderManager.cpp:296-342`) is synchronous at startup ("this may take a while") and retries without WMMA. Our `shutdown` (`radiance_cache.rs:1216-1227`) discards a late worker result, leaking the context, and the worker is the only FFX call made off the render thread; AMD documents that the context APIs are not thread-safe and need external synchronization. | A leaked NRC context on scene change, and a loader/context race while the render thread is dispatching FSR4/FG. |
| 5 | **Decide the provider-pin semantics: pin with `ffxOverrideVersion` (deterministic, driver versions off) or accept a major/minor-compatible driver-provided provider and log the ` *` marker.** The current exact low-word check in `dfaf8d6` rejects a newer driver-provided FSR (4.1.3, ...) that SDK 2.4 would otherwise prefer. | `ffx-api.md` "Driver-provided versions": default selection picks the newest implementation and prefers a driver version when strictly higher; supplying `ffxOverrideVersion` is the explicit opt-out. Pinning by post-create equality is neither. | A future Adrenalin driver ships a newer FSR provider and our runtime calls it a trust failure; or we silently pin forever and lose the documented update path. |

Smaller, still cheap (P2 in section 6): route `create_upscale_context` through the existing SEH
`create_guarded` (it is the only create that bypasses it), use the real frame delta instead of a
fixed 16.667 ms, and correct the stale "loader's own directory" log text (SDK 2.4 also searches the
application directory).

---

## 1. Pinned upstream snapshots

| Project | Ref | Commit | License | What was read |
|---|---|---|---|---|
| [FidelityFX-SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK) | `v2.4.0` | `7539ae8b6568ad29ed78a753404351daf3b5cca7` | MIT (samples) | FSR, denoiser and NRC DX12 samples; `ffx_api.h`; `ffx_api_dx12.h`; technique docs; 2.4 what's-new |
| [FidelityFX-SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK) | `v1.1.4` | `c6efa6bf7f2027b3ec94f28578bb5965eabb9e55` | MIT (samples) | `samples/hybridshadows/*` (last public Hybrid Shadows implementation) |
| [Cauldron](https://github.com/GPUOpen-LibrariesAndSDKs/Cauldron) | `master` | `b92d559bd083f44df9f8f42a6ad149c1584ae94c` | MIT | Framework concepts referenced by the samples (command lists, barrier wrappers, `FGContextScopeLock`); the samples vendor a Cauldron2 snapshot under `Kits/Cauldron2` |
| [fidelityfx-rs](https://github.com/Traverse-Research/fidelityfx-rs) | `main` | `ae223ccad5f7eeed699fe8e55652a1bb10ef4232` | MIT | `fidelityfx-sys` ffx-api bindings + bindgen `Functions` dynamic loader; `fidelityfx-bin` |
| [fsr-sdk-rs](https://github.com/Render-Slop-Manufactory/fsr-sdk-rs) | `main` | `e7c9a54362703959b84b896518485180fc7176e4` | MPL-2.0 (per file) | `fsr-sdk-sys` explicit-path loader; `fsr-sdk` ownership/poison/dispatch docs |
| [NVIDIA Streamline](https://github.com/NVIDIA-RTX/Streamline) | `625db07d` | `625db07d4bca5abc67d781c42af7e7fb0761f1b6` | MIT | Security section: runtime signature verification of the interposer only |
| Microsoft Learn | live | n/a | docs | DLL security, `LoadLibraryEx`, `WinVerifyTrust`, Crypto API notes |

The SDK's own samples are **link-time** consumers of the signed binaries: `FidelityFX_FSR_2022.props`
points at `Kits/FidelityFX/signedbin/` and copies/links the `.lib` import libraries. The
`ffx-api.md` guide says runtime `LoadLibrary` + `GetProcAddress` is recommended for forward
compatibility. Our runtime loader is therefore following the recommended shape, not a deviation.

---

## 2. What the references actually do

### 2.1 Provider loading and trust

**The documented lookup order** (`ffx-api.md`, "DLLs structure" / "Effect DLL lookup"):

1. a module of that name already loaded into the process is reused, **regardless of where it was
   loaded from**;
2. the folder containing the application executable;
3. the folder containing the loader DLL.

SDK 2.4's what's-new adds (3) explicitly: "Effect DLLs are now also looked up next to the loader
DLL, in addition to the application executable folder." This is exactly why our loader's
"preload the provider by absolute path, then create the context" trick works: step 1 pins the
provider to the module we loaded, not to whatever the loader would have found. It is also why a
*same-named module loaded earlier from another path* is a real attack/failure surface: step 1
returns it, and `ffxCreateContext` never tells us which file it used. `dfaf8d6`'s
`confirm_loaded_path` closes that hole; `main` does not have it.

**No upstream sample verifies signatures at load.** A grep of the three main DX12 sample modules
(`fsrapirendermodule.cpp`, `denoiserrendermodule.cpp`, `RenderManager.cpp`) finds no
`WinVerifyTrust`, `CryptQueryObject` or signer check. The SDK guide only says to load the provided
signed DLLs. The trust model is "ship the signed files and load them from a known path", not
"re-verify Authenticode on every process start".

**NVIDIA Streamline is the counterexample, and it is narrow.** Its programming guide says to
validate `sl.interposer.dll` with `WinVerifyTrust` when starting the application, always with a full
path, and notes that development/self-built DLLs must disable the check. It verifies **one small
interposer**, not five effect DLLs totalling ~100 MB. It is also a known compatibility friction
point (community workarounds exist for the NGX signer check under Wine/Proton), so it is evidence
that runtime Authenticode is *possible*, not that it is free.

**Why the two attempts hung.** The `swarm/ffx-trust` note records the exact history: `6777c58`
(cache-only lookup plus an online retry) hung the Rust client after `configureSurface`; `a8ae434`
(cache-only, no revocation, 5 s worker, hash early-out) still hung; `DX12_FFX_TRUST=off` passed on
the same DLL. That is a strong A/B against the crypto phase itself. Failure modes documented
elsewhere match:

- `WinVerifyTrust` forwards to a trust provider that may need to build a certificate chain; a
  missing intermediate CA sends it to the wire even with `WTD_CACHE_ONLY_URL_RETRIEVAL`
  ([Microsoft Q&A](https://learn.microsoft.com/en-gb/answers/questions/1361780/winverifytrust-cache)).
- A reported startup deadlock between the Windows loader lock and the crypt32 chain-engine lock
  occurs during concurrent signed-binary loads
  ([Visual Studio Developer Community #11140774](https://developercommunity.visualstudio.com/t/11140774)).
  Our process is the JVM loading signed native libraries while the renderer verifies a 57 MB
  provider: exactly the "concurrent signed-binary load" shape.
- NVIDIA's own guide disables the check for unsigned development DLLs; a renderer that turns it
  into a hard startup gate has no equivalent escape hatch unless the user knows the env var.

The correct layering is therefore:

1. **Deployment/QA**: `Get-AuthenticodeSignature` (already in the deploy script) verifies the AMD
   signer once, on the machine that installs the bundle. This is the signature boundary.
2. **Runtime**: prove the *file identity* (size, SHA-256, four-part version) against an
   owner-approved manifest, and prove the *loaded module* is the file we hashed. No crypto store,
   no network, no worker, no loader lock held across the check. This is `dfaf8d6`.
3. **Loading**: explicit absolute paths plus `LoadLibraryExW` search flags, so dependencies cannot
   be planted.

**Microsoft's documented mechanism** is the third point, not the second: "specify a fully
qualified path", "use the LOAD_LIBRARY_SEARCH flags with LoadLibraryEx or SetDefaultDllDirectories",
"consider DLL redirection or a manifest"
([Dynamic-Link Library Security](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-security)).
Our `load_library` (`loader.rs:1111-1118`) uses plain `LoadLibraryW` with the candidate path
(absolute for env/module-dir candidates, bare for the opt-in system-path fallback). That
prevents a same-named DLL from winning the *initial* load, but the loader DLL and each provider
still resolve their own dependencies through the standard search order. `LoadLibraryExW` with
`LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32` pins dependencies to the DLL's
own directory plus System32 for that load. Do **not** call `SetDefaultDllDirectories`
process-wide from a Minecraft mod: it changes the host JVM's DLL policy and can break other mods.

**Rust prior art.**

- `fsr-sdk-sys` (`crates/fsr-sdk-sys/src/loader/windows.rs`, repo `e7c9a543`): explicit path,
  `canonicalize`, `libloading::Library`, all five exports resolved as a group, a `compile_fail`
  doctest that a call cannot outlive the library, and a documented "no version or authenticity
  check is performed" unsafe contract. Its `FfxLibrary` owns the DLL and drops it; our leaked
  HMODULE is a deliberate oracle-parity choice (AMD backends keep worker threads).
- `fidelityfx-sys` (`sys/src/api/bindings.rs:589-637`, repo `ae223cc`): bindgen-generated
  `Functions::new(path)` / `from_library` that resolves the same five exports with `libloading`.
  The useful idea is not the generated code but the `TaggedStructure` trait
  (`sys/src/api/mod.rs`): `new()` zero-initialises and sets the tag, `extend()` refuses a child
  that already has a `pNext` chain and asserts the header is at offset 0. Our loader builds chains
  by hand after boxing; a small chain-builder with those assertions would remove a class of
  double-link bugs.

Our current loader (`loader.rs:260-298`, `:431-491`) is already better than a naive
`LoadLibrary("amd_fidelityfx_dx12.dll")`: location-first ordering, env directories, module
directory, opt-in system path only, provider preload, and typed errors naming every candidate. The
remaining gaps are (a) dependency search flags, (b) loaded-path confirmation on `main`, (c) the
runtime crypto gate that only exists on the unmerged trust branch.

### 2.2 FFX API init

The API is five functions and a linked list of descriptors (`ffx_api.h:129-157`):

- `ffxCreateContext(&ctx, &desc.header, allocator)`; `ctx` starts null; **"Pointers passed in desc
  must remain live until ffxDestroyContext is called on the context"** (`ffx_api.h:132`);
- `ffxDestroyContext(&ctx, allocator)`;
- `ffxConfigure(ctx_or_null, desc)`;
- `ffxQuery(ctx_or_null, desc)`;
- `ffxDispatch(ctx, desc)`.

The DX12 backend descriptor is chained after the effect descriptor: the `ffx-api.md` example and
`FSRRenderModule::UpdateFSRContext`
([`fsrapirendermodule.cpp:1088-1460`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp#L1088-L1460)).
The sample chains `createFsr -> headerVersion -> backendDesc -> versionOverride`
(`:1190`, `:1204`) and logs `ffxQuery(GetProviderVersion)` after creation (`:1211-1221`).

Two version structures are easy to confuse:

- `ffxCreateContextDescUpscaleVersion` (SDK 2.1+) is **required** for the upscaler; the technique
  doc says so explicitly ([`super-resolution-ml.md:121`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/super-resolution-ml.md#L121)).
  Our `create_upscale_context` includes it (`loader.rs:699-719`, `FFX_UPSCALER_VERSION` =
  0x01001002, `api.rs:74`).
- `ffxOverrideVersion` is **optional** and *pins* a version, disabling automatic/driver selection.
  Our upscaler create does not chain it, so the SDK default (newest available, driver preferred when
  strictly higher) still applies. The trust branch's post-create low-word equality check then
  contradicts that default (finding F6).

Descriptor chains for the denoiser and NRC follow the same shape, with an explicit `version` field
inside the create descriptor (`FFX_DENOISER_VERSION` 1.2.1, `FFX_RADIANCECACHE_VERSION` 0.9.0;
`api.rs:383`, `:650`). The denoiser sample creates two independent contexts (main and
dominant-light visibility) with different signal sets
([`denoiserrendermodule.cpp:679-950`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Denoisers/FidelityFX_Denoiser/dx12/denoiserrendermodule.cpp#L679-L950));
our `rayregen.rs` uses one context per signal set + size and recreates on a change
(`rayregen.rs:694-799`). That is a legitimate simplification for our route, but the "signal set is
a create-time property, not a dispatch flag" rule is the same.

NRC's sample creates its context **synchronously** in `InitializeRadianceCache`
([`RenderManager.cpp:296-342`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/RadianceCaches/FidelityFX_NRC/dx12/RenderManager.cpp#L296-L342)),
prints "this may take a while", and retries with `FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA`
cleared if the WMMA context fails. Our first-create latency (~18 s cold) matches; our answer was a
detached worker thread (`radiance_cache.rs:830-886`), which the sample does not do and which creates
an ownership problem (F5).

### 2.3 Resource state transitions

**The app owns every barrier; FFX only reads the declared state.** `ffxApiGetResourceDX12` fills a
`FfxApiResource` with `state = <caller-supplied FFX state>` and a description derived from
`ID3D12Resource::GetDesc`
([`ffx_api_dx12.h:204-270`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/api/include/dx12/ffx_api_dx12.h#L204-L270)).
The upscaler technique doc is explicit: transition every input to
`D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE` before dispatch
([`super-resolution-ml.md:126`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/super-resolution-ml.md#L126)).
The samples implement this in `PreTransCallback` / `PostTransCallback`
([`fsrapirendermodule.cpp:1976-2021`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp#L1976-L2021))
and around the NRC dispatch
([`RenderManager.cpp:409-427`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/RadianceCaches/FidelityFX_NRC/dx12/RenderManager.cpp#L409-L427)).

Our side follows the same contract: `UpscaleInputs` resources are passed as
`FFX_API_RESOURCE_STATE_COMPUTE_READ`, output as `FFX_API_RESOURCE_STATE_UNORDERED_ACCESS`
(`upscale.rs:549-615`); the JNI/blit path records the actual transitions through the W2 tracker
(`docs/FFX.md` §5.5, `capture.rs:941`). The `OwnedBarrier` helper (`barrier.rs:19-114`) fixes a
`windows`-crate ownership trap and is used by the RR/NRC probes. Keep all of this.

**The buffer stride trap is real and AMD's own sample works around it.** For a D3D12 buffer,
`ffxApiGetResourceDX12` sets `description.stride = desc.Height`; D3D12 mandates `Height == 1`, so
the provider sees stride 1. The NRC sample creates its structured buffers, then does:

```cpp
*ffxResource = ffxApiGetResourceDX12(d3dResource.Get(), FFX_API_RESOURCE_STATE_COMPUTE_READ, 0);
// FIXME: This shouldn't need to be set here.
ffxResource->description.stride = sizeof(Type);
```

([`RenderManager.cpp:92-98`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/RadianceCaches/FidelityFX_NRC/dx12/RenderManager.cpp#L92-L98)).
Our `BufferContract::apply` (`contract.rs:313-372`) is the same fix with validation: it proves the
raw `Height` was 1, rewrites stride/size, reads both back, checks the D3D12 `Width`, and returns a
typed error. This is a **keep**, and the sample's FIXME is the proof that the workaround is required,
not a local bug.

**Resource states in the present callback are declared, not assumed.** The FSR sample's UI callback
converts `params->outputSwapChainBuffer.state` and `params->currentBackBuffer.state` to engine states
before transitioning ([`fsrapirendermodule.cpp:1040-1060`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp#L1040-L1060)).
Our native HUD callback does the same (`fg_hud.rs:707-708`). Keep that rule; never hard-code
`PRESENT` or `COMMON` for a callback resource.

### 2.4 Dispatch scheduling

**FSR4.** `FSRRenderModule::Execute` fills `ffxDispatchDescUpscale` with the render/upscale sizes,
jitter, motion scale, reset and camera values, then calls `ffx::Dispatch`
([`fsrapirendermodule.cpp:1648-1714`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp#L1648-L1714)).
The dispatch is pure CPU recording on the supplied command list; the app submits. Our
`Fsr4Runtime::dispatch` matches field-for-field (`upscale.rs:535-685`), including the reset latch
and the null exposure/mask resources. Two small deltas:

- the sample passes the **real** `frameTimeDelta` in ms (`:1694`); ours is a fixed `16.667`
  (`upscale.rs:602`). The docs use it for temporal weighting, so this is a real (if small) quality
  difference.
- the sample uses `motionVectorScale = render size` because Cauldron MVs are UV-space; ours are
  render-resolution pixel-space, so `(1,1)` is correct. Do not copy the sample value.

**FG.** Per frame the sample does `ffx::Configure(configureDescFrameGeneration)` (callbacks,
generation rect, `frameID`, HUD-less/UI resources), then `ffxDispatch(PrepareV2)` on the game command
list, then `Present`; the FrameInterpolation swapchain invokes `frameGenerationCallback` during
present to record the interpolation
([`fsrapirendermodule.cpp:1718-1869`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp#L1718-L1869);
[`frame-interpolation-swap-chain.md:116-131`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-swap-chain.md#L116-L131)).
The docs also pin the contract details we rely on:

- `frameID` must increment by exactly one per frame; any other delta resets frame generation
  ([`frame-interpolation-api.md:309`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-api.md#L309)).
  Ours warns on a gap and carries `reset` (`framegen.rs:1652-1659`).
- The callback runs during `Present` on the game thread; it must not touch the swapchain. Our
  callback is careful (`framegen.rs:695-814`); the S4 `GetBuffer` hang is documented in
  `PORTING-MANIFEST-ffx.md` §4 item 4.
- UI/HUD resources must stay valid until async composition completes unless
  `...ENABLE_INTERNAL_UI_DOUBLE_BUFFERING` is set
  ([`frame-interpolation-api.md:515-542`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-api.md#L515-L542)).
  Our 4-slot shadow ring (`framegen.rs:2266-2299`) is the application-side equivalent.

**RR.** The denoiser sample builds one `ffxDispatchDescDenoiser` plus a chain of signal descriptors
(AO, direct/indirect diffuse/specular, dominant light, specular occlusion), then calls the raw
`::ffxDispatch` because the C++ wrapper would reset `pNext`
([`denoiserrendermodule.cpp:1408-1596`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Denoisers/FidelityFX_Denoiser/dx12/denoiserrendermodule.cpp#L1408-L1596),
see the comment at `:1582`). Our raw C ABI has no such wrapper, so the chain is built directly
(`rayregen.rs:807+`). Keep the raw ABI; do not introduce a C++-style helper that touches `pNext`.

**NRC.** The sample transitions training/inference buffers to
`NON_PIXEL_SHADER_RESOURCE`, sets `FFX_RADIANCE_CACHE_DISPATCH_INFERENCE | TRAINING |
OVERRIDE_LEARNING_RATE | OVERRIDE_WEIGHT_SMOOTHING | CLEAR_ALL_COUNTERS` (+ `RESET` when asked), and
dispatches on the same command list as the renderer
([`RenderManager.cpp:409-428`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/RadianceCaches/FidelityFX_NRC/dx12/RenderManager.cpp#L409-L428)).
Our live A-D path records the same stages in the frozen order and uses the 44/12/4 contract; the
sample confirms the data layout and the state requirements.

**Rebind after every provider dispatch is corroborated twice.** The FSR sample calls
`SetAllResourceViewHeaps(pCmdList)` after the dispatch
(`fsrapirendermodule.cpp:2052-2056`, and again at `:1969-1970`), and the denoiser sample does the
same at `denoiserrendermodule.cpp:1594-1595`. This is the same hazard as the repo's
`rebindOwnDrawState` rule. Our `redstone_gpu::cmd::ForeignDispatch` guard does it better: dropping
the guard invalidates the cached draw state, so the next recorded command cannot inherit FFX's root
signature/descriptor heap. **Keep the guard; do not replace it with a manual "set heaps back" call.**

### 2.5 Lifecycle: create, reuse, recreate, reset, destroy

| Stage | Upstream reference | Our code | Match? |
|---|---|---|---|
| Create upscaler | version desc required; backend desc chained; `GetProviderVersion` after create (`fsrapirendermodule.cpp:1111-1229`) | `loader.rs:670-739`, `upscale.rs:451-532` | Yes |
| Reuse / recreate | sample flushes queues then disables/recreates on `NeedsReInit` (`fsrapirendermodule.cpp:1549-1569`) | `ContextRecreateRequired` -> caller `wait_idle` + `shutdown` + retry (`upscale.rs:458-480`) | Yes, but caller-owned idle |
| Reset | `reset` on the dispatch for a camera discontinuity (`super-resolution-ml.md:277-279`) | `needs_reset` latch + caller pulse (`upscale.rs:544`, `:626`) | Yes |
| Destroy | `ffxDestroyContext`, context null afterwards; GPU work must be done | `destroy_context` (`loader.rs:858-870`) | Yes |
| FG create | ForHwnd or wrap swapchain -> FG context; provider version logged | `framegen.rs:1198-1393`, `:1458-1634` | Yes (ForHwnd-first, deliberate) |
| FG per-frame | configure -> PrepareV2 -> present callback | `framegen.rs:1643-1875`, callback `:701-814` | Yes |
| FG resize/recreate | flush + disable + destroy pair + recreate (`fsrapirendermodule.cpp:1549-1569`, `:1422-1456`) | `create_swapchain` destroys pair with no drain (`framegen.rs:1238-1239`); `ensure_context` destroys on change with no drain (`:1523`) | **No** |
| FG shutdown | disable configure (internally waits) -> destroy FG -> destroy swapchain -> release COM (`frame-interpolation-api.md:373-407`) | `shutdown`: `drain_presents` -> destroy FG -> destroy swapchain -> `callback.clear` (`framegen.rs:1988-1997`) | Close, but callback clear after destroy and no disable configure |
| FG thread safety | `ffxCreateContext`/`ffxDestroyContext`/`PrepareV2`/`present`/swapchain destructor need a mutex (`frame-interpolation-api.md:411-423`) | No FFX lock; all FG calls happen on the render thread, callback is nested inside `Present`; native bridge mutex is deliberately not held (`framegen.rs:582`) | Single-thread invariant is not asserted |
| RR lifecycle | two contexts, signal set at create, destroy on disable (`denoiserrendermodule.cpp:679-973`) | one context per signal set + size (`rayregen.rs:682-799`), destroy on shutdown (`:1116-1130`) | Yes |
| NRC lifecycle | synchronous create at init, WMMA retry, destroy at release (`RenderManager.cpp:296-355`) | detached worker create (`radiance_cache.rs:830-886`), destroy on shutdown (`:1213-1247`) | **Diverges** |

The FG gap is the important one. AMD's shutdown section is unusually explicit:

> - Disable frame generation and UI composition on the proxy swap chain via `ffx::Configure`.
> - **This configure call waits for the proxy swap chain to complete GPU work** (interpolation and
>   UI composition) that references Frame Generation resources.
> - Then destroy the Frame Generation context with `ffxDestroyContext`.
>
> Failure to flush ... can result in D3D12 debug layer error `EXECUTION ERROR #921:
> OBJECT_DELETED_WHILE_STILL_IN_USE` ... during the callstack of `ffxDestroyContext`.
>
> ([`frame-interpolation-api.md:373-409`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-api.md#L373-L409))

and the thread-safety section adds the hang:

> Race condition symptoms can include access violation crashes, interpolation visual artifacts,
> and **infinite waits in the `Dx12CommandPool` destructor** ... when releasing the swapchain.
>
> ([`frame-interpolation-api.md:411-423`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-api.md#L411-L423))

Our `shutdown` drains via `WaitForPresents`, which is the same flush the disable configure performs,
so the normal disable path is safe. `create_swapchain` and `ensure_context` do not. The native live
attach waits for `device.wait_idle` before `create_swapchain` (`state.rs:590`), which covers the
game queue but not FFX's internal pacing/present threads; the documented drain is still
`WaitForPresents`. The existing hidden-window probe already asserts validation errors are zero; a
resize-after-present probe would exercise the missing path.

### 2.6 Hybrid Shadows - a negative finding

The last public Hybrid Shadows implementation is the SDK 1.1.4 Cauldron sample
([`samples/hybridshadows/hybridshadowsrendermodule.cpp`](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/c6efa6bf7f2027b3ec94f28578bb5965eabb9e55/samples/hybridshadows/hybridshadowsrendermodule.cpp)).
It is **not** ffx-api: it uses the old `FfxInterface` (`SDKWrapper::ffxGetInterface`,
`ffxGetScratchMemorySize`), links `ffxClassifierGetEffectVersion` and `ffxDenoiserGetEffectVersion`
1.3, and composes a ray-traced shadow mask through a classifier + shadow denoiser
(`:475-495`). SDK 2.4 removed the sample; there is no `ffx-api` Hybrid Shadows context, and Ray
Regeneration 1.2.1 is a path-traced-signal denoiser, not a drop-in shadow-map denoiser.

Consequences:

- **Do not plan a Hybrid Shadows port.** Keep our authored RT sun-mask + hand denoiser
  (`rt/src/*`, `native/` frozen oracle).
- If a future task wants a vendor shadow-mask denoiser, the 1.1.4 sample's *split* (raytrace ->
  classifier -> denoiser -> screen-space shadow texture) is the architectural reference; the code
  is not reusable in 2.4.
- The v1.1.4 tag is still the pin if anyone needs to compare behaviour; it is MIT.

---

## 3. Cross-language examples and framework options

C++ -> Rust translation notes that matter for this subsystem:

| C++ pattern | Rust equivalent in this repo | Notes |
|---|---|---|
| `ffx::CreateContext(ctx, nullptr, descA, descB, ...)` variadic chain | `Box<...Descs>` + manual `header.next` pointers (`loader.rs:682-719`, `:767-792`; `framegen.rs:1531-1564`) | Works, but hand-built. A `TaggedStructure`-style builder with a double-link assertion and offset-0 check would remove a bug class. |
| `ffx::Dispatch(ctx, desc)` helper | raw `guarded::dispatch_guarded(library, ctx, &desc.header)` (`guarded.rs:53-107`) | The helper is not usable for chained descriptors anyway (it resets `pNext`), and we need SEH. |
| `ffxApiGetResourceDX12` inline | `api::resource_from_dx12` + `BufferContract` (`api.rs:958-1019`, `contract.rs:313-372`) | Same trap; ours validates. |
| Cauldron `Barrier::Transition` vectors | `OwnedBarrier` + `record_transition` (`barrier.rs:19-114`) | `windows` bindings own a COM reference per barrier; the Drop impl is required. |
| `std::vector<Barrier>` reused in place | not applicable | D3D12 barriers are POD; build a slice per call. |
| `FGContextScopeLock` (Cauldron) | none; single render-thread invariant | Either assert the thread id or add a small lock; see F5/FG thread-safety. |
| `ffx::Configure` every frame | `ConfigureDescFrameGeneration` built per frame (`framegen.rs:1703-1737`) | Correct; the descriptor must live for the call only. |
| `std::memcpy` of matrices | `FfxApiMatrix4x4` POD / `bytemuck`-free copies | The denoiser sample notes Cauldron column-major == FFX row-major memory layout (`denoiserrendermodule.cpp:1435-1442`); do not transpose "to be safe". |

**Rust crates evaluated**

| Crate | Version / target | License | What it offers | Verdict |
|---|---|---|---|---|
| `fidelityfx-sys` (Traverse-Research) | 0.0.0-dev, SDK 2.3.0 submodule | MIT | bindgen ffx-api + FG + upscaler bindings; `Functions` dynamic loader; `TaggedStructure` chain helper | **Reference only.** Different SDK minor and a much larger binding surface; take the chain-helper idea, not the generated bindings. |
| `fsr-sdk-sys` / `fsr-sdk` (Render-Slop-Manufactory) | 0.1.2 / 0.3.0, SDK 2.3.0 | MPL-2.0 | explicit-path loader, ownership (`Runtime`/`Setup`/`Upscaler`), terminal poison (`ContextUnusable`), checked dispatch inputs/states, provider selection | **Reference only.** Closest design match for the upscaler; no FG/RR/NRC. MPL is file-level copyleft: do not copy code into this MIT-style tree without keeping the file under MPL and its notice. Adapt the *patterns* (poison, explicit state contract, provider membership). |
| `sp-fidelity` | 0.3.5 | see crate metadata | WGSL port of FSR2 / FSR3.1 + FidelityFX reflections denoiser | **Reject for this task.** No FSR4, no FG/RR/NRC, no DX12 FFX ABI. |
| `wgpu-ffx` | 0.1.0 | see crate metadata | FSR3 upscaler for wgpu | **Reject.** Different API/graphics backend. |
| `fsr2-sys` / `fsr` (Embark) | 0.1.11 | see crate metadata | FSR2 host API | **Reject.** Pre-Redstone; no ffx-api. |

Framework takeaway: there is no maintained Rust crate that covers SDK 2.4's FSR4 + FG + RR + NRC
lifecycle. The closest public code is the SDK's own C++ samples, and our hand-written ABI is
justified: it is layout-tested, covers exactly the descriptors we use, and keeps the build free of
bindgen and of a 2.3.0-pinned SDK checkout. Reuse should target *mechanisms*, not wholesale
translations.

---

## 4. Reuse / adapt / keep

| Our code | Upstream reference | Decision | Rationale |
|---|---|---|---|
| `loader::{DllSpec, Candidate, Module, FfxLibrary}` (`loader.rs:60-491`) | `ffx-api.md` lookup order; `fsr-sdk-sys` `loader/windows.rs`; Microsoft DLL-security guidance | **Adapt** | Keep data-driven order, preload, absolute paths, leaked HMODULE, typed errors. Add `LoadLibraryExW` search flags and loaded-path confirmation. |
| trust gate (only on `swarm/ffx-trust`) | `dfaf8d6`; deploy script `Get-AuthenticodeSignature` | **Reuse (merge)** | Hash/version/file-identity is the only runtime check that did not hang; move signature to deployment QA. |
| `api.rs` hand-written C ABI | `Kits/FidelityFX/api/include/*.h` v2.4.0; `fidelityfx-sys` bindgen | **Keep** | Exact subset, `repr(C)` size/offset tests, no bindgen. Add chain-builder assertions if convenient. |
| `guarded.rs` SEH shim | no upstream equivalent | **Keep** | Rust has no `__try`; the FG wrap provider crashed on failure. Every create should use it (see F4). |
| `barrier.rs` `OwnedBarrier` | Cauldron `Barrier::Transition`; NRC `ScopedTransitionBarrier` | **Keep** | Handles the `windows`-crate COM-ref trap; app-owned barriers are the documented model. |
| `capture.rs` 98-float camera + depth/MV copy | FSR sample's camera/jitter block; `super-resolution-ml.md` jitter rules | **Keep** | Oracle-parity layout; state transitions go through the W2 tracker, which is stronger than the sample. |
| `contract.rs` `BufferContract` / `ProviderBuffer` | NRC sample `CreateRadianceCacheBuffer` + `description.stride = sizeof(Type)` FIXME | **Keep** | AMD's own sample proves the trap; ours also validates and rejects. |
| `upscale.rs` state machine + descriptor | `FSRRenderModule::UpdateFSRContext` / `Execute` | **Keep** | Version desc, flags, reset and field mapping match. P2: real frame delta. |
| `framegen.rs` ForHwnd swapchain + FG context + callback | `EnableFrameInterpolationSwapchainDX12`, `Execute`, `OnPreFrame`, `Shutdown` | **Adapt lifecycle** | Keep ForHwnd-first and callback architecture; add `quiesce()` and call it in all destroy paths; assert the render-thread/single-thread invariant. |
| `framegen::hud` 4-slot shadow ring + arming | `UiCompositionCallback`; UI resource-lifetime rules | **Keep** | Matches the documented double-buffer requirement and the oracle. |
| `rayregen.rs` raw denoiser chain | `DenoiserRenderModule::DispatchDenoise`; `denoising.md` | **Keep** | Raw `ffxDispatch` is mandatory for chained `pNext`; our depth-aspect guard is an extra hardening. |
| `radiance_cache.rs` 44/12/4 contract + A-D path | NRC sample buffer creation + `PopulateCommandList` | **Keep** | Layout/states match; the sample's stride FIXME validates the contract. |
| `radiance_cache.rs` worker prewarm | `InitializeRadianceCache` (synchronous) | **Adapt** | Move to init or give the worker an owner that joins/reaps; optional WMMA try/retry like the sample. |
| Hybrid Shadows pipeline | SDK 1.1.4 legacy `FfxInterface` sample | **No reuse** | Not in 2.4, not ffx-api, different denoiser; keep our RT shadows. |
| C++ `ffx::` helper wrappers | samples | **Do not reuse** | Wrapper resets `pNext`; only works with `.lib` linking; our raw ABI is required. |
| `fidelityfx-rs` generated bindings | MIT, SDK 2.3.0 | **Reference only** | Different SDK minor; take `TaggedStructure` idea. |
| `fsr-sdk` ownership/poison model | MPL-2.0, SDK 2.3.0 | **Reference only** | Good model for terminal `ContextUnusable`; upscaler only; license. |
| `sp-fidelity` / `wgpu-ffx` | FSR2/3 WGSL | **Reject** | No Redstone features or DX12 FFX ABI. |

---

## 5. Findings against the current tree

Severity is "what happens in a shipped client", not theoretical elegance.

**F1 (P0, trust).** The only runtime trust work is on the unmerged `swarm/ffx-trust` branch
(`dfaf8d6`). This branch still loads the five DLLs with no file-identity check, and the branch's
history proves the obvious runtime check (Authenticode) hangs this client twice. The branch's final
gate is the right shape; it needs to land, and its stale `policy=off` log string
("SHA-256/Authenticode/version checks skipped") should be corrected because Authenticode is gone.

**F2 (P0, loader).** `load_library` (`loader.rs:1111-1118`) uses plain `LoadLibraryW`. Candidate
paths are absolute, which is good, but dependency resolution still follows the process search order.
The SDK's own lookup step 1 ("reuse a module of that name regardless of where it came from") means a
same-named provider loaded earlier by the game/driver wins unless we preload it first **and** confirm
the loaded path. `dfaf8d6` adds the confirmation; the `LoadLibraryExW` flags are still missing on
any branch.

**F3 (P0/P1, FG lifecycle).** `create_swapchain` destroys the old FG/swapchain pair without
`WaitForPresents` or a disable configure (`framegen.rs:1238-1239`); `ensure_context` destroys the FG
context on a size/format change with no drain (`:1523`); `shutdown` drains but clears the callback
atomics **after** destroying the contexts (`:1994-1997`). AMD documents that the disable configure
waits internally, that a missing flush is `#921 OBJECT_DELETED_WHILE_STILL_IN_USE`, and that races
can hang in the `Dx12CommandPool` destructor. The existing live probes pass when the caller is
GPU-idle; the resize path is the untested one.

**F4 (P1, inconsistency).** `create_upscale_context` calls the raw `self.create_context`
(`loader.rs:722-723`), while `guarded.rs:8-9` says every FFX context create goes through
`create_guarded`. FG/RR/NRC do (`framegen.rs:1292`, `:1579`; `rayregen.rs:741`;
`radiance_cache.rs:851`). A provider fault during upscaler create is currently a process loss.

**F5 (P1, NRC ownership/concurrency).** The NRC context is created on a detached `nrc-prewarm`
thread (`radiance_cache.rs:848-861`). `shutdown` joins only if `is_finished()` and otherwise drops
the receiver; a worker that finishes after that sends the context into a closed channel and the
context is never destroyed (`:1216-1227`). This is the only FFX call made off the render thread;
AMD says the context APIs are not thread-safe and `fsr-sdk` documents a lasting "common-domain
serialization and non-reentrancy" requirement. The AMD sample avoids the problem by creating
synchronously at init.

**F6 (P1/P2, provider selection).** `dfaf8d6` pins the provider id's low 32 bits to the exact
SDK 2.4.0 effect version. SDK 2.4's documented default is "newest available, driver-provided
preferred when strictly higher" (`ffx-api.md`, "Driver-provided versions"), and a driver-provided
version id carries the effect version with bit 31 set. An exact low-word check would reject a
newer driver provider; conversely, without the check the runtime silently uses a provider the
manifest never pinned. This is a product decision, not a bug, but it must be explicit and logged.

**F7 (P2, parity detail).** `frameTimeDelta` is fixed at 16.667 ms (`upscale.rs:602`), while the
SDK sample passes the real frame time (`fsrapirendermodule.cpp:1694`) and the docs use it for
temporal weighting (`super-resolution-ml.md:302`). Cheap to fix; likely a small ghosting/motion
quality difference at non-60 Hz.

**F8 (P3, docs).** `load_for` logs "ffxCreateContext will search the loader's own directory" when the
provider preload fails (`loader.rs:442-445`). SDK 2.4 also searches the application directory
(`whats-new/index.md`), and the loader's exact order is "already-loaded module -> app dir -> loader
dir". The log should say "the SDK will search the app/loader directories" and should be a warning,
because at that point the provider is unverified.

---

## 6. Prioritized patch plan

No code is changed here. Each item lists the smallest diff, the reference, and the test that proves
it. All GPU probes are `#[ignore]` lease-gated harness tests; unit tests are CPU-only.

### P0.1 - land the file-identity trust gate, delete runtime crypto

- Cherry-pick `dfaf8d6` onto the integration branch (it touches `trust.rs`, `build.rs`,
  `loader.rs`, `lib.rs`, `upscale.rs`, `framegen.rs`, `radiance_cache.rs`, `Cargo.*`, docs).
- Confirm the source-level regression test (`the_runtime_trust_path_has_no_crypto_network_or_loader_calls`)
  still fails if anyone reintroduces `WinVerifyTrust`/`CryptQueryObject`.
- Keep `Get-AuthenticodeSignature` in the deploy script; add the five pinned files and versions to
  the release-QA checklist (already in `docs/DLL-BUNDLE-NOTICES.md`).
- Fix the stale `policy=off` wording.
- Prove: `cargo test -p redstone-ffx --lib`; the ignored real-bundle test with
  `DX12_FFX_TRUST_TEST_DIR`; a client smoke that shows the five `[ffx-trust] ... OK` lines and no
  startup stall.

### P0.2 - harden the load itself

- Replace `LoadLibraryW(path)` with
  `LoadLibraryExW(path, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)`
  in `loader.rs:1111-1118` (Rust `windows` 0.101 signature; the constants are in
  `Win32_System_LibraryLoader`, already enabled in `Cargo.toml`).
- After a successful load, `GetModuleFileNameW(handle)` and compare case-insensitively with the
  canonicalized verified path; mismatch is `FfxError::Trust`/`DllNotFound` (fail closed). This is
  the same check as `dfaf8d6`'s `confirm_loaded_path`, applied to every module, not just providers.
- Keep the provider preload before `ffxCreateContext`; keep the HMODULE leak.
- Do **not** call `SetDefaultDllDirectories`/`SetDllDirectory` process-wide: this is a mod inside
  the JVM, and changing host DLL policy can break other mods. Scope the flags to each load.
- Tests: candidate-order unit tests already exist (`loader::tests`); add a CPU test for the
  path-comparison helper (same path different case; symlink/canonicalization is host-dependent, so
  keep it to string normalization). The real proof is the client smoke with a deliberately planted
  wrong-version DLL in the working directory: it must be ignored (module dir is searched before
  CWD) and the loaded path must be the `dx12mod` one.

### P0.3 - `quiesce()` before every FG destroy

- New `FramegenRuntime::quiesce(&mut self)`:
  1. if a context exists: `ffxConfigure` with `frameGenerationEnabled=false`,
     `frame_generation_callback=null`, `present_callback=null`, `hud_less_color=default`,
     `swap_chain=<current>`, `frame_id=<last>`;
  2. `drain_presents()` (existing `WaitForPresents` dispatch, `framegen.rs:2015-2050`);
  3. `self.callback.clear()` (so a late present callback sees zeros);
  4. destroy FG context, then swapchain context, then drop the COM swapchain (`destroy_context` /
     `destroy_swapchain`, `:2052-2076`).
- Call `quiesce()` from `shutdown()` (replacing the current drain-then-destroy-then-clear order),
  from `create_swapchain()` before the pair is destroyed (`:1238-1239`), and from
  `ensure_context()` before the size/format recreate (`:1523`).
- If the caller is already GPU-idle, `WaitForPresents` should return promptly; if no swapchain
  exists it is a no-op.
- Tests: the existing hidden-window FG probe must stay green with validation `errors=0`; add a
  resize-after-3-presents variant that asserts `prepareFail=0`, `generated>0`, validation
  `errors=0` (specifically no `#921`), and no hang (the probe already uses a watcher timeout).
  DRED `removed_reason=0`.
- Reference: `frame-interpolation-api.md:373-423`; `fsrapirendermodule.cpp:1422-1456`, `:1549-1569`.

### P1.4 - make NRC context ownership explicit

- Preferred: create the NRC context during init/prewarm, before the first frame, exactly like
  `InitializeRadianceCache` (`RenderManager.cpp:296-342`). The existing `prewarm` API can stay but
  should be called from the init hook, not from the first `ensure`.
- If the worker must stay: store the `JoinHandle` and a generation id; on `shutdown`, if the worker
  is not finished, take a `mpsc` result and destroy it on the spot (join with a bounded wait and a
  log). Never drop the receiver while the worker can still send a context.
- Add a process-wide `CreateDestroyLock` (a `std::sync::Mutex<()>` or `OnceLock`) around every
  `ffxCreateContext`/`ffxDestroyContext` call in `loader.rs`. The FFX docs only guarantee per-context
  thread safety; `fsr-sdk` requires common-domain serialization; the lock costs one uncontended
  acquire per context event.
- Optional parity: try `FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA` first and retry with flags 0 on
  failure, logging which backend is live, exactly like the sample. The frozen host used flags 0, so
  this is a deliberate perf change and should be owner-gated.
- Tests: the CPU path can exercise the `Prewarm` state machine with a synthetic channel result;
  proving "shutdown destroys the context exactly once" needs the GPU probe
  (`radiance_cache_live_gpu`) or a fake-loader seam, because the destroy goes through the real
  provider. The happy path is already covered by `radiance_cache_live_gpu`.

### P1.5 - make the provider pin a policy, not an accident

- Choose one:
  - **Deterministic**: chain `ffxOverrideVersion` with the pinned effect version in
    `create_upscale_context`/`create_denoiser_context`/`create_radiance_cache_context`. The SDK then
    uses exactly that version; document that driver-provided versions are off.
  - **Update-friendly**: keep no override; accept a provider id whose effect major/minor is >= the
    pinned one (and log `provider-driver *`), still refusing a different major or an unmanifested
    DLL *file*.
- Either way: log `ffxQuery(GetVersions)` entries including the ` *` driver marker and the id bits,
  and make `dx12GetFsr4Status` state which policy is active.
- Tests: unit-test the id classification (bit 31, major/minor, exact); a null-context
  `GetVersions` GPU probe can show the entries on the RX 9070 XT.

### P2 - small, safe cleanups

- Route `create_upscale_context` through `guarded::create_guarded` (`loader.rs:722`), matching the
  module contract and FG/RR/NRC. Test: existing CPU shim tests already prove the mapping; the
  upscaler GPU probe covers success.
- Pass a real `frame_time_delta` into `Fsr4Runtime::dispatch` (add a field to `UpscaleInputs`,
  default 16.667 for compatibility), mirroring the sample and the docs.
- Correct the loader fallback log text (F8).
- Optional: introduce a `TaggedStructure`-style chain builder (`new` + `set_tag` + `link` with a
  double-link assertion) for the three descriptor families; this is a code-quality change only.

---

## 7. Negative results / do not do

- **Do not** add runtime `WinVerifyTrust` back, even behind `enforce` and even on a worker. Two
  attempts hung; `off` passed; AMD does not do it; the documented loader-lock/crypt32 inversion is
  exactly our startup shape. Verify at deploy time and pin file identity at runtime.
- **Do not** call `SetDefaultDllDirectories`/`SetDllDirectory` from the mod. Use per-load
  `LoadLibraryExW` flags; the process belongs to the JVM and other mods.
- **Do not** copy `ffx::` C++ helper wrappers or their variadic descriptor pattern. The wrapper
  resets `pNext` (the denoiser sample documents this), and it only works with `.lib` linking.
- **Do not** port Hybrid Shadows. It is a 1.1.4 legacy-`FfxInterface` sample, not in 2.4, and its
  denoiser is not Ray Regeneration.
- **Do not** replace the SEH shim with `catch_unwind`. Rust cannot catch an access violation; the
  shim is the only mechanism. The waiver doc explains why.
- **Do not** replace `ForeignDispatch` with a manual "set the heaps back" call. The guard
  invalidates state; the samples' manual rebind is the weaker pattern.
- **Do not** assume a universal resource/context creation order. The NRC sample creates the context
  first and the buffers after (`RenderManager.cpp:139-208`); our frozen host needed the opposite for
  its own allocator/list lifetime (`docs/FFX.md` §4). Keep the oracle order for the live path; this
  is a host contract, not an SDK invariant.
- **Do not** copy `fsr-sdk`/`fsr-sdk-sys` code wholesale: MPL-2.0 file-level copyleft and a 2.3.0
  ABI. Use the patterns (explicit path loader, terminal `ContextUnusable`, checked state inputs).

---

## 8. Open questions (what would settle each)

1. **Does `LoadLibraryExW(LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR)` break AMD's loader?** The loader DLL
   itself resolves providers by name at `ffxCreateContext` time. Because we preload the provider by
   absolute path first, step 1 should find it; but the flags affect only the initial module's
   dependencies, not later `LoadLibrary` calls inside the loader. A CPU-only test cannot prove it;
   one offscreen GPU probe with the real bundle and a planted wrong provider would. Until then,
   keep the flags off the provider preload if there is any doubt and apply them only to the loader
   DLL.
2. **Is the NRC worker create actually racing the render thread today?** The FFX docs say the
   context is not thread-safe per context, not necessarily across effects. A stress probe that
   creates NRC on a worker while FSR4/FG dispatch on the render thread, under `DX12_DEBUG_LAYER=1`
   and DRED, would show it. Until then, the loop is single-threaded except NRC; the lock is cheap
   insurance.
3. **Which provider-pin policy does the owner want?** Deterministic (override) or update-friendly
   (driver versions accepted). This is a product/QA decision; the doc can only make the trade-off
   explicit.
4. **Does the exact low-word pin match driver-provided ids in practice?** `ffx-api.md` says bit 31
   is set and the rest carries the effect version, but only a real driver run can show the actual
   id/name for this GPU. The `GetVersions` probe can capture it without changing code.
5. **Is the FG resize path reachable in the shipped live-surface flow?** The native attach is
   preceded by `device.wait_idle` (`state.rs:590`), which covers the game queue; whether FFX's
   internal present thread can still be mid-flight depends on the surface reconfigure order. The
   `quiesce()` change makes the answer irrelevant; the probe should still measure it.

---

## 9. References

Upstream (all links pinned to a commit):

- FidelityFX SDK v2.4.0 tree:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/7539ae8b6568ad29ed78a753404351daf3b5cca7>
- `ffx-api.md` (provider lookup, context/dispatch/query/configure, driver versions):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/getting-started/ffx-api.md>
- `ffx_api.h`:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/api/include/ffx_api.h>
- `ffx_api_dx12.h`:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/api/include/dx12/ffx_api_dx12.h>
- FSR sample module (contexts, dispatch, FG swapchain, rebind):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/internal/fsrapirendermodule.cpp>
- Denoiser sample module (two contexts, chained `pNext`, raw dispatch):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Denoisers/FidelityFX_Denoiser/dx12/denoiserrendermodule.cpp>
- NRC sample (stride FIXME, WMMA retry, inference/training dispatch):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/RadianceCaches/FidelityFX_NRC/dx12/RenderManager.cpp>
- FSR technique doc:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/super-resolution-ml.md>
- FG API doc (shutdown/thread safety):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-api.md>
- FG swapchain doc (callbacks, destruction, worker threads):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/techniques/frame-interpolation-swap-chain.md>
- SDK 2.4 what's new:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/whats-new/index.md>
- Hybrid Shadows sample v1.1.4:
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/c6efa6bf7f2027b3ec94f28578bb5965eabb9e55/samples/hybridshadows/hybridshadowsrendermodule.cpp>
- `FidelityFX_FSR_2022.props` (link-time signedbin):
  <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Samples/Upscalers/FidelityFX_FSR/dx12/FidelityFX_FSR_2022.props>

Rust prior art:

- `fidelityfx-rs` (MIT): <https://github.com/Traverse-Research/fidelityfx-rs>
  - `fidelityfx-sys` ffx-api bindings: <https://github.com/Traverse-Research/fidelityfx-rs/tree/ae223ccad5f7eeed699fe8e55652a1bb10ef4232/sys/src/api>
  - dynamic loader: <https://github.com/Traverse-Research/fidelityfx-rs/blob/ae223ccad5f7eeed699fe8e55652a1bb10ef4232/sys/src/api/bindings.rs#L589-L637>
- `fsr-sdk-sys` / `fsr-sdk` (MPL-2.0, SDK 2.3.0):
  <https://github.com/Render-Slop-Manufactory/fsr-sdk-rs>
  - explicit-path loader:
    <https://github.com/Render-Slop-Manufactory/fsr-sdk-rs/blob/e7c9a54362703959b84b896518485180fc7176e4/crates/fsr-sdk-sys/src/loader/windows.rs>
  - published crates: <https://docs.rs/fsr-sdk-sys/0.1.2>,
    <https://docs.rs/fsr-sdk/0.3.0>
- `sp-fidelity` (negative option): <https://docs.rs/sp-fidelity>
- `wgpu-ffx` (negative option): <https://docs.rs/wgpu-ffx>

Platform / trust:

- Microsoft, Dynamic-Link Library Security:
  <https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-security>
- Microsoft, `LoadLibraryExW`:
  <https://learn.microsoft.com/en-us/windows/win32/api/libloaderapi/nf-libloaderapi-loadlibraryexw>
- Microsoft, `WinVerifyTrust`:
  <https://learn.microsoft.com/en-us/windows/win32/api/wintrust/nf-wintrust-winverifytrust>
- Microsoft Q&A, WinVerifyTrust cache/network retrieval:
  <https://learn.microsoft.com/en-gb/answers/questions/1361780/winverifytrust-cache>
- Visual Studio Developer Community, loader-lock/crypt32 lock inversion:
  <https://developercommunity.visualstudio.com/t/11140774>
- NVIDIA Streamline programming guide (security section), commit `625db07d`:
  <https://github.com/NVIDIA-RTX/Streamline/blob/625db07d4bca5abc67d781c42af7e7fb0761f1b6/docs/ProgrammingGuide.md>
- Wine `wintrust` deadlock report (loader lock + desktop init), for completeness:
  <https://list.winehq.org/hyperkitty/list/wine-gitlab@list.winehq.org/message/RMPWN7WXRWZW24OYDS56N54KTKYGTBY6/>

Repository references used for the comparison:

- `renderer/crates/ffx/src/loader.rs`, `api.rs`, `guarded.rs`, `barrier.rs`, `contract.rs`,
  `upscale.rs`, `framegen.rs`, `rayregen.rs`, `radiance_cache.rs`
- `renderer/crates/native/src/state.rs` (live attach and shutdown call sites),
  `renderer/crates/native/src/fg_hud.rs` (declared-state HUD callback)
- `renderer/docs/FFX.md`, `renderer/docs/PORTING-MANIFEST-ffx.md`,
  `docs/FFX-TRUST-2026-12-14.md` (on `swarm/ffx-trust`), `docs/DLL-BUNDLE-NOTICES.md`
