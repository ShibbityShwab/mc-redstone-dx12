//! Offscreen path-tracing prototype: CPU layout/math/budget contracts + one DXR dispatch.
//!
//! This module is **not** wired to `redstone-native`, Java config, or the shipped default. It is
//! the smallest executable slice of the full-scene path-tracing design in
//! `docs/PATH-TRACING-PROTOTYPE-2026-12-14.md`:
//!
//! * [`PathTracePipeline`](crate::rtpso::PathTracePipeline) owns the RTPSO/root signature/SBT and
//!   the per-ring-set material + light buffers;
//! * [`dispatch`] binds the existing main/water TLASes and the four RGBA16F signal targets;
//! * [`PathTraceConstants`] is the exact 14-float4 cbuffer the HLSL reads;
//! * the `pub` math helpers are the CPU mirror used by tests for Fresnel/GGX/RNG/energy checks.
//!
//! The four outputs map to AMD FidelityFX Ray Regeneration 1.2.1's
//! `FFX_DENOISER_SIGNAL_{DIRECT,INDIRECT}_{DIFFUSE,SPECULAR}` signals. Wiring the four RR
//! dispatches, extending the G-buffer guides, and switching the client behind a new opt-in flag
//! are deliberately next-step work; see the design document.

#![allow(unsafe_code)] // DXR-only COM calls; each unsafe block carries a SAFETY note.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::StrideBytes;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::resource::{
    Buffer, ResourceUse, SrvViewDescription, Texture, UavViewDescription,
};
use redstone_gpu::{Device, GpuError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DISPATCH_RAYS_DESC, D3D12_GPU_VIRTUAL_ADDRESS_RANGE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE, ID3D12GraphicsCommandList4,
};
use windows::core::Interface;

use crate::accel::AccelScene;
use crate::dxr::DxrError;
use crate::rtpso::{
    PATH_TRACE_DESCRIPTORS, PATH_TRACE_MATERIAL_STRIDE, PATH_TRACE_ROOT_SRVS, PATH_TRACE_ROOT_UAVS,
    PATH_TRACE_ROOT_UNIFORMS, PathTracePipeline, descriptor_set, heap_slot,
};
use crate::stats::RGBA16F_ORDINAL;

/// Number of RGBA16F output targets (direct/indirect diffuse, direct/indirect specular).
pub const PATH_TRACE_OUTPUTS: usize = 4;
/// Bytes of one `PathTraceConstants` float4.
pub const CONSTANT_FLOAT4_FLOATS: usize = 4;
/// Number of float4 rows in `PathTraceConstants`.
pub const CONSTANT_FLOAT4_ROWS: usize = 14;
/// Total floats/dwords in `PathTraceConstants`.
pub const CONSTANT_FLOATS: usize = CONSTANT_FLOAT4_FLOATS * CONSTANT_FLOAT4_ROWS;
/// Size of `PathTraceConstants` in bytes (224; well under the 64-DWORD root-constant budget).
pub const CONSTANT_BYTES: usize = CONSTANT_FLOATS * 4;
/// `RT_PATH_LIGHT_MAX` in the prototype shader.
pub const PATH_TRACE_LIGHT_MAX: usize = 8;
/// Default indirect continuation count used by the CPU budget and `Default` constants.
pub const DEFAULT_MAX_BOUNCES: u32 = 2;
/// Default proxy material albedo (neutral stone-ish grey).
pub const DEFAULT_ALBEDO: [f32; 3] = [0.8, 0.8, 0.8];
/// Default proxy material perceptual roughness.
pub const DEFAULT_ROUGHNESS: f32 = 0.7;
/// Default dielectric F0.
pub const DEFAULT_F0: f32 = 0.04;
/// Default minimum perceptual roughness.
pub const DEFAULT_MIN_ROUGHNESS: f32 = 0.02;
/// Default lower/upper lobe selection probability.
pub const DEFAULT_MIN_P_SPEC: f32 = 0.05;
/// Default upper lobe selection probability.
pub const DEFAULT_MAX_P_SPEC: f32 = 0.95;
/// Default firefly/throughput clamp.
pub const DEFAULT_FIREFLY_CLAMP: f32 = 64.0;

static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_LOGGED: AtomicBool = AtomicBool::new(false);

/// The 224-byte cbuffer at `b0` of `rt_path_trace.hlsl`.
///
/// Each field is one `float4`; the field order is the cbuffer declaration order. The test
/// `constants_field_names_match_the_hlsl_contract` reads the shader source and checks every name.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathTraceConstants {
    /// `xy` = render size in pixels, `zw` = `1 / size`.
    pub viewport: [f32; 4],
    /// World-space camera position; `w` = 1.
    pub camera_pos: [f32; 4],
    /// Normalised camera right; `w` = tangent of half the horizontal FOV.
    pub camera_right: [f32; 4],
    /// Normalised camera up; `w` = tangent of half the vertical FOV.
    pub camera_up: [f32; 4],
    /// Normalised camera forward; `w` = frame index used to decorrelate path RNG.
    pub camera_forward: [f32; 4],
    /// Direction toward the sun; `w` = relative sun strength.
    pub sun_direction: [f32; 4],
    /// Sun radiance RGB; `w` = cosine of the sun-cone half-angle.
    pub sun_color: [f32; 4],
    /// Zenith sky RGB; `w` = strength.
    pub sky_zenith: [f32; 4],
    /// Horizon sky RGB; `w` = strength.
    pub sky_horizon: [f32; 4],
    /// `x` = max indirect continuations, `y` = ray tMax, `z` = firefly clamp, `w` = seed salt.
    pub path_params: [f32; 4],
    /// Default proxy albedo RGB; `w` = default perceptual roughness.
    pub surface_defaults: [f32; 4],
    /// `x` = dielectric F0, `y` = min roughness, `z`/`w` = pSpec clamp.
    pub surface_params: [f32; 4],
    /// `x` = material rows in the proxy buffer, `y` = block-light count, `z` = cloud strength
    /// (0 clear, 1 full; optional bounded procedural coverage), `w` reserved.
    pub counts: [f32; 4],
    /// `x` = grid cells per axis, `y` = cell size in blocks, `z` = cell cap, `w` = index base.
    pub light_params: [f32; 4],
}

impl Default for PathTraceConstants {
    fn default() -> Self {
        Self {
            viewport: [1.0, 1.0, 1.0, 1.0],
            camera_pos: [0.0, 0.0, 0.0, 1.0],
            camera_right: [1.0, 0.0, 0.0, 1.0],
            camera_up: [0.0, 1.0, 0.0, 1.0],
            camera_forward: [0.0, 0.0, 1.0, 0.0],
            sun_direction: [0.5, 0.8, 0.2, 1.0],
            sun_color: [1.0, 0.95, 0.85, 0.9999],
            sky_zenith: [0.15, 0.25, 0.45, 1.0],
            sky_horizon: [0.50, 0.60, 0.70, 1.0],
            path_params: [
                DEFAULT_MAX_BOUNCES as f32,
                128.0,
                DEFAULT_FIREFLY_CLAMP,
                0.0,
            ],
            surface_defaults: [
                DEFAULT_ALBEDO[0],
                DEFAULT_ALBEDO[1],
                DEFAULT_ALBEDO[2],
                DEFAULT_ROUGHNESS,
            ],
            surface_params: [
                DEFAULT_F0,
                DEFAULT_MIN_ROUGHNESS,
                DEFAULT_MIN_P_SPEC,
                DEFAULT_MAX_P_SPEC,
            ],
            counts: [0.0, 0.0, 0.0, 0.0],
            light_params: [16.0, 8.0, 24.0, 4096.0],
        }
    }
}

impl PathTraceConstants {
    /// Row-major float view in cbuffer order.
    pub fn to_floats(&self) -> [f32; CONSTANT_FLOATS] {
        let rows = [
            self.viewport,
            self.camera_pos,
            self.camera_right,
            self.camera_up,
            self.camera_forward,
            self.sun_direction,
            self.sun_color,
            self.sky_zenith,
            self.sky_horizon,
            self.path_params,
            self.surface_defaults,
            self.surface_params,
            self.counts,
            self.light_params,
        ];
        let mut out = [0.0f32; CONSTANT_FLOATS];
        for (row, values) in rows.iter().enumerate() {
            out[row * 4..row * 4 + 4].copy_from_slice(values);
        }
        out
    }

    /// Little-endian cbuffer bytes ready for an upload buffer / root CBV.
    pub fn to_bytes(&self) -> [u8; CONSTANT_BYTES] {
        let mut out = [0u8; CONSTANT_BYTES];
        for (slot, value) in self.to_floats().iter().enumerate() {
            out[slot * 4..slot * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    /// Set the render size and its reciprocals.
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        self.viewport = [w, h, 1.0 / w, 1.0 / h];
    }

    /// Set the proxy-material and block-light counts the shader will see.
    pub fn set_counts(&mut self, materials: u32, lights: u32) {
        self.counts[0] = materials as f32;
        self.counts[1] = lights as f32;
    }
}

/// The four output targets. They must be render-resolution RGBA16F textures.
#[derive(Clone, Copy)]
pub struct PathTraceTargets<'a> {
    /// `u0`: direct diffuse radiance (sun + block-light NEE at the primary hit).
    pub direct_diffuse: &'a Texture,
    /// `u1`: indirect diffuse radiance (paths whose first continuation lobe is diffuse).
    pub indirect_diffuse: &'a Texture,
    /// `u2`: direct specular radiance (GGX NEE at the primary hit).
    pub direct_specular: &'a Texture,
    /// `u3`: indirect specular radiance (paths whose first continuation lobe is specular).
    pub indirect_specular: &'a Texture,
}

impl<'a> PathTraceTargets<'a> {
    /// Outputs in `u0..u3` bind order.
    pub fn all(&self) -> [&'a Texture; PATH_TRACE_OUTPUTS] {
        [
            self.direct_diffuse,
            self.indirect_diffuse,
            self.direct_specular,
            self.indirect_specular,
        ]
    }
}

/// Record the offscreen path-trace dispatch on the caller's open list.
///
/// Preconditions are typed errors, mirroring the existing water-reflection pass: no main TLAS,
/// no water TLAS, closed list, empty size, or a non-RGBA16F output. Every output is transitioned
/// to `UNORDERED_ACCESS` before the dispatch and back to `SHADER_RESOURCE` after it, so a later
/// compute pass can consume the signals.
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &PathTracePipeline,
    scene: &AccelScene,
    targets: PathTraceTargets<'_>,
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
    let Some(main_tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    let Some(water_tlas) = scene.active_water_tlas() else {
        return Err(DxrError::NoWaterTlas);
    };
    if width == 0 || height == 0 {
        return Err(DxrError::MaskDispatch {
            reason: format!("dispatch size {width}x{height} is empty"),
        });
    }
    for (what, texture) in [
        ("direct diffuse", targets.direct_diffuse),
        ("indirect diffuse", targets.indirect_diffuse),
        ("direct specular", targets.direct_specular),
        ("indirect specular", targets.indirect_specular),
    ] {
        if texture.description().format().ordinal() != RGBA16F_ORDINAL {
            return Err(DxrError::MaskDispatch {
                reason: format!("path-trace {what} target is not RGBA16F"),
            });
        }
        if texture.description().width() != width || texture.description().height() != height {
            return Err(DxrError::MaskDispatch {
                reason: format!(
                    "path-trace {what} target {}x{} does not match dispatch {width}x{height}",
                    texture.description().width(),
                    texture.description().height()
                ),
            });
        }
    }

    let set = descriptor_set(context);
    {
        let writer = DescriptorWriter::new(device, pipeline.heap());
        writer.write_acceleration_structure_srv(
            heap_slot(set, 0, PATH_TRACE_DESCRIPTORS),
            main_tlas.gpu_virtual_address(),
        )?;
        writer.write_acceleration_structure_srv(
            heap_slot(set, 1, PATH_TRACE_DESCRIPTORS),
            water_tlas.gpu_virtual_address(),
        )?;
        let materials_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_MATERIAL_STRIDE as u32)?,
            0,
            pipeline.materials(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 2, PATH_TRACE_DESCRIPTORS),
            pipeline.materials(set),
            &materials_view,
        )?;
        let lights_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(16)?,
            0,
            pipeline.lights(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 3, PATH_TRACE_DESCRIPTORS),
            pipeline.lights(set),
            &lights_view,
        )?;
        let grid_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(4)?,
            0,
            pipeline.grid(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 4, PATH_TRACE_DESCRIPTORS),
            pipeline.grid(set),
            &grid_view,
        )?;
        let material_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(4)?,
            0,
            pipeline.material_data().size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 5, PATH_TRACE_DESCRIPTORS),
            pipeline.material_data(),
            &material_view,
        )?;
        let entity_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(16)?,
            0,
            pipeline.entity_boxes(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 6, PATH_TRACE_DESCRIPTORS),
            pipeline.entity_boxes(set),
            &entity_view,
        )?;
        for (index, texture) in targets.all().iter().enumerate() {
            let view = UavViewDescription::for_texture(texture.description(), 0)?;
            writer.write_texture_uav(
                heap_slot(set, 7 + index as u32, PATH_TRACE_DESCRIPTORS),
                texture,
                &view,
            )?;
        }
    }

    let outputs = targets.all();
    for texture in outputs {
        context.transition_texture(texture, ResourceUse::UnorderedAccess)?;
    }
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
        // SAFETY: the descriptor heap is shader-visible and live; root signature, SBT and state
        // object belong to `pipeline`; the CBV is the caller's uniform-ring slot; all four output
        // textures are live and were transitioned to UNORDERED_ACCESS above.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root());
            list.SetComputeRootConstantBufferView(
                PATH_TRACE_ROOT_UNIFORMS,
                uniforms.gpu_virtual_address() + u64::from(uniform_offset),
            );
            list.SetComputeRootDescriptorTable(
                PATH_TRACE_ROOT_SRVS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 0, PATH_TRACE_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                PATH_TRACE_ROOT_UAVS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 7, PATH_TRACE_DESCRIPTORS))?,
            );
            list4.SetPipelineState1(pipeline.state());
        }
        let desc = dispatch_desc(pipeline, width, height);
        // SAFETY: SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object and
        // the descriptor tables are bound above.
        unsafe { list4.DispatchRays(&desc) };
    }
    for texture in targets.all() {
        context.transition_texture(texture, ResourceUse::ShaderRead)?;
    }

    let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let stats = scene.stats();
    if !FIRST_LOGGED.swap(true, Ordering::Relaxed) {
        evidence(format!(
            "[rt-path-trace] dispatch ok: {width}x{height} tlasSlot={} waterSlot={} outputs={} \
             (direct/indirect diffuse + direct/indirect specular; RGBA16F; offscreen prototype)",
            stats.tlas_slot, stats.water_tlas_slot, PATH_TRACE_OUTPUTS
        ));
    } else if n % 600 == 0 {
        evidence(format!(
            "[rt-path-trace] ok #{n}: {width}x{height} tlasSlot={} waterSlot={}",
            stats.tlas_slot, stats.water_tlas_slot
        ));
    }
    counter!("rt.path_trace.dispatch").inc();
    Ok(())
}

fn dispatch_desc(
    pipeline: &PathTracePipeline,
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
// CPU mirror of the shader's sampling math (unit-tested energy/sanity checks)
// ---------------------------------------------------------------------------

/// Schlick Fresnel with scalar dielectric F0.
pub fn fresnel_schlick(f0: f32, cos_theta: f32) -> f32 {
    let m = (1.0 - cos_theta).clamp(0.0, 1.0);
    let m2 = m * m;
    f0 + (1.0 - f0) * m2 * m2 * m
}

/// Dielectric transport constants mirrored from `rt_path_trace.hlsl`.
pub const WATER_IOR: f32 = 1.33;
pub const GLASS_IOR: f32 = 1.50;
pub const WATER_ABSORPTION: [f32; 3] = [0.55, 0.22, 0.12];
pub const GLASS_ABSORPTION: [f32; 3] = [0.04, 0.035, 0.03];
pub const WATER_MAX_THICKNESS: f32 = 6.0;
pub const GLASS_MAX_THICKNESS: f32 = 1.0;

/// Dielectric normal-incidence reflectance `((n-1)/(n+1))^2`.
pub fn dielectric_f0(ior: f32) -> f32 {
    let r = (ior - 1.0) / (ior + 1.0);
    r * r
}

/// Snell refraction for incident direction `i` toward normal `n` facing against `i`, with
/// `eta = n_from / n_to` (entering water from air is `1/WATER_IOR`). Returns `None` on total
/// internal reflection. Mirrors the shader's `RefractDirection`.
pub fn refract_direction(i: [f32; 3], n: [f32; 3], eta: f32) -> Option<[f32; 3]> {
    let cos_i = (-dot(n, i)).clamp(-1.0, 1.0);
    let k = 1.0 - eta * eta * (1.0 - cos_i * cos_i);
    if k < 0.0 {
        return None;
    }
    let scale = eta * cos_i - k.sqrt();
    Some(normalize([
        eta * i[0] + scale * n[0],
        eta * i[1] + scale * n[1],
        eta * i[2] + scale * n[2],
    ]))
}

/// Beer-Lambert bounded absorption: `radiance * exp(-sigma * clamp(distance, 0, max))`.
pub fn absorb_through(
    radiance: [f32; 3],
    distance: f32,
    sigma: [f32; 3],
    max_thickness: f32,
) -> [f32; 3] {
    let d = distance.clamp(0.0, max_thickness);
    [
        radiance[0] * (-sigma[0] * d).exp(),
        radiance[1] * (-sigma[1] * d).exp(),
        radiance[2] * (-sigma[2] * d).exp(),
    ]
}

/// CPU mirror of the shader's scoped dynamic entity proxy AABB slab intersection.
pub fn ray_aabb_intersect(
    origin: [f32; 3],
    dir: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
    t_min: f32,
    t_max: f32,
) -> Option<f32> {
    slab_interval(origin, dir, min, max, t_min, t_max)
}

fn slab_interval(
    origin: [f32; 3],
    dir: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
    t_min: f32,
    t_max: f32,
) -> Option<f32> {
    let mut t_near = t_min;
    let mut t_far = t_max;
    for axis in 0..3 {
        let d = if dir[axis].abs() < 1.0e-6 {
            if dir[axis] >= 0.0 { 1.0e-6 } else { -1.0e-6 }
        } else {
            dir[axis]
        };
        let inv = 1.0 / d;
        let a = (min[axis] - origin[axis]) * inv;
        let b = (max[axis] - origin[axis]) * inv;
        t_near = t_near.max(a.min(b));
        t_far = t_far.min(a.max(b));
        if t_near > t_far {
            return None;
        }
    }
    if t_near > 0.0 { Some(t_near) } else { None }
}

// --- CPU mirror of the procedural sky in rt_path_trace.hlsl -------------------------------

fn sky_frac(value: f32) -> f32 {
    value - value.floor()
}

fn sky_hash(p: [f32; 2]) -> f32 {
    let mut x = sky_frac(p[0] * 123.34);
    let mut y = sky_frac(p[1] * 456.21);
    let d = x * (x + 45.32) + y * (y + 45.32);
    x += d;
    y += d;
    sky_frac(x * y)
}

fn sky_value_noise(p: [f32; 2]) -> f32 {
    let ix = p[0].floor();
    let iy = p[1].floor();
    let fx = p[0] - ix;
    let fy = p[1] - iy;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let a = sky_hash([ix, iy]);
    let b = sky_hash([ix + 1.0, iy]);
    let c = sky_hash([ix, iy + 1.0]);
    let d = sky_hash([ix + 1.0, iy + 1.0]);
    let top = a + (b - a) * ux;
    let bottom = c + (d - c) * ux;
    top + (bottom - top) * uy
}

fn sky_fbm(mut p: [f32; 2]) -> f32 {
    let mut value = 0.0f32;
    let mut amplitude = 0.5f32;
    for _ in 0..4 {
        value += amplitude * sky_value_noise(p);
        p = [p[0] * 2.03 + 17.1, p[1] * 2.03 + 9.2];
        amplitude *= 0.5;
    }
    value
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// CPU mirror of `SkyRadiance(dir)`: Rayleigh-like gradient, bounded sun disk/halo and optional
/// deterministic clouds driven by `counts[2]` (cloud strength). Final channels are clamped to
/// `[0, 32]` exactly like the shader.
pub fn sky_radiance(dir: [f32; 3], constants: &PathTraceConstants) -> [f32; 3] {
    let d = normalize(dir);
    let zenith = [
        constants.sky_zenith[0] * constants.sky_zenith[3],
        constants.sky_zenith[1] * constants.sky_zenith[3],
        constants.sky_zenith[2] * constants.sky_zenith[3],
    ];
    let horizon = [
        constants.sky_horizon[0] * constants.sky_horizon[3],
        constants.sky_horizon[1] * constants.sky_horizon[3],
        constants.sky_horizon[2] * constants.sky_horizon[3],
    ];
    let up = d[1].clamp(0.0, 1.0);
    let horizon_weight = (1.0 - up).powf(3.0);
    let mut sky = [
        zenith[0] + (horizon[0] - zenith[0]) * horizon_weight,
        zenith[1] + (horizon[1] - zenith[1]) * horizon_weight,
        zenith[2] + (horizon[2] - zenith[2]) * horizon_weight,
    ];
    if d[1] < 0.0 {
        let factor = 1.0 + (0.25 - 1.0) * (-d[1]).clamp(0.0, 1.0);
        for c in &mut sky {
            *c *= factor;
        }
    }
    let sun_dir = normalize([
        constants.sun_direction[0],
        constants.sun_direction[1],
        constants.sun_direction[2],
    ]);
    let cos_sun = dot(d, sun_dir).clamp(0.0, 1.0);
    let cos_radius = constants.sun_color[3].clamp(0.0, 1.0);
    let disk = smoothstep(cos_radius - 0.0004, cos_radius + 0.0004, cos_sun);
    let tight_halo = cos_sun.powf(300.0) * 0.35;
    let broad_halo = cos_sun.powf(12.0) * 0.12;
    let sun_visible = (sun_dir[1] * 4.0).clamp(0.0, 1.0);
    let sun_scale =
        constants.sun_direction[3] * (disk * 1.6 + tight_halo + broad_halo) * sun_visible;
    for channel in 0..3 {
        sky[channel] += constants.sun_color[channel] * sun_scale;
    }
    let cloud_strength = constants.counts[2].clamp(0.0, 1.0);
    if cloud_strength > 0.0 && d[1] > 0.0 {
        let inv_y = 1.35 / d[1].max(0.08);
        let cloud_uv = [d[0] * inv_y + 3.1, d[2] * inv_y + 1.7];
        let density = sky_fbm(cloud_uv);
        let coverage = smoothstep(0.50, 0.78, density);
        let horizon_fade = smoothstep(0.02, 0.22, d[1]);
        let lit = (density * 1.2f32).clamp(0.0, 1.0);
        let cloud_color = [
            0.55 + (0.95 - 0.55) * lit + constants.sun_color[0] * 0.15 * cos_sun,
            0.58 + (0.94 - 0.58) * lit + constants.sun_color[1] * 0.15 * cos_sun,
            0.64 + (0.90 - 0.64) * lit + constants.sun_color[2] * 0.15 * cos_sun,
        ];
        let mix = coverage * horizon_fade * cloud_strength * 0.85;
        for channel in 0..3 {
            sky[channel] = sky[channel] + (cloud_color[channel] - sky[channel]) * mix;
        }
    }
    [
        sky[0].clamp(0.0, 32.0),
        sky[1].clamp(0.0, 32.0),
        sky[2].clamp(0.0, 32.0),
    ]
}

fn ggx_alpha(roughness: f32) -> f32 {
    (roughness * roughness).max(1e-4)
}

/// Isotropic GGX NDF. `roughness` is perceptual; the shader's `DistributionGgx` receives
/// `alpha = roughness^2` and squares it again internally, matching this function.
pub fn ggx_distribution(ndoth: f32, roughness: f32) -> f32 {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let ndoth = ndoth.max(0.0);
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    a2 / (std::f32::consts::PI * denom * denom).max(1e-8)
}

/// Smith G1 for GGX, matching the shader's alpha convention.
pub fn smith_g1(ndotx: f32, roughness: f32) -> f32 {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let ndotx = ndotx.max(0.0);
    (2.0 * ndotx) / (ndotx + (a2 + (1.0 - a2) * ndotx * ndotx).sqrt()).max(1e-8)
}

/// Smith separable G2.
pub fn smith_g2(ndotv: f32, ndotl: f32, roughness: f32) -> f32 {
    smith_g1(ndotv, roughness) * smith_g1(ndotl, roughness)
}

/// GGX direct specular evaluated with an explicit `N·H`.
pub fn direct_specular_ndoth(
    ndotv: f32,
    ndotl: f32,
    ndoth: f32,
    vdoth: f32,
    roughness: f32,
    f0: f32,
) -> f32 {
    if ndotv <= 0.0 || ndotl <= 0.0 {
        return 0.0;
    }
    let d = ggx_distribution(ndoth, roughness);
    let f = fresnel_schlick(f0, vdoth);
    let g = smith_g2(ndotv, ndotl, roughness);
    d * f * g / (4.0 * ndotv * ndotl).max(1e-6)
}

/// PDF of the NDF-sampled GGX reflection direction with respect to solid angle around L.
pub fn ggx_reflection_pdf(ndoth: f32, vdoth: f32, roughness: f32) -> f32 {
    if vdoth <= 1e-6 || ndoth <= 0.0 {
        return 0.0;
    }
    ggx_distribution(ndoth, roughness) * ndoth / (4.0 * vdoth)
}

/// PCG32-style hash advance used by the prototype (exact shader mirror).
pub fn pcg_next(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((*state >> ((*state >> 28) + 4)) ^ *state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

/// Uniform float in `[0,1)` from 24 high bits of `pcg_next`.
pub fn pcg_rand(state: &mut u32) -> f32 {
    (pcg_next(state) >> 8) as f32 * (1.0 / 16_777_216.0)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = dot(v, v).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}

fn tangent_frame(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let helper = if n[1].abs() < 0.999 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t = normalize(cross(helper, n));
    let b = cross(n, t);
    (t, b)
}

/// CPU mirror of the shader's NDF-sampled GGX half vector.
pub fn sample_ggx_half_vector(n: [f32; 3], roughness: f32, u1: f32, u2: f32) -> [f32; 3] {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let cos_theta = ((1.0 - u1) / (1.0 + (a2 - 1.0) * u1).max(1e-6))
        .clamp(0.0, 1.0)
        .sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).clamp(0.0, 1.0).sqrt();
    let phi = 2.0 * std::f32::consts::PI * u2;
    let (t, b) = tangent_frame(n);
    normalize([
        t[0] * phi.cos() * sin_theta + b[0] * phi.sin() * sin_theta + n[0] * cos_theta,
        t[1] * phi.cos() * sin_theta + b[1] * phi.sin() * sin_theta + n[1] * cos_theta,
        t[2] * phi.cos() * sin_theta + b[2] * phi.sin() * sin_theta + n[2] * cos_theta,
    ])
}

/// CPU mirror of the GGX lobe throughput for one continuation ray.
///
/// Returns `(L, weight)` or `None` when the sample falls below the surface. `view` points from
/// the surface toward the previous vertex (the shader's `V`).
pub fn ggx_sample_direction(
    n: [f32; 3],
    view: [f32; 3],
    roughness: f32,
    f0: f32,
    u1: f32,
    u2: f32,
) -> Option<([f32; 3], f32)> {
    let h = sample_ggx_half_vector(n, roughness, u1, u2);
    let ndotv = dot(n, view).max(0.0);
    let vdoth = dot(view, h).max(0.0);
    let ndoth = dot(n, h).max(0.0);
    if ndotv <= 0.0 || vdoth <= 0.0 || ndoth <= 1e-5 {
        return None;
    }
    let incoming = [-view[0], -view[1], -view[2]];
    let dh = dot(incoming, h);
    let l = normalize([
        incoming[0] - 2.0 * dh * h[0],
        incoming[1] - 2.0 * dh * h[1],
        incoming[2] - 2.0 * dh * h[2],
    ]);
    let ndotl = dot(n, l);
    if ndotl <= 0.0 {
        return None;
    }
    let g = smith_g2(ndotv, ndotl, roughness);
    let f = fresnel_schlick(f0, vdoth);
    let weight = f * g * vdoth / (ndotv * ndoth).max(1e-6);
    Some((l, weight))
}

/// CPU mirror of `BlockFaceNormal` for tests and the design doc.
pub fn block_face_normal(point: [f32; 3], incoming_direction: [f32; 3]) -> [f32; 3] {
    let q = [
        point[0] - point[0].floor(),
        point[1] - point[1].floor(),
        point[2] - point[2].floor(),
    ];
    let edge = [
        q[0].min(1.0 - q[0]),
        q[1].min(1.0 - q[1]),
        q[2].min(1.0 - q[2]),
    ];
    let mut n = [0.0f32; 3];
    if edge[0] <= edge[1] && edge[0] <= edge[2] {
        n[0] = if q[0] < 0.5 { -1.0 } else { 1.0 };
    } else if edge[1] <= edge[2] {
        n[1] = if q[1] < 0.5 { -1.0 } else { 1.0 };
    } else {
        n[2] = if q[2] < 0.5 { -1.0 } else { 1.0 };
    }
    if dot(n, incoming_direction) > 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    n
}

/// CPU worst-case ray/output budget for one frame of the prototype.
///
/// Per primary pixel: two TLAS intersections (opaque + water), then `max_bounces`
/// continuation rays. Every visited vertex (`max_bounces + 1`, including the primary hit)
/// issues one sun-cone ray and up to `min(light_count, 8)` block-light shadow rays. This is an
/// upper bound; sky pixels and early terminations issue fewer rays. It is arithmetic, not a
/// measurement of RX 9070 XT throughput.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathTraceBudget {
    /// Internal render width.
    pub width: u32,
    /// Internal render height.
    pub height: u32,
    /// Indirect continuation count (`PathParams.x`).
    pub max_bounces: u32,
    /// Block lights present in the grid.
    pub light_count: u32,
}

impl PathTraceBudget {
    /// Pixel count.
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// Four RGBA16F outputs (8 B each) at the internal resolution.
    pub fn output_bytes(&self) -> u64 {
        self.pixels() * PATH_TRACE_OUTPUTS as u64 * 8
    }

    /// Shadow rays per visited vertex (one sun + capped block lights).
    pub fn shadow_rays_per_vertex(&self) -> u64 {
        1 + u64::from(self.light_count.min(PATH_TRACE_LIGHT_MAX as u32))
    }

    /// Worst-case rays per pixel (2 primary intersections + continuations + shadow rays).
    pub fn rays_per_pixel(&self) -> u64 {
        2 + u64::from(self.max_bounces)
            + u64::from(self.max_bounces + 1) * self.shadow_rays_per_vertex()
    }

    /// Worst-case total rays for one frame.
    pub fn rays_per_frame(&self) -> u64 {
        self.pixels() * self.rays_per_pixel()
    }

    /// Rays per second needed to sustain `fps`.
    pub fn rays_per_second(&self, fps: f64) -> f64 {
        self.rays_per_frame() as f64 * fps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_block_is_fourteen_float4s_and_encodes_little_endian() {
        assert_eq!(CONSTANT_FLOAT4_ROWS, 14);
        assert_eq!(CONSTANT_FLOATS, 56);
        assert_eq!(CONSTANT_BYTES, 224);
        assert_eq!(std::mem::size_of::<PathTraceConstants>(), CONSTANT_BYTES);
        let mut constants = PathTraceConstants::default();
        constants.set_viewport(1280, 720);
        constants.set_counts(7, 3);
        assert_eq!(
            constants.viewport,
            [1280.0, 720.0, 1.0 / 1280.0, 1.0 / 720.0]
        );
        assert_eq!(constants.counts, [7.0, 3.0, 0.0, 0.0]);
        let floats = constants.to_floats();
        assert_eq!(floats[0..4], constants.viewport);
        assert_eq!(floats[52..56], constants.light_params);
        let bytes = constants.to_bytes();
        for (index, value) in floats.iter().enumerate() {
            assert_eq!(&bytes[index * 4..index * 4 + 4], &value.to_le_bytes());
        }
    }

    #[test]
    fn constants_field_names_match_the_hlsl_contract() {
        let source =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for name in [
            "PathTraceConstants",
            "Viewport",
            "CameraPos",
            "CameraRight",
            "CameraUp",
            "CameraForward",
            "SunDirection",
            "SunColor",
            "SkyZenith",
            "SkyHorizon",
            "PathParams",
            "SurfaceDefaults",
            "SurfaceParams",
            "Counts",
            "LightParams",
        ] {
            assert!(source.contains(name), "shader missing cbuffer field {name}");
        }
        for binding in [
            "RaytracingAccelerationStructure Scene : register(t0);",
            "RaytracingAccelerationStructure WaterScene : register(t1);",
            "StructuredBuffer<float4> Materials : register(t2);",
            "StructuredBuffer<float4> LightData : register(t3);",
            "StructuredBuffer<uint> LightGrid : register(t4);",
            "StructuredBuffer<uint> MaterialData : register(t5);",
            "StructuredBuffer<float4> EntityBoxes : register(t6);",
            "bool IntersectEntityBoxes(",
            "const uint count = min((uint)max(EntityBoxes[0].x, 0.0), 32u);",
            "if (useEntity)",
            "float SkyValueNoise(float2 p)",
            "float SkyFbm(float2 p)",
            "const float disk = smoothstep(cosRadius - 0.0004, cosRadius + 0.0004, cosSun);",
            "const float cloudStrength = saturate(Counts.z);",
            "RWTexture2D<float4> OutDirectDiffuse : register(u0);",
            "RWTexture2D<float4> OutIndirectDiffuse : register(u1);",
            "RWTexture2D<float4> OutDirectSpecular : register(u2);",
            "RWTexture2D<float4> OutIndirectSpecular : register(u3);",
        ] {
            assert!(
                source.contains(binding),
                "shader missing binding: {binding}"
            );
        }
        assert!(source.contains("[shader(\"raygeneration\")]\nvoid PathTraceRayGen()"));
        assert!(source.contains("instance = InstanceID() + 1u"));
        assert!(source.contains("payload.t = -1.0"));
        assert!(source.contains("bounce < maxBounces"));
        assert!(source.contains("LookupLabPbrAlbedo(P, blockAlbedo, blockFlags)"));
        assert!(source.contains("flagsOffset = MaterialData[8]"));
        assert!(source.contains("roughnessCode = (blockFlags >> 8u)"));
        assert!(source.contains("metalCode = (blockFlags >> 16u)"));
        assert!(source.contains("emissiveCode = (blockFlags >> 20u)"));
        assert!(source.contains("directDiffuse += emission"));
        for token in [
            "static const float WATER_IOR = 1.33;",
            "static const float GLASS_IOR = 1.50;",
            "bool RefractDirection(",
            "float3 AbsorbThrough(",
            "const bool isGlass = hasBlock && ((blockFlags & 4u) != 0u);",
            "directDiffuse += (1.0 - F) * radiance;",
            "directSpecular += F * radiance;",
            "PathPayload exitHit;",
            "exitOrigin = Pe - Ne * RT_PATH_BIAS;",
            "exitOrigin = Pe + Ne * RT_PATH_BIAS;",
            "exitDistance += exitHit.t;",
            "internalBounce < 2",
            "radiance = AbsorbThrough(radiance, exitDistance, sigma, maxThickness);",
        ] {
            assert!(
                source.contains(token),
                "shader missing dielectric transport token: {token}"
            );
        }
    }

    #[test]
    fn the_prototype_is_opt_in_and_explicit() {
        let pipeline_source = include_str!("rtpso.rs");
        // This is the Rust native crate under renderer/crates/native, not the deleted C++ tree.
        // Read at runtime so the static no-native-build-input gate stays clean.
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        let native_state = native_state.as_str();
        assert!(pipeline_source.contains("pub struct PathTracePipeline"));
        // Stage-A wired the pipeline through the native bridge and a second ABI-v2 export; it is
        // still opt-in because Java calls the export only while rt_path_trace=1 and the pipeline
        // is created lazily inside ensure_path_trace_pipeline.
        assert!(native_state.contains("ensure_path_trace_pipeline"));
        assert!(native_state.contains("rt_dispatch_path_trace"));
        assert!(pipeline_source.contains("pub fn upload_material_snapshot"));
    }

    #[test]
    fn fresnel_schlick_has_the_expected_endpoints_and_is_monotonic() {
        assert_eq!(fresnel_schlick(0.04, 1.0), 0.04);
        assert!((fresnel_schlick(0.04, 0.0) - 1.0).abs() < 1e-6);
        let mut previous = fresnel_schlick(0.04, 0.0);
        for step in 1..=100 {
            let cos_theta = step as f32 / 100.0;
            let value = fresnel_schlick(0.04, cos_theta);
            assert!(value <= previous + 1e-6 && value >= 0.04 - 1e-6);
            previous = value;
        }
    }

    #[test]
    fn dielectric_fresnel_and_snell_refraction_follow_expected_bounds() {
        let water = dielectric_f0(WATER_IOR);
        let glass = dielectric_f0(GLASS_IOR);
        assert!((water - 0.02006).abs() < 1.0e-4);
        assert!((glass - 0.04).abs() < 1.0e-5);
        assert!(water < glass);

        let normal = refract_direction([0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 1.0 / WATER_IOR)
            .expect("normal incidence must refract");
        assert!((normal[0]).abs() < 1.0e-6);
        assert!((normal[1] + 1.0).abs() < 1.0e-5);
        assert!((dot(normal, normal) - 1.0).abs() < 1.0e-5);

        // 45 degrees in air -> sin(theta_t) = sin(45deg) / 1.33; direction stays downward.
        let incident = normalize([1.0, -1.0, 0.0]);
        let refracted = refract_direction(incident, [0.0, 1.0, 0.0], 1.0 / WATER_IOR)
            .expect("below the critical angle must refract");
        let expected_sin = (0.5_f32).sqrt() / WATER_IOR;
        assert!((refracted[0] - expected_sin).abs() < 1.0e-5);
        assert!(refracted[1] < 0.0);
        assert!((dot(refracted, refracted) - 1.0).abs() < 1.0e-5);

        // Water -> air above the critical angle (sin > 1/1.33): total internal reflection.
        let steep_exit = normalize([0.866, 0.5, 0.0]);
        assert!(refract_direction(steep_exit, [0.0, -1.0, 0.0], WATER_IOR).is_none());
        // Just below the critical angle still refracts.
        let shallow_exit = normalize([0.5, 0.866, 0.0]);
        assert!(refract_direction(shallow_exit, [0.0, -1.0, 0.0], WATER_IOR).is_some());
    }

    #[test]
    fn beer_lambert_absorption_is_per_channel_positive_and_bounded() {
        let white = [1.0_f32, 1.0, 1.0];
        let water = absorb_through(white, 2.0, WATER_ABSORPTION, WATER_MAX_THICKNESS);
        assert!(
            water[0] < water[1] && water[1] < water[2],
            "red absorbs fastest"
        );
        assert!(water[0] > 0.0 && water[2] <= 1.0);
        assert_eq!(
            absorb_through([2.0, 3.0, 4.0], 0.0, WATER_ABSORPTION, WATER_MAX_THICKNESS),
            [2.0, 3.0, 4.0]
        );

        // Distances beyond the medium maximum give the same bounded result as the maximum.
        let far = absorb_through(white, 100.0, WATER_ABSORPTION, WATER_MAX_THICKNESS);
        let at_max = absorb_through(
            white,
            WATER_MAX_THICKNESS,
            WATER_ABSORPTION,
            WATER_MAX_THICKNESS,
        );
        for channel in 0..3 {
            assert!((far[channel] - at_max[channel]).abs() < 1.0e-6);
            assert!(far[channel] > 0.0);
        }
        // Negative distance clamps to zero attenuation.
        assert_eq!(
            absorb_through(white, -5.0, WATER_ABSORPTION, WATER_MAX_THICKNESS),
            white
        );
        // Thin glass is nearly clear across the visible range.
        let glass = absorb_through(
            white,
            GLASS_MAX_THICKNESS,
            GLASS_ABSORPTION,
            GLASS_MAX_THICKNESS,
        );
        assert!(glass[0] > 0.95 && glass[1] > 0.95 && glass[2] > 0.95);
    }

    #[test]
    fn parallel_slab_exit_restores_the_incident_direction_and_tir_is_reported() {
        // A ray entering and exiting opposite parallel glass faces must leave parallel to its
        // incident direction. Entry is air -> glass eta = 1/1.5; exit is glass -> air eta = 1.5
        // with the exit normal facing against the inside ray.
        let incident = normalize([0.6, -0.8, 0.0]);
        let inside = refract_direction(incident, [0.0, 1.0, 0.0], 1.0 / GLASS_IOR)
            .expect("entry must refract into glass");
        assert!(inside[1] < 0.0);
        let outside = refract_direction(inside, [0.0, 1.0, 0.0], GLASS_IOR)
            .expect("exit below critical angle must refract into air");
        assert!((outside[0] - incident[0]).abs() < 1.0e-5);
        assert!((outside[1] - incident[1]).abs() < 1.0e-5);
        assert!((dot(outside, outside) - 1.0).abs() < 1.0e-5);

        // 60 degrees from the inside normal exceeds glass->air critical angle (sin > 1/1.5).
        let inside_steep = normalize([0.866, -0.5, 0.0]);
        assert!(refract_direction(inside_steep, [0.0, 1.0, 0.0], GLASS_IOR).is_none());
    }

    #[test]
    fn entity_proxy_aabb_intersection_returns_nearest_front_hit_and_rejects_misses() {
        let origin = [0.0_f32, 0.0, -4.0];
        let min = [-1.0_f32, -1.0, -1.0];
        let max = [1.0_f32, 1.0, 1.0];
        let hit = ray_aabb_intersect(origin, [0.0, 0.0, 1.0], min, max, 0.1, 100.0)
            .expect("ray through the box center must hit");
        assert!((hit - 3.0).abs() < 1.0e-4);
        assert!(ray_aabb_intersect(origin, [0.0, 0.0, -1.0], min, max, 0.1, 100.0).is_none());
        assert!(
            ray_aabb_intersect([3.0, 0.0, -4.0], [0.0, 0.0, 1.0], min, max, 0.1, 100.0).is_none()
        );
        assert!(ray_aabb_intersect(origin, [0.0, 0.0, 1.0], min, max, 10.0, 100.0).is_none());
        // Parallel zero component stays data (no NaN): off-axis ray must miss.
        assert!(
            ray_aabb_intersect([2.0, 0.0, -4.0], [0.0, 0.0, 1.0], min, max, 0.1, 100.0).is_none()
        );
    }

    #[test]
    fn procedural_sky_is_deterministic_bounded_and_clouds_are_optional() {
        let mut clear = PathTraceConstants::default();
        clear.counts[2] = 0.0;
        let zenith = sky_radiance([0.0, 1.0, 0.0], &clear);
        let horizon = sky_radiance([1.0, 0.0, 0.0], &clear);
        for value in zenith.into_iter().chain(horizon) {
            assert!(value.is_finite());
            assert!((0.0..=32.0).contains(&value));
        }
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        assert!(
            luma(horizon) > luma(zenith),
            "horizon should be brighter than zenith"
        );

        let direction = normalize([0.3, 0.5, 1.0]);
        let mut cloudy = clear;
        cloudy.counts[2] = 0.8;
        let a = sky_radiance(direction, &cloudy);
        let b = sky_radiance(direction, &cloudy);
        assert_eq!(
            a, b,
            "cloud noise must be deterministic for a direction/flag"
        );
        let clear_value = sky_radiance(direction, &clear);
        let delta: f32 = (0..3).map(|i| (a[i] - clear_value[i]).abs()).sum();
        assert!(
            delta > 1.0e-4,
            "nonzero cloud strength must alter sky at an upward ray"
        );
        for value in a.into_iter().chain(clear_value) {
            assert!(value.is_finite() && (0.0..=32.0).contains(&value));
        }
        // Cloud coverage is faded out below the horizon.
        let below = normalize([0.2, -0.5, 0.8]);
        assert_eq!(sky_radiance(below, &clear), sky_radiance(below, &cloudy));
    }

    #[test]
    fn procedural_sky_sun_disk_and_halo_add_bounded_energy() {
        let mut constants = PathTraceConstants::default();
        constants.counts[2] = 0.0;
        constants.sun_direction = [0.5, 0.8, 0.2, 4.0];
        constants.sun_color = [1.0, 0.96, 0.92, 0.9999];
        let sun = normalize([0.5, 0.8, 0.2]);
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let on_sun = sky_radiance(sun, &constants);
        let opposite = sky_radiance([-sun[0], -sun[1], -sun[2]], &constants);
        assert!(
            luma(on_sun) > luma(opposite) + 0.5,
            "sun disk must add strong radiance"
        );
        assert!(on_sun.iter().all(|v| v.is_finite() && *v <= 32.0));
        assert!(opposite.iter().all(|v| v.is_finite() && *v >= 0.0));
        let mut no_sun = constants;
        no_sun.sun_direction[3] = 0.0;
        assert!(luma(on_sun) > luma(sky_radiance(sun, &no_sun)));
        // Tight halo energy is larger near the sun than far from it at equal sky elevation.
        let near = normalize([sun[0] + 0.02, sun[1], sun[2]]);
        let far = normalize([sun[0], sun[1], sun[2] + 0.6]);
        assert!(luma(sky_radiance(near, &constants)) > luma(sky_radiance(far, &constants)));
        // Sun below the horizon contributes no disk/halo energy.
        let mut below = constants;
        below.sun_direction = [-0.5, -0.8, -0.2, 4.0];
        let below_on = sky_radiance([-0.5, -0.8, -0.2], &below);
        let mut below_off = below;
        below_off.sun_direction[3] = 0.0;
        assert_eq!(below_on, sky_radiance([-0.5, -0.8, -0.2], &below_off));
    }

    #[test]
    fn ggx_direct_lobe_is_nonnegative_reciprocal_and_zero_below_the_horizon() {
        let a = direct_specular_ndoth(0.8, 0.5, 0.9, 0.85, 0.4, 0.04);
        let b = direct_specular_ndoth(0.5, 0.8, 0.9, 0.85, 0.4, 0.04);
        assert!((a - b).abs() < 1e-6, "lobe must be reciprocal in V/L");
        assert!(a > 0.0 && a.is_finite());
        assert_eq!(direct_specular_ndoth(0.8, 0.0, 1.0, 1.0, 0.4, 0.04), 0.0);
        assert_eq!(direct_specular_ndoth(0.0, 0.8, 1.0, 1.0, 0.4, 0.04), 0.0);
        assert!(ggx_distribution(1.0, 0.2) > ggx_distribution(0.5, 0.2));
        assert!(ggx_reflection_pdf(1.0, 1.0, 0.2) > ggx_reflection_pdf(0.5, 0.7, 0.2));
    }

    #[test]
    fn ggx_samples_stay_above_the_surface_and_conserve_energy_at_normal_incidence() {
        let n = [0.0, 0.0, 1.0];
        let v = [0.0, 0.0, 1.0];
        for roughness in [0.05, 0.2, 0.5, 0.9] {
            let mut state = 0x1234_5678u32;
            let mut sum = 0.0f64;
            let mut count = 0u32;
            for _ in 0..8192 {
                let u1 = pcg_rand(&mut state);
                let u2 = pcg_rand(&mut state);
                let Some((l, weight)) = ggx_sample_direction(n, v, roughness, 1.0, u1, u2) else {
                    continue;
                };
                assert!(dot(n, l) > 0.0, "GGX sample left the hemisphere");
                assert!(weight.is_finite() && weight >= 0.0);
                // F0 = 1 makes Fresnel identically 1; the remaining weight must be <= 1 for V=N.
                assert!(
                    weight <= 1.0 + 1e-4,
                    "weight {weight} exceeds energy at r={roughness}"
                );
                sum += f64::from(weight);
                count += 1;
            }
            let mean = sum / f64::from(count);
            assert!(
                mean > 0.15 && mean <= 1.0001,
                "white-furnace mean {mean} out of range for roughness {roughness}"
            );
        }
    }

    #[test]
    fn pcg_is_deterministic_and_roughly_uniform() {
        let mut a = 0xDEAD_BEEFu32;
        let mut b = 0xDEAD_BEEFu32;
        let mut sum = 0.0f64;
        let mut low = 0u32;
        for _ in 0..10_000 {
            let x = pcg_rand(&mut a);
            let y = pcg_rand(&mut b);
            assert_eq!(x.to_bits(), y.to_bits());
            assert!((0.0..1.0).contains(&x));
            sum += f64::from(x);
            if x < 0.5 {
                low += 1;
            }
        }
        let mean = sum / 10_000.0;
        assert!((mean - 0.5).abs() < 0.02, "PCG mean {mean}");
        assert!((low as i64 - 5000).abs() < 200, "PCG low split {low}");
        let mut c = 1u32;
        let first = pcg_next(&mut c);
        let second = pcg_next(&mut c);
        assert_ne!(first, second);
        assert_ne!(first, 0);
    }

    #[test]
    fn block_face_normal_faces_the_incoming_ray_on_every_axis() {
        // Floor +Y: hits at y=5.0 from above (ray travelling downward).
        assert_eq!(
            block_face_normal([7.2, 5.0, 11.4], [0.0, -1.0, 0.0]),
            [0.0, 1.0, 0.0]
        );
        // Wall -X: at x=7.0 hit by a ray travelling +X.
        assert_eq!(
            block_face_normal([7.0, 2.3, 11.5], [1.0, 0.0, 0.0]),
            [-1.0, 0.0, 0.0]
        );
        // Ceiling -Y: at y=1.0 hit by a ray travelling upward.
        assert_eq!(
            block_face_normal([8.2, 1.0, 11.5], [0.0, 1.0, 0.0]),
            [0.0, -1.0, 0.0]
        );
        // Wall +Z: at z=13.0 hit by a ray travelling -Z.
        assert_eq!(
            block_face_normal([8.2, 2.3, 13.0], [0.0, 0.0, -1.0]),
            [0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn path_trace_budget_is_the_documented_worst_case() {
        let internal_720p = PathTraceBudget {
            width: 1280,
            height: 720,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(internal_720p.pixels(), 921_600);
        assert_eq!(internal_720p.output_bytes(), 29_491_200);
        assert_eq!(internal_720p.shadow_rays_per_vertex(), 9);
        // 2 primary intersections + 2 continuations + 3 vertices * (1 sun + 8 lights).
        assert_eq!(internal_720p.rays_per_pixel(), 31);
        assert_eq!(internal_720p.rays_per_frame(), 28_569_600);
        assert!((internal_720p.rays_per_second(60.0) - 1_714_176_000.0).abs() < 1.0);
        assert_eq!(
            internal_720p.rays_per_frame() * 60,
            1_714_176_000,
            "exact integer count at 60 fps"
        );

        let native_1440p = PathTraceBudget {
            width: 2560,
            height: 1440,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(native_1440p.pixels(), 3_686_400);
        assert_eq!(native_1440p.output_bytes(), 117_964_800);
        assert_eq!(native_1440p.rays_per_frame(), 114_278_400);
        assert_eq!(
            native_1440p.rays_per_frame() / internal_720p.rays_per_frame(),
            4
        );

        // `GameRendererRenderScaleMixin` truncates `width * 67 / 100`: 2560x1440 -> 1715x964.
        let shipped_67 = PathTraceBudget {
            width: 1715,
            height: 964,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(shipped_67.pixels(), 1_653_260);
        assert_eq!(shipped_67.output_bytes(), 52_904_320);
        assert_eq!(shipped_67.rays_per_frame(), 51_251_060);
        assert_eq!(shipped_67.rays_per_frame() * 60, 3_075_063_600);

        let no_lights = PathTraceBudget {
            light_count: 0,
            max_bounces: 0,
            ..internal_720p
        };
        // 2 primary + 0 continuation + 1 primary vertex * 1 sun ray.
        assert_eq!(no_lights.rays_per_pixel(), 3);
        assert_eq!(no_lights.rays_per_frame(), 2_764_800);
    }
}
