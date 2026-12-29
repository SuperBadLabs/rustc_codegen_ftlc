use std::collections::{BTreeMap, HashMap};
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

fn main() {
    let r1 = test_vec_and_utf8();
    let r2 = test_collections();
    let r3 = test_i128_and_narrow();
    let (r4a, r4b, r4c) = test_dyn_drop_and_threads();
    let r5 = test_file_io();
    let r6 = test_wave1_abi_fp_u128();
    let r7 = test_wave6_upcast_narrow_trunc();
    println!(
        "STD_SUITE_OK v={} c={} i128={} dyn={} thr={} log={} io={} w1={} w6={}",
        r1, r2, r3, r4a, r4b, r4c, r5, r6, r7
    );
}
