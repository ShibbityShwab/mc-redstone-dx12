//! Shared RGBA16F/R16F readback and five-band statistics for the RT diagnostic exports.
//!
//! `dx12RtMaskStats` (full-frame + PGM) and `dx12RtRadianceStats` / `dx12RtReflectionStats`
//! (five sampled rows) all block on `deviceWaitIdle`, copy texture rows into a READBACK buffer
//! with the D3D12 256-byte row pitch, and decode IEEE-754 binary16. That machinery lives here once
//! so the three exports cannot drift on pitch, row selection or half decoding.
//!
//! W2 gap (reported): `redstone-gpu` has no public "read these texture rows into host memory"
//! helper, so the raw `CopyTextureRegion` recording is duplicated from the mask readback instead
//! of calling a W2 API.

#![allow(unsafe_code)] // D3D12 copy recording; the unsafe block carries a SAFETY note.

use std::mem::ManuallyDrop;

use redstone_gpu::Device;
use redstone_gpu::cmd::{CommandContext, CommandSync, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{Buffer, BufferUsage, MapAccess, ResourceUse, Texture};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
};

use crate::dxr::DxrError;

/// `GpuFormat` ordinal of `DXGI_FORMAT_R16G16B16A16_FLOAT`.
pub const RGBA16F_ORDINAL: u32 = 42;

/// `GpuFormat` ordinal of `DXGI_FORMAT_R16_FLOAT`.
pub const R16F_ORDINAL: u32 = 40;

/// IEEE-754 binary16 → `f32` (the oracle's `halfToFloat`; NaN folds to 0, inf to 1.0).
pub fn half_to_f32(half: u16) -> f32 {
    let negative = half & 0x8000 != 0;
    let exponent = i32::from((half >> 10) & 0x1F);
    let mantissa = f32::from(half & 0x03FF);
    let magnitude = if exponent == 0 {
        mantissa / 16_777_216.0
    } else if exponent == 31 {
        if half & 0x03FF == 0 { 1.0 } else { 0.0 }
    } else {
        (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15)
    };
    if negative { -magnitude } else { magnitude }
}

/// Decoded pixels for one sampled row (`[r, g, b, a]`; R16F fills only `r`).
pub type PixelRow = Vec<[f32; 4]>;

/// Read `rows` of `texture` back and decode them.
///
/// The texture must be `RGBA16F` (`components = 4`) or `R16F` (`components = 1`). The copy uses
/// the oracle's `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` 256-byte row pitch; each source row is copied
/// as its own one-row footprint (the oracle's 5-band layout).
pub fn read_rows(
    device: &Device,
    texture: &Texture,
    rows: &[u32],
    components: u32,
) -> Result<Vec<PixelRow>, DxrError> {
    let width = texture.description().width();
    let height = texture.description().height();
    if width == 0 || height == 0 || rows.is_empty() {
        return Err(DxrError::MaskStats {
            reason: format!("bad readback shape {width}x{height} ({} rows)", rows.len()),
        });
    }
    let ordinal = texture.description().format().ordinal();
    let expected = if components == 4 {
        RGBA16F_ORDINAL
    } else {
        R16F_ORDINAL
    };
    if ordinal != expected {
        return Err(DxrError::MaskStats {
            reason: format!(
                "unexpected readback format (ordinal {ordinal}, want {components}-component half float)"
            ),
        });
    }
    let bpp = components * 2;
    let row_bytes = u64::from(width) * u64::from(bpp);
    let pitch = (row_bytes + 255) & !255;
    let total = pitch * rows.len() as u64;

    device.wait_idle(None)?;
    let mut staging = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, total)?,
    )?;
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    context.transition_texture(texture, ResourceUse::CopySource)?;
    {
        let guard = ForeignDispatch::begin(&mut context);
        let Some(list) = guard.command_list() else {
            return Err(DxrError::MaskStats {
                reason: "no open command list for the readback".to_owned(),
            });
        };
        // SAFETY: the texture is live; `GetDesc` only reads its description.
        let format = unsafe { texture.raw().GetDesc().Format };
        for (index, row) in rows.iter().enumerate() {
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(staging.raw().clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: pitch * index as u64,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: width,
                            Height: 1,
                            Depth: 1,
                            RowPitch: pitch as u32,
                        },
                    },
                },
            };
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(texture.raw().clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            // SAFETY: the staging buffer holds `rows.len()` rows of `pitch` bytes, the source row
            // is inside the texture, and both resources are live.
            unsafe {
                list.CopyTextureRegion(
                    &destination,
                    0,
                    0,
                    0,
                    &source,
                    Some(&windows::Win32::Graphics::Direct3D12::D3D12_BOX {
                        left: 0,
                        top: *row,
                        front: 0,
                        right: width,
                        bottom: *row + 1,
                        back: 1,
                    }),
                )
            };
        }
    }
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;

    let mapped = staging.map(MapAccess::Read, 0, total)?;
    let data = mapped.as_slice();
    if data.len() < total as usize {
        return Err(DxrError::ShortReadback {
            bytes: data.len(),
            expected: total as usize,
        });
    }
    let mut decoded = Vec::with_capacity(rows.len());
    for index in 0..rows.len() {
        let row = &data[index * pitch as usize..];
        let mut pixels = Vec::with_capacity(width as usize);
        for x in 0..width as usize {
            let mut pixel = [0.0f32; 4];
            for (component, value) in pixel.iter_mut().enumerate().take(components as usize) {
                let offset = x * components as usize * 2 + component * 2;
                *value = half_to_f32(u16::from_le_bytes([row[offset], row[offset + 1]]));
            }
            pixels.push(pixel);
        }
        decoded.push(pixels);
    }
    Ok(decoded)
}

/// The oracle's five-band radiance/reflection summary.
#[derive(Debug, Clone)]
pub struct BandStatsReport {
    /// The one-line summary (`<tag> WxH 5-band luminance/rgb/lit … | maxLum=… -> …`).
    pub summary: String,
    /// Per-band mean luminance (rows at 10/30/50/70/90%).
    pub band_luminance: Vec<f64>,
    /// Largest per-pixel luminance in the sampled rows.
    pub max_luminance: f64,
}

/// The five sampled row indices for an `height`-tall target (`h*(2i+1)/10`, clamped to `h-1`).
pub fn band_rows(height: u32) -> [u32; 5] {
    let mut rows = [0u32; 5];
    for (index, row) in rows.iter_mut().enumerate() {
        *row = ((u64::from(height) * (2 * index as u64 + 1) / 10) as u32).min(height - 1);
    }
    rows
}

/// The oracle's `rtRadianceStats`: five sampled rows of an RGBA16F target.
pub fn band_stats(
    device: &Device,
    texture: &Texture,
    tag: &str,
    label: &str,
) -> Result<BandStatsReport, DxrError> {
    let _ = label;
    let width = texture.description().width();
    let height = texture.description().height();
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(DxrError::MaskStats {
            reason: format!("bad dimensions {width}x{height}"),
        });
    }
    let rows = band_rows(height);
    let decoded = read_rows(device, texture, &rows, 4)?;
    let mut luminance = [0.0f64; 5];
    let mut red = [0.0f64; 5];
    let mut green = [0.0f64; 5];
    let mut blue = [0.0f64; 5];
    let mut lit = [0.0f64; 5];
    let mut max_luminance = 0.0f64;
    for (band, pixels) in decoded.iter().enumerate() {
        for pixel in pixels {
            let luma = 0.2126 * f64::from(pixel[0])
                + 0.7152 * f64::from(pixel[1])
                + 0.0722 * f64::from(pixel[2]);
            luminance[band] += luma.max(0.0);
            red[band] += f64::from(pixel[0]);
            green[band] += f64::from(pixel[1]);
            blue[band] += f64::from(pixel[2]);
            max_luminance = max_luminance.max(luma);
            if luma > 0.01 {
                lit[band] += 1.0;
            }
        }
        let count = f64::from(width);
        luminance[band] /= count;
        red[band] /= count;
        green[band] /= count;
        blue[band] /= count;
        lit[band] = 100.0 * lit[band] / count;
    }
    let bands = (0..5)
        .map(|index| {
            format!(
                "{}y{}:{:.3}/{:.3}/{:.3}/{:.3} lit{:.0}%",
                if index == 0 { "" } else { " " },
                rows[index],
                luminance[index],
                red[index],
                green[index],
                blue[index],
                lit[index]
            )
        })
        .collect::<Vec<_>>()
        .join("");
    let summary = format!(
        "{tag} {width}x{height} 5-band luminance/rgb/lit (rows sampled down the frame) | {bands} | \
         maxLum={max_luminance:.3} -> {}",
        if max_luminance > 0.01 {
            "radiance present"
        } else {
            "ALL ZERO (pass did not run or targets unbound)"
        }
    );
    Ok(BandStatsReport {
        summary,
        band_luminance: luminance.to_vec(),
        max_luminance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_decode_like_the_oracle() {
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0xBC00), -1.0);
        assert!((half_to_f32(0x0001) - 5.960_464_5e-8).abs() < 1e-12);
        assert_eq!(half_to_f32(0x7BFF), 65504.0);
        assert_eq!(half_to_f32(0x7C00), 1.0);
        assert_eq!(half_to_f32(0x7E00), 0.0);
    }

    #[test]
    fn the_five_bands_sample_ten_thirty_fifty_seventy_ninety_percent() {
        assert_eq!(band_rows(482), [48, 144, 241, 337, 433]);
        assert_eq!(band_rows(1), [0, 0, 0, 0, 0]);
        assert_eq!(band_rows(10), [1, 3, 5, 7, 9]);
        assert_eq!(band_rows(64), [6, 19, 32, 44, 57]);
    }
}
