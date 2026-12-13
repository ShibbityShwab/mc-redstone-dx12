//! The one SEH-guarded `ffxDispatch` call.
//!
//! AMD's `ffxDispatch` can raise an access violation inside D3D12Core when it is handed an
//! invalid resource or state (the frozen host hit this with the game's `D32_FLOAT` depth,
//! `fsr4_upscale.cpp:827-841`). Rust has no `__try`, so the only C++ in this crate is
//! `shim/ffx_guard.cpp`, which returns [`SEH_CRASHED`] after `EXCEPTION_EXECUTE_HANDLER`.
//!
//! Every FSR4 dispatch goes through [`dispatch_guarded`]; the raw function pointer is not public.

#![allow(unsafe_code)] // the extern shim + catch_unwind around it

use crate::FfxError;
use crate::api::{FFX_API_RETURN_OK, FfxApiHeader, FfxContext, PfnFfxDispatch};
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
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (library, context, desc);
        return Err(FfxError::NotLoaded);
    }

    #[cfg(target_os = "windows")]
    {
        let dispatch = library.dispatch_pointer();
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
