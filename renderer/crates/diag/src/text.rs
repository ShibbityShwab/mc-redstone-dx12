//! Small text helpers shared by the diagnostic sinks.
//!
//! The C++ oracle formats each main-log line into a fixed 2048-byte buffer
//! (`native/src/dx12_diag_log.cpp:103-107`) and compresses validation descriptions to 1400
//! bytes (`native/src/dx12_device.cpp:449-456`). Rust strings are UTF-8, so the ports truncate
//! on a code-point boundary instead of in the middle of a UTF-8 sequence.

/// Maximum bytes in one main-log message, excluding the `[t=…ms] ` prefix.
///
/// `char msg[2048]` needs room for the terminating NUL, so the message itself is capped at
/// 2047 bytes, exactly like `std::vsnprintf(msg, sizeof(msg), …)`.
pub(crate) const MAIN_LOG_MESSAGE_BYTES: usize = 2047;

/// Maximum bytes of a validation description (`valOneLine`, `dx12_device.cpp:454`).
pub(crate) const VALIDATION_DESCRIPTION_BYTES: usize = 1400;

/// Truncate `text` to at most `max_bytes` bytes without splitting a UTF-8 code point.
pub(crate) fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Collapse `\r`, `\n` and `\t` to spaces and truncate, matching `valOneLine` in the oracle.
///
/// The debug layer emits single-line descriptions in theory, but device-removal descriptions
/// can contain newlines; a multi-line entry would break every `grep` over the validation log.
pub(crate) fn one_line(text: &str, max_bytes: usize) -> String {
    let mut out: String = text
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect();
    if out.len() > max_bytes {
        let keep = truncate_utf8(&out, max_bytes).len();
        out.truncate(keep);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_short_text_borrowed() {
        let text = "short";
        assert_eq!(truncate_utf8(text, 2047), text);
        assert_eq!(truncate_utf8(text, 5), text);
        assert_eq!(truncate_utf8(text, 4), "shor");
    }

    #[test]
    fn truncate_never_splits_a_utf8_code_point() {
        // Each character is 3 bytes: the cut at 4 bytes would split the second character, so
        // the helper backs up to the 3-byte boundary.
        let text = "日本語";
        assert_eq!(text.len(), 9);
        assert_eq!(truncate_utf8(text, 4), "日");
        assert_eq!(truncate_utf8(text, 3), "日");
        assert_eq!(truncate_utf8(text, 0), "");
        for limit in 0..=text.len() {
            let cut = truncate_utf8(text, limit);
            assert!(cut.len() <= limit);
            assert!(text.starts_with(cut));
        }
    }

    #[test]
    fn one_line_compresses_control_characters_then_truncates() {
        let text = "line one\r\nline\ttwo";
        assert_eq!(one_line(text, 1400), "line one  line two");

        let long = "x".repeat(2000);
        assert_eq!(one_line(&long, 1400).len(), 1400);

        let multibyte = "é".repeat(800); // 1600 bytes, 800 characters
        let cut = one_line(&multibyte, 1400);
        assert!(cut.len() <= 1400);
        assert!(cut.chars().all(|ch| ch == 'é'));
    }
}
