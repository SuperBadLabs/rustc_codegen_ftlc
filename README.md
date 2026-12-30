# `rustc_codegen_ftlc`

**An experimental, ultra-fast optimizing Rust (`rustc`) codegen backend powered by [FTLC](https://github.com/rysana-os/ftlc) `0.5.5`.**

`rustc_codegen_ftlc` compiles real-world Rust workspaces — **500+ unmodified `crates.io` crates** including **`BurntSushi/ripgrep`**, **`astral-sh/ruff` (253 crates)**, **`sharkdp/fd`**, **`tokio` + `hyper` + `axum`**, **`wasmi`**, **`blake3` / `lz4_flex` / `pulldown-cmark` / `simd-json`**, and **`resvg` / `tiny-skia` / `image`** — into native Linux `x86_64` ELF objects (`ET_REL`), `cdylib` shared libraries, and `proc-macro` consumers that link directly with standard `rust-lld` / `cc`.

It bridges the classic gap between **Cranelift** (fast compiles, slow optimized code) and **LLVM** (fast code, heavy compile CPU):

- **Runtime Performance (`v0.3.0`):** **`84.9%` geomean of LLVM 23 `-O3`** across 6 real-world domains (`1.18×` gap; **all-7 geomean `75.2%`**, **`+16.6 pts` vs `v0.2.0`!**) — **`90.2%` on `fd`**, **`88.7%` on `tokio`/`axum`** (`1.02×` on `async_plain`), **`86.7%` on `ripgrep`**, **`84.0%` on `ruff`** (`1.10×` on `ruff format`), **`83.6%` on `wasmi`** (`+19.1 pts` vs `v0.2.0`!), **`77.0%` on `simd/codecs`** (`1.03×` on `simd-json`, `1.09×` on `lz4_flex`), and **`36.1%` on `resvg`/`image`** (`svg` **`6.04×` faster** than `v0.2.0`, `jpg_resize` **`2.80×` faster**!) — **`4.09×` geomean faster than Cranelift `-O3`** (up to **`96.22×`** faster on `ripgrep -ic` Teddy!).
- **Compile Speed:** **`1.86×` geomean less cold build CPU** than LLVM 23 `-O3` (up to **`2.94×`** less on `ripgrep`, **`2.59×`** less on `resvg`/`image`, **`2.39×`** less on `wasmi`, and **`0.30 s`** incremental rebuilds on the 253-crate `ruff` monorepo — faster than both LLVM and Cranelift).
- **Correctness:** **`0 DIFF`** bit-for-bit output parity against LLVM 23 `-O3` across all 7 domains (including pixel-exact SVG/PNG/JPEG where Cranelift aborts with `SIGABRT`), **`2,046 / 2,046` (`100%`)** upstream unit & integration tests passing (`ripgrep` 1,366 + `ruff` 381 [`352` core 4-crate + `29` `ruff_python_literal`] + `fd` 299), **`0` stray `%zmm`/`vmovdqu64`** outside `blake3`'s upstream AVX-512 `.S`, and verified `#[used]`/`#[link_section]`/`SHF_GNU_RETAIN`, `cdylib` (`dlopen`), and `proc-macro` support.
- **Self-Contained Backend:** `libftlc_backend.so` (`4.0 MB`, `0 DT_NEEDED`, `0 %fs:`) is built by FTLC itself from a minimal object-mode patch on upstream `ftlc 0.5.5`.

---

## 7-Domain Flagship Benchmark Matrix (`v0.3.0`)

![7-Domain Flagship Matrix](docs/charts/rust_05_flagship_matrix.svg)

Measured on **AMD Ryzen 9 9950X3D (16C/32T)**, Ubuntu 24.04 `x86_64`, `rustc 1.103.0-nightly (543beefeb)`, FTLC `0.5.5`, `-C target-cpu=x86-64-v3 -C panic=abort`, `RUSTC_WRAPPER=""`, `CARGO_PROFILE_RELEASE_LTO=off` (offline, median of 3 builds / 5 runtime runs):

| Flagship Project (Crates) | Cold Build CPU: LLVM vs **FTLC** vs Clif | Build CPU vs LLVM | `.text` Size: LLVM / **FTLC** / Clif | Runtime vs **LLVM 23 `-O3`** (`v0.2 → v0.3`) | Runtime vs **Cranelift `-O3`** | Verification |
|---|---|---:|---|---:|---:|---|
| **`sharkdp/fd v10.5.2`** (48 crates, w/ C jemalloc) | `102.2s` vs **`85.1s`** vs `83.8s` | **`1.20×` less** (`0.80s` incr) | `2.53` / **`4.36`** (`−31%` vs Clif) / `6.34 MB` | **`90.2%`** (`1.11×` vs LLVM) | **`1.62×` faster** | `0 DIFF` • `299/299` tests |
| **`tokio + hyper + axum`** (51 crates) | `26.6s` vs **`17.1s`** vs `17.0s` | **`1.55×` less** | `0.84` / **`1.25`** (`−49%` vs Clif) / `2.44 MB` | **`88.7%`** (`83.6% → 88.7%`, `1.13×`) | **`1.74×` faster** | `0 DIFF` (30k HTTP + 50k tasks) |
| **`BurntSushi/ripgrep v16.0.0`** (40+ crates) | `43.9s` vs **`14.9s`** vs `14.5s` | **`2.94×` less** (`3.81s` wall) | `2.42` / **`4.33`** (`−34%` vs Clif) / `6.52 MB` | **`86.7%`** (`82.6% → 86.7%`, `1.15×`) | **`38.67×` faster** | `0 DIFF` • `1,366/1,366` tests |
| **`astral-sh/ruff v0.17.8`** (253 crates) | `420.7s` vs **`266.5s`** vs `255.5s` | **`1.58×` less** (`0.30s` incr) | `16.65` / **`33.99`** (`−36%` vs Clif) / `52.83 MB` | **`84.0%`** (`1.19×` vs LLVM) | **`3.41×` faster** | `0 DIFF` • `381/381` lib tests |
| **`wasmi v0.40.0`** (25 crates, WASM VM) | `32.1s` vs **`13.4s`** vs `11.7s` | **`2.39×` less** (`4.04s` wall) | `2.31` / **`3.70`** (`−43%` vs Clif) / `6.45 MB` | **`83.6%`** (`64.5% → 83.6%`, `1.20×`) | **`5.12×` faster** | `0 DIFF` (4 WASM kernels) |
| **`blake3 + lz4 + cmark + simd-json`** (55 crates) | `17.1s` vs **`11.8s`** vs `11.7s` | **`1.46×` less** (ties Clif) | `0.54` / **`0.70`** (`−42%` vs Clif) / `1.22 MB` | **`77.0%`** (`72.4% → 77.0%`, `1.30×`) | **`2.46×` faster** | `0 DIFF` (`blake3` AVX2 vs AVX-512) |
| **`resvg + tiny-skia + image`** (72 crates) | `79.3s` vs **`30.6s`** vs `26.4s` | **`2.59×` less** | `2.84` / **`5.22`** (`−47%` vs Clif) / `9.79 MB` | **`36.1%`** (`13.5% → 36.1%`, `2.77×`) | **Clif `SIGABRT`** | Bit-for-bit pixel `0 DIFF` |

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
build/libftlc_backend.so      (FTLC 0.5.5 IR optimizer + x86-64 codegen, post-inline devirt)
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
- [FTLC `0.5.5`](https://github.com/rysana-os/ftlc) binary (`ftlc`) and a local clone of `ftlc` source in `./ftlc`.

### 2. Build From Source
```bash
# Clone upstream ftlc 0.5.5 if not already present
git clone --depth 1 --branch 0.5.5 https://github.com/rysana-os/ftlc.git ftlc

# Patch ftlc for object-mode & compile libftlc_backend.so (0 DT_NEEDED, 0 %fs:)
FTLC_BIN=/path/to/ftlc bash capi/build_backend.sh

# Build the workspace (ftlc-sys, rustc_codegen_ftlc, cargo-ftlc 0.3.0)
cargo +nightly build --release --workspace
```

### 3. Compile Any Rust / Cargo Project with `cargo ftlc`
```bash
# 1-command drop-in Cargo wrapper (auto-discovers .so files, sets target/LTO/panic=abort/AVX2)
cargo ftlc build --release
cargo ftlc run --release
cargo ftlc test --release --lib

# Overrides (optional)
FTLC_TARGET_CPU=x86-64 cargo ftlc build --release
FTLC_TOOLCHAIN=nightly cargo ftlc test --release

# Or invoke rustc directly:
export FTLC_SO="$(pwd)/target/release/librustc_codegen_ftlc.so"
rustc +nightly -Z codegen-backend="$FTLC_SO" -C opt-level=3 -C target-cpu=x86-64-v3 -C panic=abort hello.rs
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

## Current Limitations & Roadmap (`v0.3.0`)

- **Target:** Linux `x86_64` (`x86-64` and `x86-64-v3`) with `-C panic=abort` (handled automatically by `cargo ftlc`). Note: doctests require `panic=unwind` and are skipped when testing with `--lib --tests`.
- **Single-Threaded per `rustc` Process:** The self-hosted `0 %fs:` `libftlc_backend.so` disables internal multi-threading (`Ftl::set_jobs(1)`) and keeps `ftlc_sys::Module` `!Send + !Sync`. Cargo still parallelizes cleanly across crates via separate `rustc` processes.
- **No Fat LTO:** Set `CARGO_PROFILE_RELEASE_LTO=off` (handled automatically by `cargo ftlc`) for workspaces specifying `lto = true`/`"fat"` (`thin_lto_supported` is disabled automatically).
- **No Unwinding / DWARF Debuginfo:** `panic=unwind` (`.eh_frame`) and DWARF debug info are not yet emitted.
- **Inline Assembly Policy:** Supports `syscall`, `lock cmpxchg16b`, `vmovdqa`, `cpuid`, `pause`, `sqrtss`/`sqrtsd`, `vfmadd*`, `vpcmpeqb`/`vpand`/`vpor`/`vpxor`/`vpmovmskb`, and compiler barriers; panics loudly at compile time on unrecognized output `asm!` instead of silently miscompiling.
- **Roadmap:** Linux & macOS `aarch64` via FTLC's ARM64 backend, further `resvg`/`tiny-skia`/`image` vectorization (`highp::gather`, `f32x16::save_to_u16x16`, `png::filter`), and DWARF/unwind support.

---

## License

Dual-licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
