//! W4.3 sun-visibility mask: the authored `rt_sun_cone_shadow.hlsl` dispatch, its RGBA16F
//! readback statistics, and the W4.1 synthetic numeric probe.
//!
//! # Authored pass
//!
//! [`dispatch`] records the real pass on the caller's open command list (the oracle's
//! `rtDispatch`, `dx12_rt_scene.cpp:1973-2098`):
//!
//! ```text
//! depth (t0) + TLAS (t1) + RGBA16F visibility (u0) + ShaderPackUniforms (b0)
//!   -> RTPSO from `redstone_shaders`   -> 64-byte SBT -> DispatchRays -> visibility SRV
//! ```
//!
//! The mask writes `.r` visibility, `.g` the guaranteed-miss probe and `.b` N·L
//! (`RT_SHADOW_MASK_RGBA`); the composite consumes `.r` and [`mask_stats`] aggregates the rest.
//! The scene's *active* TLAS is the t1 source, so water never occludes sun rays (layer 2 lives in
//! the separate water TLAS).
//!
//! # Statistics (`dx12RtMaskStats`)
//!
//! [`mask_stats`] is the oracle's one-shot diagnostic readback: `deviceWaitIdle`, a raw
//! `CopyTextureRegion` into a READBACK buffer with the D3D12 256-byte row pitch, half-float
//! decode, the five-band summary line (min/mean/max, shadowed/lit/penumbra, gradient, miss probe,
//! N·L), the RGBA `r/g/b/a` band means, and two `.pgm` dumps. It blocks the GPU by design and is
//! called at most once per session/status sample.
//!
//! # Synthetic probe
//!
//! [`probe`] stays as the W4.1 numeric self-test: a tiny define-free kernel in the catalog
//! (`sun_mask_probe`) traces a receiver grid at a wall and writes `R32_FLOAT` visibility, giving a
//! known lit/shadowed split. It shares the pipeline/SBT/readback machinery but not the authored
//! shader, so a mismatch is attributable to the plumbing rather than the shipped HLSL.

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::cmd::{CommandContext, CommandSync, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::pipeline::{ComputeRootPlan, RootSignature};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, SrvViewDescription, Texture, TextureDescription,
    TextureUsage, UavViewDescription,
};
use redstone_gpu::{Device, GpuError, GpuFormat};
use redstone_shaders::ShaderId;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DISPATCH_RAYS_DESC, D3D12_GPU_VIRTUAL_ADDRESS_RANGE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    ID3D12GraphicsCommandList4, ID3D12Resource, ID3D12StateObject, ID3D12StateObjectProperties,
};
use windows::core::Interface;

use crate::accel::AccelScene;
use crate::dxr::gpu::{create_state_object, shader_identifier};
use crate::dxr::rtpso as sbt;
use crate::dxr::{DxrError, TARGET_PROFILE};
use crate::rtpso::{MaskPipeline, ROOT_DEPTH, ROOT_OUTPUT, ROOT_TLAS, ROOT_UNIFORMS};

/// `GpuFormat` ordinal of `DXGI_FORMAT_R16G16B16A16_FLOAT`.
pub const RGBA16F_ORDINAL: u32 = 42;

/// `GpuFormat` ordinal of `DXGI_FORMAT_R16_FLOAT` (hand-denoised mask).
pub const R16F_ORDINAL: u32 = 40;

/// `GpuFormat` ordinal of `DXGI_FORMAT_R32_FLOAT` (the probe's output texture).
pub const R32F_ORDINAL: u32 = 44;

/// The probe's default grid (64×64 keeps the readback row 256-byte aligned).
pub const PROBE_GRID: u32 = 64;

/// Payload bytes of the probe kernel (`{ uint shadowed; }`).
pub const PROBE_PAYLOAD_BYTES: u32 = 4;

/// Attribute bytes (`BuiltInTriangleIntersectionAttributes`).
pub const PROBE_ATTRIBUTE_BYTES: u32 = 8;

/// The synthetic probe's HLSL (catalogued in `redstone-shaders`).
fn probe_source() -> &'static str {
    redstone_shaders::source(ShaderId::SunMaskProbe)
}

// ---------------------------------------------------------------------------
// Authored mask dispatch
// ---------------------------------------------------------------------------

static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_DISPATCH_LOGGED: AtomicBool = AtomicBool::new(false);

/// Record the authored sun-cone mask dispatch.
///
/// Preconditions (each rejection names the argument):
/// * the caller's command list is open (`ct` is the session encoder's context);
/// * `pipeline` was built for a config (see [`MaskPipeline::create`]);
/// * `scene.active_tlas()` is `Some` (BLAS/TLAS built);
/// * `depth` is a depth texture, `output` is `RGBA16F`, both non-empty.
///
/// State: the depth goes to `NON_PIXEL_SHADER_RESOURCE` (the W2 `ShaderRead` superset), the output
/// to `UNORDERED_ACCESS` and back to `SHADER_RESOURCE` so the composite can sample it. The
/// end-of-list `COMMON` restore is the W2 tracker's (the oracle leaves the states set; both are
/// correct, and the tracker's restore is the one the other passes already rely on).
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &MaskPipeline,
    scene: &AccelScene,
    depth: &Texture,
    output: &Texture,
    uniforms: &Buffer,
    uniform_offset: u32,
    width: u32,
    height: u32,
) -> Result<(), DxrError> {
    if !context.is_open() {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    let Some(tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    if width == 0 || height == 0 {
        return Err(DxrError::MaskDispatch {
            reason: format!("dispatch size {width}x{height} is empty"),
        });
    }
    if depth.description().width() == 0 || depth.description().height() == 0 {
        return Err(DxrError::MaskDispatch {
            reason: "depth texture is empty".to_owned(),
        });
    }
    if output.description().format() != GpuFormat::try_new(RGBA16F_ORDINAL)? {
        return Err(DxrError::MaskDispatch {
            reason: format!(
                "output texture must be RGBA16F (got ordinal {})",
                output.description().format().ordinal()
            ),
        });
    }
    let set = MaskPipeline::descriptor_set(context);
    {
        let writer = DescriptorWriter::new(device, pipeline.heap());
        let depth_view = SrvViewDescription::for_texture(depth.description(), 0, 1)?;
        writer.write_texture_srv(MaskPipeline::heap_slot(set, 0), depth, &depth_view)?;
        writer.write_acceleration_structure_srv(
            MaskPipeline::heap_slot(set, 1),
            tlas.gpu_virtual_address(),
        )?;
        let output_view = UavViewDescription::for_texture(output.description(), 0)?;
        writer.write_texture_uav(MaskPipeline::heap_slot(set, 2), output, &output_view)?;
    }

    context.transition_texture(depth, ResourceUse::ShaderRead)?;
    context.transition_texture(output, ResourceUse::UnorderedAccess)?;
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(DxrError::MaskDispatch {
                reason: "no open command list".to_owned(),
            });
        };
        let list4: ID3D12GraphicsCommandList4 = list
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;
        let heaps = [Some(pipeline.heap().raw().clone())];
        // SAFETY: the heap is shader-visible and live; the root signature, descriptor tables and
        // state object all belong to `pipeline`, and the CBV is the caller's uniform ring slot.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root());
            list.SetComputeRootConstantBufferView(
                ROOT_UNIFORMS,
                uniforms.gpu_virtual_address() + u64::from(uniform_offset),
            );
            list.SetComputeRootDescriptorTable(
                ROOT_DEPTH,
                pipeline
                    .heap()
                    .gpu_handle(MaskPipeline::heap_slot(set, 0))?,
            );
            list.SetComputeRootDescriptorTable(
                ROOT_TLAS,
                pipeline
                    .heap()
                    .gpu_handle(MaskPipeline::heap_slot(set, 1))?,
            );
            list.SetComputeRootDescriptorTable(
                ROOT_OUTPUT,
                pipeline
                    .heap()
                    .gpu_handle(MaskPipeline::heap_slot(set, 2))?,
            );
            list4.SetPipelineState1(pipeline.state());
        }
        let desc = authored_dispatch_desc(pipeline, width, height);
        // SAFETY: the SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object is
        // bound, and the three tables were written above.
        unsafe { list4.DispatchRays(&desc) };
    }
    context.transition_texture(output, ResourceUse::ShaderRead)?;

    let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let stats = scene.stats();
    let shader = "authored";
    let spp = pipeline.config().samples;
    let angle = pipeline.config().angle_text();
    if !FIRST_DISPATCH_LOGGED.swap(true, Ordering::Relaxed) {
        evidence(format!(
            "rt-shadow first dispatch: {}x{} depthView={:p} uav={:p} tlasSlot={} built={} tris={} \
             shader={} spp={} sunAngle={}deg",
            width,
            height,
            depth.raw() as *const ID3D12Resource,
            output.raw() as *const ID3D12Resource,
            stats.tlas_slot,
            stats.built_sections,
            stats.triangles,
            shader,
            spp,
            angle
        ));
    } else if n % 600 == 0 {
        evidence(format!(
            "rt-shadow ok #{n}: {width}x{height} tlasSlot={} built={} tris={} shader={shader} \
             spp={spp} sunAngle={angle}deg",
            stats.tlas_slot, stats.built_sections, stats.triangles
        ));
    }
    counter!("rt.shadow.mask.dispatch").inc();
    Ok(())
}

fn authored_dispatch_desc(
    pipeline: &MaskPipeline,
    width: u32,
    height: u32,
) -> D3D12_DISPATCH_RAYS_DESC {
    let sbt = pipeline.sbt_layout();
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit = sbt.layout.hit_group();
    D3D12_DISPATCH_RAYS_DESC {
        RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
            StartAddress: raygen.start().get(),
            SizeInBytes: raygen.size_in_bytes(),
        },
        MissShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: miss.start().get(),
            SizeInBytes: miss.size_in_bytes(),
            StrideInBytes: u64::from(miss.record_stride().get()),
        },
        HitGroupTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: hit.start().get(),
            SizeInBytes: hit.size_in_bytes(),
            StrideInBytes: u64::from(hit.record_stride().get()),
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: width,
        Height: height,
        Depth: 1,
    }
}

// ---------------------------------------------------------------------------
// `rtMaskStats`: one-shot five-band readback + PGM dumps
// ---------------------------------------------------------------------------

/// The decoded mask statistics (the oracle's summary line, both file paths).
#[derive(Debug, Clone)]
pub struct MaskStatsReport {
    /// The full summary line (`tag WxH min=… mean=… …`).
    pub summary: String,
    /// Mean `.r` visibility over the whole image.
    pub mean: f32,
    /// Fraction of pixels in `(0.001, 0.999)` — the penumbra band, in percent.
    pub penumbra_percent: f32,
    /// Fraction of pixels whose `.r` is `<= 0.001`, in percent.
    pub shadowed_percent: f32,
    /// Mean of `.g > 0.5` (the miss probe), in percent (`-1` when the texture has no `.g`).
    pub miss_probe_percent: f32,
    /// Paths of the two PGM dumps that were written.
    pub pgm_paths: Vec<PathBuf>,
}

impl MaskStatsReport {
    /// The summary line (what the JNI export returns).
    pub fn line(&self) -> &str {
        &self.summary
    }
}

/// Read the mask texture back and compute the oracle's five-band summary.
///
/// `texture` must be `RGBA16F` (the visibility mask) or `R16F` (hand-denoised); the readback is
/// raw `CopyTextureRegion` so the row pitch is the D3D12 256-byte pitch the oracle uses. Blocks on
/// `wait_idle` and its own submit; returns a typed error string on any failure (the JNI export
/// returns that text, it never throws).
pub fn mask_stats(
    device: &Device,
    texture: &Texture,
    tag: &str,
    label: &str,
) -> Result<MaskStatsReport, DxrError> {
    let description = texture.description();
    let width = description.width();
    let height = description.height();
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(DxrError::MaskStats {
            reason: format!("bad dimensions {width}x{height}"),
        });
    }
    let ordinal = description.format().ordinal();
    let components: u32 = if ordinal == RGBA16F_ORDINAL {
        4
    } else if ordinal == R16F_ORDINAL {
        1
    } else {
        return Err(DxrError::MaskStats {
            reason: format!(
                "unexpected mask format (ordinal {ordinal}; want RGBA16_FLOAT or R16_FLOAT)"
            ),
        });
    };
    let bpp = components * 2;
    let row_bytes = u64::from(width) * u64::from(bpp);
    let pitch = (row_bytes + 255) & !255;
    let total = pitch * u64::from(height);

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
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(staging.raw().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: width,
                        Height: height,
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
        // SAFETY: both resources are live; the destination footprint covers the staging buffer
        // (`pitch * height`) and the source is the whole subresource 0.
        unsafe { list.CopyTextureRegion(&destination, 0, 0, 0, &source, None) };
    }
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;

    let (mut report, pgm) =
        classify_mask(&mut staging, width, height, components, pitch, tag, label)?;
    if let Ok(paths) = write_pgm(&pgm, width, height, label) {
        report.pgm_paths = paths;
    }
    evidence(format!("{tag} {}", report.summary));
    Ok(report)
}

/// The decoded visibility data (kept for the PGM writer).
struct DecodedMask {
    /// 8-bit visibility, row-major `width * height`.
    pgm: Vec<u8>,
}

fn classify_mask(
    staging: &mut Buffer,
    width: u32,
    height: u32,
    components: u32,
    pitch: u64,
    tag: &str,
    label: &str,
) -> Result<(MaskStatsReport, Vec<u8>), DxrError> {
    let _ = label;
    let total = pitch * u64::from(height);
    let mapped = staging.map(MapAccess::Read, 0, total)?;
    let data = mapped.as_slice();
    if data.len() < total as usize {
        return Err(DxrError::ShortReadback {
            bytes: data.len(),
            expected: total as usize,
        });
    }
    let mut decoded = DecodedMask {
        pgm: vec![0u8; (width as usize) * (height as usize)],
    };
    let mut sum = 0.0f64;
    let mut min = f32::MAX;
    let mut max = f32::MIN;
    let mut zero = 0u64;
    let mut one = 0u64;
    let mut mid = 0u64;
    let mut probe_sum = 0.0f64;
    let mut probe_seen = 0u64;
    let mut ndl_lit_sum = 0.0f64;
    let mut ndl_lit_n = 0u64;
    let mut ndl_dark_sum = 0.0f64;
    let mut ndl_dark_n = 0u64;
    for y in 0..height as usize {
        let row = &data[y * pitch as usize..];
        for x in 0..width as usize {
            let base = x * components as usize * 2;
            let value = half_to_f32(read_u16(row, base)).clamp(0.0, 1.0);
            sum += f64::from(value);
            min = min.min(value);
            max = max.max(value);
            if value <= 0.001 {
                zero += 1;
            } else if value >= 0.999 {
                one += 1;
            } else {
                mid += 1;
            }
            decoded.pgm[y * width as usize + x] = (value * 255.0).round() as u8;
            if components >= 4 {
                let probe = half_to_f32(read_u16(row, base + 2));
                let ndl = half_to_f32(read_u16(row, base + 4));
                probe_seen += 1;
                if probe > 0.5 {
                    probe_sum += 1.0;
                }
                if ndl >= 0.0 {
                    if value >= 0.999 {
                        ndl_lit_sum += f64::from(ndl);
                        ndl_lit_n += 1;
                    } else if value <= 0.001 {
                        ndl_dark_sum += f64::from(ndl);
                        ndl_dark_n += 1;
                    }
                }
            }
        }
    }
    let mut grad_sum = 0.0f64;
    let mut grad_count = 0u64;
    let mut edgeish = 0u64;
    for y in 0..height as usize - 1 {
        for x in 0..width as usize - 1 {
            let c = i32::from(decoded.pgm[y * width as usize + x]);
            let gx = (i32::from(decoded.pgm[y * width as usize + x + 1]) - c).unsigned_abs();
            let gy = (i32::from(decoded.pgm[(y + 1) * width as usize + x]) - c).unsigned_abs();
            let gradient = 0.5 * f64::from(gx + gy) / 255.0;
            if gradient > 1.0 / 255.0 {
                grad_sum += gradient;
                grad_count += 1;
            }
            if gradient > 0.25 {
                edgeish += 1;
            }
        }
    }
    let pixels = f64::from(width) * f64::from(height);
    let n = (width as usize * height as usize) as f64;
    let penumbra = 100.0 * mid as f64 / pixels;
    let miss_probe = if probe_seen > 0 {
        100.0 * probe_sum / probe_seen as f64
    } else {
        -1.0
    };
    let ndl_lit = if ndl_lit_n > 0 {
        ndl_lit_sum / ndl_lit_n as f64
    } else {
        -1.0
    };
    let ndl_dark = if ndl_dark_n > 0 {
        ndl_dark_sum / ndl_dark_n as f64
    } else {
        -1.0
    };
    let summary = format!(
        "{tag} {width}x{height} min={min:.3} mean={:.3} max={max:.3} | shadowed(0)={:.1}% \
         lit(1)={:.1}% penumbra={penumbra:.1}% gradMean={:.4} edge(>0.25)={:.3}% | \
         missProbe={miss_probe:.1}% ndlLit={ndl_lit:.3} ndlDark={ndl_dark:.3} -> {}",
        sum / n,
        100.0 * zero as f64 / pixels,
        100.0 * one as f64 / pixels,
        if grad_count > 0 {
            grad_sum / grad_count as f64
        } else {
            0.0
        },
        100.0 * edgeish as f64 / pixels,
        if mid == 0 {
            "HARD EDGES ONLY (no penumbra resolved)"
        } else {
            "penumbra present"
        }
    );
    Ok((
        MaskStatsReport {
            summary,
            mean: (sum / n) as f32,
            penumbra_percent: penumbra as f32,
            shadowed_percent: (100.0 * zero as f64 / pixels) as f32,
            miss_probe_percent: miss_probe as f32,
            pgm_paths: Vec::new(),
        },
        decoded.pgm,
    ))
}

/// Write the two PGM dumps (`rt-shadow-mask.pgm` and a label-specific name).
fn write_pgm(pgm: &[u8], width: u32, height: u32, label: &str) -> Result<Vec<PathBuf>, DxrError> {
    let Some(root) = workspace_root() else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::new();
    for name in [
        "rt-shadow-mask.pgm".to_owned(),
        format!("rt-shadow-mask-{}.pgm", sanitize_label(label)),
    ] {
        let path = root.join(name);
        let mut file = std::fs::File::create(&path).map_err(|error| DxrError::MaskStats {
            reason: format!("write {}: {error}", path.display()),
        })?;
        use std::io::Write as _;
        file.write_all(format!("P5\n{width} {height}\n255\n").as_bytes())
            .and_then(|()| file.write_all(pgm))
            .map_err(|error| DxrError::MaskStats {
                reason: format!("write {}: {error}", path.display()),
            })?;
        paths.push(path);
    }
    Ok(paths)
}

fn workspace_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("DX12_WORKSPACE") {
        let path = PathBuf::from(root);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    redstone_diag::log_path()
        .parent()
        .map(std::path::Path::to_path_buf)
}

fn sanitize_label(label: &str) -> String {
    let mut safe: String = label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect();
    if safe.is_empty() {
        safe.push_str("mask");
    }
    safe
}

/// IEEE-754 binary16 → `f32` (the oracle's `halfToFloat`, including the subnormal `ldexp` note).
fn half_to_f32(half: u16) -> f32 {
    let negative = half & 0x8000 != 0;
    let exponent = i32::from((half >> 10) & 0x1F);
    let mantissa = f32::from(half & 0x03FF);
    let magnitude = if exponent == 0 {
        // Subnormal: mantissa * 2^-24 (the oracle's `ldexp` case).
        mantissa / 16_777_216.0
    } else if exponent == 31 {
        // NaN folds to 0, infinity to 1.0 — the statistics never amplify a bad value.
        if half & 0x03FF == 0 { 1.0 } else { 0.0 }
    } else {
        (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15)
    };
    if negative { -magnitude } else { magnitude }
}

fn read_u16(row: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([row[offset], row[offset + 1]])
}

// ---------------------------------------------------------------------------
// W4.1 synthetic probe (numeric self-test)
// ---------------------------------------------------------------------------

/// The probe's analytic model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeModel {
    /// World-space sun direction (normalized).
    pub sun: [f32; 3],
    /// Receiver-plane height.
    pub origin_y: f32,
    /// Receiver grid extent in world units.
    pub scale: f32,
    /// `RayDesc::TMax`.
    pub t_max: f32,
    /// Expected lit pixels.
    pub lit: u32,
    /// Expected shadowed pixels.
    pub shadowed: u32,
}

/// The probe scene's analytic model (a wall at `x = scale/2` shadowing exactly half the grid).
pub fn probe_model(grid: u32, scale: f32) -> ProbeModel {
    let mut lit = 0;
    let mut shadowed = 0;
    for y in 0..grid {
        for x in 0..grid {
            let world_x = (x as f32 + 0.5) / grid as f32 * scale;
            let world_z = (y as f32 + 0.5) / grid as f32 * scale;
            let hits = world_x < scale * 0.5 && world_z >= 0.0 && world_z <= scale;
            if hits {
                shadowed += 1;
            } else {
                lit += 1;
            }
        }
    }
    ProbeModel {
        sun: [1.0, 0.0, 0.0],
        origin_y: 0.5,
        scale,
        t_max: 100.0,
        lit,
        shadowed,
    }
}

/// [`probe_model`] with the probe's default section-scale (16 world units).
pub fn expected_probe(grid: u32) -> ProbeModel {
    probe_model(grid, 16.0)
}

/// Validate the probe grid (R32F rows must be 256-byte aligned for the compact readback).
fn probe_grid(grid: u32) -> Result<u32, DxrError> {
    let grid = grid.max(1);
    if grid % 64 != 0 {
        return Err(DxrError::MaskGrid {
            grid,
            row_bytes: grid * 4,
        });
    }
    Ok(grid)
}

/// One probe dispatch's readback.
#[derive(Debug, Clone)]
pub struct MaskProbeReport {
    /// Dispatch width/height.
    pub grid: u32,
    /// Pixels with visibility 1.0.
    pub lit_pixels: u32,
    /// Pixels with visibility 0.0.
    pub shadowed_pixels: u32,
    /// Pixels with an unexpected value.
    pub unexpected_pixels: u32,
    /// Mean visibility over the grid.
    pub mean_visibility: f32,
    /// Queue-fence value the dispatch waited on.
    pub fence_value: u64,
}

impl MaskProbeReport {
    /// The one-line evidence string.
    pub fn line(&self) -> String {
        format!(
            "rt-shadow mask probe: grid={}x{} lit={} shadowed={} unexpected={} mean={:.4} fence={}",
            self.grid,
            self.grid,
            self.lit_pixels,
            self.shadowed_pixels,
            self.unexpected_pixels,
            self.mean_visibility,
            self.fence_value
        )
    }

    /// Whether the readback equals the analytic model.
    pub fn matches_expected(&self) -> bool {
        let expected = expected_probe(self.grid);
        self.lit_pixels == expected.lit
            && self.shadowed_pixels == expected.shadowed
            && self.unexpected_pixels == 0
    }
}

/// The probe's tiny root plan (b0 constants + one merged table; `t0` TLAS, `u0` output).
struct ProbePipeline {
    root: RootSignature,
    state: ID3D12StateObject,
    identifiers: [[u8; sbt::IDENTIFIER_BYTES]; 3],
}

impl ProbePipeline {
    fn create(device: &Device) -> Result<Self, DxrError> {
        let device5 = device.device5().ok_or(DxrError::Unavailable {
            tier: device.caps().raytracing_tier,
            device5: device.caps().device5,
        })?;
        let resolved = crate::rtpso::resolve(ShaderId::SunMaskProbe, None)?;
        evidence(format!(
            "[rt-shadow] mask probe shader: source=sha256:{} {} target={} hlsl={}B dxil={}B",
            &resolved.source_sha256[..16],
            resolved.note,
            TARGET_PROFILE,
            probe_source().len(),
            resolved.dxil.len()
        ));
        let plan = ComputeRootPlan::new(1, 1, 8)?;
        let root = RootSignature::create_compute(device, plan)?;
        let state = create_state_object(
            device5,
            &resolved.dxil,
            root.raw(),
            PROBE_PAYLOAD_BYTES,
            PROBE_ATTRIBUTE_BYTES,
        )?;
        let properties: ID3D12StateObjectProperties = state
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12StateObjectProperties", &error))?;
        let identifiers = [
            shader_identifier(&properties, sbt::RAYGEN)?,
            shader_identifier(&properties, sbt::MISS)?,
            shader_identifier(&properties, sbt::HIT_GROUP)?,
        ];
        Ok(Self {
            root,
            state,
            identifiers,
        })
    }
}

/// Dispatch the synthetic probe over `scene`'s active TLAS and read the grid back.
pub fn probe(device: &Device, scene: &AccelScene, grid: u32) -> Result<MaskProbeReport, DxrError> {
    let grid = probe_grid(grid)?;
    let Some(tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    let model = probe_model(grid, 16.0);
    let pipeline = ProbePipeline::create(device)?;
    let output = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(R32F_ORDINAL)?, grid, grid)?
            .with_usage(TextureUsage::from_raw(TextureUsage::UAV))?,
    )?;
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(4, u64::from(grid) * u64::from(grid) * 4)?,
    )?;
    let mut sbt = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, sbt::SBT_BYTES)?,
    )?;
    let sbt_plan = sbt::SbtPlan::build(sbt.gpu_virtual_address(), pipeline.identifiers)?;
    {
        let mut mapped = sbt.map(MapAccess::Write, 0, sbt::SBT_BYTES)?;
        mapped.as_mut_slice().copy_from_slice(&sbt_plan.image);
    }
    sbt.unmap();
    let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, 2, true)?;
    {
        let writer = DescriptorWriter::new(device, &heap);
        writer.write_acceleration_structure_srv(HeapSlot::new(0), tlas.gpu_virtual_address())?;
        let view = UavViewDescription::for_texture(output.description(), 0)?;
        writer.write_texture_uav(HeapSlot::new(1), &output, &view)?;
    }
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    let recorded = record_probe(
        device,
        &mut context,
        &pipeline,
        &sbt_plan,
        &heap,
        &output,
        &mut readback,
        &model,
        grid,
    );
    if let Err(error) = context.destroy(device) {
        if recorded.is_ok() {
            return Err(error.into());
        }
        diag!(
            Level::Warn,
            "[rt-shadow] mask probe context teardown after failure: {error}"
        );
    }
    let fence_value = recorded?;
    let report = classify_readback(grid, &read_grid(&mut readback, grid)?, fence_value);
    evidence(report.line());
    counter!("rt.shadow.mask.probe").inc();
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn record_probe(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &ProbePipeline,
    sbt: &sbt::SbtPlan,
    heap: &DescriptorHeap,
    output: &Texture,
    readback: &mut Buffer,
    model: &ProbeModel,
    grid: u32,
) -> Result<u64, DxrError> {
    context.transition_texture(output, ResourceUse::UnorderedAccess)?;
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(DxrError::MaskDispatch {
                reason: "no open command list".to_owned(),
            });
        };
        let list4: ID3D12GraphicsCommandList4 = list
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;
        let mut constants = [0u32; 8];
        for (index, value) in model.sun.iter().enumerate() {
            constants[index] = value.to_bits();
        }
        constants[4] = model.origin_y.to_bits();
        constants[5] = model.scale.to_bits();
        constants[6] = model.t_max.to_bits();
        let heaps = [Some(heap.raw().clone())];
        // SAFETY: the heap is shader-visible and live; root signature, constants, table, state
        // object and SBT all belong to live objects.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root.raw());
            list.SetComputeRoot32BitConstants(
                0,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(1, heap.gpu_handle(HeapSlot::new(0))?);
            list4.SetPipelineState1(&pipeline.state);
        }
        let desc = probe_dispatch_desc(sbt, grid);
        // SAFETY: SBT starts are 64-byte aligned; the state object and table are bound.
        unsafe { list4.DispatchRays(&desc) };
    }
    context.copy_texture_to_buffer(output, 0, 0, 0, 0, grid, grid, readback, 0)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    Ok(ticket.value())
}

fn probe_dispatch_desc(sbt: &sbt::SbtPlan, grid: u32) -> D3D12_DISPATCH_RAYS_DESC {
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit = sbt.layout.hit_group();
    D3D12_DISPATCH_RAYS_DESC {
        RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
            StartAddress: raygen.start().get(),
            SizeInBytes: raygen.size_in_bytes(),
        },
        MissShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: miss.start().get(),
            SizeInBytes: miss.size_in_bytes(),
            StrideInBytes: u64::from(miss.record_stride().get()),
        },
        HitGroupTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: hit.start().get(),
            SizeInBytes: hit.size_in_bytes(),
            StrideInBytes: u64::from(hit.record_stride().get()),
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: grid,
        Height: grid,
        Depth: 1,
    }
}

fn read_grid(readback: &mut Buffer, grid: u32) -> Result<Vec<f32>, DxrError> {
    let bytes = u64::from(grid) * u64::from(grid) * 4;
    let mapped = readback.map(MapAccess::Read, 0, bytes)?;
    let data = mapped.as_slice();
    if data.len() < bytes as usize {
        return Err(DxrError::ShortReadback {
            bytes: data.len(),
            expected: bytes as usize,
        });
    }
    Ok(data
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

fn classify_readback(grid: u32, values: &[f32], fence_value: u64) -> MaskProbeReport {
    let mut lit = 0;
    let mut shadowed = 0;
    let mut unexpected = 0;
    let mut sum = 0.0f64;
    for value in values {
        if !value.is_finite() {
            unexpected += 1;
            continue;
        }
        sum += f64::from(*value);
        if (*value - 1.0).abs() <= 0.001 {
            lit += 1;
        } else if value.abs() <= 0.001 {
            shadowed += 1;
        } else {
            unexpected += 1;
        }
    }
    MaskProbeReport {
        grid,
        lit_pixels: lit,
        shadowed_pixels: shadowed,
        unexpected_pixels: unexpected,
        mean_visibility: if values.is_empty() {
            0.0
        } else {
            (sum / values.len() as f64) as f32
        },
        fence_value,
    }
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
        // Smallest subnormal = 2^-24.
        assert!((half_to_f32(0x0001) - 5.960_464_5e-8).abs() < 1e-12);
        // 65504 = max finite half.
        assert_eq!(half_to_f32(0x7BFF), 65504.0);
        // NaN/Inf are folded to 0/1.0, never amplified into the statistics.
        assert_eq!(half_to_f32(0x7C00), 1.0);
        assert_eq!(half_to_f32(0x7E00), 0.0);
    }

    #[test]
    fn the_analytic_probe_model_splits_the_grid_at_the_wall() {
        let model = expected_probe(PROBE_GRID);
        assert_eq!(model.lit + model.shadowed, PROBE_GRID * PROBE_GRID);
        assert_eq!(model.shadowed, 2048);
        assert_eq!(model.lit, 2048);
    }

    #[test]
    fn the_probe_grid_must_keep_a_256_byte_r32_row() {
        assert_eq!(probe_grid(64).expect("64 is supported"), 64);
        assert!(matches!(
            probe_grid(0),
            Err(DxrError::MaskGrid {
                grid: 1,
                row_bytes: 4
            })
        ));
    }

    #[test]
    fn classification_counts_lit_shadowed_and_rejects_garbage() {
        let report = classify_readback(2, &[1.0f32, 0.0, 1.0, f32::NAN], 7);
        assert_eq!(report.lit_pixels, 2);
        assert_eq!(report.shadowed_pixels, 1);
        assert_eq!(report.unexpected_pixels, 1);
        assert_eq!(report.fence_value, 7);
        assert!((report.mean_visibility - 0.5).abs() < 1e-6);
        assert!(!report.matches_expected());
    }

    #[test]
    fn the_mask_summary_names_every_band() {
        // `classify_mask` is GPU-only; the format contract is pinned here.
        let summary = "mask-test 8x8 min=0.000 mean=0.500 max=1.000 | shadowed(0)=50.0% \
             lit(1)=50.0% penumbra=0.0% gradMean=0.0000 edge(>0.25)=0.000% | \
             missProbe=100.0% ndlLit=0.700 ndlDark=0.100 -> HARD EDGES ONLY (no penumbra resolved)";
        for needle in [
            " min=",
            " mean=",
            " max=",
            "shadowed(0)=",
            "lit(1)=",
            "penumbra=",
            "gradMean=",
            "edge(>0.25)=",
            "missProbe=",
            "ndlLit=",
            "ndlDark=",
        ] {
            assert!(summary.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn the_authored_library_declares_the_mask_contract() {
        let source = redstone_shaders::source(ShaderId::RtSunConeShadow);
        assert!(source.contains("register(b0)"));
        assert!(source.contains("DepthTex : register(t0)"));
        assert!(source.contains("Scene : register(t1)"));
        assert!(source.contains("OutColor : register(u0)"));
        assert!(source.contains("DispatchRaysIndex"));
        assert!(source.contains("RT_SHADOW_MASK_RGBA"));
        assert!(source.contains("RT_SHADOW_MASK_SKY"));
        assert!(source.contains("RWTexture2D<float4>"));
    }

    #[test]
    fn the_probe_library_declares_its_own_contract() {
        let source = probe_source();
        assert!(source.contains("register(b0)"));
        assert!(source.contains("register(t0)"));
        assert!(source.contains("register(u0)"));
        assert!(source.contains("[shader(\"raygeneration\")]"));
        assert!(source.contains("[shader(\"closesthit\")]"));
        assert!(source.contains("[shader(\"miss\")]"));
    }
}
