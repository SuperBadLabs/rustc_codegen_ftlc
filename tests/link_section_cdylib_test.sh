#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SO="$ROOT/target/release/librustc_codegen_ftlc.so"
CARGO_FTLC="$ROOT/target/release/cargo-ftlc"
TMP="/tmp/rustc_codegen_ftlc_link_cdylib_test"
rm -rf "$TMP"
mkdir -p "$TMP"

echo "==> 1. #[used] + #[link_section] static & function test"
cat > "$TMP/sec_test.rs" <<'RS'
#[used]
#[link_section = ".my_custom_ro"]
static MAGIC_TABLE: [u32; 4] = [0x11223344, 0x55667788, 0x99aabbcc, 0xddeeff00];

#[used]
#[link_section = ".my_custom_ro"]
static MAGIC_TAG: u64 = 0xcafebabe_deadbeef;

#[inline(never)]
#[no_mangle]
#[link_section = ".my_custom_fn"]
pub extern "C" fn custom_sec_add(a: u64, b: u64) -> u64 {
    a.wrapping_mul(3).wrapping_add(b)
}

fn main() {
    let mut sum = 0u64;
    for &x in &MAGIC_TABLE {
        sum = sum.wrapping_add(x as u64);
    }
    let tag = unsafe { core::ptr::read_volatile(&MAGIC_TAG) };
    let fp: extern "C" fn(u64, u64) -> u64 = std::hint::black_box(custom_sec_add as extern "C" fn(u64, u64) -> u64);
    let fn_res = fp(7, 11);
    println!("SEC_OK sum={sum:#x} tag={tag:#x} fn={fn_res}");
}
RS

rustc +nightly -C panic=abort -C opt-level=3 "$TMP/sec_test.rs" -o "$TMP/sec_llvm"
rustc +nightly -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 -C link-arg=-Wl,--gc-sections \
    "$TMP/sec_test.rs" -o "$TMP/sec_ftlc"
rustc +nightly -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 --emit=obj \
    "$TMP/sec_test.rs" -o "$TMP/sec_ftlc.o"

# Verify custom ELF sections and SHF_GNU_RETAIN ('R') on the emitted object
OBJ_FILE=$(ls "$TMP"/sec_ftlc.sec_test.*.rcgu.o | head -n 1)
sec_obj=$(readelf -SW "$OBJ_FILE")
echo "$sec_obj" | grep -q "\.my_custom_ro" || { echo "MISSING .my_custom_ro in object!" >&2; exit 1; }
echo "$sec_obj" | grep -q "\.my_custom_fn" || { echo "MISSING .my_custom_fn in object!" >&2; exit 1; }
echo "$sec_obj" | awk '$2==".my_custom_ro" {print $8}' | grep -qE "R|o" || {
    echo "MISSING SHF_GNU_RETAIN (R/o) on .my_custom_ro!" >&2
    echo "$sec_obj" | grep "\.my_custom_" >&2
    exit 1
}

# Verify linked binary retains both sections under --gc-sections and matches LLVM 0 DIFF
sec_bin=$(readelf -SW "$TMP/sec_ftlc")
echo "$sec_bin" | grep -q "\.my_custom_ro" || { echo "MISSING .my_custom_ro in linked binary!" >&2; exit 1; }
echo "$sec_bin" | grep -q "\.my_custom_fn" || { echo "MISSING .my_custom_fn in linked binary!" >&2; exit 1; }

o_llvm=$("$TMP/sec_llvm")
o_ftlc=$("$TMP/sec_ftlc")
echo "  LLVM: $o_llvm"
echo "  FTLC: $o_ftlc"
[[ "$o_llvm" == "$o_ftlc" ]] || { echo "MISMATCH in link_section test!" >&2; exit 1; }

echo "==> 2. cdylib + dlopen/dlsym test"
cat > "$TMP/mycdylib.rs" <<'RS'
#[repr(C)]
pub struct Pair {
    pub lo: u64,
    pub hi: u64,
}

#[no_mangle]
pub extern "C" fn cdylib_hash(x: u64, n: u32) -> u64 {
    let mut h = x ^ 0xcbf29ce484222325u64;
    for i in 0..n {
        h = (h ^ (i as u64)).wrapping_mul(0x100000001b3);
    }
    h
}

#[no_mangle]
pub extern "C" fn cdylib_pair(a: u64, b: u64) -> Pair {
    Pair { lo: a.wrapping_add(b), hi: a ^ b }
}
RS

rustc +nightly --crate-type=cdylib -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 \
    "$TMP/mycdylib.rs" -o "$TMP/libmycdylib_llvm.so"
rustc +nightly --crate-type=cdylib -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 \
    "$TMP/mycdylib.rs" -o "$TMP/libmycdylib_ftlc.so"

cat > "$TMP/dlopen_host.c" <<'C'
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct { uint64_t lo; uint64_t hi; } Pair;
typedef uint64_t (*hash_fn)(uint64_t, uint32_t);
typedef Pair (*pair_fn)(uint64_t, uint64_t);

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    void* h = dlopen(argv[1], RTLD_NOW);
    if (!h) { fprintf(stderr, "dlopen failed: %s\n", dlerror()); return 1; }
    hash_fn hf = (hash_fn)dlsym(h, "cdylib_hash");
    pair_fn pf = (pair_fn)dlsym(h, "cdylib_pair");
    if (!hf || !pf) { fprintf(stderr, "dlsym failed: %s\n", dlerror()); return 1; }
    uint64_t hv = hf(0x123456789abcdef0ULL, 100);
    Pair p = pf(42, 1337);
    printf("CDYLIB_OK hash=0x%016llx lo=%llu hi=%llu\n",
           (unsigned long long)hv, (unsigned long long)p.lo, (unsigned long long)p.hi);
    dlclose(h);
    return 0;
}
C

cc -O2 "$TMP/dlopen_host.c" -ldl -o "$TMP/dlopen_host"
c_llvm=$("$TMP/dlopen_host" "$TMP/libmycdylib_llvm.so")
c_ftlc=$("$TMP/dlopen_host" "$TMP/libmycdylib_ftlc.so")
echo "  LLVM: $c_llvm"
echo "  FTLC: $c_ftlc"
[[ "$c_llvm" == "$c_ftlc" ]] || { echo "MISMATCH in cdylib test!" >&2; exit 1; }

echo "==> 3. proc-macro + consumer crate via cargo-ftlc test"
mkdir -p "$TMP/pm_ws/my_macro/src" "$TMP/pm_ws/consumer/src"
cat > "$TMP/pm_ws/Cargo.toml" <<'TOML'
[workspace]
resolver = "2"
members = ["my_macro", "consumer"]
TOML

cat > "$TMP/pm_ws/my_macro/Cargo.toml" <<'TOML'
[package]
name = "my_macro"
version = "0.1.0"
edition = "2021"

[lib]
proc-macro = true
TOML

cat > "$TMP/pm_ws/my_macro/src/lib.rs" <<'RS'
use proc_macro::TokenStream;

#[proc_macro]
pub fn make_const_sum(input: TokenStream) -> TokenStream {
    let s = input.to_string();
    let total: u64 = s
        .split(',')
        .map(|p| p.trim().parse::<u64>().expect("expected integer literal"))
        .sum();
    format!("{total}u64").parse().unwrap()
}

#[proc_macro_derive(Answer)]
pub fn derive_answer(input: TokenStream) -> TokenStream {
    let tokens: Vec<_> = input.into_iter().collect();
    let idx = tokens
        .iter()
        .position(|t| matches!(t, proc_macro::TokenTree::Ident(id) if id.to_string() == "struct"))
        .expect("expected struct");
    let name = tokens[idx + 1].to_string();
    format!("impl {name} {{ pub fn answer(&self) -> u64 {{ 42 }} }}").parse().unwrap()
}
RS

cat > "$TMP/pm_ws/consumer/Cargo.toml" <<'TOML'
[package]
name = "consumer"
version = "0.1.0"
edition = "2021"

[dependencies]
my_macro = { path = "../my_macro" }
TOML

cat > "$TMP/pm_ws/consumer/src/lib.rs" <<'RS'
use my_macro::{make_const_sum, Answer};

#[derive(Answer)]
pub struct Widget {
    pub x: u64,
}

pub fn compute() -> u64 {
    let w = Widget { x: make_const_sum!(10, 20, 30, 40) };
    w.x + w.answer()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_macro_works() {
        assert_eq!(compute(), 142);
    }
}
RS

"$CARGO_FTLC" test --release \
    --manifest-path "$TMP/pm_ws/Cargo.toml" \
    --target-dir "$TMP/pm_target" \
    --quiet

echo "ALL LINK_SECTION / USED / CDYLIB / PROC-MACRO TESTS PASSED (0 DIFF)!"

echo "==> 4. extern \"C\" >16B ByVal struct cross-boundary ABI test"
cat > "$TMP/byval_cdylib.rs" <<'RS'
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Big {
    pub a: u64,
    pub b: u64,
    pub c: u64,
    pub d: u64,
}

#[no_mangle]
pub extern "C" fn ftlc_take_big(lead: u64, s: Big, trail: u64) -> u64 {
    lead.wrapping_mul(3)
        .wrapping_add(s.a.wrapping_mul(5))
        .wrapping_add(s.b.wrapping_mul(7))
        .wrapping_add(s.c.wrapping_mul(11))
        .wrapping_add(s.d.wrapping_mul(13))
        .wrapping_add(trail.wrapping_mul(17))
}

#[no_mangle]
pub extern "C" fn ftlc_call_big(
    cb: extern "C" fn(u64, Big, u64) -> u64,
    lead: u64,
    trail: u64,
) -> u64 {
    let s = Big {
        a: lead.wrapping_add(1),
        b: lead.wrapping_add(2),
        c: trail.wrapping_add(3),
        d: trail.wrapping_add(4),
    };
    cb(lead, s, trail)
}

#[no_mangle]
pub extern "C" fn ftlc_take_many_and_big(
    r1: u64, r2: u64, r3: u64, r4: u64, r5: u64, r6: u64,
    s: Big,
    r7: u64,
) -> u64 {
    r1.wrapping_add(r2.wrapping_mul(2))
        .wrapping_add(r3.wrapping_mul(3))
        .wrapping_add(r4.wrapping_mul(5))
        .wrapping_add(r5.wrapping_mul(7))
        .wrapping_add(r6.wrapping_mul(11))
        .wrapping_add(s.a.wrapping_mul(13))
        .wrapping_add(s.b.wrapping_mul(17))
        .wrapping_add(s.c.wrapping_mul(19))
        .wrapping_add(s.d.wrapping_mul(23))
        .wrapping_add(r7.wrapping_mul(29))
}

#[no_mangle]
pub extern "C" fn ftlc_call_many_and_big(
    cb: extern "C" fn(u64, u64, u64, u64, u64, u64, Big, u64) -> u64,
    base: u64,
) -> u64 {
    let s = Big { a: base + 10, b: base + 20, c: base + 30, d: base + 40 };
    cb(base + 1, base + 2, base + 3, base + 4, base + 5, base + 6, s, base + 7)
}
RS

rustc +nightly --crate-type=cdylib -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 \
    "$TMP/byval_cdylib.rs" -o "$TMP/libbyval_llvm.so"
rustc +nightly --crate-type=cdylib -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 \
    "$TMP/byval_cdylib.rs" -o "$TMP/libbyval_ftlc.so"

cat > "$TMP/byval_host.c" <<'C'
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>

typedef struct { uint64_t a, b, c, d; } Big;
typedef uint64_t (*take_big_fn)(uint64_t, Big, uint64_t);
typedef uint64_t (*call_big_fn)(take_big_fn, uint64_t, uint64_t);
typedef uint64_t (*take_many_fn)(uint64_t, uint64_t, uint64_t, uint64_t, uint64_t, uint64_t, Big, uint64_t);
typedef uint64_t (*call_many_fn)(take_many_fn, uint64_t);

static uint64_t c_take_big(uint64_t lead, Big s, uint64_t trail) {
    return lead * 3 + s.a * 5 + s.b * 7 + s.c * 11 + s.d * 13 + trail * 17;
}

static uint64_t c_take_many(
    uint64_t r1, uint64_t r2, uint64_t r3, uint64_t r4, uint64_t r5, uint64_t r6,
    Big s, uint64_t r7
) {
    return r1 + r2 * 2 + r3 * 3 + r4 * 5 + r5 * 7 + r6 * 11 +
           s.a * 13 + s.b * 17 + s.c * 19 + s.d * 23 + r7 * 29;
}

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    void* h = dlopen(argv[1], RTLD_NOW);
    if (!h) { fprintf(stderr, "dlopen failed: %s\n", dlerror()); return 1; }
    take_big_fn tb = (take_big_fn)dlsym(h, "ftlc_take_big");
    call_big_fn cb = (call_big_fn)dlsym(h, "ftlc_call_big");
    take_many_fn tm = (take_many_fn)dlsym(h, "ftlc_take_many_and_big");
    call_many_fn cm = (call_many_fn)dlsym(h, "ftlc_call_many_and_big");
    if (!tb || !cb || !tm || !cm) { fprintf(stderr, "dlsym failed\n"); return 1; }
    Big s = { 101, 202, 303, 404 };
    uint64_t v1 = tb(11, s, 99);
    uint64_t v2 = cb(c_take_big, 11, 99);
    uint64_t v3 = tm(1, 2, 3, 4, 5, 6, s, 77);
    uint64_t v4 = cm(c_take_many, 100);
    printf("BYVAL_OK v1=%llu v2=%llu v3=%llu v4=%llu\n",
           (unsigned long long)v1, (unsigned long long)v2,
           (unsigned long long)v3, (unsigned long long)v4);
    dlclose(h);
    return 0;
}
C

cc -O2 "$TMP/byval_host.c" -ldl -o "$TMP/byval_host"
b_llvm=$("$TMP/byval_host" "$TMP/libbyval_llvm.so")
b_ftlc=$("$TMP/byval_host" "$TMP/libbyval_ftlc.so")
echo "  LLVM: $b_llvm"
echo "  FTLC: $b_ftlc"
[[ "$b_llvm" == "$b_ftlc" ]] || { echo "MISMATCH in ByVal ABI test!" >&2; exit 1; }
echo "ALL BYVAL CROSS-BOUNDARY ABI TESTS PASSED (0 DIFF)!"

echo "==> 5. AVX2 variable shifts (psrlv/psllv/psrav) LLVM vs FTLC parity test"
cat > "$TMP/vshift_test.rs" <<'RS'
#[target_feature(enable = "avx2")]
unsafe fn run() -> u64 {
    use std::arch::x86_64::*;
    let vs = _mm256_set_epi32(0x100, 0x200, 0x300, 0x400, -0x500, 0x600, -0x700, 0x800);
    let vc = _mm256_set_epi32(1, 2, 3, 4, 5, 6, 7, 8);
    let r = _mm256_srlv_epi32(vs, vc);
    let l = _mm256_sllv_epi32(vs, vc);
    let a = _mm256_srav_epi32(vs, vc);
    let mut acc = 0u64;
    for v in [r, l, a] {
        acc = acc.rotate_left(7) ^ (_mm256_extract_epi64::<0>(v) as u64);
        acc = acc.rotate_left(7) ^ (_mm256_extract_epi64::<1>(v) as u64);
        acc = acc.rotate_left(7) ^ (_mm256_extract_epi64::<2>(v) as u64);
        acc = acc.rotate_left(7) ^ (_mm256_extract_epi64::<3>(v) as u64);
    }
    acc
}
fn main() {
    let v = if is_x86_feature_detected!("avx2") { unsafe { run() } } else { 0 };
    println!("VSHIFT_OK val={v:#x}");
}
RS
rustc +nightly -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 "$TMP/vshift_test.rs" -o "$TMP/vshift_llvm"
rustc +nightly -Z codegen-backend="$SO" -C panic=abort -C opt-level=3 -C target-cpu=x86-64-v3 "$TMP/vshift_test.rs" -o "$TMP/vshift_ftlc"
vs_llvm=$("$TMP/vshift_llvm")
vs_ftlc=$("$TMP/vshift_ftlc")
echo "  LLVM: $vs_llvm"
echo "  FTLC: $vs_ftlc"
[[ "$vs_llvm" == "$vs_ftlc" ]] || { echo "MISMATCH in vshift test!" >&2; exit 1; }
echo "ALL VSHIFT TESTS PASSED (0 DIFF)!"
