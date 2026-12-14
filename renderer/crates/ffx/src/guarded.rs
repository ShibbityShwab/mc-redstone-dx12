//! The two SEH-guarded provider calls (`ffxDispatch`, `ffxCreateContext`).
//!
//! AMD's `ffxDispatch` can raise an access violation inside D3D12Core when it is handed an
//! invalid resource or state (the frozen host hit this with the game's `D32_FLOAT` depth,
//! `fsr4_upscale.cpp:827-841`). Rust has no `__try`, so the only C++ in this crate is
//! `shim/ffx_guard.cpp`, which returns [`SEH_CRASHED`] after `EXCEPTION_EXECUTE_HANDLER`.
//!
//! Every FSR4/FG dispatch goes through [`dispatch_guarded`] and every FFX context create goes
//! through [`create_guarded`]; the raw function pointers are not public.
//!
//! The boundary itself is measured on CPU without a GPU or the AMD DLLs: `guarded::tests` calls the
//! real shim with a faulting stand-in provider and asserts it returns [`SEH_CRASHED`] (and that a
//! normal code passes through). Why the boundary stays C++ rather than a Rust vectored-exception
//! handler is recorded, with the risk register, in `docs/FFX-SEH-WAIVER-2026-12-14.md`.

#![allow(unsafe_code)] // the extern shim + catch_unwind around it

use crate::FfxError;
use crate::api::{
    FFX_API_RETURN_OK, FfxApiHeader, FfxContext, PfnFfxCreateContext, PfnFfxDispatch,
};
use crate::loader::FfxLibrary;

/// The shim's sentinel for "the provider raised and SEH swallowed it".
pub const SEH_CRASHED: u32 = u32::MAX;

#[cfg(target_os = "windows")]
unsafe extern "C" {
    /// `shim/ffx_guard.cpp` — calls `dispatch(context, desc)` under `__try/__except`.
    fn ffx_dispatch_guarded(
        dispatch: PfnFfxDispatch,
        context: *mut FfxContext,
        desc: *const FfxApiHeader,
    ) -> u32;

    /// `shim/ffx_guard.cpp` — calls `create(context, desc, nullptr)` under `__try/__except`.
    fn ffx_create_guarded(
        create: PfnFfxCreateContext,
        context: *mut FfxContext,
        desc: *mut FfxApiHeader,
    ) -> u32;
}

/// Run `ffxDispatch` under the SEH shim.
///
/// Returns `Ok(())` only for `FFX_API_RETURN_OK`; every other code becomes a typed error so the
/// caller can log it and latch FSR off without guessing.
///
/// # Safety
///
/// `context` must be the live FFX context the library created, and `desc` must point at a
/// `repr(C)` dispatch descriptor that stays valid and unmodified until the call returns.
pub unsafe fn dispatch_guarded(
    library: &FfxLibrary,
    context: FfxContext,
    desc: *const FfxApiHeader,
) -> Result<(), FfxError> {
    // SAFETY: forwarded from the caller's contract.
    unsafe { dispatch_guarded_raw(library.dispatch_pointer(), context, desc) }
}

/// Run a raw `ffxDispatch` pointer under the SEH shim.
///
/// The frame-generation callback runs on FFX's present thread, where borrowing the runtime (and
/// therefore the [`FfxLibrary`]) is not possible; it holds the resolved dispatch pointer in its
/// atomic callback context instead. This variant is not public API: only the callback module and
/// [`dispatch_guarded`] call it.
///
/// # Safety
///
/// `dispatch` must be the live `ffxDispatch` resolved from the loaded loader DLL, `context` must be
/// the live FFX context created by that library, and `desc` must point at a `repr(C)` dispatch
/// descriptor that stays valid until the call returns.
pub unsafe fn dispatch_guarded_raw(
    dispatch: PfnFfxDispatch,
    context: FfxContext,
    desc: *const FfxApiHeader,
) -> Result<(), FfxError> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (dispatch, context, desc);
        return Err(FfxError::NotLoaded);
    }

    #[cfg(target_os = "windows")]
    {
        let mut context = context;
        // `catch_unwind` cannot catch an SEH exception; it is here for the wrapper itself (a
        // panic in a future descriptor builder must not cross the ffx call boundary). The shim
        // handles the provider's access violation.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: the caller's contract covers `context`/`desc`; `library` owns a live
            // `ffxDispatch` pointer resolved from the loaded loader DLL. The shim catches native
            // faults.
            unsafe { ffx_dispatch_guarded(dispatch, &mut context, desc) }
        }));
        let code = outcome.map_err(|_| FfxError::SehGuardPanic)?;
        match code {
            FFX_API_RETURN_OK => Ok(()),
            SEH_CRASHED => Err(FfxError::DispatchCrashed),
            code => Err(FfxError::Dispatch {
                code,
                text: crate::api::return_code_text(code),
            }),
        }
    }
}

/// Run `ffxCreateContext` under the SEH shim.
///
/// The FG swapchain-wrap provider crashes the process when it fails, so the create is guarded for
/// the same reason the dispatch is: a provider fault must become a typed error and a fallback to
/// plain present, never a lost client.
///
/// # Safety
///
/// `desc` must point at a live `repr(C)` descriptor chain. If the call succeeds, the SDK contract
/// requires that chain (and every pointer in it) to stay valid until `ffxDestroyContext`.
pub unsafe fn create_guarded(
    library: &FfxLibrary,
    desc: *mut FfxApiHeader,
) -> Result<FfxContext, FfxError> {
    // SAFETY: forwarded from the caller's contract.
    unsafe { create_guarded_raw(library.create_context_pointer(), desc) }
}

/// Run a raw `ffxCreateContext` pointer under the SEH shim.
///
/// The Radiance Caching context is created on a **worker thread** (the first create in a process
/// compiles the provider's kernels and costs ~20 s), where borrowing the [`FfxLibrary`] would
/// require sharing it across threads. The resolved function pointer is a plain `Copy` value from
/// the same loaded module, so the worker only needs the pointer.
///
/// # Safety
///
/// `create` must be the live `ffxCreateContext` resolved from the loaded loader DLL, and `desc`
/// must point at a live `repr(C)` descriptor chain whose pointers outlive the call. On success the
/// SDK contract requires that chain to stay valid until `ffxDestroyContext`.
pub(crate) unsafe fn create_guarded_raw(
    create: PfnFfxCreateContext,
    desc: *mut FfxApiHeader,
) -> Result<FfxContext, FfxError> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (create, desc);
        return Err(FfxError::NotLoaded);
    }

    #[cfg(target_os = "windows")]
    {
        let mut context: FfxContext = std::ptr::null_mut();
        // `catch_unwind` cannot catch an SEH exception; it is here so a panic in a descriptor
        // builder cannot cross the provider boundary. The shim handles the provider's fault.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: the caller supplies a live descriptor; the shim catches native faults.
            unsafe { ffx_create_guarded(create, &mut context, desc) }
        }));
        let code = outcome.map_err(|_| FfxError::SehGuardPanic)?;
        match code {
            FFX_API_RETURN_OK if !context.is_null() => Ok(context),
            SEH_CRASHED => Err(FfxError::ContextCreateCrashed),
            FFX_API_RETURN_OK => Err(FfxError::ContextCreate {
                code,
                text: "OK but a null context",
            }),
            code => Err(FfxError::ContextCreate {
                code,
                text: crate::api::return_code_text(code),
            }),
        }
    }
}

/// CPU-only proof of the SEH boundary itself (no GPU, no FFX DLL, no client).
///
/// The shipped guard exists for one property: a provider access violation must become
/// `SEH_CRASHED`, not a dead process. These tests call the real `shim/ffx_guard.cpp` with a
/// faulting stand-in function, so the property is measured rather than assumed; the GPU probes
/// cannot exercise the failure path without a real invalid descriptor.
#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use crate::api::{FFX_API_RETURN_OK, FfxAllocationCallbacks};
    use core::hint::black_box;

    /// A provider stand-in returning a non-OK FFX code: the guard must pass it through.
    #[inline(never)]
    unsafe extern "system" fn returns_code(
        _context: *mut FfxContext,
        _desc: *const FfxApiHeader,
    ) -> u32 {
        7 // FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE
    }

    /// A provider stand-in that faults exactly like the AMD backend does on an invalid resource:
    /// it raises a native access violation (0xC0000005) on the calling thread.
    #[inline(never)]
    unsafe extern "system" fn accesses_violation(
        _context: *mut FfxContext,
        _desc: *const FfxApiHeader,
    ) -> u32 {
        // `black_box` keeps the optimizer from folding the fault away in release builds. The
        // write is never expected to complete: the shim's `__try/__except` unwinds it.
        let null = black_box(core::ptr::null_mut::<u32>());
        // SAFETY: deliberately invalid, and only ever reached through the guard.
        unsafe { null.write_volatile(0xdead_beef) };
        unreachable!("the guard must not return from a faulting provider call")
    }

    /// A `ffxCreateContext` stand-in that succeeds with a non-null context.
    #[inline(never)]
    unsafe extern "system" fn creates_context(
        context: *mut FfxContext,
        _desc: *mut FfxApiHeader,
        _callbacks: *const FfxAllocationCallbacks,
    ) -> u32 {
        // SAFETY: the guard always passes a valid out-pointer for the context.
        unsafe { *context = core::ptr::without_provenance_mut(1) };
        FFX_API_RETURN_OK
    }

    /// A `ffxCreateContext` stand-in that faults like the failing FG wrap provider.
    #[inline(never)]
    unsafe extern "system" fn create_accesses_violation(
        _context: *mut FfxContext,
        _desc: *mut FfxApiHeader,
        _callbacks: *const FfxAllocationCallbacks,
    ) -> u32 {
        let null = black_box(core::ptr::null_mut::<u32>());
        // SAFETY: deliberately invalid, and only ever reached through the guard.
        unsafe { null.write_volatile(0xdead_beef) };
        unreachable!("the guard must not return from a faulting provider call")
    }

    #[test]
    fn the_boundary_passes_a_normal_provider_code_through() {
        let mut context = core::ptr::null_mut();
        // SAFETY: the shim only calls the supplied pointer and copies the returned code.
        let code = unsafe { ffx_dispatch_guarded(returns_code, &mut context, core::ptr::null()) };
        assert_eq!(code, 7);
    }

    #[test]
    fn the_boundary_converts_an_access_violation_into_the_sentinel() {
        let mut context = core::ptr::null_mut();
        // SAFETY: the faulting call never returns; the shim's handler reports it as SEH_CRASHED.
        let code =
            unsafe { ffx_dispatch_guarded(accesses_violation, &mut context, core::ptr::null()) };
        assert_eq!(code, SEH_CRASHED);
    }

    #[test]
    fn a_caught_dispatch_fault_is_a_typed_error_not_a_panic() {
        // SAFETY: forwarded; `dispatch_guarded_raw` only adds the catch_unwind + code mapping.
        let error = unsafe {
            dispatch_guarded_raw(accesses_violation, core::ptr::null_mut(), core::ptr::null())
        }
        .expect_err("a caught access violation must be an Err");
        assert!(matches!(error, FfxError::DispatchCrashed));
    }

    #[test]
    fn a_normal_dispatch_failure_keeps_its_code() {
        // SAFETY: forwarded; the stand-in only returns a code.
        let error =
            unsafe { dispatch_guarded_raw(returns_code, core::ptr::null_mut(), core::ptr::null()) }
                .expect_err("a non-OK provider code must be an error");
        match error {
            FfxError::Dispatch { code, text } => {
                assert_eq!(code, 7);
                assert_eq!(text, "provider too old for descType");
            }
            other => panic!("expected FfxError::Dispatch, got {other:?}"),
        }
    }

    #[test]
    fn the_create_boundary_returns_a_context() {
        // SAFETY: forwarded; the stand-in writes the out-pointer and returns OK.
        let context = unsafe { create_guarded_raw(creates_context, core::ptr::null_mut()) }
            .expect("a successful create must produce a context");
        assert_eq!(context, core::ptr::without_provenance_mut(1));
    }

    #[test]
    fn a_caught_create_fault_is_a_typed_error_not_a_panic() {
        // SAFETY: forwarded; the faulting stand-in never returns.
        let error = unsafe { create_guarded_raw(create_accesses_violation, core::ptr::null_mut()) }
            .expect_err("a caught access violation must be an Err");
        assert!(matches!(error, FfxError::ContextCreateCrashed));
    }
}
