# `rustc_codegen_ftlc` Roadmap (`v0.4.0` & `v0.5.0`)

This document captures the verified baseline through **`v0.4.0`** (DWARF v4 debuginfo + Itanium `panic=unwind`) and the actionable implementation blueprint for **`v0.5.0`** (`aarch64` Linux & Apple Silicon macOS).

```mermaid
flowchart LR
    V032["v0.3.2 (Shipped)\nLinux x86_64, panic=abort\n99.9% Top-1000 Build\n100% Top-200 Tests"]
    V040["v0.4.0–v0.4.2 (Shipped)\nDWARF v4 + .eh_frame + LSDA\npanic=unwind + FTLC 0.5.7"]
    V050["v0.5.0 (Implemented)\nFTLC arch/a64 object_mode\nELF64 AArch64 + Mach-O ARM64\nAAPCS64 ABI + NEON"]
    V100["v1.0.0: Ecosystem\nUpstream FTLC PRs, ThinLTO,\ncompiletest, Win64/WASM"]

    V032 --> V040
    V040 --> V050
    V050 --> V100
```

---

## 1. Shipped Baseline (`v0.1.0` → `v0.4.0`)

- **Latest release candidate:** **`v0.4.0`** (prior release: [`v0.3.2`](https://github.com/SuperBadLabs/rustc_codegen_ftlc/releases/tag/v0.3.2), commit `b2248c0` on `main`, CI `52767024163` ✅, Release `52791171074` ✅).
- **Self-contained backend:** `libftlc_backend.so` (`4.0 MB`, `DT_NEEDED == 0`, `%fs: == 0`), built from upstream `rysana-os/ftlc 0.5.7` + `patches/apply_backend_patch.py` (Patches #1–#21).

| Version | Key Deliverables | Headline Verified Metric |
|---|---|---|
| **`v0.1.0`** | Linux `x86_64` `ET_REL` backend, full `std`, 7 flagship workloads | `78.0%` 6-domain geomean of LLVM 23 `-O3`, `1.91×` less build CPU, `0 DIFF` |
| **`v0.2.0`** | Per-function `.text.<sym>` sections, `cargo-ftlc` CLI, CI/Release workflows | `−20%` to `−61%` `.text` size, `Ftl::set_jobs(1)` thread-safety hardening |
| **`v0.3.0`** | `NoAlias`/`NonNull`/cold metadata, overflow-check elision, `array_simd.rs`, `Op::FRound`, post-inline devirt, `#[used]`/`#[link_section]`/`cdylib`/`proc-macro` | `84.9%` 6-domain geomean (`svg` `6.04×`, `jpg_resize` `2.80×`, `wasmi` `83.6%`) |
| **`v0.3.1`** | Debug `Operand::RuntimeChecks` fix, `rotate_counted_loops` AVX2, opt-in `FTLC_CGU_JOBS=N` fork-isolated CGUs | `2,049 / 2,049` debug tests, `png` `−11.3%` (`45.66 ms`), `83.7%` 6-domain (`4.02×` vs Clif), `1.85×` less build CPU |
| **`v0.3.2`** | SysV `ByVal` stack ABI (Patch #19), `ftlc_emit_const` sign-ext + Patch #20 (`I32` `Sar`/`SDiv`/`SRem`), `WidePair`/128-bit tags/`SwitchInt`/`saturating_*`, BMI1/BMI2, SHA-NI, AES-NI, F16C, `0`-`%zmm` 512-bit decompositions | **`961 / 962` (`99.9%`)** Top-1,000 `-O3` builds (`100/100` Top 100, `83/83` `proc-macro`) · **`170 / 170` (`100.0%`)** Top-200 unit tests (`3,875` `#[test]` cases, `0` regressions) |
| **`v0.4.0`** | Zero-dep DWARF v4 (`.debug_line`/`.debug_ranges`/`.debug_abbrev`/`.debug_info`), decoupled `.eh_frame` CFI + Itanium LSDA (`.gcc_except_table`), `panic=unwind` / `catch_unwind` / `Drop`-on-unwind / `#[should_panic]` / doctests, `FTL2` fork protocol, Patch #21 (`EhEdge` side-map + leaf invoke inlining) & DFS `is_trivial_cleanup_bb` | **`249 / 249` (`100.0%`)** Top-250 `-O3` + **`83 / 83`** `proc-macro` builds · **`177 / 177` (`100.0%`)** Top-200 stock `panic=unwind` unit tests (**`4,086`** `#[test]` cases, **`+211`**, 7 newly unlocked crates, `0` regressions) · `cargo_shootout` `-O3` unwind ~**`+3.9%`** geomean vs abort |
| **`v0.4.1`** | Non-null aligned ZST local pointers (fixing FTLC-compiled host `serde_derive`), `take_eh_call` non-leaf invoke-site inlining propagation, `actions/checkout@v6` + `actions/cache@v5` (Node 24) | `serde_derive` no-`--target` **`0 DIFF`** · `cargo_shootout` unwind **`+2.9%`** geomean (`total_fns` `1,427 → 1,285`, `.eh_frame` `−6.7%`) · **`249/249`** Top-250 + **`177/177`** Top-200 (`4,086` tests, `0` regressions) |
| **`v0.4.2`** | Upstream `rysana-os/ftlc 0.5.5 → 0.5.7` upgrade (`ftlc_0.5.7_shared.patch`, `plain_atomic_access` rebase, `text_start` stub, Patch #20 retained) | `100%` hash parity vs `0.5.5` across 5 flagship suites (`DT_NEEDED == 0`, `%fs: == 0`) · **`249/249`** Top-250 (`16.3s`) + **`83/83`** `proc-macro` (`25.5s`) + **`177/177`** Top-200 (`4,086` tests, `66.9s`, `0` regressions) |
| **`v0.5.0`** | Native ARM64 support (`aarch64-apple-darwin` Mach-O & `aarch64-unknown-linux-gnu` ELF64), FTLC `arch/a64` object-mode patch, `target_vector_bits` `V256`/`V512` clamp, AAPCS64 ABI, AArch64 DWARF/CFI/compact-unwind/TLV, NEON/CRC32/inline-asm lowering, 3-target CI/Release matrix | **5/5** flagship suites **`0 DIFF`** vs LLVM `-O3` on Apple Silicon (`1.15×–1.34×` of LLVM, **`1.38×–5.96×` faster than Clif**; Clif `SIGABRT`s on `flagship_graphics`) · `abi_a64` + `unwind` + `cdylib` + `proc-macro` PASS · HeMan `x86_64` `DT_NEEDED == 0`, `%fs: == 0` |
| **`v0.5.1`** | Big-12 real-world project remediation (tagged `v0.5.1`, CI `53055454052` ✅ across all 3 legs) | **`12 / 12` (`100.0%`)** Big-12 builds (`3,537` crates; **`2.01×` cold wall**, **`1.94×` cold CPU**, `100.7 min` saved) · **`11 / 12`** pinned CLI runtime parity |
| **`v0.5.2`** | FTLC Patch #29 (`drop_undemanded_extensions` `Ty::I8`/`Ty::I16` `0xffffffffull` demand), nested DST `unsized_size_and_align` `fields.offset(last)` fix, general out-of-line `asm!` thunk emitter (`inline_asm.rs` → `CompiledModule.global_asm_object` on `x86_64` + `aarch64`), VAES `.256`/`.512` pure 128-bit lane decomposition | **`12 / 12` (`100.0%`)** Big-12 runtime parity (`biome` `10ms` vs LLVM `9ms`, `0 DIFF`) · **`359 / 359` (`100.0%`)** Top-500 stock `panic=unwind` tests (`crc` `6/6`, `p256` `40/40`, `memchr` `142/142`) · **`962 / 962` (`100.0%`)** Top-1,000 `-O3` builds (`zip 9.10.1` + `lzma-rust2 0.26.1` round-trip `0 DIFF`, `0` stray `%zmm`) |

---

## 2. Non-Negotiable Engineering Invariants

Every change in `v0.4.0`, `v0.5.0`, and beyond must preserve:

1. **Zero-dependency self-hosted backend:** `libftlc_backend.so` / `.dylib` must keep `DT_NEEDED == 0` and `%fs: == 0` (Linux), with `Ftl::set_jobs(1)` and `ftlc_sys::Module` `!Send + !Sync`.
2. **Zero crate-specific hacks & zero machine-specific paths** in tracked repository files.
3. **Target ISA discipline:** `MemCopy` alignment `<= 32` on `x86-64-v3`; `0` stray `%zmm` / `vmovdqu64` outside `blake3`'s upstream AVX-512 `.S`.
4. **FTLC `Inst` union invariant (`ftlc/src/ir/ir.h`):** `Inst::imm` and `Inst::callee` share a `union` — **never** write `i->imm` on `Op::Call` (use per-mask sentinel `Function*`s via `restrict_params |= 4` as in `capi/ftlc_backend_capi.cpp`).
5. **FTLC `Op::Const` sign-extension invariant (`ftlc/src/ir/util.h:23`):** `Op::Const` immediates for `I8`, `I16`, and `I32` must always be sign-extended to `i64` (`wrap_to(Ty, i64)`).
6. **Clean rebuilds:** Always wipe stale Cargo target directories after rebuilding `libftlc_backend.*` or `librustc_codegen_ftlc.*`.

---

## 3. `v0.4.0` — DWARF Debuginfo (`.debug_line`) & `panic=unwind` (`.eh_frame` + Itanium LSDA)

> **Status: Implemented in `v0.4.0`** (using a zero-dependency custom DWARF v4 & Itanium EH/LSDA writer in `crates/ftlc-sys/src/dwarf_eh.rs` instead of adding `gimli`).

**Goal:** Eliminate the biggest remaining ergonomics gap in `v0.3.2` (`-C panic=abort`, `-Z panic-abort-tests`, and missing source line numbers in backtraces/profilers) so stock `cargo test`, `#[should_panic]`, `std::panic::catch_unwind`, doctests, and `RUST_BACKTRACE=1` work out of the box.

FTLC `0.5.7`'s `src/arch/x64/codegen.cpp` **already computes `out_.dbg` (`FuncDebug`)** with callee-saved register DWARF IDs, stack frame offsets, and instruction line records.

### Phase 4A: DWARF Line Tables (`-C debuginfo=line-tables-only` / `1` / `2`)
- **Files to touch:**
  - `capi/ftlc_backend_capi.h`, `capi/ftlc_backend_capi.cpp`
  - `patches/apply_backend_patch.py`
  - `crates/ftlc-sys/src/lib.rs`, `crates/ftlc-sys/src/obj_writer.rs`
  - `crates/rustc_codegen_ftlc/src/mir_lower.rs`
- **Tasks:**
  1. When `tcx.sess.opts.debuginfo != DebugInfo::None`, resolve `(file_id, line, col)` from `mir.source_info(span)` and attach source-location metadata to emitted FTLC `Inst`s through the C API.
  2. Export FTLC's compiled `FuncDebug` line records `(code_offset, file_id, line)` in `FtlcObjResult`.
  3. Add `gimli` (`write` feature only) to `ftlc-sys` and emit standard DWARF v4/v5 `.debug_line` + minimal `.debug_info` / `.debug_abbrev` compilation units inside `crates/ftlc-sys/src/obj_writer.rs`.
  4. Verify `debuginfo=0` incurs zero overhead and zero emitted `.debug_*` sections.
- **Verification Gate:**
  - `RUST_BACKTRACE=1` reports accurate `file:line` across FTLC frames.
  - `addr2line`, `objdump -d -l`, and `gdb` resolve function names and source lines cleanly.
  - Zero measurable compile-time regression at `-C debuginfo=0`.

### Phase 4B: `.eh_frame` CFI & Frame Unwinding
- **Files to touch:**
  - `patches/apply_backend_patch.py`
  - `capi/ftlc_backend_capi.h`, `capi/ftlc_backend_capi.cpp`
  - `crates/ftlc-sys/src/lib.rs`, `crates/ftlc-sys/src/obj_writer.rs`
- **Tasks:**
  1. Export `FuncDebug::saves` (callee-saved register DWARF register numbers, stack frame size, `omit_fp_` / CFA rule delta, and prologue end offset) through `FtlcObjResult`.
  2. Emit `.eh_frame` CIE (x86-64 System V, including `zPLR` augmentation referencing `rust_eh_personality` when a function has an LSDA) and per-function FDEs via `gimli::write::FrameTable` in `obj_writer.rs`.
- **Verification Gate:**
  - `readelf --debug-dump=frames` validates every CIE/FDE cleanly with zero warnings.
  - `std::backtrace::Backtrace::force_capture()` unwinds accurately across mixed FTLC + LLVM frames (both framed and `omit_fp_` leaf/non-leaf functions).

### Phase 4C: `panic=unwind`, Landing Pads, `.gcc_except_table` & Real `catch_unwind`
- **Files to touch:**
  - `patches/apply_backend_patch.py`
  - `capi/ftlc_backend_capi.h`, `capi/ftlc_backend_capi.cpp`
  - `crates/ftlc-sys/src/obj_writer.rs`
  - `crates/rustc_codegen_ftlc/src/mir_lower.rs`
  - `crates/cargo-ftlc/src/main.rs`
  - `tests/` (add `unwind_suite.rs` covering `#[should_panic]`, `Drop` order during unwind, nested `catch_unwind`, and mixed LLVM↔FTLC unwinding)
- **Tasks:**
  1. Record call-site PC intervals `(call_start, call_len, lp_offset, action_idx)` in FTLC codegen for `Op::Call` instructions lowered from `TerminatorKind::Call { unwind: UnwindAction::Cleanup(bb), .. }`, exported via `FtlcObjResult`.
  2. Emit `.gcc_except_table.<sym>` (Itanium LSDA) per function with landing pads; link FDEs to their LSDA via `R_X86_64_PC32` / `PC64` relocations.
  3. At landing pad entry, capture the exception object pointer from `RAX` and selector from `RDX`; lower `TerminatorKind::UnwindResume` to `_Unwind_Resume(exc_ptr)`.
  4. Replace the `panic=abort` stub for `core::intrinsics::catch_unwind` with a real landing pad + `rust_eh_personality` catch-all action.
  5. Update `cargo-ftlc` to honor the user's panic strategy instead of forcing `-C panic=abort` / `-Z panic-abort-tests` (retaining opt-in `--panic-abort`).
- **Exit Gates (`v0.4.0`):**
  - Stock `cargo test` (no `-C panic=abort`, no `-Z panic-abort-tests`) passes **`100%`** on `#[should_panic]`, `catch_unwind`, `Drop`-on-unwind, doctests, `ripgrep` (`1,366+`), `fd` (`299+`), and `ruff` (`384+`).
  - Re-run Top-200 `crates.io` unit-test sweep without `-C panic=abort` — lifting the `30` `TEST_LLVM_BASELINE_FAIL` crates caused by `panic=abort`.
  - `bash scripts/run_all_tests.sh` remains `0 DIFF` with `DT_NEEDED == 0` and `%fs: == 0`.

---

## 4. `v0.5.0` — Multi-Architecture: `aarch64-unknown-linux-gnu` & `aarch64-apple-darwin` (Apple Silicon macOS)

**Goal:** Run `rustc_codegen_ftlc` natively on **Apple Silicon macOS** and **Linux ARM64** (Graviton/Ampere) with native NEON acceleration, building on FTLC `0.5.7`'s existing ARM64 backend (`src/arch/a64/codegen.cpp`, `src/arch/a64/a64_asm.h`, `src/ir/neon_vops.h`).

### Phase 5A: FTLC `arch/a64` Object-Mode Patch & Dual-Arch C API
- **Files to touch:**
  - `patches/apply_backend_patch.py`
  - `capi/ftlc_backend_unity.cpp`, `capi/ftlc_backend_capi.h`, `capi/ftlc_backend_capi.cpp`
  - `capi/build_backend.sh`
- **Tasks:**
  1. Mirror the `object_mode` patch into `src/arch/a64/codegen.cpp`:
     - `Executable::finish_image()` returning ARM64 machine code + typed relocation kinds.
     - Indirect call sentinel via `blr x16`, preserving `restrict_params |= 4` stack-`ByVal` semantics via per-mask sentinel `Function*`s (never touching `Inst::imm`).
     - Preserve `Op::CallHi` (`x1` / `d1`) adjacency.
     - Emit relocations for `CALL26` (`bl`), `ADR_PREL_PG_HI21` + `ADD_ABS_LO12_NC`, `ADR_GOT_PAGE` + `LD64_GOT_LO12_NC`, Linux `TLSDESC`, and macOS `ARM64_RELOC_TLVP_LOAD_PAGE21` / `PAGEOFF12`.
  2. Support building `libftlc_backend.so` (Linux `aarch64`) and `libftlc_backend.dylib` (macOS `arm64`) in `capi/build_backend.sh` (handling platform linker/dynamic-loader naming cleanly).
- **Verification Gate:**
  - `capi/build_backend.sh` succeeds cleanly on both Linux `aarch64` and macOS `arm64`.
  - C-level `smoke_libc` test passes on both targets (`direct`, `indirect`, `ByVal`, TLS).

### Phase 5B: Multi-Format `obj_writer.rs` (ELF64 AArch64 + Mach-O ARM64)
- **Files to touch:**
  - `crates/ftlc-sys/src/lib.rs`, `crates/ftlc-sys/src/obj_writer.rs`
- **Tasks:**
  1. Parameterize `write_object` by `(BinaryFormat, Architecture)`:
     - **`aarch64-unknown-linux-gnu`:** `BinaryFormat::Elf`, `Architecture::Aarch64`, `R_AARCH64_*`, per-function `.text.<sym>` with `SHF_GNU_RETAIN` for `#[used]`, `.eh_frame`.
     - **`aarch64-apple-darwin`:** `BinaryFormat::MachO`, `Architecture::Aarch64`, leading `_` symbol prefix, `__TEXT,__text`, `__DATA_CONST,__const`, `__DATA,__thread_vars`, `ARM64_RELOC_*`, `__TEXT,__eh_frame` (and compact unwind evaluation).
  2. Update `ftlc-sys` dynamic loader to resolve `.dylib` on macOS and `.so` on Linux.
- **Verification Gate:**
  - Object files pass `readelf` / `llvm-objdump` / `otool -hv -r` validation and link cleanly with system `ld` / `lld` / Apple `ld64`.

### Phase 5C: AAPCS64 ABI, NEON Intrinsics & Multi-OS CI/Release
- **Files to touch:**
  - `crates/rustc_codegen_ftlc/src/abi.rs`
  - `crates/rustc_codegen_ftlc/src/mir_lower.rs`
  - `crates/rustc_codegen_ftlc/src/intrinsics_ext.rs`
  - `crates/rustc_codegen_ftlc/src/array_simd.rs`
  - `crates/rustc_codegen_ftlc/src/lib.rs`
  - `crates/cargo-ftlc/src/main.rs`
  - `.github/workflows/ci.yml`, `.github/workflows/release.yml`
- **Tasks:**
  1. Parameterize `abi.rs` by `tcx.sess.target.arch` and `target.os`:
     - AAPCS64: `x0..x7` GPRs, `v0..v7` FP/SIMD, `x8` indirect `sret`, HFA `f32`/`f64` aggregates (up to 4 registers), `ByVal` stack args, and `i128` alignment differences between Linux AAPCS64 (16-byte aligned reg pair) and Apple Darwin AAPCS64.
     - Verify `proc-macro` and `cdylib` cross-boundary calls with LLVM-compiled `rustc` on Apple Silicon.
  2. Lower `core::arch::aarch64` NEON intrinsics (`vld1q`, `vqtbl1q`, `vceqq`, `vmaxvq`, `vaddvq`, `pmull`, `vaeseq`/`vaesdq`, `vsha256*`, etc.) via FTLC's `src/ir/neon_vops.h` `Op::VOp`.
  3. Port `array_simd.rs` to 128-bit NEON vectors.
  4. Expand `cargo-ftlc` target detection (no hardcoded `x86-64-v3` on ARM64) and expand GitHub Actions CI & Release matrices with `macos-14` (`aarch64-apple-darwin`) and `ubuntu-24.04-arm` (`aarch64-unknown-linux-gnu`) alongside `ubuntu-24.04` (`x86_64-unknown-linux-gnu`).
- **Exit Gates (`v0.5.0`):**
  - `0 DIFF` on `tests/run_tests.sh`, `tests/run_std_tests.sh`, `tests/link_section_cdylib_test.sh`, and `v0.4.0` unwind suite on **both** `aarch64-apple-darwin` and `aarch64-unknown-linux-gnu`.
  - Native flagship shootouts (`ripgrep`, `fd`, `ruff`, `wasmi`, `tokio`/`axum`, `simd`/`codecs`, `resvg`/`image`) pass `0 DIFF` vs LLVM `-O3` on Apple Silicon with native NEON emission verified.
  - All 3 platform release tarballs published via GitHub Actions.

---

## 5. Also Tracked (`v1.0.0` Horizon & Maintenance)

- **`resvg`/`tiny-skia` vectorization:** Vectorize `highp::gather` and `f32x16::save_to_u16x16` to push `resvg`/`image` from `37.9%` → `>= 70%` of LLVM 23 `-O3`.
- **General inline-asm fallback:** ~~Handle multi-instruction register-loop `asm!` blocks (starting with `zip-9.10.1` / `lzma-rust2`'s `decode_direct_bits_x86_64` — the sole remaining crate out of `962` Top-1,000 `crates.io` crates).~~ *(Done in `v0.5.2`: `crates/rustc_codegen_ftlc/src/inline_asm.rs` out-of-line thunk emitter via `CompiledModule.global_asm_object` on `x86_64` and `aarch64`.)*
- **CI hygiene:** ~~Upgrade `actions/checkout` and `actions/cache` to resolve GitHub Actions' Node.js 20 deprecation warning.~~ *(Done in `v0.4.1`: `actions/checkout@v6`, `actions/cache@v5`.)*
- **Upstream FTLC integration:** Upstream `object_mode` + Patch #20 (`src/ir/util.h` narrow `I32` `Sar`/`SDiv`/`SRem` constant folding) to `rysana-os/ftlc`.
- **Longer term (`v1.0.0`):** Cross-crate FTLC ThinLTO IR cache in `.rlib` metadata, `rustc` `compiletest` run-pass conformance tracking, and `x86_64-pc-windows-msvc` (COFF) / `wasm32` evaluation.
