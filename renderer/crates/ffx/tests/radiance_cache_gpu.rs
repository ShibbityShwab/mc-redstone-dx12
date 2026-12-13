//! GPU probe: Radiance Caching (AMD FidelityFX NRC 0.9.0) on the RX 9070 XT.
//!
//! This is the bounded W5 NRC milestone probe. It loads the signed provider+loader side by side,
//! enumerates `ffxQuery(GetVersions)`, creates a **real** `FFX_RADIANCECACHE_VERSION` context
//! (flags 0 — no WMMA force) with a heap-owned descriptor chain, allocates the five provider
//! buffers through the documented 44 B / 12 B / 2 x u32 contract, uploads synthetic inputs, runs two
//! identical `FFX_RADIANCE_CACHE_DISPATCH_INFERENCE` dispatches through the SEH guard, and reads the
//! predicted radiance, the guard region and the counters back.
//!
//! It is `#[ignore]` because it needs a factory GPU lease and the signed AMD DLLs:
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-nrc
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"   # validation cleaning
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test radiance_cache_gpu -- --ignored --nocapture
//! ```
//!
//! The pass criteria are the frozen stride proof (`fsr_radiance_cache.cpp:1686-2044`) without the
//! A–D sampling loop: the provider writes exactly `3 * N` words (the old stride-1 law would be
//! `2 + max(32, N/4)`), contiguously, leaves the 64 KiB guard region untouched, is deterministic
//! across two identical dispatches, writes only finite values, leaves the app-owned counters at
//! `[N, 0]`, and removes no device. Stages A–D (the five `nrc_gi.hlsl` kernels and the caller-owned
//! `predTex`/`giTex`) are the next milestone (see `renderer/docs/FFX.md` §9.4).

use redstone_diag::evidence;
use redstone_ffx::api::{FFX_RADIANCECACHE_VERSION, radiance_cache_version_text};
use redstone_ffx::loader::provider_id_text;
use redstone_ffx::radiance_cache::run_synthetic_probe;
use redstone_gpu::{Device, DeviceConfig};

#[test]
#[ignore = "GPU lease required: creates a radiance-cache context and dispatches two synthetic inferences"]
fn radiance_cache_synthetic_context_contract_inference_readback() {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .or_else(|_| std::env::var("DX12_NRC_DLL_DIR"))
        .expect("set DX12_FSR4_DLL_DIR (or DX12_NRC_DLL_DIR) to the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[dx12-nrc] gpu probe begin: dll_dir='{dll_dir}' expected_version={} (0x{:08x})",
        radiance_cache_version_text(FFX_RADIANCECACHE_VERSION),
        FFX_RADIANCECACHE_VERSION
    ));

    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-nrc] gpu probe adapter=\"{adapter}\" debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );

    let summary = run_synthetic_probe(&device).expect("synthetic Radiance Caching probe");
    evidence(format!(
        "[dx12-nrc] gpu probe summary: {}",
        summary.summary_line()
    ));

    // Provider/version evidence: the created context must be served by NRC 0.9.0.
    assert!(
        !summary.versions.is_empty(),
        "ffxQuery(GetVersions) reported no radiance-cache provider versions"
    );
    let provider = summary
        .provider
        .clone()
        .expect("a created radiance-cache context reports its provider version");
    evidence(format!(
        "[dx12-nrc] gpu probe provider='{}' id={} expected_version={}",
        provider.name,
        provider_id_text(provider.id),
        radiance_cache_version_text(FFX_RADIANCECACHE_VERSION)
    ));
    // FFX provider ids pack the effect version into the low 32 bits (same rule as the FSR4 and
    // denoiser providers: 4.1.2 -> 0x01001002, 1.2.1 -> 0x00402001).
    assert_eq!(
        provider.id as u32, FFX_RADIANCECACHE_VERSION,
        "provider id {:#x} does not encode radiance-cache 0.9.0",
        provider.id
    );

    // Context: real, versioned, and created without forcing WMMA.
    assert_eq!(summary.create_flags, 0, "the port must not force WMMA");
    assert_eq!(summary.max_inference_samples, 16_384);
    assert_eq!(summary.max_training_samples, 2_048);

    // Contract/stride proof: 3N words written, contiguous, no guard-region write.
    assert_eq!(
        summary.documented_words,
        3 * u64::from(summary.max_inference_samples),
        "the documented output footprint is 12 B per sample"
    );
    assert_eq!(
        summary.written_words, summary.documented_words,
        "the provider wrote {} of {} documented words: the stride is not the documented 12 B",
        summary.written_words, summary.documented_words
    );
    assert!(summary.contiguous, "the written words are not contiguous");
    assert_eq!(summary.sentinel_words, 0);
    assert_eq!(
        summary.guard_dirty_words, 0,
        "the provider wrote past the documented region (stride/record too wide)"
    );

    // Determinism and counters: two identical dispatches, app-owned counters untouched.
    assert_eq!(
        summary.diff_words, 0,
        "two identical dispatches differ in {} words (the stride-1 nondeterminism)",
        summary.diff_words
    );
    assert_eq!(
        summary.counters_before,
        [summary.max_inference_samples, 0],
        "the app uploads [inference, training] = [N, 0]"
    );
    assert_eq!(
        summary.counters_after, summary.counters_before,
        "the provider must not clear the app-owned counters without a CLEAR_* flag"
    );

    // Output: every documented word decodes to a finite float, and something was produced.
    assert_eq!(
        summary.non_finite_words, 0,
        "{} of {} predicted values are NaN/Inf",
        summary.non_finite_words, summary.documented_words
    );
    assert!(summary.finite_words > 0);
    assert!(
        summary.max.is_finite() && summary.max >= summary.min,
        "min/max are not a finite range: {}..{}",
        summary.min,
        summary.max
    );
    assert!(summary.max > 0.0, "every predicted radiance value is 0");

    // Device/validation cleanliness.
    assert_eq!(
        summary.device_removed, 0,
        "DEVICE REMOVED during the NRC probe: 0x{:08X}",
        summary.device_removed
    );
    assert!(
        summary.validation_errors == 0 || !summary.debug_layer,
        "the debug layer recorded {} error(s) during the NRC probe",
        summary.validation_errors
    );
    assert!(
        summary.passed(),
        "synthetic NRC probe failed: {}",
        summary.summary_line()
    );

    device
        .wait_idle(Some(std::time::Duration::from_secs(120)))
        .expect("GPU idle at probe end");
    evidence(format!(
        "[dx12-nrc] gpu probe PASS: provider='{}' capacity={}/{} written={}/{} guardDirty={} \
         diffWords={} finite={} counters=[{},{}] deviceRemoved=0x{:08X} validationErrors={} \
         context={:.1} ms dispatch={:.2} ms total={:.1} ms",
        provider.name,
        summary.max_inference_samples,
        summary.max_training_samples,
        summary.written_words,
        summary.documented_words,
        summary.guard_dirty_words,
        summary.diff_words,
        summary.finite_words,
        summary.counters_after[0],
        summary.counters_after[1],
        summary.device_removed,
        summary.validation_errors,
        summary.context_millis,
        summary.dispatch_millis,
        summary.millis
    ));
}
