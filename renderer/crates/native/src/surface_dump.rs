//! Presented-frame PPM encoding for `dx12DumpSurfaceToPpm` (W5 capture/parity).
//!
//! The oracle (`native/src/jni_bridge_p5.cpp:699-820`) waits the GPU idle, copies the current
//! swapchain back buffer into a READBACK buffer, maps it and writes a **P6** PPM at the
//! **swapchain** resolution with **row 0 = the top of the window**. The Java bench capture
//! (`Dx12BenchEntrypoint.capturePresentFrame`) converts that PPM to PNG and compares it with the
//! frozen C++ build's PNG, so the orientation, the resolution and the channel order are all part
//! of the parity contract:
//!
//! * the staging copy preserves the D3D12 texture layout, whose row 0 is the top row; this
//!   module never flips rows (the vanilla `Screenshot` fallback is the flipped, render-resolution
//!   one the dump replaces);
//! * `R8G8B8A8_UNORM` bytes are already `R,G,B`; `B8G8R8A8_UNORM` (never created by the Rust
//!   swapchain, accepted for oracle parity) swaps the first/third channel;
//! * `R10G10B10A2_UNORM` (HDR10) texels are PQ codes. They are decoded to SDR exactly like the
//!   oracle's `hdrDecodeTexelToSdr8` (`dx12_hdr.cpp:396-430`): per channel
//!   `PQ -> nits -> nits / paperWhite -> sRGB`, quantized to 8 bits. There is **no** Rec.2020 ->
//!   Rec.709 gamut conversion in the oracle either, so this is a documented luminance-only
//!   conversion, not a colour-managed one;
//! * alpha is dropped (P6 is 24-bit); an HDR10 alpha of 3/3 and SDR 255 both mean opaque.
//!
//! The file is written through a temporary sibling and renamed into place: Java polls for the
//! PPM's *existence* and immediately parses it, so a partially written file must never be
//! observable (a short read makes `convertPpmToPng` return false and the bench silently falls
//! back to the flipped screenshot this export exists to replace).
//!
//! This module is pure CPU code with no GPU calls; [`crate::state`] owns the readback and passes
//! the staged bytes in. The unit tests below are the orientation/format lock that runs without a
//! GPU lease.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM,
};

/// Bytes per texel of every format this writer accepts (the swapchain is always 32-bit).
const BYTES_PER_TEXEL: u32 = 4;

/// The oracle's default paper white (`dx12_hdr.cpp:31`, also the Rust [`HdrConfig`] default).
///
/// [`HdrConfig`]: redstone_gpu::HdrConfig
pub(crate) const DEFAULT_PAPER_WHITE_NITS: u32 = 203;

/// A present-dump encoding/write failure.
#[derive(Debug)]
pub(crate) enum DumpError {
    /// The staging format is not an 8-bit RGBA/BGRA or HDR10 swapchain format.
    UnsupportedFormat {
        /// The raw `DXGI_FORMAT` ordinal.
        format: u32,
    },
    /// The staged buffer is shorter than `pitch * height` (a truncated readback).
    ShortReadback {
        /// Bytes required by the header's width/height/pitch.
        needed: u64,
        /// Bytes the map returned.
        got: usize,
    },
    /// The P6 header or the pixel bytes do not fit the address space.
    TooLarge {
        /// Width from the readback.
        width: u32,
        /// Height from the readback.
        height: u32,
    },
    /// Writing/renaming the file failed.
    Io {
        /// The destination path (for the log line).
        path: String,
        /// The underlying OS error.
        source: io::Error,
    },
}

impl fmt::Display for DumpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat { format } => write!(
                formatter,
                "present dump: DXGI format {format} cannot become a P6 PPM (accepted: \
                 R8G8B8A8_UNORM 28, B8G8R8A8_UNORM 87, R10G10B10A2_UNORM 24)"
            ),
            Self::ShortReadback { needed, got } => write!(
                formatter,
                "present dump: readback is {got} bytes, the footprint needs {needed}"
            ),
            Self::TooLarge { width, height } => {
                write!(formatter, "present dump: {width}x{height} is too large")
            }
            Self::Io { path, source } => write!(formatter, "present dump: write {path}: {source}"),
        }
    }
}

impl std::error::Error for DumpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// What one dump wrote (the fields the evidence line reports).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DumpReport {
    /// Swapchain (window) width in texels.
    pub width: u32,
    /// Swapchain (window) height in texels.
    pub height: u32,
    /// The staging footprint's `DXGI_FORMAT` ordinal.
    pub format: u32,
    /// Bytes written to the file (header included).
    pub bytes: usize,
    /// Whether the texels were PQ-decoded (`R10G10B10A2_UNORM`).
    pub hdr_decoded: bool,
    /// The paper-white level the PQ decode divided by (203 when SDR/unknown).
    pub paper_white_nits: u32,
}

/// What [`encode_ppm`] produced: the file bytes and whether the texels were PQ-decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EncodedPpm {
    /// Complete P6 file contents (header + top-down RGB rows).
    pub bytes: Vec<u8>,
    /// Whether the source texels were HDR10 PQ codes.
    pub hdr_decoded: bool,
}

/// Encode staged swapchain texels as a complete top-down P6 PPM.
///
/// `pitch` is the READBACK row pitch (256-byte aligned); `bytes` is the mapped buffer. Row 0 of
/// `bytes` is the top of the window and is written first: there is deliberately no vertical flip.
pub(crate) fn encode_ppm(
    bytes: &[u8],
    pitch: u32,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    paper_white_nits: u32,
) -> Result<EncodedPpm, DumpError> {
    let hdr_decoded = match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => false,
        DXGI_FORMAT_R10G10B10A2_UNORM => true,
        other => {
            return Err(DumpError::UnsupportedFormat {
                format: other.0 as u32,
            });
        }
    };
    let row_bytes = u64::from(width) * u64::from(BYTES_PER_TEXEL);
    let needed = u64::from(pitch) * u64::from(height);
    if row_bytes > u64::from(pitch) {
        // A footprint whose RowPitch is smaller than one row cannot be laid out; the readback
        // would have been rejected by CopyTextureRegion already, so treat it as corrupt.
        return Err(DumpError::ShortReadback {
            needed: row_bytes,
            got: bytes.len(),
        });
    }
    if (bytes.len() as u64) < needed {
        return Err(DumpError::ShortReadback {
            needed,
            got: bytes.len(),
        });
    }
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|texels| texels.checked_mul(3))
        .ok_or(DumpError::TooLarge { width, height })?;
    let header = format!("P6\n{width} {height}\n255\n");
    let mut output = Vec::with_capacity(header.len() + pixel_bytes);
    output.extend_from_slice(header.as_bytes());
    let paper_white = paper_white_nits.max(1) as f32;
    for y in 0..height {
        let row_start = y as usize * pitch as usize;
        let row = &bytes[row_start..row_start + row_bytes as usize];
        for x in 0..width {
            let at = x as usize * BYTES_PER_TEXEL as usize;
            let texel = [row[at], row[at + 1], row[at + 2], row[at + 3]];
            let rgb = if hdr_decoded {
                hdr_texel_to_sdr8(texel, paper_white)
            } else {
                sdr_texel_to_rgb8(texel, format)
            };
            output.extend_from_slice(&rgb);
        }
    }
    Ok(EncodedPpm {
        bytes: output,
        hdr_decoded,
    })
}

/// Encode and write the PPM at `path`, atomically replacing any existing file.
pub(crate) fn write_ppm(
    path: &Path,
    bytes: &[u8],
    pitch: u32,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    paper_white_nits: u32,
) -> Result<DumpReport, DumpError> {
    let encoded = encode_ppm(bytes, pitch, width, height, format, paper_white_nits)?;
    write_atomic(path, &encoded.bytes)?;
    Ok(DumpReport {
        width,
        height,
        format: format.0 as u32,
        bytes: encoded.bytes.len(),
        hdr_decoded: encoded.hdr_decoded,
        paper_white_nits: if encoded.hdr_decoded {
            paper_white_nits.max(1)
        } else {
            DEFAULT_PAPER_WHITE_NITS
        },
    })
}

/// `R8G8B8A8_UNORM` / `B8G8R8A8_UNORM` texel -> `R,G,B` bytes (no transfer conversion).
fn sdr_texel_to_rgb8(texel: [u8; 4], format: DXGI_FORMAT) -> [u8; 3] {
    if format == DXGI_FORMAT_B8G8R8A8_UNORM {
        [texel[2], texel[1], texel[0]]
    } else {
        [texel[0], texel[1], texel[2]]
    }
}

/// One `R10G10B10A2_UNORM` texel -> SDR `R,G,B` bytes, the oracle's `hdrDecodeTexelToSdr8`.
fn hdr_texel_to_sdr8(texel: [u8; 4], paper_white_nits: f32) -> [u8; 3] {
    let word = u32::from_le_bytes(texel);
    let channel = |shift: u32| -> u8 {
        let code = ((word >> shift) & 0x3ff) as f32 / 1023.0;
        to8(pq_to_sdr(code, paper_white_nits))
    };
    [channel(0), channel(10), channel(20)]
}

/// SMPTE ST 2084 EOTF: PQ code -> absolute luminance (nits) (`hdrPqToLinear`).
pub(crate) fn pq_to_linear(code: f32) -> f32 {
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.687_5;
    if code <= 0.0 {
        return 0.0;
    }
    let p = code.powf(1.0 / M2);
    let numerator = (p - C1).max(0.0);
    let denominator = C2 - C3 * p;
    if denominator <= 1e-9 {
        return 10_000.0;
    }
    10_000.0 * (numerator / denominator).powf(1.0 / M1)
}

/// sRGB inverse EOTF: linear light -> display code (`hdrLinearToSrgb`).
pub(crate) fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.0 {
        0.0
    } else if value >= 1.0 {
        1.0
    } else if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

/// PQ code -> SDR code at `paper_white_nits` (`hdrPqToSdr`).
pub(crate) fn pq_to_sdr(code: f32, paper_white_nits: f32) -> f32 {
    let nits = pq_to_linear(code);
    linear_to_srgb(nits / paper_white_nits.max(1.0))
}

/// The oracle's `to8`: `v * 255 + 0.5`, clamped.
fn to8(value: f32) -> u8 {
    let scaled = value * 255.0 + 0.5;
    if scaled <= 0.0 {
        0
    } else if scaled >= 255.0 {
        255
    } else {
        scaled as u8
    }
}

/// Write `contents` to a sibling temporary file and rename it over `path`.
///
/// Same-directory temp keeps the rename on one volume (atomic on NTFS), and the destination never
/// exists in a partially written state.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), DumpError> {
    let Some(file_name) = path.file_name() else {
        return Err(DumpError::Io {
            path: path.display().to_string(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path has no file name to rename",
            ),
        });
    };
    let mut name = file_name.to_os_string();
    name.push(".tmp");
    let temporary = PathBuf::from(path.as_os_str()).with_file_name(name);
    if let Err(source) = std::fs::write(&temporary, contents) {
        let _ = std::fs::remove_file(&temporary);
        return Err(DumpError::Io {
            path: path.display().to_string(),
            source,
        });
    }
    if let Err(source) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(DumpError::Io {
            path: path.display().to_string(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read one pixel from an encoded P6 body (24-bit, row-major, top row first).
    fn pixel(ppm: &[u8], width: u32, height: u32, x: u32, y: u32) -> [u8; 3] {
        let header = format!("P6\n{width} {height}\n255\n");
        assert!(
            ppm.starts_with(header.as_bytes()),
            "unexpected P6 header: {:?}",
            String::from_utf8_lossy(&ppm[..header.len()])
        );
        let at = header.len() + ((y * width + x) as usize) * 3;
        [ppm[at], ppm[at + 1], ppm[at + 2]]
    }

    #[test]
    fn sdr_ppm_is_top_down_and_rgba_to_rgb() {
        // 3x2, pitch 16: row 0 red/green/blue, row 1 white/black/grey.
        let mut bytes = vec![0u8; 32];
        let top = [[255u8, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
        let bottom = [[255u8, 255, 255, 255], [0, 0, 0, 255], [128, 128, 128, 255]];
        for (x, texel) in top.iter().enumerate() {
            bytes[x * 4..x * 4 + 4].copy_from_slice(texel);
        }
        for (x, texel) in bottom.iter().enumerate() {
            bytes[16 + x * 4..16 + x * 4 + 4].copy_from_slice(texel);
        }
        let encoded = encode_ppm(
            &bytes,
            16,
            3,
            2,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect("encode");
        assert!(!encoded.hdr_decoded);
        // Row 0 is the first pixel row and stays the top of the image (no vertical flip).
        assert_eq!(pixel(&encoded.bytes, 3, 2, 0, 0), [255, 0, 0]);
        assert_eq!(pixel(&encoded.bytes, 3, 2, 1, 0), [0, 255, 0]);
        assert_eq!(pixel(&encoded.bytes, 3, 2, 2, 0), [0, 0, 255]);
        assert_eq!(pixel(&encoded.bytes, 3, 2, 0, 1), [255, 255, 255]);
        assert_eq!(pixel(&encoded.bytes, 3, 2, 1, 1), [0, 0, 0]);
        assert_eq!(pixel(&encoded.bytes, 3, 2, 2, 1), [128, 128, 128]);
        assert_eq!(encoded.bytes.len(), 11 + 3 * 2 * 3);
    }

    #[test]
    fn bgra_texels_are_channel_swapped() {
        // B=9, G=8, R=7, A=255 -> PPM (7, 8, 9).
        let bytes = [9u8, 8, 7, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let encoded = encode_ppm(
            &bytes,
            16,
            1,
            1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect("encode");
        assert_eq!(pixel(&encoded.bytes, 1, 1, 0, 0), [7, 8, 9]);
    }

    #[test]
    fn hdr10_texels_are_pq_decoded_at_the_paper_white() {
        // PQ(203 nits) = 0.5806889 -> 10-bit code 594 (SDR white at the 203-nit paper white).
        let white = 594u32;
        let word = white | (white << 10) | (white << 20) | (3 << 30);
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&word.to_le_bytes());
        let encoded = encode_ppm(
            &bytes,
            16,
            1,
            1,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect("encode");
        assert!(encoded.hdr_decoded);
        let rgb = pixel(&encoded.bytes, 1, 1, 0, 0);
        for channel in rgb {
            assert!(
                channel.abs_diff(255) <= 1,
                "PQ(203 nits) must decode back to SDR white, got {rgb:?}"
            );
        }
        // PQ black stays black.
        let mut black = [0u8; 16];
        black[3] = 0xC0;
        let encoded = encode_ppm(
            &black,
            16,
            1,
            1,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect("encode");
        assert_eq!(pixel(&encoded.bytes, 1, 1, 0, 0), [0, 0, 0]);
        // The 8-bit quantizer is the oracle's `to8(0.5 * 255 + 0.5)` = 128.
        assert_eq!(to8(0.5), 128);
        // The transfer is not a channel scale: PQ(0.5 code) decodes to ~0.70 sRGB, not 0.5.
        let mid = pq_to_sdr(0.5, DEFAULT_PAPER_WHITE_NITS as f32);
        assert!(
            (mid - 0.5).abs() > 0.1,
            "a PQ code must not decode like a linear channel: {mid}"
        );
    }

    #[test]
    fn unsupported_formats_and_short_readbacks_are_rejected() {
        let error = encode_ppm(
            &[0u8; 64],
            16,
            4,
            4,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect_err("a float swapchain cannot become a PPM");
        assert!(matches!(error, DumpError::UnsupportedFormat { format: 10 }));
        let error = encode_ppm(
            &[0u8; 15],
            16,
            4,
            1,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect_err("a truncated readback must not be encoded");
        assert!(matches!(
            error,
            DumpError::ShortReadback {
                needed: 16,
                got: 15
            }
        ));
        // RowPitch smaller than one row is the same corruption class.
        let error = encode_ppm(
            &[0u8; 64],
            15,
            4,
            1,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect_err("a sub-row pitch must not be encoded");
        assert!(matches!(error, DumpError::ShortReadback { .. }));
    }

    #[test]
    fn the_write_is_atomic_and_replaces_an_existing_file() {
        let directory = std::env::temp_dir().join(format!(
            "redstone-ppm-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("present.ppm");
        std::fs::write(&path, b"stale").expect("stale file");

        let report = write_ppm(
            &path,
            &[1, 2, 3, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            16,
            1,
            1,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DEFAULT_PAPER_WHITE_NITS,
        )
        .expect("write");
        assert_eq!(report.width, 1);
        assert_eq!(report.height, 1);
        assert_eq!(report.format, 28);
        assert!(!report.hdr_decoded);
        assert_eq!(report.paper_white_nits, DEFAULT_PAPER_WHITE_NITS);
        assert_eq!(report.bytes, 11 + 3);
        let written = std::fs::read(&path).expect("read back");
        assert_eq!(written, b"P6\n1 1\n255\n\x01\x02\x03");
        // No temporary sibling is left behind.
        let temporary = directory.join("present.ppm.tmp");
        assert!(
            !temporary.exists(),
            "the temporary file must be renamed away"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}
