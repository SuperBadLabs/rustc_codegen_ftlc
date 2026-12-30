#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macho_a64 {
    use ftlc_sys::*;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn synthetic_macho_a64_link_and_run() {
        let mut m = Module::new();
        m.set_a64_isa(true, true, true, true);
        m.set_debug_options(true, true, None);
        let api = m.api();

        // Globals: exported init, local init, extern, TLS init, TLS zero
        let init_val: [u8; 8] = 40i64.to_le_bytes();
        let g_local = m.add_global("g_local", Some(&init_val), 8, 8, false, false, false, false);
        let g_ext = m.add_global("ext_val", None, 8, 8, false, false, false, true);
        let g_tls = m.add_tls_global("ftlc_tls_init", Some(&7i64.to_le_bytes()), 8, 8, false, true, false);
        let g_tls_z = m.add_tls_global("ftlc_tls_zero", None, 8, 8, true, true, false);

        // Extern C helper: i64 ext_add(i64 a, i64 b)
        let ext_add = m.add_func_extern("ext_add", Ty::I64, &[Ty::I64, Ty::I64], false);

        // Local helper for indirect call: i64 helper_mul(i64 x)
        let helper = m.add_func("ftlc_helper_mul", Ty::I64, &[Ty::I64], false, false);
        let helper_ref = m.add_func_addr_global(helper);
        unsafe {
            let bb = (api.func_add_block)(helper);
            let x = (api.emit_arg)(helper, bb, Ty::I64 as u8, 0);
            let c3 = (api.emit_const)(helper, bb, Ty::I64 as u8, 3);
            let r = (api.emit_binop)(helper, bb, BinOp::Mul as u8, Ty::I64 as u8, x, c3);
            (api.emit_ret)(helper, bb, r);
        }

        // Test function: i64 ftlc_smoke(i64 x)
        // returns g_local + ext_val + ext_add(x, 2) + helper_mul_indirect(5) + tls_init + (++tls_zero)
        let smoke = m.add_func("ftlc_smoke", Ty::I64, &[Ty::I64], true, false);
        unsafe {
            (api.func_set_decl_loc)(smoke, 1);
            (api.func_set_cur_loc)(smoke, 1);
            let bb = (api.func_add_block)(smoke);
            let x = (api.emit_arg)(smoke, bb, Ty::I64 as u8, 0);

            let p_loc = (api.emit_global_addr)(smoke, bb, g_local);
            let v_loc = (api.emit_load)(smoke, bb, Ty::I64 as u8, Ty::I64 as u8, 0, p_loc, 8);

            let p_ext = (api.emit_global_addr)(smoke, bb, g_ext);
            let v_ext = (api.emit_load)(smoke, bb, Ty::I64 as u8, Ty::I64 as u8, 0, p_ext, 8);

            let c2 = (api.emit_const)(smoke, bb, Ty::I64 as u8, 2);
            let args_ext = [x, c2];
            let v_call = (api.emit_call)(smoke, bb, ext_add, Ty::I64 as u8, args_ext.as_ptr(), args_ext.len());

            let fn_ptr = (api.emit_global_addr)(smoke, bb, helper_ref);
            let c5 = (api.emit_const)(smoke, bb, Ty::I64 as u8, 5);
            let args_ind = [c5];
            let v_ind = (api.emit_call_indirect_a64)(
                m.raw(), smoke, bb, Ty::I64 as u8, fn_ptr, args_ind.as_ptr(), args_ind.len(), 0, 0, 0,
            );

            let p_tls = (api.emit_global_addr)(smoke, bb, g_tls);
            let v_tls = (api.emit_load)(smoke, bb, Ty::I64 as u8, Ty::I64 as u8, 0, p_tls, 8);

            let p_tlsz = (api.emit_global_addr)(smoke, bb, g_tls_z);
            let old_z = (api.emit_load)(smoke, bb, Ty::I64 as u8, Ty::I64 as u8, 0, p_tlsz, 8);
            let c1 = (api.emit_const)(smoke, bb, Ty::I64 as u8, 1);
            let new_z = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, old_z, c1);
            (api.emit_store)(smoke, bb, Ty::I64 as u8, p_tlsz, new_z, 8);

            let s1 = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, v_loc, v_ext);
            let s2 = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, s1, v_call);
            let s3 = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, s2, v_ind);
            let s4 = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, s3, v_tls);
            let s5 = (api.emit_binop)(smoke, bb, BinOp::Add as u8, Ty::I64 as u8, s4, new_z);
            (api.emit_ret)(smoke, bb, s5);
        }

        // Test 4-register HFA return: [f32; 4] via emit_ret_multi
        let hfa_fn = m.add_func("ftlc_hfa4", Ty::F32, &[Ty::F32, Ty::F32, Ty::F32, Ty::F32], true, false);
        unsafe {
            let bb = (api.func_add_block)(hfa_fn);
            let a = (api.emit_arg)(hfa_fn, bb, Ty::F32 as u8, 0);
            let b = (api.emit_arg)(hfa_fn, bb, Ty::F32 as u8, 1);
            let c = (api.emit_arg)(hfa_fn, bb, Ty::F32 as u8, 2);
            let d = (api.emit_arg)(hfa_fn, bb, Ty::F32 as u8, 3);
            let one = (api.emit_fconst)(hfa_fn, bb, Ty::F32 as u8, 1.0);
            let r0 = (api.emit_binop)(hfa_fn, bb, BinOp::FAdd as u8, Ty::F32 as u8, a, one);
            let r1 = (api.emit_binop)(hfa_fn, bb, BinOp::FAdd as u8, Ty::F32 as u8, b, one);
            let r2 = (api.emit_binop)(hfa_fn, bb, BinOp::FAdd as u8, Ty::F32 as u8, c, one);
            let r3 = (api.emit_binop)(hfa_fn, bb, BinOp::FAdd as u8, Ty::F32 as u8, d, one);
            let vals = [r0, r1, r2, r3];
            (api.emit_ret_multi)(hfa_fn, bb, vals.as_ptr(), vals.len());
        }

        // Test sret in x8: void ftlc_sret(i64* out, i64 v)
        let sret_fn = m.add_func("ftlc_sret", Ty::None, &[Ty::I64, Ty::I64], true, false);
        m.func_set_a64_sret(sret_fn);
        unsafe {
            let bb = (api.func_add_block)(sret_fn);
            let out_p = (api.emit_arg)(sret_fn, bb, Ty::I64 as u8, 0);
            let v = (api.emit_arg)(sret_fn, bb, Ty::I64 as u8, 1);
            let c10 = (api.emit_const)(sret_fn, bb, Ty::I64 as u8, 10);
            let v1 = (api.emit_binop)(sret_fn, bb, BinOp::Add as u8, Ty::I64 as u8, v, c10);
            let off8 = (api.emit_const)(sret_fn, bb, Ty::I64 as u8, 8);
            let off16 = (api.emit_const)(sret_fn, bb, Ty::I64 as u8, 16);
            let p1 = (api.emit_binop)(sret_fn, bb, BinOp::Add as u8, Ty::I64 as u8, out_p, off8);
            let p2 = (api.emit_binop)(sret_fn, bb, BinOp::Add as u8, Ty::I64 as u8, out_p, off16);
            (api.emit_store)(sret_fn, bb, Ty::I64 as u8, out_p, v, 8);
            (api.emit_store)(sret_fn, bb, Ty::I64 as u8, p1, v1, 8);
            (api.emit_store)(sret_fn, bb, Ty::I64 as u8, p2, c10, 8);
            (api.emit_ret_void)(sret_fn, bb);
        }

        let dbg = DebugInfoMeta {
            producer: "ftlc-sys-test".into(),
            comp_dir: "/tmp".into(),
            cu_name: "smoke.rs".into(),
            dirs: vec![],
            files: vec![(0, "smoke.rs".into())],
            locs: vec![(1, 42, 1)],
        };

        let obj_bytes = m
            .compile_to_object(2, ObjFormat::MachOAArch64, Some(&dbg))
            .expect("compile_to_object MachOAArch64 failed");

        let tmp = PathBuf::from(std::env::temp_dir()).join("ftlc_macho_smoke_test");
        std::fs::create_dir_all(&tmp).unwrap();
        let obj_path = tmp.join("smoke.o");
        let c_path = tmp.join("driver.c");
        let bin_path = tmp.join("smoke_bin");
        std::fs::write(&obj_path, &obj_bytes).unwrap();
        std::fs::write(
            &c_path,
            r#"
#include <stdint.h>
#include <stdio.h>
#include <assert.h>

int64_t ext_val = 100;
int64_t ext_add(int64_t a, int64_t b) { return a + b; }

typedef struct { float a, b, c, d; } Hfa4;
typedef struct { int64_t x, y, z; } Big3;

extern int64_t ftlc_smoke(int64_t x);
extern Hfa4 ftlc_hfa4(float a, float b, float c, float d);
extern Big3 ftlc_sret(int64_t v);

int main(void) {
    // 40 + 100 + (10 + 2) + (5 * 3) + 7 + 1 = 175
    int64_t r1 = ftlc_smoke(10);
    // second call increments tls_zero -> 176
    int64_t r2 = ftlc_smoke(10);
    printf("r1=%lld r2=%lld\n", (long long)r1, (long long)r2);
    assert(r1 == 175);
    assert(r2 == 176);

    Hfa4 h = ftlc_hfa4(1.0f, 2.0f, 3.0f, 4.0f);
    printf("hfa4=%.1f %.1f %.1f %.1f\n", h.a, h.b, h.c, h.d);
    assert(h.a == 2.0f && h.b == 3.0f && h.c == 4.0f && h.d == 5.0f);

    Big3 b = ftlc_sret(33);
    printf("sret=%lld %lld %lld\n", (long long)b.x, (long long)b.y, (long long)b.z);
    assert(b.x == 33 && b.y == 43 && b.z == 10);

    puts("MACHO_A64_SMOKE_OK");
    return 0;
}
"#,
        )
        .unwrap();

        let cc = Command::new("clang")
            .args([
                "-arch",
                "arm64",
                "-Wl,-dead_strip",
                c_path.to_str().unwrap(),
                obj_path.to_str().unwrap(),
                "-o",
                bin_path.to_str().unwrap(),
            ])
            .output()
            .expect("failed to invoke clang");
        assert!(
            cc.status.success(),
            "clang link failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&cc.stdout),
            String::from_utf8_lossy(&cc.stderr)
        );

        let run = Command::new(&bin_path).output().expect("failed to run smoke_bin");
        let stdout = String::from_utf8_lossy(&run.stdout);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            run.status.success() && stdout.contains("MACHO_A64_SMOKE_OK"),
            "smoke_bin failed ({:?}):\nstdout: {stdout}\nstderr: {stderr}",
            run.status
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
