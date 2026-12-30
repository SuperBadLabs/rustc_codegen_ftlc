#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "============================================================"
echo "1. Core no_std ABI & language tests (tests/run_tests.sh)"
echo "============================================================"
bash tests/run_tests.sh

echo "============================================================"
echo "2. Full std + Wave 1/6 regression suite (tests/run_std_tests.sh)"
echo "============================================================"
bash tests/run_std_tests.sh

echo "============================================================"
echo "3. Cargo flagship smoke verification (wasmi, async, codecs, graphics)"
echo "============================================================"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
TARGET="x86_64-unknown-linux-gnu"
TMP="/tmp/rustc_codegen_ftlc_smoke_all"
mkdir -p "$TMP"

for ex in cargo_shootout flagship_wasmi flagship_async flagship_simd_codecs flagship_graphics; do
    echo "--> Building & running examples/$ex with FTLC (-O3)"
    (
        cd "$ROOT/examples/$ex"
        RUSTC_WRAPPER="" RUSTFLAGS="-Z codegen-backend=$SO -C target-cpu=x86-64-v3 -C panic=abort" \
            cargo +nightly run --release --target "$TARGET" --target-dir "$TMP/$ex" --quiet
    )
done

echo "============================================================"
echo "4. #[used], #[link_section], cdylib & proc-macro verification"
echo "============================================================"
bash tests/link_section_cdylib_test.sh

echo "============================================================"
echo "5. cargo-ftlc CLI wrapper verification"
echo "============================================================"
"$ROOT/target/release/cargo-ftlc" --version
"$ROOT/target/release/cargo-ftlc" run --release \
    --manifest-path "$ROOT/examples/cargo_shootout/Cargo.toml" \
    --target-dir "$TMP/cargo_ftlc_cli" --quiet

echo "============================================================"
echo "ALL TESTS & FLAGSHIP SMOKE CHECKS PASSED (0 DIFF)"
echo "============================================================"
