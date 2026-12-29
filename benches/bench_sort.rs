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

#[inline(always)]
fn insertion_sort(a: &mut [i64], lo: usize, hi: usize) {
    let mut i = lo + 1;
    while i <= hi {
        let key = a[i];
        let mut j = i;
        while j > lo && a[j - 1] > key {
            a[j] = a[j - 1];
            j -= 1;
        }
        a[j] = key;
        i += 1;
    }
}

#[inline(never)]
fn quicksort(a: &mut [i64], lo: isize, hi: isize) {
    if hi - lo <= 16 {
        if hi > lo {
            insertion_sort(a, lo as usize, hi as usize);
        }
        return;
    }
    let mid = ((lo + hi) >> 1) as usize;
    let lu = lo as usize;
    let hu = hi as usize;
    // Median-of-three pivot
    if a[mid] < a[lu] {
        let t = a[mid]; a[mid] = a[lu]; a[lu] = t;
    }
    if a[hu] < a[lu] {
        let t = a[hu]; a[hu] = a[lu]; a[lu] = t;
    }
    if a[hu] < a[mid] {
        let t = a[hu]; a[hu] = a[mid]; a[mid] = t;
    }
    let pivot = a[mid];

    let mut i = lo;
    let mut j = hi;
    while i <= j {
        while a[i as usize] < pivot {
            i += 1;
        }
        while a[j as usize] > pivot {
            j -= 1;
        }
        if i <= j {
            let t = a[i as usize];
            a[i as usize] = a[j as usize];
            a[j as usize] = t;
            i += 1;
            j -= 1;
        }
    }
    if lo < j {
        quicksort(a, lo, j);
    }
    if i < hi {
        quicksort(a, i, hi);
    }
}

#[inline(never)]
fn bsearch(a: &[i64], key: i64) -> usize {
    let mut lo = 0usize;
    let mut hi = a.len();
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        if a[mid] < key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[inline(never)]
fn run_sort_bench(a: &mut [i64]) -> u64 {
    let n = a.len();
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let mut i = 0usize;
    while i < n {
        // SplitMix64 deterministic PRNG
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        a[i] = (z ^ (z >> 31)) as i64;
        i += 1;
    }

    quicksort(a, 0, (n as isize) - 1);

    // Verify sorted order & perform 200k binary searches
    let mut acc = 0u64;
    let mut k = 1usize;
    while k < n {
        if a[k - 1] > a[k] {
            unsafe { abort() };
        }
        k += 1;
    }
    let mut q = 0usize;
    while q < 200_000 {
        let target = a[(q.wrapping_mul(7919)) % n];
        acc = acc.wrapping_add(bsearch(a, target) as u64);
        q += 1;
    }
    acc ^ (a[0] as u64) ^ (a[n - 1] as u64)
}

#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let n: usize = 1_000_000;
    let raw = unsafe { malloc(n * 8) as *mut i64 };
    let arr = unsafe { core::slice::from_raw_parts_mut(raw, n) };

    let mut best_ns = u64::MAX;
    let mut checksum = 0u64;
    let mut run = 0;
    while run < 3 {
        let t0 = now_ns();
        checksum = run_sort_bench(arr);
        let dt = now_ns() - t0;
        if dt < best_ns {
            best_ns = dt;
        }
        run += 1;
    }

    unsafe {
        free(raw as *mut u8);
        printf(
            b"BENCH sort checksum=%llu time_ns=%llu\n\0".as_ptr(),
            checksum,
            best_ns,
        );
    }
    0
}
