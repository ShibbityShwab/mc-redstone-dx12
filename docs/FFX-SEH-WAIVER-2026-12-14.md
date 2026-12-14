# FFX SEH boundary — W7 waiver record (2026-12-14)

**Decision requested: keep exactly one MSVC-compiled C++ translation unit as a Structured Exception
Handling boundary around two AMD FFX calls, and record the waiver.** Owner sign-off is at the end;
until it is signed this document is the evidence packet, not a product claim.

| Item | Value |
|---|---|
| File under review | `renderer/crates/ffx/shim/ffx_guard.cpp` (34 lines, 1,559 B) |
| Build wiring | `renderer/crates/ffx/build.rs` (`cc::Build::new().cpp(true).file(...)`) + `[build-dependencies] cc` in `renderer/crates/ffx/Cargo.toml` |
| Linked into | the shipped `dx12_mc.dll` (cdylib) and every `redstone-ffx` test binary |
| ABI surface | **none** — no `dllexport`, not a `Java_*` export; the DLL still exports 199 `Java_*` symbols |
| Called from | `renderer/crates/ffx/src/guarded.rs` only; raw `ffxDispatch`/`ffxCreateContext` pointers are `pub(crate)` (`loader.rs:522,817`) |
| Trigger review item | `docs/W7-REVIEW-2026-12-14.md` §3.5, §4.3 item 11 |
| Session scope | CPU-only: no client, no GPU lease, no in-world run was performed |

---

## 1. What the TU is (exact purpose and behavior)

Two functions, no state, no C++ objects:

```cpp
extern "C" uint32_t ffx_dispatch_guarded(ffx_dispatch_fn dispatch, void** context, const void* desc) {
    __try { return dispatch(context, desc); }
    __except (EXCEPTION_EXECUTE_HANDLER) { return 0xFFFFFFFFu; }
}
extern "C" uint32_t ffx_create_guarded(ffx_create_fn create, void** context, void* desc) {
    __try { return create(context, desc, nullptr); }
    __except (EXCEPTION_EXECUTE_HANDLER) { return 0xFFFFFFFFu; }
}
```

* The provider is called through a function pointer with the real SDK signature, so a normal
  `FFX_API_RETURN_*` code passes through unchanged.
* `EXCEPTION_EXECUTE_HANDLER` catches **any** exception code raised on the calling thread inside the
  call (access violation, illegal instruction, C++ exception, `RaiseException`). The dispatch handler
  is the reason the file exists: the AMD backend AVs inside D3D12Core on an invalid resource instead
  of returning an error. The frozen host reproduced that by feeding the game's `D32_FLOAT` depth to
  FSR 4 (`native/src/fsr4_upscale.cpp:826-841`) and kept the same guard on the denoiser and NRC
  dispatches (`fsr_ray_regeneration.cpp:1574-1600`, `nrc_gi.cpp:185-196`). The Rust port also rejects
  depth-aspect denoiser guides before the call (`FfxError::DepthGuide`), but that only covers the one
  reproduced input.
* `0xFFFFFFFF` is the sentinel for "the provider raised". `guarded.rs` maps it to
  `FfxError::DispatchCrashed` / `FfxError::ContextCreateCrashed`; every runtime latches the affected
  feature off for the process (`upscale.rs:662`, `rayregen.rs:1037`, `radiance_cache.rs:4183`,
  `framegen.rs:799`). The guard converts "client killed by an AMD fault" into "one Redstone feature
  is disabled and says why".
* The dispatch wrapper also runs the call under `std::panic::catch_unwind`. That catches a **Rust
  panic** in the wrapper; it cannot catch the provider's native exception.
* The function takes only pointers and locals. MSVC rejects `__try` in a function that needs C++
  object unwinding (`C2712`), so the signature is deliberately POD-only; the compile proves it is
  accepted.
* Create is guarded because the FG swapchain **wrap** provider was measured to return
  `FFX_API_RETURN_ERROR_RUNTIME_ERROR` and take the process down with `0xC0000005` on failure
  (`native/src/amd_fg.cpp:1526-1549`). The current Rust FG path deliberately does not use the wrap
  provider (`framegen.rs:14-17`), so this guard is defence in depth rather than a live path.

Coverage is deliberately narrow: **dispatch and context create only.** `ffxQuery`, `ffxConfigure`
and `ffxDestroyContext` are not guarded (they take plain descriptors and have no crash record; the
frozen host had none either).

---

## 2. Why Rust cannot provide this boundary as-is

* `std::panic::catch_unwind` catches Rust **panics** only. A Windows exception raised by foreign code
  is dispatched by the OS through the SEH tables (`.pdata`/`.xdata`) and the unhandled-exception
  filter; Rust installs no handler for it. With no `__try` frame, the process terminates.
* Rust has no syntax, attribute or stable API to register a `__C_specific_handler` on a Rust frame.
  MSVC emits that registration for `__try`; rustc does not and does not expose it.
* `extern "C-unwind"` governs **Rust** panics crossing an FFI boundary. It does not let Rust observe
  a foreign access violation.
* The fault happens *inside* the provider (and inside D3D12Core), not in Rust code that could be
  checked. Rust pre-validation can only remove *known* bad inputs; the port already does that for the
  one reproduced case (depth-aspect denoiser guides are rejected before the dispatch,
  `renderer/docs/FFX.md` §9.3, `FfxError::DepthGuide`). It cannot prove a future descriptor chain is
  fault-free.

So the property "an AMD fault disables FSR4 instead of killing Minecraft" requires **some** in-process
handler frame. The only question is which language owns that frame.

---

## 3. Alternatives evaluated

| # | Alternative | Feasible? | Why not chosen |
|---|---|---|---|
| A | **Rust VEH boundary.** `AddVectoredExceptionHandler` (first chance), a thread-local "guard armed" flag, then either rewrite `CONTEXT.Rip/Rsp` and return `EXCEPTION_CONTINUE_EXECUTION`, or `RtlUnwindEx` to a captured frame. | Technically yes | This is the real Rust-only option, and it is *not* equivalent. It re-implements the MSVC SEH transfer in hand-written x64 ABI code (nonvolatile GPR/XMM restoration, stack alignment, a resume label via `asm!`), the handler is process-global and sees exceptions on every thread (D3D12Core and the FG present thread included), and the non-unwinding variant skips the provider's frame unwind that `__try/__except` performs. It is a larger unsafe surface than the entire boundary it replaces, and a bug in it turns "lose a feature" into "corrupt the stack or hang". The provider failure path cannot be validated without a GPU lease, so the replacement would ship unmeasured where it matters — a regression in the only property the guard has. |
| B | **Guard thread.** Run the call on a dedicated/reused worker thread; a VEH kills that thread on a fault and the caller receives an error. | Partly | Isolates the Rust stack, but moves FFX calls off the recording thread, and the FG dispatch runs inside FFX's present callback where a synchronous hop to another thread risks a stall or deadlock. Adds a synchronisation hop per frame and still leaves the provider context dirty. More moving parts, same uncovered failure domain. |
| C | **Abort / process-isolated guard.** Rust-only fail-fast handler, or drive FFX from a helper process. | Abort: yes. Isolation: no. | A VEH that logs and aborts is a few dozen lines of Rust but removes the surviving-client property: the client still dies, just with a better message. A separate process cannot call into the live D3D12 device, FFX context or swapchain the renderer owns, so process isolation cannot perform the call at all. |
| D | **Delete the guard**, rely on Rust pre-validation. | Yes | Makes an unknown provider fault a lost client — exactly the frozen-host failure this boundary exists to prevent. Only acceptable if the owner accepts client crashes and says so in `docs/STATUS.md`. |
| E | **Rename the language**: keep `__try/__except` in a `.c` file compiled by `cl` in C mode. | Yes | Same compiler, same foreign TU, same MSVC requirement. Cosmetic; it makes the product statement "no C++" literally true by changing a file extension. Rejected as gaming the review. |
| F | **Remove only the create guard** and keep the dispatch guard. | Yes | Does not remove the TU, so it is irrelevant to this decision; the create guard is cheap and covers a measured provider crash-on-failure. |
| **G** | **Keep the TU and record the waiver** (this document). | Yes | Chosen. See §4. |

Re-open triggers are in §7. The evaluation is reversible: the guard is a static symbol, so deleting
the TU and the two `extern` declarations later is a self-contained change.

---

## 4. Why the waiver is the smallest safe option

1. **It is the only boundary whose catch path is exercised by a test.** The C++ guard uses the
   platform's own exception dispatcher (`guarded::tests` drives a real access violation through it).
   It is 34 lines, has no ABI surface, no state, no allocation and no C++ objects.
2. **It is already the smallest form in the tree.** The frozen host guarded three dispatch sites in
   three `.cpp` files; the Rust port has **one** TU and **one** wrapper.
3. **`cl.exe` is not a new toolchain class.** The Rust target is `x86_64-pc-windows-msvc`; that
   toolchain already requires the MSVC linker (`link.exe`) from the same Visual Studio C++ Build
   Tools component, and the `cc` crate locates `cl.exe` through the registry. Measured: a plain
   `cargo test -p redstone-ffx --lib` (no vcvars in the invoking shell) rebuilt the C++ TU and linked
   the test binary. The build does **not** need CMake, Ninja, NGX, the FSR SDK headers or a C++
   build lane.
4. **The no-C++ product rule is about the renderer, not about an FFI boundary.** `docs/PRODUCT.md`
   §7 ("FFX is the hard part") itself contemplates a small `extern "C"` shim TU for the FFX surface
   (the shim-TU sentence is at `PRODUCT.md:183` in this tree). The "no shim" sentence in §10.2 meant
   no dual-implementation/fallback renderer; it is corrected to say so precisely, so the tree no
   longer carries a false sentence next to this file.

---

## 5. Evidence (CPU-only; 2026-12-14)

### 5.1 The boundary catches a real access violation

New tests in `renderer/crates/ffx/src/guarded.rs` call the **real shim** with stand-in provider
functions. No GPU, no FFX DLL, no client:

```text
cargo test -p redstone-ffx --lib guarded::tests -- --test-threads=1
running 6 tests
test guarded::tests::a_caught_create_fault_is_a_typed_error_not_a_panic ... ok
test guarded::tests::a_caught_dispatch_fault_is_a_typed_error_not_a_panic ... ok
test guarded::tests::a_normal_dispatch_failure_keeps_its_code ... ok
test guarded::tests::the_boundary_converts_an_access_violation_into_the_sentinel ... ok
test guarded::tests::the_boundary_passes_a_normal_provider_code_through ... ok
test guarded::tests::the_create_boundary_returns_a_context ... ok
test result: ok. 6 passed; 0 failed; 0 ignored
```

What each proves:

* `the_boundary_converts_an_access_violation_into_the_sentinel` — a stand-in performs a volatile write
  through a null pointer (a native access violation, the same exception class the provider raises);
  the shim returns `0xFFFFFFFF` and the process survives.
* `the_boundary_passes_a_normal_provider_code_through` — a non-OK `FFX_API_RETURN_*` code is returned
  unchanged (the guard does not swallow ordinary failures).
* `a_caught_dispatch_fault_is_a_typed_error_not_a_panic` / `a_caught_create_fault_is_a_typed_error_not_a_panic` —
  the public wrappers map the sentinel to `FfxError::DispatchCrashed` / `ContextCreateCrashed`.
* `the_create_boundary_returns_a_context` — a successful create still yields the provider's context.
* `a_normal_dispatch_failure_keeps_its_code` — the code's text survives the mapping.

These tests exercise a **hardware** access violation on the guard path. They do not reproduce the
provider's own fault (that needs an invalid descriptor and a GPU lease); they prove the mechanism the
provider fault relies on.

### 5.2 No regression

```text
cargo test -p redstone-ffx --lib                                   -> 96 passed; 0 failed; 0 ignored
cargo clippy -p redstone-ffx --all-targets -- -D warnings          -> exit 0
cargo fmt -p redstone-ffx -- --check                               -> exit 0
scripts/build-renderer.ps1                                         -> cargo exit 0
  dx12_mc.dll: 3,126,272 bytes, sha256 c4f2095a97eb408b5779a9bc6b438d85118147f35a3be7807e701c5ea3929c9e
gen_abi.py --check                                                 -> OK java=197 exports=199 manifest=199
                                                                      orphans=2 unaccounted=0 cpp_sources=13
gen_abi.py --verify-dll renderer/out/dx12_mc.dll                   -> expected=199 actual=199 missing=0 extra=0
stub_audit.py --json                                               -> 199 exports, 182 implemented,
                                                                      17 intentional, 0 unaccounted
```

`extra=0` is the ABI evidence that the shim's two symbols are **not** exported by the DLL. The build
hash is from this CPU-only session and changes with any source edit.

### 5.3 It is still the only non-oracle C/C++ file

```text
git ls-files | rg '\.(c|cc|cpp|cxx|h|hpp|hxx)$' | rg -v '^native/'
renderer/crates/ffx/shim/ffx_guard.cpp
```

`native/` is the frozen oracle (not built, deleted at W7). No other C/C++ exists outside it.

---

## 6. Risk register (what the waiver accepts)

| # | Risk | Mitigation / status |
|---|---|---|
| R1 | A caught provider fault can leave D3D12Core or the FFX context internally inconsistent (a fault taken while the provider holds a lock cannot be repaired by any in-process handler). | The runtimes latch the feature off and never retry that input; this is the frozen host's long-standing semantic. **Residual:** `shutdown()` still calls `ffxDestroyContext` on a poisoned context (`upscale.rs:720-727`), and that call is unguarded. Follow-up option: skip destroy (leak) for a latched context, or put destroy behind the same guard — both require a GPU lease to validate. Not changed here. |
| R2 | Coverage is dispatch + create only; `ffxQuery`/`ffxConfigure`/`ffxDestroyContext` are unguarded. | Same coverage as the oracle; no crash record on those calls. Keep the rule: after a caught fault, the context is poison. |
| R3 | `__try/__except` cannot catch stack overflow (`0xC00000FD`), fail-fast (`0xC0000409`) or a fault on a thread the guard does not own (an FFX-spawned worker). | Inherent to any in-process SEH/VEH design; the VEH alternative (A) has the same exception set *plus* new failure modes. |
| R4 | `cl.exe` remains a build prerequisite. | Same MSVC Build Tools component as `link.exe`, which the Rust MSVC target already needs; `cc` resolves it via the registry, and `build-renderer.ps1` supplies vcvars. Reopen if the toolchain policy drops the C++ tools. |
| R5 | "No C++" statements become false if left unqualified. | `docs/PRODUCT.md` §7 and §10.2 now name this one TU and point here; `renderer/docs/FFX.md` §7 and `renderer/docs/PORTING-MANIFEST-ffx.md` §7/§14 carry the same pointer. `NOTICE` makes no C++-absence claim, so it needs no legal change (the TU is first-party code, not third-party SDK material). |
| R6 | A future agent reinstates a C++ renderer "because one TU is already here". | §7 tripwire: one file may match the C/C++ list outside `native/`; any second file is a review failure. |

---

## 7. Re-open criteria (the waiver is not permanent)

Replace the TU (and remove `cc`) when **any** of these becomes true:

1. A GPU-lease-validated Rust boundary exists that demonstrates: catches a provider-raised
   `0xC0000005` on the real FFX call, preserves the context/device enough to keep presenting, and
   passes the in-client no-regression block. Validation must include the failure path, not only the
   happy path.
2. The AMD provider stops AV-ing on invalid descriptors (a crash record-free run across the pinned
   SDK versions), making the boundary unnecessary; then delete the TU, the wrapper, and the
   `DispatchCrashed`/`ContextCreateCrashed` paths deliberately, with an owner note.
3. The build policy stops requiring MSVC C++ tools for another reason, which makes option A the only
   remaining in-process route.

Tripwire command for reviews:

```powershell
git ls-files | Select-String -Pattern '\.(c|cc|cpp|cxx|h|hpp|hxx)$' | Where-Object { $_ -notmatch '^native/' }
# expected: exactly renderer/crates/ffx/shim/ffx_guard.cpp
```

---

## 8. Owner sign-off

The product rule this waives is `docs/PRODUCT.md` §7/§10.2 ("no shim"). The waiver covers **one**
34-line exception-boundary TU with no ABI exports; it does not authorise any other C++, any C++
renderer path, any fallback implementation, or a C++ build lane.

```text
Owner decision (sign and date):
  [ ] KEEP the one-TU FFX SEH boundary (waiver granted)   date: ________  owner: ________________
  [ ] REPLACE it (reopen §7; no signature below means the W7 claim must carry the waiver wording)
```

Until signed, the accurate product statement is: *"the native renderer is Rust; one MSVC-compiled
C++ translation unit remains as the FFX exception boundary (waiver requested, evidence in this
file)."*

---

## 9. What changed in this session

| File | Change |
|---|---|
| `renderer/crates/ffx/src/guarded.rs` | CPU-only tests that call the real shim with a faulting provider stand-in (6 tests) and module text pointing at this waiver |
| `renderer/crates/ffx/build.rs`, `Cargo.toml` | comments only: name the waiver and the test proof |
| `docs/PRODUCT.md` | §7 and §10.2 now name the one TU instead of claiming "no shim" |
| `renderer/docs/FFX.md` | §7 records why the boundary is C++ and points at this waiver |
| `renderer/docs/PORTING-MANIFEST-ffx.md` | §7 row and §14 risk 1 point at the waiver and the CPU test |
| `docs/FFX-SEH-WAIVER-2026-12-14.md` | this document |

No client was launched, no GPU lease was taken, no save was touched, and `native/` was not modified.
