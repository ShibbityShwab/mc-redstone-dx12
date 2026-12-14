//! Runtime opt-in switches shared by the Rust consumers of the shader crate.
//!
//! `DX12_RT_COMPOSITE` gates the 2026-12-14 RT-composite experiment end to end: the Java
//! composite selects the exact-texel `Load` reads (plus the 1:1 size guard) and the LabPBR
//! foliage flag; the Rust G-buffer writes AMD's normalized material type (`id / 3`); and the
//! Ray Regeneration direct-diffuse prepare/resolve switch to the unmodulated-radiance contract.
//!
//! Default **off**: every consumer keeps the shipped oracle-parity path unchanged. Each consumer
//! reads the variable once from its process environment (the offline client inherits it, like
//! the other `DX12_RT_*` switches).

/// Environment variable that enables the RT-composite opt-in.
pub const RT_COMPOSITE_ENV: &str = "DX12_RT_COMPOSITE";

/// Parse one opt-in switch value: `1` / `on` / `true` / `yes` (ASCII, case-insensitive,
/// trimmed) enables; unset or anything else is off.
#[must_use]
pub fn flag(value: Option<&str>) -> bool {
    value.is_some_and(|text| {
        matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Whether an explicit `DX12_RT_COMPOSITE` value enables the opt-in (tests and callers that
/// already read the variable).
#[must_use]
pub fn rt_composite_from_value(value: Option<&str>) -> bool {
    flag(value)
}

/// Whether `DX12_RT_COMPOSITE` requests the RT-composite opt-in in this process.
#[must_use]
pub fn rt_composite_enabled() -> bool {
    flag(std::env::var(RT_COMPOSITE_ENV).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rt_composite_switch_is_opt_in_and_default_off() {
        assert_eq!(RT_COMPOSITE_ENV, "DX12_RT_COMPOSITE");
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some("2"),
        ] {
            assert!(!rt_composite_from_value(off), "{off:?} must be off");
        }
        for on in ["1", "on", "ON", " true ", "Yes", "TRUE"] {
            assert!(rt_composite_from_value(Some(on)), "{on:?} must be on");
        }
    }
}
