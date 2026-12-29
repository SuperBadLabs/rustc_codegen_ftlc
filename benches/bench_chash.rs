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
    fn malloc(sz: usize) -> *mut u8;
    fn free(p: *mut u8);
    fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
}

fn now_ns() -> u64 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { clock_gettime(1, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

static MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

static MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

#[inline(always)]
fn md5_u64_key(key: u64, rep: u32) -> i32 {
    let mut m = [0u32; 16];
    m[0] = key as u32;
    m[1] = (key >> 32) as u32;
    m[2] = rep;
    m[3] = 0x80;
    m[14] = 96; // 12 bytes * 8 bits

    let mut a: u32 = 0x67452301;
    let mut b: u32 = 0xefcdab89;
    let mut c: u32 = 0x98badcfe;
    let mut d: u32 = 0x10325476;

    let mut i = 0usize;
    while i < 64 {
        let (f, g) = if i < 16 {
            ((b & c) | ((!b) & d), i)
        } else if i < 32 {
            ((d & b) | ((!d) & c), (5 * i + 1) & 15)
        } else if i < 48 {
            (b ^ c ^ d, (3 * i + 5) & 15)
        } else {
            (c ^ (b | (!d)), (7 * i) & 15)
        };
        let tmp = d;
        d = c;
        c = b;
        let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
        b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
        a = tmp;
        i += 1;
    }

    let r0 = a.wrapping_add(0x67452301);
    let r1 = b.wrapping_add(0xefcdab89);
    (r0 ^ r1) as i32
}

#[derive(Copy, Clone)]
struct VNode {
    hash: i32,
    node_id: u32,
}

fn sort_vnodes(arr: &mut [VNode], lo: isize, hi: isize) {
    if lo >= hi {
        return;
    }
    let mut i = lo;
    let mut j = hi;
    let pivot = arr[((lo + hi) >> 1) as usize].hash;
    while i <= j {
        while arr[i as usize].hash < pivot {
            i += 1;
        }
        while arr[j as usize].hash > pivot {
            j -= 1;
        }
        if i <= j {
            let tmp = arr[i as usize];
            arr[i as usize] = arr[j as usize];
            arr[j as usize] = tmp;
            i += 1;
            j -= 1;
        }
    }
    if lo < j {
        sort_vnodes(arr, lo, j);
    }
    if i < hi {
        sort_vnodes(arr, i, hi);
    }
}

#[inline(never)]
fn lower_bound(ring: &[VNode], target: i32) -> usize {
    let mut lo = 0usize;
    let mut hi = ring.len();
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        if ring[mid].hash < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == ring.len() { 0 } else { lo }
}

#[inline(never)]
fn run_chash_bench(ring: &mut [VNode], n_nodes: u32, replicas: u32, queries: u32) -> u64 {
    let mut idx = 0usize;
    let mut n = 0u32;
    while n < n_nodes {
        let key = (n as u64).wrapping_mul(0x9e3779b97f4a7c15);
        let mut r = 0u32;
        while r < replicas {
            let h = md5_u64_key(key, r);
            ring[idx] = VNode { hash: h, node_id: n };
            idx += 1;
            r += 1;
        }
        n += 1;
    }
    sort_vnodes(ring, 0, (idx as isize) - 1);

    let mut acc = 0u64;
    let mut q = 0u32;
    while q < queries {
        let h = md5_u64_key((q as u64).wrapping_mul(0xbf58476d1ce4e5b9), q & 7);
        let pos = lower_bound(ring, h);
        acc = acc.wrapping_add(ring[pos].node_id as u64);
        q += 1;
    }
    acc
}

#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let n_nodes: u32 = 1000;
    let replicas: u32 = 100;
    let total = (n_nodes * replicas) as usize;
    let queries: u32 = 1_000_000;

    let raw = unsafe { malloc(total * core::mem::size_of::<VNode>()) as *mut VNode };
    let ring = unsafe { core::slice::from_raw_parts_mut(raw, total) };

    // Warmup + timed runs (best of 3)
    let mut best_ns = u64::MAX;
    let mut checksum = 0u64;
    let mut run = 0;
    while run < 3 {
        let t0 = now_ns();
        checksum = run_chash_bench(ring, n_nodes, replicas, queries);
        let dt = now_ns() - t0;
        if dt < best_ns {
            best_ns = dt;
        }
        run += 1;
    }

    unsafe {
        free(raw as *mut u8);
        printf(
            b"BENCH chash checksum=%llu time_ns=%llu\n\0".as_ptr(),
            checksum,
            best_ns,
        );
    }
    0
}
