// SEH guard for `ffxDispatch` — see renderer/docs/FFX.md.
//
// This must stay a plain function taking only pointers: MSVC rejects `__try` in a function that
// needs C++ object unwinding (C2712). The return value 0xFFFFFFFF is the shim's "raised" sentinel;
// the Rust caller maps it to a disabled FSR4 state and never retries that input combination.

#include <stdint.h>
#include <excpt.h>

typedef uint32_t (*ffx_dispatch_fn)(void** context, const void* desc);

// No dllexport: this is a static-library object linked into the cdylib, not an ABI export.
extern "C" uint32_t ffx_dispatch_guarded(
    ffx_dispatch_fn dispatch, void** context, const void* desc) {
    __try {
        return dispatch(context, desc);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return 0xFFFFFFFFu;
    }
}
