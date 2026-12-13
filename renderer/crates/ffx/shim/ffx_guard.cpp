// SEH guards for the two provider calls that can raise — see renderer/docs/FFX.md.
//
// This must stay a plain function taking only pointers: MSVC rejects `__try` in a function that
// needs C++ object unwinding (C2712). The return value 0xFFFFFFFF is the shim's "raised" sentinel;
// the Rust caller maps it to a disabled FSR4 state and never retries that input combination.

#include <stdint.h>
#include <excpt.h>

typedef uint32_t (*ffx_dispatch_fn)(void** context, const void* desc);
typedef uint32_t (*ffx_create_fn)(void** context, void* desc, const void* memCb);

// No dllexport: this is a static-library object linked into the cdylib, not an ABI export.
extern "C" uint32_t ffx_dispatch_guarded(
    ffx_dispatch_fn dispatch, void** context, const void* desc) {
    __try {
        return dispatch(context, desc);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return 0xFFFFFFFFu;
    }
}

// `ffxCreateContext` is the other call with a crash record: the Frame Generation swapchain-wrap
// provider returns a runtime error and takes the process down on failure (`amd_fg.cpp:1526-1549`).
// Guarding it means a failed FG context/swapchain create becomes a logged fallback to plain
// present, not a crash. The allocation callbacks are always null, exactly like the host.
extern "C" uint32_t ffx_create_guarded(
    ffx_create_fn create, void** context, void* desc) {
    __try {
        return create(context, desc, nullptr);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return 0xFFFFFFFFu;
    }
}
