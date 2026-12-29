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

#[derive(Copy, Clone)]
enum State {
    Normal,
    InString,
    Escape,
    InNumber,
    InIdent,
    Comment,
}

#[inline(never)]
fn scan_fsm(buf: &[u8]) -> u64 {
    let mut state = State::Normal;
    let mut tokens: u64 = 0;
    let mut num_acc: u64 = 0;
    let mut cur_num: u64 = 0;
    let mut str_hash: u64 = 0xcbf29ce484222325;
    let mut depth: i64 = 0;

    let mut i = 0usize;
    let n = buf.len();
    while i < n {
        let ch = buf[i];
        match state {
            State::Normal => match ch {
                b' ' | b'\t' | b'\n' | b'\r' => {}
                b'{' | b'[' => {
                    depth += 1;
                    tokens += 1;
                }
                b'}' | b']' => {
                    depth -= 1;
                    tokens += 1;
                }
                b':' | b',' => {
                    tokens += 1;
                }
                b'"' => {
                    state = State::InString;
                    tokens += 1;
                }
                b'0'..=b'9' => {
                    cur_num = (ch - b'0') as u64;
                    state = State::InNumber;
                    tokens += 1;
                }
                b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                    str_hash = (str_hash ^ (ch as u64)).wrapping_mul(0x100000001b3);
                    state = State::InIdent;
                    tokens += 1;
                }
                b'#' => {
                    state = State::Comment;
                }
                _ => {
                    tokens += 1;
                }
            },
            State::InString => match ch {
                b'\\' => state = State::Escape,
                b'"' => state = State::Normal,
                _ => {
                    str_hash = (str_hash ^ (ch as u64)).wrapping_mul(0x100000001b3);
                }
            },
            State::Escape => {
                str_hash = (str_hash ^ ((ch as u64) + 17)).wrapping_mul(0x100000001b3);
                state = State::InString;
            }
            State::InNumber => match ch {
                b'0'..=b'9' => {
                    cur_num = cur_num.wrapping_mul(10).wrapping_add((ch - b'0') as u64);
                }
                _ => {
                    num_acc = num_acc.wrapping_add(cur_num);
                    cur_num = 0;
                    state = State::Normal;
                    continue;
                }
            },
            State::InIdent => match ch {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' => {
                    str_hash = (str_hash ^ (ch as u64)).wrapping_mul(0x100000001b3);
                }
                _ => {
                    state = State::Normal;
                    continue;
                }
            },
            State::Comment => {
                if ch == b'\n' {
                    state = State::Normal;
                }
            }
        }
        i += 1;
    }
    tokens.wrapping_mul(31) ^ num_acc ^ str_hash ^ (depth as u64)
}

static mut VOLATILE_PTR: *const u8 = core::ptr::null();
static mut VOLATILE_LEN: usize = 16_000_000;
static mut VOLATILE_OUT: u64 = 0;

#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let pattern = b"{\"user\":\"alice_42\",\"score\":98765,\"tags\":[\"fast\",\"rust\\\"ftlc\",true,12345],#note\n\"ok\":false}\n";
    let n: usize = 16_000_000;
    let raw = unsafe { malloc(n) };
    let buf = unsafe { core::slice::from_raw_parts_mut(raw, n) };

    let plen = pattern.len();
    let mut i = 0usize;
    while i < n {
        buf[i] = pattern[i % plen];
        i += 1;
    }
    unsafe { core::ptr::write_volatile(&raw mut VOLATILE_PTR, raw as *const u8) };

    let mut best_ns = u64::MAX;
    let mut checksum = 0u64;
    let mut run = 0;
    while run < 3 {
        let p = unsafe { core::ptr::read_volatile(&raw const VOLATILE_PTR) };
        let len = unsafe { core::ptr::read_volatile(&raw const VOLATILE_LEN) };
        let slice = unsafe { core::slice::from_raw_parts(p, len) };
        let t0 = now_ns();
        checksum = scan_fsm(slice);
        unsafe { core::ptr::write_volatile(&raw mut VOLATILE_OUT, checksum) };
        let dt = now_ns() - t0;
        if dt < best_ns {
            best_ns = dt;
        }
        run += 1;
    }

    unsafe {
        free(raw);
        printf(
            b"BENCH fsm checksum=%llu time_ns=%llu\n\0".as_ptr(),
            checksum,
            best_ns,
        );
    }
    0
}
