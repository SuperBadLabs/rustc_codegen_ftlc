# `rustc_codegen_ftlc`

**An experimental, ultra-fast optimizing Rust (`rustc`) codegen backend powered by [FTLC](https://github.com/rysana-os/ftlc) `0.5.7`.**

`rustc_codegen_ftlc` compiles real-world Rust workspaces — **500+ unmodified `crates.io` crates** including **`BurntSushi/ripgrep`**, **`astral-sh/ruff` (253 crates)**, **`sharkdp/fd`**, **`tokio` + `hyper` + `axum`**, **`wasmi`**, **`blake3` / `lz4_flex` / `pulldown-cmark` / `simd-json`**, and **`resvg` / `tiny-skia` / `image`** — into native **Linux `x86_64` ELF (`ET_REL`)**, **Linux `aarch64` ELF (`ET_REL`)**, and **Apple Silicon macOS (`aarch64-apple-darwin`) Mach-O** objects, `cdylib` shared libraries, and `proc-macro` consumers that link directly with standard `rust-lld` / `cc` / Apple `ld64`.

It bridges the classic gap between **Cranelift** (fast compiles, slow optimized code) and **LLVM** (fast code, heavy compile CPU):

- **Top-1,000 `crates.io` Compatibility (`v0.4.0` / `v0.3.2`):** Under stock **`panic=unwind`** (`v0.4.0`), **`249 / 249` (`100.0%`)** Linux `x86_64`-compatible Top-250 crates and **`83 / 83` (`100.0%`)** `proc-macro` crates build cleanly at `-O3 -C target-cpu=x86-64-v3`, and **`177 / 177` (`100.0%`)** runnable Top-200 unit-test suites pass (**`4,086` individual `#[test]` cases**, **`+211`** tests / **`7` newly unlocked crates**, **`0` runtime failures**, **`0` regressions**). Full Top-1,000 `-C panic=abort` baseline (`v0.3.2`): **`961 / 962` (`99.9%`)** builds (`100/100` Top 100, `493/494` Top 500, `83/83` `proc-macro`).
- **Runtime Performance (`v0.3.1` baseline, maintained in `v0.3.2`):** **`83.7%` geomean of LLVM 23 `-O3`** across 6 real-world domains (`1.19×` gap; **all-7 geomean `74.8%`**) — **`90.1%` on `ripgrep`** (`0.97×` on `dir_walk_321`!), **`86.7%` on `tokio`/`axum`** (`1.07×` on `async_plain`), **`84.7%` on `ruff`** (`1.07×` on `ruff format`), **`84.0%` on `wasmi`** (`1.02×` on `sieve`, `5.27×` vs Clif), **`81.2%` on `fd`** (25-run stabilized), **`76.3%` on `simd/codecs`** (`1.04×` on `simd-json`, `1.12×` on `lz4_flex`), and **`37.9%` on `resvg`/`image`** (`png` **`45.66 ms`**, `−11.3%` faster than `v0.3.0` via AVX2 `rotate_counted_loops`!) — **`4.02×` geomean faster than Cranelift `-O3`** (up to **`95.83×`** faster on `ripgrep -ic` Teddy!).
- **Compile Speed:** **`1.85×` geomean less cold build CPU** than LLVM 23 `-O3` (up to **`2.85×`** less on `ripgrep`, **`2.59×`** less on `resvg`/`image`, **`2.36×`** less on `wasmi`, and **`0.31 s`** incremental rebuilds on the 253-crate `ruff` monorepo — faster than both LLVM and Cranelift).
- **Correctness:** **`0 DIFF`** bit-for-bit output parity against LLVM 23 `-O3` across all 7 domains (including pixel-exact SVG/PNG/JPEG where Cranelift aborts with `SIGABRT`), **`2,049 / 2,049` (`100%`)** debug upstream unit & integration tests passing (`ripgrep` 1,366 + `ruff` 384 + `fd` 299), **`0` stray `%zmm`/`vmovdqu64`** outside `blake3`'s upstream AVX-512 `.S`, and verified `#[used]`/`#[link_section]`/`SHF_GNU_RETAIN`, `cdylib` (`dlopen`), `proc-macro`, and opt-in `FTLC_CGU_JOBS=N` fork-isolated compilation.
- **Self-Contained Backend:** `libftlc_backend.so` (`4.0 MB`, `0 DT_NEEDED`, `0 %fs:`) is built by FTLC itself from a minimal object-mode patch on upstream `ftlc 0.5.7`.

---

## 7-Domain Flagship Benchmark Matrix (`v0.3.1`)

![7-Domain Flagship Matrix](docs/charts/rust_05_flagship_matrix.svg)

Measured on **AMD Ryzen 9 9950X3D (16C/32T)**, Ubuntu 24.04 `x86_64`, `rustc 1.103.0-nightly`, FTLC `0.5.5`, `-C target-cpu=x86-64-v3 -C panic=abort`, `RUSTC_WRAPPER=""`, `CARGO_PROFILE_RELEASE_LTO=off` (offline, median of 3 cold builds / 5 runtime runs; `fd` 25-run, `async` 15-run, and `resvg/image` 7-run warmed medians):

| Flagship Project (Crates) | Cold Build CPU: LLVM vs **FTLC** vs Clif | Build CPU vs LLVM | `.text` Size: LLVM / **FTLC** / Clif | Runtime vs **LLVM 23 `-O3`** (`v0.3.0 → v0.3.1`) | Runtime vs **Cranelift `-O3`** | Verification |
|---|---|---:|---|---:|---:|---|
| **`BurntSushi/ripgrep v16.0.0`** (40+ crates) | `43.5s` vs **`15.3s`** vs `14.5s` | **`2.85×` less** (`3.85s` wall) | `2.42` / **`4.35`** (`−33%` vs Clif) / `6.52 MB` | **`90.1%`** (`86.7% → 90.1%`, `1.11×`) | **`38.67×` faster** | `0 DIFF` • `1,366/1,366` debug tests |
| **`tokio + hyper + axum`** (51 crates) | `26.5s` vs **`17.3s`** vs `17.0s` | **`1.53×` less** | `0.84` / **`1.26`** (`−48%` vs Clif) / `2.44 MB` | **`86.7%`** (`1.15×`, 15-run warmed) | **`1.71×` faster** | `0 DIFF` (30k HTTP + 50k tasks) |
| **`astral-sh/ruff v0.17.8`** (253 crates) | `420.0s` vs **`265.8s`** vs `254.4s` | **`1.58×` less** (`0.31s` incr) | `16.65` / **`34.10`** (`−35%` vs Clif) / `52.83 MB` | **`84.7%`** (`84.0% → 84.7%`, `1.18×`) | **`3.38×` faster** | `0 DIFF` • `384/384` debug lib tests |
| **`wasmi v0.40.0`** (25 crates, WASM VM) | `31.9s` vs **`13.5s`** vs `11.7s` | **`2.36×` less** (`4.04s` wall) | `2.31` / **`3.69`** (`−43%` vs Clif) / `6.45 MB` | **`84.0%`** (`83.6% → 84.0%`, `1.19×`) | **`5.27×` faster** | `0 DIFF` (4 WASM kernels) |
| **`sharkdp/fd v10.5.2`** (48 crates, w/ C jemalloc) | `102.4s` vs **`85.2s`** vs `83.2s` | **`1.20×` less** (`0.80s` incr) | `2.53` / **`4.38`** (`−31%` vs Clif) / `6.34 MB` | **`81.2%`** (`1.23×`, 25-run warmed) | **`1.47×` faster** | `0 DIFF` • `299/299` debug tests |
| **`blake3 + lz4 + cmark + simd-json`** (55 crates) | `17.2s` vs **`11.9s`** vs `11.9s` | **`1.44×` less** (ties Clif) | `0.54` / **`0.70`** (`−42%` vs Clif) / `1.22 MB` | **`76.3%`** (`1.31×` vs LLVM) | **`2.45×` faster** | `0 DIFF` (`blake3` AVX2 vs AVX-512) |
| **`resvg + tiny-skia + image`** (72 crates) | `79.7s` vs **`30.7s`** vs `26.6s` | **`2.59×` less** | `2.84` / **`5.27`** (`−46%` vs Clif) / `9.79 MB` | **`37.9%`** (`36.1% → 37.9%`, `2.64×`) | **Clif `SIGABRT`** | Bit-for-bit pixel `0 DIFF` |

> **What Changed in `v0.5.0` (Native ARM64 Support: Apple Silicon macOS & Linux `aarch64`):**
> - **Multi-Target FTLC `arch/a64` Object-Mode Backend (`patches/apply_backend_patch.py`, `capi/`):** Extended object-mode codegen to FTLC `0.5.7`'s `arch/a64/codegen.cpp` (`blr`, `RelocKind::A64*`, `A64ArgCursor` with `sret` in `x8`, Darwin variadic stack args, Linux even-reg `i128` alignment, Darwin packed narrow stack args, GOT/local page relocs, Darwin TLV & Linux TLSDESC, object-mode LSE/LL-SC, 3/4-reg HFA returns, AArch64 `FuncDebug`/CFI/`EhEdge`, and `target_vector_bits` clamping in `ir/memory.cpp` so AArch64 never synthesizes `V256`/`V512`). Linux `x86_64` stays **100% self-hosted (`DT_NEEDED == 0`, `%fs: == 0`)**; macOS ARM64 builds `libftlc_backend.dylib` with Apple Clang 21 and Linux `aarch64` builds `libftlc_backend.so` with `g++`.
> - **Multi-Format `obj_writer.rs` & Arch-Parameterized `dwarf_eh.rs` (`crates/ftlc-sys/`):** Enabled the `macho` feature on existing `object = "0.36"` (**0 new crates**). Emits Mach-O ARM64 (`MH_SUBSECTIONS_VIA_SYMBOLS`, single `__TEXT,__text`, `MachOBuildVersion` `11.0`, Darwin TLV `__thread_vars`/`__thread_data`/`__thread_bss`, `__TEXT,__eh_frame` `0x10`, `__TEXT,__gcc_except_tab`, `__LD,__compact_unwind`, `__DWARF,__debug_*`) and ELF64 AArch64 (`R_AARCH64_*`, DWARF v4 CIE `code_align=4`/`ra_reg=30`/`SP=31`).
> - **AAPCS64 ABI, AArch64 Intrinsics & `cargo-ftlc` (`crates/rustc_codegen_ftlc/`, `crates/cargo-ftlc/`):** Added `Arch::AArch64`/`Os::MacOs` dispatch, `RetAbi::Multi`/`ArgAbiKind::Multi`, narrow-int C-promotion on AArch64, NEON/CRC32/`llvm.roundeven`/`llvm.fpto{s,u}i.sat`/`ptr_mask`/`simd_reduce_{min,max}` lowering, `libm` & `constant_time_eq` AArch64 `InlineAsm` handlers, and a 3-target CI/Release matrix (`ubuntu-24.04`, `macos-14`, `ubuntu-24.04-arm`).
> - **Apple Silicon (`aarch64-apple-darwin`, `-C target-cpu=apple-m1`) Verified Suite:** `test_suite` (`4/4` `0 DIFF`), `std_suite` (`4/4` `0 DIFF`), `tests/abi_a64.rs` (`0 DIFF`), `unwind_tests` (`-O0`/`-O3`/`-O3 -C debuginfo=1`) + `#[should_panic]` (`3/3`), macOS `cdylib` (`CDYLIB_OK=42`), host `proc-macro`, DWARF v4 `__debug_line`, and all **5/5** flagship suites (**`0 DIFF`** vs LLVM `-O3`, where Cranelift **`SIGABRT`s** on `flagship_graphics`!).

### Apple Silicon (`aarch64-apple-darwin`) Flagship Benchmark (`v0.5.0`)

Measured natively on Apple Silicon (`rustc 1.103.0-nightly`, FTLC `0.5.7`, `-C target-cpu=apple-m1 -C panic=abort`; Cranelift omits `target-cpu=apple-m1`, median of 3 runs, aggregated via `barrel`):

| Flagship Suite | Cold Build: LLVM `-O3` vs **FTLC `-O3`** vs Clif | Runtime: LLVM `-O3` vs **FTLC `-O3`** vs Clif | vs LLVM `-O3` | vs Cranelift `-O3` | Output Parity |
|---|---|---|---|---|---|
| **`cargo_shootout`** (5 crates) | `4.03s` vs **`4.01s`** vs `3.18s` | `940.8 ms` vs **`1,173.3 ms`** vs `5,298.7 ms` | **`1.25×`** | **`4.52×` faster** | **`0 DIFF`** |
| **`flagship_wasmi`** (WASM VM) | `11.12s` vs **`6.67s`** vs `6.12s` | `512.6 ms` vs **`594.9 ms`** vs `3,547.6 ms` | **`1.16×`** | **`5.96×` faster** | **`0 DIFF`** |
| **`flagship_async`** (Tokio/Axum) | `8.13s` vs **`7.17s`** vs `6.86s` | `286.7 ms` vs **`330.3 ms`** vs `455.9 ms` | **`1.15×`** | **`1.38×` faster** | **`0 DIFF`** |
| **`flagship_simd_codecs`** (4 codecs) | `5.28s` vs **`4.74s`** vs `4.37s` | `390.2 ms` vs **`523.8 ms`** vs `1,436.9 ms` | **`1.34×`** | **`2.74×` faster** | **`0 DIFF`** |
| **`flagship_graphics`** (SVG/PNG/JPEG) | `15.61s` vs `250.00s` vs `FAIL` | `144.4 ms` vs **`564.1 ms`** vs **`SIGABRT`** | `3.91×` | **Clif `SIGABRT`** | **`0 DIFF`** |

> **What Changed in `v0.4.2` (Upstream FTLC `0.5.7` Upgrade):**
> - **FTLC `0.5.5 → 0.5.7` (`patches/ftlc_0.5.7_shared.patch`, `patches/apply_backend_patch.py`, `capi/`):** Rebased shared and object-mode patches onto upstream `rysana-os/ftlc 0.5.7` (keeping Patch #20 for narrow `I32` `Sar`/`SDiv`/`SRem`, `DT_NEEDED == 0`, `%fs: == 0`, and unchanged IR struct sizes). Added `text_start` stub in `ftlc_backend_unity.cpp` and bumped `FTLC_VERSION` in CI/Release workflows.
> - **Verified Parity & Clean Sweep:** Full `scripts/run_all_tests.sh` (`0 DIFF`), `tests/unwind_tests.rs` `6/6`, 5-suite A/B benchmark (`100%` hash parity vs `0.5.5`, smaller `cargo_shootout` `.text`/`.eh_frame`, faster `flagship_graphics` build), `249/249` Top-250 `-O3` builds (`16.3s`), `83/83` `proc-macro` builds (`25.5s`), and `177/177` Top-200 stock `panic=unwind` unit tests (`4,086` `#[test]` cases, `0` regressions, `66.9s`).

> **What Changed in `v0.4.1` (Bug-Fix & Polish Sprint):**
> - **ZST Reference Niche Soundness Fix (`crates/rustc_codegen_ftlc/src/mir_lower.rs`, `tests/std_suite.rs`):** Fixed `FnCx::lower_place` returning `0x0` (NULL) for ZST locals (`local_slots[idx] == None`), which collided with `Option<&Zst>`'s `None` niche and caused FTLC-compiled host `serde_derive` (at `-O0`/`-O1`, when `--target` is omitted) to silently drop `visit_str`/`visit_bytes` match arms. Returning `layout.align.bytes().max(1)` makes `&Zst` non-null and properly aligned; `-Z unpretty=expanded` is now **`0 DIFF`** vs LLVM and `examples/cargo_shootout` runs identically without `--target`. Added ZST reference/niche/over-aligned ZST regression checks to `tests/std_suite.rs` and a host proc-macro check to `scripts/run_all_tests.sh`.
> - **Non-Leaf Invoke-Site Inlining (`patches/apply_backend_patch.py`):** Replaced `erase_eh_call` with `take_eh_call` and propagated parent invoke EH edges onto cloned `Op::Call`s when inlining `has_eh_edges(g) == false` non-leaf wrappers (splitting blocks after `Call`/`CallHi`). Cuts `cargo_shootout` `-O3 -C panic=unwind` `total_fns` **`1,427 → 1,285` (`−142`)**, `.eh_frame` **`72.9 → 68.1 KB` (`−6.7%`)**, and brings idle geomean overhead vs `-C panic=abort` down to **`+2.9%`** (`serde_json` `2.79` vs `2.46 ms`, `miniz_oxide` `10.30` vs `10.37 ms`, `sha2_256` `26.34` vs `26.42 ms`, `indexmap_hm` `10.78` vs `10.44 ms`, `regex_lite` `72.91` vs `73.08 ms`).
> - **CI Node.js 24 Upgrade (`.github/workflows/ci.yml`, `release.yml`):** Upgraded `actions/checkout@v4 → v6` and `actions/cache@v4 → v5` to eliminate GitHub Actions' Node.js 20 deprecation warnings.
> - **Verified:** `249/249` Top-250 `-O3` builds (`15.0s`), `177/177` Top-200 stock `panic=unwind` unit tests (`4,086` `#[test]` cases, `0` regressions, `68.3s`), full `scripts/run_all_tests.sh` (`0 DIFF`).

> **What Changed in `v0.4.0` (DWARF v4 Debuginfo & Full Itanium `panic=unwind` — Stock `cargo test`, `#[should_panic]`, & Doctests):**
> - **Zero-Dependency DWARF v4 Writer (`crates/ftlc-sys/src/dwarf_eh.rs`, `obj_writer.rs`, `mir_lower.rs`):** Emits `.debug_line`, `.debug_ranges`, `.debug_abbrev`, and `.debug_info` (`DW_LANG_Rust = 0x001c`, `DW_TAG_compile_unit` + `DW_TAG_subprogram`) with zero new Cargo dependencies. Verified with `readelf -wl -wi -wf` (0 warnings/errors), `addr2line`, `gdb -batch` line breakpoints/backtraces, and exact `RUST_BACKTRACE=1` `file.rs:line:col` across `-O0`/`-O3` and `-C debuginfo=1`/`2`. `-C debuginfo=0 -C panic=abort` emits zero `.debug_*`/`.eh_frame`/`.gcc_except_table` sections.
> - **Full Itanium `panic=unwind`, `.eh_frame` CFI & `.gcc_except_table` LSDA (Patch #21, `FTL2` Fork Protocol):** Added lock-guarded `EhEdge` side-map (`sizeof(Inst) == 64`, `sizeof(Block) == 128`, `sizeof(Function) == 504` preserved untouched), `AsmOp::EhEdgeCheck` / `AsmOp::EhExcPtr`, decoupled `unwind_tables` CFI, `omit_fp_` `stack_bytes` CFI fixes, `FTL1 → FTL2` wire format for `FTLC_CGU_JOBS=N`, real `AssertKind` panic messages, `_Unwind_Resume`, and real `core::intrinsics::catch_unwind`. `cargo-ftlc` now defaults to Rust's standard **`panic=unwind`** (no forced `-C panic=abort` or `-Z panic-abort-tests`).
> - **`-O3` `panic=unwind` Inlining Parity:** Upgraded `is_trivial_cleanup_bb` to a bounded DFS handling drop-flag `SwitchInt`s, non-indirect dead assigns, and no-op `DropGlue(_, None)` calls (slashing spurious `_Unwind_Resume`-only pads **`97 → 6`**), and enabled 0-call leaf inlining through invoke call sites in `inline.cpp`. On `cargo_shootout` (`-O3 -C debuginfo=0`), **`miniz_oxide`** (`10.28` vs `10.30 ms`), **`sha2_256`** (`26.43` vs `26.37 ms`), and **`regex_lite`** (`72.58` vs `72.73 ms`) match `-C panic=abort` (`indexmap_hm` `+4.4%`, `serde_json` `+16.3%`, ~**`+3.9%`** geomean overhead; compile time `1.61 s` vs `1.67 s`).
> - **Verified Top-250 / `proc-macro` / Top-200 Stock `panic=unwind` Sweep:** **`249 / 249` (`100.0%`)** Stage-1 `-O3` builds, **`83 / 83` (`100.0%`)** `proc-macro` builds, and **`177 / 177` (`100.0%`)** Stage-2 Top-200 unit tests (**`4,086`** `#[test]` cases, **`+211`** tests, **`0` regressions**), unlocking 7 crates: `cc`, `once_cell`, `parking_lot`, `rustix`, `scopeguard`, `spin`, `webpki-roots`.

> **What Changed in `v0.3.2` (Top-1,000 `crates.io` Fix Sprint: `90.0% → 99.9%` Build · `82.7% → 100.0%` Tests):**
> - **SysV AMD64 Stack `ByVal` ABI (`apply_backend_patch.py` Patch #19, `ftlc_backend_capi.{h,cpp}`, `abi.rs`, `mir_lower.rs`):** Fixed `PassMode::Indirect { mode: IndirectMode::OnStack }` for `>16`-byte `extern "C"` structs (bit 2 in `restrict_params` + per-mask indirect sentinel `Function*`s avoiding `Inst::imm`/`Inst::callee` union aliasing), eliminating **all `8` `proc-macro` `SIGSEGV`s** (`83/83` = **`100.0%`** `proc-macro` compatibility) and unlocking full LLVM↔FTLC `ByVal` cross-boundary interop.
> - **Complete `i128`/`u128` ABI, Tag, `SwitchInt`, `saturating_*`, & Constant-Folding Fixes:** Fixed `PassMode::Pair` containing `i128` (`WidePair` 3/4-register SysV expansion), 128-bit `Direct`/`Niche` enum tags, 128-bit `SwitchInt`, `i128::bitreverse`, `i128`/`u128` `saturating_add`/`saturating_sub`, `ftlc_emit_const` sign-extension invariant (`I8`/`I16`/`I32`), and upstream FTLC `0.5.5` narrow `I32` signed constant folding for `Op::Sar`/`SDiv`/`SRem` (Patch #20, fixing `f32::total_cmp` on negative sNaN/qNaN at `-O3`).
> - **Missing x86 Intrinsics, `f16`, & InlineAsm (`intrinsics_ext.rs`, `mir_lower.rs`, `abi.rs`):** Added `vzeroupper` (no-op), `pavg.{b,w}`, `{subborrow,addcarry}.{32,64}`, SHA-NI (`sha256*`, `sha1*`), AVX2 variable shifts (`{psrlv,psllv,psrav}`), `rdtsc`/`rdtscp`, `crc32`, BMI1/BMI2 (`pdep`/`pext`/`bzhi`/`bextr` via `Op::GOp`), AES-NI (`aesenc*`/`aesdec*`/`aesimc`/`aeskeygenassist`), F16C (`vcvtph2ps`/`vcvtps2ph`), `f16` ABI mapping, `0`-`%zmm` decompositions for `pternlog.{d,q}`, `permvar.{di,si,df,sf}`, `pshuf.b.512`, and `pclmulqdq.512`, `fn_const_int` local constant propagation (fixing `crc32fast` `IMM8`), and `cmov`/`div` `InlineAsm`.
> - **Verified Top-1,000 Sweep:** **`961 / 962` (`99.9%`)** Stage-1 `-O3` builds (`+95` fixed, **`0` regressions**, only `#380 zip-9.10.1` remaining due to `lzma-rust2`'s 40-line `asm!` loop) and **`170 / 170` (`100.0%`)** Stage-2 Top-200 unit tests (**`3,875` individual `#[test]` cases**, `+31` crates / `+2,015` tests, **`0` runtime failures**, **`0` regressions**).

> **What Changed in `v0.3.1`:**
> - **Debug `Operand::RuntimeChecks` Fix (`mir_lower.rs`):** Replaced hardcoded `0` with `checks.value(self.tcx.sess)` in both `eval_const_int_operand` and `lower_operand`, fixing debug-mode `ripgrep`'s `<u32>::overflowing_pow` link error. All 3 upstream debug test suites pass **`2,049 / 2,049` (`0` failed)**.
> - **Counted-Loop Rotation for AVX2 Auto-Vectorization (`patches/apply_backend_patch.py`):** Added general `rotate_counted_loops` (reusing FTLC's `rotate_loop()`) + `eliminate_dead_code(f)` before `count_up_loops` in `pipeline.cpp`, turning top-tested Rust `for i in 0..N` loops into bottom-tested self-loops for `LanesVectorizer`. Unlocked full AVX2 emission in `png::filter::filter_internal` (`16` `vp*` ops + `77` `vmovdqu %ymm`, `0` `%zmm`), cutting `png` **`51.48 → 45.66 ms` (`−11.3%`)** and lifting `ripgrep` **`90.1%`**, `ruff` **`84.7%`**, `wasmi` **`84.0%`**, and `resvg/image` **`37.9%`**.
> - **Opt-In Fork-Isolated Parallel Multi-CGU Compilation (`FTLC_CGU_JOBS=N`):** Added `ftlc_mod_compile_to_fd` (raw Linux x86-64 `SYS_write` syscall wire format) + `Module::spawn_forked_compile` (`ForkedCguJob` over temp-file FDs with double-`waitpid` guard), preserving `DT_NEEDED == 0` and `%fs: == 0`. Defaults to `1` (opt-in) because Cargo already saturates multicore with parallel `rustc` processes (`ripgrep` debug: `3.08s` wall / `4.16s` sys at `1` vs `3.84s` / `11.73s` sys at `4`). Also added `FTLC_MAX_MERGE_ITEMS` (default `20000`).

> **What Changed in `v0.3.0`:**
> - **Aliasing, `#[non_null]`, & Cold-Block Metadata:** Lowered `rustc` `ArgAttribute::NoAlias`, `NonNull`-gated `pointee_size`, `sret_size`, `inbounds` index arithmetic, shared cold trap blocks, and `Block::cold` metadata into FTLC IR (`capi/ftlc_backend_capi.{h,cpp}`, `abi.rs`, `mir_lower.rs`).
> - **Overflow-Check Elision (`-C overflow-checks=false`):** Matches LLVM by eliding `AssertKind::Overflow(Add|Sub|Mul|Shl|Shr)` and `OverflowNeg` emitted by `#[rustc_inherit_overflow_checks]` in prebuilt `libcore` trait methods (`2,143` dead `abort@plt` calls removed in `flagship_graphics`, `369` in `flagship_wasmi`), while keeping `i32::MIN / -1` and bounds checks trapping.
> - **General Fixed-Array SIMD, Splat & `Op::FRound`:** Added `array_simd.rs` lowering uniform splats, straight-line `[T; N]` elementwise ops, multi-block `min`/`max`/`cmp_le`/`{Add,Sub,Mul}WithOverflow`/`{Shr,Shl}` chains, and consecutive indexed saturating casts (`dst[0..8|16] = src[0..8|16] as u16`) to native AVX2 `YMM` (`tiny_skia::pipeline::lowp::source_over`: `1,637 → 347 B` [`−79%`], all `f32x16::save_to_u16x16` symbols inlined; **`svg` `313.9 → 52.0 ms`, `6.04×` faster than `v0.2.0`**, **`1.82×` of LLVM 23 `-O3`!**). Exposed `Op::FRound` (`vroundss`/`vroundsd`) for `floor`/`ceil`/`trunc`/`rint`/`round` (`image::horizontal_sample` emits 6 `roundss`, 0 libm calls).
> - **Round 1–3 General FTLC IR Passes (`apply_backend_patch.py`):** Packed `nonnull` into bit 1 of `Function::restrict_params` (zero `sizeof(Function)` growth) with inductive `nonnull` propagation in `branches.cpp`; enabled 2–4 byte small-aggregate SROA (`split_local_max` `256 → 512`), `local_base()`/`MemCopy` vector-alignment propagation, multi-round `fold_vector_constants` (incl. readonly global vector loads + `Op::Eq`), narrow `I8`/`I16` `mem2reg` promotion, `is_variadic` bitfield (skipping `%eax` on non-variadic calls), `AtomicStore` for `Relaxed`/`Release` (instead of `LOCK XCHG`), modest `inline_limit` (`60→95`, `120→180`), and unconditional post-`simplify_rounds` `lower_builtin_calls` + `expand_small_mem_copies` + `sroa` (eliminating `vertical_sample`'s 3-byte `memcpy@plt` + 4× XMM spills; **`jpg_resize` `140.7 → 50.2 ms`, `2.80×` faster than `v0.2.0`!**).
> - **Post-Inline Devirtualization & Crate-Wide CGU Merge (`merge_cgus ≤ 20,000`):** Added post-inline `is_indirect_sentinel` devirtualization in `pipeline.cpp` + `bb_fn_ptr` tracking (`ReifyFnPointer`/`ClosureFnPointer`), collapsing `UntypedVal::i32_xor` to 6 bytes (`xor; mov; ret`) and boosting **`wasmi` `64.5% → 83.6%` (`5.12×` vs Clif)** and **`tokio/axum` `83.6% → 88.7%` (`1.02×` `async_plain`)**.
> - **Custom `#[link_section]`, `#[used]`, `cdylib`, & `proc-macro`:** Deduplicated custom ELF sections with `SHF_GNU_RETAIN`, fixed `SHF_WRITE` on `ReadOnlyDataWithRel` (`.init_array` relocations in `ruff`), and switched exported symbols from `SymbolScope::Linkage` (`STV_HIDDEN`) to `SymbolScope::Dynamic` (`STV_DEFAULT`) so `cdylib` `.so` exports work cleanly with `dlopen`/`dlsym`. Verified by `tests/link_section_cdylib_test.sh`.

### Additional Benchmarks

- **27-Crate `crates.io` Shootout (`serde_json`, `miniz_oxide`, `sha2`, `indexmap`, `regex-lite`):** Cold build `1.65 s` wall / `7.83 s` CPU (`1.46×` less CPU than LLVM `11.41 s`), `.text` cut `953 KB → 777 KB` (`−18.5%` vs `v0.2.0`, `−20.5%` vs Clif), `serde_json` **`2.45 ms`** (`7.56×` faster than Clif), `sha2_256` **`27.31 ms`**, `regex_lite` **`72.87 ms`** (`5.67×` faster than Cranelift!).
- **Standalone `#[no_std]` Compute & Scaling (`rust_01`, `rust_02`):** **`1.27×` geomean faster than LLVM 23 `-O3`** (`bench_fsm` `1.98×`, `bench_chash` `1.17×`, `bench_sort` `1.13×`, `bench_blackscholes` within `1.4%`) and **`18.1×` faster isolated backend compile** (`25.0 ms` vs LLVM `454 ms`).

---

## Architecture

```
rustc MIR (rustc_middle)
   │
   ▼
crates/rustc_codegen_ftlc/    (CodegenBackend plugin: librustc_codegen_ftlc.so)
   ├── lib.rs                 CodegenBackend impl, crate-wide CGU merge (<= 20,000), entry wrapper
   ├── abi.rs                 SysV AMD64 ABI, NoAlias/NonNull-gated deref_bytes/sret_size
   ├── mir_lower.rs           MIR → FTLC SSA IR, overflow-check elision, FRound, bb_fn_ptr, InlineAsm
   ├── array_simd.rs          General fixed-array [T; N] splat, elementwise & chain SIMD lowering
   ├── intrinsics_ext.rs      u128/i128, native V128/V256 SIMD, SSE2..AVX2 LLVM intrinsics
   ├── statics.rs             CTFE allocations, vtables (.data.rel.ro), #[used]/#[link_section], TLS
   └── allocator.rs           std global allocator shim
   │
   ▼  C ABI (capi/ftlc_backend_capi.{h,cpp})
build/libftlc_backend.so      (FTLC 0.5.7 IR optimizer + x86-64 codegen, post-inline devirt)
   │
   ▼  Raw code + globals + relocations + custom sections
crates/ftlc-sys/              (Dynamic loader + `object`-crate ELF64 ET_REL .o writer)
   │
   ▼
rust-lld / cc                 (Standard Rust linking into native PIE executables / cdylib / rlibs)
```

---

## Quickstart (Linux `x86_64`)

### 1. Prerequisites
- Linux `x86_64` with `rustc` nightly + `rustc-dev` & `llvm-tools` components (`rust-toolchain.toml` pins the expected components).
- [FTLC `0.5.7`](https://github.com/rysana-os/ftlc) binary (`ftlc`) and a local clone of `ftlc` source in `./ftlc`.

### 2. Build From Source
```bash
# Clone upstream ftlc 0.5.7 if not already present
git clone --depth 1 --branch 0.5.7 https://github.com/rysana-os/ftlc.git ftlc

# Patch ftlc for object-mode & compile libftlc_backend.so (0 DT_NEEDED, 0 %fs:)
FTLC_BIN=/path/to/ftlc bash capi/build_backend.sh

# Build the workspace (ftlc-sys, rustc_codegen_ftlc, cargo-ftlc 0.5.0)
cargo +nightly build --release --workspace
```

### 3. Compile Any Rust / Cargo Project with `cargo ftlc`
```bash
# 1-command drop-in Cargo wrapper (stock panic=unwind, auto-discovers .so files, LTO off, AVX2)
cargo ftlc build --release
cargo ftlc run --release
cargo ftlc test
cargo ftlc test --doc

# Overrides (optional)
FTLC_TARGET_CPU=x86-64 cargo ftlc build --release
FTLC_TOOLCHAIN=nightly cargo ftlc test --release

# Or invoke rustc directly:
export FTLC_SO="$(pwd)/target/release/librustc_codegen_ftlc.so"
rustc +nightly -Z codegen-backend="$FTLC_SO" -C opt-level=3 -C target-cpu=x86-64-v3 -C debuginfo=1 hello.rs
```

### 4. Run the Verification & Shootout Suites
```bash
# Full core + std + 5 flagship smoke checks + link_section/used/cdylib/proc-macro (0 DIFF)
bash scripts/run_all_tests.sh

# Individual 3-way shootouts (LLVM vs FTLC vs Cranelift)
bash scripts/run_shootout.sh
bash scripts/run_cargo_shootout.sh
bash scripts/run_ripgrep_shootout.sh
bash scripts/run_wasmi_shootout.sh
bash scripts/run_async_shootout.sh
bash scripts/run_simd_codecs_shootout.sh
bash scripts/run_graphics_shootout.sh
bash scripts/run_ruff_fd_shootout.sh
```

---

## Current Limitations & Roadmap (`v0.5.0`)

- **Targets:** Linux `x86_64` (`x86-64` and `x86-64-v3`, self-hosted `0 DT_NEEDED` / `0 %fs:`), Apple Silicon macOS (`aarch64-apple-darwin`, Mach-O), and Linux `aarch64` (`aarch64-unknown-linux-gnu`, ELF64) with full stock **`panic=unwind`** (`.eh_frame` + Itanium `.gcc_except_table` LSDA), `catch_unwind`, `Drop`-on-unwind, `#[should_panic]`, doctests, and opt-in `-C panic=abort`.
- **DWARF Debuginfo Scope:** Emits DWARF v4 `.debug_line`, `.debug_ranges`, `.debug_abbrev`, and `.debug_info` (`DW_TAG_compile_unit` + `DW_TAG_subprogram`) for line-level `gdb`/`addr2line`/`dwarfdump`/`RUST_BACKTRACE=1`. Local variable/type DIEs (`DW_TAG_variable`) are planned for a follow-up release.
- **Single-Threaded Default per `rustc` Process (`FTLC_CGU_JOBS` Opt-In):** The self-hosted `0 %fs:` Linux `x86_64` `libftlc_backend.so` keeps `Ftl::set_jobs(1)` and `ftlc_sys::Module` `!Send + !Sync`. Opt-in `fork()`-isolated multi-CGU compilation is available via `FTLC_CGU_JOBS=N` (default `1`, since Cargo already parallelizes across crates via separate `rustc` processes).
- **No Fat LTO:** Set `CARGO_PROFILE_RELEASE_LTO=off` (handled automatically by `cargo ftlc`) for workspaces specifying `lto = true`/`"fat"` (`thin_lto_supported` is disabled automatically).
- **Inline Assembly Policy:** Supports x86 (`syscall`, `lock cmpxchg16b`, `vmovdqa`, `cpuid`, `pause`, `sqrtss`/`sqrtsd`, `vfmadd*`, `vpcmpeqb`/`vpand`/`vpor`/`vpxor`/`vpmovmskb`, `cmov`/`div`) and AArch64 (`dmb`/`dsb`/`isb`/`yield`, `fsqrt`, `fmadd`, `frintn`, `cmeq.16b`, `and.16b`, `shrn.8b`, `mrs dit`) plus compiler barriers; panics loudly at compile time on unrecognized output `asm!` instead of silently miscompiling.
- **Known `v0.5.0` Follow-Up:** Investigate `flagship_graphics` compile time on Apple Silicon (`250s` at `-O3`, likely `tiny-skia`/`zune-jpeg` unrolled scalar lane IR), plus native NEON lowering for the scalarized `llvm.aarch64.neon.*` intrinsics, further `resvg`/`tiny-skia`/`image` vectorization, and DWARF variable/type DIEs.

---

## License

Dual-licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
