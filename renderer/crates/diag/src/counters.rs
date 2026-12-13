//! Named atomic counters (the Rust replacement for the C++ renderer's `gFsrBlitPathSuccesses`
//! style globals).
//!
//! The C++ tree proves mechanisms with hand-named globals: `gFsrBlitPathSuccesses`
//! (`dx12_surface.cpp:1013`), `gFsrPresentAttempts/Successes` (`:1035-1036`),
//! `gHudCompositeOk/Fail` (`:1027-1028`), `gValTotals` (`dx12_device.cpp:424`). W2+ needs the
//! same evidence before the log-line contract exists, so this module keeps a process-wide
//! registry of `AtomicU64` values addressable by name.
//!
//! Counters are created with a `&'static str` name (a literal at the call site), interned so a
//! name has exactly one value, and retained for the process lifetime — the same lifetime the
//! C++ globals had. Increments are `Ordering::Relaxed`; a snapshot is a diagnostic sample, not
//! a synchronisation point.
//!
//! ```ignore
//! use redstone_diag::{counter, CounterSnapshot, snapshot};
//!
//! counter!("fsr.blit.ok").inc();
//! counter!("fsr.blit.bytes").add(4096);
//! let counts: CounterSnapshot = snapshot();
//! assert_eq!(counts.get("fsr.blit.ok"), Some(1));
//! ```

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// A named, process-wide, lock-free counter.
#[derive(Debug)]
pub struct Counter {
    name: &'static str,
    value: AtomicU64,
}

impl Counter {
    /// Return the process-wide counter registered under `name`.
    ///
    /// Repeated calls with the same name return the same counter. The first call leaks one
    /// small allocation: the address must be `'static` because the C++ counters it replaces
    /// were globals, and because [`counter!`](crate::counter) caches the result in a
    /// `OnceLock`.
    pub fn named(name: &'static str) -> &'static Self {
        let mut registry = crate::lock(&REGISTRY);
        if let Some(&existing) = registry.iter().find(|counter| counter.name == name) {
            return existing;
        }
        let counter: &'static Self = Box::leak(Box::new(Self {
            name,
            value: AtomicU64::new(0),
        }));
        registry.push(counter);
        counter
    }

    /// Counter name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Add one and return the new value.
    pub fn inc(&self) -> u64 {
        self.add(1)
    }

    /// Add `value` and return the new value.
    pub fn add(&self, value: u64) -> u64 {
        self.value.fetch_add(value, Ordering::Relaxed) + value
    }

    /// Overwrite the value.
    pub fn set(&self, value: u64) {
        self.value.store(value, Ordering::Relaxed);
    }

    /// Current value.
    pub fn get(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }
}

static REGISTRY: Mutex<Vec<&'static Counter>> = Mutex::new(Vec::new());

/// A point-in-time copy of every registered counter, sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CounterSnapshot {
    entries: Vec<(&'static str, u64)>,
}

impl CounterSnapshot {
    /// Value of one counter, or `None` if it was never registered.
    pub fn get(&self, name: &str) -> Option<u64> {
        self.entries
            .iter()
            .find(|(counter_name, _)| *counter_name == name)
            .map(|(_, value)| *value)
    }

    /// All entries, sorted by name.
    pub fn entries(&self) -> &[(&'static str, u64)] {
        &self.entries
    }

    /// Number of registered counters.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no counter has been registered yet.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// One greppable line: `[diag-counters] name=value name2=value2`.
    ///
    /// `[diag-counters]` is a Rust-only prefix (the C++ renderer printed counters inside
    /// feature lines); it is stable so harness scripts can diff a snapshot.
    pub fn line(&self) -> String {
        let mut line = String::from("[diag-counters]");
        if self.entries.is_empty() {
            line.push_str(" (none)");
            return line;
        }
        for (name, value) in &self.entries {
            line.push(' ');
            line.push_str(name);
            line.push('=');
            line.push_str(&value.to_string());
        }
        line
    }
}

/// Copy every registered counter.
pub fn snapshot() -> CounterSnapshot {
    let registry = crate::lock(&REGISTRY);
    let mut entries: Vec<(&'static str, u64)> = registry
        .iter()
        .map(|counter| (counter.name, counter.get()))
        .collect();
    entries.sort_unstable_by_key(|(name, _)| *name);
    CounterSnapshot { entries }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_are_named_atomic_and_snapshot_visible() {
        let counter = Counter::named("test.counters.alpha");
        assert_eq!(counter.name(), "test.counters.alpha");
        assert_eq!(counter.get(), 0);
        assert_eq!(counter.inc(), 1);
        assert_eq!(counter.add(41), 42);
        // The registry interns by name: two lookups are the same object.
        assert!(std::ptr::eq(counter, Counter::named("test.counters.alpha")));
        counter.set(7);
        assert_eq!(counter.get(), 7);

        let copy = snapshot();
        assert_eq!(copy.get("test.counters.alpha"), Some(7));
        assert_eq!(Counter::named("test.counters.alpha").get(), 7);
        assert!(copy.line().contains("test.counters.alpha=7"));
    }

    #[test]
    fn snapshot_is_sorted_and_names_are_empty_only_before_any_counter() {
        Counter::named("test.counters.zulu").inc();
        Counter::named("test.counters.bravo").add(5);
        let copy = snapshot();
        assert!(!copy.is_empty());
        assert_eq!(copy.entries().len(), copy.len());
        let names: Vec<&str> = copy.entries().iter().map(|(name, _)| *name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        assert_eq!(copy.get("test.counters.missing"), None);
    }
}
