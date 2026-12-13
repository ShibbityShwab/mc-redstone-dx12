//! GPU probe: the **live** Radiance Caching A–D frame path (W5.7) on the RX 9070 XT.
//!
//! Unlike `radiance_cache_gpu.rs` (provider + 44/12/4 contract + one raw inference), this probe
//! records the seven build-time `cs_6_5` kernels in the frozen order on a real `CommandContext`:
//! clear counters → emit grid → trace samples → provider inference/training → UAV barrier →
//! metric → copy predictions → calibration → modulate, against a synthetic one-triangle BLAS +
//! one-instance TLAS, a constant R32_FLOAT depth, an RGBA8 scene-colour copy and caller-owned
//! RGBA16F prediction/composite targets.
//!
//! It is `#[ignore]` because it needs a factory GPU lease and the signed AMD DLLs:
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-nrc-live
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test radiance_cache_live_gpu -- --ignored --nocapture
//! ```
//!
//! Pass criteria: the `0x00C0FFEE` counter canary ran, the shader saw the intended grid
//! (`Counters[3]`/`MetricBuf[8..10]` echo), `counterInference == grid + holdout + training`,
//! `counterTraining == training`, both caller-owned targets are finite with non-zero content, and
//! the device/validation state is clean.

use redstone_diag::evidence;
use redstone_ffx::radiance_cache::run_live_probe;
use redstone_gpu::{Device, DeviceConfig};

#[test]
#[ignore = "GPU lease required: 3 live NRC frames with the seven build-time cs_6_5 kernels"]
fn nrc_live_stages_a_to_d_and_provider_on_synthetic_scene() {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .or_else(|_| std::env::var("DX12_NRC_DLL_DIR"))
        .expect("set DX12_FSR4_DLL_DIR (or DX12_NRC_DLL_DIR) to the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[dx12-nrc-gi] live gpu probe begin: dll_dir='{dll_dir}'"
    ));

    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-nrc-gi] live gpu probe adapter=\"{adapter}\" debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );

    let summary = run_live_probe(&device).expect("live Radiance Caching probe");
    evidence(format!(
        "[dx12-nrc-gi] live gpu probe summary: {}",
        summary.summary_line()
    ));

    assert!(
        summary.provider.is_some(),
        "the live context must report its provider"
    );
    assert!(
        summary.status.contains("provider/context/contract ready"),
        "status is not the live-ready state: {}",
        summary.status
    );
    assert!(
        summary.status.contains("live frames=3"),
        "status does not report the three recorded frames: {}",
        summary.status
    );
    // The seven kernels ran and echoed the host parameters through the cbuffer.
    assert_eq!(
        summary.diag.canary_clear, 0x00C0_FFEE,
        "NrcClearCounters did not run"
    );
    assert_eq!(
        f32::from_bits(summary.diag.canary_grid_count),
        summary.grid_count as f32,
        "the shader saw a different gridCount (wrong root CBV)"
    );
    assert_eq!(
        summary.diag.shader_grid_count, summary.grid_count as i32,
        "MetricBuf[8] echo mismatch"
    );
    assert_eq!(
        summary.diag.shader_grid_w, summary.grid.0 as i32,
        "MetricBuf[9] echo mismatch"
    );
    assert_eq!(
        summary.diag.shader_render_w, summary.render.0 as i32,
        "MetricBuf[10] echo mismatch"
    );
    // Dense occupancy: every grid cell is a surface (constant depth), plus hold-out and training.
    assert_eq!(
        summary.diag.counter_inference,
        summary.grid_count + summary.holdout + summary.train_per_frame,
        "inference counter is not grid + holdout + training"
    );
    assert_eq!(
        summary.diag.counter_training, summary.train_per_frame,
        "training counter mismatch"
    );
    assert!(
        summary.diag.pred_in0.iter().all(|value| value.is_finite()),
        "emitted NrcInput contains non-finite values: {:?}",
        summary.diag.pred_in0
    );
    assert!(
        summary.diag.pred_out0.iter().all(|value| value.is_finite()),
        "provider prediction contains non-finite values: {:?}",
        summary.diag.pred_out0
    );
    assert!(
        summary.diag.pred_out0.iter().any(|value| *value != 0.0),
        "provider prediction is all-zero"
    );
    // CopyPredictions guards NaN/negatives and writes alpha=1, so rgb > 0 is the real check.
    assert_eq!(summary.prediction.non_finite, 0);
    assert!(
        summary.prediction.max_rgb > 0.0,
        "prediction texture is black: {}",
        summary.summary_line()
    );
    assert!(summary.prediction.pixels > 0);
    // Stage D2 must produce the composite terms; alpha is the attenuation, rgb the added light.
    assert_eq!(summary.composite.non_finite, 0);
    assert!(
        summary.composite.max_rgba > 0.0,
        "composite terms are all zero: {}",
        summary.summary_line()
    );
    assert!(summary.composite.pixels > 0);
    assert_eq!(
        summary.device_removed, 0,
        "DEVICE REMOVED during the live NRC probe: 0x{:08X}",
        summary.device_removed
    );
    assert!(
        summary.validation_errors == 0 || !summary.debug_layer,
        "the debug layer recorded {} error(s) during the live NRC probe",
        summary.validation_errors
    );
    assert!(
        summary.passed(),
        "live NRC probe failed: {}",
        summary.summary_line()
    );

    device
        .wait_idle(Some(std::time::Duration::from_secs(120)))
        .expect("GPU idle at probe end");
    evidence(format!(
        "[dx12-nrc-gi] live gpu probe PASS: {}",
        summary.summary_line()
    ));
}
