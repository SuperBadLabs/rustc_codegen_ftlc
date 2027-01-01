#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

OS="$(uname -s)"
ARCH="$(uname -m)"
if [[ "$OS" == "Darwin" ]]; then
    EXT="dylib"
    export PATH="$HOME/.cargo/bin:$PATH"
    TARGET="aarch64-apple-darwin"
    CPU="apple-m1"
elif [[ "$ARCH" == "aarch64" ]]; then
    EXT="so"
    TARGET="aarch64-unknown-linux-gnu"
    CPU="generic"
else
    EXT="so"
    TARGET="x86_64-unknown-linux-gnu"
    CPU="x86-64-v3"
fi
SO="$ROOT/target/release/librustc_codegen_ftlc.$EXT"
export FTLC_BACKEND_LIB="$ROOT/build/libftlc_backend.$EXT"
TMP="/tmp/rustc_codegen_ftlc_smoke_all"
mkdir -p "$TMP"

echo "============================================================"
echo "1. Core no_std ABI & language tests (tests/run_tests.sh)"
echo "============================================================"
bash tests/run_tests.sh

echo "============================================================"
echo "2. Full std + Wave 1/6 regression suite (tests/run_std_tests.sh)"
echo "============================================================"
bash tests/run_std_tests.sh

echo "============================================================"
echo "2b. Cross-ABI sret/HFA/i128/narrow-stack/varargs/TLS (tests/abi_a64.rs)"
echo "============================================================"
rustc +nightly --edition 2021 -C panic=abort -C opt-level=3 "$ROOT/tests/abi_a64.rs" -o "$TMP/abi_a64_llvm"
rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C panic=abort -C target-cpu="$CPU" -C opt-level=0 "$ROOT/tests/abi_a64.rs" -o "$TMP/abi_a64_o0"
rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C panic=abort -C target-cpu="$CPU" -C opt-level=3 "$ROOT/tests/abi_a64.rs" -o "$TMP/abi_a64_o3"
o_abi_l=$("$TMP/abi_a64_llvm")
o_abi_0=$("$TMP/abi_a64_o0")
o_abi_3=$("$TMP/abi_a64_o3")
echo "LLVM: $o_abi_l"
test "$o_abi_l" = "$o_abi_0" || { echo "FAIL: abi_a64 LLVM != FTLC -O0 ($o_abi_0)"; exit 1; }
test "$o_abi_l" = "$o_abi_3" || { echo "FAIL: abi_a64 LLVM != FTLC -O3 ($o_abi_3)"; exit 1; }
echo "--> PASS tests/abi_a64.rs (0 DIFF)"

echo "============================================================"
echo "3. Cargo flagship smoke verification (wasmi, async, codecs, graphics)"
echo "============================================================"
for ex in cargo_shootout flagship_wasmi flagship_async flagship_simd_codecs flagship_graphics; do
    echo "--> Building & running examples/$ex with FTLC (-O3)"
    (
        cd "$ROOT/examples/$ex"
        RUSTC_WRAPPER="" RUSTFLAGS="-Z codegen-backend=$SO -C target-cpu=$CPU -C panic=abort" \
            cargo +nightly run --release --target "$TARGET" --target-dir "$TMP/$ex" --quiet
    )
done

if [[ "$OS" == "Linux" && "$ARCH" == "x86_64" ]]; then
    echo "============================================================"
    echo "4. #[used], #[link_section], cdylib & proc-macro verification"
    echo "============================================================"
    bash tests/link_section_cdylib_test.sh
fi

echo "============================================================"
echo "5. cargo-ftlc CLI wrapper verification"
echo "============================================================"
"$ROOT/target/release/cargo-ftlc" --version
"$ROOT/target/release/cargo-ftlc" run --release \
    --manifest-path "$ROOT/examples/cargo_shootout/Cargo.toml" \
    --target-dir "$TMP/cargo_ftlc_cli" --quiet

echo "============================================================"
echo "6. DWARF v4 debuginfo & panic=unwind verification"
echo "============================================================"
UNWIND_TMP="$TMP/unwind_v4"
mkdir -p "$UNWIND_TMP"
for cfg in "o0:-C opt-level=0" "o3:-C opt-level=3" "o3_dbg1:-C opt-level=3 -C debuginfo=1"; do
    name="${cfg%%:*}"
    flags="${cfg#*:}"
    rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C panic=unwind -C target-cpu="$CPU" \
        $flags "$ROOT/tests/unwind_tests.rs" -o "$UNWIND_TMP/unwind_$name"
    "$UNWIND_TMP/unwind_$name" >/dev/null
    echo "--> PASS tests/unwind_tests.rs [$name]"
done
if [[ "$OS" == "Linux" ]]; then
    for sec in -wl -wf; do
        out="$(readelf "$sec" "$UNWIND_TMP/unwind_o3_dbg1" 2>&1)"
        if printf '%s\n' "$out" | grep -iE '^(readelf: )?(warning|error):'; then
            echo "ERROR: readelf $sec reported warnings/errors" >&2
            exit 1
        fi
        echo "--> PASS readelf $sec (exit 0, 0 warnings/errors)"
    done
else
    otool -l "$UNWIND_TMP/unwind_o3_dbg1" | grep -q '__eh_frame\|__unwind_info' && echo "--> PASS Mach-O unwind sections present"
fi
cat > "$UNWIND_TMP/should_panic_smoke.rs" <<'EOF'
#[test]
#[should_panic(expected = "boom")]
fn catches_explicit_panic() {
    panic!("boom!");
}
#[test]
#[should_panic(expected = "index out of bounds")]
fn catches_oob_panic() {
    let a = [1, 2, 3];
    let i = std::hint::black_box(5usize);
    let _ = a[i];
}
#[test]
#[should_panic(expected = "divide by zero")]
fn catches_div0_panic() {
    let d = std::hint::black_box(0i32);
    let _ = std::hint::black_box(42i32) / d;
}
EOF
rustc +nightly --edition 2021 --test -Z codegen-backend="$SO" -C panic=unwind -C opt-level=3 \
    -C target-cpu="$CPU" "$UNWIND_TMP/should_panic_smoke.rs" -o "$UNWIND_TMP/should_panic_smoke"
"$UNWIND_TMP/should_panic_smoke" --quiet
echo "--> PASS rustc --test #[should_panic] (-O3)"

echo "--> Building & running examples/cargo_shootout with host FTLC proc-macro (no --target)"
RUSTC_WRAPPER="" RUSTFLAGS="-Z codegen-backend=$SO -C target-cpu=$CPU" \
    cargo +nightly run --release --manifest-path "$ROOT/examples/cargo_shootout/Cargo.toml" \
    --target-dir "$TMP/host_proc_macro" --quiet

echo "============================================================"
echo "7. v0.5.2 regression suite (I8/I16 demand, nested DST, asm! thunks + .rlib)"
echo "============================================================"
V052_TMP="$TMP/v052"
mkdir -p "$V052_TMP"
rustc +nightly --edition 2021 -C opt-level=3 -C target-cpu="$CPU" "$ROOT/tests/v052_regression_tests.rs" -o "$V052_TMP/v052_llvm"
rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C opt-level=0 -C target-cpu="$CPU" "$ROOT/tests/v052_regression_tests.rs" -o "$V052_TMP/v052_o0"
rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C opt-level=3 -C target-cpu="$CPU" "$ROOT/tests/v052_regression_tests.rs" -o "$V052_TMP/v052_o3"
v_l=$("$V052_TMP/v052_llvm")
v_0=$("$V052_TMP/v052_o0")
v_3=$("$V052_TMP/v052_o3")
echo "LLVM: $v_l"
test "$v_l" = "$v_0" || { echo "FAIL: v052 LLVM != FTLC -O0 ($v_0)"; exit 1; }
test "$v_l" = "$v_3" || { echo "FAIL: v052 LLVM != FTLC -O3 ($v_3)"; exit 1; }
echo "--> PASS tests/v052_regression_tests.rs (0 DIFF)"

# Verify out-of-line asm! thunk survives .rlib archiving & cross-crate linking.
cat > "$V052_TMP/asm_rlib.rs" <<'EOF'
use std::arch::asm;

#[cfg(target_arch = "x86_64")]
#[inline(never)]
pub fn thunk_sum(mut acc: u64, n: u64, step: u64) -> u64 {
    unsafe {
        asm!(
            "2:",
            "add {acc}, {step}",
            "dec {n}",
            "jnz 2b",
            acc = inout(reg) acc,
            n = inout(reg) n => _,
            step = in(reg) step,
            options(pure, nomem, nostack),
        );
    }
    acc
}

#[cfg(target_arch = "aarch64")]
#[inline(never)]
pub fn thunk_sum(mut acc: u64, n: u64, step: u64) -> u64 {
    unsafe {
        asm!(
            "2:",
            "add {acc}, {acc}, {step}",
            "subs {n}, {n}, #1",
            "b.ne 2b",
            acc = inout(reg) acc,
            n = inout(reg) n => _,
            step = in(reg) step,
            options(pure, nomem, nostack),
        );
    }
    acc
}
EOF
cat > "$V052_TMP/asm_rlib_bin.rs" <<'EOF'
fn main() {
    let r = asm_rlib::thunk_sum(std::hint::black_box(11), std::hint::black_box(9), std::hint::black_box(7));
    println!("{r}");
}
EOF
rustc +nightly --edition 2021 --crate-type=rlib -C opt-level=3 -C target-cpu="$CPU" "$V052_TMP/asm_rlib.rs" -o "$V052_TMP/libasm_rlib_llvm.rlib"
rustc +nightly --edition 2021 -C opt-level=3 -C target-cpu="$CPU" --extern asm_rlib="$V052_TMP/libasm_rlib_llvm.rlib" "$V052_TMP/asm_rlib_bin.rs" -o "$V052_TMP/asm_rlib_bin_llvm"
rustc +nightly --edition 2021 --crate-type=rlib -Z codegen-backend="$SO" -C opt-level=3 -C target-cpu="$CPU" "$V052_TMP/asm_rlib.rs" -o "$V052_TMP/libasm_rlib_ftlc.rlib"
rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C opt-level=3 -C target-cpu="$CPU" --extern asm_rlib="$V052_TMP/libasm_rlib_ftlc.rlib" "$V052_TMP/asm_rlib_bin.rs" -o "$V052_TMP/asm_rlib_bin_ftlc"
r_l=$("$V052_TMP/asm_rlib_bin_llvm")
r_f=$("$V052_TMP/asm_rlib_bin_ftlc")
test "$r_l" = "$r_f" || { echo "FAIL: asm_rlib LLVM ($r_l) != FTLC ($r_f)"; exit 1; }
echo "--> PASS cross-crate .rlib inline-asm thunk link ($r_f, 0 DIFF)"

echo "============================================================"
echo "ALL TESTS & FLAGSHIP SMOKE CHECKS PASSED (0 DIFF)"
echo "============================================================"
