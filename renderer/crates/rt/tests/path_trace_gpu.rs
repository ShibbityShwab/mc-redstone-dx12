//! Leased GPU probe for the offscreen path-tracing prototype.
//!
//! ⚠ This file is compiled by `cargo test`, but the test is `#[ignore]` and **has not been run**
//! in the authoring worktree (no GPU lease). Run it only under a factory GPU lease:
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner res-pathtrace --ttl 1500 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ...\res-pathtrace).Path
//! cargo test -p redstone-rt --test path_trace_gpu -- --ignored --nocapture
//! ```
//!
//! The synthetic scene is the same one `radiance_gpu.rs` uses: a 2×4×2 solid box at
//! `[7..9,1..5,11..13]` (six SOLID faces) and a 16×16 water quad on `y=0` (three TRANSLUCENT
//! faces referencing the cached SOLID palette entry 6). Building it exercises the real
//! `AccelScene` main/water TLAS split. The prototype is then dispatched at 64×64 with one proxy
//! material.
//!
//! What the probe checks (when run):
//!   * `PathTracePipeline::create` succeeds and logs `[rt-path-trace] RTPSO ready`;
//!   * all four RGBA16F outputs are finite/non-negative and respect the firefly clamp;
//!   * primary coverage is compared against the CPU analytic camera/box/water model:
//!     **2324 hits, 1772 sky, and exactly 48 direct-diffuse pixels** at 64x64. Those 48 pixels
//!     are the visible top face of the 2x4x2 box (`x=23..40, y=13..15`); the 452 visible -Z
//!     front-face pixels face away from the sun, and the 1824 water pixels have albedo=0 by the
//!     prototype's water contract, so they cannot contribute direct diffuse;
//!   * direct-specular and indirect-energy coverage are still checked with modest sanity floors
//!     (they are GGX tail/termination dependent, not exact invariants);
//!   * P-022b: opaque-box GI continuation rays now test both `Scene` and `WaterScene`, so the
//!     downward bounces from the visible box front hit the water quad and record positive
//!     first-continuation hit distances; upward bounces still miss (0.0). The probe therefore
//!     requires both `indirectHits > 0` and `indirectMisses > 0` (the old all-misses assertion
//!     described primary-only transport);
//!   * the synthetic probe uploads no material table/grids, so its water pixels exercise the
//!     P-022a legacy fallback (`dielectric_optics(0, false)` -> water IOR 1.33) and the geometric
//!     block-face/procedural attribute normal, not an explicit class row. The class/flag matrix
//!     itself is pinned by the CPU tests in `redstone-rt` and `BlockOpticalClassTest`;
//!   * no device removal; validation/DRED lines are printed when enabled.
//!
//! The first lead GPU run produced `hits=2324 sky=1772 directDiffuse=48 directSpecular=1051
//! indirect=1794`. The earlier `>=2.5% of hits` direct-diffuse threshold required 59 pixels and
//! failed at 48/2324 (2.06%). The 48 count is exactly right for this camera/scene; the threshold
//! was wrong, not the shader. The analytic count is now a CPU test as well as an exact GPU
//! assertion. A green CPU build still says nothing about the GPU probe until it is run.

use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, SrvViewDescription, Texture, TextureDescription,
    TextureUsage,
};
use redstone_gpu::{Device, DeviceConfig, GpuFormat};
use redstone_rt::accel::AccelScene;
use redstone_rt::path_trace::{
    self, DEFAULT_FIREFLY_CLAMP, DEFAULT_MAX_BOUNCES, PathTraceAtlasSrv, PathTraceConstants,
    PathTraceTargets,
};
use redstone_rt::rtpso::{PathTracePipeline, descriptor_set};
use redstone_rt::scene::{FACE_STRIDE, RtKey, SectionUpload};
use redstone_rt::stats;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

const GRID: u32 = 64;

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_f32(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// IEEE binary16 bits for a normal half value (`stats::read_image` returns the exact f32 the
/// RGBA16F target stored, so this recovers the half word the path shader wrote with f16tof32).
fn f32_to_half_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    if bits & 0x7FFF_FFFF == 0 {
        return 0; // the zero alpha word used by the sky / uncovered sentinel
    }
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xFF) as u32;
    let mantissa = ((bits & 0x7F_FFFF) >> 13) as u16;
    assert!(
        (113..=142).contains(&exponent),
        "guide alpha {value} is not a normal half (bits=0x{bits:08x})"
    );
    sign | (((exponent - 112) as u16) << 10) | mantissa
}

fn guide_code_from_word(word: u16) -> u32 {
    if word == 0 {
        return 0;
    }
    let sign = word & 0x8000;
    let exponent = u32::from((word >> 10) & 31);
    let mantissa = u32::from(word & 1023);
    assert!(
        (1..=30).contains(&exponent),
        "guide word 0x{word:04x} is not normal"
    );
    1 + (if sign != 0 { 30_720 } else { 0 }) + ((exponent - 1) << 10) + mantissa
}

/// Decode the RR 1.2.1 first-bounce guide from the preserved direct alphas; `None` = sky.
fn decode_primary_guide(dd_alpha: f32, ds_alpha: f32) -> Option<([f32; 3], f32)> {
    let low = guide_code_from_word(f32_to_half_bits(dd_alpha));
    let high = guide_code_from_word(f32_to_half_bits(ds_alpha));
    let payload = high * 61_440 + low;
    if payload == 0 {
        return None;
    }
    Some((
        [
            (payload & 255) as f32 / 255.0,
            ((payload >> 8) & 255) as f32 / 255.0,
            ((payload >> 16) & 255) as f32 / 255.0,
        ],
        ((payload >> 24) & 127) as f32 / 127.0,
    ))
}

/// The SOLID section: six box faces (palette 0-5) plus one water quad (palette 6).
fn solid_section() -> Vec<u8> {
    const FACES: [&[[f32; 3]; 4]; 6] = [
        // -X
        &[
            [7.0, 1.0, 11.0],
            [7.0, 1.0, 13.0],
            [7.0, 5.0, 13.0],
            [7.0, 5.0, 11.0],
        ],
        // +X
        &[
            [9.0, 1.0, 11.0],
            [9.0, 1.0, 13.0],
            [9.0, 5.0, 13.0],
            [9.0, 5.0, 11.0],
        ],
        // -Y
        &[
            [7.0, 1.0, 11.0],
            [9.0, 1.0, 11.0],
            [9.0, 1.0, 13.0],
            [7.0, 1.0, 13.0],
        ],
        // +Y
        &[
            [7.0, 5.0, 11.0],
            [9.0, 5.0, 11.0],
            [9.0, 5.0, 13.0],
            [7.0, 5.0, 13.0],
        ],
        // -Z
        &[
            [7.0, 1.0, 11.0],
            [9.0, 1.0, 11.0],
            [9.0, 5.0, 11.0],
            [7.0, 5.0, 11.0],
        ],
        // +Z
        &[
            [7.0, 1.0, 13.0],
            [9.0, 1.0, 13.0],
            [9.0, 5.0, 13.0],
            [7.0, 5.0, 13.0],
        ],
    ];
    const WATER: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [16.0, 0.0, 0.0],
        [16.0, 0.0, 16.0],
        [0.0, 0.0, 16.0],
    ];
    let palette_entries = FACES.len() + 1;
    let mut bytes = vec![0u8; FACES.len() * FACE_STRIDE + palette_entries * 128];
    let palette_start = FACES.len() * FACE_STRIDE;
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    for (face, corners) in FACES.iter().enumerate() {
        write_u32(&mut bytes, face * FACE_STRIDE, packed);
        write_u32(&mut bytes, face * FACE_STRIDE + 4, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 8, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 12, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 16, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 20, face as u32);
        for (corner, xyz) in corners.iter().enumerate() {
            let offset = palette_start + face * 128 + corner * 32;
            for (axis, value) in xyz.iter().copied().enumerate() {
                write_f32(&mut bytes, offset + axis * 4, value);
            }
            // Distinct per-corner atlas UVs so the shader interpolates non-zero attributes.
            write_f32(
                &mut bytes,
                offset + 12,
                0.125 * (corner as f32 + 1.0) + 0.0625 * face as f32,
            );
            write_f32(&mut bytes, offset + 16, 0.25 * (corner as f32 + 1.0));
            write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
        }
    }
    for (corner, xyz) in WATER.iter().enumerate() {
        let offset = palette_start + FACES.len() * 128 + corner * 32;
        for (axis, value) in xyz.iter().copied().enumerate() {
            write_f32(&mut bytes, offset + axis * 4, value);
        }
        write_f32(&mut bytes, offset + 12, 0.25 * (corner as f32 + 1.0));
        write_f32(&mut bytes, offset + 16, 0.5);
        write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
    }
    bytes
}

/// The water (TRANSLUCENT) section: three faces referencing palette entry 6.
fn water_section() -> Vec<u8> {
    let mut bytes = vec![0u8; 3 * FACE_STRIDE];
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    for face in 0..3 {
        write_u32(&mut bytes, face * FACE_STRIDE, packed);
        write_u32(&mut bytes, face * FACE_STRIDE + 4, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 8, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 12, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 16, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 20, 6);
    }
    bytes
}

fn upload<'a>(key: RtKey, bytes: &'a [u8]) -> SectionUpload<'a> {
    SectionUpload {
        key,
        cx: 0,
        cy: 0,
        cz: 0,
        vertex_bytes: bytes,
        vertex_stride: 32,
        vertex_count: (bytes.len() / 32) as i32,
        index_bytes: &[0u8; 6],
        index_count: 3,
        index32: false,
    }
}

fn open_scene(device: &Device) -> Result<AccelScene, Box<dyn std::error::Error>> {
    let solid = solid_section();
    let water = water_section();
    let mut scene = AccelScene::new();
    scene.update_section(upload(RtKey::new(1, 0), &solid))?;
    scene.update_section(upload(RtKey::new(1, 2), &water))?;
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    scene.build(device, &mut context)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok(scene)
}

fn rgba16f_target(device: &Device) -> Result<Texture, Box<dyn std::error::Error>> {
    Ok(Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(stats::RGBA16F_ORDINAL)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))?,
    )?)
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / length, v[1] / length, v[2] / length]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnalyticPrimary {
    hits: u64,
    sky: u64,
    box_front: u64,
    box_top: u64,
    water: u64,
    direct_diffuse: u64,
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Slab intersection with the synthetic box `[7..9, 1..5, 11..13]`; returns the nearest
/// positive `t` and the geometric face normal flipped toward the ray (DXR triangle-cull disabled).
fn ray_box(origin: [f32; 3], direction: [f32; 3]) -> Option<(f32, [f32; 3])> {
    const LO: [f32; 3] = [7.0, 1.0, 11.0];
    const HI: [f32; 3] = [9.0, 5.0, 13.0];
    let mut tmin = 1e-4f32;
    let mut tmax = 128.0f32;
    let mut normal = [0.0f32; 3];
    for axis in 0..3 {
        if direction[axis].abs() < 1e-8 {
            if origin[axis] < LO[axis] || origin[axis] > HI[axis] {
                return None;
            }
            continue;
        }
        let mut t0 = (LO[axis] - origin[axis]) / direction[axis];
        let mut t1 = (HI[axis] - origin[axis]) / direction[axis];
        if t0 > t1 {
            std::mem::swap(&mut t0, &mut t1);
        }
        if t0 > tmin {
            tmin = t0;
            normal = [0.0; 3];
            normal[axis] = if direction[axis] > 0.0 { -1.0 } else { 1.0 };
        }
        tmax = tmax.min(t1);
        if tmin > tmax {
            return None;
        }
    }
    if tmin <= 1e-4 {
        None
    } else {
        Some((tmin, normal))
    }
}

fn ray_water(origin: [f32; 3], direction: [f32; 3]) -> Option<f32> {
    if direction[1].abs() < 1e-8 {
        return None;
    }
    let t = (0.0 - origin[1]) / direction[1];
    if t <= 1e-4 {
        return None;
    }
    let x = origin[0] + direction[0] * t;
    let z = origin[2] + direction[2] * t;
    ((0.0..=16.0).contains(&x) && (0.0..=16.0).contains(&z)).then_some(t)
}

/// CPU analytic model of primary visibility for the exact camera constants in
/// `camera_constants()`: the synthetic SOLID box + water quad, same pixel-centre NDC, same
/// camera basis, same sun-facing test as `BlockFaceNormal` + `AddDirect`.
fn analytic_primary_counts(constants: &PathTraceConstants) -> AnalyticPrimary {
    let origin = [
        constants.camera_pos[0],
        constants.camera_pos[1],
        constants.camera_pos[2],
    ];
    let right = constants.camera_right;
    let up = constants.camera_up;
    let forward = constants.camera_forward;
    let sun = normalize([
        constants.sun_direction[0],
        constants.sun_direction[1],
        constants.sun_direction[2],
    ]);
    let width = constants.viewport[0] as u32;
    let height = constants.viewport[1] as u32;
    let mut counts = AnalyticPrimary {
        hits: 0,
        sky: 0,
        box_front: 0,
        box_top: 0,
        water: 0,
        direct_diffuse: 0,
    };
    for y in 0..height {
        let ndc_y = 1.0 - (y as f32 + 0.5) * constants.viewport[3] * 2.0;
        for x in 0..width {
            let ndc_x = (x as f32 + 0.5) * constants.viewport[2] * 2.0 - 1.0;
            let direction = normalize([
                forward[0] + right[0] * ndc_x * right[3] + up[0] * ndc_y * up[3],
                forward[1] + right[1] * ndc_x * right[3] + up[1] * ndc_y * up[3],
                forward[2] + right[2] * ndc_x * right[3] + up[2] * ndc_y * up[3],
            ]);
            let box_hit = ray_box(origin, direction);
            let water_hit = ray_water(origin, direction);
            if box_hit.is_none() && water_hit.is_none() {
                counts.sky += 1;
                continue;
            }
            counts.hits += 1;
            let nearest_box = match (box_hit, water_hit) {
                (Some((tb, normal)), None) => Some((tb, normal)),
                (Some((tb, normal)), Some(tw)) if tb < tw => Some((tb, normal)),
                _ => None,
            };
            if let Some((tb, normal)) = nearest_box {
                if normal[2] < -0.5 {
                    counts.box_front += 1;
                }
                if normal[1] > 0.5 {
                    counts.box_top += 1;
                }
                // The top face is convex and above the water; a ray from it toward +Y cannot
                // re-enter the box. Front (-Z) has N.S < 0 and is unlit.
                let shadow_hit = ray_box(
                    [
                        origin[0] + direction[0] * tb + normal[0] * 0.01,
                        origin[1] + direction[1] * tb + normal[1] * 0.01,
                        origin[2] + direction[2] * tb + normal[2] * 0.01,
                    ],
                    sun,
                )
                .is_some();
                if dot3(normal, sun) > 0.0 && !shadow_hit {
                    counts.direct_diffuse += 1;
                }
            } else {
                // Water primary: albedo=0 in the prototype, so no direct diffuse.
                counts.water += 1;
            }
        }
    }
    counts
}

fn camera_constants() -> PathTraceConstants {
    let mut constants = PathTraceConstants::default();
    constants.set_viewport(GRID, GRID);
    constants.camera_pos = [8.0, 6.0, 6.0, 1.0];
    let forward = normalize([0.0, -3.5, 6.0]);
    let right = [1.0, 0.0, 0.0];
    let up = normalize(cross(forward, right));
    let tan_half = 0.70;
    constants.camera_right = [right[0], right[1], right[2], tan_half];
    constants.camera_up = [up[0], up[1], up[2], tan_half];
    constants.camera_forward = [forward[0], forward[1], forward[2], 0.0];
    constants.set_camera_basis_inverse(right, up, forward, tan_half, tan_half);
    let sun = normalize([0.3, 0.8, 0.2]);
    constants.sun_direction = [sun[0], sun[1], sun[2], 12.0];
    // 4-degree half-angle sun cone.
    constants.sun_color = [1.0, 0.95, 0.85, 4.0f32.to_radians().cos()];
    constants.sky_zenith = [0.15, 0.25, 0.45, 0.8];
    constants.sky_horizon = [0.50, 0.60, 0.70, 0.6];
    constants.path_params[0] = DEFAULT_MAX_BOUNCES as f32;
    constants.path_params[3] = 1.0;
    constants
}

fn uniform_buffer(
    device: &Device,
    constants: &PathTraceConstants,
) -> Result<Buffer, Box<dyn std::error::Error>> {
    let mut buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, 256)?,
    )?;
    {
        let mut mapped = buffer.map(MapAccess::Write, 0, 256)?;
        let bytes = mapped.as_mut_slice();
        let encoded = constants.to_bytes();
        bytes[..encoded.len()].copy_from_slice(&encoded);
        bytes[encoded.len()..].fill(0);
    }
    buffer.unmap();
    Ok(buffer)
}

fn validate(device: &Device, validation: &mut Option<ValidationTail>, debug_layer: bool) {
    let samples = device.drain_info_queue();
    if let Some(tail) = validation.as_mut() {
        tail.note_infoqueue(samples.len());
        tail.drain();
        let counts = tail.counts();
        for message in tail.messages() {
            println!("validation: {}", message.summary());
        }
        assert!(
            counts.is_clean(),
            "path-trace validation dirty: {}",
            counts.summary()
        );
        println!("validation: {} clean=true", counts.summary());
    } else {
        assert!(!debug_layer, "DX12_DEBUG_LAYER=1 must open the sink");
        println!("validation: sink unavailable (debug layer off)");
    }
    if device.dred_armed() {
        if let Some(summary) = device.dred_summary() {
            assert!(summary.breadcrumbs.is_empty(), "DRED breadcrumbs");
            assert!(summary.page_fault.is_none(), "DRED page fault");
            println!("dred: armed breadcrumbs=0 pagefault=none");
        }
    } else {
        println!("dred: not armed (DX12_DRED unset)");
    }
    assert_eq!(
        device.removed_reason(),
        0,
        "path-trace probe: device removed"
    );
}

#[test]
#[ignore = "GPU lease required: builds BLAS/TLAS + water TLAS and dispatches the offscreen path-trace prototype"]
fn path_trace_signals_cover_the_synthetic_scene() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    println!(
        "adapter: {}",
        redstone_gpu::DeviceCaps::summary(device.caps())
    );
    assert!(device.caps().raytracing_tier >= 10, "DXR 1.0 required");
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }
    let scene = open_scene(&device).expect("build synthetic RT scene");
    let stats_scene = scene.stats();
    assert!(stats_scene.tlas_ready, "main TLAS must be active");
    assert!(stats_scene.water_tlas_ready, "water TLAS must be active");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("command context");
    context.begin(&device).expect("begin");
    let set = descriptor_set(&context);
    let mut pipeline = PathTracePipeline::create(&device).expect("path-trace RTPSO");
    pipeline
        .upload_materials(set, &[[0.72, 0.66, 0.55, 0.55]])
        .expect("upload proxy material");
    let mut constants = camera_constants();
    constants.set_counts(pipeline.material_count(), pipeline.light_count());
    let uniforms = uniform_buffer(&device, &constants).expect("uniform buffer");

    let direct_diffuse = rgba16f_target(&device).expect("direct diffuse target");
    let indirect_diffuse = rgba16f_target(&device).expect("indirect diffuse target");
    let direct_specular = rgba16f_target(&device).expect("direct specular target");
    let indirect_specular = rgba16f_target(&device).expect("indirect specular target");
    let targets = PathTraceTargets {
        direct_diffuse: &direct_diffuse,
        indirect_diffuse: &indirect_diffuse,
        direct_specular: &direct_specular,
        indirect_specular: &indirect_specular,
    };
    path_trace::dispatch(
        &device,
        &mut context,
        &mut pipeline,
        &scene,
        scene.hit_attribute_binding(),
        None,
        targets,
        &uniforms,
        0,
        GRID,
        GRID,
    )
    .expect("path trace dispatch");
    let ticket = context.submit(&device).expect("submit");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait for path trace");
    context.destroy(&device).expect("destroy context");

    let images = [
        stats::read_image(&device, &direct_diffuse).expect("read direct diffuse"),
        stats::read_image(&device, &indirect_diffuse).expect("read indirect diffuse"),
        stats::read_image(&device, &direct_specular).expect("read direct specular"),
        stats::read_image(&device, &indirect_specular).expect("read indirect specular"),
    ];
    // F-013-A path-primary guides: pipeline-owned RGBA16F pair written by the same dispatch
    // (`u4` normal+a, `u5` albedo+roughness). Covered pixels carry a unit normal facing the
    // camera ray and in-range albedo/roughness; sky pixels are the exact zero sentinel.
    let (guide_normal_texture, guide_albedo_texture) = pipeline
        .path_guides()
        .expect("path-trace dispatch must create the NRC path-primary guide pair");
    assert_eq!(guide_normal_texture.description().width(), GRID);
    assert_eq!(guide_normal_texture.description().height(), GRID);
    let guide_images = [
        stats::read_image(&device, guide_normal_texture).expect("read guide normal"),
        stats::read_image(&device, guide_albedo_texture).expect("read guide albedo"),
    ];
    // PT-01 path-primary RR guides: the same raygen writes u7..u9 in the FFX guide layouts
    // (normals = octa RG | linear roughness B | normalised material A, diffuse/specular = sqrt
    // RGB). They are the resources the native RR handoff selects instead of the raster G-buffer
    // normal/albedo views when present at the render size.
    let (rr_normal_texture, rr_diffuse_texture, rr_specular_texture) = pipeline
        .path_rr_guides()
        .expect("path-trace dispatch must create the path-primary RR guide trio");
    for texture in [rr_normal_texture, rr_diffuse_texture, rr_specular_texture] {
        assert_eq!(texture.description().width(), GRID);
        assert_eq!(texture.description().height(), GRID);
        assert_eq!(
            texture.description().format().ordinal(),
            stats::RGBA16F_ORDINAL,
            "RR guides must be RGBA16F like the shared G-buffer views they replace"
        );
    }
    let rr_guide_images = [
        stats::read_image(&device, rr_normal_texture).expect("read RR guide normals"),
        stats::read_image(&device, rr_diffuse_texture).expect("read RR guide diffuse"),
        stats::read_image(&device, rr_specular_texture).expect("read RR guide specular"),
    ];
    let total = u64::from(GRID) * u64::from(GRID);
    let mut hits = 0u64;
    let mut sky = 0u64;
    let mut nonzero_dd = 0u64;
    let mut nonzero_ds = 0u64;
    let mut nonzero_indirect = 0u64;
    let mut opaque_dd = 0u64;
    let mut translucent = 0u64;
    let clamp = DEFAULT_FIREFLY_CLAMP + 1.0;
    let mut indirect_hits = 0u64;
    let mut indirect_misses = 0u64;
    let mut guide_covered = 0u64;
    let mut guide_sky = 0u64;
    for y in 0..GRID {
        for x in 0..GRID {
            let pixels = [
                images[0].pixel(x, y),
                images[1].pixel(x, y),
                images[2].pixel(x, y),
                images[3].pixel(x, y),
            ];
            for pixel in pixels {
                for value in &pixel[..3] {
                    assert!(value.is_finite(), "non-finite output at ({x},{y})");
                    assert!(*value >= -1e-4, "negative output {value} at ({x},{y})");
                    assert!(*value <= clamp, "firefly clamp violated: {value}");
                }
                assert!(pixel[3].is_finite(), "non-finite alpha at ({x},{y})");
            }
            // Coverage is the decoded first-bounce guide payload, not a coverage alpha: RR
            // preserves the direct alphas (low word in DirectDiffuse.a, high word in
            // DirectSpecular.a), and the sky sentinel decodes to None.
            let guide = decode_primary_guide(pixels[0][3], pixels[2][3]);
            let covered = guide.is_some();
            let guide_normal = guide_images[0].pixel(x, y);
            let guide_albedo = guide_images[1].pixel(x, y);
            for value in guide_normal.iter().chain(guide_albedo.iter()) {
                assert!(value.is_finite(), "non-finite path guide at ({x},{y})");
            }
            let rr_normal = rr_guide_images[0].pixel(x, y);
            let rr_diffuse = rr_guide_images[1].pixel(x, y);
            let rr_specular = rr_guide_images[2].pixel(x, y);
            for value in rr_normal.iter().chain(&rr_diffuse).chain(&rr_specular) {
                assert!(value.is_finite(), "non-finite RR path guide at ({x},{y})");
            }
            if covered {
                assert!(
                    guide_normal[3] >= 0.5,
                    "covered pixel must carry a valid path-primary guide at ({x},{y}): {:?}",
                    guide_normal
                );
                let length = (guide_normal[0] * guide_normal[0]
                    + guide_normal[1] * guide_normal[1]
                    + guide_normal[2] * guide_normal[2])
                    .sqrt();
                assert!(
                    (length - 1.0).abs() < 1e-2,
                    "path-primary guide normal must be unit at ({x},{y}): {length}"
                );
                for channel in 0..3 {
                    assert!(
                        (0.0..=1.0).contains(&guide_albedo[channel]),
                        "path-primary guide albedo out of range at ({x},{y}): {guide_albedo:?}"
                    );
                }
                assert!(
                    (0.0..=1.0).contains(&guide_albedo[3]),
                    "path-primary guide roughness out of range at ({x},{y}): {guide_albedo:?}"
                );
                // u7: RR normals layout (octa RG 0..1, linear roughness B, material type A).
                for channel in &rr_normal[..3] {
                    assert!(
                        (0.0..=1.0).contains(channel),
                        "RR normals guide out of range at ({x},{y}): {rr_normal:?}"
                    );
                }
                assert!(
                    rr_normal[3] == 0.0 || (rr_normal[3] - 2.0 / 3.0).abs() < 2e-3,
                    "synthetic opaque/water hit has an unexpected RR material type at ({x},{y}): \
                     {rr_normal:?}"
                );
                // u8: sqrt-encoded copy of the same primary linear diffuse albedo as u5 RGB.
                for channel in 0..3 {
                    let expected = guide_albedo[channel].clamp(0.0, 1.0).sqrt();
                    assert!(
                        (rr_diffuse[channel] - expected).abs() < 4e-3,
                        "RR diffuse guide is not sqrt(u5 albedo) at ({x},{y}): \
                         u8={rr_diffuse:?} u5={guide_albedo:?}"
                    );
                }
                assert_eq!(rr_diffuse[3], 1.0);
                // u9: sqrt-encoded FULL RGB F0 (coloured metal F0; scalar F replicated for
                // dielectrics), alpha 1.
                for channel in &rr_specular[..3] {
                    assert!(
                        (0.0..=1.0).contains(channel),
                        "RR specular guide out of range at ({x},{y}): {rr_specular:?}"
                    );
                }
                assert_eq!(rr_specular[3], 1.0);
                guide_covered += 1;
            } else if guide_normal[3] == 0.0 && guide_albedo == [0.0; 4] {
                guide_sky += 1;
                // RR guides use the shared G-buffer neutral sky guide, not the NRC zero sentinel.
                for (got, want) in rr_normal.iter().zip([0.5f32, 1.0, 1.0, 0.0]) {
                    assert!(
                        (got - want).abs() < 2e-3,
                        "RR sky normals guide mismatch at ({x},{y}): {rr_normal:?}"
                    );
                }
                for (got, want) in rr_diffuse.iter().zip([1.0f32; 4]) {
                    assert!(
                        (got - want).abs() < 2e-3,
                        "RR sky diffuse guide mismatch at ({x},{y}): {rr_diffuse:?}"
                    );
                }
                let sky_specular = path_trace::RR_GUIDE_SKY_SPECULAR_F0.sqrt();
                for (got, want) in
                    rr_specular
                        .iter()
                        .zip([sky_specular, sky_specular, sky_specular, 1.0])
                {
                    assert!(
                        (got - want).abs() < 2e-3,
                        "RR sky specular guide mismatch at ({x},{y}): {rr_specular:?}"
                    );
                }
            }
            // Primary water/glass hits carry direct reflection/transmission and intentionally
            // zero both indirect signals (no continuation ran).
            let indirect_zero = pixels[1] == [0.0; 4] && pixels[3] == [0.0; 4];
            // Primary sky: payload 0 = both direct alphas 0, zero indirect signals, zero direct
            // specular, and DirectDiffuse.rgb carries the shared atmosphere radiance
            // (firefly-clamped), exactly the SkyRadiance() secondary lookups see.
            let sky_pixel = guide.is_none()
                && pixels.iter().all(|p| p[3] == 0.0)
                && pixels[1] == [0.0; 4]
                && pixels[2] == [0.0; 4]
                && pixels[3] == [0.0; 4];
            if covered {
                hits += 1;
                if indirect_zero {
                    assert!(
                        pixels[1] == [0.0; 4] && pixels[3] == [0.0; 4],
                        "translucent primary pixel must zero both indirect signals at ({x},{y})"
                    );
                    translucent += 1;
                } else {
                    // Indirect alpha is the first-continuation ray hit distance, 0 on a miss.
                    // Both indirect signals share the one first-continuation ray. P-022b traces
                    // both Scene and WaterScene for continuations: downward box-front rays can
                    // hit the water quad at y=0 (positive water t), while upward box-top/front
                    // rays still miss into sky (0.0), never the old placeholder 1.0.
                    assert_eq!(
                        pixels[1][3], pixels[3][3],
                        "ID/IS alpha must be the same first-continuation hit distance at ({x},{y})"
                    );
                    assert!(
                        pixels[1][3] >= 0.0,
                        "negative hit distance at ({x},{y}): {}",
                        pixels[1][3]
                    );
                    if pixels[1][3] > 0.0 {
                        indirect_hits += 1;
                    } else {
                        indirect_misses += 1;
                    }
                }
                let luminance = |p: [f32; 4]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                if luminance(pixels[0]) > 1e-5 {
                    nonzero_dd += 1;
                    if !indirect_zero {
                        opaque_dd += 1;
                    }
                }
                if luminance(pixels[2]) > 1e-5 {
                    nonzero_ds += 1;
                }
                if luminance(pixels[1]) + luminance(pixels[3]) > 1e-5 {
                    nonzero_indirect += 1;
                }
            } else if sky_pixel {
                let ndc_x = (x as f32 + 0.5) * constants.viewport[2] * 2.0 - 1.0;
                let ndc_y = 1.0 - (y as f32 + 0.5) * constants.viewport[3] * 2.0;
                let primary = normalize([
                    constants.camera_forward[0]
                        + constants.camera_right[0] * ndc_x * constants.camera_right[3]
                        + constants.camera_up[0] * ndc_y * constants.camera_up[3],
                    constants.camera_forward[1]
                        + constants.camera_right[1] * ndc_x * constants.camera_right[3]
                        + constants.camera_up[1] * ndc_y * constants.camera_up[3],
                    constants.camera_forward[2]
                        + constants.camera_right[2] * ndc_x * constants.camera_right[3]
                        + constants.camera_up[2] * ndc_y * constants.camera_up[3],
                ]);
                let expected = path_trace::sky_radiance(&constants, primary);
                for channel in 0..3 {
                    let want = expected[channel].max(0.0).min(DEFAULT_FIREFLY_CLAMP);
                    let got = pixels[0][channel];
                    // HLSL and Rust transcendental implementations differ in the last few ULPs;
                    // the tolerance is relative to the radiance plus an absolute floor.
                    assert!(
                        (got - want).abs() <= 5e-3 * want + 1e-3,
                        "primary sky at ({x},{y}) channel {channel}: shader {got}, oracle {want}"
                    );
                }
                sky += 1;
            } else {
                panic!("neither covered surface nor primary sky at ({x},{y}): {pixels:?}");
            }
        }
    }
    assert_eq!(
        indirect_hits + indirect_misses + translucent,
        hits,
        "every covered pixel is either translucent (no continuation) or has one hit-distance alpha"
    );
    assert!(
        indirect_hits > 0,
        "P-022b: opaque-box GI continuations must reach the WaterScene water quad and record \
         positive first-continuation hit distances (the old external Scene-only trace had none)"
    );
    assert!(
        indirect_misses > 0,
        "upward opaque-box continuation rays must still miss both TLASes and keep the 0 sentinel"
    );
    println!(
        "path_trace: pixels={total} hits={hits} sky={sky} directDiffuse={nonzero_dd} \
         opaqueDirectDiffuse={opaque_dd} translucent={translucent} \
         directSpecular={nonzero_ds} indirect={nonzero_indirect} \
         indirectHits={indirect_hits} indirectMisses={indirect_misses} \
         clamp={DEFAULT_FIREFLY_CLAMP} DXIL={}B",
        pipeline.dxil_bytes()
    );
    let expected = analytic_primary_counts(&camera_constants());
    println!(
        "analytic: hits={} sky={} boxFront={} boxTop={} water={} directDiffuse={}",
        expected.hits,
        expected.sky,
        expected.box_front,
        expected.box_top,
        expected.water,
        expected.direct_diffuse
    );
    assert_eq!(
        hits, expected.hits,
        "primary-hit count disagrees with the CPU analytic scene"
    );
    assert_eq!(
        sky, expected.sky,
        "sky count disagrees with the CPU analytic scene"
    );
    assert_eq!(
        opaque_dd, expected.direct_diffuse,
        "opaque direct diffuse pixels must equal the visible sun-facing box top (48), not an \
         arbitrary share of all hits: got {opaque_dd} opaque of {hits} hits \
         ({nonzero_dd} nonzero direct diffuse including water transport)"
    );
    assert_eq!(
        translucent, expected.water,
        "primary translucent coverage must equal the visible water quad ({})",
        expected.water
    );
    assert_eq!(
        hits + sky,
        total,
        "every pixel must be either covered or sky"
    );
    assert_eq!(
        guide_covered, hits,
        "every covered primary hit must write a valid path-primary guide (normal alpha >= 0.5)"
    );
    assert_eq!(
        guide_sky, sky,
        "every primary sky pixel must write the zero path-primary guide sentinel"
    );
    assert!(
        nonzero_ds * 50 >= hits,
        "expected >=2% of hits with direct specular, got {nonzero_ds}/{hits}"
    );
    let opaque_hits = hits - translucent;
    assert!(
        nonzero_indirect * 10 >= opaque_hits,
        "expected >=10% of opaque hits with indirect energy, got {nonzero_indirect}/{opaque_hits}"
    );

    // P-021b dynamic proxy cube test: one bright blue box at [6..7,5..6,8..9] (visible nearest
    // to 370 pixels in the CPU model below) becomes one main-TLAS instance of the shared
    // 12-triangle unit-cube BLAS (scale+translate AABB transform, SOLID opaque hit group, six
    // tagged proxy face records in the TLAS slot's hit-attribute snapshot). Rebuild the synthetic
    // scene with the box set applied and dispatch again. The proxy colour is the first-bounce
    // diffuse guide (the signals themselves are albedo-free, and primary emission is
    // intentionally not in any RR signal), so exactly those pixels decode to a blue-dominant
    // diffuseAlbedo guide, proving the TLAS proxy instance, its hit-attribute payload and the
    // flat proxy shading branch executed. The t6 EntityBoxes buffer is still uploaded as the
    // diagnostic mirror but is no longer read by the shader.
    let boxes: [f32; 16] = [
        6.0, 5.0, 8.0, 0.0, // min + kind
        7.0, 6.0, 9.0, 0.0, // max
        0.10, 0.20, 1.00, 4.0, // rgb + emission
        0.0, 0.0, 0.0, 0.0, // reserved
    ];
    let terrain_instances = scene
        .active_tlas()
        .expect("baseline main TLAS")
        .instance_count();
    let mut proxy_scene = open_scene(&device).expect("synthetic RT scene for proxy boxes");
    assert!(
        proxy_scene.set_entity_proxies(&boxes, 1),
        "the first proxy set must arm a main-TLAS rebuild"
    );
    assert_eq!(proxy_scene.entity_proxy_count(), 1);
    assert!(proxy_scene.tlas_rebuild_pending());
    let mut context2 = CommandContext::new(&device, CommandSync::new()).expect("second context");
    context2.begin(&device).expect("begin second");
    proxy_scene
        .build(&device, &mut context2)
        .expect("rebuild the main TLAS with the proxy cube instance");
    assert_eq!(
        proxy_scene.stats().entity_proxy_instances,
        1,
        "the rebuilt main TLAS must contain the proxy cube instance"
    );
    assert_eq!(
        proxy_scene
            .active_tlas()
            .expect("rebuilt main TLAS")
            .instance_count(),
        terrain_instances + 1,
        "one proxy instance is appended after the terrain instances"
    );
    let set2 = descriptor_set(&context2);
    // Keep the diagnostic t6 mirror populated exactly like the native frame path does.
    pipeline
        .upload_entity_boxes(set2, &boxes)
        .expect("upload entity proxy box");
    path_trace::dispatch(
        &device,
        &mut context2,
        &mut pipeline,
        &proxy_scene,
        proxy_scene.hit_attribute_binding(),
        None,
        targets,
        &uniforms,
        0,
        GRID,
        GRID,
    )
    .expect("path trace proxy dispatch");
    let ticket2 = context2.submit(&device).expect("submit proxy dispatch");
    context2
        .wait_for_fence(&device, ticket2, None)
        .expect("wait for proxy dispatch");
    context2.destroy(&device).expect("destroy second context");
    let proxy_images = [
        stats::read_image(&device, &direct_diffuse).expect("read proxy direct diffuse"),
        stats::read_image(&device, &indirect_diffuse).expect("read proxy indirect diffuse"),
        stats::read_image(&device, &direct_specular).expect("read proxy direct specular"),
        stats::read_image(&device, &indirect_specular).expect("read proxy indirect specular"),
    ];
    let mut entity_pixels = 0u64;
    for y in 0..GRID {
        for x in 0..GRID {
            let dd = proxy_images[0].pixel(x, y);
            for value in dd {
                assert!(value.is_finite(), "non-finite proxy output at ({x},{y})");
                assert!(value >= -1e-4, "negative proxy output at ({x},{y})");
            }
            let ds_alpha = proxy_images[2].pixel(x, y)[3];
            if let Some((albedo, _f0)) = decode_primary_guide(dd[3], ds_alpha) {
                if albedo[2] > 0.8 && albedo[2] > albedo[0] * 3.0 {
                    entity_pixels += 1;
                }
            }
        }
    }
    println!("path_trace: entityProxyPixels={entity_pixels} (expected 370)");
    assert_eq!(
        entity_pixels, 370,
        "the TLAS proxy cube must shade exactly its 370 nearest pixels in the synthetic scene"
    );
    validate(&device, &mut validation, debug_layer);
}

/// Pure CPU pin for the GPU proxy dispatch above: the box at [6..7,5..6,8..9] must be the
/// nearest primary hit for exactly 370 rays of the synthetic camera.
#[test]
fn analytic_cpu_model_pins_entity_proxy_hits() {
    let constants = camera_constants();
    let origin = [
        constants.camera_pos[0],
        constants.camera_pos[1],
        constants.camera_pos[2],
    ];
    let right = constants.camera_right;
    let up = constants.camera_up;
    let forward = constants.camera_forward;
    let width = constants.viewport[0] as u32;
    let height = constants.viewport[1] as u32;
    let mut proxy_hits = 0u64;
    for y in 0..height {
        let ndc_y = 1.0 - (y as f32 + 0.5) * constants.viewport[3] * 2.0;
        for x in 0..width {
            let ndc_x = (x as f32 + 0.5) * constants.viewport[2] * 2.0 - 1.0;
            let direction = normalize([
                forward[0] + right[0] * ndc_x * right[3] + up[0] * ndc_y * up[3],
                forward[1] + right[1] * ndc_x * right[3] + up[1] * ndc_y * up[3],
                forward[2] + right[2] * ndc_x * right[3] + up[2] * ndc_y * up[3],
            ]);
            let Some(entity_t) = path_trace::ray_aabb_intersect(
                origin,
                direction,
                [6.0, 5.0, 8.0],
                [7.0, 6.0, 9.0],
                0.01,
                128.0,
            ) else {
                continue;
            };
            let static_t = ray_box(origin, direction).map(|(t, _)| t);
            let water_t = ray_water(origin, direction);
            let static_nearest = match (static_t, water_t) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => f32::INFINITY,
            };
            if entity_t < static_nearest {
                proxy_hits += 1;
            }
        }
    }
    assert_eq!(proxy_hits, 370, "entity proxy CPU pin drifted");
}

/// Pure CPU test (not ignored): pins the analytic primary visibility of the synthetic scene.
///
/// The first lead GPU run on the RX 9070 XT measured the exact same primary counts:
/// `hits=2324 sky=1772 directDiffuse=48 ... DXIL=20096B`. The previous GPU assertion required
/// `direct_diffuse >= 2.5% of hits` (59 pixels) and failed at 48. The 48 are exactly the visible
/// top face of the 2x4x2 box; the 452 visible front-face pixels face away from the sun and the
/// 1824 water pixels have diffuse albedo 0 in the prototype.
#[test]
fn analytic_cpu_model_pins_synthetic_primary_counts() {
    let expected = analytic_primary_counts(&camera_constants());
    assert_eq!(
        expected,
        AnalyticPrimary {
            hits: 2324,
            sky: 1772,
            box_front: 452,
            box_top: 48,
            water: 1824,
            direct_diffuse: 48,
        }
    );
    assert_eq!(
        expected.hits + expected.sky,
        u64::from(GRID) * u64::from(GRID)
    );
}

/// Pure CPU pin for the ignored GPU probe's material state: no material table is uploaded, so
/// the primary water branch must select the explicit-class legacy fallback (water, IOR 1.33) and
/// the real Fresnel function must agree with the class's normal-incidence F0.
#[test]
fn analytic_cpu_model_pins_optical_class_fallback_for_the_synthetic_probe() {
    use redstone_rt::materials::OpticalClass;
    let fallback = path_trace::dielectric_optics(0, false);
    assert_eq!(fallback.class, OpticalClass::Water);
    assert_eq!(fallback.ior, path_trace::WATER_IOR);
    assert_eq!(fallback.roughness, path_trace::WATER_ROUGHNESS);
    let normal = path_trace::dielectric_fresnel(1.0 / fallback.ior, 1.0);
    assert!((normal - path_trace::dielectric_f0(fallback.ior)).abs() < 1e-6);
    let glass = path_trace::dielectric_optics(OpticalClass::Glass.flag_bits(), true);
    assert_eq!(glass.class, OpticalClass::Glass);
    assert_eq!(glass.ior, 1.5);
    assert!(
        !path_trace::exit_matches_medium(
            OpticalClass::Water,
            OpticalClass::Glass.flag_bits(),
            true
        ),
        "the exit check must not treat a glass face as the entered water medium"
    );
}

/// RGBA8 2x2 cutout test atlas: white RGB (so only the face tint colours the card) and alpha
/// that exercises both sides of the 0.5 cutoff. Row 0 (v < 0.5) has 127 (reject) / 128 (accept);
/// row 1 (v >= 0.5) has 0 (reject) / 255 (accept). D3D12 row 0 is the top row and the shader
/// filters the single mip level with manual bilinear `Load` taps, top-left origin, no V flip.
const CUTOUT_ATLAS_RGBA: [u8; 16] = [
    255, 255, 255, 127, // row 0, x=0: alpha 127/255 < 0.5 -> rejected
    255, 255, 255, 128, // row 0, x=1: alpha 128/255 >= 0.5 -> accepted
    255, 255, 255, 0, // row 1, x=0: fully transparent -> rejected
    255, 255, 255, 255, // row 1, x=1: fully opaque -> accepted
];

/// One CUTOUT quad at world z=8 spanning x=4..12, y=1..5 (section-local, node origin 0), with a
/// green per-face RGB tint and UVs covering the 2x2 atlas. `QUAD_INDICES` splits it into the two
/// triangles the AnyHit attributes interpolate.
fn cutout_card_section() -> Vec<u8> {
    let mut bytes = vec![0u8; FACE_STRIDE + 128];
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    write_u32(&mut bytes, 0, packed);
    // Word 1: low byte alpha/padding (ff), then R=00, G=ff, B=00 -> green tint.
    write_u32(
        &mut bytes,
        4,
        0x0000_00FF | (0x00u32 << 8) | (0xFFu32 << 16) | (0x00u32 << 24),
    );
    write_u32(&mut bytes, 8, 0xFFFF_FFFF);
    write_u32(&mut bytes, 12, 0xFFFF_FFFF);
    write_u32(&mut bytes, 16, 0xFFFF_FFFF);
    write_u32(&mut bytes, 20, 0);
    let corners: [([f32; 3], [f32; 2]); 4] = [
        ([4.0, 1.0, 8.0], [0.0, 0.0]),
        ([12.0, 1.0, 8.0], [1.0, 0.0]),
        ([12.0, 5.0, 8.0], [1.0, 1.0]),
        ([4.0, 5.0, 8.0], [0.0, 1.0]),
    ];
    let palette_start = FACE_STRIDE;
    for (corner, (xyz, uv)) in corners.iter().enumerate() {
        let offset = palette_start + corner * 32;
        for (axis, value) in xyz.iter().copied().enumerate() {
            write_f32(&mut bytes, offset + axis * 4, value);
        }
        write_f32(&mut bytes, offset + 12, uv[0]);
        write_f32(&mut bytes, offset + 16, uv[1]);
        write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
    }
    bytes
}

/// Add the CUTOUT leaf card to a fresh synthetic scene and rebuild its BLAS/TLAS.
fn open_cutout_scene(device: &Device) -> Result<AccelScene, Box<dyn std::error::Error>> {
    let mut scene = open_scene(device)?;
    let card = cutout_card_section();
    scene.update_section(upload(RtKey::new(2, 1), &card))?;
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    scene.build(device, &mut context)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok(scene)
}

/// Upload the 2x2 RGBA8 atlas into a GPU texture and mint its CPU-readable SRV mirror, exactly
/// like the Java block-atlas view path (`PathTraceAtlasSrv` over a non-shader-visible heap).
fn cutout_atlas(
    device: &Device,
    mut context: CommandContext,
) -> Result<(Texture, DescriptorHeap, PathTraceAtlasSrv), Box<dyn std::error::Error>> {
    let usage = TextureUsage::from_raw(
        TextureUsage::TEXTURE_BINDING | TextureUsage::COPY_DST | TextureUsage::COPY_SRC,
    );
    let description =
        // GpuFormat ordinal 6 is RGBA8_UNORM (DXGI_FORMAT_R8G8B8A8_UNORM = 28 for the SRV view).
        TextureDescription::texture_2d(GpuFormat::try_new(6)?, 2, 2)?.with_usage(usage)?;
    let texture = Texture::create(device, &description)?;
    let mut upload = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, 256)?,
    )?;
    {
        let mut mapped = upload.map(MapAccess::Write, 0, 256)?;
        mapped.as_mut_slice().fill(0);
        mapped.as_mut_slice()[..CUTOUT_ATLAS_RGBA.len()].copy_from_slice(&CUTOUT_ATLAS_RGBA);
    }
    upload.unmap();
    context.begin(device)?;
    context.copy_buffer_to_texture(device, &mut upload, 0, 2, 2, &texture, 0, 0, 0, 0, 2, 2)?;
    context.transition_texture(&texture, ResourceUse::ShaderRead)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, 1, false)?;
    let view = SrvViewDescription::for_texture(texture.description(), 0, 1)?;
    DescriptorWriter::new(device, &heap).write_texture_srv(HeapSlot::new(0), &texture, &view)?;
    let descriptor = heap.cpu_readable_handle(HeapSlot::new(0))?;
    let srv = PathTraceAtlasSrv::new(descriptor, DXGI_FORMAT_R8G8B8A8_UNORM);
    Ok((texture, heap, srv))
}

/// Dispatch the path tracer in a fresh context and read the four RGBA16F signals back.
fn dispatch_and_read(
    device: &Device,
    pipeline: &mut PathTracePipeline,
    scene: &AccelScene,
    atlas: Option<PathTraceAtlasSrv>,
    constants: &PathTraceConstants,
) -> Result<[stats::ReadbackImage; 4], Box<dyn std::error::Error>> {
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    let set = descriptor_set(&context);
    pipeline.upload_materials(set, &[[0.72, 0.66, 0.55, 0.55]])?;
    let uniforms = uniform_buffer(device, constants)?;
    let dd = rgba16f_target(device)?;
    let id = rgba16f_target(device)?;
    let ds = rgba16f_target(device)?;
    let is = rgba16f_target(device)?;
    let targets = PathTraceTargets {
        direct_diffuse: &dd,
        indirect_diffuse: &id,
        direct_specular: &ds,
        indirect_specular: &is,
    };
    path_trace::dispatch(
        device,
        &mut context,
        pipeline,
        scene,
        scene.hit_attribute_binding(),
        atlas,
        targets,
        &uniforms,
        0,
        GRID,
        GRID,
    )?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok([
        stats::read_image(device, &dd)?,
        stats::read_image(device, &id)?,
        stats::read_image(device, &ds)?,
        stats::read_image(device, &is)?,
    ])
}

/// CPU oracle for the leaf card: primary rays that hit the z=8 quad return the interpolated UV.
fn cutout_card_at_pixel(constants: &PathTraceConstants, x: u32, y: u32) -> Option<[f32; 2]> {
    let origin = [
        constants.camera_pos[0],
        constants.camera_pos[1],
        constants.camera_pos[2],
    ];
    let right = constants.camera_right;
    let up = constants.camera_up;
    let forward = constants.camera_forward;
    let ndc_x = (x as f32 + 0.5) * constants.viewport[2] * 2.0 - 1.0;
    let ndc_y = 1.0 - (y as f32 + 0.5) * constants.viewport[3] * 2.0;
    let direction = normalize([
        forward[0] + right[0] * ndc_x * right[3] + up[0] * ndc_y * up[3],
        forward[1] + right[1] * ndc_x * right[3] + up[1] * ndc_y * up[3],
        forward[2] + right[2] * ndc_x * right[3] + up[2] * ndc_y * up[3],
    ]);
    if direction[2].abs() < 1e-8 {
        return None;
    }
    let t = (8.0 - origin[2]) / direction[2];
    if t <= 0.01 {
        return None;
    }
    let px = origin[0] + direction[0] * t;
    let py = origin[1] + direction[1] * t;
    if !(4.0..=12.0).contains(&px) || !(1.0..=5.0).contains(&py) {
        return None;
    }
    Some([(px - 4.0) / 8.0, (py - 1.0) / 4.0])
}

/// CPU mirror of the shader's filtered cutout alpha for the 2x2, one-mip test atlas: manual
/// bilinear `Load` taps (mip 0 only, because `GetDimensions` reports a single level), alpha
/// stays linear, UV clamped, top-left origin without a V flip.
fn cutout_atlas_alpha(uv: [f32; 2]) -> f32 {
    let Some(taps) = path_trace::atlas_bilinear_taps(uv, 2, 2, 0) else {
        return 0.0;
    };
    let mut alpha = 0.0f32;
    for (texel, weight) in taps.texels.iter().zip(taps.weights) {
        let byte = CUTOUT_ATLAS_RGBA[((texel.1 * 2 + texel.0) as usize) * 4 + 3];
        alpha += (f32::from(byte) / 255.0) * weight;
    }
    alpha.clamp(0.0, 1.0)
}

fn guides_close(a: Option<([f32; 3], f32)>, b: Option<([f32; 3], f32)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((ac, af)), Some((bc, bf))) => {
            (0..3).all(|i| (ac[i] - bc[i]).abs() <= 1.5 / 255.0) && (af - bf).abs() <= 2.0 / 127.0
        }
        _ => false,
    }
}

/// Leased-GPU leaf-card probe (P-020d), NOT run in the authoring worktree.
///
/// Adds one CUTOUT card in front of the SOLID box with a 2x2 test atlas (white RGB; alpha
/// 127/128 in one row and 0/255 in the other; green per-face tint). The same camera is dispatched
/// against the baseline SOLID+water scene and the cutout scene, both with the atlas bound.
/// Expected: the filtered alpha at the interpolated UV (manual bilinear over the four clamped
/// mip-0 texels) decides the CUTOUT test; alpha < 0.5 passes through and matches the baseline,
/// alpha >= 0.5 is an opaque card hit carrying the green guide albedo. This exercises the cutout
/// hit group, the AnyHit cutoff boundary, the filtered alpha path and primary-ray pass-through.
/// It does not measure a sun/local-shadow count (the source-contract test pins that the shadow
/// TraceRay lost FORCE_OPAQUE).
#[test]
#[ignore = "GPU lease required: builds a cutout card TLAS, uploads a 2x2 atlas SRV and dispatches the path tracer"]
fn path_trace_cutout_card_alpha_is_sampled_by_the_anyhit_group() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    println!(
        "adapter: {}",
        redstone_gpu::DeviceCaps::summary(device.caps())
    );
    assert!(device.caps().raytracing_tier >= 10, "DXR 1.0 required");
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }
    let baseline = open_scene(&device).expect("baseline scene");
    let cutout = open_cutout_scene(&device).expect("cutout scene");
    assert!(cutout.stats().tlas_ready, "cutout main TLAS active");
    assert!(cutout.stats().water_tlas_ready, "water TLAS still active");
    let atlas_context = CommandContext::new(&device, CommandSync::new()).expect("atlas ctx");
    let (_atlas_texture, _atlas_heap, atlas_srv) =
        cutout_atlas(&device, atlas_context).expect("upload 2x2 atlas");
    let mut pipeline = PathTracePipeline::create(&device).expect("path-trace RTPSO");
    // Upload once so the material count matches the dispatch helper's upload; both dispatches
    // then use identical constants.
    pipeline
        .upload_materials(0, &[[0.72, 0.66, 0.55, 0.55]])
        .expect("prime material row");
    let mut constants = camera_constants();
    constants.set_counts(pipeline.material_count(), pipeline.light_count());
    let baseline_images = dispatch_and_read(
        &device,
        &mut pipeline,
        &baseline,
        Some(atlas_srv),
        &constants,
    )
    .expect("baseline dispatch");
    let cutout_images =
        dispatch_and_read(&device, &mut pipeline, &cutout, Some(atlas_srv), &constants)
            .expect("cutout dispatch");

    let mut card_accepts = 0u64;
    let mut card_rejects = 0u64;
    let mut green_card_pixels = 0u64;
    let mut pass_through_mismatches = 0u64;
    let green_dominant = |guide: Option<([f32; 3], f32)>| -> bool {
        guide.is_some_and(|(albedo, _)| {
            albedo[1] > 0.8 && albedo[1] > albedo[0] * 3.0 && albedo[1] > albedo[2] * 3.0
        })
    };
    for y in 0..GRID {
        for x in 0..GRID {
            let base = baseline_images[0].pixel(x, y);
            let cut = cutout_images[0].pixel(x, y);
            let base_guide = decode_primary_guide(base[3], baseline_images[2].pixel(x, y)[3]);
            let cut_guide = decode_primary_guide(cut[3], cutout_images[2].pixel(x, y)[3]);
            let green = green_dominant(cut_guide);
            if green {
                green_card_pixels += 1;
            }
            match cutout_card_at_pixel(&constants, x, y) {
                Some(uv) => {
                    let alpha = cutout_atlas_alpha(uv);
                    if path_trace::cutout_alpha_passes(alpha) {
                        card_accepts += 1;
                        assert!(
                            green,
                            "accepted cutout texel at ({x},{y}) filtered alpha={alpha} uv={uv:?} \
                             must show the green card guide, got {cut_guide:?}"
                        );
                        assert!(
                            !green_dominant(base_guide),
                            "the baseline SOLID/water pixel at ({x},{y}) should not already be green"
                        );
                    } else {
                        card_rejects += 1;
                        if !guides_close(cut_guide, base_guide) {
                            pass_through_mismatches += 1;
                        }
                        assert!(
                            !green,
                            "rejected cutout texel at ({x},{y}) filtered alpha={alpha} must not show the card"
                        );
                    }
                }
                None => {
                    if !guides_close(cut_guide, base_guide) {
                        pass_through_mismatches += 1;
                    }
                }
            }
        }
    }
    println!(
        "path_trace cutout: cardAccepts={card_accepts} cardRejects={card_rejects} \
         greenCardPixels={green_card_pixels} passThroughMismatches={pass_through_mismatches}"
    );
    assert!(card_accepts > 0, "no accepted alpha texels were visible");
    assert!(card_rejects > 0, "no rejected alpha texels were visible");
    assert!(green_card_pixels >= card_accepts);
    assert_eq!(
        pass_through_mismatches, 0,
        "rays through rejected/absent cutout texels must match the baseline scene"
    );
    validate(&device, &mut validation, debug_layer);
}

/// P-020c per-texel LabPBR probe: binds a synthetic all-metal `_s` sidecar atlas (16 MiB
/// RGBA8, G=255 on every texel) through `PathTracePipeline::upload_labpbr_atlas` and checks
/// that the primary material actually changes versus the exact block-average fallback
/// (no sidecars bound). Never run without a GPU lease: `#[ignore]`.
#[test]
#[ignore = "GPU lease required: uploads synthetic LabPBR sidecar atlases and sets pipeline state"]
fn path_trace_labpbr_sidecars_override_the_block_average_material() {
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    assert!(device.caps().raytracing_tier >= 10, "DXR 1.0 required");
    let scene = open_scene(&device).expect("baseline scene");
    let mut pipeline = PathTracePipeline::create(&device).expect("path-trace RTPSO");
    pipeline
        .upload_materials(0, &[[0.72, 0.66, 0.55, 0.55]])
        .expect("prime material row");
    let mut constants = camera_constants();
    constants.set_counts(pipeline.material_count(), pipeline.light_count());
    let width = redstone_rt::rtpso::PATH_TRACE_LABPBR_ATLAS_WIDTH;
    let height = redstone_rt::rtpso::PATH_TRACE_LABPBR_ATLAS_HEIGHT;
    let fallback =
        dispatch_and_read(&device, &mut pipeline, &scene, None, &constants).expect("fallback");
    let mut specular = vec![0u8; (width * height * 4) as usize];
    for texel in specular.chunks_exact_mut(4) {
        // LabPBR _s all-metal: R=0 (perceptual smoothness 0), G=255 (metal), B=0, A=0.
        texel[1] = 255;
    }
    let mut upload_context =
        CommandContext::new(&device, CommandSync::new()).expect("sidecar upload context");
    upload_context.begin(&device).expect("begin sidecar upload");
    pipeline
        .upload_labpbr_atlas(
            &device,
            &mut upload_context,
            false,
            width,
            height,
            Some(&specular),
            1,
        )
        .expect("upload synthetic _s atlas");
    let ticket = upload_context
        .submit(&device)
        .expect("submit sidecar upload");
    upload_context
        .wait_for_fence(&device, ticket, None)
        .expect("wait sidecar upload");
    upload_context
        .destroy(&device)
        .expect("destroy upload context");
    assert_eq!(
        pipeline.labpbr_flags(),
        redstone_rt::rtpso::PATH_TRACE_LABPBR_FLAG_SPECULAR
            | redstone_rt::rtpso::PATH_TRACE_LABPBR_FLAG_EMISSIVE,
        "uploading `_s` must bind both t12 and the derived t14 emissive atlas"
    );
    assert!(
        pipeline.labpbr_emissive().is_some(),
        "the `_s` upload must derive the t14 emissive atlas"
    );
    let with_sidecar =
        dispatch_and_read(&device, &mut pipeline, &scene, None, &constants).expect("sidecar");
    let mut changed = 0u64;
    for y in 0..GRID {
        for x in 0..GRID {
            let a = fallback[0].pixel(x, y);
            let b = with_sidecar[0].pixel(x, y);
            if a.iter()
                .zip(b.iter())
                .any(|(left, right)| (left - right).abs() > 1e-4)
            {
                changed += 1;
            }
        }
    }
    assert!(
        changed > 0,
        "a bound LabPBR _s sidecar must change at least one primary hit pixel/guide"
    );
    println!(
        "path_trace labpbr: changedPixels={changed} sidecarPixels={}",
        GRID * GRID
    );
}

/// Dispatch the path tracer and read the dedicated u10 additive primary-emission channel.
fn dispatch_and_read_emission(
    device: &Device,
    pipeline: &mut PathTracePipeline,
    scene: &AccelScene,
    constants: &PathTraceConstants,
) -> Result<stats::ReadbackImage, Box<dyn std::error::Error>> {
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    let set = descriptor_set(&context);
    pipeline.upload_materials(set, &[[0.72, 0.66, 0.55, 0.55]])?;
    let uniforms = uniform_buffer(device, constants)?;
    let dd = rgba16f_target(device)?;
    let id = rgba16f_target(device)?;
    let ds = rgba16f_target(device)?;
    let is = rgba16f_target(device)?;
    let targets = PathTraceTargets {
        direct_diffuse: &dd,
        indirect_diffuse: &id,
        direct_specular: &ds,
        indirect_specular: &is,
    };
    path_trace::dispatch(
        device,
        &mut context,
        pipeline,
        scene,
        scene.hit_attribute_binding(),
        None,
        targets,
        &uniforms,
        0,
        GRID,
        GRID,
    )?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    let emission = pipeline
        .primary_emission()
        .ok_or("missing dedicated RGBA16F primary-emission channel (u10) after dispatch")?;
    Ok(stats::read_image(device, emission)?)
}

/// P-020c round-23 regression probe: a synthetic `_s` atlas whose alpha is 100 everywhere must
/// drive primary emission through the dedicated t14 emissive atlas (R=G=B=alpha), while the same
/// atlas with alpha 0 must leave primary emission at its baseline. Never run without a GPU
/// lease: `#[ignore]`.
#[test]
#[ignore = "GPU lease required: uploads synthetic LabPBR sidecars and reads u10 emission"]
fn path_trace_labpbr_emissive_atlas_drives_primary_emission() {
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    assert!(device.caps().raytracing_tier >= 10, "DXR 1.0 required");
    let scene = open_scene(&device).expect("baseline scene");
    let mut pipeline = PathTracePipeline::create(&device).expect("path-trace RTPSO");
    pipeline
        .upload_materials(0, &[[0.72, 0.66, 0.55, 0.55]])
        .expect("prime material row");
    let mut constants = camera_constants();
    constants.set_counts(pipeline.material_count(), pipeline.light_count());
    let width = redstone_rt::rtpso::PATH_TRACE_LABPBR_ATLAS_WIDTH;
    let height = redstone_rt::rtpso::PATH_TRACE_LABPBR_ATLAS_HEIGHT;
    let upload_specular = |pipeline: &mut PathTracePipeline, alpha: u8, generation: u64| {
        let mut specular = vec![0u8; (width * height * 4) as usize];
        for texel in specular.chunks_exact_mut(4) {
            // R=0 (smoothness 0), G=128 (dielectric F0 mid), B=0, A=emissive byte.
            texel[1] = 128;
            texel[3] = alpha;
        }
        let mut upload_context =
            CommandContext::new(&device, CommandSync::new()).expect("sidecar upload context");
        upload_context.begin(&device).expect("begin sidecar upload");
        pipeline
            .upload_labpbr_atlas(
                &device,
                &mut upload_context,
                false,
                width,
                height,
                Some(&specular),
                generation,
            )
            .expect("upload synthetic _s atlas");
        let ticket = upload_context
            .submit(&device)
            .expect("submit sidecar upload");
        upload_context
            .wait_for_fence(&device, ticket, None)
            .expect("wait sidecar upload");
        upload_context
            .destroy(&device)
            .expect("destroy upload context");
    };

    upload_specular(&mut pipeline, 0, 1);
    assert_ne!(
        pipeline.labpbr_flags() & redstone_rt::rtpso::PATH_TRACE_LABPBR_FLAG_EMISSIVE,
        0,
        "the derived t14 emissive atlas must be flagged as bound"
    );
    let dark = dispatch_and_read_emission(&device, &mut pipeline, &scene, &constants)
        .expect("emission with `_s` alpha 0");
    upload_specular(&mut pipeline, 100, 2);
    let lit = dispatch_and_read_emission(&device, &mut pipeline, &scene, &constants)
        .expect("emission with `_s` alpha 100");

    let mut brightened = 0u64;
    let mut max_delta = 0.0f32;
    for y in 0..GRID {
        for x in 0..GRID {
            let a = dark.pixel(x, y);
            let b = lit.pixel(x, y);
            let delta = (b[0] - a[0]).max(b[1] - a[1]).max(b[2] - a[2]);
            if delta > 1.0 / 255.0 {
                brightened += 1;
            }
            max_delta = max_delta.max(delta);
        }
    }
    println!(
        "path_trace labpbr emissive: brightenedPixels={brightened} maxDelta={max_delta:.4} \
         pixels={}",
        GRID * GRID
    );
    assert!(
        brightened > 0,
        "LabPBR `_s` alpha 100 must add primary emission through the t14 emissive atlas"
    );
}
