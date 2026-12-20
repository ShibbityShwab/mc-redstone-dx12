//! GPU probe: the ForHwnd-first FrameInterpolation swapchain, the FG context, `PrepareV2` and at
//! least one present on the RX 9070 XT.
//!
//! This is the W5.3 FG gate for the bounded provider/swapchain milestone. It is `#[ignore]`
//! because it needs a factory GPU lease and the signed AMD DLLs:
//!
//! ```text
//! python factory/cli.py lease acquire --kind gpu --owner w5-fg
//! $env:DX12_FSR4_DLL_DIR = "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod"
//! $env:DX12_DEBUG_LAYER = "1"   # optional; the probe reports whether validation was on
//! $env:DX12_DRED = "1"
//! cargo test -p redstone-ffx --test framegen_gpu -- --ignored --nocapture
//! ```
//!
//! What it proves (and what it does not):
//!
//! * FFX **creates** the FI swapchain itself over a hidden HWND
//!   (`ffxCreateContextDescFrameGenerationSwapChainForHwndDX12` + swapchain version desc) — the
//!   shipped oracle model, not the wrap path that once crashed the host;
//! * the `ffxCreateContextDescFrameGeneration` context is created with the version/backend chain
//!   and reports a provider version;
//! * `ffxConfigureDescFrameGeneration` + `ffxDispatchDescFrameGenerationPrepareV2` run every frame
//!   through the SEH shim with real depth/MV textures, and `Present` on the FFX swapchain succeeds;
//! * the frame-generation callback generates the interpolated frame during `Present`, so
//!   `generated > 0` and `presented = rendered + generated` are asserted deliverables.

#![allow(unsafe_code)] // a raw D3D12 command list records the clear/barriers around FFX

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Duration;

use redstone_diag::evidence;
use redstone_ffx::api::{FFX_FRAMEGENERATION_VERSION, version_text};
use redstone_ffx::framegen::{CameraBasis, FramegenRuntime, PrepareInputs, SwapChainRequest};
use redstone_ffx::loader::provider_id_text;
use redstone_ffx::upscale::CameraParams;
use redstone_gpu::{
    AdapterList, Device, DeviceConfig, GpuFormat, Texture, TextureDescription, TextureUsage,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12DescriptorHeap, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE,
    WNDCLASS_STYLES, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::Interface;

const DISPLAY_W: u32 = 1280;
const DISPLAY_H: u32 = 720;
const RENDER_W: u32 = 857;
const RENDER_H: u32 = 482;
const FRAMES: u32 = 8;
const SWAPCHAIN_FORMAT: u32 = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;

/// Owns the one COM reference a `D3D12_RESOURCE_BARRIER` holds for the duration of the call.
struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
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

    fn as_slice(&self) -> &[D3D12_RESOURCE_BARRIER] {
        std::slice::from_ref(&self.barrier)
    }
}

impl Drop for OwnedBarrier {
    fn drop(&mut self) {
        // SAFETY: the union variant is the one constructed above; each owns exactly one AddRef.
        unsafe {
            let transition =
                ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.Transition));
            drop(ManuallyDrop::into_inner(transition.pResource));
        }
    }
}

fn record_transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the list is open and records into its allocator; the barrier owns its reference
    // until `barrier` drops at the end of this function, after the recording call.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

fn texture(device: &Device, format: GpuFormat, width: u32, height: u32) -> Texture {
    let description = TextureDescription::texture_2d(format, width, height)
        .expect("texture description")
        .with_usage(TextureUsage::NONE.with(TextureUsage::UAV))
        .expect("UAV usage");
    Texture::create(device, &description).expect("create texture")
}

/// A minimal hidden window. The oracle's probe used the same trick (`dx12_device.cpp:1471`);
/// production gets the GLFW HWND from Java.
fn hidden_window() -> HWND {
    unsafe extern "system" fn probe_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: the arguments are the ones user32 passed for this window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    // SAFETY: GetModuleHandleW(None) returns this process's instance handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .expect("GetModuleHandleW")
        .into();
    let class_name = windows::core::w!("RedstoneFramegenProbe");
    let class = WNDCLASSW {
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(probe_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: Default::default(),
        hCursor: Default::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: windows::core::PCWSTR::null(),
        lpszClassName: class_name,
    };
    // SAFETY: `class` is fully initialised and outlives the call.
    let _ = unsafe { RegisterClassW(&class) };
    // SAFETY: class name is a static wide string; the instance is live; no parent/menu.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            windows::core::w!("Redstone framegen probe"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            256,
            144,
            None,
            None,
            Some(instance),
            None,
        )
        .expect("CreateWindowExW")
    }
}

/// Run the ForHwnd FI probe once for `swapchain_format` (28 = SDR RGBA8, 24 = HDR10).
///
/// HDR10 asserts the PQ colour space was applied to the FFX-created swapchain
/// (`SetColorSpace1(12)`) and that the FG context was created with the HDR flags; SDR asserts the
/// swapchain keeps its default space. Everything else (PrepareV2, interpolation, presents,
/// `generated > 0`, validation/DRED) is identical, which is exactly the SDR regression check.
fn run_framegen_probe(swapchain_format: u32) {
    let dll_dir = std::env::var("DX12_FSR4_DLL_DIR")
        .expect("set DX12_FSR4_DLL_DIR to the directory containing the signed FidelityFX 2.4 DLLs");
    evidence(format!(
        "[dx12-fg] gpu probe begin: dll_dir='{dll_dir}' display={DISPLAY_W}x{DISPLAY_H} \
         render={RENDER_W}x{RENDER_H} frames={FRAMES} sdk={}",
        version_text(FFX_FRAMEGENERATION_VERSION)
    ));

    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-fg] gpu probe adapter=\"{adapter}\" FL={:?} debug_layer={} dred={}",
        device.caps().feature_level,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert!(
        adapter.to_ascii_lowercase().contains("9070"),
        "the lease is for the RX 9070 XT; got adapter \"{adapter}\""
    );

    let mut framegen = FramegenRuntime::new();
    framegen.set_config(true);
    assert!(framegen.effective_enabled());
    assert!(
        !framegen.is_active(),
        "config alone must never claim active"
    );

    // Provider/effect versions: FrameGeneration and FrameGenerationSwapchain are separate effects.
    assert!(
        framegen.probe(device.raw_device()),
        "FG provider probe failed; see the [dx12-fg] lines above"
    );
    let versions = framegen.versions().to_vec();
    let swapchain_versions = framegen.swapchain_versions().to_vec();
    evidence(format!(
        "[dx12-fg] provider probe ok: framegeneration_versions={} framegen_swapchain_versions={}",
        versions.len(),
        swapchain_versions.len()
    ));
    assert!(
        !versions.is_empty(),
        "ffxQuery(GetVersions) listed no framegeneration provider"
    );
    assert!(
        !swapchain_versions.is_empty(),
        "ffxQuery(GetVersions) listed no framegen-swapchain provider"
    );

    // A real DXGI factory, like the oracle's probe (`CreateDXGIFactory1`), and a hidden window.
    let adapters = AdapterList::enumerate().expect("DXGI adapter list");
    let factory = adapters.factory();
    let window = hidden_window();
    let request = SwapChainRequest {
        hwnd: window.0 as usize,
        width: DISPLAY_W,
        height: DISPLAY_H,
        format: swapchain_format,
        buffer_count: 4,
        ..SwapChainRequest::default()
    };
    let started = std::time::Instant::now();
    framegen
        .create_swapchain(device.raw_device(), factory, device.queue().raw(), request)
        .expect("ForHwnd FrameInterpolation swapchain");
    let swapchain_millis = started.elapsed().as_secs_f64() * 1000.0;
    let swapchain = framegen.swapchain_handle().expect("created swapchain");
    let desc = swapchain.desc1().expect("GetDesc1");
    evidence(format!(
        "[dx12-fg] gpu probe FI swapchain: created_in={swapchain_millis:.1}ms buffers={} fmt={} \
         effect={}",
        desc.BufferCount, desc.Format.0, desc.SwapEffect.0
    ));
    assert_eq!(
        desc.Format.0 as u32, swapchain_format,
        "the FI swapchain must use the requested format"
    );
    if swapchain_format == 24 {
        // HDR10: FFX does not tag the swapchain it created, so the probe must see the PQ/P2020
        // space the runtime applied straight after creation (`hdrApplyColorSpace`, value 12).
        assert_eq!(
            framegen.color_space(),
            Some(12),
            "the HDR10 FI swapchain must carry DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020"
        );
        assert!(
            framegen.hdr_active() && !framegen.hdr_rejected(),
            "HDR10 FI swapchain must report active and not latched off"
        );
        evidence(
            "[dx12-hdr] gpu probe: FI swapchain colourSpace=12 (PQ/P2020; R10G10B10A2) applied \
             before the FG context",
        );
    } else {
        assert_eq!(
            framegen.color_space(),
            None,
            "the SDR FI swapchain keeps its default sRGB colour space"
        );
        assert!(!framegen.hdr_active());
    }
    assert!(desc.BufferCount >= 2, "flip model needs ≥2 buffers");
    evidence(format!(
        "[dx12-fg] gpu probe FI swapchain desc: buffers={} fmt={} effect={} scaling={} alpha={} \
         flags=0x{:x}",
        desc.BufferCount,
        desc.Format.0,
        desc.SwapEffect.0,
        desc.Scaling.0,
        desc.AlphaMode.0,
        desc.Flags
    ));

    // FG context: display size, max render size = render resolution, RGBA8 back buffer.
    let context_started = std::time::Instant::now();
    framegen
        .ensure_context(
            device.raw_device(),
            (DISPLAY_W, DISPLAY_H),
            (RENDER_W, RENDER_H),
            swapchain_format,
        )
        .expect("FG context");
    evidence(format!(
        "[dx12-fg] gpu probe context: created_in={:.1}ms active={}",
        context_started.elapsed().as_secs_f64() * 1000.0,
        u8::from(framegen.is_active())
    ));
    assert!(
        framegen.is_active(),
        "swapchain + context + config = active"
    );
    let provider = framegen
        .provider()
        .expect("provider version after create")
        .clone();
    evidence(format!(
        "[dx12-fg] gpu probe provider='{}' id={} sdk={}",
        provider.name,
        provider_id_text(provider.id),
        version_text(FFX_FRAMEGENERATION_VERSION)
    ));
    assert_ne!(provider.id, 0, "provider id must not be zero");
    assert_eq!(
        provider.id as u32, FFX_FRAMEGENERATION_VERSION,
        "the provider id's low 32 bits are the packed SDK version; the high half is a provider hash"
    );

    // Back buffers + RTVs + one command allocator/list for the whole probe.
    let buffer_count = desc.BufferCount;
    let mut back_buffers = Vec::with_capacity(buffer_count as usize);
    for index in 0..buffer_count {
        back_buffers.push(
            swapchain
                .get_buffer(index)
                .unwrap_or_else(|error| panic!("GetBuffer({index}): {error}")),
        );
    }
    let rtv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
        NumDescriptors: buffer_count,
        Flags: Default::default(),
        NodeMask: 0,
    };
    // SAFETY: POD descriptor heap; the heap lives until after the GPU is idle.
    let rtv_heap: ID3D12DescriptorHeap =
        unsafe { device.raw_device().CreateDescriptorHeap(&rtv_desc) }.expect("RTV heap");
    let rtv_increment = unsafe {
        device
            .raw_device()
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
    };
    // SAFETY: the heap has `buffer_count` descriptors and every resource is live.
    let rtv_base = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
    let mut rtvs = Vec::with_capacity(buffer_count as usize);
    for (index, buffer) in back_buffers.iter().enumerate() {
        let rtv = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: rtv_base.ptr + index * rtv_increment as usize,
        };
        // SAFETY: the descriptor is inside the heap; a null view desc is the default RTV.
        unsafe {
            device
                .raw_device()
                .CreateRenderTargetView(buffer, None, rtv)
        };
        rtvs.push(rtv);
    }
    evidence(format!(
        "[dx12-fg] gpu probe: {} back buffers acquired, RTVs created",
        back_buffers.len()
    ));
    assert_eq!(back_buffers.len(), buffer_count as usize);

    // Real synthetic inputs at render resolution (same shapes as the FSR4 probe).
    let depth = texture(
        &device,
        GpuFormat::try_new(44).expect("R32F"),
        RENDER_W,
        RENDER_H,
    );
    let motion = texture(
        &device,
        GpuFormat::try_new(41).expect("R16G16F"),
        RENDER_W,
        RENDER_H,
    );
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
    // `CreateCommandList` returns the list in the recording state; close it so the allocator can
    // be reset for the first frame.
    // SAFETY: the freshly created list is open and empty.
    unsafe { list.Close().expect("close the freshly created list") };

    let camera = CameraParams::default();
    let basis = CameraBasis {
        position: [0.0, 0.0, -10.0],
        ..CameraBasis::default()
    };
    let mut presents = 0u32;
    for frame in 0..FRAMES {
        // SAFETY: the allocator/list are not in flight (the previous frame's fence was waited).
        unsafe {
            allocator.Reset().expect("allocator reset");
            list.Reset(&allocator, None::<&ID3D12PipelineState>)
                .expect("list reset");
        }
        let index = swapchain.current_back_buffer_index();
        assert!(
            index < buffer_count,
            "GetCurrentBackBufferIndex {index} outside {buffer_count} buffers"
        );
        // D3D12 implicitly decays PRESENT to COMMON at Present, so COMMON is the from-state every
        // frame (the oracle's probe does the same).
        record_transition(
            &list,
            &back_buffers[index as usize],
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );
        let t = frame as f32 / 8.0;
        let colour = [0.5 + 0.5 * t.sin(), 0.3, 0.6, 1.0];
        // SAFETY: the RTV points at the current back buffer, which is in RENDER_TARGET.
        unsafe {
            list.ClearRenderTargetView(rtvs[index as usize], &colour, None);
        }
        record_transition(
            &list,
            &back_buffers[index as usize],
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_PRESENT,
        );

        record_transition(
            &list,
            depth.raw(),
            D3D12_RESOURCE_STATE_COMMON,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        record_transition(
            &list,
            motion.raw(),
            D3D12_RESOURCE_STATE_COMMON,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let inputs = PrepareInputs {
            command_list: &list,
            depth: Some(depth.raw()),
            motion_vectors: Some(motion.raw()),
            render_size: (RENDER_W, RENDER_H),
            jitter: (0.37, -0.21),
            camera,
            camera_basis: basis,
            frame_time_ms: Some(16.667),
            reset: frame == 0,
            motion_estimate: None,
            synthetic_capture: false,
            present_callback: None,
        };
        let stats = framegen
            .prepare(&inputs)
            .unwrap_or_else(|error| panic!("prepare(frame {frame}): {error}"));
        assert!(
            stats.dispatched,
            "frame {frame} had depth/MV but did not dispatch"
        );
        assert!(
            stats.interpolating,
            "frame {frame} had depth/MV and attached callbacks, so generation must be enabled"
        );
        assert_eq!(
            stats.frame_id,
            u64::from(frame) + 1,
            "frameID must be strict +1"
        );
        record_transition(
            &list,
            depth.raw(),
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        );
        record_transition(
            &list,
            motion.raw(),
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        );

        // SAFETY: the list is open and every resource it references is live.
        unsafe {
            list.Close().expect("list close");
            let lists = [Some(
                list.cast::<ID3D12CommandList>().expect("command list cast"),
            )];
            device.queue().raw().ExecuteCommandLists(&lists);
        }
        // Wait for the prepare work before Present so a failure is attributable to the provider,
        // not to a racing submission.
        let value = device
            .fence()
            .signal_next(device.queue())
            .expect("signal probe fence");
        device
            .fence()
            .wait(value, Some(Duration::from_secs(60)))
            .expect("GPU idle after prepare");

        let hr = swapchain.present(0);
        assert!(
            (hr as i32) >= 0,
            "Present(frame {frame}) failed: HRESULT 0x{hr:08X}"
        );
        presents += 1;
        framegen.note_presented();

        if frame == 0 {
            // The swapchain context owns the interpolation texture; the callback queries it when
            // FFX does not prefill it, so a post-present query is the first live evidence.
            match framegen.query_interpolation_texture() {
                Ok(texture) => {
                    evidence(format!(
                        "[dx12-fg] gpu probe: interpolation texture available (resource={:p} \
                         state=0x{:x})",
                        texture.resource, texture.state
                    ));
                }
                Err(error) => {
                    evidence(format!(
                        "[dx12-fg] gpu probe: interpolation texture query failed: {error} \
                         (deferred to the live-surface step; real frames still present)"
                    ));
                }
            }
        }
    }

    let (rendered, generated, presented) = framegen.frames();
    let (prepare_ok, prepare_fail) = framegen.prepare_counts();
    evidence(format!(
        "[dx12-fg] gpu probe stats: rendered={rendered} generated={generated} \
         presented={presented} presents={presents} prepareOk={prepare_ok} prepareFail={prepare_fail} \
         active={} interpolation={}",
        u8::from(framegen.is_active()),
        if framegen.interpolation_enabled() {
            "on"
        } else {
            "off"
        }
    ));
    assert_eq!(rendered, u64::from(FRAMES));
    assert!(
        generated > 0,
        "the frame-generation callback produced no generated frame"
    );
    assert_eq!(
        presented,
        rendered + generated,
        "presented must be rendered + generated (the FI swapchain presents internally)"
    );
    assert_eq!(presents, FRAMES);
    assert_eq!(
        framegen.app_presents(),
        u64::from(FRAMES),
        "one app-level Present per frame"
    );
    assert_eq!(prepare_ok, u64::from(FRAMES));
    assert_eq!(prepare_fail, 0);
    evidence(format!(
        "[dx12-fg] gpu probe status: {}",
        framegen.status_text()
    ));

    let removed = device.removed_reason();
    evidence(format!(
        "[dx12-fg] gpu probe device health: removed_reason=0x{removed:08X} debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    assert_eq!(
        removed, 0,
        "DEVICE REMOVED during the FG probe: 0x{removed:08X}"
    );

    if device.debug_layer_enabled() {
        let log = std::fs::read_to_string(redstone_diag::validation_log_path()).unwrap_or_default();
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
            "[dx12-fg] gpu probe validation: debug_layer=1 error_lines={errors} sink='{}'",
            redstone_diag::validation_log_path().display()
        ));
        assert_eq!(
            errors, 0,
            "the debug layer recorded an error during the FG probe"
        );
    } else {
        evidence(
            "[dx12-fg] gpu probe validation: debug_layer=0 (DX12_DEBUG_LAYER unset or layer \
             unavailable); DRED/device-removal check still ran",
        );
    }

    // Teardown: the test's extra swapchain reference, then the contexts, then the window.
    drop(swapchain);
    framegen.shutdown();
    assert!(
        !framegen.is_active(),
        "shutdown must clear the active latch"
    );
    drop(framegen);
    device
        .wait_idle(Some(Duration::from_secs(60)))
        .expect("GPU idle at probe end");
    // SAFETY: the handle was returned by CreateWindowExW and is destroyed once.
    unsafe {
        let _ = DestroyWindow(window);
    }
    evidence(format!(
        "[dx12-fg] gpu probe PASS: ForHwnd FI swapchain {DISPLAY_W}x{DISPLAY_H} \
         fmt={swapchain_format} + FG context + {FRAMES} PrepareV2 presents provider='{}'",
        provider.name
    ));
}

/// SDR Frame Generation regression: the shipped RGBA8 FI swapchain path is unchanged.
#[test]
#[ignore = "GPU lease required: creates an FFX FrameInterpolation swapchain, an FG context and presents"]
fn framegen_for_hwnd_swapchain_context_and_prepare() {
    run_framegen_probe(SWAPCHAIN_FORMAT);
}

/// HDR10 Frame Generation: PQ/P2020 FI swapchain + HDR FG context + PrepareV2 + interpolated
/// presents. The colour-space evidence is `[dx12-hdr] gpu probe: FI swapchain colourSpace=12`; the
/// interpolation counters must match the SDR probe (`generated > 0`, `presented = rendered +
/// generated`).
#[test]
#[ignore = "GPU lease required: HDR10 FI swapchain (PQ) + FG context + presents; needs an HDR-capable swapchain"]
fn framegen_hdr10_for_hwnd_swapchain_context_and_prepare() {
    run_framegen_probe(24);
}
