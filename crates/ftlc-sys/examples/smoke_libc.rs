use ftlc_sys::*;
use std::process::Command;

fn build_smoke_module() -> Module {
    let mut m = Module::new();
    let api = m.api();

    // extern "C" fn printf(fmt: *const u8, a: i64, b: i64) -> i32
    let printf_fn = m.add_func("printf", Ty::I32, &[Ty::I64, Ty::I64, Ty::I64], false, true);

    // Helper: fn sum_squares(n: i64) -> i64
    let sum_fn = m.add_func("sum_squares", Ty::I64, &[Ty::I64], true, false);
    unsafe {
        let entry = (api.func_add_block)(sum_fn);
        let loop_b = (api.func_add_block)(sum_fn);
        let body_b = (api.func_add_block)(sum_fn);
        let exit_b = (api.func_add_block)(sum_fn);

        let n = (api.emit_arg)(sum_fn, entry, Ty::I64 as u8, 0);
        let acc_slot = (api.emit_alloca)(sum_fn, entry, 8, 8);
        let i_slot = (api.emit_alloca)(sum_fn, entry, 8, 8);
        let zero = (api.emit_const)(sum_fn, entry, Ty::I64 as u8, 0);
        (api.emit_store)(sum_fn, entry, Ty::I64 as u8, acc_slot, zero, 8);
        (api.emit_store)(sum_fn, entry, Ty::I64 as u8, i_slot, zero, 8);
        (api.emit_br)(sum_fn, entry, loop_b);

        let cur_i = (api.emit_load)(sum_fn, loop_b, Ty::I64 as u8, Ty::I64 as u8, 0, i_slot, 8);
        let cond = (api.emit_binop)(sum_fn, loop_b, BinOp::Slt as u8, Ty::I32 as u8, cur_i, n);
        (api.emit_condbr)(sum_fn, loop_b, cond, body_b, exit_b);

        let bi = (api.emit_load)(sum_fn, body_b, Ty::I64 as u8, Ty::I64 as u8, 0, i_slot, 8);
        let bacc = (api.emit_load)(sum_fn, body_b, Ty::I64 as u8, Ty::I64 as u8, 0, acc_slot, 8);
        let sq = (api.emit_binop)(sum_fn, body_b, BinOp::Mul as u8, Ty::I64 as u8, bi, bi);
        let nacc = (api.emit_binop)(sum_fn, body_b, BinOp::Add as u8, Ty::I64 as u8, bacc, sq);
        (api.emit_store)(sum_fn, body_b, Ty::I64 as u8, acc_slot, nacc, 8);
        let one = (api.emit_const)(sum_fn, body_b, Ty::I64 as u8, 1);
        let ni = (api.emit_binop)(sum_fn, body_b, BinOp::Add as u8, Ty::I64 as u8, bi, one);
        (api.emit_store)(sum_fn, body_b, Ty::I64 as u8, i_slot, ni, 8);
        (api.emit_br)(sum_fn, body_b, loop_b);

        let res = (api.emit_load)(sum_fn, exit_b, Ty::I64 as u8, Ty::I64 as u8, 0, acc_slot, 8);
        (api.emit_ret)(sum_fn, exit_b, res);
    }

    // Test indirect call through function pointer!
    let sum_addr_g = m.add_func_addr_global(sum_fn);
    let fmt_str = m.add_string(b"FTLC_OBJ_OK direct=%lld indirect=%lld\n");

    // pub extern "C" fn main() -> i32
    let main_fn = m.add_func("main", Ty::I32, &[], true, false);
    unsafe {
        let entry = (api.func_add_block)(main_fn);
        let n100 = (api.emit_const)(main_fn, entry, Ty::I64 as u8, 100);
        let direct = (api.emit_call)(main_fn, entry, sum_fn, Ty::I64 as u8, [n100].as_ptr(), 1);
        let fn_ptr = (api.emit_global_addr)(main_fn, entry, sum_addr_g);
        let n50 = (api.emit_const)(main_fn, entry, Ty::I64 as u8, 50);
        let indirect = (api.emit_call_indirect)(
            m.raw(),
            main_fn,
            entry,
            Ty::I64 as u8,
            fn_ptr,
            [n50].as_ptr(),
            1,
        );
        let fmt = (api.emit_str_addr)(main_fn, entry, fmt_str);
        (api.emit_call)(
            main_fn,
            entry,
            printf_fn,
            Ty::I32 as u8,
            [fmt, direct, indirect].as_ptr(),
            3,
        );
        let zero = (api.emit_const)(main_fn, entry, Ty::I32 as u8, 0);
        (api.emit_ret)(main_fn, entry, zero);
    }

    m
}

fn main() {
    for &opt in &[0, 3] {
        let mut m = build_smoke_module();
        let elf = m.compile_to_elf_object(opt, None).expect("compile_to_elf_object failed");
        let obj_path = format!("/tmp/ftlc_smoke_o{opt}.o");
        let bin_path = format!("/tmp/ftlc_smoke_o{opt}");
        std::fs::write(&obj_path, &elf).unwrap();
        println!("Wrote {obj_path} ({} bytes)", elf.len());

        let status = Command::new("gcc")
            .args([&obj_path, "-o", &bin_path])
            .status()
            .expect("failed to invoke gcc");
        assert!(status.success(), "gcc link failed for -O{opt}");

        let out = Command::new(&bin_path).output().expect("failed to run smoke binary");
        assert!(out.status.success(), "smoke binary failed for -O{opt}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        print!("-O{opt} output: {stdout}");
        // sum(i^2 for i in 0..100) = 99*100*199/6 = 328350
        // sum(i^2 for i in 0..50)  = 49*50*99/6   = 40425
        assert_eq!(stdout.trim(), "FTLC_OBJ_OK direct=328350 indirect=40425");
    }
    println!("ALL ET_REL SMOKE TESTS PASSED (O0 & O3, direct + indirect + libc printf)!");
}
