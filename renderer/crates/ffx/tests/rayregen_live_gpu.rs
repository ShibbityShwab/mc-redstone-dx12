//! GPU probe: the live Ray Regeneration direct-diffuse chain on a synthetic shared G-buffer.
//!
//! This is the W5.6 live-route probe. It runs the real build-time `rr_gbuffer_prepare` /
//! `rr_gbuffer_resolve` compute pipelines, a real denoiser context and `DIRECT_DIFFUSE` dispatch,
//! and reads back the resolved visibility and the radiance statistics on the RX 9070 XT.
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-rr-live
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test rayregen_live_gpu -- --ignored --nocapture
//! ```
//!
//! The G-buffer and mask are synthesised (a 1-spp noisy visibility target over a smooth gradient,
//! a depth slope and a sky band at the 0 linear-depth sentinel). The synthetic `resolved/raw` is a
//! wiring/quality sentinel, not the in-game `0.93 ± 0.03` gate; that gate requires the factory
//! client command in `renderer/docs/FFX.md` §8.6.

use redstone_diag::evidence;
use redstone_ffx::rayregen::{LiveRoute, run_live_gbuffer_probe};
use redstone_gpu::{Device, DeviceConfig};

#[test]
#[ignore = "GPU lease required: live prepare/resolve + denoiser on a synthetic G-buffer"]
fn live_ray_regeneration_gbuffer_chain() {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .expect("set DX12_FSR4_DLL_DIR to the directory containing the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[rt-denoise] live gpu probe begin: dll_dir='{dll_dir}'"
    ));
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[rt-denoise] live gpu probe adapter=\"{adapter}\" debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );
    let summary = run_live_gbuffer_probe(&device).expect("live G-buffer RR probe");
    evidence(format!(
        "[rt-denoise] live gpu probe summary: {}",
        summary.summary_line()
    ));
    evidence(format!(
        "[rt-denoise] live gpu probe radiance: {}",
        summary.radiance.summary_line()
    ));
    assert_eq!(summary.route, LiveRoute::DirectDiffuse);
    assert!(
        summary.sky_resolved_mean >= 0.98,
        "the G-buffer sky sentinel must resolve to visibility 1, got {:.4}",
        summary.sky_resolved_mean
    );
    assert_eq!(
        summary.non_finite, 0,
        "the resolved visibility contains NaN/Inf"
    );
    assert!(
        summary.radiance.coverage_percent >= 50.0,
        "radiance coverage {:.1}% < 50% (the prepare pass did not fill the signal)",
        summary.radiance.coverage_percent
    );
    assert!(
        summary.radiance.preserves_scale,
        "denoiser radiance scale ratio {:.3} outside [0.9,1.1]",
        summary.radiance.ratio_means
    );
    assert_eq!(
        summary.device_removed, 0,
        "DEVICE REMOVED during the live RR probe: 0x{:08X}",
        summary.device_removed
    );
    assert!(
        summary.passed(),
        "live RR probe failed: {}",
        summary.summary_line()
    );
    device
        .wait_idle(Some(std::time::Duration::from_secs(60)))
        .expect("GPU idle at probe end");
    evidence(format!(
        "[rt-denoise] live gpu probe PASS: route={} rawMean={:.4} resolvedMean={:.4} \
         resolved/raw={:.3} skyMean={:.4} coverage={:.1}%",
        summary.route.name(),
        summary.raw_mean,
        summary.resolved_mean,
        summary.resolved_over_raw,
        summary.sky_resolved_mean,
        summary.radiance.coverage_percent
    ));
}
