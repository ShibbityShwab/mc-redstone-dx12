# FRAME GENERATION — 26.4 cold-start freeze: root cause and fix

**Stream:** S4 (framegen) · **Branch:** `s4-framegen` (from `main` @ `63b62d8`) · **Date:** 2026-12-09 evening
**Status:** root-caused and fixed on the branch. The shipped profile does **not** change (see below).

> **Shipping status: `amd_fg=0` remains the default by owner decision.** This document records that
> the 26.4 cold-start freeze — the reason the feature stays off — is no longer a blocker, and gives
> the evidence a shipping decision needs. It does not flip anything: the shipped profile is
> `render_scale=67 hud_native=1 rt_shadows=1 rt_samples=4 rt_sun_angle=0.267 rt_denoise=0
> rt_hand_denoise=1 amd_fg=0 rt_nrc=0 dx12_bench=0`, restored and re-verified after the FG run.

---

## 1. Symptom (as recorded in `docs/STATUS-26.4-d3d12.md` §5)

`amd_fg=1` + `hud_native=1` on 26.4: FI swapchain, FG context, configure #1..#3, prepare and the
interpolation dispatch all succeed, then the process freezes on the first **generated** frame's
present — no crash report, no device-removal, no TDR:

```
[dx12-fg] configure #3 interp=1 -> OK
[dx12-fg] presentCallback #2 frameID=2 gen=1 cmd=...
            <-- log stops here, process frozen
```

Our callback has no `deviceWaitIdle`/fence wait, and 26.3 verified 2.00x with the same callback
design (`docs/AMD-FG-INTEGRATION.md`), so the freeze was either a diagnostic call in the callback or
an FFX/driver deadlock.

## 2. Client-free reproducer

The repo's standalone FG probe (`native/tools/fg_probe_host/main.cpp` →
`dx12AmdFgProbeStandalone(5)`) exercises the **same** code path without a JVM, Minecraft or a client
window: FFX creates the FrameInterpolationSwapchain (`ForHwnd`), the FG context is created, and 180
frames of `amdFgPrepare` + `Present` run with `presentCallback` registered. It was built during the
26.3 work; the binary and the 26.3-era DLL are still on this machine at
`<workspace>\dx12native\build-native\fg_host\` together with the signed
`amd_fidelityfx_framegeneration_dx12.dll` 4.0.2.4555 (same DLL the game loads).

```powershell
# probe directory = fg_probe_host.exe + dx12_mc.dll (the build under test)
#                 + amd_fidelityfx_framegeneration_dx12.dll
$env:DX12_WORKSPACE = $probeDir        # dll-diag.log lands here
.\fg_probe_host.exe 5                  # strategy 5 = FFX-created FI swapchain + presentCallback
```

| build under test | result |
|---|---|
| 26.4 `main` @ `63b62d8` (diagnostic GetBuffer probe present) | **FREEZE** on `presentCallback #1 gen=1` (first generated frame), present thread spins at 100 % CPU |
| 26.4 branch `s4-framegen` (probe removed) | **PASS** 3/3 runs — see §5.1 |
| 26.3-era `dx12_mc.dll` (12/8 control) | **PASS** — `rendered=180 generated=180 presented=360`, 120.9 present-calls/s |

So the freeze reproduces without the game, on the same GPU/driver/FFX DLL, and is not caused by the
Java side or the game's present scheduling. (The 26.3-era DLL is a control only: that snapshot used
the `ui` HUD route instead of the callback route. The primary before/after is the same 26.4 code
base with and without the diagnostic probe, §5.1.)

## 3. Root cause

Instrumentation (commit `beaaa45`) logs a marker before/after every callback step for the first 8
callbacks. On the frozen build the last line written to `dll-diag.log` was:

```
[t=    258.7ms] [dx12-fg] DIAG cb#1 gen=1 tid=13020: GetBuffer(0) BEGIN
```

`logLiveSwapchainIndex()` — pure diagnostic code that reports which FI-swapchain buffer index the
callback's `outputSwapChainBuffer` is — calls

```cpp
gWrappedSc->GetBuffer(i, IID_PPV_ARGS(&bb));   // i = 0..3
```

from **inside FFX's own present callback**. On a generated frame that call never returns: the FI
swapchain's `GetBuffer` spins on swapchain state that the present path itself holds, i.e. the
callback thread re-enters the swapchain object that is currently executing it. The process stays
alive with the present thread at 100 % CPU, the GPU is idle and Windows logs no TDR — exactly the
"frozen, no crash, no device-removal" symptom.

Frozen-process evidence (`Get-Process` while frozen, then killed):

```
pid 16072 fg_probe_host  cpu=83.95s  threads=12
  tid=13028 state=Running  cpu=00:01:14.5      <- the FFX present-callback thread, spinning
GPU Engine counters: no entry for the probe process (GPU idle)
System log: no Display 4101/4102 / driver TDR event (only unrelated Auto-HDR 4125 info events)
```

### Why it only froze on the **generated** frame

* callback #1 in the game is the *rendered* frame (`gen=0`) — `GetBuffer` happens to return, the
  callback route arms, the log continues;
* callback #2 is the first *generated* frame (`gen=1`) — `GetBuffer` spins forever.
The standalone probe presents a generated frame first, so it froze on its very first callback, which
made the reproducer deterministic.

### Why 26.3 passed and 26.4 "froze with the same design"

This was **not a 26.4 driver/FFX regression**. The FFX runtime and driver are identical on both sides
(`amd_fidelityfx_framegeneration_dx12.dll` 4.0.2.4555, Adrenalin 26.11.2 — see
`docs/AMD-FG-INTEGRATION.md`), and the callback design is unchanged. The difference is the
`logLiveSwapchainIndex()` diagnostic: it was added **after** the 26.3 verification. Evidence:

* none of the 26.3 verification logs in `docs/AMD-FG-INTEGRATION.md` contains its log line
  (`presentCallback: output buffer … == swapchain buffer index …`), although the function prints it
  for every distinct output buffer it sees (it can print up to 4 per session and never printed);
* the 26.4 port's initial commit (`0624d56`) contains the function.

If the 26.3 verified build had executed that probe on a generated frame it would have frozen there
too — the callback is otherwise identical and the FFX DLL is the same. The 26.4 delta was therefore
our own diagnostic reintroducing a swapchain re-entry **inside** the present callback, not a change
in the driver's behaviour. That distinction matters for the backlog item: FG was never broken on
26.4; the cold-start hang was self-inflicted by post-verification diagnostic code.

## 4. Fix (commit `384c5ba`)

Remove the diagnostic `GetBuffer` probe from `presentCallback`. Nothing else in the callback touches
the swapchain or the FG context; the copy target, HUD draw and state restore use only the resources
and command list FFX hands the callback.

**Rule (encoded as a comment in `amd_fg.cpp`): never re-enter the swapchain (or the FG context)
between present-callback entry and return.** Diagnostic code that wants buffer identity must take it
outside the callback (e.g. from the game queue before present).

Left in place: the granular `DIAG` markers for the first 8 callbacks (`beaaa45`). They are inert
when `amd_fg=0` (no callback runs at all), they are what proved this mechanism, and they turn any
future present-callback freeze into a one-line diagnosis instead of "the log stops here".

## 5. Verification

### 5.1 Before/after contract, standalone probe

Same probe, same AMD DLL, same machine; only `amd_fg.cpp` differs (`beaaa45` = before,
`384c5ba` = after). This is the contract a future regression must fail:

| build | run | result |
|---|---|---|
| before (diagnostic probe present) | 1 | **FREEZE** — last line `DIAG cb#1 gen=1 tid=…: GetBuffer(0) BEGIN`; present thread 100 % CPU, GPU idle, no TDR |
| before (instrumentation, no probe removal) | — | log stops right after the callback entry line, exactly as `STATUS-26.4` §5 recorded |
| after (fix) | 1 | PASS — `rendered=180 generated=180 presented=360`, 120.9 present-calls/s, `prepareFail=0` |
| after (fix) | 2 | PASS — `rendered=180 generated=180 presented=360`, 121.2 present-calls/s, `prepareFail=0` |
| after (fix) | 3 | PASS — `rendered=180 generated=180 presented=360`, 121.1 present-calls/s, `prepareFail=0` |

Each fixed-build run also reports `presentCallback stats: calls=300 rendered=150 generated=150
copies=300 fails=0` and the `DIAG` lines show `cb#1..8` completing (barriers+copy, state restore,
return) on the FFX present thread. Presented/rendered = 360/180 = **2.00x**. (The probe has no HUD
shadow copies, so `hudDraws=0` there by construction; HUD-on-generated-frame evidence is the
in-game section.)

### 5.2 In-game verification — 26.4 client, `amd_fg=1`, `hud_native=1`

*(filled in by the client run — in-world stats lines, callback counters, HUD captures, no
freeze/TDR, then the shipped-profile no-regression block.)*

## 6. Files changed

* `native/src/amd_fg.cpp` — instrumentation (`beaaa45`) + the fix (`384c5ba`).
* `docs/FRAMEGEN-26.4-COLDSTART-FIX.md` — this document.

## 7. Fallback: clean-stop material (if this ever regresses)

If a future build freezes again inside the FFX present callback, this is the proven way to localize
it without guessing:

1. Run the standalone probe (§2). If it freezes, no client is needed to debug; if it passes, the
   freeze is in the game-specific callback content (HUD shadow ring / RTV / draw path) and the same
   `DIAG` markers name the step.
2. Freeze signature to expect for a callback re-entry: process alive, present thread 100 % CPU
   (`Get-Process | Select Threads`: one `Running` thread, CPU growing), GPU engine counters ~0, no
   Display/TDR event, `dll-diag.log` last line = `DIAG cb#N gen=…: <step> BEGIN` with no matching
   return line.
3. Exact failure point of the 26.4 regression, for the record: `amd_fg.cpp` `presentCallback`,
   first generated frame, `gWrappedSc->GetBuffer(0)` inside `logLiveSwapchainIndex()`; no crash
   report, no device removal; killed after 60-80 s at ~84 s CPU.
4. Do not retry blindly: keep `dll-diag.log`, capture thread states, then fix the re-entry (the rule
   in §4) rather than the FFX call.
