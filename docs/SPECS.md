# SPECS — pinned, machine-readable references (read this before answering API questions from memory)

Agents waste time and ship wrong code when they cite a half-remembered API, an old Java spec, or a
docs page for a different Minecraft/Fabric/SDK version. This directory makes the **sources** part of
the repository:

| File | What it is |
|---|---|
| `docs/specs/sources.json` | Curated registry: canonical/human/machine sources, upstream pins + content hashes, local oracles, use-for / not-for notes, deprecation traps. |
| `docs/specs/anchors.json` | **Generated** index: section anchors for the Java specs, page lists for DirectX-Specs / Fabric docs, the learn D3D12 TOC. URLs + titles only — no spec text is vendored. |
| `scripts/specs.py` | `index` (online re-pin), `verify` (offline/online), `find`, `show`, `oracles`, `decl`. |
| Factory `static.spec_pins` | Deterministic unit-tier check that the registry still matches `java-mod/gradle.properties` and is internally valid. |

## Non-negotiable authority order

1. **Local machine-readable oracle** — what the compiler/link/runtime actually consumes:
   installed `d3d12.h` / `d3d12sdklayers.h`, `javap` on the exact jar the build compiles against,
   the Loom-remapped Minecraft client jar, the D3D12 debug layer.
2. **Pinned machine data** — Mojang version JSON (sha1-pinned), Fabric meta JSON, repo
   `gradle.properties` versions. These decide which Minecraft/Fabric/Java the repo targets.
3. **Canonical specs** — DirectX-Specs (pinned commit), Java SE 25 JLS/JVMS/JNI (se25 only).
4. **Human/community docs** — learn.microsoft.com, Fabric docs pages, Minecraft Wiki. These explain;
   they never define.

If two levels disagree, the higher level wins and the lower one is either stale or describing a
different version. Do not "average" them.

## Commands

```powershell
python scripts/specs.py find "enhanced barriers"        # offline: sources, oracles, docs, anchors
python scripts/specs.py show d3d12-spec                 # one entry + pin
python scripts/specs.py oracles --json                  # what this machine can actually verify
python scripts/specs.py decl D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
                                                        # exact installed-SDK enum/struct block
python scripts/specs.py verify --json                   # offline: schema, repo-pin drift, local oracles
python scripts/specs.py verify --online --json          # also upstream refs/hashes (warn on drift)
python scripts/specs.py index --json                    # ONLINE re-pin + rebuild anchors.json (then commit the diff)
```

Exit codes: `0` pass, `1` gate fail, `2` refused/invalid (bad query, no local header, network).
From a clean worktree, set `FACTORY_ENV_FILE=<main checkout>/factory/env.local.json` so the tool can
find the machine toolchain.

## Quick routes

| Question | Go here |
|---|---|
| Is this D3D12 call/barrier/queue use legal? | `d3d12-spec` (semantics) → `decl` (exact SDK values) → debug layer (`DX12_DEBUG_LAYER=1`, runtime arbiter) |
| What is the exact enum/struct/flag value? | `python scripts/specs.py decl <SYMBOL>` against the installed SDK header — never a blog/gist |
| Which D3D12 features does the installed SDK expose? | `d3d12-spec` `D3D12CheckFeatureSupportWithSDKVersion.md` + `decl` on the feature structs |
| Java language rule (typing, names, binary compatibility) | `jls25` anchors (`verify` keeps them pinned to se25) |
| Class-file/descriptor/bytecode contract | `jvms25` §4/§6 + `javap -p/-c` on the jar |
| JNI function semantics | `jni25` + local `jni.h` from the pinned JDK |
| Fabric loader/Loom setup, events, mixins, datagen | `fabric-docs` (pinned commit) — then check `gradle.properties` for the versions this repo uses |
| Which Fabric loader/intermediary exists for 26.4? | `fabric-meta` pins in `sources.json` (`pinnedLoader`) |
| Minecraft client class/method/descriptor | `javap` on the Loom-remapped client jar (`loom-remapped-client-jar` oracle). There is no official Minecraft API documentation. |
| Gameplay mechanics / version history | `minecraft-wiki` (gameplay only, never API truth) |
| Where is the current learn URL for a D3D12 topic? | `learn-d3d12-toc` index (deep URLs move and 404) |

## Deprecated / hallucination traps (measured 2026-12-12)

- **Java 21/17 spec pages are not authoritative here.** This repo targets Java 25 (JLS/JVMS/JNI
  `se25`). Citing an older spec is a version bug even when the text "looks the same".
- **learn.microsoft.com D3D12 deep URLs churn.** The legacy `…/direct3d12/direct3d-12-programming-guide`
  style URLs returned 404; the hub page's `ms.date` is 2018. Use the `learn-d3d12-toc` index for titles →
  URLs, and DirectX-Specs + headers for facts.
- **DirectX-Specs documents are functional specs/proposals**, not a guarantee the installed SDK
  supports the feature. Feature availability is gated by SDK version and driver; check the SDK-version
  feature-support document and the debug layer.
- **Fabric docs describe current stable.** The repo pins loader `0.20.1` and Fabric API `0.169.2+26.4`
  (`java-mod/gradle.properties`); upstream already lists a newer Fabric API (`0.169.3+26.4.1`).
  Upgrades are an owner-gated dependency change. Fabric docs are indexed at a pinned commit.
- **Minecraft 26.4 has no official API documentation** and its version JSON has **no `client_mappings`
  download** — do not cite a mappings URL. The contract is the pinned client jar + the Loom-remapped
  jar + `javap`.
- **The Minecraft Wiki is community-maintained and versioned.** It is fine for gameplay semantics;
  it is not a source for class/method signatures or renderer contracts.
- **No source is a substitute for the harness.** A D3D12 spec cannot tell you whether *this* driver on
  *this* machine accepts a command; the debug layer and `dll-diag-validation.log` can.

## Re-pinning (deliberate, reviewed)

`python scripts/specs.py index --json` re-fetches upstream refs and rewrites both generated files.
It is the only network-writing command; run it when intentionally adopting a newer spec/docs/SDK
reference, then review the diff (pinned commit SHAs, hashes, document/anchor counts) before committing.
`verify --online` **warns** when upstream advanced past the pin and **fails** on hash mismatches, so a
stale registry is visible without silently drifting.

## Licensing / provenance

Only URLs, page titles and short section-anchor labels are indexed; no specification text is
reproduced. Attribution: Microsoft DirectX-Specs documents are CC-BY-4.0 (code MIT); Fabric docs are
CC-BY-NC-SA-4.0; Oracle JLS/JVMS/JNI pages are linked under the Java SE specification license; Mojang
and Fabric metadata are public launcher data. See the `license` and `attribution` fields per entry.
