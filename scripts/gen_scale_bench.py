#!/usr/bin/env python3
"""Generate a realistic ~4,500-LOC, 240-function Rust crate to measure true backend codegen scaling."""
from pathlib import Path
import sys

out_path = Path(sys.argv[1])
N_GROUPS = 60  # 60 * 4 = 240 distinct non-trivial functions (~4,500 lines)

parts = ["""#![no_std]
#![no_main]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe { abort() }
}

#[no_mangle]
pub extern "C" fn rust_eh_personality() {}

extern "C" {
    fn printf(fmt: *const u8, ...) -> i32;
    fn abort() -> !;
}

#[derive(Copy, Clone)]
struct Vec4 { x: f64, y: f64, z: f64, w: f64 }

"""]

for g in range(N_GROUPS):
    k1 = (g * 2654435761 + 17) & 0xffffffff
    k2 = (g * 2246822519 + 31) & 0xffffffff
    f1 = 1.0 + (g + 1) * 0.013
    f2 = 0.5 + (g % 7) * 0.07
    parts.append(f"""
#[inline(never)]
fn mix_u64_{g}(mut x: u64, rounds: u32) -> u64 {{
    let mut acc: u64 = {k1}u64;
    let mut i = 0u32;
    while i < rounds {{
        x = x.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add({k2}u64);
        x ^= x.rotate_left({(g % 29) + 3});
        acc = acc.wrapping_add(x ^ (x >> 17));
        if (x & 7) == {(g & 7)} {{
            acc ^= acc.wrapping_mul({k1 | 1}u64);
        }} else {{
            acc = acc.wrapping_add(i as u64);
        }}
        i += 1;
    }}
    acc ^ x
}}

#[inline(never)]
fn eval_poly_{g}(mut x: f64, n: u32) -> f64 {{
    let mut v = Vec4 {{ x, y: x * {f1:.4}, z: x + {f2:.4}, w: 1.0 }};
    let mut i = 0u32;
    while i < n {{
        let t = v.x * {f1:.4} + v.y * {f2:.4} - v.z * 0.125;
        v.x = t * 0.5 + v.w * 0.25;
        v.y = v.y * 0.99 + v.x * 0.01;
        v.z = v.z + v.y * 0.005;
        v.w = v.w + 0.001 * (i as f64);
        x += (v.x - v.y) / (1.0 + v.w * v.w);
        i += 1;
    }}
    x + v.z
}}

#[inline(never)]
fn dispatch_vm_{g}(code: &[u8], init: i64) -> i64 {{
    let mut a = init;
    let mut b = {g + 3}i64;
    let mut i = 0usize;
    while i < code.len() {{
        match code[i] & 15 {{
            0 => a = a.wrapping_add(b),
            1 => a = a.wrapping_sub(b),
            2 => a = a.wrapping_mul({(g % 11) + 2}),
            3 => b = b.wrapping_add(a >> 3),
            4 => a ^= b.wrapping_shl(2),
            5 => b = b.wrapping_sub(a & 255),
            6 => a = a.wrapping_add({k1}i64),
            7 => b ^= {k2}i64,
            8 => a = a.wrapping_neg(),
            9 => {{ let t = a; a = b; b = t; }},
            10 => a = a.wrapping_add((i as i64) * 3),
            11 => b = b.wrapping_add(a & 0xfff),
            _ => a = a ^ b,
        }}
        i += 1;
    }}
    a.wrapping_add(b)
}}

#[inline(never)]
fn scan_slice_{g}(data: &[i64]) -> i64 {{
    let mut s = 0i64;
    let mut mx = i64::MIN;
    let mut i = 0usize;
    while i < data.len() {{
        let v = data[i].wrapping_add({g}i64);
        s = s.wrapping_add(v);
        if v > mx {{ mx = v; }}
        i += 1;
    }}
    s ^ mx
}}
""")

parts.append("""
#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let code: [u8; 32] = [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15, 3,1,4,1,5,9,2,6,5,3,5,8,9,7,9,3];
    let data: [i64; 16] = [10,-3,42,7,99,-12,5,88, 1,-99,33,44,55,66,77,88];
    let mut total: u64 = 0;
""")

for g in range(N_GROUPS):
    parts.append(f"""    total = total.wrapping_add(mix_u64_{g}(total ^ {g + 1}u64, 16));
    total = total.wrapping_add((eval_poly_{g}(1.25 + ({g} as f64) * 0.01, 16) * 1000.0) as i64 as u64);
    total = total.wrapping_add(dispatch_vm_{g}(&code, total as i64) as u64);
    total = total.wrapping_add(scan_slice_{g}(&data) as u64);
""")

parts.append("""    unsafe {
        printf(b"BENCH compile_scale checksum=%llu time_ns=1\\n\\0".as_ptr(), total);
    }
    0
}
""")

out_path.write_text("".join(parts))
lines = out_path.read_text().count("\n")
print(f"Generated {out_path} ({N_GROUPS * 4} functions, {lines} lines)")
