# Texture-copy footprint math (`redstone-gpu::footprint`)

Status: W1 pure leaf, implemented 2026-12-13 on branch `redstone-render`. Ported from the frozen C++
oracle (tag `cpp-reference-2026-12-13`) with no D3D12, FFX, Minecraft or GPU work. Code:
`renderer/crates/gpu/src/footprint.rs`; crate docs: `renderer/crates/gpu/src/lib.rs`. Porting
context: `PORTING-MANIFEST-core.md` unit **C4** (`redstone-gpu::footprint`) and §7 step 1.

The module is `#![forbid(unsafe_code)]`, dependency-free, allocation-free math plus two plan types.
Its job is to make the S4/S5 footprint bug class **unrepresentable**: a BC row pitch cannot be
`width * block_size`, and a placed footprint cannot be built with an unaligned `RowPitch`/`Offset`.

## 0. Summary

| Rust item | Oracle | Lines | Invariant |
|---|---|---|---|
| `DxgiFormat::try_from_dxgi` | `blockSizeFor` + `isBlockCompressedFormat` | `dx12_device.cpp:2122-2232` | no silent `default: 4`; unknown/mis-sized formats are typed errors |
| `block_size_for` | `blockSizeFor` | `:2119-2202` | bytes per texel, or per 4x4 block for BC |
| `is_block_compressed` | `isBlockCompressedFormat` | `:2204-2232` | BC1..BC7 only |
| `row_bytes_for` | `rowBytesFor` | `:2234-2245` | `w*bpp` or `ceil(w/4)*blockBytes`; `u32` overflow is an error |
| `row_count_for` | `rowCountFor` | `:2247-2253` | `h` or `ceil(h/4)`; `div_ceil`, never the `(h+3)/4` wrap |
| `align_up_64` | `alignUp64` | `:2255-2258` | power-of-two alignment enforced; overflow is an error |
| `packed_copy_is_legal` | `packedCopyIsLegal` | `:2260-2267` | `RowPitch%256==0 && srcW==copyW && Offset%512==0` |
| `UploadPlan` / `RepackPlan` / `RepackPlan::repack_into` | `copyBufferToTexture` / `uploadCompactRowsToTexture` / `repackCompactRows` | `:3378-3459` / `:3248-3376` / `:2269-2278` | one legal copy, or CPU repack + one legal copy |
| `ReadbackPlan` / `PerRowReadback` | `copyTextureToBuffer` | `:3461-3553` | single copy vs per-row compact; the S5 residual is exposed, not hidden |

Acceptance: `cargo test -p redstone-gpu` → **53 passed** (34 existing `contracts` + 19 new
`footprint::tests`), `cargo clippy -p redstone-gpu --all-targets -- -D warnings` clean,
`cargo check --workspace` clean. The oracle harness this replicates is
`native/tests/tex_copy_math_test.cpp` (122 checks, `PASS`) over the verbatim extraction
`native/tests/out/tex_copy_math_extracted.h`.

## 1. The placement rules this module encodes

D3D12 `CopyTextureRegion` with a **placed footprint** (a buffer as the source or destination of a
texture copy) has four hard requirements (`d3d12.h:1381-1383`):

1. `PlacedFootprint::Offset` is a multiple of `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` = **512**.
2. `Footprint::RowPitch` is a multiple of `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` = **256**.
3. `Footprint::Width`/`Height` are in **texels**, even for a block-compressed format.
4. `RowPitch` is the byte length of one row of the compact layout. For BC1..BC7 that is one row of
   **4x4 blocks**: `ceil(width / 4) * block_bytes` — 256 B for a 64-texel-wide BC7 texture, not the
   1024 B the old `width * blockSizeFor` formula produced.

Two derived quantities follow and are easy to get wrong in opposite directions:

| Format | `row_bytes_for(fmt, w)` | `row_count_for(fmt, h)` | Staged pitch |
|---|---|---|---|
| RGBA8 8x8 | 32 | 8 (texel rows) | 256 |
| RGBA8 64x64 | 256 | 64 | 256 |
| R8 7x9 | 7 | 9 | 256 |
| RGBA16F 3x2 | 24 | 2 | 256 |
| BC7 64x64 | 256 | **16** (block rows) | 256 |
| BC7 8x8 | 32 | **2** | 256 |
| BC1 64x64 | 128 | **16** | 256 |

The compact image is `row_bytes * rows` bytes. The staged image is `align256(row_bytes) * rows`
bytes, and the **footprint Height stays in texels** (`h`), not block rows
(`dx12_device.cpp:2247-2248`).

## 2. Format map

`blockSizeFor` (`dx12_device.cpp:2119-2202`) returns bytes per texel for uncompressed formats and
bytes per **4x4 block** for BC1..BC7; `isBlockCompressedFormat` (`:2204-2232`) is the parallel
switch. The Rust port keeps the unit sizes and the compression flag in **one validated row** per
format (`DxgiFormat` stores both), so the two can never disagree.

Ported set — exactly the oracle's explicit `switch` cases whose unit size is correct
(`native/tests/out/tex_copy_math_extracted.h:8-117`), 74 formats:

| Bytes/unit | Formats (DXGI numeric values verified against Windows SDK 10.0.26100.0 `shared/dxgiformat.h`) |
|---|---|
| 16 | `R32G32B32A32_{TYPELESS,FLOAT,UINT,SINT}` (1-4) |
| 12 | `R32G32B32_{TYPELESS,FLOAT,UINT,SINT}` (5-8) |
| 8 | `R16G16B16A16_{TYPELESS,FLOAT,UNORM,UINT,SNORM,SINT}` (9-14), `R32G32_{TYPELESS,FLOAT,UINT,SINT}` (15-18) |
| 4 | `R8G8B8A8_{TYPELESS,UNORM,UNORM_SRGB,UINT,SNORM,SINT}` (27-32), `R16G16_{TYPELESS,FLOAT,UNORM,UINT,SNORM,SINT}` (33-38), `R10G10B10A2_UNORM` (24), `R11G11B10_FLOAT` (26), `R32_{FLOAT,UINT,SINT}` (41-43), `D24_UNORM_S8_UINT` (45), `B8G8R8A8_UNORM` (87), `B8G8R8A8_UNORM_SRGB` (91) |
| 2 | `R8G8_{TYPELESS,UNORM,UINT,SNORM,SINT}` (48-52), `R16_{FLOAT,UNORM,UINT,SNORM,SINT}` (54, 56-59) |
| 1 | `R8_{UNORM,UINT,SNORM,SINT}` (61-64), `A8_UNORM` (65) |
| 8 **per 4x4 block** | `BC1_{TYPELESS,UNORM,UNORM_SRGB}` (70-72), `BC4_{TYPELESS,UNORM,SNORM}` (79-81) |
| 16 **per 4x4 block** | `BC2_*` (73-75), `BC3_*` (76-78), `BC5_*` (82-84), `BC6H_*` (94-96), `BC7_*` (97-99) |

`DxgiFormat` exposes named constants for the formats the renderer actually uses
(`R8G8B8A8_UNORM`, `B8G8R8A8_UNORM`, `R8_UNORM`, `R16G16B16A16_FLOAT`, `R32_FLOAT`,
`R10G10B10A2_UNORM`, `D24_UNORM_S8_UINT`, `BC1_UNORM`, `BC4_UNORM`, `BC5_UNORM`, `BC6H_UF16`,
`BC7_UNORM`, …); every other ported format is reachable through `try_from_dxgi`.

### Not ported from the oracle format map

| Format(s) | Oracle answer | Correct | Why rejected |
|---|---|---|---|
| `D32_FLOAT` (40) | 8 B (`:2142`) | 4 B | the switch groups it with the 8-byte formats; a depth upload would be 2x over-sized |
| `D32_FLOAT_S8X24_UINT` (20) | 4 B (`:2146`) | 8 B | grouped with the 4-byte formats; 2x under-sized |
| `R16_TYPELESS` (53) | 4 B (`default: 4`, `:2200`) | 2 B | silent wrong answer |
| `R8_TYPELESS` (60) | 4 B (`default: 4`) | 1 B | silent wrong answer, 4x |
| `D16_UNORM` (55) | 4 B (`default: 4`) | 2 B | silent wrong answer |
| `B5G6R5_UNORM` (85), `B5G5R5A1_UNORM` (86), `B4G4R4A4_UNORM` (115) | 4 B (`default: 4`) | 2 B | silent wrong answer |
| `R1_UNORM` (66) | 4 B (`default: 4`) | 1 B | silent wrong answer |
| `R32G8X24_TYPELESS` (19), `R32_FLOAT_X8X24_TYPELESS` (21), `X32_TYPELESS_G8X24_UINT` (22) | 4 B (`default: 4`) | 8 B | silent wrong answer |
| `B8G8R8A8_TYPELESS` (90), `B8G8R8X8_TYPELESS` (92), `B8G8R8X8_UNORM` (88), `B8G8R8X8_UNORM_SRGB` (93), `R10G10B10A2_TYPELESS` (23), `R32_TYPELESS` (39), `R9G9B9E5_SHAREDEXP` (67) | 4 B (`default: 4`) | 4 B (coincidentally) | no `switch` case to port; they are rejected for auditability. Add a row + test when a real caller needs one |
| unknown / YUV / sampler-feedback / `DXGI_FORMAT_UNKNOWN` | 4 B (`default: 4`) | — | rejected |

The only producer of texture formats in the renderer is `toDxgiFormat`
(`dx12_device.cpp:1514-1574`, Java `GpuFormat.ordinal()` → DXGI). It never emits a BC or TYPELESS
format today, so the practical effect of the rejection list is four formats: `D32_FLOAT`,
`D32_FLOAT_S8X24_UINT`, `D16_UNORM` and `UNKNOWN` (from `S8_UINT`). A depth-texture upload/readback
now fails with `UnsupportedFormat` instead of computing a footprint 2x too large or too small. That
is a deliberate, reported difference: preserving the oracle's value would ship a known-wrong number.

## 3. Functions

```rust
pub fn block_size_for(format: DxgiFormat) -> u32;
pub fn is_block_compressed(format: DxgiFormat) -> bool;
pub fn row_bytes_for(format: DxgiFormat, texel_width: u32) -> Result<u32, FootprintError>;
pub fn row_count_for(format: DxgiFormat, texel_height: u32) -> u32;
pub fn align_up_64(value: u64, alignment: u64) -> Result<u64, FootprintError>;
pub fn packed_copy_is_legal(
    src_row_bytes: u32, src_width: u32, copy_width: u32, src_offset: u64,
) -> bool;
```

* **`block_size_for`** — 16/12/8/4/2/1 for uncompressed; 8 or 16 for BC. Same values as
  `blockSizeFor`; also exposed as `DxgiFormat::block_size`.
* **`row_bytes_for`** — oracle early-outs on width 0 → `0`; then
  `texel_width.checked_mul(unit)` or `texel_width.div_ceil(4).checked_mul(unit)`. The oracle's
  `UINT` multiply wrapped; Rust returns `RowBytesOverflow { format, texel_width, bytes_per_unit }`.
* **`row_count_for`** — 0 → 0, then `height` or `height.div_ceil(4)`. No error is possible: the
  largest result is `u32::MAX / 4`, and `div_ceil` replaces the oracle's `(h + 3) / 4`, which wraps
  for `h > u32::MAX - 3`.
* **`align_up_64`** — `alignment` must be a non-zero power of two (`InvalidAlignment`), and
  `value + alignment - 1` is checked (`AlignmentOverflow`). The oracle's
  `(v + align - 1) & ~(align - 1)` documented the precondition and then assumed it.
* **`packed_copy_is_legal`** — the exact three-way predicate from `:2263-2267`; `int` widths became
  `u32`, so a negative width cannot be smuggled in. False means "repack", not "error".

## 4. Copy plans

### 4.1 Buffer → texture: `UploadPlan::plan(BufferToTextureRequest)`

Mirrors `copyBufferToTexture`'s decision order (`dx12_device.cpp:3386-3415`):

1. the copy region and the declared source dimensions are non-zero
   (`ZeroTextureSize` / `ZeroSourceSize`; the oracle rejected `w<=0||h<=0||srcW<=0||srcH<=0`);
2. `row_bytes = rowBytesFor(copy_width)`, `source_row_pitch = rowBytesFor(source_width)`;
3. the compact source range `(rows-1) * source_row_pitch + row_bytes` from `source_offset` must fit
   `source_size` (`CopyRangeOutOfBounds`, `CopyRangeOverflow`);
4. `packed_copy_is_legal(source_row_pitch, source_width, copy_width, source_offset)` chooses:
   * **`SingleCopy(footprint)`** — one `CopyTextureRegion` straight from the source buffer:
     `Offset = source_offset`, `RowPitch = source_row_pitch`, `Width = copy_width`,
     `Height = copy_height` (`:3433-3447`);
   * **`Repack(RepackPlan)`** — the compact source is not a legal footprint
     (`RowPitch % 256 != 0`, width mismatch, or `Offset % 512 != 0`). The plan is
     `uploadCompactRowsToTexture` (`:3248-3376`):
     `dest_row_pitch = align256(row_bytes)`, `rows = rowCountFor(copy_height)`,
     `staging_bytes = dest_row_pitch * rows`, and every row moves from
     `source_offset + row*source_row_pitch` to `staging_offset + row*dest_row_pitch`, copying
     `row_bytes` bytes. The GPU then sees **one** legal footprint
     (`Offset = staging_offset` forced 512-aligned, `RowPitch = dest_row_pitch`,
     `Width/Height` in texels). `repack_into(&source, &mut staging)` executes it with bounds checks;
     both slices are the **whole** mapped buffers (the oracle's P26 bug was forgetting to add the
     in-buffer offset after `Map`, `:3337-3341`).

`staging_offset` must be 512-aligned or the request is rejected (`MisalignedStagingOffset`). The
oracle's `reservePackedCopyScratch` (`:2305-2337`) bump-allocates 512-aligned from 1 MB UPLOAD
blocks, so the C++ could not express an illegal one; the Rust plan refuses it instead of trusting
the allocator.

`source_height` is validated non-zero and otherwise unused, exactly like the oracle. The plan does
not require `source_row_pitch >= row_bytes` (the oracle allowed a declared source narrower than the
copy region and would read across source rows); W2 should reject `source_width < copy_width` at the
JNI boundary as a caller bug.

### 4.2 Texture → buffer: `ReadbackPlan::plan(TextureToBufferRequest)`

Mirrors `copyTextureToBuffer` (`:3461-3553`):

1. width/height non-zero;
2. `row_bytes = rowBytesFor(width)`, `rows = rowCountFor(height)`;
3. the compact destination `row_bytes * rows` from `buffer_offset` must fit `buffer_size`;
4. **the branch condition is `row_bytes % 256 == 0` only** (`:3496`):
   * **`SingleCopy(footprint)`** — `Offset = buffer_offset`, `RowPitch = row_bytes`,
     `Width/Height` in texels;
   * **`PerRow(PerRowReadback)`** — one copy per row/block row with `RowPitch = row_bytes` and
     `Offset = buffer_offset + row*row_bytes`; `source_y = row * (4 if BC else 1)` and `height =
     min(4, remaining_texels)` for a block row (`:3531-3546`).

`copies()` yields every `CopyTextureRegion` as `ReadbackCopy { dest: PlacedFootprint, source_y }`;
`source_y` is relative to the caller's `srcY`. `copy_count()` is the number of calls.

**The S5 readback residual is preserved.** The per-row path emits `RowPitch`/`Offset` pairs that
violate rules 1 and 2, and the single-copy path does not check `buffer_offset % 512` at all (the
oracle only logs a one-time warning, `:3497-3506`). This is not a port defect: the Java side allocates
the readback buffer *compact* and reads it back with the compact pitch, so padding the destination
would change the data layout on both sides of the ABI. `ReadbackPlan::is_spec_legal()` is the honest
signal — `false` means "this copy is spec-invalid and the debug layer cannot see it"
(`docs/archive/DX12-DEBUG-LAYER-TRIAGE.md` §7). W2 must emit the oracle's one-time warning with the
plan's numbers; the real fix is a padded readback allocation contract
(`docs/DX12-SPEC-FIXES-S3-S5.md` §Fix 2, last row).

## 5. Historical incident (S4 / S5)

Source: `docs/DX12-NATIVE-AUDIT.md` §S4/S5, `docs/DX12-SPEC-FIXES-S3-S5.md` §Fix 2;
`AGENTS.md` §7 item 5. Both defects were found by code audit, not by the debug layer: the layer
does not validate a placed footprint whose `Height == 1` on most drivers, and before the fix no
in-engine path exercised BC textures (`toDxgiFormat` has no BC case), so S4 was dormant and S5 was
live but silent.

### S4 — BC pitch was `texel_width * blockSizeFor` (4x)

`blockSizeFor` returns **block** bytes for BC (16 for BC7), and the old call sites multiplied it by
the **texel** width. For BC7 64x64 that is a 1024 B row pitch against a real 256 B block row; for
BC1 64x64 it is 512 against 128. Effects: the "legal single copy" predicate was decided from a pitch
that did not describe the data, per-row offsets advanced 4 rows at a time (60 of 64 rows started or
ran past the 4096 B compact source), and the destination texture was laid out at a 4x stride.

The fix is `rowBytesFor` / `rowCountFor` (`:2234-2253`) plus the repack; in Rust it is
`row_bytes_for` / `row_count_for` and `RepackPlan`. The regression numbers are asserted in
`s4_bc_pitch_regression_numbers` and `s4_old_per_row_footprint_walks_past_the_compact_source`:
`old=1024, new=256, 4x` for BC7; `old=512, new=128, 4x` for BC1; BC7 64x64 compact geometry
`rowBytes=256, rows=16, total=4096`.

### S5 — compact upload/readback emitted illegal placed footprints

The old upload path issued one `CopyTextureRegion` per row with `RowPitch = rowBytes` and
`Offset = srcOffset + row*srcRowBytes`. For RGBA8 8x8 that is a 32 B pitch (not 256-aligned) and 7 of
8 offsets not 512-aligned. The comment in the C++ said as much: *"may not be 256-aligned; some
drivers allow it"* — a bet that pays off only because many drivers ignore `RowPitch` when
`Height == 1`.

The fix is the CPU repack into a 512-aligned scratch with `RowPitch = align256(rowBytes)` followed by
one legal copy (`uploadCompactRowsToTexture`, `:3248-3376`); the per-row upload loop was deleted, not
repaired. The readback per-row loop was **kept** with a one-time warning because its fix crosses into
the Java allocation contract — that is the residual §4.2 exposes. The staging scratch is released
with the command list (`releasePackedCopyScratch`, `:2341-2347`;
`endCommandList`, `:2740-2742`), never freed while the GPU is in flight.

## 6. W2 usage (barriers + copies)

`redstone-gpu::copy` should be written against the plans, not against raw arithmetic:

```rust
use redstone_gpu::footprint::{
    BufferToTextureRequest, DxgiFormat, ReadbackPlan, TextureToBufferRequest, UploadPlan,
};

let plan = UploadPlan::plan(BufferToTextureRequest { /* w/h/srcW/srcH/offset/size */ })?;
match plan {
    UploadPlan::SingleCopy(footprint) => {
        // transition src buffer -> COPY_SOURCE (no-op for UPLOAD heap), dst texture -> COPY_DEST
        // one CopyTextureRegion with `footprint`
    }
    UploadPlan::Repack(repack) => {
        // bump-allocate repack.staging_bytes() at a 512-aligned offset from the list scratch
        // Map the scratch, repack.repack_into(&source_whole_buffer, &mut scratch_whole_buffer)?, Unmap
        // one CopyTextureRegion with repack.footprint()
    }
}
// transition dst texture -> COMMON in both branches
```

Barrier rules the plan relies on, already encoded in the C4 contract (port in W2):

* **UPLOAD/READBACK heaps are never transitioned.** `heapAllowsTransition`
  (`dx12_device.cpp:2064-2066`) is DEFAULT-only; `transitionBufferTo` (`:2444-2473`) skips the
  others and counts the suppression (`suppressed_total`, S3 guard). An upload source is UPLOAD
  (`GENERIC_READ`), a readback destination is READBACK (`COPY_DEST`), and both are implicitly usable
  by every copy. Emitting a transition for them is an ERROR at `Close` when the debug layer is on.
* **DEFAULT-heap textures are explicitly returned to `COMMON`.** `copyBufferToTexture` transitions
  the destination to `COPY_DEST` and back to `COMMON` on success and on the error path
  (`:3417-3418`, `:3448-3457`); `copyTextureToBuffer` does the same for its `COPY_SOURCE`
  (`:3480`, `:3551`). Transitions are not promoted/decayed, so `endCommandList` returns every
  tracked resource to `COMMON` (`:2713-2739`) and the next list may assume `COMMON`.
* **The scratch is per command list.** Reserve from a 512-aligned bump allocator
  (`reservePackedCopyScratch`, `:2305-2337`), release at `endCommandList`
  (`releasePackedCopyScratch`, `:2341-2347`) through the fence-gated `destroyObject`; never delete
  while the copy may still be in flight.
* **`plan.is_spec_legal() == false` is a diagnostic, not a control-flow decision.** It must produce
  the one-time `copyTextureToBuffer compact per-row readback …` warning (`:3497-3506`), not a
  silent fallback. The W2 `copy` module must not invent a third footprint shape.

For the non-UPLOAD source fallback (`:3279-3308`) — DEFAULT-heap source, per-row copies with an
unaligned `RowPitch` — do **not** port it. It is the same S5 bet with no legal fix inside the copy
path; W2 should return an error that names the heap and suggest staging through an UPLOAD buffer.

## 7. Deliberate differences from the oracle

| # | Oracle behaviour | Rust | Why |
|---|---|---|---|
| 1 | `blockSizeFor` `default: 4` (`:2200`) | `UnsupportedFormat` | silent wrong unit size for narrow formats (see §2) |
| 2 | `D32_FLOAT` = 8 B, `D32_FLOAT_S8X24_UINT` = 4 B (`:2142`, `:2146`) | rejected | both sizes are wrong; nothing copies depth through this path today |
| 3 | `rowBytesFor` wraps `UINT` | `RowBytesOverflow` | D3D12 texture dims are <= 16384, so this only fires on hostile input — which must not wrap |
| 4 | `rowCountFor` `(h+3)/4` wraps at `h > u32::MAX-3` | `div_ceil` | exact for every `u32` |
| 5 | `alignUp64` assumes a power of two, wraps near `u64::MAX` | `InvalidAlignment`, `AlignmentOverflow` | the precondition was a comment, not a check |
| 6 | non-UPLOAD source: per-row unaligned footprints + one-time warning (`:3279-3308`) | not ported | S5 UB by construction; W2 should reject with a diagnostic |
| 7 | readback per-row path keeps unaligned `RowPitch`/`Offset` (`:3529-3548`) | preserved; `is_spec_legal() == false` | fixing it changes the Java readback layout; reported, not silently changed |
| 8 | `copyTextureToBuffer` single copy ignores `dstOffset % 512` (warns only, `:3496-3506`) | preserved; `is_spec_legal() == false` | same ABI reason; the branch is oracle-exact |

## 8. Tests and evidence

```powershell
cd renderer
cargo fmt --all
cargo test -p redstone-gpu
#   53 passed; 0 failed (34 contracts + 19 footprint); 0 doc-tests
cargo clippy -p redstone-gpu --all-targets -- -D warnings
#   Finished — no warnings
cd ..
cargo check --workspace --manifest-path renderer/Cargo.toml
#   Finished dev profile
```

Nineteen deterministic tests (no dev-dependencies, no proptest, no clock/randomness):

| Test | What it pins |
|---|---|
| `format_table_matches_the_oracle_switch` | all 74 `(dxgi, bytes, bc)` rows equal the extraction; every other DXGI value 0..=200 is rejected; no table entry is accepted twice |
| `oracle_missized_and_defaulted_formats_are_rejected` | `D32_FLOAT`/`D32_FLOAT_S8X24`/`R16_TYPELESS`/`R8_TYPELESS`/`D16_UNORM`/`R1_UNORM`/`B5G6R5`/`B8G8R8A8_TYPELESS`/`AYUV`/`UNKNOWN` |
| `format_constants_agree_with_the_validated_table` | the named constants' DXGI values and unit sizes |
| `row_bytes_and_row_count_match_the_oracle_harness` | harness [1] 14-case matrix (RGBA8 8x8/64x64/1x1/5x3, BGRA8 128x32, R8 7x9, RGBA16F 32x32, R32F 64x16, BC7 64x64/8x8/1x1/5x5, BC1 64x64/3x3) + zero early-outs |
| `s4_bc_pitch_regression_numbers` | 1024 vs 256 (4x), 512 vs 128 (4x), RGBA8 unchanged, BC7 64x64 = 256x16 = 4096 |
| `packed_copy_legality_truth_table` | harness [2] 8 cases, incl. `offset 256` illegal and `srcWidth != copyWidth` illegal |
| `align_up_64_rounds_and_rejects_bad_alignments` | 0/1/32/255/256/257/512/513, align 1, `u64::MAX`, non-power-of-two, zero, overflow |
| `compact_rows_repack_is_byte_exact_with_clean_padding` | harness [3/4] 8 shapes: every staged row equals the source row, row padding and the 64 B slop stay `0xEE`, pitch 256-aligned, offset 512-aligned, footprint fits |
| `s4_old_per_row_footprint_walks_past_the_compact_source` | harness [5]: old pitch 1024, 60/64 rows out of bounds, new single copy `RowPitch=256 Offset=0`, 4096 B |
| `s5_old_compact_upload_and_readback_violate_both_alignment_rules` | harness [5]: 32 B pitch, 7/8 offsets unaligned, new staged pitch 256 x 8 rows = 2048 B |
| `single_copy_is_chosen_only_for_the_three_legal_conditions` | RGBA8 64x64: offset 0/512 single, offset 256 repack, wider source rows repack |
| `repack_offsets_are_source_and_staging_buffer_offsets` | BC7 64x64 from a 68-wide source: source pitch 272, dest pitch 256, offset 1024/512, 16 rows of 256 B, per-row source/staging offsets |
| `upload_plan_rejects_zero_sizes_and_out_of_bounds_sources` | zero region/source, 255 B for 256 B needed, unaligned staging offset, `start+span` overflow |
| `repack_into_reports_bounds_instead_of_panicking` | short source slice (row 7), short staging slice (row 1) |
| `readback_plan_matrix_matches_the_oracle_harness` | harness [6]: RGBA8 8x8 per-row (32 B, 7/8 unaligned, covers 8 texel rows), BC7 64x64 single (256 B, legal), BC1 64x64 per-row (128 B, 12/16 unaligned, covers 64) |
| `readback_single_copy_with_a_misaligned_offset_is_flagged_not_rerouted` | BC7 64x64 at offset 256 stays `SingleCopy`, `is_spec_legal() == false` |
| `readback_bc_partial_block_rows_cover_the_texel_height` | BC7 5x5: two block rows, 4 + 1 texel rows, offsets 0/32, source_y 0/4 |
| `readback_plan_rejects_zero_sizes_and_short_destinations` | zero size, 255 B destination, `u64::MAX` offset |
| `hostile_sizes_are_errors_and_never_panic` | `u32::MAX` width overflow for RGBA8/BC7, 2^28 boundary accepted, `u32::MAX` height row count, hostile plan request |

Scope of evidence: unit-tier only. The oracle's in-engine proof is separate and remains the
load-bearing one: the `Dx12Backend.selfTestCommandLayer` 8x8 RGBA8 round-trip through the repack
passed on the RX 9070 XT (`docs/DX12-SPEC-FIXES-S3-S5.md` §3), and the debug layer is documented as
blind to the readback footprint (`docs/archive/DX12-DEBUG-LAYER-TRIAGE.md` §7). No client/GPU run was
performed for this leaf.

## 9. Extending

* **`blockSizeFor` has a second consumer in C++.** `elementBytes = max(1, blockSizeFor(srv.Format))`
  sizes texel/strided buffer SRVs (`dx12_device.cpp:5434`, `:5631`). That belongs to the W2
  `gpu::format` / descriptor work, not this leaf; use `DxgiFormat::block_size` there so both
  consumers share one table. The GpuFormat-ordinal → DXGI map (`toDxgiFormat`, `:1514-1574`) is also
  W2 `gpu::format`.
* **Add a format** only with a correct unit size and a row in
  `format_table_matches_the_oracle_switch`. If it is a new family, add it to the `match` range list
  in `format_table` and to this document's table.
* **Never add a `default` arm.** The absence of one is the contract; a missing format must surface as
  `UnsupportedFormat` at the copy site, where the label and the pass are known.
* **Do not "fix" the readback residual here.** It is a cross-ABI layout decision; changing this
  module alone would make the Rust build read the Java buffer with the wrong pitch. Track it against
  the padded readback allocation contract and flip `is_spec_legal` when both sides move.
* **A future `GetCopyableFootprints` path** (Audit S4's suggested "better" fix) would replace
  `row_bytes_for`/`row_count_for` with D3D12's own numbers and could delete the repack entirely. It
  needs a device, so it cannot live in this leaf; if W2 adopts it, keep this module's plans as the
  pure fallback and the test oracle.
