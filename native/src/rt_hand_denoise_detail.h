#pragma once

// Internal header shared between rt_hand_denoise.cpp (runtime) and
// rt_hand_denoise_measure.cpp (offscreen measurement harness). Not part of the
// public contract - the measurement harness is the only consumer.

// Must come before any d3d12.h / windows.h include in this translation unit,
// otherwise the Windows min/max macros break every std::min/std::max below.
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <string>

#include "dx12_device.h"
#include "rt_hand_denoise.h"

#include <d3d12.h>

namespace dx12mc {
namespace detail {

// Runs the real spatial + temporal dispatches on caller-owned resources.
// `forceReset` bypasses the motion-policy decision (measurement control).
bool handDenoiseDispatchRaw(CommandContext* ctx, ID3D12Resource* visibility,
    DXGI_FORMAT visFmt, ID3D12Resource* rawDepth, ID3D12Resource* rawMv,
    const RtHandCamera& cam, UINT renderW, UINT renderH, ID3D12Resource* outHand,
    bool forceReset, bool useMotionPolicy, std::string& err);

}  // namespace detail
}  // namespace dx12mc
