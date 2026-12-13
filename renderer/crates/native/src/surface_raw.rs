//! Raw swapchain back-buffer recording for the W3 surface JNI exports.
//!
//! `redstone-gpu`'s recording API is `Texture`-shaped: `CommandContext::clear_color` and
//! `copy_texture_to_texture` take a [`Texture`], and a swapchain back buffer is a bare
//! `ID3D12Resource` plus an RTV that [`Surface`](redstone_gpu::Surface) owns. W2 exposes no
//! back-buffer-shaped barrier/clear/copy form (`renderer/docs/JNI-BRIDGE.md` §7.2 gap 1), so the
//! three commands the surface exports need are recorded here through
//! [`CommandContext`]'s [`ForeignDispatch`] guard: that guard is the W2 public accessor for the
//! open list, it enforces the one-open-list invariant, and it invalidates the draw-state cache on
//! drop (the same must-call contract the FFX boundary uses). The diagnostic readback runs on its
//! own one-shot list because it must execute and wait outside the frame's recording.
//!
//! The oracle suppresses a null-source blit with a black clear and returns before any copy
//! (`native/src/dx12_surface.cpp:1407-1415`, the `#else` of `DIAG_CLEAR_BACKBUFFER_TO_GREEN`);
//! [`CLEAR_BLACK`] is that exact value. A source that does not match the back buffer's
//! size/format cannot use `CopyTextureRegion`, so the bridge records the fullscreen sampling
//! blit instead ([`crate::blit`]); this module owns the copy/clear/readback commands and the
//! raw barrier helper the blit's back-buffer side reuses.
//!
//! # Back-buffer state model
//!
//! A flip-model back buffer is in `COMMON` when acquired (`PRESENT` is numerically the same state,
//! `D3D12_RESOURCE_STATE_PRESENT == D3D12_RESOURCE_STATE_COMMON == 0`), so every recording here is
//! bracketed `COMMON -> target -> COMMON`. The W2 state tracker cannot know about this resource
//! (it is not registered with the context), which is exactly why the barriers are explicit and
//! why the end-of-list `COMMON` restore has nothing to do: the buffer is put back before the
//! function returns. `Surface::teardown`/`Drop` then drain the queue before releasing the
//! back-buffer references (the W2 ERROR-921 rule, `renderer/docs/SURFACE.md` §6.2), and the
//! bridge's submit path records the per-back-buffer submit fence
//! (`Surface::note_submitted`) so a reacquire cannot race in-flight GPU work.

#![allow(unsafe_code)] // D3D12 COM calls; every `unsafe` block below carries a SAFETY note.

use std::mem::ManuallyDrop;
use std::time::Duration;

use redstone_diag::{Level, counter, diag};
use redstone_gpu::cmd::{CommandContext, CommandError, ForeignDispatch};
use redstone_gpu::{Device, GpuError, ResourceState, Texture};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12GraphicsCommandList, ID3D12PipelineState,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::state::BridgeError;

/// The oracle's null-source clear colour (`dx12_surface.cpp:1410`, `float black[4]`).
///
/// The Java call site is named `clearToRed`, and the frozen C++ has a
/// `DIAG_CLEAR_BACKBUFFER_TO_GREEN` diagnostic that is compiled **off**
/// (`#define DIAG_CLEAR_BACKBUFFER_TO_GREEN 0`, `dx12_surface.cpp:31`); the shipped behaviour of
/// the null-source blit is this black clear. The JNI bridge reproduces the shipped behaviour and
/// logs the value it used.
pub(crate) const CLEAR_BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// How long the diagnostic readback waits for its one-shot copy before giving up.
const READBACK_WAIT: Duration = Duration::from_secs(5);

/// Record a clear of the acquired back buffer and put it back in the presentable state.
///
/// `back_buffer` and `rtv` come from the [`Surface`](redstone_gpu::Surface) that owns them (the
/// RTV is its persistent back-buffer view, not a transient `FrameViewAllocator` slot), so the
/// optimized-clear pairing rule the W2 clear API enforces does not apply: a flip-model back buffer
/// is created by DXGI and has no `D3D12_CLEAR_VALUE` to match. `redstone/docs/COMMAND.md` §5
/// documents the same exception.
pub(crate) fn clear_back_buffer(
    context: &mut CommandContext,
    back_buffer: &ID3D12Resource,
    rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    color: [f32; 4],
) -> Result<(), BridgeError> {
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(no_open_list("blitSurface"));
        };
        transition(
            list,
            back_buffer,
            ResourceState::COMMON,
            ResourceState::RENDER_TARGET,
        );
        // SAFETY: the list is open (checked by `command_list`), `rtv` belongs to the live surface
        // that owns `back_buffer`, and the buffer is in RENDER_TARGET for the call.
        unsafe { list.ClearRenderTargetView(rtv, &color, None) };
        transition(
            list,
            back_buffer,
            ResourceState::RENDER_TARGET,
            ResourceState::COMMON,
        );
    }
    counter!("native.surface.blit.cleared").inc();
    diag!(
        Level::Debug,
        "[dx12-native] blitSurface: cleared acquired back buffer rgba=({}, {}, {}, {})",
        color[0],
        color[1],
        color[2],
        color[3]
    );
    Ok(())
}

/// Record a full-subresource copy from `source` into the acquired back buffer.
///
/// The caller must have put `source` into `COPY_SOURCE` through the W2 context first (so the
/// tracker restores it to `COMMON` at end-of-list); this function only owns the back-buffer side.
/// Dimensions and the DXGI format must match exactly — `CopyTextureRegion` cannot scale, and the
/// fullscreen blit/upscale path is W5.
pub(crate) fn copy_to_back_buffer(
    context: &mut CommandContext,
    back_buffer: &ID3D12Resource,
    source: &Texture,
    width: u32,
    height: u32,
) -> Result<(), BridgeError> {
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(no_open_list("blitSurface"));
        };
        transition(
            list,
            back_buffer,
            ResourceState::COMMON,
            ResourceState::COPY_DEST,
        );
        let destination = CopyLocation::subresource(back_buffer, 0);
        let source_location = CopyLocation::subresource(source.raw(), 0);
        let region = D3D12_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: width,
            bottom: height,
            back: 1,
        };
        // SAFETY: both resources are live, both subresources exist (mip 0/layer 0 validated by
        // `Texture::create` and the swapchain), the region is inside the destination (the caller
        // required exact dimensions) and the list is open.
        unsafe {
            list.CopyTextureRegion(
                &destination.location,
                0,
                0,
                0,
                &source_location.location,
                Some(&region),
            )
        };
        transition(
            list,
            back_buffer,
            ResourceState::COPY_DEST,
            ResourceState::COMMON,
        );
    }
    counter!("native.surface.blit.copied").inc();
    diag!(
        Level::Debug,
        "[dx12-native] blitSurface: copied {}x{} source into the acquired back buffer",
        width,
        height
    );
    Ok(())
}

/// Copy the whole back buffer into a READBACK staging buffer and wait for the copy to complete.
///
/// This is the serializing half of `dx12ReadbackSurfacePixels` (the oracle's
/// `readbackSurfacePixels`, `dx12_surface.cpp:1886-2029`): a diagnostic path, so a one-shot
/// allocator/list is created per call and the device fence is signalled once and waited with a
/// 5 s bound. The caller must have waited the device idle first — the copy reads a buffer the
/// frame's work may still be writing.
///
/// Returns the fence value the caller must fold into [`CommandSync`](redstone_gpu::cmd::CommandSync)
/// so Java's fence-token protocol (token = `dx12GetFenceValue` + 1) cannot be satisfied early by
/// this extra signal.
pub(crate) fn read_back_buffer(
    device: &Device,
    back_buffer: &ID3D12Resource,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    row_pitch: u32,
    staging: &ID3D12Resource,
) -> Result<u64, BridgeError> {
    // SAFETY: the device is live; both out parameters are owned COM interfaces.
    let allocator: ID3D12CommandAllocator = unsafe {
        device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }
    .map_err(|error| BridgeError::Device {
        source: GpuError::hresult("CreateCommandAllocator(readback)", &error),
    })?;
    // SAFETY: the allocator outlives the list (both are locals released after the fence wait) and
    // there is no initial PSO.
    let list: ID3D12GraphicsCommandList = unsafe {
        device.raw_device().CreateCommandList(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocator,
            None::<&ID3D12PipelineState>,
        )
    }
    .map_err(|error| BridgeError::Device {
        source: GpuError::hresult("CreateCommandList(readback)", &error),
    })?;

    transition(
        &list,
        back_buffer,
        ResourceState::COMMON,
        ResourceState::COPY_SOURCE,
    );
    let destination = CopyLocation::placed(
        staging,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: format,
                Width: width,
                Height: height,
                Depth: 1,
                RowPitch: row_pitch,
            },
        },
    );
    let source = CopyLocation::subresource(back_buffer, 0);
    // SAFETY: the list is open (freshly created), the footprint is 256-byte aligned with an
    // offset of 0 (the legal placed-footprint shape) and covers the whole subresource.
    unsafe {
        list.CopyTextureRegion(&destination.location, 0, 0, 0, &source.location, None);
    }
    transition(
        &list,
        back_buffer,
        ResourceState::COPY_SOURCE,
        ResourceState::COMMON,
    );
    // SAFETY: the list is open for its first recording; `Close` is required before execute.
    unsafe { list.Close() }.map_err(|error| BridgeError::Device {
        source: GpuError::hresult("Close(readback)", &error),
    })?;

    let command_list: ID3D12CommandList = list.cast().map_err(|error| BridgeError::Device {
        source: GpuError::hresult("cast readback command list", &error),
    })?;
    let lists = [Some(command_list)];
    // SAFETY: the list is closed and owned by this function; `ExecuteCommandLists` only enqueues.
    unsafe { device.queue().raw().ExecuteCommandLists(&lists) };
    let value = device
        .fence()
        .signal_next(device.queue())
        .map_err(|source| BridgeError::Device { source })?;
    device
        .fence()
        .wait(value, Some(READBACK_WAIT))
        .map_err(|source| BridgeError::Device { source })?;
    Ok(value)
}

/// The `BridgeError` for recording without an open list, matching the W2 error shape.
pub(crate) fn no_open_list(op: &'static str) -> BridgeError {
    BridgeError::Command {
        kind: op,
        source: CommandError::NoOpenList { op },
    }
}

/// Emit one transition barrier for a raw resource and release the temporary COM reference.
///
/// `pub(crate)` because [`crate::blit`] records the same `COMMON -> target -> COMMON` brackets
/// around the swapchain back buffer the clear/copy commands here use.
pub(crate) fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: ResourceState,
    after: ResourceState,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the barrier owns a live resource reference for the call and the list is open.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
    drop(barrier);
}

/// One `D3D12_RESOURCE_BARRIER` that owns the COM reference it holds for the call.
///
/// `D3D12_RESOURCE_TRANSITION_BARRIER::pResource` is a `ManuallyDrop` in the `windows` bindings:
/// the struct holds a raw pointer and never releases it, so this wrapper drops exactly the one
/// `AddRef` taken at construction after the command-list call returns. Same shape as
/// `redstone-gpu`'s private `cmd::OwnedBarrier`; re-implemented here because a swapchain back
/// buffer is not a `Texture` the W2 API can address.
struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(resource: &ID3D12Resource, before: ResourceState, after: ResourceState) -> Self {
        let transition = D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: ManuallyDrop::new(Some(resource.clone())),
            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            StateBefore: before.d3d12(),
            StateAfter: after.d3d12(),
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
        // SAFETY: the only constructed variant is a transition barrier, whose `pResource` holds
        // exactly one `AddRef`. `ptr::read` moves the `ManuallyDrop` out (the outer barrier has no
        // Drop of its own) and the inner option is then dropped explicitly.
        unsafe {
            let transition =
                ManuallyDrop::into_inner(std::ptr::read(&self.barrier.Anonymous.Transition));
            drop(ManuallyDrop::into_inner(transition.pResource));
        }
    }
}

/// A `D3D12_TEXTURE_COPY_LOCATION` that releases the COM reference it owns.
///
/// The `windows` union stores `pResource` as `ManuallyDrop`, so without this wrapper every copy
/// would leak one reference to the source/destination resource.
struct CopyLocation {
    location: D3D12_TEXTURE_COPY_LOCATION,
}

impl CopyLocation {
    fn subresource(resource: &ID3D12Resource, subresource: u32) -> Self {
        Self {
            location: D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: subresource,
                },
            },
        }
    }

    fn placed(resource: &ID3D12Resource, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> Self {
        Self {
            location: D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            },
        }
    }
}

impl Drop for CopyLocation {
    fn drop(&mut self) {
        // SAFETY: every constructor stores exactly one owned reference in `pResource`; the union
        // itself has no Drop, so reading the `ManuallyDrop` is the only release.
        unsafe {
            let resource = std::ptr::read(&self.location.pResource);
            drop(ManuallyDrop::into_inner(resource));
        }
    }
}
