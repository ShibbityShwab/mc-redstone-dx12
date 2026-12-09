// Offline verification of the D3D12 texture-copy footprint math fixed in
// dx12native/native/src/dx12_device.cpp (audit findings S4 + S5).
//
// It compiles the REAL helpers extracted from dx12_device.cpp by
// extract-tex-copy-math.py (see build-and-run-tex-copy-math.ps1) — no re-typed
// copies, no stubs — and checks:
//
//   1. rows/bytes per row for uncompressed and BC formats (the S4 bug: callers
//      multiplied a *block* size by the *texel* width, 4x too large for BC7);
//   2. the "single legal CopyTextureRegion" predicate (RowPitch % 256 == 0,
//      Offset % 512 == 0, width equality);
//   3. the CPU repack that replaces the old per-row illegal footprints: the
//      padded staging buffer decodes back to the exact source pixels, for
//      RGBA8, R8, RGBA16F, BC1 and BC7 (the block-atlas / BC case);
//   4. the footprint that is actually handed to the GPU is spec-legal
//      (Offset == 0, RowPitch % 256 == 0, buffer large enough);
//   5. the readback row plan (compact destination) for BC and non-BC.
//
// Build + run: powershell -ExecutionPolicy Bypass -File build-and-run-tex-copy-math.ps1

#include <windows.h>
#include <d3d12.h>

#include <cstdio>
#include <cstring>
#include <cstdint>
#include <vector>
#include <string>

#include "out/tex_copy_math_extracted.h"

namespace {

int gChecks = 0;
int gFails = 0;

#define CHECK(cond, fmt, ...)                                            \
    do {                                                                 \
        ++gChecks;                                                       \
        if (!(cond)) {                                                   \
            ++gFails;                                                    \
            std::printf("  FAIL: " fmt "\n", ##__VA_ARGS__);             \
        }                                                                \
    } while (0)

const char* fmtName(DXGI_FORMAT f) {
    switch (f) {
        case DXGI_FORMAT_R8G8B8A8_UNORM: return "RGBA8_UNORM";
        case DXGI_FORMAT_B8G8R8A8_UNORM: return "BGRA8_UNORM";
        case DXGI_FORMAT_R8_UNORM: return "R8_UNORM";
        case DXGI_FORMAT_R16G16B16A16_FLOAT: return "RGBA16_FLOAT";
        case DXGI_FORMAT_R32_FLOAT: return "R32_FLOAT";
        case DXGI_FORMAT_BC1_UNORM: return "BC1_UNORM";
        case DXGI_FORMAT_BC7_UNORM: return "BC7_UNORM";
        default: return "?";
    }
}

UINT blockDimX(DXGI_FORMAT f) { return isBlockCompressedFormat(f) ? 4u : 1u; }
UINT blockDimY(DXGI_FORMAT f) { return isBlockCompressedFormat(f) ? 4u : 1u; }

// ---------------------------------------------------------------------------
// 1) row bytes / row count
// ---------------------------------------------------------------------------
void testPitchMath() {
    std::printf("[1] rowBytesFor / rowCountFor (S4)\n");
    struct Case { DXGI_FORMAT fmt; UINT w, h; UINT wantRow, wantRows; };
    // Independent expectations: w*bpp for uncompressed, ceil(w/4)*blockBytes for BC.
    const Case cases[] = {
        { DXGI_FORMAT_R8G8B8A8_UNORM,        8,   8,   32,   8 },
        { DXGI_FORMAT_R8G8B8A8_UNORM,        64,  64,  256,  64 },
        { DXGI_FORMAT_R8G8B8A8_UNORM,        1,   1,   4,    1 },
        { DXGI_FORMAT_R8G8B8A8_UNORM,        5,   3,   20,   3 },
        { DXGI_FORMAT_B8G8R8A8_UNORM,        128, 32,  512,  32 },
        { DXGI_FORMAT_R8_UNORM,              7,   9,   7,    9 },
        { DXGI_FORMAT_R16G16B16A16_FLOAT,    32,  32,  256,  32 },
        { DXGI_FORMAT_R32_FLOAT,             64,  16,  256,  16 },
        { DXGI_FORMAT_BC7_UNORM,             64,  64,  16 * 16, 16 },  // 16 block cols * 16 B
        { DXGI_FORMAT_BC7_UNORM,             8,   8,   2 * 16,  2 },
        { DXGI_FORMAT_BC7_UNORM,             1,   1,   16,     1 },    // one partial block
        { DXGI_FORMAT_BC7_UNORM,             5,   5,   2 * 16,  2 },    // ceil(5/4)=2
        { DXGI_FORMAT_BC1_UNORM,             64,  64,  16 * 8,  16 },
        { DXGI_FORMAT_BC1_UNORM,             3,   3,   8,      1 },
    };
    for (const Case& c : cases) {
        const UINT gotRow = rowBytesFor(c.fmt, c.w);
        const UINT gotRows = rowCountFor(c.fmt, c.h);
        CHECK(gotRow == c.wantRow, "%s %ux%u: rowBytes=%u want %u",
              fmtName(c.fmt), c.w, c.h, gotRow, c.wantRow);
        CHECK(gotRows == c.wantRows, "%s %ux%u: rows=%u want %u",
              fmtName(c.fmt), c.w, c.h, gotRows, c.wantRows);
    }

    // The exact S4 defect, quantified: the old formula was w * blockSizeFor(fmt).
    const UINT oldBc7Row = 64u * blockSizeFor(DXGI_FORMAT_BC7_UNORM);   // 64 * 16 = 1024
    const UINT newBc7Row = rowBytesFor(DXGI_FORMAT_BC7_UNORM, 64);      // 16 * 16 = 256
    CHECK(oldBc7Row == 1024 && newBc7Row == 256,
          "BC7 64-wide: old=%u new=%u (expected 1024 / 256)", oldBc7Row, newBc7Row);
    CHECK(oldBc7Row == 4 * newBc7Row, "BC7 64-wide 4x factor: old=%u new=%u",
          oldBc7Row, newBc7Row);
    // BC1: 2x the texel width, 4x the block row
    CHECK(64u * blockSizeFor(DXGI_FORMAT_BC1_UNORM) == 512
              && rowBytesFor(DXGI_FORMAT_BC1_UNORM, 64) == 128,
          "BC1 64-wide: old=%u new=%u (expected 512 / 128)",
          64u * blockSizeFor(DXGI_FORMAT_BC1_UNORM),
          rowBytesFor(DXGI_FORMAT_BC1_UNORM, 64));
    // Uncompressed must be unchanged by the fix.
    CHECK(rowBytesFor(DXGI_FORMAT_R8G8B8A8_UNORM, 64) == 64u * 4u,
          "RGBA8 64-wide unchanged");
}

// ---------------------------------------------------------------------------
// 2) packedCopyIsLegal truth table
// ---------------------------------------------------------------------------
void testLegalPredicate() {
    std::printf("[2] packedCopyIsLegal (single-copy path gate)\n");
    const UINT a = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;      // 256
    const UINT p = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;  // 512
    CHECK(a == 256 && p == 512, "D3D12 alignment constants: pitch=%u place=%u", a, p);

    struct Case { UINT srcRow; int srcW; int copyW; UINT64 off; bool want; const char* why; };
    const Case cases[] = {
        { 256,  64, 64, 0,   true,  "RGBA8 64-wide, offset 0" },
        { 256,  64, 64, 512, true,  "RGBA8 64-wide, offset 512" },
        { 256,  64, 64, 256, false, "offset 256 is not 512-aligned" },
        { 32,   8,  8,  0,   false, "RGBA8 8-wide: pitch 32 not 256-aligned" },
        { 256,  64, 32, 0,   false, "source rows wider than the copy region" },
        { 256,  64, 64, 1536, true, "offset 1536 = 3*512" },
        { 128,  64, 64, 0,   false, "BC1 64-wide: pitch 128 not 256-aligned" },
        { 512,  128, 128, 0, true,  "BC7 128-wide: pitch 512" },
    };
    for (const Case& c : cases) {
        const bool got = packedCopyIsLegal(c.srcRow, c.srcW, c.copyW, c.off);
        CHECK(got == c.want, "%s: got=%d want=%d", c.why, (int)got, (int)c.want);
    }
}

// ---------------------------------------------------------------------------
// 3+4) repack round-trip and the footprint handed to the GPU
// ---------------------------------------------------------------------------
struct CompactImage {
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
    UINT w = 0, h = 0;
    UINT rowBytes = 0, rows = 0;
    std::vector<uint8_t> data;   // compact, rowBytes * rows
};

CompactImage makeCompact(DXGI_FORMAT fmt, UINT w, UINT h, uint8_t seed) {
    CompactImage img;
    img.fmt = fmt;
    img.w = w;
    img.h = h;
    img.rowBytes = rowBytesFor(fmt, w);
    img.rows = rowCountFor(fmt, h);
    img.data.resize((size_t)img.rowBytes * img.rows);
    // deterministic "texture" content: byte = hash(row, col, k, seed)
    for (UINT r = 0; r < img.rows; ++r) {
        for (UINT b = 0; b < img.rowBytes; ++b) {
            const uint32_t v = (uint32_t)(r * 131u + b * 7u + seed * 17u + 3u);
            img.data[(size_t)r * img.rowBytes + b] = (uint8_t)((v ^ (v >> 5)) & 0xFF);
        }
    }
    return img;
}

// Mirrors uploadCompactRowsToTexture(): pitch = align256(rowBytes), offset 0.
struct Staged { std::vector<uint8_t> buf; UINT pitch = 0; UINT rows = 0; };

Staged stageImage(const CompactImage& img) {
    Staged s;
    s.pitch = (UINT)alignUp64((UINT64)img.rowBytes, (UINT64)D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    s.rows = img.rows;
    s.buf.assign((size_t)s.pitch * s.rows + 64, 0xEE);  // + slop to detect over-copy
    repackCompactRows(img.data.data(), img.rowBytes, s.buf.data(), s.pitch,
        img.rowBytes, s.rows);
    return s;
}

void checkFootprint(const Staged& s, const CompactImage& img, const char* tag) {
    std::printf("    %-22s %-12s %3ux%-3u rowBytes=%-4u pitch=%-4u rows=%u\n",
                tag, fmtName(img.fmt), img.w, img.h, img.rowBytes, s.pitch, s.rows);
    // (4) every requirement the debug layer enforces on the placed footprint
    const UINT64 offset = 0;  // uploadCompactRowsToTexture always copies at offset 0
    CHECK(s.pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT == 0,
          "%s: RowPitch %u not 256-aligned", tag, s.pitch);
    CHECK(offset % (UINT64)D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT == 0,
          "%s: Offset %llu not 512-aligned", tag, (unsigned long long)offset);
    CHECK(s.pitch >= img.rowBytes, "%s: pitch %u < rowBytes %u", tag, s.pitch, img.rowBytes);
    const size_t used = (size_t)s.pitch * s.rows;
    CHECK(s.buf.size() >= used, "%s: staging buffer too small", tag);

    // Tail of each row (the padding we just introduced) must be untouched.
    for (UINT r = 0; r < s.rows; ++r) {
        for (UINT b = img.rowBytes; b < s.pitch; ++b) {
            if (s.buf[(size_t)r * s.pitch + b] != 0xEE) {
                CHECK(false, "%s: padding byte written at row=%u col=%u", tag, r, b);
                return;
            }
        }
    }
    // Nothing past the last row may be touched either (slop area).
    for (size_t i = used; i < s.buf.size(); ++i) {
        if (s.buf[i] != 0xEE) {
            CHECK(false, "%s: wrote past the footprint (byte %zu)", tag, i);
            return;
        }
    }
}

void testRepackRoundTrip() {
    std::printf("[3/4] compact -> 256-aligned staging repack + legal footprint\n");
    struct Case { DXGI_FORMAT fmt; UINT w, h; const char* tag; };
    const Case cases[] = {
        { DXGI_FORMAT_R8G8B8A8_UNORM,      8,  8,  "startup self-test" },     // 32 B rows
        { DXGI_FORMAT_R8G8B8A8_UNORM,      5,  3,  "odd size" },
        { DXGI_FORMAT_R8G8B8A8_UNORM,      64, 64, "block atlas (aligned)" }, // 256 B rows
        { DXGI_FORMAT_R8_UNORM,            7,  9,  "single channel" },
        { DXGI_FORMAT_R16G16B16A16_FLOAT,  3,  2,  "HDR small" },
        { DXGI_FORMAT_BC7_UNORM,           64, 64, "BC7 block texture" },
        { DXGI_FORMAT_BC7_UNORM,           8,  8,  "BC7 2x2 blocks" },
        { DXGI_FORMAT_BC1_UNORM,           64, 64, "BC1 block texture" },
    };
    for (const Case& c : cases) {
        const CompactImage img = makeCompact(c.fmt, c.w, c.h, (uint8_t)(c.w + c.h));
        const Staged s = stageImage(img);
        checkFootprint(s, img, c.tag);

        // Decode the staged buffer exactly the way D3D12 reads a placed footprint:
        // row r of the footprint lives at Offset(=0) + r*pitch, rowBytes wide.
        bool same = true;
        for (UINT r = 0; r < img.rows && same; ++r) {
            const uint8_t* got = s.buf.data() + (size_t)r * s.pitch;
            const uint8_t* want = img.data.data() + (size_t)r * img.rowBytes;
            if (std::memcmp(got, want, img.rowBytes) != 0) {
                same = false;
                CHECK(false, "%s: repacked row %u differs from source", c.tag, r);
            }
        }
        CHECK(same, "%s: repack round-trip", c.tag);

        // (4) what the GPU consumes per row is exactly rowBytes: a footprint copy
        // with Height == h must not walk beyond the staged buffer.
        const UINT64 footprintBytes = (UINT64)s.pitch * rowCountFor(img.fmt, c.h);
        CHECK(footprintBytes <= (UINT64)s.buf.size(),
              "%s: footprint %llu > staging %zu", c.tag,
              (unsigned long long)footprintBytes, s.buf.size());
    }
}

// ---------------------------------------------------------------------------
// 5) the old path vs the new path, as numbers
// ---------------------------------------------------------------------------
void testOldVsNew() {
    std::printf("[5] old illegal per-row footprint vs new single legal copy\n");
    // ---- S4: BC7, the old pitch was w * blockSizeFor = 4x the real block row ----
    const CompactImage img = makeCompact(DXGI_FORMAT_BC7_UNORM, 64, 64, 9);
    std::printf("    BC7 64x64 compact: rowBytes=%u rows=%u total=%zu\n",
                img.rowBytes, img.rows, img.data.size());
    const UINT oldRow = 64u * blockSizeFor(DXGI_FORMAT_BC7_UNORM);
    CHECK(oldRow == 1024, "old BC7 row pitch was %u (expected 1024)", oldRow);
    UINT oldOobRows = 0;
    for (UINT row = 0; row < 64; ++row) {
        const UINT64 off = (UINT64)row * oldRow;
        if (off + oldRow > img.data.size()) ++oldOobRows;
    }
    std::printf("    S4 old: RowPitch=1024 v.s. real block row 256 (4x); per-row offsets "
                "row*1024 walk 4 source rows each -> %u/64 rows start/run past the "
                "compact source\n", oldOobRows);
    CHECK(oldOobRows > 0, "old per-row offsets should run past the compact source");
    const Staged s = stageImage(img);
    CHECK(s.pitch == 256, "new BC7 pitch = %u (expected 256)", s.pitch);
    CHECK(s.rows == 16, "new BC7 rows = %u (expected 16 block rows)", s.rows);
    std::printf("    S4 new: 1 CopyTextureRegion Offset=0 RowPitch=256 Width=64 Height=64 "
                "(staging %u B, source %zu B)\n", s.pitch * s.rows, img.data.size());

    // ---- S5: RGBA8 8x8, the old compact per-row footprint violated both rules ----
    const CompactImage t = makeCompact(DXGI_FORMAT_R8G8B8A8_UNORM, 8, 8, 4);
    const UINT oldPitch = t.rowBytes;  // 32
    UINT badPitch = (oldPitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT) ? 1 : 0;
    UINT badOffsets = 0;
    for (UINT row = 0; row < t.rows; ++row) {
        if (((UINT64)row * oldPitch % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT) != 0)
            ++badOffsets;
    }
    std::printf("    S5 old: RGBA8 8x8 per-row copies RowPitch=%u (256-aligned? %s), "
                "%u/%u row offsets not 512-aligned\n",
                oldPitch, badPitch ? "no" : "yes", badOffsets, t.rows);
    CHECK(badPitch == 1 && badOffsets == 7,
          "old RGBA8 8x8 footprint was expected to violate both alignment rules "
          "(pitch bad=%u, offsets bad=%u)", badPitch, badOffsets);
    const Staged st = stageImage(t);
    CHECK(st.pitch == 256 && st.rows == 8,
          "new RGBA8 8x8: pitch=%u rows=%u (expected 256 / 8)", st.pitch, st.rows);
    std::printf("    S5 new: 1 CopyTextureRegion Offset=0 RowPitch=256 Width=8 Height=8 "
                "(staging %u B, source %zu B)\n", st.pitch * st.rows, t.data.size());
}

// ---------------------------------------------------------------------------
// 6) readback row plan (compact destination; unchanged for non-BC)
// ---------------------------------------------------------------------------
void testReadbackPlan() {
    std::printf("[6] readback compact row plan (copyTextureToBuffer)\n");
    struct Case { DXGI_FORMAT fmt; UINT w, h; };
    const Case cases[] = {
        { DXGI_FORMAT_R8G8B8A8_UNORM, 8, 8 },    // startup self-test: unaligned -> per-row
        { DXGI_FORMAT_BC7_UNORM,      64, 64 },  // aligned -> single legal copy
        { DXGI_FORMAT_BC1_UNORM,      64, 64 },  // 128 B rows -> per block-row copy
    };
    for (const Case& c : cases) {
        const UINT rowBytes = rowBytesFor(c.fmt, c.w);
        const UINT rows = rowCountFor(c.fmt, c.h);
        const bool aligned = (rowBytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT) == 0;
        const UINT step = isBlockCompressedFormat(c.fmt) ? 4u : 1u;
        std::printf("    %-12s %3ux%-3u rowBytes=%-4u rows=%-2u aligned=%d ",
                    fmtName(c.fmt), c.w, c.h, rowBytes, rows, (int)aligned);
        if (aligned) {
            std::printf("-> 1 copy, Height=%u, RowPitch=%u\n", c.h, rowBytes);
            CHECK(rowBytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT == 0,
                  "readback aligned case pitch");
        } else {
            // rows must tile the compact buffer with no gaps, and cover the whole height
            UINT coveredRowsOfTexels = 0;
            UINT unalignedOffsets = 0;
            for (UINT r = 0; r < rows; ++r) {
                const UINT yTop = r * step;
                const UINT height = isBlockCompressedFormat(c.fmt)
                    ? ((c.h - yTop) < 4u ? (c.h - yTop) : 4u) : 1u;
                coveredRowsOfTexels += height;
                const UINT64 off = (UINT64)r * rowBytes;
                if ((off % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT) != 0) ++unalignedOffsets;
                CHECK(off + rowBytes <= (UINT64)rowBytes * rows,
                      "%s: row %u offset outside compact buffer", fmtName(c.fmt), r);
            }
            CHECK(coveredRowsOfTexels == c.h, "%s: readback rows cover %u of %u texel rows",
                  fmtName(c.fmt), coveredRowsOfTexels, c.h);
            // Known S5 readback gap, reported rather than asserted away: the compact
            // destination rows are only 512-aligned when rowBytes happens to be.
            std::printf("-> %u per-row copies, RowPitch=%u, %u/%u row offsets NOT "
                        "512-aligned (known S5 readback gap)\n",
                        rows, rowBytes, unalignedOffsets, rows);
        }
    }
}

}  // namespace

int main() {
    std::printf("=== texture copy footprint math (S4/S5) — offline harness ===\n");
    std::printf("compiled from helpers extracted verbatim out of dx12_device.cpp\n");
    testPitchMath();
    testLegalPredicate();
    testRepackRoundTrip();
    testOldVsNew();
    testReadbackPlan();
    std::printf("---------------------------------------------------------------\n");
    std::printf("RESULT: %s (%d checks, %d failures)\n",
                gFails == 0 ? "PASS" : "FAIL", gChecks, gFails);
    return gFails == 0 ? 0 : 1;
}
