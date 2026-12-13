//! D3D12 debug-layer validation sink (`redstone-diag::validation`).
//!
//! The validation log is deliberately **not** the main log: the debug layer can emit hundreds
//! of messages per second and would drown normal diagnostics. The contract is
//! `native/src/dx12_device.cpp:389-627`:
//!
//! * separate file `<workspace>\dll-diag-validation.log`, append, one line per message;
//! * enabled by `DX12_DEBUG_LAYER=1`; INFO/MESSAGE severity is dropped unless
//!   `DX12_DEBUG_LAYER_INFO=1`;
//! * dedupe by `(severity, message id, description)`, first occurrence printed once, repeats
//!   counted at powers of two and at most once per 10 s;
//! * at most 512 unique messages listed; the rest are counted in `overflow_unique`;
//! * a `[val-totals]` line at most every 5 s (the oracle also tests `since >= 64`, but that
//!   disjunct is subsumed by the 5 s test — see [`TOTALS_MIN_COUNT`]);
//! * a full `[val-inventory]` every 30 s and once at session end;
//! * the last 16 messages are retained for the device-lost report.
//!
//! W1 owns the sink, the dedupe/rate policy and the exact line format. The `ID3D12InfoQueue1`
//! callback that feeds [`record`] is W2's job; this module never calls D3D12.

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::level::Level;
use crate::sink::FileSink;
use crate::text::{self, VALIDATION_DESCRIPTION_BYTES};
use crate::workspace::VALIDATION_LOG_NAME;

/// `DX12_DEBUG_LAYER=1` enables the separate validation sink.
pub const DEBUG_LAYER_ENV: &str = "DX12_DEBUG_LAYER";

/// `DX12_DEBUG_LAYER_INFO=1` also records INFO/MESSAGE severities.
pub const DEBUG_LAYER_INFO_ENV: &str = "DX12_DEBUG_LAYER_INFO";

/// `DX12_DEBUG_GPU_VALIDATION=1` stacks GPU-based validation on top of the debug layer.
///
/// The oracle ignores it without `DX12_DEBUG_LAYER=1` (`dx12_device.cpp:1141-1149`); W2 own
/// the D3D12 calls and the warning line, this module only reports the request.
pub const GPU_VALIDATION_ENV: &str = "DX12_DEBUG_GPU_VALIDATION";

/// Maximum unique `(severity, id, description)` tuples kept in the dedupe table
/// (`kValMaxUnique`, `dx12_device.cpp:410`).
pub const MAX_UNIQUE_MESSAGES: usize = 512;

/// Recent messages retained for the device-lost report (`kValRecentMax`,
/// `dx12_device.cpp:411`).
pub const RECENT_MESSAGES: usize = 16;

/// Repeats are logged at powers of two, or at most once per this interval
/// (`dx12_device.cpp:570-577`).
pub const COUNT_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Totals are logged at most once per this interval (`dx12_device.cpp:587-592`).
pub const TOTALS_MIN_INTERVAL: Duration = Duration::from_secs(5);

/// The oracle's count threshold for totals (`dx12_device.cpp:588`).
///
/// # Oracle fidelity note
///
/// The C++ condition is
/// `(gValSinceTotals >= 64 || elapsed >= 5000) && elapsed >= 5000`. The `>= 64` disjunct is
/// logically redundant — `&& elapsed >= 5000` already gates everything — so the live
/// behaviour is "at most one totals line per 5 s", even after a single message.
/// [`record`] reproduces the exact expression (both constants stay visible in the source and
/// the test pins the behaviour); it does not "fix" the oracle.
pub const TOTALS_MIN_COUNT: u64 = 64;

/// Full inventory period (`dx12_device.cpp:593-595`).
pub const INVENTORY_INTERVAL: Duration = Duration::from_secs(30);

/// A D3D12 message severity (`D3D12_MESSAGE_SEVERITY`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// 0 — corruption; the debug layer can raise an exception.
    Corruption = 0,
    /// 1 — error.
    Error = 1,
    /// 2 — warning.
    Warning = 2,
    /// 3 — info (dropped unless `DX12_DEBUG_LAYER_INFO=1`).
    Info = 3,
    /// 4 — message (dropped unless `DX12_DEBUG_LAYER_INFO=1`).
    Message = 4,
}

impl Severity {
    /// Convert a raw `D3D12_MESSAGE_SEVERITY` value; out-of-range values are ignored, exactly
    /// like `validationRecord` (`dx12_device.cpp:530`).
    pub fn from_raw(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Corruption),
            1 => Some(Self::Error),
            2 => Some(Self::Warning),
            3 => Some(Self::Info),
            4 => Some(Self::Message),
            _ => None,
        }
    }

    /// Short uppercase label used in every validation line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Corruption => "CORRUPTION",
            Self::Error => "ERROR",
            Self::Warning => "WARNING",
            Self::Info => "INFO",
            Self::Message => "MESSAGE",
        }
    }

    /// INFO/MESSAGE are dropped by default (`dx12_device.cpp:397-398,533`).
    fn is_dropped_by_default(self) -> bool {
        matches!(self, Self::Info | Self::Message)
    }
}

#[derive(Debug)]
struct ValEntry {
    severity: Severity,
    id: i32,
    description: String,
    count: u64,
    last_count_log: Instant,
}

#[derive(Debug)]
struct ValidationState {
    entries: Vec<ValEntry>,
    totals: [u64; 5],
    total_messages: u64,
    overflow_unique: u64,
    since_totals: u64,
    last_totals: Instant,
    last_inventory: Instant,
    recent: Vec<String>,
    info_enabled: bool,
    active: bool,
}

/// The validation file sink plus the dedupe/rate state.
///
/// Constructed explicitly (rather than only through the global) so tests and
/// `dx12host` can use a temporary workspace. W2 uses [`begin`] once per device.
pub struct ValidationSink {
    file: FileSink,
    state: Mutex<ValidationState>,
}

impl ValidationSink {
    /// Open `<workspace>\dll-diag-validation.log` in append mode and start a session.
    ///
    /// Mirrors `validationBeginSession` (`dx12_device.cpp:495-526`): resets the counters, writes
    /// the header, then the `[val-session] begin` line. `gpu_validation` and `info_enabled` are
    /// passed in because they are runtime facts (environment request vs. actual ID3D12Device
    /// support).
    pub fn open_at(workspace: &Path, gpu_validation: bool, info_enabled: bool) -> io::Result<Self> {
        let path = workspace.join(VALIDATION_LOG_NAME);
        let header = format!(
            "=== dx12 validation log opened (append) pid={} gpu_validation={} ===",
            std::process::id(),
            u8::from(gpu_validation)
        );
        let file = FileSink::open_append_with_header(path, &header)?;
        let now = Instant::now();
        let session = format!(
            "[val-session] begin pid={} layer=1 gpu_validation={} info={} sink={}",
            std::process::id(),
            u8::from(gpu_validation),
            u8::from(info_enabled),
            file.path().display()
        );
        if !file.write_line(&session) {
            return Err(io::Error::other("validation sink: initial write failed"));
        }
        Ok(Self {
            file,
            state: Mutex::new(ValidationState {
                entries: Vec::new(),
                totals: [0; 5],
                total_messages: 0,
                overflow_unique: 0,
                since_totals: 0,
                last_totals: now,
                last_inventory: now,
                recent: Vec::new(),
                info_enabled,
                active: true,
            }),
        })
    }

    /// Record one debug-layer message at the current instant.
    pub fn record(&self, severity: Severity, id: i32, description: &str) {
        self.record_at(Instant::now(), severity, id, description);
    }

    fn record_at(&self, now: Instant, severity: Severity, id: i32, description: &str) {
        let mut state = crate::lock(&self.state);
        if !state.active {
            return;
        }
        if severity.is_dropped_by_default() && !state.info_enabled {
            return;
        }

        state.totals[severity as usize] += 1;
        state.total_messages += 1;
        state.since_totals += 1;

        let description = text::one_line(description, VALIDATION_DESCRIPTION_BYTES);
        let existing = state.entries.iter().position(|entry| {
            entry.severity == severity && entry.id == id && entry.description == description
        });
        if let Some(index) = existing {
            let entry = &mut state.entries[index];
            entry.count += 1;
            let count = entry.count;
            let due = count.is_power_of_two()
                || now.saturating_duration_since(entry.last_count_log) >= COUNT_LOG_INTERVAL;
            if due {
                entry.last_count_log = now;
                let line = format!(
                    "[val-count] sev={} id={} count={count} desc={}",
                    entry.severity.label(),
                    entry.id,
                    entry.description
                );
                self.file.write_line(&line);
            }
        } else if state.entries.len() >= MAX_UNIQUE_MESSAGES {
            state.overflow_unique += 1;
            if state.overflow_unique == 1 {
                self.file.write_line(&format!(
                    "[val] unique-message cap ({MAX_UNIQUE_MESSAGES}) reached; further unique \
                     messages are counted in overflow_unique, not listed"
                ));
            }
        } else {
            state.entries.push(ValEntry {
                severity,
                id,
                description: description.clone(),
                count: 1,
                last_count_log: now,
            });
            self.file.write_line(&format!(
                "[val] first sev={} id={id} count=1 desc={description}",
                severity.label()
            ));
            // A new unique message refreshes the totals so a timestamped total always exists.
            self.write_totals(&mut state, "new-unique", now);
        }

        // Last messages for the device-lost line; independent of the dedupe table.
        state
            .recent
            .push(format!("{}#{id} {description}", severity.label()));
        if state.recent.len() > RECENT_MESSAGES {
            state.recent.remove(0);
        }

        // At most one severity-total line per 5 s. Keep the oracle's exact boolean: the
        // `since >= 64` branch is redundant, but reproducing it is the contract.
        let elapsed = now.saturating_duration_since(state.last_totals);
        let totals_due = (state.since_totals >= TOTALS_MIN_COUNT || elapsed >= TOTALS_MIN_INTERVAL)
            && elapsed >= TOTALS_MIN_INTERVAL;
        if totals_due {
            state.since_totals = 0;
            self.write_totals(&mut state, "periodic", now);
        }
        if now.saturating_duration_since(state.last_inventory) >= INVENTORY_INTERVAL {
            self.write_inventory(&mut state, "periodic", now);
        }
    }

    fn write_totals(&self, state: &mut ValidationState, why: &str, now: Instant) {
        self.file.write_line(&format!(
            "[val-totals] {why} total={} unique={} corruption={} error={} warning={} info={} \
             overflow_unique={}",
            state.total_messages,
            state.entries.len(),
            state.totals[0],
            state.totals[1],
            state.totals[2],
            state.totals[3],
            state.overflow_unique
        ));
        state.last_totals = now;
    }

    fn write_inventory(&self, state: &mut ValidationState, why: &str, now: Instant) {
        self.file.write_line(&format!(
            "[val-inventory] {why} unique={} total={}",
            state.entries.len(),
            state.total_messages
        ));
        for entry in &state.entries {
            self.file.write_line(&format!(
                "[val] sev={} id={} count={} desc={}",
                entry.severity.label(),
                entry.id,
                entry.count,
                entry.description
            ));
        }
        self.write_totals(state, why, now);
        state.last_inventory = now;
    }

    /// Recent messages joined for the device-lost line (`validationRecentText`).
    pub fn recent_text(&self) -> String {
        crate::lock(&self.state).recent.join(" || ")
    }

    /// End the session: final inventory, then `[val-session] end`
    /// (`dx12_device.cpp:612-627`).
    pub fn end(&self) {
        let mut state = crate::lock(&self.state);
        if !state.active {
            return;
        }
        let now = Instant::now();
        self.write_inventory(&mut state, "final", now);
        self.file.write_line(&format!(
            "[val-session] end pid={} total={} unique={}",
            std::process::id(),
            state.total_messages,
            state.entries.len()
        ));
        state.active = false;
    }
}

// ---------------------------------------------------------------------------
// Process-wide session (what W2 calls from device create/destroy)
// ---------------------------------------------------------------------------

static ACTIVE: Mutex<Option<ValidationSink>> = Mutex::new(None);

/// Whether the environment asks for the D3D12 debug layer.
///
/// The oracle tests `env[0] == '1'` (`dx12_device.cpp:1138-1141`), so any value starting with
/// `1` enables it; the setter scripts always use `1`.
pub fn debug_layer_requested() -> bool {
    env_starts_with_one(DEBUG_LAYER_ENV)
}

/// Alias spelling for "is the validation sink enabled".
pub fn validation_enabled() -> bool {
    debug_layer_requested()
}

/// Whether INFO/MESSAGE severities are requested.
pub fn debug_layer_info_requested() -> bool {
    env_starts_with_one(DEBUG_LAYER_INFO_ENV)
}

/// Whether GPU-based validation was requested (only meaningful with
/// [`debug_layer_requested`]).
pub fn gpu_validation_requested() -> bool {
    env_starts_with_one(GPU_VALIDATION_ENV)
}

fn env_starts_with_one(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.starts_with('1'))
}

/// Start the process-wide validation session if `DX12_DEBUG_LAYER=1`.
///
/// Returns `false` when validation was not requested or the sink could not be opened; the
/// caller (W2) may enable the D3D12 layer anyway, but messages will not be recorded. Calling
/// this twice is a no-op that returns `true` while a session is active.
pub fn begin(gpu_validation: bool) -> bool {
    if !debug_layer_requested() {
        return false;
    }
    let mut active = crate::lock(&ACTIVE);
    if active.is_some() {
        return true;
    }
    let workspace = crate::workspace_dir();
    let info = debug_layer_info_requested();
    match ValidationSink::open_at(&workspace, gpu_validation, info) {
        Ok(sink) => {
            *active = Some(sink);
            true
        }
        Err(error) => {
            drop(active);
            crate::log(
                Level::Warn,
                format!(
                    "[dx12-val] validation sink open FAILED ({}): {error}; layer stays on but \
                     validation messages will NOT be recorded",
                    workspace.join(VALIDATION_LOG_NAME).display()
                ),
            );
            false
        }
    }
}

/// Record one message on the active session. Safe to call from the InfoQueue1 callback and
/// from every thread; a call with no active session is ignored.
pub fn record(severity: Severity, id: i32, description: &str) {
    let mut active = crate::lock(&ACTIVE);
    if let Some(sink) = active.as_mut() {
        sink.record(severity, id, description);
    }
}

/// Raw-severity variant for callers that hold a `D3D12_MESSAGE_SEVERITY` integer.
pub fn record_raw(severity: i32, id: i32, description: &str) {
    if let Some(severity) = Severity::from_raw(severity) {
        record(severity, id, description);
    }
}

/// Recent messages of the active session, or `""` when no session is active.
pub fn recent_text() -> String {
    let active = crate::lock(&ACTIVE);
    active
        .as_ref()
        .map(ValidationSink::recent_text)
        .unwrap_or_default()
}

/// Whether a session is active.
pub fn is_active() -> bool {
    crate::lock(&ACTIVE).is_some()
}

/// End the process-wide session (final inventory + close).
pub fn end() {
    let sink = {
        let mut active = crate::lock(&ACTIVE);
        active.take()
    };
    if let Some(sink) = sink {
        sink.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{EnvGuard, TempDir, env_lock};
    use crate::workspace::{WORKSPACE_ENV, validation_log_path};

    fn read(temp: &TempDir) -> String {
        std::fs::read_to_string(temp.file(VALIDATION_LOG_NAME)).expect("read validation log")
    }

    #[test]
    fn header_and_session_line_match_the_oracle() {
        let temp = TempDir::new("val-header");
        let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
        sink.record_at(Instant::now(), Severity::Error, 42, "boom");
        sink.end();

        let contents = read(&temp);
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(
            lines[0],
            format!(
                "=== dx12 validation log opened (append) pid={} gpu_validation=0 ===",
                std::process::id()
            )
        );
        assert!(lines[1].contains("[val-session] begin pid="));
        assert!(lines[1].contains("layer=1 gpu_validation=0 info=0 sink="));
        assert!(contents.contains("[val] first sev=ERROR id=42 count=1 desc=boom"));
        assert!(contents.contains(
            "[val-totals] new-unique total=1 unique=1 corruption=0 error=1 warning=0 info=0 \
             overflow_unique=0"
        ));
        assert!(contents.contains("[val-inventory] final unique=1 total=1"));
        assert!(contents.contains("[val-session] end pid="));
        // A record after `end` is ignored, like `validationEndSession` in the oracle.
        sink.record_at(Instant::now(), Severity::Error, 43, "after session end");
        assert!(!read(&temp).contains("id=43"));
    }

    #[test]
    fn repeated_messages_log_at_powers_of_two_or_ten_seconds() {
        let temp = TempDir::new("val-counts");
        let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
        let t0 = Instant::now();
        let mut now = t0;
        for _ in 0..5 {
            sink.record_at(now, Severity::Error, 7, "same failure");
            now += Duration::from_secs(1);
        }
        // 2 and 4 are powers of two; 3 and 5 are suppressed.
        assert!(read(&temp).contains("[val-count] sev=ERROR id=7 count=2 desc=same failure"));
        assert!(read(&temp).contains("[val-count] sev=ERROR id=7 count=4 desc=same failure"));
        assert!(!read(&temp).contains("count=3 "));
        assert!(!read(&temp).contains("count=5 "));

        // The next repeat is >10 s after the last logged count (count=4), so it is emitted
        // even though 6 is not a power of two.
        sink.record_at(
            t0 + Duration::from_secs(15),
            Severity::Error,
            7,
            "same failure",
        );
        assert!(read(&temp).contains("[val-count] sev=ERROR id=7 count=6 desc=same failure"));
    }

    #[test]
    fn info_and_message_are_dropped_unless_requested() {
        let temp = TempDir::new("val-info-off");
        {
            let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
            sink.record_at(Instant::now(), Severity::Info, 3, "just information");
            sink.record_at(Instant::now(), Severity::Message, 4, "just a message");
            sink.end();
            let contents = read(&temp);
            assert!(!contents.contains("sev=INFO"));
            assert!(!contents.contains("sev=MESSAGE"));
            assert!(contents.contains("total=0 unique=0"));
            assert!(contents.contains("info=0"));
        }

        let temp = TempDir::new("val-info-on");
        let sink = ValidationSink::open_at(temp.path(), false, true).expect("open");
        sink.record_at(Instant::now(), Severity::Info, 3, "just information");
        assert!(read(&temp).contains("[val] first sev=INFO id=3 count=1"));
    }

    #[test]
    fn unique_message_cap_counts_overflow_without_growing_the_table() {
        let temp = TempDir::new("val-cap");
        let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
        let t0 = Instant::now();
        for index in 0..=MAX_UNIQUE_MESSAGES {
            sink.record_at(
                t0,
                Severity::Error,
                index as i32,
                &format!("message {index}"),
            );
        }
        let contents = read(&temp);
        assert_eq!(
            contents.matches("[val] first ").count(),
            MAX_UNIQUE_MESSAGES
        );
        assert_eq!(
            contents.matches("unique-message cap (512) reached").count(),
            1
        );
        // A duplicate of an existing message still updates its count and does not overflow.
        sink.record_at(t0, Severity::Error, 0, "message 0");
        assert!(read(&temp).contains("id=0 count=2"));
        // The final inventory is the first line that reports the overflow total (the oracle's
        // overflow path does not refresh totals on its own).
        sink.end();
        let contents = read(&temp);
        assert!(contents.contains("overflow_unique=1"));
        assert!(contents.contains("[val-inventory] final"));
    }

    #[test]
    fn periodic_totals_and_inventory_fire_on_their_intervals() {
        let temp = TempDir::new("val-periodic");
        let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
        let t0 = Instant::now();
        sink.record_at(t0, Severity::Warning, 9, "warn");
        sink.record_at(t0 + TOTALS_MIN_INTERVAL, Severity::Warning, 9, "warn");
        let contents = read(&temp);
        assert!(contents.contains("[val-totals] periodic"));
        assert!(!contents.contains("[val-inventory] periodic"));

        sink.record_at(t0 + INVENTORY_INTERVAL, Severity::Warning, 9, "warn");
        let contents = read(&temp);
        assert!(contents.contains("[val-inventory] periodic"));
        // Inventory always ends with the severity totals.
        let inventory_at = contents
            .find("[val-inventory] periodic")
            .expect("inventory");
        assert!(contents[inventory_at..].contains("[val-totals] periodic"));
    }

    #[test]
    fn recent_messages_keep_only_the_last_sixteen() {
        let temp = TempDir::new("val-recent");
        let sink = ValidationSink::open_at(temp.path(), false, false).expect("open");
        let t0 = Instant::now();
        for index in 0..(RECENT_MESSAGES + 1) {
            sink.record_at(
                t0,
                Severity::Error,
                index as i32,
                &format!("recent {index}"),
            );
        }
        let recent = sink.recent_text();
        let entries: Vec<&str> = recent.split(" || ").collect();
        assert_eq!(entries.len(), RECENT_MESSAGES);
        assert!(
            entries[0].starts_with("ERROR#1 "),
            "oldest kept: {}",
            entries[0]
        );
        assert!(entries[RECENT_MESSAGES - 1].starts_with("ERROR#16 "));
        assert!(!recent.contains("ERROR#0 "));
    }

    #[test]
    fn severity_raw_mapping_ignores_out_of_range_values() {
        assert_eq!(Severity::from_raw(0), Some(Severity::Corruption));
        assert_eq!(Severity::from_raw(4), Some(Severity::Message));
        assert_eq!(Severity::from_raw(-1), None);
        assert_eq!(Severity::from_raw(5), None);
        assert_eq!(Severity::Error.label(), "ERROR");
    }

    #[test]
    fn validation_sink_is_gated_by_debug_layer_and_rooted_in_workspace() {
        let _lock = env_lock();
        let temp = TempDir::new("val-env");
        {
            let _layer = EnvGuard::remove(DEBUG_LAYER_ENV);
            assert!(!debug_layer_requested());
            assert!(!validation_enabled());
        }
        {
            let _gpu = EnvGuard::remove(GPU_VALIDATION_ENV);
            assert!(!gpu_validation_requested());
        }

        let _workspace = EnvGuard::set(WORKSPACE_ENV, temp.path());
        let _layer = EnvGuard::set(DEBUG_LAYER_ENV, "1");
        let _info = EnvGuard::remove(DEBUG_LAYER_INFO_ENV);
        assert!(debug_layer_requested());
        assert!(validation_enabled());
        assert!(!debug_layer_info_requested());
        assert_eq!(validation_log_path(), temp.file(VALIDATION_LOG_NAME));

        // The oracle reads `env[0] == '1'`, not `== "1"`.
        let _layer_10 = EnvGuard::set(DEBUG_LAYER_ENV, "10");
        assert!(debug_layer_requested());
    }
}
