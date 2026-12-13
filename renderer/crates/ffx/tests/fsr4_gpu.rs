//! GPU probe: create a real FSR4 context on the RX 9070 XT and dispatch one synthetic
//! 857x482 -> 1280x720 frame, then read the output back.
//!
//! This is the W5.1 acceptance probe. It is `#[ignore]` because it needs a factory GPU lease and
//! the signed AMD DLLs:
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-fsr4
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"   # optional; the probe reports whether validation was on
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test fsr4_gpu -- --ignored --nocapture
//! ```
//!
//! The synthetic inputs are a constant colour, a constant reverse-Z depth (0.5) and zero motion
//! vectors — exactly the frozen host's smoke-test inputs (`fsr4_upscale.cpp:1453-1490`), which is
//! why this probe validates the runtime/descriptor wiring, not image quality.

#![allow(unsafe_code)] // a raw D3D12 command list records the clears/copy around the FFX call

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Duration;

use redstone_diag::evidence;
use redstone_ffx::api::FFX_UPSCALER_VERSION;
use redstone_ffx::capture::{CAPTURE_FLOAT_COUNT, FrameCapture};
use redstone_ffx::loader::{probe_redstone_dlls, provider_id_text};
use redstone_ffx::upscale::{CameraParams, Fsr4Runtime, UpscaleInputs};
use redstone_gpu::{Device, DeviceConfig, GpuFormat, Texture, TextureDescription, TextureUsage};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE,
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_RESOURCE_UAV_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12DescriptorHeap, ID3D12GraphicsCommandList,
    ID3D12PipelineState, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

const RENDER_W: u32 = 857;
const RENDER_H: u32 = 482;
const OUT_W: u32 = 1280;
const OUT_H: u32 = 720;
const OUT_PITCH: u32 = OUT_W * 4; // 5120, already 256-byte aligned

/// Owns the one COM reference a `D3D12_RESOURCE_BARRIER` holds for the duration of the call.
struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
        after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    ) -> Self {
        let transition = D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: ManuallyDrop::new(Some(resource.clone())),
            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            StateBefore: before,
            StateAfter: after,
        };
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(transition),
                },
            },
        }
    }

    fn uav(resource: &ID3D12Resource) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: ManuallyDrop::new(Some(resource.clone())),
                    }),
                },
            },
        }
    }

    fn as_slice(&self) -> &[D3D12_RESOURCE_BARRIER] {
        std::slice::from_ref(&self.barrier)
    }
}

impl Drop for OwnedBarrier {
    fn drop(&mut self) {
        // SAFETY: the union variant is the one constructed above; each owns exactly one AddRef.
        unsafe {
            if self.barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                let transition =
                    ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.Transition));
                drop(ManuallyDrop::into_inner(transition.pResource));
            } else {
                let uav = ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.UAV));
                drop(ManuallyDrop::into_inner(uav.pResource));
            }
        }
    }
}

fn texture(device: &Device, format: GpuFormat, width: u32, height: u32) -> Texture {
    let description = TextureDescription::texture_2d(format, width, height)
        .expect("texture description")
        .with_usage(TextureUsage::NONE.with(TextureUsage::UAV))
        .expect("UAV usage");
    Texture::create(device, &description).expect("create texture")
}

/// The Java `GpuFormat` ordinals for the four synthetic textures (6 = RGBA8, 44 = R32F,
/// 41 = R16G16F). These are **not** DXGI values: ordinal 28 is RGB16_UINT.
fn gpu_format(ordinal: u32) -> GpuFormat {
    GpuFormat::try_new(ordinal).expect("GPU format ordinal")
}

fn record_transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the list is open and records into its allocator; the barrier owns its reference
    // until `barrier` drops at the end of this function, after the recording call.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

fn record_uav_barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = OwnedBarrier::uav(resource);
    // SAFETY: as above.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

fn readback_buffer(device: &Device, size: u64) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: heap/desc are POD and outlive the call; READBACK heap requires COPY_DEST.
    unsafe {
        device
            .raw_device()
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut resource,
            )
            .expect("create readback buffer");
    }
    resource.expect("readback resource")
}

fn sample(px: &[u8], x: u32, y: u32) -> [u8; 4] {
    let offset = (y as usize) * OUT_PITCH as usize + (x as usize) * 4;
    [px[offset], px[offset + 1], px[offset + 2], px[offset + 3]]
}

fn camera_block() -> Vec<f32> {
    let mut data = vec![0.0f32; CAPTURE_FLOAT_COUNT];
    let identity = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    for block in 0..5 {
        data[block * 16..block * 16 + 16].copy_from_slice(&identity);
    }
    data[80] = 8.0;
    data[81] = 70.0;
    data[82] = 8.0;
    data[83] = 0.0;
    data[84] = 1.0;
    data[85] = 0.0;
    data[86] = 1.0;
    data[87] = 0.0;
    data[88] = 0.0;
    data[89] = 0.0;
    data[90] = 0.0;
    data[91] = -1.0;
    data[92] = 0.05;
    data[93] = 1024.0;
    data[94] = 1.221_730_5;
    data[95] = RENDER_W as f32 / RENDER_H as f32;
    data
}

#[test]
#[ignore = "GPU lease required: creates an FSR4 context and dispatches a synthetic frame"]
fn fsr4_context_and_synthetic_dispatch() {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .expect("set DX12_FSR4_DLL_DIR to the directory containing the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[dx12-fsr] gpu probe begin: dll_dir='{dll_dir}' target={RENDER_W}x{RENDER_H}->\
         {OUT_W}x{OUT_H}"
    ));

    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-fsr] gpu probe adapter=\"{adapter}\" FL={:?} debug_layer={} dred={}",
        device.caps().feature_level,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );

    // The W5.1 loader gate: all five signed Redstone DLLs resolve through the search order.
    let dlls = probe_redstone_dlls();
    for (key, result) in &dlls {
        match result {
            Ok(path) => {
                evidence(format!("[dx12-fsr] dll probe {key}=ok path='{path}'"));
            }
            Err(error) => panic!("DLL probe {key} failed: {error}"),
        }
    }
    assert_eq!(dlls.len(), 5);

    let mut fsr4 = Fsr4Runtime::new();
    assert!(
        fsr4.probe(device.raw_device()),
        "FSR4 probe failed; see the [dx12-fsr] lines above and dll-diag.log"
    );
    assert!(
        fsr4.is_active(),
        "a created context plus default policy is active"
    );
    let provider = fsr4
        .provider()
        .expect("provider version after create")
        .clone();
    evidence(format!(
        "[dx12-fsr] gpu probe provider='{}' id={} sdk={}",
        provider.name,
        provider_id_text(provider.id),
        redstone_ffx::api::upscaler_version_text(FFX_UPSCALER_VERSION)
    ));
    assert_eq!(
        provider.id as u32, FFX_UPSCALER_VERSION,
        "the provider id's low 32 bits are the packed SDK version; the high half is a provider hash"
    );

    let color = texture(&device, gpu_format(6), RENDER_W, RENDER_H);
    let depth = texture(&device, gpu_format(44), RENDER_W, RENDER_H);
    let output = texture(&device, gpu_format(6), OUT_W, OUT_H);

    // SAFETY: POD creation calls; the returned COM objects own their references.
    let allocator: ID3D12CommandAllocator = unsafe {
        device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .expect("command allocator")
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .expect("command list")
    };

    let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 3,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // The GPU handle must come from a shader-visible heap, but the CPU handle passed to
    // ClearUnorderedAccessViewFloat must come from a non-shader-visible one (debug layer id 646).
    let cpu_heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 3,
        Flags: Default::default(),
        NodeMask: 0,
    };
    // SAFETY: the descriptors are POD; both heaps live until after the GPU wait.
    let gpu_heap: ID3D12DescriptorHeap = unsafe {
        device
            .raw_device()
            .CreateDescriptorHeap(&heap_desc)
            .expect("descriptor heap")
    };
    let cpu_heap: ID3D12DescriptorHeap = unsafe {
        device
            .raw_device()
            .CreateDescriptorHeap(&cpu_heap_desc)
            .expect("CPU descriptor heap")
    };
    // SAFETY: the list is open; only the shader-visible heap is bound for shader access.
    unsafe { list.SetDescriptorHeaps(&[Some(gpu_heap.clone())]) };
    let increment = unsafe {
        device
            .raw_device()
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
    };
    // SAFETY: both heaps are live; the getters only read handle values.
    let (gpu, gpu_cpu, cpu) = unsafe {
        (
            gpu_heap.GetGPUDescriptorHandleForHeapStart(),
            gpu_heap.GetCPUDescriptorHandleForHeapStart(),
            cpu_heap.GetCPUDescriptorHandleForHeapStart(),
        )
    };
    let gpu_cpu_at = |index: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: gpu_cpu.ptr + (index * increment) as usize,
    };
    let cpu_at = |index: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: cpu.ptr + (index * increment) as usize,
    };
    let gpu_at = |index: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: gpu.ptr + u64::from(index * increment),
    };
    // SAFETY: four descriptors are allocated; each resource is live. A null view desc creates
    // the default full-resource UAV view. The view is created in both heaps: the shader-visible
    // one supplies the GPU handle, the CPU-only one the CPU handle ClearUAV requires.
    unsafe {
        for (index, resource) in [&color, &depth, &output].into_iter().enumerate() {
            device.raw_device().CreateUnorderedAccessView(
                resource.raw(),
                None,
                None,
                gpu_cpu_at(index as u32),
            );
            device.raw_device().CreateUnorderedAccessView(
                resource.raw(),
                None,
                None,
                cpu_at(index as u32),
            );
        }
    }

    for resource in [&color, &depth, &output] {
        record_transition(
            &list,
            resource.raw(),
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
    }

    // Constant inputs: colour 0.25/0.50/0.75, reverse-Z depth 0.5, zero motion vectors.
    let color_clear = [0.25f32, 0.50, 0.75, 1.0];
    let depth_clear = [0.5f32, 0.0, 0.0, 0.0];
    let black_clear = [0.0f32; 4];
    // SAFETY: the heap is bound and every descriptor points at a live texture in UAV state.
    unsafe {
        list.ClearUnorderedAccessViewFloat(gpu_at(0), cpu_at(0), color.raw(), &color_clear, &[]);
        list.ClearUnorderedAccessViewFloat(gpu_at(1), cpu_at(1), depth.raw(), &depth_clear, &[]);
        list.ClearUnorderedAccessViewFloat(gpu_at(2), cpu_at(2), output.raw(), &black_clear, &[]);
    }
    record_transition(
        &list,
        color.raw(),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    // The capture pass takes the game depth in COMMON and writes its own depth/MV SRVs.
    record_transition(
        &list,
        depth.raw(),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    );

    let mut capture = FrameCapture::default();
    capture.begin_frame(true);
    capture
        .capture(
            &device,
            &list,
            0,
            depth.raw(),
            (OUT_W, OUT_H),
            &camera_block(),
            Some(D3D12_RESOURCE_STATE_COMMON),
        )
        .expect("synthetic frame capture");
    let frame_id = capture.frame_id();
    let view = capture
        .captured(0, frame_id)
        .expect("captured depth/MV inputs");
    evidence(format!(
        "[dx12-capture] synthetic frame ok: {} slot=0 frame={frame_id}",
        capture.summary()
    ));

    let inputs = UpscaleInputs {
        command_list: &list,
        color: color.raw(),
        depth: view.depth.raw(),
        motion_vectors: view.mv.raw(),
        output: output.raw(),
        render_size: (RENDER_W, RENDER_H),
        upscale_size: (OUT_W, OUT_H),
        jitter: (0.0, 0.0),
        reset: true,
        camera: CameraParams::default(),
        color_format: DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
    };
    let stats = fsr4
        .dispatch(device.raw_device(), &inputs)
        .expect("FSR4 synthetic dispatch");
    evidence(format!(
        "[dx12-fsr] synthetic dispatch ok: src={RENDER_W}x{RENDER_H} out={OUT_W}x{OUT_H} \
         reset={} frames={} first_dispatch_ms={:.2}",
        u8::from(stats.reset),
        stats.frames,
        stats.millis
    ));

    record_uav_barrier(&list, output.raw());
    record_transition(
        &list,
        output.raw(),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );

    let readback = readback_buffer(&device, u64::from(OUT_PITCH) * u64::from(OUT_H));
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(readback.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: OUT_W,
                    Height: OUT_H,
                    Depth: 1,
                    RowPitch: OUT_PITCH,
                },
            },
        },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(output.raw().clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    // SAFETY: both locations name live resources in the states just recorded; no box copies the
    // whole 1280x720 subresource.
    unsafe {
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.Close().expect("close command list");
        let command_lists = [Some(
            list.cast::<ID3D12CommandList>().expect("command list cast"),
        )];
        device.queue().raw().ExecuteCommandLists(&command_lists);
    }
    // Release the two ManuallyDrop references recovered after the copy recording.
    // SAFETY: `dst`/`src` are no longer used and each holds one owned reference.
    unsafe {
        drop(ManuallyDrop::into_inner(ptr::read(&dst.pResource)));
        drop(ManuallyDrop::into_inner(ptr::read(&src.pResource)));
    }
    // The device's own `wait_idle` only covers values handed out through `CommandContext`; this
    // probe submits its own list, so signal the session fence after `ExecuteCommandLists` and wait
    // for that value. (Skipping this readback maps an in-flight copy: partial data + final-release
    // CORRUPTION in the debug layer.)
    let value = device
        .fence()
        .signal_next(device.queue())
        .expect("signal probe fence");
    device
        .fence()
        .wait(value, Some(Duration::from_secs(60)))
        .expect("GPU idle after probe");

    let mut mapped: *mut c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: (OUT_PITCH as usize) * (OUT_H as usize),
    };
    // SAFETY: the READBACK resource is complete (fence waited) and mapped once.
    unsafe {
        readback
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mapped as *mut *mut c_void),
            )
            .expect("map readback");
    }
    assert!(!mapped.is_null(), "readback map returned null");
    let bytes = unsafe {
        std::slice::from_raw_parts(mapped as *const u8, (OUT_PITCH as usize) * (OUT_H as usize))
    };
    let center = sample(bytes, OUT_W / 2, OUT_H / 2);
    let corner = sample(bytes, OUT_W / 8, OUT_H / 8);
    let far = sample(bytes, OUT_W * 83 / 100, OUT_H * 71 / 100);
    let mut non_black = 0u64;
    let mut total = 0u64;
    let mut distinct = std::collections::BTreeSet::new();
    for y in (0..OUT_H).step_by(4) {
        for x in (0..OUT_W).step_by(4) {
            let pixel = sample(bytes, x, y);
            if u16::from(pixel[0]) + u16::from(pixel[1]) + u16::from(pixel[2]) > 6 {
                non_black += 1;
            }
            distinct.insert(pixel);
            total += 1;
        }
    }
    let coverage = non_black as f64 / total as f64;
    let expected = [64u8, 128, 191];
    let delta = (i32::from(center[0]) - i32::from(expected[0])).abs()
        + (i32::from(center[1]) - i32::from(expected[1])).abs()
        + (i32::from(center[2]) - i32::from(expected[2])).abs();
    evidence(format!(
        "[dx12-fsr] synthetic readback: coverage={:.1}% center={center:?} corner={corner:?} \
         far={far:?} expected={expected:?} dSum={delta} distinct={} provider='{}'",
        coverage * 100.0,
        distinct.len(),
        provider.name
    ));
    // SAFETY: the mapping is no longer read after this call.
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        readback.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }

    assert!(
        coverage > 0.90,
        "the dispatch must write essentially the whole output (coverage {:.1}%)",
        coverage * 100.0
    );
    assert!(
        delta <= 48,
        "constant-colour upscale drifted from the input: center={center:?} expected={expected:?} \
         dSum={delta}"
    );
    assert!(
        u16::from(center[0]) + u16::from(center[1]) + u16::from(center[2]) > 6,
        "the dispatch left the centre black: {center:?}"
    );

    let removed = device.removed_reason();
    evidence(format!(
        "[dx12-fsr] device health: removed_reason=0x{:08X} debug_layer={} dred={}",
        removed,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        removed == 0,
        "DEVICE REMOVED during the FSR4 probe: 0x{:08X}",
        removed
    );

    // The validation sink is append-only across sessions. A debug-layer run must add no
    // CORRUPTION/ERROR line; the probe reports honestly when the layer is unavailable.
    if device.debug_layer_enabled() {
        let log = std::fs::read_to_string(redstone_diag::validation_log_path()).unwrap_or_default();
        // The sink is append-only across probe runs. Inspect only the last session (`[val-session]
        // begin …`) so a previous failed attempt cannot mask or contaminate this run's window.
        let session = log.rsplit("[val-session] begin").next().unwrap_or_default();
        let errors = session
            .lines()
            .filter(|line| {
                line.contains("[val] first sev=ERROR")
                    || line.contains("[val] first sev=CORRUPTION")
                    || line.contains("[val-count] sev=ERROR")
                    || line.contains("[val-count] sev=CORRUPTION")
            })
            .count();
        evidence(format!(
            "[dx12-fsr] validation: debug_layer=1 error_lines={errors} sink='{}'",
            redstone_diag::validation_log_path().display()
        ));
        assert_eq!(
            errors, 0,
            "the debug layer recorded an error during the FSR4 probe"
        );
    } else {
        evidence(
            "[dx12-fsr] validation: debug_layer=0 (DX12_DEBUG_LAYER unset or layer unavailable); \
             DRED/device-removal check still ran",
        );
    }

    fsr4.shutdown();
    drop(fsr4);
    device
        .wait_idle(Some(Duration::from_secs(60)))
        .expect("GPU idle at probe end");
    evidence(format!(
        "[dx12-fsr] gpu probe PASS: {RENDER_W}x{RENDER_H}->{OUT_W}x{OUT_H} provider='{}'",
        provider.name
    ));
}
