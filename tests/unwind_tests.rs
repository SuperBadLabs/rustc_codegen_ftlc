use std::cell::RefCell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::process::Command;
use std::thread;

thread_local! {
    static DROP_LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn push_log(tag: impl Into<String>) {
    DROP_LOG.with(|l| l.borrow_mut().push(tag.into()));
}

fn take_log() -> Vec<String> {
    DROP_LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

struct Tracked(&'static str);
impl Drop for Tracked {
    fn drop(&mut self) {
        push_log(self.0);
    }
}

trait DynDropItem {
    fn id(&self) -> &'static str;
}
struct DynTracked(&'static str, Vec<u8>);
impl DynDropItem for DynTracked {
    fn id(&self) -> &'static str {
        self.0
    }
}
impl Drop for DynTracked {
    fn drop(&mut self) {
        assert_eq!(self.1.len(), 64);
        push_log(self.0);
    }
}

struct PanicOnDrop;
impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("boom inside Drop::drop");
    }
}

#[inline(never)]
fn leaf_panic(flag: bool, msg: &'static str) -> u64 {
    let _g = Tracked("leaf");
    if flag {
        panic!("{msg}");
    }
    42
}

#[inline(never)]
fn stack_args_frame(
    a1: u64, a2: u64, a3: u64, a4: u64, a5: u64,
    a6: u64, a7: u64, a8: u64, a9: u64, a10: u64,
    do_panic: bool,
) -> u64 {
    let _g = Tracked("stack_args");
    let expected = a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9 + a10;
    let dyn_obj: Box<dyn DynDropItem> = Box::new(DynTracked("dyn_drop", vec![7u8; 64]));
    let r = leaf_panic(do_panic, "unwind-through-10-args");
    assert_eq!(dyn_obj.id(), "dyn_drop");
    expected + r
}

#[inline(never)]
fn middle_frame_a(do_panic: bool) -> u64 {
    let _g = Tracked("frame_a");
    let s = String::from("heap-owned-string-must-not-leak");
    let v = stack_args_frame(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, do_panic);
    v + s.len() as u64
}

#[inline(never)]
fn middle_frame_b(do_panic: bool) -> u64 {
    let _g = Tracked("frame_b");
    middle_frame_a(do_panic)
}

#[inline(never)]
fn outer_frame(do_panic: bool) -> u64 {
    let _g = Tracked("outer");
    middle_frame_b(do_panic)
}

#[inline(never)]
fn slice_oob(slice: &[i32], idx: usize) -> i32 {
    let _g = Tracked("oob_guard");
    slice[idx]
}

#[inline(never)]
fn div_zero(a: i64, b: i64) -> i64 {
    let _g = Tracked("div0_guard");
    a / b
}

#[inline(never)]
fn rem_zero(a: i64, b: i64) -> i64 {
    let _g = Tracked("rem0_guard");
    a % b
}

#[inline(never)]
extern "C" fn nounwind_boundary() {
    panic!("panic crossing extern C");
}

#[inline(never)]
fn double_panic_trigger() {
    let _d = PanicOnDrop;
    panic!("initial panic before drop panic");
}

fn test_catch_unwind_payload() {
    let r1 = catch_unwind(|| -> i32 { panic!("static-hello") });
    let e1 = r1.expect_err("expected Err from static panic");
    assert_eq!(*e1.downcast_ref::<&str>().unwrap(), "static-hello");

    let n = 42;
    let r2 = catch_unwind(|| -> i32 { panic!("dynamic-{n}") });
    let e2 = r2.expect_err("expected Err from formatted panic");
    assert_eq!(e2.downcast_ref::<String>().unwrap(), "dynamic-42");

    let ok = catch_unwind(|| 100 + 23).expect("expected Ok");
    assert_eq!(ok, 123);
    println!("PASS: test_catch_unwind_payload");
}

fn test_lifo_drop_5_frames_with_stack_args_and_dyn() {
    take_log();
    let res = catch_unwind(|| outer_frame(true));
    let err = res.expect_err("expected unwind");
    let msg = err.downcast_ref::<String>().map(|s| s.as_str())
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert_eq!(msg, "unwind-through-10-args");
    let log = take_log();
    assert_eq!(
        log,
        vec!["leaf", "dyn_drop", "stack_args", "frame_a", "frame_b", "outer"],
        "LIFO drop order mismatch: {log:?}"
    );
    // Normal return path must still work and compute exact sum
    let ok = outer_frame(false);
    assert_eq!(ok, 55 + 42 + "heap-owned-string-must-not-leak".len() as u64);
    let ok_log = take_log();
    assert_eq!(ok_log, vec!["leaf", "dyn_drop", "stack_args", "frame_a", "frame_b", "outer"]);
    println!("PASS: test_lifo_drop_5_frames_with_stack_args_and_dyn");
}

fn test_assert_panics_unwind_and_drop() {
    // Bounds check
    take_log();
    let data = [10, 20, 30];
    let e = catch_unwind(|| slice_oob(&data, 5)).expect_err("expected oob panic");
    let msg = e.downcast_ref::<String>().map(|s| s.as_str())
        .or_else(|| e.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(msg.contains("index out of bounds"), "unexpected oob msg: {msg:?}");
    assert_eq!(take_log(), vec!["oob_guard"]);

    // Div by zero
    take_log();
    let e = catch_unwind(|| div_zero(10, 0)).expect_err("expected div0 panic");
    let msg = e.downcast_ref::<&str>().copied().unwrap_or("");
    assert!(msg.contains("divide by zero"), "unexpected div0 msg: {msg:?}");
    assert_eq!(take_log(), vec!["div0_guard"]);

    // Rem by zero
    take_log();
    let e = catch_unwind(|| rem_zero(10, 0)).expect_err("expected rem0 panic");
    let msg = e.downcast_ref::<&str>().copied().unwrap_or("");
    assert!(msg.contains("remainder"), "unexpected rem0 msg: {msg:?}");
    assert_eq!(take_log(), vec!["rem0_guard"]);
    println!("PASS: test_assert_panics_unwind_and_drop");
}

fn test_nested_catch_and_resume_unwind() {
    take_log();
    let outer = catch_unwind(AssertUnwindSafe(|| {
        let _o = Tracked("outer_resume");
        let inner = catch_unwind(AssertUnwindSafe(|| {
            let _i = Tracked("inner_resume");
            panic!("rethrow-me");
        }));
        let payload = inner.expect_err("inner must catch");
        push_log("caught_inner");
        resume_unwind(payload);
    }));
    let err = outer.expect_err("outer must catch resumed unwind");
    assert_eq!(*err.downcast_ref::<&str>().unwrap(), "rethrow-me");
    assert_eq!(take_log(), vec!["inner_resume", "caught_inner", "outer_resume"]);
    println!("PASS: test_nested_catch_and_resume_unwind");
}

fn test_thread_spawn_panic() {
    let h = thread::spawn(|| {
        let _g = Tracked("worker");
        panic!("worker-boom");
    });
    let err = h.join().expect_err("worker join must return Err");
    assert_eq!(*err.downcast_ref::<&str>().unwrap(), "worker-boom");
    println!("PASS: test_thread_spawn_panic");
}

#[inline(never)]
fn large_frame_unwind(do_panic: bool) -> u8 {
    let _g = Tracked("large_frame");
    let mut buf = [0u8; 40_000];
    buf[0] = 0x5A;
    buf[39_999] = 0xA5;
    let b = std::hint::black_box(&buf);
    let _ = leaf_panic(do_panic, "unwind-large-frame");
    b[0] ^ b[39_999]
}

fn test_large_frame_unwind() {
    take_log();
    let res = catch_unwind(|| large_frame_unwind(true));
    let err = res.expect_err("expected unwind from >32 KiB frame");
    let msg = err
        .downcast_ref::<String>()
        .map(|s| s.as_str())
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert_eq!(msg, "unwind-large-frame");
    assert_eq!(take_log(), vec!["leaf", "large_frame"]);
    assert_eq!(large_frame_unwind(false), 0xFF);
    assert_eq!(take_log(), vec!["leaf", "large_frame"]);
    println!("PASS: test_large_frame_unwind");
}

fn test_abort_subprocesses() {
    let exe = std::env::current_exe().unwrap();

    let r1 = Command::new(&exe).arg("--child-double-panic").output().unwrap();
    assert!(!r1.status.success(), "double panic must abort");
    let s1 = String::from_utf8_lossy(&r1.stderr);
    assert!(
        s1.contains("panic in a destructor during cleanup"),
        "expected cleanup double-panic message, got: {s1:?}"
    );
    println!("PASS: test_double_panic_in_drop_aborts");

    let r2 = Command::new(&exe).arg("--child-nounwind").output().unwrap();
    assert!(!r2.status.success(), "extern C panic must abort");
    let s2 = String::from_utf8_lossy(&r2.stderr);
    assert!(
        s2.contains("cannot unwind"),
        "expected nounwind abort message, got: {s2:?}"
    );
    println!("PASS: test_extern_c_nounwind_aborts");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--child-double-panic") {
        let _ = catch_unwind(|| double_panic_trigger());
        std::process::exit(0);
    }
    if args.get(1).map(|s| s.as_str()) == Some("--child-nounwind") {
        let _ = catch_unwind(|| nounwind_boundary());
        std::process::exit(0);
    }

    test_catch_unwind_payload();
    test_lifo_drop_5_frames_with_stack_args_and_dyn();
    test_assert_panics_unwind_and_drop();
    test_nested_catch_and_resume_unwind();
    test_thread_spawn_panic();
    test_large_frame_unwind();
    test_abort_subprocesses();
    println!("ALL UNWIND TESTS PASSED");
}
