# DIAG.md — native diagnostics contract (W1)

Status: **W1 deliverable**. Implementation: `renderer/crates/diag/src/**` (crate
`redstone-diag`). Contract source: `renderer/docs/PORTING-MANIFEST-support.md` §1 and the frozen
C++ oracle `native/src/dx12_diag_log.{h,cpp}` plus the validation/DRED slices of
`native/src/dx12_device.cpp`. This file is authoritative for how W2+ emits native evidence.

The channel rule is not negotiable: native `fprintf(stderr)` / `eprintln!` never reaches
Minecraft's `latest.log`, so anything an operator or harness must see is written to
`<workspace>\dll-diag.log` (or `dll-diag-validation.log` for the debug layer). A feature whose
only output is stderr has no evidence.

## 0. Scope

W1 (this crate) owns:

* workspace/artifact resolution,
* the append-only main sink and its line format,
* levels (`DX12_LOG_VERBOSE`), named counters, reusable rate limiters,
* the separate validation sink and its dedupe/rate policy,
* the device-lost/DRED single-line format and the immediate-flush channel.

W2 owns the D3D12 wiring: enabling `ID3D12Debug3`, registering `ID3D12InfoQueue1`, arming
`ID3D12DeviceRemovedExtendedDataSettings` **before** `D3D12CreateDevice`, and collecting the
values this crate formats. The library never calls D3D12, FFX, or a GPU; every W1 test runs on
the CPU with no client.

## 1. Contract → implementation map

| Frozen source | Rust item |
|---|---|
| workspace order, `dx12_diag_log.cpp:34-58` | `workspace::workspace_dir` |
| `diagArtifactPath`, `:93-95` | `workspace::artifact_path` (same semantics; Rust name) |
| main header, `:74-85` | `FileSink::open_main` |
| `[t=%9.1fms]` + mutex + `fflush`, `:18-22,102-117` | `FileSink::write_line` (`{:9.1}`) |
| 2048-byte `vsnprintf` message buffer, `:103-110` | `text::MAIN_LOG_MESSAGE_BYTES` (2047) + UTF-8-safe truncation |
| validation header/session, `dx12_device.cpp:389-409,494-526` | `validation::ValidationSink::open_at` |
| dedupe, power-of-two counts, 10 s interval, totals 5 s, inventory 30 s, caps 512/16, `:421-627` | `validation::ValidationSink` + `rate::RateLimiter` |
| INFO/MESSAGE dropped unless `DX12_DEBUG_LAYER_INFO=1`, `:397-398,533` | `ValidationSink`'s `info_enabled` |
| `dbgLog*` levels, `dx12_device.cpp:963-1029`; `DX12_LOG_VERBOSE`, `jni_bridge.cpp:43-47` | `level::{Level, log, set_level, enabled}` |
| counters `gFsrBlitPathSuccesses`, `gHudCompositeOk/Fail`, `gValTotals`, `dx12_surface.cpp:1013,1027-1028,1035-1036`; `dx12_device.cpp:424-433` | `counters::{Counter, snapshot}` + `counter!` |
| emission convention first 3 / every 600 (`dx12_surface.cpp:1455-1462,1697-1705`), every 300 (`:1212-1220`), failures on change (`:1196-1207`) | `rate::{RateLimiter, ChangeLog}` |
| `deviceStatusText` + `DEVICE LOST` line, `dx12_device.cpp:750-836,1977-1981` | `dred::{DredSummary, DeviceLostReport, hr_text}` |

## 2. Workspace and environment

Resolution order (`workspace_dir`):

1. `DX12_WORKSPACE`, when set and non-empty (deploy/bench scripts set it to the repo root);
2. the directory containing `dx12_mc.dll`
   (`GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | UNCHANGED_REFCOUNT)` +
   `GetModuleFileNameW`);
3. the process current working directory.

`std::env::current_exe()` is **never** used: under Minecraft it is the `javaw` directory, not the
DLL's. W1 localizes the two `kernel32` imports in `workspace.rs`'s `win` module
(`#[allow(unsafe_code)]` inside a `#![deny(unsafe_code)]` crate); no `windows-sys` dependency was
added.

| Variable | Effect |
|---|---|
| `DX12_WORKSPACE` | workspace override, non-empty |
| `DX12_LOG_VERBOSE` | any non-empty value sets level 3 (DEBUG). The documented spelling is `1`; the C++ check is "non-empty", so `0` also enables DEBUG — reproduced on purpose |
| `DX12_DEBUG_LAYER` | value starting with `1` enables the validation sink |
| `DX12_DEBUG_LAYER_INFO` | value starting with `1` also records INFO/MESSAGE |
| `DX12_DEBUG_GPU_VALIDATION` | request only; W2 stacks GPU validation and logs the "ignored without the layer" warning |
| `DX12_DIAG_MAX_MB` | **Rust addition**: cap the main log at N MiB (`0`/empty/invalid = no cap). Off by default |

All artifacts live in the same resolved workspace: `dll-diag.log`, `dll-diag-validation.log`, and
anything W2+ creates through `artifact_path(name)`.

## 3. Main log (`dll-diag.log`)

Opened append; the first line is exactly:

```text
=== dx12_mc.dll diag log opened (append) workspace=<resolved workspace> ===
```

Every subsequent line is

```text
[t=%9.1fms] <message>
```

where `t` is monotonic milliseconds since the process's first diagnostic operation (the oracle
initializes `steady_clock` on first use too; `std` exposes no process-start instant). Lines are
truncated to 2047 bytes on a UTF-8 boundary (the oracle's 2048-byte buffer including NUL), the
sink mutex serializes threads, and each line is written and flushed before returning.

Three write paths, chosen by intent:

| Rust | C++ analogue | Level filter | Size cap | Use |
|---|---|---|---|---|
| `log(level, …)` / `diag!(level, …)` | `dbgLog*` policy applied to the file | yes (default WARN) | yes | instrumentation; per-frame lines must be DEBUG |
| `evidence(…)` | `diagLogLine` | no | yes | contract/evidence lines the harness greps |
| `raw_line(…)` / `DeviceLostReport::report` | `diagLogLine` in the TDR path | no | **no** (cap-exempt) | device loss only |

If the sink cannot be opened, the process writes one line to stderr (visible in a console or
`dx12host` run, not in game) and the logging calls become no-ops. That is a last-resort notice,
not an evidence channel.

### Size cap (Rust addition)

The repository already carried a 368 MB `dll-diag.log` (`docs/PRODUCT.md` §8.7). With
`DX12_DIAG_MAX_MB=N` set, the sink writes normal lines until the file reaches N MiB, then writes
one `[diag] log size cap reached (…; DX12_DIAG_MAX_MB); further lines are suppressed until
restart` line and stops writing normal lines. `write_forced` (device loss) remains available so
a TDR is never lost to the cap. Unset = unbounded append, exactly like the oracle.

## 4. Levels

`0=ERR`, `1=WARN`, `2=INFO`, `3=DEBUG`; default **1 (WARN)**; out-of-range values clamp to
`0..=3` (`dx12_device.cpp:963-964,1027-1029`). `Level::from_env()` applies
`DX12_LOG_VERBOSE` once; the threshold is an `AtomicU8`, so `set_level` is safe on any thread and
`enabled(level)` lets hot paths skip building a message. The first read applies the environment
unless `set_level` already pinned a value.

Evidence lines are not level-gated by the C++ sink; use `evidence()` for them. `log`/`diag!` are
for instrumentation whose volume is controlled by `DX12_LOG_VERBOSE`.

## 5. Validation sink (`dll-diag-validation.log`)

Enabled by `DX12_DEBUG_LAYER=1`; W2 calls `validation::begin(gpu_validation)` after the device
is created and `validation::end()` on destroy. The file is separate on purpose — hundreds of
messages per second would drown the main log.

Header and session lines:

```text
=== dx12 validation log opened (append) pid=<pid> gpu_validation=<0|1> ===
[t=      0.0ms] [val-session] begin pid=<pid> layer=1 gpu_validation=<0|1> info=<0|1> sink=<path>
```

Recording rules (`ValidationSink::record`, mirroring `dx12_device.cpp:529-596`):

| Rule | Constant | Oracle |
|---|---|---|
| dedupe key `(severity, id, description)`; first occurrence prints `[val] first …` | — | `:547-566` |
| repeats print at powers of two, or at most once per 10 s | `COUNT_LOG_INTERVAL = 10 s` | `:570-577` |
| at most 512 unique entries; overflow counted, one notice | `MAX_UNIQUE_MESSAGES = 512` | `:410,548-554` |
| last 16 messages retained for the device-lost line | `RECENT_MESSAGES = 16` | `:411,581-585` |
| totals line at most once per 5 s; `since >= 64` is tested but subsumed by the interval | `TOTALS_MIN_COUNT = 64`, `TOTALS_MIN_INTERVAL = 5 s` | `:587-592` |
| full inventory every 30 s and once at session end | `INVENTORY_INTERVAL = 30 s` | `:593-627` |
| INFO/MESSAGE dropped unless requested | `DX12_DEBUG_LAYER_INFO=1` | `:397-398,533` |

Line formats are the oracle's:

```text
[t=…ms] [val] first sev=ERROR id=42 count=1 desc=…
[t=…ms] [val-count] sev=ERROR id=42 count=2 desc=…
[t=…ms] [val-totals] periodic total=… unique=… corruption=… error=… warning=… info=… overflow_unique=…
[t=…ms] [val-inventory] periodic unique=… total=…
[t=…ms] [val] sev=ERROR id=42 count=… desc=…
[t=…ms] [val-session] end pid=… total=… unique=…
```

Descriptions are collapsed to one line (CR/LF/TAB → space) and truncated to 1400 bytes.
`validation::record` is thread-safe and is what the `ID3D12InfoQueue1` sync callback calls;
`record_raw(i32, …)` accepts the raw `D3D12_MESSAGE_SEVERITY` integer and ignores out-of-range
values. Messages recorded without an active session are ignored (the C++ sink behaves the same
before `validationBeginSession`).

### Policy (`renderer/tools/validation/policy.json`)

`renderer/tools/validation/audit_log.py` classifies a sink log deterministically: every session
must be complete, `error`/`corruption` totals must be zero, every warning id must appear in
`allowedWarnings`, and ids in `ignoreIds` (`0`, the live-object report at process exit) are
counted but not gated. The factory's `static.validation_log_policy` check and the GPU tier's
`gpu.probe.*` classification both use it.

| Id | Disposition | Scope |
|---|---|---|
| `820` | documented W2 debt | clear-value mismatch on render-pass clears; perf only |
| `1008` | third-party provider internal | only with `'FFX_RESOURCE'`/`'NRC_Params'` in the description — AMD's signed denoiser/radiance-cache DLLs record two descs for the same internal resource in one barrier batch. Our own resources stay a violation. |

An id in `zeroClassIds` (`527`, `538`, `654`, `921`, `1328`) must never appear at all. `1328`
(`CreateCommittedResource` ignoring a `UNORDERED_ACCESS` initial state) is the class that GPU run
`RUN-20261214-141420-d69ea3` caught in the live NRC path: D3D12 creates every *buffer* in `COMMON`
and ignores a UAV creation state, so a buffer that must be a UAV needs an explicit
`COMMON → UNORDERED_ACCESS` transition before first use.

The GPU probes drive the process-global bridge, whose `OnceLock` never drops; they tear it down
explicitly at the end of the test (`ProbeSession` in `crates/native/src/state.rs`) so every probe
session ends with its inventory and `[val-session] end` line. An incomplete session is therefore
a real signal (a crash or an early exit), not a probe-lane artefact.

## 6. Counters

Named `AtomicU64` values, registered by `'static` literal name, retained for process lifetime
(the C++ counters were globals). Increments are `Relaxed`; a snapshot is a diagnostic sample.

```rust
use redstone_diag::{counter, snapshot};

counter!("gpu.blit.ok").inc();
counter!("gpu.blit.bytes").add(4096);

let counts = snapshot();
assert_eq!(counts.get("gpu.blit.ok"), Some(1));
redstone_diag::info(counts.line()); // "[diag-counters] gpu.blit.bytes=4096 gpu.blit.ok=1"
```

`Counter` also exposes `set`, `get`, `name`. `CounterSnapshot::{get, entries, len, line}`
return a sorted copy; `log_snapshot()` writes the line at INFO and returns it so an error path can
carry the numbers even when INFO is filtered. The `[diag-counters]` prefix is stable and is a
Rust-only addition (the C++ renderer printed counters inside feature lines).

## 7. Rate limiters

`RateLimiter` reproduces the three numeric policies in the manifest; `should_emit_at(now)` is the
testable form, `should_emit()` uses the wall clock.

| Policy | Constructor | Oracle use |
|---|---|---|
| first N, then every M | `first_then_every(3, 600)` / `(3, 300)` | FSR blit `#N` line (`dx12_surface.cpp:1455-1462`), present-path (`:1212-1220`), HUD composite (`:1697-1705`) |
| powers of two or one per interval | `power_of_two_or_interval(10 s)` | validation repeat counts (`dx12_device.cpp:570-577`) |
| at most one per interval | `at_most_every(5 s)` | totals (`:587-592`), inventory (`:593-595`) |

`ChangeLog::changed(msg)` implements "first always, then only on message change"
(`dx12_surface.cpp:1196-1207,1666-1670`).

## 8. Device lost / DRED

One line, built by `dred::DeviceLostReport`:

```text
[dx12-device] DEVICE LOST at <site>: hr=HRESULT 0x887A0005 |
  GetDeviceRemovedReason=HRESULT 0x887A0005 |
  dred[0] cmdlist=<name|unnamed> queue=<name|unnamed> ops=<n> done=<n> nextOp=<OP>(<n>) |
  dred-pagefault=0x<VA> | pf-existing[0] type=<T> name=<name> | pf-freed[0] type=<T> |
  msg[12](<description>) | validation-recent: ERROR#<id> <desc> || …
```

* `hr_text` matches `HRESULT 0x%08X`; `is_device_lost_hr` recognizes
  `DEVICE_REMOVED`/`HUNG`/`RESET` (`0x887A0005/6/7`).
* `DredSummary` caps the line at 12 breadcrumbs and 6 + 6 allocation nodes and adds
  `dredNodes=<total>(shown=<n>)` when truncated.
* `MessageSample` carries the last InfoQueue descriptions (W2 keeps 24); descriptions are
  one-lined and truncated.
* `validation-recent:` is appended from the active validation session automatically;
  `without_validation_recent()` opts out.
* `report()` formats, writes the line with `write_forced` (**immediate, flushed, cap-exempt**) and
  returns the same `String`. W2 must append that returned string to any error crossing JNI —
  the line is only evidence if both the file and the Java-visible error carry it.

W2 wiring (not W1): arm DRED settings before device creation, query
`GetAutoBreadcrumbsOutput`/`GetPageFaultAllocationOutput` after a removal, copy ≤24 InfoQueue
descriptions, call `report()` at the failing site, and increment a counter such as
`counter!("device.lost").inc()`.

## 9. How W2+ uses it

Add the path dependency (no feature flags):

```toml
[dependencies]
redstone-diag = { path = "../diag" }
```

Typical usage:

```rust
use redstone_diag::{Level, diag, evidence, counter};

// Evidence the harness greps — unconditional, one line, flushed.
evidence(format!(
    "[dx12-hud] composite ok hud={w}x{h} backbuf={bw}x{bh} world=fsr4 blend=premult-alpha"
));
counter!("hud.composite.ok").inc();

// High-frequency instrumentation — DEBUG, only when DX12_LOG_VERBOSE is set.
diag!(Level::Debug, "[dx12-gpu] flushPendingDeletes count={count} gpuDone={fence}");
counter!("gpu.pending.flush").add(count as u64);

// Validation (device lifetime).
let validation_on = redstone_diag::validation::begin(gpu_validation_runtime);
// ... InfoQueue1 callback: redstone_diag::validation::record_raw(severity, id, desc);
redstone_diag::validation::end();

// Device loss.
let line = redstone_diag::dred::DeviceLostReport::new("mapBuffer", hr)
    .with_removed_reason(reason)
    .with_dred(&dred)
    .with_messages(&messages)
    .report();
```

Rules:

1. Do not open a second `dll-diag.log` sink or write diagnostics to stderr for evidence.
2. Keep the prefixes `[dx12-fsr]`, `[dx12-hud]`, `[rt-shadow]`, `[dx12-val]`, `[dx12-device]`
   and the number formats named in `PORTING-MANIFEST-support.md` §6; the harness greps them.
3. Per-frame lines are DEBUG (`diag!`), not WARN.
4. A fallible call must log + counter + return honestly; no silently discarded `HRESULT`/`bool`.
5. Device loss goes through `DeviceLostReport::report` and its returned string is appended to the
   JNI error.

## 10. W1 acceptance test

No Minecraft/GPU needed. From `renderer/`:

```powershell
cargo fmt --all -- --check
cargo test -p redstone-diag
cargo clippy -p redstone-diag --all-targets -- -D warnings
cargo check --workspace --manifest-path Cargo.toml
```

Expected W1 result: **36 unit tests + 3 doctests pass, 0 failures**, clippy clean, workspace check
clean. (Three doc examples are `ignore`d by design: they sketch APIs and must not open the real
sink during `cargo test`.)

The six required behaviours and the tests that prove them:

| Requirement | Test(s) |
|---|---|
| temp-dir env override + module fallback | `workspace::tests::dx12_workspace_override_wins_and_artifacts_resolve_beside_it`, `empty_workspace_value_is_ignored_like_the_oracle`, `module_directory_fallback_resolves_a_real_directory` |
| append across two opens | `sink::tests::append_across_two_opens_preserves_order_and_prefixes`, `main_header_matches_the_cxx_oracle` |
| level filtering | `level::tests::filtering_matrix_matches_warn_default`, `from_u8_clamps_like_set_log_level`, `verbose_any_non_empty_value_enables_debug_like_the_oracle`, `explicit_set_level_wins_over_a_later_env_read` |
| rate limiter | `rate::tests::first_three_then_every_six_hundred`, `first_three_then_every_three_hundred_matches_present_path`, `zero_every_keeps_only_the_first_occurrences`, `validation_counts_are_powers_of_two_plus_one_per_ten_seconds`, `at_most_every_emits_first_then_waits_for_the_interval`, `change_log_logs_first_and_only_on_change` |
| validation path | `validation::tests::validation_sink_is_gated_by_debug_layer_and_rooted_in_workspace`, `header_and_session_line_match_the_oracle`, `repeated_messages_log_at_powers_of_two_or_ten_seconds`, `info_and_message_are_dropped_unless_requested`, `unique_message_cap_counts_overflow_without_growing_the_table`, `periodic_totals_and_inventory_fire_on_their_intervals` |
| counter snapshot | `counters::tests::counters_are_named_atomic_and_snapshot_visible`, `snapshot_is_sorted_and_names_are_empty_only_before_any_counter` |

Additional coverage: message truncation (`sink::tests::long_messages_are_truncated_to_the_2048_byte_oracle_buffer`,
`text::tests::*`), size cap + forced line (`sink::tests::cap_suppresses_lines_once_and_forced_lines_survive_it`),
DRED format (`dred::tests::*`), recent-message retention
(`validation::tests::recent_messages_keep_only_the_last_sixteen`).

Test artifacts are created under `renderer/target/diag-tests/` (gitignored) rather than the OS
temp directory: the DSH Windows file sandbox denies writes to `%TEMP%` for spawned test binaries
while `target/` is writable. This is a test-infrastructure detail only; the library itself never
hard-codes the test root.

Manual artifact check (optional, CPU only):

```powershell
$env:DX12_WORKSPACE = "$PWD\target\diag-manual"
New-Item -ItemType Directory -Force $env:DX12_WORKSPACE | Out-Null
cargo run -q -p dx12host
# prints the resolved log path (the scaffold itself does not open the sink); the header/append/
# prefix contract is covered by the unit tests above.
```

## 11. Deviations / contract points not proven by W1

| Item | Status |
|---|---|
| DLL-directory fallback inside `javaw.exe` | Implemented with the oracle's exact Win32 calls and `MAX_PATH` truncation rule, but not exercised in a real client (W1 has no deploy). The unit test binary's module is the test exe, not `dx12_mc.dll`; the integration proof belongs to the W2 client run |
| InfoQueue/DRED data collection | W1 formats typed inputs; the COM queries and the `ID3D12InfoQueue1` callback are W2 (no D3D12 in this crate) |
| `report()` end-to-end | `format()` and the cap-exempt forced write are tested separately; the composition writes the process-global sink and is deliberately not unit-tested to avoid creating `dll-diag.log` in the crate directory |
| Timestamp origin | Monotonic from the first diagnostic operation, not OS process start (`std` has no process-start `Instant`; the C++ `steady_clock` origin is also first-use) |
| `DX12_DIAG_MAX_MB` | New in Rust, opt-in, off by default; not an oracle behaviour |
| Totals `since >= 64` | Reproduced literally even though the clause is subsumed by the 5 s interval (see `validation::TOTALS_MIN_COUNT`) |
| `DX12_LOG_VERBOSE=0` | Enables DEBUG, reproducing the oracle's non-empty-value check |
| `DX12_WORKSPACE` caching | Read per call (the oracle resolves once); same value in practice, and it is what makes the override testable |
| `dbgLog*` stderr + `DX12_NATIVE_LOG_FILE` mirror | Not part of this crate: the W1 row is `dx12_diag_log.{h,cpp}` (the file sink). W2 owns the `dx12_device` `dbgLog*` wrapper; the file sink remains the only in-game evidence channel |

## 12. Dependencies and `unsafe`

`redstone-diag` has **no dependencies** (std only) and no dev-dependencies. `Cargo.toml` and
`Cargo.lock` are unchanged. The crate is `#![deny(unsafe_code)]`; the single production-code
exception is the documented `win` module in `workspace.rs` (`#[allow(unsafe_code)]`) containing
the two `kernel32` declarations. The rest — sinks, counters, validation, DRED formatting — is
safe Rust; the only other `unsafe` is the serialized `std::env::set_var` in the `#[cfg(test)]`
helper.
