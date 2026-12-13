//! Raw-list helpers shared by the RT modules (`accel`, `dxr`, `sun_mask`).
//!
//! W2 owns barriers for resources it tracks, but acceleration structures are creation-time state
//! objects the W2 tracker deliberately never touches (see `renderer/docs/RESOURCES.md` §4.4), and
//! the AS builds only need the **UAV barrier** that orders a build against the next consumer
//! (`dx12_rt_scene.cpp:1452`/`:1757`). This module is the one place that constructs that barrier
//! on an open list, so a future pass cannot leak the `ManuallyDrop` COM reference or skip the
//! barrier between a BLAS and the TLAS that references it.

#![allow(unsafe_code)] // One D3D12 resource barrier on the caller's open list.

use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_UAV_BARRIER, ID3D12GraphicsCommandList,
    ID3D12Resource,
};

/// Emit one UAV barrier for `resource` and release the temporary COM reference.
///
/// The caller guarantees the list is open (both the DXR smoke and the scene build hold a
/// `ForeignDispatch` guard around their recording).
pub(crate) fn uav_barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = UavBarrier::new(resource);
    // SAFETY: the barrier owns a live resource reference for the call and the list is open.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
    drop(barrier);
}

/// One `D3D12_RESOURCE_BARRIER` (UAV flavour) that owns the COM reference it holds for the call.
///
/// `D3D12_RESOURCE_UAV_BARRIER::pResource` is `ManuallyDrop` in the `windows` bindings (the struct
/// never releases it), so this wrapper drops exactly the one `AddRef` taken at construction after
/// the command-list call returns. Same shape as `redstone-gpu`'s private `cmd::OwnedBarrier`.
struct UavBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl UavBarrier {
    fn new(resource: &ID3D12Resource) -> Self {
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

impl Drop for UavBarrier {
    fn drop(&mut self) {
        // SAFETY: `new` constructs exactly the UAV variant, which holds one resource reference;
        // reading the matching union arm is sound and the reference is released once.
        unsafe {
            let uav = &mut *self.barrier.Anonymous.UAV;
            if let Some(resource) = uav.pResource.take() {
                drop(resource);
            }
        }
    }
}
