# NRC public contract (SDK 2.4.0)

This note replaces the former binary-analysis document. The implementation is based on
AMD's public FidelityFX SDK headers, the radiance-cache technique guide, and the MIT
sample shader — not on reverse engineering the signed runtime DLL.

## Public sources

- [FidelityFX SDK radiance-cache guide](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/main/Kits/FidelityFX/docs/techniques/radiance-cache.md)
- [FidelityFX NRC sample shader](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/main/Samples/RadianceCaches/FidelityFX_NRC/dx12/shaders/common/RadianceCache.hlsl)
- SDK 2.4.0 headers: `ffx_radiancecache.h`, `ffx_api.h`

## Contract used by the Rust port

| Item | Value |
|---|---|
| effect id | `0x00060000` |
| API version | `0x00009000` (`MAKE_VERSION(0,9,0)`) |
| input record | 44 bytes |
| output record | 12 bytes |
| counter record | 4 bytes |
| counters | two `uint` values |
| allocation rounding | 256 bytes |
| guard allocation | 64 KiB |

The same values are documented in `FFX.md` and encoded in
`renderer/crates/ffx/src/contract.rs`; the CPU tests pin them. The runtime still loads
the signed AMD DLL under its binary licence.

## Why the old document was removed

`docs/NRC-BINARY-ANALYSIS.md` recorded offsets/disassembly of
`amd_fidelityfx_radiancecache_dx12.dll`. AMD's binary licence includes a
no-reverse-engineering/decompilation/disassembly condition. The public SDK guide and
sample already define the contract we need, so the disassembly document was removed
from the current tree and is not used as an implementation source. Historical comments
in the frozen C++ oracle may still name it; those are provenance, not current guidance.
