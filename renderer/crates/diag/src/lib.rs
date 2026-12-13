//! Diagnostics for the Rust renderer (`redstone-diag`, W1).
//!
//! Native diagnostics never reach Minecraft's `latest.log` when written to stderr; the only
//! observable channel is an append-only file under the diagnostic workspace
//! (`<workspace>\dll-diag.log`, plus `dll-diag-validation.log` for debug-layer runs). This
//! crate is the single implementation of that contract for W2+: file sink, levels, counters,
//! rate limiters, validation recording and the device-lost/DRED line.
//!
//! The frozen C++ oracle is `native/src/dx12_diag_log.{h,cpp}` and the validation/DRED slices
//! of `native/src/dx12_device.cpp`; the porting contract is
//! `renderer/docs/PORTING-MANIFEST-support.md` §1 and the mapping, evidence and acceptance
//! test are in `renderer/docs/DIAG.md`.
//!
//! # Channel rule (read this before adding a log line)
//!
//! * Evidence an operator or harness must see goes through [`evidence`] (unconditional) and
//!   lands in `dll-diag.log`. [`log`]/[`diag!`] are the leveled instrumentation channel.
//! * The debug layer's messages go to [`validation`] and land in `dll-diag-validation.log`;
//!   they must not drown the main log.
//! * Device loss goes through [`dred::DeviceLostReport::report`], which writes immediately and
//!   returns the same line for the JNI error string.
//! * `eprintln!` is not an evidence channel in-game. The sink is.
//!
//! # What W1 proves
//!
//! The crate is dependency-free (`std` only), `#![deny(unsafe_code)]`, and the one platform
//! boundary — resolving the DLL directory — is localized in the private `workspace` module and
//! documented there. All behaviour in this crate is unit-tested without a GPU or a Minecraft
//! client; see `renderer/docs/DIAG.md` §10 for the acceptance commands.
//!
//! ```no_run
//! use redstone_diag::{Level, diag, counter};
//!
//! diag!(Level::Info, "device created adapter={}", "RX 9070 XT");
//! counter!("gpu.device.create.ok").inc();
//! ```

#![deny(unsafe_code)]

mod counters;
pub mod dred;
mod level;
mod rate;
mod sink;
mod text;
pub mod validation;
mod workspace;

#[cfg(test)]
mod test_support;

use std::fmt;
use std::sync::{Mutex, MutexGuard};

pub use counters::{Counter, CounterSnapshot, snapshot};
pub use level::{Level, enabled, level, set_level};
pub use rate::{ChangeLog, RateLimiter, RatePolicy};
pub use sink::FileSink;
pub use workspace::{artifact_path, log_path, validation_log_path, workspace_dir};

/// Take a mutex, recovering from poisoning.
///
/// Diagnostics must not turn a panic in one thread into a permanent loss of the evidence
/// channel: the payload is a log line, not shared mutable state. `std`'s `PoisonError` still
/// carries the value, and the guarded value is only log state, so recovering is safe here and
/// keeps the evidence channel alive after a panic elsewhere.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Append one line at `level` to the main diagnostic log.
///
/// The line is filtered by the process-wide [`level`] threshold and written immediately
/// (flushed) as `[t=…ms] <message>`. If the sink cannot be opened the function is a no-op;
/// the sink reports the failure once on stderr.
pub fn log(level: Level, message: impl AsRef<str>) {
    if !level.is_enabled(self::level()) {
        return;
    }
    sink::write_main_line(message.as_ref());
}

/// [`log`] for formatted messages without building a `String` when the level filters them.
///
/// Normally called through the [`diag!`] macro.
pub fn log_fmt(level: Level, args: fmt::Arguments<'_>) {
    if !level.is_enabled(self::level()) {
        return;
    }
    sink::write_main_line(&fmt::format(args));
}

/// Append an ERROR line.
pub fn err(message: impl AsRef<str>) {
    log(Level::Error, message);
}

/// Append a WARN line.
pub fn warn(message: impl AsRef<str>) {
    log(Level::Warn, message);
}

/// Append an INFO line.
pub fn info(message: impl AsRef<str>) {
    log(Level::Info, message);
}

/// Append a DEBUG line (per-frame instrumentation must use this, never WARN).
pub fn debug(message: impl AsRef<str>) {
    log(Level::Debug, message);
}

/// Append a line unconditionally, bypassing both the level filter and the size cap, then
/// flush.
///
/// This is the device-lost channel: it must survive a TDR even if the ordinary log is capped.
/// Returns `false` only when no sink could be opened or the write failed. Prefer
/// [`dred::DeviceLostReport::report`], which also formats the contract line.
pub fn raw_line(message: impl AsRef<str>) -> bool {
    sink::write_main_forced(message.as_ref())
}

/// Append a normal evidence line unconditionally (level filter bypassed, size cap honoured),
/// then flush. Returns `false` only when no sink could be opened or the write failed.
///
/// This is the Rust equivalent of the C++ `diagLogLine`: the C++ sink had no level filter —
/// `gLogLevel` gated `dbgLog*` (stderr), not the file. Use this for the contract lines the
/// harness greps (`[dx12-fsr]`, `[dx12-hud]`, `[rt-shadow]`, …); use [`log`]/[`diag!`] for
/// instrumentation that may be filtered by `DX12_LOG_VERBOSE`.
pub fn evidence(message: impl AsRef<str>) -> bool {
    sink::write_main_line(message.as_ref())
}

/// Write one `[diag-counters] …` snapshot line at INFO level.
///
/// Returns the line that was considered, so callers can attach it to an error string even
/// when INFO logging is disabled.
pub fn log_snapshot() -> String {
    let line = snapshot().line();
    log(Level::Info, &line);
    line
}

/// Write one formatted line on the main diagnostic channel.
///
/// ```no_run
/// use redstone_diag::{Level, diag};
///
/// diag!(Level::Info, "hud composite ok hud={}x{}", 1280, 720);
/// ```
#[macro_export]
macro_rules! diag {
    ($level:expr, $($arg:tt)*) => {
        $crate::log_fmt($level, ::core::format_args!($($arg)*))
    };
}

/// Return the process-wide counter with this literal name, registering it on first use.
///
/// The name must be a literal so the address can be cached in a `static OnceLock`, which keeps
/// the hot path to one atomic load.
///
/// ```no_run
/// use redstone_diag::counter;
///
/// counter!("rt.shadow.dispatch.ok").inc();
/// ```
#[macro_export]
macro_rules! counter {
    ($name:literal) => {{
        static COUNTER: ::std::sync::OnceLock<&'static $crate::Counter> =
            ::std::sync::OnceLock::new();
        *COUNTER.get_or_init(|| $crate::Counter::named($name))
    }};
}
