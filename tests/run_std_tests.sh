#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "$(uname -s)" == "Darwin" ]]; then
    EXT="dylib"
    export PATH="$HOME/.cargo/bin:$PATH"
else
    EXT="so"
fi
SO="$ROOT/target/release/librustc_codegen_ftlc.$EXT"
export FTLC_BACKEND_LIB="$ROOT/build/libftlc_backend.$EXT"
OUT_DIR="/tmp/rustc_codegen_ftlc_std_tests"
mkdir -p "$OUT_DIR"

echo "==> Compiling tests/std_suite.rs across LLVM, Cranelift, and FTLC (O0 & O3)"
rustc +nightly -C panic=abort -C opt-level=3 "$ROOT/tests/std_suite.rs" -o "$OUT_DIR/std_llvm"
rustc +nightly -Z codegen-backend=cranelift -C panic=abort -C opt-level=3 "$ROOT/tests/std_suite.rs" -o "$OUT_DIR/std_clif"
rustc +nightly -Z codegen-backend="$SO" -C panic=abort -C opt-level=0 "$ROOT/tests/std_suite.rs" -o "$OUT_DIR/std_ftlc_o0"
rustc +nightly -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 "$ROOT/tests/std_suite.rs" -o "$OUT_DIR/std_ftlc_o3"

o_llvm=$("$OUT_DIR/std_llvm")
o_clif=$("$OUT_DIR/std_clif")
o_f0=$("$OUT_DIR/std_ftlc_o0")
o_f3=$("$OUT_DIR/std_ftlc_o3")

echo "LLVM -O3:      $o_llvm"
echo "Cranelift -O3: $o_clif"
echo "FTLC -O0:      $o_f0"
echo "FTLC -O3:      $o_f3"

if [[ "$o_llvm" == "$o_clif" && "$o_llvm" == "$o_f0" && "$o_llvm" == "$o_f3" ]]; then
    echo "ALL 4 STD BUILDS MATCH BIT-FOR-BIT (0 DIFF)!"
else
    echo "MISMATCH DETECTED!" >&2
    exit 1
fi
