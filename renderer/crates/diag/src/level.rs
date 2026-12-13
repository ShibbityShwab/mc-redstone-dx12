//! Diagnostic levels (0=ERR, 1=WARN, 2=INFO, 3=DEBUG).
//!
//! Contract source: `native/src/dx12_device.cpp:963-964,1027-1029` (default 1, clamp to 0..3)
//! and `native/src/jni_bridge.cpp:43-47` (`DX12_LOG_VERBOSE` sets 3 once at device create).
//!
//! The C++ `setLogLevel` clamps out-of-range values; [`Level::from_u8`] does the same so a
//! faulty Java config cannot fall outside the contract. The global level is an atomic, which is
//! what makes `setLogLevel` safe on the C++ render thread today; the Rust port keeps the same
//! guarantee without a lock.

use std::sync::Once;
use std::sync::atomic::{AtomicU8, Ordering};

/// Environment variable that raises the level to [`Level::Debug`].
pub const VERBOSE_ENV: &str = "DX12_LOG_VERBOSE";

/// A diagnostic level. Numeric values are part of the contract (0..3).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// 0 — an error the operator must see.
    Error = 0,
    /// 1 — the default threshold: errors and warnings.
    Warn = 1,
    /// 2 — milestones (device created, session begin).
    Info = 2,
    /// 3 — per-frame/high-frequency instrumentation; never a WARN.
    Debug = 3,
}

impl Level {
    /// The C++ default level: WARN.
    pub const DEFAULT: Self = Self::Warn;

    /// Clamp a raw numeric level to the contract range (C++ `setLogLevel`,
    /// `dx12_device.cpp:1027-1029`).
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Error,
            1 => Self::Warn,
            2 => Self::Info,
            _ => Self::Debug,
        }
    }

    /// Apply the oracle's `DX12_LOG_VERBOSE` rule.
    ///
    /// `native/src/jni_bridge.cpp:44-45` reads
    /// `verbose && *verbose ? 3 : 1`: **any** non-empty value enables DEBUG. `1` is the
    /// documented spelling, but `DX12_LOG_VERBOSE=0` enables debug in the frozen renderer too;
    /// the port reproduces that instead of silently changing the switch's meaning.
    pub fn from_verbose(value: Option<&str>) -> Self {
        match value {
            Some(text) if !text.is_empty() => Self::Debug,
            _ => Self::DEFAULT,
        }
    }

    /// Read `DX12_LOG_VERBOSE` and apply [`Level::from_verbose`].
    pub fn from_env() -> Self {
        Self::from_verbose(std::env::var(VERBOSE_ENV).ok().as_deref())
    }

    /// Numeric value 0..3.
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Short label used in log lines (`ERR`, `WARN`, `INFO`, `DEBUG`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "ERR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }

    /// Whether a message at `self` is emitted when the configured threshold is `threshold`.
    ///
    /// This is exactly `gLogLevel >= level` in the oracle (a higher threshold is more verbose).
    pub fn is_enabled(self, threshold: Self) -> bool {
        self <= threshold
    }
}

/// Process-wide threshold. Starts at the contract default; the environment is applied exactly
/// once, on the first read, unless a caller sets an explicit value first.
static LEVEL: AtomicU8 = AtomicU8::new(Level::DEFAULT as u8);
static LEVEL_INIT: Once = Once::new();

fn ensure_initialized() {
    LEVEL_INIT.call_once(|| LEVEL.store(Level::from_env() as u8, Ordering::Relaxed));
}

/// Current process-wide threshold.
pub fn level() -> Level {
    ensure_initialized();
    Level::from_u8(LEVEL.load(Ordering::Relaxed))
}

/// Whether a message at `level` currently passes the process-wide threshold.
///
/// Callers use this to skip building an expensive message with `format!` on the hot path.
pub fn enabled(level: Level) -> bool {
    level.is_enabled(self::level())
}

/// Override the process-wide threshold.
///
/// This is the Rust equivalent of `dx12mc::setLogLevel`. The first call also pins the level:
/// a later first [`level`] read will not apply `DX12_LOG_VERBOSE` on top of an explicit value.
pub fn set_level(level: Level) {
    LEVEL_INIT.call_once(|| {});
    LEVEL.store(level.as_u8(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_warn_and_numeric_values_are_the_contract() {
        assert_eq!(Level::Error.as_u8(), 0);
        assert_eq!(Level::Warn.as_u8(), 1);
        assert_eq!(Level::Info.as_u8(), 2);
        assert_eq!(Level::Debug.as_u8(), 3);
        assert_eq!(Level::DEFAULT, Level::Warn);
    }

    #[test]
    fn from_u8_clamps_like_set_log_level() {
        assert_eq!(Level::from_u8(0), Level::Error);
        assert_eq!(Level::from_u8(1), Level::Warn);
        assert_eq!(Level::from_u8(2), Level::Info);
        assert_eq!(Level::from_u8(3), Level::Debug);
        assert_eq!(Level::from_u8(4), Level::Debug);
        assert_eq!(Level::from_u8(255), Level::Debug);
    }

    #[test]
    fn verbose_any_non_empty_value_enables_debug_like_the_oracle() {
        assert_eq!(Level::from_verbose(None), Level::Warn);
        assert_eq!(Level::from_verbose(Some("")), Level::Warn);
        assert_eq!(Level::from_verbose(Some("1")), Level::Debug);
        // The C++ check is `*verbose`, not `== "1"`; reproducing the oracle means "0" also
        // turns DEBUG on. This test documents the surprising case so nobody "fixes" it by
        // accident and diverges from the frozen build.
        assert_eq!(Level::from_verbose(Some("0")), Level::Debug);
    }

    #[test]
    fn filtering_matrix_matches_warn_default() {
        let warn = Level::Warn;
        assert!(Level::Error.is_enabled(warn));
        assert!(Level::Warn.is_enabled(warn));
        assert!(!Level::Info.is_enabled(warn));
        assert!(!Level::Debug.is_enabled(warn));

        let debug = Level::Debug;
        for level in [Level::Error, Level::Warn, Level::Info, Level::Debug] {
            assert!(level.is_enabled(debug));
        }

        let error = Level::Error;
        assert!(Level::Error.is_enabled(error));
        assert!(!Level::Warn.is_enabled(error));
        assert!(!Level::Info.is_enabled(error));
        assert!(!Level::Debug.is_enabled(error));
    }

    #[test]
    fn explicit_set_level_wins_over_a_later_env_read() {
        // The global is not otherwise exercised by tests; this pins the documented override
        // semantics without writing a log file.
        set_level(Level::Info);
        assert_eq!(level(), Level::Info);
        set_level(Level::Warn);
        assert_eq!(level(), Level::Warn);
    }
}
