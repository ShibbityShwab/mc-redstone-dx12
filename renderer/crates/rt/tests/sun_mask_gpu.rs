//! Leased GPU probe for the W4.1 sun-mask dispatch: RTPSO from DXC -> DispatchRays over the built
//! TLAS -> R32_FLOAT readback.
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
use redstone_gpu::{Device, DeviceConfig};
use redstone_rt::accel::AccelScene;
use redstone_rt::scene::{FACE_STRIDE, RtKey, SectionUpload};
use redstone_rt::sun_mask;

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

    let report = sun_mask::probe(&device, &scene, sun_mask::DEFAULT_GRID).expect("mask probe");
    println!("{}", report.line());
    let model = sun_mask::expected_probe(sun_mask::DEFAULT_GRID);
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
