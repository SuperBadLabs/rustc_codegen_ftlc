#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "$(uname -s)" == "Darwin" ]]; then
    EXT="dylib"
    export PATH="$HOME/.cargo/bin:$PATH"
else
    EXT="so"
fi
FTLC_SO="$ROOT/target/release/librustc_codegen_ftlc.$EXT"
export FTLC_BACKEND_LIB="$ROOT/build/libftlc_backend.$EXT"

COMMON_FLAGS=(
    --edition=2021
    -C panic=abort
    -C link-arg=-lc
)

echo "==> Compiling tests/test_suite.rs across LLVM, Cranelift, and FTLC (O0 & O3)"
rustc +nightly "${COMMON_FLAGS[@]}" -C opt-level=3 "$ROOT/tests/test_suite.rs" -o /tmp/ts_llvm_o3
rustc +nightly "${COMMON_FLAGS[@]}" -Z codegen-backend=cranelift -C opt-level=3 "$ROOT/tests/test_suite.rs" -o /tmp/ts_clif_o3
rustc +nightly "${COMMON_FLAGS[@]}" -Z codegen-backend="$FTLC_SO" -C opt-level=0 "$ROOT/tests/test_suite.rs" -o /tmp/ts_ftlc_o0
rustc +nightly "${COMMON_FLAGS[@]}" -Z codegen-backend="$FTLC_SO" -C opt-level=3 "$ROOT/tests/test_suite.rs" -o /tmp/ts_ftlc_o3

OUT_LLVM=$(/tmp/ts_llvm_o3)
OUT_CLIF=$(/tmp/ts_clif_o3)
OUT_FTLC_O0=$(/tmp/ts_ftlc_o0)
OUT_FTLC_O3=$(/tmp/ts_ftlc_o3)

echo "LLVM -O3:      $OUT_LLVM"
echo "Cranelift -O3: $OUT_CLIF"
echo "FTLC -O0:      $OUT_FTLC_O0"
echo "FTLC -O3:      $OUT_FTLC_O3"

test "$OUT_LLVM" = "$OUT_CLIF"    || { echo "FAIL: LLVM != Cranelift"; exit 1; }
test "$OUT_LLVM" = "$OUT_FTLC_O0" || { echo "FAIL: LLVM != FTLC -O0"; exit 1; }
test "$OUT_LLVM" = "$OUT_FTLC_O3" || { echo "FAIL: LLVM != FTLC -O3"; exit 1; }
echo "ALL 4 BUILDS MATCH BIT-FOR-BIT (0 DIFF)!"
