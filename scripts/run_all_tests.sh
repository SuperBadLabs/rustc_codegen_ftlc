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
echo "6. DWARF v4 debuginfo & panic=unwind verification"
echo "============================================================"
UNWIND_TMP="$TMP/unwind_v4"
mkdir -p "$UNWIND_TMP"
for cfg in "o0:-C opt-level=0" "o3:-C opt-level=3" "o3_dbg1:-C opt-level=3 -C debuginfo=1"; do
    name="${cfg%%:*}"
    flags="${cfg#*:}"
    rustc +nightly --edition 2021 -Z codegen-backend="$SO" -C panic=unwind -C target-cpu=x86-64-v3 \
        $flags "$ROOT/tests/unwind_tests.rs" -o "$UNWIND_TMP/unwind_$name"
    "$UNWIND_TMP/unwind_$name" >/dev/null
    echo "--> PASS tests/unwind_tests.rs [$name]"
done
for sec in -wl -wf; do
    out="$(readelf "$sec" "$UNWIND_TMP/unwind_o3_dbg1" 2>&1)"
    if printf '%s\n' "$out" | grep -iE '^(readelf: )?(warning|error):'; then
        echo "ERROR: readelf $sec reported warnings/errors" >&2
        exit 1
    fi
    echo "--> PASS readelf $sec (exit 0, 0 warnings/errors)"
done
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
    -C target-cpu=x86-64-v3 "$UNWIND_TMP/should_panic_smoke.rs" -o "$UNWIND_TMP/should_panic_smoke"
"$UNWIND_TMP/should_panic_smoke" --quiet
echo "--> PASS rustc --test #[should_panic] (-O3)"

echo "--> Building & running examples/cargo_shootout with host FTLC proc-macro (no --target)"
RUSTC_WRAPPER="" RUSTFLAGS="-Z codegen-backend=$SO -C target-cpu=x86-64-v3" \
    cargo +nightly run --release --manifest-path "$ROOT/examples/cargo_shootout/Cargo.toml" \
    --target-dir "$TMP/host_proc_macro" --quiet

echo "============================================================"
echo "ALL TESTS & FLAGSHIP SMOKE CHECKS PASSED (0 DIFF)"
echo "============================================================"
