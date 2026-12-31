use std::cell::Cell;
use std::ffi::{c_char, c_int, CStr};

thread_local! {
    static TLS_INIT: Cell<i64> = const { Cell::new(42) };
    static TLS_ZERO: Cell<i64> = const { Cell::new(0) };
}

#[used]
static USED_MARKER: [u8; 8] = *b"FTLCA64!";

#[used]
static USED_ZERO: [u8; 64] = [0; 64];

static INTERIOR_ARR: [u64; 4] = [100, 200, 300, 400];
struct SyncPtr(*const u64);
unsafe impl Sync for SyncPtr {}
static INTERIOR_PTR: SyncPtr = SyncPtr(unsafe { INTERIOR_ARR.as_ptr().add(2) });

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Wrap128(i128);

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Vec2F32([f32; 2]);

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

#[inline(always)]
fn make_hfa3_inlined(x: f32, cond: bool) -> Hfa3F32 {
    if cond {
        Hfa3F32 { x, y: x + 1.0, z: x + 2.0 }
    } else {
        Hfa3F32 { x: x * 2.0, y: x * 3.0, z: x * 4.0 }
    }
}

#[inline(always)]
fn make_hfa4_inlined(x: f32, cond: bool) -> Hfa4F32 {
    if cond {
        Hfa4F32 { x, y: x + 1.0, z: x + 2.0, w: x + 3.0 }
    } else {
        Hfa4F32 { x: x * 2.0, y: x * 3.0, z: x * 4.0, w: x * 5.0 }
    }
}

#[inline(never)]
#[no_mangle]
extern "C" fn wrap128_roundtrip(w: Wrap128, bump: u64) -> Wrap128 {
    Wrap128(w.0.wrapping_add(bump as i128))
}

#[inline(never)]
#[no_mangle]
extern "C" fn vec2_f32_add(a: Vec2F32, b: Vec2F32) -> Vec2F32 {
    Vec2F32([a.0[0] + b.0[0], a.0[1] + b.0[1]])
}

#[inline(never)]
#[no_mangle]
extern "C" fn i128_at_x7(
    a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64,
    b: i128, c: i8, d: i128,
) -> u64 {
    let regs = a0 + a1 + a2 + a3 + a4 + a5 + a6;
    let bl = b as u64;
    let bh = ((b as u128) >> 64) as u64;
    let dl = d as u64;
    let dh = ((d as u128) >> 64) as u64;
    regs.wrapping_add(bl)
        .wrapping_add(bh.rotate_left(3))
        .wrapping_add(c as i64 as u64)
        .wrapping_add(dl)
        .wrapping_add(dh.rotate_left(5))
}

#[inline(never)]
#[no_mangle]
extern "C" fn hfa3_after_6_f32(
    f0: f32, f1: f32, f2: f32, f3: f32, f4: f32, f5: f32,
    h: Hfa3F32, tail: f32,
) -> f32 {
    f0 + f1 + f2 + f3 + f4 + f5 + h.x * 10.0 + h.y * 100.0 + h.z * 1000.0 + tail
}

#[inline(never)]
#[no_mangle]
extern "C" fn u32_zext_c(x: u32) -> u64 {
    x as u64
}

#[cfg(target_arch = "aarch64")]
#[inline(never)]
extern "C" fn v128_ten_args(
    a0: std::arch::aarch64::uint8x16_t,
    a1: std::arch::aarch64::uint8x16_t,
    a2: std::arch::aarch64::uint8x16_t,
    a3: std::arch::aarch64::uint8x16_t,
    a4: std::arch::aarch64::uint8x16_t,
    a5: std::arch::aarch64::uint8x16_t,
    a6: std::arch::aarch64::uint8x16_t,
    a7: std::arch::aarch64::uint8x16_t,
    a8: std::arch::aarch64::uint8x16_t,
    a9: std::arch::aarch64::uint8x16_t,
) -> u64 {
    unsafe {
        use std::arch::aarch64::*;
        let mut sum = 0u64;
        for v in [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9] {
            let mut b = [0u8; 16];
            vst1q_u8(b.as_mut_ptr(), v);
            sum = sum.wrapping_add(b[0] as u64 + b[15] as u64);
        }
        sum
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(never)]
extern "C" fn hva3_roundtrip(x: std::arch::aarch64::uint8x16x3_t) -> std::arch::aarch64::uint8x16x3_t {
    unsafe {
        use std::arch::aarch64::*;
        uint8x16x3_t(
            vaddq_u8(x.0, vdupq_n_u8(1)),
            vaddq_u8(x.1, vdupq_n_u8(2)),
            vaddq_u8(x.2, vdupq_n_u8(3)),
        )
    }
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

    // 8. #[used] static survival (initialized + zero-init BSS)
    assert_eq!(std::hint::black_box(&USED_MARKER), b"FTLCA64!");
    let uz = std::hint::black_box(&USED_ZERO);
    assert_eq!(uz[0], 0);
    assert_eq!(uz[63], 0);

    // 9. Static interior pointer (Mach-O double-addend regression)
    let ip = std::hint::black_box(INTERIOR_PTR.0);
    assert_eq!(unsafe { *ip }, 300);

    // 10. Inlined 3-reg & 4-reg HFA returns
    let ih3_t = make_hfa3_inlined(std::hint::black_box(2.0), std::hint::black_box(true));
    let ih3_f = make_hfa3_inlined(std::hint::black_box(2.0), std::hint::black_box(false));
    assert_eq!(ih3_t, Hfa3F32 { x: 2.0, y: 3.0, z: 4.0 });
    assert_eq!(ih3_f, Hfa3F32 { x: 4.0, y: 6.0, z: 8.0 });
    let ih4_t = make_hfa4_inlined(std::hint::black_box(3.0), std::hint::black_box(true));
    let ih4_f = make_hfa4_inlined(std::hint::black_box(3.0), std::hint::black_box(false));
    assert_eq!(ih4_t, Hfa4F32 { x: 3.0, y: 4.0, z: 5.0, w: 6.0 });
    assert_eq!(ih4_f, Hfa4F32 { x: 6.0, y: 9.0, z: 12.0, w: 15.0 });

    // 11. Wrap128(i128) & Vec2F32([f32; 2])
    let w128 = wrap128_roundtrip(std::hint::black_box(Wrap128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10)), std::hint::black_box(5));
    assert_eq!(w128, Wrap128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f15));
    let v2 = vec2_f32_add(
        std::hint::black_box(Vec2F32([1.25, 2.5])),
        std::hint::black_box(Vec2F32([3.75, 4.5])),
    );
    assert_eq!(v2, Vec2F32([5.0, 7.0]));

    // 12. i128 at x7 boundary + signed i8 + second i128 on 16B-aligned stack
    let b128 = ((0x1111_2222_3333_4444u128) << 64 | 0x5555_6666_7777_8888u128) as i128;
    let d128 = ((0xaaaa_bbbb_cccc_ddddu128) << 64 | 0xeeee_ffff_0000_1111u128) as i128;
    let exp_x7 = 28u64
        .wrapping_add(b128 as u64)
        .wrapping_add(((b128 as u128) >> 64) as u64 | 0)
        .wrapping_sub(((b128 as u128) >> 64) as u64)
        .wrapping_add((((b128 as u128) >> 64) as u64).rotate_left(3))
        .wrapping_add((-3i8) as i64 as u64)
        .wrapping_add(d128 as u64)
        .wrapping_add((((d128 as u128) >> 64) as u64).rotate_left(5));
    let got_x7 = i128_at_x7(
        1, 2, 3, 4, 5, 6, 7,
        std::hint::black_box(b128),
        std::hint::black_box(-3i8),
        std::hint::black_box(d128),
    );
    assert_eq!(got_x7, exp_x7);

    // 13. f32 HFA after 6 f32s (AAPCS64 Rule C.2/C.3 atomic spill)
    let got_hfa_spill = hfa3_after_6_f32(
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0,
        std::hint::black_box(Hfa3F32 { x: 2.0, y: 3.0, z: 4.0 }),
        std::hint::black_box(7.0),
    );
    assert_eq!(got_hfa_spill, 21.0 + 20.0 + 300.0 + 4000.0 + 7.0);

    // 14. u32 -> u64 zero-extension (direct & indirect)
    let uz_in = std::hint::black_box(0x89ab_cdefu32);
    assert_eq!(u32_zext_c(uz_in), 0x89ab_cdefu64);
    let uz_fp: extern "C" fn(u32) -> u64 = std::hint::black_box(u32_zext_c);
    assert_eq!(uz_fp(uz_in), 0x89ab_cdefu64);

    // 15. AArch64 NEON / HVA / spilled V128 / intrinsics regressions
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let vs: [uint8x16_t; 10] = core::array::from_fn(|i| {
            let mut arr = [0u8; 16];
            arr[0] = (i + 1) as u8;
            arr[15] = ((i + 1) * 10) as u8;
            vld1q_u8(arr.as_ptr())
        });
        let vsum = v128_ten_args(vs[0], vs[1], vs[2], vs[3], vs[4], vs[5], vs[6], vs[7], vs[8], vs[9]);
        assert_eq!(vsum, 55 + 550);

        let h_in = uint8x16x3_t(vdupq_n_u8(10), vdupq_n_u8(20), vdupq_n_u8(30));
        let h_out = hva3_roundtrip(std::hint::black_box(h_in));
        let mut hb = [0u8; 16];
        vst1q_u8(hb.as_mut_ptr(), h_out.0);
        assert_eq!(hb[0], 11);
        vst1q_u8(hb.as_mut_ptr(), h_out.1);
        assert_eq!(hb[0], 22);
        vst1q_u8(hb.as_mut_ptr(), h_out.2);
        assert_eq!(hb[0], 33);

        // vqtbl1q_u8 and vqtbl1_u8 (tbl1.v8i8!) with indices 8..=15
        let tbl_data: [u8; 16] = core::array::from_fn(|i| (100 + i) as u8);
        let idx_data: [u8; 16] = [8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 16, 255, 7, 15, 8, 2];
        let tbl = vld1q_u8(tbl_data.as_ptr());
        let idx = vld1q_u8(idx_data.as_ptr());
        let mut res = [0u8; 16];
        vst1q_u8(res.as_mut_ptr(), vqtbl1q_u8(tbl, idx));
        assert_eq!(res, [108, 109, 110, 111, 112, 113, 114, 115, 100, 101, 0, 0, 107, 115, 108, 102]);
        let idx8 = vld1_u8(idx_data.as_ptr());
        let mut res8 = [0u8; 8];
        vst1_u8(res8.as_mut_ptr(), vqtbl1_u8(tbl, idx8));
        assert_eq!(res8, [108, 109, 110, 111, 112, 113, 114, 115]);

        // vaddq_f64
        let da = vld1q_f64([1.5f64, 2.5].as_ptr());
        let db = vld1q_f64([3.25f64, 4.75].as_ptr());
        let mut dout = [0.0f64; 2];
        vst1q_f64(dout.as_mut_ptr(), vaddq_f64(da, db));
        assert_eq!(dout, [4.75, 7.25]);

        // vrecpsq_f32(0.0, +Inf) == 2.0
        let rz = vdupq_n_f32(0.0);
        let ri = vdupq_n_f32(f32::INFINITY);
        let mut rout = [0.0f32; 4];
        vst1q_f32(rout.as_mut_ptr(), vrecpsq_f32(rz, ri));
        assert_eq!(rout, [2.0; 4]);

        // vqrdmlshq_s32 halfway rounding & i32::MIN * i32::MIN
        let qa = vdupq_n_s32(0);
        let qb = vdupq_n_s32(i32::MIN);
        let qc = vdupq_n_s32(i32::MIN);
        let mut qout = [0i32; 4];
        vst1q_s32(qout.as_mut_ptr(), vqrdmlshq_s32(qa, qb, qc));
        assert_eq!(qout, [i32::MIN; 4]);
    }

    println!("ABI_A64_OK s={s} sn={sn} r128={r128}");
}
