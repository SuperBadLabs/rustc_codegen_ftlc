use std::cell::Cell;
use std::ffi::{c_char, c_int, CStr};

thread_local! {
    static TLS_INIT: Cell<i64> = const { Cell::new(42) };
    static TLS_ZERO: Cell<i64> = const { Cell::new(0) };
}

#[used]
static USED_MARKER: [u8; 8] = *b"FTLCA64!";

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct BigStruct {
    a: u64,
    b: u64,
    c: u64,
    d: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Hfa3F32 {
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Hfa4F32 {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Hfa4F64 {
    x: f64,
    y: f64,
    z: f64,
    w: f64,
}

unsafe extern "C" {
    fn snprintf(buf: *mut c_char, size: usize, fmt: *const c_char, ...) -> c_int;
}

#[inline(never)]
#[no_mangle]
extern "C" fn ret_big_c(x: u64) -> BigStruct {
    BigStruct {
        a: x,
        b: x.wrapping_add(1),
        c: x.wrapping_mul(3),
        d: x ^ 0x55aa_55aa_55aa_55aa,
    }
}

#[inline(never)]
fn ret_big_rust(x: u64) -> BigStruct {
    BigStruct {
        a: x.wrapping_add(10),
        b: x.wrapping_add(20),
        c: x.wrapping_add(30),
        d: x.wrapping_add(40),
    }
}

#[inline(never)]
#[no_mangle]
extern "C" fn hfa3_add(a: Hfa3F32, b: Hfa3F32) -> Hfa3F32 {
    Hfa3F32 { x: a.x + b.x, y: a.y + b.y, z: a.z + b.z }
}

#[inline(never)]
#[no_mangle]
extern "C" fn hfa4_f32_scale(a: Hfa4F32, s: f32) -> Hfa4F32 {
    Hfa4F32 { x: a.x * s, y: a.y * s, z: a.z * s, w: a.w * s }
}

#[inline(never)]
#[no_mangle]
extern "C" fn hfa4_f64_add(a: Hfa4F64, b: Hfa4F64) -> Hfa4F64 {
    Hfa4F64 { x: a.x + b.x, y: a.y + b.y, z: a.z + b.z, w: a.w + b.w }
}

#[inline(never)]
#[no_mangle]
extern "C" fn pass_i128_odd(a: u64, b: i128, c: u64) -> u64 {
    let lo = b as u64;
    let hi = ((b as u128) >> 64) as u64;
    a.wrapping_add(lo).wrapping_add(hi.rotate_left(7)).wrapping_add(c.wrapping_mul(3))
}

#[inline(never)]
#[no_mangle]
extern "C" fn stack_narrow_c(
    r0: u64, r1: u64, r2: u64, r3: u64, r4: u64, r5: u64, r6: u64, r7: u64,
    s0: u8, s1: u16, s2: u32, s3: u64,
) -> u64 {
    let reg_sum = r0 + r1 + r2 + r3 + r4 + r5 + r6 + r7;
    reg_sum + (s0 as u64) * 1000 + (s1 as u64) * 100 + (s2 as u64) * 10 + s3
}

fn main() {
    // 1. sret (extern "C" & extern "Rust")
    let b1 = ret_big_c(std::hint::black_box(7));
    let b2 = ret_big_rust(std::hint::black_box(7));
    assert_eq!(b1, BigStruct { a: 7, b: 8, c: 21, d: 7 ^ 0x55aa_55aa_55aa_55aa });
    assert_eq!(b2, BigStruct { a: 17, b: 27, c: 37, d: 47 });

    // 2. HFA 3/4-register f32 & f64 pass/return
    let h3 = hfa3_add(
        std::hint::black_box(Hfa3F32 { x: 1.0, y: 2.0, z: 3.0 }),
        std::hint::black_box(Hfa3F32 { x: 10.0, y: 20.0, z: 30.0 }),
    );
    assert_eq!(h3, Hfa3F32 { x: 11.0, y: 22.0, z: 33.0 });

    let h4 = hfa4_f32_scale(
        std::hint::black_box(Hfa4F32 { x: 1.5, y: 2.5, z: 3.5, w: 4.5 }),
        std::hint::black_box(2.0),
    );
    assert_eq!(h4, Hfa4F32 { x: 3.0, y: 5.0, z: 7.0, w: 9.0 });

    let h4d = hfa4_f64_add(
        std::hint::black_box(Hfa4F64 { x: 0.5, y: 1.5, z: 2.5, w: 3.5 }),
        std::hint::black_box(Hfa4F64 { x: 4.0, y: 5.0, z: 6.0, w: 7.0 }),
    );
    assert_eq!(h4d, Hfa4F64 { x: 4.5, y: 6.5, z: 8.5, w: 10.5 });

    // 3. i128 after odd GPR count (Darwin unaligned vs Linux even-aligned)
    let x128 = ((0x1234_5678_9abc_def0u128) << 64 | 0x0fed_cba9_8765_4321u128) as i128;
    let r128 = pass_i128_odd(std::hint::black_box(11), std::hint::black_box(x128), std::hint::black_box(13));
    let expected128 = 11u64
        .wrapping_add(0x0fed_cba9_8765_4321u64)
        .wrapping_add(0x1234_5678_9abc_def0u64.rotate_left(7))
        .wrapping_add(39);
    assert_eq!(r128, expected128);

    // 4. >8 mixed narrow stack args (Darwin naturally packed vs Linux 8-byte slots)
    let sn = stack_narrow_c(
        1, 2, 3, 4, 5, 6, 7, 8,
        std::hint::black_box(0xAB),
        std::hint::black_box(0x1234),
        std::hint::black_box(0x0001_0002),
        std::hint::black_box(99),
    );
    assert_eq!(sn, 36 + 0xAB * 1000 + 0x1234 * 100 + 0x0001_0002 * 10 + 99);

    // 5. Indirect calls across sret, HFA4, i128, narrow stack args
    let f_big: extern "C" fn(u64) -> BigStruct = std::hint::black_box(ret_big_c);
    assert_eq!(f_big(9), ret_big_c(9));
    let f_h4: extern "C" fn(Hfa4F32, f32) -> Hfa4F32 = std::hint::black_box(hfa4_f32_scale);
    assert_eq!(f_h4(Hfa4F32 { x: 1.0, y: 2.0, z: 3.0, w: 4.0 }, 3.0), Hfa4F32 { x: 3.0, y: 6.0, z: 9.0, w: 12.0 });
    let f_128: extern "C" fn(u64, i128, u64) -> u64 = std::hint::black_box(pass_i128_odd);
    assert_eq!(f_128(11, x128, 13), expected128);
    let f_sn: extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64, u8, u16, u32, u64) -> u64 = std::hint::black_box(stack_narrow_c);
    assert_eq!(f_sn(1, 2, 3, 4, 5, 6, 7, 8, 0xAB, 0x1234, 0x0001_0002, 99), sn);

    // 6. C variadic snprintf (tests Darwin all-on-stack variadics!)
    let mut buf = [0u8; 128];
    let fmt = c"i=%d s=%s f=%.2f u=%llu";
    let msg = c"ftlc";
    let n = unsafe {
        snprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt.as_ptr(), 42 as c_int, msg.as_ptr(), 3.5f64, 9876543210u64)
    };
    assert!(n > 0);
    let s = unsafe { CStr::from_ptr(buf.as_ptr() as *const c_char) }.to_str().unwrap();
    assert_eq!(s, "i=42 s=ftlc f=3.50 u=9876543210");

    // 7. thread_local! (init + zero + multi-thread isolation)
    assert_eq!(TLS_INIT.with(|c| c.get()), 42);
    assert_eq!(TLS_ZERO.with(|c| c.get()), 0);
    TLS_INIT.with(|c| c.set(100));
    TLS_ZERO.with(|c| c.set(7));
    let child = std::thread::spawn(|| {
        let a = TLS_INIT.with(|c| c.get());
        let b = TLS_ZERO.with(|c| c.get());
        TLS_INIT.with(|c| c.set(200));
        (a, b, TLS_INIT.with(|c| c.get()))
    })
    .join()
    .unwrap();
    assert_eq!(child, (42, 0, 200));
    assert_eq!(TLS_INIT.with(|c| c.get()), 100);
    assert_eq!(TLS_ZERO.with(|c| c.get()), 7);

    // 8. #[used] static survival
    assert_eq!(std::hint::black_box(&USED_MARKER), b"FTLCA64!");

    println!("ABI_A64_OK s={s} sn={sn} r128={r128}");
}
