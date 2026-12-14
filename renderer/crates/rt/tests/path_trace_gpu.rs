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
//!   * at least 25 % of pixels are primary hits (alpha=1 in all four outputs), every sky pixel is
//!     all-zero/alpha=0, and hit pixels produce nonzero direct diffuse, direct specular, and
//!     indirect energy (this is the "the path tracer actually traced more than the primary ray"
//!     assertion);
//!   * no device removal; validation/DRED lines are printed when enabled.
//!
//! These assertions are deliberately statistical, not a golden image: the CPU baseline for the
//! analytic synthetic scene is future work in the design document. A green CPU build says
//! nothing about the GPU probe until this test is actually run.

use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, DeviceConfig, GpuFormat};
use redstone_rt::accel::AccelScene;
use redstone_rt::path_trace::{
    self, DEFAULT_FIREFLY_CLAMP, DEFAULT_MAX_BOUNCES, PathTraceConstants, PathTraceTargets,
};
use redstone_rt::rtpso::{PathTracePipeline, descriptor_set};
use redstone_rt::scene::{FACE_STRIDE, RtKey, SectionUpload};
use redstone_rt::stats;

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
        write_u32(&mut bytes, face * FACE_STRIDE + 20, face as u32);
        for (corner, xyz) in corners.iter().enumerate() {
            let offset = palette_start + face * 128 + corner * 32;
            for (axis, value) in xyz.iter().copied().enumerate() {
                write_f32(&mut bytes, offset + axis * 4, value);
            }
            write_u32(&mut bytes, offset + 20, 0xFFFF_FFFF);
        }
    }
    for (corner, xyz) in WATER.iter().enumerate() {
        let offset = palette_start + FACES.len() * 128 + corner * 32;
        for (axis, value) in xyz.iter().copied().enumerate() {
            write_f32(&mut bytes, offset + axis * 4, value);
        }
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
        &pipeline,
        &scene,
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
    let total = u64::from(GRID) * u64::from(GRID);
    let mut hits = 0u64;
    let mut sky = 0u64;
    let mut nonzero_dd = 0u64;
    let mut nonzero_ds = 0u64;
    let mut nonzero_indirect = 0u64;
    let clamp = DEFAULT_FIREFLY_CLAMP + 1.0;
    for y in 0..GRID {
        for x in 0..GRID {
            let pixels = [
                images[0].pixel(x, y),
                images[1].pixel(x, y),
                images[2].pixel(x, y),
                images[3].pixel(x, y),
            ];
            for pixel in pixels {
                for value in pixel {
                    assert!(value.is_finite(), "non-finite output at ({x},{y})");
                    assert!(value >= -1e-4, "negative output {value} at ({x},{y})");
                    assert!(value <= clamp, "firefly clamp violated: {value}");
                }
            }
            let covered = pixels.iter().all(|p| p[3] > 0.5);
            let uncovered = pixels
                .iter()
                .all(|p| p[3] == 0.0 && p[0] == 0.0 && p[1] == 0.0 && p[2] == 0.0);
            if covered {
                hits += 1;
                let luminance = |p: [f32; 4]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                if luminance(pixels[0]) > 1e-5 {
                    nonzero_dd += 1;
                }
                if luminance(pixels[2]) > 1e-5 {
                    nonzero_ds += 1;
                }
                if luminance(pixels[1]) + luminance(pixels[3]) > 1e-5 {
                    nonzero_indirect += 1;
                }
            } else if uncovered {
                sky += 1;
            } else {
                panic!("mixed coverage alpha at ({x},{y}): {pixels:?}");
            }
        }
    }
    println!(
        "path_trace: pixels={total} hits={hits} sky={sky} directDiffuse={nonzero_dd} \
         directSpecular={nonzero_ds} indirect={nonzero_indirect} clamp={DEFAULT_FIREFLY_CLAMP} \
         DXIL={}B",
        pipeline.dxil_bytes()
    );
    assert!(
        hits * 4 >= total,
        "expected >=25% primary hits, got {hits}/{total}"
    );
    assert!(sky > 0, "camera/frustum should include some sky pixels");
    assert!(
        nonzero_dd * 40 >= hits,
        "expected >=2.5% of hits with direct diffuse, got {nonzero_dd}/{hits}"
    );
    assert!(
        nonzero_ds * 50 >= hits,
        "expected >=2% of hits with direct specular, got {nonzero_ds}/{hits}"
    );
    assert!(
        nonzero_indirect * 10 >= hits,
        "expected >=10% of hits with indirect energy, got {nonzero_indirect}/{hits}"
    );
    validate(&device, &mut validation, debug_layer);
}
