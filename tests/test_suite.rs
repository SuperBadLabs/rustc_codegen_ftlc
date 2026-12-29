#![no_std]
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

static TABLE: [i64; 8] = [3, 1, 4, 1, 5, 9, 2, 6];

#[derive(Copy, Clone)]
struct BigStruct {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
}

#[inline(never)]
fn make_big(x: i64) -> BigStruct {
    BigStruct {
        a: x,
        b: x * 2,
        c: x * 3,
        d: x * 4,
    }
}

#[inline(never)]
fn sum_slice(s: &[i64]) -> i64 {
    let mut acc = 0i64;
    let mut i = 0usize;
    while i < s.len() {
        acc = acc.wrapping_add(s[i]);
        i += 1;
    }
    acc
}

#[inline(never)]
fn fib(n: i64) -> i64 {
    if n <= 1 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

#[derive(Copy, Clone)]
enum Op {
    Add(i64),
    Mul(i64),
    Neg,
    Xor(i64),
    Shl(u32),
}

#[inline(never)]
fn eval_ops(mut v: i64, ops: &[Op]) -> i64 {
    let mut i = 0usize;
    while i < ops.len() {
        v = match ops[i] {
            Op::Add(x) => v.wrapping_add(x),
            Op::Mul(x) => v.wrapping_mul(x),
            Op::Neg => v.wrapping_neg(),
            Op::Xor(x) => v ^ x,
            Op::Shl(k) => v.wrapping_shl(k),
        };
        i += 1;
    }
    v
}

#[inline(never)]
fn maybe_div(a: i64, b: i64) -> Option<i64> {
    if b == 0 {
        None
    } else {
        Some(a / b)
    }
}

#[inline(never)]
fn apply_generic<F: Fn(i64) -> i64>(x: i64, f: F) -> i64 {
    f(x)
}

#[inline(never)]
fn double_fn(x: i64) -> i64 {
    x * 2 + 1
}

#[inline(never)]
fn call_fn_ptr(f: fn(i64) -> i64, x: i64) -> i64 {
    f(x)
}

trait Compute {
    fn compute(&self, x: i64) -> i64;
}

struct Adder(i64);
impl Compute for Adder {
    fn compute(&self, x: i64) -> i64 {
        x + self.0
    }
}

struct Multiplier(i64);
impl Compute for Multiplier {
    fn compute(&self, x: i64) -> i64 {
        x * self.0
    }
}

#[inline(never)]
fn run_dyn(c: &dyn Compute, x: i64) -> i64 {
    c.compute(x)
}

#[inline(never)]
fn fp_kernel(n: i32) -> i64 {
    let mut acc = 0.0f64;
    let mut i = 1i32;
    while i <= n {
        let x = i as f64;
        acc += (x * 1.5 + 0.25) / (x + 1.0);
        i += 1;
    }
    (acc * 1_000_000.0) as i64
}

#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let big = make_big(7);
    let big_sum = big.a + big.b + big.c + big.d;
    let tbl_sum = sum_slice(&TABLE);
    let f15 = fib(15);

    let ops = [Op::Add(10), Op::Mul(3), Op::Xor(0x55), Op::Shl(2), Op::Neg, Op::Add(1000)];
    let ev = eval_ops(5, &ops);

    let opt_sum = match maybe_div(100, 7) {
        Some(v) => v,
        None => -1,
    } + match maybe_div(100, 0) {
        Some(v) => v,
        None => 42,
    };

    let factor = 5i64;
    let clo = apply_generic(9, |x| x * factor + 3);
    let fp = call_fn_ptr(double_fn, 20);

    let adder = Adder(13);
    let mult = Multiplier(4);
    let d1 = run_dyn(&adder, 10);
    let d2 = run_dyn(&mult, 10);

    let fp_res = fp_kernel(100);

    unsafe {
        printf(
            b"TEST_OK big=%lld tbl=%lld fib=%lld ev=%lld opt=%lld clo=%lld fp=%lld dyn=%lld,%lld fpk=%lld\n\0".as_ptr(),
            big_sum,
            tbl_sum,
            f15,
            ev,
            opt_sum,
            clo,
            fp,
            d1,
            d2,
            fp_res,
        );
    }
    0
}
