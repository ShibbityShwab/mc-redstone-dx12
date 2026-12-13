//! Leased GPU probe for the W4.7 G-buffer: dispatch the real `rt_gbuffer.hlsl` compute pass and
//! prove what the six guide UAVs actually contain.
//!
//! The synthetic frame is 64x64:
//!
//! * depth is an orthographic reversed-Z-style plane: the top 8 rows (12.5%) are `0.0` (sky) and
//!   the rest are `0.5`, so `linearDepth == 0` must hold exactly on the sky rows and be positive on
//!   every surface row;
//! * the camera block is built in the Java layout ([`GbufferTestCamera`]) with `InvVP` = the inverse
//!   of the orthographic projection and a light direction that puts the sun on the visible face;
//! * colour is a constant warm grey, visibility is fully lit, the water mask is black.
//!
//! Assertions are numeric, not "the pass ran": decoded octa normals face the sun on the surface
//! rows, the diffuse albedo is the expected illuminant-divided value (`enc ≈ sqrt(pow(c, 2.2) /
//! 1.15)`), the 5 sampled bands report 100% sky exactly for the sky row, and the guide line is the
//! one-shot readback the Java `MASK GBUFFER` evidence prints.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-gbuffer --ttl 1800 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test gbuffer_gpu -- --ignored --nocapture
//! ```

use redstone_gpu::Device;
use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{DeviceConfig, GpuFormat};
use redstone_rt::gbuffer::{self, CAMERA_BLOCK_FLOATS, CameraBlock, GbufferInputs, GbufferRuntime};
use redstone_rt::materials::{GRID_CELLS, MaterialStore, section_node};

const GRID: u32 = 64;
const SKY_ROWS: u32 = 8;

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

fn f32_to_half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exponent as u16) << 10) | ((bits >> 13) as u16 & 0x03FF)
}

/// The Java `float[86]` layout: viewProj, invViewProj, prevViewProj, view, projection, camera xyz,
/// light->target xyz. All matrices are written column-major (JOML's `get(float[])`), which is what
/// the HLSL's column-vector `mul(A, v)` consumes.
fn java_camera_block(view_proj: [f32; 16], inv_view_proj: [f32; 16]) -> [f32; 86] {
    let mut block = [0.0f32; CAMERA_BLOCK_FLOATS];
    block[0..16].copy_from_slice(&view_proj);
    block[16..32].copy_from_slice(&inv_view_proj);
    block[32..48].copy_from_slice(&view_proj);
    block[48..64].copy_from_slice(&view_proj);
    block[64..80].copy_from_slice(&view_proj);
    // Camera at the world origin; the plane is camera-relative in this probe.
    block[80] = 0.0;
    block[81] = 0.0;
    block[82] = 0.0;
    // light -> target = -Z, so the shader's negated direction (towards the sun) is +Z. The
    // reconstructed plane's central-difference normal is +Z (the HLSL cross order), so the
    // surface is fully lit and the decoded guide is checkable.
    block[83] = 0.0;
    block[84] = 0.0;
    block[85] = -1.0;
    block
}

/// Orthographic world->clip: x,y in [-16,16] -> ndc, world z in [-100,0] -> clip z in [0,1], w=1.
fn ortho_view_proj() -> [f32; 16] {
    // Column-major: clip.x = world.x/16, clip.y = world.y/16, clip.z = world.z/100 + 0.5.
    [
        1.0 / 16.0,
        0.0,
        0.0,
        0.0, //
        0.0,
        1.0 / 16.0,
        0.0,
        0.0, //
        0.0,
        0.0,
        1.0 / 100.0,
        0.0, //
        0.0,
        0.0,
        0.5,
        1.0,
    ]
}

/// Inverse of [`ortho_view_proj`]: clip -> world (`world.z = 100 * clip.z - 50`).
fn ortho_inv_view_proj() -> [f32; 16] {
    [
        16.0, 0.0, 0.0, 0.0, //
        0.0, 16.0, 0.0, 0.0, //
        0.0, 0.0, 100.0, 0.0, //
        0.0, 0.0, -50.0, 1.0,
    ]
}

fn test_camera() -> CameraBlock {
    CameraBlock::parse(&java_camera_block(ortho_view_proj(), ortho_inv_view_proj()))
        .expect("finite camera block")
}

fn upload_r32(
    device: &Device,
    context: &mut CommandContext,
    values: &[f32],
) -> Result<(Texture, Buffer), Box<dyn std::error::Error>> {
    let texture = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(44)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?,
    )?;
    let pitch = (u64::from(GRID) * 4 + 255) & !255;
    let bytes = pitch * u64::from(GRID);
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        let data = mapped.as_mut_slice();
        data.fill(0);
        for y in 0..GRID as usize {
            for x in 0..GRID as usize {
                let offset = y * pitch as usize + x * 4;
                data[offset..offset + 4]
                    .copy_from_slice(&values[y * GRID as usize + x].to_le_bytes());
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
    // The caller keeps the upload buffer alive until the copy's fence completes.
    Ok((texture, source))
}

fn upload_rgba16f(
    device: &Device,
    context: &mut CommandContext,
    colour: [f32; 4],
) -> Result<(Texture, Buffer), Box<dyn std::error::Error>> {
    let texture = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(42)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?,
    )?;
    let pitch = (u64::from(GRID) * 8 + 255) & !255;
    let bytes = pitch * u64::from(GRID);
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        let data = mapped.as_mut_slice();
        data.fill(0);
        for y in 0..GRID as usize {
            for x in 0..GRID as usize {
                let offset = y * pitch as usize + x * 8;
                for (channel, value) in colour.iter().copied().enumerate() {
                    data[offset + channel * 2..offset + channel * 2 + 2]
                        .copy_from_slice(&f32_to_half(value).to_le_bytes());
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
    Ok((texture, source))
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

#[test]
#[ignore = "GPU lease required: dispatches the W4.7 guide pass and reads the six UAVs back"]
fn gbuffer_guides_match_the_synthetic_depth_plane() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    println!(
        "adapter: {}",
        redstone_gpu::DeviceCaps::summary(device.caps())
    );
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin uploads");
    let mut depth_values = vec![0.5f32; (GRID * GRID) as usize];
    for y in 0..SKY_ROWS as usize {
        for x in 0..GRID as usize {
            depth_values[y * GRID as usize + x] = 0.0;
        }
    }
    let (depth, depth_source) = upload_r32(&device, &mut context, &depth_values).expect("depth");
    let (colour, colour_source) =
        upload_rgba16f(&device, &mut context, [0.5, 0.4, 0.3, 1.0]).expect("colour");
    let (visibility, visibility_source) =
        upload_rgba16f(&device, &mut context, [1.0, 1.0, 1.0, 1.0]).expect("visibility");
    let (water, water_source) =
        upload_r32(&device, &mut context, &vec![0.0f32; (GRID * GRID) as usize])
            .expect("water mask");
    let ticket = context.submit(&device).expect("submit uploads");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("upload fence");
    // The recorded copies have completed; the sources can go away now.
    drop((depth_source, colour_source, visibility_source, water_source));

    let camera = test_camera();
    let mut runtime = GbufferRuntime::new();
    assert!(runtime.set_enabled(true), "first enable transitions");
    let inputs = GbufferInputs {
        depth: Some(&depth),
        motion: None,
        visibility: Some(&visibility),
        colour: Some(&colour),
        water_mask: Some(&water),
    };
    // The oracle delays the one-shot readback to 30 frames after an enable; run exactly that.
    for frame in 0..gbuffer::GUIDE_READBACK_MIN_FRAMES {
        context.begin(&device).expect("begin guide frame");
        let slot = runtime
            .frame(&device, &mut context, inputs, None, &camera, GRID, GRID)
            .unwrap_or_else(|error| panic!("guide frame {frame}: {error}"));
        assert!(
            slot < gbuffer::RING_SLOTS,
            "slot {slot} is outside the ring"
        );
        let ticket = context.submit(&device).expect("submit guide frame");
        context
            .wait_for_fence(&device, ticket, None)
            .expect("guide fence");
    }
    assert!(runtime.ready(), "the guide set must be ready");
    let pipeline = runtime.pipeline().expect("pipeline");
    assert!(
        pipeline.provenance().contains("build-time dxc"),
        "the guide pass must hit the build-time cs_6_0 artifact: {}",
        pipeline.provenance()
    );
    let stats = runtime
        .readback_guide_stats(&device)
        .expect("guide readback");
    println!("{}", stats.summary);
    println!(
        "guides: sky={:.1}% linZ=[{:.3}..{:.3}] ndl={:.3} albedo_enc={:.3} rough=[{:.2}..{:.2}]",
        stats.linear_depth_sky_pct,
        stats.linear_depth_min,
        stats.linear_depth_max,
        stats.mean_ndl,
        stats.albedo_encoded_mean,
        stats.roughness_min,
        stats.roughness_max,
    );

    // linearDepth: exactly 0 on the 8 sky rows and positive on the surface rows.
    let expected_sky = 100.0 * f64::from(SKY_ROWS) / f64::from(GRID);
    assert!(
        (stats.linear_depth_sky_pct - expected_sky).abs() < 0.01,
        "sky linear-depth fraction {:.3}% != {expected_sky}%",
        stats.linear_depth_sky_pct
    );
    assert!(
        (stats.linear_depth_max - 1.0).abs() < 1e-3,
        "surface linear depth must be clip.w = 1.0, got {:.4}",
        stats.linear_depth_max
    );
    assert_eq!(stats.bands[0].row, 6, "band 0 samples a sky row");
    assert_eq!(stats.bands[0].sky_pct, 100.0);
    for band in &stats.bands[1..] {
        assert_eq!(band.sky_pct, 0.0, "band y{} is surface", band.row);
        assert!(
            (band.linear_depth_mean - 1.0).abs() < 1e-3,
            "band y{} linear depth {:.3}",
            band.row,
            band.linear_depth_mean
        );
    }

    // Normals: the plane faces -Z and the sun is -Z, so every surface N·L is 1.
    assert!(
        stats.mean_ndl > 0.8,
        "decoded guide normals must face the sun, mean N·L = {:.3}",
        stats.mean_ndl
    );
    // The sky rows and the first surface row (whose upper neighbour is sky, so the silhouette
    // guard falls back to +Y) have N·L = 0; every other surface row faces the sun.
    let expected_positive =
        100.0 * f64::from((GRID - SKY_ROWS - 1) * GRID) / f64::from(GRID * GRID);
    assert!(
        (stats.normal_positive_pct - expected_positive).abs() < 0.01,
        "normal positive {:.3}% != {expected_positive}%",
        stats.normal_positive_pct
    );
    for band in &stats.bands[1..] {
        assert_eq!(band.normal_positive_pct, 100.0);
    }
    assert!(
        (stats.roughness_min - 0.70).abs() < 1e-3,
        "default roughness"
    );
    assert!((stats.roughness_max - 1.0).abs() < 1e-3, "sky roughness");
    assert!(
        (stats.material0_pct - 100.0).abs() < 0.01,
        "sky and the plane are both the default material class"
    );
    assert_eq!(stats.material2_pct, 0.0, "no water in this frame");

    // Albedo: the surface band's encoded mean is the illuminant-divided estimate, and sky is white.
    let expected_encoded = [0.5f64, 0.4, 0.3]
        .into_iter()
        .map(|channel| (channel.powf(2.2) / 1.15).sqrt())
        .sum::<f64>()
        / 3.0;
    assert!(
        (stats.bands[1].albedo_encoded_mean - expected_encoded).abs() < 0.02,
        "band y{} albedo {:.3} != {:.3}",
        stats.bands[1].row,
        stats.bands[1].albedo_encoded_mean,
        expected_encoded
    );
    assert_eq!(stats.bands[0].albedo_encoded_mean, 1.0, "sky albedo");
    assert!(stats.albedo_encoded_max >= 1.0);
    // Motion is the ABI's documented gap: no MV handle is passed, so the guide is zero.
    assert_eq!(stats.motion_max_px, 0.0);
    assert_eq!(stats.hit_pct, 0.0);

    // The status line carries the readback once and includes the provenance words.
    let status = runtime.status_with_readback(&device);
    println!("status: {status}");
    assert!(
        status.contains("gbuffer guides slot="),
        "status readback missing: {status}"
    );
    assert!(status.contains("depth=REAL"));
    assert!(status.contains("motion=MISSING"));
    assert!(status.contains("bands=[y6"));

    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    for needle in [
        "[rt-compute] pipeline ready: shader=rt_gbuffer target=cs_6_0 entry=CSMain",
        "gbuffer: first frame built 64x64",
        "gbuffer guides slot=",
    ] {
        assert!(log.contains(needle), "dll-diag.log is missing {needle:?}");
    }

    validate(&device, &mut validation, debug_layer, "gbuffer");
    let _ = context.destroy(&device);
}

#[test]
#[ignore = "GPU lease required: dispatches the guide pass with a real LabPBR material table"]
fn the_material_table_overrides_the_estimated_albedo() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin uploads");
    let depth_values = vec![0.5f32; (GRID * GRID) as usize];
    let (depth, depth_source) = upload_r32(&device, &mut context, &depth_values).expect("depth");
    let (colour, colour_source) =
        upload_rgba16f(&device, &mut context, [0.5, 0.4, 0.3, 1.0]).expect("colour");
    let (visibility, visibility_source) =
        upload_rgba16f(&device, &mut context, [1.0, 1.0, 1.0, 1.0]).expect("visibility");
    let (water, water_source) =
        upload_r32(&device, &mut context, &vec![0.0f32; (GRID * GRID) as usize]).expect("water");
    let ticket = context.submit(&device).expect("submit uploads");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("upload fence");
    drop((depth_source, colour_source, visibility_source, water_source));

    // The orthographic probe maps the frame to world x,y in [-16,16), z = 0, i.e. four section
    // nodes on the x/y sign split. Every cell is block id 77 with a distinctive linear albedo.
    let mut materials = MaterialStore::new();
    assert!(materials.set_table(&[77], &[0.25, 0.5, 0.75], &[0]));
    let cells = vec![77i32; GRID_CELLS];
    for (sx, sy) in [(-1, -1), (0, -1), (-1, 0), (0, 0)] {
        let node = section_node(sx * 16, sy * 16, 0);
        assert!(materials.set_grid(node, &cells), "grid for ({sx},{sy})");
    }
    let view = materials.view();
    assert!(view.is_usable());
    assert_eq!(view.table_rows, 1);
    assert_eq!(view.grid_sections, 4);

    let camera = test_camera();
    let mut runtime = GbufferRuntime::new();
    assert!(runtime.set_enabled(true));
    let inputs = GbufferInputs {
        depth: Some(&depth),
        motion: None,
        visibility: Some(&visibility),
        colour: Some(&colour),
        water_mask: Some(&water),
    };
    for _ in 0..gbuffer::GUIDE_READBACK_MIN_FRAMES {
        context.begin(&device).expect("begin guide frame");
        runtime
            .frame(
                &device,
                &mut context,
                inputs,
                Some(view),
                &camera,
                GRID,
                GRID,
            )
            .expect("guide frame");
        let ticket = context.submit(&device).expect("submit guide frame");
        context
            .wait_for_fence(&device, ticket, None)
            .expect("guide fence");
    }
    let stats = runtime
        .readback_guide_stats(&device)
        .expect("guide readback");
    println!("{}", stats.summary);
    let provenance = runtime.provenance_line();
    println!("provenance: {provenance}");
    assert!(
        provenance.contains("labpbr=REAL(rows=1, glass=0)"),
        "provenance must report the material table: {provenance}"
    );
    let expected = [0.25f64, 0.5, 0.75].into_iter().map(f64::sqrt).sum::<f64>() / 3.0;
    for band in &stats.bands {
        assert!(
            (band.albedo_encoded_mean - expected).abs() < 2e-3,
            "band y{} albedo {:.4} != LabPBR {:.4}",
            band.row,
            band.albedo_encoded_mean,
            expected
        );
    }
    for (actual, expected_channel) in stats.albedo_linear_rgb.iter().zip([0.25f64, 0.5, 0.75]) {
        assert!(
            (actual - expected_channel).abs() < 2e-3,
            "linear albedo channel {actual:.4} != {expected_channel}"
        );
    }
    // This probe's depth is a full-surface plane (no sky rows): the guides are otherwise the
    // same as the first test's surface bands.
    assert_eq!(stats.linear_depth_sky_pct, 0.0);
    let status = runtime.status_with_readback(&device);
    println!("status: {status}");
    assert!(status.contains("labpbr=REAL(rows=1, glass=0)"));

    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    assert!(
        log.contains("labpbr=REAL(rows=1, glass=0)"),
        "dll-diag.log is missing the LabPBR provenance"
    );
    validate(&device, &mut validation, debug_layer, "gbuffer-materials");
    let _ = context.destroy(&device);
}
