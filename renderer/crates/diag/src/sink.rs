//! File sink: append-only diagnostic lines under the workspace root.
//!
//! Contract (`native/src/dx12_diag_log.cpp:74-117`):
//!
//! * `<workspace>\dll-diag.log` opened with `"a"` (append), one header line
//!   `=== dx12_mc.dll diag log opened (append) workspace=… ===`;
//! * every message rendered as `[t=%9.1fms] <message>\n` and flushed immediately (`fflush`),
//!   because a hung render thread must leave the last line on disk;
//! * one mutex per sink, so lines from the render thread, a worker and the JNI boundary do not
//!   interleave.
//!
//! Two things are Rust additions, both documented in `renderer/docs/DIAG.md`:
//!
//! * the timestamp is `std::time::Instant` based (monotonic) instead of `steady_clock`, with
//!   the same `%9.1f` layout;
//! * an **opt-in** size cap (`DX12_DIAG_MAX_MB`) because the repository already carries a
//!   368 MB `dll-diag.log` (`docs/PRODUCT.md` §8.7). With the variable unset the sink behaves
//!   exactly like the oracle: unbounded append. When the cap trips, the sink writes one
//!   explanation line and suppresses further normal lines; the device-lost channel
//!   ([`FileSink::write_forced`]) is deliberately exempt.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::text::{self, MAIN_LOG_MESSAGE_BYTES};
use crate::workspace::MAIN_LOG_NAME;

/// Environment variable that caps the main log in MiB. Unset, empty or `0` means "no cap".
///
/// This variable is new in the Rust port; it does not exist in the frozen C++ renderer.
pub const MAX_LOG_MB_ENV: &str = "DX12_DIAG_MAX_MB";

static START: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since the first diagnostic operation in this process.
///
/// The oracle initializes its `steady_clock` origin lazily on the first `diagNowMs()` call
/// (`dx12_diag_log.cpp:18-22`), so the first line is `t=0.0` there as well. `std` exposes no
/// process-start instant, and an `Instant` captured at crate initialisation would be just as
/// arbitrary.
pub fn elapsed_ms() -> f64 {
    let start = *START.get_or_init(Instant::now);
    start.elapsed().as_secs_f64() * 1000.0
}

struct SinkState {
    file: Option<File>,
    bytes: u64,
    cap_reported: bool,
}

/// An append-only diagnostic file with the oracle's line format.
///
/// A `FileSink` is `Send + Sync`; every write takes the sink's mutex and flushes before
/// returning. Drop closes the file.
pub struct FileSink {
    path: PathBuf,
    cap_bytes: Option<u64>,
    state: Mutex<SinkState>,
}

impl FileSink {
    /// Open `<workspace>\dll-diag.log` in append mode and write the oracle header.
    ///
    /// The header embeds the resolved workspace so an operator can tell which directory the
    /// lines below belong to (`dx12_diag_log.cpp:74-85`).
    pub fn open_main(workspace: &Path) -> io::Result<Self> {
        let path = workspace.join(MAIN_LOG_NAME);
        let header = format!(
            "=== dx12_mc.dll diag log opened (append) workspace={} ===",
            workspace.display()
        );
        Self::open_with(path, Some(&header), cap_bytes_from_env())
    }

    /// Open an arbitrary artifact in append mode, without a header.
    ///
    /// Used by W2+ for additional artifacts rooted in the same workspace (the C++ side also
    /// used `diagArtifactPath` for PGM dumps and smoke output).
    pub fn open_append(path: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open_with(path.into(), None, None)
    }

    pub(crate) fn open_append_with_header(path: PathBuf, header: &str) -> io::Result<Self> {
        Self::open_with(path, Some(header), None)
    }

    fn open_with(path: PathBuf, header: Option<&str>, cap_bytes: Option<u64>) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let mut bytes = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        let mut state = SinkState {
            file: Some(file),
            bytes: 0,
            cap_reported: false,
        };
        if let Some(header) = header {
            let data = format!("{header}\n");
            if let Some(file) = state.file.as_mut() {
                file.write_all(data.as_bytes())?;
                file.flush()?;
                bytes += data.len() as u64;
            }
        }
        state.bytes = bytes;
        Ok(Self {
            path,
            cap_bytes,
            state: Mutex::new(state),
        })
    }

    /// Append one timestamped line, honouring the size cap. Returns `false` when nothing was
    /// written (sink closed, I/O error, or cap reached).
    pub fn write_line(&self, message: &str) -> bool {
        let message = text::truncate_utf8(message, MAIN_LOG_MESSAGE_BYTES);
        let mut state = crate::lock(&self.state);
        if state.file.is_none() {
            return false;
        }
        if let Some(cap) = self.cap_bytes {
            if state.bytes >= cap {
                if !state.cap_reported {
                    state.cap_reported = true;
                    write_locked(
                        &mut state,
                        &format!(
                            "[diag] log size cap reached ({cap} bytes; {MAX_LOG_MB_ENV}); further \
                             lines are suppressed until restart"
                        ),
                    );
                }
                return false;
            }
        }
        write_locked(&mut state, message)
    }

    /// Append one timestamped line **ignoring the size cap**, then flush.
    ///
    /// This is the channel for a single-line device-lost report: it must survive a TDR even if
    /// the ordinary log has already hit its cap. It is still mutex-serialized and truncated to
    /// the 2047-byte oracle limit.
    pub fn write_forced(&self, message: &str) -> bool {
        let message = text::truncate_utf8(message, MAIN_LOG_MESSAGE_BYTES);
        let mut state = crate::lock(&self.state);
        write_locked(&mut state, message)
    }

    /// File this sink appends to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes written so far, including an existing file's size and the header.
    pub fn bytes_written(&self) -> u64 {
        crate::lock(&self.state).bytes
    }
}

fn write_locked(state: &mut SinkState, message: &str) -> bool {
    let Some(file) = state.file.as_mut() else {
        return false;
    };
    let line = format!("[t={:9.1}ms] {message}\n", elapsed_ms());
    if file
        .write_all(line.as_bytes())
        .and_then(|()| file.flush())
        .is_err()
    {
        return false;
    }
    state.bytes += line.len() as u64;
    true
}

fn cap_bytes_from_env() -> Option<u64> {
    cap_bytes_from_value(std::env::var(MAX_LOG_MB_ENV).ok().as_deref())
}

fn cap_bytes_from_value(value: Option<&str>) -> Option<u64> {
    let megabytes: u64 = value?.trim().parse().ok()?;
    if megabytes == 0 {
        return None;
    }
    megabytes.checked_mul(1024 * 1024)
}

/// The process-wide main sink, opened on first use.
static MAIN: OnceLock<Option<FileSink>> = OnceLock::new();

fn main_sink() -> Option<&'static FileSink> {
    MAIN.get_or_init(|| match FileSink::open_main(&crate::workspace_dir()) {
        Ok(sink) => Some(sink),
        Err(error) => {
            // The oracle silently does nothing when `fopen` fails; that is exactly the
            // "feature ran but there is no evidence" failure this port is trying to kill.
            // stderr does not reach latest.log, but it reaches a console/dx12host run.
            eprintln!(
                "[redstone-diag] cannot open {}: {error}; native file diagnostics are unavailable",
                crate::log_path().display()
            );
            None
        }
    })
    .as_ref()
}

pub(crate) fn write_main_line(message: &str) -> bool {
    main_sink().is_some_and(|sink| sink.write_line(message))
}

pub(crate) fn write_main_forced(message: &str) -> bool {
    main_sink().is_some_and(|sink| sink.write_forced(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn timestamp_ms(line: &str) -> f64 {
        let rest = line
            .strip_prefix("[t=")
            .unwrap_or_else(|| panic!("line has no timestamp prefix: {line}"));
        let end = rest.find("ms]").expect("line has no 'ms]' marker");
        rest[..end]
            .trim()
            .parse()
            .expect("timestamp is not a number")
    }

    #[test]
    fn main_header_matches_the_cxx_oracle() {
        let temp = TempDir::new("sink-header");
        {
            let sink = FileSink::open_main(temp.path()).expect("open main sink");
            assert_eq!(sink.path(), temp.file(MAIN_LOG_NAME));
            assert!(sink.write_line("hello"));
        }
        let contents = std::fs::read_to_string(temp.file(MAIN_LOG_NAME)).expect("read log");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(
            lines[0],
            format!(
                "=== dx12_mc.dll diag log opened (append) workspace={} ===",
                temp.path().display()
            )
        );
        assert!(lines[1].starts_with("[t="));
        assert!(lines[1].ends_with("ms] hello"));
        assert!(timestamp_ms(lines[1]) >= 0.0);
    }

    #[test]
    fn append_across_two_opens_preserves_order_and_prefixes() {
        let temp = TempDir::new("sink-append");
        let path = temp.file(MAIN_LOG_NAME);
        {
            let sink = FileSink::open_append(&path).expect("first open");
            assert!(sink.write_line("one"));
            assert!(sink.bytes_written() > 0);
        }
        {
            let sink = FileSink::open_append(&path).expect("second open");
            assert!(sink.write_line("two"));
        }
        let contents = std::fs::read_to_string(&path).expect("read log");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2, "append must not truncate: {contents:?}");
        assert!(lines[0].ends_with("ms] one"));
        assert!(lines[1].ends_with("ms] two"));
        assert!(timestamp_ms(lines[0]) <= timestamp_ms(lines[1]));
    }

    #[test]
    fn long_messages_are_truncated_to_the_2048_byte_oracle_buffer() {
        let temp = TempDir::new("sink-truncate");
        let sink = FileSink::open_append(temp.file(MAIN_LOG_NAME)).expect("open");
        assert!(sink.write_line(&"x".repeat(5000)));
        drop(sink);
        let contents = std::fs::read_to_string(temp.file(MAIN_LOG_NAME)).expect("read log");
        let line = contents.trim_end_matches('\n');
        let message = line.split_once("ms] ").expect("prefix").1;
        assert_eq!(message.len(), MAIN_LOG_MESSAGE_BYTES);
        assert!(message.bytes().all(|byte| byte == b'x'));
    }

    #[test]
    fn cap_suppresses_lines_once_and_forced_lines_survive_it() {
        let temp = TempDir::new("sink-cap");
        let sink =
            FileSink::open_with(temp.file(MAIN_LOG_NAME), None, Some(120)).expect("open capped");
        let mut written = 0;
        for _ in 0..20 {
            if sink.write_line("0123456789") {
                written += 1;
            }
        }
        assert!(written > 0 && written < 20, "written={written}");
        assert!(sink.write_forced("device lost"));
        assert!(!sink.write_line("after cap"));
        drop(sink);

        let contents = std::fs::read_to_string(temp.file(MAIN_LOG_NAME)).expect("read log");
        assert_eq!(contents.matches("log size cap reached").count(), 1);
        assert!(contents.contains("device lost"));
        assert!(!contents.contains("after cap"));
    }

    #[test]
    fn cap_env_parsing_is_mebibytes_zero_means_unlimited() {
        assert_eq!(cap_bytes_from_value(None), None);
        assert_eq!(cap_bytes_from_value(Some("")), None);
        assert_eq!(cap_bytes_from_value(Some("0")), None);
        assert_eq!(cap_bytes_from_value(Some("32")), Some(32 * 1024 * 1024));
        assert_eq!(cap_bytes_from_value(Some(" 1 ")), Some(1024 * 1024));
        assert_eq!(cap_bytes_from_value(Some("not-a-number")), None);
    }
}
