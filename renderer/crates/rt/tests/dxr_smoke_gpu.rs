//! Leased GPU probe for the W4.0 DXR smoke path (`renderer/docs/RT.md` §7).
//!
//! This is the **mechanism + effect** evidence for the milestone: it creates a real D3D12 device,
//! compiles the smoke library with the machine's DXC, builds a BLAS/TLAS, creates the RTPSO, and
//! dispatches 64×64 rays through the queue fence. No Minecraft client is involved.
//!
//! Run from `renderer/` under a factory GPU lease with the debug layer and DRED armed:
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-rt --ttl 900 --json
//! $env:DX12_DEBUG_LAYER = "1"
//! $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test dxr_smoke_gpu -- --ignored --nocapture
//! ```
//!
//! Assertions:
//!
//! * `hit == 2048 && miss == 2048 && untraced == 0` (the analytic grid model),
//! * every hit reports `InstanceIndex() == 0` (the TLAS instance reached the shader),
//! * with `DX12_DEBUG_LAYER=1`: the validation sink window opened by this process is clean
//!   (`is_clean()`: no corruption/error/warning; INFO/MESSAGE are recorded but never fail),
//! * with `DX12_DRED=1`: DRED is armed and reports **no** auto-breadcrumbs and no page fault,
//! * `GetDeviceRemovedReason() == 0`.

use redstone_gpu::cmd::ValidationTail;
use redstone_gpu::{Device, DeviceConfig};
use redstone_rt::dxr;

/// `true` when the environment variable is exactly `"1"` (the W2/DIAG convention).
fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

#[test]
#[ignore = "GPU lease required: creates a D3D12 device and dispatches real rays"]
fn dxr_smoke_probe_requires_a_lease() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let caps = device.caps();
    println!("adapter: {}", redstone_gpu::DeviceCaps::summary(caps));
    assert!(
        caps.raytracing_tier >= 10,
        "DXR tier {0} is below 1.0; this probe needs DX12 Ultimate hardware",
        caps.raytracing_tier
    );
    assert!(caps.device5, "ID3D12Device5 is required for DXR");

    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must have opened the validation sink for this process"
        );
    }

    let report = dxr::run_smoke(&device).expect("DXR smoke execution");
    println!("{}", report.line());

    let (hits, misses) = dxr::expected_counts();
    assert_eq!(
        (report.scan.hits, report.scan.misses),
        (hits, misses),
        "readback does not match the analytic hit/miss split"
    );
    assert_eq!(report.scan.untraced, 0, "a pixel was never traced");
    assert_eq!(report.scan.unknown, 0, "a pixel carried an unknown code");
    assert_eq!(
        report.scan.hit_instances,
        vec![dxr::EXPECTED_INSTANCE_ID],
        "hits must all report TLAS InstanceIndex 0"
    );
    assert!(report.scan.matches_expected(), "probe pattern mismatch");
    println!(
        "sbt: {} bytes, dxc: {} at {}, dxil: {} bytes, fence: {}",
        report.sbt_bytes,
        report.dxc_version,
        report.dxc_path,
        report.dxil_bytes,
        report.fence_value
    );

    // The W2 per-frame drain bounds the queue; the sink window is the authoritative severity
    // channel (see COMMAND.md §8: the InfoQueue drops severities).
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
                    "DRED reported breadcrumbs: {}",
                    summary.to_line()
                );
                assert!(summary.page_fault.is_none(), "DRED reported a page fault");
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
        "the device was removed during the smoke run"
    );
}
