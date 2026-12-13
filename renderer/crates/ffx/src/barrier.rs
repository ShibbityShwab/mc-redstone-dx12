//! D3D12 resource-barrier helpers shared by the FFX GPU probes.
//!
//! The `windows` bindings store a barrier's `pResource` as `ManuallyDrop<Option<ID3D12Resource>>`;
//! cloning the interface would add one reference per barrier and leak it, so [`OwnedBarrier`]
//! recovers and drops exactly that reference after the recording call.

#![allow(unsafe_code)] // ResourceBarrier takes a raw slice of POD barriers.

use std::mem::ManuallyDrop;
use std::ptr;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_RESOURCE_UAV_BARRIER, ID3D12GraphicsCommandList, ID3D12Resource,
};

pub(crate) struct OwnedBarrier {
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

pub(crate) fn record_transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the list is open; the barrier owns its reference until this function returns.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

pub(crate) fn record_uav_barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = OwnedBarrier::uav(resource);
    // SAFETY: as above.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

/// A global UAV barrier (`pResource = null`): every UAV write before it is visible to every read
/// after it. The frozen NRC host uses exactly this after each of its own compute dispatches
/// (`nrc_gi.cpp:1882`).
pub(crate) fn record_global_uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    };
    // SAFETY: the list is open; a global UAV barrier owns no reference.
    unsafe { list.ResourceBarrier(std::slice::from_ref(&barrier)) };
    // The ManuallyDrop::None holds no COM reference; nothing to release.
}
