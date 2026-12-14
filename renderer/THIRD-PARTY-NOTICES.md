# Third-party notices - Rust renderer (Cargo)

<!-- GENERATED FILE - do not edit by hand.
     Source of truth: renderer/third-party/packages.json
     Generator:      python renderer/tools/gen-third-party-notices.py --write
     Verification:   python renderer/tools/gen-third-party-notices.py --check
     The generator is deterministic and needs no network or Cargo installation.
-->

This bundle discharges the third-party notice obligations for the crates.io packages used by the Rust renderer under `renderer/` (the `redstone-*` workspace crates plus the `dx12host` tool). It covers the packages linked into `dx12_mc.dll` and the build-time / proc-macro packages that execute while that DLL is built.

- Lockfile: `renderer/Cargo.lock` (SHA-256 `8a54837505308b45c5dd99bf79c41d07311f61c32f2d80d46d6ce3633d089b50` over LF-normalised text)
- Coverage: **41/41 registry packages**; 22 linked into the DLL, 19 build-time / proc-macro. 9 first-party workspace crates are excluded.
- Licence families: `MIT OR Apache-2.0` (33), `MIT` (2), `Unlicense OR MIT` (2), `Unlicense/MIT` (2), `(MIT OR Apache-2.0) AND Unicode-3.0` (1), `Apache-2.0 OR MIT` (1).
- Strong copyleft: **0**. BSD-licensed crates: **0**. Git/path third-party sources: **0**. Unknown licence expressions: **0**.
- Election: For OR expressions the distributor elects MIT (the least restrictive branch); AND terms such as Unicode-3.0 are retained. All texts named by the declared expression are still included in the bundle.
- Workspace SPDX: declared `MIT` in `renderer/Cargo.toml`; the reconciled expression is `MIT OR Apache-2.0` (see `docs/LICENSING-2026-12-14.md`).

## 1. Package inventory

| # | Package | Version | Declared SPDX (as published) | Elected for distribution | Role | Links |
|---:|---|---|---|---|---|---|
| 1 | `bytes` | 1.12.2 | `MIT` | `MIT` | linked | [crates.io](https://crates.io/crates/bytes/1.12.2) - [repo](https://github.com/tokio-rs/bytes) |
| 2 | `cc` | 1.14.0 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/cc/1.14.0) - [repo](https://github.com/rust-lang/cc-rs) |
| 3 | `cfg-if` | 1.0.5 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/cfg-if/1.0.5) - [repo](https://github.com/rust-lang/cfg-if) |
| 4 | `combine` | 4.6.10 | `MIT` | `MIT` | linked | [crates.io](https://crates.io/crates/combine/4.6.10) - [repo](https://github.com/Marwes/combine) |
| 5 | `find-msvc-tools` | 0.1.18 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/find-msvc-tools/0.1.18) - [repo](https://github.com/rust-lang/cc-rs) |
| 6 | `jni` | 0.22.4 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/jni/0.22.4) - [repo](https://github.com/jni-rs/jni-rs) |
| 7 | `jni-macros` | 0.22.4 | `MIT OR Apache-2.0` | `MIT` | proc-macro (build-time) | [crates.io](https://crates.io/crates/jni-macros/0.22.4) - [repo](https://github.com/jni-rs/jni-rs) |
| 8 | `jni-sys` | 0.4.1 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/jni-sys/0.4.1) - [repo](https://github.com/jni-rs/jni-sys) |
| 9 | `jni-sys-macros` | 0.4.1 | `MIT OR Apache-2.0` | `MIT` | proc-macro (build-time) | [crates.io](https://crates.io/crates/jni-sys-macros/0.4.1) - [repo](https://github.com/jni-rs/jni-sys) |
| 10 | `log` | 0.4.35 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/log/0.4.35) - [repo](https://github.com/rust-lang/log) |
| 11 | `memchr` | 2.8.4 | `Unlicense OR MIT` | `MIT` | linked | [crates.io](https://crates.io/crates/memchr/2.8.4) - [repo](https://github.com/BurntSushi/memchr) |
| 12 | `proc-macro2` | 1.0.107 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/proc-macro2/1.0.107) - [repo](https://github.com/dtolnay/proc-macro2) |
| 13 | `quote` | 1.0.47 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/quote/1.0.47) - [repo](https://github.com/dtolnay/quote) |
| 14 | `rustc_version` | 0.4.1 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/rustc_version/0.4.1) - [repo](https://github.com/djc/rustc-version-rs) |
| 15 | `same-file` | 1.0.6 | `Unlicense/MIT` (interpreted as `Unlicense OR MIT`) | `MIT` | build-time | [crates.io](https://crates.io/crates/same-file/1.0.6) - [repo](https://github.com/BurntSushi/same-file) |
| 16 | `semver` | 1.0.28 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/semver/1.0.28) - [repo](https://github.com/dtolnay/semver) |
| 17 | `shlex` | 2.0.1 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/shlex/2.0.1) - [repo](https://github.com/comex/rust-shlex) |
| 18 | `simd_cesu8` | 1.2.1 | `Apache-2.0 OR MIT` | `MIT` | linked | [crates.io](https://crates.io/crates/simd_cesu8/1.2.1) - [repo](https://github.com/seancroach/simd_cesu8) |
| 19 | `simdutf8` | 0.1.5 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/simdutf8/0.1.5) - [repo](https://github.com/rusticstuff/simdutf8) |
| 20 | `syn` | 2.0.119 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/syn/2.0.119) - [repo](https://github.com/dtolnay/syn) |
| 21 | `syn` | 3.0.10 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/syn/3.0.10) - [repo](https://github.com/dtolnay/syn) |
| 22 | `thiserror` | 2.0.21 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/thiserror/2.0.21) - [repo](https://github.com/dtolnay/thiserror) |
| 23 | `thiserror-impl` | 2.0.21 | `MIT OR Apache-2.0` | `MIT` | proc-macro (build-time) | [crates.io](https://crates.io/crates/thiserror-impl/2.0.21) - [repo](https://github.com/dtolnay/thiserror) |
| 24 | `unicode-ident` | 1.0.27 | `(MIT OR Apache-2.0) AND Unicode-3.0` | `MIT AND Unicode-3.0` | build-time | [crates.io](https://crates.io/crates/unicode-ident/1.0.27) - [repo](https://github.com/dtolnay/unicode-ident) |
| 25 | `walkdir` | 2.5.1 | `Unlicense/MIT` (interpreted as `Unlicense OR MIT`) | `MIT` | build-time | [crates.io](https://crates.io/crates/walkdir/2.5.1) - [repo](https://github.com/BurntSushi/walkdir) |
| 26 | `winapi-util` | 0.1.11 | `Unlicense OR MIT` | `MIT` | build-time | [crates.io](https://crates.io/crates/winapi-util/0.1.11) - [repo](https://github.com/BurntSushi/winapi-util) |
| 27 | `windows` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 28 | `windows-collections` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-collections/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 29 | `windows-core` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-core/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 30 | `windows-future` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-future/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 31 | `windows-implement` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | proc-macro (build-time) | [crates.io](https://crates.io/crates/windows-implement/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 32 | `windows-interface` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | proc-macro (build-time) | [crates.io](https://crates.io/crates/windows-interface/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 33 | `windows-link` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-link/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 34 | `windows-link` | 0.2.1 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-link/0.2.1) - [repo](https://github.com/microsoft/windows-rs) |
| 35 | `windows-numerics` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-numerics/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 36 | `windows-reference` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-reference/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 37 | `windows-result` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-result/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 38 | `windows-strings` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-strings/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 39 | `windows-sys` | 0.61.2 | `MIT OR Apache-2.0` | `MIT` | build-time | [crates.io](https://crates.io/crates/windows-sys/0.61.2) - [repo](https://github.com/microsoft/windows-rs) |
| 40 | `windows-threading` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-threading/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |
| 41 | `windows-time` | 0.101.0 | `MIT OR Apache-2.0` | `MIT` | linked | [crates.io](https://crates.io/crates/windows-time/0.101.0) - [repo](https://github.com/microsoft/windows-rs) |

Role is derived from the Cargo resolve graph: `linked` = reachable through normal dependencies; `build-time` = reached only through a build dependency; `proc-macro (build-time)` = proc-macro target (or its normal dependency subtree).

## 2. Copyright and attribution notices

The MIT licence requires the copyright notice to accompany copies; the Unicode-3.0 licence requires its copyright and permission notice. The notices below are reproduced from each crate's packaged licence file. Where a crate ships the MIT text without a copyright line, its Cargo authors are recorded instead (and no copyright line was invented).

| Package | Copyright notice / attribution |
|---|---|
| `bytes` 1.12.2 | Copyright (c) 2018 Carl Lerche |
| `cc` 1.14.0 | Copyright (c) 2014 Alex Crichton |
| `cfg-if` 1.0.5 | Copyright (c) 2014 Alex Crichton |
| `combine` 4.6.10 | Copyright (c) 2015 Markus Westerlind |
| `find-msvc-tools` 0.1.18 | Copyright (c) 2014 Alex Crichton |
| `jni` 0.22.4 | Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors (from upstream repository: https://github.com/jni-rs/jni-rs/blob/v0.22.4/LICENSE-MIT) |
| `jni-macros` 0.22.4 | Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors (from upstream repository: https://github.com/jni-rs/jni-rs/blob/v0.22.4/LICENSE-MIT) |
| `jni-sys` 0.4.1 | Copyright (c) 2015 The rust-jni-sys Developers |
| `jni-sys-macros` 0.4.1 | Copyright (c) 2015 The rust-jni-sys Developers (from upstream repository: https://github.com/jni-rs/jni-sys/blob/v0.4.1/LICENSE-MIT) |
| `log` 0.4.35 | Copyright (c) 2014 The Rust Project Developers |
| `memchr` 2.8.4 | Copyright (c) 2015 Andrew Gallant |
| `proc-macro2` 1.0.107 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com>, Alex Crichton <alex@alexcrichton.com> |
| `quote` 1.0.47 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `rustc_version` 0.4.1 | Copyright (c) 2016 The Rust Project Developers |
| `same-file` 1.0.6 | Copyright (c) 2017 Andrew Gallant |
| `semver` 1.0.28 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `shlex` 2.0.1 | Copyright (c) 2015 Nicholas Allegra (comex). |
| `simd_cesu8` 1.2.1 | No copyright line in the packaged licence file; authors: Sean C. Roach <me@seancroach.dev> |
| `simdutf8` 0.1.5 | No copyright line in the packaged licence file; authors: Hans Kratz <hans@appfour.com> |
| `syn` 2.0.119 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `syn` 3.0.10 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `thiserror` 2.0.21 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `thiserror-impl` 2.0.21 | No copyright line in the packaged licence file; authors: David Tolnay <dtolnay@gmail.com> |
| `unicode-ident` 1.0.27 | Copyright © 1991-2023 Unicode, Inc. |
| `walkdir` 2.5.1 | Copyright (c) 2015 Andrew Gallant |
| `winapi-util` 0.1.11 | Copyright (c) 2017 Andrew Gallant |
| `windows` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-collections` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-core` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-future` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-implement` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-interface` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-link` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-link` 0.2.1 | Copyright (c) Microsoft Corporation. |
| `windows-numerics` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-reference` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-result` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-strings` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-sys` 0.61.2 | Copyright (c) Microsoft Corporation. |
| `windows-threading` 0.101.0 | Copyright (c) Microsoft Corporation. |
| `windows-time` 0.101.0 | Copyright (c) Microsoft Corporation. |

## 3. Licence texts

All licence texts named by a package's declared expression are reproduced below. The distributor elects MIT for `MIT OR Apache-2.0` packages and `Unlicense OR MIT` packages, and retains the `Unicode-3.0` AND term. The Apache-2.0 text is included because 35 packages offer that branch and the Apache-2.0-derived portions of the product rely on it.

### Apache-2.0

Canonical text: <https://www.apache.org/licenses/LICENSE-2.0> (mirrored at `renderer/third-party/licenses/Apache-2.0.txt`).

```text
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "{}"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright {yyyy} {name of copyright owner}

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```

### MIT

Canonical text: <https://opensource.org/license/mit> (mirrored at `renderer/third-party/licenses/MIT.txt`).

The copyright notice for each MIT-licensed package is in section 2.

```text
MIT License

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### Unicode-3.0

Canonical text: <https://www.unicode.org/license.txt> (mirrored at `renderer/third-party/licenses/Unicode-3.0.txt`).

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2023 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```

### Unlicense

Canonical text: <https://unlicense.org/> (mirrored at `renderer/third-party/licenses/Unlicense.txt`).

```text
This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or
distribute this software, either in source code form or as a compiled
binary, for any purpose, commercial or non-commercial, and by any
means.

In jurisdictions that recognize copyright laws, the author or authors
of this software dedicate any and all copyright interest in the
software to the public domain. We make this dedication for the benefit
of the public at large and to the detriment of our heirs and
successors. We intend this dedication to be an overt act of
relinquishment in perpetuity of all present and future rights to this
software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR
OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <http://unlicense.org/>
```

## 4. Coverage, provenance and gaps

- **Coverage:** 41/41 registry packages are pinned in `renderer/Cargo.lock` with a checksum and reproduced in the inventory above.
- **Licence-file provenance:** every package that ships a licence file has the SHA-256 of each file recorded in `renderer/third-party/packages.json`. 38/41 packages ship at least one licence file.
- **Variant handling:** the packaged MIT files resolve to 10 distinct texts and the packaged Apache files to 6 distinct texts. They differ only in copyright lines, title/wrapping, URL/whitespace or appendix boilerplate; the canonical terms are reproduced below and each shipped variant's SHA-256 is pinned in `packages.json`.
- **No packaged licence file:** `jni` 0.22.4, `jni-macros` 0.22.4, `jni-sys-macros` 0.4.1. The crates.io tarballs ship no LICENSE file; the MIT/Apache-2.0 texts were taken from the upstream repository at the recorded tag (links in the attribution table). This is a packaging gap in those crates, not a missing obligation.
- **No copyright line in the shipped licence file:** `proc-macro2` 1.0.107, `quote` 1.0.47, `semver` 1.0.28, `simd_cesu8` 1.2.1, `simdutf8` 0.1.5, `syn` 2.0.119, `syn` 3.0.10, `thiserror` 2.0.21, `thiserror-impl` 2.0.21. The upstream MIT text contains no copyright line; the Cargo author metadata is recorded in section 2 rather than inventing one.
- **Non-SPDX published expression:** `same-file` `Unlicense/MIT` -> `Unlicense OR MIT`, `walkdir` `Unlicense/MIT` -> `Unlicense OR MIT`. Interpreted as a dual licence and MIT elected; this is a metadata defect in the dependency, not an ambiguity in the notice.
- **BSD / strong copyleft:** 0 BSD-licensed and 0 copyleft packages are in the locked graph. No BSD text is required for this lock; a future lock that adds one must add its text to this bundle.
- **Scope boundary:** this bundle covers Cargo dependencies only. The Java/Gradle lane (including test-only JUnit/EPL-2.0), DXC/UIUC headers, AMD FidelityFX material and vendored XeSS headers are covered by `NOTICE`, `docs/DLL-BUNDLE-NOTICES.md` and `docs/PROVENANCE.md`.

## 5. Verification

```powershell
python renderer/tools/gen-third-party-notices.py --check
```

The check re-reads `renderer/Cargo.lock`, the pinned inventory and the canonical texts, then compares both generated outputs byte-for-byte (modulo LF/CRLF). It needs no network and no Cargo command.
