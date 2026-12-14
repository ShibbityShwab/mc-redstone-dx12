//! Leased GPU probe for the persistent PSO library (`pso_cache`).
//!
//! The CPU half (header, version invalidation, atomic write) runs in `cargo test`; this probe
//! exercises the parts that need a real driver:
//!
//! 1. `ID3D12PipelineLibrary` is created, a PSO is created and stored, the library is
//!    serialized to disk;
//! 2. a second `PsoLibrary` opens that blob and `LoadGraphicsPipeline` returns the same PSO
//!    without calling `CreateGraphicsPipelineState`;
//! 3. a header with a foreign adapter LUID is deleted and replaced by an empty library.
//!
//! It also prints the startup/first-use timings the design needs; the task forbids a client
//! run, so these numbers are the offscreen half of the measurement.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner pso-cache --ttl 900 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! $env:DX12_DEBUG_LAYER = "1"
//! cd renderer
//! cargo test -p redstone-gpu --test pso_library_gpu -- --ignored --nocapture
//! python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
//! ```

use std::ffi::c_void;
use std::fs;
use std::time::Instant;

use redstone_gpu::pipeline::{
    ColorTargetDescription, GraphicsPipelineDesc, PipelineCache, PrimitiveTopology,
    RootSignatureCache,
};
use redstone_gpu::{
    CACHE_FILE_NAME, GpuFormat, PsoCacheConfig, PsoCacheVersion, PsoLibrary, encode_cache_file,
};

const VERTEX_SHADER: &str = "\
struct VsOut { float4 position : SV_Position; };
VsOut main(uint id : SV_VertexID) {
    VsOut output;
    float2 p = float2(id == 1 ? 3.0f : -1.0f, id == 2 ? 3.0f : -1.0f);
    output.position = float4(p, 0.0f, 1.0f);
    return output;
}
";

const PIXEL_SHADER: &str = "\
float4 main() : SV_Target { return float4(1.0f, 0.0f, 0.0f, 1.0f); }
";

fn compile_shader(source: &str, target: &'static [u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
    use windows::core::PCSTR;

    const SOURCE_NAME: &[u8] = b"pso_library_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";

    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: source is a live UTF-8 slice, the NUL-terminated strings outlive the call, and
    // code/errors are writable out parameters that receive owned blobs.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast::<c_void>(),
            source.len(),
            PCSTR::from_raw(SOURCE_NAME.as_ptr()),
            None,
            None::<&ID3DInclude>,
            PCSTR::from_raw(ENTRY.as_ptr()),
            PCSTR::from_raw(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let message = errors
            .as_ref()
            .map(|blob| {
                // SAFETY: the blob is live and owns its buffer for the copy.
                unsafe {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    ))
                    .into_owned()
                }
            })
            .unwrap_or_default();
        panic!("D3DCompile failed: {error:?} {message}");
    }
    let code = code.expect("code blob");
    // SAFETY: the blob is live and owns its buffer for the copy.
    unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
            .to_vec()
    }
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    // `renderer/target` is build output (gitignored) and writable under test sandboxes.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/pso-cache-tests")
        .join(format!(
            "gpu-{}-{}-{}",
            std::process::id(),
            label,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
#[ignore = "creates a D3D12 device and a pipeline library; run under the factory GPU lease"]
fn the_pipeline_library_persists_and_reloads_a_pso() {
    let device = redstone_gpu::device_smoke_test().expect("device");
    let shader_cache = device.caps().shader_cache;
    if !shader_cache.is_some_and(|cache| cache.library()) {
        println!(
            "SKIP: D3D12_FEATURE_SHADER_CACHE has no LIBRARY bit ({shader_cache:?}); the \
             in-memory fallback is the only path on this driver"
        );
        return;
    }

    let dir = temp_dir("round-trip");
    let path = dir.join(CACHE_FILE_NAME);
    let rgba8 = GpuFormat::try_new(6).expect("RGBA8");
    let desc = GraphicsPipelineDesc::new(
        compile_shader(VERTEX_SHADER, b"vs_5_1\0"),
        compile_shader(PIXEL_SHADER, b"ps_5_1\0"),
    )
    .with_color_targets(vec![ColorTargetDescription::opaque(rgba8)])
    .with_topology(PrimitiveTopology::Triangles)
    .with_name("pso-cache/probe");

    // Run 1: an empty library; the first get_or_create is a miss + store.
    let config = PsoCacheConfig::for_directory(dir.clone());
    let opened = Instant::now();
    let library = PsoLibrary::open(&device, config).expect("pipeline library supported");
    let open_us = opened.elapsed().as_micros();
    let mut first_roots = RootSignatureCache::new();
    let mut first_cache = PipelineCache::with_library(library);
    let first_started = Instant::now();
    let first = first_cache
        .get_or_create(&device, &desc, &mut first_roots)
        .expect("first pipeline");
    let first_us = first_started.elapsed().as_micros();
    let first_stats = first_cache.pso_cache_stats().expect("stats");
    assert_eq!(first_stats.load_hits, 0);
    assert!(first_stats.load_misses >= 1);
    assert!(first_stats.stores >= 1);
    assert!(
        !first.pso_identity(false).is_null(),
        "first PSO is non-null"
    );
    assert!(
        first_cache.flush_library(),
        "the first library must serialize to disk"
    );
    assert!(path.is_file(), "cache file written: {}", path.display());
    drop(first_cache);
    let first_bytes = fs::metadata(&path).expect("cache metadata").len();

    // Run 2: reopen the same blob. The descriptor is unchanged, so LoadGraphicsPipeline must
    // return a PSO and no new creation should be counted.
    let reopened = Instant::now();
    let library = PsoLibrary::open(&device, PsoCacheConfig::for_directory(dir.clone()))
        .expect("library reopens");
    let reopen_us = reopened.elapsed().as_micros();
    let mut second_roots = RootSignatureCache::new();
    let mut second_cache = PipelineCache::with_library(library);
    let second_started = Instant::now();
    let second = second_cache
        .get_or_create(&device, &desc, &mut second_roots)
        .expect("second pipeline");
    let second_us = second_started.elapsed().as_micros();
    let second_stats = second_cache.pso_cache_stats().expect("stats");
    assert!(
        second_stats.load_hits >= 1,
        "the second run must load from the library: {second_stats:?}"
    );
    assert_eq!(
        second_stats.stores, 0,
        "a hit must not store a new PSO: {second_stats:?}"
    );
    assert!(
        !second.pso_identity(false).is_null(),
        "loaded PSO is non-null"
    );
    println!(
        "PASS: pso library round trip; open_us={open_us} reopen_us={reopen_us} \
         first_us={first_us} second_us={second_us} file={first_bytes}B \
         first={{hits={} misses={} stores={}}} second={{hits={} misses={} stores={}}}",
        first_stats.load_hits,
        first_stats.load_misses,
        first_stats.stores,
        second_stats.load_hits,
        second_stats.load_misses,
        second_stats.stores
    );

    // Run 3: a header from a different adapter is deleted before CreatePipelineLibrary.
    drop(second_cache);
    let mut foreign = PsoCacheVersion::current(&device);
    foreign.adapter_luid = "DEADBEEFDEADBEEF".to_owned();
    fs::write(&path, encode_cache_file(&foreign, &[])).expect("write foreign cache");
    let mut invalidated = PsoLibrary::open(&device, PsoCacheConfig::for_directory(dir.clone()))
        .expect("library reopens after invalidation");
    assert_eq!(invalidated.stats().invalidated, 1);
    assert!(
        invalidated.stats().version_mismatches >= 1,
        "the adapter LUID mismatch must be classified: {:?}",
        invalidated.stats()
    );
    assert!(!path.exists(), "the mismatched cache file is deleted");
    invalidated.flush();

    let _ = fs::remove_dir_all(&dir);
}
