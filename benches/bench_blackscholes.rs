#![no_std]
#![no_main]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe { abort() }
}

#[no_mangle]
pub extern "C" fn rust_eh_personality() {}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

extern "C" {
    fn printf(fmt: *const u8, ...) -> i32;
    fn abort() -> !;
    fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
}

fn now_ns() -> u64 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { clock_gettime(1, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

#[inline(always)]
fn fast_sqrt(x: f64) -> f64 {
    // Fast IEEE-754 initial guess + 4 Newton-Raphson iterations (full f64 precision)
    let bits = (x.to_bits() >> 1) + (0x3ff0_0000_0000_0000 >> 1);
    let mut y = f64::from_bits(bits);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

#[inline(always)]
fn fast_exp(x: f64) -> f64 {
    // Range reduction: exp(x) = 2^k * exp(r), |r| <= ln(2)/2
    let inv_ln2 = 1.4426950408889634f64;
    let ln2_hi = 0.6931471805599453f64;
    let k_f = if x >= 0.0 {
        (x * inv_ln2 + 0.5) as i64
    } else {
        (x * inv_ln2 - 0.5) as i64
    };
    let r = x - (k_f as f64) * ln2_hi;
    // Degree-6 minimax/Taylor polynomial for exp(r)
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (0.16666666666666666 + r * (0.041666666666666664 + r * (0.008333333333333333 + r * 0.001388888888888889)))));
    let exp_bits = ((k_f + 1023) as u64) << 52;
    let scale = f64::from_bits(exp_bits);
    p * scale
}

#[inline(always)]
fn fast_ln(x: f64) -> f64 {
    let bits = x.to_bits();
    let e = ((bits >> 52) as i64) - 1023;
    let m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    // y = (m - 1) / (m + 1), ln(m) = 2 * (y + y^3/3 + y^5/5 + y^7/7 + y^9/9)
    let y = (m - 1.0) / (m + 1.0);
    let y2 = y * y;
    let poly = y * (2.0 + y2 * (0.6666666666666666 + y2 * (0.4 + y2 * (0.2857142857142857 + y2 * 0.2222222222222222))));
    poly + (e as f64) * 0.6931471805599453
}

#[inline(always)]
fn cnd(d: f64) -> f64 {
    let abs_d = if d < 0.0 { -d } else { d };
    let k = 1.0 / (1.0 + 0.2316419 * abs_d);
    let poly = k * (0.319381530 + k * (-0.356563782 + k * (1.781477937 + k * (-1.821255978 + k * 1.330274429))));
    let pdf = 0.3989422804014327 * fast_exp(-0.5 * d * d);
    let res = 1.0 - pdf * poly;
    if d < 0.0 { 1.0 - res } else { res }
}

#[inline(never)]
fn price_batch(n: u32) -> f64 {
    let mut sum = 0.0f64;
    let mut i = 0u32;
    while i < n {
        let f = (i & 1023) as f64;
        let s = 90.0 + f * 0.025;
        let k = 95.0 + ((i.wrapping_mul(7) & 1023) as f64) * 0.02;
        let t = 0.25 + ((i & 255) as f64) * 0.01;
        let r = 0.05;
        let v = 0.20 + ((i & 63) as f64) * 0.004;

        let sqrt_t = fast_sqrt(t);
        let v_sqrt_t = v * sqrt_t;
        let d1 = (fast_ln(s / k) + (r + 0.5 * v * v) * t) / v_sqrt_t;
        let d2 = d1 - v_sqrt_t;
        let disc = fast_exp(-r * t);
        let call = s * cnd(d1) - k * disc * cnd(d2);
        sum += call;
        i += 1;
    }
    sum
}

static mut VOLATILE_N: u32 = 4_000_000;
static mut VOLATILE_SINK: f64 = 0.0;

#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let mut best_ns = u64::MAX;
    let mut total = 0.0f64;
    let mut run = 0;
    while run < 3 {
        let n = unsafe { core::ptr::read_volatile(&raw const VOLATILE_N) };
        let t0 = now_ns();
        total = price_batch(n);
        unsafe { core::ptr::write_volatile(&raw mut VOLATILE_SINK, total) };
        let dt = now_ns() - t0;
        if dt < best_ns {
            best_ns = dt;
        }
        run += 1;
    }
    // Round to cents/micro-units for deterministic cross-backend checksum
    let checksum = (total * 100.0) as u64;
    unsafe {
        printf(
            b"BENCH blackscholes checksum=%llu time_ns=%llu\n\0".as_ptr(),
            checksum,
            best_ns,
        );
    }
    0
}
