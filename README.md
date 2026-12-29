# `rustc_codegen_ftlc`

**An experimental, ultra-fast optimizing Rust (`rustc`) codegen backend powered by [FTLC](https://github.com/rysana-os/ftlc) `0.5.5`.**

`rustc_codegen_ftlc` compiles real-world Rust workspaces — **500+ unmodified `crates.io` crates** including **`BurntSushi/ripgrep`**, **`astral-sh/ruff` (253 crates)**, **`sharkdp/fd`**, **`tokio` + `hyper` + `axum`**, **`wasmi`**, **`blake3` / `lz4_flex` / `pulldown-cmark` / `simd-json`**, and **`resvg` / `tiny-skia` / `image`** — into native Linux `x86_64` ELF objects (`ET_REL`) that link directly with standard `rust-lld` / `cc`.

It bridges the classic gap between **Cranelift** (fast compiles, slow optimized code) and **LLVM** (fast code, heavy compile CPU):

- **Runtime Performance:** **`78.0%` geomean of LLVM 23 `-O3`** across 6 real-world domains (`85.4%` on `ripgrep` & `fd`, `83.6%` on `tokio`/`axum`, `79.3%` on `ruff`, up to `96.5%` on `memchr` AVX2) — **`3.73×` geomean faster than Cranelift `-O3`** (up to **`37.85×`** faster on `ripgrep`!).
- **Compile Speed:** **`1.91×` geomean less cold build CPU** than LLVM 23 `-O3` (up to **`3.00×`** less on `ripgrep`, **`2.67×`** less on `resvg`/`image`, **`2.58×`** less on `wasmi`, and **`0.30 s`** incremental rebuilds on the 253-crate `ruff` monorepo — faster than both LLVM and Cranelift).
- **Correctness:** **`0 DIFF`** bit-for-bit output parity against LLVM 23 `-O3` across all 7 domains (including pixel-exact SVG/PNG/JPEG where Cranelift aborts with `SIGABRT`) and **`1,310 / 1,310` (`100%`)** upstream unit tests passing (`ripgrep` 815 + `ruff` 325 + `fd` 170).
- **Self-Contained Backend:** `libftlc_backend.so` (`4.0 MB`, `0 DT_NEEDED`, `0 %fs:`) is built by FTLC itself from a ~100-line object-mode patch on upstream `ftlc 0.5.5`.

---

## 7-Domain Flagship Benchmark Matrix

![7-Domain Flagship Matrix](docs/charts/rust_05_flagship_matrix.svg)

Measured on **AMD Ryzen 9 9950X3D (16C/32T)**, Ubuntu 24.04 `x86_64`, `rustc 1.103.0-nightly (543beefeb)`, FTLC `0.5.5`, `-C target-cpu=x86-64-v3 -C panic=abort`, `RUSTC_WRAPPER=""`, `CARGO_PROFILE_RELEASE_LTO=off` (offline, median of 3 builds / 5+ runtime runs):

| Flagship Project (Crates) | Cold Build CPU: LLVM vs **FTLC** vs Clif | Build CPU vs LLVM | `.text` Size: LLVM / **FTLC** / Clif | Runtime vs **LLVM 23 `-O3`** | Runtime vs **Cranelift `-O3`** | Verification |
|---|---|---:|---|---:|---:|---|
| **`BurntSushi/ripgrep v16.0.0`** (40+ crates) | `43.6s` vs **`14.6s`** vs `14.4s` | **`2.99×` less** (`3.55s` wall) | `2.42` / **`4.39`** (`−33%` vs Clif) / `6.52 MB` | **`82.6%`** (`1.21×` gap) | **`42.98×` faster** | `0 DIFF` • `815/815` tests |
| **`sharkdp/fd v10.5.2`** (48 crates, w/ C jemalloc) | `102.0s` vs **`84.3s`** vs `83.8s` | **`1.21×` less** (`0.73s` incr) | `2.53` / **`4.43`** (`−30%` vs Clif) / `6.34 MB` | **`96.1%`** (`1.04×` gap) | **`1.66×` faster** | `0 DIFF` • `170/170` tests |
| **`tokio + hyper + axum`** (51 crates) | `26.5s` vs **`16.9s`** vs `17.0s` | **`1.57×` less** (beats Clif) | `0.84` / **`2.27`** (`−7%` vs Clif) / `2.44 MB` | **`83.6%`** (`1.20×` gap) | **`1.54×` faster** | `0 DIFF` (30k HTTP + 50k tasks) |
| **`astral-sh/ruff v0.17.8`** (253 crates) | `422.5s` vs **`260.6s`** vs `253.1s` | **`1.62×` less** (`0.31s` incr) | `16.65` / **`34.37`** (`−35%` vs Clif) / `52.83 MB` | **`84.0%`** (`1.19×` gap) | **`3.23×` faster** | `0 DIFF` • `325/325` tests |
| **`blake3 + lz4 + cmark + simd-json`** (55 crates) | `16.9s` vs **`11.7s`** vs `11.9s` | **`1.44×` less** (beats Clif) | `0.54` / **`1.08`** (`−11%` vs Clif) / `1.22 MB` | **`72.4%`** (`1.38×` gap) | **`2.33×` faster** | `0 DIFF` (`blake3` AVX2 vs AVX-512) |
| **`wasmi v0.40.0`** (25 crates, WASM VM) | `31.9s` vs **`12.3s`** vs `11.7s` | **`2.58×` less** (`1.75×` wall) | `2.31` / **`5.47`** (`−15%` vs Clif) / `6.45 MB` | **`64.5%`** (`1.55×` gap) | **`4.02×` faster** | `0 DIFF` (4 WASM kernels) |
| **`resvg + tiny-skia + image`** (72 crates) | `79.9s` vs **`29.9s`** vs `26.9s` | **`2.67×` less** | `2.84` / **`5.93`** (`−39%` vs Clif) / `9.79 MB` | `13.5%` (`7.41×` gap) | **Clif `SIGABRT`** | Bit-for-bit pixel `0 DIFF` |

> **`v0.2.0` Per-Function ELF Sections (`.text.<sym>` + ICF Aliasing):** Splitting each function into its own `.text.<sym>` section for `rust-lld --gc-sections` cut FTLC `.text` size dramatically vs `v0.1.0` — **`resvg`/`image` `−60.6%`** (`15.04 → 5.93 MB`), **`ruff` `−21.3%`** (`43.67 → 34.37 MB`), **`ripgrep` `−20.7%`** (`5.54 → 4.39 MB`), and **`fd` `−16.9%`** (`5.33 → 4.43 MB`) — making FTLC **30–40% smaller than Cranelift** across all major apps while improving L1 instruction-cache locality (`fd` jumped `85.4% → 96.1%`, `ruff` jumped `79.3% → 84.0%` of LLVM 23 `-O3`!).

### Additional Benchmarks

- **Standalone `#[no_std]` Compute & Scaling (`rust_01`, `rust_02`):** **`1.27×` geomean faster than LLVM 23 `-O3`** (`bench_fsm` `1.98×`, `bench_chash` `1.17×`, `bench_sort` `1.13×`, `bench_blackscholes` within `1.4%`) and **`18.1×` faster isolated backend compile** (`25.0 ms` vs LLVM `454 ms`) with **`2.15×` smaller `.text`**.
- **27-Crate `crates.io` Shootout (`serde_json`, `miniz_oxide`, `sha2`, `indexmap`, `regex-lite`):** Fastest cold build (`1.64 s` wall / `7.85 s` CPU), `3.29×` faster runtime than Cranelift `-O3`, within `7.6%` of LLVM 23 `-O3` on `sha2`.

---

## Architecture

```
rustc MIR (rustc_middle)
   │
   ▼
crates/rustc_codegen_ftlc/    (CodegenBackend plugin: librustc_codegen_ftlc.so)
   ├── lib.rs                 CodegenBackend impl, crate-wide CGU merge, entry wrapper
   ├── abi.rs                 SysV AMD64 ABI (Direct, Pair, Cast float/int, Indirect sret)
   ├── mir_lower.rs           MIR → FTLC SSA IR, const-SIMD pre-pass, InlineAsm, intrinsics
   ├── intrinsics_ext.rs      u128/i128, native V128/V256 SIMD, SSE2..AVX2 LLVM intrinsics
   ├── statics.rs             CTFE allocations, vtables (.data.rel.ro), Initial-Exec TLS
   └── allocator.rs           std global allocator shim
   │
   ▼  C ABI (capi/ftlc_backend_capi.{h,cpp})
build/libftlc_backend.so      (FTLC 0.5.5 IR optimizer + x86-64 codegen, patched via patches/)
   │
   ▼  Raw code + globals + relocations
crates/ftlc-sys/              (Dynamic loader + `object`-crate ELF64 ET_REL .o writer)
   │
   ▼
rust-lld / cc                 (Standard Rust linking into native PIE executables / rlibs)
```

---

## Quickstart (Linux `x86_64`)

### 1. Prerequisites
- Linux `x86_64` with `rustc` nightly + `rustc-dev` & `llvm-tools` components (`rust-toolchain.toml` pins the expected components).
- [FTLC `0.5.5`](https://github.com/rysana-os/ftlc) binary (`ftlc`) and a local clone of `ftlc` source in `./ftlc`.

### 2. Install Prebuilt Release or Build From Source

**Option A — Prebuilt Linux `x86_64` tarball (`v0.2.0+`):**
```bash
tar -xzf rustc_codegen_ftlc-v0.2.0-x86_64-unknown-linux-gnu.tar.gz
export PATH="$PWD/rustc_codegen_ftlc-v0.2.0-x86_64-unknown-linux-gnu/bin:$PATH"
cargo ftlc --version
```

**Option B — Build from source:**
```bash
# Clone upstream ftlc 0.5.5 if not already present
git clone --depth 1 --branch 0.5.5 https://github.com/rysana-os/ftlc.git ftlc

# Patch ftlc for object-mode & compile libftlc_backend.so (0 DT_NEEDED)
FTLC_BIN=/path/to/ftlc bash capi/build_backend.sh

# Build the workspace (ftlc-sys, rustc_codegen_ftlc, cargo-ftlc)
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
# Full core + std + 5 flagship smoke checks (0 DIFF)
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

## Current Limitations & Roadmap (`v0.2.0`)

- **Target:** Linux `x86_64` (`x86-64` and `x86-64-v3`) with `-C panic=abort` (handled automatically by `cargo ftlc`).
- **Single-Threaded per `rustc` Process:** The self-hosted `0 %fs:` `libftlc_backend.so` disables internal multi-threading (`Ftl::set_jobs(1)`) and keeps `ftlc_sys::Module` `!Send + !Sync`. Cargo still parallelizes cleanly across crates via separate `rustc` processes.
- **No Fat LTO:** Set `CARGO_PROFILE_RELEASE_LTO=off` (handled automatically by `cargo ftlc`) for workspaces specifying `lto = true`/`"fat"` (`thin_lto_supported` is disabled automatically).
- **No Unwinding / DWARF Debuginfo:** `panic=unwind` (`.eh_frame`) and DWARF debug info are not yet emitted.
- **Inline Assembly Policy:** Supports `syscall`, `lock cmpxchg16b`, `vmovdqa`, `cpuid`, `pause`, `sqrtss`/`sqrtsd`, `vfmadd*`, `vpcmpeqb`/`vpand`/`vpor`/`vpxor`/`vpmovmskb`, and compiler barriers; panics loudly at compile time on unrecognized output `asm!` instead of silently miscompiling.
- **Roadmap:** Linux & macOS `aarch64` via FTLC's ARM64 backend, scalar pixel-loop vectorization (`resvg`/`image`), and DWARF/unwind support.

---

## License

Dual-licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
