//! GPU probe: Ray Regeneration (AMD FidelityFX Denoiser 1.2.1) on the RX 9070 XT.
//!
//! This is the bounded W5 RR milestone probe. It creates a real denoiser context, allocates a
//! synthetic R32_FLOAT depth / RGBA16F motion / RGBA16F normals+albedo / R16_FLOAT
//! hit-distance+output set (never D32/D24 guides), runs prepare + 16 denoise dispatches through the
//! SEH guard, and reads the R16_FLOAT visibility back.
//!
//! It is `#[ignore]` because it needs a factory GPU lease and the signed AMD DLLs:
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-rr
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"   # validation cleaning
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test rayregen_gpu -- --ignored --nocapture
//! ```
//!
//! The synthetic signal is `FP16_MAX` ray hit distance = "fully exposed", so a converged context
//! must return visibility ≈ 1; the probe fails on a NaN/Inf, a zero output, a device removal, or a
//! debug-layer error. The guide *contents* are synthesised; the prepare compute shader is the next
//! milestone (see `renderer/docs/FFX.md` §9).

use redstone_diag::evidence;
use redstone_ffx::api::{FFX_DENOISER_VERSION, denoiser_version_text};
use redstone_ffx::loader::provider_id_text;
use redstone_ffx::rayregen::{RtDenoiseSignal, run_synthetic_probe};
use redstone_gpu::{Device, DeviceConfig};

#[test]
#[ignore = "GPU lease required: creates a denoiser context and dispatches 16 synthetic frames"]
fn ray_regeneration_synthetic_prepare_dispatch_readback() {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .expect("set DX12_FSR4_DLL_DIR to the directory containing the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[rt-denoise] gpu probe begin: dll_dir='{dll_dir}' sdk={} expected_provider={}",
        env!("CARGO_PKG_VERSION"),
        denoiser_version_text(FFX_DENOISER_VERSION)
    ));

    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[rt-denoise] gpu probe adapter=\"{adapter}\" debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );

    let summary = run_synthetic_probe(&device).expect("synthetic Ray Regeneration probe");
    evidence(format!(
        "[rt-denoise] gpu probe summary: {}",
        summary.summary_line()
    ));

    let provider = summary
        .provider
        .clone()
        .expect("a created denoiser context reports its provider version");
    evidence(format!(
        "[rt-denoise] gpu probe provider='{}' id={} expected_sdk={}",
        provider.name,
        provider_id_text(provider.id),
        denoiser_version_text(FFX_DENOISER_VERSION)
    ));
    // The denoiser provider packs its SDK version into the low 32 bits of the provider id, like
    // the FSR4 provider (`tests/fsr4_gpu.rs` pins the same rule).
    assert_eq!(
        provider.id as u32, FFX_DENOISER_VERSION,
        "provider id {:#x} does not encode denoiser 1.2.1",
        provider.id
    );
    assert_eq!(summary.signal, RtDenoiseSignal::DominantLight);

    assert!(
        summary.debug_layer && summary.validation_errors == 0 || !summary.debug_layer,
        "the debug layer recorded {} error(s) during the RR probe",
        summary.validation_errors
    );
    assert_eq!(
        summary.device_removed, 0,
        "DEVICE REMOVED during the RR probe: 0x{:08X}",
        summary.device_removed
    );
    assert!(
        summary.passed(),
        "synthetic RR probe failed: {}",
        summary.summary_line()
    );

    device
        .wait_idle(Some(std::time::Duration::from_secs(60)))
        .expect("GPU idle at probe end");
    evidence(format!(
        "[rt-denoise] gpu probe PASS: signal={} size={}x{} frames={} output mean={:.4} \
         min={:.4} max={:.4} occludedMean={:.4} provider='{}'",
        summary.signal.name(),
        summary.size.0,
        summary.size.1,
        summary.frames,
        summary.mean,
        summary.min,
        summary.max,
        summary.occluded_mean,
        provider.name
    ));
}
