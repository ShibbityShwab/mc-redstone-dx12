# PORTING-MANIFEST — index and lead rulings

Status: W0 contract for the big-bang Rust rewrite (owner decision 2026-12-13). Oracle: the C++ tree
at tag `cpp-reference-2026-12-13`; **it was deleted from the working tree at the W7 cutover
(2026-12-14)**. Every `native/...` path in these manifests is provenance into that tag, not a live
file in HEAD; use `git worktree add ..\cpp-oracle cpp-reference-2026-12-13` to read it. Target:
`renderer/` (Rust), same 199-export JNI ABI. Cutover record: `../../docs/W7-CUTOVER-2026-12-14.md`.

## Read order

1. `renderer/docs/ABI.md` — generated 197-native / 199-export contract; `gen_abi.py --check` is the
   gate (names, JNI descriptors, implementation status, allowlist and doc freshness).
2. `renderer/docs/PORTING-MANIFEST-core.md` — device/state/heaps/PSO/barriers/copies/swapchain (W2).
3. `renderer/docs/PORTING-MANIFEST-support.md` — diagnostics, descriptor slots, JNI boundary, shaders,
   Java seams, present/blit/HUD log contracts (W0/W1/W3).
4. `renderer/docs/PORTING-MANIFEST-rt.md` — BLAS/TLAS/SBT/sun shadows/G-buffer/denoise/motion (W4).
5. `renderer/docs/PORTING-MANIFEST-ffx.md` — FSR4/FG/RR/NRC + capture extraction, DLSS/XeSS deletion (W5).
6. `renderer/docs/CONTRACTS.md` and `renderer/docs/VERTEX-DECODE.md` — already-implemented W1 leaves.

## Lead rulings (2026-12-13)

* **R1 — `dx12_surface.cpp` split.** L48–977 = core (`redstone-gpu::{swapchain,surface}`, W2);
  L978–1247 = FFX (`redstone-ffx::upscale::present`, W5); L1254–1768 = passes
  (`redstone-passes::{blit,hud_composite}`, W3). Support owns only shader literals and the
  `[dx12-fsr]`/`[dx12-hud]` string contracts. One patch owner at a time.
* **R2 — no descriptor-allocator port.** `dx12_descriptor_allocator.{h,cpp}` has zero call sites.
  Use the per-context heaps + `pushDescriptors` ring + `DescriptorSlot`/`DescriptorRange` contracts.
* **R3 — async subsystems (W0 ruling; P33 bundle half resolved 2026-12-14).** `AsyncFenceManager`/
  `MainCommandExecutor`/`BundleRecorder`/`PartitionedDescriptorAllocator` and the parallel-bundle
  path were ported in W6 and then **deleted as an idle product path** on 2026-12-14 (the only Java
  caller recorded no bundle). Their 42 exports are typed-failure stubs in the ABI; the deletion
  record is `docs/P33-BUNDLE-DELETE-2026-12-14.md`. `async_render.rs` (the 5 live async-render
  exports) remains wired from `Dx12CommandEncoderBackend`; the async-vs-sync number is contested
  (different DLLs), so retiring it needs a same-DLL A/B.
* **R4 — W1 has no JNI exports.** W1 is library code (math, diagnostics sink, shader embed, contract
  types, packed-vertex decode). The first exported behaviour lands in W2.
* **R5 — function-level work only with a fixed signature.** An agent may rewrite a function/module only
  when its signature and acceptance test are fixed by a manifest row; otherwise own the module.
* **R6 — the C++ oracle is read-only.** No edits to `native/` or `java-mod/` without an explicit task.

## Dispatch

Every W1+ task must name: manifest row(s), target crate/module, write scope, dependency wave, and the
acceptance test/gate. Verification order: `cargo test -p <crate>`, `cargo clippy -p <crate> -- -D warnings`,
`cargo check --workspace`, `scripts/build-renderer.ps1`, ABI export diff. GPU/client tiers are separate
and serialized through the factory.
