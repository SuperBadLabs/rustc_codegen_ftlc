use ftlc_sys::{Module as FtlcModule, Ty as FtlcTy};
use rustc_ast::expand::allocator::{
    default_fn_name, global_fn_name, AllocatorKind, AllocatorMethod, AllocatorTy,
    NO_ALLOC_SHIM_IS_UNSTABLE,
};
use rustc_codegen_ssa::base::{allocator_kind_for_codegen, allocator_shim_contents};
use rustc_codegen_ssa::{CompiledModule, ModuleKind};
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_middle::ty::TyCtxt;
use rustc_session::output::OutputType;
use rustc_symbol_mangling::mangle_internal_symbol;

pub fn codegen_allocator_if_needed(tcx: TyCtxt<'_>) -> Option<CompiledModule> {
    let kind: AllocatorKind = allocator_kind_for_codegen(tcx)?;
    let methods: Vec<AllocatorMethod> = allocator_shim_contents(tcx, kind);
    let cgu_name = tcx
        .build_cgu_name(LOCAL_CRATE, &["crate"], Some("allocator"))
        .to_string();

    let mut ftlc = FtlcModule::new();
    let api = ftlc.api();

    for method in &methods {
        let mut param_tys = Vec::new();
        for input in method.inputs.iter() {
            match input.ty {
                AllocatorTy::Layout => {
                    param_tys.push(FtlcTy::I64);
                    param_tys.push(FtlcTy::I64);
                }
                AllocatorTy::Ptr | AllocatorTy::Usize => param_tys.push(FtlcTy::I64),
                AllocatorTy::Never | AllocatorTy::ResultPtr | AllocatorTy::Unit => {
                    panic!("invalid allocator input ty {:?}", input.ty);
                }
            }
        }
        let ret_ty = match method.output {
            AllocatorTy::ResultPtr => FtlcTy::I64,
            AllocatorTy::Unit | AllocatorTy::Never => FtlcTy::None,
            other => panic!("invalid allocator output ty {other:?}"),
        };

        let from_name = mangle_internal_symbol(tcx, &global_fn_name(method.name));
        let to_name = mangle_internal_symbol(tcx, &default_fn_name(method.name));

        let callee = ftlc.add_func(&to_name, ret_ty, &param_tys, false, true);
        let wrapper = ftlc.add_func(&from_name, ret_ty, &param_tys, true, false);
        unsafe {
            let bb = (api.func_add_block)(wrapper);
            let mut args = Vec::with_capacity(param_tys.len());
            for (i, &t) in param_tys.iter().enumerate() {
                args.push((api.emit_arg)(wrapper, bb, t as u8, i as i32));
            }
            let res = (api.emit_call)(wrapper, bb, callee, ret_ty as u8, args.as_ptr(), args.len());
            if ret_ty == FtlcTy::None {
                (api.emit_ret_void)(wrapper, bb);
            } else {
                (api.emit_ret)(wrapper, bb, res);
            }
        }
    }

    // __rust_no_alloc_shim_is_unstable_v2
    let marker = mangle_internal_symbol(tcx, NO_ALLOC_SHIM_IS_UNSTABLE);
    let marker_fn = ftlc.add_func(&marker, FtlcTy::None, &[], true, false);
    unsafe {
        let bb = (api.func_add_block)(marker_fn);
        (api.emit_ret_void)(marker_fn, bb);
    }

    let obj_format = crate::obj_format_for_session(tcx.sess);
    let obj_bytes = ftlc
        .compile_to_object(0, obj_format, None)
        .expect("FTLC allocator shim compile failed");
    let obj_path = tcx
        .output_filenames(())
        .temp_path_for_cgu(OutputType::Object, &cgu_name);
    std::fs::write(&obj_path, &obj_bytes).expect("failed writing allocator shim .o");

    Some(CompiledModule {
        name: cgu_name,
        kind: ModuleKind::Allocator,
        object: Some(obj_path),
        dwarf_object: None,
        bytecode: None,
        assembly: None,
        llvm_ir: None,
        global_asm_object: None,
    })
}
