//! GPU probe for the shared frame capture: synthetic depth + two camera matrices produce an
//! R32F depth copy and non-zero, finite R16G16F motion vectors.
//!
//! ```text
//! cargo test -p redstone-ffx --test capture_gpu -- --ignored --nocapture
//! ```
//!
//! Needs a GPU lease (it creates a D3D12 device) and the signed FidelityFX DLLs are **not**
//! required: this probe only exercises the capture pass introduced in W5.2.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Duration;

use redstone_diag::evidence;
use redstone_ffx::capture::{CAPTURE_FLOAT_COUNT, FrameCapture};
use redstone_gpu::{Device, DeviceConfig, GpuFormat, Texture, TextureDescription, TextureUsage};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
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
    DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

const W: u32 = 857;
const H: u32 = 482;
const OUT_W: u32 = 1280;
const OUT_H: u32 = 720;

struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
        after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    ) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: ManuallyDrop::new(Some(resource.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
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

fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

fn gpu_format(ordinal: u32) -> GpuFormat {
    GpuFormat::try_new(ordinal).expect("format ordinal")
}

/// IEEE 754 binary16 -> f32 (R16G16_FLOAT readback; Rust has no stable f16 yet).
fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exponent = (bits >> 10) & 0x1f;
    let fraction = u32::from(bits & 0x03ff);
    let value = match exponent {
        0 if fraction == 0 => sign,
        0 => {
            // Subnormal: normalize by shifting until the implicit bit appears.
            let mut fraction = fraction;
            let mut shift = 0u32;
            while fraction & 0x0400 == 0 {
                fraction <<= 1;
                shift += 1;
            }
            sign | ((127 - 15 - shift) << 23) | ((fraction & 0x03ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (fraction << 13),
        _ => sign | ((u32::from(exponent) + 112) << 23) | (fraction << 13),
    };
    f32::from_bits(value)
}

fn texture(device: &Device, format: GpuFormat, width: u32, height: u32) -> Texture {
    let description = TextureDescription::texture_2d(format, width, height)
        .expect("texture")
        .with_usage(TextureUsage::NONE.with(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV))
        .expect("usage");
    Texture::create(device, &description).expect("texture create")
}

fn command_list(device: &Device) -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList) {
    unsafe {
        let allocator: ID3D12CommandAllocator = device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .expect("allocator");
        let list: ID3D12GraphicsCommandList = device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .expect("list");
        (allocator, list)
    }
}

fn submit(device: &Device, list: ID3D12GraphicsCommandList) {
    unsafe {
        list.Close().expect("close");
        let lists = [Some(list.cast::<ID3D12CommandList>().expect("cast"))];
        device.queue().raw().ExecuteCommandLists(&lists);
    }
    let value = device.fence().signal_next(device.queue()).expect("signal");
    device
        .fence()
        .wait(value, Some(Duration::from_secs(60)))
        .expect("wait");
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
            .expect("readback");
    }
    resource.expect("readback resource")
}

fn copy_to_readback(
    list: &ID3D12GraphicsCommandList,
    source: &ID3D12Resource,
    readback: &ID3D12Resource,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> u32 {
    let pitch = (width * 4 + 255) & !255;
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(readback.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: width,
                    Height: height,
                    Depth: 1,
                    RowPitch: pitch,
                },
            },
        },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(source.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    unsafe {
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        drop(ManuallyDrop::into_inner(ptr::read(&dst.pResource)));
        drop(ManuallyDrop::into_inner(ptr::read(&src.pResource)));
    }
    pitch
}

fn camera_block(translate_x: f32) -> Vec<f32> {
    let mut data = vec![0.0f32; CAPTURE_FLOAT_COUNT];
    let identity = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    for block in 0..5 {
        data[block * 16..block * 16 + 16].copy_from_slice(&identity);
    }
    // A diagonal scale is layout-robust: curVP scales NDC y, prevVP does not, so the
    // reprojection displacement is non-zero regardless of row/column-major interpretation.
    data[5] = 1.0 + translate_x;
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
    data[95] = W as f32 / H as f32;
    data[96] = 0.0;
    data[97] = 0.0;
    data
}

#[test]
#[ignore = "GPU lease required: records the shared capture compute pass and reads back depth/MV"]
fn capture_writes_depth_and_nonzero_finite_motion_vectors() {
    let device = Device::create(DeviceConfig::from_env()).expect("device");
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-capture] probe adapter=\"{adapter}\" {W}x{H}->{OUT_W}x{OUT_H}"
    ));

    let depth = texture(&device, gpu_format(44), W, H);
    let (allocator, list) = command_list(&device);
    let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 1,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    let heap: ID3D12DescriptorHeap = unsafe {
        device
            .raw_device()
            .CreateDescriptorHeap(&heap_desc)
            .expect("heap")
    };
    let cpu_heap: ID3D12DescriptorHeap = unsafe {
        device
            .raw_device()
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: Default::default(),
                NodeMask: 0,
            })
            .expect("CPU heap")
    };
    let gpu_cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let cpu = unsafe { cpu_heap.GetCPUDescriptorHandleForHeapStart() };
    let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart() };
    unsafe {
        device
            .raw_device()
            .CreateUnorderedAccessView(depth.raw(), None, None, gpu_cpu);
        device
            .raw_device()
            .CreateUnorderedAccessView(depth.raw(), None, None, cpu);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
    }
    transition(
        &list,
        depth.raw(),
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    unsafe {
        list.ClearUnorderedAccessViewFloat(
            gpu,
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr },
            depth.raw(),
            &[0.5, 0.0, 0.0, 0.0],
            &[],
        );
    }
    let uav = OwnedBarrier::uav(depth.raw());
    let transition_back = OwnedBarrier::transition(
        depth.raw(),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    );
    unsafe { list.ResourceBarrier(uav.as_slice()) };
    unsafe { list.ResourceBarrier(transition_back.as_slice()) };
    submit(&device, list);

    let mut capture = FrameCapture::default();
    let (first_allocator, first_list) = command_list(&device);
    capture.begin_frame(true);
    capture
        .capture(
            &device,
            &first_list,
            0,
            depth.raw(),
            (OUT_W, OUT_H),
            &camera_block(0.0),
            Some(D3D12_RESOURCE_STATE_COMMON),
        )
        .expect("first capture");
    submit(&device, first_list);
    let _ = first_allocator;

    let (second_allocator, second_list) = command_list(&device);
    capture.begin_frame(true);
    capture
        .capture(
            &device,
            &second_list,
            0,
            depth.raw(),
            (OUT_W, OUT_H),
            &camera_block(0.2),
            Some(D3D12_RESOURCE_STATE_COMMON),
        )
        .expect("second capture");
    let frame_id = capture.frame_id();
    let view = capture.captured(0, frame_id).expect("captured view");

    let pitch = (W * 4 + 255) & !255;
    let bytes = u64::from(pitch) * u64::from(H);
    let depth_rb = readback_buffer(&device, bytes);
    let mv_rb = readback_buffer(&device, bytes);
    transition(
        &second_list,
        view.depth.raw(),
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    transition(
        &second_list,
        view.mv.raw(),
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    copy_to_readback(
        &second_list,
        view.depth.raw(),
        &depth_rb,
        W,
        H,
        DXGI_FORMAT_R32_FLOAT,
    );
    copy_to_readback(
        &second_list,
        view.mv.raw(),
        &mv_rb,
        W,
        H,
        DXGI_FORMAT_R16G16_FLOAT,
    );
    submit(&device, second_list);
    let _ = second_allocator;

    let mut depth_ptr: *mut c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: bytes as usize,
    };
    unsafe {
        depth_rb
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut depth_ptr as *mut *mut c_void),
            )
            .expect("map depth");
    }
    let depth_bytes = unsafe { std::slice::from_raw_parts(depth_ptr as *const u8, bytes as usize) };
    let mut depth_nonzero = 0usize;
    let mut depth_bad = 0usize;
    for y in 0..H {
        for x in 0..W {
            let offset = (y * pitch + x * 4) as usize;
            let value = f32::from_ne_bytes(depth_bytes[offset..offset + 4].try_into().unwrap());
            if !value.is_finite() {
                depth_bad += 1;
            }
            if value > 0.0 {
                depth_nonzero += 1;
            }
        }
    }
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        depth_rb.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }

    let mut mv_ptr: *mut c_void = ptr::null_mut();
    unsafe {
        mv_rb
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mv_ptr as *mut *mut c_void),
            )
            .expect("map mv");
    }
    let mv_bytes = unsafe { std::slice::from_raw_parts(mv_ptr as *const u8, bytes as usize) };
    let mut mv_nonzero = 0usize;
    let mut mv_bad = 0usize;
    let mut probe = (0.0f32, 0.0f32);
    let mut mv_min = f32::INFINITY;
    let mut mv_max = f32::NEG_INFINITY;
    let mut mv_center = (0.0f32, 0.0f32);
    for y in 0..H {
        for x in 0..W {
            let offset = (y * pitch + x * 4) as usize;
            let mv_x = half_to_f32(u16::from_ne_bytes(
                mv_bytes[offset..offset + 2].try_into().unwrap(),
            ));
            let mv_y = half_to_f32(u16::from_ne_bytes(
                mv_bytes[offset + 2..offset + 4].try_into().unwrap(),
            ));
            mv_min = mv_min.min(mv_x.min(mv_y));
            mv_max = mv_max.max(mv_x.max(mv_y));
            if x == W / 2 && y == H / 2 {
                mv_center = (mv_x, mv_y);
            }
            if !mv_x.is_finite() || !mv_y.is_finite() {
                mv_bad += 1;
            }
            if mv_x.abs() > 0.01 || mv_y.abs() > 0.01 {
                mv_nonzero += 1;
                if probe == (0.0, 0.0) {
                    probe = (mv_x, mv_y);
                }
            }
        }
    }
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        mv_rb.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }

    evidence(format!(
        "[dx12-capture] readback depth_nonzero={depth_nonzero}/{} depth_bad={depth_bad} \
         mv_nonzero={mv_nonzero}/{} mv_bad={mv_bad} sample_mv=({:.3},{:.3}) \
         mv_min={mv_min:.4} mv_max={mv_max:.4} center_mv=({:.4},{:.4}) frame={frame_id}",
        W as usize * H as usize,
        W as usize * H as usize,
        probe.0,
        probe.1,
        mv_center.0,
        mv_center.1
    ));
    assert_eq!(depth_bad, 0, "depth copy contains non-finite values");
    assert!(depth_nonzero > 0, "depth copy is all zero");
    assert_eq!(mv_bad, 0, "motion vectors contain non-finite values");
    assert!(
        mv_nonzero > 0,
        "camera translation produced no non-zero motion vectors"
    );
    let removed = device.removed_reason();
    assert_eq!(
        removed, 0,
        "DEVICE REMOVED during capture probe: 0x{removed:08X}"
    );
    evidence(format!(
        "[dx12-capture] probe PASS: depth_nonzero={depth_nonzero} mv_nonzero={mv_nonzero} \
         removed_reason=0x{removed:08X}"
    ));
    let _ = &allocator;
}
