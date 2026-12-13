//! Leased GPU probe for the W4.1 scene path: packed upload -> BLAS -> 4-slot TLAS -> stats.
//!
//! Run from `renderer/` under a factory GPU lease with the debug layer and DRED armed:
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-scene --ttl 900 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test rt_scene_gpu -- --ignored --nocapture
//! ```
//!
//! Assertions (no Minecraft client, no swapchain):
//!
//! * a synthetic SOLID section + its TRANSLUCENT sibling build two BLAS (water gets its own TLAS),
//! * the main TLAS carries only the non-water instance, the water TLAS only the translucent one,
//! * the exact oracle evidence string `rt-shadow BLAS/TLAS built: sections=2 built=2 tris=24 …`
//!   (and `tlasFail=0`) lands in `dll-diag.log`,
//! * the 24-BLAS/frame cap holds and a second build completes the rest,
//! * every TLAS rebuild rotates to the next of the four slots,
//! * the validation sink window opened for this process is clean and DRED has no breadcrumbs.

use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::{Device, DeviceConfig};
use redstone_rt::accel::AccelScene;
use redstone_rt::scene::{FACE_STRIDE, LAYER_TRANSLUCENT, RtKey, SectionUpload};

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

/// A synthetic packed section: `faces` face records plus one baked-quad palette entry.
///
/// The geometry is a 1x1x1 cube at block `(1, 2, 3)`; `faces` may exceed six (the extra records
/// reuse the same quad) so the 24-build cap test can register many small sections cheaply.
fn synthetic_section(faces: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; faces * FACE_STRIDE + 128];
    for face in 0..faces {
        let offset = face * FACE_STRIDE;
        let packed = u32::from(8u8) | (u32::from(9u8) << 8) | (u32::from(10u8) << 16);
        write_u32(&mut bytes, offset, packed);
        write_u32(&mut bytes, offset + 4, 0xFFFF_FFFF);
        write_u32(&mut bytes, offset + 8, 0xFFFF_FFFF);
        write_u32(&mut bytes, offset + 20, 0);
    }
    let palette = faces * FACE_STRIDE;
    let corners = [
        [0.0f32, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    for (corner, xyz) in corners.into_iter().enumerate() {
        let base = palette + corner * 32;
        for (axis, value) in xyz.into_iter().enumerate() {
            write_f32(&mut bytes, base + axis * 4, value);
        }
        write_u32(&mut bytes, base + 20, 0xFFFF_FFFF);
    }
    bytes
}

fn upload<'a>(key: RtKey, bytes: &'a [u8], cx: i32, cy: i32, cz: i32) -> SectionUpload<'a> {
    SectionUpload {
        key,
        cx,
        cy,
        cz,
        vertex_bytes: bytes,
        vertex_stride: 32,
        vertex_count: (bytes.len() / 32) as i32,
        index_bytes: &[0u8; 6],
        index_count: 3,
        index32: false,
    }
}

/// Record one build on a fresh submission and wait for it.
fn build_frame(device: &Device, scene: &mut AccelScene) -> Result<(), Box<dyn std::error::Error>> {
    let mut context = CommandContext::new(device, CommandSync::new())?;
    context.begin(device)?;
    scene.build(device, &mut context)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    context.destroy(device)?;
    Ok(())
}

/// Read `dll-diag.log` and return the last `limit` lines.
fn diag_tail(limit: usize) -> Vec<String> {
    let path = redstone_diag::log_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let keep = lines.len().saturating_sub(limit);
    lines.split_off(keep)
}

#[test]
#[ignore = "GPU lease required: creates a D3D12 device and records BLAS/TLAS builds"]
fn rt_scene_build_probe_requires_a_lease() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let caps = device.caps();
    println!("adapter: {}", redstone_gpu::DeviceCaps::summary(caps));
    assert!(
        caps.raytracing_tier >= 10,
        "DXR tier {} < 1.0",
        caps.raytracing_tier
    );
    assert!(caps.device5, "ID3D12Device5 is required");
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }

    // One SOLID section + its TRANSLUCENT sibling (water gets its own TLAS, not the main one).
    let solid = synthetic_section(6);
    let face_only = &solid[..6 * FACE_STRIDE];
    let node = 7i64;
    let mut scene = AccelScene::new();
    scene
        .update_section(upload(RtKey::new(node, 0), &solid, 1, 2, 3))
        .expect("SOLID upload");
    scene
        .update_section(upload(
            RtKey::new(node, LAYER_TRANSLUCENT),
            face_only,
            1,
            2,
            3,
        ))
        .expect("TRANSLUCENT upload (cached palette)");

    build_frame(&device, &mut scene).expect("first build");
    let stats = scene.stats();
    println!("stats: {}", stats.line());
    assert_eq!(stats.sections, 2);
    assert_eq!(stats.built_sections, 2);
    assert_eq!(stats.triangles, 24, "two sections x 6 faces x 2 triangles");
    assert!(stats.tlas_ready);
    assert_eq!(stats.tlas_slot, 0);
    assert_eq!(stats.tlas_failures, 0);
    assert_eq!(stats.blas_failures, 0);
    assert_eq!(stats.blas_builds, 2);
    assert!(stats.water_tlas_ready);
    assert_eq!(stats.water_tlas_failures, 0);
    let main = scene.active_tlas().expect("main TLAS");
    assert_eq!(
        main.instance_count(),
        1,
        "water must not be in the main TLAS"
    );
    let water = scene.active_water_tlas().expect("water TLAS");
    assert_eq!(water.instance_count(), 1);
    let bounds = scene.bounds().expect("bounds");
    assert_eq!(bounds.lower, [16.0, 32.0, 48.0]);
    assert_eq!(bounds.upper, [32.0, 48.0, 64.0]);

    // Mechanism line: the exact oracle string, with real counters.
    let lines = diag_tail(400);
    let built_line = lines
        .iter()
        .rev()
        .find(|line| line.contains("rt-shadow BLAS/TLAS built:"))
        .expect("the scene build must log the BLAS/TLAS line");
    println!("evidence: {built_line}");
    assert!(
        built_line.contains("sections=2 built=2 tris=24 tlasSlot=0 instances=2"),
        "unexpected BLAS/TLAS line: {built_line}"
    );

    // A second node forces a TLAS rebuild -> the next slot.
    scene
        .update_section(upload(RtKey::new(8, 0), &solid, 2, 2, 3))
        .expect("second node");
    build_frame(&device, &mut scene).expect("second build");
    assert_eq!(scene.stats().tlas_slot, 1, "TLAS must rotate slots");
    assert_eq!(scene.active_tlas().expect("tlas").instance_count(), 2);

    // Removing the second node rebuilds again -> slot 2, and the remove returns true once.
    assert!(scene.remove_section(8));
    build_frame(&device, &mut scene).expect("third build");
    assert_eq!(scene.stats().tlas_slot, 2);
    assert_eq!(scene.active_tlas().expect("tlas").instance_count(), 1);

    // The 24-BLAS/frame cap: 30 new single-face sections need two builds.
    let small = synthetic_section(3);
    let before = scene.stats();
    for index in 0..30u32 {
        scene
            .update_section(upload(
                RtKey::new(100 + i64::from(index), 0),
                &small,
                index as i32,
                0,
                0,
            ))
            .expect("capped section");
    }
    build_frame(&device, &mut scene).expect("capped build 1");
    let capped = scene.stats();
    assert_eq!(
        capped.built_sections - before.built_sections,
        24,
        "at most 24 BLAS builds per frame"
    );
    build_frame(&device, &mut scene).expect("capped build 2");
    let completed = scene.stats();
    assert_eq!(
        completed.built_sections - before.built_sections,
        30,
        "the second build completes the remaining BLAS"
    );
    assert_eq!(completed.tlas_failures, 0);
    println!("stats after cap: {}", completed.line());

    // Validation + DRED + device liveness.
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
        "device removed during the scene probe"
    );
}
