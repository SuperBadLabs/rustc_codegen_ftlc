use std::collections::{BTreeMap, HashMap};
use std::convert::TryInto;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

trait Scorer {
    fn score(&self, x: i64) -> i64;
}

struct Linear {
    a: i64,
    b: i64,
    drops: Arc<AtomicU64>,
}

impl Scorer for Linear {
    fn score(&self, x: i64) -> i64 {
        self.a * x + self.b
    }
}

impl Drop for Linear {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn test_vec_and_utf8() -> u64 {
    let mut v = vec![9i64, -3, 7, 1, 5, -3, 4, 2, 8, 0];
    v.sort();
    v.dedup();
    let s = "héllo-rust-FTLC-αβγ!";
    let mut char_sum = 0u64;
    for (idx, ch) in s.char_indices() {
        assert!(s.is_char_boundary(idx));
        char_sum = char_sum.wrapping_add((idx as u64 + 1) * (ch as u64));
    }
    let sub = &s[s.find("FTLC").unwrap()..];
    assert!(sub.starts_with("FTLC-"));
    let vsum: i64 = v.iter().sum();
    (vsum as u64).wrapping_mul(31).wrapping_add(char_sum)
}

fn test_collections() -> u64 {
    let mut hm: HashMap<String, i64> = HashMap::new();
    let mut bt: BTreeMap<i64, String> = BTreeMap::new();
    for i in 0..256i64 {
        let k = format!("key_{:03}", i);
        hm.insert(k.clone(), i * i - 3 * i);
        bt.insert(i * 7 % 256, k);
    }
    let mut acc = 0i64;
    for i in 0..256i64 {
        let k = format!("key_{:03}", i);
        acc += *hm.get(&k).unwrap();
    }
    let first_k = bt.first_key_value().unwrap().1.len() as i64;
    let last_k = bt.last_key_value().unwrap().1.len() as i64;
    (acc + first_k * 100 + last_k) as u64
}

fn test_i128_and_narrow() -> u64 {
    let a: u128 = 1_000_000_000_000_000_000_000_000u128;
    let b: u128 = 97u128;
    let q = a / b;
    let r = a % b;
    assert_eq!(q * b + r, a);
    let neg: i128 = -123_456_789_012_345_678_901_234i128;
    let nq = neg / 1000i128;
    let nr = neg % 1000i128;
    assert_eq!(nq * 1000 + nr, neg);
    let sh = (a >> 40) ^ (b << 65);

    // Narrow signed/unsigned i8/i16 comparisons (catches SExt8/SExt16 bugs!)
    let bytes: [u8; 6] = [0x00, 0x74, 0x7f, 0x80, 0xc0, 0xff];
    let mut narrow_mask = 0u64;
    for (i, &byte) in bytes.iter().enumerate() {
        if (byte as i8) >= -0x40 {
            narrow_mask |= 1u64 << i;
        }
    }
    assert_eq!(narrow_mask, 0b110111); // 0x00, 0x74, 0x7f, 0xc0, 0xff are >= -64; 0x80 (-128) is not

    let s16: i16 = -300;
    assert!(s16 < 100);
    assert!((s16 as i64) == -300);

    // Narrow overflowing arithmetic (0u8..=255u8 inclusive range + i8/u16/i16 overflow)
    let mut byte_sum = 0u64;
    for b in 0u8..=255u8 {
        byte_sum += b as u64;
    }
    assert_eq!(byte_sum, 32640);
    assert_eq!(255u8.overflowing_add(1), (0, true));
    assert_eq!(0u8.overflowing_sub(1), (255, true));
    assert_eq!(127i8.overflowing_add(1), (-128, true));
    assert_eq!((-128i8).overflowing_sub(1), (127, true));
    assert_eq!(65535u16.overflowing_add(1), (0, true));
    assert_eq!(300u16.overflowing_mul(300), (24464, true));
    assert_eq!(250u8.saturating_add(20), 255);
    assert_eq!(5u8.saturating_sub(20), 0);

    // Option<char> niche discrimination
    let chars: [Option<char>; 4] = [Some('a'), None, Some('\0'), Some('λ')];
    let mut opt_acc = 0u64;
    for c in chars {
        if let Some(ch) = c {
            opt_acc = opt_acc * 37 + (ch as u64) + 1;
        }
    }

    (q as u64)
        .wrapping_add(r as u64)
        .wrapping_add(sh as u64)
        .wrapping_add(narrow_mask)
        .wrapping_add(opt_acc)
}

fn test_dyn_drop_and_threads() -> (u64, u64, u64) {
    let drops = Arc::new(AtomicU64::new(0));
    let mut dyn_sum = 0i64;
    {
        let scorers: Vec<Box<dyn Scorer>> = vec![
            Box::new(Linear { a: 3, b: 5, drops: drops.clone() }),
            Box::new(Linear { a: -2, b: 17, drops: drops.clone() }),
            Box::new(Linear { a: 7, b: 1, drops: drops.clone() }),
        ];
        for s in &scorers {
            dyn_sum += s.score(10);
        }
    }
    let drop_cnt = drops.load(Ordering::SeqCst);

    let counter = Arc::new(AtomicU64::new(0));
    let max_seen = Arc::new(AtomicU64::new(0));
    let log = Arc::new(Mutex::new(Vec::<u64>::new()));
    let mut handles = Vec::new();
    for tid in 0..4u64 {
        let c = counter.clone();
        let m = max_seen.clone();
        let l = log.clone();
        handles.push(thread::spawn(move || {
            let mut local = 0u64;
            for i in 0..500u64 {
                c.fetch_add(1, Ordering::Relaxed);
                m.fetch_max(tid * 1000 + i, Ordering::Relaxed);
                local += i;
            }
            l.lock().unwrap().push(local);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let log_sum: u64 = log.lock().unwrap().iter().sum();
    (
        (dyn_sum as u64).wrapping_add(drop_cnt * 1000),
        counter.load(Ordering::SeqCst) + max_seen.load(Ordering::SeqCst),
        log_sum,
    )
}

fn test_file_io() -> usize {
    let path = "/tmp/rustc_codegen_ftlc_std_io_test.txt";
    let payload = "rustc_codegen_ftlc std file I/O ok: 0123456789";
    std::fs::write(path, payload).unwrap();
    let back = std::fs::read_to_string(path).unwrap();
    let _ = std::fs::remove_file(path);
    assert_eq!(back, payload);
    back.len()
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Vec2f {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Pair2d {
    a: f64,
    b: f64,
}

#[inline(never)]
extern "C" fn add_vec2f(u: Vec2f, v: Vec2f) -> Vec2f {
    Vec2f { x: u.x + v.x, y: u.y + v.y }
}

#[inline(never)]
extern "C" fn mix_pair2d(p: Pair2d, s: f64) -> Pair2d {
    Pair2d { a: p.a * s + p.b.floor(), b: p.b.ceil() - p.a.trunc() }
}

#[inline(never)]
fn test_wave1_abi_fp_u128() -> u64 {
    let v = add_vec2f(Vec2f { x: 1.5, y: -2.25 }, Vec2f { x: 3.25, y: 4.5 });
    let p = mix_pair2d(Pair2d { a: 2.75, b: -3.25 }, 4.0);
    let m1 = (-3.7f64).floor() + (2.3f64).ceil() + (-2.9f64).trunc() + (2.6f64).round();
    let m2 = (1.0f64).sin().mul_add(100.0, (0.5f64).cos() * 100.0);
    let m3 = (2.0f64).powf(5.0) + (16.0f64).log2();
    let sat_u64 = (1.5e19f64) as u64;
    let sat_u32 = (3_500_000_000.0f64) as u32;
    let sat_nan = f64::NAN as i32;
    let sat_neg = (-50.0f64) as u8;
    let sat_big = (999.0f64) as u8;
    let x128: u128 = 0x0000_1234_5678_9abc_def0_0000_0000_0080u128;
    let bits128 = (x128.leading_zeros() as u64)
        ^ ((x128.trailing_zeros() as u64) << 8)
        ^ ((x128.count_ones() as u64) << 16)
        ^ (x128.swap_bytes().rotate_left(13) as u64);
    let u32_max: u32 = "4294967295".parse().unwrap();
    let narrow_z = (0x08u8.leading_zeros() as u64)
        + (0x08u8.trailing_zeros() as u64) * 10
        + (0x0040u16.leading_zeros() as u64) * 100
        + (0x0040u16.trailing_zeros() as u64) * 1000;
    let mut h = (v.x.to_bits() as u64) ^ ((v.y.to_bits() as u64) << 32);
    h = h.wrapping_add((p.a as i64 as u64).wrapping_mul(31));
    h = h.wrapping_add((p.b as i64 as u64).wrapping_mul(17));
    h = h.wrapping_add((m1 as i64 as u64).wrapping_mul(13));
    h = h.wrapping_add((m2 as i64 as u64).wrapping_mul(7));
    h = h.wrapping_add((m3 as i64 as u64).wrapping_mul(5));
    h ^= sat_u64 ^ (sat_u32 as u64) ^ (sat_nan as u64) ^ (sat_neg as u64) ^ ((sat_big as u64) << 4);
    h ^= bits128 ^ (u32_max as u64) ^ narrow_z;
    h
}

trait SuperVal {
    fn super_val(&self) -> u64;
}
trait SubVal: SuperVal {
    fn sub_val(&self) -> u64;
}
struct UpcastItem(u64);
impl SuperVal for UpcastItem {
    fn super_val(&self) -> u64 { self.0.wrapping_mul(3).wrapping_add(7) }
}
impl SubVal for UpcastItem {
    fn sub_val(&self) -> u64 { self.0.wrapping_mul(5).wrapping_add(11) }
}

#[inline(never)]
fn pack_narrow_shift(packed: u64) -> usize {
    // Reproducer for narrow u8 truncation from shifted u64 followed by u8 / 128 indexing.
    let lo = packed as u8;
    let hi = (packed >> 8) as u8;
    let mut buckets = [0u128; 2];
    buckets[usize::from(lo / 128)] |= 1u128 << (lo & 127);
    buckets[usize::from(hi / 128)] |= 1u128 << (hi & 127);
    (buckets[0].count_ones() + buckets[1].count_ones() * 10) as usize
}

#[inline(never)]
fn call_boxed_fn_once(f: Box<dyn FnOnce(u64) -> u64>, x: u64) -> u64 {
    f(x)
}

#[inline(never)]
fn test_wave6_upcast_narrow_trunc() -> u64 {
    let mut acc = 0u64;
    for i in 0..8u64 {
        let packed = (0xDEAD_BEEFu64 << 16) | ((i * 37) << 8) | (i * 19 + 130);
        acc = acc.wrapping_add(pack_narrow_shift(packed) as u64);
    }
    let sub: Box<dyn SubVal> = Box::new(UpcastItem(42));
    let s1 = sub.sub_val();
    let sup: Box<dyn SuperVal> = sub;
    let s2 = sup.super_val();
    let bonus = 17u64;
    let f: Box<dyn FnOnce(u64) -> u64> = Box::new(move |x| x.wrapping_mul(13).wrapping_add(bonus));
    let s3 = call_boxed_fn_once(f, 99);
    let u64_max: u64 = "18446744073709551615".parse().unwrap();
    let mul_boundary = (u64::MAX / 1000).checked_mul(1000).unwrap();
    let mul_ovf = (u64::MAX / 1000 + 1).checked_mul(1000).is_none() as u64;
    acc ^ (s1 << 16) ^ (s2 << 8) ^ s3 ^ u64_max ^ mul_boundary ^ mul_ovf
}

#[inline(never)]
fn div_rem_i128(a: i128, b: i128) -> (i128, i128) {
    (a / b, a % b)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct BitSet256([u128; 2]);

#[inline(never)]
fn bitset_from_bytes(b: &[u8; 32]) -> BitSet256 {
    let lo = u128::from_le_bytes(b[0..16].try_into().unwrap());
    let hi = u128::from_le_bytes(b[16..32].try_into().unwrap());
    BitSet256([lo, hi])
}

#[inline(never)]
fn bitset_roundtrip(b: &[u8; 32]) -> (u128, u128) {
    let s = bitset_from_bytes(std::hint::black_box(b));
    (s.0[0], s.0[1])
}

#[inline(never)]
fn f32_snan_cmp() -> u64 {
    let snan_pos = f32::from_bits(0x7f80_0001);
    let qnan_pos = f32::from_bits(0x7fc0_0000);
    let snan_neg = f32::from_bits(0xff80_0001);
    let qnan_neg = f32::from_bits(0xffc0_0000);
    let c1 = (snan_pos.total_cmp(&qnan_pos) as i8 + 1) as u64;
    let c2 = (qnan_pos.total_cmp(&snan_pos) as i8 + 1) as u64;
    let c3 = (snan_neg.total_cmp(&qnan_neg) as i8 + 1) as u64;
    let c4 = (qnan_neg.total_cmp(&snan_neg) as i8 + 1) as u64;
    c1 | (c2 << 2) | (c3 << 4) | (c4 << 6)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq,sse2,sse4.2,avx2")]
unsafe fn test_v032_x86_intrinsics() -> u64 {
    use std::arch::x86_64::*;
    let a = _mm_set_epi64x(0x0123_4567_89ab_cdefu64 as i64, 0xfedc_ba98_7654_3210u64 as i64);
    let b = _mm_set_epi64x(0x1111_2222_3333_4444u64 as i64, 0x5555_6666_7777_8888u64 as i64);
    let p10 = _mm_clmulepi64_si128::<0x10>(a, b);
    let p11 = _mm_clmulepi64_si128::<0x11>(a, b);
    let pcl = (_mm_extract_epi64::<0>(p10) as u64)
        ^ (_mm_extract_epi64::<1>(p10) as u64)
        ^ (_mm_extract_epi64::<0>(p11) as u64)
        ^ (_mm_extract_epi64::<1>(p11) as u64);

    let mut out_s = 0u64;
    let bout = _subborrow_u64(1, 0, 5, &mut out_s);
    let mut out_a = 0u64;
    let cout = _addcarry_u64(1, u64::MAX, 0, &mut out_a);
    let carry_acc = out_s ^ (bout as u64) ^ out_a.rotate_left(7) ^ ((cout as u64) << 1);

    let va = _mm256_set1_epi8(0x7fu8 as i8);
    let vb = _mm256_set1_epi8(0x02u8 as i8);
    let vavg = _mm256_avg_epu8(va, vb);
    let avg_lo = _mm256_extract_epi64::<0>(vavg) as u64;

    let crc = _mm_crc32_u8(0xdead_beef, 0x42) as u64;

    let t1 = _rdtsc();
    let t2 = _rdtsc();
    let tsc_ok = (t2 >= t1) as u64;

    pcl ^ carry_acc ^ avg_lo ^ crc ^ tsc_ok
}

#[inline(never)]
fn opt_i128_rt(x: Option<i128>) -> Option<i128> {
    x
}

#[inline(never)]
fn pair_i128_bool(p: (i128, bool)) -> (i128, bool) {
    (p.0.wrapping_add(1), !p.1)
}

#[inline(never)]
fn pair_bool_i128(p: (bool, i128)) -> i128 {
    if p.0 { p.1 } else { -1 }
}

#[inline(never)]
fn match_i128(x: i128) -> u64 {
    match x {
        i128::MIN => 11,
        0 => 22,
        1 => 33,
        _ => 44,
    }
}

#[inline(never)]
fn test_v032_regressions() -> u64 {
    let (q, r) = div_rem_i128(std::hint::black_box(-100i128), std::hint::black_box(7i128));
    assert_eq!((q, r), (-14, -2));
    let (q2, r2) = div_rem_i128(std::hint::black_box(-3i128), std::hint::black_box(2i128));
    assert_eq!((q2, r2), (-1, -1));
    assert_eq!(opt_i128_rt(std::hint::black_box(Some(10))), Some(10));
    assert_eq!(opt_i128_rt(std::hint::black_box(Some(i128::MIN))), Some(i128::MIN));
    assert_eq!(opt_i128_rt(std::hint::black_box(None)), None);
    assert_eq!(pair_i128_bool(std::hint::black_box((i128::MIN, true))), (i128::MIN + 1, false));
    assert_eq!(pair_bool_i128(std::hint::black_box((true, i128::MIN))), i128::MIN);
    assert_eq!(match_i128(std::hint::black_box(i128::MIN)), 11);
    assert_eq!(match_i128(std::hint::black_box(0)), 22);
    assert_eq!(match_i128(std::hint::black_box(1)), 33);
    assert_eq!(match_i128(std::hint::black_box(7)), 44);
    let nz: Option<std::num::NonZeroI128> = std::num::NonZeroI128::new(std::hint::black_box(1i128 << 80));
    assert_eq!(nz.map(|v| v.get()), Some(1i128 << 80));
    assert_eq!(std::hint::black_box(i128::MIN).to_string(), "-170141183460469231731687303715884105728");
    assert_eq!(std::hint::black_box(-10i128).div_euclid(std::hint::black_box(-3i128)), 4);
    assert_eq!((-10i32).div_euclid(-3), 4);
    assert_eq!((-10i32).clamp(5, 10), 5);
    assert_eq!((-10i16).div_euclid(-3), 4);
    assert_eq!((-10i8).div_euclid(-3), 4);
    assert_eq!(std::hint::black_box(5i128).saturating_neg(), -5);
    assert_eq!(std::hint::black_box(i128::MIN).saturating_neg(), i128::MAX);
    assert_eq!(std::hint::black_box(u128::MAX).saturating_add(1), u128::MAX);
    assert_eq!(std::hint::black_box(0u128).saturating_sub(1), 0);
    assert_eq!(std::hint::black_box(i128::MAX).saturating_add(1), i128::MAX);
    assert_eq!(std::hint::black_box(i128::MIN).saturating_sub(1), i128::MIN);
    let mut raw = [0u8; 32];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(13).wrapping_add(5);
    }
    let (lo, hi) = bitset_roundtrip(&raw);
    assert_eq!(lo, u128::from_le_bytes(raw[0..16].try_into().unwrap()));
    assert_eq!(hi, u128::from_le_bytes(raw[16..32].try_into().unwrap()));

    let rev = (0x0123_4567_89ab_cdef_fedc_ba98_7654_3210i128).reverse_bits();
    let scmp = f32_snan_cmp();

    #[cfg(target_arch = "x86_64")]
    let x86 = if is_x86_feature_detected!("pclmulqdq")
        && is_x86_feature_detected!("sse4.2")
        && is_x86_feature_detected!("avx2")
    {
        unsafe { test_v032_x86_intrinsics() }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let x86 = 0u64;

    (q as u64)
        ^ (r as u64)
        ^ (lo as u64)
        ^ ((hi >> 64) as u64)
        ^ (rev as u64)
        ^ ((rev >> 64) as u64)
        ^ scmp
        ^ x86
}

#[derive(Copy, Clone)]
struct MyZst;

#[repr(align(64))]
#[derive(Copy, Clone)]
struct Aligned64Zst;

#[allow(dead_code)]
struct RepZst<'a>(&'a MyZst);

#[inline(never)]
fn opt_zst_ref(x: &MyZst) -> Option<RepZst<'_>> {
    Some(RepZst(x))
}

#[inline(never)]
fn test_zst_ref_niche() {
    let u = ();
    let z = MyZst;
    let a = Aligned64Zst;
    let ou = Some(&u);
    let oz = Some(&z);
    let oa = Some(&a);
    assert!(std::hint::black_box(ou).is_some());
    assert!(std::hint::black_box(oz).is_some());
    assert!(std::hint::black_box(oa).is_some());
    let pz = &z as *const MyZst as usize;
    let pa = &a as *const Aligned64Zst as usize;
    assert_ne!(std::hint::black_box(pz), 0);
    assert_ne!(std::hint::black_box(pa), 0);
    assert_eq!(std::hint::black_box(pa) % 64, 0);
    let nn = std::ptr::NonNull::from(&z);
    assert_ne!(std::hint::black_box(nn.as_ptr() as usize), 0);
    let arr = [&z, &z, &z];
    let mut items = arr.iter().map(|&r| opt_zst_ref(r));
    let mut cnt = 0usize;
    while let Some(opt) = std::hint::black_box(items.next()) {
        assert!(opt.is_some());
        cnt += 1;
    }
    assert_eq!(cnt, 3);
}

fn main() {
    let r1 = test_vec_and_utf8();
    let r2 = test_collections();
    let r3 = test_i128_and_narrow();
    let (r4a, r4b, r4c) = test_dyn_drop_and_threads();
    let r5 = test_file_io();
    let r6 = test_wave1_abi_fp_u128();
    let r7 = test_wave6_upcast_narrow_trunc();
    let r8 = test_v032_regressions();
    test_zst_ref_niche();
    println!(
        "STD_SUITE_OK v={} c={} i128={} dyn={} thr={} log={} io={} w1={} w6={} v032={}",
        r1, r2, r3, r4a, r4b, r4c, r5, r6, r7, r8
    );
}
