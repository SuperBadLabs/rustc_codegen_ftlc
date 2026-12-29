#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
PROJ="$ROOT/examples/flagship_simd_codecs"
OUT="/tmp/simd_codecs_shootout_results"
TARGET="x86_64-unknown-linux-gnu"
mkdir -p "$OUT"

cd "$PROJ"
RUSTC_WRAPPER="" cargo +nightly fetch --target "$TARGET" >/dev/null 2>&1

build_backend() {
    local name="$1"
    local rflags="$2"
    local tdir="$OUT/target_${name}"
    echo "============================================================"
    echo "SIMD+CODECS BUILD BACKEND: $name"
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
    local bin="$tdir/$TARGET/release/flagship_simd_codecs"
    local text_bytes file_bytes
    text_bytes=$(size -A "$bin" | awk '$1==".text"{print $2}')
    file_bytes=$(stat -c %s "$bin")
    echo "  binary: .text=${text_bytes} bytes, file=${file_bytes} bytes"
}

build_backend "llvm"      "-C target-cpu=x86-64-v3 -C panic=abort"
build_backend "cranelift" "-Z codegen-backend=cranelift -C target-cpu=x86-64-v3 -C panic=abort"
build_backend "ftlc"      "-Z codegen-backend=$SO -C target-cpu=x86-64-v3 -C panic=abort"

echo "============================================================"
echo "SIMD+CODECS RUNTIME SHOOTOUT (MEDIAN OF 5, 0 DIFF)"
echo "============================================================"
python3 - <<'PY'
import subprocess, re, statistics, math

OUT = "/tmp/simd_codecs_shootout_results"
BINS = {
    "llvm": f"{OUT}/target_llvm/x86_64-unknown-linux-gnu/release/flagship_simd_codecs",
    "cranelift": f"{OUT}/target_cranelift/x86_64-unknown-linux-gnu/release/flagship_simd_codecs",
    "ftlc": f"{OUT}/target_ftlc/x86_64-unknown-linux-gnu/release/flagship_simd_codecs",
}
KERNELS = ["b3", "lz4", "cmark", "sjson"]

def parse(line):
    out = {}
    for k in KERNELS:
        m = re.search(rf"{k}=([^:]+):([0-9.]+)ms", line)
        assert m, f"failed to parse {k} from: {line}"
        out[k] = (m.group(1), float(m.group(2)))
    return out

vals = {}
meds = {k: {} for k in KERNELS}
for bname, bpath in BINS.items():
    p0 = subprocess.run([bpath], capture_output=True, text=True, check=True)
    r0 = parse(p0.stdout.strip())
    vals[bname] = {k: r0[k][0] for k in KERNELS}
    samples = {k: [] for k in KERNELS}
    for _ in range(5):
        p = subprocess.run([bpath], capture_output=True, text=True, check=True)
        r = parse(p.stdout.strip())
        for k in KERNELS:
            assert r[k][0] == vals[bname][k]
            samples[k].append(r[k][1])
    for k in KERNELS:
        meds[k][bname] = statistics.median(samples[k])

for k in KERNELS:
    assert vals["llvm"][k] == vals["cranelift"][k] == vals["ftlc"][k], (k, vals)
    l, f, c = meds[k]["llvm"], meds[k]["ftlc"], meds[k]["cranelift"]
    print(f"codec_{k:7s} | LLVM={l:7.2f} ms | FTLC={f:7.2f} ms | Clif={c:7.2f} ms | FTLC/LLVM={f/l:.2f}x | Clif/FTLC={c/f:.2f}x | 0 DIFF ({vals['ftlc'][k]})")

gm_llvm = math.prod(meds[k]["ftlc"] / meds[k]["llvm"] for k in KERNELS) ** (1.0 / len(KERNELS))
gm_clif = math.prod(meds[k]["cranelift"] / meds[k]["ftlc"] for k in KERNELS) ** (1.0 / len(KERNELS))
print(f"\nGEOMEAN (4 SIMD/codec workloads): FTLC vs LLVM = {gm_llvm:.2f}x ({1.0/gm_llvm:.2f}x LLVM speed) | FTLC vs Cranelift = {gm_clif:.2f}x faster | ALL 0 DIFF!")
PY
