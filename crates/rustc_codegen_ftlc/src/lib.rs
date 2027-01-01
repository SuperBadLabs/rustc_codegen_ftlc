#![feature(rustc_private)]

extern crate rustc_abi;
extern crate rustc_ast;
extern crate rustc_attr_ir;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_symbol_mangling;
extern crate rustc_target;

mod abi;
mod allocator;
mod array_simd;
mod inline_asm;
mod intrinsics_ext;
mod mir_lower;
mod statics;

use mir_lower::CodegenCx;
use rustc_attr_ir::lang_items::LangItem;
use rustc_attr_ir::Linkage;
use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_codegen_ssa::{CompiledModule, CompiledModules, CrateInfo, ModuleKind, TargetConfig};
use rustc_data_structures::unord::UnordSet;
use rustc_middle::dep_graph::IncrCompSession;
use rustc_middle::mono::{CodegenUnit, MonoItem};
use rustc_middle::ty::{Instance, TyCtxt, Unnormalized};
use rustc_session::config::{DebugInfo, EntryFnType, OptLevel, OutputFilenames};
use rustc_session::output::OutputType;
use rustc_session::{CodegenBackendInit, EarlySession, Session};
use rustc_span::{Symbol, DUMMY_SP};
use rustc_target::spec::PanicStrategy;
use std::any::Any;
use std::path::PathBuf;

pub struct FtlcCodegenBackend;

struct OngoingFtlcCodegen {
    modules: Vec<CompiledModule>,
    allocator_module: Option<CompiledModule>,
}

pub fn obj_format_for_session(sess: &Session) -> ftlc_sys::ObjFormat {
    match (&sess.target.arch, &sess.target.os) {
        (rustc_target::spec::Arch::AArch64, rustc_target::spec::Os::MacOs) => ftlc_sys::ObjFormat::MachOAArch64,
        (rustc_target::spec::Arch::AArch64, _) => ftlc_sys::ObjFormat::ElfAArch64,
        _ => ftlc_sys::ObjFormat::ElfX86_64,
    }
}

fn linux_cpuinfo_has_feature(feat: &str) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") {
            return text.lines().any(|l| {
                l.starts_with("Features")
                    && l.split_whitespace().any(|tok| tok == feat)
            });
        }
    }
    let _ = feat;
    false
}

fn opt_level_to_ftlc(opt: OptLevel) -> i32 {
    match opt {
        OptLevel::No => 0,
        OptLevel::Less => 1,
        OptLevel::More | OptLevel::Size | OptLevel::SizeMin => 2,
        OptLevel::Aggressive => 3,
    }
}

impl CodegenBackend for FtlcCodegenBackend {
    fn name(&self) -> &'static str {
        "ftlc"
    }

    fn init(&mut self, sess: &EarlySession) -> (CodegenBackendInit, TargetConfig) {
        let mut features = UnordSet::default();
        if matches!(sess.target.arch, rustc_target::spec::Arch::AArch64) {
            for f in ["neon", "fp-armv8"] {
                features.insert(Symbol::intern(f));
            }
            let default_cpu = if matches!(sess.target.os, rustc_target::spec::Os::MacOs) {
                "apple-m1"
            } else {
                "generic"
            };
            let cpu = sess.opts.cg.target_cpu.as_deref().unwrap_or(default_cpu);
            if cpu.starts_with("apple-") || matches!(sess.target.os, rustc_target::spec::Os::MacOs) {
                for f in ["crc", "lse", "rcpc", "rdm"] {
                    features.insert(Symbol::intern(f));
                }
            }
        } else {
            for f in ["x87", "fxsr", "sse", "sse2"] {
                features.insert(Symbol::intern(f));
            }
            let cpu = sess.opts.cg.target_cpu.as_deref().unwrap_or("x86-64");
            if cpu != "x86-64" {
                for f in ["sse3", "ssse3", "sse4.1", "sse4.2", "popcnt", "avx", "avx2", "fma", "bmi1", "bmi2", "lzcnt"] {
                    features.insert(Symbol::intern(f));
                }
            }
        }
        (
            CodegenBackendInit {
                thin_lto_supported: false,
                ..CodegenBackendInit::default()
            },
            TargetConfig {
                rust_target_features: features,
                has_reliable_f16: false,
                has_reliable_f16_math: false,
                has_reliable_f16b: false,
                has_reliable_f128: false,
                has_reliable_f128_math: false,
            },
        )
    }

    fn target_cpu(&self, sess: &Session) -> String {
        sess.opts.cg.target_cpu.clone().unwrap_or_else(|| {
            match (&sess.target.arch, &sess.target.os) {
                (rustc_target::spec::Arch::AArch64, rustc_target::spec::Os::MacOs) => "apple-m1".to_string(),
                (rustc_target::spec::Arch::AArch64, _) => "generic".to_string(),
                _ => "x86-64".to_string(),
            }
        })
    }

    fn codegen_crate<'tcx>(&self, tcx: TyCtxt<'tcx>) -> Box<dyn Any> {
        let partitions = tcx.collect_and_partition_mono_items(());
        let cgus = partitions.codegen_units;
        let opt_level = opt_level_to_ftlc(tcx.sess.opts.optimize);
        let dump_ir = std::env::var("FTLC_DUMP_IR").is_ok();
        let output_filenames = tcx.output_filenames(());

        let mut compiled_modules = Vec::with_capacity(cgus.len());
        let total_items: usize = cgus.iter().map(|c| c.items().len()).sum();
        let max_merge_items: usize = std::env::var("FTLC_MAX_MERGE_ITEMS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(20000);
        let merge_cgus = opt_level >= 2 && tcx.sess.opts.incremental.is_none() && cgus.len() > 1 && total_items <= max_merge_items;
        // Default to 1 (Cargo already parallelizes across crates); opt-in to fork() pool via FTLC_CGU_JOBS=N.
        let max_cgu_workers: usize = std::env::var("FTLC_CGU_JOBS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);
        let cpu = self.target_cpu(tcx.sess);
        let obj_format = obj_format_for_session(tcx.sess);
        let is_aarch64 = obj_format.is_aarch64();
        let is_macos = matches!(tcx.sess.target.os, rustc_target::spec::Os::MacOs);
        let use_fork_pool = cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && obj_format == ftlc_sys::ObjFormat::ElfX86_64
            && !merge_cgus
            && cgus.len() > 1
            && max_cgu_workers > 1
            && !dump_ir;
        let enable_avx2 = !is_aarch64 && cpu != "x86-64";
        let a64_apple = is_aarch64 && (is_macos || cpu.starts_with("apple-"));
        let mut enable_lse = is_aarch64
            && (a64_apple || (cpu == "native" && linux_cpuinfo_has_feature("atomics")));
        let mut enable_crc = is_aarch64
            && (a64_apple || (cpu == "native" && linux_cpuinfo_has_feature("crc32")));
        let mut enable_pmull = is_aarch64
            && (a64_apple || (cpu == "native" && linux_cpuinfo_has_feature("pmull")));
        if is_aarch64 {
            for feat in tcx.sess.opts.cg.target_feature.split(',') {
                match feat.trim() {
                    "+lse" => enable_lse = true,
                    "-lse" => enable_lse = false,
                    "+crc" => enable_crc = true,
                    "-crc" => enable_crc = false,
                    "+aes" | "+pmull" => enable_pmull = true,
                    "-aes" | "-pmull" => enable_pmull = false,
                    _ => {}
                }
            }
        }
        let emit_debug_lines = !matches!(tcx.sess.opts.debuginfo, DebugInfo::None);
        let unwind_enabled = tcx.sess.panic_strategy() == PanicStrategy::Unwind;
        let emit_unwind_tables = unwind_enabled
            || tcx.sess.opts.cg.force_unwind_tables == Some(true)
            || emit_debug_lines;
        let personality_sym: Option<String> = if unwind_enabled {
            Some(
                tcx.lang_items()
                    .eh_personality()
                    .map(|def_id| tcx.symbol_name(Instance::mono(tcx, def_id)).name.to_string())
                    .unwrap_or_else(|| "rust_eh_personality".to_string()),
            )
        } else {
            None
        };

        // Lower MIR -> FTLC IR on rustc's main thread (self-hosted `0 %fs:` libftlc_backend.so).
        let stable_crate_id = tcx
            .stable_crate_id(rustc_hir::def_id::LOCAL_CRATE)
            .as_u64();
        let make_cgu_tag = |cgu_name: &str| -> String {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            cgu_name.hash(&mut h);
            format!("{stable_crate_id:016x}_{:016x}", h.finish())
        };
        let lower_items = |cgu_name: &str,
                           items: Vec<(MonoItem<'tcx>, u8, bool)>,
                           entry_cgu: Option<&CodegenUnit<'tcx>>,
                           force_entry: bool|
         -> CodegenCx<'tcx> {
            let mut cx = CodegenCx::new(tcx, emit_debug_lines, unwind_enabled);
            cx.asm_cgu_tag = make_cgu_tag(cgu_name);
            cx.is_aarch64 = is_aarch64;
            cx.is_macos = is_macos;
            cx.has_neon = is_aarch64;
            cx.has_a64_crc = enable_crc;
            cx.has_a64_pmull = enable_pmull;
            if is_aarch64 {
                cx.ftlc.set_a64_isa(enable_lse, enable_crc, enable_pmull, is_macos);
                cx.has_avx2 = false;
            } else if enable_avx2 {
                cx.ftlc.set_isa(true, true, true);
                cx.has_avx2 = true;
            } else {
                cx.ftlc.set_isa(false, false, false);
                cx.has_avx2 = false;
            }
            cx.ftlc.set_debug_options(
                emit_debug_lines,
                emit_unwind_tables,
                personality_sym.as_deref(),
            );

            // Pass 1: declare all defined functions first so static initializers referencing
            // local functions resolve to the defined FtlcFn rather than an extern stub.
            for &(mono_item, export_kind, _) in &items {
                if let MonoItem::Fn(instance) = mono_item {
                    cx.declare_defined_fn(instance, export_kind as i32);
                }
            }

            // Pass 2: record all statics owned by this unit so forward/cyclic static refs
            // define them directly instead of creating extern stubs, then define all statics.
            for &(mono_item, _, exported) in &items {
                if let MonoItem::Static(def_id) = mono_item {
                    cx.local_statics.insert(def_id, exported);
                }
            }
            for &(mono_item, _, exported) in &items {
                if let MonoItem::Static(def_id) = mono_item {
                    cx.define_static(def_id, exported);
                }
            }

            // Pass 3: lower all function bodies.
            for &(mono_item, _, _) in &items {
                if let MonoItem::Fn(instance) = mono_item {
                    cx.codegen_fn(instance);
                }
            }

            if force_entry {
                maybe_create_entry_wrapper_merged(&mut cx);
            } else if let Some(cgu) = entry_cgu {
                maybe_create_entry_wrapper(&mut cx, cgu);
            }

            if dump_ir {
                cx.ftlc.dump_ir();
            }
            cx
        };

        let make_module = |cgu_name: String, obj_path: PathBuf, global_asm_object: Option<PathBuf>| CompiledModule {
            name: cgu_name,
            kind: ModuleKind::Regular,
            object: Some(obj_path),
            dwarf_object: None,
            bytecode: None,
            assembly: None,
            llvm_ir: None,
            global_asm_object,
        };

        let compile_items = |cgu_name: String,
                             items: Vec<(MonoItem<'tcx>, u8, bool)>,
                             entry_cgu: Option<&CodegenUnit<'tcx>>,
                             force_entry: bool|
         -> CompiledModule {
            let mut cx = lower_items(&cgu_name, items, entry_cgu, force_entry);
            let debug_meta = cx.take_debug_meta();
            let obj_bytes = cx
                .ftlc
                .compile_to_object(opt_level, obj_format, debug_meta.as_ref())
                .unwrap_or_else(|e| panic!("FTLC compile failed for CGU {cgu_name}: {e}"));

            let obj_path: PathBuf = output_filenames.temp_path_for_cgu(OutputType::Object, &cgu_name);
            std::fs::write(&obj_path, &obj_bytes)
                .unwrap_or_else(|e| panic!("failed writing {}: {e}", obj_path.display()));
            let global_asm_object = inline_asm::assemble_asm_thunks(tcx.sess, &cx.asm_thunks, &obj_path);
            make_module(cgu_name, obj_path, global_asm_object)
        };

        let linkage_to_flags = |linkage: Linkage| -> (u8, bool) {
            let export_kind = match linkage {
                Linkage::External => 1,
                Linkage::WeakAny
                | Linkage::WeakODR
                | Linkage::LinkOnceAny
                | Linkage::LinkOnceODR => 2,
                _ => 0,
            };
            let exported = export_kind != 0;
            (export_kind, exported)
        };

        if merge_cgus {
            let mut merged: Vec<(MonoItem<'tcx>, u8, bool)> = Vec::new();
            let mut seen: std::collections::HashMap<MonoItem<'tcx>, usize> = std::collections::HashMap::new();
            let rank = |ek: u8| -> u8 {
                match ek {
                    1 => 3, // External
                    2 => 2, // Weak / LinkOnce
                    _ => 1, // Internal
                }
            };
            for cgu in cgus {
                for (mono_item, data) in cgu.items_in_deterministic_order(tcx) {
                    let (ek, exp) = linkage_to_flags(data.linkage);
                    if let Some(&idx) = seen.get(&mono_item) {
                        if rank(ek) > rank(merged[idx].1) {
                            merged[idx].1 = ek;
                        }
                        merged[idx].2 |= exp;
                    } else {
                        let idx = merged.len();
                        seen.insert(mono_item, idx);
                        merged.push((mono_item, ek, exp));
                    }
                }
            }
            let cgu_name = cgus[0].name().as_str().to_string();
            compiled_modules.push(compile_items(cgu_name, merged, None, true));
        } else if use_fork_pool {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            {
                let mut active: Vec<(String, PathBuf, Option<PathBuf>, ftlc_sys::ForkedCguJob, Option<ftlc_sys::DebugInfoMeta>)> = Vec::new();
                let finish_one = |(name, obj_path, global_asm_object, job, debug_meta): (String, PathBuf, Option<PathBuf>, ftlc_sys::ForkedCguJob, Option<ftlc_sys::DebugInfoMeta>)| -> CompiledModule {
                    let elf_bytes = job
                        .finish(debug_meta.as_ref())
                        .unwrap_or_else(|e| panic!("FTLC worker failed for CGU {name}: {e}"));
                    std::fs::write(&obj_path, &elf_bytes)
                        .unwrap_or_else(|e| panic!("failed writing {}: {e}", obj_path.display()));
                    make_module(name, obj_path, global_asm_object)
                };
                for cgu in cgus {
                    let cgu_name = cgu.name().as_str().to_string();
                    let items: Vec<(MonoItem<'tcx>, u8, bool)> = cgu
                        .items_in_deterministic_order(tcx)
                        .into_iter()
                        .map(|(mi, data)| {
                            let (ek, exp) = linkage_to_flags(data.linkage);
                            (mi, ek, exp)
                        })
                        .collect();
                    let obj_path: PathBuf = output_filenames.temp_path_for_cgu(OutputType::Object, &cgu_name);
                    let tmp_path = obj_path.with_extension("ftlc_tmp");
                    let mut cx = lower_items(&cgu_name, items, Some(cgu), false);
                    let debug_meta = cx.take_debug_meta();
                    let global_asm_object = inline_asm::assemble_asm_thunks(tcx.sess, &cx.asm_thunks, &obj_path);
                    let job = cx
                        .ftlc
                        .spawn_forked_compile(opt_level, tmp_path)
                        .unwrap_or_else(|e| panic!("FTLC fork failed for CGU {cgu_name}: {e}"));
                    active.push((cgu_name, obj_path, global_asm_object, job, debug_meta));
                    while active.len() >= max_cgu_workers {
                        let done_idx = active
                            .iter_mut()
                            .position(|(_, _, _, j, _)| j.try_reap());
                        if let Some(idx) = done_idx {
                            compiled_modules.push(finish_one(active.remove(idx)));
                        } else {
                            // Wait on oldest worker (FIFO) to avoid busy spinning.
                            compiled_modules.push(finish_one(active.remove(0)));
                        }
                    }
                }
                for entry in active.drain(..) {
                    compiled_modules.push(finish_one(entry));
                }
            }
        } else {
            for cgu in cgus {
                let cgu_name = cgu.name().as_str().to_string();
                let items: Vec<(MonoItem<'tcx>, u8, bool)> = cgu
                    .items_in_deterministic_order(tcx)
                    .into_iter()
                    .map(|(mi, data)| {
                        let (ek, exp) = linkage_to_flags(data.linkage);
                        (mi, ek, exp)
                    })
                    .collect();
                compiled_modules.push(compile_items(cgu_name, items, Some(cgu), false));
            }
        }

        let allocator_module = allocator::codegen_allocator_if_needed(tcx);

        Box::new(OngoingFtlcCodegen {
            modules: compiled_modules,
            allocator_module,
        })
    }

    fn join_codegen(
        &self,
        ongoing_codegen: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut IncrCompSession>,
    ) -> Box<dyn Any> {
        ongoing_codegen
    }

    fn perform_lto(
        &self,
        ongoing_codegen: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut IncrCompSession>,
        _crate_info: &CrateInfo,
        _output_filenames: &OutputFilenames,
    ) -> CompiledModules {
        let ongoing = ongoing_codegen
            .downcast::<OngoingFtlcCodegen>()
            .expect("expected OngoingFtlcCodegen");
        CompiledModules {
            modules: ongoing.modules,
            allocator_module: ongoing.allocator_module,
        }
    }
}

fn maybe_create_entry_wrapper<'tcx>(cx: &mut CodegenCx<'tcx>, cgu: &CodegenUnit<'tcx>) {
    let Some((main_def_id, entry_type)) = cx.tcx.entry_fn(()) else {
        return;
    };
    let main_inst = Instance::mono(cx.tcx, main_def_id);
    if main_def_id.is_local() {
        if !cgu.contains_item(&MonoItem::Fn(main_inst)) {
            return;
        }
    } else if !cgu.is_primary() {
        return;
    }
    emit_entry_wrapper(cx, main_def_id, entry_type);
}

fn maybe_create_entry_wrapper_merged<'tcx>(cx: &mut CodegenCx<'tcx>) {
    let Some((main_def_id, entry_type)) = cx.tcx.entry_fn(()) else {
        return;
    };
    emit_entry_wrapper(cx, main_def_id, entry_type);
}

fn emit_entry_wrapper<'tcx>(cx: &mut CodegenCx<'tcx>, main_def_id: rustc_hir::def_id::DefId, entry_type: EntryFnType) {
    let main_inst = Instance::mono(cx.tcx, main_def_id);

    let main_ret_ty = cx
        .tcx
        .fn_sig(main_def_id)
        .no_bound_vars()
        .unwrap()
        .output();
    let main_ret_ty = cx.tcx.normalize_erasing_regions(
        cx.typing_env(),
        Unnormalized::new_wip(main_ret_ty.no_bound_vars().unwrap()),
    );

    let EntryFnType::Main { sigpipe } = entry_type;
    let start_def_id = cx.tcx.require_lang_item(LangItem::Start, DUMMY_SP);
    let start_inst = Instance::expect_resolve(
        cx.tcx,
        cx.typing_env(),
        start_def_id,
        cx.tcx.mk_args(&[main_ret_ty.into()]),
        DUMMY_SP,
    );

    let rust_main_fn = cx.get_or_declare_fn(main_inst);
    let rust_main_addr_g = cx.ftlc.add_func_addr_global(rust_main_fn);
    let start_fn = cx.get_or_declare_fn(start_inst);

    let c_main = cx.ftlc.add_func(
        "main",
        ftlc_sys::Ty::I32,
        &[ftlc_sys::Ty::I32, ftlc_sys::Ty::I64],
        true,
        false,
    );
    let api = cx.ftlc.api();
    unsafe {
        let bb = (api.func_add_block)(c_main);
        let argc32 = (api.emit_arg)(c_main, bb, ftlc_sys::Ty::I32 as u8, 0);
        let argc64 = (api.emit_unop)(c_main, bb, ftlc_sys::UnOp::SExt as u8, ftlc_sys::Ty::I64 as u8, argc32);
        let argv = (api.emit_arg)(c_main, bb, ftlc_sys::Ty::I64 as u8, 1);
        let main_ptr = (api.emit_global_addr)(c_main, bb, rust_main_addr_g);
        let sigpipe_c = (api.emit_const)(c_main, bb, ftlc_sys::Ty::I8 as u8, sigpipe as i64);
        let res64 = (api.emit_call)(
            c_main,
            bb,
            start_fn,
            ftlc_sys::Ty::I64 as u8,
            [main_ptr, argc64, argv, sigpipe_c].as_ptr(),
            4,
        );
        let res32 = (api.emit_unop)(c_main, bb, ftlc_sys::UnOp::Trunc as u8, ftlc_sys::Ty::I32 as u8, res64);
        (api.emit_ret)(c_main, bb, res32);
    }
}

#[no_mangle]
pub fn __rustc_codegen_backend() -> Box<dyn CodegenBackend> {
    Box::new(FtlcCodegenBackend)
}
