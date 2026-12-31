#![cfg(target_arch = "x86_64")]
#![allow(unused_unsafe, dead_code)]

use std::arch::asm;
use std::arch::x86_64::*;

extern "C" {
    #[link_name = "\u{1}strlen"]
    fn literal_prefix_strlen(s: *const std::os::raw::c_char) -> usize;
}

fn test_link_name_no_mangle_prefix() {
    let s = b"ftlc_ok\0";
    let n = unsafe { literal_prefix_strlen(s.as_ptr().cast()) };
    assert_eq!(n, 7);
}

fn test_xgetbv_asm() {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "xgetbv",
            in("ecx") 0u32,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags),
        );
    }
    assert_eq!(hi, 0, "xgetbv hi should be 0");
    assert_eq!(lo & 0x7, 0x7, "xgetbv should report X87|SSE|AVX on x86-64-v3");
    assert_eq!(lo & 0xE0, 0, "xgetbv should not report AVX-512 OS state");
}

#[target_feature(enable = "sse4.1")]
unsafe fn test_phminposuw() {
    // Distinct values, min at lane 5
    let a = _mm_setr_epi16(100, 50, 200, 7, 99, 3, 40000u16 as i16, 12);
    let r = _mm_minpos_epu16(a);
    let out: [u16; 8] = std::mem::transmute(r);
    assert_eq!(out, [3, 5, 0, 0, 0, 0, 0, 0]);

    // Tie-breaking: lowest index wins (lane 2 over lane 6)
    let b = _mm_setr_epi16(500, 500, 42, 99, 65535u16 as i16, 100, 42, 500);
    let r2 = _mm_minpos_epu16(b);
    let out2: [u16; 8] = std::mem::transmute(r2);
    assert_eq!(out2, [42, 2, 0, 0, 0, 0, 0, 0]);

    // Unsigned ordering: 0x8000 (32768) > 1
    let c = _mm_setr_epi16(0x8000u16 as i16, 0xFFFFu16 as i16, 1, 2, 3, 4, 5, 6);
    let r3 = _mm_minpos_epu16(c);
    let out3: [u16; 8] = std::mem::transmute(r3);
    assert_eq!(out3, [1, 2, 0, 0, 0, 0, 0, 0]);
}

#[target_feature(enable = "sse4.2")]
unsafe fn test_pcmpstr_family() {
    // roaring's exact mode: EQUAL_ANY | UWORD_OPS | UNIT_MASK
    const MODE_U16_ANY_UNIT: i32 = _SIDD_UWORD_OPS | _SIDD_CMP_EQUAL_ANY | _SIDD_UNIT_MASK;
    let needle = _mm_setr_epi16(0, 5, 10, 15, 20, 25, 30, 35);
    let hay = _mm_setr_epi16(1, 5, 0, 12, 20, 99, 35, 2);

    // Explicit length (includes zero element as valid!)
    let re = _mm_cmpestrm::<MODE_U16_ANY_UNIT>(needle, 8, hay, 8);
    let oe: [u16; 8] = std::mem::transmute(re);
    assert_eq!(oe, [0, 0xFFFF, 0xFFFF, 0, 0xFFFF, 0, 0xFFFF, 0]);

    // Implicit length (stops at first zero element: needle valid={0? none!})
    let n2 = _mm_setr_epi16(5, 10, 15, 0, 20, 25, 30, 35);
    let h2 = _mm_setr_epi16(1, 10, 20, 5, 0, 15, 30, 2);
    let ri = _mm_cmpistrm::<MODE_U16_ANY_UNIT>(n2, h2);
    let oi: [u16; 8] = std::mem::transmute(ri);
    assert_eq!(oi, [0, 0xFFFF, 0, 0xFFFF, 0, 0, 0, 0]);

    // BIT_MASK + UBYTE_OPS + EQUAL_ANY
    const MODE_U8_ANY_BIT: i32 = _SIDD_UBYTE_OPS | _SIDD_CMP_EQUAL_ANY | _SIDD_BIT_MASK;
    let nb = _mm_setr_epi8(b'a' as i8, b'e' as i8, b'i' as i8, b'o' as i8, b'u' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let hb = _mm_setr_epi8(b'h' as i8, b'e' as i8, b'l' as i8, b'l' as i8, b'o' as i8, b'!' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let rb = _mm_cmpistrm::<MODE_U8_ANY_BIT>(nb, hb);
    let ob: [u16; 8] = std::mem::transmute(rb);
    assert_eq!(ob[0], (1 << 1) | (1 << 4));
    assert_eq!(ob[1..], [0; 7]);

    // RANGES: 'a'..'z'
    const MODE_RANGE: i32 = _SIDD_UBYTE_OPS | _SIDD_CMP_RANGES | _SIDD_BIT_MASK;
    let rng = _mm_setr_epi8(b'a' as i8, b'z' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let txt = _mm_setr_epi8(b'A' as i8, b'b' as i8, b'9' as i8, b'z' as i8, b'a' as i8, b'!' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let rr = _mm_cmpestrm::<MODE_RANGE>(rng, 2, txt, 6);
    let or_: [u16; 8] = std::mem::transmute(rr);
    assert_eq!(or_[0], (1 << 1) | (1 << 3) | (1 << 4));

    // EQUAL_EACH
    const MODE_EQ_EACH: i32 = _SIDD_UWORD_OPS | _SIDD_CMP_EQUAL_EACH | _SIDD_BIT_MASK;
    let e1 = _mm_setr_epi16(1, 2, 3, 4, 0, 0, 0, 0);
    let e2 = _mm_setr_epi16(1, 9, 3, 8, 0, 0, 0, 0);
    let ree = _mm_cmpestrm::<MODE_EQ_EACH>(e1, 4, e2, 4);
    let oee: [u16; 8] = std::mem::transmute(ree);
    // lanes 0,2 equal valid; lanes 4,5,6,7 both invalid -> 1
    assert_eq!(oee[0], 0b1111_0101);

    // EQUAL_ORDERED + pcmpestri LSB / MSB
    const MODE_ORD_LSB: i32 = _SIDD_UBYTE_OPS | _SIDD_CMP_EQUAL_ORDERED | _SIDD_LEAST_SIGNIFICANT;
    const MODE_ORD_MSB: i32 = _SIDD_UBYTE_OPS | _SIDD_CMP_EQUAL_ORDERED | _SIDD_MOST_SIGNIFICANT;
    let pat = _mm_setr_epi8(b'a' as i8, b'b' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let str_ = _mm_setr_epi8(b'x' as i8, b'a' as i8, b'b' as i8, b'y' as i8, b'a' as i8, b'b' as i8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    assert_eq!(_mm_cmpestri::<MODE_ORD_LSB>(pat, 2, str_, 6), 1);
    assert_eq!(_mm_cmpestri::<MODE_ORD_MSB>(pat, 2, str_, 6), 4);
    assert_eq!(_mm_cmpistri::<MODE_ORD_LSB>(pat, str_), 1);

    // NEGATIVE_POLARITY
    const MODE_NEG: i32 = _SIDD_UWORD_OPS | _SIDD_CMP_EQUAL_ANY | _SIDD_NEGATIVE_POLARITY | _SIDD_BIT_MASK;
    let rn = _mm_cmpestrm::<MODE_NEG>(needle, 8, hay, 8);
    let on: [u16; 8] = std::mem::transmute(rn);
    // Positive bits were 1,2,4,6 (0b0101_0110) -> inverted low 8 bits = 0b1010_1001
    assert_eq!(on[0], 0b1010_1001);
}

#[target_feature(enable = "avx512f,avx512bw,avx512dq,avx512vl,avx512vbmi,avx512vbmi2,avx512vnni")]
unsafe fn test_avx512_emulated_families() {
    // pavg.b.512
    let mut ab = [0u8; 64];
    let mut bb = [0u8; 64];
    for i in 0..64 {
        ab[i] = (i * 3) as u8;
        bb[i] = (i * 5 + 1) as u8;
    }
    let va = _mm512_loadu_si512(ab.as_ptr().cast());
    let vb = _mm512_loadu_si512(bb.as_ptr().cast());
    let pavg = _mm512_avg_epu8(va, vb);
    let mut out_pavg = [0u8; 64];
    _mm512_storeu_si512(out_pavg.as_mut_ptr().cast(), pavg);
    for i in 0..64 {
        let exp = ((ab[i] as u16 + bb[i] as u16 + 1) >> 1) as u8;
        assert_eq!(out_pavg[i], exp, "pavg.b.512 mismatch at {i}");
    }

    // pmaddubs.w.512
    let mut ub = [0u8; 64];
    let mut sb = [0i8; 64];
    for i in 0..64 {
        ub[i] = (i * 4) as u8;
        sb[i] = (i as i32 - 32) as i8;
    }
    let vu = _mm512_loadu_si512(ub.as_ptr().cast());
    let vs = _mm512_loadu_si512(sb.as_ptr().cast());
    let pm = _mm512_maddubs_epi16(vu, vs);
    let mut out_pm = [0i16; 32];
    _mm512_storeu_si512(out_pm.as_mut_ptr().cast(), pm);
    for i in 0..32 {
        let s = ub[2 * i] as i32 * sb[2 * i] as i32 + ub[2 * i + 1] as i32 * sb[2 * i + 1] as i32;
        let exp = s.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        assert_eq!(out_pm[i], exp, "pmaddubs.w.512 mismatch at {i}");
    }

    // packuswb.512
    let pku = _mm512_packus_epi16(vs, vu);
    let mut out_pku = [0u8; 64];
    _mm512_storeu_si512(out_pku.as_mut_ptr().cast(), pku);
    assert_eq!(out_pku[0], 0); // clamped negative

    // vpermi2var.d.512 & ps.256 & qi.512
    let mut ia = [0i32; 16];
    let mut ib = [0i32; 16];
    let mut ix = [0i32; 16];
    for i in 0..16 {
        ia[i] = i as i32 + 10;
        ib[i] = i as i32 + 100;
        ix[i] = ((i * 3) % 32) as i32;
    }
    let vp = _mm512_permutex2var_epi32(
        _mm512_loadu_si512(ia.as_ptr().cast()),
        _mm512_loadu_si512(ix.as_ptr().cast()),
        _mm512_loadu_si512(ib.as_ptr().cast()),
    );
    let mut out_vp = [0i32; 16];
    _mm512_storeu_si512(out_vp.as_mut_ptr().cast(), vp);
    for i in 0..16 {
        let k = (ix[i] & 31) as usize;
        let exp = if k < 16 { ia[k] } else { ib[k - 16] };
        assert_eq!(out_vp[i], exp, "vpermi2var.d.512 mismatch at {i}");
    }

    let fa = _mm256_setr_ps(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0);
    let fb = _mm256_setr_ps(10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0);
    let fi = _mm256_setr_epi32(0, 8, 1, 9, 2, 10, 3, 11);
    let fp = _mm256_permutex2var_ps(fa, fi, fb);
    let mut out_fp = [0.0f32; 8];
    _mm256_storeu_ps(out_fp.as_mut_ptr(), fp);
    assert_eq!(out_fp, [1.0, 10.0, 2.0, 20.0, 3.0, 30.0, 4.0, 40.0]);

    // vpermi2var.qi.512 & permvar.qi.512
    let mut ba = [0u8; 64];
    let mut bb2 = [0u8; 64];
    let mut bix = [0u8; 64];
    for i in 0..64 {
        ba[i] = i as u8;
        bb2[i] = (i + 100) as u8;
        bix[i] = ((i * 5) % 128) as u8;
    }
    let bp = _mm512_permutex2var_epi8(
        _mm512_loadu_si512(ba.as_ptr().cast()),
        _mm512_loadu_si512(bix.as_ptr().cast()),
        _mm512_loadu_si512(bb2.as_ptr().cast()),
    );
    let mut out_bp = [0u8; 64];
    _mm512_storeu_si512(out_bp.as_mut_ptr().cast(), bp);
    for i in 0..64 {
        let k = (bix[i] & 127) as usize;
        let exp = if k < 64 { ba[k] } else { bb2[k - 64] };
        assert_eq!(out_bp[i], exp, "vpermi2var.qi.512 mismatch at {i}");
    }
    let bp1 = _mm512_permutexvar_epi8(
        _mm512_loadu_si512(bix.as_ptr().cast()),
        _mm512_loadu_si512(ba.as_ptr().cast()),
    );
    let mut out_bp1 = [0u8; 64];
    _mm512_storeu_si512(out_bp1.as_mut_ptr().cast(), bp1);
    for i in 0..64 {
        assert_eq!(out_bp1[i], ba[(bix[i] & 63) as usize]);
    }

    // sllv.w.512 (including saturating count >= 16)
    let mut wv = [0u16; 32];
    let mut wc = [0u16; 32];
    for i in 0..32 {
        wv[i] = 3;
        wc[i] = i as u16;
    }
    let ws = _mm512_sllv_epi16(
        _mm512_loadu_si512(wv.as_ptr().cast()),
        _mm512_loadu_si512(wc.as_ptr().cast()),
    );
    let mut out_ws = [0u16; 32];
    _mm512_storeu_si512(out_ws.as_mut_ptr().cast(), ws);
    for i in 0..32 {
        let exp = if i >= 16 { 0 } else { 3u16 << i };
        assert_eq!(out_ws[i], exp, "sllv.w.512 mismatch at {i}");
    }

    // rcp14.ps.512
    let rcp = _mm512_rcp14_ps(_mm512_set1_ps(4.0));
    let mut out_rcp = [0.0f32; 16];
    _mm512_storeu_ps(out_rcp.as_mut_ptr(), rcp);
    assert!((out_rcp[0] - 0.25).abs() < 1e-4);

    // roundscale.ps.512 (floor)
    let rf = _mm512_roundscale_ps::<0x01>(_mm512_set1_ps(2.75));
    let mut out_rf = [0.0f32; 16];
    _mm512_storeu_ps(out_rf.as_mut_ptr(), rf);
    assert_eq!(out_rf[0], 2.0);

    // range.ps.512 (max, sign from cmp = 0b0101)
    let ra = _mm512_set1_ps(-3.0);
    let rb = _mm512_set1_ps(2.0);
    let rr = _mm512_range_ps::<0x05>(ra, rb);
    let mut out_rr = [0.0f32; 16];
    _mm512_storeu_ps(out_rr.as_mut_ptr(), rr);
    assert_eq!(out_rr[0], 2.0);

    // cmp.ps.mask.512 (LT)
    let cm = _mm512_cmp_ps_mask::<_CMP_LT_OQ>(
        _mm512_setr_ps(1.0, 5.0, 3.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        _mm512_set1_ps(3.0),
    );
    assert_eq!(cm & 0xF, 0b1001);

    // vpdpbusd.256
    let src_dp = _mm256_set1_epi32(10);
    let u_dp = _mm256_set1_epi8(2);
    let s_dp = _mm256_set1_epi8(-3);
    let dp = _mm256_dpbusd_epi32(src_dp, u_dp, s_dp);
    let mut out_dp = [0i32; 8];
    _mm256_storeu_si256(out_dp.as_mut_ptr().cast(), dp);
    // 10 + 4 * (2 * -3) = -14
    assert_eq!(out_dp, [-14; 8]);

    // mask.compress.w.128 (roaring)
    let cw = _mm_setr_epi16(10, 20, 30, 40, 50, 60, 70, 80);
    let csrc = _mm_set1_epi16(-1);
    let cp = _mm_mask_compress_epi16(csrc, 0b0101_0011, cw);
    let out_cp: [i16; 8] = std::mem::transmute(cp);
    assert_eq!(out_cp, [10, 20, 50, 70, -1, -1, -1, -1]);
}

fn main() {
    test_link_name_no_mangle_prefix();
    test_xgetbv_asm();
    unsafe {
        if is_x86_feature_detected!("sse4.1") {
            test_phminposuw();
        }
        if is_x86_feature_detected!("sse4.2") {
            test_pcmpstr_family();
        }
        // Emulated pure-IR AVX-512 tests run safely even on non-AVX-512 CPUs!
        test_avx512_emulated_families();
    }
    println!("X86_SIMD_EXT_OK");
}
