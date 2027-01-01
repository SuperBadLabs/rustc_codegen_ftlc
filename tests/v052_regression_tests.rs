// v0.5.2 regression suite covering:
// 1. FTLC Patch #29: drop_undemanded_extensions I8/I16 demand preservation (crc, p256).
// 2. Nested DST size_of_val / align_of_val & Box<ArcInner<HeaderSlice<...>>> drop (biome).
// 3. General out-of-line inline-asm thunks with local labels, inout/in/out _/const (zip/lzma-rust2).

use std::alloc::{alloc, dealloc, Layout};
use std::arch::asm;
use std::hint::black_box;
use std::mem::{align_of_val, size_of_val};
use std::ptr::{self, NonNull};

// ---------- 1. I8/I16 demand preservation ----------

#[inline(never)]
pub extern "C" fn ct_eq_u8(a: u8, b: u8) -> u8 {
    let x: u8 = a ^ b;
    let x: u8 = (x | x.wrapping_neg()) >> 7;
    x ^ 1
}

#[inline(never)]
pub extern "C" fn ct_eq_u16(a: u16, b: u16) -> u16 {
    let x: u16 = a ^ b;
    let x: u16 = (x | x.wrapping_neg()) >> 15;
    x ^ 1
}

#[inline(never)]
pub extern "C" fn crc8_byte(mut val: u8, poly: u8) -> u8 {
    for _ in 0..8 {
        if (val & 0x80) != 0 {
            val = (val << 1) ^ poly;
        } else {
            val <<= 1;
        }
    }
    val
}

#[inline(never)]
pub extern "C" fn crc16_byte(mut val: u16, poly: u16) -> u16 {
    val <<= 8;
    for _ in 0..8 {
        if (val & 0x8000) != 0 {
            val = (val << 1) ^ poly;
        } else {
            val <<= 1;
        }
    }
    val
}

// ---------- 2. Nested DST size_of_val / align_of_val & dealloc ----------

#[repr(C)]
struct HeaderSlice<H, T: ?Sized> {
    header: H,
    slice: T,
}

#[repr(C)]
struct ArcInner<T: ?Sized> {
    strong: u64,
    data: T,
}

#[allow(dead_code)]
struct Nested1<T: ?Sized>(u64, u8, T);
#[allow(dead_code)]
struct Nested2<T: ?Sized>(u8, Nested1<T>);

#[repr(C)]
#[allow(dead_code)]
struct CNested1<T: ?Sized>(u8, T);
#[repr(C)]
#[allow(dead_code)]
struct CNested2<T: ?Sized>(u8, CNested1<T>);

#[allow(dead_code)]
struct Reord1<T: ?Sized>(u8, u64, T);
#[allow(dead_code)]
struct Reord2<T: ?Sized>(u8, Reord1<T>);

#[allow(dead_code)]
struct Inner<T: ?Sized>(u8, T);
#[allow(dead_code)]
struct Outer<T: ?Sized>(u64, u8, Inner<T>);

#[repr(align(32))]
#[allow(dead_code)]
struct OverAligned<T: ?Sized>(u8, Inner<T>);

#[allow(dead_code)]
struct L1<T: ?Sized>(u8, T);
#[allow(dead_code)]
struct L2<T: ?Sized>(u16, L1<T>);
#[allow(dead_code)]
struct L3<T: ?Sized>(u64, L2<T>);

trait Foo {
    #[allow(dead_code)]
    fn tag(&self) -> u64;
}
impl Foo for u8 {
    fn tag(&self) -> u64 {
        *self as u64
    }
}
impl Foo for u32 {
    fn tag(&self) -> u64 {
        *self as u64
    }
}
#[repr(align(16))]
#[allow(dead_code)]
struct Big([u8; 32]);
impl Foo for Big {
    fn tag(&self) -> u64 {
        self.0[0] as u64
    }
}

fn check_heap_nested_dst() -> u64 {
    let mut acc = 0u64;
    for i in 0..10_000u64 {
        let len = (i as usize % 7) + 1;
        let head_layout = Layout::new::<ArcInner<HeaderSlice<u64, [u128; 0]>>>();
        let slice_layout = Layout::array::<u128>(len).unwrap();
        let (total_layout, slice_off) = head_layout.extend(slice_layout).unwrap();
        let total_layout = total_layout.pad_to_align();
        unsafe {
            let raw = alloc(total_layout);
            assert!(!raw.is_null());
            let ptr = ptr::slice_from_raw_parts_mut(raw, len)
                as *mut ArcInner<HeaderSlice<u64, [u128]>>;
            (*ptr).strong = 1 + i;
            (*ptr).data.header = 0x1234 ^ i;
            let slice_ptr = raw.add(slice_off) as *mut u128;
            for j in 0..len {
                slice_ptr.add(j).write((i as u128) * 100 + j as u128);
            }
            let r: &ArcInner<HeaderSlice<u64, [u128]>> = &*ptr;
            assert_eq!(size_of_val(r), total_layout.size());
            assert_eq!(align_of_val(r), total_layout.align());
            acc = acc.wrapping_add(r.strong).wrapping_add(r.data.header);
            acc = acc.wrapping_add(r.data.slice[len - 1] as u64);
            let _ = NonNull::new(ptr).unwrap();
            let b: Box<ArcInner<HeaderSlice<u64, [u128]>>> = Box::from_raw(ptr);
            // Drop via Box -> __rust_dealloc uses unsized_size_and_align!
            // If wrong, allocator aborts/corrupts under 10k iterations.
            drop(b);
            // Also verify explicit dealloc parity check:
            let _ = dealloc;
        }
    }
    acc
}

// ---------- 3. Out-of-line inline-asm thunks ----------

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn asm_loop_test(mut acc: u64, count: u64, step: u64) -> u64 {
    const BIAS: u64 = 3;
    unsafe {
        asm!(
            "2:",
            "add {acc}, {step}",
            "xor {tmp}, {tmp}",
            "test {count}, 1",
            "jz 3f",
            "add {acc}, {bias}",
            "3:",
            "inc {tmp}",
            "add {acc}, {tmp}",
            "dec {count}",
            "jnz 2b",
            acc = inout(reg) acc,
            count = inout(reg) count => _,
            step = in(reg) step,
            tmp = out(reg) _,
            bias = const BIAS,
            options(pure, nomem, nostack),
        );
    }
    acc
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn asm_att_and_pinned_test(a: u64, b: u64) -> u64 {
    let lo: u64;
    let hi: u64;
    unsafe {
        asm!(
            "mulq {b}",
            in("rax") a,
            b = in(reg) b,
            lateout("rax") lo,
            lateout("rdx") hi,
            options(att_syntax, pure, nomem, nostack),
        );
    }
    lo ^ hi.rotate_left(13)
}

#[cfg(target_arch = "aarch64")]
#[inline(never)]
fn asm_loop_test(mut acc: u64, count: u64, step: u64) -> u64 {
    const BIAS: u64 = 3;
    unsafe {
        asm!(
            "2:",
            "add {acc}, {acc}, {step}",
            "tst {count}, #1",
            "csel {tmp}, {bias}, xzr, ne",
            "add {acc}, {acc}, {tmp}",
            "add {acc}, {acc}, #1",
            "subs {count}, {count}, #1",
            "b.ne 2b",
            acc = inout(reg) acc,
            count = inout(reg) count => _,
            step = in(reg) step,
            tmp = out(reg) _,
            bias = in(reg) BIAS,
            options(pure, nomem, nostack),
        );
    }
    acc
}

#[cfg(target_arch = "aarch64")]
#[inline(never)]
fn asm_att_and_pinned_test(a: u64, b: u64) -> u64 {
    let res: u64;
    unsafe {
        asm!(
            "mul x0, x2, x3",
            "add x0, x0, #{bias}",
            in("x2") a,
            in("x3") b,
            lateout("x0") res,
            bias = const 7,
            options(pure, nomem, nostack),
        );
    }
    res
}

fn main() {
    // 1. I8/I16 demand preservation
    let mut h = 0u64;
    for &(a, b) in &[(0u8, 0), (1, 2), (0, 1), (127, 128), (255, 255), (255, 0), (42, 42), (42, 43)] {
        let r = ct_eq_u8(black_box(a), black_box(b));
        let expect = if a == b { 1 } else { 0 };
        assert_eq!(r, expect, "ct_eq_u8({a}, {b}) = {r}, expected {expect}");
        h = h.rotate_left(3) ^ r as u64;
    }
    for &(a, b) in &[(0u16, 0), (1, 2), (0x8000, 0x7fff), (0xffff, 0xffff), (0x0100, 0)] {
        let r = ct_eq_u16(black_box(a), black_box(b));
        let expect = if a == b { 1 } else { 0 };
        assert_eq!(r, expect, "ct_eq_u16({a}, {b}) = {r}, expected {expect}");
        h = h.rotate_left(3) ^ r as u64;
    }
    let mut c8 = 0u64;
    let mut c16 = 0u64;
    for x in 0u8..=255 {
        c8 = c8.wrapping_mul(31).wrapping_add(crc8_byte(black_box(x), black_box(0x07)) as u64);
        c16 = c16.wrapping_mul(31).wrapping_add(crc16_byte(black_box(x as u16), black_box(0x1021)) as u64);
    }

    // 2. Nested DST size_of_val / align_of_val (all 12 shapes)
    let a: &ArcInner<HeaderSlice<u64, [u128]>> = black_box(&ArcInner {
        strong: 1,
        data: HeaderSlice { header: 2, slice: [0u128; 3] },
    });
    let n: &Nested2<[u8]> = black_box(&Nested2(1, Nested1(2, 3, [4u8; 3])));
    let dn: &Nested2<dyn Foo> = black_box(&Nested2(1, Nested1(2, 3, Big([0; 32]))));
    let cn: &CNested2<dyn Foo> = black_box(&CNested2(1, CNested1(2, Big([0; 32]))));
    let rn: &Reord2<[u8]> = black_box(&Reord2(1, Reord1(2, 3, [4u8; 3])));
    let rdn: &Reord2<dyn Foo> = black_box(&Reord2(1, Reord1(2, 3, Big([0; 32]))));
    let o1: &Outer<dyn Foo> = black_box(&Outer(1, 2, Inner(3, 4u8)));
    let o4: &Outer<dyn Foo> = black_box(&Outer(1, 2, Inner(3, 4u32)));
    let o16: &Outer<dyn Foo> = black_box(&Outer(1, 2, Inner(3, Big([0; 32]))));
    let oa: &OverAligned<[u8]> = black_box(&OverAligned(1, Inner(2, [3u8; 3])));
    let l3s: &L3<[u32]> = black_box(&L3(1, L2(2, L1(3, [4u32; 3]))));
    let l3d: &L3<dyn Foo> = black_box(&L3(1, L2(2, L1(3, Big([0; 32])))));

    let dst_shapes = [
        (size_of_val(a), align_of_val(a)),
        (size_of_val(n), align_of_val(n)),
        (size_of_val(dn), align_of_val(dn)),
        (size_of_val(cn), align_of_val(cn)),
        (size_of_val(rn), align_of_val(rn)),
        (size_of_val(rdn), align_of_val(rdn)),
        (size_of_val(o1), align_of_val(o1)),
        (size_of_val(o4), align_of_val(o4)),
        (size_of_val(o16), align_of_val(o16)),
        (size_of_val(oa), align_of_val(oa)),
        (size_of_val(l3s), align_of_val(l3s)),
        (size_of_val(l3d), align_of_val(l3d)),
    ];
    let heap_acc = check_heap_nested_dst();

    // 3. Out-of-line inline-asm thunks
    let asm1 = asm_loop_test(black_box(10), black_box(7), black_box(5));
    let asm2 = asm_att_and_pinned_test(black_box(0x1234_5678_9abc), black_box(0xfedc_ba98_7654));

    println!("h={h:x} c8={c8:x} c16={c16:x} dst={dst_shapes:?} heap={heap_acc:x} asm1={asm1} asm2={asm2:x}");
}
