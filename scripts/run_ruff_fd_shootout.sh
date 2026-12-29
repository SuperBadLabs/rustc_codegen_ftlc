#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
OUT="/tmp/ruff_fd_shootout_results"
TARGET="x86_64-unknown-linux-gnu"
mkdir -p "$OUT"

bench_repo() {
    local label="$1"
    local dir="$2"
    local bin_name="$3"
    local extra_build_args="$4"
    local incr_file="$5"

    cd "$dir"
    local crate_count
    crate_count=$(cargo +nightly metadata --format-version 1 --offline 2>/dev/null | python3 -c "import json,sys; print(len(json.load(sys.stdin)['packages']))" 2>/dev/null || echo "?")
    echo "############################################################"
    echo "${label^^} REPO: $dir (rev=$(git rev-parse --short HEAD), packages=$crate_count)"
    echo "############################################################"

    for spec in \
        "llvm|-C target-cpu=x86-64-v3 -C panic=abort" \
        "cranelift|-Z codegen-backend=cranelift -C target-cpu=x86-64-v3 -C panic=abort" \
        "ftlc|-Z codegen-backend=$SO -C target-cpu=x86-64-v3 -C panic=abort"
    do
        local name="${spec%%|*}"
        local rflags="${spec#*|}"
        local tdir="$OUT/${label}_target_${name}"
        echo "============================================================"
        echo "${label^^} BUILD BACKEND: $name"
        echo "============================================================"
        for run in 1 2 3; do
            rm -rf "$tdir"
            local tfile="$OUT/time_${label}_${name}_${run}.txt"
            RUSTC_WRAPPER="" CARGO_PROFILE_RELEASE_LTO=off RUSTFLAGS="$rflags" \
                /usr/bin/time -f "%e %U %S" -o "$tfile" \
                cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" $extra_build_args >/dev/null 2>&1
            read -r w u s < "$tfile"
            local cpu
            cpu=$(python3 -c "print(f'{float($u)+float($s):.3f}')")
            echo "  cold run $run: wall=${w}s cpu=${cpu}s (user=${u}s sys=${s}s)"
        done
        if [[ -n "$incr_file" && -f "$incr_file" ]]; then
            for run in 1 2 3; do
                touch "$incr_file"
                local tfile="$OUT/time_${label}_incr_${name}_${run}.txt"
                RUSTC_WRAPPER="" CARGO_PROFILE_RELEASE_LTO=off RUSTFLAGS="$rflags" \
                    /usr/bin/time -f "%e %U %S" -o "$tfile" \
                    cargo +nightly build --release --offline --target "$TARGET" --target-dir "$tdir" $extra_build_args >/dev/null 2>&1
                read -r w u s < "$tfile"
                local cpu
                cpu=$(python3 -c "print(f'{float($u)+float($s):.3f}')")
                echo "  incr run $run: wall=${w}s cpu=${cpu}s (user=${u}s sys=${s}s)"
            done
        fi
        local bin="$tdir/$TARGET/release/$bin_name"
        local text_bytes file_bytes
        text_bytes=$(size -A "$bin" | awk '$1==".text"{print $2}')
        file_bytes=$(stat -c %s "$bin")
        echo "  binary: .text=${text_bytes} bytes, file=${file_bytes} bytes"
    done
}

FD_DIR="${FD_DIR:-$ROOT/../fd-bench}"
RUFF_DIR="${RUFF_DIR:-$ROOT/../ruff-bench}"

bench_repo "fd" "$FD_DIR" "fd" "" "src/main.rs"
bench_repo "ruff" "$RUFF_DIR" "ruff" "--bin ruff" "crates/ruff/src/main.rs"

RUFF_DIR="$RUFF_DIR" python3 - <<'PY'
import hashlib, os, statistics, subprocess, time

OUT = "/tmp/ruff_fd_shootout_results"
TARGET = "x86_64-unknown-linux-gnu"
BACKENDS = ["llvm", "cranelift", "ftlc"]

def fd_bin(b): return f"{OUT}/fd_target_{b}/{TARGET}/release/fd"
def ruff_bin(b): return f"{OUT}/ruff_target_{b}/{TARGET}/release/ruff"

def run_cli_bench(title, cases, sort_lines=False, runs=5):
    print("\n============================================================")
    print(f"{title} (median of {runs} runs, 0 DIFF verified)")
    print("============================================================")
    results = {}
    for cname, make_cmd in cases:
        hashes = {}
        meds = {}
        for b in BACKENDS:
            cmd = make_cmd(b)
            # Warmup + capture output
            p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            out_bytes = p.stdout
            if sort_lines:
                out_bytes = b"\n".join(sorted(out_bytes.splitlines()))
            h = hashlib.sha256(out_bytes).hexdigest()[:16]
            hashes[b] = (p.returncode, len(out_bytes), h)
            times = []
            for _ in range(runs):
                t0 = time.perf_counter()
                subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                times.append((time.perf_counter() - t0) * 1000.0)
            meds[b] = statistics.median(times)
        diff_ok = (hashes["llvm"] == hashes["ftlc"] == hashes["cranelift"])
        status = "0 DIFF" if diff_ok else f"DIFF! {hashes}"
        print(f"  {cname:22s}: llvm={meds['llvm']:7.2f}ms  clif={meds['cranelift']:7.2f}ms  ftlc={meds['ftlc']:7.2f}ms  "
              f"ftlc/llvm={meds['ftlc']/meds['llvm']:.2f}x  clif/ftlc={meds['cranelift']/meds['ftlc']:.2f}x  [{status}] rc={hashes['ftlc'][0]} bytes={hashes['ftlc'][1]}")
        if not diff_ok:
            raise SystemExit(f"OUTPUT MISMATCH on {cname}: {hashes}")
        results[cname] = meds
    import math
    gm_llvm = math.exp(sum(math.log(results[c]["ftlc"] / results[c]["llvm"]) for c in results) / len(results))
    gm_clif = math.exp(sum(math.log(results[c]["cranelift"] / results[c]["ftlc"]) for c in results) / len(results))
    print(f"  --> GEOMEAN: ftlc/llvm = {gm_llvm:.2f}x ({100.0/gm_llvm:.1f}% of LLVM) | clif/ftlc = {gm_clif:.2f}x faster than Cranelift")

RUFF_DIR = os.environ["RUFF_DIR"]
RUFF_CRATES = os.path.join(RUFF_DIR, "crates")
RUFF_FIXTURES = os.path.join(RUFF_DIR, "crates/ruff_linter/resources/test/fixtures")

run_cli_bench("FD RUNTIME SHOOTOUT", [
    ("fd_all_crates", lambda b: [fd_bin(b), "--no-ignore", "--hidden", "--threads=4", ".", RUFF_CRATES]),
    ("fd_regex_test", lambda b: [fd_bin(b), "--no-ignore", "--threads=4", "test.*_[0-9]+", RUFF_CRATES]),
    ("fd_ext_rs",     lambda b: [fd_bin(b), "--no-ignore", "--threads=4", "-e", "rs", ".", RUFF_CRATES]),
], sort_lines=True, runs=5)

run_cli_bench("RUFF RUNTIME SHOOTOUT", [
    ("ruff_check_stdlib",   lambda b: [ruff_bin(b), "check", "--no-cache", "--select", "E,F,W,B,UP", "--output-format", "concise", "/usr/lib/python3.12"]),
    ("ruff_format_stdlib",  lambda b: [ruff_bin(b), "format", "--no-cache", "--check", "/usr/lib/python3.12"]),
    ("ruff_check_fixtures", lambda b: [ruff_bin(b), "check", "--no-cache", "--select", "E,F", "--output-format", "concise", RUFF_FIXTURES]),
], sort_lines=True, runs=5)
PY
