//! Leased GPU probes for the sun mask:
//!
//! * `authored_mask_dispatch_matches_the_scene` (W4.3): the **authored**
//!   `rt_sun_cone_shadow.hlsl` over a synthetic scene, with the real 336-byte
//!   `ShaderPackUniforms` block, an orthographic depth texture, the RGBA16F visibility target and
//!   the five-band `rtMaskStats` readback. Two sun angles are exercised: the shipped profile
//!   (`spp=4`, `0.267°`) must hit the **build-time DXC artifact**, and an 8° cone must miss it and
//!   fall back to the runtime DXC compile — so one run proves both shader sources. 600 recorded
//!   dispatches prove the oracle's `rt-shadow ok #600` liveness line.
//! * `sun_mask_dispatch_probe_requires_a_lease` (W4.1): the tiny synthetic `sun_mask_probe`
//!   kernel with an analytic 2048/2048 lit/shadowed split.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-scene --ttl 900 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test sun_mask_gpu -- --ignored --nocapture
//! ```
//!
//! The synthetic scene is a single wall quad in the plane `x = 8` spanning `y ∈ [0, 4]`,
//! `z ∈ [0, 16]` (one packed section at node `(0, 0, 0)`). Receivers sit on a 64×64 grid over
//! `[0, 16]²` at `y = 0.5`, so a +x sun shadows exactly the columns with `x < 8`: 2048 lit /
//! 2048 shadowed. `renderer/docs/RT.md` §8 records the contract; the authored
//! `rt_sun_cone_shadow.hlsl` (depth + 336-byte uniforms + cone samples) is W4.3.

use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, DeviceConfig};
use redstone_rt::accel::AccelScene;
use redstone_rt::rtpso::{MaskPipeline, SunConeConfig};
use redstone_rt::scene::{FACE_STRIDE, RtKey, SectionUpload};
use redstone_rt::sun_mask;
use redstone_shaders::FrameUniforms;

/// `true` when the environment variable is exactly `"1"` (the W2/DIAG convention).
fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_f32(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// One packed section whose only face is the probe's wall quad at `x = 8`.
///
/// The face base is the packed `(7, 7, 7)` -> `(0, 0, 0)`; the single baked-palette entry carries
/// the wall's four unit-quad corners, which is legal because a palette entry is 4 arbitrary
/// `float3` corner offsets (`packed_vertex.rs:23-28`).
fn wall_section() -> Vec<u8> {
    let mut bytes = vec![0u8; FACE_STRIDE + 128];
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    write_u32(&mut bytes, 0, packed);
    write_u32(&mut bytes, 4, 0xFFFF_FFFF);
    write_u32(&mut bytes, 8, 0xFFFF_FFFF);
    write_u32(&mut bytes, 20, 0);
    let corners = [
        [8.0f32, 0.0, 0.0],
        [8.0, 4.0, 0.0],
        [8.0, 4.0, 16.0],
        [8.0, 0.0, 16.0],
    ];
    for (corner, xyz) in corners.into_iter().enumerate() {
        let base = FACE_STRIDE + corner * 32;
        for (axis, value) in xyz.into_iter().enumerate() {
            write_f32(&mut bytes, base + axis * 4, value);
        }
        write_u32(&mut bytes, base + 20, 0xFFFF_FFFF);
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

/// Record one scene build on a fresh submission and wait for it.
fn build_scene(device: &Device, scene: &mut AccelScene) -> Result<(), Box<dyn std::error::Error>> {
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    scene.build(device, &mut context)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok(())
}

/// A six-face box `(-1, 0, -1) .. (1, 3, 1)` as one packed section (6 faces + 6 palette quads).
///
/// This is the occluder the authored mask traces against; the receiver plane comes from the depth
/// texture, not from TLAS geometry, exactly like the game (terrain receivers are the depth buffer).
fn box_section() -> Vec<u8> {
    const CORNERS: [&[[f32; 3]; 4]; 6] = [
        // -X
        &[
            [-1.0, 0.0, -1.0],
            [-1.0, 0.0, 1.0],
            [-1.0, 3.0, 1.0],
            [-1.0, 3.0, -1.0],
        ],
        // +X
        &[
            [1.0, 0.0, -1.0],
            [1.0, 0.0, 1.0],
            [1.0, 3.0, 1.0],
            [1.0, 3.0, -1.0],
        ],
        // -Y
        &[
            [-1.0, 0.0, -1.0],
            [1.0, 0.0, -1.0],
            [1.0, 0.0, 1.0],
            [-1.0, 0.0, 1.0],
        ],
        // +Y
        &[
            [-1.0, 3.0, -1.0],
            [1.0, 3.0, -1.0],
            [1.0, 3.0, 1.0],
            [-1.0, 3.0, 1.0],
        ],
        // -Z
        &[
            [-1.0, 0.0, -1.0],
            [1.0, 0.0, -1.0],
            [1.0, 3.0, -1.0],
            [-1.0, 3.0, -1.0],
        ],
        // +Z
        &[
            [-1.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 3.0, 1.0],
            [-1.0, 3.0, 1.0],
        ],
    ];
    let faces = CORNERS.len();
    let mut bytes = vec![0u8; faces * FACE_STRIDE + faces * 128];
    let palette_start = faces * FACE_STRIDE;
    let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
    for (face, corners) in CORNERS.into_iter().enumerate() {
        let base = face * FACE_STRIDE;
        write_u32(&mut bytes, base, packed);
        write_u32(&mut bytes, base + 4, 0xFFFF_FFFF);
        write_u32(&mut bytes, base + 8, 0xFFFF_FFFF);
        write_u32(&mut bytes, base + 20, face as u32);
        for (corner, xyz) in corners.iter().enumerate() {
            let offset = palette_start + face * 128 + corner * 32;
            for (axis, value) in xyz.iter().copied().enumerate() {
                write_f32(&mut bytes, offset + axis * 4, value);
            }
            write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
        }
    }
    bytes
}

/// The mask's synthetic camera: an orthographic NDC → world mapping.
///
/// Column-major (JOML order, `mul(A, v)`):
/// `x_world = 8 * ndc.x`, `y_world = 0` (the receiver plane), `z_world = 8 * ndc.y`.
fn ortho_inv_view_proj() -> [f32; 16] {
    [
        8.0, 0.0, 0.0, 0.0, // column 0: x_world = 8 * ndc.x
        0.0, 0.0, -8.0, 0.0, // column 1: z_world = -8 * ndc.y (N = +Y)
        0.0, 0.0, 0.0, 0.0, // column 2: depth does not move the receiver plane
        0.0, 0.0, 0.0, 1.0, // column 3: w = 1
    ]
}

/// The uniform block the mask reads (camera at the origin, sun above the horizon).
fn mask_uniforms(sun: [f32; 3]) -> FrameUniforms {
    let mut uniforms = FrameUniforms::zeroed();
    uniforms.set_viewport(64, 64);
    uniforms.set_time(0.0, 0.0, 0.016, 0.0);
    uniforms.set_camera([0.0, 0.0, 0.0]);
    uniforms.set_sun_direction(sun);
    uniforms.set_pass_params(100.0, 100.0, 0.05);
    uniforms.inv_view_proj = redstone_shaders::uniforms::Float4x4(ortho_inv_view_proj());
    uniforms
}

/// The receiver point the shader reconstructs for pixel `(x, y)` (64×64, depth ignored by the
/// orthographic matrix).
fn receiver_point(x: u32, y: u32) -> [f32; 3] {
    let ndc_x = 2.0 * (x as f32 + 0.5) / 64.0 - 1.0;
    let ndc_y = -(2.0 * (y as f32 + 0.5) / 64.0 - 1.0);
    [8.0 * ndc_x, 0.0, -8.0 * ndc_y]
}

/// CPU model of one sun ray against the box (slab test).
fn ray_hits_box(origin: [f32; 3], direction: [f32; 3]) -> bool {
    let lo = [-1.0f32, 0.0, -1.0];
    let hi = [1.0f32, 3.0, 1.0];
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
    t_max > t_min
}

/// The analytic hard-shadow expectation: how many pixels' central ray hits the box.
fn expected_shadowed(sun: [f32; 3]) -> u32 {
    let mut shadowed = 0;
    let length = (sun[0] * sun[0] + sun[1] * sun[1] + sun[2] * sun[2]).sqrt();
    let direction = [sun[0] / length, sun[1] / length, sun[2] / length];
    for y in 0..64 {
        for x in 0..64 {
            let mut point = receiver_point(x, y);
            let n_dot_l = direction[1].clamp(0.0, 1.0);
            point[1] += 0.05 + 0.05 * (1.0 - n_dot_l);
            if ray_hits_box(point, direction) {
                shadowed += 1;
            }
        }
    }
    shadowed
}

/// Create the R32_FLOAT depth texture and upload a constant `0.5` (the mask's NDC z).
fn upload_depth(
    device: &Device,
    context: &mut CommandContext,
    fill: f32,
) -> Result<Texture, Box<dyn std::error::Error>> {
    let depth = Texture::create(
        device,
        &TextureDescription::texture_2d(
            redstone_gpu::GpuFormat::try_new(sun_mask::R32F_ORDINAL)?,
            64,
            64,
        )?
        .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?,
    )?;
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, 64 * 64 * 4)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, 64 * 64 * 4)?;
        for word in mapped.as_mut_slice().chunks_exact_mut(4) {
            word.copy_from_slice(&fill.to_le_bytes());
        }
    }
    source.unmap();
    context.copy_buffer_to_texture(device, &mut source, 0, 64, 64, &depth, 0, 0, 0, 0, 64, 64)?;
    Ok(depth)
}

#[test]
#[ignore = "GPU lease required: creates a D3D12 device, builds a TLAS and dispatches the authored mask"]
fn authored_mask_dispatch_matches_the_scene() {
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

    let box_bytes = box_section();
    let mut scene = AccelScene::new();
    scene
        .update_section(upload(RtKey::new(1, 0), &box_bytes))
        .expect("box section");
    build_scene(&device, &mut scene).expect("scene build");
    let stats = scene.stats();
    assert!(stats.tlas_ready);
    assert_eq!(stats.triangles, 12, "a cube is 12 triangles");
    println!("scene: {}", stats.line());

    let sun = [1.0f32, 0.35, 0.15];
    let uniforms = mask_uniforms(sun);
    let expected_shadowed = expected_shadowed(sun);
    println!("cpu model: shadowed={expected_shadowed}/4096");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin");
    let depth = upload_depth(&device, &mut context, 0.5).expect("depth upload");
    let visibility = Texture::create(
        &device,
        &TextureDescription::texture_2d(
            redstone_gpu::GpuFormat::try_new(sun_mask::RGBA16F_ORDINAL).expect("RGBA16F"),
            64,
            64,
        )
        .expect("visibility description")
        .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))
        .expect("visibility usage"),
    )
    .expect("visibility texture");
    let mut uniform_buffer = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, 512).expect("uniform size"),
    )
    .expect("uniform buffer");
    {
        let mut mapped = uniform_buffer.map(MapAccess::Write, 0, 512).expect("map");
        mapped.as_mut_slice().copy_from_slice(&uniforms.to_bytes());
    }
    uniform_buffer.unmap();
    let ticket = context.submit(&device).expect("submit upload");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("upload fence");
    // Verify the depth upload before blaming the shader: the readback must be the constant fill.
    {
        let mut readback = Buffer::create(
            &device,
            BufferUsage::READBACK,
            BufferDescription::for_buffer(4, 64 * 64 * 4).expect("readback size"),
        )
        .expect("depth readback");
        context.begin(&device).expect("begin depth readback");
        context
            .copy_texture_to_buffer(&depth, 0, 0, 0, 0, 64, 64, &readback, 0)
            .expect("depth readback copy");
        let ticket = context.submit(&device).expect("submit depth readback");
        context
            .wait_for_fence(&device, ticket, None)
            .expect("depth readback fence");
        let mapped = readback
            .map(MapAccess::Read, 0, 16)
            .expect("map depth readback");
        let first = f32::from_le_bytes([
            mapped.as_slice()[0],
            mapped.as_slice()[1],
            mapped.as_slice()[2],
            mapped.as_slice()[3],
        ]);
        println!("depth readback sample: {first}");
        assert!(
            (first - 0.5).abs() < 1e-6,
            "depth upload did not land: {first}"
        );
    }
    let uniform_bytes = uniforms.to_bytes();
    println!(
        "uniform invViewProj[0]={} camera={:?} sun={:?} va=0x{:x}",
        f32::from_le_bytes([
            uniform_bytes[144],
            uniform_bytes[145],
            uniform_bytes[146],
            uniform_bytes[147]
        ]),
        &uniform_bytes[32..48],
        &uniform_bytes[48..64],
        uniform_buffer.gpu_virtual_address()
    );

    // -- hard cone: the shipped profile must use the build-time artifact --------------------
    let hard = MaskPipeline::create(&device, SunConeConfig::clamped(0.267, 4)).expect("hard RTPSO");
    assert!(
        hard.provenance().contains("build-time dxc"),
        "0.267deg/4spp must hit the build-time artifact: {}",
        hard.provenance()
    );
    context.begin(&device).expect("begin hard");
    sun_mask::dispatch(
        &device,
        &mut context,
        &hard,
        &scene,
        &depth,
        &visibility,
        &uniform_buffer,
        0,
        64,
        64,
    )
    .expect("hard dispatch");
    let ticket = context.submit(&device).expect("submit hard");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("hard fence");
    let hard_stats =
        sun_mask::mask_stats(&device, &visibility, "mask-test", "hard-0.267").expect("hard stats");
    println!("hard: {}", hard_stats.summary);
    let observed_shadowed = hard_stats.shadowed_percent / 100.0 * 4096.0;
    assert!(
        (observed_shadowed - expected_shadowed as f32).abs() < 64.0,
        "shadowed {observed_shadowed:.0} vs CPU model {expected_shadowed} (tolerance 64 px)"
    );
    assert!(
        hard_stats.penumbra_percent < 1.0,
        "a 0.267deg cone at these distances is sub-pixel: penumbra={}",
        hard_stats.penumbra_percent
    );
    assert!(
        hard_stats.miss_probe_percent > 99.0,
        "the guaranteed-miss probe must be delivered: {}",
        hard_stats.miss_probe_percent
    );

    // -- wide cone: misses the artifact table and compiles through the runtime DXC fallback ---
    let wide = MaskPipeline::create(&device, SunConeConfig::clamped(8.0, 4)).expect("wide RTPSO");
    assert!(
        wide.provenance().contains("runtime dxc"),
        "8deg must use the runtime DXC fallback: {}",
        wide.provenance()
    );
    context.begin(&device).expect("begin wide");
    sun_mask::dispatch(
        &device,
        &mut context,
        &wide,
        &scene,
        &depth,
        &visibility,
        &uniform_buffer,
        0,
        64,
        64,
    )
    .expect("wide dispatch");
    let ticket = context.submit(&device).expect("submit wide");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wide fence");
    let wide_stats =
        sun_mask::mask_stats(&device, &visibility, "mask-test", "wide-8.0").expect("wide stats");
    println!("wide: {}", wide_stats.summary);
    assert!(
        wide_stats.penumbra_percent > 0.5,
        "an 8deg cone must resolve a penumbra band: {}",
        wide_stats.penumbra_percent
    );
    assert!(
        (wide_stats.mean - hard_stats.mean).abs() < 0.03,
        "a wider cone integrates the same shadow, mean {} vs {}",
        wide_stats.mean,
        hard_stats.mean
    );

    // -- dispatch liveness: the oracle's every-600 line --------------------------------------
    context.begin(&device).expect("begin liveness");
    for _ in 0..600 {
        sun_mask::dispatch(
            &device,
            &mut context,
            &hard,
            &scene,
            &depth,
            &visibility,
            &uniform_buffer,
            0,
            64,
            64,
        )
        .expect("liveness dispatch");
    }
    let ticket = context.submit(&device).expect("submit liveness");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("liveness fence");
    context.destroy(&device).expect("destroy context");

    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    for needle in [
        "rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg",
        "rootSig=b0/t0/t1/u0",
        "rt-shadow first dispatch: 64x64",
        "rt-shadow ok #600: 64x64",
        "rt-shadow mask probe:", // the synthetic probe line from the sibling test (same file)
    ] {
        let found = log.lines().any(|line| line.contains(needle));
        println!("log contains {needle:?}: {found}");
        if needle != "rt-shadow mask probe:" {
            assert!(found, "dll-diag.log is missing {needle:?}");
        }
    }
    for path in &hard_stats.pgm_paths {
        assert!(
            path.is_file(),
            "PGM dump {} was not written",
            path.display()
        );
        println!("pgm: {}", path.display());
    }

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
            "validation session is dirty: {}",
            counts.summary()
        );
        println!("validation: {} clean=true", counts.summary());
    }
    if device.dred_armed() {
        if let Some(summary) = device.dred_summary() {
            assert!(summary.breadcrumbs.is_empty(), "DRED breadcrumbs");
            assert!(summary.page_fault.is_none(), "DRED page fault");
            println!("dred: armed breadcrumbs=0 pagefault=none");
        }
    }
    assert_eq!(device.removed_reason(), 0, "device removed");
}

#[test]
#[ignore = "GPU lease required: creates a D3D12 device, builds a TLAS and dispatches rays"]
fn sun_mask_dispatch_probe_requires_a_lease() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let caps = device.caps();
    println!("adapter: {}", redstone_gpu::DeviceCaps::summary(caps));
    assert!(
        caps.raytracing_tier >= 10,
        "DXR tier {} < 1.0",
        caps.raytracing_tier
    );
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }

    let wall = wall_section();
    let mut scene = AccelScene::new();
    scene
        .update_section(upload(RtKey::new(1, 0), &wall))
        .expect("wall section");
    build_scene(&device, &mut scene).expect("scene build");
    let stats = scene.stats();
    assert!(stats.tlas_ready, "the mask needs a built TLAS");
    assert_eq!(stats.tlas_failures, 0);
    assert_eq!(stats.built_sections, 1);
    assert_eq!(stats.triangles, 2, "one quad = two triangles");
    println!("scene: {}", stats.line());

    let report = sun_mask::probe(&device, &scene, sun_mask::PROBE_GRID).expect("mask probe");
    println!("{}", report.line());
    let model = sun_mask::expected_probe(sun_mask::PROBE_GRID);
    assert_eq!(report.lit_pixels, model.lit, "lit half");
    assert_eq!(report.shadowed_pixels, model.shadowed, "shadowed half");
    assert_eq!(report.unexpected_pixels, 0);
    assert!(
        (report.mean_visibility - 0.5).abs() < 1e-4,
        "mean visibility {} should be 0.5",
        report.mean_visibility
    );
    assert!(report.matches_expected());

    // The evidence line must be in dll-diag.log, not just stdout.
    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    let line = log
        .lines()
        .rev()
        .find(|line| line.contains("rt-shadow mask probe:"))
        .expect("the mask probe must log its evidence line")
        .to_owned();
    println!("evidence: {line}");
    assert!(
        line.contains("grid=64x64 lit=2048 shadowed=2048 unexpected=0 mean=0.5000"),
        "unexpected mask line: {line}"
    );
    assert!(line.contains("fence="));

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
            "validation session is dirty: {}",
            counts.summary()
        );
        println!(
            "validation: {} samples={} clean=true",
            counts.summary(),
            tail.infoqueue_samples()
        );
    } else {
        println!("validation: sink unavailable (debug layer off)");
    }
    if device.dred_armed() {
        match device.dred_summary() {
            Some(summary) => {
                assert!(
                    summary.breadcrumbs.is_empty(),
                    "DRED breadcrumbs: {}",
                    summary.to_line()
                );
                assert!(summary.page_fault.is_none(), "DRED page fault");
                println!("dred: armed breadcrumbs=0 pagefault=none");
            }
            None => println!("dred: armed but the DRED interface is unavailable"),
        }
    } else {
        println!("dred: not armed (DX12_DRED unset)");
    }
    assert_eq!(
        device.removed_reason(),
        0,
        "device removed during the mask probe"
    );
}
