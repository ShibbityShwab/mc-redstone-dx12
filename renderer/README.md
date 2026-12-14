# Redstone Renderer — native renderer (Rust)

This directory is the **native renderer and the only native tree**. The C++ renderer was frozen at
tag `cpp-reference-2026-12-13` and deleted from the working tree at W7; it is provenance only, not a
build input. Read `../docs/W7-CUTOVER-2026-12-14.md` for the cutover record, remaining references
and rollback plan.

**Provenance convention:** a `native/...` path anywhere under `renderer/` (source comments, doc
tables, test pins) names a file in that frozen tag, not in HEAD. Tests that actually compare against
those files skip unless `REDSTONE_CPP_ORACLE_ROOT` points at a tag worktree.

## Contract

* The Java mod loads a DLL named `dx12_mc.dll` and binds the JNI symbols of
  `com.xgdt.dx12.dx12.Dx12Native`. The Rust cdylib exports the same symbol set (ABI v1), so the Java
  adapter does not need to change to try the Rust build.
* The product target is **AMD RDNA4 + AMD FidelityFX SDK 2.4 "Redstone" only**. No NVIDIA/NGX/DLSS/
  DLSS-G/Reflex, no Intel XeSS, no non-RDNA fallback renderer.
* Every JNI export body is wrapped in `catch_unwind`: a Rust panic escaping an `extern "system"`
  function aborts the process (Rust 1.81+).
* `unsafe` is allowed in `redstone-native` (JNI boundary), the `ffx-sys` layer, and the D3D12
  device/adapter/fence modules where Win32/COM calls require it. Every such module is
  `#![deny(unsafe_code)]` with a small documented `#[allow(unsafe_code)]` surface and safety comments;
  all other crates prefer `#![forbid(unsafe_code)]`. `PORTING-MANIFEST.md` and the crate docs record
  the exceptions.
* D3D12 contracts that historically bit this project are types, not comments: stride/format contracts,
  SBT alignment, reversed-Z sky sentinels, descriptor-range builders and must-call rebind wrappers.

## Workspace map

| Crate | Responsibility | Wave |
|---|---|---|
| `redstone-abi` | JNI ABI inventory, boundary records, symbol contract | W0 |
| `redstone-diag` | file-sink logging, counters, validation/DRED reporting | W0/W1 |
| `redstone-shaders` | HLSL compile/embed (DXC), shader hash manifest | W0/W1 |
| `redstone-gpu` | device, queues, heaps, PSO cache, barriers, copies, swapchain | W2 |
| `redstone-passes` | raster, HUD, blit, LOD, shader-pack bridge | W3 |
| `redstone-rt` | BLAS/TLAS, SBT, sun shadows, G-buffer, hand denoise, motion | W4 |
| `redstone-ffx` | FSR4, Frame Generation, Ray Regeneration, Radiance Caching (+ `ffx-sys`) | W5 |
| `redstone-native` | the `dx12_mc.dll` cdylib; JNI exports; no rendering logic | W0+ |
| `dx12host` | offscreen GPU self-tests / shader harness | W0+ |

## Build

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ..\scripts\build-renderer.ps1
# output: renderer/out/dx12_mc.dll (+ target/release/redstone_native.pdb)

powershell.exe -NoProfile -ExecutionPolicy Bypass -File ..\scripts\test-renderer.ps1
# CPU-only cargo test --workspace; GPU probes are #[ignore]d in the source
```

The build script resolves the MSVC environment through `scripts/common.ps1` (same resolution order as
the C++ build), uses a repo-local TMP, and copies the cdylib to `dx12_mc.dll`.

## Third-party notices

The locked Cargo dependencies are covered by the generated bundle
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md); the same material is embedded in
`NOTICE` section 6 so release packaging ships it in the jar `META-INF/` and the release root.
The bundle and its `NOTICE` section are generated offline from the pinned inventory:

```powershell
python renderer/tools/gen-third-party-notices.py --check    # verify
python renderer/tools/gen-third-party-notices.py --write    # regenerate
```

See [`third-party/README.md`](third-party/README.md) for the refresh path after a
`Cargo.lock` change, and `docs/LICENSING-2026-12-14.md` for the workspace SPDX decision
(the manifest declares `MIT`; the reconciled expression is `MIT OR Apache-2.0`).

## Rules for agents

1. Work only inside the crate/module assigned by the porting manifest (`renderer/docs/PORTING-MANIFEST.md`).
2. Do not edit `../cpp-oracle/` (the tag worktree; `../native/` no longer exists), the Java mod, or
   another crate without an explicit task scope.
3. `cargo check -p <crate>` must pass before handing off; `cargo clippy -p <crate> -- -D warnings` for
   finished modules.
4. The C++ oracle is tag-only after W7: `git worktree add ..\cpp-oracle cpp-reference-2026-12-13`
   and point provenance tests at it with `REDSTONE_CPP_ORACLE_ROOT`. Do not restore it to `HEAD`.
5. No NVIDIA/Intel code paths, no new SDKs, no `todo!()` in shipped paths.
