#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
RG_DIR="${RG_DIR:-$ROOT/../ripgrep-bench}"
CORPUS_DIR="$ROOT/ftlc/src"
OUT="/tmp/ripgrep_shootout_results"
TARGET="x86_64-unknown-linux-gnu"
mkdir -p "$OUT"

# Build a deterministic ~266 MB real C++ source corpus (FTLC src x 20)
CORPUS_FILE="$OUT/ftlc_corpus_266mb.cpp"
if [[ ! -f "$CORPUS_FILE" ]]; then
    echo "==> Building deterministic 266 MB C++ source corpus..."
    cat $(find "$CORPUS_DIR" -type f | sort) > "$OUT/ftlc_1x.cpp"
    rm -f "$CORPUS_FILE"
    for _ in $(seq 1 20); do
        cat "$OUT/ftlc_1x.cpp" >> "$CORPUS_FILE"
    done
    rm -f "$OUT/ftlc_1x.cpp"
fi
ls -lh "$CORPUS_FILE"

cd "$RG_DIR"
RUSTC_WRAPPER="" cargo +nightly fetch --target "$TARGET" >/dev/null 2>&1

build_backend() {
    local name="$1"
    local rflags="$2"
    local tdir="$OUT/target_${name}"

    echo "============================================================"
    echo "BUILD BACKEND: $name"
    echo "============================================================"
    for run in 1 2 3; do
        rm -rf "$tdir"
        local tfile="$OUT/time_${name}_${run}.txt"
        RUSTC_WRAPPER="" RUSTFLAGS="$rflags" \
            /usr/bin/time -f "%e %U %S" -o "$tfile" \
            cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" >/dev/null 2>&1
        read -r w u s < "$tfile"
        local cpu
        cpu=$(python3 -c "print(f'{float($u)+float($s):.3f}')")
        echo "  cold run $run: wall=${w}s cpu=${cpu}s (user=${u}s sys=${s}s)"
    done

    for run in 1 2 3; do
        touch crates/core/main.rs
        local tfile="$OUT/inc_${name}_${run}.txt"
        RUSTC_WRAPPER="" RUSTFLAGS="$rflags" \
            /usr/bin/time -f "%e %U %S" -o "$tfile" \
            cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" >/dev/null 2>&1
        read -r w u s < "$tfile"
        echo "  incr run $run: wall=${w}s (user=${u}s sys=${s}s)"
    done

    local bin="$tdir/$TARGET/release/rg"
    local text_bytes
    text_bytes=$(size -A "$bin" | awk '$1==".text"{print $2}')
    local file_bytes
    file_bytes=$(stat -c %s "$bin")
    echo "  binary: .text=${text_bytes} bytes, file=${file_bytes} bytes"
}

build_backend "llvm"      "-C target-cpu=x86-64-v3 -C panic=abort"
build_backend "cranelift" "-Z codegen-backend=cranelift -C target-cpu=x86-64-v3 -C panic=abort"
build_backend "ftlc"      "-Z codegen-backend=$SO -C target-cpu=x86-64-v3 -C panic=abort"

echo "============================================================"
echo "RIPGREP SEARCH THROUGHPUT SHOOTOUT (266 MB CORPUS + 321-FILE DIR)"
echo "============================================================"
CORPUS_DIR="$CORPUS_DIR" python3 - <<'PY'
import os, subprocess, time, statistics, hashlib, sys

OUT = "/tmp/ripgrep_shootout_results"
CORPUS = f"{OUT}/ftlc_corpus_266mb.cpp"
DIR = os.environ["CORPUS_DIR"]
BINS = {
    "llvm": f"{OUT}/target_llvm/x86_64-unknown-linux-gnu/release/rg",
    "cranelift": f"{OUT}/target_cranelift/x86_64-unknown-linux-gnu/release/rg",
    "ftlc": f"{OUT}/target_ftlc/x86_64-unknown-linux-gnu/release/rg",
}

TESTS = [
    ("literal_avx2",   ["-c", "Op::VOp", CORPUS]),
    ("teddy_3way",     ["-c", "(Op::VOp|VToIntKind|vpbroadcast)", CORPUS]),
    ("teddy_5way",     ["-c", "(inline_limit|compute_positions|vec_to_int|finish_image|emit_condbr)", CORPUS]),
    ("case_insens",    ["-ic", "vmovdqu", CORPUS]),
    ("word_dfa",       ["-wc", "Inst", CORPUS]),
    ("regex_anchored", ["-c", r"^[[:space:]]*(static|inline)?[[:space:]]*bool[[:space:]]+[a-z_]+\(", CORPUS]),
    ("dir_walk_321",   ["--sort", "path", "-c", "(Op::VOp|VToIntKind|vpbroadcast)", DIR]),
]

# Warm page cache once
subprocess.run([BINS["llvm"], "-c", "Op::VOp", CORPUS], stdout=subprocess.DEVNULL, check=True)

results = {}
for tname, args in TESTS:
    hashes = {}
    meds = {}
    for bname, bpath in BINS.items():
        # 1 warmup + 5 timed runs
        p0 = subprocess.run([bpath] + args, capture_output=True, check=True)
        hashes[bname] = (hashlib.sha256(p0.stdout).hexdigest()[:12], p0.stdout.decode(errors="replace").strip().splitlines()[:1])
        times = []
        for _ in range(5):
            t0 = time.perf_counter()
            subprocess.run([bpath] + args, stdout=subprocess.DEVNULL, check=True)
            times.append((time.perf_counter() - t0) * 1000.0)
        meds[bname] = statistics.median(times)
    if not (hashes["llvm"][0] == hashes["cranelift"][0] == hashes["ftlc"][0]):
        print(f"CHECKSUM MISMATCH ON {tname}: {hashes}", file=sys.stderr)
        sys.exit(1)
    results[tname] = meds
    vs_llvm = meds["ftlc"] / meds["llvm"]
    vs_clif = meds["cranelift"] / meds["ftlc"]
    print(f"{tname:15s} | LLVM={meds['llvm']:7.2f} ms | FTLC={meds['ftlc']:7.2f} ms | Clif={meds['cranelift']:7.2f} ms | FTLC/LLVM={vs_llvm:.2f}x | Clif/FTLC={vs_clif:.2f}x | 0 DIFF ({hashes['ftlc'][0]})")

import math
gm_llvm = math.prod(results[t]["ftlc"] / results[t]["llvm"] for t, _ in TESTS) ** (1.0 / len(TESTS))
gm_clif = math.prod(results[t]["cranelift"] / results[t]["ftlc"] for t, _ in TESTS) ** (1.0 / len(TESTS))
print(f"\nGEOMEAN (7 ripgrep workloads): FTLC vs LLVM = {gm_llvm:.2f}x ({1.0/gm_llvm:.2f}x speed) | FTLC vs Cranelift = {gm_clif:.2f}x faster | ALL 0 DIFF!")
PY
