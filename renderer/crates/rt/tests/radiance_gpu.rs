//! Leased GPU probes for W4.4 radiance and W4.5 reflections.
//!
//! One synthetic scene serves both passes: a SOLID section with a raised box (the occluder/
//! reflection target) plus a seventh baked-palette entry that is a 16×16 water quad at `y = 0`.
//! The TRANSLUCENT upload at the same node has three faces referencing that palette entry, so the
//! scene's **water TLAS** contains only the water quad while the main TLAS contains only the box
//! (the W4.1 layer-2 split).
//!
//! * **Radiance** — depth is a constant `0.5` reconstructed by the row-vector
//!   `mul(float4(ndc, depth, 1), InvViewProj)` the HLSL uses into the `y = 0` receiver plane
//!   `[0,16]²`; the sun is `(0.6, 0.5, 0.2)`. The CPU ray/box model predicts which receivers are
//!   shadowed, so the test asserts `OutReference >= OutRadiance` everywhere and that the shadowed
//!   fraction matches the model — the two-target contract is checked per pixel, not just "non-zero".
//! * **Reflections** — the camera `(8, 6, -2)` looks down at the water; reflection rays hit the
//!   raised box and sample the `SceneColor` copy (filled with `(0.2, 0.6, 0.9)`), while non-water
//!   pixels write `a = 0`. The test checks water coverage, the Fresnel weight range and the
//!   scene-colour hue, and that a scene with no water TLAS is rejected with `NoWaterTlas`.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-radiance --ttl 1500 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test radiance_gpu -- --ignored --nocapture
//! ```

use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, DeviceConfig, GpuFormat};
use redstone_rt::accel::AccelScene;
use redstone_rt::lights::LightStore;
use redstone_rt::radiance;
use redstone_rt::reflections;
use redstone_rt::rtpso::{RadiancePipeline, ReflectionPipeline, SunConeConfig, descriptor_set};
use redstone_rt::scene::{FACE_STRIDE, RtKey, SectionUpload};
use redstone_rt::{stats, sun_mask};
use redstone_shaders::{FrameUniforms, uniforms::Float4x4};

const GRID: u32 = 64;
const WATER_COLOUR: [f32; 3] = [0.2, 0.6, 0.9];
const SUN: [f32; 3] = [0.6, 0.5, 0.2];

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_f32(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn f32_to_half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mantissa = bits & 0x007F_FFFF;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exponent as u16) << 10) | ((mantissa >> 13) as u16)
}

/// The SOLID section: six box faces (palette 0-5) and one water quad (palette 6).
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
        write_u32(&mut bytes, face * FACE_STRIDE + 20, face as u32);
        for (corner, xyz) in corners.iter().enumerate() {
            let offset = palette_start + face * 128 + corner * 32;
            for (axis, value) in xyz.iter().copied().enumerate() {
                write_f32(&mut bytes, offset + axis * 4, value);
            }
            write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
        }
    }
    // Palette entry 6: the water quad (referenced by the water section below).
    for (corner, xyz) in WATER.iter().enumerate() {
        let offset = palette_start + FACES.len() * 128 + corner * 32;
        for (axis, value) in xyz.iter().copied().enumerate() {
            write_f32(&mut bytes, offset + axis * 4, value);
        }
        write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
    }
    bytes
}

/// The water (TRANSLUCENT) section: three faces referencing palette entry 6 (the cached SOLID
/// palette), no trailing palette.
fn water_section() -> Vec<u8> {
    let mut bytes = vec![0u8; 3 * FACE_STRIDE];
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    for face in 0..3 {
        write_u32(&mut bytes, face * FACE_STRIDE, packed);
        write_u32(&mut bytes, face * FACE_STRIDE + 4, 0xFFFF_FFFF);
        write_u32(&mut bytes, face * FACE_STRIDE + 8, 0xFFFF_FFFF);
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

fn build_scene(device: &Device, scene: &mut AccelScene) -> Result<(), Box<dyn std::error::Error>> {
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    scene.build(device, &mut context)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok(())
}

fn upload_depth(
    device: &Device,
    context: &mut CommandContext,
) -> Result<Texture, Box<dyn std::error::Error>> {
    let depth = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(sun_mask::R32F_ORDINAL)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?,
    )?;
    let bytes = u64::from(GRID) * u64::from(GRID) * 4;
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        for word in mapped.as_mut_slice().chunks_exact_mut(4) {
            word.copy_from_slice(&0.5f32.to_le_bytes());
        }
    }
    source.unmap();
    context.copy_buffer_to_texture(
        device,
        &mut source,
        0,
        GRID,
        GRID,
        &depth,
        0,
        0,
        0,
        0,
        GRID,
        GRID,
    )?;
    Ok(depth)
}

/// Create an RGBA16F target and fill it with `colour` (the reflection `SceneColor` input).
fn coloured_texture(
    device: &Device,
    context: &mut CommandContext,
    colour: [f32; 3],
) -> Result<Texture, Box<dyn std::error::Error>> {
    let texture = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(stats::RGBA16F_ORDINAL)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))?,
    )?;
    let row = u64::from(GRID) * 8;
    let pitch = (row + 255) & !255;
    let bytes = pitch * u64::from(GRID);
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        let data = mapped.as_mut_slice();
        for y in 0..GRID as usize {
            for x in 0..GRID as usize {
                let offset = y * pitch as usize + x * 8;
                let mut pixel = [0u16; 4];
                for (index, value) in colour.iter().copied().enumerate() {
                    pixel[index] = f32_to_half(value);
                }
                pixel[3] = f32_to_half(1.0);
                for (index, value) in pixel.iter().enumerate() {
                    data[offset + index * 2..offset + index * 2 + 2]
                        .copy_from_slice(&value.to_le_bytes());
                }
            }
        }
    }
    source.unmap();
    context.copy_buffer_to_texture(
        device,
        &mut source,
        0,
        GRID,
        GRID,
        &texture,
        0,
        0,
        0,
        0,
        GRID,
        GRID,
    )?;
    Ok(texture)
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

/// Radiance uniforms: the row-vector matrix the HLSL uses (`mul(float4(ndc, depth, 1), M)`).
///
/// `M` maps NDC to `(8 * ndc.x + 8, 0, -8 * ndc.y + 8)`, i.e. the `y = 0` receiver plane
/// `[0,16]²`, with `N = +Y`.
fn radiance_uniforms() -> FrameUniforms {
    let mut uniforms = FrameUniforms::zeroed();
    uniforms.set_viewport(GRID, GRID);
    uniforms.set_time(0.0, 0.0, 0.016, 0.0);
    uniforms.set_camera([8.0, 0.0, 8.0]);
    uniforms.set_sun_direction(SUN);
    uniforms.set_pass_params(100.0, 100.0, 0.05);
    uniforms.sky_color = [0.2, 0.3, 0.4, 0.0].into();
    uniforms.sunset_color = [1.0, 0.5, 0.2, 1.0].into();
    uniforms.misc = [0.0, 1.0, 2.0, 0.0].into();
    uniforms.inv_view_proj = Float4x4([
        8.0, 0.0, 0.0, 0.0, // x = 8 * ndc.x (+ camera 8)
        0.0, 0.0, 0.0, 0.0, // y = 0 (receiver plane, camera y = 0)
        0.0, -8.0, 0.0, 0.0, // z = -8 * ndc.y (+ camera 8)
        0.0, 0.0, 0.0, 1.0,
    ]);
    uniforms
}

/// Reflection uniforms: camera basis in `Options[0..3]`, plus a reprojection `ViewProj`.
fn reflection_uniforms() -> FrameUniforms {
    let forward = normalize([0.0, -0.5, 0.866]);
    let right = [1.0, 0.0, 0.0];
    let up = normalize(cross(forward, right));
    let mut uniforms = FrameUniforms::zeroed();
    uniforms.set_viewport(GRID, GRID);
    uniforms.set_time(0.0, 0.0, 0.016, 0.0);
    uniforms.set_camera([8.0, 5.0, -2.0]);
    uniforms.set_sun_direction(SUN);
    uniforms.set_pass_params(100.0, 100.0, 0.05);
    uniforms.sky_color = [0.2, 0.3, 0.4, 0.0].into();
    uniforms.sunset_color = [1.0, 0.5, 0.2, 1.0].into();
    uniforms.misc = [0.0, 1.0, 2.0, 0.0].into();
    uniforms.options[0] = [right[0], right[1], right[2], 0.0];
    uniforms.options[1] = [up[0], up[1], up[2], 0.0];
    uniforms.options[2] = [forward[0], forward[1], forward[2], 0.0];
    uniforms.options[3] = [0.70, 0.70, 0.0, 0.0];
    // Row-vector `mul(float4(H - CameraPosition, 1), ViewProj)`: scale the world hit to [-1,1].
    uniforms.view_proj = Float4x4([
        0.05, 0.0, 0.0, 0.0, 0.0, 0.05, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);
    uniforms
}

fn normalize(vector: [f32; 3]) -> [f32; 3] {
    let length = (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
    [vector[0] / length, vector[1] / length, vector[2] / length]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn uniform_buffer(
    device: &Device,
    uniforms: &FrameUniforms,
) -> Result<Buffer, Box<dyn std::error::Error>> {
    let mut buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, 512)?,
    )?;
    {
        let mut mapped = buffer.map(MapAccess::Write, 0, 512)?;
        mapped.as_mut_slice().copy_from_slice(&uniforms.to_bytes());
    }
    buffer.unmap();
    Ok(buffer)
}

/// The CPU model of the radiance shadow: a receiver at `(x, 0, z)` casts a ray toward the sun.
fn ray_hits_box(origin: [f32; 3], direction: [f32; 3]) -> bool {
    let lo = [7.0f32, 1.0, 11.0];
    let hi = [9.0f32, 5.0, 13.0];
    let mut t_min = 0.0f32;
    let mut t_max = 100.0f32;
    for axis in 0..3 {
        let d = direction[axis];
        if d.abs() < 1e-8 {
            if origin[axis] < lo[axis] || origin[axis] > hi[axis] {
                return false;
            }
            continue;
        }
        let mut t0 = (lo[axis] - origin[axis]) / d;
        let mut t1 = (hi[axis] - origin[axis]) / d;
        if t0 > t1 {
            std::mem::swap(&mut t0, &mut t1);
        }
        t_min = t_min.max(t0);
        t_max = t_max.min(t1);
        if t_min > t_max {
            return false;
        }
    }
    true
}

fn expected_shadowed() -> u32 {
    let direction = normalize(SUN);
    let mut shadowed = 0;
    for y in 0..GRID {
        for x in 0..GRID {
            let world_x = 0.25 * (x as f32 + 0.5);
            let world_z = 0.25 * (y as f32 + 0.5);
            let ndl = direction[1].clamp(0.0, 1.0);
            let origin = [world_x, 0.05 + 0.05 * (1.0 - ndl), world_z];
            if ray_hits_box(origin, direction) {
                shadowed += 1;
            }
        }
    }
    shadowed
}

fn validate(
    device: &Device,
    validation: &mut Option<ValidationTail>,
    debug_layer: bool,
    what: &str,
) {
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
            "{what} validation dirty: {}",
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
    assert_eq!(device.removed_reason(), 0, "{what}: device removed");
}

fn open_scene(device: &Device) -> AccelScene {
    let solid = solid_section();
    let water = water_section();
    let mut scene = AccelScene::new();
    scene
        .update_section(upload(RtKey::new(1, 0), &solid))
        .expect("solid section");
    scene
        .update_section(upload(RtKey::new(1, 2), &water))
        .expect("water section");
    build_scene(device, &mut scene).expect("scene build");
    scene
}

#[test]
#[ignore = "GPU lease required: builds a TLAS/water TLAS and dispatches radiance + reflections"]
fn radiance_and_reflections_match_the_synthetic_scene() {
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
    radiance::set_lighting_mode(true);

    let scene = open_scene(&device);
    let scene_stats = scene.stats();
    assert!(scene_stats.tlas_ready, "main TLAS");
    assert!(scene_stats.water_tlas_ready, "water TLAS");
    println!(
        "scene: {} waterSlot={}",
        scene_stats.line(),
        scene_stats.water_tlas_slot
    );
    let expected = expected_shadowed();
    println!("cpu model: shadowed={expected}/{}", GRID * GRID);

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin uploads");
    let depth = upload_depth(&device, &mut context).expect("depth");
    let radiance_target = rgba16f_target(&device).expect("radiance target");
    let reference_target = rgba16f_target(&device).expect("reference target");
    let water_target = rgba16f_target(&device).expect("reflection target");
    let scene_colour = coloured_texture(&device, &mut context, WATER_COLOUR).expect("scene colour");
    let radiance_uniforms_buffer =
        uniform_buffer(&device, &radiance_uniforms()).expect("radiance uniforms");
    let reflection_uniforms_buffer =
        uniform_buffer(&device, &reflection_uniforms()).expect("reflection uniforms");
    let ticket = context.submit(&device).expect("submit uploads");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("upload fence");

    // -- radiance --------------------------------------------------------------------------
    let mut pipeline = RadiancePipeline::create(&device, SunConeConfig::clamped(0.267, 4))
        .expect("radiance RTPSO");
    assert!(
        pipeline.provenance().contains("build-time dxc"),
        "radiance must hit the build-time artifact: {}",
        pipeline.provenance()
    );
    context.begin(&device).expect("begin radiance");
    radiance::dispatch(
        &device,
        &mut context,
        &pipeline,
        &scene,
        &depth,
        &radiance_target,
        &reference_target,
        &radiance_uniforms_buffer,
        0,
        GRID,
        GRID,
    )
    .expect("radiance dispatch");
    let ticket = context.submit(&device).expect("submit radiance");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("radiance fence");
    let rows = stats::band_rows(GRID);
    let radiance_pixels =
        stats::read_rows(&device, &radiance_target, &rows, 4).expect("radiance readback");
    let reference_pixels =
        stats::read_rows(&device, &reference_target, &rows, 4).expect("reference readback");
    let mut shadowed = 0u32;
    let mut checked = 0u32;
    let mut max_radiance_luma = 0.0f32;
    for (radiance_row, reference_row) in radiance_pixels.iter().zip(&reference_pixels) {
        for (radiance_pixel, reference_pixel) in radiance_row.iter().zip(reference_row) {
            let radiance_luma = 0.2126 * radiance_pixel[0]
                + 0.7152 * radiance_pixel[1]
                + 0.0722 * radiance_pixel[2];
            let reference_luma = 0.2126 * reference_pixel[0]
                + 0.7152 * reference_pixel[1]
                + 0.0722 * reference_pixel[2];
            max_radiance_luma = max_radiance_luma.max(radiance_luma);
            assert!(
                reference_luma + 1e-3 >= radiance_luma,
                "reference must be >= radiance: {reference_luma} < {radiance_luma}"
            );
            if reference_luma - radiance_luma > 0.05 {
                shadowed += 1;
            }
            checked += 1;
        }
    }
    assert!(max_radiance_luma > 0.01, "radiance must be non-zero");
    let shadowed_percent = 100.0 * shadowed as f32 / checked as f32;
    // Sampled rows are 10/30/50/70/90% of the frame; the CPU model is over all 4096 pixels.
    let expected_percent = 100.0 * expected as f32 / (GRID * GRID) as f32;
    println!(
        "radiance: shadowed={shadowed}/{checked} ({shadowed_percent:.1}%) cpu={expected_percent:.1}% \
         maxLuma={max_radiance_luma:.3}"
    );
    assert!(
        (shadowed_percent - expected_percent).abs() < 8.0,
        "shadowed band {shadowed_percent:.1}% vs CPU model {expected_percent:.1}%"
    );
    let radiance_stats = stats::band_stats(&device, &radiance_target, "rt-lighting", "test")
        .expect("radiance stats");
    println!("radiance stats: {}", radiance_stats.summary);
    assert!(radiance_stats.max_luminance > 0.01);

    // -- block lights (W4.10) --------------------------------------------------------------
    let mut lights = LightStore::new();
    assert!(lights.configure(true, 256));
    let mut packed = Vec::new();
    for (x, z) in [(4.0f32, 4.0f32), (12.0, 4.0), (4.0, 12.0), (12.0, 12.0)] {
        // (x,y,z, r,g,b, intensity, range) — the Java `RtxLightCollector` packing.
        packed.extend_from_slice(&[x, 1.5, z, 1.0, 0.6, 0.2, 1.0, 16.0]);
    }
    let stored_lights = lights.set(4, &packed);
    assert_eq!(stored_lights, 4);
    let payload = lights
        .build_grid([8.0, 0.0, 8.0])
        .expect("four-light payload");
    println!(
        "lights: count={} gridStored={} cells={}",
        payload.count,
        payload.stored,
        redstone_rt::lights::GRID_COUNT
    );
    assert_eq!(payload.count, 4);
    assert!(payload.stored > 0, "the grid must contain the lights");
    context.begin(&device).expect("begin lights");
    let set = descriptor_set(&context);
    pipeline
        .upload_lights(set, &payload)
        .expect("upload light payload");
    let mut lights_uniforms = radiance_uniforms();
    lights_uniforms.set_light_count(payload.count);
    let lights_uniform_buffer = uniform_buffer(&device, &lights_uniforms).expect("lights uniforms");
    radiance::dispatch(
        &device,
        &mut context,
        &pipeline,
        &scene,
        &depth,
        &radiance_target,
        &reference_target,
        &lights_uniform_buffer,
        0,
        GRID,
        GRID,
    )
    .expect("radiance dispatch with lights");
    let ticket = context.submit(&device).expect("submit lights");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("lights fence");
    let lights_stats = stats::band_stats(&device, &radiance_target, "rt-lighting-lights", "test")
        .expect("lights radiance stats");
    println!("lights radiance stats: {}", lights_stats.summary);
    let lights_reference =
        stats::band_stats(&device, &reference_target, "rt-lighting-lights-ref", "test")
            .expect("lights reference stats");
    println!("lights reference stats: {}", lights_reference.summary);
    let mean_band = |report: &redstone_rt::stats::BandStatsReport| {
        report.band_luminance.iter().sum::<f64>() / report.band_luminance.len() as f64
    };
    assert!(
        mean_band(&lights_stats) > mean_band(&radiance_stats) + 0.005,
        "block lights must raise the shadowed radiance band ({:.4} -> {:.4})",
        mean_band(&radiance_stats),
        mean_band(&lights_stats)
    );
    assert!(
        mean_band(&lights_reference) > mean_band(&lights_stats),
        "the unshadowed reference must keep at least the shadowed light energy"
    );

    // -- reflections -----------------------------------------------------------------------
    let reflection_pipeline = ReflectionPipeline::create(&device).expect("reflection RTPSO");
    assert!(
        reflection_pipeline.provenance().contains("build-time dxc"),
        "reflections must hit the build-time artifact"
    );
    context.begin(&device).expect("begin reflections");
    reflections::dispatch(
        &device,
        &mut context,
        &reflection_pipeline,
        &scene,
        &depth,
        &water_target,
        &scene_colour,
        &reflection_uniforms_buffer,
        0,
        GRID,
        GRID,
    )
    .expect("reflection dispatch");
    let ticket = context.submit(&device).expect("submit reflections");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("reflection fence");
    let water_pixels =
        stats::read_rows(&device, &water_target, &rows, 4).expect("reflection readback");
    let mut covered = 0u32;
    let mut scene_colour_pixels = 0u32;
    let mut max_water_luma = 0.0f32;
    for row in &water_pixels {
        for pixel in row {
            let alpha = pixel[3];
            assert!(
                (0.0..=1.0).contains(&alpha),
                "Fresnel weight out of range: {alpha}"
            );
            if alpha > 0.01 {
                covered += 1;
                let luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
                max_water_luma = max_water_luma.max(luma);
                // The scene-colour copy has g/r = 3; the sky has g/r = 1.5.
                if alpha > 0.01 && pixel[0] > 1e-4 {
                    let ratio = pixel[1] / pixel[0];
                    if (2.5..=3.5).contains(&ratio) {
                        scene_colour_pixels += 1;
                    }
                }
            }
        }
    }
    let coverage = 100.0 * covered as f32 / checked as f32;
    println!(
        "reflections: coverage={coverage:.1}% sceneColour={scene_colour_pixels} maxLuma={max_water_luma:.3}"
    );
    assert!(
        coverage > 10.0,
        "water coverage {coverage:.1}% is too small"
    );
    assert!(coverage < 100.0, "some pixels must be sky/not water");
    assert!(max_water_luma > 0.005, "reflections must be non-zero");
    assert!(
        scene_colour_pixels > 0,
        "at least one reflection must sample SceneColor (t3)"
    );
    let reflection_stats = stats::band_stats(&device, &water_target, "rt-reflection", "test")
        .expect("reflection stats");
    println!("reflection stats: {}", reflection_stats.summary);
    assert!(reflection_stats.max_luminance > 0.005);

    // -- water TLAS missing is a typed rejection --------------------------------------------
    let mut dry = AccelScene::new();
    let solid = solid_section();
    dry.update_section(upload(RtKey::new(2, 0), &solid))
        .expect("solid-only section");
    build_scene(&device, &mut dry).expect("solid-only build");
    assert!(dry.active_tlas().is_some());
    assert!(dry.active_water_tlas().is_none());
    context.begin(&device).expect("begin missed water");
    let error = reflections::dispatch(
        &device,
        &mut context,
        &reflection_pipeline,
        &dry,
        &depth,
        &water_target,
        &scene_colour,
        &reflection_uniforms_buffer,
        0,
        GRID,
        GRID,
    )
    .expect_err("no water TLAS must be rejected");
    println!("no-water rejection: {error}");
    assert!(matches!(error, redstone_rt::dxr::DxrError::NoWaterTlas));
    let ticket = context.submit(&device).expect("submit empty");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("empty fence");
    context.destroy(&device).expect("destroy context");

    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    for needle in [
        "[rt-lighting] radiance RTPSO ready: shader=authored-hlsl",
        "rootSig=b0/t0/t1/u0,u1/t2,t3",
        "[rt-lighting] radiance pass first dispatch: 64x64",
        "[rt-lighting] lights: count=4 gridStored=",
        "[rt-reflection] RTPSO ready: shader=authored-hlsl",
        "rootSig=b0/t0/t1/t2,t3/u0",
        "[rt-reflection] first dispatch ok: 64x64",
    ] {
        let found = log.lines().any(|line| line.contains(needle));
        println!("log contains {needle:?}: {found}");
        assert!(found, "dll-diag.log is missing {needle:?}");
    }
    validate(
        &device,
        &mut validation,
        debug_layer,
        "radiance/reflections",
    );
}
