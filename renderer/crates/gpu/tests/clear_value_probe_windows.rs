//! Offscreen D3D12 debug-layer probe for the WARNING 820 clear-value class.
//!
//! **No Minecraft, no swapchain, no hardware adapter.** The probe creates a WARP device with the
//! D3D12 debug layer enabled and answers, empirically, the three questions the WARNING 820
//! investigation needs:
//!
//! 1. Does a `ClearRenderTargetView` whose value differs from the creation-time optimized clear
//!    value raise `D3D12_MESSAGE_ID_CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE` (820)?
//! 2. Does the same clear raise 820 when the resource was created with **no** optimized clear
//!    value (`pOptimizedClearValue = NULL`)?
//! 3. Does a render-pass `BEGINNING_ACCESS_CLEAR` with the same mismatching value raise 820?
//!
//! The probe is deliberately ignored: it needs the Windows optional capability
//! `Tools.Graphics.DirectX` (the D3D12 debug layer) and WARP, and it creates a D3D12 device. It
//! does **not** need the factory GPU lease because WARP is the CPU rasterizer, never the shipped
//! adapter.
//!
//! ```powershell
//! cd renderer
//! cargo test -p redstone-gpu --test clear_value_probe_windows -- --ignored --nocapture
//! ```
//!
//! Measured on the Windows debug layer:
//! `matching direct=0`, `mismatching direct=1`, `no-hint direct=1`, `mismatching render-pass=0`,
//! `no-hint render-pass=0`. The production `CommandContext` therefore performs unpaired
//! full-attachment clears through a closed one-shot `BeginRenderPass`; the second ignored test
//! proves that code path and the pixel identity on the Microsoft Basic Render Driver.

#![allow(unsafe_code)] // Raw D3D12 probe; each unsafe block has a safety comment.

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_VALUE, D3D12_CLEAR_VALUE_0, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
    D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_MESSAGE,
    D3D12_MESSAGE_ID_CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE,
    D3D12_RENDER_PASS_BEGINNING_ACCESS, D3D12_RENDER_PASS_BEGINNING_ACCESS_0,
    D3D12_RENDER_PASS_BEGINNING_ACCESS_CLEAR_PARAMETERS,
    D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR, D3D12_RENDER_PASS_ENDING_ACCESS,
    D3D12_RENDER_PASS_ENDING_ACCESS_0, D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE,
    D3D12_RENDER_PASS_FLAG_NONE, D3D12_RENDER_PASS_RENDER_TARGET_DESC, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice,
    D3D12GetDebugInterface, ID3D12CommandAllocator, ID3D12DescriptorHeap,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList4, ID3D12InfoQueue, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

use redstone_gpu::GpuFormat;
use redstone_gpu::adapter::{AdapterList, AdapterSelection};
use redstone_gpu::cmd::{
    ColorAttachment, CommandContext, CommandSync, classify_validation_message,
};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::contracts::ScissorRect;
use redstone_gpu::device::{Device, DeviceConfig};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};

const CLEAR_RED: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
const CLEAR_ZERO: [f32; 4] = [0.0; 4];

fn optimized_clear(color: [f32; 4]) -> D3D12_CLEAR_VALUE {
    D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        Anonymous: D3D12_CLEAR_VALUE_0 { Color: color },
    }
}

fn texture_desc() -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: 4,
        Height: 4,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    }
}

fn transition_barrier(
    resource: &ID3D12Resource,
    before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: Default::default(),
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Subresource: 0,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// One debug-layer message as text (only the ones we care about are printed).
fn drain_820(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Vec<String> {
    let queue: ID3D12InfoQueue = device.cast().expect("ID3D12InfoQueue");
    let mut found = Vec::new();
    // SAFETY: the queue is live; the two-pass GetMessage protocol is the documented contract.
    unsafe {
        let count = queue.GetNumStoredMessages();
        for index in 0..count {
            let mut size = 0usize;
            if queue.GetMessage(index, None, &mut size).is_err() || size == 0 {
                continue;
            }
            let mut storage = vec![0u8; size];
            let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if queue.GetMessage(index, Some(message), &mut size).is_err() {
                continue;
            }
            let message = &*message;
            if message.ID == D3D12_MESSAGE_ID_CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE {
                let text = std::slice::from_raw_parts(
                    message.pDescription,
                    message.DescriptionByteLength.saturating_sub(1) as usize,
                );
                found.push(String::from_utf8_lossy(text).into_owned());
            }
        }
        queue.ClearStoredMessages();
    }
    found
}

struct Case {
    name: &'static str,
    /// `Some(value)` = resource created with that optimized clear value; `None` = created with NULL.
    creation_hint: Option<[f32; 4]>,
    /// Clear recorded through `ClearRenderTargetView` (the shipped path).
    direct_clear: Option<[f32; 4]>,
    /// Clear recorded through render-pass `BEGINNING_ACCESS_CLEAR` (the alternative path).
    render_pass_clear: Option<[f32; 4]>,
}

fn run_case(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    event: HANDLE,
    fence_value: u64,
    case: &Case,
) -> usize {
    // SAFETY: every COM object below is created and kept alive for the duration of the case; the
    // resource is RENDER_TARGET for the clear and returns to COMMON before the list closes.
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = texture_desc();
        let optimized = case.creation_hint.map(optimized_clear);
        let mut resource: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &heap,
                Default::default(),
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                optimized
                    .as_ref()
                    .map(|value| value as *const D3D12_CLEAR_VALUE),
                &mut resource,
            )
            .expect("CreateCommittedResource");
        let resource = resource.expect("texture");

        let rtv_heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .expect("RTV heap");
        let rtv: D3D12_CPU_DESCRIPTOR_HANDLE = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(&resource, None, rtv);

        let allocator: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .expect("allocator");
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            .expect("command list");

        list.ResourceBarrier(&[transition_barrier(
            &resource,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )]);

        if let Some(color) = case.direct_clear {
            list.ClearRenderTargetView(rtv, &color, None);
        }
        if let Some(color) = case.render_pass_clear {
            let pass: ID3D12GraphicsCommandList4 = list.cast().expect("command list 4");
            let targets = [D3D12_RENDER_PASS_RENDER_TARGET_DESC {
                cpuDescriptor: rtv,
                BeginningAccess: D3D12_RENDER_PASS_BEGINNING_ACCESS {
                    Type: D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR,
                    Anonymous: D3D12_RENDER_PASS_BEGINNING_ACCESS_0 {
                        Clear: D3D12_RENDER_PASS_BEGINNING_ACCESS_CLEAR_PARAMETERS {
                            ClearValue: optimized_clear(color),
                        },
                    },
                },
                EndingAccess: D3D12_RENDER_PASS_ENDING_ACCESS {
                    Type: D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE,
                    Anonymous: D3D12_RENDER_PASS_ENDING_ACCESS_0 {
                        PreserveLocal: Default::default(),
                    },
                },
            }];
            pass.BeginRenderPass(Some(&targets), None, D3D12_RENDER_PASS_FLAG_NONE);
            pass.EndRenderPass();
        }

        list.ResourceBarrier(&[transition_barrier(
            &resource,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        list.Close().expect("close");

        let list_generic: windows::Win32::Graphics::Direct3D12::ID3D12CommandList =
            list.cast().expect("generic list");
        queue.ExecuteCommandLists(&[Some(list_generic)]);
        queue.Signal(fence, fence_value).expect("signal");
        fence
            .SetEventOnCompletion(fence_value, event)
            .expect("event");
        let wait = WaitForSingleObject(event, 10_000);
        assert_eq!(
            wait, WAIT_OBJECT_0,
            "GPU wait timed out in case {}",
            case.name
        );

        let messages = drain_820(device);
        println!(
            "case {:?}: hint={:?} direct_clear={:?} render_pass_clear={:?} -> 820 count={}",
            case.name,
            case.creation_hint,
            case.direct_clear,
            case.render_pass_clear,
            messages.len()
        );
        for text in &messages {
            println!("   820: {text}");
        }
        messages.len()
    }
}

#[test]
#[ignore = "creates a WARP D3D12 device with the debug layer; not part of the hardware test lane"]
fn warning_820_is_a_creation_time_pairing_contract() {
    // SAFETY: the debug layer is enabled before any device exists; WARP is enumerated from a
    // live factory and the device is destroyed with the COM handles at the end of the test.
    unsafe {
        let mut debug: Option<windows::Win32::Graphics::Direct3D12::ID3D12Debug> = None;
        if let Err(error) = D3D12GetDebugInterface(&mut debug) {
            panic!(
                "D3D12GetDebugInterface failed ({error}); install the Windows optional capability \
                 Tools.Graphics.DirectX to run this offscreen probe"
            );
        }
        debug.expect("debug interface").EnableDebugLayer();

        let factory: IDXGIFactory4 = CreateDXGIFactory1().expect("DXGI factory");
        let adapter = factory
            .EnumWarpAdapter::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>()
            .expect("WARP adapter");
        let mut device: Option<windows::Win32::Graphics::Direct3D12::ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).expect("WARP device");
        let device = device.expect("device");

        let queue: windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue = device
            .CreateCommandQueue(
                &windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                },
            )
            .expect("queue");
        let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
        let event = CreateEventW(None, false, false, None).expect("event");

        let cases = [
            Case {
                name: "matching hint",
                creation_hint: Some(CLEAR_ZERO),
                direct_clear: Some(CLEAR_ZERO),
                render_pass_clear: None,
            },
            Case {
                name: "mismatching direct clear",
                creation_hint: Some(CLEAR_ZERO),
                direct_clear: Some(CLEAR_RED),
                render_pass_clear: None,
            },
            Case {
                name: "no creation hint, direct clear",
                creation_hint: None,
                direct_clear: Some(CLEAR_RED),
                render_pass_clear: None,
            },
            Case {
                name: "mismatching render-pass clear",
                creation_hint: Some(CLEAR_ZERO),
                direct_clear: None,
                render_pass_clear: Some(CLEAR_RED),
            },
            Case {
                name: "no creation hint, render-pass clear",
                creation_hint: None,
                direct_clear: None,
                render_pass_clear: Some(CLEAR_RED),
            },
        ];
        let mut counts = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            let value = index as u64 + 1;
            counts.push(run_case(&device, &queue, &fence, event, value, case));
        }
        let _ = CloseHandle(event);

        assert_eq!(counts[0], 0, "a matching clear must not warn");
        assert_eq!(
            counts[1], 1,
            "a mismatching direct clear must warn exactly once"
        );
        println!(
            "SUMMARY matching={} mismatching_direct={} no_hint_direct={} \
             mismatching_render_pass={} no_hint_render_pass={}",
            counts[0], counts[1], counts[2], counts[3], counts[4]
        );
    }
}

#[test]
fn list_adapters_for_the_offscreen_probe() {
    let adapters = AdapterList::enumerate().expect("DXGI adapter enumeration");
    for entry in adapters.entries() {
        println!(
            "adapter index={} name={:?} vendor=0x{:04X} software={}",
            entry.info().index,
            entry.info().name,
            entry.info().vendor_id,
            entry.info().is_software()
        );
    }
    assert!(!adapters.is_empty(), "at least the hardware adapter exists");
}

/// Count the WARNING 820 messages currently stored in the debug layer.
fn warning_820_count(device: &Device) -> (usize, Vec<String>) {
    let mut count = 0;
    let mut other = Vec::new();
    for sample in device.drain_info_queue() {
        println!("debug-layer message: {}", sample.description);
        let (severity, id) = classify_validation_message(&sample.description);
        // `Device::drain_info_queue` drops the numeric id (the stored description has no
        // `[ EXECUTION WARNING #820 ]` tag), so the documented 820 text is the reliable marker.
        let clear_mismatch = sample
            .description
            .starts_with("ID3D12CommandList::ClearRenderTargetView")
            && sample
                .description
                .contains("do not match those passed to resource creation");
        if id == Some(820) || clear_mismatch {
            count += 1;
        } else if severity.is_failure() {
            other.push(format!(
                "{}#{} {}",
                severity.label(),
                id.unwrap_or(0),
                sample.description
            ));
        }
    }
    (count, other)
}

fn readback_red(device: &Device, context: &mut CommandContext, texture: &Texture) -> Vec<u8> {
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, 256).expect("readback description"),
    )
    .expect("readback buffer");
    context.begin(device).expect("begin readback");
    context
        .copy_texture_to_buffer(texture, 0, 0, 0, 0, 64, 1, &readback, 0)
        .expect("copy texture to readback");
    let ticket = context.submit(device).expect("submit readback");
    context
        .wait_for_fence(device, ticket, Some(std::time::Duration::from_secs(5)))
        .expect("wait readback");
    readback
        .map(MapAccess::Read, 0, 256)
        .expect("map readback")
        .as_slice()
        .to_vec()
}

#[test]
#[ignore = "offscreen Microsoft Basic Render Driver (software) device with the D3D12 debug layer"]
fn the_command_context_clear_path_is_warning_free_and_pixel_identical() {
    let adapters = AdapterList::enumerate().expect("adapter enumeration");
    let Some(software) = adapters
        .entries()
        .iter()
        .find(|entry| entry.info().is_software())
    else {
        eprintln!("no software adapter; skipping the offscreen command-context proof");
        return;
    };
    let index = software.info().index;
    let device = match Device::create(DeviceConfig {
        adapter: AdapterSelection::Index(index),
        debug_layer: true,
        gpu_validation: false,
        dred: false,
        // This probe deliberately binds the Basic Render Driver (a software adapter), which the
        // RDNA4 product gate refuses. That is the documented oracle/probe override.
        allow_unsupported_adapter: true,
    }) {
        Ok(device) => device,
        Err(error) => {
            eprintln!("software D3D12 device unavailable ({error}); skipping the proof");
            return;
        }
    };
    eprintln!(
        "software device: adapter_index={index} name={:?} debug_layer={}",
        software.info().name,
        device.debug_layer_enabled()
    );

    let format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
    let usage = TextureUsage::from_raw(TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC);
    let description = TextureDescription::texture_2d(format, 64, 1)
        .expect("64x1 texture")
        .with_usage(usage)
        .expect("render-target + copy-source usage");
    let direct = Texture::create(&device, &description).expect("direct-clear target");
    let direct_full = Texture::create(&device, &description).expect("full-clear target");
    let native = Texture::create(&device, &description).expect("render-pass target");
    let scratch = Texture::create(&device, &description).expect("post-clear scratch target");
    let mut context = CommandContext::new(&device, CommandSync::new()).expect("command context");
    let red = [1.0f32, 0.0, 0.0, 0.0];

    // Baseline: the direct path with the same mismatching clear the shipped renderer used.
    context.begin(&device).expect("begin direct clear");
    context
        .clear_color_region(
            &device,
            &direct,
            red,
            ScissorRect::new(0, 0, 64, 1).expect("full-row scissor"),
        )
        .expect("direct clear");
    let ticket = context.submit(&device).expect("submit direct clear");
    context
        .wait_for_fence(&device, ticket, Some(std::time::Duration::from_secs(5)))
        .expect("wait direct clear");
    let (direct_warnings, direct_other) = warning_820_count(&device);
    assert_eq!(
        direct_warnings, 1,
        "the direct path must reproduce the baseline WARNING 820 (got {direct_warnings}); other={direct_other:?}"
    );
    let direct_pixels = readback_red(&device, &mut context, &direct);
    println!("direct target first texel = {:?}", &direct_pixels[..4]);

    // Full-attachment unpaired clear: the `clear_color` path must use the one-shot render pass
    // and stay warning-free too.
    context.begin(&device).expect("begin full direct clear");
    context
        .clear_color(&device, &direct_full, red)
        .expect("full direct clear");
    let ticket = context.submit(&device).expect("submit full direct clear");
    context
        .wait_for_fence(&device, ticket, Some(std::time::Duration::from_secs(5)))
        .expect("wait full direct clear");
    let (full_direct_warnings, full_direct_other) = warning_820_count(&device);
    assert_eq!(
        full_direct_warnings, 0,
        "the full-attachment clear path must not raise WARNING 820; other={full_direct_other:?}"
    );
    let full_direct_pixels = readback_red(&device, &mut context, &direct_full);
    assert_eq!(
        full_direct_pixels, direct_pixels,
        "the full-attachment clear must produce the same pixels as the direct region clear"
    );

    // Fix path: the same mismatching clear through `begin_render_pass` (the gpu layer's
    // BEGINNING_ACCESS_CLEAR route).
    context.begin(&device).expect("begin render-pass clear");
    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&native).with_clear(red)],
            None,
            None,
        )
        .expect("begin the clear pass");
    // The unpaired clear must be a *closed* one-shot D3D12 render pass: a direct clear is
    // prohibited inside a render pass, so this records only if `begin_render_pass` ended it.
    context
        .clear_color(&device, &scratch, [0.0, 0.0, 0.0, 0.0])
        .expect("direct clear after the one-shot clear pass");
    context.end_render_pass().expect("end the clear pass");
    let ticket = context.submit(&device).expect("submit render-pass clear");
    context
        .wait_for_fence(&device, ticket, Some(std::time::Duration::from_secs(5)))
        .expect("wait render-pass clear");
    let (native_warnings, native_other) = warning_820_count(&device);
    assert_eq!(
        native_warnings, 0,
        "the render-pass clear must not raise WARNING 820; other={native_other:?}"
    );
    assert!(
        native_other.is_empty(),
        "unexpected failure messages: {native_other:?}"
    );
    let native_pixels = readback_red(&device, &mut context, &native);
    let scratch_pixels = readback_red(&device, &mut context, &scratch);
    assert_eq!(
        direct_pixels, native_pixels,
        "the render-pass clear must produce exactly the same pixels as the direct clear"
    );
    assert_eq!(
        &direct_pixels[..4],
        &[255, 0, 0, 0],
        "the clear value must land as red RGBA8"
    );
    assert!(
        scratch_pixels.iter().all(|byte| *byte == 0),
        "the direct clear recorded after the one-shot render pass did not land"
    );
    println!(
        "command-context proof: direct_820={direct_warnings} full_direct_820={full_direct_warnings} \
         render_pass_820={native_warnings} pixels_equal=yes first_texel={:?}",
        &native_pixels[..4]
    );
}
