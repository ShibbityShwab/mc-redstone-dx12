# TRIAGE 2026-12-12 — post-bench `DEVICE_HUNG` (0x887A0006) is not currently reproducible

**Cases:** CASE-0008 (P1, this triage), related CASE-0003 (`DEVICE_REMOVED`, P1).
**Owner:** lead. **Machine:** AMD Radeon RX 9070 XT, factory instance `DX12-26.4-factory`,
DLL `732e1702390883ed`, shipped all-on profile.

## Symptom (as filed)

After the all-on bench smoke row completed, the client logged a device loss while idling/restoring:

```
[t=  22767.5ms] [dx12-device] DEVICE LOST at mapBuffer:
    hr=HRESULT 0x887A0005 | GetDeviceRemovedReason=HRESULT 0x887A0006
```

Four consecutive client runs in the 16:29–16:54 window lost the device (call sites
`dx12MapBuffer` and `dx12CreateBuffer`), each shortly after `[bench-v2] DONE`, and the signal
looked correlated with `finishAll` (34-key `restoring config snapshot` → teleport back →
`save-all` → DONE). Crash reports: 16:36:52 and 16:45:17.

## What was tested (2026-12-12 17:28–17:44, same build and instance)

| Probe | Scenario profile | Restore active? | Rows | Post-DONE observation | DEVICE LOST |
|---|---|---|---|---|---|
| A | `{}` (no overrides) | no | 6/6 (80/78/78/81/77/80 fps) | ~300 s in-world | **0** |
| B2 | `smoke` (`rt_hand_denoise=1`) | yes, 34 keys | 1/1 (88.6 fps) | >300 s in-world (keep-client) | **0** |
| B3 | `smoke` | yes, 34 keys | 1/1 (64.1 fps) | normal PID-scoped stop | **0** |
| cycles 1–3 | `smoke`, back-to-back | yes | 1/1 each | normal stop each | **0** |

No `ReportedException`, no `GetDeviceRemovedReason`, no new crash reports in any of the six clean
sessions. The full `restoring config snapshot (34 keys)` line appears in B2/B3, so the restore path
ran and did not hang.

## Conclusions

1. **The hang is not deterministic and not currently reproducible.** 4/4 failing runs in a 15-minute
   window vs 6/6 clean runs after an idle gap, same DLL, same profile, same instance, same scenario.
2. **The bench-teardown/restore hypothesis is not supported.** Restore-active runs (B2/B3) stayed
   clean for minutes; the restore-inactive control (A) was also clean. The earlier correlation was
   likely coincidence with an environment/transient condition (driver/GPU state, launch history).
3. CASE-0008 stays **open** with its `runtime.device_removed` acceptance. CASE-0003 stays open.
   This is a triaged clean negative, not a fix and not a dismissal.

## Real bug found by the probes (fixed)

The probe launcher reported `client did not reach DX12 RUNNING within 300 s` while the client was
healthy and bench rows were being written. `waitDiag` showed `read=0` on every poll even though
`latest.log` grew — the readiness poll both (a) had too narrow a marker set and (b) read the file in
a way that hits a sharing violation while the Java log handler holds it.

Fixed on `factory-phase2-integration`:

- `112308e` — accept `configureSurface`, `COMPILE OK`, `[dx12-java]`, `[dx12-fsr]`, `[rt-shadow] ok`;
  rotation signal = size changed **or** mtime newer; dedicated 120 s readiness budget; bounded
  `waitDiag` (size/mtime/read length) in the launch result.
- `b1d0d73` — read `latest.log` through a `FileShare.ReadWrite` FileStream and record the exception
  text when even that fails.

Evidence bundle (attached to CASE-0008): probe summary JSON, six bench JSONLs, trimmed
`dll-diag` slices for B2/B3+cycles.

## Recurrence plan (what would settle CASE-0003/0008)

- The factory run report must keep reporting `guard.device_hung`/device-loss evidence per run; any
  new loss should be captured immediately (dll-diag slice, latest.log, crash report, time since
  boot and launch count) **before** re-provisioning the instance.
- If it recurs, bisect the trigger: fresh boot vs Nth launch, `-NoBuild` vs deploy, keep-client vs
  normal stop, restore-active vs profile `{}`. DRED breadcrumbs did not surface on the previous
  0x887A0006 paths; try again when it recurs.
- Do **not** re-seed the factory world from the user's harness copy: measured earlier to cause an
  early startup hang (`GlobalSettingsUniform.update` → `dx12MapBuffer`).
