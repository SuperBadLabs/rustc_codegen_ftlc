#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FTLC_SO="$ROOT/target/release/librustc_codegen_ftlc.so"
export FTLC_BACKEND_LIB="$ROOT/build/libftlc_backend.so"
OUT_DIR="/tmp/cg_shootout"
mkdir -p "$OUT_DIR"

python3 "$ROOT/scripts/gen_scale_bench.py" "$ROOT/benches/bench_compile_scale.rs"
BENCHES=(bench_chash bench_blackscholes bench_sort bench_fsm bench_compile_scale)

python3 - "$ROOT" "$FTLC_SO" "$OUT_DIR" "${BENCHES[@]}" << 'PYEOF'
import json, os, re, statistics, subprocess, sys, time

root, ftlc_so, out_dir = sys.argv[1], sys.argv[2], sys.argv[3]
benches = sys.argv[4:]

configs = [
    ("llvm_o0",  ["-C", "opt-level=0"]),
    ("llvm_o3",  ["-C", "opt-level=3", "-C", "target-cpu=x86-64-v3"]),
    ("clif_o0",  ["-Z", "codegen-backend=cranelift", "-C", "opt-level=0"]),
    ("clif_o3",  ["-Z", "codegen-backend=cranelift", "-C", "opt-level=3", "-C", "target-cpu=x86-64-v3"]),
    ("ftlc_o0",  ["-Z", f"codegen-backend={ftlc_so}", "-C", "opt-level=0"]),
    ("ftlc_o3",  ["-Z", f"codegen-backend={ftlc_so}", "-C", "opt-level=3", "-C", "target-cpu=x86-64-v3"]),
]

COMMON = ["--edition=2021", "-C", "panic=abort", "-C", "link-arg=-lc", "-Z", "time-passes"]

def parse_codegen_ms(stderr: str):
    # Measure isolated backend codegen time cleanly for LLVM (parallel module codegen + finish_ongoing_codegen),
    # Cranelift (codegen_crate + finish_ongoing_codegen), and FTLC (codegen_crate).
    cg_crate_s = 0.0
    finish_s = 0.0
    llvm_par_s = 0.0
    link_s = 0.0
    for line in stderr.splitlines():
        m = re.match(r"\s*time:\s*([0-9.]+);.*\s+(\S+)\s*$", line)
        if not m:
            continue
        sec, name = float(m.group(1)), m.group(2)
        if name == "codegen_crate":
            cg_crate_s += sec
        elif name == "finish_ongoing_codegen":
            finish_s += sec
        elif name == "LLVM_module_codegen":
            llvm_par_s += sec
        elif name == "link_binary":
            link_s += sec
    # finish_ongoing_codegen waits for background LLVM/Cranelift worker threads
    return cg_crate_s * 1000.0, (cg_crate_s + finish_s) * 1000.0, link_s * 1000.0

results = {}

for b in benches:
    src = os.path.join(root, "benches", f"{b}.rs")
    results[b] = {}
    ref_checksum = None
    print(f"\n==================== {b} ====================")
    for cname, extra in configs:
        out_bin = os.path.join(out_dir, f"{b}_{cname}")
        cmd = ["rustc"] + COMMON + extra + [src, "-o", out_bin]

        # Compile 5 times (after 1 warmup) to get clean median wall & backend codegen ms
        wall_ms_list, cg_ms_list = [], []
        for it in range(6):
            t0 = time.perf_counter()
            proc = subprocess.run(cmd, capture_output=True, text=True)
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if proc.returncode != 0:
                print(f"COMPILE FAILED [{b} / {cname}]:\n{proc.stderr}")
                sys.exit(1)
            cg_crate_ms, cg_tot_ms, _ = parse_codegen_ms(proc.stderr)
            if it > 0:
                wall_ms_list.append(dt_ms)
                cg_ms_list.append(cg_tot_ms)

        bin_size = os.path.getsize(out_bin)
        sz_proc = subprocess.run(["size", out_bin], capture_output=True, text=True)
        text_bytes = 0
        for line in sz_proc.stdout.splitlines()[1:]:
            parts = line.split()
            if parts:
                text_bytes = int(parts[0])
                break

        # Run binary and parse checksum + runtime
        run_proc = subprocess.run([out_bin], capture_output=True, text=True)
        if run_proc.returncode != 0:
            print(f"RUN FAILED [{b} / {cname}]: rc={run_proc.returncode}\n{run_proc.stderr}")
            sys.exit(1)
        m = re.search(r"checksum=(\d+)\s+time_ns=(\d+)", run_proc.stdout)
        if not m:
            print(f"BAD OUTPUT [{b} / {cname}]: {run_proc.stdout}")
            sys.exit(1)
        checksum = int(m.group(1))
        run_ms = int(m.group(2)) / 1_000_000.0

        if ref_checksum is None:
            ref_checksum = checksum
        elif checksum != ref_checksum:
            print(f"CHECKSUM MISMATCH [{b} / {cname}]: got {checksum}, expected {ref_checksum}")
            sys.exit(1)

        med_wall = statistics.median(wall_ms_list)
        med_cg = statistics.median(cg_ms_list)
        results[b][cname] = {
            "wall_ms": round(med_wall, 2),
            "codegen_ms": round(med_cg, 2),
            "run_ms": round(run_ms, 3),
            "size_bytes": bin_size,
            "text_bytes": text_bytes,
            "checksum": checksum,
        }
        print(f"  {cname:8s} | wall={med_wall:6.1f} ms | codegen={med_cg:5.1f} ms | run={run_ms:7.3f} ms | .text={text_bytes:5d} B | bin={bin_size/1024:5.1f} KB | checksum={checksum}")

out_json = os.path.join(out_dir, "results.json")
with open(out_json, "w") as f:
    json.dump(results, f, indent=2)
print(f"\nALL 4 BENCHMARKS x 6 BACKENDS VERIFIED 0 DIFF! Saved {out_json}")
PYEOF
