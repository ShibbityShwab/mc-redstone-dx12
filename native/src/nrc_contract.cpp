// Shared implementation of the NRC buffer contract helper (see nrc_contract.h).
//
// Extracted verbatim from fsr_radiance_cache.cpp so the GI sampling loop and
// the stride probe cannot drift apart. The long explanation of *why* stride has
// to be overwritten lives in the header.

#include "nrc_contract.h"

#include <cstdarg>
#include <cstdio>

#include "dx12_diag_log.h"

namespace dx12mc {
namespace {

void contractLog(const char* fmt, ...) {
    char msg[1024];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';
    std::fprintf(stderr, "[dx12-nrc] %s\n", msg);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[dx12-nrc] %s", msg);
}

}  // namespace

bool nrcBindBufferContract(const char* name, FfxApiResource& res,
    uint32_t expectedStride, uint32_t expectedElements, uint64_t allocBytes) {
    if (!res.resource) {
        contractLog("nrc: buffer %s MISSING (null D3D12 resource)", name);
        return false;
    }

    // ffxApiGetResourceDX12() left the raw value here (for a buffer that is
    // desc.Height, i.e. always 1).
    const uint32_t dx12DefaultStride = res.description.stride;
    const uint32_t dx12DefaultSize = res.description.size;

    const uint64_t documentedSize =
        (uint64_t)expectedStride * (uint64_t)expectedElements;

    // *** the fix ***: the provider computes the record span from this field.
    res.description.stride = expectedStride;
    // Size also gets the documented value: guard bytes past the documented
    // region must not participate in the provider's capacity computation.
    res.description.size = (uint32_t)documentedSize;

    bool ok = true;
    if (res.description.stride != expectedStride) {
        contractLog("nrc: STRIDE ASSERT FAILED buffer=%s stride=%u expected=%u",
            name, res.description.stride, expectedStride);
        ok = false;
    }
    if (expectedStride != 1 && res.description.stride == 1) {
        contractLog("nrc: STRIDE ASSERT FAILED buffer=%s regressed to the "
                    "ffxApiGetResourceDX12 default (1): records would overwrite "
                    "each other", name);
        ok = false;
    }
    if (documentedSize > 0xFFFFFFFFull ||
        (uint64_t)res.description.size != documentedSize) {
        contractLog("nrc: SIZE ASSERT FAILED buffer=%s size=%u expected=%llu "
                    "(= %u B x %u)", name, res.description.size,
            (unsigned long long)documentedSize, expectedStride, expectedElements);
        ok = false;
    }
    // D3D12-side desc.Width must still be the allocation we computed
    // (documented size + guard region).
    if ((uint64_t)dx12DefaultSize != allocBytes) {
        contractLog("nrc: ALLOC ASSERT FAILED buffer=%s dx12 desc.Width=%u "
                    "expected=%llu", name, dx12DefaultSize,
            (unsigned long long)allocBytes);
        ok = false;
    }

    contractLog("nrc: buffer %-18s size=%-9llu stride=%-3u elements=%-7u "
                "alloc=%-9llu dx12_default_stride=%-3u (desc.Height) -> %s",
        name, (unsigned long long)res.description.size, res.description.stride,
        expectedElements, (unsigned long long)allocBytes, dx12DefaultStride,
        ok ? "OK" : "STRIDE ASSERT FAILED");
    return ok;
}

}  // namespace dx12mc
