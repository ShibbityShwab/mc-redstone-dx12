# PORTING-MANIFEST-ffx — AMD FidelityFX in the Rust native renderer

Wave **W5**. Scope: the four AMD "Redstone" effects (FSR 4 upscaling, Frame Generation, Ray Regeneration,
Radiance Caching) plus the FFX runtime layer, the shared capture they consume, and the removal of NVIDIA
NGX/DLSS + Intel XeSS. Companion docs: `docs/PRODUCT.md` (decisions §0, Rust shape §7, non-goals §6),
`renderer/README.md` (crate map, W5 row), `<repo>/AGENTS.md` §4/§5 (§6 hazards are binding).
Oracle = the frozen C++ tree `native/` at tag `cpp-reference-2026-12-13`; every citation is `path:line`
in that tree. This file is the only artefact written; no code, Java or C++ was modified.

## 0. Inventory

| Effect | Provider DLL (signed, not committed) | SDK ver | C++ host (total/non-blank LOC) | JNI surface | Rust target |
|---|---|---|---|---|---|
| FSR 4 upscale | `amd_fidelityfx_upscaler_dx12.dll` | 4.1.2 (`ffx_upscale.h:31-33`) | `fsr4_upscale.cpp` 1702/1542 + `.h` 141/123 | `dx12Fsr4SetConfig/IsActive/IsAvailable/Present/SetPresentInputs`, `dx12GetFsr4Status` | `redstone-ffx::upscale` |
| Frame Gen | `amd_fidelityfx_framegeneration_dx12.dll` | 4.0.2 (`ffx_framegeneration.h:28-33`) | `amd_fg.cpp` 2926/2712 + `.h` 144/116 | `dx12SetAmdFgConfig/InterpGatePx/IsActive/Reset`, `dx12GetAmdFgStatus` | `redstone-ffx::framegen` |
| Ray Regeneration | `amd_fidelityfx_denoiser_dx12.dll` | 1.2.1 (`ffx_denoiser.h:57-65`) | `fsr_ray_regeneration.cpp` 3894/3624 + `.h` 265/242 | `dx12RtDenoiseConfigure/Dispatch/RadianceDispatch/Status/SmokeTest/RadianceStats` | `redstone-ffx::rayregen` |
| Radiance Caching | `amd_fidelityfx_radiancecache_dx12.dll` | 0.9.0 (`ffx_radiancecache.h:31-36`) | `fsr_radiance_cache.cpp` 2073/1904 (probe) + `nrc_gi.cpp` 2153/2032 + `nrc_contract.h` 74/65 | `dx12NrcConfigure/Ensure/Frame/Prewarm/Status/Diag/IndirectGain` | `redstone-ffx::radiance_cache` |
| ffx-api loader | `amd_fidelityfx_dx12.dll` (deployed alias of `amd_fidelityfx_loader_dx12.dll`) | 2.4.0 | loaded in all four hosts | — | `ffx-sys::loader` |

Headers to bind: `native/third_party/fsr4/api/include/ffx_api.h` (typedefs 135-158), `ffx_api_types.h`
(`FfxApiResource`/description 173-202), `api/include/dx12/ffx_api_dx12.h` (resource helper 204-262),
`upscalers/include/ffx_upscale.h`, `framegeneration/include/ffx_framegeneration.h` (+`dx12` header),
`denoisers/include/ffx_denoiser.h`, `radiancecache/include/ffx_radiancecache.h`. All are C ABI with
`extern "C"` guards; `FFX_API_ENTRY` is `__declspec(dllexport)` (`ffx_api.h:29`), so there is **no import
lib** — every call is a `GetProcAddress` pointer, exactly as the C++ does (`fsr4_upscale.cpp:319-330`).

## 1. FSR 4 upscaling (`fsr4_upscale.*`)

| Aspect | Oracle | Port note |
|---|---|---|
| Entry points | `fsr4_upscale.h:48-139`; JNI `jni_bridge_p5.cpp:284-320` | keep JNI names; blit path is primary, present path is fallback |
| Context | `ensureContext` `fsr4_upscale.cpp:614-700`: desc→version→backend chain (`648-670`), `maxRenderSize`/`maxUpscaleSize`, `fpMessage`; reuse if `max*` still covers and flags equal (`625-628`); `deviceWaitIdle` before recreate (`637-641`) | one context per device, never per frame; destroy in `fsr4Shutdown:1266-1278` |
| Create flags | `chooseCreateFlags:246-260` → `AUTO_EXPOSURE|DEPTH_INVERTED`, `+NON_LINEAR_COLORSPACE` for RGBA8 world colour, `+HDR` for 10-bit; env `DX12_FSR4_FLAGS/HDR/DEBUG` | the 26.4 world target is RGBA8, so NON_LINEAR is the shipped mode; do not "fix" it to linear |
| Resources | 3-slot output ring, same format as colour (`102-108`, `ensureOutputs:559-592`), `ALLOW_UNORDERED_ACCESS` (`createTex2D`); synthesised zero-MV + const-depth fallback (`ensureAuxTextures:520-557`) | ring depth must exceed frames-in-flight; recreate requires idle |
| Dispatch | `fsr4Dispatch:843-996`; desc `904-945`: `ffxApiGetResourceDX12` per input, jitter `sign=-1` (`221-232`, `920-922`), `motionVectorScale=1` (`113`, pixel-space render-res MVs), `frameTimeDelta=16.667` hardcoded (`931`), `preExposure=1`, camera near/far/FOV from the shared capture (`1078-1095`) | port the desc field-for-field; camera params are a *contract* with the MV pass |
| Present integration | blit path `dx12_surface.cpp:1448-1494` (records into the game list); present fallback `fsr4PresentToBackbuffer:1099-1222` with `gFsrBlitPathSuccesses` latch (`1107`) and a dedicated encoder; Java calls it from `Dx12GpuSurface.java:267-310`/`332-374` | exactly one dispatch per frame; the latch prevents double temporal accumulation |
| Config push | `Fsr4Config` `fsr4_upscale.h:36-44`; `fsr4SetConfig:733-769` (clamps quality 0-4, enables external capture `762`); JNI `dx12Fsr4SetConfig` | quality is *display* only — FSR selects its mode from `renderSize/upscaleSize` (`622-624`) |
| Probes | library/`ffxQuery(GetVersions)` `353-405`; `ffxQuery(GetProviderVersion)`; quality-mode→render-size `ffxQuery` `1300-1330`; smoke `1335+`, `fsr4SmokeTestStandalone:1693` | log provider version id+name every create; gate on `FFX_API_RETURN_OK` |
| Shipped defaults | native `enabled=false` (`h:37`) but `fsr4EnabledByEnv()` returns **true by default** (`cpp:725-729`); Java pushes `enabled=true, quality=f(render_scale)` (`Dx12Backend.java:221-233`: ≥80→0 NativeAA, ≥62→1 Quality, ≥54→2, ≥45→3, else 4) | effective default = FSR 4 **on**; `Dx12Config.renderScale=100` (`Dx12Config.java:132`) → Native AA; shipped profile `render_scale=67` → Quality 1.5x (AGENTS §4). Preserve the env overrides. |

## 2. Frame Generation (`amd_fg.*`)

| Aspect | Oracle | Port note |
|---|---|---|
| Entry points | `amd_fg.h:36-142`; config `jni_bridge_amd_fg.cpp:22`; status/stats `amd_fg.cpp:2423-2467` | |
| Swapchain | **wrap is OFF by default** and crashes the host on failure (`amd_fg.cpp:1526-1549`, `DX12_FG_TRY_WRAP=1` to force); shipped path is `amdFgCreateSwapchainForHwnd:1586-1690` — FFX *creates* an `IDXGISwapChain3` FI swapchain, desc chain ForHwnd→scVersion (`1643-1657`), HDR forces `R10G10B10A2` + PQ (`1602-1606`); surface integration `dx12_surface.cpp:632-700`, context created in `configureSurface` before frame 1 (`842-851`) | Rust must reproduce the ForHwnd-first model; never wrap-then-fallback silently |
| Context | `amdFgEnsureContext:1812-1897`: display size, maxRender, backbuffer format, `gHdrActive`/max nits (`1836-1841`), version chain (`1843-1853`); first create may compile driver shaders (~0.08-4.6 s) — prewarm, never in frame 1 | creation is idempotent per size; recreate destroys old context first |
| Flags | `buildCreateFlags:1774-1808`: `DEPTH_INVERTED` always, `HDR` for 10-bit, `ASYNC_WORKLOAD_SUPPORT` **on** by default, no `MOTION_VECTORS_JITTER_CANCELLATION`, no `DISPLAY_RESOLUTION_MOTION_VECTORS` (`amd_fg.cpp:10-25`) | MVs are render-res pixel-space and already jitter-free; scale 1 |
| Per frame | `amdFgPrepare:2048-2417`: frameID strict +1 (`2056-2062`), frame time clamp 0.5-250 ms (`2064-2071`), inputs from capture (`2100-2120`), interp gate (`2128+`), `ffxConfigureDescFrameGeneration` (`2164-2213`: callbacks, `interpolationRect`), `PrepareV2` (`2308-2335`), `rebindOwnDrawState` (`2343`), depth/MV state restore (`2346-2349`), counters (`2351-2363`) | `reset` is a single per-frame decision shared by configure and dispatch (`2321-2322`) |
| Lifecycle | `frame-interpolation-api.md:373-409` "Shutdown" (disable `ffxConfigure` **waits** for proxy interpolation/UI composition, then `ffxDestroyContext`), `:411-423` thread safety; sample `fsrapirendermodule.cpp:1433-1448` (disable before destroy) and `:1549-1569` (flush before recreate); oracle `destroyContextsLocked`/`amdFgShutdown:1749-1772,1940-1966` | one `FramegenRuntime::quiesce()`: configure-disable (callbacks/HUDLess cleared) → clear callback atomics → `WaitForPresents` → destroy FG → destroy swapchain context → release COM. Called by `shutdown`, `create_swapchain`, and the FG-only `ensure_context` recreate; CPU order tests + in-client resize-after-present probe [FFX.md](FFX.md) §6.10/§8.9 |
| HUD | three routes (`amd_fg.cpp:763-810`, default **callback**): `presentCallback:1043-1240` copies `currentBackBuffer`→`outputSwapChainBuffer` then draws premultiplied HUD; shadow ring from `amdFgHudShadowCopy:2005-2040`; route arms only after first successful compose (`1226-1235`); `ui` route registers on the *swapchain* context (`822-856`) | never call back into the swapchain/FG context inside the callback — `GetBuffer()` there hangs on generated frames (S4, `1097-1105`) |
| Config push | `amdFgSetConfig`/`amdFgSetInterpGatePx` (`amd_fg.h:36-45`), env `DX12_AMD_FG`, `DX12_FG_INTERP_GATE_PX`, `DX12_FG_HUD`, `DX12_FG_FLAGS`, `DX12_FG_ASYNC`, jitter-sign/mode | gate px default 0 = off |
| Shipped defaults | `Dx12Config.amdFg=0` (`Dx12Config.java:385`), `fgInterpGatePx=0` (`391`); shipped profile `amd_fg=1`, `hud_native=1`; HUD route env default `callback` | shipped HUD composition is *after* interpolation, not in the blit |

## 3. Ray Regeneration (`fsr_ray_regeneration.*`)

| Aspect | Oracle | Port note |
|---|---|---|
| Entry points | `fsr_ray_regeneration.h:117-263`; JNI `jni_bridge_p70.cpp:41-88`; Java driver `Dx12RtShadowDriver.java:1264-1352`, dispatch `1317-1320` | |
| Context | `fsr_ray_regeneration.cpp:582-631`: `ffxCreateContextDescDenoiser` (`587-602`) with `version=FFX_DENOISER_VERSION`, `signalFlags`, `checkerboardSignalFlags=NONE`, backend in `pNext`; message callback via `ffxConfigure(GlobalDebug)` (`572-580`); optional `DEBUGGING|VALIDATION` (`595-601`) | one context per signal set and max render size (`gContextSignalFlags`) |
| Signal | flags at `1628`: `DIRECT_DIFFUSE` when shared G-buffer guides exist (automatic), else `DOMINANT_LIGHT_VISIBILITY` fallback, or AO/specular (legacy) | direct-diffuse input/output are RGBA16F **radiance**, resolved back to a visibility multiplier (`652-656`) |
| Guides | `GuideSlot` `638-671`: linear depth R32F, normals RGBA16F (octa/roughness/material), motion RGBA16F, signal/denoised R16F (legacy) or RGBA16F (radiance); 8-descriptor heap `3 SRV + 4 UAV` (`666-671`, base `0`/`3`) | guide textures are per command-list slot; switching route rebuilds them (`661-664`) |
| Shaders | legacy prepare CS inline `728-900`; G-buffer prepare/resolve `902-1054`; D3DCompile cs_5_1 (`1161-1178`) | port to `redstone-shaders` DXIL, not runtime `D3DCompile` |
| Dispatch | `1972-2125`: depth/motion/normals/albedo resources, `motionVectorScale=1` (UV space `2000-2003`), jitter, `cameraPositionDelta` (`2007-2020`), `view`/`projection` byte copy (`2022-2025`), `linearDepthBounds 0.05..2048` (`2027-2029`), `frameIndex`, `RESET` flag (`2039-2044`), per-signal desc chained at `2108` | `NON_ENCODED_ALBEDO` only for the legacy synthesised albedo (`2041-2048`) |
| Temporal policy | motion metric from the shared capture (`1904-1969`), graduated `ffxQuery`/`ffxConfigure` disocclusion (`1424-1478`), `rebindOwnDrawState` (`2125`, also `2241`), SEH guard (`1574-1600`) | reset policy must remain stage-throttled (`rt_motion_policy.h`) |
| Config push | `RtDenoiseConfig` `fsr_ray_regeneration.h:66-99`; JNI `dx12RtDenoiseConfigure(enabled, signal=2, penumbraTenths)` (`Dx12RtShadowDriver.java:1300`); env `DX12_RT_DENOISE_*` | effective: `signal=DominantLight`, `angularRadius=0.00465`, `gbufResolveGain=1.0`; Java's `rt_denoise_penumbra=0` (`Dx12Config.java:218`) **overrides** native's 2.5 px to 0 (`jni_bridge_p70.cpp:46`) |
| Shipped defaults | `rtShadows=0`, `rtDenoise=0` code defaults (`Dx12Config.java:181,198`); shipped profile `rt_shadows=1 rt_denoise=1 rt_hand_denoise=1` with G-buffer automatic | `rt_denoise` implies the G-buffer; there is no `gbuffer` switch |

## 4. Radiance Caching / NRC (`nrc_gi.*`, `nrc_contract.*`, `fsr_radiance_cache.*`)

| Aspect | Oracle | Port note |
|---|---|---|
| Entry points | `nrc_gi.h:119-261`; JNI `jni_bridge_nrc.cpp:87-196`; Java driver `Dx12RtShadowDriver.java:2869,2919,3038-3080` | |
| Context | `nrc_gi.cpp:718-786`: provider+loader loaded side by side (`719-721`), create desc **heap-allocated** and owned until destroy (`743-766`), `FFX_RADIANCECACHE_VERSION` (`753`), no WMMA force (`752`); prewarm on a worker thread (`942-979`, first create ~20 s driver compile) | prewarm at world join; frame path only polls `prewarmDone` |
| Buffer contract | `nrc_contract.h:31-74`: 44 B input (11×f32 at offsets 0/12/20/28/40), 12 B output, 2×u32 counters; `nrcBindBufferContract` (`cpp` probe `fsr_radiance_cache.cpp:138-155`, in-engine `nrc_gi.cpp:1218-1234`) overwrites `description.stride`/`size`, reads both back, asserts D3D12 `Width` is the allocated rounded size; `nrcRoundUp128` | this is THE trap — see §7; a false return means "do not dispatch" |
| Resources | 5 provider buffers (predictionIn/Out, trainIn/Targets, counters), all permanently `UNORDERED_ACCESS` (`363-368`), `RWStructuredBuffer` views with explicit stride (`writeUavBuffer:810-818`), plus held-out/target/grid/geom/visibility/calibration buffers (`480-495`) | engine-owned textures `predTex`/`giTex` are caller-created (Dx12GpuTexture) — ABI crosses crates |
| Dispatch | `ffxDispatchDescRadianceCache` `1927-1960`: flags `INFERENCE|TRAINING`, optional `RESET`, optional `OVERRIDE_LEARNING_RATE` + `overrides.learningRate`; own kernels A–D around it (`1910-1989`, shader ids `403-416`); restore own root signature via `bindOurs()` (`1982`), device-removal probe (`1965-1979`) | NRC restores via `bindOurs`, not `rebindOwnDrawState` — unify in Rust |
| Probes | `runNrcSmokeTest`/`runNrcStrideTest` (`fsr_radiance_cache.h:20,32`): versions, 4 create combos incl. `TRY_FORCE_WMMA`, one inference dispatch, deterministic double-dispatch check | keep as `dx12host` offscreen tests |
| Config push | `NrcGiConfig` `nrc_gi.h:31-110`; JNI `dx12NrcConfigure`; Java maps percent→float (`Dx12Config.java:265-354`) | defaults: resDiv 2, train 2048/every 1, holdout 256/epoch 96, gain 1.0, giFraction .35, masks .06/.75, gamma 2.2, prior .45, albedo .6, roughness .9, lr .002, bboxSnap 64, reset bbox .05 / cam 16 / sun 5° / cooldown 30 |
| Shipped defaults | `rtNrc=0` (`Dx12Config.java:265`), `nrcDebugView=0`; shipped profile `rt_nrc=1` | owner gate: PRODUCT §4.2 says the default preset must not ship the NRC veil (`docs/archive/ARTIFACTS-2026-12-10.md`) — make it independently switchable, do not bake all-on |

## 5. Shared capture layer (AMD infrastructure buried in `ngx_dlss_render.*`)

The only depth/MV/matrix producer in the tree. Consumers: FSR 4 (`fsr4_upscale.cpp:1084-1101`), FG
(`amd_fg.cpp:2100-2119`), Ray Regen (`fsr_ray_regeneration.cpp:1904-1905`), hand denoiser
(`rt_hand_denoise.cpp:653-654`), NRC motion heuristic, XeSS. It is not DLSS-specific.

| Keep (move to `redstone-rt::frame_capture`) | Oracle |
|---|---|
| 98-float block contract → typed record (viewProj, invViewProj, invJitteredVP, proj, invProj, camPos/up/right/fwd, near/far/fov/aspect, jitter px) | `ngx_dlss_render.h:56-73`; producer `DlssFrameCapture.java:303-343` |
| MV compute pass (`kMvShader`: depth→world→prev/cur clip→pixel-space MV, y-down) + root sig/PSO | `ngx_dlss_render.cpp:294-345`, `347-462` |
| Per-slot depth (R32F) + MV (R16G16F) textures, 3 slots, `ALLOW_UNORDERED_ACCESS` | `510-545`, `createTex2D:97-133` |
| captureFrame: 98-float validation, slot check, transitions, SRV/UAV writes, dispatch 8×8, state restore | `779-984` |
| depth-only fallback (real depth + synthesised zero MV) and the "don't advance prevVP" rule | `1543-1577`, `930-943` |
| `NgxDlssCapturedInputs` (depth, mv, sizes, jitter, camera basis, near/far/fov, proj/invProj, `syntheticMv`) | `h:83-109`, `cpp:1419-1445` |
| capture-resource ensure / getters / reset / external-capture arming | `1447-1453`, `1396-1417` |
| motion metric + per-stage reset pulses (upscaler, framegen, hand-denoise, NRC) + graduated relax | `h:114-179`, `cpp:736-778`, `1455-1541`; policy math `rt_motion_policy.{h,cpp}` (169+376) |
| HUD-after-upscale is a *consumer* contract, not part of capture: keep out of this module | — |

Extraction plan (Rust only — the frozen C++ keeps `ngx_dlss_render.*` untouched as the oracle; do **not**
perform this extraction in C++): `redstone-rt::frame_capture` takes `kMvShader` + slot resources + capture +
motion policy, exports the six operations under neutral names, and the four FFX hosts call it. JNI: **keep
`dx12DlssBeginFrame` / `dx12DlssCaptureFrame` / `dx12DlssReset` as ABI-v1 aliases** that forward to the
neutral functions (PRODUCT §7 "same 197 natives/199 exports"), rename only inside the crate. Java
`DlssFrameCapture` gets renamed in W6 (out of this manifest's write scope).

Delete with `ngx_dlss_render.*` (DLSS-only): `ensureSrFeature 598-663`, `ensureFgFeature 664-735`,
`acquireCapabilityParams 588-597`, `evaluateSr 986-1069`, `fillFgOptParams 1070-1112`, `afterBlit 1113-1224`,
`copyToBackbuffer 1225-1260`, `presentGeneratedFrames 1261-1324`, `PendingFrame` `277-292` + `gPending*`
`285-286`, `gSrFeature*`/`gFgFeature*` `248-262`, NGX includes `32-37,41`, and the DLSS-only branches of
`createSlotResources` (`srOut`/`real`/`gen[k]`, `524-534`) and `releaseFeatures` (`471-498`). NRC's motion
heuristic must be re-pointed at the new module before those lines go.

## 6. DLSS / XeSS / NGX removal list

| Surface | Lines (total/non-blank) | References to delete |
|---|---|---|
| `native/src/ngx_dlss.cpp` + `.h` | 226/195 + 39/31 | NGX init/caps (`ngx_dlss.cpp:101-171`), config push `184-209` |
| `native/src/ngx_dlss_render.cpp` + `.h` | 1639/1466 + 213/186 | keep §5 surface (~600 lines), delete the rest |
| `native/src/xess_render.cpp` + `.h` | 545/480 + 54/41 | whole module (`libxess` load, context lifecycle, evaluate) |
| `native/src/jni_bridge_p5.cpp` | 142-265 | `dx12SetNgxConfig`, `dx12GetNgxStatus`, `dx12SetDlssConfig`, `dx12DlssBeginFrame/CaptureFrame/Reset/Is*`, `dx12SetXessConfig`, `dx12XessIs*`, `dx12GetXessStatus` (begin/capture/reset stay as aliases) |
| `native/CMakeLists.txt` | 26-46, 48-50, 63-65, 100-103 | NGX `FATAL_ERROR` + `nvsdk_ngx_d.lib` link, XeSS include dir, `ngx_dlss*.cpp`/`xess_render.cpp` sources |
| `scripts/deploy-dx12-26.4.ps1` | 210-215 | keep the 5 FSR DLLs; drop nothing here, but drop `-NgxRoot` from build docs |
| `java-mod/.../config/Dx12Config.java` | 99 hits | keys `24-32` (`ngx_app_id`, `dlss_*`, `xess_*`), fields `138-158`, getters/setters `466-531` |
| `java-mod/.../gui/Dx12VideoSettingsScreen.java` | 125 hits | declarations `78-96`, builders `262-336`, list `590`, labels `1470`, status text `163-164` |
| `java-mod/.../dx12/Dx12Backend.java` | 46 hits | `pushNgxConfig/pushDlssConfig/pushXessConfig` `251-333`, init pushes `141-150` |
| `java-mod/.../dx12/Dx12Native.java` | 28 hits | declarations `1092-1160` |
| `java-mod/.../dx12/DlssFrameCapture.java` | 364 (keep + rename) | `xessAvailable` `34-36,89-92,120-122,135`; NATIVE call names stay |
| `java-mod/.../lang/{en_us,zh_cn}.json` | 10-16 each | 7 DLSS/XeSS labels each |
| comment-only refs | — | `Dx12GpuSurface.java:270,326`, `Dx12RtShadowDriver.java:1267`, `Dx12LodRenderer.java:57`, `GameRendererRenderScaleMixin.java:24,63`, `GameRendererShaderPackMixin.java:4,46-92`, `GuiRendererScissorClampMixin.java:16` |
| build/artefacts | — | `native/src/amd_fg.cpp.bak-precallback-fix`, `amd_fg.h.bak-precallback-fix`, `jni_bridge_p68.cpp.bak-*` |

Totals removed: **2,716 native lines** (`ngx_dlss.cpp/.h` 265 + `ngx_dlss_render.cpp/.h` 1,852 + XeSS 599;
keeping the ~600-line §5 capture surface leaves **~2,100 removed**) and **~300 Java references** across 6
files + 14 lang entries. After removal the build must not mention NGX, `nvidia`, `dlss`, `xess` anywhere
(`rg -i 'ngx|dlss|xess|nvngx' native java-mod`).

## 7. FFX header surface: bind vs reimplement

| Item | Treatment |
|---|---|
| `ffxApi.h` typedefs/procs (`135-158`), desc headers, `ffxAllocationCallbacks` | bind (checked-in bindgen or hand-written `ffx-sys::api`); resolve via `GetProcAddress` |
| `FfxApiResource`, `FfxApiResourceDescription`, surface-format mapping (`ffx_api_types.h:173-202`) | bind; add `From<DxgiFormat>` |
| Effect descs: upscale, framegeneration(+swapchain/callbacks), denoiser, radiancecache | bind per effect; version-chain construction is per-effect code |
| **`ffxApiGetResourceDX12`** (`dx12/ffx_api_dx12.h:204-262`) | **reimplement in Rust.** It is `static inline` so bindgen ignores it. For a buffer it sets `description.size = desc.Width` and `description.stride = desc.Height` (`216-222`); D3D12 mandates `Height == 1` for buffers, so every buffer arrives with **stride 1**. The provider never re-derives stride — it silently writes/reads with 12-44× the intended footprint, produces "non-deterministic" garbage and eventually `DEVICE_REMOVED` (`nrc_contract.h:50-64`, `fsr_radiance_cache.cpp:27-30`) |
| Contract type | `BufferContract { stride: NonZeroU32, elements: u32, alloc_bytes: u64 }`; the only constructor for an FFX buffer resource takes it, writes `description.stride/size`, reads both back, compares D3D12 `Width`, and returns `Err` otherwise. No `Default`, no `stride: 1` fallback. Unit test: 44/12/4 buffers must never expose stride 1; a compile-fail test forbids building an FFX buffer resource without a contract |
| Texture resources | `ffx_texture(&Texture, state)`; asserts `ALLOW_UNORDERED_ACCESS` for UAV outputs, rejects `D32_FLOAT`/`D24S8` as denoiser guides (the known AV) |
| SEH guards (`fsr4_upscale.cpp:833-841`, `fsr_ray_regeneration.cpp:1574-1600`, `nrc_gi.cpp:185-196`) | Rust cannot express `__try` and has no API to register an SEH frame on a Rust function. Keep **one** C++ TU in `redstone-ffx` (built with the `cc` crate) exposing `ffx_dispatch_guarded`/`ffx_create_guarded` for all call sites, plus `catch_unwind` around it. Without this a bad desc takes the client down. **Waived, not yet replaced:** the Rust VEH/guard-thread/abort/process-isolation alternatives, the risk register and the CPU-only proof live in `docs/FFX-SEH-WAIVER-2026-12-14.md` |

## 8. Signed-DLL runtime loading and licence constraints

- Five AMD binaries, **never committed**; fetched from FSR SDK 2.4.0 `Kits/FidelityFX/signedbin/`
  (`README.md:95-98`) and deployed by `scripts/deploy-dx12-26.4.ps1:210-215`, which aliases the SDK's
  `amd_fidelityfx_loader_dx12.dll` to `amd_fidelityfx_dx12.dll` (both names are probed by the C++:
  `fsr4_upscale.cpp:298-299`, `fsr_ray_regeneration.cpp:376`, `nrc_gi.cpp:720-721`).
- Search order to preserve: `DX12_FSR4_DLL_DIR` / `DX12_NRC_DLL_DIR` → directory of `dx12_mc.dll` →
  bare name on the system path (`fsr4_upscale.cpp:267-286`). Load by absolute path so a PATH copy cannot win.
  **Update 2026-12-14:** the product orders candidates by *location* (every environment directory for
  every accepted file name, then the `dx12_mc.dll` directory for every name) and has **no**
  bare-name/`PATH`/`System32`/CWD candidate at all (the old `DX12_ALLOW_SYSTEM_FFX` opt-in was
  retired). Install QA finding F3 proved the C++
  file-name-first loop resolved `C:\Windows\System32\amd_fidelityfx_dx12.dll` before
  `$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll`
  ([INSTALL-QA-2026-12-14.md](../../docs/INSTALL-QA-2026-12-14.md)). The C++ oracle keeps the old
  order; the deviation is documented in [FFX.md](FFX.md) §3.
- Hardened load (P0.2): every candidate is an absolute path and is loaded with
  `LoadLibraryExW(path, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)`;
  after the load `GetModuleFileNameW(handle)` must equal the requested path (case/separator
  normalised), otherwise `FfxError::LoadPathMismatch` fails the load closed. Flags are per-load;
  never call `SetDefaultDllDirectories` from inside the JVM. This is path identity only — no
  runtime Authenticode/hash/version gate (the deploy/release scripts own that).
- Never `FreeLibrary` on shutdown: the AMD backend keeps threads and unloading can crash
  (`fsr4_upscale.cpp:1276-1277`). Rust: `HMODULE` deliberately leaked in a `static`.
- DX12-only modules: `denoiser_dx12` and `radiancecache_dx12` have no Vulkan equivalent (PRODUCT §2), so
  the Rust renderer must not grow a Vulkan path for FFX.
- Licence: binary redistribution allowed with notices, but bundling vs SDK-download is an **owner decision**
  (PRODUCT §10.5); pin/archive the FSR SDK licence and reproduce AMD notices (PRODUCT §8.6). No
  reverse-engineering of the closed providers; the 44/12/4 layout is an empirical contract with tests.

## 9. `rebindOwnDrawState` discipline

`dx12_device.h` declares it with the reason: `ffxDispatch` leaves the provider's root signature,
descriptor heap and PSO bound on **success and failure**; `setPipeline`'s fast path keys only on the PSO
pointer, so the next draw binds to a foreign root signature → wild UAV writes → `DEVICE_HUNG`
(`dx12_device.cpp:5141-5155`, hazard table AGENTS §6). Existing call sites: `fsr4_upscale.cpp:1197`,
`amd_fg.cpp:2343`, `fsr_ray_regeneration.cpp:2125,2241`, NRC's equivalent `bindOurs()` `nrc_gi.cpp:1982`.

Rust rule: no raw `ffxDispatch` is callable outside `ffx_sys::Dispatch::run(...)`, an RAII guard whose
`Drop` (and error path) calls `gpu::rebind_own_draw_state(ctx)`; the crate forbids `pub` raw dispatch.
Test: after every effect dispatch, assert the bound root signature pointer equals ours (debug layer run).

## 10. Target crates and wave W5 shape

| Crate | Files to add | Contents |
|---|---|---|
| `ffx-sys` (new, `renderer/crates/ffx-sys/`) | `src/api.rs`, `loader.rs`, `contract.rs`, `guarded.rs`, `desc/*.rs`, `build.rs` (cc shim) | FFX ABI, 5-DLL loader, `BufferContract`, SEH shim, per-effect create/dispatch descs. Only crate besides `redstone-native` allowed `unsafe` |
| `redstone-ffx` (`renderer/crates/ffx/`, package already exists) | `upscale.rs`, `framegen.rs`, `rayregen.rs`, `radiance_cache.rs`, `ladder.rs`, `diag.rs` | effect state machines, per-frame recording, stats lines, capability/fallback ladder |
| `redstone-gpu` | `bind.rs`, `swapchain.rs`, `resources.rs` | `FfxDispatchGuard`, FI-swapchain variant, explicit-stride buffers, texture wrappers |
| `redstone-passes` | `blit.rs`, `hud.rs` | upscale-source selection + latch, post-interpolation HUD composite |
| `redstone-rt` | `frame_capture/{capture,motion_policy}.rs` | §5 extraction, G-buffer guides for RR |
| `redstone-shaders` | `hlsl/ffx/mv_cs.hlsl`, `hlsl/rr_prepare.hlsl`, `hlsl/rr_gbuffer_prepare.hlsl`, `hlsl/rr_gbuffer_resolve.hlsl` | DXIL at build time (no runtime `D3DCompile`) |

W5 exit: four effects feature-complete and independently switchable; each passes its §11 gate against the
C++ oracle on the same profile; `cargo clippy -p redstone-ffx -p ffx-sys -- -D warnings`; `dx12host`
self-tests pass FSR4 smoke + NRC stride + RR smoke; no NGX/XeSS symbol or string in the binary.

## 11. Dependencies and acceptance gates

Order inside W5 is forced: capture (and its JNI aliases) → FSR4 (needs depth+MV+jitter) → FG (needs
capture *and* FSR4 output as its input colour) → RR (needs capture + G-buffer) → NRC (needs TLAS + depth +
capture motion pulse). `ffx-sys` and `redstone-gpu` guards precede all four.

| Feature | Gate (all must hold) | Channel |
|---|---|---|
| ffx-sys | loader finds all 5 DLLs, `ffxQuery(GetVersions)` lists expected effect ids, provider version logged, missing DLL = clean `Err` (no crash) | `dll-diag.log`, dx12host |
| capture | `depth=REAL mv=REAL`; synthetic-MV frames labelled and `prevVP` not advanced; 98-float stride/offsets asserted | `[rt-hand]`/`ngx-mv` lines |
| FSR4 | `[dx12-fsr] blit-path dispatch ok … src=WxH out=WxH`, exactly 1 dispatch/frame, inputs "captured depth+camera MV" not synthesised, no SEH disable, `out == surface size` | dll-diag + bench |
| FG | `uplift = presented/rendered = 2.00x ±0.02`, `prepareFail=0`, `hudCbPresents == hudCbCopies == hudCbHudDraws == presented`, `fails=0`, HUD mismatch **0.00%** on generated frames, no freeze/TDR over ≥140 s | `[dx12-fg] stats`, S4 method |
| RR | `resolved/raw = 0.644/0.689 = 0.93` (±0.03), radiance coverage ≥50%, sky-guard visibility 1 at the 0 sentinel (and 3e-4 far epsilon), denoiser scale ratio ≈1.00 within 5%, no "35% darker" | `[rt-denoise]`, `rt-mask` series, `bench/scenarios/sky-guard.json` |
| NRC | canary `0x00C0FFEE`, `counterInference == gridCount`, `counterTraining == trainSamples`, predictions finite, held-out `relL1` strictly lower at end than start, composite mean-preserving (mean added == mean removed, ≤0.001 frame-mean delta) | `[dx12-nrc-gi] metric`, `nrc_gi_selftest.cpp:23-25` |
| global | 0 `DEVICE_REMOVED/HUNG`, 0 crash reports, fps floor all-on ≈74 (all-off 119.5) at 1280x720, config/ABI restored | `scripts/bench.ps1`, factory `gfx` tier |

## 12. Dependency-ordered implementation sequence

1. **W0/W1 prereq** — freeze tag, ABI inventory, `ffx-sys` scaffold + unit tests (no effect code).
2. **`ffx-sys`** — bindings, loader with 5-DLL search order, `BufferContract`, SEH shim, version probes.
3. **`redstone-gpu`** — `FfxDispatchGuard` (rebind), explicit-stride buffer/texture constructors, FI-swapchain variant.
4. **capture extraction** — `frame_capture` from `ngx_dlss_render.*` + JNI aliases + motion policy; delete DLSS-only lines only after this lands.
5. **FSR4** — context, output ring, blit-path dispatch, present fallback, smoke test; gate §11.
6. **FG** — ForHwnd FI swapchain, context prewarm in configure-surface, PrepareV2, presentCallback HUD + shadow ring, stats; gate §11.
7. **RR** — denoiser context, prepare/resolve CS, G-buffer guides, dominant-light fallback, motion resets; gate §11.
8. **NRC** — worker prewarm, 44/12/4 contract, stages A–D, diag/metrics, composite; gate §11.
9. **Removal** — NGX/DLSS/XeSS native + Java/config/UI/lang; symbol diff vs ABI v1; `rg` zero-hit check.
10. **Parity** — C++ oracle vs Rust on the same profile (matrix + determinism runs), then W6.

## 13. FFX feature fallback ladder (RDNA4 only; no NVIDIA/XeSS/FSR 3)

| Tier | Condition | Behaviour |
|---|---|---|
| R0 | not RDNA4, no D3D12, or no FSR SDK DLLs | **Refuse, do not degrade**: explicit "AMD RDNA4 + AMD FidelityFX SDK 2.4 required" screen/log (PRODUCT §0.3). No DLSS/XeSS/FSR3/GL fallback renderer |
| R1 | RDNA4 + all 5 DLLs + contexts OK | FSR4 + FG + RR + NRC per config |
| R2 | RR context or G-buffer build fails | FSR4 + FG; RR composite falls back to raw mask (`fsr_ray_regeneration.cpp` failure contract, `h:36-42`); NRC off if it depends on the same pass |
| R3 | FI swapchain create fails | plain present (no interpolation), HUD returns to the pre-interpolation blit composite (`amd_fg.cpp:1149-1167,1226-1235`) |
| R4 | FSR4 context/dispatch fails or SEH | native-resolution blit path, HUD composite unchanged, status text says why; no second upscaler |
| R5 | SDK provider too old (`PROVIDER_NO_SUPPORT_NEW_DESCTYPE`) or create returns `NO_PROVIDER` | same as R4/R3 for that effect; surface the return code in the settings status line |

Every tier transition logs once (throttled), never per frame, and never retries a context that returned
`ERROR_PARAMETER` without a config/size change.

**R0 implementation status (2026-12-14).** The adapter half exists and is enforced:
`redstone_gpu::adapter::{classify, product_gate}` + `Device::create`
(`renderer/crates/gpu/src/{adapter,device,error}.rs`) refuse every non-RDNA4 class with the typed
`GpuError::UnsupportedAdapter`, and the Java adapter (`AdapterGate`, `ProductBackends`,
`dx12/Dx12Backend.java`, `mixin/PreferredGraphicsApiMixin.java`) refuses the same classes and
offers vanilla's startup loop only the DX12 backend, so a refusal stops the client with
Minecraft's own error dialog instead of falling back to GL/Vulkan. Override:
`DX12_ALLOW_UNSUPPORTED_ADAPTER=1` (oracle/parity lane only). The "no FSR SDK DLLs" half of R0 is
still **not** refused: FSR4 probes on context creation and the present path stays direct
(R4 behaviour). The C++ oracle stays as frozen — it has no gate. See
`docs/RDNA4-GATE-2026-12-14.md`.

## 14. Top risks

| # | Risk | Mitigation |
|---|---|---|
| 1 | Rust cannot catch the provider's access violations; 3 of 4 dispatches rely on MSVC SEH today | one `cc` shim TU with `__try/__except`; every FFX dispatch/create funnelled through it; CPU proof tests (`guarded::tests`) + fuzz invalid descs in dx12host; waiver/alternatives in `docs/FFX-SEH-WAIVER-2026-12-14.md` |
| 2 | `stride=1` buffer trap is silent and was shipped twice | `BufferContract` type + read-back assertion + unit/compile-fail tests; NRC stride probe as a gate |
| 3 | Foreign root signature / descriptor heap after dispatch | RAII `FfxDispatchGuard`; raw dispatch not `pub`; debug-layer assert on bound root sig |
| 4 | FG present-callback re-entry deadlocks/hangs (proven S4) | never touch the swapchain or FG context inside `presentCallback`; document as a hard rule |
| 5 | Double upscale (blit + present) corrupts temporal history | port `gFsrBlitPathSuccesses` latch semantics exactly; one dispatch per frame invariant |
| 6 | HUD disappears or is interpolated | arm-after-first-success, permanent fallback to blit, `copies==draws==presents==presented` gate |
| 7 | Deleting `ngx_dlss_render.*` before extraction destroys the only motion metric | extraction is step 4, removal is step 9; JNI alias test |
| 8 | Reversed-Z sky depth reaches RR/NRC as far-plane linear depth (35% darker, 0.763→0.689) | keep sky sentinel + 3e-4 epsilon tests; gate resolved/raw and sky-guard probes |
| 9 | Context creation latency (~20 s NRC / 0.08-4.6 s FG) lands in a frame | worker prewarm + configure-surface prewarm; frame path only polls readiness |
| 10 | Owner-gated defaults drift (all-on vs clean profile) | effects independently switchable; defaults recorded here and re-validated at W6, not hardcoded |
| 11 | SDK 2.5/2.6 desc changes break ABI silently | pinned headers, `ffxQuery` provider version logged, `NO_SUPPORT_NEW_DESCTYPE` surfaced |
| 12 | HDR/PQ interplay differs between FG swapchain and HUD premul-alpha path | R10G10B10A2 + PQ parity test with HDR on; SDR gate first |
| 13 | FG/swapchain contexts destroyed with presents in flight: validation `#921 OBJECT_DELETED_WHILE_STILL_IN_USE`, or an infinite wait in the `Dx12CommandPool` destructor | `quiesce()` disable configure + clear callbacks + `WaitForPresents` before every destroy, release COM last; CPU order tests; in-client resize-after-present probe [FFX.md](FFX.md) §8.9 |
