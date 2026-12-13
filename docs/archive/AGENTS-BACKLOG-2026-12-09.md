# AGENTS backlog — historical (2026-12-09)

Superseded 2026-12-13: the native renderer is being rewritten in Rust and no new C++ features are
accepted. This backlog is kept as evidence for the closed C++ oracle work. Current work lives in
`docs/PRODUCT.md`, `docs/STATUS.md` and `renderer/docs/PORTING-MANIFEST.md`.

## 7. Backlog (priority order, with acceptance)

Each item lists the file group it will touch so parallel agents stay disjoint. Status as of 2026-12-09 evening.

1. **TLAS built from garbage vertices** — `native/src/dx12_rt_scene.cpp` (owner: rt-visibility).
   ✅ **DONE and proven** (2026-12-09 evening, `docs/archive/TRIAGE-2026-12-09-EVENING.md`): the 26.4 packed vertex
   format is decoded; the repo build reproduces raw mask **0.696 mean at t-09000** (was 0.306 garbage /
   0.211 pre-decode) with real penumbra (`penumbra=0.2%`, `edge(>0.25)=10.3%`), `tris=1,481,544`,
   `tlasFail=0`, fps 119.2–119.9. Everything downstream of the RT mask can be re-opened (item 3).
2. **Item icons tiny** — `Dx12CommandEncoderBackend.java`, `Dx12RenderPassBackend.java`. ✅ **DONE and
   proven**: 48×48 px = 100% of `16 × guiScale`, was a 2–3 px speck (6.5%). Before/after in
   `hud-icon-before-after.png`. Keep as a regression check.
3. **Ray Regeneration darkening** — `fsr_ray_regeneration.*`, `rt_gbuffer.*`. ✅ **ROOT-CAUSED, now
   enabled.** Reversed-Z sky depth 0 → far-plane linear depth 1024 → denoiser returns 0 → frame 30.5%
   darker. Sky sentinel + normal-facing fix are in the tree. **Item-3 re-open answer (2026-12-09, S3):**
   after the P2 UAV-descriptor fix, the AMD DIRECT_DIFFUSE contract works — resolved 0.644 vs raw 0.689
   (93%), image 2.5% off the shipped look, radiance coverage 51%, "denoiser preserves radiance scale".
   The legacy dominant-light-visibility contract is the broken one (resolved 0.083–0.114 vs raw 0.689).
   **Enabled in the shipped profile** as of the 2026-12-09 late all-on owner decision
   (`docs/ALL-REDSTONE-ON-2026-12-09.md`); the direct-diffuse path is automatic for `rt_denoise=1`.
   Sky passthrough is a contract: the resolve kernel writes visibility 1 where the G-buffer linear depth
   is the 0 sky sentinel (`dll-diag`: `skyGuard=linearDepth0->v=1`); probe `bench/scenarios/sky-guard.json`.
   **26.4 sky depth is not always 0:** part of the no-material sky keeps a far-plane reversed-Z
   depth (~1.44e-4), so any sky test must use a far epsilon, not `d > 1e-6`. NRC uses 3e-4 (`IsSkyDepth`, measured: NRC-on sky is now identical to NRC-off, 0.7630; a 1.7e-4 threshold regressed to 0.689).
4. **SBT 64-byte alignment** — `dx12_rt_scene.cpp` (same owner as item 1). ✅ **DONE**: ERROR 1161 fell
   from 5,658/session to 1 (startup-only) in `docs/archive/DX12-DEBUG-LAYER-TRIAGE.md` §9.
5. **Spec fixes from the native audit** — `dx12_device.cpp` (illegal UPLOAD/READBACK barriers, BC pitch,
   footprint alignment), `dx12_rt_scene.cpp` (TLAS failure propagation). *Accept:* suppressed-barrier
   counter > 0 in `dll-diag.log`, `tlasFail=0`, atlas/font unchanged. ✅ **ACCEPTED (S1, 2026-12-09
   evening; `docs/archive/S1-VALIDATION-2026-12-09.md`):** `[S3 guard] … suppressed_total=1`, `tlasFail=0`,
   atlas/font/HUD unchanged in the no-regression run. Also closes the two remaining validation
   violations: **ERROR 690 → 0** (DXBC reflection extends the root signature's SRV/UAV ranges AND
   `pushDescriptors` writes the matching NULL descriptors at the table tail in lockstep) and
   **ERROR 538 → 0** (root cause: one global frame RTV/DSV slot heap + global counter reset by every
   `CommandContext::beginCommandList`; the game context interleaves with 20+ transient contexts, so a
   transient reset overwrote descriptors an open game list had cached → blur passes drew into a COMMON
   resource. Fix: per-context lazy RTV (16384) / DSV (4096) heaps). WARNING 1328: 1482 → 1, and the 1 is
   the pre-existing startup buffer created by a non-`createBuffer` path (identical first occurrence in the
   §9 reference; documented residual, not claimed fixed). 646=2 (provider-internal ClearUAV) and 1161=1
   (startup SBT residual) unchanged/documented. Debug-layer inventory: unique 7→4, ERROR 9→3,
   WARNING 8050→3432, CORRUPTION 0.
6. **Java audit findings** — `docs/DX12-JAVA-AUDIT.md`. ✅ **CLOSED (S2, 2026-12-09 evening).**
   Verified already-fixed (no re-fix): §2.1 pushDescriptors scratch arrays (line refs in the commit),
   §2.3 copyTextureToBuffer callbacks (26.4 has no Runnable param in `CommandEncoderBackend.copyTextureToBuffer`),
   §2.2 setUniform hot path uses cached `uniformNamesByBinding()`. Fixed with counters: RtScene
   packed-face contract (`vertexCount=remaining()/stride` time bomb → explicit packedBytes + shared
   placeholder index; 0 direct ByteBuffers/session, was ~1.5 k), staging-pool/-UBO-ring dead machinery
   deleted (clean negative: `avgBlocksPerSubmit=1.01`, one 512 KiB block per submit), diag clock 1/256
   (`clockReads=19593` of `diagCalls=5015808`), watchdog no per-5-s stack walk, §2.7 caches now match
   their comment, §2.8 present-path FSR fallback 0 calls (was every frame). Open (reported, not fixed):
   §2.9 async-timeout latch, §2.10 dead parallel-bundle subsystem + 8 threads, §2.17 P38 lightmap handle.
7. **Frame Generation** — `amd_fg.*`. ✅ **FIXED (S4, 2026-12-09 evening;
   `docs/FRAMEGEN-26.4-COLDSTART-FIX.md`).** The 26.4 cold-start freeze was **our own diagnostic**, not a
   26.4 driver regression: `logLiveSwapchainIndex()` (added after the 26.3 verification) called the FFX
   FrameInterpolationSwapchain's `GetBuffer()` from inside FFX's present callback; on a generated frame
   that call never returns (present thread 100% CPU, GPU idle, no TDR). Removed. Client-free probe:
   freeze → 3/3 PASS (180/180/360, uplift 2.00×, fails=0); 26.4 client `amd_fg=1+hud_native=1` ~140 s
   in-world: rendered=597 presented=1194 in 5.0 s (uplift 2.00×, prepareFail=0), presentCallback
   copies==hudDraws==presents, HUD hearts/hotbar 0.00% mismatch on generated frames, no freeze/TDR.
   **Enabled in the shipped profile** (2026-12-09 late all-on owner decision). The measured cost
   breakdown (RR-only/FG-only free, RR+FG pair ~31% slower, NRC +~10%) is in
   `docs/ALL-REDSTONE-ON-2026-12-09.md`.
   Cost is gated by the FSR4 upscaling stage: all-on at `render_scale=100` runs at 119 fps, at 85 %,
   **2026-12-10 - presentation artifacts (owner-observed, A/B isolated): NRC = translucent camera-parallaxed mask/glare; RR = pop-in. Playable clean profile is render_scale=100 (Native AA) + amd_fg=1 + rt_denoise=0 + rt_nrc=0. See `docs/archive/ARTIFACTS-2026-12-10.md`.**
   53.7 fps and at the shipped 67 %, 74-80 fps (non-monotonic) - see the all-on doc.
8. **G-buffer direct-diffuse** — `rt_gbuffer.*`, `fsr_ray_regeneration.*`. ✅ **CLOSED (S3, 2026-12-09
   evening): made real, dead switch deleted.** Root cause of the all-zero radiance was a descriptor bug:
   the P2 prepare/resolve wrote UAV views at descriptor-table offsets 0/1 while the range starts at
   `kGbUavBase=5` — clobbering the t0/t1 SRVs and leaving u0/u1 uninitialised (radiance meanRaw 0.0000,
   coverage 0.0%). Two-line fix → meanRaw 0.699/0.716, coverage 50.6%/52.2%, resolved 0.644 vs raw 0.689.
   Under the shipped profile `gbuffer=1` vs `0` was within noise, so the user switch was removed and the
   path is automatic inside `rt_denoise=1` (now enabled in the shipped profile). A falling-edge stale-guide leak
   (`rt_denoise` 1→0 left the guide pass enabled) was fixed in the same stream. Evidence:
   `docs/archive/G-BUFFER-2026-12-09.md`; scenario `bench/scenarios/s3-p2.json`.
9. **Soak / exposure / render-distance** — measurement only; no code ownership. **DONE (S5, 2026-12-09
   evening; `docs/archive/MEASURE-S5-2026-12-09.md`, scripts `scripts/s5-*.ps1|py`, scenarios
   `bench/scenarios/s5-*.json`).** Soak PASS with a stated duration shortfall: 80 rows / 419.8 s (7.0 min,
   not 10) at 119.50 fps mean (stdev 0.267); VRAM plateau (tail-120 s delta −77.9 MB, late slope
   +1.23 MB/min; working set +4.69 MB/min, no upward trend), TLAS census grows while four 300-block-apart
   poses generate then is stable at rest (`sections=2664 built=2664`), `tlasFail=0`, 0 DEVICE_REMOVED/HUNG,
   0 crash reports. Render-distance is a **clean negative**: the 26.4 client ignores `options.txt
   renderDistance` (probe: file 8, client logs "Changing view distance to 16"; all legs identical draws
   and RT census), so the four equal fps rows are NOT a curve — needs an in-process harness override or an
   in-game readback before re-running `scripts/s5-render-distance.ps1`. Exposure A/B was **attempted**
   (lead follow-up, `docs/archive/MEASURE-S5-2026-12-09.md` section 3): the 26.4 non-DX12 client selects Vulkan, not OpenGL;
   HUD composite identical (hotbar 1.001, all-HUD 0.988) and DX12 sky clipped higher (1.000 vs 0.981)
   -> no evidence of DX12 darkening; a full-frame pose-matched A/B remains blocked by the Vulkan
   client quick-play (title screen on relaunch). Environment facts worth propagating: vanilla 26.4 AFK
   throttle (`inactivityFpsLimit:"afk"` -> 30 fps after >1 min idle; long automated legs must set
   "minimized"), and Prism writes forward-slash command lines so javaw PID matching must normalise
   separators.
