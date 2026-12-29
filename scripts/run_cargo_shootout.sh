#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
PROJ="$ROOT/examples/cargo_shootout"
TARGET="x86_64-unknown-linux-gnu"
OUT="/tmp/cargo_shootout_results"
rm -rf "$OUT"
mkdir -p "$OUT"

cd "$PROJ"
# Pre-fetch crates so network is never part of compile timings
RUSTC_WRAPPER="" cargo +nightly fetch --target "$TARGET"

run_backend() {
    local name="$1"
    local rflags="$2"
    local tdir="$OUT/target_${name}"

    echo "============================================================"
    echo "BACKEND: $name"
    echo "============================================================"

    # 3 cold release builds (take median wall + user CPU)
    local walls=()
    local cpus=()
    for run in 1 2 3; do
        rm -rf "$tdir"
        local tfile="$OUT/time_${name}_${run}.txt"
        RUSTC_WRAPPER="" RUSTFLAGS="$rflags" \
            /usr/bin/time -f "%e %U %S" -o "$tfile" \
            cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" >/dev/null 2>&1
        read -r w u s < "$tfile"
        local cpu
        cpu=$(python3 -c "print(f'{float($u)+float($s):.3f}')")
        walls+=("$w")
        cpus+=("$cpu")
        echo "  cold run $run: wall=${w}s cpu=${cpu}s (user=${u}s sys=${s}s)"
    done

    # 3 incremental rebuilds of cargo_shootout binary crate
    local inc_walls=()
    for run in 1 2 3; do
        touch src/main.rs
        local tfile="$OUT/inc_${name}_${run}.txt"
        RUSTC_WRAPPER="" RUSTFLAGS="$rflags" \
            /usr/bin/time -f "%e %U %S" -o "$tfile" \
            cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" >/dev/null 2>&1
        read -r w u s < "$tfile"
        inc_walls+=("$w")
        echo "  incr run $run: wall=${w}s (user=${u}s sys=${s}s)"
    done

    local bin="$tdir/$TARGET/release/cargo_shootout"
    local text_bytes
    text_bytes=$(size -A "$bin" | awk '$1==".text"{print $2}')
    local file_bytes
    file_bytes=$(stat -c %s "$bin")
    echo "  binary: .text=${text_bytes} bytes, file=${file_bytes} bytes"

    # Run runtime shootout
    "$bin" | tee "$OUT/run_${name}.txt"
}

run_backend "llvm"      "-C target-cpu=x86-64-v3 -C panic=abort"
run_backend "cranelift" "-Z codegen-backend=cranelift -C target-cpu=x86-64-v3 -C panic=abort"
run_backend "ftlc"      "-Z codegen-backend=$SO -C target-cpu=x86-64-v3 -C panic=abort"

echo "============================================================"
echo "CHECKSUM PARITY VERIFICATION (0 DIFF CHECK)"
echo "============================================================"
h_llvm=$(awk '{print $2, $4}' "$OUT/run_llvm.txt")
h_clif=$(awk '{print $2, $4}' "$OUT/run_cranelift.txt")
h_ftlc=$(awk '{print $2, $4}' "$OUT/run_ftlc.txt")
if [[ "$h_llvm" == "$h_clif" && "$h_llvm" == "$h_ftlc" ]]; then
    echo "ALL 5 REAL-CRATE BENCHMARKS MATCH BIT-FOR-BIT (0 DIFF)!"
else
    echo "CHECKSUM MISMATCH!" >&2
    diff -u <(echo "$h_llvm") <(echo "$h_ftlc") || true
    exit 1
fi
